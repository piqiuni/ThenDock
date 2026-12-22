mod common;

use common::{grant, principal, Harness, AGENT_A, AGENT_B};
use thendock_core::{AuditAction, AuditOutcome, PermissionScope, PrincipalKind};
use thendock_mcp::{
    CancelRestoreRequest, ConfirmRestoreRequest, PreviewRestoreRequest, ServiceError,
};

#[test]
fn restore_is_previewed_owned_and_confirmed() {
    let h = Harness::new();
    let perms = [PermissionScope::SearchMetadata, PermissionScope::Restore];
    h.put_grant(grant(AGENT_A, &perms, &[], &["proj-a"]));
    h.put_grant(grant(AGENT_B, &perms, &[], &["proj-a"]));
    let app = h.app();
    let a = principal(AGENT_A, PrincipalKind::Mcp);
    let b = principal(AGENT_B, PrincipalKind::Mcp);

    let preview = app
        .preview_restore(
            &a,
            PreviewRestoreRequest {
                observation_ids: vec!["obs-file-a".into()],
                overwrite: false,
            },
        )
        .unwrap();
    assert_eq!(preview.plan.id, "plan-1");
    assert_eq!(
        h.backend
            .preview_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        h.backend
            .execute_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(app.pending_count().unwrap(), 1);

    let wrong_owner = app.confirm_restore(
        &b,
        ConfirmRestoreRequest {
            plan_id: "plan-1".into(),
            approved_item_ids: vec!["item-obs-file-a".into()],
            second_confirmation: false,
        },
    );
    assert!(matches!(
        wrong_owner,
        Err(ServiceError::PermissionDenied(_))
    ));
    assert_eq!(
        h.backend
            .execute_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(app.pending_count().unwrap(), 1);

    let bad_ids = app.confirm_restore(
        &a,
        ConfirmRestoreRequest {
            plan_id: "plan-1".into(),
            approved_item_ids: vec!["missing".into()],
            second_confirmation: false,
        },
    );
    assert!(matches!(bad_ids, Err(ServiceError::InvalidInput(_))));
    assert_eq!(app.pending_count().unwrap(), 1);

    let result = app
        .confirm_restore(
            &a,
            ConfirmRestoreRequest {
                plan_id: "plan-1".into(),
                approved_item_ids: vec!["item-obs-file-a".into()],
                second_confirmation: false,
            },
        )
        .unwrap();
    assert_eq!(result.items.len(), 1);
    assert_eq!(
        h.backend
            .execute_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(app.pending_count().unwrap(), 0);
    let confirmation = h.backend.last_confirmation.lock().unwrap().clone().unwrap();
    assert_eq!(confirmation.approved_item_ids, vec!["item-obs-file-a"]);
    assert!(!confirmation.second_confirmation);
}

#[test]
fn overwrite_needs_higher_scope_and_second_confirmation() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[PermissionScope::SearchMetadata, PermissionScope::Restore],
        &[],
        &["proj-a"],
    ));
    let app = h.app();
    let a = principal(AGENT_A, PrincipalKind::Mcp);
    app.preview_restore(
        &a,
        PreviewRestoreRequest {
            observation_ids: vec!["obs-file-a".into()],
            overwrite: true,
        },
    )
    .unwrap();
    let request = |second_confirmation| ConfirmRestoreRequest {
        plan_id: "plan-1".into(),
        approved_item_ids: vec!["item-obs-file-a".into()],
        second_confirmation,
    };
    assert!(matches!(
        app.confirm_restore(&a, request(true)),
        Err(ServiceError::PermissionDenied(_))
    ));
    assert_eq!(app.pending_count().unwrap(), 1);

    h.put_grant(grant(
        AGENT_A,
        &[
            PermissionScope::SearchMetadata,
            PermissionScope::Restore,
            PermissionScope::Overwrite,
        ],
        &[],
        &["proj-a"],
    ));
    assert!(matches!(
        app.confirm_restore(&a, request(false)),
        Err(ServiceError::SecondConfirmationRequired(_))
    ));
    assert_eq!(
        h.backend
            .execute_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    app.confirm_restore(&a, request(true)).unwrap();
    assert_eq!(
        h.backend
            .execute_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(app.pending_count().unwrap(), 0);
    assert!(
        h.backend
            .last_confirmation
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .second_confirmation
    );
}

#[test]
fn cancel_restore_is_owner_checked_audited_and_cannot_be_replayed() {
    let h = Harness::new();
    let perms = [PermissionScope::SearchMetadata, PermissionScope::Restore];
    h.put_grant(grant(AGENT_A, &perms, &[], &["proj-a"]));
    h.put_grant(grant(AGENT_B, &perms, &[], &["proj-a"]));
    let app = h.app();
    let a = principal(AGENT_A, PrincipalKind::Mcp);
    let b = principal(AGENT_B, PrincipalKind::Mcp);
    let preview = app
        .preview_restore(
            &a,
            PreviewRestoreRequest {
                observation_ids: vec!["obs-file-a".into()],
                overwrite: false,
            },
        )
        .unwrap();

    assert!(matches!(
        app.cancel_restore(
            &b,
            CancelRestoreRequest {
                plan_id: preview.plan.id.clone(),
            },
        ),
        Err(ServiceError::PermissionDenied(_))
    ));
    assert_eq!(app.pending_count().unwrap(), 1);
    assert_eq!(
        h.backend
            .execute_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );

    let cancellation = app
        .cancel_restore(
            &a,
            CancelRestoreRequest {
                plan_id: preview.plan.id.clone(),
            },
        )
        .unwrap();
    assert!(cancellation.cancelled);
    assert_eq!(cancellation.plan_id, preview.plan.id);
    assert_eq!(app.pending_count().unwrap(), 0);
    assert!(matches!(
        app.confirm_restore(
            &a,
            ConfirmRestoreRequest {
                plan_id: preview.plan.id.clone(),
                approved_item_ids: vec!["item-obs-file-a".into()],
                second_confirmation: false,
            },
        ),
        Err(ServiceError::NotFound(_))
    ));
    assert_eq!(
        h.backend
            .execute_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(h.audit_events().iter().any(|event| {
        event.principal_id == AGENT_A
            && event.action == AuditAction::RestoreConfirm
            && event.outcome == AuditOutcome::Cancelled
            && event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("tool=cancel_restore"))
    }));
}
