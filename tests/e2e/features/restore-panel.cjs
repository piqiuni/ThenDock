'use strict';

const { assert, runJourney } = require('../lib/harness.cjs');

const OBSERVED_AT = '2026-12-18T12:30:00Z';
const DEVICE = 'synthetic-restore-panel-device';

function observation(id, kind, adapter, title, targetKind, targetValue) {
  return {
    id,
    device_id: DEVICE,
    source: { kind, adapter },
    object_id: `object-${id}`,
    observed_at: OBSERVED_AT,
    recorded_at: OBSERVED_AT,
    capabilities: {
      record: 'supported',
      search: 'supported',
      reopen: 'supported',
      locate: 'partial',
    },
    title,
    app: `Synthetic ${kind}`,
    project: 'Restore Panel',
    uri: targetValue,
    searchable_text: `synthetic restore target ${id}`,
    payload: { synthetic: true },
    restore: {
      kind: targetKind,
      value: targetValue,
      app: `Synthetic ${kind}`,
      profile: null,
      executable: null,
      bounds: null,
    },
    version: null,
    git: null,
  };
}

const PLAN_ITEMS = [
  {
    id: 'item-browser',
    observation_id: 'obs-browser',
    adapter_id: 'synthetic-browser',
    title: 'Synthetic browser target',
    source_kind: 'browser',
    disposition: 'reopenable',
    reason: null,
    proposed_action: 'Reopen the current synthetic URL in the isolated profile.',
    current_state: null,
    version_diff: null,
  },
  {
    id: 'item-editor',
    observation_id: 'obs-editor',
    adapter_id: 'synthetic-editor',
    title: 'Synthetic changed file',
    source_kind: 'editor',
    disposition: 'needs_confirmation',
    reason: 'The current file requires explicit confirmation before opening.',
    proposed_action: 'Open the current file version without modifying or rolling it back.',
    current_state: 'synthetic editor state',
    version_diff: {
      changed: true,
      previous: {
        kind: 'git_head',
        value: '1111111111111111111111111111111111111111',
        detail: 'synthetic previous commit',
        observed_at: OBSERVED_AT,
      },
      current: {
        kind: 'git_head',
        value: '2222222222222222222222222222222222222222',
        detail: 'synthetic current commit',
        observed_at: OBSERVED_AT,
      },
      summary: 'Synthetic file and Git head changed after capture.',
    },
  },
  {
    id: 'item-terminal',
    observation_id: 'obs-terminal',
    adapter_id: 'synthetic-terminal',
    title: 'Synthetic terminal workspace',
    source_kind: 'terminal',
    disposition: 'reopenable',
    reason: null,
    proposed_action: 'Open a fresh terminal at the recorded directory.',
    current_state: null,
    version_diff: null,
  },
  {
    id: 'item-agent',
    observation_id: 'obs-agent',
    adapter_id: 'synthetic-agent',
    title: 'Synthetic agent session',
    source_kind: 'agent',
    disposition: 'needs_confirmation',
    reason: 'Opening this session requires the user to confirm the exact target.',
    proposed_action: 'Open the recorded synthetic session without replaying messages.',
    current_state: null,
    version_diff: null,
  },
  {
    id: 'item-file',
    observation_id: 'obs-file',
    adapter_id: 'synthetic-file',
    title: 'Synthetic view-only file',
    source_kind: 'file',
    disposition: 'view_only',
    reason: 'This adapter can only display the captured context.',
    proposed_action: 'No action; captured context remains view-only.',
    current_state: null,
    version_diff: null,
  },
  {
    id: 'item-office',
    observation_id: 'obs-office',
    adapter_id: 'synthetic-office',
    title: 'Synthetic unavailable document',
    source_kind: 'office',
    disposition: 'unavailable',
    reason: 'The synthetic application is not installed in this fixture.',
    proposed_action: 'No action; captured context remains view-only.',
    current_state: null,
    version_diff: null,
  },
];

const RESULTS_BY_ITEM = {
  'item-browser': {
    item_id: 'item-browser',
    status: 'succeeded',
    message: 'Synthetic browser target reopened.',
    verified: true,
  },
  'item-editor': {
    item_id: 'item-editor',
    status: 'failed',
    message: 'Synthetic file could not be opened.',
    verified: false,
  },
  'item-terminal': {
    item_id: 'item-terminal',
    status: 'skipped',
    message: 'Synthetic terminal target is stale.',
    verified: false,
  },
  'item-agent': {
    item_id: 'item-agent',
    status: 'unknown',
    message: 'Synthetic agent session result could not be confirmed.',
    verified: false,
  },
};

function plan(id) {
  return {
    plan: {
      id,
      created_at: '2026-12-18T15:40:00Z',
      items: PLAN_ITEMS,
      warnings: ['Current versions are opened without rollback.'],
    },
    overwrite: false,
  };
}

function json(route, status, body) {
  return route.fulfill({
    status,
    contentType: 'application/json',
    body: JSON.stringify(body),
  });
}

async function runRestorePanel(argv) {
  return runJourney({
    feature: 'restore-panel',
    argv,
    expectedObservationCount: 7,
    requiredEvidence: [
      'RestorePreview.png',
      'RestorePreview.txt',
      'RestorePartial.png',
      'RestorePartial.txt',
      'RestoreConfirm.png',
      'RestoreConfirm.txt',
      'RestoreCancelled.png',
      'RestoreCancelled.txt',
      'RestoreRevoked.png',
      'RestoreRevoked.txt',
    ],
    nativeBridge: true,
    seed: async ({ cli, writeScratchJson, recordStep }) => {
      const scene = {
        schema_version: 1,
        observations: [
          observation(
            'obs-browser', 'browser', 'fixture-browser', 'Synthetic browser target',
            'url', 'https://synthetic.example/restore'
          ),
          observation(
            'obs-editor', 'editor', 'fixture-editor', 'Synthetic changed file',
            'file', 'synthetic://workspace/changed.md'
          ),
          observation(
            'obs-terminal', 'terminal', 'fixture-terminal', 'Synthetic terminal workspace',
            'directory', 'synthetic://workspace'
          ),
          observation(
            'obs-agent', 'agent', 'fixture-agent', 'Synthetic agent session',
            'agent_session', 'synthetic-session-001'
          ),
          observation(
            'obs-file', 'file', 'fixture-file', 'Synthetic view-only file',
            'file', 'synthetic://reference/read-only.md'
          ),
          observation(
            'obs-office', 'office', 'fixture-office', 'Synthetic unavailable document',
            'office_document', 'synthetic://documents/missing.docx'
          ),
        ],
        snapshots: [],
        visual_evidence: [],
        gaps: [],
      };
      scene.observations[1].version = {
        kind: 'file_metadata',
        value: 'sha256:synthetic-before',
        detail: 'synthetic captured file version',
        observed_at: OBSERVED_AT,
      };
      scene.observations[1].git = {
        repository: 'synthetic/repo',
        branch: 'synthetic-branch',
        worktree: 'synthetic-workspace',
        commit: '1111111111111111111111111111111111111111',
      };
      const nonRestoreable = observation(
        'obs-not-restoreable', 'file', 'fixture-notes', 'Synthetic non-restoreable record',
        'file', 'synthetic://workspace/read-only-notes.md'
      );
      nonRestoreable.restore = null;
      scene.observations.push(nonRestoreable);
      const scenePath = writeScratchJson('restore-panel-scene.json', scene);
      const imported = cli('import', scenePath);
      assert.equal(imported.observations_inserted, 7);
      cli(
        'grant', '--bootstrap-admin', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata,restore'
      );
      recordStep('seed.restore_panel', 'PASS', {
        observations: 7,
        restore_targets: 6,
        synthetic: true,
      });
    },
    drive: async ({
      page, origin, savePageEvidence, recordStep, nativeSessionCredentials, assert: check
    }) => {
      page.setDefaultTimeout(12000);
      const credentials = nativeSessionCredentials();
      const requests = { preview: [], confirm: [], cancel: [] };
      let previewCount = 0;

      const recordNativeRequest = async (request, operation) => {
        const headers = await request.allHeaders();
        const body = request.postDataJSON();
        requests[operation].push({
          headers,
          body,
          path: new URL(request.url()).pathname,
          url: request.url(),
        });
        return body;
      };
      const assertNativeRequest = record => {
        check.equal(record.headers.authorization, `Bearer ${credentials.bearer_token}`);
        check.equal(record.headers['x-thendock-csrf'], credentials.csrf_token);
        check.equal(record.url.includes(credentials.bearer_token), false);
        check.equal(record.url.includes(credentials.csrf_token), false);
      };

      await page.route('**/api/restore/**', async route => {
        const request = route.request();
        const path = new URL(request.url()).pathname;
        if (request.method() !== 'POST') {
          return json(route, 405, {
            error: { code: 'method_not_allowed', message: 'synthetic route requires POST' },
          });
        }
        if (path === '/api/restore/preview') {
          const body = await recordNativeRequest(request, 'preview');
          previewCount += 1;
          return json(route, 200, plan(`restore-plan-${previewCount}`));
        }
        if (path === '/api/restore/confirm') {
          const body = await recordNativeRequest(request, 'confirm');
          if (body.plan_id === 'restore-plan-4') {
            return json(route, 403, {
              error: {
                code: 'permission_denied',
                message: 'restore permission was revoked after preview',
              },
            });
          }
          return json(route, 200, {
            plan_id: body.plan_id,
            items: body.approved_item_ids.map(itemId => RESULTS_BY_ITEM[itemId]),
          });
        }
        if (path === '/api/restore/cancel') {
          const body = await recordNativeRequest(request, 'cancel');
          return json(route, 200, { plan_id: body.plan_id, cancelled: true });
        }
        return json(route, 404, {
          error: { code: 'not_found', message: 'unexpected synthetic restore route' },
        });
      });

      await page.goto(origin);
      await page.locator('.timeline-event').first().waitFor();
      check.equal(await page.locator('.timeline-event').count(), 7);

      await page.click('#open-restore-panel');
      await page.locator('#restore-preview').waitFor({ state: 'visible' });
      check.equal(requests.preview.length, 1);
      check.equal(requests.confirm.length, 0);
      check.equal(requests.cancel.length, 0);
      assertNativeRequest(requests.preview[0]);
      check.deepEqual(
        [...requests.preview[0].body.observation_ids].sort(),
        ['obs-agent', 'obs-browser', 'obs-editor', 'obs-file', 'obs-office', 'obs-terminal']
      );
      check.equal(requests.preview[0].body.overwrite, false);
      check.equal(await page.locator('.restore-item').count(), 6);
      check.equal(await page.locator('.restore-item-checkbox:checked').count(), 0);
      check.equal(await page.locator('#restore-confirm').isDisabled(), true);
      check.equal(
        await page.locator('.restore-item[data-item-id="item-browser"]').getAttribute('data-disposition'),
        'reopenable'
      );
      check.equal(
        await page.locator('.restore-item[data-item-id="item-file"] .restore-item-checkbox').isDisabled(),
        true
      );
      check.equal(
        await page.locator('.restore-item[data-item-id="item-office"] .restore-item-checkbox').isDisabled(),
        true
      );
      const previewText = await page.locator('#restore-panel').textContent();
      check.match(previewText, /版本已变化，仅打开当前版本/);
      check.match(previewText, /Synthetic file and Git head changed after capture/);
      check.match(previewText, /不会覆盖或回滚当前内容/);
      check.match(previewText, /仅查看/);
      check.match(previewText, /不可用/);
      await savePageEvidence('RestorePreview', page);
      recordStep('restore.preview', 'PASS', {
        preview_requests: 1,
        confirm_requests_before_action: 0,
        cancel_requests_before_action: 0,
        visible_items: 7,
        planned_items: 6,
        actionable_items: 4,
        default_selected: 0,
        overwrite_requested: false,
        native_auth: true,
        external_launch_calls: 0,
      });

      const checkbox = itemId => page.locator(
        `.restore-item[data-item-id="${itemId}"] .restore-item-checkbox`
      );
      await checkbox('item-browser').check();
      await checkbox('item-editor').check();
      await checkbox('item-agent').check();
      check.equal(await page.locator('.restore-item-checkbox:checked').count(), 3);
      await checkbox('item-agent').uncheck();
      check.equal(await page.locator('.restore-item-checkbox:checked').count(), 2);
      check.equal(await page.locator('#restore-confirm').isEnabled(), true);
      await page.click('#restore-confirm');
      await page.locator('.restore-result[data-item-id="item-editor"]').waitFor();
      check.equal(requests.confirm.length, 1);
      assertNativeRequest(requests.confirm[0]);
      check.equal(requests.confirm[0].body.plan_id, 'restore-plan-1');
      check.deepEqual(requests.confirm[0].body.approved_item_ids, [
        'item-browser', 'item-editor'
      ]);
      check.equal(requests.confirm[0].body.second_confirmation, false);
      const partialStatuses = await page.locator('.restore-result').evaluateAll(nodes =>
        Object.fromEntries(nodes.map(node => [node.dataset.itemId, node.dataset.status]))
      );
      check.deepEqual(partialStatuses, {
        'item-browser': 'succeeded',
        'item-editor': 'failed',
      });
      check.match(
        await page.locator('.restore-result[data-item-id="item-browser"]').textContent(),
        /独立验证：是/
      );
      check.match(
        await page.locator('.restore-result[data-item-id="item-editor"]').textContent(),
        /失败[\s\S]*独立验证：否/
      );
      check.equal(await page.locator('.restore-result').count(), 2);
      check.equal(await page.locator('.restore-result[data-item-id="item-terminal"]').count(), 0);
      check.equal(await page.locator('.restore-result[data-item-id="item-agent"]').count(), 0);
      check.equal(await page.locator('.restore-unselected').count(), 2);
      check.match(await page.locator('#restore-notice').textContent(),
        /成功 1[\s\S]*跳过 0[\s\S]*失败 1[\s\S]*结果未知 0/);
      check.equal(await page.locator('#restore-confirm').isDisabled(), true);
      check.equal(await page.locator('#restore-cancel').isDisabled(), true);
      await savePageEvidence('RestorePartial', page);
      const confirmsAfterPartial = requests.confirm.length;
      await page.evaluate(() => {
        const button = document.getElementById('restore-confirm');
        button.disabled = false;
        button.click();
      });
      await page.waitForTimeout(100);
      check.equal(requests.confirm.length, confirmsAfterPartial);
      recordStep('restore.partial', 'PASS', {
        plan_id: 'restore-plan-1',
        checked_items: 2,
        unchecked_actionable_items: 2,
        approved_item_ids: ['item-browser', 'item-editor'],
        statuses: ['succeeded', 'failed'],
        unselected_results: ['item-terminal', 'item-agent'],
        failure_isolated: true,
        replay_blocked: true,
        external_launch_calls: 0,
      });

      await page.click('#restore-close');
      await page.locator('#restore-panel').waitFor({ state: 'hidden' });
      await page.click('#open-restore-panel');
      await page.locator('#restore-preview').waitFor({ state: 'visible' });
      check.equal(requests.preview.length, 2);
      assertNativeRequest(requests.preview[1]);
      check.equal(requests.preview[1].body.overwrite, false);
      for (const itemId of ['item-browser', 'item-editor', 'item-terminal', 'item-agent']) {
        await checkbox(itemId).check();
      }
      check.equal(await page.locator('.restore-item-checkbox:checked').count(), 4);
      await page.click('#restore-confirm');
      await page.locator('.restore-result[data-item-id="item-agent"]').waitFor();
      check.equal(requests.confirm.length, confirmsAfterPartial + 1);
      assertNativeRequest(requests.confirm.at(-1));
      check.equal(requests.confirm.at(-1).body.plan_id, 'restore-plan-2');
      check.deepEqual(requests.confirm.at(-1).body.approved_item_ids, [
        'item-browser', 'item-editor', 'item-terminal', 'item-agent'
      ]);
      check.equal(requests.confirm.at(-1).body.second_confirmation, false);
      const resultStatuses = await page.locator('.restore-result').evaluateAll(nodes =>
        Object.fromEntries(nodes.map(node => [node.dataset.itemId, node.dataset.status]))
      );
      check.deepEqual(resultStatuses, {
        'item-browser': 'succeeded',
        'item-editor': 'failed',
        'item-terminal': 'skipped',
        'item-agent': 'unknown',
      });
      check.match(
        await page.locator('.restore-result[data-item-id="item-browser"]').textContent(),
        /独立验证：是/
      );
      check.match(
        await page.locator('.restore-result[data-item-id="item-editor"]').textContent(),
        /失败[\s\S]*独立验证：否/
      );
      check.match(
        await page.locator('.restore-result[data-item-id="item-terminal"]').textContent(),
        /已跳过/
      );
      check.match(
        await page.locator('.restore-result[data-item-id="item-agent"]').textContent(),
        /结果未知/
      );
      check.match(await page.locator('#restore-notice').textContent(),
        /成功 1[\s\S]*跳过 1[\s\S]*失败 1[\s\S]*结果未知 1/);
      check.equal(await page.locator('#restore-confirm').isDisabled(), true);
      check.equal(await page.locator('#restore-cancel').isDisabled(), true);
      await savePageEvidence('RestoreConfirm', page);
      const confirmsAfterSuccess = requests.confirm.length;
      await page.evaluate(() => {
        const button = document.getElementById('restore-confirm');
        button.disabled = false;
        button.click();
      });
      await page.waitForTimeout(100);
      check.equal(requests.confirm.length, confirmsAfterSuccess);
      recordStep('restore.confirm', 'PASS', {
        plan_id: 'restore-plan-2',
        checked_items: 4,
        unchecked_items: 2,
        statuses: ['succeeded', 'failed', 'skipped', 'unknown'],
        verified_flags: { succeeded: true, failed: false, skipped: false, unknown: false },
        failure_isolated: true,
        replay_blocked: true,
        external_launch_calls: 0,
      });

      await page.click('#restore-close');
      await page.locator('#restore-panel').waitFor({ state: 'hidden' });
      await page.click('#open-restore-panel');
      await page.locator('#restore-preview').waitFor({ state: 'visible' });
      check.equal(requests.preview.length, 3);
      assertNativeRequest(requests.preview[2]);
      check.equal(requests.preview[2].body.overwrite, false);
      check.equal(await page.locator('#restore-confirm').isDisabled(), true);
      await page.click('#restore-cancel');
      await page.locator('#restore-notice').waitFor({ state: 'visible' });
      check.equal(requests.cancel.length, 1);
      assertNativeRequest(requests.cancel[0]);
      check.equal(requests.cancel[0].body.plan_id, 'restore-plan-3');
      check.equal(requests.confirm.length, confirmsAfterSuccess);
      check.match(await page.locator('#restore-notice').textContent(), /计划已取消，未启动任何目标/);
      check.equal(await page.locator('#restore-confirm').isDisabled(), true);
      check.equal(await page.locator('#restore-cancel').isDisabled(), true);
      await savePageEvidence('RestoreCancelled', page);
      const cancelsAfterPlanThree = requests.cancel.length;
      await page.evaluate(() => {
        const button = document.getElementById('restore-confirm');
        button.disabled = false;
        button.click();
      });
      await page.waitForTimeout(100);
      check.equal(requests.confirm.length, confirmsAfterSuccess);
      recordStep('restore.cancel', 'PASS', {
        plan_id: 'restore-plan-3',
        cancel_requests: 1,
        confirm_requests_unchanged: true,
        replay_blocked: true,
        external_launch_calls: 0,
      });

      await page.click('#restore-close');
      await page.locator('#restore-panel').waitFor({ state: 'hidden' });
      await page.click('#open-restore-panel');
      await page.locator('#restore-preview').waitFor({ state: 'visible' });
      check.equal(requests.preview.length, 4);
      assertNativeRequest(requests.preview[3]);
      for (const itemId of ['item-browser', 'item-editor', 'item-terminal', 'item-agent']) {
        await checkbox(itemId).check();
      }
      await page.click('#restore-confirm');
      await page.locator('#restore-error').waitFor({ state: 'visible' });
      check.match(await page.locator('#restore-error').textContent(),
        /restore permission was revoked after preview/);
      check.equal(requests.confirm.length, confirmsAfterSuccess + 1);
      assertNativeRequest(requests.confirm.at(-1));
      check.equal(requests.confirm.at(-1).body.plan_id, 'restore-plan-4');
      check.equal(await page.locator('.restore-result').count(), 0);
      check.equal(await page.locator('#restore-confirm').isDisabled(), true);
      check.equal(await page.locator('#restore-cancel').isEnabled(), true);
      await savePageEvidence('RestoreRevoked', page);
      const confirmsAfterDenial = requests.confirm.length;
      await page.evaluate(() => {
        const button = document.getElementById('restore-confirm');
        button.disabled = false;
        button.click();
      });
      await page.waitForTimeout(100);
      check.equal(requests.confirm.length, confirmsAfterDenial);
      await page.click('#restore-cancel');
      await page.locator('#restore-notice').waitFor({ state: 'visible' });
      check.equal(requests.cancel.length, cancelsAfterPlanThree + 1);
      assertNativeRequest(requests.cancel.at(-1));
      check.equal(requests.cancel.at(-1).body.plan_id, 'restore-plan-4');
      check.match(await page.locator('#restore-notice').textContent(), /计划已取消/);
      recordStep('restore.permission_revocation', 'PASS', {
        plan_id: 'restore-plan-4',
        confirm_denied: true,
        permission_error_visible: true,
        results_rendered: false,
        replay_blocked: true,
        plan_cancelled_after_denial: true,
        external_launch_calls: 0,
      });
    },
  });
}

if (require.main === module) {
  runRestorePanel(process.argv.slice(2)).then(exitCode => {
    process.exitCode = exitCode;
  }).catch(() => {
    console.error('FAIL');
    process.exitCode = 1;
  });
}

module.exports = { runRestorePanel };
