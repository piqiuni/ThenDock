const assert = require('node:assert/strict');
const { execFileSync, spawn } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs');
const path = require('node:path');
const { randomUUID } = require('node:crypto');
const { setTimeout: delay } = require('node:timers/promises');

const root = path.resolve(__dirname, '../../../..');
const { chromium } = require(path.join(root, 'artifacts/verify-tools/node_modules/playwright-core'));
const id = randomUUID();
const proof = path.join(root, 'artifacts/verification', id);
const scratch = path.join(root, 'tmp', `verify-${id}`);
const ready = path.join(scratch, 'ready.txt');
const data = path.join(scratch, 'data');
const env = { ...process.env };
for (const key of Object.keys(env)) if (/^THENDOCK_/i.test(key)) delete env[key];
Object.assign(env, { THENDOCK_DATA_DIR: data, THENDOCK_PASSPHRASE: randomUUID(),
  THENDOCK_TEST_FAST_KDF: '1' });
const options = { cwd: root, windowsHide: true, encoding: 'utf8', timeout: 30000 };
const revision = execFileSync('git', ['rev-parse', 'HEAD'], options).trim();
const build = execFileSync('cargo', ['build', '--locked', '--bin', 'thendock',
  '--message-format=json'], { ...options, timeout: 600000, maxBuffer: 16 * 1024 ** 2 });
const exe = build.trim().split(/\r?\n/).map(line => JSON.parse(line))
  .find(row => row.executable && row.target.name === 'thendock')?.executable;
assert(exe, 'No thendock binary in build output');
const report = { revision, feature: 'search', synthetic: true, status: 'FAIL', steps: [] };

function cli(...args) {
  const result = JSON.parse(execFileSync(exe, [...args, '--json'], { ...options, env }));
  report.steps.push({ command: args[0], exit: 0 });
  return result;
}

function seed() {
  const observations = ['Quartz plan', 'Cobalt notes'].map((title, i) => {
    const time = new Date(Date.now() - (i + 1) * 60000).toISOString();
    return { id: `obs-${i}`, device_id: 'synthetic', source: { kind: 'editor', adapter: 'fixture' },
      object_id: `fixture-${i}`, observed_at: time, recorded_at: time, title,
      app: `Editor${i}`, project: 'sample', payload: {},
      capabilities: { record: 'supported', search: 'supported', reopen: 'unsupported', locate: 'unsupported' } };
  });
  const scene = path.join(scratch, 'scene.json');
  fs.writeFileSync(scene, JSON.stringify({ schema_version: 1, observations,
    snapshots: [], visual_evidence: [], gaps: [] }));
  assert.equal(cli('import', scene).observations_inserted, 2);
  cli('grant', '--bootstrap-admin', '--agent-id', 'verify', '--permission', 'manage,search_metadata');
}

async function doctor(child) {
  for (let i = 0; i < 150; i++) {
    assert.equal(child.exitCode, null, 'UI exited before ready');
    if (fs.existsSync(ready) && fs.statSync(ready).size) break;
    await delay(100);
  }
  const url = new URL(fs.readFileSync(ready, 'utf8').trim());
  assert.match(url.origin, /^http:\/\/127\.0\.0\.1:\d+$/);
  const sockets = execFileSync('netstat.exe', ['-ano', '-p', 'tcp'], options);
  assert(sockets.split(/\r?\n/).some(line => {
    const fields = line.trim().split(/\s+/);
    return fields[1] === url.host && fields.at(-1) === String(child.pid);
  }), 'Listener not owned by our child');
  const response = await fetch(`${url.origin}/healthz`, { redirect: 'error', signal: AbortSignal.timeout(5000) });
  assert(response.ok);
  const health = await response.json();
  assert.equal(health.status, 'ok');
  assert.equal(health.metadata.schema_version, 2);
  assert.equal(health.metadata.records.observations, 2);
  assert.equal(health.runtime.status, 'stopped');
  report.steps.push({ doctor: 'ok', schema: 2, runtime: health.runtime.status });
  return url.origin;
}

async function drive(page, origin) {
  page.setDefaultTimeout(10000);
  await page.route('**/*', route => new URL(route.request().url()).origin === origin
    ? route.continue() : route.abort());
  await page.goto(origin);
  const box = page.locator('#search-input');
  await page.locator('.timeline-event[data-id="obs-0"]').waitFor();
  const hits = page.locator('.search-hit');
  for (const [term, expected] of [['Quartz', ['Quartz plan']], ['MissingXYZ', []]]) {
    await box.fill(term);
    await box.press('Enter');
    await page.locator('#timeline-summary').filter({ hasText: term }).waitFor();
    assert.deepEqual(await hits.locator('strong').allTextContents(), expected);
    if (!expected.length) await page.locator('#timeline-grid .empty-timeline').waitFor();
    report.steps.push({ action: 'Enter', term, titles: expected });
    await page.screenshot({ path: path.join(proof, `${term}.png`) });
    fs.writeFileSync(path.join(proof, `${term}.txt`), await page.locator('body').ariaSnapshot());
  }
  await box.press('Escape');
  await page.locator('.timeline-event[data-id="obs-0"]').waitFor();
  assert.equal(await box.inputValue(), '');
  report.steps.push({ action: 'Escape', timeline: true });
}

async function run() {
  let child, browser;
  fs.mkdirSync(proof, { recursive: true });
  fs.mkdirSync(scratch, { recursive: true });
  console.log(proof);
  try {
    seed();
    const before = cli('stats');
    child = spawn(exe, ['ui', '--agent-id', 'verify', '--no-runtime', '--bind', '127.0.0.1:0',
      '--ready-file', ready, '--duration', '90'], { cwd: root, env, windowsHide: true, stdio: 'ignore' });
    await once(child, 'spawn');
    const origin = await doctor(child);
    browser = await chromium.launch({ channel: 'msedge', headless: true });
    await drive(await browser.newPage(), origin);
    assert.deepEqual(cli('stats'), before);
    report.steps.push({ unchanged: before });
  } finally {
    try {
      await browser?.close();
    } finally {
      if (child?.pid && child.exitCode === null && !child.signalCode) {
        const exited = once(child, 'exit');
        child.kill();
        await exited;
      }
      const tmp = fs.realpathSync(path.join(root, 'tmp'));
      assert.equal(path.dirname(tmp), fs.realpathSync(root));
      assert.equal(fs.realpathSync(scratch), path.join(tmp, `verify-${id}`));
      await fs.promises.rm(scratch, { recursive: true, maxRetries: 4 });
      report.cleaned = !fs.existsSync(scratch);
    }
  }
  assert(report.cleaned);
  for (const name of ['Quartz', 'MissingXYZ']) {
    for (const ext of ['png', 'txt']) assert(fs.statSync(path.join(proof, `${name}.${ext}`)).size);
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
