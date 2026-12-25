use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};

use chrono::{TimeZone, Utc};
use thendock_core::{
    AgentGrant, Capabilities, ContextStore, Observation, PermissionScope, PermissionSet, Principal,
    PrincipalKind, RestoreConfirmation, RestoreDisposition, RestoreItemResult, RestorePlan,
    RestorePlanItem, RestoreStatus, RestoreTarget, SourceKind, SourceRef, SyntheticScene,
    VersionDiff,
};
use thendock_mcp::{
    ApplicationService, FixedClock, GrantRegistry, GrantStore, InMemoryAuditLog, MemoryBlobStore,
    MemoryContextStore, PreviewRestoreRequest, RestoreBackend,
};
use thendock_ui::{DisabledOcr, TrayRuntime, UiLifecycle, UiServer, UiServerConfig, UiService};

const PRINCIPAL_ID: &str = "local-user";

fn authenticated_client(server: &UiServer) -> reqwest::Client {
    let launch = server.session_launch().expect("session launch");
    let mut bytes = Vec::new();
    launch.write_stdin(&mut bytes).expect("serialize session");
    let wire: serde_json::Value = serde_json::from_slice(&bytes).expect("session JSON");
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        format!("Bearer {}", wire["bearer_token"].as_str().expect("bearer"))
            .parse()
            .expect("authorization header"),
    );
    headers.insert(
        "x-thendock-csrf",
        wire["csrf_token"]
            .as_str()
            .expect("csrf")
            .parse()
            .expect("csrf header"),
    );
    headers.insert(
        reqwest::header::ORIGIN,
        launch.endpoint().parse().expect("origin header"),
    );
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .default_headers(headers)
        .build()
        .expect("authenticated HTTP client")
}

struct FakeRestoreBackend {
    preview_calls: AtomicUsize,
    execute_calls: AtomicUsize,
    execute_available: AtomicBool,
    approved_batches: Mutex<Vec<Vec<String>>>,
}

impl Default for FakeRestoreBackend {
    fn default() -> Self {
        Self {
            preview_calls: AtomicUsize::new(0),
            execute_calls: AtomicUsize::new(0),
            execute_available: AtomicBool::new(true),
            approved_batches: Mutex::new(Vec::new()),
        }
    }
}

impl RestoreBackend for FakeRestoreBackend {
    fn preview(
        &self,
        _store: &dyn ContextStore,
        _grant: &AgentGrant,
        observations: &[thendock_core::Observation],
        _overwrite: bool,
    ) -> thendock_mcp::ServiceResult<RestorePlan> {
        let call = self.preview_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let items = observations
            .iter()
            .map(|observation| RestorePlanItem {
                id: format!("item-{}", observation.id),
                observation_id: observation.id.clone(),
                adapter_id: "synthetic-restore".to_owned(),
                title: observation
                    .title
                    .clone()
                    .unwrap_or_else(|| observation.id.clone()),
                source_kind: observation.source.kind,
                disposition: RestoreDisposition::NeedsConfirmation,
                reason: None,
                proposed_action: "open the current version only".to_owned(),
                current_state: None,
                version_diff: (observation.id == "obs-browser-review").then(|| VersionDiff {
                    changed: true,
                    previous: None,
                    current: None,
                    summary: "synthetic version changed after capture".to_owned(),
                }),
            })
            .collect();
        Ok(RestorePlan {
            id: format!("restore-plan-{call}"),
            created_at: Utc
                .with_ymd_and_hms(2026, 12, 18, 15, 40, 0)
                .single()
                .expect("valid synthetic timestamp"),
            items,
            warnings: vec!["current files will be opened without rollback".to_owned()],
        })
    }

    fn execute(
        &self,
        _store: &dyn ContextStore,
        plan: &RestorePlan,
        confirmation: &RestoreConfirmation,
        _overwrite: bool,
    ) -> thendock_mcp::ServiceResult<Vec<RestoreItemResult>> {
        self.execute_calls.fetch_add(1, Ordering::SeqCst);
        self.approved_batches
            .lock()
            .expect("approved batch lock")
            .push(confirmation.approved_item_ids.clone());
        if !self.execute_available.load(Ordering::SeqCst) {
            return Err(thendock_mcp::ServiceError::Unavailable(
                "restore target was disabled after preview".to_owned(),
            ));
        }
        Ok(plan
            .items
            .iter()
            .filter(|item| confirmation.approved_item_ids.contains(&item.id))
            .map(|item| {
                let failed = item.observation_id == "obs-editor-error";
                RestoreItemResult {
                    item_id: item.id.clone(),
                    status: if failed {
                        RestoreStatus::Failed
                    } else {
                        RestoreStatus::Succeeded
                    },
                    message: if failed {
                        "synthetic missing target".to_owned()
                    } else {
                        "synthetic target restored".to_owned()
                    },
                    verified: !failed,
                }
            })
            .collect())
    }
}

struct Fixture {
    grants: Arc<GrantRegistry>,
    backend: Arc<FakeRestoreBackend>,
    service: UiService,
    lifecycle: Arc<UiLifecycle>,
}

impl Fixture {
    fn new() -> Self {
        let store = Arc::new(MemoryContextStore::from_scene(synthetic_scene()));
        let blobs = Arc::new(MemoryBlobStore::new());
        let grants = Arc::new(GrantRegistry::in_memory());
        let backend = Arc::new(FakeRestoreBackend::default());
        let clock = Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 12, 18, 15, 40, 0)
                .single()
                .expect("valid synthetic timestamp"),
        ));
        Self::put_grant(
            &grants,
            &[PermissionScope::SearchMetadata, PermissionScope::Restore],
        );
        let application = ApplicationService::builder(store.clone())
            .catalog(store.clone())
            .blob_store(blobs.clone())
            .grant_store(grants.clone())
            .audit_log(Arc::new(InMemoryAuditLog::new()))
            .clock(clock.clone())
            .restore_backend(backend.clone())
            .build();
        let lifecycle = Arc::new(UiLifecycle::new(Arc::new(TrayRuntime::new())));
        let service = UiService::new(
            store.clone(),
            blobs.clone(),
            Arc::new(DisabledOcr),
            lifecycle.clone(),
        )
        .with_application(
            Arc::new(application),
            Principal {
                id: PRINCIPAL_ID.to_owned(),
                kind: PrincipalKind::User,
                display_name: None,
            },
        );
        Self {
            grants,
            backend,
            service,
            lifecycle,
        }
    }

    fn put_grant(grants: &GrantRegistry, scopes: &[PermissionScope]) {
        let mut permissions = PermissionSet::new();
        permissions.extend(scopes.iter().copied());
        grants
            .put(AgentGrant {
                principal_id: PRINCIPAL_ID.to_owned(),
                permissions,
                ..AgentGrant::default()
            })
            .expect("put synthetic grant");
    }
}

fn synthetic_scene() -> SyntheticScene {
    let at = Utc
        .with_ymd_and_hms(2026, 12, 18, 15, 30, 0)
        .single()
        .expect("valid synthetic timestamp");
    let observation = |id: &str, kind: SourceKind, adapter: &str, title: &str| Observation {
        id: id.to_owned(),
        device_id: "synthetic-device".to_owned(),
        source: SourceRef::new(kind, adapter),
        object_id: format!("synthetic://{id}"),
        observed_at: at,
        recorded_at: at,
        capabilities: Capabilities::all_supported(),
        title: Some(title.to_owned()),
        app: Some("SyntheticApp".to_owned()),
        project: Some("synthetic-project".to_owned()),
        uri: Some(format!("synthetic://{id}")),
        searchable_text: Some(format!("synthetic searchable record {id}")),
        version: None,
        git: None,
        restore: Some(RestoreTarget {
            kind: "synthetic".to_owned(),
            value: format!("synthetic://{id}"),
            app: Some("SyntheticApp".to_owned()),
            ..RestoreTarget::default()
        }),
        payload: serde_json::json!({"synthetic": true}),
    };
    SyntheticScene {
        schema_version: 1,
        observations: vec![
            observation(
                "obs-browser-review",
                SourceKind::Browser,
                "synthetic-browser",
                "Synthetic browser review",
            ),
            observation(
                "obs-editor-error",
                SourceKind::Editor,
                "synthetic-editor",
                "Synthetic editor record",
            ),
        ],
        snapshots: Vec::new(),
        visual_evidence: Vec::new(),
        gaps: Vec::new(),
    }
}

#[test]
fn restore_api_fails_closed_without_the_shared_application_service() {
    let error = UiService::demo()
        .preview_restore_for_current(PreviewRestoreRequest {
            observation_ids: vec!["obs-browser-review".to_owned()],
            overwrite: false,
        })
        .expect_err("demo service has no production application boundary");
    assert!(matches!(
        error,
        thendock_core::CoreError::Unavailable(message)
            if message.contains("application service")
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restore_http_flow_is_preview_first_selective_revocable_and_non_replayable() {
    let fixture = Fixture::new();
    let server = UiServer::bind(fixture.service.clone(), UiServerConfig::default())
        .await
        .expect("bind restore UI server");
    let client = authenticated_client(&server);
    let base = format!("http://{}", server.local_addr().expect("local address"));
    let join = tokio::spawn(server.run());
    let unauthenticated = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("unauthenticated HTTP client");
    let denied = unauthenticated
        .post(format!("{base}/api/restore/preview"))
        .json(&serde_json::json!({
            "observation_ids": ["obs-browser-review"],
            "overwrite": false
        }))
        .send()
        .await
        .expect("unauthenticated restore response");
    assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(fixture.backend.preview_calls.load(Ordering::SeqCst), 0);

    let preview: serde_json::Value = client
        .post(format!("{base}/api/restore/preview"))
        .json(&serde_json::json!({
            "observation_ids": ["obs-browser-review", "obs-editor-error"],
            "overwrite": false
        }))
        .send()
        .await
        .expect("preview response")
        .error_for_status()
        .expect("preview status")
        .json()
        .await
        .expect("preview JSON");
    assert_eq!(fixture.backend.preview_calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.execute_calls.load(Ordering::SeqCst), 0);
    assert_eq!(preview["plan"]["items"].as_array().map(Vec::len), Some(2));
    assert_eq!(preview["plan"]["items"][0]["version_diff"]["changed"], true);
    assert!(preview["plan"]["warnings"]
        .as_array()
        .is_some_and(|warnings| warnings.len() == 1));

    let plan_id = preview["plan"]["id"].as_str().expect("plan id");
    let browser_item = preview["plan"]["items"][0]["id"]
        .as_str()
        .expect("browser item id")
        .to_owned();
    let editor_item = preview["plan"]["items"][1]["id"]
        .as_str()
        .expect("editor item id")
        .to_owned();
    let partial: serde_json::Value = client
        .post(format!("{base}/api/restore/confirm"))
        .json(&serde_json::json!({
            "plan_id": plan_id,
            "approved_item_ids": [browser_item],
            "second_confirmation": false
        }))
        .send()
        .await
        .expect("partial confirmation response")
        .error_for_status()
        .expect("partial confirmation status")
        .json()
        .await
        .expect("partial confirmation JSON");
    assert_eq!(partial["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(partial["items"][0]["status"], "succeeded");
    assert_eq!(
        fixture
            .backend
            .approved_batches
            .lock()
            .expect("approved batches")
            .as_slice(),
        [vec![browser_item.clone()]]
    );

    let replay = client
        .post(format!("{base}/api/restore/confirm"))
        .json(&serde_json::json!({
            "plan_id": plan_id,
            "approved_item_ids": [browser_item],
            "second_confirmation": false
        }))
        .send()
        .await
        .expect("replay response");
    assert_eq!(replay.status(), reqwest::StatusCode::NOT_FOUND);

    let cancelled_preview: serde_json::Value = client
        .post(format!("{base}/api/restore/preview"))
        .json(&serde_json::json!({
            "observation_ids": ["obs-browser-review"],
            "overwrite": false
        }))
        .send()
        .await
        .expect("second preview response")
        .error_for_status()
        .expect("second preview status")
        .json()
        .await
        .expect("second preview JSON");
    let cancelled_plan = cancelled_preview["plan"]["id"]
        .as_str()
        .expect("cancelled plan id");
    let cancellation: serde_json::Value = client
        .post(format!("{base}/api/restore/cancel"))
        .json(&serde_json::json!({"plan_id": cancelled_plan}))
        .send()
        .await
        .expect("cancel response")
        .error_for_status()
        .expect("cancel status")
        .json()
        .await
        .expect("cancel JSON");
    assert_eq!(cancellation["cancelled"], true);
    let cancelled_replay = client
        .post(format!("{base}/api/restore/confirm"))
        .json(&serde_json::json!({
            "plan_id": cancelled_plan,
            "approved_item_ids": ["item-obs-browser-review"],
            "second_confirmation": false
        }))
        .send()
        .await
        .expect("cancelled replay response");
    assert_eq!(cancelled_replay.status(), reqwest::StatusCode::NOT_FOUND);

    let revoked_preview: serde_json::Value = client
        .post(format!("{base}/api/restore/preview"))
        .json(&serde_json::json!({
            "observation_ids": ["obs-browser-review"],
            "overwrite": false
        }))
        .send()
        .await
        .expect("revoked preview response")
        .error_for_status()
        .expect("revoked preview status")
        .json()
        .await
        .expect("revoked preview JSON");
    let revoked_plan = revoked_preview["plan"]["id"]
        .as_str()
        .expect("revoked plan id");
    fixture
        .grants
        .revoke(PRINCIPAL_ID)
        .expect("revoke synthetic grant");
    let revoked_confirm = client
        .post(format!("{base}/api/restore/confirm"))
        .json(&serde_json::json!({
            "plan_id": revoked_plan,
            "approved_item_ids": ["item-obs-browser-review"],
            "second_confirmation": false
        }))
        .send()
        .await
        .expect("revoked confirm response");
    assert_eq!(
        revoked_confirm.status(),
        reqwest::StatusCode::SERVICE_UNAVAILABLE
    );
    let revoked_body: serde_json::Value = revoked_confirm.json().await.expect("revoked error JSON");
    assert_eq!(revoked_body["error"]["code"], "unavailable");

    Fixture::put_grant(&fixture.grants, &[PermissionScope::SearchMetadata]);
    let permission_preview: serde_json::Value = client
        .post(format!("{base}/api/restore/preview"))
        .json(&serde_json::json!({
            "observation_ids": ["obs-browser-review"],
            "overwrite": false
        }))
        .send()
        .await
        .expect("permission preview response")
        .error_for_status()
        .expect("permission preview status")
        .json()
        .await
        .expect("permission preview JSON");
    let permission_plan = permission_preview["plan"]["id"]
        .as_str()
        .expect("permission plan id");
    let denied_confirm = client
        .post(format!("{base}/api/restore/confirm"))
        .json(&serde_json::json!({
            "plan_id": permission_plan,
            "approved_item_ids": ["item-obs-browser-review"],
            "second_confirmation": false
        }))
        .send()
        .await
        .expect("denied confirm response");
    assert_eq!(denied_confirm.status(), reqwest::StatusCode::FORBIDDEN);
    let cancel_denied_plan = client
        .post(format!("{base}/api/restore/cancel"))
        .json(&serde_json::json!({"plan_id": permission_plan}))
        .send()
        .await
        .expect("cancel without restore scope response");
    assert_eq!(cancel_denied_plan.status(), reqwest::StatusCode::OK);
    assert_eq!(fixture.backend.execute_calls.load(Ordering::SeqCst), 1);

    Fixture::put_grant(
        &fixture.grants,
        &[PermissionScope::SearchMetadata, PermissionScope::Restore],
    );
    let mixed_preview: serde_json::Value = client
        .post(format!("{base}/api/restore/preview"))
        .json(&serde_json::json!({
            "observation_ids": ["obs-browser-review", "obs-editor-error"],
            "overwrite": false
        }))
        .send()
        .await
        .expect("mixed preview response")
        .error_for_status()
        .expect("mixed preview status")
        .json()
        .await
        .expect("mixed preview JSON");
    let mixed_plan = mixed_preview["plan"]["id"].as_str().expect("mixed plan id");
    let mixed: serde_json::Value = client
        .post(format!("{base}/api/restore/confirm"))
        .json(&serde_json::json!({
            "plan_id": mixed_plan,
            "approved_item_ids": [browser_item, editor_item],
            "second_confirmation": false
        }))
        .send()
        .await
        .expect("mixed confirmation response")
        .error_for_status()
        .expect("mixed confirmation status")
        .json()
        .await
        .expect("mixed confirmation JSON");
    let statuses: Vec<&str> = mixed["items"]
        .as_array()
        .expect("mixed result items")
        .iter()
        .map(|item| item["status"].as_str().expect("restore status"))
        .collect();
    assert_eq!(statuses, ["succeeded", "failed"]);
    assert_eq!(fixture.backend.execute_calls.load(Ordering::SeqCst), 2);

    let disabled_preview: serde_json::Value = client
        .post(format!("{base}/api/restore/preview"))
        .json(&serde_json::json!({
            "observation_ids": ["obs-browser-review"],
            "overwrite": false
        }))
        .send()
        .await
        .expect("disabled target preview response")
        .error_for_status()
        .expect("disabled target preview status")
        .json()
        .await
        .expect("disabled target preview JSON");
    let disabled_plan = disabled_preview["plan"]["id"]
        .as_str()
        .expect("disabled plan id");
    fixture
        .backend
        .execute_available
        .store(false, Ordering::SeqCst);
    let disabled_confirm = client
        .post(format!("{base}/api/restore/confirm"))
        .json(&serde_json::json!({
            "plan_id": disabled_plan,
            "approved_item_ids": ["item-obs-browser-review"],
            "second_confirmation": false
        }))
        .send()
        .await
        .expect("disabled confirm response");
    assert_eq!(
        disabled_confirm.status(),
        reqwest::StatusCode::SERVICE_UNAVAILABLE
    );
    let disabled_replay = client
        .post(format!("{base}/api/restore/confirm"))
        .json(&serde_json::json!({
            "plan_id": disabled_plan,
            "approved_item_ids": ["item-obs-browser-review"],
            "second_confirmation": false
        }))
        .send()
        .await
        .expect("disabled replay response");
    assert_eq!(disabled_replay.status(), reqwest::StatusCode::NOT_FOUND);
    assert_eq!(fixture.backend.execute_calls.load(Ordering::SeqCst), 3);

    fixture.lifecycle.request_close();
    tokio::time::timeout(std::time::Duration::from_secs(4), join)
        .await
        .expect("restore UI server should exit")
        .expect("restore UI server task")
        .expect("restore UI server result");

    drop(client);
    drop(fixture.service);
    drop(fixture.lifecycle);
    drop(fixture.backend);
    drop(fixture.grants);
}
