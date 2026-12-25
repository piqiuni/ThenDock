'use strict';

const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
const { randomBytes, randomUUID } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');

const repoRoot = path.resolve(__dirname, '../../..');
const runIdPattern = /^[0-9a-f]{32}$/i;
const namespacePattern = /^[a-z0-9][a-z0-9-]*$/;
const evidenceNamePattern = /^[A-Za-z0-9_-]+$/;

class VerificationError extends Error {
  constructor(code, status = 'FAIL', message = code) {
    super(message);
    this.name = 'VerificationError';
    this.code = code;
    this.status = status;
  }
}

function parseOptions(argv) {
  const options = { runId: randomUUID().replaceAll('-', ''), namespace: '',
    simulateStartupFailure: false };
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index];
    if (flag === '--run-id') {
      index += 1;
      if (index >= argv.length) {
        throw new VerificationError('USAGE', 'FAIL', 'missing run id');
      }
      options.runId = argv[index];
    } else if (flag === '--namespace') {
      index += 1;
      if (index >= argv.length) {
        throw new VerificationError('USAGE', 'FAIL', 'missing namespace');
      }
      options.namespace = argv[index];
    } else if (flag === '--simulate-startup-failure') {
      options.simulateStartupFailure = true;
    } else {
      throw new VerificationError('USAGE', 'FAIL', 'unknown verifier option');
    }
  }
  if (!runIdPattern.test(options.runId)) {
    throw new VerificationError('USAGE', 'FAIL', 'run id must be 32 hexadecimal characters');
  }
  if (options.namespace && !namespacePattern.test(options.namespace)) {
    throw new VerificationError('USAGE', 'FAIL', 'namespace is invalid');
  }
  options.runId = options.runId.toLowerCase();
  return options;
}

function redact(value) {
  let text = String(value ?? '');
  const candidates = new Set([
    repoRoot,
    repoRoot.replaceAll('\\', '/'),
    os.homedir(),
    process.env.USERPROFILE,
    process.env.USERNAME
  ]);
  for (const candidate of candidates) {
    if (candidate && candidate.length >= 4) {
      text = text.replaceAll(candidate, '[redacted]');
    }
  }
  text = text.replace(/[A-Za-z]:[\\/][^\s'")]+/g, '[local-path]');
  return text.replace(/\s+/g, ' ').trim().slice(0, 240);
}

function describeFailure(error) {
  if (error instanceof VerificationError) {
    return { status: error.status, code: error.code, message: redact(error.message) };
  }
  if (error?.name === 'AssertionError') {
    return {
      status: 'FAIL',
      code: 'ASSERTION_FAILED',
      message: redact(error.message || 'assertion failed')
    };
  }
  if (error?.name === 'TimeoutError') {
    return {
      status: 'FAIL',
      code: 'JOURNEY_TIMEOUT',
      message: 'isolated browser journey timed out'
    };
  }
  return {
    status: 'FAIL',
    code: 'UNEXPECTED_ERROR',
    message: 'unexpected verification error'
  };
}

function samePath(left, right) {
  const normalize = value => {
    const resolved = path.resolve(value);
    return process.platform === 'win32' ? resolved.toLowerCase() : resolved;
  };
  return normalize(left) === normalize(right);
}

function assertSafeScratch(root, scratch, expectedLeaf) {
  const expectedParent = path.join(root, 'tmp');
  if (!fs.existsSync(scratch)) return;
  const stat = fs.lstatSync(scratch);
  if (!stat.isDirectory() || stat.isSymbolicLink()) {
    throw new VerificationError('UNSAFE_SCRATCH', 'FAIL', 'scratch path is not a plain directory');
  }
  const realRoot = fs.realpathSync(root);
  const realScratch = fs.realpathSync(scratch);
  const realParent = path.dirname(realScratch);
  if (!samePath(realParent, path.join(realRoot, 'tmp')) ||
      path.basename(realScratch).toLowerCase() !== expectedLeaf.toLowerCase()) {
    throw new VerificationError('UNSAFE_SCRATCH', 'FAIL', 'scratch path escaped its run');
  }
  if (!samePath(path.resolve(expectedParent), path.dirname(path.resolve(scratch)))) {
    throw new VerificationError('UNSAFE_SCRATCH', 'FAIL', 'scratch path has an unexpected parent');
  }
}

function runTool(command, args, options = {}) {
  const result = spawnSync(command, args, {
    cwd: repoRoot,
    windowsHide: true,
    encoding: 'utf8',
    maxBuffer: 16 * 1024 ** 2,
    timeout: 600000,
    ...options
  });
  if (result.error?.code === 'ENOENT') {
    throw new VerificationError('TOOL_UNAVAILABLE', 'BLOCKED', `${command} is unavailable`);
  }
  if (result.error) {
    throw new VerificationError('TOOL_FAILED', 'FAIL', `${command} could not be launched`);
  }
  return result;
}

function currentRevision() {
  const result = runTool('git', ['rev-parse', 'HEAD']);
  if (result.status !== 0) {
    throw new VerificationError('GIT_REVISION_UNAVAILABLE', 'BLOCKED',
      'repository revision is unavailable');
  }
  return result.stdout.trim();
}

function buildBinary() {
  const build = runTool('cargo', ['build', '--locked', '--bin', 'thendock',
    '--message-format=json']);
  if (build.status !== 0) {
    throw new VerificationError('BUILD_FAILED', 'FAIL', 'thendock build failed');
  }
  const executable = build.stdout.split(/\r?\n/).filter(Boolean).map(line => JSON.parse(line))
    .find(row => row.executable && row.target?.name === 'thendock')?.executable;
  if (!executable || !fs.existsSync(executable)) {
    throw new VerificationError('BUILD_OUTPUT_MISSING', 'FAIL',
      'thendock executable was not produced');
  }
  return executable;
}

function listenerOwnedBy(origin, pid) {
  const url = new URL(origin);
  const sockets = runTool('netstat.exe', ['-ano', '-p', 'tcp']);
  if (sockets.status !== 0) {
    throw new VerificationError('OWNERSHIP_CHECK_FAILED', 'FAIL',
      'listener ownership could not be inspected');
  }
  return sockets.stdout.split(/\r?\n/).some(line => {
    const fields = line.trim().split(/\s+/);
    return fields[1] === url.host &&
      fields[3]?.toUpperCase() === 'LISTENING' &&
      fields.at(-1) === String(pid);
  });
}

async function stopChild(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return true;
  const exited = once(child, 'exit').then(() => true);
  child.kill();
  if (await Promise.race([exited, delay(5000).then(() => false)])) return true;
  child.kill('SIGKILL');
  return Promise.race([exited, delay(5000).then(() => false)]);
}

async function waitForChildExit(child, timeoutMs = 10000) {
  if (!child) return { exited: true, code: 0, signal: null };
  if (child.exitCode !== null || child.signalCode !== null) {
    return { exited: true, code: child.exitCode, signal: child.signalCode };
  }
  return Promise.race([
    once(child, 'exit').then(([code, signal]) => ({ exited: true, code, signal })),
    delay(timeoutMs).then(() => ({ exited: false, code: null, signal: null }))
  ]);
}

async function removeScratch(root, scratch, leaf) {
  if (!fs.existsSync(scratch)) return true;
  assertSafeScratch(root, scratch, leaf);
  await fs.promises.rm(scratch, { recursive: true, force: true, maxRetries: 6,
    retryDelay: 100 });
  return !fs.existsSync(scratch);
}

async function runJourney({ feature, argv, seed, drive, expectedObservationCount = 2,
  requiredEvidence = [], browserTimezone = 'UTC', nativeBridge = false,
  expectedRecordCountDelta = null }) {
  const options = parseOptions(argv);
  const proof = path.join(repoRoot, 'artifacts', 'verification', options.runId,
    ...(options.namespace ? [options.namespace] : []));
  const scratchLeaf = options.namespace ?
    `verify-${options.runId}-${options.namespace}` : `verify-${options.runId}`;
  const scratch = path.join(repoRoot, 'tmp', scratchLeaf);
  const ready = path.join(scratch, 'ready.txt');
  const data = path.join(scratch, 'data');
  const reportPath = path.join(proof, 'report.json');

  if (fs.existsSync(proof) || fs.existsSync(scratch)) {
    throw new VerificationError('RUN_ID_CONFLICT', 'FAIL', 'run id already exists');
  }
  fs.mkdirSync(proof, { recursive: true });
  fs.mkdirSync(scratch, { recursive: true });

  const report = {
    schema_version: 1,
    kind: 'thendock.verification_feature',
    run_id: options.runId,
    namespace: options.namespace || null,
    feature,
    revision: '',
    synthetic: true,
    started_at: new Date().toISOString(),
    completed_at: null,
    status: 'FAIL',
    isolation: {
      per_run_data: true,
      ephemeral_passphrase: true,
      dynamic_loopback_port: true,
      isolated_browser_profile: true,
      native_session_bridge: nativeBridge,
      no_runtime: true
    },
    steps: [],
    cleanup: {
      status: 'FAIL',
      scratch_removed: false,
      evidence_retained: false
    },
    failure: null
  };

  const recordStep = (name, status = 'PASS', details = {}) => {
    report.steps.push({ name, status, ...details });
  };

  const childEnv = { ...process.env };
  for (const key of Object.keys(childEnv)) {
    if (/^THENDOCK_/i.test(key)) delete childEnv[key];
  }
  Object.assign(childEnv, {
    THENDOCK_DATA_DIR: data,
    THENDOCK_KEY_PROVIDER: 'passphrase',
    THENDOCK_PASSPHRASE: randomUUID(),
    THENDOCK_TEST_FAST_KDF: '1'
  });

  let executable;
  let child;
  let childLaunchError;
  let browserContext;
  let browserPage;
  let origin;
  const allowedOrigins = new Set();
  let currentSession;

  const credentialHeaders = () => ({
    Authorization: `Bearer ${currentSession.bearer_token}`,
    'x-thendock-csrf': currentSession.csrf_token
  });

  const scratchFile = name => {
    if (typeof name !== 'string' || !name || path.isAbsolute(name)) {
      throw new VerificationError('SCRATCH_NAME_INVALID', 'FAIL', 'scratch name is invalid');
    }
    const target = path.resolve(scratch, name);
    const prefix = `${path.resolve(scratch)}${path.sep}`;
    if (!target.startsWith(prefix)) {
      throw new VerificationError('SCRATCH_NAME_INVALID', 'FAIL',
        'scratch path escaped the run directory');
    }
    fs.mkdirSync(path.dirname(target), { recursive: true });
    return target;
  };

  const cli = (...args) => {
    const command = args[0] || 'command';
    const result = spawnSync(executable, [...args, '--json'], {
      cwd: repoRoot,
      env: childEnv,
      windowsHide: true,
      encoding: 'utf8',
      timeout: 30000,
      maxBuffer: 16 * 1024 ** 2
    });
    if (result.error) {
      throw new VerificationError('CLI_LAUNCH_FAILED', 'FAIL', 'CLI could not be launched');
    }
    if (result.status !== 0) {
      throw new VerificationError(`CLI_${command.toUpperCase().replaceAll('-', '_')}_FAILED`,
        'FAIL', `CLI ${command} failed`);
    }
    recordStep(`cli.${command}`);
    try {
      return JSON.parse(result.stdout);
    } catch {
      throw new VerificationError('CLI_OUTPUT_INVALID', 'FAIL',
        `CLI ${command} did not return JSON`);
    }
  };

  const putBlob = (id, bytes) => {
    if (!/^[A-Za-z0-9._-]{1,128}$/.test(id) || id === '.' || id === '..') {
      throw new VerificationError('BLOB_ID_INVALID', 'FAIL', 'synthetic blob id is invalid');
    }
    const value = Buffer.from(bytes);
    const staged = scratchFile(`synthetic-images/${id}.bin`);
    fs.writeFileSync(staged, value);
    const result = runTool('cargo', [
      'run', '--quiet', '--locked', '--package', 'thendock-app',
      '--example', 'thendock-e2e-seed', '--', '--id', id, '--file', staged
    ], { cwd: repoRoot, env: childEnv, timeout: 120000 });
    if (result.status !== 0) {
      throw new VerificationError('BLOB_SEED_FAILED', 'FAIL',
        'synthetic encrypted blob could not be stored');
    }
    let output;
    try {
      output = JSON.parse(result.stdout.trim().split(/\r?\n/).at(-1));
    } catch {
      throw new VerificationError('BLOB_SEED_OUTPUT_INVALID', 'FAIL',
        'synthetic blob seed did not return JSON');
    }
    if (output?.stored !== true || output?.bytes !== value.length) {
      throw new VerificationError('BLOB_SEED_OUTPUT_INVALID', 'FAIL',
        'synthetic blob seed returned an invalid receipt');
    }
    recordStep('blob.seed', 'PASS', {
      blob_id: id,
      bytes: value.length,
      encrypted: true,
      synthetic: true
    });
  };

  const savePageEvidence = async (name, page) => {
    if (!evidenceNamePattern.test(name)) {
      throw new VerificationError('EVIDENCE_NAME_INVALID', 'FAIL', 'evidence name is invalid');
    }
    await page.screenshot({ path: path.join(proof, `${name}.png`) });
    await fs.promises.writeFile(path.join(proof, `${name}.txt`),
      await page.locator('body').ariaSnapshot(), 'utf8');
  };

  const context = {
    cli,
    putBlob,
    writeScratchJson: (name, value) => {
      const target = scratchFile(name);
      fs.writeFileSync(target, JSON.stringify(value), 'utf8');
      return target;
    },
    writeScratchText: (name, value) => {
      const target = scratchFile(name);
      fs.writeFileSync(target, value, 'utf8');
      return target;
    },
    writeScratchBytes: (name, value) => {
      const target = scratchFile(name);
      fs.writeFileSync(target, value);
      return target;
    },
    savePageEvidence,
    recordStep,
    restartUi: (...args) => restartUi(...args),
    nativeSessionCredentials: () => currentSession ? { ...currentSession } : null,
    assert
  };

  async function doctor() {
    let url;
    for (let attempt = 0; attempt < 150; attempt += 1) {
      if (childLaunchError) {
        throw new VerificationError('STARTUP_FAILED', 'FAIL', 'UI process could not start');
      }
      if (child.exitCode !== null || child.signalCode !== null) {
        throw new VerificationError('STARTUP_FAILED', 'FAIL', 'UI exited before readiness');
      }
      if (fs.existsSync(ready) && fs.statSync(ready).size > 0) {
        try {
          url = new URL(fs.readFileSync(ready, 'utf8').trim());
          break;
        } catch {
          url = undefined;
        }
      }
      await delay(100);
    }
    if (!url) {
      throw new VerificationError('READY_TIMEOUT', 'FAIL', 'UI did not become ready');
    }
    if (url.protocol !== 'http:' || url.hostname !== '127.0.0.1' || !url.port ||
        url.username || url.password || url.pathname !== '/' || url.search || url.hash) {
      throw new VerificationError('READY_URL_INVALID', 'FAIL', 'UI did not publish a loopback URL');
    }
    if (!listenerOwnedBy(url.origin, child.pid)) {
      throw new VerificationError('PROCESS_OWNERSHIP_FAILED', 'FAIL',
        'listener is not owned by the verification child');
    }
    const response = await fetch(`${url.origin}/healthz`, {
      redirect: 'error',
      headers: credentialHeaders(),
      signal: AbortSignal.timeout(5000)
    });
    if (!response.ok) {
      throw new VerificationError('DOCTOR_FAILED', 'FAIL', 'health endpoint was not ready');
    }
    const health = await response.json();
    if (health.status !== 'ok' ||
        health.metadata?.schema_version !== 2 ||
        health.metadata?.records?.observations !== expectedObservationCount ||
        health.runtime?.status !== 'stopped') {
      throw new VerificationError('DOCTOR_INVALID', 'FAIL', 'health state did not match the fixture');
    }
    recordStep('doctor', 'PASS', {
      schema_version: 2,
      observations: expectedObservationCount,
      runtime_status: 'stopped',
      listener_owned: true
    });
    return url.origin;
  }

  async function launchBrowser() {
    let playwright;
    try {
      playwright = require('playwright-core');
    } catch {
      throw new VerificationError('PLAYWRIGHT_UNAVAILABLE', 'BLOCKED',
        'pinned browser tooling is unavailable');
    }
    try {
      const profile = path.join(scratch, 'browser-profile');
      const launchOptions = {
        channel: 'msedge',
        headless: true,
        timezoneId: browserTimezone
      };
      if (!nativeBridge) launchOptions.extraHTTPHeaders = credentialHeaders();
      const launched = await playwright.chromium.launchPersistentContext(profile, launchOptions);
      recordStep('browser.launch', 'PASS', {
        engine: 'msedge',
        isolated_profile: true,
        network_scope: 'loopback-only',
        timezone: browserTimezone
      });
      return launched;
    } catch {
      throw new VerificationError('EDGE_UNAVAILABLE', 'BLOCKED',
        'installed Microsoft Edge could not be launched');
    }
  }

  async function waitForListenerRelease(originValue, pid) {
    if (!originValue || !pid) return true;
    for (let attempt = 0; attempt < 40; attempt += 1) {
      try {
        if (!listenerOwnedBy(originValue, pid)) return true;
      } catch {
        // Retry a bounded ownership check; cleanup still reports FAIL on timeout.
      }
      await delay(50);
    }
    return false;
  }

  async function startUi() {
    if (fs.existsSync(ready)) {
      await fs.promises.rm(ready, { force: true });
    }
    const uiArgs = ['ui', '--session-stdin', '--agent-id', 'verify', '--no-runtime', '--bind', '127.0.0.1:0',
      '--ready-file', ready, '--duration', '90'];
    if (options.simulateStartupFailure) {
      uiArgs.push('--verification-simulated-startup-failure');
    }
    currentSession = {
      schema_version: 1,
      bearer_token: randomBytes(32).toString('hex'),
      csrf_token: randomBytes(32).toString('hex')
    };
    childLaunchError = undefined;
    const startedChild = spawn(executable, uiArgs, {
      cwd: repoRoot,
      env: childEnv,
      windowsHide: true,
      stdio: ['pipe', 'ignore', 'ignore']
    });
    child = startedChild;
    startedChild.on('error', error => { childLaunchError = error; });
    startedChild.stdin.on('error', () => {});
    startedChild.stdin.end(`${JSON.stringify(currentSession)}\n`, 'utf8');
    try {
      await once(startedChild, 'spawn');
    } catch {
      throw new VerificationError('STARTUP_FAILED', 'FAIL', 'UI process could not start');
    }
    const nextOrigin = await doctor();
    origin = nextOrigin;
    allowedOrigins.add(nextOrigin);
    if (browserContext && !nativeBridge) {
      await browserContext.setExtraHTTPHeaders(credentialHeaders());
    }
    return nextOrigin;
  }

  async function restartUi({ requireDifferentPort = false, gracefulClose = false } = {}) {
    const previousOrigin = origin;
    const previousPid = child?.pid;
    if (gracefulClose) {
      const exit = await waitForChildExit(child);
      if (!exit.exited || exit.code !== 0 || exit.signal !== null) {
        throw new VerificationError('GRACEFUL_CLOSE_FAILED', 'FAIL',
          'UI did not exit cleanly after window close');
      }
    } else if (!(await stopChild(child))) {
      throw new VerificationError('RESTART_STOP_FAILED', 'FAIL',
        'UI process did not stop before restart');
    }
    if (!(await waitForListenerRelease(previousOrigin, previousPid))) {
      throw new VerificationError('RESTART_LISTENER_RETAINED', 'FAIL',
        'UI listener remained before restart');
    }
    if (previousOrigin) allowedOrigins.delete(previousOrigin);
    origin = undefined;
    child = undefined;
    for (let attempt = 0; attempt < 4; attempt += 1) {
      const nextOrigin = await startUi();
      const changedPort = !previousOrigin ||
        new URL(nextOrigin).port !== new URL(previousOrigin).port;
      if (!requireDifferentPort || changedPort) {
        recordStep('ui.restart', 'PASS', {
          same_data: true,
          new_port: changedPort,
          runtime_status: 'stopped',
          termination: gracefulClose ? 'graceful_close' : 'forced_termination'
        });
        return nextOrigin;
      }
      const samePortPid = child?.pid;
      await stopChild(child);
      await waitForListenerRelease(nextOrigin, samePortPid);
      allowedOrigins.delete(nextOrigin);
      origin = undefined;
      child = undefined;
    }
    throw new VerificationError('RESTART_PORT_UNCHANGED', 'FAIL',
      'UI restart did not allocate a different port');
  }

  try {
    report.revision = currentRevision();
    executable = buildBinary();
    recordStep('build', 'PASS', { binary: 'thendock', locked: true });

    await seed(context);
    const before = cli('stats');

    origin = await startUi();
    browserContext = await launchBrowser();
    await browserContext.route('**/*', route => {
      let requestOrigin;
      try {
        requestOrigin = new URL(route.request().url()).origin;
      } catch {
        requestOrigin = null;
      }
      return allowedOrigins.has(requestOrigin) ? route.continue() : route.abort();
    });
    const page = browserContext.pages()[0] || await browserContext.newPage();
    browserPage = page;
    if (nativeBridge) {
      await page.addInitScript(({ session, endpoint }) => {
        const credentials = Object.freeze({
          endpoint,
          bearer_token: session.bearer_token,
          csrf_token: session.csrf_token
        });
        Object.defineProperty(window, '__THENDOCK_DESKTOP__', {
          value: Object.freeze({ mode: 'webview' }),
          writable: false,
          configurable: false
        });
        Object.defineProperty(window, '__THENDOCK_SESSION__', {
          value: credentials,
          writable: false,
          configurable: false
        });
        const messages = [];
        Object.defineProperty(window, '__nativeIpcMessages', { value: messages });
        window.ipc = Object.freeze({
          postMessage(message) { messages.push(String(message)); }
        });
        const revoked = [];
        Object.defineProperty(window, '__nativeRevokedObjectUrls', { value: revoked });
        const revokeObjectURL = URL.revokeObjectURL.bind(URL);
        URL.revokeObjectURL = value => {
          revoked.push(String(value));
          return revokeObjectURL(value);
        };
      }, { session: currentSession, endpoint: origin });
    }
    await drive({ ...context, page, origin });

    for (const name of requiredEvidence) {
      const target = path.join(proof, name);
      if (!fs.existsSync(target) || fs.statSync(target).size === 0) {
        throw new VerificationError('EVIDENCE_MISSING', 'FAIL',
          'required synthetic evidence was not produced');
      }
    }
    const after = cli('stats');
    if (expectedRecordCountDelta) {
      const expected = { ...before };
      for (const [key, delta] of Object.entries(expectedRecordCountDelta)) {
        assert(Number.isInteger(expected[key]), `unknown record count key: ${key}`);
        expected[key] += delta;
      }
      assert.deepEqual(after, expected,
        'record counts did not match the journey lifecycle delta');
      recordStep('readback', 'PASS', {
        record_counts_unchanged: false,
        expected_record_count_delta: expectedRecordCountDelta
      });
    } else {
      assert.deepEqual(after, before, 'record counts changed during isolated UI smoke');
      recordStep('readback', 'PASS', { record_counts_unchanged: true });
    }
    report.status = 'PASS';
  } catch (error) {
    const failure = describeFailure(error);
    report.failure = failure;
    report.status = failure.status;
    recordStep(`failure.${failure.code}`, failure.status, { message: failure.message });
    if (browserPage) {
      try {
        await savePageEvidence('failure', browserPage);
        recordStep('failure.evidence', 'PASS', { screenshot: true, aria: true });
      } catch {
        recordStep('failure.evidence', 'FAIL', { screenshot: false, aria: false });
      }
    }
  }

  let browserClosed = true;
  if (browserContext) {
    try {
      await browserContext.close();
    } catch {
      browserClosed = false;
    }
  }

  let processStopped = true;
  try {
    processStopped = await stopChild(child);
  } catch {
    processStopped = false;
  }

  const listenerReleased = processStopped ?
    await waitForListenerRelease(origin, child?.pid) : false;

  let scratchRemoved = false;
  try {
    scratchRemoved = await removeScratch(repoRoot, scratch, scratchLeaf);
  } catch {
    scratchRemoved = false;
  }

  const cleanupPassed = browserClosed && processStopped && listenerReleased && scratchRemoved;
  report.cleanup = {
    status: cleanupPassed ? 'PASS' : 'FAIL',
    browser_closed: browserClosed,
    process_stopped: processStopped,
    listener_released: listenerReleased,
    scratch_removed: scratchRemoved,
    evidence_retained: fs.existsSync(proof)
  };
  recordStep('cleanup', report.cleanup.status, {
    scratch_removed: scratchRemoved,
    evidence_retained: fs.existsSync(proof)
  });
  if (!cleanupPassed) report.status = 'FAIL';

  report.completed_at = new Date().toISOString();
  fs.writeFileSync(reportPath, `${JSON.stringify(report, null, 2)}\n`, 'utf8');
  if (!fs.existsSync(reportPath) || fs.statSync(reportPath).size === 0) {
    throw new VerificationError('REPORT_WRITE_FAILED', 'FAIL',
      'feature report was not retained');
  }

  const relativeProof = path.relative(repoRoot, proof).replaceAll('\\', '/');
  console.log(relativeProof);
  console.log(`cleaned: ${report.cleanup.scratch_removed}`);
  console.log(report.status);
  return report.status === 'PASS' ? 0 : 1;
}

module.exports = {
  VerificationError,
  assert,
  delay,
  redact,
  runJourney
};
