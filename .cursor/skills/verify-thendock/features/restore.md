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
  to current displays and an inspector failure never claims verification.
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
  position, version changes, removed targets and confirmation replay.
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
- `BLOCKED`: real application versions, dedicated configuration identities and
  actual Microsoft/WPS location readback; no application was started by this
  synthetic suite. Real WPS GUI results are recorded separately by the
  authorized desktop run.

## Gotchas

The default A01 search fixtures have no positive RestoreTarget. A denied preview
is not a successful restore. Never treat an Office preview with
`locate=Partial` as proof of location; only an independently read-back,
`verified=true` result in the authorized desktop checklist counts as real
evidence. `THENDOCK_OFFICE_SUITE` is read at discovery time and the Office
adapter binds its first valid suite; restart the process to change suite.
