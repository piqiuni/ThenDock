use std::sync::Arc;

use chrono::{TimeZone, Utc};
use reqwest::header::{AUTHORIZATION, ORIGIN};
use reqwest::StatusCode;
use serde_json::json;
use thendock_core::{
    AgentGrant, Capabilities, ContextStore, Observation, PermissionScope, PermissionSet, Principal,
    PrincipalKind, SourceKind, SourceRef,
};
use thendock_mcp::{
    AiProviderCitation, AiProviderError, AiProviderResponse, AiRequest, ApplicationService,
    CloudAiProvider, GrantStore,
};
use thendock_ui::{
    MemoryContextStore, OcrService, SyntheticOcrEngine, TrayRuntime, UiLifecycle, UiServer,
    UiServerConfig, UiService,
};

struct StubProvider;

impl CloudAiProvider for StubProvider {
    fn query(&self, _request: AiRequest) -> Result<AiProviderResponse, AiProviderError> {
        Ok(AiProviderResponse {
            answer: "Found matching synthetic error.".to_owned(),
            citations: vec![
                AiProviderCitation {
                    evidence_id: "obs-ui-ai".to_owned(),
                },
                AiProviderCitation {
                    evidence_id: "obs-bogus".to_owned(),
                },
            ],
        })
    }
}

fn launch_parts(server: &UiServer) -> (String, String, String) {
    let launch = server.session_launch().expect("session launch");
    let endpoint = launch.endpoint().to_owned();
    let mut bytes = Vec::new();
    launch.write_stdin(&mut bytes).expect("serialize session");
    let wire: serde_json::Value = serde_json::from_slice(&bytes).expect("session JSON");
    (
        endpoint,
        wire["bearer_token"].as_str().expect("bearer").to_owned(),
        wire["csrf_token"].as_str().expect("csrf").to_owned(),
    )
}

fn seeded_obs() -> Observation {
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    Observation {
        id: "obs-ui-ai".to_owned(),
        device_id: "dev-synthetic".to_owned(),
        source: SourceRef::new(SourceKind::Editor, "synthetic-editor"),
        object_id: "obj-1".to_owned(),
        observed_at: now,
        recorded_at: now,
        capabilities: Capabilities::view_only(),
        title: Some("UI AI Test".to_owned()),
        app: Some("SyntheticCode".to_owned()),
        project: Some("alpha".to_owned()),
        uri: None,
        searchable_text: Some("UI_ASK_TOKEN_99".to_owned()),
        version: None,
        git: None,
        restore: None,
        payload: json!({}),
    }
}

async fn spawn_server(service: UiService) -> (String, String, String, tokio::task::JoinHandle<()>) {
    let server = UiServer::bind(service, UiServerConfig::default())
        .await
        .expect("bind ui server");
    let (endpoint, bearer, csrf) = launch_parts(&server);
    let task = tokio::spawn(async move {
        let _ = server.run().await;
    });
    (endpoint, bearer, csrf, task)
}

#[tokio::test]
async fn ask_endpoint_enforces_auth_csrf_and_supports_offline_and_answered_modes() {
    let store = Arc::new(MemoryContextStore::default());
    store.insert_observation(&seeded_obs()).expect("insert obs");
    let blobs = Arc::new(thendock_ui::MemoryBlobStore::default());
    let ocr = Arc::new(OcrService::new(
        store.clone(),
        Arc::new(SyntheticOcrEngine),
        std::time::Duration::from_millis(5),
    ));
    let lifecycle = Arc::new(UiLifecycle::new(Arc::new(TrayRuntime::new())));

    // 1. Standalone mode without AI provider returns offline fallback with local results.
    let (endpoint, bearer, csrf, task) = spawn_server(UiService::new(
        store.clone(),
        blobs.clone(),
        ocr.clone(),
        lifecycle.clone(),
    ))
    .await;
    let client = reqwest::Client::new();

    // Missing Bearer rejected.
    let unauth = client
        .post(format!("{endpoint}/api/ask"))
        .header(ORIGIN, &endpoint)
        .header("x-thendock-csrf", &csrf)
        .json(&json!({ "question": "UI_ASK_TOKEN_99" }))
        .send()
        .await
        .expect("unauth request");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Missing CSRF rejected.
    let no_csrf = client
        .post(format!("{endpoint}/api/ask"))
        .header(ORIGIN, &endpoint)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .json(&json!({ "question": "UI_ASK_TOKEN_99" }))
        .send()
        .await
        .expect("no csrf request");
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

    // Authorized offline fallback succeeds.
    let offline: serde_json::Value = client
        .post(format!("{endpoint}/api/ask"))
        .header(ORIGIN, &endpoint)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({ "question": "UI_ASK_TOKEN_99" }))
        .send()
        .await
        .expect("offline ask")
        .error_for_status()
        .expect("offline ask status")
        .json()
        .await
        .expect("offline ask json");
    assert_eq!(offline["status"], "offline");
    assert_eq!(offline["local_results"].as_array().unwrap().len(), 1);
    task.abort();

    // 2. ApplicationService with explicit StubProvider returns verified citation and drops bogus ID.
    let grants = Arc::new(thendock_mcp::GrantRegistry::in_memory());
    let mut permissions = PermissionSet::new();
    permissions.insert(PermissionScope::SearchMetadata);
    permissions.insert(PermissionScope::ReadFileContent);
    grants
        .put(AgentGrant {
            principal_id: "local-user".to_owned(),
            permissions,
            ..AgentGrant::default()
        })
        .expect("grant");
    let app = Arc::new(
        ApplicationService::builder(store.clone())
            .grant_store(grants)
            .ai_provider(Arc::new(StubProvider))
            .build(),
    );
    let service = UiService::new(store, blobs, ocr, lifecycle).with_application(
        app,
        Principal {
            id: "local-user".to_owned(),
            kind: PrincipalKind::User,
            display_name: None,
        },
    );
    let (endpoint2, bearer2, csrf2, task2) = spawn_server(service).await;
    let answered: serde_json::Value = client
        .post(format!("{endpoint2}/api/ask"))
        .header(ORIGIN, &endpoint2)
        .header(AUTHORIZATION, format!("Bearer {bearer2}"))
        .header("x-thendock-csrf", &csrf2)
        .json(&json!({ "question": "UI_ASK_TOKEN_99" }))
        .send()
        .await
        .expect("answered ask")
        .error_for_status()
        .expect("answered ask status")
        .json()
        .await
        .expect("answered ask json");
    assert_eq!(answered["status"], "answered");
    assert_eq!(answered["answer"], "Found matching synthetic error.");
    assert_eq!(answered["citations"].as_array().unwrap().len(), 1);
    assert_eq!(answered["citations"][0]["evidence_id"], "obs-ui-ai");
    assert_eq!(answered["unresolved_citations"], 1);
    task2.abort();
}
