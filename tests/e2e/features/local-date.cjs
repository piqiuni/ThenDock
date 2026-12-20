'use strict';

const { assert, runJourney } = require('../lib/harness.cjs');

function timelineResponseFor(date) {
  return response => {
    try {
      const url = new URL(response.url());
      return url.pathname === '/api/timeline' && url.searchParams.get('date') === date;
    } catch {
      return false;
    }
  };
}

async function runLocalDate(argv) {
  return runJourney({
    feature: 'local-date',
    argv,
    browserTimezone: 'Asia/Shanghai',
    expectedObservationCount: 1,
    requiredEvidence: [
      'LocalDateOldDay.png',
      'LocalDateOldDay.txt',
      'LocalDate.png',
      'LocalDate.txt'
    ],
    seed: async ({ cli, writeScratchJson, recordStep }) => {
      const observedAt = '2026-12-20T20:00:00Z';
      const scene = writeScratchJson('scene.json', {
        schema_version: 1,
        observations: [{
          id: 'obs-local-date',
          device_id: 'synthetic',
          source: { kind: 'editor', adapter: 'fixture-local-date' },
          object_id: 'fixture-local-date',
          observed_at: observedAt,
          recorded_at: observedAt,
          title: 'Local date boundary',
          app: 'EditorBoundary',
          project: 'sample',
          payload: {},
          capabilities: {
            record: 'supported',
            search: 'supported',
            reopen: 'unsupported',
            locate: 'unsupported'
          }
        }],
        snapshots: [],
        visual_evidence: [],
        gaps: []
      });
      const imported = cli('import', scene);
      assert.equal(imported.observations_inserted, 1,
        'local-date scene did not import one observation');
      cli('grant', '--bootstrap-admin', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata');
      recordStep('seed', 'PASS', {
        observations: 1,
        reference_at: observedAt,
        browser_timezone: 'Asia/Shanghai'
      });
    },
    drive: async ({ page, origin, savePageEvidence, recordStep }) => {
      page.setDefaultTimeout(10000);
      const initialResponse = page.waitForResponse(timelineResponseFor('2026-12-21'));
      await page.goto(origin);
      const initial = await (await initialResponse).json();
      assert.equal(new Date(initial.from).toISOString(), '2026-12-20T16:00:00.000Z',
        'Asia/Shanghai local day did not start at the UTC boundary');
      assert.equal(new Date(initial.to).toISOString(), '2026-12-21T16:00:00.000Z',
        'Asia/Shanghai local day did not end at the UTC boundary');
      await page.locator('.timeline-event[data-id="obs-local-date"]').waitFor();
      assert.equal(await page.locator('#date-filter').inputValue(), '2026-12-21',
        'default date did not use the browser-local calendar date');
      recordStep('local_date.default', 'PASS', {
        local_date: '2026-12-21',
        timezone: 'Asia/Shanghai',
        utc_from: '2026-12-20T16:00:00Z',
        utc_to: '2026-12-21T16:00:00Z'
      });

      const oldDayResponse = page.waitForResponse(timelineResponseFor('2026-12-20'));
      await page.locator('#date-filter').fill('2026-12-20');
      const oldDay = await (await oldDayResponse).json();
      assert.equal(new Date(oldDay.from).toISOString(), '2026-12-19T16:00:00.000Z');
      assert.equal(new Date(oldDay.to).toISOString(), '2026-12-20T16:00:00.000Z');
      await page.locator('#timeline-grid .empty-timeline').waitFor();
      await savePageEvidence('LocalDateOldDay', page);
      recordStep('local_date.exclude_outside_utc_range', 'PASS', {
        local_date: '2026-12-20',
        excluded_utc: '2026-12-20T20:00:00Z'
      });

      const resetResponse = page.waitForResponse(timelineResponseFor('2026-12-21'));
      await page.click('#reset-filters');
      const reset = await (await resetResponse).json();
      assert.equal(new Date(reset.from).toISOString(), '2026-12-20T16:00:00.000Z');
      assert.equal(new Date(reset.to).toISOString(), '2026-12-21T16:00:00.000Z');
      await page.locator('.timeline-event[data-id="obs-local-date"]').waitFor();
      assert.equal(await page.locator('#date-filter').inputValue(), '2026-12-21',
        'reset did not restore the browser-local calendar date');
      await savePageEvidence('LocalDate', page);
      recordStep('local_date.reset', 'PASS', {
        local_date: '2026-12-21',
        timezone: 'Asia/Shanghai',
        restored: true
      });
    }
  });
}

if (require.main === module) {
  runLocalDate(process.argv.slice(2)).then(exitCode => {
    process.exitCode = exitCode;
  }).catch(() => {
    console.error('FAIL');
    process.exitCode = 1;
  });
}

module.exports = { runLocalDate };
