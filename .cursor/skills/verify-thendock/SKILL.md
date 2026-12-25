---
name: verify-thendock
description: Verify ThenDock Windows timeline, search, privacy, settings and restore behavior using the local UI and CLI. Use for synthetic regression checks and acceptance evidence.
---

Read [the feature index](features/README.md) and the requested journey first.
Use Windows pwsh 7 from this checkout's root. Never attach to an existing app,
user browser, personal history or Agent store. No live recording or restore execution.

## Launch

Requires Git, Rust MSVC, Node 22+, npm and installed Edge. The unified entry
installs the pinned `playwright-core` dependency from
`tests/e2e/package-lock.json`; it stays outside the Windows Beta package.

```powershell
pwsh -NoProfile -File scripts/verify.ps1 -Mode Quick
pwsh -NoProfile -File scripts/verify.ps1 -Mode CI
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature search
```

`Quick` is the developer search subset. `CI` runs every feature required by the
manifest: search, `Asia/Shanghai` local-date, timeline-search,
evidence-inspector, settings, settings-empty, the native-shell page bridge,
modules-quick-search and restore-panel. `Feature` chooses one or more indexed
journeys. Each run owns its encrypted temporary store, loopback port, isolated
Edge profile and stopped runtime; missing runners and failed steps exit nonzero.
The direct search wrapper uses the same shared harness:

```powershell
npm ci --prefix ./tests/e2e --ignore-scripts --no-audit --no-fund
node .cursor/skills/verify-thendock/scripts/search.cjs
```

It builds `cargo build --locked --bin thendock`, imports two synthetic observations
into a new `THENDOCK_DATA_DIR`, grants `verify` metadata search and management
only there, and launches `thendock ui --session-stdin --agent-id verify
--no-runtime --bind 127.0.0.1:0 --ready-file <run-specific file> --duration 90`.
The helper supplies the ephemeral launch JSON only over the child's stdin; never
put that credential in an argument, URL, environment variable or log. Never omit
`--no-runtime`. Each run owns its port, Edge context and scratch data.

Release-candidate resource and clean-machine gates are separate from this
synthetic UI suite:

```powershell
pwsh -NoProfile -File scripts/test-windows-beta-release-gates.ps1
```

That command validates gate rules with explicit `synthetic_fixture` inputs only.
See [Alpha release gates](features/release-gates.md) for the authorized real
commands. It never substitutes for five real 8-hour scenarios or a clean
Windows 11 install/uninstall run.

## Doctor

Before navigation require the ready URL to be loopback with a listener owned by
the child. Read `GET /healthz` there: ok, schema 2, two observations and stopped
runtime. Wait for the seeded timeline event before typing. On trouble rerun from
a fresh seed; never substitute a user instance or initialize it with `doctor`.

## Drive

The helper executes [search](features/search.md). For additional journeys use
the indexed Playwright steps in [timeline-search](features/timeline-search.md)
inside the same isolated lifecycle before teardown. Keep mutations in separate
runs. No internal state setters or mocked search.
CLI/MCP shared authorization has a separate production-binary test:

```powershell
cargo test --locked -p thendock-app --test beta_app production_binaries_share_encrypted_state_and_authorization -- --exact
```

Native Windows tray verification is split from browser verification. Do not start
`thendock tray` in automated runs because it creates a notification-area icon.
Use the synthetic controller/HTTP commands in [native tray](features/tray.md);
real icon, menu and Explorer behavior require the separately authorized
[Windows tray checklist](../../../docs/TRAY_WINDOWS_ACCEPTANCE.md).

## Evidence

Check exit 0, the printed `PASS`, unchanged record counts and retained evidence
under `artifacts/verification/<uuid>/`. Unified runs contain aggregate
`report.json` and `report.md` plus `<feature>/report.json`, both PNGs and ARIA
text. Feature runs must identify `thendock.verification_feature`; suite runs
must identify `thendock.verification_suite`. Report the revision, action,
observed state and independent readback per entry. Only synthetic artifacts may
be shared after review. Never publish keys, paths, raw stores or private
screenshots. This is not native, release or resource evidence.

## Cleanup

The harness closes only its fresh Edge profile, stops only its child handle and
removes only its verified `tmp/verify-<uuid>[-<feature>]` directory even on
assertion failures. Evidence is outside scratch and is retained. On interruption
wait for the bounded server to exit, verify ownership and inspect that exact
scratch path. Report residue or policy blocks; never kill by name.

## Helpers

[search.cjs](scripts/search.cjs) is a compatibility wrapper over
[`tests/e2e/features/search.cjs`](../../../tests/e2e/features/search.cjs).
The shared lifecycle and report contract live in
[`tests/e2e/README.md`](../../../tests/e2e/README.md). Temporary test
passphrases and the fast test KDF are for synthetic input only. Do not use this
run for encryption performance measurements or as proof of graceful shutdown.
