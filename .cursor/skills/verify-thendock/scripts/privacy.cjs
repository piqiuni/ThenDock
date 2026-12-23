const assert = require('node:assert/strict');
const { execFileSync, spawn } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs');
const path = require('node:path');
const { randomBytes, randomUUID } = require('node:crypto');
const { setTimeout: delay } = require('node:timers/promises');

const root = path.resolve(__dirname, '../../../..');
const { chromium } = require(path.join(root, 'tests/e2e/node_modules/playwright-core'));
const id = randomUUID();
const proof = path.join(root, 'artifacts/verification', id);
const scratch = path.join(root, 'tmp', `verify-${id}`);
const ready = path.join(scratch, 'ready.txt');
const data = path.join(scratch, 'data');
const launchSession = {
  schema_version: 1,
  bearer_token: randomBytes(32).toString('hex'),
  csrf_token: randomBytes(32).toString('hex'),
};
const env = { ...process.env };
for (const key of Object.keys(env)) if (/^THENDOCK_/i.test(key)) delete env[key];
Object.assign(env, {
  THENDOCK_DATA_DIR: data,
  THENDOCK_PASSPHRASE: randomUUID(),
  THENDOCK_TEST_FAST_KDF: '1',
});
const options = { cwd: root, windowsHide: true, encoding: 'utf8', timeout: 30000 };
const revision = execFileSync('git', ['rev-parse', 'HEAD'], options).trim();
const build = execFileSync('cargo', [
  'build', '--locked', '--bin', 'thendock', '--message-format=json',
], { ...options, timeout: 600000, maxBuffer: 16 * 1024 ** 2 });
const exe = build.trim().split(/\r?\n/).map(line => JSON.parse(line))
  .find(row => row.executable && row.target.name === 'thendock')?.executable;
assert(exe, 'No thendock binary in build output');

function sessionHeaders(origin) {
  return {
    Authorization: `Bearer ${launchSession.bearer_token}`,
    Origin: origin,
    'x-thendock-csrf': launchSession.csrf_token,
  };
}

const report = {
  revision,
  feature: 'privacy',
  synthetic: true,
  status: 'FAIL',
  steps: [],
};

function cli(...args) {
  const result = JSON.parse(execFileSync(exe, [...args, '--json'], { ...options, env }));
  report.steps.push({ command: args[0], exit: 0 });
  return result;
}

function seed() {
  const time = new Date(Date.now() - 60000).toISOString();
  const observation = {
    id: 'obs-privacy-history',
    device_id: 'synthetic',
    source: { kind: 'editor', adapter: 'fixture' },
    object_id: 'fixture-privacy-history',
    observed_at: time,
    recorded_at: time,
    title: 'Quartz privacy history',
    app: 'Editor0',
    project: 'sample',
    payload: {},
    capabilities: {
      record: 'supported',
      search: 'supported',
      reopen: 'unsupported',
      locate: 'unsupported',
    },
  };
  const scene = path.join(scratch, 'scene.json');
  fs.writeFileSync(scene, JSON.stringify({
    schema_version: 1,
    observations: [observation],
    snapshots: [],
    visual_evidence: [],
    gaps: [],
  }));
  assert.equal(cli('import', scene).observations_inserted, 1);
  cli('grant', '--bootstrap-admin', '--agent-id', 'verify', '--permission', 'manage,search_metadata');
}

function assertOwnedLoopback(child, origin) {
  const url = new URL(origin);
  assert.match(url.origin, /^http:\/\/127\.0\.0\.1:\d+$/);
  assert.equal(url.username, '');
  assert.equal(url.password, '');
  assert.equal(url.pathname, '/');
  assert.equal(url.search, '');
  assert.equal(url.hash, '');
  const sockets = execFileSync('netstat.exe', ['-ano', '-p', 'tcp'], options);
  assert(sockets.split(/\r?\n/).some(line => {
    const fields = line.trim().split(/\s+/);
    return fields[1] === url.host && fields.at(-1) === String(child.pid);
  }), 'Listener not owned by the isolated child');
}

async function waitForUi(child) {
  for (let attempt = 0; attempt < 150; attempt++) {
    assert.equal(child.exitCode, null, 'UI exited before readiness');
    if (fs.existsSync(ready) && fs.statSync(ready).size) {
      const origin = fs.readFileSync(ready, 'utf8').trim();
      assertOwnedLoopback(child, origin);
      const anonymous = await fetch(`${origin}/healthz`, {
        redirect: 'error',
        headers: { Origin: origin },
        signal: AbortSignal.timeout(5000),
      });
      assert.equal(anonymous.status, 401);
      assert.equal((await anonymous.json()).error.code, 'session_required');
      const response = await fetch(`${origin}/healthz`, {
        redirect: 'error',
        headers: sessionHeaders(origin),
        signal: AbortSignal.timeout(5000),
      });
      assert(response.ok);
      const health = await response.json();
      assert.equal(health.runtime.status, 'stopped');
      assert.equal(health.metadata.records.observations, 1);
      report.steps.push({
        doctor: 'ok',
        runtime: health.runtime.status,
        anonymousHealthStatus: anonymous.status,
      });
      return origin;
    }
    await delay(100);
  }
  throw new Error('UI did not become ready');
}

async function sessionFromApi(origin) {
  const response = await fetch(`${origin}/api/session`, {
    headers: sessionHeaders(origin),
    signal: AbortSignal.timeout(5000),
  });
  assert(response.ok);
  return response.json();
}

async function waitForTray(page, predicate) {
  for (let attempt = 0; attempt < 100; attempt++) {
    const tray = await page.evaluate(async () => {
      const response = await fetch('/api/session');
      if (!response.ok) return null;
      return (await response.json()).tray;
    });
    if (tray && predicate(tray)) return;
    await delay(100);
  }
  throw new Error('Tray state did not converge');
}

async function captureEvidence(page, name) {
  const png = path.join(proof, `${name}.png`);
  const aria = path.join(proof, `${name}.txt`);
  await page.screenshot({ path: png });
  fs.writeFileSync(aria, await page.locator('body').ariaSnapshot());
  assert(fs.statSync(png).size > 0);
  assert(fs.statSync(aria).size > 0);
}

async function closeChild(child, origin) {
  if (!child || child.exitCode !== null || child.signalCode) return;
  const exited = once(child, 'exit');
  if (!origin) {
    child.kill();
    await exited;
    return;
  }
  const response = await fetch(`${origin}/api/window/close`, {
    method: 'POST',
    headers: { ...sessionHeaders(origin), 'content-type': 'application/json' },
    body: '{}',
    signal: AbortSignal.timeout(5000),
  });
  assert(response.ok, 'UI close endpoint failed');
  if (child.exitCode !== null || child.signalCode) return;
  await Promise.race([
    exited,
    delay(10000, undefined, { ref: false }).then(() => {
      throw new Error('Owned UI child did not exit after close');
    }),
  ]);
}

async function drive(page, origin) {
  page.setDefaultTimeout(10000);
  await page.route('**/*', route => new URL(route.request().url()).origin === origin
    ? route.continue() : route.abort());
  await page.goto(origin);
  await page.locator('#consent-panel').waitFor({ state: 'visible' });
  assert.equal(await page.locator('#tray-pause').isDisabled(), true);
  let session = await sessionFromApi(origin);
  assert.equal(session.tray.consent, 'undecided');
  assert.equal(session.tray.paused, true);
  await captureEvidence(page, 'undecided-desktop');

  await page.setViewportSize({ width: 390, height: 844 });
  await page.locator('#consent-panel').scrollIntoViewIfNeeded();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await captureEvidence(page, 'undecided-mobile');
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.evaluate(() => scrollTo(0, 0));

  await page.locator('#consent-decline').click();
  await waitForTray(page, tray => tray.consent === 'denied' && tray.paused === true);
  await page.locator('#consent-panel').waitFor({ state: 'visible' });
  assert.equal(await page.locator('#tray-pause').isDisabled(), true);
  assert.equal(await page.locator('#consent-decline').isDisabled(), true);
  session = await sessionFromApi(origin);
  assert.equal(session.stats.observations, 1);
  assert.equal(session.stats.visual_evidence, 0);
  const history = await page.evaluate(async () => {
    const response = await fetch('/api/quick-search?q=Quartz&limit=20');
    if (!response.ok) throw new Error('history search failed');
    return response.json();
  });
  assert.equal(history.observations.length, 1);
  await captureEvidence(page, 'denied-desktop');
  report.steps.push({ action: 'decline', historyVisible: true, newEvidence: 0 });

  await page.locator('#consent-grant').click();
  await page.locator('#consent-panel').waitFor({ state: 'hidden' });
  await waitForTray(page, tray => tray.consent === 'granted' && tray.paused === false);
  assert.equal(await page.locator('#tray-pause').isEnabled(), true);
  const healthResponse = await fetch(`${origin}/healthz`, {
    headers: sessionHeaders(origin),
    signal: AbortSignal.timeout(5000),
  });
  assert(healthResponse.ok);
  const health = await healthResponse.json();
  assert.equal(health.runtime.status, 'stopped');
  assert.equal(health.runtime.activity.live, false);
  assert.equal(health.runtime.capture.live, false);
  assert.equal(health.metadata.records.visual_evidence, 0);
  report.steps.push({ action: 'grant-no-runtime', runtime: 'stopped', captureLive: false });

  await page.locator('#tray-pause').click();
  await waitForTray(page, tray => tray.paused === true);
  await captureEvidence(page, 'paused-desktop');
  await page.locator('#tray-pause').click();
  await waitForTray(page, tray => tray.paused === false);
  session = await sessionFromApi(origin);
  assert.equal(session.stats.visual_evidence, 0);
  report.steps.push({ action: 'pause-resume-no-runtime', visualEvidence: 0 });
}

async function run() {
  let child;
  let browser;
  let origin;
  fs.mkdirSync(proof, { recursive: true });
  fs.mkdirSync(scratch, { recursive: true });
  console.log(proof);
  try {
    seed();
    const before = cli('stats');
    child = spawn(exe, [
      'ui', '--session-stdin', '--agent-id', 'verify', '--no-runtime', '--bind', '127.0.0.1:0',
      '--ready-file', ready, '--duration', '90',
    ], { cwd: root, env, windowsHide: true, stdio: ['pipe', 'ignore', 'ignore'] });
    await once(child, 'spawn');
    child.stdin.on('error', () => {});
    child.stdin.end(`${JSON.stringify(launchSession)}\n`, 'utf8');
    origin = await waitForUi(child);
    browser = await chromium.launch({ channel: 'msedge', headless: true });
    const context = await browser.newContext({
      viewport: { width: 1280, height: 800 },
      extraHTTPHeaders: sessionHeaders(origin),
    });
    const page = await context.newPage();
    await drive(page, origin);
    assert.deepEqual(cli('stats'), before);
    report.steps.push({ unchanged: before });
  } finally {
    try {
      await browser?.close();
    } finally {
      try {
        await closeChild(child, origin);
      } catch (error) {
        if (child?.pid && child.exitCode === null && !child.signalCode) {
          const exited = once(child, 'exit');
          child.kill();
          await exited;
        }
        throw error;
      } finally {
        const tmp = fs.realpathSync(path.join(root, 'tmp'));
        assert.equal(path.dirname(tmp), fs.realpathSync(root));
        assert.equal(fs.realpathSync(scratch), path.join(tmp, `verify-${id}`));
        await fs.promises.rm(scratch, { recursive: true, maxRetries: 4 });
        report.cleaned = !fs.existsSync(scratch);
      }
    }
  }
  assert(report.cleaned);
  for (const name of ['undecided-desktop', 'undecided-mobile', 'denied-desktop', 'paused-desktop']) {
    for (const ext of ['png', 'txt']) {
      assert(fs.statSync(path.join(proof, `${name}.${ext}`)).size > 0);
    }
  }
  report.status = 'PASS';
}

run().catch(error => {
  console.error(error.message);
  process.exitCode = 1;
}).finally(() => {
  fs.writeFileSync(path.join(proof, 'report.json'), JSON.stringify(report, null, 2));
  console.log(report.status);
});
