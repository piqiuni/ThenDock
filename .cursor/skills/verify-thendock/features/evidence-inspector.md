# Evidence inspector E2E

Drive the production local UI through the same read-only native-session bridge
used by the packaged WebView2 shell. The runner is
`tests/e2e/features/evidence-inspector.cjs`, registered as manifest feature
`evidence-inspector` and required by the CI profile.

```powershell
pwsh -NoProfile -File scripts/verify.ps1 -Mode Feature -Feature evidence-inspector
```

## Fixture

The runner creates one fresh encrypted synthetic data directory with:

- one structured observation, `obs-inspector`;
- distinct 16x10 red and blue PNG blobs stored through the production encrypted
  blob store and attached to `ev-red` and `ev-blue`;
- `ev-missing`, which has metadata and OCR text but intentionally has no blob;
- deduplicated OCR markers used to prove a confirmed deletion removes the
  visual record and its derived search data.

No personal image, path, record or credential is read.

## Assertions

- `ev-red` is fetched with the native Bearer/CSRF bridge, decoded to the exact
  red pixel, and displayed alongside structured object and validity details.
- The stage exposes icon controls for zoom out, 100%/150%/200% zoom in and
  reset. Rendered width grows from the 100% base to 200%, the stage becomes
  horizontally scrollable, and reset returns to 100% with zero scroll offset.
- Switching to the blue blob renders blue pixels, resets zoom to 100%, replaces
  the image source and revokes the previous object URL.
- Switching to missing evidence, then to a structured item with no screenshot,
  immediately removes the prior `<img src>`, loads no missing content bytes and
  disables zoom controls. Invalidated evidence stays explicit.
- Dismissing the first confirmation sends no delete request. After the UI
  principal is regranted without `delete`, two confirmations still produce HTTP
  403 and the error reason is visible while the timeline item and image remain.
- Regranting `delete` and confirming twice succeeds, clears selection and image
  source, revokes the blob URL, removes the timeline card, decrements the
  evidence statistic, and makes the deleted OCR marker disappear through an
  independent CLI search. Direct CLI evidence readback is rejected.

## Evidence

Synthetic screenshots, ARIA snapshots and the feature report are retained under
`artifacts/verification/<run-id>/evidence-inspector/`. The scratch database,
ephemeral passphrase and raw blobs are removed after the run.

This is synthetic headless UI evidence. It does not by itself establish a
real-device WebView2 window, lock-screen behavior, third-party restore,
eight-hour resource budgets or clean Windows 11 installation.
