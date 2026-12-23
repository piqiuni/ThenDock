# Restore

Verify preview-first planning, one-shot confirmation and fail-closed application
identity checks without opening a user browser, editor, Office document or Agent
session. All automated evidence uses injected launchers/probes and synthetic
targets in fresh temporary state.

## Sub-features

- `permission`: preview requires the shared `search_metadata` grant; confirm
  requires `restore`. Confirmation rechecks the current grant, cancels on
  external revocation and never calls the restore backend after denial. The
  engine also compares the opaque preview state, version diff, and proposed
  action after revalidation; identity or version drift fails closed and requires
  a fresh preview before execution.
- `cancel`: an owner may explicitly cancel a pending plan with a current
  `search_metadata` grant. Preview and cancellation perform no launch. A
  cancelled or already-confirmed plan cannot be replayed.
- `ui-api`: the authenticated management service exposes preview, selective
  one-time confirmation and cancellation at `/api/restore/preview`,
  `/api/restore/confirm` and `/api/restore/cancel`. It forwards to the shared
  `ApplicationService`, returns `VersionDiff` warnings unchanged and preserves
  per-item `succeeded`/`failed`/`skipped`/`unknown` results.
- `ui-panel`: the timeline's Restore plan panel previews only currently visible
  observations with a restore target, renders every disposition and reason,
  highlights changed versions, supports a true checkbox subset, cancellation
  and per-item outcomes, and blocks replay after completion, cancellation or a
  permission error. The synthetic browser journey is `restore-panel`.
- `browser`: Chrome and Edge remain separate; matching browser/profile/window is
  required, existing tabs/windows are reused before launching, positions adapt
  to current displays and an inspector failure never claims verification. A
  recorded absolute `user_data_dir` may bind a launch to an isolated browser
  profile root; relative/control-character paths are rejected and the path is
  not repeated in the human-readable proposed action.
- `vscode`: workspace, workspace file, files, profile and editor positions are
  preserved. Every VS Code preview requires a read-only content hash in addition
  to metadata; a missing hash or hashing error makes restore unavailable before
  launch instead of silently accepting metadata-only identity. Confirmation
  rejects identity or version drift instead of silently adopting a changed
  target. Full paths, not basenames, bind same-named files to their workspace.
  A unique matching window may be reused. Ambiguous matches create one isolated
  new window; when more targets remain, execution waits within a bounded
  timeout, excludes every baseline window ID, independently verifies a unique
  new matching window and focuses it before issuing any `--reuse-window`
  command. Without that proof, every remaining reuse command is withheld.
  The Windows backend reads only the fixed `status.editor.selection` automation
  item inside the window's bottom status-bar strip, requires exactly one text
  value, and attaches it only when exactly one selected tab has one resolved
  file path. Content decoys, untitled tabs, missing selection state, and
  multiple or conflicting status items never supply a position. Launch
  arguments are not proof. Missing, out-of-bounds, unavailable, or stale
  positions open only the available object (without `--goto`) and report
  `verified=false`.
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
  through a fixed non-interactive PowerShell COM helper embedded from
  `office_position_helper.ps1`. Direct restore binds the launched process id
  and the process creation time captured immediately after spawn. A
  single-instance handoff is allowed only when a strict pre-launch readback
  proved the exact document was not already open and exactly one
  suite/executable-directory/version/process-creation-time server and exact
  document can be proven after launch. It enumerates the running object table,
  rejects ambiguous, reused, disappeared or differently identified
  processes/documents, and never attaches a pre-existing window merely because
  its path happens to match. It never creates/opens another Office/WPS
  instance, saves or edits content. Word page, paragraph/offset, scroll and
  combined snapshots, Excel workbook/sheet/cell, and PowerPoint
  presentation/slide must each pass a second independent read. Multiple
  document windows and unsupported, unavailable, mismatched or unverified
  results degrade without a success claim.
- `office-suites`: Microsoft Word/Excel/PowerPoint and WPS
  Writer/Spreadsheets/Presentation are recorded separately with the selected
  executable and exact observed version. WPS without an observed executable
  version is rejected before the helper runs; opening a document in one suite
  never counts as verified position readback for another suite or version.

## Synthetic commands

Run from this checkout with pwsh 7:

```powershell
$env:CARGO_BUILD_JOBS = "2"
cargo test --locked -p thendock-restore -- --test-threads=1
cargo test --locked -p thendock-terminal-office -- --test-threads=1
cargo test --locked -p thendock-mcp --test restore_permissions -- --test-threads=1
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature restore-panel
pwsh -NoProfile -File scripts/verify.ps1 -Mode CI
```

Key regression names:

- `preview_explains_dispositions_and_cancel_has_no_side_effects`
- `chrome_and_edge_keep_browser_and_profile_identity_separate`
- `confirmation_revalidates_target_and_skips_file_removed_after_preview`
- `confirmation_rejects_changed_preview_identity_without_execute`
- `confirmation_rejects_changed_preview_version_diff_without_execute`
- `same_named_files_are_bound_to_the_recorded_workspace_not_the_basename`
- `ambiguous_multi_window_matches_open_a_new_window_without_touching_either`
- `out_of_bounds_position_opens_only_the_object_and_never_claims_location`
- `editor_status_readback_parses_only_bounded_english_and_chinese_coordinates`
- `editor_status_readback_rejects_content_decoys_and_ambiguous_items`
- `ambiguous_windows_wait_for_and_verify_a_new_window_before_reuse_launch`
- `unverified_new_window_withholds_every_reuse_launch`
- `required_content_hash_missing_or_failing_degrades_before_launch`
- `content_hash_failure_after_preview_blocks_confirmation_without_launch`
- `restore_engine_confirms_word_excel_and_powerpoint_once_with_normalized_item_ids`
- `engine_cancel_and_changed_target_never_launch_after_preview`
- `restore_is_previewed_owned_and_confirmed`
- `cancel_restore_is_owner_checked_audited_and_cannot_be_replayed`
- `restore_http_flow_is_preview_first_selective_revocable_and_non_replayable`
- `automatic_discovery_prefers_microsoft_and_explicit_suites_never_fall_back`
- `office_suite_identity_mismatch_and_post_preview_switch_never_launch`
- `wps_word_excel_and_powerpoint_launch_exact_executables_and_confirm_once`
- `wps_position_readback_is_required_before_claiming_location_success`
- `helper_synthetic_contract_covers_ambiguity_unavailable_and_readback`
- `missing_launch_process_is_rejected_before_the_com_helper_runs`
- `system_launcher_captures_process_creation_time_with_the_pid`
- `helper_baseline_entry_rejects_invalid_identity_without_touching_office`

## Real application evidence

The separately authorized Windows procedure and report template are in
[`docs/RESTORE_WINDOWS_ACCEPTANCE.md`](../../../../docs/RESTORE_WINDOWS_ACCEPTANCE.md).
Do not run it on a personal configuration. Chrome, Edge, VS Code, Microsoft
Word/Excel/PowerPoint, and WPS Writer/Spreadsheets/Presentation real launches
and position readback require separate evidence from an explicitly authorized
dedicated profile. Observed results are recorded below; unverified positions
remain `BLOCKED`.

## Recorded results

- `PASS` (synthetic): browser and VS Code engine tests cover identity, reuse,
  position, version changes, removed targets, isolated browser profile roots
  and confirmation replay.
- `PASS` (synthetic, #87): VS Code tests cover immutable preview
  identity/version confirmation, same-named files in separate workspaces,
  ambiguous multi-window handling, out-of-bounds and unavailable positions,
  bounded inspection timeout, required content-hash failures, staged new-window
  verification before reuse, and UIA content-decoy/untitled-tab rejection.
  Native tests use the `NativeEditorInspector` backend contract and a temporary
  project; no real Visual Studio Code window was launched.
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
- `PASS` (real Windows, Edge 159.0.4402.78): after restricting WMI command-line
  discovery to the target executable, the isolated profile again passed
  side-effect-free preview, verified reuse, replay rejection and single
  window/tab counts. Two additional unopened targets verified that revocation
  and MCP cancellation both block confirmation without adding a window, tab or
  browser root process.
- `PASS` (real Windows, Google Chrome 159.0.8154.113): an isolated
  `--user-data-dir` and unique profile passed the same preview, verified reuse,
  replay, revocation and cancellation checks with one window/tab and no
  run-owned process left.
- `PASS` (real Windows launch/reuse, VS Code 1.151.1 Portable): a dedicated
  portable `data` directory and synthetic workspace opened exactly one native
  window whose title confirmed both `synthetic-workspace` and `sample.txt`.
  Preview had no process/window side effects and replay returned `not_found`
  without a new PID. The line/column request remained `verified=false`; the
  product conservatively reported that the window might still be starting and
  did not claim location success.
- `PASS` (real Windows launch, WPS Office 12.1.0.30323): with the bounded
  position-helper wait raised to 30 seconds for initial WPS startup, all three
  synthetic documents again returned `succeeded`; replay, revocation and
  cancellation were rejected without new run-owned processes. All three
  positions remained explicitly `verified=false`.
- `PASS` (real Windows launch, Microsoft Office 16.0.19127.20154): explicit
  `THENDOCK_OFFICE_SUITE=microsoft` bound Word, Excel and PowerPoint (not WPS).
  After first-run initialization, all three synthetic documents returned
  `succeeded`; replay, revocation and cancellation were rejected and run-owned
  processes were removed. Position readback remained `0/3 verified`; the first
  cold run reported Excel/PowerPoint execution `unknown` on timeout, so the
  suite is not marked position-complete or closed.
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
  command evaluation. Its PowerShell contract uses synthetic objects to cover
  one exact target, a same-name document in another directory, duplicate
  ambiguous targets, unavailable targets, exact-path process selection, WPS
  version absence, Word page/paragraph/selection/scroll mismatch, Excel
  workbook/sheet/cell mismatch and PowerPoint presentation/slide mismatch.
  Injected candidate/process orchestration cases cover direct identity,
  multiple applications with one owned process, disappearance and pid reuse,
  a target opening during polling, timeout, per-attempt and final process
  uniqueness, strict known-closed/known-open baseline reads, live or exited
  bootstrap handoff, multiple possible servers and multiple document windows.
- `PASS` (isolated real-process snapshot): the production
  `Get-ProcessSnapshotForTarget` keeps the requested pid's creation time while
  another same-name process exists, and returns no creation time for an exited
  launcher while a same-name server remains alive. Only isolated PowerShell
  test processes are used; no Office/WPS is launched.
- `PASS` (synthetic): confirmed restore requests carry the launched process id
  plus creation time and observed component version into the platform restorer;
  a known-closed baseline is required for handoff, and missing process
  identity, creation time or WPS version is rejected before any COM helper
  runs.
- `PASS`: permission revocation/cancellation through the shared MCP service is
  covered by the existing production-oriented `restore_permissions` tests.
- `BLOCKED`: real authorized Visual Studio Code position readback through the
  Windows UIA backend. Synthetic parser and backend-contract tests do not prove
  that the installed VS Code version exposes its selected tab and status-bar
  coordinate exactly as expected.
- `BLOCKED`: verified WPS Writer/Spreadsheets/Presentation, Microsoft
  Word/Excel/PowerPoint position readback. Browser
  launch/reuse is covered for Edge and Chrome; opening a document is not a
  substitute for verified Office or editor positions. The strengthened target
  binding and independent readback must be re-run on the authorized desktop
  with the final candidate; prior builds do not verify this implementation.

## Gotchas

The default A01 search fixtures have no positive RestoreTarget. A denied preview
is not a successful restore. Never treat an Office preview with
`locate=Partial` as proof of location; only an independently read-back,
`verified=true` result in the authorized desktop checklist counts as real
evidence. `THENDOCK_OFFICE_SUITE` is read at discovery time and the Office
adapter binds its first valid suite; restart the process to change suite.
Offsets require a recorded paragraph and are bounded to that paragraph.
Ambiguous windows/documents, unavailable or reused target processes, version
mismatches and missing WPS versions all report fixed unverified status codes;
do not translate them into location success. A handoff is not verified from a
directory match alone: its launch baseline must be `KnownClosed`, and the
server identity, version and exact document must remain unique at return and
before final success.
