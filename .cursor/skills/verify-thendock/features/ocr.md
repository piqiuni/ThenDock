# Local OCR

Verify the production Windows OCR path without recording a desktop. All images
must be synthetic, masked-capture fixtures or generated pixels.

## Sub-features

- `default-off`, `module-gate`, `masked-eligibility`, `english`, `chinese`,
  `missing-language`, `progress`, `cancel`, `restart`, `hit`, `miss`,
  `live-enqueue`, `delete-cascade`, `expiry-cascade`, `worker-release`,
  `engine-unload`, `worker-process`, `ipc-timeout`, `parent-crash-reap`.

## Preconditions

Use PowerShell 7 from the checkout root with a fresh temporary data directory.
The Windows OCR implementation uses only recognizer languages already installed
in Windows. It never downloads a language pack or sends an image to a service.
The current synthetic system-OCR verification observed `en-US` and
`zh-Hans-CN`; a host without a requested pack must degrade with an error.
`THENDOCK_OCR_LANGUAGE` may pin an exact installed language tag for diagnostics;
it never installs or downloads that language.

## Drive

The production `thendock-app` runtime creates the local OCR provider and passes it
to `UiService`. The default module configuration keeps `ocr` disabled. Windows
production runs the OCR engine inside a hidden `thendock.exe
--thendock-internal-ocr-worker` child assigned to a
`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` Job Object. The parent communicates only an
evidence ID and masked PNG over private stdio pipes; the child receives a
minimal environment without `THENDOCK_PASSPHRASE` or `THENDOCK_DATA_DIR`.

1. Start an isolated UI with `--no-runtime`, a synthetic Manage grant, and a
   temporary data directory. Verify `/api/ocr` reports `disabled` and the public
   module snapshot does not make `ocr` effective.
2. Enable through `POST /api/ocr {"action":"enable"}`. The same action persists
   the explicit module choice. Verify `/api/ocr` reports progress, the current
   evidence ID while indexing, `indexed_items`, and `pending_items`.
   Enabling an empty store keeps one idle OCR worker thread and one ready child
   process. A later masked
   capture saved by `RuntimeEvidenceSink` is enqueued and wakes that same
   worker without a restart or an extra history scan.
3. Cancel with `POST /api/ocr {"action":"cancel"}`. Verify the response is
   `cancelled`, no new OCR text is written after return, and
   `worker_running == false`.
4. Restart on the same data directory. Already derived results remain counted;
   only unindexed eligible samples return to the queue. Restore or replay the
   synthetic fixture rather than using personal history.
5. Disable with `POST /api/ocr {"action":"disable"}`, or persist
   `thendock modules --disable ocr --json`. Verify the worker and cached
   recognizer languages are released, the parent waits for the child to exit,
   no OCR child or IPC thread remains, and activity/capture are unaffected.
6. Delete a synthetic evidence row and separately expire another using the
   controlled retention tests. Verify OCR text, eligibility/provenance rows,
   search hits, encrypted blob files and an in-memory restart all agree.

`OcrAction::ClearDerived` removes only text produced by ThenDock's OCR engine.
If the captured evidence already carried a source `ocr_text`, clearing restores
that original value; it is never reported as a successful recognition.

## Automated synthetic evidence

```powershell
$env:CARGO_BUILD_JOBS = "2"
cargo test --locked -p thendock-app --lib ocr::tests -- --test-threads=1
cargo test --locked -p thendock-app --test ocr_worker -- --nocapture --test-threads=1
cargo test --locked -p thendock-app --all-targets -- --test-threads=1
pwsh -NoProfile -File scripts/verify.ps1 -Mode CI
```

The `ocr::tests` suite covers:

- production composition no longer uses `DisabledOcr`; default-off, persisted
  enable, runtime module observer, explicit control, and restart;
- Windows.Media.Ocr recognition of the committed synthetic
  `ocr-english.png` and `ocr-chinese.png` pixels, plus a blank no-hit image;
- a missing installed language tag degrades with `language pack` and produces
  no OCR text;
- a pre-existing `ocr_text` is not counted as recognized, is replaced only by
  actual engine output, and is restored by `ClearDerived`;
- populated progress/current item, cancellation, partial results across
  restart, queued-item resume, foreground-capture backpressure, external module
  disable during a blocked recognition call, service-drop cleanup, and
  worker/engine release;
- real hidden-child recognition, one-child repeated enable/disable, request
  timeout, in-flight cancellation, child crash fail-closed/recovery, runtime
  drop, and Job Object cleanup after abrupt parent-process death;
- empty-store enable followed by a later production-sink capture is processed
  without restart; a disabled or cancelled pass does not enqueue that capture,
  while re-enable reconciles and processes it once; concurrent enable/capture
  and a capture during external module disable/reenable are deduplicated and
  caught up correctly;
- only evidence inserted by the masked capture sink is eligible; imported or
  unmasked evidence and direct blob reads are rejected by OCR;
- manual delete and 30-day retention remove OCR text, derivation state and
  provenance in the same SQLite delete operation, with no restart residue.

## Results boundary

| Path | Status | Scope |
|---|---|---|
| Default-off, persisted module gate, scheduler observer and restart | `PASS` | Synthetic encrypted settings/runtime |
| Chinese/English real Windows OCR | `PASS` | Synthetic generated PNGs on the current host with installed `en-US`/`zh-Hans-CN` packs |
| Missing-pack and no-hit behavior | `PASS` | Synthetic missing tag and blank PNG |
| Progress, cancel, partial restart, external disable, engine unload | `PASS` | Controlled injected engine plus real Windows OCR lifecycle |
| Windows OCR worker subprocess boundary | `PASS` | Real child recognition, timeout/cancel/crash recovery, repeated cycles, and abrupt parent-death Job Object cleanup |
| Prefilled text exclusion and clear/restore | `PASS` | Synthetic encrypted store |
| Delete/expiry index and blob cascade | `PASS` | Temporary encrypted store with synthetic timestamps |
| Worker resource delta | `PASS` | Peak one OCR worker/one recognition `1 -> 0`; OCR child and parent IPC threads return to zero after disable; cached child language engine count `1 -> 0`. No RSS claim |
| Real desktop capture, real multi-display OCR workload, eight-hour budget | `BLOCKED` | Requires separately authorized dedicated Windows desktop |

Real Windows OCR recognition of synthetic pixels is not a substitute for the
authorized desktop capture acceptance. No personal image, current desktop,
installed language pack or network service was used by these tests.
