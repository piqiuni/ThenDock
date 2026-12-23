'use strict';

const zlib = require('node:zlib');
const { assert, runJourney } = require('../lib/harness.cjs');

function crc32(bytes) {
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit += 1) {
      crc = (crc >>> 1) ^ ((crc & 1) ? 0xedb88320 : 0);
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const name = Buffer.from(type, 'ascii');
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length);
  const checksum = Buffer.alloc(4);
  checksum.writeUInt32BE(crc32(Buffer.concat([name, data])));
  return Buffer.concat([length, name, data, checksum]);
}

function redPng() {
  const width = 2;
  const height = 2;
  const stride = 1 + width * 3;
  const rows = Buffer.alloc(stride * height);
  for (let y = 0; y < height; y += 1) {
    const row = y * stride;
    for (let x = 0; x < width; x += 1) {
      rows[row + 1 + x * 3] = 220;
      rows[row + 2 + x * 3] = 20;
      rows[row + 3 + x * 3] = 40;
    }
  }
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8;
  header[9] = 2;
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    pngChunk('IHDR', header),
    pngChunk('IDAT', zlib.deflateSync(rows)),
    pngChunk('IEND', Buffer.alloc(0))
  ]);
}

function isPath(request, expected, method = 'GET') {
  try {
    return new URL(request.url()).pathname === expected && request.method() === method;
  } catch {
    return false;
  }
}

function switchFor(page, module) {
  return page.locator(`.module-row[data-module="${module}"] .module-switch`);
}

async function runModulesQuickSearch(argv) {
  return runJourney({
    feature: 'modules-quick-search',
    argv,
    expectedObservationCount: 1,
    requiredEvidence: [
      'ModulesPanel.png', 'ModulesPanel.txt',
      'QuickOverlay.png', 'QuickOverlay.txt'
    ],
    nativeBridge: true,
    seed: async ({ cli, putBlob, writeScratchJson, recordStep }) => {
      const observedAt = '2026-12-18T00:06:00Z';
      const scene = {
        schema_version: 1,
        observations: [{
          id: 'obs-quick',
          device_id: 'synthetic-modules-device',
          source: { kind: 'editor', adapter: 'fixture-writer' },
          object_id: 'object-quick',
          observed_at: observedAt,
          recorded_at: observedAt,
          capabilities: {
            record: 'supported', search: 'supported', reopen: 'supported', locate: 'supported'
          },
          title: '合成快捷发布清单',
          app: 'Synthetic Writer',
          project: 'Modules Quick',
          uri: 'synthetic://quick/Q4-发布.md',
          searchable_text: 'SYNTH_QUICK_TOKEN ERR_42: [快捷] 超时!',
          payload: {},
          restore: null,
          version: null,
          git: null
        }],
        snapshots: [],
        visual_evidence: [{
          id: 'shot-quick',
          device_id: 'synthetic-modules-device',
          display_id: 'quick-display',
          captured_at: observedAt,
          recorded_at: observedAt,
          blob_id: 'quick-red',
          content_hash: 'sha256:modules-quick-synthetic',
          width: 2,
          height: 2,
          mime_type: 'image/png',
          duplicate_of: null,
          ocr_text: 'SYNTH_QUICK_VISUAL',
          related_observation_ids: ['obs-quick']
        }],
        gaps: []
      };
      putBlob('quick-red', redPng());
      const scenePath = writeScratchJson('modules-quick-scene.json', scene);
      const imported = cli('import', scenePath);
      assert.equal(imported.observations_inserted, 1);
      assert.equal(imported.visual_evidence_inserted, 1);
      cli('grant', '--bootstrap-admin', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata,read_screenshot,read_file_content,read_conversation_content');
      recordStep('seed.modules_quick', 'PASS', {
        observations: 1,
        visual_evidence: 1,
        synthetic: true
      });
    },
    drive: async ({ page, origin, savePageEvidence, recordStep }) => {
      page.setDefaultTimeout(12000);
      await page.goto(origin);
      await page.locator('.timeline-event[data-id="obs-quick"]').waitFor();

      const modulesReady = Promise.all([
        page.waitForResponse(response => isPath(response.request(), '/api/modules')),
        page.waitForResponse(response => isPath(response.request(), '/api/resources'))
      ]);
      await page.click('#open-modules');
      const [modulesResponse, resourcesResponse] = await modulesReady;
      assert.equal(modulesResponse.status(), 200);
      assert.equal(resourcesResponse.status(), 200);
      const normalPanel = await modulesResponse.json();
      assert.equal(normalPanel.modules.length, 8);
      await page.locator('#modules-panel').waitFor({ state: 'visible' });
      assert.equal(await page.locator('.module-row').count(), 8);
      assert.equal(await switchFor(page, 'activity').getAttribute('aria-checked'), 'true');
      assert.equal(await switchFor(page, 'screen_capture').getAttribute('aria-checked'), 'true');
      assert.equal(await switchFor(page, 'ocr').getAttribute('aria-checked'), 'false');

      const toggleResponse = page.waitForResponse(response =>
        isPath(response.request(), '/api/modules/toggle', 'POST'));
      await switchFor(page, 'activity').click();
      const disabledPanel = await (await toggleResponse).json();
      assert.equal(disabledPanel.state.configured_modules.includes('activity'), false);
      assert.equal(disabledPanel.state.effective_modules.includes('screen_capture'), false);
      await page.waitForFunction(() =>
        document.querySelector('.module-row[data-module="screen_capture"] .module-reason')
          ?.textContent.includes('依赖模块未生效'));
      assert.equal(await switchFor(page, 'activity').getAttribute('aria-checked'), 'false');
      assert.equal(await switchFor(page, 'screen_capture').getAttribute('aria-checked'), 'true');
      await savePageEvidence('ModulesPanel', page);
      recordStep('modules.dependency', 'PASS', {
        modules: 8,
        activity_disabled: true,
        screen_capture_config_kept: true,
        screen_capture_effectively_blocked: true
      });

      const resetResponse = page.waitForResponse(response =>
        isPath(response.request(), '/api/modules/reset', 'POST'));
      await page.click('#reset-modules');
      const resetPanel = await (await resetResponse).json();
      assert.equal(resetPanel.state.fail_closed, false);
      assert.equal(resetPanel.state.effective_modules.includes('activity'), true);
      assert.equal(resetPanel.state.effective_modules.includes('screen_capture'), true);
      await page.waitForFunction(() =>
        document.querySelector('.module-row[data-module="activity"] .module-switch')
          ?.getAttribute('aria-checked') === 'true');
      assert.equal(await switchFor(page, 'activity').getAttribute('aria-checked'), 'true');

      let failOnce = true;
      await page.route('**/api/modules', async route => {
        if (failOnce && route.request().method() === 'GET') {
          failOnce = false;
          const failed = {
            state: {
              ...normalPanel.state,
              configured_modules: [],
              effective_modules: [],
              fail_closed: true,
              triggers: ['battery']
            },
            modules: normalPanel.modules.map(item => ({
              module: item.module,
              allowed: false,
              reasons: [{ kind: 'configuration_unavailable' }]
            }))
          };
          await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(failed) });
        } else {
          await route.continue();
        }
      });
      const failedRefresh = page.waitForResponse(response =>
        isPath(response.request(), '/api/modules'));
      await page.click('#refresh-modules');
      await failedRefresh;
      await page.locator('#modules-fail-closed').waitFor({ state: 'visible' });
      assert.equal(await page.locator('.module-switch:enabled').count(), 0);
      await page.unroute('**/api/modules');
      const recoveredReset = page.waitForResponse(response =>
        isPath(response.request(), '/api/modules/reset', 'POST'));
      await page.click('#reset-modules');
      await recoveredReset;
      await page.locator('#modules-fail-closed').waitFor({ state: 'hidden' });
      recordStep('modules.fail_closed_reset', 'PASS', {
        banner_visible: true,
        switches_disabled: 8,
        explicit_reset_recovered: true
      });
      await page.click('#close-modules');

      await page.evaluate(() => {
        window.dispatchEvent(new CustomEvent('thendock:navigate', {
          detail: { kind: 'observation', observation_id: 'obs-quick' }
        }));
      });
      await page.locator('.timeline-event.selected[data-id="obs-quick"]').waitFor();
      assert.equal(await page.locator('#inspector-title').textContent(), '合成快捷发布清单');
      const evidenceNavigation = page.waitForResponse(response =>
        isPath(response.request(), '/api/evidence/shot-quick/content'));
      await page.evaluate(() => {
        window.dispatchEvent(new CustomEvent('thendock:navigate', {
          detail: { kind: 'visual_evidence', evidence_id: 'shot-quick' }
        }));
      });
      assert.equal((await evidenceNavigation).status(), 200);
      await page.locator('#evidence-image').waitFor({ state: 'visible' });
      recordStep('quick.main_navigation', 'PASS', {
        observation_selected: true,
        visual_evidence_selected: true
      });

      const overlayResponse = page.waitForResponse(response => response.url().includes('/api/quick-search?'));
      await page.goto(`${origin}/quick-search.html`);
      const overlayInput = page.locator('#quick-input');
      await overlayInput.waitFor();
      await overlayInput.fill('SYNTH_QUICK');
      assert.equal((await overlayResponse).status(), 200);
      await page.locator('.quick-hit').first().waitFor();
      assert.equal(await page.locator('.quick-hit').count(), 2);
      const firstSelected = await page.locator('.quick-hit[aria-selected="true"]').getAttribute('id');
      await overlayInput.press('ArrowDown');
      const secondSelected = await page.locator('.quick-hit[aria-selected="true"]').getAttribute('id');
      assert.notEqual(firstSelected, secondSelected);
      await overlayInput.press('ArrowUp');
      assert.equal(await page.locator('.quick-hit[aria-selected="true"]').getAttribute('id'), firstSelected);
      await savePageEvidence('QuickOverlay', page);
      await overlayInput.press('Enter');
      await page.waitForFunction(() => window.__nativeIpcMessages.length > 0);
      const targetMessages = await page.evaluate(() => window.__nativeIpcMessages.slice());
      const selectedTarget = JSON.parse(targetMessages[0]);
      assert(['observation', 'visual_evidence'].includes(selectedTarget.kind));
      assert(targetMessages[0].includes(selectedTarget.observation_id || selectedTarget.evidence_id));
      assert.equal(targetMessages[0].includes('bearer_token'), false);
      await overlayInput.press('Escape');
      assert((await page.evaluate(() => window.__nativeIpcMessages)).includes('close-quick-search'));
      recordStep('quick.overlay_keyboard', 'PASS', {
        results: 2,
        arrow_navigation: true,
        enter_emits_target: true,
        escape_emits_close: true,
        credentials_in_ipc: false
      });
    }
  });
}

if (require.main === module) {
  runModulesQuickSearch(process.argv.slice(2)).then(exitCode => {
    process.exitCode = exitCode;
  }).catch(() => {
    console.error('FAIL');
    process.exitCode = 1;
  });
}

module.exports = { runModulesQuickSearch };
