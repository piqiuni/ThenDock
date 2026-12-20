# Search

Find one editor observation, distinguish a miss and return to the timeline.

## Sub-features
- `hit`, `miss`, `clear`, `shortcut`, `combined-filter`, `cli`: automated by
  [timeline-search](timeline-search.md) through
  `pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature timeline-search`.

## How to get to it (user POV)
Use the header search box, Ctrl+Alt+K, or the search command.

## Driving it with Playwright and CLI
Preconditions: both observations imported and the UI doctor passed.

- **Hit:** `await box.fill('Quartz'); await box.press('Enter')` with `box = page.locator('#search-input')`. Wait for `#timeline-summary` to include Quartz. Only Quartz plan appears in `.search-hit strong`.
- **Miss:** repeat with `MissingXYZ`; require `.empty-timeline` and zero hits.
- **Clear:** `await box.press('Escape')` restores the timeline and empties the box.
- **Restart:** `await restartUi({ requireDifferentPort: true })`; the same data
  remains searchable on a new loopback port with the runtime still stopped.
- **Shortcut:** `await page.keyboard.press('Control+Alt+k')` must focus the box; repeat the hit.
- **CLI:** `cli('search','--agent-id','verify','--query','Quartz')` must return only `obs-0` in observation hits.

The expanded fixture also searches a Chinese title, a synthetic URL, a filename,
and the literal punctuated error `ERR_42: [连接] 超时!`; each must match its one
intended observation. A missing term must return the explicit empty state.
Searching `Synthetic` with source, application and project filters must narrow
to the browser observation, then filter reset must restore the full timeline.

## Gotchas
Wait for the new query summary. An empty grid during loading is not a miss.
The synthetic browser context is fixed to UTC so the date filter is independent
of the host timezone. Give the two fixture observations distinct source
adapters; the timeline keeps the latest observation for each adapter.
Grant `search_metadata` plus the applicable content scope for content-field
searches. Do not make a restricted search look broken merely by omitting that
scope.
