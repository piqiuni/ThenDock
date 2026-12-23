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

## Real desktop acceptance

Only an explicitly authorized dedicated Windows 11 desktop may run the real
window checklist in [DESKTOP_WINDOWS_ACCEPTANCE.md](../../../../docs/DESKTOP_WINDOWS_ACCEPTANCE.md).
When that environment is unavailable, record `BLOCKED`; never infer `PASS` from
the browser journey, binary presence or package verification.
