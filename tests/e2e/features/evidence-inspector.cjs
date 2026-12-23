'use strict';

const zlib = require('node:zlib');
const { assert, delay, runJourney } = require('../lib/harness.cjs');

const DAY = '2026-12-18';
const DAY_END = '2026-12-19T00:00:00Z';
const DEVICE = 'synthetic-evidence-device-54';
const RED_RGB = [220, 20, 40];
const BLUE_RGB = [20, 80, 220];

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

function solidPng(rgb, width = 16, height = 10) {
  const stride = 1 + width * 3;
  const rows = Buffer.alloc(stride * height);
  for (let y = 0; y < height; y += 1) {
    const row = y * stride;
    rows[row] = 0;
    for (let x = 0; x < width; x += 1) {
      rows[row + 1 + x * 3] = rgb[0];
      rows[row + 2 + x * 3] = rgb[1];
      rows[row + 3 + x * 3] = rgb[2];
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

const RED_PNG = solidPng(RED_RGB);
const BLUE_PNG = solidPng(BLUE_RGB);

function visual(id, capturedAt, blob, ocrText, width, height) {
  return {
    id,
    device_id: DEVICE,
    display_id: `display-${id}`,
    captured_at: capturedAt,
    recorded_at: capturedAt,
    blob_id: blob,
    content_hash: `sha256:${id}-synthetic`,
    width,
    height,
    mime_type: 'image/png',
    duplicate_of: null,
    ocr_text: ocrText,
    related_observation_ids: ['obs-inspector']
  };
}

function pathIs(request, pathname) {
  try {
    return new URL(request.url()).pathname === pathname;
  } catch {
    return false;
  }
}

async function selectEvidence(page, id) {
  const detailPromise = page.waitForResponse(response =>
    pathIs(response.request(), `/api/evidence/${id}`));
  const contentPromise = page.waitForResponse(response =>
    pathIs(response.request(), `/api/evidence/${id}/content`));
  await page.click(`.timeline-event[data-id="${id}"]`);
  const detailResponse = await detailPromise;
  const contentResponse = await contentPromise;
  assert.equal(detailResponse.status(), 200, `detail status for ${id}`);
  assert.equal(contentResponse.status(), 200, `content status for ${id}`);
  return {
    detail: await detailResponse.json(),
    bytes: Buffer.from(await contentResponse.body())
  };
}

async function imageState(page) {
  return page.evaluate(async () => {
    const image = document.getElementById('evidence-image');
    const stage = document.querySelector('.visual-stage');
    if (!image.hidden) await image.decode();
    const rect = image.getBoundingClientRect();
    let pixel = null;
    if (!image.hidden) {
      const canvas = document.createElement('canvas');
      canvas.width = image.naturalWidth;
      canvas.height = image.naturalHeight;
      const context = canvas.getContext('2d');
      context.drawImage(image, 0, 0);
      pixel = Array.from(context.getImageData(0, 0, 1, 1).data);
    }
    return {
      naturalWidth: image.naturalWidth,
      naturalHeight: image.naturalHeight,
      renderedWidth: rect.width,
      hidden: image.hidden,
      source: image.getAttribute('src'),
      zoomLabel: document.getElementById('evidence-zoom-level').textContent,
      zoomOutDisabled: document.getElementById('evidence-zoom-out').disabled,
      zoomInDisabled: document.getElementById('evidence-zoom-in').disabled,
      zoomResetDisabled: document.getElementById('evidence-zoom-reset').disabled,
      stageClientWidth: stage.clientWidth,
      stageScrollWidth: stage.scrollWidth,
      stageScrollLeft: stage.scrollLeft,
      pixel
    };
  });
}

function assertSideBySide(layout) {
  assert(layout.visualRight <= layout.objectLeft + 2, 'evidence and observation panels are not side by side');
  assert(layout.verticalOverlap, 'evidence and observation panels do not share a row');
}

async function runEvidenceInspector(argv) {
  return runJourney({
    feature: 'evidence-inspector',
    argv,
    expectedObservationCount: 1,
    nativeBridge: true,
    expectedRecordCountDelta: { visual_evidence: -1 },
    requiredEvidence: [
      'InspectorRed100.png',
      'InspectorRed100.txt',
      'InspectorRedZoom200.png',
      'InspectorRedZoom200.txt',
      'InspectorBlue.png',
      'InspectorBlue.txt',
      'InspectorMissing.png',
      'InspectorMissing.txt',
      'InspectorPermissionDenied.png',
      'InspectorPermissionDenied.txt',
      'InspectorDeleted.png',
      'InspectorDeleted.txt'
    ],
    seed: async ({ cli, putBlob, writeScratchJson, recordStep }) => {
      const observedAt = '2026-12-18T00:04:00Z';
      const scene = {
        schema_version: 1,
        observations: [{
          id: 'obs-inspector',
          device_id: DEVICE,
          source: { kind: 'editor', adapter: 'fixture-writer' },
          object_id: 'document-inspector',
          observed_at: observedAt,
          recorded_at: observedAt,
          capabilities: {
            record: 'supported',
            search: 'supported',
            reopen: 'supported',
            locate: 'supported'
          },
          title: 'Synthetic evidence review',
          app: 'Synthetic Evidence Writer',
          project: 'Alpha Evidence',
          uri: 'synthetic://evidence/review.md',
          searchable_text: 'synthetic evidence inspector observation',
          payload: {},
          restore: null,
          version: null,
          git: null
        }],
        snapshots: [],
        visual_evidence: [
          visual(
            'ev-red', '2026-12-18T00:05:00Z', 'blob-inspector-red',
            'EVIDENCE_RED_MARKER_54', 16, 10
          ),
          visual(
            'ev-blue', '2026-12-18T00:06:00Z', 'blob-inspector-blue',
            'EVIDENCE_BLUE_MARKER_54', 16, 10
          ),
          visual(
            'ev-missing', '2026-12-18T00:07:00Z', 'blob-inspector-missing',
            'EVIDENCE_MISSING_MARKER_54', 16, 10
          )
        ],
        gaps: []
      };
      const scenePath = writeScratchJson('evidence-inspector-scene.json', scene);
      const imported = cli('import', scenePath);
      assert.equal(imported.observations_inserted, 1);
      assert.equal(imported.visual_evidence_inserted, 3);
      putBlob('blob-inspector-red', RED_PNG);
      putBlob('blob-inspector-blue', BLUE_PNG);
      cli('grant', '--bootstrap-admin', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata,read_screenshot,delete');
      recordStep('seed.evidence_inspector', 'PASS', {
        observations: 1,
        visual_evidence: 3,
        available_images: 2,
        intentionally_missing_images: 1,
        native_session_bridge: true
      });
    },
    drive: async ({ page, origin, cli, savePageEvidence, recordStep }) => {
      page.setDefaultTimeout(15000);
      await page.setViewportSize({ width: 1440, height: 960 });
      let contentRequests = 0;
      let deleteRequests = 0;
      page.on('request', request => {
        if (pathIs(request, '/api/delete')) deleteRequests += 1;
        if (pathIs(request, '/api/evidence/ev-red/content')
          || pathIs(request, '/api/evidence/ev-blue/content')
          || pathIs(request, '/api/evidence/ev-missing/content')) {
          contentRequests += 1;
        }
      });

      await page.goto(origin);
      await page.locator('.timeline-event[data-id="ev-red"]').waitFor();
      const initialStats = cli('stats');
      assert.equal(initialStats.observations, 1);
      assert.equal(initialStats.visual_evidence, 3);

      const red = await selectEvidence(page, 'ev-red');
      assert.equal(red.detail.validity, 'valid');
      assert.equal(red.detail.related_observations[0].id, 'obs-inspector');
      assert.deepEqual(red.bytes, RED_PNG);
      await page.locator('#evidence-image').waitFor({ state: 'visible' });
      const red100 = await imageState(page);
      assert.equal(red100.zoomLabel, '100%');
      assert.deepEqual(red100.pixel, [...RED_RGB, 255]);
      assert.equal(red100.zoomOutDisabled, true);
      assert.equal(red100.zoomInDisabled, false);
      assert.equal(red100.zoomResetDisabled, true);
      assert(red100.renderedWidth >= 120, 'base evidence image should remain visible');
      assert(red100.stageScrollWidth <= red100.stageClientWidth + 1,
        `100% evidence view should fit the stage width (${red100.stageScrollWidth}/${red100.stageClientWidth})`);
      const layout = await page.evaluate(() => {
        const visual = document.querySelector('.visual-panel').getBoundingClientRect();
        const object = document.querySelector('.object-panel').getBoundingClientRect();
        return {
          visualRight: visual.right,
          objectLeft: object.left,
          verticalOverlap: visual.top < object.bottom && object.top < visual.bottom
        };
      });
      assertSideBySide(layout);
      const objectText = await page.locator('#object-details').textContent();
      assert.match(objectText, /Synthetic Evidence Writer/);
      assert.match(objectText, /Alpha Evidence/);
      assert.match(await page.locator('#validity-details').textContent(), /valid|有效/i);
      await savePageEvidence('InspectorRed100', page);

      await page.click('#evidence-zoom-in');
      const red150 = await imageState(page);
      assert.equal(red150.zoomLabel, '150%');
      assert(Math.abs(red150.renderedWidth / red100.renderedWidth - 1.5) < 0.04,
        '150% zoom should scale the rendered image by 1.5');
      await page.click('#evidence-zoom-in');
      const red200 = await imageState(page);
      assert.equal(red200.zoomLabel, '200%');
      assert.equal(red200.zoomInDisabled, true);
      assert.equal(red200.zoomOutDisabled, false);
      assert.equal(red200.zoomResetDisabled, false);
      assert(Math.abs(red200.renderedWidth / red100.renderedWidth - 2) < 0.04,
        '200% zoom should scale the rendered image by 2');
      assert(red200.stageScrollWidth > red200.stageClientWidth,
        '200% evidence view should become horizontally scrollable');
      const scrolled = await page.evaluate(() => {
        const stage = document.querySelector('.visual-stage');
        stage.scrollLeft = stage.scrollWidth - stage.clientWidth;
        return stage.scrollLeft;
      });
      assert(scrolled > 0, '200% evidence stage did not scroll');
      await page.evaluate(() => { document.querySelector('.visual-stage').scrollLeft = 0; });
      await savePageEvidence('InspectorRedZoom200', page);
      await page.click('#evidence-zoom-reset');
      const redReset = await imageState(page);
      assert.equal(redReset.zoomLabel, '100%');
      assert.equal(redReset.stageScrollLeft, 0);
      assert(Math.abs(redReset.renderedWidth - red100.renderedWidth) <= 1);
      assert.equal(redReset.zoomResetDisabled, true);
      recordStep('evidence.red_zoom', 'PASS', {
        pixels: red100.pixel,
        rendered_width_100: red100.renderedWidth,
        rendered_width_150: red150.renderedWidth,
        rendered_width_200: red200.renderedWidth,
        horizontal_scroll_at_200: scrolled,
        reset_to_100: true,
        side_by_side: true
      });

      const revokedBeforeSwitch = await page.evaluate(() =>
        window.__nativeRevokedObjectUrls.length);
      const blue = await selectEvidence(page, 'ev-blue');
      assert.deepEqual(blue.bytes, BLUE_PNG);
      await page.locator('#evidence-image').waitFor({ state: 'visible' });
      const blueState = await imageState(page);
      assert.deepEqual(blueState.pixel, [...BLUE_RGB, 255]);
      assert.equal(blueState.zoomLabel, '100%');
      assert.notEqual(blueState.source, red100.source, 'switching evidence reused the previous image source');
      assert(Math.abs(blueState.renderedWidth - red100.renderedWidth) <= 1);
      assert.equal(blueState.stageScrollLeft, 0);
      const revokedAfterSwitch = await page.evaluate(() =>
        window.__nativeRevokedObjectUrls.length);
      assert(revokedAfterSwitch > revokedBeforeSwitch,
        'switching evidence did not revoke the previous blob URL');
      await savePageEvidence('InspectorBlue', page);
      recordStep('evidence.blue_switch', 'PASS', {
        pixels: blueState.pixel,
        zoom_reset_to_100: true,
        previous_blob_url_revoked: true,
        image_source_changed: true
      });

      const beforeMissingRequests = contentRequests;
      const missingDetailPromise = page.waitForResponse(response =>
        pathIs(response.request(), '/api/evidence/ev-missing'));
      await page.click('.timeline-event[data-id="ev-missing"]');
      const missingDetail = await (await missingDetailPromise).json();
      assert.equal(missingDetail.validity, 'invalidated');
      await page.locator('#visual-empty').waitFor({ state: 'visible' });
      const missingState = await imageState(page);
      assert.equal(missingState.hidden, true);
      assert.equal(missingState.source, null);
      assert.equal(missingState.zoomInDisabled, true);
      assert.equal(missingState.zoomOutDisabled, true);
      assert.equal(missingState.zoomResetDisabled, true);
      assert.equal(contentRequests, beforeMissingRequests,
        'invalidated evidence unexpectedly requested image bytes');
      assert.match(await page.locator('#visual-empty').textContent(), /证据内容不可用/);
      await savePageEvidence('InspectorMissing', page);

      await page.click('.timeline-event[data-id="obs-inspector"]');
      await page.locator('#visual-empty').waitFor({ state: 'visible' });
      const structuredState = await imageState(page);
      assert.equal(structuredState.hidden, true);
      assert.equal(structuredState.source, null);
      assert.match(await page.locator('#visual-empty').textContent(), /结构化记录无截图证据/);
      recordStep('evidence.missing_and_structured', 'PASS', {
        prior_image_source_cleared: true,
        missing_content_requests_unchanged: true,
        zoom_disabled_without_image: true,
        late_blob_protection: true,
        missing_reason: missingDetail.validity_reason
      });

      await selectEvidence(page, 'ev-red');
      await page.locator('#evidence-image').waitFor({ state: 'visible' });
      const requestCountBeforeCancel = deleteRequests;
      page.once('dialog', dialog => dialog.dismiss());
      await page.click('#delete-evidence');
      await delay(150);
      assert.equal(deleteRequests, requestCountBeforeCancel,
        'dismissing the first confirmation still posted a delete request');
      assert.equal(await page.locator('.timeline-event[data-id="ev-red"]').count(), 1);
      assert.equal((await imageState(page)).hidden, false);
      recordStep('delete.cancel_first_confirmation', 'PASS', {
        confirmation_dismissed: true,
        delete_request_sent: false,
        selection_retained: true
      });

      cli('grant', '--caller-id', 'verify', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata,read_screenshot');
      let acceptedDialogs = 0;
      page.on('dialog', async dialog => {
        acceptedDialogs += 1;
        await dialog.accept();
      });
      const deniedPromise = page.waitForResponse(response =>
        response.request().method() === 'POST' && pathIs(response.request(), '/api/delete'));
      await page.click('#delete-evidence');
      const denied = await deniedPromise;
      assert.equal(denied.status(), 403);
      assert.equal(acceptedDialogs, 2);
      await page.waitForFunction(() => {
        const toast = document.getElementById('toast');
        return toast.classList.contains('visible') && toast.classList.contains('error');
      });
      assert.match(await page.locator('#toast').textContent(), /delete permission/i);
      assert.equal(await page.locator('.timeline-event[data-id="ev-red"]').count(), 1);
      assert.equal((await imageState(page)).hidden, false);
      assert.equal(cli('stats').visual_evidence, 3);
      await savePageEvidence('InspectorPermissionDenied', page);
      recordStep('delete.permission_denied', 'PASS', {
        dialogs_confirmed: acceptedDialogs,
        http_status: denied.status(),
        error_surfaced: true,
        evidence_retained: true,
        image_retained: true
      });

      cli('grant', '--caller-id', 'verify', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata,read_screenshot,delete');
      await page.waitForFunction(() => !document.getElementById('delete-evidence').disabled);
      const revokedBeforeDelete = await page.evaluate(() =>
        window.__nativeRevokedObjectUrls.length);
      const successPromise = page.waitForResponse(response =>
        response.request().method() === 'POST' && pathIs(response.request(), '/api/delete'));
      await page.click('#delete-evidence');
      const success = await successPromise;
      assert.equal(success.status(), 200);
      const report = await success.json();
      assert.equal(report.visual_evidence, 1);
      assert.equal(report.observations, 0);
      await page.waitForFunction(() => {
        const stat = document.getElementById('stat-evidence').textContent;
        const deleted = !document.querySelector('.timeline-event[data-id="ev-red"]');
        const cleared = document.getElementById('inspector-title').textContent === '证据核对';
        return stat === '2' && deleted && cleared
          && document.getElementById('evidence-image').getAttribute('src') === null;
      });
      const afterDeleteState = await imageState(page);
      assert.equal(afterDeleteState.hidden, true);
      assert.equal(afterDeleteState.source, null);
      assert.equal(afterDeleteState.zoomInDisabled, true);
      assert.equal(await page.locator('.timeline-event[data-id="ev-blue"]').count(), 1);
      assert.equal(await page.locator('#stat-observations').textContent(), '1');
      assert.equal(await page.locator('#stat-evidence').textContent(), '2');
      const revokedAfterDelete = await page.evaluate(() =>
        window.__nativeRevokedObjectUrls.length);
      assert(revokedAfterDelete > revokedBeforeDelete,
        'successful deletion did not revoke the selected evidence blob URL');
      const finalStats = cli('stats');
      assert.equal(finalStats.observations, 1);
      assert.equal(finalStats.visual_evidence, 2);
      assert.equal(finalStats.snapshots, 0);
      assert.equal(finalStats.gaps, 0);
      const deletedSearch = cli('search', '--agent-id', 'verify', '--query', 'EVIDENCE_RED_MARKER_54');
      assert.deepEqual(deletedSearch.visual_evidence, []);
      assert.deepEqual(deletedSearch.observations, []);
      assert.throws(
        () => cli('evidence', '--agent-id', 'verify', '--evidence-id', 'ev-red'),
        /CLI evidence failed/
      );
      await savePageEvidence('InspectorDeleted', page);
      recordStep('delete.confirmed_cleanup', 'PASS', {
        deleted_visual_evidence: report.visual_evidence,
        derived_items_removed: report.derived_items,
        stats_visual_evidence_before: 3,
        stats_visual_evidence_after: finalStats.visual_evidence,
        timeline_item_removed: true,
        selection_cleared: true,
        image_source_cleared: true,
        object_url_revoked: true,
        ocr_search_cleared: true,
        cli_evidence_lookup_rejected: true
      });
    }
  });
}

if (require.main === module) {
  runEvidenceInspector(process.argv.slice(2)).then(exitCode => {
    process.exitCode = exitCode;
  }).catch(() => {
    console.error('FAIL');
    process.exitCode = 1;
  });
}

module.exports = { runEvidenceInspector };
