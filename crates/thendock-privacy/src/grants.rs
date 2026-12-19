use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use thendock_core::{
    AgentGrant, AuditAction, AuditOutcome, CoreError, CoreResult, DeleteFilter, PermissionScope,
    PermissionSet, Timestamp,
};

use crate::audit::{AuditLog, SafeAuditDetail};
use crate::blob_store::validate_id;

/// Cancellation boundary used when grants are revoked or records are purged.
pub trait PendingTasks: Send + Sync {
    /// Cancels queued work owned by one principal and returns newly cancelled count.
    fn cancel_for_principal(&self, principal_id: &str) -> usize;
    /// Cancels queued work whose target matches a deletion filter.
    fn cancel_matching(&self, filter: &DeleteFilter) -> usize;
}

#[derive(Debug, Default)]
pub struct NoopPendingTasks;

impl PendingTasks for NoopPendingTasks {
    fn cancel_for_principal(&self, _principal_id: &str) -> usize {
        0
    }

    fn cancel_matching(&self, _filter: &DeleteFilter) -> usize {
        0
    }
}

pub struct GrantRegistry {
    grants: RwLock<BTreeMap<String, AgentGrant>>,
    pending: Arc<dyn PendingTasks>,
    audit: Option<Arc<AuditLog>>,
}

impl GrantRegistry {
    pub fn new(pending: Arc<dyn PendingTasks>) -> Self {
        Self {
            grants: RwLock::new(BTreeMap::new()),
            pending,
            audit: None,
        }
    }

    pub fn without_pending() -> Self {
        Self::new(Arc::new(NoopPendingTasks))
    }

    pub fn with_audit(mut self, audit: Arc<AuditLog>) -> Self {
        self.audit = Some(audit);
        self
    }

    fn grants_read(
        &self,
    ) -> CoreResult<std::sync::RwLockReadGuard<'_, BTreeMap<String, AgentGrant>>> {
        self.grants
            .read()
            .map_err(|_| CoreError::Unavailable("grant_registry_unavailable".into()))
    }

    fn grants_write(
        &self,
    ) -> CoreResult<std::sync::RwLockWriteGuard<'_, BTreeMap<String, AgentGrant>>> {
        self.grants
            .write()
            .map_err(|_| CoreError::Unavailable("grant_registry_unavailable".into()))
    }

    fn record_audit(
        &self,
        principal_id: &str,
        action: AuditAction,
        outcome: AuditOutcome,
        detail: SafeAuditDetail,
    ) {
        if let Some(audit) = &self.audit {
            let _ = audit.record(principal_id, action, outcome, Vec::new(), Some(detail));
        }
    }

    pub fn register_agent(&self, principal_id: impl Into<String>) -> CoreResult<AgentGrant> {
        let principal_id = principal_id.into();
        validate_id(&principal_id, "principal_id")?;
        let mut grants = self.grants_write()?;
        if grants.contains_key(&principal_id) {
            return Err(CoreError::InvalidInput(
                "principal_already_registered".into(),
            ));
        }
        let grant = AgentGrant::read_only_metadata(principal_id.clone());
        grants.insert(principal_id.clone(), grant.clone());
        drop(grants);
        self.record_audit(
            &principal_id,
            AuditAction::GrantChanged,
            AuditOutcome::Allowed,
            SafeAuditDetail::GrantRegistered,
        );
        Ok(grant)
    }

    pub fn grant_for(&self, principal_id: &str) -> CoreResult<AgentGrant> {
        self.grants_read()?
            .get(principal_id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound("grant_not_found".into()))
    }

    pub fn grant(
        &self,
        principal_id: &str,
        permissions: impl IntoIterator<Item = PermissionScope>,
        expires_at: Option<Timestamp>,
        now: Timestamp,
    ) -> CoreResult<AgentGrant> {
        if expires_at.is_some_and(|expiry| expiry <= now) {
            return Err(CoreError::InvalidInput(
                "grant_expiry_must_be_in_future".into(),
            ));
        }
        let permissions: PermissionSet = permissions.into_iter().collect();
        let mut grants = self.grants_write()?;
        let grant = grants
            .get_mut(principal_id)
            .ok_or_else(|| CoreError::NotFound("grant_not_found".into()))?;
        if grant.revoked {
            return Err(CoreError::PermissionDenied("grant_revoked".into()));
        }
        let revoked_scopes = grant
            .permissions
            .iter()
            .any(|scope| !permissions.contains(scope));
        grant.permissions = permissions;
        grant.expires_at = expires_at;
        let updated = grant.clone();
        drop(grants);
        let cancelled = if revoked_scopes {
            self.pending.cancel_for_principal(principal_id)
        } else {
            0
        };
        self.record_audit(
            principal_id,
            AuditAction::GrantChanged,
            if cancelled > 0 {
                AuditOutcome::Cancelled
            } else {
                AuditOutcome::Allowed
            },
            SafeAuditDetail::GrantPermissionsUpdated,
        );
        Ok(updated)
    }

    pub fn check(
        &self,
        principal_id: &str,
        scope: PermissionScope,
        now: Timestamp,
    ) -> CoreResult<()> {
        let outcome = {
            let grants = self.grants_read()?;
            match grants.get(principal_id) {
                None => Err("grant_not_found"),
                Some(grant) if grant.revoked => Err("grant_revoked"),
                Some(grant) if grant.expires_at.is_some_and(|expiry| expiry <= now) => {
                    Err("grant_expired")
                }
                Some(grant) if !grant.permissions.contains(&scope) => Err("scope_not_granted"),
                Some(_) => Ok(()),
            }
        };
        let action = action_for_scope(scope);
        match outcome {
            Ok(()) => {
                self.record_audit(
                    principal_id,
                    action,
                    AuditOutcome::Allowed,
                    SafeAuditDetail::AccessAllowed,
                );
                Ok(())
            }
            Err(reason) => {
                self.record_audit(
                    principal_id,
                    action,
                    AuditOutcome::Denied,
                    SafeAuditDetail::AccessDenied,
                );
                Err(CoreError::PermissionDenied(reason.into()))
            }
        }
    }

    pub fn allows(&self, principal_id: &str, scope: PermissionScope, now: Timestamp) -> bool {
        self.check(principal_id, scope, now).is_ok()
    }

    pub fn revoke(&self, principal_id: &str) -> CoreResult<usize> {
        let mut grants = self.grants_write()?;
        let grant = grants
            .get_mut(principal_id)
            .ok_or_else(|| CoreError::NotFound("grant_not_found".into()))?;
        grant.revoked = true;
        grant.permissions.clear();
        drop(grants);
        let cancelled = self.pending.cancel_for_principal(principal_id);
        self.record_audit(
            principal_id,
            AuditAction::Revoke,
            if cancelled > 0 {
                AuditOutcome::Cancelled
            } else {
                AuditOutcome::Allowed
            },
            SafeAuditDetail::GrantRevoked,
        );
        Ok(cancelled)
    }
}

fn action_for_scope(scope: PermissionScope) -> AuditAction {
    match scope {
        PermissionScope::SearchMetadata => AuditAction::Search,
        PermissionScope::ReadScreenshot => AuditAction::ReadScreenshot,
        PermissionScope::ReadConversationContent | PermissionScope::ReadFileContent => {
            AuditAction::ReadContent
        }
        PermissionScope::Restore => AuditAction::RestorePreview,
        PermissionScope::Delete => AuditAction::Delete,
        PermissionScope::Overwrite => AuditAction::Overwrite,
        PermissionScope::Manage => AuditAction::GrantChanged,
    }
}
