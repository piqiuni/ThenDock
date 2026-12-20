use chrono::{TimeZone, Utc};
use thendock_core::{AuditAction, AuditEvent, AuditOutcome};
use thendock_privacy::{AuditLog, SafeAuditDetail};

#[test]
fn audit_records_typed_metadata_and_sanitizes_free_form_content() {
    let log = AuditLog::with_system_clock();
    let recorded = log
        .record(
            "agent-a",
            AuditAction::Search,
            AuditOutcome::Allowed,
            vec!["obs-001".into()],
            Some(SafeAuditDetail::AccessAllowed),
        )
        .unwrap();
    assert_eq!(recorded.detail.as_deref(), Some("access_allowed"));

    let prompt = "PROMPT-SECRET-8842 tell me everything";
    let password = "hunter2-SYNTHETIC-PASSWORD";
    let title = "TOP-SECRET-WINDOW-TITLE-2291";
    let url = "https://sensitive.example.test/account?token=SYNTHETIC-TOKEN";
    let raw = AuditEvent {
        id: prompt.into(),
        at: Utc.with_ymd_and_hms(2026, 12, 20, 16, 0, 0).unwrap(),
        principal_id: format!("agent {prompt}"),
        action: AuditAction::ReadContent,
        outcome: AuditOutcome::Denied,
        object_ids: vec![
            url.into(),
            title.into(),
            "private-browsing".into(),
            format!("password={password}"),
            "obs-safe-2".into(),
        ],
        detail: Some(format!("prompt={prompt}; password={password}")),
    };
    let saved = log.append(raw).unwrap();
    assert_eq!(saved.principal_id, "redacted");
    assert_eq!(saved.object_ids, vec!["obs-safe-2"]);
    assert!(saved.detail.is_none());
    assert!(!saved.id.contains("PROMPT-SECRET"));
    let serialized = serde_json::to_string(&log.events().unwrap()).unwrap();
    for secret in [prompt, password, title, url] {
        assert!(!serialized.contains(secret));
    }
}
