# Module switches and resource release

Verify independent runtime modules, dependency enforcement, persisted switches
and resource fall-back without collecting a real desktop.

## Modules

| Module | Default | Dependency / effect |
|---|---|---|
| `activity` | enabled after recording consent | Activity listener and privacy inventory. |
| `screen_capture` | enabled after recording consent | Requires an effective `activity` module; capture stops when the dependency is disabled. |
| `ocr` | disabled | On-demand Windows.Media.Ocr worker subprocess gated by `ModuleStateSource::availability(Ocr)`; see [local OCR](ocr.md). |
| `indexing` | enabled | Background indexing; deferred by resource policy. |
| `compression` | enabled | Background compression; deferred by resource policy. |
| `agent_adapters` | enabled | Gates agent-source registry access and agent restore items. |
| `restore_adapters` | enabled | Gates restore preview execution in the production backend. |
| `mcp` | enabled | Disabled MCP refuses to start; a running process exits and shuts down pending application work. |

Recording consent remains mandatory even when `activity` and `screen_capture`
are enabled. A corrupt, unknown or unreadable encrypted module record is
`fail_closed`: it has no effective modules, capture is stopped, and the operator
must explicitly reset defaults.

## Production entry points

Use PowerShell 7 with an isolated data directory:

```powershell
thendock --data-dir $env:THENDOCK_DATA_DIR modules --json
thendock --data-dir $env:THENDOCK_DATA_DIR modules --disable activity --json
thendock --data-dir $env:THENDOCK_DATA_DIR modules --enable activity --json
thendock --data-dir $env:THENDOCK_DATA_DIR modules --reset-defaults --json
```

The JSON snapshot reports configured and effective modules, dependency blocks,
policy triggers, a configuration revision and `fail_closed`. The scheduler
re-reads this encrypted record each supervision cycle, so changes made by
another `AppRuntime` or CLI process stop or start tasks without a restart.

`AppRuntime::resource_source()` returns the thread-safe `ModuleStateSource`
used by the scheduler. On-demand workers such as OCR must call
`availability(ResourceModule::Ocr)` before admitting work and re-check it before
continuing each queued item. A disabled or deferred result includes a stable
reason (`user_disabled`, `dependency_disabled`, `policy_deferred` or
`configuration_unavailable`).

Controlled UI sessions consume the same controller through `UiModuleProvider`.
The manage-only endpoints are `GET /api/modules`, `POST /api/modules/toggle`,
`POST /api/modules/reset` and `GET /api/resources`. The module panel always
contains all eight modules in product order with per-module availability
reasons; the resource snapshot adds observation/evidence/gap counts and
boolean/counter capture state without exposing paths or error text. A missing
runtime provider is `unavailable`, and an implicit toggle cannot repair a
corrupt record; only the explicit reset restores defaults.
All four routes are merged into the on-demand session's protected router and
carry the same ephemeral Bearer, Host, Origin, CSRF and CSP checks as the other
management APIs.

The independent WebView2 App renders all eight config/effective states,
dependency blocks, policy reasons and runtime counters in its module/resources
panel. It also registers `Ctrl+Alt+K` on the resident native tray, reuses the
single on-demand UI session, opens a separate always-on-top quick-search window,
and forwards a validated Observation or VisualEvidence target to the main window
after keyboard selection. Repeated activation focuses the same window; Escape
closes and releases it. Credentials remain on stdin and are never placed in
command lines, URLs or IPC payloads. Real global hotkey delivery and WebView2
window behavior remain `BLOCKED` until the authorized desktop is reachable; see
[modules and native quick search](modules-quick-search.md).

## Synthetic verification

```powershell
$env:CARGO_BUILD_JOBS = "2"
cargo test --locked -p thendock-resource --all-targets
cargo test --locked -p thendock-mcp --test lifecycle
cargo test --locked -p thendock-app --test module_lifecycle -- --nocapture
cargo test --locked -p thendock-ui --test module_api -- --test-threads=1
cargo test --locked -p thendock-app --test ui_modules -- --test-threads=1
cargo test --locked -p thendock-app --lib quick_search::tests -- --test-threads=1
cargo test --locked -p thendock-app --test ocr_worker -- --nocapture --test-threads=1
cargo test --locked -p thendock-app --lib production_module_switches_stop_tasks -- --nocapture
cargo test --locked -p thendock-app --lib battery_and_load_recovery -- --nocapture
pwsh -NoProfile -File scripts/test-module-lifecycle.ps1
```

These tests use fake scheduler hooks and temporary encrypted data. They verify:

- another process can disable capture, activity, MCP, adapters or OCR and the
  running production scheduler observes the persisted revision;
- disabling `activity` removes capture through the declared dependency;
- startup/restart preserves configured choices and corrupt records fail closed;
- resource-policy recovery keeps an explicitly disabled module off;
- MCP and adapter entry points reject calls while disabled;
- the controlled UI API requires `manage`, reports all eight modules and their
  dependency/policy reasons, keeps cross-process changes live, reports
  `fail_closed` without repairing implicit toggles, and resets only explicitly;
- the host quick-search coordinator opens once, focuses on repeat activation,
  validates keyboard navigation targets, treats Escape as idempotent and does
  not alter state when command dispatch fails;
- enabled production OCR exposes exactly one hidden worker subprocess, and every
  disable, cancel, timeout, crash recovery, runtime drop and abrupt parent exit
  waits for or causes that worker to terminate;
- an idle interruptible MCP loop returns and shuts down pending application work
  after another runtime disables MCP;
- the same runtime watcher calls `ApplicationService::shutdown` while a
  restore preview or on-demand AI call is blocked, cancels pending work,
  unloads the provider, discards a late provider answer and rejects the next
  queued tool call;
- synthetic module observations require closed, enabled, stable, disabled and
  repeated-cycle phases and zero retained listeners, threads, handles, buffers
  and memory claims at closure.
- the PowerShell measurement entry has valid syntax, rejects unauthorized calls
  and invalid targets with exit code 2, requires an in-memory one-time session
  over a controlled stdin pipe, rejects malformed/wrong/cross-instance/expired
  sessions plus wrong root PIDs and listeners owned by another instance without
  changing module configuration, rejects temporary data paths whose parent chain
  crosses a reparse point, and creates no output directory or file before
  authentication, consent, ownership and running-runtime validation;
- an isolated production `thendock.exe ui --no-runtime` rejects anonymous
  `/healthz` with `401 session_required`, accepts only its own current session,
  exposes runtime state through the authenticated readback, and its arguments,
  readiness file, URLs and captured logs do not contain either secret.
- the module-lifecycle default remains six modules x two cycles = 48 phases;
  the strict aggregate gate rejects a missing observation and cannot be
  overridden by a component ownership diagnostic;
- a persistent diagnostic worker receives each request immediately before the
  unchanged strict phase window; phase completion never waits for it, and an
  unfinished response is marked unavailable rather than extending cadence;
- opaque in-process thread/handle identity snapshots distinguish persistent new
  identities from identities observed only transiently across the bounded
  diagnostic samples; incomplete snapshots are reported as unavailable rather
  than a clean release result;
- the serialized ownership diagnostic contains only generic OS handle type
  names and counts, never PIDs, object addresses, handle values, paths, or
  process command lines.

These are contract and lifecycle checks. Their numeric values are synthetic and
must never be reported as Windows resource measurements.

## Authorized real measurement

The trusted launcher below is for a separately authorized, dedicated Windows
desktop. It refuses to run without explicit authorization, requires a temporary
data directory that already has explicit recording consent and a
`manage,search_metadata` grant for the selected synthetic UI principal, and
never grants either permission itself. It generates a new bearer/CSRF pair in
memory, starts the isolated `thendock.exe ui --session-stdin`, and hands the
same session only through redirected stdin pipes to the UI and the measurement
child. The launcher validates the ReadyFile loopback origin, executable path,
and listener PID before use. Its DataDir must be an existing child of the
Windows temp root with no reparse point in that path or its ancestors; output
directory validation is non-creating and the child creates it only after all
authentication, consent and running-runtime checks pass. It never puts credentials in arguments,
environment variables, files, URLs, report fields, or captured output.

```powershell
pwsh -NoProfile -File scripts/measure-module-lifecycle-session.ps1 `
  -AuthorizedDedicatedEnvironment `
  -ThendockExe C:\isolated\thendock.exe `
  -DataDir C:\isolated\temp-data `
  -OutputDirectory C:\isolated\module-evidence `
  -AgentId module-measurement `
  -OwnershipDiagnosticSamples 3 `
  -OwnershipDiagnosticIntervalMilliseconds 125
```

`scripts/measure-module-lifecycle.ps1` is the lower-level sampling child and
requires `-SessionStdin`; it reads the launcher JSON from its stdin pipe, uses
the authenticated pooled `/healthz` connection for runtime/module/capture
buffer readback, samples each toggle cycle, and restores the original module
configuration in `finally`. A direct invocation without `-SessionStdin`, with
credentials in parameters/files/URLs, or with a wrong, stale, or unrelated
instance session must fail without changing configuration or creating output.
The launcher tries the authenticated `/api/window/close` route on cleanup; if
that grant is unavailable, it terminates only the run-owned UI process tree and
reports `session_cleanup=run_owned_process_termination`.

For each selected module, the report records closed baseline, enabled, stable,
disabled and repeated enable/close phases. Each phase uses
`scripts/measure-windows-beta.ps1` for private working set, normalized CPU and
write-I/O delta, then supplements thread count, handle count, listener count,
captured frame buffer and configured/effective module state from the isolated
process group. The strict `resources_returned` verdict is derived only from the
measured resources, so a configured or effective toggle cannot substitute for
actual release.
Descendants named `conhost.exe` or `OpenConsole.exe` are Windows console hosts,
not product work; both scripts exclude them from product attribution while
recording the excluded names and counts in the report (`target` for the windowed
sampler and each lifecycle observation). Explicitly selected roots remain
included, actual product children such as the OCR worker stay included, and no
memory/thread/handle threshold is changed. UI/tray startup runs an internal,
data-free prewarm child that exits immediately to initialize Windows' one-time
`EtwRegistration`/`Key`/`File` process-creation cache before module baselines;
the OCR integration test verifies every later enable/disable cycle returns to
that exact parent thread and handle count. Even so, isolated local probes can
still see a single transient handle during the first `disabled` phase from
HTTP/OS timing; zero tolerance is retained and the authoritative result requires
a quiet dedicated Windows desktop retest.

Each existing phase also receives a bounded identity-continuity diagnostic. It
does not add, remove or wait inside lifecycle phases. A persistent sidecar
worker starts once before the loop; immediately before the unchanged strict
phase measurement, it receives a request for the configured number of snapshots
of threads (TID plus thread start time) and handles (generic OS type plus opaque
handle/object identity) for the attributed product processes. Strict completion
checks whether the response has already arrived and never waits; an unfinished
response is killed and marked unavailable. Identities are compared only in
memory across baseline, active, first-close and repeated-close observations.
The report exposes safe counts and generic types such as `Event`, `File`,
`Thread` or `Other`, plus conclusions such as
`persistent_new_identity_after_repeat_close`,
`new_identity_cleared_after_repeat_close`,
`aggregate_difference_without_stable_new_identity` or
`ownership_diagnostic_incomplete`. An unavailable diagnostic cannot be treated
as clean, and no diagnostic conclusion changes the authoritative strict
thread/handle/memory/listener/buffer gate.

Handle type mapping briefly calls `DuplicateHandle`, which increments the
kernel object reference count for the copied handle; every duplicate is closed
before a snapshot returns. Object names and paths are never queried. The
system-wide handle buffer, entry count and type-probe work all have fixed hard
caps; exceeding a cap degrades only the diagnostic to unavailable.

A closed phase is marked `not_returned` with explicit reasons when memory,
threads, handles, listeners or buffered bytes exceed baseline beyond the
configured tolerances. A module that shows no resident delta is labelled
`returned_without_observable_resident_delta`; real on-demand work such as OCR
must be exercised separately.

## Status

| Path | Status | Scope |
|---|---|---|
| Encrypted switches, dependency resolution, fail-closed config and restart | `PASS` | Synthetic production runtime and CLI |
| Cross-process live stop/restart for activity and capture | `PASS` | Injected scheduler hooks; no desktop access |
| Adapter/MCP gating and idle MCP cancellation | `PASS` | Synthetic API calls and blocked stub reader |
| Battery/load recovery preserving user-disabled modules | `PASS` | Deterministic clock and resource signals |
| Opaque thread/handle identity continuity diagnostic | `PASS` (synthetic + native isolated self-test) | Six-module 48-phase contract preserved; persistent, transient, incomplete and strict-gate negatives covered; no raw identity is serialized |
| Real per-module process-tree measurement | `FAIL` | Authorized Windows 11 isolated virtual desktop, candidate `3f40bcd`: 6 modules, 48/48 raw phases complete; after module isolation and a persistent health connection, `ocr`/`agent_adapters`/`restore_adapters` return, while `activity` exceeds handles by 1, `screen_capture` exceeds threads by 1-2 and `mcp` exceeds threads by 1 under strict zero tolerance; a Handle64/thread-ID probe shows Activity's own handles and worker thread return exactly |
| Authenticated module measurement transport | `PASS` (synthetic) | Isolated production `--no-runtime`: anonymous/wrong/stale/cross-instance rejection, correct instance readback, capture-buffer response contract, no configuration side effect, and no credential leak in arguments/files/URLs/logs |
| Real OCR worker start/cancel/release | `PASS` (synthetic pixels) | Windows.Media.Ocr with installed local packs; real desktop capture remains `BLOCKED` |

Do not mark the real rows as PASS from synthetic unit tests. The measurement
script validates inputs before toggling and must restore the prior configuration
even after a failed phase.
