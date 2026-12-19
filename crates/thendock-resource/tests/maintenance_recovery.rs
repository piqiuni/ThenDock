use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Duration, TimeZone, Utc};
use thendock_core::GapReason;
use thendock_resource::{
    estimate_monthly_storage, DeletionLedger, IndexCandidate, ResourceError, RunMarker,
    StorageProfile,
};

fn at(seconds: i64) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 11, 0, 0).unwrap() + Duration::seconds(seconds)
}

fn temp_path(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "thendock-resource-{label}-{}-{nanos}",
        std::process::id()
    ))
}

#[test]
fn deletion_ledger_rebuild_skips_deleted_records_and_derived_rows() {
    let mut ledger = DeletionLedger::default();
    ledger.record_deletion("obs-1", at(10)).unwrap();
    ledger.record_deletion("index-direct", at(11)).unwrap();
    assert!(ledger.is_deleted("obs-1"));
    assert_eq!(ledger.tombstones().len(), 2);
    assert!(ledger.record_deletion(" ", at(12)).is_err());

    let candidates = vec![
        IndexCandidate {
            id: "index-valid".to_owned(),
            source_ids: vec!["obs-2".to_owned(), "obs-3".to_owned()],
        },
        IndexCandidate {
            id: "index-derived".to_owned(),
            source_ids: vec!["obs-2".to_owned(), "obs-1".to_owned()],
        },
        IndexCandidate {
            id: "index-direct".to_owned(),
            source_ids: vec!["obs-3".to_owned()],
        },
    ];
    let plan = ledger.plan_rebuild(candidates.iter());
    assert_eq!(plan.rebuild_ids, vec!["index-valid".to_owned()]);
    assert_eq!(
        plan.skipped_deleted_ids,
        vec!["index-derived".to_owned(), "index-direct".to_owned()]
    );
}

#[test]
fn run_marker_detects_crash_gaps_and_clean_shutdown_leaves_no_gap() {
    let root = temp_path("marker");
    let path = root.join("run-marker.json");
    let marker = RunMarker::begin(&path, "run-1", at(0)).unwrap();
    assert!(RunMarker::begin(&path, "duplicate", at(1)).is_err());
    drop(marker);

    let mut started = RunMarker::open_or_recover(&path, "run-2", at(1)).unwrap();
    let first_gap = started.crash_gap.as_ref().unwrap();
    assert_eq!(first_gap.reason, GapReason::Crash);
    assert_eq!(first_gap.start, at(0));
    assert_eq!(first_gap.end, at(1));
    assert_eq!(started.marker.state().run_id, "run-2");
    assert!(!started.marker.state().clean_shutdown);
    started.marker.heartbeat(at(20)).unwrap();
    assert!(started.marker.heartbeat(at(19)).is_err());
    drop(started);

    let recovered = RunMarker::open_or_recover(&path, "run-3", at(30)).unwrap();
    let gap = recovered.crash_gap.unwrap();
    assert_eq!(gap.reason, GapReason::Crash);
    assert_eq!(gap.start, at(20));
    assert_eq!(gap.end, at(30));
    recovered.marker.finish_cleanly(at(40)).unwrap();
    assert!(!path.exists());

    let clean = RunMarker::open_or_recover(&path, "run-4", at(50)).unwrap();
    assert!(clean.crash_gap.is_none());
    assert!(clean.marker.finish_cleanly(at(60)).is_ok());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn corrupt_or_unsupported_run_marker_is_not_silently_overwritten() {
    let root = temp_path("corrupt");
    fs::create_dir_all(&root).unwrap();
    let path = root.join("run-marker.json");
    fs::write(&path, b"{not-json").unwrap();
    assert!(matches!(
        RunMarker::open_or_recover(&path, "run-2", at(0)),
        Err(ResourceError::Serialization(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), b"{not-json");
    fs::write(
        &path,
        br#"{"schema_version":99,"run_id":"x","started_at":"2026-12-20T11:00:00Z","last_heartbeat":"2026-12-20T11:00:00Z","clean_shutdown":false}"#,
    )
    .unwrap();
    assert!(matches!(
        RunMarker::open_or_recover(&path, "run-3", at(0)),
        Err(ResourceError::InvalidState(_))
    ));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn representative_storage_projection_breaks_down_monthly_bytes_and_budget() {
    let profile = StorageProfile::representative_weekday();
    let estimate = estimate_monthly_storage(&profile, 5_000_000_000).unwrap();
    assert_eq!(estimate.workdays_per_month, 22);
    assert_eq!(
        estimate.daily.images_bytes,
        profile.images_per_day * profile.average_image_bytes
    );
    assert_eq!(
        estimate.total_daily_bytes,
        estimate.daily.total_bytes().unwrap()
    );
    assert_eq!(
        estimate.total_monthly_bytes,
        estimate.monthly.total_bytes().unwrap()
    );
    assert_eq!(
        estimate.total_monthly_bytes,
        estimate.total_daily_bytes * 22
    );
    assert!(estimate.within_budget);
    assert!(estimate.total_monthly_bytes <= 5_000_000_000);
    assert_eq!(estimate.overage_bytes, 0);
    assert_eq!(
        estimate.headroom_bytes,
        5_000_000_000 - estimate.total_monthly_bytes
    );

    let over = estimate_monthly_storage(&profile, 1_000_000_000).unwrap();
    assert!(!over.within_budget);
    assert_eq!(over.headroom_bytes, 0);
    assert_eq!(over.overage_bytes, over.total_monthly_bytes - 1_000_000_000);

    let mut overflow = profile.clone();
    overflow.images_per_day = u64::MAX;
    overflow.average_image_bytes = 2;
    assert!(estimate_monthly_storage(&overflow, 5_000_000_000).is_err());
}
