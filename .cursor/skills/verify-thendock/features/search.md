# Search

Find one editor observation, distinguish a miss and return to the timeline.

## Sub-features
- `hit`, `miss`, `clear`: automated. `shortcut`, `cli`: separate paths.

## How to get to it (user POV)
Use the header search box, Ctrl+Alt+K, or the search command.

## Driving it with Playwright and CLI
Preconditions: both observations imported and the UI doctor passed.

- **Hit:** `await box.fill('Quartz'); await box.press('Enter')` with `box = page.locator('#search-input')`. Wait for `#timeline-summary` to include Quartz. Only Quartz plan appears in `.search-hit strong`.
- **Miss:** repeat with `MissingXYZ`; require `.empty-timeline` and zero hits.
- **Clear:** `await box.press('Escape')` restores the timeline and empties the box.
- **Shortcut:** `await page.keyboard.press('Control+Alt+k')` must focus the box; repeat the hit.
- **CLI:** `cli('search','--agent-id','verify','--query','Quartz')` must return only `obs-0` in observation hits.

## Gotchas
Wait for the new query summary. An empty grid during loading is not a miss.
