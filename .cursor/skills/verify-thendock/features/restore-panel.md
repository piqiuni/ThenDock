# Restore panel E2E

Drive the production local UI against a fresh encrypted synthetic data
directory. The runner is `tests/e2e/features/restore-panel.cjs`, registered as
manifest feature `restore-panel` and required by the CI profile. Playwright
intercepts every `/api/restore/**` request with synthetic JSON, so no real
launcher, browser, editor, Office process or Agent session starts.

```powershell
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature restore-panel
```

## Fixture

Seven synthetic observations on the fixed UTC day `2026-12-18` are visible in
the timeline; six contain explicit restore targets and one proves that a visible
record without a restore target is omitted from the preview:

- browser and terminal targets are `reopenable`;
- an editor target is `needs_confirmation` and carries a changed `VersionDiff`
  with previous/current Git evidence;
- an Agent session target is `needs_confirmation`;
- a file target is `view_only`;
- an office target is `unavailable`.

The journey uses `nativeBridge: true` and checks that every preview, confirm and
cancel request carries Bearer/CSRF headers without placing credentials in the
URL. No fixture contains personal data or a real external launch target.

## Assertions

- Opening the panel posts the currently visible restoreable observation IDs to
  `/api/restore/preview` with `overwrite: false`; preview alone sends no confirm
  or cancel request.
- Every item renders its disposition and reason, non-actionable checkboxes stay
  disabled, and the changed editor shows the version warning and current-only
  boundary.
- Checkboxes can be toggled freely. A partial confirmation sends only the
  approved item IDs, renders results only for that subset and marks the omitted
  actionable items as unselected without aborting the selected items.
- A full selection renders `succeeded`, `failed`, `skipped` and `unknown`
  independently, including the verified flag and per-status notice counts.
- Explicit cancel posts the previewed plan ID, performs no confirmation and
  cannot be replayed.
- A revoked-permission confirm shows the server error, renders no results and
  cannot be replayed; the plan can still be cancelled.
- Forced clicks on disabled/replayed controls do not send duplicate confirms.

## Evidence

Synthetic PNG screenshots, Playwright ARIA snapshots and reports live under
`artifacts/verification/<run-id>/restore-panel/`. Scratch data, the ephemeral
passphrase and the isolated browser profile are removed after the bounded run.

This is synthetic browser verification. It does not prove real Windows desktop
interaction, real third-party application restore, an eight-hour resource run
or clean Windows 11 installation.
