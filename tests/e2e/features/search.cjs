'use strict';

const { assert, runJourney } = require('../lib/harness.cjs');

async function runSearch(argv) {
  return runJourney({
    feature: 'search',
    argv,
    expectedObservationCount: 2,
    requiredEvidence: [
      'Quartz.png',
      'Quartz.txt',
      'MissingXYZ.png',
      'MissingXYZ.txt'
    ],
    seed: async ({ cli, writeScratchJson, recordStep }) => {
      const observations = ['Quartz plan', 'Cobalt notes'].map((title, index) => {
        const time = new Date(Date.now() - (index + 1) * 60000).toISOString();
        return {
          id: `obs-${index}`,
          device_id: 'synthetic',
          source: { kind: 'editor', adapter: `fixture-${index}` },
          object_id: `fixture-${index}`,
          observed_at: time,
          recorded_at: time,
          title,
          app: `Editor${index}`,
          project: 'sample',
          payload: {},
          capabilities: {
            record: 'supported',
            search: 'supported',
            reopen: 'unsupported',
            locate: 'unsupported'
          }
        };
      });
      const scene = writeScratchJson('scene.json', {
        schema_version: 1,
        observations,
        snapshots: [],
        visual_evidence: [],
        gaps: []
      });
      const imported = cli('import', scene);
      assert.equal(imported.observations_inserted, 2,
        'synthetic scene did not import two observations');
      cli('grant', '--bootstrap-admin', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata');
      recordStep('seed', 'PASS', { observations: 2 });
    },
    drive: async ({ page, origin, restartUi, savePageEvidence, recordStep }) => {
      page.setDefaultTimeout(10000);
      await page.goto(origin);
      const box = page.locator('#search-input');
      await page.locator('.timeline-event[data-id="obs-0"]').waitFor();
      const hits = page.locator('.search-hit');
      for (const [term, expected] of [['Quartz', ['Quartz plan']], ['MissingXYZ', []]]) {
        await box.fill(term);
        await box.press('Enter');
        await page.locator('#timeline-summary').filter({ hasText: term }).waitFor();
        assert.deepEqual(await hits.locator('strong').allTextContents(), expected);
        if (!expected.length) {
          await page.locator('#timeline-grid .empty-timeline').waitFor();
        }
        await savePageEvidence(term, page);
        recordStep(`search.${expected.length ? 'hit' : 'miss'}`, 'PASS', {
          term,
          result_titles: expected
        });
      }
      await box.press('Escape');
      await page.locator('.timeline-event[data-id="obs-0"]').waitFor();
      assert.equal(await box.inputValue(), '',
        'escape did not clear the search field');
      recordStep('search.clear', 'PASS', { timeline_restored: true });

      const restartedOrigin = await restartUi({ requireDifferentPort: true });
      assert.notEqual(new URL(restartedOrigin).port, new URL(origin).port,
        'restarted UI reused the original port');
      await page.goto(restartedOrigin);
      await page.locator('.timeline-event[data-id="obs-0"]').waitFor();
      assert.equal(await box.inputValue(), '',
        'search input changed after the isolated restart');
      recordStep('search.same_data_after_restart', 'PASS', {
        same_data: true,
        new_port: true,
        runtime_status: 'stopped'
      });
    }
  });
}

if (require.main === module) {
  runSearch(process.argv.slice(2)).then(exitCode => {
    process.exitCode = exitCode;
  }).catch(() => {
    console.error('FAIL');
    process.exitCode = 1;
  });
}

module.exports = { runSearch };
