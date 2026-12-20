# Privacy

Verify visible pause controls separately from real recording behavior.

## Sub-features
- `pause`, `resume`, `no-runtime`.

## How to get to it (user POV)
Use the footer pause button and status label.

## Driving it with Playwright
Preconditions: isolated UI only, runtime stopped, synthetic grant with manage.

- **Pause:** `await page.click('#tray-pause')`; check `#tray-label` and the new resume action.
- **Resume:** `await page.click('#tray-pause')`; require the original control and label.
- **Check:** compare `cli('stats')` before and after; recheck `/healthz` for stopped runtime and no new visual evidence.

## Gotchas
Disabled controls or unavailable runtime must be reported. This cannot prove lock-screen protection, pixel masking, native tray or live pause. Those need separately authorized Windows testing.
