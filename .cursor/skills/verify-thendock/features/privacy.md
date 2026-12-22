# Privacy

Verify consent, pause and negative capture boundaries without touching a live
desktop. Visible controls are not evidence of recording; read back controller
state, durable consent, scan records/blobs and inspect the bounded runtime.

## Sub-features

- First-use consent: `undecided`, `granted`, `denied`, `unknown`.
- `pause`, `resume`, `lock`, `idle`, `no-runtime`.
- Privacy masking before original PNG, thumbnail, OCR input and persistence.
- Fail-closed handling of excluded or uncertain windows on every display.

## How to get to it

The local UI starts with a compact recording-consent strip. `同意并开始记录`
is the only UI resume path that grants consent. `继续不记录` persists denial.
The footer pause control stays disabled until consent is granted. Existing
history remains searchable while recording is undecided, denied or paused.

The equivalent explicit CLI entry points are:

```powershell
thendock consent --grant --json
thendock consent --decline --json
```

## Driving it with the isolated UI

Preconditions: a fresh synthetic `THENDOCK_DATA_DIR`, a synthetic Manage grant,
`ui --no-runtime`, and an isolated browser context. Never grant consent while a
real runtime or real desktop provider is attached during automated checks.

1. Before consent, require `/healthz` runtime `stopped`; require
   `/api/session` `tray.consent == "undecided"`, `tray.paused == true`,
   `#consent-panel` visible and `#tray-pause` disabled.
2. Attempt `POST /api/tray {"paused":false}`. Require HTTP 403 and unchanged
   consent/paused state.
3. Click `#consent-decline`. Require `consent == "denied"`, `paused == true`, no
   blobs or evidence added, and an independent search still returns the seeded
   synthetic history. This choice is available before consent is granted and
   stays visible so the user may change their decision.
4. Click `#consent-grant` (or send `POST /api/consent
   {"decision":"grant"}`). Require `consent == "granted"`, `paused == false`,
   hidden consent strip, and runtime still `stopped` in `--no-runtime` mode.
5. Use the now-enabled pause/resume control and confirm both state changes
   without a runtime. Close through the UI endpoint, wait for the owned child,
   and verify its scratch path was removed.
6. Reopen the same isolated data directory to confirm the last decision
   persisted. A denied restart can be exercised in a second fresh directory by
   clicking `#consent-decline` and reopening after close.

Do not call the pause action a consent grant. Do not test real lock-screen,
multi-display or pixel masking here; those require the separately approved flow
in [PRIVACY_WINDOWS_ACCEPTANCE.md](../../../../docs/PRIVACY_WINDOWS_ACCEPTANCE.md).

## Automated synthetic evidence

Run with pwsh 7 from the checkout root:

```powershell
cargo test -p thendock-privacy --all-targets --locked
cargo test -p thendock-activity --all-targets --locked
cargo test -p thendock-capture --all-targets --locked
cargo test -p thendock-ui --all-targets --locked
cargo test -p thendock-app --lib --locked
cargo test -p thendock-resource --all-targets --locked
cargo test -p thendock-app --test alpha_privacy_consent --locked -- --test-threads=1
cargo test --workspace --all-targets --locked
node .cursor/skills/verify-thendock/scripts/privacy.cjs
```

The focused tests verify:

- No-argument, `run`, `ui`, and both with `--no-runtime`, start no activity or
  capture task before consent. Denial and corrupted consent remain paused while
  synthetic history stays searchable.
- Two independent `AppRuntime` instances share one encrypted store. A running
  scheduler sees external `denied`, `undecided` and corrupted/`unknown`
  transitions within one supervisor poll, stops activity/capture, and leaves
  tick/runtime counters unchanged. A new `granted` transition starts once; a
  manual pause is not undone by repeated reads or new `granted` saves. Restart
  after denial creates no tasks.
- Two high-frequency readers contend with 64 explicit consent transitions
  on the real Windows encrypted file. Every write must complete without
  `Access is denied`, every observed snapshot must belong to a saved transition,
  and no reader may observe corruption or state regression.
- A synthetic two-display sequence switches active display, flips a sensitive
  window to visibility `unknown`, locks and pauses. Masked original PNG,
  thumbnail, OCR input, metadata and serialized gaps contain no sentinel;
  excluded/uncertain frames create no blob or evidence.
- Existing encrypted storage remains unchanged when UI consent is exercised
  with `--no-runtime`.
- The dedicated Playwright helper drives the actual DOM controls at desktop and
  mobile widths, checks refusal history visibility, and confirms grant, pause
  and resume never start a capture runtime in `--no-runtime` mode.

## Local results

| Path | Status | Scope |
|---|---|---|
| Consent startup matrix, persistence, corruption and CLI/UI entries | `PASS` | Synthetic production binaries and temporary encrypted stores |
| Two-runtime cross-store consent reconciliation and manual-pause guard | `PASS` | Two independent production `AppRuntime` objects, encrypted consent/store files, synthetic scheduler hooks |
| High-contention consent reads/writes and Windows atomic replace bounds | `PASS` | Two concurrent readers, 64 transitions, real held-file failure and 20 repeated rounds; synthetic scheduler hooks |
| Controller resume guard, revoke and scheduler non-creation | `PASS` | Synthetic controller, fake clock and scheduler hooks |
| Activity lock/pause/idle gaps and continuous switch metadata | `PASS` | Synthetic activity engine, clock and store |
| Dual display, switch, unknown, lock, pause, mask-before-derivatives | `PASS` | Synthetic frames, encrypted blobs and in-memory metadata sink |
| Existing pause/resume/OCR/search UI unit suites | `PASS` | Isolated UI server and synthetic stores |
| Resource-governor recovery preserves a user-disabled module | `PASS` | Synthetic policy clock and signals |
| Playwright `privacy.cjs`: explicit refusal/grant, pause/resume, desktop/mobile | `PASS` | Isolated Edge, `--no-runtime`, synthetic data; scratch cleaned |
| Complete Rust workspace/all targets | `PASS` | Three consecutive clean rounds; one explicit long benchmark remains ignored |
| Project skill search smoke | `FAIL` | Shared baseline UTC/default-date defect tracked by A01; run reported `cleaned: true` |
| Real Windows record/search/image/restart, explicit consent, pause and OCR | `PASS` | Authorized Windows 11 isolated virtual-desktop runs (cross-process consent report on candidate `0f4b2d9`; earlier record/OCR reports were not candidate-bound); synthetic target only |
| Real Windows privacy sentinel and policy masking | `PASS` | Authorized run on candidate `3f40bcd`: stored 1707×1067 evidence masked 100% on the sensitive half, public OCR marker hit once, private marker absent from search and plaintext data/logs |
| Real Windows lock/unlock gap boundary | `BLOCKED` | No guaranteed remote unlock path; no lock action was attempted |
| Real thumbnail independent decode | `SKIPPED` | Authorized UI does not expose encrypted thumbnail content; shared production capture regression verifies mask-before-thumbnail derivation |

## Gotchas

- Missing consent and a corrupt/unsupported record are different statuses but
  both fail closed. Do not replace `unknown` with `undecided` in evidence.
- `--no-runtime` proves UI controls and persistence only. It cannot prove that
  the real screen provider or Windows lock events behave correctly.
- No real screenshot, credential, window title, website or personal path may be
  saved as evidence. Use synthetic markers and publish only sanitized reports.
