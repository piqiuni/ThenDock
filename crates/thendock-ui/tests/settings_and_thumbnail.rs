use std::sync::{Arc, Mutex};

use chrono::{TimeZone, Utc};
use reqwest::header::{AUTHORIZATION, ORIGIN};
use reqwest::StatusCode;
use serde_json::json;
use thendock_core::{
    AgentGrant, AuditEvent, BlobStore, ContextStore, CoreResult, DeleteReport, ExclusionKind,
    ExclusionRule, PermissionScope, PermissionSet, Principal, PrincipalKind, VisualEvidence,
};
use thendock_mcp::{ApplicationService, GrantStore};
use thendock_ui::{
    MemoryBlobStore, MemoryContextStore, OcrService, PrivacyRuleMutation, SyntheticOcrEngine,
    TrayRuntime, UiAgentSourceSetting, UiAgentSourceUpdate, UiAiProviderSetting,
    UiAiProviderUpdate, UiDisplayCaptureSetting, UiDisplayPolicyUpdate, UiLifecycle,
    UiManagementProvider, UiPrivacyTemplate, UiServer, UiServerConfig, UiServerOptions, UiService,
    UiSettingsSnapshot, UiStorageUsage, UiUserPreferences,
};

struct MemoryManagement {
    prefs: Mutex<UiUserPreferences>,
    rules: Mutex<Vec<ExclusionRule>>,
    grants: Mutex<Vec<AgentGrant>>,
    displays: Mutex<Vec<UiDisplayCaptureSetting>>,
}

impl Default for MemoryManagement {
    fn default() -> Self {
        Self {
            prefs: Mutex::new(UiUserPreferences::default()),
            rules: Mutex::new(Vec::new()),
            grants: Mutex::new(vec![AgentGrant {
                principal_id: "agent-temp".to_owned(),
                permissions: PermissionSet::new(),
                ..AgentGrant::default()
            }]),
            displays: Mutex::new(Vec::new()),
        }
    }
}

impl MemoryManagement {
    fn usage(&self) -> UiStorageUsage {
        let mb = self.prefs.lock().unwrap().monthly_storage_budget_mb;
        UiStorageUsage {
            used_bytes: 1024,
            disk_free_bytes: 50_000_000_000,
            monthly_budget_bytes: mb * 1_000_000,
            disk_reserve_bytes: 2_000_000_000,
            monthly_budget_exceeded: false,
            low_disk: false,
        }
    }
}

impl UiManagementProvider for MemoryManagement {
    fn settings_snapshot(&self) -> CoreResult<UiSettingsSnapshot> {
        Ok(UiSettingsSnapshot {
            preferences: self.prefs.lock().unwrap().clone(),
            privacy_rules: self.rules.lock().unwrap().clone(),
            storage: self.usage(),
            grants: self.grants.lock().unwrap().clone(),
            recent_audit: Vec::new(),
            displays: self.displays.lock().unwrap().clone(),
            privacy_templates: vec![UiPrivacyTemplate {
                id: "personal_im".to_owned(),
                name: "IM".to_owned(),
                description: "IM".to_owned(),
                rule_count: 1,
            }],
            agent_sources: Vec::new(),
            ai_provider: Some(UiAiProviderSetting {
                enabled: false,
                source: "none".to_owned(),
                managed_by_env: false,
                program_name: None,
                arg_count: 0,
            }),
        })
    }

    fn update_preferences(&self, prefs: UiUserPreferences) -> CoreResult<UiUserPreferences> {
        *self.prefs.lock().unwrap() = prefs.clone();
        Ok(prefs)
    }

    fn mutate_privacy_rule(&self, mutation: PrivacyRuleMutation) -> CoreResult<Vec<ExclusionRule>> {
        let mut rules = self.rules.lock().unwrap();
        match mutation {
            PrivacyRuleMutation::Add { rule } => rules.push(rule),
            PrivacyRuleMutation::Update { rule } => {
                if let Some(slot) = rules.iter_mut().find(|r| r.id == rule.id) {
                    *slot = rule;
                }
            }
            PrivacyRuleMutation::Toggle { id, enabled } => {
                if let Some(slot) = rules.iter_mut().find(|r| r.id == id) {
                    slot.enabled = enabled;
                }
            }
            PrivacyRuleMutation::Remove { id } => rules.retain(|r| r.id != id),
            PrivacyRuleMutation::ResetDefaults => rules.clear(),
            PrivacyRuleMutation::ApplyTemplate { template_id } => {
                if template_id == "personal_im" {
                    rules.push(ExclusionRule::new(
                        "tpl-im-wechat",
                        ExclusionKind::Process,
                        "*wechat*",
                        false,
                    ));
                }
            }
        }
        Ok(rules.clone())
    }

    fn purge_storage(&self) -> CoreResult<(DeleteReport, UiStorageUsage)> {
        Ok((DeleteReport::default(), self.usage()))
    }

    fn revoke_grant(&self, principal_id: &str) -> CoreResult<Vec<AgentGrant>> {
        let mut grants = self.grants.lock().unwrap();
        if let Some(grant) = grants.iter_mut().find(|g| g.principal_id == principal_id) {
            grant.revoked = true;
        }
        Ok(grants.clone())
    }

    fn recent_audit(&self, _limit: usize) -> CoreResult<Vec<AuditEvent>> {
        Ok(Vec::new())
    }

    fn update_display_policy(
        &self,
        update: UiDisplayPolicyUpdate,
    ) -> CoreResult<Vec<UiDisplayCaptureSetting>> {
        let mut displays = self.displays.lock().unwrap();
        let entry = UiDisplayCaptureSetting {
            display_id: update.display_id.clone(),
            primary: false,
            width: None,
            height: None,
            scale_factor_pct: None,
            enabled: update.enabled,
            cadence: update.cadence,
            interval_secs: update.interval_secs,
        };
        if let Some(slot) = displays
            .iter_mut()
            .find(|d| d.display_id == update.display_id)
        {
            *slot = entry;
        } else {
            displays.push(entry);
        }
        Ok(displays.clone())
    }

    fn update_agent_source(
        &self,
        update: UiAgentSourceUpdate,
    ) -> CoreResult<Vec<UiAgentSourceSetting>> {
        Ok(vec![UiAgentSourceSetting {
            source: update.source,
            enabled: update.enabled,
            configured: update.enabled && update.path.is_some(),
            managed_by_env: false,
            path_name: update.path.map(|_| "sessions".to_owned()),
        }])
    }

    fn update_ai_provider(&self, update: UiAiProviderUpdate) -> CoreResult<UiAiProviderSetting> {
        Ok(UiAiProviderSetting {
            enabled: update.enabled,
            source: if update.enabled {
                "settings".to_owned()
            } else {
                "none".to_owned()
            },
            managed_by_env: false,
            program_name: update.enabled.then(|| "synthetic-ai.exe".to_owned()),
            arg_count: update.args.len(),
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

#[tokio::test]
async fn thumbnail_endpoint_prefers_thumb_falls_back_and_enforces_scope_and_time() {
    let store = Arc::new(thendock_mcp::MemoryContextStore::default());
    let ocr_store = Arc::new(MemoryContextStore::default());
    let blobs = Arc::new(MemoryBlobStore::default());
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();

    blobs.put("blob-with-thumb", b"FULL_IMAGE_1").unwrap();
    blobs.put("blob-with-thumb-thumb", b"THUMB_1").unwrap();
    blobs.put("blob-no-thumb", b"FULL_ONLY_2").unwrap();
    blobs.put("blob-orphan-thumb", b"ORPHAN_THUMB_3").unwrap();

    for (id, blob_id) in [
        ("ev-1", "blob-with-thumb"),
        ("ev-2", "blob-no-thumb"),
        ("ev-3", "blob-orphan"),
    ] {
        store
            .insert_visual_evidence(&VisualEvidence {
                id: id.to_owned(),
                device_id: "dev".to_owned(),
                display_id: format!("d-{id}"),
                captured_at: now,
                recorded_at: now,
                blob_id: blob_id.to_owned(),
                content_hash: format!("hash-{id}"),
                width: 640,
                height: 360,
                mime_type: "image/jpeg".to_owned(),
                duplicate_of: None,
                ocr_text: None,
                related_observation_ids: Vec::new(),
            })
            .unwrap();
    }

    let grants = Arc::new(thendock_mcp::GrantRegistry::in_memory());
    let mut perms = PermissionSet::new();
    perms.extend([
        PermissionScope::SearchMetadata,
        PermissionScope::ReadScreenshot,
    ]);
    grants
        .put(AgentGrant {
            principal_id: "ui-reader".to_owned(),
            permissions: perms,
            ..AgentGrant::default()
        })
        .unwrap();
    let app = Arc::new(
        ApplicationService::builder(store.clone())
            .catalog(store.clone())
            .blob_store(blobs.clone())
            .grant_store(grants)
            .build(),
    );
    let ocr = Arc::new(OcrService::new(
        ocr_store,
        Arc::new(SyntheticOcrEngine),
        std::time::Duration::from_millis(5),
    ));
    let service = UiService::new(
        store,
        blobs,
        ocr,
        Arc::new(UiLifecycle::new(Arc::new(TrayRuntime::new()))),
    )
    .with_application(
        app,
        Principal {
            id: "ui-reader".to_owned(),
            kind: PrincipalKind::User,
            display_name: None,
        },
    );
    let server = UiServer::bind(service, UiServerConfig::default())
        .await
        .expect("bind");
    let (endpoint, bearer, _csrf) = launch_parts(&server);
    let task = tokio::spawn(async move {
        let _ = server.run().await;
    });
    let client = reqwest::Client::new();

    // Missing Bearer rejected.
    let unauth = client
        .get(format!("{endpoint}/api/evidence/ev-1/thumbnail"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Future evidence rejected.
    let future = client
        .get(format!("{endpoint}/api/evidence/ev-1/thumbnail"))
        .query(&[("at", "2026-12-24T11:59:59Z")])
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .send()
        .await
        .unwrap();
    assert_eq!(future.status(), StatusCode::NOT_FOUND);

    // Prefers -thumb blob when present.
    let thumb = client
        .get(format!("{endpoint}/api/evidence/ev-1/thumbnail"))
        .query(&[("at", "2026-12-24T12:00:05Z")])
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(thumb.bytes().await.unwrap().as_ref(), b"THUMB_1");

    // Falls back to original blob when -thumb is absent.
    let fallback = client
        .get(format!("{endpoint}/api/evidence/ev-2/thumbnail"))
        .query(&[("at", "2026-12-24T12:00:05Z")])
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(fallback.bytes().await.unwrap().as_ref(), b"FULL_ONLY_2");

    // EvidenceDetail includes thumbnail_path only when -thumb exists and main blob exists.
    let detail: serde_json::Value = client
        .get(format!("{endpoint}/api/evidence/ev-1"))
        .query(&[("at", "2026-12-24T12:00:05Z")])
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["thumbnail_path"], "/api/evidence/ev-1/thumbnail");

    let no_thumb_detail: serde_json::Value = client
        .get(format!("{endpoint}/api/evidence/ev-2"))
        .query(&[("at", "2026-12-24T12:00:05Z")])
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(no_thumb_detail["thumbnail_path"].is_null());

    // Orphaned -thumb without main blob fails closed (503) and omits thumbnail_path.
    let orphan_resp = client
        .get(format!("{endpoint}/api/evidence/ev-3/thumbnail"))
        .query(&[("at", "2026-12-24T12:00:05Z")])
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .send()
        .await
        .unwrap();
    assert_eq!(orphan_resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    let orphan_detail: serde_json::Value = client
        .get(format!("{endpoint}/api/evidence/ev-3"))
        .query(&[("at", "2026-12-24T12:00:05Z")])
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(orphan_detail["thumbnail_path"].is_null());

    // Timeline advertises thumbnail_path only for valid items with an existing -thumb blob.
    let timeline: serde_json::Value = client
        .get(format!("{endpoint}/api/timeline"))
        .query(&[
            ("date", "2026-12-24"),
            ("granularity", "hour"),
            ("timezone_offset_minutes", "0"),
        ])
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let items: Vec<&serde_json::Value> = timeline["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|lane| lane["items"].as_array().unwrap().iter())
        .collect();
    let find_item = |id: &str| items.iter().copied().find(|item| item["id"] == id).unwrap();
    assert_eq!(
        find_item("ev-1")["thumbnail_path"],
        "/api/evidence/ev-1/thumbnail"
    );
    assert!(find_item("ev-2")["thumbnail_path"].is_null());
    assert!(find_item("ev-3")["thumbnail_path"].is_null());
    task.abort();
}

#[tokio::test]
async fn settings_endpoints_enforce_auth_csrf_manage_and_crud() {
    let store = Arc::new(MemoryContextStore::default());
    let blobs = Arc::new(MemoryBlobStore::default());
    let ocr = Arc::new(OcrService::new(
        store.clone(),
        Arc::new(SyntheticOcrEngine),
        std::time::Duration::from_millis(5),
    ));

    // Read-only grant lacks Manage -> 403.
    let mut ro_perms = PermissionSet::new();
    ro_perms.insert(PermissionScope::SearchMetadata);
    let ro_service = UiService::new(
        store.clone(),
        blobs.clone(),
        ocr.clone(),
        Arc::new(UiLifecycle::new(Arc::new(TrayRuntime::new()))),
    )
    .with_options(UiServerOptions {
        max_limit: 50,
        access: AgentGrant {
            principal_id: "ro-user".to_owned(),
            permissions: ro_perms,
            ..AgentGrant::default()
        },
    })
    .with_management_provider(Arc::new(MemoryManagement::default()));
    let ro_server = UiServer::bind(ro_service, UiServerConfig::default())
        .await
        .unwrap();
    let (ro_ep, ro_bearer, _ro_csrf) = launch_parts(&ro_server);
    let ro_task = tokio::spawn(async move {
        let _ = ro_server.run().await;
    });
    let client = reqwest::Client::new();
    let denied = client
        .get(format!("{ro_ep}/api/settings"))
        .header(AUTHORIZATION, format!("Bearer {ro_bearer}"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    ro_task.abort();

    // Full Manage grant exercises CRUD + CSRF rejection.
    let service = UiService::new(
        store,
        blobs,
        ocr,
        Arc::new(UiLifecycle::new(Arc::new(TrayRuntime::new()))),
    )
    .with_management_provider(Arc::new(MemoryManagement::default()));
    let server = UiServer::bind(service, UiServerConfig::default())
        .await
        .unwrap();
    let (ep, bearer, csrf) = launch_parts(&server);
    let task = tokio::spawn(async move {
        let _ = server.run().await;
    });

    // Missing CSRF rejected on mutation.
    let no_csrf = client
        .post(format!("{ep}/api/settings/storage/purge"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

    // Add privacy rule.
    let rules: serde_json::Value = client
        .post(format!("{ep}/api/settings/privacy-rules"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({
            "action": "add",
            "rule": {
                "id": "custom-1",
                "kind": ExclusionKind::Process,
                "pattern": "*secret*",
                "enabled": true
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rules.as_array().unwrap().len(), 1);

    // Update preferences.
    let prefs: serde_json::Value = client
        .post(format!("{ep}/api/settings/preferences"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({
            "retention_days": 14,
            "monthly_storage_budget_mb": 3000,
            "autostart_enabled": false,
            "quick_search_hotkey": "Ctrl+Alt+K",
            "office_suite_preference": "wps"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prefs["retention_days"], 14);
    assert_eq!(prefs["office_suite_preference"], "wps");

    // Reject invalid hotkey string.
    let bad_hotkey = client
        .post(format!("{ep}/api/settings/preferences"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({
            "retention_days": 14,
            "monthly_storage_budget_mb": 3000,
            "autostart_enabled": false,
            "quick_search_hotkey": "NotAValidChord",
            "office_suite_preference": "wps"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_hotkey.status(), StatusCode::BAD_REQUEST);

    // Per-display policy requires CSRF, validates interval, and updates state.
    let disp_no_csrf = client
        .post(format!("{ep}/api/settings/displays"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .json(&json!({
            "display_id": "DISPLAY2",
            "enabled": false,
            "cadence": "auto"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(disp_no_csrf.status(), StatusCode::FORBIDDEN);

    let disp_bad = client
        .post(format!("{ep}/api/settings/displays"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({
            "display_id": "DISPLAY2",
            "enabled": true,
            "cadence": "interval",
            "interval_secs": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(disp_bad.status(), StatusCode::BAD_REQUEST);

    let displays: serde_json::Value = client
        .post(format!("{ep}/api/settings/displays"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({
            "display_id": "DISPLAY2",
            "enabled": false,
            "cadence": "interval",
            "interval_secs": 90
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(displays[0]["display_id"], "DISPLAY2");
    assert_eq!(displays[0]["enabled"], false);
    assert_eq!(displays[0]["interval_secs"], 90);

    // Revoke grant.
    let grants: serde_json::Value = client
        .post(format!("{ep}/api/settings/grants/revoke"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({ "principal_id": "agent-temp" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(grants[0]["revoked"], true);

    // Privacy template action.
    let tpl_rules: serde_json::Value = client
        .post(format!("{ep}/api/settings/privacy-rules"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({ "action": "apply_template", "template_id": "personal_im" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(tpl_rules
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"] == "tpl-im-wechat"));

    // Agent source authorization enforces CSRF & validates source/path.
    let agent_no_csrf = client
        .post(format!("{ep}/api/settings/agent-sources"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .json(&json!({ "source": "codex", "enabled": true, "path": "C:/synthetic/sessions" }))
        .send()
        .await
        .unwrap();
    assert_eq!(agent_no_csrf.status(), StatusCode::FORBIDDEN);

    let agent_bad = client
        .post(format!("{ep}/api/settings/agent-sources"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({ "source": "unknown_src", "enabled": true, "path": "C:/synthetic" }))
        .send()
        .await
        .unwrap();
    assert_eq!(agent_bad.status(), StatusCode::BAD_REQUEST);

    let agent_ok: serde_json::Value = client
        .post(format!("{ep}/api/settings/agent-sources"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({ "source": "codex", "enabled": true, "path": "C:/synthetic/sessions" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(agent_ok[0]["source"], "codex");
    assert_eq!(agent_ok[0]["configured"], true);

    // AI provider enforces CSRF & validates bounds.
    let ai_bad = client
        .post(format!("{ep}/api/settings/ai-provider"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({ "enabled": true, "program": "", "args": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(ai_bad.status(), StatusCode::BAD_REQUEST);

    let ai_ok: serde_json::Value = client
        .post(format!("{ep}/api/settings/ai-provider"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({ "enabled": true, "program": "C:/synthetic/ai.exe", "args": ["--q"] }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ai_ok["enabled"], true);
    assert_eq!(ai_ok["arg_count"], 1);
    assert!(!serde_json::to_string(&ai_ok)
        .unwrap()
        .contains("C:/synthetic/ai.exe"));

    // Purge + audit.
    let purged: serde_json::Value = client
        .post(format!("{ep}/api/settings/storage/purge"))
        .header(ORIGIN, &ep)
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .header("x-thendock-csrf", &csrf)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(purged["storage"]["monthly_budget_bytes"], 3_000_000_000_u64);

    let audit: serde_json::Value = client
        .get(format!("{ep}/api/settings/audit"))
        .header(AUTHORIZATION, format!("Bearer {bearer}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(audit.is_array());
    task.abort();
}
