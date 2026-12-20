---
name: verify-thendock
description: Verify ThenDock Windows timeline, search, privacy, settings and restore behavior using the local UI and CLI. Use for synthetic regression checks and acceptance evidence.
---

Read [the feature index](features/README.md) and the requested journey first.
Use Windows pwsh 7 from this checkout's root. Never attach to an existing app,
user browser, personal history or Agent store. No live recording or restore execution.

## Launch

Requires Git, Rust MSVC, Node 22+, npm and installed Edge. Once per checkout:

```powershell
npm install --prefix ./artifacts/verify-tools --no-save --ignore-scripts --no-audit --no-fund playwright-core@1.56.1
```

Run the self-contained search smoke:

```powershell
node .cursor/skills/verify-thendock/scripts/search.cjs
```

It builds `cargo build --locked --bin thendock`, imports two synthetic observations
into a new `THENDOCK_DATA_DIR`, grants `verify` metadata search and management
only there, and runs `thendock ui --agent-id verify --no-runtime --bind 127.0.0.1:0
--ready-file <run-specific file> --duration 90`. The helper supplies the path.
Never omit `--no-runtime`. Each run owns its port, Edge context and scratch data.

## Doctor

Before navigation require the ready URL to be loopback with a listener owned by
the child. Read `GET /healthz` there: ok, schema 2, two observations and stopped
runtime. Wait for the seeded timeline event before typing. On trouble rerun from
a fresh seed; never substitute a user instance or initialize it with `doctor`.

## Drive

The helper executes [search](features/search.md). For additional journeys use
the indexed Playwright steps inside the same isolated lifecycle before teardown.
Keep mutations in separate runs. No internal state setters or mocked search.
CLI/MCP shared authorization has a separate production-binary test:

```powershell
cargo test --locked -p thendock-app --test beta_app production_binaries_share_encrypted_state_and_authorization -- --exact
```

## Evidence

Check exit 0, `PASS`, `cleaned: true`, unchanged record counts, both PNGs and
ARIA text in the printed `artifacts/verification/<uuid>/` alongside `report.json`.
Report the revision, action, observed state and independent readback per entry.
Only synthetic artifacts may be shared after review. Never publish keys, paths,
raw stores or private screenshots. This is not native, release or resource evidence.

## Cleanup

The helper closes its browser, stops only its child and removes its verified
`tmp/verify-<uuid>` directory even on assertion failures. Do not delete evidence.
On interruption wait for the bounded server to exit, verify ownership and inspect
that exact scratch path. Report residue or policy blocks; never kill by name.

## Helpers

[search.cjs](scripts/search.cjs) owns the full run above. Its temporary test
passphrase and fast test KDF are for synthetic input only. Do not use this
run for encryption performance measurements or as proof of graceful shutdown.
