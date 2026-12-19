use chrono::{TimeZone, Utc};
use thendock_core::{
    AgentGrant, Capabilities, ContextQuery, Gap, GapReason, Observation, PermissionScope,
    RestoreDisposition, SourceKind, SourceRef, SyntheticScene, VersionEvidence, VisualEvidence,
    WindowSnapshot, WorkspaceSnapshot,
};

#[test]
fn point_in_time_types_serialize_with_explicit_time_and_delta_inputs() {
    let at = Utc.with_ymd_and_hms(2026, 12, 18, 15, 32, 0).unwrap();
    let observed = Utc.with_ymd_and_hms(2026, 12, 18, 15, 30, 0).unwrap();
    let observation = Observation {
        id: "obs-1".into(),
        device_id: "device-synthetic".into(),
        source: SourceRef::new(SourceKind::Workspace, "system"),
        object_id: "workspace-15-30".into(),
        observed_at: observed,
        recorded_at: observed,
        capabilities: Capabilities::view_only(),
        title: Some("synthetic workspace".into()),
        app: None,
        project: Some("demo".into()),
        uri: None,
        searchable_text: Some("synthetic error E_DEMO".into()),
        version: Some(VersionEvidence {
            kind: "content_hash".into(),
            value: "sha256:synthetic".into(),
            detail: None,
            observed_at: Some(observed),
        }),
        git: None,
        restore: None,
        payload: serde_json::json!({"windows": 2}),
    };

    let snapshot = WorkspaceSnapshot {
        id: "snap-1".into(),
        device_id: "device-synthetic".into(),
        observed_at: observed,
        recorded_at: observed,
        windows: vec![WindowSnapshot {
            app: "demo.exe".into(),
            title: Some("synthetic".into()),
            stable_id: Some("stable-1".into()),
            pid: Some(10),
            focused: true,
            minimized: false,
            visible: true,
            bounds: None,
            virtual_desktop: None,
            restore: None,
        }],
        virtual_desktop: None,
        displays: vec![],
    };
    let evidence = VisualEvidence {
        id: "shot-1".into(),
        device_id: "device-synthetic".into(),
        display_id: "display-1".into(),
        captured_at: observed,
        recorded_at: observed,
        blob_id: "blob-1".into(),
        content_hash: "phash:0000".into(),
        width: 1920,
        height: 1080,
        mime_type: "image/png".into(),
        duplicate_of: None,
        ocr_text: None,
        related_observation_ids: vec!["obs-1".into()],
    };
    let scene = SyntheticScene {
        observations: vec![observation],
        snapshots: vec![snapshot],
        visual_evidence: vec![evidence],
        gaps: vec![Gap {
            id: "gap-1".into(),
            device_id: Some("device-synthetic".into()),
            start: observed,
            end: at,
            reason: GapReason::Locked,
            detail: None,
        }],
        ..SyntheticScene::default()
    };

    let encoded = serde_json::to_string(&scene).unwrap();
    let decoded: SyntheticScene = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, scene);

    let query = ContextQuery::at(at);
    assert_eq!(query.at, at);
    assert_eq!(query.source, None);
    assert_eq!(
        serde_json::to_value(RestoreDisposition::NeedsConfirmation).unwrap(),
        serde_json::json!("needs_confirmation")
    );
}

#[test]
fn revoked_or_expired_agent_grants_lose_access() {
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap();
    let mut grant = AgentGrant::read_only_metadata("agent-1");
    assert!(grant.allows(PermissionScope::SearchMetadata, now));
    assert!(!grant.allows(PermissionScope::ReadScreenshot, now));

    grant.revoked = true;
    assert!(!grant.allows(PermissionScope::SearchMetadata, now));

    let mut expired = AgentGrant::read_only_metadata("agent-2");
    expired.expires_at = Some(now);
    assert!(!expired.allows(PermissionScope::SearchMetadata, now));
}
