# ThenDock E2E Harness

This directory owns the shared synthetic verification lifecycle introduced by
Alpha A01. Feature tasks add journeys and manifest entries; they do not fork
the process, browser or report plumbing.

## Stable entry points

Run from the repository root with PowerShell 7:

```powershell
pwsh -NoProfile -File scripts/verify.ps1 -Mode Quick
pwsh -NoProfile -File scripts/verify.ps1 -Mode CI
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature search
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature timeline-search
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature evidence-inspector
```

`Quick` runs the short developer profile, `CI` runs every feature required by
the continuous integration profile, and `Feature` accepts one or more manifest
feature names. A run is successful only when its selected features pass,
required CI coverage is complete, reports are retained and scratch cleanup
passes. Failures, blocks and missing required or requested runners exit
nonzero.

The project-local search wrapper remains available:

```powershell
npm ci --prefix ./tests/e2e --ignore-scripts --no-audit --no-fund
node .cursor/skills/verify-thendock/scripts/search.cjs
```

It calls the same `search` journey. The unified entry installs the pinned
dependency under `tests/e2e/node_modules`; that directory is ignored and is
not copied by `scripts/build-windows-beta.ps1`.

## Manifest

`manifest.json` schema version 1 has three stable collections:

- `profiles.quick` and `profiles.ci` list feature names to run.
- `required_features` names features that must appear in `profiles.ci` and
  have a runner.
- `features.<name>.runner` is a path relative to this directory.

An incomplete or inconsistent manifest fails `manifest.coverage`. A selected
feature without a runner is recorded as `NOT_IMPLEMENTED`.

To add a journey, create `features/<name>.cjs` that calls
`runJourney` from `lib/harness.cjs`, then add its manifest entry and profile
membership. Its feature name must match `^[a-z0-9][a-z0-9-]*$`. Journey code
owns synthetic fixtures and assertions. Changes to `lib/harness.cjs`, report
fields or cleanup rules are shared-contract changes and belong with the
verification entry owner.

## Journey helper

`runJourney` accepts:

- `feature`, `argv`, `expectedObservationCount` and optional `browserTimezone`
  (default `UTC`);
- `seed(context)`, run before the isolated UI starts;
- `drive(context)`, which also receives the fresh `page` and loopback `origin`;
- `requiredEvidence`, a list of non-empty files that must exist in the proof
  directory;
- optional `expectedRecordCountDelta` for a journey whose explicit action changes
  encrypted record counts (for example `{ "visual_evidence": -1 }` after a
  confirmed deletion); without it, counts must remain unchanged;
- optional `nativeBridge` (default `false`), which removes Playwright context
  HTTP headers and injects the same read-only session/Desktop IPC bridge used
  by the production wry shell. The `native-shell` journey uses it to prove
  that the page itself sends Bearer/CSRF and loads evidence through blob URLs.

Callbacks receive `cli`, `putBlob`, `writeScratchJson`, `writeScratchText`,
`writeScratchBytes`, `savePageEvidence`, `restartUi`, `recordStep` and
`assert`. `cli` always invokes the freshly built `thendock` binary with
`--json`; its command name, not arguments or environment, is recorded.
`putBlob(id, bytes)` runs the source-only `thendock-app` example
`thendock-e2e-seed` against the same isolated data directory and passphrase, so
a journey can import genuine PNG bytes through the production encrypted blob
store. The example is not a production CLI command and is not copied into the
Windows Beta payload.
`savePageEvidence` writes a PNG and Playwright ARIA snapshot. `restartUi`
stops only the current UI child, verifies its listener is released, and starts
a new `--no-runtime` UI on the same data directory with a fresh dynamic port;
it returns the new loopback origin. Passing `{ requireDifferentPort: true }`
retries a bounded number of times if the operating system immediately reuses
the prior port. `{ gracefulClose: true }` never calls `kill`: it waits for the
child to exit naturally with code 0 after the journey clicks the real close
control. The default remains a bounded forced termination and is reported as
`forced_termination`; graceful shutdown is reported as `graceful_close`.
`recordStep` accepts only synthetic metadata.

## Isolation lifecycle

Every invocation creates a fresh UUID namespace with:

- an evidence directory under `artifacts/verification/<run-id>/` and a scratch
  directory under `tmp/verify-<run-id>[-<feature>]`;
- a clean `THENDOCK_*` environment, random per-run passphrase and fast
  synthetic KDF;
- an ephemeral loopback port selected by the production UI process;
- a fresh persistent Edge profile under the scratch directory, routed to its
  own loopback origin only. Journeys default to UTC and may declare the real
  timezone under test; the `local-date` journey uses `Asia/Shanghai`.

Before navigation, the harness requires a loopback ready URL, a TCP listener
owned by the exact child PID, and healthy schema 2 metadata with stopped
runtime. The production command always includes `--no-runtime`.

Cleanup closes only the Playwright context it created, stops only its child
handle, checks that the listener is released, verifies the exact scratch path
is not a link or outside repository `tmp`, and removes only that path.
Evidence lives outside scratch and is retained after both success and failure.
No raw exception text, local path, passphrase or database is written to the
reports.

## Report schema

Suite reports are `artifacts/verification/<run-id>/report.json` and
`report.md`. Schema version 1 and `kind = "thendock.verification_suite"` are
stable. Reports contain:

- `run_id`, source `revision`, `mode`, UTC timestamps, `synthetic: true`;
- `isolation`, declaring per-run data, ephemeral passphrase, dynamic loopback
  port, isolated browser profile and stopped runtime;
- overall `status`, `selected_features`, `missing_required_features`;
- ordered `steps` with a status in `PASS`, `FAIL`, `BLOCKED`, `SKIPPED` or
  `NOT_IMPLEMENTED`;
- `cleanup` with `status`, `scratch_removed` and `evidence_retained`;
- `feature_reports`, mapping each executed feature to its relative JSON path.

Feature reports live under `<run-id>/<feature>/report.json`, use schema version
1 and `kind = "thendock.verification_feature"`, and contain the same revision,
timestamp, step and cleanup fields plus the sanitized `failure` code. The
aggregate `report.md` is generated from the same data.

The CI profile currently runs `search` (deterministic UTC text smoke),
`local-date` (Asia/Shanghai default/reset plus UTC boundary), `timeline-search`
(granularity, filters, cross-day records, dense same-lane collision layout,
cancelled/out-of-order query responses, safe gap rendering, real synthetic PNG
selection, intentional missing-image isolation and independent CLI readback),
`evidence-inspector` (side-by-side observation review, controlled zoom,
stale-image isolation, explicit permission denial and confirmed deletion with
derived OCR cleanup), `settings` (application theme, graceful close, new-port
and abnormal recovery), `settings-empty` (fresh-directory close/restart),
`native-shell` (read-only native session bridge, authenticated image fetch,
theme IPC and native close without harness HTTP-header injection),
`modules-quick-search` (eight-module dependency and fail-closed controls,
resource snapshot, authenticated quick-search window keyboard flow and
main-window target navigation), and `restore-panel` (current visible restore
targets, partial selection, cancel, per-item outcomes and revoked-permission
handling with `/api/restore/**` stubbed). `Quick` remains the short `search`
profile. Every required CI feature is checked for manifest coverage.

These results are synthetic automation evidence. They do not establish real
recording, lock-screen behavior, native tray operation, third-party restore,
eight-hour resource budgets or clean Windows 11 installation.

## Harness self-test

```powershell
pwsh -NoProfile -File scripts/test-verify.ps1
```

The self-test launches two normal runs and a simulated startup failure
concurrently. It checks distinct proof directories, `PASS` versus
`STARTUP_FAILED`, child cleanup, retained screenshots/ARIA/reports and
sanitized output. It also supplies an incomplete CI manifest and requires a
nonzero result with the missing required feature recorded.
