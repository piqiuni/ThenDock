mod common;

use std::sync::Arc;

use common::{grant, principal, FakeAiProvider, Harness, AGENT_A};
use thendock_core::{PermissionScope, PrincipalKind, SearchQuery, SourceKind};
use thendock_mcp::{AskRequest, AskStatus, UNTRUSTED_HISTORY_INSTRUCTION};

#[test]
fn explicit_ask_is_only_outbound_and_omits_unauthorized_content() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[PermissionScope::SearchMetadata],
        &[],
        &["proj-a"],
    ));
    let provider = Arc::new(FakeAiProvider::answering("answer", &["obs-file-a"]));
    let app = h.app_with_provider(Some(provider.clone()));
    let a = principal(AGENT_A, PrincipalKind::Mcp);
    app.search(
        &a,
        SearchQuery {
            text: Some("Build notes".into()),
            ..SearchQuery::default()
        },
    )
    .unwrap();
    let _ = app.context_at(&a, thendock_core::ContextQuery::at(common::query_time()));
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    let ask = |question: &str| AskRequest {
        question: question.into(),
        max_snippets: Some(2),
        include_screenshots: false,
        search: SearchQuery::default(),
    };
    let result = app.ask_ai(&a, ask("Build notes")).unwrap();
    assert_eq!(result.status, AskStatus::Answered);
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let request = provider.last_request().unwrap();
    assert_eq!(request.instruction, UNTRUSTED_HISTORY_INSTRUCTION);
    assert!(request.snippets.len() <= 2);
    let sent = serde_json::to_string(&request).unwrap();
    assert!(sent.contains("Build notes"));
    for forbidden in [
        "E_BUILD_500",
        "PAYLOAD_SECRET",
        "SCREEN_OCR_SECRET",
        "PNG_SECRET_BYTES",
        "PROJECT_B_SECRET",
        "hunter2",
        "obs-browser-b",
    ] {
        assert!(!sent.contains(forbidden), "leaked {forbidden} in {sent}");
    }

    h.put_grant(grant(
        "agent-file",
        &[
            PermissionScope::SearchMetadata,
            PermissionScope::ReadFileContent,
        ],
        &[SourceKind::Editor],
        &["proj-a"],
    ));
    let file_agent = principal("agent-file", PrincipalKind::Cli);
    app.ask_ai(&file_agent, ask("E_BUILD_500")).unwrap();
    let request = provider.last_request().unwrap();
    let sent = serde_json::to_string(&request).unwrap();
    assert!(sent.contains("E_BUILD_500"));
    assert!(!sent.contains("PAYLOAD_SECRET"));
    assert!(!sent.contains("obs-browser-b"));
    assert!(!sent.contains("SCREEN_OCR_SECRET"));
}

#[test]
fn screenshot_ocr_and_bytes_require_separate_authorization() {
    let h = Harness::new();
    h.put_grant(grant(
        "no-screen",
        &[PermissionScope::SearchMetadata],
        &[],
        &["proj-a"],
    ));
    let provider = Arc::new(FakeAiProvider::answering("seen", &[]));
    let app = h.app_with_provider(Some(provider.clone()));
    let denied = app
        .ask_ai(
            &principal("no-screen", PrincipalKind::Mcp),
            AskRequest {
                question: "SCREEN_OCR_SECRET".into(),
                max_snippets: None,
                include_screenshots: true,
                search: SearchQuery::default(),
            },
        )
        .unwrap();
    assert_eq!(denied.status, AskStatus::NoLocalEvidence);
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    h.put_grant(grant(
        "screen-agent",
        &[
            PermissionScope::SearchMetadata,
            PermissionScope::ReadScreenshot,
        ],
        &[SourceKind::Screen],
        &["proj-a"],
    ));
    app.ask_ai(
        &principal("screen-agent", PrincipalKind::Mcp),
        AskRequest {
            question: "SCREEN_OCR_SECRET".into(),
            max_snippets: Some(1),
            include_screenshots: true,
            search: SearchQuery::default(),
        },
    )
    .unwrap();
    let request = provider.last_request().unwrap();
    assert_eq!(request.snippets.len(), 1);
    assert!(request.snippets[0].text.contains("SCREEN_OCR_SECRET"));
    assert_eq!(
        request.snippets[0].image_bytes.as_deref(),
        Some(b"PNG_SECRET_BYTES".as_slice())
    );
}
