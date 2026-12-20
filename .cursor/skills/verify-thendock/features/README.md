# ThenDock verification map

Use [Launch and Doctor](../SKILL.md) for each fresh run. `obs-0` is Quartz plan
in Editor0; `obs-1` is Cobalt notes in Editor1. Both are synthetic editor
observations without images or reopen targets. Use `page` and the isolated
JSON `cli` helper from `scripts/search.cjs`. Never load a personal fixture.

- [Search](search.md): executable UI smoke; shortcut and CLI are additional checks.
- [Timeline](timeline.md): granularity, filter reset and inspector.
- [Settings](settings.md): theme selection and reload.
- [Privacy](privacy.md): pause controls and negative capture checks.
- [Restore](restore.md): preview boundaries; no external launches.
- [Authorization and audit](authorization.md): production CLI/MCP/UI grants,
  confirmations, revocation, prompt safety and metadata-only audit evidence.

Record PASS, FAIL, BLOCKED, SKIPPED or NOT_IMPLEMENTED per path. Missing required
fixture data fails the journey; document it in Gotchas. A blocked environment
or one passing entry point cannot establish feature-wide success. Save action
and result, sanitized CLI output/exit code or screenshot and ARIA snapshot, and
read back side effects independently. Update this index when entry points change.
