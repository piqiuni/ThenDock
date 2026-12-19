mod common;

use std::sync::Arc;

use common::{grant, principal, FakeAiProvider, Harness, AGENT_A};
use thendock_core::{PermissionScope, PrincipalKind, SearchQuery, SourceKind};
use thendock_mcp::{
    evidence_deep_link, observation_deep_link, AiProviderError, AskRequest, AskStatus, EvidenceKind,
};

#[test]
fn answer_citations_resolve_to_original_evidence_links() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[
            PermissionScope::SearchMetadata,
            PermissionScope::ReadFileContent,
        ],
        &[SourceKind::Editor],
        &["proj-a"],
    ));
    let provider = Arc::new(FakeAiProvider::answering(
        "The build error is documented.",
        &["obs-file-a", "invented"],
    ));
    let app = h.app_with_provider(Some(provider));
    let result = app
        .ask_ai(
            &principal(AGENT_A, PrincipalKind::Mcp),
            AskRequest {
                question: "E_BUILD_500".into(),
                max_snippets: None,
                include_screenshots: false,
                search: SearchQuery::default(),
            },
        )
        .unwrap();
    assert_eq!(result.status, AskStatus::Answered);
    assert_eq!(result.citations.len(), 1);
    assert_eq!(result.unresolved_citations, 1);
    assert_eq!(result.citations[0].evidence_id, "obs-file-a");
    assert_eq!(
        result.citations[0].deep_link,
        observation_deep_link("obs-file-a")
    );
    assert!(result.citations[0].deep_link.contains("obs-file-a"));
}

#[test]
fn visual_answer_citations_use_evidence_deep_links() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[
            PermissionScope::SearchMetadata,
            PermissionScope::ReadScreenshot,
        ],
        &[SourceKind::Screen],
        &["proj-a"],
    ));
    let provider = Arc::new(FakeAiProvider::answering("screen result", &["ev-1"]));
    let app = h.app_with_provider(Some(provider));
    let result = app
        .ask_ai(
            &principal(AGENT_A, PrincipalKind::Mcp),
            AskRequest {
                question: "SCREEN_OCR_SECRET".into(),
                max_snippets: None,
                include_screenshots: false,
                search: SearchQuery::default(),
            },
        )
        .unwrap();
    assert_eq!(result.citations.len(), 1);
    assert_eq!(
        result.citations[0].evidence_kind,
        EvidenceKind::VisualEvidence
    );
    assert_eq!(result.citations[0].deep_link, evidence_deep_link("ev-1"));
}

#[test]
fn offline_and_failed_ai_keep_local_search_available() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[
            PermissionScope::SearchMetadata,
            PermissionScope::ReadFileContent,
        ],
        &[SourceKind::Editor],
        &["proj-a"],
    ));
    let caller = principal(AGENT_A, PrincipalKind::Cli);
    for (provider_error, expected_status, error_code) in [
        (
            AiProviderError::Offline,
            AskStatus::Offline,
            "provider_offline",
        ),
        (
            AiProviderError::Failed,
            AskStatus::Failed,
            "provider_failed",
        ),
    ] {
        let provider = Arc::new(FakeAiProvider::failing(provider_error));
        let app = h.app_with_provider(Some(provider));
        let result = app
            .ask_ai(
                &caller,
                AskRequest {
                    question: "E_BUILD_500".into(),
                    max_snippets: None,
                    include_screenshots: false,
                    search: SearchQuery::default(),
                },
            )
            .unwrap();
        assert_eq!(result.status, expected_status);
        assert_eq!(result.error_code.as_deref(), Some(error_code));
        assert!(result.answer.is_none());
        assert!(!result.local_results.is_empty());
        assert_eq!(result.local_results[0].evidence_id, "obs-file-a");
        let local = app
            .search(
                &caller,
                SearchQuery {
                    text: Some("E_BUILD_500".into()),
                    ..SearchQuery::default()
                },
            )
            .unwrap();
        assert_eq!(local.observations.len(), 1);
        assert_eq!(local.observations[0].observation.id, "obs-file-a");
    }
}
