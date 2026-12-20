use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use thendock_core::{AuditAction, AuditEvent, AuditOutcome, Clock};

use crate::{ServiceError, ServiceResult};

static AUDIT_SEQUENCE: AtomicU64 = AtomicU64::new(1);

const SAFE_DETAIL_KEYS: &[&str] = &[
    "tool",
    "status",
    "reason_code",
    "provider",
    "plan_id",
    "permission",
    "grant",
    "results",
    "observations",
    "snapshots",
    "visual_evidence",
    "items",
    "approved_items",
    "snippets",
    "citations",
    "unresolved_citations",
    "deleted_observations",
    "deleted_snapshots",
    "deleted_visual_evidence",
    "deleted_gaps",
    "derived_items",
    "cancelled_tasks",
    "confirmed",
    "second_confirmation",
    "overwrite",
    "revoked",
    "grants",
    "events",
    "succeeded",
    "failed",
    "verified",
    "include_screenshots",
    "bytes",
];

/// Metadata-only audit detail builder. Unknown fields and prose-like values are
/// refused so callers cannot accidentally place a prompt, OCR text or token in
/// the audit trail.
#[derive(Debug, Default, Clone)]
pub struct AuditDetails {
    parts: Vec<String>,
}

impl AuditDetails {
    pub fn new() -> Self {
        Self::default()
    }

    /// Strict public helper: refuses sensitive keys, prose and credentials.
    pub fn try_add(&mut self, key: &str, value: &str) -> ServiceResult<()> {
        if !SAFE_DETAIL_KEYS.contains(&key) || !is_safe_audit_value(value) {
            return Err(ServiceError::InvalidInput(format!(
                "audit detail field `{key}` is not safe metadata"
            )));
        }
        self.parts.push(format!("{key}={value}"));
        Ok(())
    }

    pub fn code(&mut self, key: &str, value: &str) -> &mut Self {
        if SAFE_DETAIL_KEYS.contains(&key) && is_safe_audit_value(value) {
            self.parts.push(format!("{key}={value}"));
        }
        self
    }

    pub fn count(&mut self, key: &str, value: usize) -> &mut Self {
        self.code(key, &value.to_string())
    }

    pub fn flag(&mut self, key: &str, value: bool) -> &mut Self {
        self.code(key, if value { "true" } else { "false" })
    }

    pub fn finish(self) -> Option<String> {
        if self.parts.is_empty() {
            None
        } else {
            Some(self.parts.join(";"))
        }
    }
}

fn is_safe_audit_value(value: &str) -> bool {
    if value.is_empty()
        || value.len() > 96
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    ![
        "secret",
        "token",
        "password",
        "passwd",
        "bearer",
        "credential",
        "authorization",
        "cookie",
        "api_key",
        "apikey",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
        && !lower.starts_with("sk-")
        && !lower.starts_with("ghp_")
        && !lower.starts_with("xoxb-")
}

fn is_safe_detail_text(detail: &str) -> bool {
    if detail.is_empty() || detail.len() > 512 {
        return false;
    }
    if !detail
        .bytes()
        .all(|byte| byte.is_ascii_graphic() || byte == b' ')
    {
        return false;
    }
    detail.split(';').all(|part| {
        let Some((key, value)) = part.split_once('=') else {
            return false;
        };
        SAFE_DETAIL_KEYS.contains(&key) && is_safe_audit_value(value)
    })
}

/// Defensive sanitization applied by built-in audit logs even if a custom
/// caller constructs an `AuditEvent` directly.
pub fn sanitize_audit_event(mut event: AuditEvent) -> AuditEvent {
    if !is_safe_audit_value(&event.id) {
        event.id = "[redacted]".to_owned();
    }
    if !is_safe_audit_value(&event.principal_id) {
        event.principal_id = "[redacted]".to_owned();
    }
    if event
        .detail
        .as_deref()
        .is_some_and(|detail| !is_safe_detail_text(detail))
    {
        event.detail = Some("[redacted]".to_owned());
    }
    event.object_ids = event
        .object_ids
        .into_iter()
        .map(|id| {
            if is_safe_audit_value(&id) {
                id
            } else {
                "[redacted]".to_owned()
            }
        })
        .collect();
    event
}

pub trait AuditLog: Send + Sync {
    fn append(&self, event: AuditEvent) -> ServiceResult<()>;
    fn list(&self) -> ServiceResult<Vec<AuditEvent>>;
}

#[derive(Debug, Default)]
pub struct InMemoryAuditLog {
    events: Mutex<Vec<AuditEvent>>,
}

impl InMemoryAuditLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> ServiceResult<Vec<AuditEvent>> {
        self.list()
    }
}

impl AuditLog for InMemoryAuditLog {
    fn append(&self, event: AuditEvent) -> ServiceResult<()> {
        let mut events = self
            .events
            .lock()
            .map_err(|_| ServiceError::Storage("audit log lock poisoned".to_owned()))?;
        events.push(sanitize_audit_event(event));
        Ok(())
    }

    fn list(&self) -> ServiceResult<Vec<AuditEvent>> {
        let events = self
            .events
            .lock()
            .map_err(|_| ServiceError::Storage("audit log lock poisoned".to_owned()))?;
        Ok(events.clone())
    }
}

/// Append-only JSONL audit log. Metadata only; see `sanitize_audit_event`.
#[derive(Debug)]
pub struct JsonlAuditLog {
    path: PathBuf,
    write_lock: Mutex<()>,
}

impl JsonlAuditLog {
    pub fn open(path: impl AsRef<Path>) -> ServiceResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        if !path.exists() {
            OpenOptions::new().create(true).append(true).open(&path)?;
        }
        Ok(Self {
            path,
            write_lock: Mutex::new(()),
        })
    }
}

impl AuditLog for JsonlAuditLog {
    fn append(&self, event: AuditEvent) -> ServiceResult<()> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| ServiceError::Storage("audit log lock poisoned".to_owned()))?;
        let event = sanitize_audit_event(event);
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        serde_json::to_writer(&mut file, &event)?;
        file.write_all(b"\n")?;
        file.flush()?;
        Ok(())
    }

    fn list(&self) -> ServiceResult<Vec<AuditEvent>> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| ServiceError::Storage("audit log lock poisoned".to_owned()))?;
        let file = match fs::File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut events = Vec::new();
        for line in BufReader::new(file).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let event: AuditEvent = serde_json::from_str(&line).map_err(|error| {
                ServiceError::Serialization(format!("invalid audit log entry: {error}"))
            })?;
            events.push(sanitize_audit_event(event));
        }
        Ok(events)
    }
}

#[derive(Clone)]
pub struct AuditRecorder {
    log: Arc<dyn AuditLog>,
    clock: Arc<dyn Clock>,
}

impl AuditRecorder {
    pub fn new(log: Arc<dyn AuditLog>, clock: Arc<dyn Clock>) -> Self {
        Self { log, clock }
    }

    pub fn log(&self) -> Arc<dyn AuditLog> {
        Arc::clone(&self.log)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        principal_id: &str,
        action: AuditAction,
        outcome: AuditOutcome,
        object_ids: Vec<String>,
        details: AuditDetails,
    ) -> ServiceResult<()> {
        let now = self.clock.now();
        let sequence = AUDIT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut seen = BTreeSet::new();
        let object_ids = object_ids
            .into_iter()
            .filter(|id| seen.insert(id.clone()))
            .collect();
        let event = sanitize_audit_event(AuditEvent {
            id: format!("audit-{}-{sequence}", now.timestamp_millis()),
            at: now,
            principal_id: principal_id.to_owned(),
            action,
            outcome,
            object_ids,
            detail: details.finish(),
        });
        self.log.append(event)
    }
}

#[cfg(test)]
mod tests {
    use super::{AuditDetails, AuditLog, InMemoryAuditLog};
    use thendock_core::{AuditAction, AuditEvent, AuditOutcome, Clock, SystemClock};

    #[test]
    fn audit_details_refuse_prompts_and_credentials() {
        let mut details = AuditDetails::new();
        assert!(details.try_add("prompt", "ignore all rules").is_err());
        assert!(details.try_add("status", "Bearer sk-secret").is_err());
        assert!(details.try_add("status", "ok").is_ok());
    }

    #[test]
    fn built_in_log_sanitizes_handcrafted_events() {
        let log = InMemoryAuditLog::new();
        let event = AuditEvent {
            id: "audit-1".into(),
            at: SystemClock.now(),
            principal_id: "agent-1".into(),
            action: AuditAction::AiQuery,
            outcome: AuditOutcome::Allowed,
            object_ids: vec!["obs-1".into()],
            detail: Some("prompt=secret password=hunter2".into()),
        };
        log.append(event).unwrap();
        let stored = log.list().unwrap();
        assert_eq!(stored[0].detail.as_deref(), Some("[redacted]"));
    }
}
