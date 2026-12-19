mod common;

use chrono::Duration;
use common::{gap, observation, snapshot, ts, visual};
use thendock_core::{
    Capabilities, ContextQuery, ContextStore, CoreError, GitEvidence, ImportReport, RestoreTarget,
    SearchQuery, SourceKind, SyntheticScene, VersionEvidence,
};
use thendock_store::SqliteContextStore;

fn synthetic_scene() -> SyntheticScene {
    let mut editor_old = observation(
        "obs-editor-1528",
        SourceKind::Editor,
        "vscode",
        ts(15, 28, 0),
    );
    editor_old.title = Some("main.rs".into());
    editor_old.app = Some("SyntheticCode".into());
    let mut editor_latest = observation(
        "obs-editor-1529",
        SourceKind::Editor,
        "vscode",
        ts(15, 29, 0),
    );
    editor_latest.title = Some("main.rs connecting".into());
    editor_latest.app = Some("SyntheticCode".into());
    let mut browser = observation(
        "obs-browser-1531",
        SourceKind::Browser,
        "demo-browser",
        ts(15, 31, 0),
    );
    browser.title = Some("报错排查".into());
    browser.app = Some("DemoBrowser".into());
    browser.uri = Some("https://demo.example.test/issues/2".into());
    let future = observation(
        "obs-future-1533",
        SourceKind::Terminal,
        "demo-shell",
        ts(15, 33, 0),
    );

    SyntheticScene {
        schema_version: 1,
        observations: vec![editor_old, editor_latest, browser, future],
        snapshots: vec![
            snapshot("snap-d1-1530", "device-synthetic-1", ts(15, 30, 0)),
            snapshot("snap-d2-1529", "device-synthetic-2", ts(15, 29, 0)),
        ],
        visual_evidence: vec![
            visual(
                "shot-d1-1530",
                "device-synthetic-1",
                "display-1",
                ts(15, 30, 0),
            ),
            visual(
                "shot-d1-1531",
                "device-synthetic-1",
                "display-1",
                ts(15, 31, 0),
            ),
            visual(
                "shot-d2-1529",
                "device-synthetic-2",
                "display-2",
                ts(15, 29, 0),
            ),
            visual(
                "shot-future-1533",
                "device-synthetic-1",
                "display-1",
                ts(15, 33, 0),
            ),
        ],
        gaps: vec![
            gap(
                "gap-recent",
                Some("device-synthetic-1"),
                ts(15, 0, 0),
                ts(15, 15, 0),
            ),
            gap(
                "gap-old",
                Some("device-synthetic-1"),
                ts(15, 0, 0) - Duration::hours(24),
                ts(15, 20, 0) - Duration::hours(24),
            ),
            gap(
                "gap-future",
                Some("device-synthetic-1"),
                ts(15, 32, 1),
                ts(15, 35, 0),
            ),
            gap(
                "gap-overlap-past",
                Some("device-synthetic-1"),
                ts(10, 0, 0),
                ts(15, 31, 0),
            ),
            gap(
                "gap-running",
                Some("device-synthetic-1"),
                ts(15, 31, 30),
                ts(15, 40, 0),
            ),
            gap("gap-global", None, ts(15, 10, 0), ts(15, 11, 0)),
        ],
    }
}

#[test]
fn context_at_1532_uses_only_past_evidence_with_exact_deltas() {
    let store = SqliteContextStore::open_in_memory().unwrap();
    let report = store.import_scene(&synthetic_scene()).unwrap();
    assert_eq!(report.observations_inserted, 4);
    assert_eq!(report.snapshots_inserted, 2);
    assert_eq!(report.visual_evidence_inserted, 4);
    assert_eq!(report.gaps_inserted, 6);
    assert_eq!(report.duplicates_skipped, 0);

    let result = store
        .query_context(&ContextQuery::at(ts(15, 32, 0)))
        .unwrap();
    assert_eq!(result.query_at, ts(15, 32, 0));
    assert_eq!(
        result
            .observations
            .iter()
            .map(|hit| (hit.observation.id.as_str(), hit.delta_seconds))
            .collect::<Vec<_>>(),
        vec![("obs-browser-1531", 60), ("obs-editor-1529", 180)]
    );
    assert!(result
        .observations
        .iter()
        .all(|hit| hit.observation.id != "obs-future-1533"));
    assert!(result
        .observations
        .iter()
        .all(|hit| hit.observation.observed_at <= result.query_at && hit.delta_seconds >= 0));

    assert_eq!(result.snapshots.len(), 2);
    let first_device = result
        .snapshots
        .iter()
        .find(|hit| hit.snapshot.id == "snap-d1-1530")
        .unwrap();
    assert_eq!(first_device.delta_seconds, 120);
    let second_device = result
        .snapshots
        .iter()
        .find(|hit| hit.snapshot.id == "snap-d2-1529")
        .unwrap();
    assert_eq!(second_device.delta_seconds, 180);

    let display_one = result
        .visual_evidence
        .iter()
        .find(|hit| hit.evidence.display_id == "display-1")
        .unwrap();
    assert_eq!(display_one.evidence.id, "shot-d1-1531");
    assert_eq!(display_one.delta_seconds, 60);
    assert!(result
        .visual_evidence
        .iter()
        .all(|hit| hit.evidence.id != "shot-future-1533"));

    assert_eq!(
        result
            .gaps
            .iter()
            .map(|gap| gap.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "gap-overlap-past",
            "gap-recent",
            "gap-global",
            "gap-running"
        ]
    );
    assert!(result.missing_sources.is_empty());
}

#[test]
fn context_filters_device_source_and_reports_missing_layers() {
    let store = SqliteContextStore::open_in_memory().unwrap();
    store.import_scene(&synthetic_scene()).unwrap();

    let mut early = ContextQuery::at(ts(15, 27, 0));
    early.device_id = Some("device-synthetic-1".into());
    let early_result = store.query_context(&early).unwrap();
    assert!(early_result.observations.is_empty());
    assert!(early_result.snapshots.is_empty());
    assert!(early_result.visual_evidence.is_empty());
    assert_eq!(
        early_result
            .gaps
            .iter()
            .map(|gap| gap.id.as_str())
            .collect::<Vec<_>>(),
        vec!["gap-overlap-past", "gap-recent", "gap-global"]
    );
    assert_eq!(
        early_result.missing_sources,
        vec![SourceKind::Workspace, SourceKind::Screen]
    );

    let mut device_two = ContextQuery::at(ts(15, 32, 0));
    device_two.device_id = Some("device-synthetic-2".into());
    let device_result = store.query_context(&device_two).unwrap();
    assert!(device_result.observations.is_empty());
    assert_eq!(device_result.snapshots.len(), 1);
    assert_eq!(device_result.snapshots[0].snapshot.id, "snap-d2-1529");
    assert_eq!(device_result.snapshots[0].delta_seconds, 180);
    assert_eq!(device_result.visual_evidence.len(), 1);
    assert_eq!(device_result.visual_evidence[0].evidence.id, "shot-d2-1529");
    assert_eq!(
        device_result
            .gaps
            .iter()
            .map(|gap| gap.id.as_str())
            .collect::<Vec<_>>(),
        vec!["gap-global"]
    );

    let mut editor = ContextQuery::at(ts(15, 32, 0));
    editor.source = Some(SourceKind::Editor);
    let editor_result = store.query_context(&editor).unwrap();
    assert_eq!(editor_result.observations.len(), 1);
    assert_eq!(
        editor_result.observations[0].observation.id,
        "obs-editor-1529"
    );
    assert!(editor_result.snapshots.is_empty());
    assert!(editor_result.visual_evidence.is_empty());
    assert!(editor_result.missing_sources.is_empty());

    let mut workspace = ContextQuery::at(ts(15, 32, 0));
    workspace.source = Some(SourceKind::Workspace);
    let workspace_result = store.query_context(&workspace).unwrap();
    assert!(workspace_result.observations.is_empty());
    assert_eq!(workspace_result.snapshots.len(), 2);
    assert!(workspace_result.visual_evidence.is_empty());
    assert!(workspace_result.missing_sources.is_empty());
}

#[test]
fn file_store_survives_restart_and_import_is_idempotent() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("nested/context.sqlite3");
    let mut scene = synthetic_scene();
    let rich_observation = &mut scene.observations[0];
    rich_observation.capabilities = Capabilities::view_only();
    rich_observation.version = Some(VersionEvidence {
        kind: "content_hash".into(),
        value: "sha256-synthetic-rich".into(),
        detail: Some("full-field round trip".into()),
        observed_at: Some(ts(15, 28, 0)),
    });
    rich_observation.git = Some(GitEvidence {
        repository: Some("synthetic://repo/demo".into()),
        branch: Some("main".into()),
        worktree: Some("synthetic://worktree/demo".into()),
        commit: Some("0000000synthetic".into()),
    });
    rich_observation.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: "synthetic://workspace/main.rs".into(),
        app: Some("SyntheticCode".into()),
        profile: Some("profile-synthetic".into()),
        window_id: Some("window-synthetic".into()),
        tab_group: Some("group-synthetic".into()),
        position: Some(serde_json::json!({"line": 12, "column": 4})),
        workspace_root: Some("synthetic://workspace".into()),
        remote_target: Some("synthetic://remote".into()),
        metadata: serde_json::json!({"synthetic": true}),
    });
    rich_observation.payload = serde_json::json!({
        "nested": {"values": [1, 2, 3]},
        "flag": true
    });
    let expected_rich = rich_observation.clone();

    {
        let store = SqliteContextStore::open(&path).unwrap();
        let first = store.import_scene(&scene).unwrap();
        assert_eq!(
            first,
            ImportReport {
                observations_inserted: 4,
                snapshots_inserted: 2,
                visual_evidence_inserted: 4,
                gaps_inserted: 6,
                duplicates_skipped: 0,
            }
        );
        let second = store.import_scene(&scene).unwrap();
        assert_eq!(
            second,
            ImportReport {
                observations_inserted: 0,
                snapshots_inserted: 0,
                visual_evidence_inserted: 0,
                gaps_inserted: 0,
                duplicates_skipped: 16,
            }
        );
        assert!(!store.insert_observation(&expected_rich).unwrap());
        assert!(!store
            .insert_workspace_snapshot(&scene.snapshots[0])
            .unwrap());
        assert!(!store
            .insert_visual_evidence(&scene.visual_evidence[0])
            .unwrap());
        assert!(!store.insert_gap(&scene.gaps[0]).unwrap());
    }

    let reopened = SqliteContextStore::open(&path).unwrap();
    let stats = reopened.stats().unwrap();
    assert_eq!(stats.observations, 4);
    assert_eq!(stats.snapshots, 2);
    assert_eq!(stats.visual_evidence, 4);
    assert_eq!(stats.gaps, 6);
    let all = reopened.search(&Default::default()).unwrap();
    let restored = all
        .observations
        .iter()
        .find(|hit| hit.observation.id == expected_rich.id)
        .unwrap();
    assert_eq!(restored.observation, expected_rich);

    let query = reopened
        .query_context(&ContextQuery::at(ts(15, 32, 0)))
        .unwrap();
    assert_eq!(query.snapshots[0].delta_seconds, 120);
    assert_eq!(query.visual_evidence[0].delta_seconds, 60);

    let mut unsupported = scene;
    unsupported.schema_version = 2;
    let empty = SqliteContextStore::open_in_memory().unwrap();
    let error = empty.import_scene(&unsupported).unwrap_err();
    assert!(matches!(error, CoreError::InvalidInput(_)));
    assert_eq!(empty.stats().unwrap().observations, 0);
}

#[test]
fn invalid_scene_rolls_back_and_invalid_search_range_is_rejected() {
    let store = SqliteContextStore::open_in_memory().unwrap();
    let mut scene = synthetic_scene();
    scene.observations[1].object_id.clear();
    let error = store.import_scene(&scene).unwrap_err();
    assert!(matches!(error, CoreError::InvalidInput(_)));
    assert_eq!(store.stats().unwrap(), thendock_core::StoreStats::default());

    let error = store
        .search(&SearchQuery {
            from: Some(ts(15, 31, 0)),
            to: Some(ts(15, 30, 0)),
            ..SearchQuery::default()
        })
        .unwrap_err();
    assert!(matches!(error, CoreError::InvalidInput(_)));
}
