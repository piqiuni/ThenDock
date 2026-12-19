use std::sync::{Arc, Mutex};

use chrono::{Duration, TimeZone, Utc};
use thendock_core::{CoreError, DeleteFilter, PermissionScope, Timestamp};
use thendock_privacy::{GrantRegistry, PendingTasks};

#[derive(Clone)]
struct QueuedTask {
    principal_id: String,
    filter: DeleteFilter,
}

#[derive(Default)]
struct FakePending {
    tasks: Mutex<Vec<QueuedTask>>,
}

impl FakePending {
    fn enqueue(&self, principal_id: &str, filter: DeleteFilter) {
        self.tasks.lock().unwrap().push(QueuedTask {
            principal_id: principal_id.into(),
            filter,
        });
    }

    fn remaining(&self) -> usize {
        self.tasks.lock().unwrap().len()
    }
}

impl PendingTasks for FakePending {
    fn cancel_for_principal(&self, principal_id: &str) -> usize {
        let mut tasks = self.tasks.lock().unwrap();
        let before = tasks.len();
        tasks.retain(|task| task.principal_id != principal_id);
        before - tasks.len()
    }

    fn cancel_matching(&self, filter: &DeleteFilter) -> usize {
        let mut tasks = self.tasks.lock().unwrap();
        let before = tasks.len();
        tasks.retain(|task| task.filter != *filter);
        before - tasks.len()
    }
}

fn now() -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 20, 15, 0, 0).unwrap()
}

#[test]
fn agents_default_to_metadata_only_and_grants_are_isolated() {
    let pending = Arc::new(FakePending::default());
    let registry = GrantRegistry::new(pending.clone());
    let agent_a = registry.register_agent("agent-a").unwrap();
    registry.register_agent("agent-b").unwrap();
    assert_eq!(agent_a.permissions.len(), 1);
    assert!(agent_a
        .permissions
        .contains(&PermissionScope::SearchMetadata));
    assert!(registry
        .check("agent-a", PermissionScope::SearchMetadata, now())
        .is_ok());
    for scope in [
        PermissionScope::ReadScreenshot,
        PermissionScope::ReadConversationContent,
        PermissionScope::ReadFileContent,
        PermissionScope::Restore,
        PermissionScope::Delete,
        PermissionScope::Overwrite,
    ] {
        assert!(matches!(
            registry.check("agent-a", scope, now()),
            Err(CoreError::PermissionDenied(_))
        ));
    }
    let scopes = [
        PermissionScope::ReadScreenshot,
        PermissionScope::ReadConversationContent,
        PermissionScope::ReadFileContent,
        PermissionScope::Restore,
        PermissionScope::Delete,
        PermissionScope::Overwrite,
    ];
    registry.grant("agent-a", scopes, None, now()).unwrap();
    for scope in scopes {
        assert!(registry.check("agent-a", scope, now()).is_ok());
        assert!(!registry.allows("agent-b", scope, now()));
    }
    pending.enqueue("agent-a", DeleteFilter::default());
    registry
        .grant("agent-a", [PermissionScope::SearchMetadata], None, now())
        .unwrap();
    assert_eq!(pending.remaining(), 0);
    assert!(registry
        .check("agent-a", PermissionScope::ReadScreenshot, now())
        .is_err());
    assert!(registry.register_agent("agent-a").is_err());
}

#[test]
fn expired_and_revoked_grants_are_denied_and_revocation_cancels_queued_work() {
    let pending = Arc::new(FakePending::default());
    let registry = GrantRegistry::new(pending.clone());
    let current = now();
    let expiry = current + Duration::minutes(5);
    registry.register_agent("agent-expiring").unwrap();
    registry
        .grant(
            "agent-expiring",
            [PermissionScope::SearchMetadata],
            Some(expiry),
            current,
        )
        .unwrap();
    assert!(registry
        .check(
            "agent-expiring",
            PermissionScope::SearchMetadata,
            expiry - Duration::seconds(1)
        )
        .is_ok());
    assert!(matches!(
        registry.check("agent-expiring", PermissionScope::SearchMetadata, expiry),
        Err(CoreError::PermissionDenied(_))
    ));

    registry.register_agent("agent-a").unwrap();
    registry.register_agent("agent-b").unwrap();
    pending.enqueue("agent-a", DeleteFilter::default());
    pending.enqueue("agent-a", DeleteFilter::default());
    pending.enqueue("agent-b", DeleteFilter::default());
    assert_eq!(registry.revoke("agent-a").unwrap(), 2);
    assert_eq!(pending.remaining(), 1);
    assert!(!registry.allows("agent-a", PermissionScope::SearchMetadata, current));
    assert!(registry
        .grant("agent-a", [PermissionScope::SearchMetadata], None, current)
        .is_err());
    assert!(registry.revoke("missing-agent").is_err());
}
