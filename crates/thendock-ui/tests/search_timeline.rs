use chrono::{TimeZone, Utc};
use thendock_core::{ContextStore, SearchQuery, SearchResult, SourceKind, Timestamp};
use thendock_ui::{
    build_timeline, MemoryBlobStore, MemoryContextStore, SourceState, TimelineGranularity,
    TimelineRequest,
};

fn at(hour: u32, minute: u32, second: u32) -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 18, hour, minute, second)
        .single()
        .expect("valid timestamp")
}

fn search(store: &MemoryContextStore, text: &str) -> SearchResult {
    store
        .search(&SearchQuery {
            text: Some(text.to_owned()),
            limit: None,
            ..SearchQuery::default()
        })
        .expect("search succeeds")
}

fn observation_ids(result: &SearchResult) -> Vec<String> {
    result
        .observations
        .iter()
        .map(|hit| hit.observation.id.clone())
        .collect()
}

#[test]
fn search_hits_chinese_filenames_urls_and_punctuated_errors_repeatably() {
    let store = MemoryContextStore::demo();
    let cases = [
        (
            "时间轴",
            vec!["obs-future", "obs-browser-review", "obs-agent-fix"],
        ),
        ("results-2026.csv", vec!["obs-editor-error"]),
        (
            "https://demo.invalid/docs/timeline?tab=review&lang=zh",
            vec!["obs-future", "obs-browser-review"],
        ),
        ("ERR_42: [连接] 超时!", vec!["obs-editor-error"]),
        ("err_42", vec!["obs-editor-error"]),
    ];
    for (term, expected) in cases {
        let first = search(&store, term);
        assert_eq!(observation_ids(&first), expected, "term: {term}");
        let first_json = serde_json::to_string(&first).expect("serializable");
        for _ in 0..2 {
            let next = search(&store, term);
            assert_eq!(
                serde_json::to_string(&next).expect("serializable"),
                first_json
            );
        }
    }
}

#[test]
fn search_applies_source_app_project_time_and_limit_filters() {
    let store = MemoryContextStore::demo();
    let filtered_time = store
        .search(&SearchQuery {
            text: Some("时间轴".to_owned()),
            to: Some(at(15, 32, 0)),
            limit: None,
            ..SearchQuery::default()
        })
        .expect("search succeeds");
    assert_eq!(
        observation_ids(&filtered_time),
        vec!["obs-browser-review", "obs-agent-fix"]
    );
    let agent_only = store
        .search(&SearchQuery {
            text: Some("时间轴".to_owned()),
            source: Some(SourceKind::Agent),
            limit: None,
            ..SearchQuery::default()
        })
        .expect("search succeeds");
    assert_eq!(observation_ids(&agent_only), vec!["obs-agent-fix"]);
    let editor_only = store
        .search(&SearchQuery {
            text: Some("err_42".to_owned()),
            app: Some("vs code".to_owned()),
            project: Some("实验项目".to_owned()),
            limit: None,
            ..SearchQuery::default()
        })
        .expect("search succeeds");
    assert_eq!(observation_ids(&editor_only), vec!["obs-editor-error"]);
    let limited = store
        .search(&SearchQuery {
            text: Some("时间轴".to_owned()),
            limit: Some(1),
            ..SearchQuery::default()
        })
        .expect("search succeeds");
    assert_eq!(observation_ids(&limited), vec!["obs-future"]);
    assert!(limited.visual_evidence.is_empty());
}

fn request(from: Timestamp, to: Timestamp, at: Timestamp) -> TimelineRequest {
    TimelineRequest {
        from: Some(from),
        to: Some(to),
        at: Some(at),
        granularity: TimelineGranularity::FifteenMinutes,
        ..TimelineRequest::default()
    }
}

#[test]
fn timeline_switches_granularity_and_source_app_project_filters() {
    let store = MemoryContextStore::demo();
    let blobs = MemoryBlobStore::demo();
    let query = request(at(15, 0, 0), at(16, 0, 0), at(15, 32, 0));
    let fine = build_timeline(&store, &blobs, &query, at(16, 0, 0)).expect("timeline");
    assert_eq!(fine.buckets.len(), 4);
    assert_eq!(fine.buckets[0].label, "15:00");
    let mut hourly = query.clone();
    hourly.granularity = TimelineGranularity::Hour;
    let coarse = build_timeline(&store, &blobs, &hourly, at(16, 0, 0)).expect("timeline");
    assert_eq!(coarse.buckets.len(), 1);
    let mut daily = query.clone();
    daily.granularity = TimelineGranularity::Day;
    let day = build_timeline(&store, &blobs, &daily, at(16, 0, 0)).expect("timeline");
    assert_eq!(day.buckets.len(), 1);

    let editor = build_timeline(
        &store,
        &blobs,
        &TimelineRequest {
            source: Some(SourceKind::Editor),
            ..query.clone()
        },
        at(16, 0, 0),
    )
    .expect("timeline");
    assert_eq!(editor.lanes.len(), 1);
    assert_eq!(editor.lanes[0].source_kind, SourceKind::Editor);
    let project = build_timeline(
        &store,
        &blobs,
        &TimelineRequest {
            project: Some("ThenDock".to_owned()),
            ..query.clone()
        },
        at(16, 0, 0),
    )
    .expect("timeline");
    assert!(project.lanes.iter().all(|lane| lane
        .items
        .iter()
        .all(|item| { item.project.as_deref() == Some("ThenDock") })));
    let app = build_timeline(
        &store,
        &blobs,
        &TimelineRequest {
            app: Some("VS Code".to_owned()),
            source: Some(SourceKind::Editor),
            ..query
        },
        at(16, 0, 0),
    )
    .expect("timeline");
    assert_eq!(app.lanes.len(), 1);
    assert_eq!(app.lanes[0].source.adapter, "vscode");
}

#[test]
fn timeline_reports_actual_times_deltas_future_exclusion_gaps_and_invalidation() {
    let store = MemoryContextStore::demo();
    let blobs = MemoryBlobStore::demo();
    let demo = build_timeline(
        &store,
        &blobs,
        &request(at(15, 0, 0), at(16, 0, 0), at(15, 32, 0)),
        at(16, 0, 0),
    )
    .expect("timeline");
    let browser = demo
        .lanes
        .iter()
        .find(|lane| lane.source.adapter == "chrome")
        .expect("browser lane");
    assert_eq!(browser.observed_at, Some(at(15, 30, 0)));
    assert_eq!(browser.delta_seconds, Some(120));
    assert_eq!(browser.state, SourceState::Current);
    assert!(browser.items.iter().all(|item| item.id != "obs-future"));
    assert_eq!(demo.gaps.len(), 1);
    assert!(demo.lanes.iter().all(|lane| lane.gaps.len() == 1));

    let future = observation("obs-future", at(15, 40, 0));
    let recent = observation("obs-recent", at(15, 20, 0));
    let old = observation("obs-old", at(15, 10, 0));
    let scene = thendock_core::SyntheticScene {
        observations: vec![recent.clone(), old, future],
        gaps: vec![thendock_core::Gap {
            id: "gap-locked".to_owned(),
            device_id: Some("device-test".to_owned()),
            start: at(15, 15, 0),
            end: at(15, 25, 0),
            reason: thendock_core::GapReason::Locked,
            detail: Some("synthetic lock".to_owned()),
        }],
        visual_evidence: vec![thendock_core::VisualEvidence {
            id: "shot-missing".to_owned(),
            device_id: "device-test".to_owned(),
            display_id: "display-1".to_owned(),
            captured_at: at(15, 18, 0),
            recorded_at: at(15, 18, 0),
            blob_id: "missing-blob".to_owned(),
            content_hash: "synthetic-hash".to_owned(),
            width: 800,
            height: 600,
            mime_type: "image/svg+xml".to_owned(),
            duplicate_of: None,
            ocr_text: None,
            related_observation_ids: vec![recent.id.clone()],
        }],
        ..Default::default()
    };
    let custom_store = MemoryContextStore::from_scene(scene);
    let empty_blobs = MemoryBlobStore::new();
    let mut query = request(at(15, 0, 0), at(15, 30, 0), at(15, 22, 0));
    query.stale_after_seconds = Some(60);
    let result =
        build_timeline(&custom_store, &empty_blobs, &query, at(16, 0, 0)).expect("timeline");
    let browser = result
        .lanes
        .iter()
        .find(|lane| lane.source_kind == SourceKind::Browser)
        .expect("browser lane");
    assert_eq!(browser.state, SourceState::Stale);
    assert_eq!(browser.delta_seconds, Some(120));
    assert!(browser.items.iter().all(|item| item.id != "obs-future"));
    let screen = result
        .lanes
        .iter()
        .find(|lane| lane.source_kind == SourceKind::Screen)
        .expect("screen lane");
    assert_eq!(screen.state, SourceState::Invalidated);
    assert_eq!(screen.items[0].observed_at, at(15, 18, 0));
    assert_eq!(screen.items[0].delta_seconds, 240);
    assert_eq!(
        screen.items[0].validity_reason.as_deref(),
        Some("证据内容不可用")
    );
    assert_eq!(result.invalidated_items, 1);
    assert!(result
        .lanes
        .iter()
        .flat_map(|lane| &lane.items)
        .all(|item| item.delta_seconds >= 0));
}

fn observation(id: &str, observed_at: Timestamp) -> thendock_core::Observation {
    thendock_core::Observation {
        id: id.to_owned(),
        device_id: "device-test".to_owned(),
        source: thendock_core::SourceRef::new(SourceKind::Browser, "chrome"),
        object_id: format!("https://demo.invalid/{id}"),
        observed_at,
        recorded_at: observed_at,
        capabilities: thendock_core::Capabilities::all_supported(),
        title: Some(id.to_owned()),
        app: Some("Chrome".to_owned()),
        project: Some("ThenDock".to_owned()),
        uri: None,
        searchable_text: None,
        version: None,
        git: None,
        restore: None,
        payload: serde_json::json!({}),
    }
}
