mod common;

use common::{grant, principal, Harness, ADMIN, AGENT_A, AGENT_B};
use thendock_core::{AuditAction, DeleteFilter, PermissionScope, PrincipalKind};
use thendock_mcp::{
    ConfirmRestoreRequest, DeleteHistoryRequest, PreviewRestoreRequest, ServiceError,
};

#[test]
fn delete_needs_delete_scope_and_two_confirmations() {
    let h = Harness::new();
    h.put_grant(grant(AGENT_A, &[PermissionScope::SearchMetadata], &[], &[]));
    let app = h.app();
    let a = principal(AGENT_A, PrincipalKind::Cli);
    let request = |confirm, second_confirmation| DeleteHistoryRequest {
        filter: DeleteFilter::default(),
        confirm,
        second_confirmation,
    };
    assert!(matches!(
        app.delete_history(&a, request(true, true)),
        Err(ServiceError::PermissionDenied(_))
    ));
    assert_eq!(
        h.store
            .delete_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );

    h.put_grant(grant(
        AGENT_A,
        &[PermissionScope::SearchMetadata, PermissionScope::Delete],
        &[],
        &[],
    ));
    assert!(matches!(
        app.delete_history(&a, request(false, true)),
        Err(ServiceError::InvalidInput(_))
    ));
    assert!(matches!(
        app.delete_history(&a, request(true, false)),
        Err(ServiceError::SecondConfirmationRequired(_))
    ));
    assert_eq!(
        h.store
            .delete_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );

    let report = app.delete_history(&a, request(true, true)).unwrap();
    assert_eq!(report.observations, 4);
    assert_eq!(report.snapshots, 1);
    assert_eq!(report.visual_evidence, 2);
    assert_eq!(report.gaps, 1);
    assert_eq!(
        h.store
            .delete_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert!(h
        .audit_events()
        .iter()
        .any(|event| event.action == AuditAction::Delete));
}

#[test]
fn revoke_cancels_only_target_agent_pending_work() {
    let h = Harness::new();
    let perms = [PermissionScope::SearchMetadata, PermissionScope::Restore];
    h.put_grant(grant(AGENT_A, &perms, &[], &["proj-a"]));
    h.put_grant(grant(AGENT_B, &perms, &[], &["proj-a"]));
    let app = h.app();
    let preview = |id: &str| PreviewRestoreRequest {
        observation_ids: vec![id.into()],
        overwrite: false,
    };
    app.preview_restore(
        &principal(AGENT_A, PrincipalKind::Mcp),
        preview("obs-file-a"),
    )
    .unwrap();
    app.preview_restore(
        &principal(AGENT_B, PrincipalKind::Mcp),
        preview("obs-file-a"),
    )
    .unwrap();
    assert_eq!(app.pending_count().unwrap(), 2);
    let report = app
        .revoke_agent(&principal(ADMIN, PrincipalKind::User), AGENT_A)
        .unwrap();
    assert_eq!(report.cancelled_tasks, 1);
    assert_eq!(app.pending_count().unwrap(), 1);
    let cancelled = app.confirm_restore(
        &principal(AGENT_A, PrincipalKind::Mcp),
        ConfirmRestoreRequest {
            plan_id: "plan-1".into(),
            approved_item_ids: vec!["item-obs-file-a".into()],
            second_confirmation: false,
        },
    );
    assert!(matches!(cancelled, Err(ServiceError::Cancelled(_))));
    assert_eq!(
        h.backend
            .execute_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    app.confirm_restore(
        &principal(AGENT_B, PrincipalKind::Mcp),
        ConfirmRestoreRequest {
            plan_id: "plan-2".into(),
            approved_item_ids: vec!["item-obs-file-a".into()],
            second_confirmation: false,
        },
    )
    .unwrap();
    assert_eq!(
        h.backend
            .execute_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(app.pending_count().unwrap(), 0);
}
