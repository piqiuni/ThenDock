# Timeline and search E2E

Drive the production local UI and CLI against a fresh encrypted synthetic data
directory. The runner is `tests/e2e/features/timeline-search.cjs`, registered as
manifest feature `timeline-search` and required by the CI profile.

```powershell
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature timeline-search
```

## Fixture

The fixed UTC day is `2026-12-18T00:00:00Z..2026-12-19T00:00:00Z`.

- `obs-prev` at `2026-12-17T23:59:30Z` is the cross-day boundary record.
- `obs-zh` is the current-day editor record in `Synthetic Writer`; it contains
  the Chinese title `中文发布清单`, filename `Q4-计划.md` and URI.
- `obs-url` is the `Synthetic Browser` record with
  `https://synthetic.example/runbooks/release` and the punctuated error
  `ERR_42: [连接] 超时!`.
- `shot-red` and `shot-blue` use distinct real 2x2 PNG bytes written through the
  production encrypted blob store. `shot-missing` intentionally has metadata
  but no blob.
- `gap-paused-alpha28` spans `01:00Z..01:15Z` with a safe synthetic reason only.

No fixture contains a personal record, path, credential or real capture.

## Assertions

- Initial day bounds, query time, actual sample times, non-negative deltas,
  bucket counts and labels are checked from the production timeline API.
- The previous-day record is visible on its own date; a later same-adapter
  record is not misassigned across the UTC boundary.
- Search shortcut focuses the box. Enter searches Chinese, URL, filename,
  literal punctuation, misses and combined filters; Escape clears and restores
  the timeline.
- Combined source/application/project filters match only their intersection.
  Reset clears controls and restores all five selected-day items.
- All rendered timeline event bounding boxes are checked pairwise and must not
  overlap, including same-lane visual evidence cards.
- Clicking red then blue yields distinct decoded RGB pixels, exact encrypted
  PNG byte equality through CLI readback and the correct related observation.
- Clicking the missing image produces `invalidated`, sets no content request,
  removes the prior `<img src>` and keeps the object details associated with the
  missing evidence. Selecting a structured observation after that also has no
  image source.

## Evidence

Artifacts are synthetic PNG screenshots, Playwright ARIA snapshots and reports
under `artifacts/verification/<run-id>/timeline-search/`. `report.json` records
the source revision, actions, observed IDs/timestamps/deltas, cleanup and
independent CLI booleans. The scratch database, passphrase and raw blobs are
removed after the bounded run.

This is synthetic browser verification. It does not prove native capture,
external application restore, an eight-hour resource run or clean Windows 11
installation.
