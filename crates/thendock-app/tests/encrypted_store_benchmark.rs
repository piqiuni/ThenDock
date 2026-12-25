use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use serde_json::{json, Value};
use tempfile::tempdir;
use thendock_app::EncryptedSqliteContextStore;
use thendock_core::{
    Capabilities, ContextQuery, ContextStore, CoreResult, Observation, SearchQuery, SourceKind,
    SourceRef, SyntheticScene, Timestamp, VisualEvidence,
};
use thendock_mcp::ContextCatalog;
use thendock_privacy::{KeyProvider, MasterKey};

const DEFAULT_VISUALS: usize = 43_200;
const DEFAULT_BATCH_SIZE: usize = 360;
const DEFAULT_LOOKUPS: usize = 2_000;
const DEFAULT_UPDATES: usize = 200;

struct FixedKeyProvider {
    key: MasterKey,
    unlocked: AtomicBool,
}

impl FixedKeyProvider {
    fn new(seed: u8) -> Arc<Self> {
        Arc::new(Self {
            key: MasterKey::from_bytes([seed; 32]),
            unlocked: AtomicBool::new(true),
        })
    }
}

impl KeyProvider for FixedKeyProvider {
    fn is_unlocked(&self) -> bool {
        self.unlocked.load(Ordering::SeqCst)
    }

    fn current_key(&self) -> CoreResult<MasterKey> {
        if self.is_unlocked() {
            Ok(self.key.clone())
        } else {
            Err(thendock_core::CoreError::PermissionDenied(
                "key_locked".into(),
            ))
        }
    }

    fn lock(&self) {
        self.unlocked.store(false, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, Default)]
struct MemorySnapshot {
    working_set_bytes: usize,
    peak_working_set_bytes: usize,
    private_usage_bytes: usize,
    peak_pagefile_usage_bytes: usize,
}

#[cfg(windows)]
fn memory_snapshot() -> MemorySnapshot {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut counters = unsafe { std::mem::zeroed::<PROCESS_MEMORY_COUNTERS_EX>() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let pointer =
        (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>();
    let success = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), pointer, counters.cb) };
    assert_ne!(success, 0, "GetProcessMemoryInfo failed");
    MemorySnapshot {
        working_set_bytes: counters.WorkingSetSize,
        peak_working_set_bytes: counters.PeakWorkingSetSize,
        private_usage_bytes: counters.PrivateUsage,
        peak_pagefile_usage_bytes: counters.PeakPagefileUsage,
    }
}

#[cfg(not(windows))]
fn memory_snapshot() -> MemorySnapshot {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let kib = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|value| value.split_whitespace().next())
            .and_then(|value| value.parse::<usize>().ok())
            .map(|value| value * 1024)
            .unwrap_or(0)
    };
    MemorySnapshot {
        working_set_bytes: kib("VmRSS:"),
        peak_working_set_bytes: kib("VmHWM:"),
        private_usage_bytes: kib("VmData:"),
        peak_pagefile_usage_bytes: kib("VmPeak:"),
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn percentile_ms(samples: &mut [Duration], quantile: f64) -> f64 {
    samples.sort_unstable();
    let index = ((samples.len().saturating_sub(1)) as f64 * quantile).round() as usize;
    millis(samples[index])
}

fn captured_time(index: usize) -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).single().unwrap()
        + chrono::Duration::seconds((index as i64) * 60)
}

fn benchmark_observation(index: usize, captured_at: Timestamp) -> Observation {
    Observation {
        id: format!("meta-0300-{index:05}"),
        device_id: "device-benchmark-1".into(),
        source: SourceRef::new(SourceKind::Editor, "fixture-editor").with_version("1.0"),
        object_id: format!("https://synthetic.invalid/doc/{index:05}"),
        observed_at: captured_at,
        recorded_at: captured_at + chrono::Duration::seconds(1),
        capabilities: Capabilities::all_supported(),
        title: Some(format!(
            "Synthetic document {index:05} - design notes and terminal output"
        )),
        app: Some("FixtureEditor".into()),
        project: Some("project-alpha".into()),
        uri: Some(format!("https://synthetic.invalid/doc/{index:05}")),
        searchable_text: Some(format!(
            "scale-needle metadata {index:05} build ready status ok"
        )),
        version: None,
        git: None,
        restore: None,
        payload: json!({
            "index": index,
            "synthetic": true,
            "markers": [index % 7, index % 11, index % 13]
        }),
    }
}

fn benchmark_visual(index: usize, captured_at: Timestamp) -> VisualEvidence {
    VisualEvidence {
        id: format!("visual-0300-{index:05}"),
        device_id: "device-benchmark-1".into(),
        display_id: "display-1".into(),
        captured_at,
        recorded_at: captured_at + chrono::Duration::seconds(1),
        blob_id: format!("blob-0300-{index:08}"),
        content_hash: format!("sha256:{:064x}", index),
        width: 1920,
        height: 1080,
        mime_type: "image/png".into(),
        duplicate_of: None,
        ocr_text: Some(format!(
            "Synthetic OCR frame {index:05}: terminal build status ready"
        )),
        related_observation_ids: vec![format!("meta-0300-{index:05}")],
    }
}

fn benchmark_batch(start: usize, count: usize) -> SyntheticScene {
    let mut observations = Vec::with_capacity(count);
    let mut visual_evidence = Vec::with_capacity(count);
    for index in start..start + count {
        let captured_at = captured_time(index);
        observations.push(benchmark_observation(index, captured_at));
        visual_evidence.push(benchmark_visual(index, captured_at));
    }
    SyntheticScene {
        schema_version: 1,
        observations,
        snapshots: Vec::new(),
        visual_evidence,
        gaps: Vec::new(),
    }
}

fn database_bytes(path: &Path) -> (u64, u64) {
    let main = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let sidecars: u64 = ["-wal", "-shm"]
        .into_iter()
        .map(|suffix| {
            let sidecar = format!("{}{suffix}", path.display());
            fs::metadata(sidecar).map(|meta| meta.len()).unwrap_or(0)
        })
        .sum();
    (main, main + sidecars)
}

#[test]
#[ignore = "43,200 visual records + metadata stress benchmark; run explicitly"]
fn benchmark_30_day_encrypted_store() {
    let visual_records = env_usize("THENDOCK_BENCH_VISUALS", DEFAULT_VISUALS);
    let batch_size = env_usize("THENDOCK_BENCH_BATCH_SIZE", DEFAULT_BATCH_SIZE).min(visual_records);
    let lookup_count = env_usize("THENDOCK_BENCH_LOOKUPS", DEFAULT_LOOKUPS);
    let update_count = env_usize("THENDOCK_BENCH_UPDATES", DEFAULT_UPDATES).min(visual_records);
    let batch_count = visual_records.div_ceil(batch_size);
    let directory = tempdir().unwrap();
    let path = directory.path().join("benchmark-30-day.sqlite3");
    let provider = FixedKeyProvider::new(31);
    let memory_before = memory_snapshot();

    let load_started = Instant::now();
    let store = EncryptedSqliteContextStore::open(&path, provider.clone(), None).unwrap();
    for start in (0..visual_records).step_by(batch_size) {
        let count = (visual_records - start).min(batch_size);
        let scene = benchmark_batch(start, count);
        let report = store.import_scene(&scene).unwrap();
        assert_eq!(report.observations_inserted, count);
        assert_eq!(report.visual_evidence_inserted, count);
        assert_eq!(report.duplicates_skipped, 0);
    }
    let bulk_load_duration = load_started.elapsed();
    let loaded_stats = store.stats().unwrap();
    assert_eq!(loaded_stats.observations, visual_records);
    assert_eq!(loaded_stats.visual_evidence, visual_records);
    let (main_database_bytes, database_bytes_with_sidecars) = database_bytes(&path);

    let _ = store.stats().unwrap();
    let stats_started = Instant::now();
    for _ in 0..20 {
        let stats = store.stats().unwrap();
        assert_eq!(stats.observations, visual_records);
        assert_eq!(stats.visual_evidence, visual_records);
    }
    let stats_average_ms = millis(stats_started.elapsed()) / 20.0;

    let mut lookup_samples = Vec::with_capacity(lookup_count);
    let mut random_state = 0x9E37_79B9_7F4A_7C15_u64;
    for _ in 0..lookup_count {
        random_state = random_state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let index = random_state as usize % visual_records;
        let id = format!("meta-0300-{index:05}");
        let started = Instant::now();
        let found = store.get_observation(&id).unwrap().unwrap();
        lookup_samples.push(started.elapsed());
        assert_eq!(found.id, id);
    }
    let lookup_average_ms = lookup_samples
        .iter()
        .map(|sample| millis(*sample))
        .sum::<f64>()
        / lookup_samples.len() as f64;
    let lookup_p50_ms = percentile_ms(&mut lookup_samples, 0.50);
    let lookup_p95_ms = percentile_ms(&mut lookup_samples, 0.95);

    let mut update_samples = Vec::with_capacity(update_count);
    for offset in 0..update_count {
        let index = offset * 17 % visual_records;
        let mut evidence = benchmark_visual(index, captured_time(index));
        evidence.ocr_text = Some(format!(
            "Synthetic incremental update {offset}: terminal build status ready"
        ));
        let started = Instant::now();
        store.upsert_visual_evidence(&evidence).unwrap();
        update_samples.push(started.elapsed());
    }
    let update_average_ms = update_samples
        .iter()
        .map(|sample| millis(*sample))
        .sum::<f64>()
        / update_samples.len() as f64;
    let update_p50_ms = percentile_ms(&mut update_samples, 0.50);
    let update_p95_ms = percentile_ms(&mut update_samples, 0.95);

    let search_query = SearchQuery {
        text: Some(format!("scale-needle metadata {:05}", visual_records - 1)),
        limit: Some(50),
        ..SearchQuery::default()
    };
    let search_started = Instant::now();
    let search = store.search(&search_query).unwrap();
    let search_ms = millis(search_started.elapsed());
    assert_eq!(search.observations.len(), 1);

    let context_query =
        ContextQuery::at(captured_time(visual_records - 1) + chrono::Duration::seconds(120));
    let context_started = Instant::now();
    let context = store.query_context(&context_query).unwrap();
    let context_ms = millis(context_started.elapsed());
    assert_eq!(context.observations.len(), 1);
    assert_eq!(context.visual_evidence.len(), 1);
    assert_eq!(
        context.observations[0].observation.id,
        format!("meta-0300-{:05}", visual_records - 1)
    );

    let memory_before_reopen = memory_snapshot();
    drop(store);
    let reopen_started = Instant::now();
    let reopened = EncryptedSqliteContextStore::open(&path, provider.clone(), None).unwrap();
    let reopen_duration = reopen_started.elapsed();
    let stats_started = Instant::now();
    let reopened_stats = reopened.stats().unwrap();
    let reopen_stats_duration = stats_started.elapsed();
    assert_eq!(reopened_stats.observations, visual_records);
    assert_eq!(reopened_stats.visual_evidence, visual_records);
    let memory_after_reopen = memory_snapshot();
    drop(reopened);
    let (final_main_database_bytes, final_database_bytes_with_sidecars) = database_bytes(&path);

    let result = json!({
        "platform": std::env::consts::OS,
        "synthetic_dataset": {
            "capture_interval_seconds": 60,
            "duration_days": 30.0,
            "visual_records": visual_records,
            "metadata_records": visual_records,
            "total_encrypted_records": visual_records * 2,
            "batch_size": batch_size,
            "batch_count": batch_count
        },
        "bulk_load": {
            "elapsed_ms": millis(bulk_load_duration),
            "records_per_second": (visual_records * 2) as f64
                / bulk_load_duration.as_secs_f64(),
            "database_file_bytes": main_database_bytes,
            "database_with_sidecars_bytes": database_bytes_with_sidecars
        },
        "reopen": {
            "elapsed_ms": millis(reopen_duration),
            "stats_after_reopen_ms": millis(reopen_stats_duration)
        },
        "stats": {
            "average_of_20_ms": stats_average_ms
        },
        "point_lookup": {
            "samples": lookup_count,
            "average_ms": lookup_average_ms,
            "p50_ms": lookup_p50_ms,
            "p95_ms": lookup_p95_ms
        },
        "incremental_upsert": {
            "samples": update_count,
            "average_ms": update_average_ms,
            "p50_ms": update_p50_ms,
            "p95_ms": update_p95_ms
        },
        "streaming_reads": {
            "search_unique_limit_50_ms": search_ms,
            "context_query_ms": context_ms
        },
        "storage_after_measurements": {
            "database_file_bytes": final_main_database_bytes,
            "database_with_sidecars_bytes": final_database_bytes_with_sidecars
        },
        "memory": {
            "baseline": {
                "working_set_bytes": memory_before.working_set_bytes,
                "private_usage_bytes": memory_before.private_usage_bytes
            },
            "before_reopen": {
                "working_set_bytes": memory_before_reopen.working_set_bytes,
                "private_usage_bytes": memory_before_reopen.private_usage_bytes
            },
            "after_reopen_peak_counters": {
                "working_set_bytes": memory_after_reopen.working_set_bytes,
                "peak_working_set_bytes": memory_after_reopen.peak_working_set_bytes,
                "private_usage_bytes": memory_after_reopen.private_usage_bytes,
                "peak_pagefile_usage_bytes": memory_after_reopen.peak_pagefile_usage_bytes
            }
        }
    });
    let result: Value = result;
    println!(
        "THENDOCK_BENCH_RESULT {}",
        serde_json::to_string_pretty(&result).unwrap()
    );
}
