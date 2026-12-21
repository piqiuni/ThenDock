# Restore

Verify preview-first planning, one-shot confirmation and fail-closed application
identity checks without opening a user browser, editor, Office document or Agent
session. All automated evidence uses injected launchers/probes and synthetic
targets in fresh temporary state.

## Sub-features

- `permission`: preview and confirm require the shared `restore` grant; a
  confirmation rechecks the current grant, cancels on external revocation and
  never calls the restore backend after denial.
- `cancel`: preview and explicit cancellation perform no launch. A cancelled or
  already-confirmed plan cannot be replayed.
- `browser`: Chrome and Edge remain separate; matching browser/profile/window is
  required, existing tabs/windows are reused before launching, positions adapt
  to current displays and an inspector failure never claims verification. A
  recorded absolute `user_data_dir` may bind a launch to an isolated browser
  profile root; relative/control-character paths are rejected and the path is
  not repeated in the human-readable proposed action.
- `vscode`: workspace, workspace file, files, profile and editor positions are
  preserved; matching windows/files are reused; missing or removed files are
  skipped and a later failure is verified before claiming success.
- `office`: Word reading position, Excel sheet/cell and PowerPoint slide are
  passed only after the engine's one-shot confirmation. The engine-normalized
  plan ID must still resolve the previewed action. Cancellation, a missing
  document or a changed target never launches content chosen from history.
- `version-change`: changed or unknown historical metadata is shown as
  `VersionDiff.changed`; execution opens only the current file and never
  overwrites or rolls it back.
- `office-locator`: Windows production construction attempts position readback
  through a fixed non-interactive PowerShell COM helper attached to the already
  opened document. It never creates/opens another Office instance or edits
  content. Unsupported/unverified positions degrade without a success claim.

## Synthetic commands

Run from this checkout with pwsh 7:

```powershell
$env:CARGO_BUILD_JOBS = "2"
cargo test --locked -p thendock-restore -- --test-threads=1
cargo test --locked -p thendock-terminal-office -- --test-threads=1
cargo test --locked -p thendock-mcp --test restore_permissions -- --test-threads=1
pwsh -NoProfile -File scripts/verify.ps1 -Mode CI
```

Key regression names:

- `preview_explains_dispositions_and_cancel_has_no_side_effects`
- `chrome_and_edge_keep_browser_and_profile_identity_separate`
- `confirmation_revalidates_target_and_skips_file_removed_after_preview`
- `restore_engine_confirms_word_excel_and_powerpoint_once_with_normalized_item_ids`
- `engine_cancel_and_changed_target_never_launch_after_preview`
- `restore_is_previewed_owned_and_confirmed`

## Real application evidence

The separately authorized Windows procedure and report template are in
[`docs/RESTORE_WINDOWS_ACCEPTANCE.md`](../../../../docs/RESTORE_WINDOWS_ACCEPTANCE.md).
Do not run it on a personal configuration. Chrome, Edge, VS Code, Word, Excel
and PowerPoint real launches and position readback remain `BLOCKED` until that
profile supplies explicit authorization and observed evidence.

## Recorded results

- `PASS` (synthetic): browser and VS Code engine tests cover identity, reuse,
  position, version changes, removed targets, isolated browser profile roots
  and confirmation replay.
- `PASS` (real Windows, Edge 159.0.4402.72): a run-owned
  `--user-data-dir` and unique profile opened a synthetic loopback page. Native
  UIA inspection read the localized omnibox and selected tab without side
  effects. Confirmation reused the single existing tab, returned
  `verified=true`, and a replayed plan was rejected with the window/tab count
  still 1/1. Focus was reported as unsupported because the only matching tab
  was already selected. The virtual desktop was restored and all run-owned
  Edge processes were removed.
- `PASS` (synthetic): Office engine tests confirm Word/Excel/PowerPoint once,
  preserve position requests, reject replays and skip a target removed after
  preview.
- `PASS` (synthetic): the system Office host is tested with a stub; the fixed
  helper script is parsed and checked not to contain Office creation/open or
  command evaluation.
- `PASS`: permission revocation/cancellation through the shared MCP service is
  covered by the existing production-oriented `restore_permissions` tests.
- `BLOCKED`: Chrome, VS Code, and real WPS/Word/Excel/PowerPoint launches and
  position readback. Edge real evidence above does not substitute for those
  applications.

## Gotchas

The default A01 search fixtures have no positive RestoreTarget. A denied preview
is not a successful restore. Never treat an Office preview with
`locate=Partial` as proof of location; only an independently read-back,
`verified=true` result in the authorized desktop checklist counts as real
evidence.
