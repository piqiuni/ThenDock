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
  production encrypted blob store. Three additional synthetic references share
  `shot-red`'s encrypted blob so six visual evidence records enter the same
  timeline lane in a tight time cluster. `shot-missing` intentionally has
  metadata but no blob.
- `gap-paused-alpha28` spans `01:00Z..01:15Z`. Its stored synthetic `detail`
  contains window/URL/path sentinels so the journey can prove that only the
  fixed safe reason is rendered.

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
  Reset clears controls and restores all eight selected-day items.
- All rendered timeline event bounding boxes are checked pairwise and must not
  overlap, including six cards in one visual-evidence lane. The three dense
  same-lane records are clicked individually to prove independent selection.
- A controlled fetch gate holds two real UI query calls without honoring the
  abort signal. The journey verifies that the first request is aborted, the
  loading/`aria-busy` state is visible while controls remain enabled, the newer
  response renders first, and a later delivery of the stale timeline or search
  response cannot overwrite it.
- Gap bands and the gap list both show the fixed reason and time range, while
  the raw sentinel in `gap.detail` never appears in the DOM or band tooltip.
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
