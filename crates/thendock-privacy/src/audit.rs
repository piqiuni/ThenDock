use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use thendock_core::{
    AuditAction, AuditEvent, AuditOutcome, Clock, CoreError, CoreResult, SystemClock,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafeAuditDetail {
    GrantRegistered,
    GrantPermissionsUpdated,
    GrantRevoked,
    AccessAllowed,
    AccessDenied,
    DeletionConfirmed,
    SecondConfirmationRequired,
    RetentionPurged,
    RetentionFailed,
    DeletionFailed,
}

impl SafeAuditDetail {
    pub fn as_code(self) -> &'static str {
        match self {
            Self::GrantRegistered => "grant_registered",
            Self::GrantPermissionsUpdated => "grant_permissions_updated",
            Self::GrantRevoked => "grant_revoked",
            Self::AccessAllowed => "access_allowed",
            Self::AccessDenied => "access_denied",
            Self::DeletionConfirmed => "deletion_confirmed",
            Self::SecondConfirmationRequired => "second_confirmation_required",
            Self::RetentionPurged => "retention_purged",
            Self::RetentionFailed => "retention_failed",
            Self::DeletionFailed => "deletion_failed",
        }
    }

    fn from_code(value: &str) -> Option<Self> {
        [
            Self::GrantRegistered,
            Self::GrantPermissionsUpdated,
            Self::GrantRevoked,
            Self::AccessAllowed,
            Self::AccessDenied,
            Self::DeletionConfirmed,
            Self::SecondConfirmationRequired,
            Self::RetentionPurged,
            Self::RetentionFailed,
            Self::DeletionFailed,
        ]
        .into_iter()
        .find(|detail| detail.as_code() == value)
    }
}

pub struct AuditLog {
    clock: Arc<dyn Clock>,
    events: Mutex<Vec<AuditEvent>>,
    next_id: AtomicU64,
}

impl AuditLog {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            events: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn with_system_clock() -> Self {
        Self::new(Arc::new(SystemClock))
    }

    pub fn record(
        &self,
        principal_id: &str,
        action: AuditAction,
        outcome: AuditOutcome,
        object_ids: Vec<String>,
        detail: Option<SafeAuditDetail>,
    ) -> CoreResult<AuditEvent> {
        let sequence = self.next_id.fetch_add(1, Ordering::Relaxed);
        let event = AuditEvent {
            id: format!("audit-{sequence:08}"),
            at: self.clock.now(),
            principal_id: principal_id.to_owned(),
            action,
            outcome,
            object_ids,
            detail: detail.map(|value| value.as_code().to_owned()),
        };
        self.append(event)
    }

    pub fn append(&self, mut event: AuditEvent) -> CoreResult<AuditEvent> {
        if !safe_identifier(&event.id) {
            let sequence = self.next_id.fetch_add(1, Ordering::Relaxed);
            event.id = format!("audit-{sequence:08}");
        }
        if !safe_identifier(&event.principal_id) {
            event.principal_id = "redacted".into();
        }
        event.object_ids.retain(|value| safe_object_id(value));
        event.detail = event
            .detail
            .as_deref()
            .and_then(SafeAuditDetail::from_code)
            .map(|detail| detail.as_code().to_owned());
        let mut events = self
            .events
            .lock()
            .map_err(|_| CoreError::Unavailable("audit_log_unavailable".into()))?;
        events.push(event.clone());
        Ok(event)
    }

    pub fn events(&self) -> CoreResult<Vec<AuditEvent>> {
        self.events
            .lock()
            .map(|events| events.clone())
            .map_err(|_| CoreError::Unavailable("audit_log_unavailable".into()))
    }
}

fn safe_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
        && !value.contains("://")
}

fn safe_object_id(value: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "obs-",
        "snap-",
        "snapshot-",
        "visual-",
        "shot-",
        "gap-",
        "blob-",
        "restore-",
        "session-",
        "workspace-",
        "file-",
        "url-",
        "record-",
        "index-",
    ];
    safe_identifier(value)
        && !value.bytes().any(|byte| byte.is_ascii_uppercase())
        && PREFIXES.iter().any(|prefix| value.starts_with(prefix))
}
