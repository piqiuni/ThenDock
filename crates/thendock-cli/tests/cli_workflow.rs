use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use chrono::{TimeZone, Utc};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tempfile::tempdir;
use thendock_core::{
    Capabilities, ContextResult, DeleteReport, Gap, GapReason, GitEvidence, ImportReport,
    Observation, RestoreTarget, SearchResult, SourceKind, SourceRef, StoreStats, SyntheticScene,
    Timestamp, VersionEvidence, VisualEvidence, WindowSnapshot, WorkspaceSnapshot,
};

fn ts(hour: u32, minute: u32, second: u32) -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 18, hour, minute, second)
        .single()
        .expect("valid synthetic timestamp")
}

fn run(store: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_thendock-cli-fixture"))
        .arg("--store")
        .arg(store)
        .args(args)
        .output()
        .expect("run thendock binary")
}

fn assert_success(output: &Output) -> String {
    assert!(
        output.status.success(),
        "command failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("UTF-8 stdout")
}

fn json_value(output: &Output) -> Value {
    serde_json::from_str(&assert_success(output)).expect("valid JSON stdout")
}

fn parse_json<T: DeserializeOwned>(output: &Output) -> T {
    serde_json::from_value(json_value(output)).expect("expected JSON payload")
}

fn observation(id: &str, kind: SourceKind, adapter: &str, observed_at: Timestamp) -> Observation {
    Observation {
        id: id.into(),
        device_id: "device-synthetic-1".into(),
        source: SourceRef::new(kind, adapter).with_version("synthetic-1.0"),
        object_id: format!("object-{id}"),
        observed_at,
        recorded_at: observed_at,
        capabilities: Capabilities::all_supported(),
        title: None,
        app: None,
        project: None,
        uri: None,
        searchable_text: None,
        version: None,
        git: None,
        restore: None,
        payload: json!({"synthetic": true}),
    }
}

fn snapshot(id: &str, observed_at: Timestamp) -> WorkspaceSnapshot {
    WorkspaceSnapshot {
        id: id.into(),
        device_id: "device-synthetic-1".into(),
        observed_at,
        recorded_at: observed_at,
        windows: vec![WindowSnapshot {
            app: "DemoEditor".into(),
            title: Some("Synthetic workspace".into()),
            stable_id: Some(format!("stable-{id}")),
            pid: Some(42),
            focused: true,
            minimized: false,
            visible: true,
            bounds: None,
            virtual_desktop: Some("desktop-synthetic".into()),
            restore: None,
        }],
        virtual_desktop: Some("desktop-synthetic".into()),
        displays: Vec::new(),
    }
}

fn visual(id: &str, captured_at: Timestamp) -> VisualEvidence {
    VisualEvidence {
        id: id.into(),
        device_id: "device-synthetic-1".into(),
        display_id: "display-1".into(),
        captured_at,
        recorded_at: captured_at,
        blob_id: format!("blob-{id}"),
        content_hash: format!("sha256-synthetic-{id}"),
        width: 1280,
        height: 720,
        mime_type: "image/png".into(),
        duplicate_of: None,
        ocr_text: None,
        related_observation_ids: Vec::new(),
    }
}

fn gap(id: &str, start: Timestamp, end: Timestamp) -> Gap {
    Gap {
        id: id.into(),
        device_id: Some("device-synthetic-1".into()),
        start,
        end,
        reason: GapReason::Idle,
        detail: Some("synthetic idle interval".into()),
    }
}

fn synthetic_scene() -> SyntheticScene {
    let mut editor = observation(
        "obs-editor-1530",
        SourceKind::Editor,
        "demo-editor",
        ts(15, 30, 0),
    );
    editor.object_id = "synthetic://workspace/main.rs".into();
    editor.title = Some("Synthetic editor task Alpha".into());
    editor.app = Some("DemoEditor".into());
    editor.project = Some("project-synthetic".into());
    editor.uri = Some("synthetic://workspace/main.rs".into());
    editor.searchable_text = Some("synthetic keyword quartz 报错".into());
    editor.capabilities = Capabilities::all_supported();
    editor.version = Some(VersionEvidence {
        kind: "content_hash".into(),
        value: "sha256-synthetic-editor".into(),
        detail: Some("synthetic version basis".into()),
        observed_at: Some(ts(15, 30, 0)),
    });
    editor.git = Some(GitEvidence {
        repository: Some("synthetic://repo/demo".into()),
        branch: Some("main".into()),
        worktree: Some("synthetic://worktree/demo".into()),
        commit: Some("0000000synthetic".into()),
    });
    editor.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: "synthetic://workspace/main.rs".into(),
        app: Some("DemoEditor".into()),
        profile: Some("profile-synthetic".into()),
        window_id: Some("window-synthetic".into()),
        tab_group: None,
        position: Some(json!({"line": 12, "column": 4})),
        workspace_root: Some("synthetic://workspace".into()),
        remote_target: None,
        metadata: json!({"synthetic": true}),
    });

    let mut browser = observation(
        "obs-browser-1531",
        SourceKind::Browser,
        "demo-browser",
        ts(15, 31, 0),
    );
    browser.object_id = "https://synthetic.invalid/issues/2".into();
    browser.title = Some("Synthetic issue lookup".into());
    browser.app = Some("DemoBrowser".into());
    browser.uri = Some("https://synthetic.invalid/issues/2".into());
    browser.searchable_text = Some("synthetic keyword quartz 报错".into());
    browser.capabilities = Capabilities::view_only();
    browser.version = Some(VersionEvidence {
        kind: "etag".into(),
        value: "\"synthetic-v2\"".into(),
        detail: None,
        observed_at: Some(ts(15, 31, 0)),
    });
    browser.restore = Some(RestoreTarget {
        kind: "url".into(),
        value: "https://synthetic.invalid/issues/2".into(),
        app: Some("DemoBrowser".into()),
        profile: Some("profile-browser".into()),
        ..RestoreTarget::default()
    });
    let mut future = observation(
        "obs-future-1533",
        SourceKind::Terminal,
        "demo-shell",
        ts(15, 33, 0),
    );
    future.title = Some("Synthetic future observation".into());
    future.searchable_text = Some("futureonly quartz".into());
    future.capabilities = Capabilities::unknown();

    let mut shot = visual("shot-1531", ts(15, 31, 0));
    shot.ocr_text = Some("Screenshot OCR quartz synthetic".into());
    shot.related_observation_ids = vec!["obs-browser-1531".into()];
    let mut future_shot = visual("shot-future-1533", ts(15, 33, 0));
    future_shot.ocr_text = Some("futureonly quartz".into());

    SyntheticScene {
        schema_version: 1,
        observations: vec![editor, browser, future],
        snapshots: vec![
            snapshot("snap-1530", ts(15, 30, 0)),
            snapshot("snap-future-1533", ts(15, 33, 0)),
        ],
        visual_evidence: vec![shot, future_shot],
        gaps: vec![
            gap("gap-recent", ts(15, 20, 0), ts(15, 25, 0)),
            gap("gap-future", ts(15, 33, 0), ts(15, 34, 0)),
        ],
    }
}

fn write_scene(path: &Path, scene: &SyntheticScene) {
    fs::write(path, serde_json::to_vec_pretty(scene).unwrap()).expect("write synthetic scene");
}

#[test]
fn cli_import_context_and_restart_round_trip_uses_only_past_evidence() {
    let directory = tempdir().unwrap();
    let store = directory.path().join("nested/local-context.sqlite3");
    let scene_path = directory.path().join("synthetic-scene.json");
    write_scene(&scene_path, &synthetic_scene());
    let scene_arg = scene_path.to_str().unwrap();

    let first: ImportReport = parse_json(&run(&store, &["import", scene_arg, "--json"]));
    assert_eq!(
        first,
        ImportReport {
            observations_inserted: 3,
            snapshots_inserted: 2,
            visual_evidence_inserted: 2,
            gaps_inserted: 2,
            duplicates_skipped: 0,
        }
    );

    let stats: StoreStats = parse_json(&run(&store, &["stats", "--json"]));
    assert_eq!(
        stats,
        StoreStats {
            observations: 3,
            snapshots: 2,
            visual_evidence: 2,
            gaps: 2,
        }
    );

    let second: ImportReport = parse_json(&run(&store, &["import", scene_arg, "--json"]));
    assert_eq!(
        second,
        ImportReport {
            duplicates_skipped: 9,
            ..ImportReport::default()
        }
    );

    let context_output = run(
        &store,
        &["context", "--at", "2026-12-18T23:32:00+08:00", "--json"],
    );
    let context_value = json_value(&context_output);
    let context: ContextResult = serde_json::from_value(context_value.clone()).unwrap();
    assert_eq!(context.query_at, ts(15, 32, 0));
    assert_eq!(
        context
            .observations
            .iter()
            .map(|hit| (hit.observation.id.as_str(), hit.delta_seconds))
            .collect::<Vec<_>>(),
        vec![("obs-browser-1531", 60), ("obs-editor-1530", 120)]
    );
    assert_eq!(context.snapshots.len(), 1);
    assert_eq!(context.snapshots[0].snapshot.id, "snap-1530");
    assert_eq!(context.snapshots[0].delta_seconds, 120);
    assert_eq!(context.visual_evidence.len(), 1);
    assert_eq!(context.visual_evidence[0].evidence.id, "shot-1531");
    assert_eq!(context.visual_evidence[0].delta_seconds, 60);
    assert_eq!(
        context
            .gaps
            .iter()
            .map(|gap| gap.id.as_str())
            .collect::<Vec<_>>(),
        vec!["gap-recent"]
    );
    assert!(context.missing_sources.is_empty());

    assert!(context
        .observations
        .iter()
        .all(|hit| hit.observation.id != "obs-future-1533"));
    assert!(context
        .snapshots
        .iter()
        .all(|hit| hit.snapshot.id != "snap-future-1533"));
    assert!(context
        .visual_evidence
        .iter()
        .all(|hit| hit.evidence.id != "shot-future-1533"));

    let browser = context
        .observations
        .iter()
        .find(|hit| hit.observation.id == "obs-browser-1531")
        .unwrap();
    assert_eq!(browser.observation.source.kind, SourceKind::Browser);
    assert_eq!(browser.observation.source.adapter, "demo-browser");
    assert_eq!(
        browser.observation.source.version.as_deref(),
        Some("synthetic-1.0")
    );
    assert_eq!(browser.observation.device_id, "device-synthetic-1");
    assert_eq!(
        browser.observation.object_id,
        "https://synthetic.invalid/issues/2"
    );
    assert_eq!(browser.observation.project, None);
    assert_eq!(
        browser.observation.capabilities.reopen,
        thendock_core::CapabilitySupport::Unsupported
    );
    assert_eq!(
        browser.observation.version.as_ref().unwrap().value,
        "\"synthetic-v2\""
    );
    assert_eq!(
        browser.observation.restore.as_ref().unwrap().value,
        "https://synthetic.invalid/issues/2"
    );

    let editor = context
        .observations
        .iter()
        .find(|hit| hit.observation.id == "obs-editor-1530")
        .unwrap();
    assert_eq!(
        editor.observation.git.as_ref().unwrap().commit.as_deref(),
        Some("0000000synthetic")
    );
    assert_eq!(
        editor.observation.restore.as_ref().unwrap().position,
        Some(json!({"line": 12, "column": 4}))
    );

    let browser_json = context_value["observations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hit| hit["observation"]["id"] == "obs-browser-1531")
        .unwrap();
    assert!(browser_json["observation"].get("project").is_none());
    assert_eq!(
        browser_json["observation"]["capabilities"]["search"],
        "supported"
    );

    let human_context = assert_success(&run(&store, &["context", "--at", "2026-12-18T15:32:00Z"]));
    assert!(human_context.contains("Context at 2026-12-18T15:32:00Z"));
    assert!(human_context.contains("observed 2026-12-18T15:30:00Z | delta: 120s before query"));
    assert!(human_context.contains("observed 2026-12-18T15:31:00Z | delta: 60s before query"));
    assert!(human_context.contains(
        "capabilities: record=supported search=supported reopen=unsupported locate=unsupported"
    ));
    assert!(human_context.contains("version=etag:\"synthetic-v2\""));
    assert!(
        human_context.contains("restore entry: kind=url value=https://synthetic.invalid/issues/2")
    );
    assert!(human_context.contains("project=<unknown>"));
    assert!(human_context.contains("unknown fields: project, git"));
    assert!(!human_context.contains("obs-future-1533"));
    assert!(!human_context.contains("snap-future-1533"));
    assert!(!human_context.contains("shot-future-1533"));

    let editor_search: SearchResult = parse_json(&run(
        &store,
        &[
            "search",
            "QUARTZ",
            "--from",
            "2026-12-18T15:30:00Z",
            "--to",
            "2026-12-18T15:32:00Z",
            "--source",
            "editor",
            "--json",
        ],
    ));
    assert_eq!(editor_search.observations.len(), 1);
    assert_eq!(
        editor_search.observations[0].observation.id,
        "obs-editor-1530"
    );
    assert_eq!(
        editor_search.observations[0].matched_fields,
        vec!["searchable_text"]
    );
    assert!(editor_search.visual_evidence.is_empty());

    let ranged_search: SearchResult = parse_json(&run(
        &store,
        &[
            "search",
            "quartz",
            "--from",
            "2026-12-18T15:30:00Z",
            "--to",
            "2026-12-18T15:32:00Z",
            "--json",
        ],
    ));
    assert_eq!(
        ranged_search
            .observations
            .iter()
            .map(|hit| hit.observation.id.as_str())
            .collect::<Vec<_>>(),
        vec!["obs-browser-1531", "obs-editor-1530"]
    );
    assert_eq!(ranged_search.visual_evidence.len(), 1);
    assert_eq!(ranged_search.visual_evidence[0].evidence.id, "shot-1531");

    let human_search = assert_success(&run(&store, &["search", "quartz", "--source", "editor"]));
    assert!(human_search.contains("snippet: synthetic keyword quartz 报错"));
    assert!(human_search.contains(
        "none matched (only explicitly stored OCR text is searched; missing OCR is unknown)"
    ));
}

#[test]
fn cli_delete_requires_confirmation_and_invalid_inputs_do_not_mutate_store() {
    let directory = tempdir().unwrap();
    let store = directory.path().join("local-context.sqlite3");
    let scene_path = directory.path().join("synthetic-scene.json");
    write_scene(&scene_path, &synthetic_scene());
    let scene_arg = scene_path.to_str().unwrap();
    let first: ImportReport = parse_json(&run(&store, &["import", scene_arg, "--json"]));
    assert_eq!(first.observations_inserted, 3);
    let baseline: StoreStats = parse_json(&run(&store, &["stats", "--json"]));

    let denied = run(&store, &["delete", "--app", "DemoEditor", "--json"]);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("delete requires explicit --confirm"));
    let after_denied: StoreStats = parse_json(&run(&store, &["stats", "--json"]));
    assert_eq!(after_denied, baseline);

    let bad_range = run(
        &store,
        &[
            "search",
            "quartz",
            "--from",
            "2026-12-18T15:33:00Z",
            "--to",
            "2026-12-18T15:32:00Z",
        ],
    );
    assert!(!bad_range.status.success());
    assert!(String::from_utf8_lossy(&bad_range.stderr)
        .contains("time range start must not be after its end"));

    let mut invalid_scene = synthetic_scene();
    invalid_scene.observations[1].object_id.clear();
    let invalid_path = directory.path().join("invalid-scene.json");
    write_scene(&invalid_path, &invalid_scene);
    let invalid_import = run(
        &store,
        &["import", invalid_path.to_str().unwrap(), "--json"],
    );
    assert!(!invalid_import.status.success());
    assert!(String::from_utf8_lossy(&invalid_import.stderr).contains("object_id must not be empty"));
    let after_invalid: StoreStats = parse_json(&run(&store, &["stats", "--json"]));
    assert_eq!(after_invalid, baseline);

    let deleted: DeleteReport = parse_json(&run(
        &store,
        &[
            "delete",
            "--from",
            "2026-12-18T15:30:00Z",
            "--to",
            "2026-12-18T15:32:00Z",
            "--app",
            "DemoEditor",
            "--device",
            "device-synthetic-1",
            "--confirm",
            "--json",
        ],
    ));
    assert_eq!(
        deleted,
        DeleteReport {
            observations: 1,
            snapshots: 1,
            derived_items: 1,
            ..DeleteReport::default()
        }
    );

    let site_deleted: DeleteReport = parse_json(&run(
        &store,
        &[
            "delete",
            "--site",
            "synthetic.invalid",
            "--confirm",
            "--json",
        ],
    ));
    assert_eq!(
        site_deleted,
        DeleteReport {
            observations: 1,
            visual_evidence: 1,
            derived_items: 2,
            ..DeleteReport::default()
        }
    );
    let after_delete: StoreStats = parse_json(&run(&store, &["stats", "--json"]));
    assert_eq!(
        after_delete,
        StoreStats {
            observations: 1,
            snapshots: 1,
            visual_evidence: 1,
            gaps: 2,
        }
    );

    let context: ContextResult = parse_json(&run(
        &store,
        &["context", "--at", "2026-12-18T15:32:00Z", "--json"],
    ));
    assert!(context.observations.is_empty());
    assert!(context.snapshots.is_empty());
    assert!(context.visual_evidence.is_empty());
    assert_eq!(
        context.missing_sources,
        vec![SourceKind::Workspace, SourceKind::Screen]
    );
}

#[test]
fn documented_synthetic_scene_example_matches_scene_schema() {
    let document = include_str!("../../../docs/LOCAL_CONTEXT.md");
    let start = document.find("```json").expect("JSON example marker") + "```json".len();
    let body = &document[start..];
    let body = body
        .strip_prefix("\r\n")
        .or_else(|| body.strip_prefix('\n'))
        .expect("newline after JSON marker");
    let end = body.find("\n```").expect("closing JSON fence");
    let scene: SyntheticScene =
        serde_json::from_str(&body[..end]).expect("documented scene deserializes");
    assert_eq!(scene.schema_version, 1);
    assert_eq!(scene.observations.len(), 1);
    assert_eq!(scene.snapshots.len(), 1);
    assert_eq!(scene.visual_evidence.len(), 1);
    assert_eq!(scene.gaps.len(), 1);
}
