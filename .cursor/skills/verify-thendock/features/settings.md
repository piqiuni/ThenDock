# Settings

Select a theme and verify it survives a same-origin reload.

## Sub-features
- `dark`, `light`, `system`, `reload`.

## How to get to it (user POV)
Choose one of the three theme buttons beside search.

## Driving it with Playwright
Preconditions: fresh browser context, same origin throughout.

- **Dark:** `await page.click('[data-theme-choice="dark"]')`; require pressed state and `html[data-theme="dark"]`.
- **Reload:** `await page.reload()`; check the same state and the rendered page.
- **Light:** `await page.click('[data-theme-choice="light"]')`; require `html[data-theme="light"]`.
- **System:** `await page.click('[data-theme-choice="system"]')`; verify pressed state and absence of the HTML override.

## Gotchas
Browser local storage is origin-specific. Reload does not prove restart on a different port.
