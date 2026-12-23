'use strict';

const zlib = require('node:zlib');
const { assert, runJourney } = require('../lib/harness.cjs');

const DAY = '2026-12-18';
const PREVIOUS_DAY = '2026-12-17';
const DAY_START = '2026-12-18T00:00:00Z';
const DAY_END = '2026-12-19T00:00:00Z';
const DEVICE = 'synthetic-device-alpha28';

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

function solidPng(rgb, width = 2, height = 2) {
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

function capabilities() {
  return {
    record: 'supported',
    search: 'supported',
    reopen: 'supported',
    locate: 'supported'
  };
}

function observation(id, observedAt, kind, adapter, app, project, title, objectId, uri, text) {
  return {
    id,
    device_id: DEVICE,
    source: { kind, adapter },
    object_id: objectId,
    observed_at: observedAt,
    recorded_at: observedAt,
    capabilities: capabilities(),
    title,
    app,
    project,
    uri,
    searchable_text: text,
    payload: {},
    restore: null,
    version: null,
    git: null
  };
}

function visual(id, capturedAt, display, blob, related, ocr, duplicateOf = null) {
  return {
    id,
    device_id: DEVICE,
    display_id: display,
    captured_at: capturedAt,
    recorded_at: capturedAt,
    blob_id: blob,
    content_hash: `sha256:${id}-synthetic`,
    width: 2,
    height: 2,
    mime_type: 'image/png',
    duplicate_of: duplicateOf,
    ocr_text: ocr,
    related_observation_ids: [related]
  };
}

function isResponse(response, expected) {
  try {
    const url = new URL(response.url());
    if (url.pathname !== expected.path) return false;
    return Object.entries(expected.params || {}).every(([key, value]) =>
      url.searchParams.get(key) === String(value));
  } catch {
    return false;
  }
}

async function waitForJson(page, expected, action) {
  const pending = page.waitForResponse(response => isResponse(response, expected));
  await action();
  const response = await pending;
  assert.equal(response.status(), 200, `expected 200 for ${expected.path}`);
  return response.json();
}

async function installFetchGate(page, pathname) {
  await page.evaluate(({ pathname }) => {
    if (window.__controlledFetch) throw new Error('a controlled fetch gate is already installed');
    const original = window.fetch.bind(window);
    const control = { active: true, pathname, requests: [], original };
    window.fetch = (input, init = {}) => {
      const raw = typeof input === 'string' ? input : input?.url;
      let url;
      try {
        url = new URL(raw, window.location.href);
      } catch {
        return original(input, init);
      }
      if (!control.active || url.pathname !== pathname) return original(input, init);
      return new Promise((resolve, reject) => {
        const entry = { url: url.toString(), aborted: false, reject };
        entry.resolve = payload => resolve(new Response(JSON.stringify(payload), {
          status: 200,
          headers: { 'content-type': 'application/json' }
        }));
        const signal = init?.signal;
        if (signal) {
          if (signal.aborted) entry.aborted = true;
          else signal.addEventListener('abort', () => { entry.aborted = true; }, { once: true });
        }
        control.requests.push(entry);
      });
    };
    control.resolve = (index, payload) => control.requests[index].resolve(payload);
    window.__controlledFetch = control;
  }, { pathname });
}

async function resolveFetchGate(page, index, payload) {
  await page.evaluate(({ index, payload }) => window.__controlledFetch.resolve(index, payload), {
    index,
    payload
  });
}

async function removeFetchGate(page) {
  await page.evaluate(() => {
    const control = window.__controlledFetch;
    if (!control) return;
    control.active = false;
    window.fetch = control.original;
    delete window.__controlledFetch;
  });
}

function observationIds(result) {
  return result.observations.map(hit => hit.observation.id);
}

function evidenceIds(result) {
  return result.visual_evidence.map(hit => hit.evidence.id).sort();
}

function timelineLane(result, adapter) {
  return result.lanes.find(lane => lane.source.adapter === adapter);
}

async function clearSearch(page) {
  const pending = page.waitForResponse(response => isResponse(response, {
    path: '/api/timeline',
    params: { date: DAY, granularity: 'hour', timezone_offset_minutes: 0 }
  }));
  await page.locator('#search-input').press('Escape');
  await pending;
  await page.locator('.timeline-event[data-id="obs-zh"]').waitFor();
  assert.equal(await page.locator('#search-input').inputValue(), '');
}

async function runTimelineSearch(argv) {
  return runJourney({
    feature: 'timeline-search',
    argv,
    expectedObservationCount: 3,
    requiredEvidence: [
      'TimelineInitial.png',
      'TimelineInitial.txt',
      'TimelinePending.png',
      'TimelinePending.txt',
      'TimelineOutOfOrder.png',
      'TimelineOutOfOrder.txt',
      'Timeline15m.png',
      'Timeline15m.txt',
      'TimelineCrossDay.png',
      'TimelineCrossDay.txt',
      'TimelineCombined.png',
      'TimelineCombined.txt',
      'TimelineReset.png',
      'TimelineReset.txt',
      'SearchChinese.png',
      'SearchChinese.txt',
      'SearchUrl.png',
      'SearchUrl.txt',
      'SearchFilename.png',
      'SearchFilename.txt',
      'SearchError.png',
      'SearchError.txt',
      'SearchMiss.png',
      'SearchMiss.txt',
      'SearchCombined.png',
      'SearchCombined.txt',
      'SearchPending.png',
      'SearchPending.txt',
      'SearchOutOfOrder.png',
      'SearchOutOfOrder.txt',
      'EvidenceRed.png',
      'EvidenceRed.txt',
      'EvidenceBlue.png',
      'EvidenceBlue.txt',
      'EvidenceMissing.png',
      'EvidenceMissing.txt'
    ],
    seed: async ({ cli, putBlob, writeScratchJson, recordStep }) => {
      const scene = {
        schema_version: 1,
        observations: [
          observation(
            'obs-prev', '2026-12-17T23:59:30Z', 'editor', 'fixture-writer',
            'Synthetic Writer', 'Alpha Goal', 'Previous-day draft',
            'object-prev', 'synthetic://notes/previous-day.md',
            '跨日边界前一条合成记录'
          ),
          observation(
            'obs-zh', '2026-12-18T00:04:00Z', 'editor', 'fixture-writer',
            'Synthetic Writer', 'Alpha Goal', '中文发布清单',
            'object-note-q4', 'synthetic://notes/Q4-计划.md',
            '文件名 Q4-计划.md 合成发布说明'
          ),
          observation(
            'obs-url', '2026-12-18T02:14:30Z', 'browser', 'fixture-browser',
            'Synthetic Browser', 'Beta Goal', 'Synthetic runbook',
            'web-runbook', 'https://synthetic.example/runbooks/release',
            '终端输出 ERR_42: [连接] 超时!'
          )
        ],
        snapshots: [],
        visual_evidence: [
          visual(
            'shot-red', '2026-12-18T00:05:00Z', 'display-red', 'blob-red',
            'obs-zh', 'RED_VISUAL_MARKER'
          ),
          visual(
            'shot-blue', '2026-12-18T02:15:00Z', 'display-blue', 'blob-blue',
            'obs-url', 'BLUE_VISUAL_MARKER'
          ),
          visual(
            'shot-missing', '2026-12-18T03:30:00Z', 'display-missing', 'blob-missing',
            'obs-url', 'MISSING_VISUAL_MARKER'
          ),
          visual(
            'shot-dense-a', '2026-12-18T00:05:02Z', 'dense-a', 'blob-red',
            'obs-zh', 'DENSE_VISUAL_A', 'shot-red'
          ),
          visual(
            'shot-dense-b', '2026-12-18T00:05:04Z', 'dense-b', 'blob-red',
            'obs-zh', 'DENSE_VISUAL_B', 'shot-red'
          ),
          visual(
            'shot-dense-c', '2026-12-18T00:05:06Z', 'dense-c', 'blob-red',
            'obs-zh', 'DENSE_VISUAL_C', 'shot-red'
          )
        ],
        gaps: [{
          id: 'gap-paused-alpha28',
          device_id: DEVICE,
          start: '2026-12-18T01:00:00Z',
          end: '2026-12-18T01:15:00Z',
          reason: 'paused',
          detail: 'PRIVATE_WINDOW_TITLE_SENTINEL https://private.invalid/path C:\\private\\secret.txt'
        }]
      };
      const scenePath = writeScratchJson('timeline-search-scene.json', scene);
      const imported = cli('import', scenePath);
      assert.equal(imported.observations_inserted, 3);
      assert.equal(imported.visual_evidence_inserted, 6);
      assert.equal(imported.gaps_inserted, 1);
      cli('grant', '--bootstrap-admin', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata,read_screenshot,read_file_content,read_conversation_content');
      putBlob('blob-red', RED_PNG);
      putBlob('blob-blue', BLUE_PNG);
      recordStep('seed', 'PASS', {
        observations: 3,
        visual_evidence: 6,
        available_images: 2,
        intentionally_missing_images: 1,
        gaps: 1,
        applications: 2,
        cross_day: true,
        dense_same_lane: 3,
        gap_detail_sentinel: true
      });
    },
    drive: async ({ page, origin, cli, savePageEvidence, recordStep }) => {
      page.setDefaultTimeout(12000);
      let contentRequests = 0;
      page.on('request', request => {
        try {
          if (new URL(request.url()).pathname.endsWith('/content')) contentRequests += 1;
        } catch { /* Ignore non-URL browser requests. */ }
      });

      const initialResponse = page.waitForResponse(response => isResponse(response, {
        path: '/api/timeline',
        params: { date: DAY, granularity: 'hour', timezone_offset_minutes: 0 }
      }));
      await page.goto(origin);
      const initial = await (await initialResponse).json();
      await page.locator('.timeline-event[data-id="obs-zh"]').waitFor();

      assert.equal(initial.from, DAY_START);
      assert.equal(initial.to, DAY_END);
      assert.equal(initial.query_at, DAY_END);
      assert.equal(initial.timezone_offset_minutes, 0);
      assert.equal(initial.granularity, 'hour');
      assert.equal(initial.buckets.length, 24);
      assert.equal(initial.buckets[0].start, DAY_START);
      assert.equal(initial.buckets[0].label, '00:00');
      assert.equal(initial.buckets[23].label, '23:00');
      assert.equal(initial.total_items, 8);
      assert.equal(initial.gaps.length, 1);
      assert.equal(initial.gaps[0].id, 'gap-paused-alpha28');
      assert.equal(initial.gaps[0].reason, 'paused');
      const initialLaneKeys = new Set(initial.lanes.map(lane => lane.source.adapter));
      assert(initialLaneKeys.has('fixture-writer'));
      assert(initialLaneKeys.has('fixture-browser'));
      assert(initialLaneKeys.has('system'));
      assert.deepEqual(timelineLane(initial, 'fixture-writer').items.map(item => item.id), ['obs-zh']);
      assert(timelineLane(initial, 'fixture-writer').items.every(item => item.delta_seconds >= 0));
      assert.deepEqual(timelineLane(initial, 'fixture-browser').items.map(item => item.id), ['obs-url']);
      assert.deepEqual(
        timelineLane(initial, 'system').items.map(item => item.id).sort(),
        ['shot-blue', 'shot-dense-a', 'shot-dense-b', 'shot-dense-c', 'shot-missing', 'shot-red']
      );
      assert.equal(timelineLane(initial, 'fixture-writer').items[0].observed_at, '2026-12-18T00:04:00Z');
      assert.equal(timelineLane(initial, 'fixture-writer').items[0].delta_seconds, 86160);
      const screenItems = timelineLane(initial, 'system').items;
      const redTimelineItem = screenItems.find(item => item.id === 'shot-red');
      const missingTimelineItem = screenItems.find(item => item.id === 'shot-missing');
      assert.equal(redTimelineItem.observed_at, '2026-12-18T00:05:00Z');
      assert.equal(redTimelineItem.delta_seconds, 86100);
      assert.equal(redTimelineItem.validity, 'valid');
      assert.equal(missingTimelineItem.observed_at, '2026-12-18T03:30:00Z');
      assert.equal(missingTimelineItem.delta_seconds, 73800);
      assert.equal(missingTimelineItem.validity, 'invalidated');
      assert.equal(await page.locator('.timeline-event').count(), 8);
      assert.match(await page.locator('.timeline-event[data-id="shot-red"]').textContent(),
        /23 小时 55 分/);
      assert.match(await page.locator('#gap-list').textContent(), /已暂停/);
      const renderedGapText = await page.locator('body').textContent();
      const renderedGapTitles = await page.locator('.gap-band').evaluateAll(nodes =>
        nodes.map(node => node.getAttribute('title') || ''));
      assert.ok(!renderedGapText.includes('PRIVATE_WINDOW_TITLE_SENTINEL'));
      assert.ok(!renderedGapText.includes('private.invalid'));
      assert.ok(!renderedGapText.includes('secret.txt'));
      assert.ok(renderedGapTitles.every(title => !title.includes('PRIVATE_WINDOW_TITLE_SENTINEL')));
      assert.equal(await page.locator('.gap-band').count(), 3);
      const eventOverlaps = await page.locator('.timeline-event').evaluateAll(nodes =>
        nodes.flatMap((left, leftIndex) => nodes.slice(leftIndex + 1).flatMap(right => {
          const a = left.getBoundingClientRect();
          const b = right.getBoundingClientRect();
          const overlaps = a.left < b.right && a.right > b.left &&
            a.top < b.bottom && a.bottom > b.top;
          return overlaps ? [[left.dataset.id, right.dataset.id]] : [];
        })));
      assert.deepEqual(eventOverlaps, [], 'timeline event cards overlap');
      const denseInOneLane = await page.locator('.timeline-event[data-id^="shot-dense-"]').evaluateAll(nodes => {
        const rows = new Set(nodes.map(node => node.closest('.lane-row')));
        return { count: nodes.length, rows: rows.size };
      });
      assert.deepEqual(denseInOneLane, { count: 3, rows: 1 });
      for (const dense of ['shot-dense-a', 'shot-dense-b', 'shot-dense-c']) {
        await page.click(`.timeline-event[data-id="${dense}"]`);
        assert.equal(await page.locator(`.timeline-event[data-id="${dense}"]`).getAttribute('class')
          .then(value => value.includes('selected')), true);
        assert.match(await page.locator('#inspector-title').textContent(), /屏幕证据 · dense-/);
      }
      await page.click('#clear-selection');
      const gaps = cli('gaps', '--agent-id', 'verify', '--from', DAY_START, '--to', DAY_END);
      assert.equal(gaps.length, 1);
      assert.equal(gaps[0].id, 'gap-paused-alpha28');
      await savePageEvidence('TimelineInitial', page);
      recordStep('timeline.initial', 'PASS', {
        from: DAY_START,
        to: DAY_END,
        query_at: DAY_END,
        buckets: 24,
        events: 8,
        gaps: 1,
        event_cards_overlap: false,
        dense_same_lane_events: 3,
        gap_detail_rendered: false,
        actual_observed_at: redTimelineItem.observed_at,
        delta_seconds: redTimelineItem.delta_seconds
      });

      const fifteen = await waitForJson(page, {
        path: '/api/timeline',
        params: { date: DAY, granularity: 'fifteen_minutes', timezone_offset_minutes: 0 }
      }, () => page.click('[data-granularity="fifteen_minutes"]'));
      assert.equal(fifteen.buckets.length, 96);
      assert.equal(fifteen.buckets[0].start, DAY_START);
      assert.equal(fifteen.buckets[0].label, '00:00');
      assert.equal(fifteen.buckets[95].label, '23:45');
      assert.equal(await page.locator('.bucket').count(), 96);
      assert.equal(await page.locator('[data-granularity="fifteen_minutes"]').getAttribute('aria-pressed'),
        'true');
      await savePageEvidence('Timeline15m', page);
      recordStep('timeline.granularity.fifteen_minutes', 'PASS', { buckets: 96 });

      const daily = await waitForJson(page, {
        path: '/api/timeline',
        params: { date: DAY, granularity: 'day', timezone_offset_minutes: 0 }
      }, () => page.click('[data-granularity="day"]'));
      assert.equal(daily.buckets.length, 1);
      assert.equal(daily.buckets[0].start, DAY_START);
      assert.equal(daily.buckets[0].end, DAY_END);
      assert.equal(daily.buckets[0].label, '12-18');
      assert.equal(await page.locator('.bucket').count(), 1);
      recordStep('timeline.granularity.day', 'PASS', { buckets: 1 });

      const hourly = await waitForJson(page, {
        path: '/api/timeline',
        params: { date: DAY, granularity: 'hour', timezone_offset_minutes: 0 }
      }, () => page.click('[data-granularity="hour"]'));
      assert.equal(hourly.buckets.length, 24);
      assert.equal(await page.locator('[data-granularity="hour"]').getAttribute('aria-pressed'), 'true');

      const previous = await waitForJson(page, {
        path: '/api/timeline',
        params: { date: PREVIOUS_DAY, granularity: 'hour', timezone_offset_minutes: 0 }
      }, async () => {
        await page.locator('#date-filter').fill(PREVIOUS_DAY);
        await page.locator('#date-filter').press('Tab');
      });
      assert.equal(previous.from, '2026-12-17T00:00:00Z');
      assert.equal(previous.to, '2026-12-18T00:00:00Z');
      assert.equal(previous.query_at, '2026-12-18T00:00:00Z');
      assert.equal(previous.total_items, 1);
      assert.deepEqual(timelineLane(previous, 'fixture-writer').items.map(item => item.id), ['obs-prev']);
      await page.locator('.timeline-event[data-id="obs-prev"]').waitFor();
      assert.equal(await page.locator('.timeline-event[data-id="obs-zh"]').count(), 0);
      await savePageEvidence('TimelineCrossDay', page);
      recordStep('timeline.utc_cross_day', 'PASS', {
        previous_date: PREVIOUS_DAY,
        previous_event: 'obs-prev',
        next_day_boundary_excluded: 'obs-zh',
        query_at: previous.query_at
      });

      const restoredDay = await waitForJson(page, {
        path: '/api/timeline',
        params: { date: DAY, granularity: 'hour', timezone_offset_minutes: 0 }
      }, async () => {
        await page.locator('#date-filter').fill(DAY);
        await page.locator('#date-filter').press('Tab');
      });
      assert.equal(restoredDay.total_items, 8);
      await page.locator('.timeline-event[data-id="obs-zh"]').waitFor();

      const screenOnly = await waitForJson(page, {
        path: '/api/timeline',
        params: {
          date: DAY,
          granularity: 'hour',
          source: 'screen',
          timezone_offset_minutes: 0
        }
      }, () => page.selectOption('#source-filter', 'screen'));
      assert.equal(screenOnly.total_items, 6);
      assert(screenOnly.lanes.every(lane => lane.source_kind === 'screen'));

      const combined = await waitForJson(page, {
        path: '/api/timeline',
        params: {
          date: DAY,
          granularity: 'hour',
          source: 'screen',
          app: 'Synthetic Browser',
          project: 'Beta Goal',
          timezone_offset_minutes: 0
        }
      }, async () => {
        const appResponse = page.waitForResponse(response => isResponse(response, {
          path: '/api/timeline',
          params: {
            date: DAY,
            granularity: 'hour',
            source: 'screen',
            app: 'Synthetic Browser',
            timezone_offset_minutes: 0
          }
        }));
        await page.selectOption('#app-filter', 'Synthetic Browser');
        await appResponse;
        await page.selectOption('#project-filter', 'Beta Goal');
      });
      assert.deepEqual(
        combined.lanes.flatMap(lane => lane.items).map(item => item.id).sort(),
        ['shot-blue', 'shot-missing']
      );
      await page.locator('.timeline-event[data-id="shot-blue"]').waitFor();
      assert.equal(await page.locator('.timeline-event[data-id="shot-red"]').count(), 0);
      await savePageEvidence('TimelineCombined', page);
      recordStep('timeline.combined_filters', 'PASS', {
        source: 'screen',
        app: 'Synthetic Browser',
        project: 'Beta Goal',
        results: ['shot-blue', 'shot-missing']
      });

      const reset = await waitForJson(page, {
        path: '/api/timeline',
        params: { date: DAY, granularity: 'hour', timezone_offset_minutes: 0 }
      }, () => page.click('#reset-filters'));
      assert.equal(reset.total_items, 8);
      assert.equal(await page.locator('#source-filter').inputValue(), '');
      assert.equal(await page.locator('#app-filter').inputValue(), '');
      assert.equal(await page.locator('#project-filter').inputValue(), '');
      assert.equal(await page.locator('#search-input').inputValue(), '');
      assert.equal(await page.locator('#date-filter').inputValue(), DAY);
      assert.equal(await page.locator('.timeline-event').count(), 8);
      await savePageEvidence('TimelineReset', page);
      recordStep('timeline.combined_filter_reset', 'PASS', {
        events_restored: 8,
        filters_cleared: true
      });

      const browserLane = initial.lanes.filter(lane => lane.source_kind === 'browser');
      const browserOnly = {
        ...initial,
        lanes: browserLane,
        gaps: [],
        missing_sources: [],
        total_items: browserLane.reduce((total, lane) => total + lane.items.length, 0),
        invalidated_items: 0
      };
      await installFetchGate(page, '/api/timeline');
      await page.selectOption('#source-filter', 'screen');
      await page.waitForFunction(() => window.__controlledFetch.requests.length === 1);
      await page.selectOption('#source-filter', 'browser');
      await page.waitForFunction(() => window.__controlledFetch.requests.length === 2);
      const pendingRequests = await page.evaluate(() => window.__controlledFetch.requests.map(entry => ({
        source: new URL(entry.url).searchParams.get('source'),
        aborted: entry.aborted
      })));
      assert.deepEqual(pendingRequests, [
        { source: 'screen', aborted: true },
        { source: 'browser', aborted: false }
      ]);
      await page.locator('#timeline-loading').waitFor({ state: 'visible' });
      assert.equal(await page.locator('#timeline-grid').getAttribute('aria-busy'), 'true');
      assert.equal(await page.locator('#date-filter').isEnabled(), true,
        'loading state must not block filter controls');
      await savePageEvidence('TimelinePending', page);
      await resolveFetchGate(page, 1, browserOnly);
      await page.waitForFunction(() => document.querySelector('#timeline-grid').getAttribute('aria-busy') === 'false');
      await page.locator('.timeline-event[data-id="obs-url"]').waitFor();
      assert.equal(await page.locator('.timeline-event[data-id="shot-red"]').count(), 0);
      await resolveFetchGate(page, 0, screenOnly);
      await page.waitForTimeout(120);
      await page.locator('.timeline-event[data-id="obs-url"]').waitFor();
      assert.equal(await page.locator('.timeline-event[data-id="shot-red"]').count(), 0,
        'stale timeline response overwrote the newest filter result');
      await savePageEvidence('TimelineOutOfOrder', page);
      await removeFetchGate(page);
      const resetAfterPending = await waitForJson(page, {
        path: '/api/timeline',
        params: { date: DAY, granularity: 'hour', timezone_offset_minutes: 0 }
      }, () => page.click('#reset-filters'));
      assert.equal(resetAfterPending.total_items, 8);
      recordStep('timeline.pending_cancel_and_out_of_order', 'PASS', {
        aborted_older_request: true,
        loading_visible_without_blocking_controls: true,
        newest_result_preserved: ['obs-url'],
        stale_result_discarded: ['shot-red']
      });

      await page.keyboard.press('Control+Alt+k');
      assert.equal(await page.evaluate(() => document.activeElement?.id), 'search-input');
      recordStep('search.shortcut', 'PASS', { shortcut: 'ctrl+alt+k', focused: 'search-input' });

      const staleSearch = cli('search', '--agent-id', 'verify', '--query', '中文发布清单');
      const freshSearch = cli('search', '--agent-id', 'verify', '--query', 'Synthetic runbook');
      await installFetchGate(page, '/api/quick-search');
      await page.locator('#search-input').fill('中文发布清单');
      await page.locator('#search-input').press('Enter');
      await page.waitForFunction(() => window.__controlledFetch.requests.length === 1);
      await page.locator('#search-input').fill('Synthetic runbook');
      await page.locator('#search-input').press('Enter');
      await page.waitForFunction(() => window.__controlledFetch.requests.length === 2);
      const pendingSearch = await page.evaluate(() => window.__controlledFetch.requests.map(entry => ({
        query: new URL(entry.url).searchParams.get('q'),
        aborted: entry.aborted
      })));
      assert.deepEqual(pendingSearch, [
        { query: '中文发布清单', aborted: true },
        { query: 'Synthetic runbook', aborted: false }
      ]);
      await page.locator('#timeline-loading').waitFor({ state: 'visible' });
      assert.equal(await page.locator('#timeline-grid').getAttribute('aria-busy'), 'true');
      assert.equal(await page.locator('#source-filter').isEnabled(), true,
        'search loading state must not block filter controls');
      await savePageEvidence('SearchPending', page);
      await resolveFetchGate(page, 1, freshSearch);
      await page.waitForFunction(() => document.querySelector('#timeline-grid').getAttribute('aria-busy') === 'false');
      await page.locator('.search-hit strong').filter({ hasText: 'Synthetic runbook' }).waitFor();
      assert.equal(await page.locator('.search-hit').count(), 1);
      await resolveFetchGate(page, 0, staleSearch);
      await page.waitForTimeout(120);
      await page.locator('.search-hit strong').filter({ hasText: 'Synthetic runbook' }).waitFor();
      assert.equal(await page.locator('.search-hit strong').filter({ hasText: '中文发布清单' }).count(), 0,
        'stale search response overwrote the newest query result');
      await savePageEvidence('SearchOutOfOrder', page);
      await removeFetchGate(page);
      const resetAfterSearchPending = await waitForJson(page, {
        path: '/api/timeline',
        params: { date: DAY, granularity: 'hour', timezone_offset_minutes: 0 }
      }, () => page.locator('#search-input').press('Escape'));
      assert.equal(resetAfterSearchPending.total_items, 8);
      recordStep('search.pending_cancel_and_out_of_order', 'PASS', {
        aborted_older_request: true,
        loading_visible_without_blocking_controls: true,
        newest_result_preserved: ['obs-url'],
        stale_result_discarded: ['obs-zh']
      });

      const searchCases = [
        {
          term: '中文发布清单',
          expectedId: 'obs-zh',
          expectedTitle: '中文发布清单',
          expectedField: 'title',
          evidenceName: 'SearchChinese'
        },
        {
          term: 'https://synthetic.example/runbooks/release',
          expectedId: 'obs-url',
          expectedTitle: 'Synthetic runbook',
          expectedField: 'uri',
          evidenceName: 'SearchUrl'
        },
        {
          term: 'Q4-计划.md',
          expectedId: 'obs-zh',
          expectedTitle: '中文发布清单',
          expectedField: 'searchable_text',
          evidenceName: 'SearchFilename'
        },
        {
          term: 'ERR_42: [连接] 超时!',
          expectedId: 'obs-url',
          expectedTitle: 'Synthetic runbook',
          expectedField: 'searchable_text',
          evidenceName: 'SearchError'
        },
        {
          term: 'MissingAlpha28',
          expectedId: null,
          expectedTitle: null,
          expectedField: null,
          evidenceName: 'SearchMiss'
        }
      ];
      for (const item of searchCases) {
        const result = await waitForJson(page, {
          path: '/api/quick-search',
          params: { q: item.term }
        }, async () => {
          await page.locator('#search-input').fill(item.term);
          await page.locator('#search-input').press('Enter');
        });
        const ids = observationIds(result);
        assert.deepEqual(ids, item.expectedId ? [item.expectedId] : [], `term: ${item.term}`);
        assert.deepEqual(evidenceIds(result), [], `unexpected visual hit for ${item.term}`);
        if (item.expectedId) {
          assert.deepEqual(result.observations[0].matched_fields.includes(item.expectedField), true);
          await page.locator('.search-hit strong').filter({ hasText: item.expectedTitle }).waitFor();
          assert.equal(await page.locator('.search-hit').count(), 1);
        } else {
          await page.locator('#timeline-grid .empty-timeline').waitFor();
          assert.equal(await page.locator('.search-hit').count(), 0);
        }
        await savePageEvidence(item.evidenceName, page);
        recordStep(`search.${item.evidenceName.replace('Search', '').toLowerCase()}`, 'PASS', {
          term: item.term,
          observation_ids: ids,
          visual_ids: [],
          matched_field: item.expectedField
        });
        await clearSearch(page);
      }

      const combinedSearchInitial = await waitForJson(page, {
        path: '/api/quick-search',
        params: { q: 'Synthetic' }
      }, async () => {
        await page.locator('#search-input').fill('Synthetic');
        await page.locator('#search-input').press('Enter');
      });
      assert.deepEqual(observationIds(combinedSearchInitial).sort(), ['obs-prev', 'obs-url', 'obs-zh']);
      assert.deepEqual(evidenceIds(combinedSearchInitial), []);

      const combinedSearch = await waitForJson(page, {
        path: '/api/quick-search',
        params: {
          q: 'Synthetic',
          source: 'browser',
          app: 'Synthetic Browser',
          project: 'Beta Goal'
        }
      }, async () => {
        const sourceResponse = page.waitForResponse(response => isResponse(response, {
          path: '/api/quick-search', params: { q: 'Synthetic', source: 'browser' }
        }));
        await page.selectOption('#source-filter', 'browser');
        await sourceResponse;
        const appResponse = page.waitForResponse(response => isResponse(response, {
          path: '/api/quick-search',
          params: { q: 'Synthetic', source: 'browser', app: 'Synthetic Browser' }
        }));
        await page.selectOption('#app-filter', 'Synthetic Browser');
        await appResponse;
        await page.selectOption('#project-filter', 'Beta Goal');
      });
      assert.deepEqual(observationIds(combinedSearch), ['obs-url']);
      assert.deepEqual(evidenceIds(combinedSearch), []);
      assert.equal(await page.locator('.search-hit').count(), 1);
      assert.equal(combinedSearch.query.app, 'Synthetic Browser');
      assert.equal(combinedSearch.query.project, 'Beta Goal');
      assert.equal(combinedSearch.query.source, 'browser');
      await savePageEvidence('SearchCombined', page);
      recordStep('search.combined_filters', 'PASS', {
        query: 'Synthetic',
        source: 'browser',
        app: 'Synthetic Browser',
        project: 'Beta Goal',
        results: ['obs-url']
      });

      const resetAfterSearch = await waitForJson(page, {
        path: '/api/timeline',
        params: { date: DAY, granularity: 'hour', timezone_offset_minutes: 0 }
      }, () => page.click('#reset-filters'));
      assert.equal(resetAfterSearch.total_items, 8);
      assert.equal(await page.locator('#search-input').inputValue(), '');
      assert.equal(await page.locator('#source-filter').inputValue(), '');
      assert.equal(await page.locator('#app-filter').inputValue(), '');
      assert.equal(await page.locator('#project-filter').inputValue(), '');
      assert.equal(await page.locator('.timeline-event').count(), 8);
      recordStep('search.combined_filter_reset', 'PASS', {
        timeline_restored: true,
        events: 8
      });

      async function selectEvidence(id, color, evidenceName, expectedSubject) {
        const detailPending = page.waitForResponse(response => isResponse(response, {
          path: `/api/evidence/${id}`, params: {}
        }));
        const contentPending = page.waitForResponse(response => isResponse(response, {
          path: `/api/evidence/${id}/content`, params: { at: DAY_END }
        }));
        await page.click(`.timeline-event[data-id="${id}"]`);
        const detailResponse = await detailPending;
        assert.equal(detailResponse.status(), 200);
        const detail = await detailResponse.json();
        const contentResponse = await contentPending;
        assert.equal(contentResponse.status(), 200);
        assert.deepEqual(Buffer.from(await contentResponse.body()), color === 'red' ? RED_PNG : BLUE_PNG);
        assert.equal(detail.evidence.id, id);
        assert.equal(detail.query_at, DAY_END);
        assert.equal(detail.observed_at, detail.evidence.captured_at);
        assert.equal(detail.delta_seconds,
          (Date.parse(DAY_END) - Date.parse(detail.evidence.captured_at)) / 1000);
        assert.equal(detail.validity, 'valid');
        assert.equal(detail.related_observations[0].id, expectedSubject);
        await page.locator('#evidence-image').waitFor({ state: 'visible' });
        const pixels = await page.locator('#evidence-image').evaluate(async image => {
          await image.decode();
          const canvas = document.createElement('canvas');
          canvas.width = image.naturalWidth;
          canvas.height = image.naturalHeight;
          const context = canvas.getContext('2d');
          context.drawImage(image, 0, 0);
          return {
            width: image.naturalWidth,
            height: image.naturalHeight,
            pixel: Array.from(context.getImageData(0, 0, 1, 1).data)
          };
        });
        assert.equal(pixels.width, 2);
        assert.equal(pixels.height, 2);
        assert.deepEqual(pixels.pixel, [...(color === 'red' ? RED_RGB : BLUE_RGB), 255]);
        const detailsText = await page.locator('#object-details').textContent();
        assert.match(detailsText, expectedSubject === 'obs-zh' ? /Synthetic Writer/ : /Synthetic Browser/);
        const payload = cli('evidence', '--agent-id', 'verify', '--evidence-id', id);
        assert.equal(payload.evidence.id, id);
        assert.equal(payload.mime_type, 'image/png');
        assert.equal(payload.evidence.width, 2);
        assert.equal(payload.evidence.height, 2);
        assert.deepEqual(Buffer.from(payload.bytes_base64, 'base64'),
          color === 'red' ? RED_PNG : BLUE_PNG);
        const marker = color === 'red' ? 'RED_VISUAL_MARKER' : 'BLUE_VISUAL_MARKER';
        const independentSearch = cli('search', '--agent-id', 'verify', '--query', marker);
        assert.deepEqual(evidenceIds(independentSearch), [id]);
        await savePageEvidence(evidenceName, page);
        recordStep(`evidence.${color}`, 'PASS', {
          evidence_id: id,
          related_observation: expectedSubject,
          pixels: pixels.pixel,
          png_bytes: color === 'red' ? RED_PNG.length : BLUE_PNG.length,
          independent_cli_bytes_match: true,
          observed_at: detail.observed_at,
          delta_seconds: detail.delta_seconds
        });
      }

      await selectEvidence('shot-red', 'red', 'EvidenceRed', 'obs-zh');
      await selectEvidence('shot-blue', 'blue', 'EvidenceBlue', 'obs-url');

      const beforeMissing = contentRequests;
      const missingResponse = page.waitForResponse(response => isResponse(response, {
        path: '/api/evidence/shot-missing', params: {}
      }));
      await page.click('.timeline-event[data-id="shot-missing"]');
      const missingDetail = await (await missingResponse).json();
      assert.equal(missingDetail.validity, 'invalidated');
      assert.equal(missingDetail.delta_seconds, 73800);
      assert.equal(missingDetail.related_observations[0].id, 'obs-url');
      assert.equal(missingDetail.content_path, '/api/evidence/shot-missing/content');
      await page.locator('#visual-empty').waitFor({ state: 'visible' });
      assert.match(await page.locator('#visual-empty').textContent(), /证据内容不可用/);
      assert.equal(await page.locator('#evidence-image').isHidden(), true);
      assert.equal(await page.locator('#evidence-image').getAttribute('src'), null,
        'missing evidence retained the prior image source');
      assert.equal(contentRequests, beforeMissing, 'missing evidence requested image bytes');
      const missingSearch = cli('search', '--agent-id', 'verify', '--query', 'MISSING_VISUAL_MARKER');
      assert.deepEqual(evidenceIds(missingSearch), ['shot-missing']);
      assert.throws(
        () => cli('evidence', '--agent-id', 'verify', '--evidence-id', 'shot-missing'),
        /CLI evidence failed/
      );
      await savePageEvidence('EvidenceMissing', page);
      recordStep('evidence.missing', 'PASS', {
        evidence_id: 'shot-missing',
        state: missingDetail.validity,
        reason: missingDetail.validity_reason,
        prior_image_source_cleared: true,
        content_requests_unchanged: true,
        independent_cli_metadata_match: true,
        independent_cli_content_rejected: true
      });

      await page.click('.timeline-event[data-id="obs-zh"]');
      await page.locator('#visual-empty').waitFor({ state: 'visible' });
      assert.match(await page.locator('#visual-empty').textContent(), /结构化记录无截图证据/);
      assert.equal(await page.locator('#evidence-image').isHidden(), true);
      assert.equal(await page.locator('#evidence-image').getAttribute('src'), null);
      recordStep('inspect.structured_after_missing', 'PASS', {
        observation_id: 'obs-zh',
        image_hidden: true,
        prior_image_source_cleared: true
      });
    }
  });
}

if (require.main === module) {
  runTimelineSearch(process.argv.slice(2)).then(exitCode => {
    process.exitCode = exitCode;
  }).catch(() => {
    console.error('FAIL');
    process.exitCode = 1;
  });
}

module.exports = { runTimelineSearch };
