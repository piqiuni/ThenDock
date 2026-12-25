# Settings, theme and restart persistence

The `settings` journey checks application-owned theme persistence, same-origin
reload, a real close-button shutdown and recovery on a new loopback port. The
`settings-empty` journey repeats the open, close and new-port restart on a fresh
data directory with no observations. Both use only synthetic data, a fresh Edge
profile and `--no-runtime`.

## Sub-features

- `theme-system`, `theme-light`, `theme-dark`: click each native segmented
  button, require the matching `aria-pressed` state, HTML theme attribute and
  computed `body` background; for `system`, change the emulated OS color scheme
  and require the rendered colors to follow it without changing preference.
- `application-persistence`: `POST /api/theme` persists the preference through
  the production app's encrypted JSON settings store and returns the stored
  value. `GET /api/session` is the independent application readback.
- `browser-cache`: `localStorage["thendock-theme"]` is only an origin-specific
  paint cache. Removing it before reload must still restore the application
  preference from `/api/session`.
- `close-window`: click `#close-window`, accept only HTTP 200 with
  `closing=true`, and wait for the UI child to exit naturally with code 0 and
  release its listener. A failed or timed-out exit is `GRACEFUL_CLOSE_FAILED`.
- `restart-new-port`: launch the same data directory on a different dynamic
  port and require the same history, persisted theme and rendered appearance.
- `empty-directory`: start with zero observations, require the empty timeline
  and zero counts, persist a theme, close normally, then verify theme and empty
  history after a new-port restart.
- `abnormal-recovery`: after the normal-close checks pass, terminate only the
  isolated child to simulate an abnormal exit, restart on the same data
  directory and require the last persisted theme and history to remain intact.

## How to run

From the repository root with PowerShell 7:

```powershell
$env:CARGO_BUILD_JOBS = "2"
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature settings
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature settings-empty
pwsh -NoProfile -File scripts/verify.ps1 -Mode CI
```

The feature reports record each action, computed style, API readback, normal
exit code, port change, history counts, termination mode and cleanup. They
retain synthetic PNG/ARIA evidence under the printed `artifacts/verification/`
directory.

## Cross-port limit

The application preference is tied to the data directory, not to a browser
origin, so theme selection survives a new loopback port. Browser `localStorage`
is still origin-specific and is not evidence of application persistence. A
recycled port can briefly expose the prior origin's cached theme before
`/api/session` supplies the authoritative value. Filter choices, selection,
scroll position and other transient page state are not promised across a port
or process change.

## Recorded results

On 2026-12-21 against the task branch:

- `PASS`: system/light/dark buttons, computed colors, same-origin reload,
  application readback and local-cache removal.
- `PASS`: close-button request followed by natural UI exit code 0 and listener
  release, then same-data/new-port restart with one synthetic history record
  and the persisted dark theme.
- `PASS`: empty-directory open, persisted light theme, normal close and
  new-port restart with zero observations.
- `PASS`: explicitly marked `forced_termination` abnormal-exit recovery with
  the previously persisted light theme and history intact.
- `SKIPPED`: native Windows tray/background lifecycle (#30), real desktop
  capture, authorized Windows 11 acceptance and resource budgets.

The no-runtime health readback must remain `stopped`. The close response's
in-memory tray model does not prove a native tray exists or continues recording;
that capability is owned by A07.
