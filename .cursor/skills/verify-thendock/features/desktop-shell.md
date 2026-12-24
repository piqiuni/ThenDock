# Independent desktop shell

## Synthetic regression

Run the native-bridge page journey:

```powershell
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature native-shell
```

The harness removes Playwright's context-wide HTTP headers and injects only the
same read-only `window.__THENDOCK_SESSION__` / `window.__THENDOCK_DESKTOP__`
objects and minimal IPC recorder used by the production wry shell. The journey
asserts that the page itself sends Bearer and CSRF headers, keeps credentials
out of URLs, fetches encrypted screenshot bytes into a blob URL, revokes the
object URL when selection changes and sends only fixed theme/close IPC messages.

Rust regressions cover stdin launch parsing, loopback-only endpoint validation,
secret hex entropy, redacted Debug output, argument rejection, JSON-safe script
generation, same-origin navigation and the fixed IPC mapping:

```powershell
cargo test --locked -p thendock-ui --lib session::tests -- --test-threads=1
cargo test --locked -p thendock-ui-webview -- --test-threads=1
```

These are `SYNTHETIC_PASS` evidence only. They do not prove that WebView2 opened
a real window or that its native close released memory and handles.

## Session lifecycle evidence

The independent lifecycle harness uses one fresh tray process, one new isolated
DPAPI data directory and an empty consent state. It never reads a ready URL,
session credential or personal-directory content, and it does not inspect,
parse or persist the tray child's stdout/stderr (those pipes are drained and
discarded). The terminal must be the foreground application when the first
hotkey sample runs; the report records only whether the foreground process was
outside the run-owned tree.

```powershell
pwsh -NoProfile -File scripts/test-desktop-session-lifecycle.ps1
```

The synthetic self-test has no tray, WebView2, window or real desktop side
effect. It exercises residue and missing-metric verdicts, wrong process exits,
known-orphan attribution after a parent exits, bounded cleanup and the
unauthorized `BLOCKED` path. Passing it is `SYNTHETIC_PASS`, not Windows
acceptance. Windows Beta CI runs this same self-test before building the
candidate package, so every pull request exercises the analyzer and negative
fixtures without creating a notification-area icon or a WebView2 window.

The authorized command requires a separately approved dedicated Windows 11
desktop and a candidate-bound campaign:

```powershell
pwsh -NoProfile -File scripts/verify-desktop-session-lifecycle.ps1 `
  -AuthorizedDedicatedEnvironment `
  -ThendockExe C:\isolated\thendock.exe `
  -CampaignId alpha-desktop-01 `
  -CandidateSha256 <64-hex-package-sha256> `
  -CandidateRevision <40-hex-git-commit> `
  -DeviceAlias approved-lab-device-01 `
  -ModuleConfigurationSha256 <64-hex-module-snapshot-sha256> `
  -ExpectedThendockExeSha256 <64-hex-thendock.exe-sha256> `
  -ExpectedThendockUiExeSha256 <64-hex-thendock-ui.exe-sha256> `
  -OutputPath C:\isolated\desktop-session-report.json
```

The package hash remains the campaign identifier supplied to the existing
campaign context. Before any process starts, the harness hashes both actual
executables passed to it, requires the two explicit expected hashes to match,
and writes only their safe basenames and observed SHA-256 values into the
candidate binding. A mismatch exits 2 without a report or desktop operation.

The harness records cold start with no managed listener; tray Open and real
`Ctrl+Alt+K` activation reuse; repeated activation; quick-search and main-window
close; a forced UI-root crash; recovery and restart; a forced tray-host crash;
graceful tray exit; and at least 20 open/close rounds alternating tray Open and
the global hotkey. Every round retains sanitized snapshots of visible window
roles, the full run-owned process tree, loopback listener ports, newly created
`thendock-ui-session-*` directories, handles, private working set and GPU
Process Memory dedicated/shared usage.

Repeated tray and hotkey activation compare the actual visible top-level HWND,
owning UI PID and that process's creation identity for each relevant role.
An unchanged UI process and loopback port do not pass reuse when the window was
destroyed and recreated with a different handle.

The process identity includes the PID creation time. Previously observed
run-owned identities remain attributable after their parent exits, so an
orphaned `thendock-ui.exe` or WebView2 child is reported as residue rather than
being hidden by a root-only lookup. Missing/unknown required metrics, a
non-loopback listener, a missing WebView2 child, a wrong process exit, more than
200 MB private working set, failure to return near-zero dedicated VRAM, or any
residual window/process/listener/temporary profile fails the report. Cleanup can
remove only identities and temporary profile directories observed as belonging
to this run; it never kills by process name or PID alone. Each termination opens
one Win32 process handle, verifies its creation time against the expected
identity on that handle, and only then calls `TerminateProcess` on that same
handle. A reused PID is rejected without affecting the unrelated process.

A temporary profile directory is claimed only when its exact random name maps
to a `thendock-ui.exe` PID whose creation time is live in the same observation.
Cleanup uses only those exact claims. It re-snapshots processes immediately
before removal, refuses to touch a directory if the owner identity is live or
the owning PID is now in use by another process, and rejects reparse points in
the temporary root, claimed directory or descendants.

For a reproducible binary verdict, the dedicated-VRAM gate treats at most 1 MiB
absolute and at most 1 MiB above the cold tray baseline as near zero. The report
also keeps exact per-phase values and does not turn an unavailable GPU counter
into zero. When any owned process exists, an empty `GPUProcessMemory` counter
result is `unknown` and fails. A present counter dataset with no row for an
owned PID is a measured zero; the no-owned-process case is separately labeled
`not_applicable:no_owned_processes`.

Both dedicated-VRAM conditions are evaluated independently. The absolute 1 MiB
ceiling always applies, so returning to an elevated cold baseline cannot relax
that ceiling; the baseline-relative condition is reported with its own failure
code when it is also exceeded.

Raw window titles and window handles are used only in memory for fixed-role
classification and close targeting. Serialized observations contain role counts
only; no title text or handle value is written to the report.

The production `UiProcessChildLauncher` creates a separate unnamed Job Object
for each UI session with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. It starts the UI
child suspended, assigns that exact child to the job, and only then resumes its
threads, so WebView2 descendants can only be created inside the run-owned job.
Job creation, configuration, assignment or thread-resume failure terminates and
reaps the child before the open operation fails. Normal termination terminates
the job and waits for the direct child; if the tray host exits or crashes, the
closed job handle kills any remaining descendants. No global process lookup or
name-based kill is used.

An isolated real Windows test creates two independent parent/descendant trees.
Closing one job handle kills exactly that tree while the other remains alive;
explicit job termination also kills its complete tree. Authorized real
tray-host crash replay remains `BLOCKED` and must not be inferred from this
kernel-level synthetic evidence.

## Real desktop acceptance

Only an explicitly authorized dedicated Windows 11 desktop may run the real
window checklist in [DESKTOP_WINDOWS_ACCEPTANCE.md](../../../../docs/DESKTOP_WINDOWS_ACCEPTANCE.md).
When that environment is unavailable, record `BLOCKED`; never infer `PASS` from
the browser journey, binary presence or package verification.

| Path | Status | Scope |
|---|---|---|
| Desktop lifecycle analyzer and crash-orphan self-test | `PASS` | Windows Beta CI synthetic fixture only; no tray, WebView2 or desktop operation |
| Authorized 20-cycle lifecycle and crash cleanup run | `PASS` (automated lifecycle) | Candidate `8bfec7c4b585890f0902c2188ca432d3b68a5356` (ZIP `ffb346b6f330acb13b950f6e0d8855f019543671aed31daa7c142f1178cfaeef`), isolated Win11 virtual desktop (`4 -> 5 -> 4`), build `26300`, WebView2 `159.0.4402.78`: all 14 phases & `20/20` cycles passed, peak WS `148.461 MB`, max closed WS `2.406 MB`, closed dedicated VRAM `0.0 MB`, `ui_crash` immediate profile reclamation, `host_crash` `KillOnCloseJob` termination, `restart_after_host_crash` product profile reclamation, `tray_exit=0`, `profiles_removed=0` |
| UI process-tree Job Object containment | `PASS` (synthetic + authorized crash replay) | Production suspended-assignment path, isolated two-tree test, and real Win11 `ui_crash` / `host_crash` replay on candidate `8bfec7c` |
| Manual desktop specialties (multi-display mixed DPI, WARP/soft rendering, attended Microsoft Pinyin IME, visual native-theme titlebar check) | `BLOCKED` | Single-display hardware-GPU remote environment without attended interactive operator; `#57` remains OPEN |
