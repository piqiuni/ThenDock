'use strict';

const { assert, runJourney } = require('../lib/harness.cjs');
const {
  DARK_BACKGROUND,
  LIGHT_BACKGROUND,
  readSession,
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

async function requireHistory(page) {
  await page.locator('.timeline-event[data-id="settings-obs"]').waitFor();
}

async function runSettings(argv) {
  return runJourney({
    feature: 'settings',
    argv,
    expectedObservationCount: 1,
    requiredEvidence: [
      'SettingsSystem.png', 'SettingsSystem.txt',
      'SettingsLight.png', 'SettingsLight.txt',
      'SettingsDark.png', 'SettingsDark.txt',
      'SettingsRestart.png', 'SettingsRestart.txt',
      'SettingsAbnormalRecovery.png', 'SettingsAbnormalRecovery.txt'
    ],
    seed: async ({ cli, writeScratchJson, recordStep }) => {
      const observedAt = new Date(Date.now() - 60000).toISOString();
      const scene = writeScratchJson('settings-scene.json', {
        schema_version: 1,
        observations: [{
          id: 'settings-obs',
          device_id: 'synthetic-settings',
          source: { kind: 'editor', adapter: 'fixture-settings' },
          object_id: 'fixture-settings',
          observed_at: observedAt,
          recorded_at: observedAt,
          title: 'Synthetic settings history',
          app: 'EditorSettings',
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
      assert.equal(imported.observations_inserted, 1);
      cli('grant', '--bootstrap-admin', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata');
      recordStep('seed', 'PASS', { observations: 1 });
    },
    drive: async ({ page, origin, restartUi, savePageEvidence, recordStep }) => {
      page.setDefaultTimeout(10000);
      await page.emulateMedia({ colorScheme: 'dark' });
      const initialSessionPromise = sessionResponse(page);
      await page.goto(origin);
      const initialSession = await (await initialSessionPromise).json();
      await requireHistory(page);
      assert.equal(initialSession.theme, 'system');
      const initial = await waitForTheme(page, 'system', DARK_BACKGROUND);
      assert.equal(initial.attribute, null);
      assert.equal(initial.pressed[0], 'system');
      assert.equal(initial.colorScheme, 'dark');
      await savePageEvidence('SettingsSystem', page);
      recordStep('theme.system.initial', 'PASS', {
        application_theme: 'system',
        media_scheme: 'dark',
        attribute: 'none',
        background: initial.background
      });

      const light = await selectTheme(page, 'light', LIGHT_BACKGROUND);
      assert.equal(light.attribute, 'light');
      assert.equal(light.colorScheme, 'light');
      assert.equal(light.localCache, 'light');
      assert.equal((await readSession(page)).theme, 'light');
      await savePageEvidence('SettingsLight', page);
      recordStep('theme.light', 'PASS', {
        button_pressed: true,
        attribute: light.attribute,
        background: light.background,
        application_readback: 'light'
      });

      const reloadSessionPromise = sessionResponse(page);
      await page.reload();
      const reloadSession = await (await reloadSessionPromise).json();
      await requireHistory(page);
      const reloaded = await waitForTheme(page, 'light', LIGHT_BACKGROUND);
      assert.equal(reloadSession.theme, 'light');
      assert.equal(reloaded.attribute, 'light');
      recordStep('theme.same_origin_reload', 'PASS', {
        application_readback: reloadSession.theme,
        attribute: reloaded.attribute,
        background: reloaded.background
      });

      const dark = await selectTheme(page, 'dark', DARK_BACKGROUND);
      assert.equal(dark.attribute, 'dark');
      assert.equal(dark.colorScheme, 'dark');
      assert.equal(dark.localCache, 'dark');
      assert.equal((await readSession(page)).theme, 'dark');
      await savePageEvidence('SettingsDark', page);
      recordStep('theme.dark', 'PASS', {
        button_pressed: true,
        attribute: dark.attribute,
        background: dark.background,
        application_readback: 'dark'
      });

      await page.emulateMedia({ colorScheme: 'light' });
      await page.evaluate(() => localStorage.removeItem('thendock-theme'));
      const storageSessionPromise = sessionResponse(page);
      await page.reload();
      const storageSession = await (await storageSessionPromise).json();
      await requireHistory(page);
      const storageRestored = await waitForTheme(page, 'dark', DARK_BACKGROUND);
      assert.equal(storageSession.theme, 'dark');
      assert.equal(storageRestored.localCache, 'dark');
      recordStep('theme.application_over_local_cache', 'PASS', {
        local_cache_removed: true,
        application_readback: storageSession.theme,
        rendered_attribute: storageRestored.attribute
      });

      const systemLight = await selectTheme(page, 'system', LIGHT_BACKGROUND);
      assert.equal(systemLight.attribute, null);
      await page.emulateMedia({ colorScheme: 'dark' });
      const systemDark = await waitForTheme(page, 'system', DARK_BACKGROUND);
      assert.equal(systemDark.pressed[0], 'system');
      assert.equal((await readSession(page)).theme, 'system');
      recordStep('theme.system.follows_media', 'PASS', {
        light_background: systemLight.background,
        dark_background: systemDark.background,
        application_readback: 'system'
      });

      const persistedDark = await selectTheme(page, 'dark', DARK_BACKGROUND);
      assert.equal(persistedDark.attribute, 'dark');
      assert.equal((await readSession(page)).theme, 'dark');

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
      recordStep('window.close', 'PASS', {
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
      await requireHistory(page);
      const restartedTheme = await waitForTheme(page, 'dark', DARK_BACKGROUND);
      assert.equal(restartedSession.theme, 'dark');
      assert.equal(restartedSession.stats.observations, 1);
      assert.equal(restartedTheme.attribute, 'dark');
      await savePageEvidence('SettingsRestart', page);
      recordStep('restart.same_data_new_port', 'PASS', {
        graceful_close_exit_code: 0,
        new_port: true,
        application_theme: restartedSession.theme,
        rendered_attribute: restartedTheme.attribute,
        history_observations: restartedSession.stats.observations
      });

      const lightBeforeAbnormal = await selectTheme(page, 'light', LIGHT_BACKGROUND);
      assert.equal(lightBeforeAbnormal.attribute, 'light');
      const abnormalOrigin = await restartUi({ requireDifferentPort: true });
      assert.notEqual(new URL(abnormalOrigin).port, new URL(restartedOrigin).port);
      const abnormalSessionPromise = sessionResponse(page);
      await page.goto(abnormalOrigin);
      const abnormalSession = await (await abnormalSessionPromise).json();
      await requireHistory(page);
      const recoveredTheme = await waitForTheme(page, 'light', LIGHT_BACKGROUND);
      assert.equal(abnormalSession.theme, 'light');
      assert.equal(abnormalSession.stats.observations, 1);
      assert.equal(recoveredTheme.attribute, 'light');
      await savePageEvidence('SettingsAbnormalRecovery', page);
      recordStep('recovery.abnormal_exit', 'PASS', {
        termination: 'forced_termination',
        new_port: true,
        application_theme: abnormalSession.theme,
        rendered_attribute: recoveredTheme.attribute,
        history_observations: abnormalSession.stats.observations
      });
    }
  });
}

if (require.main === module) {
  runSettings(process.argv.slice(2)).then(exitCode => {
    process.exitCode = exitCode;
  }).catch(() => {
    console.error('FAIL');
    process.exitCode = 1;
  });
}

module.exports = { runSettings };
