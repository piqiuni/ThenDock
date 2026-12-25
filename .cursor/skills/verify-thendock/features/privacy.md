# Privacy

Verify consent, pause and negative capture boundaries without touching a live
desktop. Visible controls are not evidence of recording; read back controller
state, durable consent, scan records/blobs and inspect the bounded runtime.

## Sub-features

- First-use consent: `undecided`, `granted`, `denied`, `unknown`.
- `pause`, `resume`, `lock`, `idle`, `no-runtime`.
- Privacy masking before original PNG, thumbnail, OCR input and persistence.
- Fail-closed handling of excluded or uncertain windows on every display.
- Synthetic privacy sentinel and independent encrypted-thumbnail readback.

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
pwsh -NoProfile -File scripts/test-privacy-acceptance-procedure.ps1
pwsh -NoProfile -File scripts/verify-privacy-sentinel.ps1
cargo test -p thendock-privacy --all-targets --locked
cargo test -p thendock-activity --all-targets --locked
cargo test -p thendock-capture --all-targets --locked
cargo test -p thendock-ui --all-targets --locked
cargo test -p thendock-app --lib --locked
cargo test -p thendock-resource --all-targets --locked
cargo test -p thendock-app --test alpha_privacy_consent --locked -- --test-threads=1
cargo test --workspace --all-targets --locked
npm ci --prefix ./tests/e2e --ignore-scripts --no-audit --no-fund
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
- The standalone synthetic sentinel drops the capture key provider and blob
  store, reloads the wrapped key, and independently decodes both encrypted
  original and thumbnail. It requires the sensitive region to be opaque black
  and the public region to retain its non-black marker in both images, so an
  all-black derivative is a negative failure rather than a pass.
- The sentinel verifies paused, locked, unlocked-still-paused, excluded,
  uncertain and display-disabled contexts create no output, the OCR boundary
  receives only the masked public frame, and structured metadata contains no
  marker. It then persists a synthetic public observation, masked evidence,
  gaps and OCR-index eligibility through production
  `EncryptedSqliteContextStore`, drops key/store instances, reopens them, and
  requires public observation/visual search hits with zero protected-marker
  hits. The raw scan covers the actual SQLite database, encrypted blobs, key
  file and any generated log file. An in-memory-only negative test must fail
  the reopened persistence gate. Production Windows OCR worker and runtime log
  sink are explicitly `BLOCKED`. The same command runs the scheduler
  pause/lock/unlock precedence regression and the user-disabled module recovery
  regression. It does not add an HTTP endpoint or plaintext export.
- Existing encrypted storage remains unchanged when UI consent is exercised
  with `--no-runtime`.
- The dedicated Playwright helper drives the actual DOM controls at desktop and
  mobile widths, checks refusal history visibility, and confirms grant, pause
  and resume never start a capture runtime in `--no-runtime` mode.
- The controlled privacy acceptance launcher
  (`scripts/start-privacy-acceptance-session.ps1`) replaces legacy bare `run`
  instructions with an in-memory per-launch `--session-stdin` pipe session (no
  credential parameters or exports), verifies anonymous `GET /healthz` returns
  `401 session_required`, and keeps unauthorized live launches `BLOCKED` (exit
  `4`). `scripts/test-privacy-acceptance-procedure.ps1` extracts and runs the
  exact documented synthetic invocation, verifies negative stdin/auth/listener/
  cleanup paths, and scans outputs for leaked credentials while leaving real
  Windows lock-screen `BLOCKED`.
- The standalone privacy journey now supplies its one-time bearer and CSRF
  tokens only through the UI child's stdin, sends them in memory with the exact
  loopback Host/Origin, and requires anonymous `/healthz` to return 401 before
  reading the protected health state with the session. Credentials are absent
  from arguments, URLs, environment variables, logs and evidence.

## Local results

| Path | Status | Scope |
|---|---|---|
| Consent startup matrix, persistence, corruption and CLI/UI entries | `PASS` | Synthetic production binaries and temporary encrypted stores |
| Two-runtime cross-store consent reconciliation and manual-pause guard | `PASS` | Two independent production `AppRuntime` objects, encrypted consent/store files, synthetic scheduler hooks |
| High-contention consent reads/writes and Windows atomic replace bounds | `PASS` | Two concurrent readers, 64 transitions, real held-file failure and 20 repeated rounds; synthetic scheduler hooks |
| Controller resume guard, revoke and scheduler non-creation | `PASS` | Synthetic controller, fake clock and scheduler hooks |
| Activity lock/pause/idle gaps and continuous switch metadata | `PASS` | Synthetic activity engine, clock and store |
| Dual display, switch, unknown, lock, pause, mask-before-derivatives | `PASS` | Synthetic frames, encrypted blobs and in-memory metadata sink |
| Synthetic privacy acceptance controlled-session procedure | `SYNTHETIC_PASS` | Extracts and executes the documented `scripts/start-privacy-acceptance-session.ps1 -NoRuntime -DriveSyntheticProcedure` invocation against isolated `thendock.exe`; validates `401 session_required`, pre-consent `403`, decline/history/grant/pause/resume, disabled-module & denied/paused restart persistence, manual-pause guard, negative stdin/auth/listener/authz guards, cleanup isolation, and zero credential leaks; real lock-screen remains `BLOCKED` |
| Synthetic privacy sentinel and independent thumbnail readback | `PASS` | Production masking/capture/encrypted-blob/SQLite/search/OCR-index path in a fresh temporary store; fresh key/store reopen reads original plus thumbnail and public observation/evidence, protected search hits are zero, negative all-black thumbnail and in-memory-only paths fail; actual SQLite/blob/key/log outputs are scanned, paused/lock/unlock/disabled contexts create no output; production OCR worker and runtime log sink remain `BLOCKED` |
| Existing pause/resume/OCR/search UI unit suites | `PASS` | Isolated UI server and synthetic stores |
| Resource-governor recovery preserves a user-disabled module | `PASS` | Synthetic policy clock and signals |
| Playwright `privacy.cjs`: explicit refusal/grant, pause/resume, desktop/mobile | `PASS` | Isolated Edge, `--no-runtime`, synthetic data; one-time session supplied over stdin, anonymous `/healthz` rejected with 401, authenticated origin-bound health read succeeded; scratch cleaned |
| Complete Rust workspace/all targets | `PASS` | Three consecutive clean rounds; one explicit long benchmark remains ignored |
| Project skill search smoke | `FAIL` | Shared baseline UTC/default-date defect tracked by A01; run reported `cleaned: true` |
| Real Windows record/search/image/restart, explicit consent, pause and OCR | `PASS` | Authorized Windows 11 isolated virtual-desktop runs (cross-process consent report on candidate `0f4b2d9`; earlier record/OCR reports were not candidate-bound); synthetic target only |
| Real Windows privacy sentinel and policy masking | `PASS` | Authorized runs: legacy sentinel check on `3f40bcd`, plus full 26/26 controlled-session Path 2B run on unified candidate `8bfec7c4b585890f0902c2188ca432d3b68a5356` (ZIP `ffb346b6f330acb13b950f6e0d8855f019543671aed31daa7c142f1178cfaeef`): `401 session_required`, pre-consent `403` & zero growth, real `Windows.Media.Ocr` public EN/ZH hits (`ocr_text_length=84`), `0` private sentinel hits, `1707x1067` original mask (`sensitive_black_ratio=1.0`, `public_non_black_ratio=0.986729`), encrypted thumbnail blob present (`thumb_blob_count=1`), pause/resume, cross-process decline/restart/grant/manual-pause guard, `11` files / `4` `.tdf` blobs with `0` plaintext leaks and `0` PNG magic headers, clean close & cleanup (`vd` `4 -> 5 -> 4`) |
| Real Windows lock/unlock gap boundary | `BLOCKED` | No guaranteed remote unlock path; no `Win+L` action was attempted; `#25` remains OPEN |
| Real thumbnail independent decode | `SKIPPED` | Authorized UI does not expose encrypted thumbnail content; encrypted thumbnail blob existence was verified on `8bfec7c`, and synthetic independent readback covers the production derivation path |

## Gotchas

- Missing consent and a corrupt/unsupported record are different statuses but
  both fail closed. Do not replace `unknown` with `undecided` in evidence.
- `--no-runtime` proves UI controls and persistence only. It cannot prove that
  the real screen provider or Windows lock events behave correctly.
- No real screenshot, credential, window title, website or personal path may be
  saved as evidence. Use synthetic markers and publish only sanitized reports.
