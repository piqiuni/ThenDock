mod common;

use common::{gap, observation, snapshot, ts, visual};
use thendock_core::{
    ContextStore, DeleteFilter, RestoreTarget, SearchQuery, SourceKind, SyntheticScene,
};
use thendock_store::SqliteContextStore;

fn search_scene() -> SyntheticScene {
    let mut cjk = observation("obs-cjk", SourceKind::Editor, "demo-editor", ts(15, 30, 0));
    cjk.title = Some("报错排查".into());
    cjk.app = Some("SyntheticCode".into());
    cjk.project = Some("project-alpha".into());
    cjk.searchable_text = Some("运行检索 打开配置 报错".into());

    let mut file = observation("obs-file", SourceKind::Editor, "demo-editor", ts(15, 28, 0));
    file.title = Some("main.rs".into());
    file.app = Some("SyntheticCode".into());
    file.project = Some("project-alpha".into());
    file.uri = Some("synthetic://workspace/main.rs".into());

    let mut url = observation(
        "obs-url",
        SourceKind::Browser,
        "demo-browser",
        ts(15, 31, 0),
    );
    url.title = Some("Docs issue".into());
    url.app = Some("DemoBrowser".into());
    url.project = Some("project-alpha".into());
    url.uri = Some("https://demo.example.test/docs?issue=2&view=compact".into());
    url.searchable_text = Some("报错 ERROR: E_DEMO (code 42)".into());

    let mut literal = observation(
        "obs-literal",
        SourceKind::Terminal,
        "demo-shell",
        ts(15, 29, 0),
    );
    literal.searchable_text = Some("100% ready_ok".into());

    let mut with_ocr = visual(
        "shot-ocr",
        "device-synthetic-1",
        "display-1",
        ts(15, 30, 30),
    );
    with_ocr.ocr_text = Some("画面中的报错与检索".into());
    with_ocr.related_observation_ids = vec!["obs-url".into()];
    let without_ocr = visual(
        "shot-no-ocr",
        "device-synthetic-1",
        "display-1",
        ts(15, 31, 30),
    );
    let mut unlinked = visual(
        "shot-unlinked",
        "device-synthetic-1",
        "display-2",
        ts(15, 32, 0),
    );
    unlinked.ocr_text = Some("报错 unlinked".into());

    SyntheticScene {
        schema_version: 1,
        observations: vec![cjk, file, url, literal],
        snapshots: Vec::new(),
        visual_evidence: vec![with_ocr, without_ocr, unlinked],
        gaps: Vec::new(),
    }
}

#[test]
fn search_matches_cjk_filenames_urls_punctuation_and_literal_wildcards() {
    let store = SqliteContextStore::open_in_memory().unwrap();
    store.import_scene(&search_scene()).unwrap();

    let cases = [
        ("报错", vec!["obs-url", "obs-cjk"]),
        ("检索", vec!["obs-cjk"]),
        ("打开配置", vec!["obs-cjk"]),
        ("MAIN.RS", vec!["obs-file"]),
        ("demo.example.test/docs?issue=2", vec!["obs-url"]),
        ("error: e_demo (code 42)", vec!["obs-url"]),
        ("%", vec!["obs-literal"]),
        ("_ok", vec!["obs-literal"]),
    ];
    for (query, expected_ids) in cases {
        let result = store
            .search(&SearchQuery {
                text: Some(query.into()),
                ..SearchQuery::default()
            })
            .unwrap();
        let ids = result
            .observations
            .iter()
            .map(|hit| hit.observation.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, expected_ids, "query: {query}");
    }

    let cjk = store
        .search(&SearchQuery {
            text: Some("报错".into()),
            ..SearchQuery::default()
        })
        .unwrap();
    let cjk_hit = cjk
        .observations
        .iter()
        .find(|hit| hit.observation.id == "obs-cjk")
        .unwrap();
    assert_eq!(cjk_hit.matched_fields, vec!["title", "searchable_text"]);
    assert!(cjk_hit.snippet.as_deref().unwrap().contains("报错"));

    let error_hit = store
        .search(&SearchQuery {
            text: Some("e_demo (code 42)".into()),
            ..SearchQuery::default()
        })
        .unwrap();
    let error_hit = &error_hit.observations[0];
    assert_eq!(error_hit.matched_fields, vec!["searchable_text"]);
    assert!(error_hit
        .snippet
        .as_deref()
        .unwrap()
        .contains("ERROR: E_DEMO (code 42)"));
    assert_eq!(
        cjk.visual_evidence
            .iter()
            .map(|hit| (hit.evidence.id.as_str(), hit.matched_field.as_str()))
            .collect::<Vec<_>>(),
        vec![("shot-unlinked", "ocr_text"), ("shot-ocr", "ocr_text")]
    );
    assert!(cjk
        .visual_evidence
        .iter()
        .all(|hit| hit.evidence.id != "shot-no-ocr"));
}

#[test]
fn search_filters_time_source_app_project_and_combined_limit() {
    let store = SqliteContextStore::open_in_memory().unwrap();
    store.import_scene(&search_scene()).unwrap();

    let filtered = store
        .search(&SearchQuery {
            text: Some("报错".into()),
            from: Some(ts(15, 30, 0)),
            to: Some(ts(15, 31, 0)),
            ..SearchQuery::default()
        })
        .unwrap();
    assert_eq!(
        filtered
            .observations
            .iter()
            .map(|hit| hit.observation.id.as_str())
            .collect::<Vec<_>>(),
        vec!["obs-url", "obs-cjk"]
    );
    assert_eq!(
        filtered
            .visual_evidence
            .iter()
            .map(|hit| hit.evidence.id.as_str())
            .collect::<Vec<_>>(),
        vec!["shot-ocr"]
    );

    let app_filtered = store
        .search(&SearchQuery {
            text: Some("报错".into()),
            app: Some("demobrowser".into()),
            project: Some("PROJECT-ALPHA".into()),
            ..SearchQuery::default()
        })
        .unwrap();
    assert_eq!(app_filtered.observations.len(), 1);
    assert_eq!(
        app_filtered.visual_evidence[0].evidence.id, "shot-ocr",
        "visual evidence matches app/project only through a related observation"
    );

    let source_filtered = store
        .search(&SearchQuery {
            text: Some("报错".into()),
            source: Some(SourceKind::Browser),
            ..SearchQuery::default()
        })
        .unwrap();
    assert_eq!(source_filtered.observations.len(), 1);
    assert!(source_filtered.visual_evidence.is_empty());

    let limited = store
        .search(&SearchQuery {
            text: Some("报错".into()),
            limit: Some(2),
            ..SearchQuery::default()
        })
        .unwrap();
    assert_eq!(
        limited.observations.len() + limited.visual_evidence.len(),
        2
    );
    assert_eq!(limited.visual_evidence[0].evidence.id, "shot-unlinked");
    assert_eq!(limited.observations[0].observation.id, "obs-url");

    let no_text = store.search(&SearchQuery::default()).unwrap();
    assert_eq!(no_text.observations.len(), 4);
    assert_eq!(no_text.visual_evidence.len(), 3);
    assert_eq!(no_text.visual_evidence[0].matched_field, "captured_at");
    assert!(no_text.visual_evidence[0].snippet.is_none());
}

#[test]
fn delete_filters_records_and_cleans_derived_indexes() {
    let store = SqliteContextStore::open_in_memory().unwrap();
    let mut editor = observation(
        "obs-editor",
        SourceKind::Editor,
        "demo-editor",
        ts(15, 30, 0),
    );
    editor.app = Some("SyntheticCode".into());
    editor.searchable_text = Some("报错 editor".into());

    let mut web = observation(
        "obs-web",
        SourceKind::Browser,
        "demo-browser",
        ts(15, 31, 0),
    );
    web.app = Some("DemoBrowser".into());
    web.uri = Some("https://demo.example.test/docs".into());
    web.searchable_text = Some("报错 web".into());

    let mut snap = snapshot("snap-web", "device-synthetic-1", ts(15, 30, 0));
    snap.windows[0].app = "DemoBrowser".into();
    snap.windows[0].restore = Some(RestoreTarget {
        kind: "url".into(),
        value: "https://demo.example.test/docs".into(),
        ..RestoreTarget::default()
    });

    let mut linked = visual("shot-web", "device-synthetic-1", "display-1", ts(15, 31, 0));
    linked.ocr_text = Some("报错 screenshot".into());
    linked.related_observation_ids = vec!["obs-web".into()];
    let mut unlinked = visual(
        "shot-free",
        "device-synthetic-1",
        "display-2",
        ts(15, 31, 0),
    );
    unlinked.ocr_text = Some("报错 free".into());

    let scene = SyntheticScene {
        observations: vec![editor, web],
        snapshots: vec![snap],
        visual_evidence: vec![linked, unlinked],
        gaps: vec![gap(
            "gap-one",
            Some("device-synthetic-1"),
            ts(15, 10, 0),
            ts(15, 20, 0),
        )],
        ..SyntheticScene::default()
    };
    store.import_scene(&scene).unwrap();

    let report = store
        .delete(&DeleteFilter {
            from: Some(ts(15, 30, 0)),
            to: Some(ts(15, 32, 0)),
            app: Some("demobrowser".into()),
            website: Some("DEMO.EXAMPLE.TEST".into()),
            device_id: Some("device-synthetic-1".into()),
        })
        .unwrap();
    assert_eq!(report.observations, 1);
    assert_eq!(report.snapshots, 1);
    assert_eq!(report.visual_evidence, 1);
    assert_eq!(report.gaps, 0);
    assert_eq!(report.derived_items, 2);

    let remaining = store
        .search(&SearchQuery {
            text: Some("报错".into()),
            ..SearchQuery::default()
        })
        .unwrap();
    assert_eq!(
        remaining
            .observations
            .iter()
            .map(|hit| hit.observation.id.as_str())
            .collect::<Vec<_>>(),
        vec!["obs-editor"]
    );
    assert_eq!(
        remaining
            .visual_evidence
            .iter()
            .map(|hit| hit.evidence.id.as_str())
            .collect::<Vec<_>>(),
        vec!["shot-free"]
    );

    let cleared = store.delete(&DeleteFilter::default()).unwrap();
    assert_eq!(cleared.observations, 1);
    assert_eq!(cleared.snapshots, 0);
    assert_eq!(cleared.visual_evidence, 1);
    assert_eq!(cleared.gaps, 1);
    assert_eq!(cleared.derived_items, 2);
    assert_eq!(store.stats().unwrap(), thendock_core::StoreStats::default());
}
