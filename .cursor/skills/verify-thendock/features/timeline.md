# Timeline

Compare historical observations by time and application.

## Sub-features
- `scale`, `app`, `project`, `source`, `cross-day`, `gap`, `inspect`, `missing`,
  `reset`.

## How to get to it (user POV)
Use the initial timeline, its filter bar and the right inspector.

## Driving it with Playwright
Preconditions: the selected date contains both seed observations.

- **Scale:** `await page.click('[data-granularity="fifteen_minutes"]')`; require pressed state and both events.
- **Filter:** `await page.selectOption('#app-filter',{label:'Editor0'})`; wait for only `obs-0`.
- **Inspect:** `await page.click('.timeline-event[data-id="obs-0"]')`; check `#object-details` against Editor0 and no unrelated image.
- **Reset:** `await page.click('#reset-filters')`; both events return.

## Executable journey

```powershell
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature timeline-search
```

[The journey](timeline-search.md) uses fixed UTC day `2026-12-18` and checks:

- hour, 15-minute and day buckets are 24, 96 and 1 with exact UTC starts;
- a record immediately before the previous UTC boundary appears only on the
  previous date, while the current date retains the next same-adapter record;
- a paused gap is visible in the band and list and independently returned by
  the CLI;
- source, application and project filters intersect, then reset restores all
  eight current-day items;
- all rendered timeline-card bounding boxes remain disjoint at the tested
  viewport, including six cards in one visual-evidence lane, so dense same-lane
  evidence stays independently clickable;
- loading remains non-blocking and explicit while rapid filter/search changes
  abort or discard stale responses in either delivery order;
- gap bands and the list show only fixed safe reasons and time ranges; arbitrary
  backend `detail` text is never rendered;
- two encrypted synthetic PNGs render distinct decoded pixels and match
  independent CLI byte readback; a deliberately missing third image shows an
  explicit invalidated state and never exposes the prior image source.

## Gotchas
Check UTC boundaries. A missing required image fixture fails any positive image
journey; only the explicitly named `shot-missing` fixture exercises absence.
