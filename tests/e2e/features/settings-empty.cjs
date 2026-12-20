'use strict';

const { assert, runJourney } = require('../lib/harness.cjs');
const {
  LIGHT_BACKGROUND,
  readSession,
  readThemeState,
  selectTheme,
  waitForTheme
} = require('./settings-support.cjs');

function sessionResponse(page) {
  return page.waitForResponse(response => {
    try {
      const url = new URL(response.url());
      return url.pathname === '/api/session' && response.request().method() === 'GET';
    } catch {
      return false;
    }
  });
}

async function runSettingsEmpty(argv) {
  return runJourney({
    feature: 'settings-empty',
    argv,
    expectedObservationCount: 0,
    requiredEvidence: [
      'SettingsEmpty.png', 'SettingsEmpty.txt',
      'SettingsEmptyRestart.png', 'SettingsEmptyRestart.txt'
    ],
    seed: async ({ cli, recordStep }) => {
      cli('grant', '--bootstrap-admin', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata');
      recordStep('seed.empty', 'PASS', { observations: 0 });
    },
    drive: async ({ page, origin, restartUi, savePageEvidence, recordStep }) => {
      page.setDefaultTimeout(10000);
      await page.emulateMedia({ colorScheme: 'dark' });
      const initialSessionPromise = sessionResponse(page);
      await page.goto(origin);
      const initialSession = await (await initialSessionPromise).json();
      await page.locator('#timeline-grid .empty-timeline').waitFor();
      assert.equal(initialSession.theme, 'system');
      assert.equal(initialSession.stats.observations, 0);
      assert.equal(await page.locator('.timeline-event').count(), 0);
      assert.equal(await page.locator('#stat-observations').textContent(), '0');
      await waitForTheme(page, 'system', 'rgb(18, 22, 20)');
      await savePageEvidence('SettingsEmpty', page);
      recordStep('empty_directory.open', 'PASS', {
        observations: 0,
        application_theme: initialSession.theme,
        empty_state: true
      });

      const light = await selectTheme(page, 'light', LIGHT_BACKGROUND);
      assert.equal(light.attribute, 'light');
      assert.equal((await readSession(page)).theme, 'light');

      const healthBeforeClose = await page.evaluate(async () => {
        const response = await fetch('/healthz', { cache: 'no-store' });
        return response.json();
      });
      assert.equal(healthBeforeClose.runtime.status, 'stopped');
      const closeResponsePromise = page.waitForResponse(response => {
        try {
          return new URL(response.url()).pathname === '/api/window/close' &&
            response.request().method() === 'POST';
        } catch {
          return false;
        }
      });
      await page.click('#close-window');
      const closeResponse = await closeResponsePromise;
      assert.equal(closeResponse.status(), 200);
      const closing = await closeResponse.json();
      assert.equal(closing.closing, true);
      assert.equal(closing.tray.running, true);
      recordStep('window.close.empty', 'PASS', {
        action: 'close_button_click',
        response_closing: true,
        runtime_status: healthBeforeClose.runtime.status,
        in_memory_tray_model_running: closing.tray.running,
        no_runtime: true,
        native_tray: 'not_verified'
      });

      const restartedOrigin = await restartUi({
        requireDifferentPort: true,
        gracefulClose: true
      });
      assert.notEqual(new URL(restartedOrigin).port, new URL(origin).port);
      const restartedSessionPromise = sessionResponse(page);
      await page.goto(restartedOrigin);
      const restartedSession = await (await restartedSessionPromise).json();
      await page.locator('#timeline-grid .empty-timeline').waitFor();
      const restartedTheme = await waitForTheme(page, 'light', LIGHT_BACKGROUND);
      assert.equal(restartedSession.stats.observations, 0);
      assert.equal(restartedSession.theme, 'light');
      assert.equal(restartedTheme.attribute, 'light');
      assert.equal(await page.locator('.timeline-event').count(), 0);
      assert.equal((await readThemeState(page)).pressed[0], 'light');
      await savePageEvidence('SettingsEmptyRestart', page);
      recordStep('empty_directory.restart_new_port', 'PASS', {
        graceful_close_exit_code: 0,
        new_port: true,
        observations: 0,
        application_theme: restartedSession.theme,
        rendered_attribute: restartedTheme.attribute
      });
    }
  });
}

if (require.main === module) {
  runSettingsEmpty(process.argv.slice(2)).then(exitCode => {
    process.exitCode = exitCode;
  }).catch(() => {
    console.error('FAIL');
    process.exitCode = 1;
  });
}

module.exports = { runSettingsEmpty };
