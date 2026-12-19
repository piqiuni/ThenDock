use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::Duration;
use serde::{Deserialize, Serialize};
use thendock_core::{
    AuditAction, AuditOutcome, Clock, ContextStore, CoreError, CoreResult, DeleteFilter,
    DeleteReport, RetentionPolicy, SystemClock, Timestamp,
};

use crate::audit::{AuditLog, SafeAuditDetail};
use crate::fsutil::random_id;
use crate::grants::PendingTasks;

const MAX_RETENTION_DAYS: u32 = 3650;
const CONFIRMATION_TTL_MINUTES: i64 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteConfirmation {
    pub token: String,
    pub filter: DeleteFilter,
    pub issued_at: Timestamp,
    pub expires_at: Timestamp,
}

impl AsRef<str> for DeleteConfirmation {
    fn as_ref(&self) -> &str {
        &self.token
    }
}

struct IssuedConfirmation {
    filter: DeleteFilter,
    expires_at: Timestamp,
}

pub struct LifecycleService {
    store: Arc<dyn ContextStore>,
    pending: Arc<dyn PendingTasks>,
    clock: Arc<dyn Clock>,
    audit: Arc<AuditLog>,
    retention: Mutex<RetentionPolicy>,
    confirmations: Mutex<HashMap<String, IssuedConfirmation>>,
    mutations: Mutex<()>,
}

impl LifecycleService {
    pub fn new(
        store: Arc<dyn ContextStore>,
        pending: Arc<dyn PendingTasks>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            pending,
            audit: Arc::new(AuditLog::new(clock.clone())),
            clock,
            retention: Mutex::new(RetentionPolicy::default()),
            confirmations: Mutex::new(HashMap::new()),
            mutations: Mutex::new(()),
        }
    }

    pub fn with_system_clock(store: Arc<dyn ContextStore>, pending: Arc<dyn PendingTasks>) -> Self {
        Self::new(store, pending, Arc::new(SystemClock))
    }

    pub fn with_audit(mut self, audit: Arc<AuditLog>) -> Self {
        self.audit = audit;
        self
    }

    pub fn with_retention(self, policy: RetentionPolicy) -> CoreResult<Self> {
        validate_retention(policy)?;
        *self
            .retention
            .lock()
            .map_err(|_| CoreError::Unavailable("retention_policy_unavailable".into()))? = policy;
        Ok(self)
    }

    pub fn audit(&self) -> Arc<AuditLog> {
        self.audit.clone()
    }

    pub fn retention_policy(&self) -> CoreResult<RetentionPolicy> {
        self.retention
            .lock()
            .map(|policy| *policy)
            .map_err(|_| CoreError::Unavailable("retention_policy_unavailable".into()))
    }

    pub fn set_retention_days(&self, days: u32) -> CoreResult<RetentionPolicy> {
        let policy = RetentionPolicy { days };
        validate_retention(policy)?;
        let mut slot = self
            .retention
            .lock()
            .map_err(|_| CoreError::Unavailable("retention_policy_unavailable".into()))?;
        *slot = policy;
        Ok(policy)
    }

    pub fn prepare_delete(&self, filter: &DeleteFilter) -> CoreResult<DeleteConfirmation> {
        validate_delete_filter(filter)?;
        let now = self.clock.now();
        let expires_at = now
            .checked_add_signed(Duration::minutes(CONFIRMATION_TTL_MINUTES))
            .ok_or_else(|| CoreError::InvalidInput("confirmation_time_overflow".into()))?;
        let token = random_id(16)?;
        let mut confirmations = self
            .confirmations
            .lock()
            .map_err(|_| CoreError::Unavailable("confirmation_store_unavailable".into()))?;
        confirmations.retain(|_, issued| issued.expires_at > now);
        confirmations.insert(
            token.clone(),
            IssuedConfirmation {
                filter: filter.clone(),
                expires_at,
            },
        );
        Ok(DeleteConfirmation {
            token,
            filter: filter.clone(),
            issued_at: now,
            expires_at,
        })
    }

    pub fn delete<C: AsRef<str>>(
        &self,
        filter: &DeleteFilter,
        confirmation: C,
        second_confirmation: bool,
    ) -> CoreResult<DeleteReport> {
        validate_delete_filter(filter)?;
        let token = confirmation.as_ref();
        let _mutation = self
            .mutations
            .lock()
            .map_err(|_| CoreError::Unavailable("lifecycle_mutation_unavailable".into()))?;
        let now = self.clock.now();
        {
            let mut confirmations = self
                .confirmations
                .lock()
                .map_err(|_| CoreError::Unavailable("confirmation_store_unavailable".into()))?;
            let valid = confirmations
                .get(token)
                .is_some_and(|issued| issued.filter == *filter && issued.expires_at > now);
            if !valid {
                confirmations.retain(|_, issued| issued.expires_at > now);
                return Err(CoreError::PermissionDenied(
                    "invalid_or_expired_confirmation".into(),
                ));
            }
        }
        if !second_confirmation {
            let _ = self.audit.record(
                "local-user",
                AuditAction::Delete,
                AuditOutcome::Denied,
                Vec::new(),
                Some(SafeAuditDetail::SecondConfirmationRequired),
            );
            return Err(CoreError::PermissionDenied(
                "second_confirmation_required".into(),
            ));
        }
        let consumed = {
            let mut confirmations = self
                .confirmations
                .lock()
                .map_err(|_| CoreError::Unavailable("confirmation_store_unavailable".into()))?;
            confirmations.remove(token)
        };
        if consumed.is_none() {
            return Err(CoreError::PermissionDenied(
                "invalid_or_expired_confirmation".into(),
            ));
        }
        let cancelled = self.pending.cancel_matching(filter);
        match self.store.delete(filter) {
            Ok(mut report) => {
                report.cancelled_tasks += cancelled;
                let _ = self.audit.record(
                    "local-user",
                    AuditAction::Delete,
                    AuditOutcome::Allowed,
                    Vec::new(),
                    Some(SafeAuditDetail::DeletionConfirmed),
                );
                Ok(report)
            }
            Err(error) => {
                let _ = self.audit.record(
                    "local-user",
                    AuditAction::Delete,
                    AuditOutcome::Failed,
                    Vec::new(),
                    Some(SafeAuditDetail::DeletionFailed),
                );
                Err(error)
            }
        }
    }

    pub fn purge_expired(&self, now: Timestamp) -> CoreResult<DeleteReport> {
        let policy = self.retention_policy()?;
        let cutoff = now
            .checked_sub_signed(Duration::days(i64::from(policy.days)))
            .ok_or_else(|| CoreError::InvalidInput("retention_cutoff_overflow".into()))?;
        let filter = DeleteFilter {
            to: Some(cutoff),
            ..DeleteFilter::default()
        };
        let _mutation = self
            .mutations
            .lock()
            .map_err(|_| CoreError::Unavailable("lifecycle_mutation_unavailable".into()))?;
        let cancelled = self.pending.cancel_matching(&filter);
        match self.store.delete(&filter) {
            Ok(mut report) => {
                report.cancelled_tasks += cancelled;
                let _ = self.audit.record(
                    "system:retention",
                    AuditAction::Delete,
                    AuditOutcome::Allowed,
                    Vec::new(),
                    Some(SafeAuditDetail::RetentionPurged),
                );
                Ok(report)
            }
            Err(error) => {
                let _ = self.audit.record(
                    "system:retention",
                    AuditAction::Delete,
                    AuditOutcome::Failed,
                    Vec::new(),
                    Some(SafeAuditDetail::RetentionFailed),
                );
                Err(error)
            }
        }
    }
}

fn validate_retention(policy: RetentionPolicy) -> CoreResult<()> {
    if (1..=MAX_RETENTION_DAYS).contains(&policy.days) {
        Ok(())
    } else {
        Err(CoreError::InvalidInput(
            "retention_days_out_of_range".into(),
        ))
    }
}

pub fn validate_delete_filter(filter: &DeleteFilter) -> CoreResult<()> {
    let empty = filter.from.is_none()
        && filter.to.is_none()
        && filter.app.is_none()
        && filter.website.is_none()
        && filter.device_id.is_none();
    if empty {
        return Err(CoreError::InvalidInput("empty_delete_filter".into()));
    }
    if filter
        .from
        .zip(filter.to)
        .is_some_and(|(from, to)| from > to)
    {
        return Err(CoreError::InvalidInput("invalid_delete_time_range".into()));
    }
    if [
        filter.app.as_deref(),
        filter.website.as_deref(),
        filter.device_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|value| value.trim().is_empty())
    {
        return Err(CoreError::InvalidInput("empty_delete_filter_value".into()));
    }
    Ok(())
}
