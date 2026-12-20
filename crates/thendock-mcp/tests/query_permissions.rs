mod common;

use common::{grant, principal, query_time, Harness, AGENT_A, AGENT_B};
use thendock_core::{
    BlobStore, ContextQuery, PermissionScope, PrincipalKind, SearchQuery, SourceKind,
};
use thendock_mcp::{base64_decode, base64_encode, ServiceError};

#[test]
fn metadata_search_redacts_content_and_requires_matching_content_scope() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[PermissionScope::SearchMetadata],
        &[],
        &["proj-a"],
    ));
    h.put_grant(grant(
        "agent-file",
        &[
            PermissionScope::SearchMetadata,
            PermissionScope::ReadFileContent,
        ],
        &[SourceKind::Editor],
        &["proj-a"],
    ));
    h.put_grant(grant(
        "agent-conv-file-only",
        &[
            PermissionScope::SearchMetadata,
            PermissionScope::ReadFileContent,
        ],
        &[SourceKind::Agent],
        &["proj-a"],
    ));
    h.put_grant(grant(
        "agent-conv",
        &[
            PermissionScope::SearchMetadata,
            PermissionScope::ReadConversationContent,
        ],
        &[SourceKind::Agent],
        &["proj-a"],
    ));
    let app = h.app();
    let agent_a = principal(AGENT_A, PrincipalKind::Cli);

    let metadata_hit = app
        .search(
            &agent_a,
            SearchQuery {
                text: Some("Build notes".into()),
                ..SearchQuery::default()
            },
        )
        .unwrap();
    assert_eq!(metadata_hit.observations.len(), 1);
    let hit = &metadata_hit.observations[0];
    assert_eq!(hit.observation.id, "obs-file-a");
    assert!(hit.observation.searchable_text.is_none());
    assert!(hit.observation.payload.is_null());
    assert!(hit.snippet.is_none());
    assert!(hit
        .matched_fields
        .iter()
        .all(|field| field != "searchable_text"));

    let hidden_content = app
        .search(
            &agent_a,
            SearchQuery {
                text: Some("E_BUILD_500".into()),
                ..SearchQuery::default()
            },
        )
        .unwrap();
    assert!(hidden_content.observations.is_empty());

    let project_b = principal(AGENT_B, PrincipalKind::Mcp);
    h.put_grant(grant(
        AGENT_B,
        &[PermissionScope::SearchMetadata],
        &[],
        &["proj-b"],
    ));
    let isolated = app
        .search(
            &project_b,
            SearchQuery {
                text: Some("Other project".into()),
                ..SearchQuery::default()
            },
        )
        .unwrap();
    assert_eq!(isolated.observations.len(), 1);
    assert_eq!(isolated.observations[0].observation.id, "obs-browser-b");
    assert!(isolated.observations[0]
        .observation
        .searchable_text
        .is_none());
    assert!(isolated.observations[0].snippet.is_none());

    let file_content = app
        .search(
            &principal("agent-file", PrincipalKind::Mcp),
            SearchQuery {
                text: Some("E_BUILD_500".into()),
                ..SearchQuery::default()
            },
        )
        .unwrap();
    assert_eq!(file_content.observations.len(), 1);
    assert!(file_content.observations[0]
        .observation
        .searchable_text
        .as_deref()
        .unwrap()
        .contains("E_BUILD_500"));
    assert!(!file_content.observations[0].observation.payload.is_null());
    assert!(file_content.observations[0].snippet.is_some());

    let wrong_scope = app
        .search(
            &principal("agent-conv-file-only", PrincipalKind::Cli),
            SearchQuery {
                text: Some("password=hunter2".into()),
                ..SearchQuery::default()
            },
        )
        .unwrap();
    assert!(wrong_scope.observations.is_empty());

    let right_scope = app
        .search(
            &principal("agent-conv", PrincipalKind::Cli),
            SearchQuery {
                text: Some("password=hunter2".into()),
                ..SearchQuery::default()
            },
        )
        .unwrap();
    assert_eq!(right_scope.observations.len(), 1);
    assert_eq!(right_scope.observations[0].observation.id, "obs-agent-a");
}

#[test]
fn point_in_time_context_filters_scope_and_strips_unlicensed_content() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[PermissionScope::SearchMetadata],
        &[],
        &["proj-a"],
    ));
    h.put_grant(grant(
        AGENT_B,
        &[PermissionScope::SearchMetadata],
        &[],
        &["proj-b"],
    ));
    let app = h.app();
    let context_a = app
        .context_at(
            &principal(AGENT_A, PrincipalKind::Cli),
            ContextQuery::at(query_time()),
        )
        .unwrap();
    assert!(context_a
        .observations
        .iter()
        .all(|hit| hit.observation.project.as_deref() == Some("proj-a")));
    assert!(context_a
        .observations
        .iter()
        .all(|hit| hit.observation.id != "obs-late-a"));
    assert!(context_a
        .observations
        .iter()
        .all(|hit| hit.observation.searchable_text.is_none()));
    assert!(context_a
        .observations
        .iter()
        .all(|hit| hit.observation.payload.is_null()));
    assert_eq!(
        context_a
            .visual_evidence
            .iter()
            .map(|hit| hit.evidence.id.as_str())
            .collect::<Vec<_>>(),
        vec!["ev-1"]
    );
    assert!(context_a.visual_evidence[0].evidence.ocr_text.is_none());
    assert!(context_a.snapshots.is_empty());
    assert!(context_a.gaps.is_empty());

    let context_b = app
        .context_at(
            &principal(AGENT_B, PrincipalKind::Mcp),
            ContextQuery::at(query_time()),
        )
        .unwrap();
    assert_eq!(
        context_b
            .observations
            .iter()
            .map(|hit| hit.observation.id.as_str())
            .collect::<Vec<_>>(),
        vec!["obs-browser-b"]
    );
    assert_eq!(
        context_b
            .visual_evidence
            .iter()
            .map(|hit| hit.evidence.id.as_str())
            .collect::<Vec<_>>(),
        vec!["ev-b"]
    );
    assert!(context_b.visual_evidence[0].evidence.ocr_text.is_none());
}

#[test]
fn evidence_bytes_require_screenshot_scope_and_trace_to_the_right_project() {
    let h = Harness::new();
    h.put_grant(grant(
        "agent-no-screen",
        &[PermissionScope::SearchMetadata],
        &[],
        &["proj-a"],
    ));
    h.put_grant(grant(
        AGENT_A,
        &[PermissionScope::ReadScreenshot],
        &[SourceKind::Screen],
        &["proj-a"],
    ));
    h.put_grant(grant(
        AGENT_B,
        &[PermissionScope::ReadScreenshot],
        &[SourceKind::Screen],
        &["proj-b"],
    ));
    let app = h.app();

    let denied = app
        .get_evidence(&principal("agent-no-screen", PrincipalKind::Mcp), "ev-1")
        .unwrap_err();
    assert!(matches!(denied, ServiceError::PermissionDenied(_)));

    let wrong_project = app
        .get_evidence(&principal(AGENT_B, PrincipalKind::Mcp), "ev-1")
        .unwrap_err();
    assert!(matches!(wrong_project, ServiceError::PermissionDenied(_)));

    let allowed = app
        .get_evidence(&principal(AGENT_A, PrincipalKind::Mcp), "ev-1")
        .unwrap();
    assert_eq!(
        base64_decode(&allowed.bytes_base64).unwrap(),
        b"PNG_SECRET_BYTES"
    );
    assert_eq!(allowed.mime_type, "image/png");
    assert!(allowed.deep_link.contains("ev-1"));

    let other_project = app
        .get_evidence(&principal(AGENT_B, PrincipalKind::Mcp), "ev-b")
        .unwrap();
    assert_eq!(
        base64_decode(&other_project.bytes_base64).unwrap(),
        b"PNG_PROJECT_B_BYTES"
    );

    let events = h.audit_events();
    assert!(events.iter().any(|event| {
        event.action == thendock_core::AuditAction::ReadScreenshot
            && event.outcome == thendock_core::AuditOutcome::Denied
    }));
    assert!(events.iter().any(|event| {
        event.action == thendock_core::AuditAction::ReadScreenshot
            && event.outcome == thendock_core::AuditOutcome::Allowed
            && event.object_ids.iter().any(|id| id == "ev-1")
    }));
}

#[test]
fn ui_evidence_access_is_audited_once_without_eager_byte_payloads() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[
            PermissionScope::SearchMetadata,
            PermissionScope::ReadScreenshot,
        ],
        &[],
        &["proj-a"],
    ));
    let app = h.app();
    let caller = principal(AGENT_A, PrincipalKind::User);

    let detail = app
        .read_evidence_detail_at(&caller, "ev-1", query_time())
        .unwrap();
    assert_eq!(detail.evidence.id, "ev-1");
    assert!(detail.bytes.is_none());
    assert_eq!(
        detail
            .related_observations
            .iter()
            .map(|observation| observation.id.as_str())
            .collect::<Vec<_>>(),
        ["obs-file-a"]
    );

    let content = app
        .read_evidence_content_at(&caller, "ev-1", query_time())
        .unwrap();
    assert_eq!(content.evidence.mime_type, "image/png");
    assert_eq!(
        content.bytes.as_deref(),
        Some(b"PNG_SECRET_BYTES".as_slice())
    );
    assert!(content.related_observations.is_empty());
    assert!(!format!("{content:?}").contains("PNG_SECRET_BYTES"));

    let out_of_scope = app
        .read_evidence_detail_at(&caller, "ev-b", query_time())
        .unwrap_err();
    assert!(matches!(out_of_scope, ServiceError::NotFound(_)));

    h.blobs.delete("blob-1").unwrap();
    let unavailable = app
        .read_evidence_content_at(&caller, "ev-1", query_time())
        .unwrap_err();
    assert!(matches!(unavailable, ServiceError::Unavailable(_)));

    let events = h.audit_events();
    assert!(events.iter().any(|event| {
        event.detail.as_deref() == Some("tool=ui_evidence_detail") && event.object_ids == ["ev-1"]
    }));
    assert!(events.iter().any(|event| {
        event.detail.as_deref() == Some("tool=ui_evidence_content;bytes=16")
            && event.object_ids == ["ev-1"]
    }));
    assert!(events.iter().any(|event| {
        event.detail.as_deref() == Some("tool=ui_evidence_detail;reason_code=permission_denied")
            && event.object_ids == ["ev-b"]
    }));
    let serialized = serde_json::to_string(&events).unwrap();
    assert!(!serialized.contains("PNG_SECRET_BYTES"));
    assert!(!serialized.contains(&base64_encode(b"PNG_SECRET_BYTES")));
}
