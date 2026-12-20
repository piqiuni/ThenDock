# Timeline

Compare historical observations by time and application.

## Sub-features
- `scale`, `app`, `inspect`, `reset`.

## How to get to it (user POV)
Use the initial timeline, its filter bar and the right inspector.

## Driving it with Playwright
Preconditions: the selected date contains both seed observations.

- **Scale:** `await page.click('[data-granularity="fifteen_minutes"]')`; require pressed state and both events.
- **Filter:** `await page.selectOption('#app-filter',{label:'Editor0'})`; wait for only `obs-0`.
- **Inspect:** `await page.click('.timeline-event[data-id="obs-0"]')`; check `#object-details` against Editor0 and no unrelated image.
- **Reset:** `await page.click('#reset-filters')`; both events return.

## Gotchas
Check UTC boundaries. A missing required image fixture fails any positive image journey; the baseline tests only absence.
