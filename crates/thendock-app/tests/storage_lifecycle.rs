use std::fs;

use chrono::{Duration, Utc};
use tempfile::TempDir;
use thendock_app::{AppConfig, AppRuntime};
use thendock_core::{
    Capabilities, ContextStore, DeleteFilter, Observation, SearchQuery, SourceKind, SourceRef,
    SyntheticScene, Timestamp, VisualEvidence,
};

const PASSPHRASE: &str = "synthetic-storage-lifecycle-passphrase";

fn observation(id: &str, at: Timestamp, app: &str, secret: &str) -> Observation {
    Observation {
        id: id.to_owned(),
        device_id: "device-synthetic-lifecycle".to_owned(),
        source: SourceRef::new(SourceKind::Editor, "synthetic-lifecycle-editor"),
        object_id: format!("object-{id}"),
        observed_at: at,
        recorded_at: at,
        capabilities: Capabilities::all_supported(),
        title: Some(format!("Synthetic {secret}")),
        app: Some(app.to_owned()),
        project: Some("synthetic-storage-project".to_owned()),
        uri: None,
        searchable_text: Some(format!("indexed {secret}")),
        version: None,
        git: None,
        restore: None,
        payload: serde_json::json!({"synthetic": true}),
    }
}

fn evidence(
    id: &str,
    at: Timestamp,
    blob_id: &str,
    observation_id: &str,
    ocr: Option<&str>,
) -> VisualEvidence {
    VisualEvidence {
        id: id.to_owned(),
        device_id: "device-synthetic-lifecycle".to_owned(),
        display_id: "display-synthetic-lifecycle".to_owned(),
        captured_at: at,
        recorded_at: at,
        blob_id: blob_id.to_owned(),
        content_hash: format!("sha256:{id}"),
        width: 16,
        height: 16,
        mime_type: "image/png".to_owned(),
        duplicate_of: None,
        ocr_text: ocr.map(str::to_owned),
        related_observation_ids: vec![observation_id.to_owned()],
    }
}

fn put_blob_pair(runtime: &AppRuntime, blob_id: &str) {
    for id in [blob_id.to_owned(), format!("{blob_id}-thumb")] {
        runtime
            .blobs()
            .put(&id, b"synthetic-encrypted-visual")
            .expect("put synthetic blob");
    }
}

fn assert_search_empty(runtime: &AppRuntime, text: &str) {
    let result = runtime
        .store()
        .search(&SearchQuery {
            text: Some(text.to_owned()),
            ..SearchQuery::default()
        })
        .expect("search synthetic store");
    assert!(result.observations.is_empty(), "observation leak: {text}");
    assert!(result.visual_evidence.is_empty(), "visual leak: {text}");
}

fn top_level_tdf_count(runtime: &AppRuntime) -> usize {
    fs::read_dir(runtime.config().blobs_dir())
        .expect("read blob root")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_file())
                && entry.path().extension().and_then(|value| value.to_str()) == Some("tdf")
        })
        .count()
}

#[test]
fn confirmed_manual_delete_cleans_indexes_shared_blobs_and_thumbnails_across_restart() {
    let temp = TempDir::new().expect("temp dir");
    let data_dir = temp.path().join("data");
    let config = AppConfig::isolated(&data_dir).with_passphrase(PASSPHRASE, true);
    let now = Utc::now();
    let recorded_at = now - Duration::hours(1);
    let scene = SyntheticScene {
        schema_version: 1,
        observations: vec![
            observation(
                "obs-delete",
                recorded_at,
                "SyntheticDelete",
                "DELETE_INDEX_SECRET",
            ),
            observation(
                "obs-keep",
                recorded_at,
                "SyntheticKeep",
                "KEEP_INDEX_SECRET",
            ),
        ],
        snapshots: Vec::new(),
        visual_evidence: vec![
            evidence(
                "shot-delete",
                recorded_at,
                "blob-delete",
                "obs-delete",
                Some("DELETE_OCR_SECRET"),
            ),
            evidence(
                "shot-shared-delete",
                recorded_at,
                "blob-shared",
                "obs-delete",
                None,
            ),
            evidence(
                "shot-shared-keep",
                recorded_at,
                "blob-shared",
                "obs-keep",
                None,
            ),
            evidence(
                "shot-keep",
                recorded_at,
                "blob-keep",
                "obs-keep",
                Some("KEEP_OCR_SECRET"),
            ),
        ],
        gaps: Vec::new(),
    };

    let runtime = AppRuntime::open(config.clone()).expect("open runtime");
    runtime.store().import_scene(&scene).expect("import scene");
    for blob_id in ["blob-delete", "blob-shared", "blob-keep"] {
        put_blob_pair(&runtime, blob_id);
    }

    let delete_filter = DeleteFilter {
        app: Some("SyntheticDelete".to_owned()),
        ..DeleteFilter::default()
    };
    let confirmation = runtime
        .lifecycle()
        .prepare_delete(&delete_filter)
        .expect("prepare delete");
    let report = runtime
        .lifecycle()
        .delete(&delete_filter, &confirmation.token, true)
        .expect("confirmed delete");
    assert_eq!(report.observations, 1);
    assert_eq!(report.visual_evidence, 2);
    assert_eq!(report.derived_items, 2);
    assert!(!runtime.blobs().exists("blob-delete").unwrap());
    assert!(!runtime.blobs().exists("blob-delete-thumb").unwrap());
    assert!(runtime.blobs().exists("blob-shared").unwrap());
    assert!(runtime.blobs().exists("blob-shared-thumb").unwrap());
    assert!(runtime.blobs().exists("blob-keep").unwrap());
    assert!(runtime.blobs().exists("blob-keep-thumb").unwrap());
    assert_search_empty(&runtime, "DELETE_INDEX_SECRET");
    assert_search_empty(&runtime, "DELETE_OCR_SECRET");
    let shared_blob_file_count = top_level_tdf_count(&runtime);
    assert_eq!(shared_blob_file_count, 4);
    assert_eq!(runtime.store().stats().unwrap().observations, 1);
    assert_eq!(runtime.store().stats().unwrap().visual_evidence, 2);
    drop(runtime);

    let restarted = AppRuntime::open(config).expect("restart after delete");
    assert_search_empty(&restarted, "DELETE_INDEX_SECRET");
    assert_search_empty(&restarted, "DELETE_OCR_SECRET");
    assert_eq!(top_level_tdf_count(&restarted), shared_blob_file_count);
    assert_eq!(restarted.store().stats().unwrap().observations, 1);
    assert_eq!(restarted.store().stats().unwrap().visual_evidence, 2);

    let keep_filter = DeleteFilter {
        app: Some("SyntheticKeep".to_owned()),
        ..DeleteFilter::default()
    };
    let confirmation = restarted
        .lifecycle()
        .prepare_delete(&keep_filter)
        .expect("prepare final delete");
    let report = restarted
        .lifecycle()
        .delete(&keep_filter, &confirmation.token, true)
        .expect("final delete");
    assert_eq!(report.observations, 1);
    assert_eq!(report.visual_evidence, 2);
    assert_eq!(top_level_tdf_count(&restarted), 0);
    assert_eq!(
        restarted.store().stats().unwrap(),
        thendock_core::StoreStats::default()
    );
    drop(restarted);
    temp.close().expect("release temp dir");
}

#[test]
fn maintenance_reconciles_managed_orphans_without_crossing_blob_root_and_retries_after_restart() {
    let temp = TempDir::new().expect("temp dir");
    let data_dir = temp.path().join("data");
    let config = AppConfig::isolated(&data_dir).with_passphrase(PASSPHRASE, true);
    let recorded_at = Utc::now() - Duration::hours(1);
    let scene = SyntheticScene {
        schema_version: 1,
        observations: vec![observation(
            "obs-protected",
            recorded_at,
            "SyntheticKeep",
            "PROTECTED_SECRET",
        )],
        snapshots: Vec::new(),
        visual_evidence: vec![evidence(
            "shot-protected",
            recorded_at,
            "blob-protected",
            "obs-protected",
            Some("PROTECTED_OCR"),
        )],
        gaps: Vec::new(),
    };

    let runtime = AppRuntime::open(config.clone()).expect("open runtime");
    runtime.store().import_scene(&scene).expect("import scene");
    put_blob_pair(&runtime, "blob-protected");
    put_blob_pair(&runtime, "orphan-retry");

    let blob_root = runtime.config().blobs_dir();
    let unmanaged = blob_root.join("not-hex.tdf");
    let nested = blob_root.join("6f727068616e2d646972.tdf");
    fs::create_dir_all(&nested).expect("create nested sentinel directory");
    fs::write(&unmanaged, b"synthetic-unmanaged-sentinel").expect("write unmanaged sentinel");
    fs::write(
        nested.join("nested-orphan.tdf"),
        b"synthetic-nested-sentinel",
    )
    .expect("write nested sentinel");

    let report = runtime
        .purge_expired()
        .expect("maintenance purge and reconciliation");
    assert_eq!(report.observations + report.visual_evidence, 0);
    assert!(runtime.blobs().exists("blob-protected").unwrap());
    assert!(runtime.blobs().exists("blob-protected-thumb").unwrap());
    assert_eq!(
        runtime.blobs().get("blob-protected").unwrap(),
        b"synthetic-encrypted-visual"
    );
    assert!(!runtime.blobs().exists("orphan-retry").unwrap());
    assert!(!runtime.blobs().exists("orphan-retry-thumb").unwrap());
    assert!(unmanaged.is_file());
    assert!(nested.join("nested-orphan.tdf").is_file());

    put_blob_pair(&runtime, "orphan-after-restart");
    drop(runtime);

    let restarted = AppRuntime::open(config).expect("restart before retry");
    let report = restarted
        .purge_expired()
        .expect("retry orphan reconciliation after restart");
    assert_eq!(report.observations + report.visual_evidence, 0);
    assert!(restarted.blobs().exists("blob-protected").unwrap());
    assert!(restarted.blobs().exists("blob-protected-thumb").unwrap());
    assert!(!restarted.blobs().exists("orphan-after-restart").unwrap());
    assert!(!restarted
        .blobs()
        .exists("orphan-after-restart-thumb")
        .unwrap());
    assert!(unmanaged.is_file());
    assert!(nested.join("nested-orphan.tdf").is_file());
    drop(restarted);
    temp.close().expect("release temp dir");
}
