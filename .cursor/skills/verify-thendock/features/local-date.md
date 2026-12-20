# Local Date

Keep the selected calendar day aligned with the browser's local timezone while
the stored observations and API range remain UTC.

## Sub-features

- `default`, `reset`, `utc-boundary`.

## How to get to it (user POV)

Open the UI in a non-UTC timezone and leave the date filter at its default, or
reset filters after choosing another day.

## Driving it with Playwright

Run the indexed journey without a personal fixture:

```powershell
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature local-date
```

The journey fixes the isolated browser to `Asia/Shanghai`, imports only the
synthetic observation `obs-local-date` at `2026-12-20T20:00:00Z`, and requires:

- the initial date value `2026-12-21`, with API range
  `2026-12-20T16:00:00Z` through `2026-12-21T16:00:00Z`;
- `obs-local-date` visible in that range and the default screenshot and ARIA
  snapshot retained;
- manual selection of `2026-12-20` mapping to
  `2026-12-19T16:00:00Z` through `2026-12-20T16:00:00Z` and excluding the
  observation;
- reset returning to `2026-12-21` and restoring the observation.

## Gotchas

`SessionSnapshot.default_date` is a UTC fallback string. The UI must derive its
default from `reference_at` in the browser timezone; using `default_date`
directly drops observations near a UTC day boundary. The search smoke stays on
UTC for deterministic text behavior, while this journey exercises the real
non-UTC calendar case.
