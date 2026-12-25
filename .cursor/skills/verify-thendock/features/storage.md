# Storage lifecycle

Verify encrypted migration, retention boundaries, confirmed deletion and orphan
reconciliation with synthetic records in temporary directories.

## Sub-features

- `migration`, `retention`, `manual-delete`, `orphan-reconcile`, `restart`,
  `atomic-replace-contention`.

## Preconditions

Use PowerShell 7 from this checkout. Never point `THENDOCK_DATA_DIR`, database
paths or blob roots at personal history. The tests below create and remove their
own temporary directories and do not start capture, OCR or restore.

Set `CARGO_BUILD_JOBS=2` while Alpha workers compile concurrently.

## Drive

- **Encrypted schema and recovery:** run
  `cargo test --locked -p thendock-app --test encrypted_store_incremental -- --test-threads=1`.
  Require all tests to pass. The migration test first contributes v1
  observations, a snapshot, visual evidence and a gap, rejects a wrong key, then
  migrates transactionally, reads and searches after restart, and keeps the
  original v1 rows/version when duplicate, locked-key or corrupt input rolls
  back. After repairing the duplicate/corrupt fixture, retry must migrate and
  search without leaking synthetic secrets.
- **Manual delete:** run
  `cargo test --locked -p thendock-app --test storage_lifecycle -- --nocapture`.
  Require both tests to pass. Confirmed deletion must remove search/OCR hits,
  the unique original, its thumbnail and orphan files. A shared original and
  thumbnail remain until the last referencing evidence is deleted; a reopened
  runtime must not resurrect deleted records or files.
- **Controlled clock and scheduled cleanup:** run
  `cargo test --locked -p thendock-app scheduler::tests::scheduled_retention_reconciles_boundaries_custom_policy_shared_blobs_and_restart -- --exact --nocapture`.
  Require one test to pass. The fixed clock checks inclusive 30-day and custom
  7-day cutoffs, shared references, originals, thumbnails, orphan reconciliation,
  row counts and restart persistence.
- **Encrypted blob catalog:** run
  `cargo test --locked -p thendock-privacy --test crypto_blob encrypted_blob_store_requires_key_and_hides_plaintext_on_disk -- --exact --nocapture`.
  Require one test to pass. Listing blob IDs must expose no file content, ignore
  unmanaged entries, and fail closed while the key is locked.
- **Failure injection:** run
  `cargo test --locked -p thendock-app runtime_support::tests::orphan_reconciliation_preserves_references_and_retries_after_delete_failure -- --exact --nocapture`.
  Require one test to pass. The first delete fails after only unreferenced IDs
  are attempted; retry recomputes the inventory, deletes the remaining orphans
  and leaves every referenced key untouched.
- **Windows atomic replacement:** run
  `cargo test --locked -p thendock-privacy --lib fsutil::tests -- --nocapture`.
  Require all tests to pass. The deterministic policy tests cover transient
  access-denied, sharing-violation and lock-violation retries for both atomic
  replacement and encrypted-record reads, immediate failure for non-retryable
  errors including not-found, and bounded exhaustion. The real Windows file test
  holds the destination without delete sharing, requires the original bytes and
  unique temporary-file cleanup to remain intact, then succeeds after release.
- **Concurrent consent transitions:** run
  `cargo test --locked -p thendock-app --lib runtime::tests::concurrent_consent_reads_and_many_transitions_never_fail_or_corrupt -- --exact --nocapture`
  repeatedly. Require every round to pass. Two independent production
  `AppRuntime` objects share one real encrypted consent file while two readers
  continuously snapshot it and the writer performs 64 alternating explicit
  transitions plus a final denial. Every successful save must be immediately
  visible with a new transition identifier; readers must never observe unknown,
  torn, fabricated or regressed state, and the final scheduler counts must stop
  increasing. The read path retries only the bounded Windows sharing/lock error
  window; malformed or unauthenticated ciphertext still fails closed as unknown.
- **Storage benchmark:** run
  `cargo test --locked -p thendock-app --release --test encrypted_store_benchmark -- --ignored --nocapture --test-threads=1`.
  This synthetic metadata benchmark reports record counts, database bytes,
  reopen/search latency, point lookups and incremental upserts. It is not a
  full-process, real-image or whole-machine performance measurement.

## Gotchas

PowerShell must be version 7. Migration and cleanup tests are synthetic only.
They do not replace real disk failure injection, power loss, backup restore,
physical secure erasure or authorized Windows acceptance. The contention test
uses two independent runtimes and real Windows file replacement, but does not
replace a crash/power-loss harness or clean-machine measurement. A benchmark
must never be reported as the 200 MB / CPU / eight-hour capture budget result.
