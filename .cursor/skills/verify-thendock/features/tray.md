# Native Windows tray and background host

The native tray path is a separate Windows host: one `thendock tray` process
owns the scheduler, one loopback UI server and one `Shell_NotifyIconW` icon.
The menu talks to the same `RecordingController` as the UI. The menu cannot
grant consent, pause for 15 minutes uses the controller clock, and only Exit
ends the server and scheduler.

## Sub-features

- `status`: icon tooltip and disabled menu row report active, paused, consent
  required, denied, unknown or stopped.
- `open`: starts the system browser at the existing loopback UI; repeated Open
  commands do not create another controller or scheduler.
- `pause`: pauses the shared controller; `pause-15m` times out through the same
  controller; `resume` is rejected unless persisted consent is granted.
- `detach`: the UI close button closes only the page surface in tray mode.
  `GET /healthz` and the shared controller remain available until tray Exit.
- `exit`: requests shutdown, removes the icon, closes the UI server and stops
  the scheduler. The command is idempotent under concurrent clicks.
- `single-instance`: a per-data-directory Windows named-mutex guard rejects a
  second native tray host before it can start another scheduler; the lock is
  released when the first host exits.

## Synthetic verification

From the checkout root with PowerShell 7:

```powershell
$env:CARGO_BUILD_JOBS = "2"
cargo test --locked -p thendock-app --lib tray::tests -- --test-threads=1
cargo test --locked -p thendock-app --test tray_cli -- --test-threads=1
cargo test --locked -p thendock-ui --test server_ui -- --test-threads=1
```

The tests use temporary encrypted consent storage, a fake clock and a fake
host callback. They do not create a notification-area icon, open a browser or
capture a desktop. They prove the production command mapping, consent gate,
15-minute timer expiry, repeated open behavior, concurrent exit deduplication,
single-instance acquisition/release, normal close/stop-server behavior, and
detached close while the server/controller remain alive.

## Real Windows acceptance

The native icon, shell menu, browser opening, Explorer restart behavior and
visible shutdown are real-desktop checks. Follow
[the authorized Windows tray checklist](../../../../docs/TRAY_WINDOWS_ACCEPTANCE.md)
only in a separately approved Windows 11 test desktop. This automated map does
not claim that checklist as passed.

| Path | Status | Scope |
|---|---|---|
| Native tray controller, menu model, consent gate and timer | `PASS` | Rust unit tests with real controller and encrypted temp store |
| `tray` CLI rejects `--no-runtime`; help documents production-only host | `PASS` | Isolated subprocess, no notification icon |
| Tray host composition starts one scheduler, reuses two open actions, stops tasks and releases its loopback port | `PASS` | Scripted driver with real `AppRuntime`, UI server and synthetic scheduler hooks |
| Per-data-directory native host mutex rejects a second instance and releases after exit | `PASS` | Windows named-mutex test without creating a tray icon |
| Detached UI close keeps server/controller until host shutdown | `PASS` | In-process loopback HTTP test, no native tray |
| Native Windows icon, menu, browser open and exclusive UI session | `PASS` | Authorized Windows 11 isolated virtual desktop (2026-12-22, candidate `3f40bcd`): real `Shell_NotifyIcon`, menu states, one Edge loopback window, repeated Open, detached UI close/reopen |
| Real screen process/tray resource release and Explorer restart | `PASS` | Authorized Windows 11 run: same tray PID/window across Explorer restart, `TaskbarCreated` icon recovery, active Exit released listener/window and closed the owned UI |

## Gotchas

- Never launch `thendock tray` during automated verification: it creates a
  real notification-area icon. Use the controller and loopback tests above.
- `thendock tray --no-runtime` is rejected by design. `--no-runtime` is only for
  the ordinary isolated UI tests.
- Browser buttons alone do not prove the native tray. A `BLOCKED` real result
  stays blocked until the dedicated checklist has an authorized run.
