'use strict';

const zlib = require('node:zlib');
const { assert, runJourney } = require('../lib/harness.cjs');
const { LIGHT_BACKGROUND, waitForTheme } = require('./settings-support.cjs');

const RED_RGB = [220, 20, 40];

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
    rows[row] = 0;
    for (let x = 0; x < width; x += 1) {
      rows[row + 1 + x * 3] = RED_RGB[0];
      rows[row + 2 + x * 3] = RED_RGB[1];
      rows[row + 3 + x * 3] = RED_RGB[2];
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

function pathIs(request, expected, method = 'GET') {
  try {
    return new URL(request.url()).pathname === expected && request.method() === method;
  } catch {
    return false;
  }
}

async function runNativeShell(argv) {
  return runJourney({
    feature: 'native-shell',
    argv,
    expectedObservationCount: 1,
    requiredEvidence: ['NativeShell.png', 'NativeShell.txt'],
    nativeBridge: true,
    seed: async ({ cli, putBlob, writeScratchJson, recordStep }) => {
      const observedAt = '2026-12-18T00:02:00Z';
      const scene = {
        schema_version: 1,
        observations: [{
          id: 'native-obs',
          device_id: 'synthetic-native-device',
          source: { kind: 'editor', adapter: 'fixture-writer' },
          object_id: 'native-object',
          observed_at: observedAt,
          recorded_at: observedAt,
          capabilities: {
            record: 'supported', search: 'supported', reopen: 'supported', locate: 'supported'
          },
          title: 'Native shell synthetic observation',
          app: 'Synthetic Writer',
          project: 'Native Bridge',
          uri: 'synthetic://native/sample.txt',
          searchable_text: 'native shell synthetic text',
          payload: {},
          restore: null,
          version: null,
          git: null
        }],
        snapshots: [],
        visual_evidence: [{
          id: 'native-shot',
          device_id: 'synthetic-native-device',
          display_id: 'synthetic-display',
          captured_at: observedAt,
          recorded_at: observedAt,
          blob_id: 'native-red',
          content_hash: 'sha256:native-shell-synthetic',
          width: 2,
          height: 2,
          mime_type: 'image/png',
          duplicate_of: null,
          ocr_text: 'NATIVE_SHELL_VISUAL',
          related_observation_ids: ['native-obs']
        }],
        gaps: []
      };
      putBlob('native-red', redPng());
      const scenePath = writeScratchJson('native-shell-scene.json', scene);
      const imported = cli('import', scenePath);
      assert.equal(imported.observations_inserted, 1);
      assert.equal(imported.visual_evidence_inserted, 1);
      cli('grant', '--bootstrap-admin', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata,read_screenshot');
      recordStep('seed.native_shell', 'PASS', {
        observations: 1,
        visual_evidence: 1,
        synthetic: true
      });
    },
    drive: async ({
      page, origin, savePageEvidence, recordStep, nativeSessionCredentials
    }) => {
      page.setDefaultTimeout(12000);
      const credentials = nativeSessionCredentials();
      assert.match(credentials.bearer_token, /^[0-9a-f]{64}$/);
      assert.match(credentials.csrf_token, /^[0-9a-f]{64}$/);

      const sessionRequestPromise = page.waitForRequest(request =>
        pathIs(request, '/api/session'));
      const timelineRequestPromise = page.waitForRequest(request =>
        pathIs(request, '/api/timeline'));
      await page.goto(origin);
      const [sessionRequest, timelineRequest] = await Promise.all([
        sessionRequestPromise, timelineRequestPromise
      ]);
      const [sessionHeaders, timelineHeaders] = await Promise.all([
        sessionRequest.allHeaders(), timelineRequest.allHeaders()
      ]);
      assert.equal(sessionHeaders.authorization, `Bearer ${credentials.bearer_token}`);
      assert.equal(sessionHeaders['x-thendock-csrf'], credentials.csrf_token);
      assert.equal(timelineHeaders.authorization, `Bearer ${credentials.bearer_token}`);
      assert.equal(timelineHeaders['x-thendock-csrf'], credentials.csrf_token);
      for (const request of [sessionRequest, timelineRequest]) {
        assert.equal(request.url().includes(credentials.bearer_token), false);
        assert.equal(request.url().includes(credentials.csrf_token), false);
      }
      await page.locator('.timeline-event[data-id="native-shot"]').waitFor();
      const bridge = await page.evaluate(() => {
        const descriptor = Object.getOwnPropertyDescriptor(window, '__THENDOCK_SESSION__');
        return {
          frozen: Object.isFrozen(window.__THENDOCK_SESSION__),
          writable: descriptor.writable,
          configurable: descriptor.configurable,
          desktop: window.__THENDOCK_DESKTOP__?.mode
        };
      });
      assert.deepEqual(bridge, {
        frozen: true, writable: false, configurable: false, desktop: 'webview'
      });
      recordStep('native.headers', 'PASS', {
        api_requests: 2,
        bearer_present: true,
        csrf_present: true,
        credentials_in_url: false,
        bridge_read_only: true
      });

      const contentPromise = page.waitForResponse(response =>
        pathIs(response.request(), '/api/evidence/native-shot/content'));
      await page.click('.timeline-event[data-id="native-shot"]');
      const content = await contentPromise;
      assert.equal(content.status(), 200);
      const contentHeaders = await content.request().allHeaders();
      assert.equal(contentHeaders.authorization, `Bearer ${credentials.bearer_token}`);
      await page.locator('#evidence-image').waitFor({ state: 'visible' });
      const visual = await page.locator('#evidence-image').evaluate(async image => {
        await image.decode();
        const canvas = document.createElement('canvas');
        canvas.width = image.naturalWidth;
        canvas.height = image.naturalHeight;
        const context = canvas.getContext('2d');
        context.drawImage(image, 0, 0);
        return {
          blob: image.src.startsWith('blob:'),
          pixel: Array.from(context.getImageData(0, 0, 1, 1).data)
        };
      });
      assert.equal(visual.blob, true);
      assert.deepEqual(visual.pixel, [...RED_RGB, 255]);
      await page.click('.timeline-event[data-id="native-obs"]');
      await page.locator('#visual-empty').waitFor({ state: 'visible' });
      const revoked = await page.evaluate(() => ({
        imageSource: document.getElementById('evidence-image').getAttribute('src'),
        revoked: window.__nativeRevokedObjectUrls.length
      }));
      assert.equal(revoked.imageSource, null);
      assert(revoked.revoked >= 1, 'native evidence blob URL was not revoked');
      recordStep('native.evidence_blob', 'PASS', {
        authenticated_fetch: true,
        blob_rendered: true,
        pixel_rgb: RED_RGB,
        cleared_on_selection_change: true,
        object_url_revoked: true
      });

      const themePromise = page.waitForResponse(response =>
        pathIs(response.request(), '/api/theme', 'POST'));
      await page.click('[data-theme-choice="light"]');
      const themeResponse = await themePromise;
      assert.equal(themeResponse.status(), 200);
      assert.equal((await themeResponse.json()).theme, 'light');
      await waitForTheme(page, 'light', LIGHT_BACKGROUND);
      await page.waitForFunction(() => window.__nativeIpcMessages.includes('theme:light'));
      await savePageEvidence('NativeShell', page);

      await page.click('#close-window');
      await page.waitForFunction(() => window.__nativeIpcMessages.includes('close-window'));
      const nativeState = await page.evaluate(() => ({
        messages: window.__nativeIpcMessages,
        closeDisabled: document.getElementById('close-window').disabled
      }));
      assert(nativeState.messages.includes('theme:light'));
      assert(nativeState.messages.includes('close-window'));
      assert.equal(nativeState.closeDisabled, true);
      assert.equal(JSON.stringify(nativeState.messages).includes(credentials.bearer_token), false);
      assert.equal(JSON.stringify(nativeState.messages).includes(credentials.csrf_token), false);
      recordStep('native.theme_and_close_ipc', 'PASS', {
        theme_messages: nativeState.messages.filter(message => message.startsWith('theme:')),
        close_message: true,
        close_button_disabled: true,
        credentials_in_ipc: false
      });
    }
  });
}

if (require.main === module) {
  runNativeShell(process.argv.slice(2)).then(exitCode => {
    process.exitCode = exitCode;
  }).catch(() => {
    console.error('FAIL');
    process.exitCode = 1;
  });
}

module.exports = { runNativeShell };
