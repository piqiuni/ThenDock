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
- `office-suite-selection`: `THENDOCK_OFFICE_SUITE` accepts only
  `auto|microsoft|wps` (unset/empty defaults to `auto`). `auto` prefers
  Microsoft and falls back to WPS only when Microsoft is absent; explicit
  `microsoft`/`wps` never cross-fallback. Invalid values fail closed. Discovery
  uses App Paths, WPS COM `LocalServer32`, public install roots and PATH.
- `office-suite-identity`: the first valid preview binds one suite, executable
  and executable version. Unknown suites, suite/executable mismatches and a
  suite, executable or version change after preview are rejected before launch.
  WPS reads `wps.exe`/`et.exe`/`wpp.exe`,
  never mixes a Microsoft Click-to-Run version into WPS metadata, and launches
  only the exact selected executable and document.
- `version-change`: changed or unknown historical metadata is shown as
  `VersionDiff.changed`; execution opens only the current file and never
  overwrites or rolls it back.
- `office-locator`: Windows production construction attempts position readback
  through a fixed non-interactive PowerShell COM helper attached to the already
  opened document. It selects Microsoft or WPS suite-specific ProgIDs and
  verifies `Application.Path` against the selected executable directory. It
  never creates/opens another Office/WPS instance, saves or edits content.
  Unsupported/unverified positions degrade without a success claim.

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
- `automatic_discovery_prefers_microsoft_and_explicit_suites_never_fall_back`
- `office_suite_identity_mismatch_and_post_preview_switch_never_launch`
- `wps_word_excel_and_powerpoint_launch_exact_executables_and_confirm_once`
- `wps_position_readback_is_required_before_claiming_location_success`

## Real application evidence

The separately authorized Windows procedure and report template are in
[`docs/RESTORE_WINDOWS_ACCEPTANCE.md`](../../../../docs/RESTORE_WINDOWS_ACCEPTANCE.md).
Do not run it on a personal configuration. Chrome, Edge, VS Code, Microsoft
Word/Excel/PowerPoint, and WPS Writer/Spreadsheets/Presentation real launches
and position readback remain separate evidence. They are `BLOCKED` here until
an explicitly authorized dedicated profile supplies observed results.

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
- `PASS` (real Windows launch/open, WPS Office 12.1.0.30323): explicit
  `THENDOCK_OFFICE_SUITE=wps` produced three reopenable previews bound to WPS
  instead of Microsoft Office. Confirmation opened the synthetic DOCX, XLSX
  and PPTX in WPS Writer, Spreadsheets and Presentation with `succeeded` for
  all three and rejected plan replay. Position requests were reported as not
  independently verified for all three, so no location PASS is claimed. The
  virtual desktop was restored and run-owned WPS processes were removed.
- `PASS` (synthetic): Office engine tests confirm Word/Excel/PowerPoint once,
  preserve position requests, reject replays and skip a target removed after
  preview.
- `PASS` (synthetic): suite selection covers Microsoft preference, explicit
  WPS selection with Microsoft also installed, auto fallback, missing WPS,
  invalid values, COM LocalServer32 parsing and versioned install candidates.
- `PASS` (synthetic): WPS tests launch exact `wps.exe`/`et.exe`/`wpp.exe` only,
  bind suite identity across preview/execute, reject wrong/unknown/switched
  suites, confirm once and preserve/read back or conservatively downgrade
  position requests.
- `PASS` (synthetic): the system Office host is tested with a stub; the fixed
  helper script is parsed and checked not to contain Office creation/open or
  command evaluation.
- `PASS`: permission revocation/cancellation through the shared MCP service is
  covered by the existing production-oriented `restore_permissions` tests.
- `BLOCKED`: verified WPS Writer/Spreadsheets/Presentation position readback,
  plus Chrome, VS Code and real Microsoft Office launch/readback. Edge and WPS
  launch evidence above does not substitute for verified Office positions or
  those other applications.

## Gotchas

The default A01 search fixtures have no positive RestoreTarget. A denied preview
is not a successful restore. Never treat an Office preview with
`locate=Partial` as proof of location; only an independently read-back,
`verified=true` result in the authorized desktop checklist counts as real
evidence. `THENDOCK_OFFICE_SUITE` is read at discovery time and the Office
adapter binds its first valid suite; restart the process to change suite.
