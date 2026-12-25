use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use reqwest::header::AUTHORIZATION;
use reqwest::StatusCode;
use serde_json::json;
use thendock_core::{
    AgentGrant, Capabilities, ContextStore, Gap, GapReason, Observation, PermissionScope,
    PermissionSet, SourceKind, SourceRef, Timestamp,
};
use thendock_ui::{
    MemoryBlobStore, MemoryContextStore, OcrService, SyntheticOcrEngine, TrayRuntime, UiLifecycle,
    UiServer, UiServerConfig, UiServerOptions, UiService,
};

fn utc(y: i32, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> Timestamp {
    Utc.with_ymd_and_hms(y, m, d, hh, mm, ss).unwrap()
}

fn launch_parts(server: &UiServer) -> (String, String) {
    let launch = server.session_launch().expect("session launch");
    let endpoint = launch.endpoint().to_owned();
    let mut bytes = Vec::new();
    launch.write_stdin(&mut bytes).expect("serialize session");
    let wire: serde_json::Value = serde_json::from_slice(&bytes).expect("session JSON");
    (endpoint, wire["bearer_token"].as_str().unwrap().to_owned())
}

fn seed_store(store: &MemoryContextStore) {
    let insert_act = |id: &str, app: &str, project: &str, start: Timestamp, end: Timestamp| {
        store
            .insert_observation(&Observation {
                id: id.to_owned(),
                device_id: "dev-1".to_owned(),
                source: SourceRef::new(SourceKind::Activity, "windows-activity"),
                object_id: format!("window:{id}"),
                observed_at: start,
                recorded_at: end,
                capabilities: Capabilities::view_only(),
                title: Some(format!("{app} title")),
                app: Some(app.to_owned()),
                project: Some(project.to_owned()),
                uri: None,
                searchable_text: None,
                version: None,
                git: None,
                restore: None,
                payload: json!({
                    "start": start.to_rfc3339(),
                    "end": end.to_rfc3339(),
                    "duration_ms": (end - start).num_milliseconds(),
                }),
            })
            .unwrap();
    };
    insert_act(
        "a1",
        "Code",
        "Alpha",
        utc(2026, 12, 24, 9, 0, 0),
        utc(2026, 12, 24, 9, 30, 0),
    );
    insert_act(
        "a2",
        "Edge",
        "Beta",
        utc(2026, 12, 24, 9, 30, 0),
        utc(2026, 12, 24, 9, 45, 0),
    );
    // Non-activity observation must be ignored by activity summary.
    store
        .insert_observation(&Observation {
            id: "b1".to_owned(),
            device_id: "dev-1".to_owned(),
            source: SourceRef::new(SourceKind::Browser, "edge"),
            object_id: "url:example".to_owned(),
            observed_at: utc(2026, 12, 24, 9, 35, 0),
            recorded_at: utc(2026, 12, 24, 9, 35, 0),
            capabilities: Capabilities::view_only(),
            title: Some("Browser doc".to_owned()),
            app: Some("Edge".to_owned()),
            project: Some("Alpha".to_owned()),
            uri: Some("https://example.test/doc".to_owned()),
            searchable_text: None,
            version: None,
            git: None,
            restore: None,
            payload: json!({}),
        })
        .unwrap();
    store
        .insert_gap(&Gap {
            id: "gap-1".to_owned(),
            device_id: Some("dev-1".to_owned()),
            start: utc(2026, 12, 24, 10, 0, 0),
            end: utc(2026, 12, 24, 10, 15, 0),
            reason: GapReason::Idle,
            detail: Some("RAW_GAP_DETAIL_SECRET".to_owned()),
        })
        .unwrap();
}

#[tokio::test]
async fn activity_summary_enforces_auth_scopes_and_aggregates_accurately() {
    let store = Arc::new(MemoryContextStore::default());
    seed_store(&store);
    let blobs = Arc::new(MemoryBlobStore::default());
    let ocr = Arc::new(OcrService::new(
        store.clone(),
        Arc::new(SyntheticOcrEngine),
        Duration::from_millis(5),
    ));
    let client = reqwest::Client::new();

    // Grant excluding Activity -> 403.
    let mut perms = PermissionSet::new();
    perms.insert(PermissionScope::SearchMetadata);
    let restricted_service = UiService::new(
        store.clone(),
        blobs.clone(),
        ocr.clone(),
        Arc::new(UiLifecycle::new(Arc::new(TrayRuntime::new()))),
    )
    .with_options(UiServerOptions {
        max_limit: 50,
        access: AgentGrant {
            principal_id: "browser-only".to_owned(),
            permissions: perms.clone(),
            source_filter: vec![SourceKind::Browser],
            ..AgentGrant::default()
        },
    });
    let restricted = UiServer::bind(restricted_service, UiServerConfig::default())
        .await
        .unwrap();
    let (r_ep, r_bearer) = launch_parts(&restricted);
    let r_task = tokio::spawn(async move {
        let _ = restricted.run().await;
    });
    let denied = client
        .get(format!("{r_ep}/api/activity/summary"))
        .query(&[("date", "2026-12-24")])
        .header(AUTHORIZATION, format!("Bearer {r_bearer}"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    r_task.abort();

    // Grant restricted to project Alpha.
    let alpha_service = UiService::new(
        store,
        blobs,
        ocr,
        Arc::new(UiLifecycle::new(Arc::new(TrayRuntime::new()))),
    )
    .with_options(UiServerOptions {
        max_limit: 50,
        access: AgentGrant {
            principal_id: "alpha-reader".to_owned(),
            permissions: perms,
            project_filter: vec!["Alpha".to_owned()],
            ..AgentGrant::default()
        },
    });
    let server = UiServer::bind(alpha_service, UiServerConfig::default())
        .await
        .unwrap();
    let (ep, bearer) = launch_parts(&server);
    let task = tokio::spawn(async move {
        let _ = server.run().await;
    });

    // Missing Bearer -> 401.
    let unauth = client
        .get(format!("{ep}/api/activity/summary"))
        .query(&[("date", "2026-12-24")])
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Authorized request sees only Alpha (30m), excludes Beta and Browser obs, hides gap detail.
    let resp = client
        .get(format!("{ep}/api/activity/summary"))
        .query(&[("date", "2026-12-24"), ("timezone_offset_minutes", "0")])
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let text = resp.text().await.unwrap();
    assert!(!text.contains("RAW_GAP_DETAIL_SECRET"));
    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["active_ms"], 30 * 60 * 1000);
    assert_eq!(body["segment_count"], 1);
    assert_eq!(body["total_gap_ms"], 15 * 60 * 1000);
    assert_eq!(body["by_project"].as_array().unwrap().len(), 1);
    assert_eq!(body["by_project"][0]["name"], "Alpha");
    task.abort();
}
