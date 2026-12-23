# ThenDock verification map

Use [Launch and Doctor](../SKILL.md) for each fresh run. `obs-0` is Quartz plan
in Editor0; `obs-1` is Cobalt notes in Editor1. Both are synthetic editor
observations without images or reopen targets. Use `page` and the isolated
JSON `cli` helper from `scripts/search.cjs`. Never load a personal fixture.

- [Search](search.md): executable UI smoke through `scripts/verify.ps1`
  (`Quick`, `CI` or `-Mode Feature -Feature search`); shortcut and CLI are
  additional checks.
- [Local date](local-date.md): Asia/Shanghai default/reset and UTC day-boundary
  regression through `-Mode Feature -Feature local-date` and `CI`.
- [Timeline](timeline.md): granularity, filter reset and inspector.
- [Timeline and search E2E](timeline-search.md): cross-day UTC fixtures, real
  synthetic PNG evidence, intentional missing-image isolation, search/filter
  combinations and independent CLI readback through `timeline-search`.
- [Evidence inspector](evidence-inspector.md): side-by-side evidence and
  observation review, authenticated 100%-200% PNG zoom, stale/missing image
  isolation, explicit permission denial, double-confirmed deletion and derived
  OCR/index cleanup through the native-session bridge.
- [Restore panel E2E](restore-panel.md): current visible restore targets,
  disposition/reason/version warnings, partial checkbox confirmation, cancel,
  per-item results and revoked-permission errors through `restore-panel`.
- [Settings](settings.md): application-persisted themes, same-origin reload,
  real close-button shutdown, new-port restart and empty/abnormal recovery.
- [Desktop shell](desktop-shell.md): native WebView2 bridge equivalent,
  credential-only stdin handoff, authenticated blob evidence, native theme and
  close IPC, and the separately authorized real-window boundary.
- [Native Windows tray](tray.md): one-process background host, icon/menu
  controller mapping, consent-gated pause/timed pause/resume, detached UI close
  and external shutdown; native desktop checks remain authorization-gated.
- [Privacy](privacy.md): explicit consent, pause controls, negative capture checks
  and independent original/thumbnail plus encrypted SQLite/search privacy
  readback.
- [Restore](restore.md): preview/cancel, permission and version revalidation,
  Chrome/Edge/VS Code/Microsoft Office/WPS confirmation, suite identity and
  position boundaries; no real external launches.
- [AI agent sessions](agent-sessions.md): four-source synthetic metadata sync,
  per-source access, version evidence and preview-first reopen boundaries.
- [Storage lifecycle](storage.md): synthetic migration, retention and blob cleanup.
- [Authorization and audit](authorization.md): production CLI/MCP/UI grants,
  confirmations, revocation, prompt safety and metadata-only audit evidence.
- [Module switches and resource release](modules.md): persisted independent
  switches, dependencies, cross-process stop/restart, OCR resource interface and
  the separately authorized Windows measurement procedure.
- [Modules and native quick search](modules-quick-search.md): controlled module
  panel, dependency/fail-closed states, authenticated quick-search surface,
  keyboard target IPC and host hotkey/session reuse.
- [Local OCR](ocr.md): default-off Windows.Media.Ocr, masked evidence
  eligibility, English/Chinese synthetic fixtures, progress/cancel/restart,
  missing-language degradation and deletion/expiry cleanup.
- [Alpha release gates](release-gates.md): candidate-bound five-scenario 8-hour
  resource gate, classified monthly storage projection, clean Windows 11
  evidence aggregation and synthetic-only negative fixture tests.

Record PASS, FAIL, BLOCKED, SKIPPED or NOT_IMPLEMENTED per path. Missing required
fixture data fails the journey; document it in Gotchas. A blocked environment
or one passing entry point cannot establish feature-wide success. Save action
and result, sanitized CLI output/exit code or screenshot and ARIA snapshot, and
read back side effects independently. Update this index when entry points change.
Shared fixtures, report fields and lifecycle rules are documented in
[`tests/e2e/README.md`](../../../../tests/e2e/README.md).
