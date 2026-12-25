use std::sync::Arc;

use reqwest::header::{AUTHORIZATION, CACHE_CONTROL, ORIGIN};
use reqwest::StatusCode;
use serde_json::json;
use thendock_core::{
    AgentGrant, AuditEvent, CoreError, CoreResult, DeleteReport, ExclusionRule, PermissionScope,
    PermissionSet, Principal,
};
use thendock_ui::{
    MemoryBlobStore, MemoryContextStore, OcrService, PrivacyRuleMutation, SyntheticOcrEngine,
    TrayRuntime, UiBackupCreateRequest, UiBackupCreateResponse, UiBackupRestoreRequest,
    UiBackupRestoreResponse, UiBackupVerifyRequest, UiBackupVerifyResponse, UiExportRequest,
    UiExportResponse, UiLifecycle, UiManagementProvider, UiServer, UiServerConfig, UiServerOptions,
    UiService, UiSettingsSnapshot, UiStorageUsage, UiUserPreferences,
};

struct StubExportBackupProvider;

impl UiManagementProvider for StubExportBackupProvider {
    fn settings_snapshot(&self) -> CoreResult<UiSettingsSnapshot> {
        Ok(UiSettingsSnapshot {
            preferences: UiUserPreferences::default(),
            privacy_rules: Vec::new(),
            storage: UiStorageUsage {
                used_bytes: 0,
                disk_free_bytes: 1_000_000,
                monthly_budget_bytes: 5_000_000_000,
                disk_reserve_bytes: 100_000,
                monthly_budget_exceeded: false,
                low_disk: false,
            },
            grants: Vec::new(),
            recent_audit: Vec::new(),
            displays: Vec::new(),
            privacy_templates: Vec::new(),
            agent_sources: Vec::new(),
            ai_provider: None,
        })
    }

    fn update_preferences(&self, prefs: UiUserPreferences) -> CoreResult<UiUserPreferences> {
        Ok(prefs)
    }

    fn mutate_privacy_rule(
        &self,
        _mutation: PrivacyRuleMutation,
    ) -> CoreResult<Vec<ExclusionRule>> {
        Ok(Vec::new())
    }

    fn purge_storage(&self) -> CoreResult<(DeleteReport, UiStorageUsage)> {
        Err(CoreError::Unavailable("unused".into()))
    }

    fn revoke_grant(&self, _principal_id: &str) -> CoreResult<Vec<AgentGrant>> {
        Ok(Vec::new())
    }

    fn recent_audit(&self, _limit: usize) -> CoreResult<Vec<AuditEvent>> {
        Ok(Vec::new())
    }

    fn export_history(
        &self,
        _principal: &Principal,
        request: UiExportRequest,
    ) -> CoreResult<UiExportResponse> {
        Ok(UiExportResponse {
            format: request.format.clone(),
            filename: "synthetic.md".into(),
            mime_type: "text/markdown; charset=utf-8".into(),
            content: "# Redacted".into(),
            observation_count: 1,
            visual_evidence_count: 0,
            gap_count: 0,
            excluded_filtered: 0,
            redacted: true,
        })
    }

    fn create_backup(&self, _request: UiBackupCreateRequest) -> CoreResult<UiBackupCreateResponse> {
        Ok(UiBackupCreateResponse {
            schema_version: 1,
            entry_count: 2,
            archive_bytes: 64,
            archive_sha256: "abc".into(),
            archive_base64: "VERCMQ==".into(),
            filename: "thendock-backup.tdb".into(),
        })
    }

    fn verify_backup(&self, request: UiBackupVerifyRequest) -> CoreResult<UiBackupVerifyResponse> {
        if request.passphrase != "correct-pass" {
            return Err(CoreError::PermissionDenied("wrong passphrase".into()));
        }
        Ok(UiBackupVerifyResponse {
            valid: true,
            schema_version: 1,
            source_key_kind: "passphrase-argon2id".into(),
            entry_count: 2,
            total_entry_bytes: 128,
            archive_sha256: "abc".into(),
        })
    }

    fn restore_backup(
        &self,
        request: UiBackupRestoreRequest,
    ) -> CoreResult<UiBackupRestoreResponse> {
        if request.target_dir == "C:/synthetic/active-data" {
            return Err(CoreError::InvalidInput(
                "cannot restore backup directly over the active data directory".into(),
            ));
        }
        Ok(UiBackupRestoreResponse {
            target_dir: request.target_dir,
            key_provider: "passphrase-argon2id".into(),
            entry_count: 2,
            observations: 1,
            snapshots: 0,
            visual_evidence: 0,
            gaps: 0,
            archive_sha256: "abc".into(),
        })
    }
}

async fn spawn_test_server(
    perms: &[PermissionScope],
) -> (String, String, String, tokio::task::JoinHandle<()>) {
    let store = Arc::new(MemoryContextStore::default());
    let blobs = Arc::new(MemoryBlobStore::default());
    let ocr = Arc::new(OcrService::new(
        store.clone(),
        Arc::new(SyntheticOcrEngine),
        std::time::Duration::from_millis(20),
    ));
    let mut set = PermissionSet::new();
    for p in perms {
        set.insert(*p);
    }
    let service = UiService::new(
        store,
        blobs,
        ocr,
        Arc::new(UiLifecycle::new(Arc::new(TrayRuntime::new()))),
    )
    .with_options(UiServerOptions {
        max_limit: 50,
        access: AgentGrant {
            principal_id: "ui-tester".into(),
            permissions: set,
            ..AgentGrant::default()
        },
    })
    .with_management_provider(Arc::new(StubExportBackupProvider));

    let server = UiServer::bind(service, UiServerConfig::default())
        .await
        .unwrap();
    let launch = server.session_launch().unwrap();
    let endpoint = launch.endpoint().to_owned();
    let mut bytes = Vec::new();
    launch.write_stdin(&mut bytes).unwrap();
    let wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let bearer = wire["bearer_token"].as_str().unwrap().to_owned();
    let csrf = wire["csrf_token"].as_str().unwrap().to_owned();
    let handle = tokio::spawn(async move {
        let _ = server.run().await;
    });
    (endpoint, bearer, csrf, handle)
}

#[tokio::test]
async fn export_and_backup_endpoints_enforce_auth_scopes_no_store_and_validation() {
    let client = reqwest::Client::new();
    let (endpoint, bearer, csrf, handle) =
        spawn_test_server(&[PermissionScope::Manage, PermissionScope::SearchMetadata]).await;

    // Missing Bearer rejected with 401.
    let unauth = client
        .post(format!("{endpoint}/api/settings/export"))
        .json(&json!({"format": "markdown"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Valid export returns redacted=true and Cache-Control: no-store.
    let ok_export = client
        .post(format!("{endpoint}/api/settings/export"))
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header(ORIGIN, &endpoint)
        .header("x-thendock-csrf", &csrf)
        .json(&json!({"format": "markdown", "include_content": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_export.status(), StatusCode::OK);
    assert_eq!(
        ok_export
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let export_body: serde_json::Value = ok_export.json().await.unwrap();
    assert_eq!(export_body["redacted"], true);

    // Backup create/verify/wrong-pass/restore-live-dir-rejected.
    let created = client
        .post(format!("{endpoint}/api/settings/backup/create"))
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header(ORIGIN, &endpoint)
        .header("x-thendock-csrf", &csrf)
        .json(&json!({"passphrase": "correct-pass"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::OK);
    assert_eq!(
        created
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    let wrong = client
        .post(format!("{endpoint}/api/settings/backup/verify"))
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header(ORIGIN, &endpoint)
        .header("x-thendock-csrf", &csrf)
        .json(&json!({"passphrase": "wrong-pass", "archive_base64": "VERCMQ=="}))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);

    let live_overwrite = client
        .post(format!("{endpoint}/api/settings/backup/restore"))
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header(ORIGIN, &endpoint)
        .header("x-thendock-csrf", &csrf)
        .json(&json!({
            "passphrase": "correct-pass",
            "archive_base64": "VERCMQ==",
            "target_dir": "C:/synthetic/active-data"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(live_overwrite.status(), StatusCode::BAD_REQUEST);

    let relative_target = client
        .post(format!("{endpoint}/api/settings/backup/restore"))
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header(ORIGIN, &endpoint)
        .header("x-thendock-csrf", &csrf)
        .json(&json!({
            "passphrase": "correct-pass",
            "archive_base64": "VERCMQ==",
            "target_dir": "relative/dir"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(relative_target.status(), StatusCode::BAD_REQUEST);

    handle.abort();

    // Manage without SearchMetadata must deny export.
    let (ep2, b2, c2, h2) = spawn_test_server(&[PermissionScope::Manage]).await;
    let denied = client
        .post(format!("{ep2}/api/settings/export"))
        .header(AUTHORIZATION, format!("Bearer {b2}"))
        .header(ORIGIN, &ep2)
        .header("x-thendock-csrf", &c2)
        .json(&json!({"format": "json"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    h2.abort();
}
