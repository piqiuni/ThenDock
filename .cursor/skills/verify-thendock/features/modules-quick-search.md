# Modules and native quick search

This journey covers the independent App's resource-control panel and its
keyboard-driven quick-search surface without opening personal applications.

```powershell
$env:CARGO_BUILD_JOBS = "2"
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature modules-quick-search
```

The runner is `tests/e2e/features/modules-quick-search.cjs`. It uses the
production binary, a fresh encrypted temporary store, a synthetic observation
and PNG, an isolated Edge profile and the native stdin-session bridge.

## Checked behavior

- The module panel lists all eight modules, preserves configured state while
  reporting effective state, and shows `activity` -> `screen_capture`
  dependency blocking immediately after `activity` is disabled.
- Explicit reset restores defaults. A synthetic `fail_closed` response renders
  the warning and disables every switch until an explicit reset succeeds.
- The resources section is populated from the controlled session API and does
  not expose filesystem paths or arbitrary error text.
- `/quick-search.html` performs authenticated search through the injected
  browser credential bridge. It renders Chinese, filename and punctuation
  results with Arrow Up/Down selection, Enter target IPC and Escape close IPC.
- The main window bridge selects an Observation or a VisualEvidence target and
  loads its authenticated evidence without credentials entering a URL or IPC
  message.

## Native host coverage

Rust tests cover Ctrl+Alt+K registration/unregistration on the production tray
lifecycle, one on-demand UI session reused for quick commands, repeated
activation focusing the same overlay, validated navigation targets and
idempotent dismissal. The WebView2 shell creates an independent always-on-top
window and keeps host commands on the existing stdin pipe.

`PASS` means synthetic browser/E2E or headless host coverage only. Real
Microsoft Pinyin candidate-window placement, OS-global hotkey delivery from
another foreground application and the real WebView2 window remain subject to
[the Windows desktop acceptance](../../../../docs/DESKTOP_WINDOWS_ACCEPTANCE.md)
when the authorized remote host is reachable.
