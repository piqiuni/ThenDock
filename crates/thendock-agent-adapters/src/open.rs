use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use thendock_core::Timestamp;

use crate::{
    AgentSession, AgentSource, AgentSourceStatus, AgentSourceStatusProvider, SessionEntryState,
    SourceAccessState,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentOpenPreview {
    pub id: String,
    pub source: AgentSource,
    pub session_id: String,
    pub session_entry: SessionEntryState,
    pub can_open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub action: String,
    pub will_resend_prompt: bool,
    pub will_run_tools: bool,
    pub will_switch_branch: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionOpenRequest {
    pub source: AgentSource,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfirmedSessionOpen {
    pub preview_id: String,
    pub source: AgentSource,
    pub session_id: String,
    pub confirmed_at: Timestamp,
    pub explicit: bool,
}

impl ConfirmedSessionOpen {
    pub fn confirm(preview: &AgentOpenPreview, confirmed_at: Timestamp) -> Self {
        Self {
            preview_id: preview.id.clone(),
            source: preview.source,
            session_id: preview.session_id.clone(),
            confirmed_at,
            explicit: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionOpenResult {
    Opened,
    Denied,
    Unsupported,
    Unavailable,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionOpenReceipt {
    pub preview_id: String,
    pub source: Option<AgentSource>,
    pub session_id: Option<String>,
    pub result: SessionOpenResult,
    pub message: String,
    pub existing_session_only: bool,
    pub sent_prompt: bool,
    pub ran_tools: bool,
    pub switched_branch: bool,
}

pub trait AgentSessionOpener: Send + Sync {
    fn supports(&self, source: AgentSource, session: &AgentSession) -> bool;
    fn open(&self, request: &SessionOpenRequest) -> SessionOpenResult;
}

#[derive(Clone)]
struct PendingOpen {
    preview: AgentOpenPreview,
    session: AgentSession,
}

pub struct SessionOpenGate {
    opener: Arc<dyn AgentSessionOpener>,
    status_source: Option<Arc<dyn AgentSourceStatusProvider>>,
    previews: Mutex<HashMap<String, PendingOpen>>,
    sequence: AtomicU64,
}

impl SessionOpenGate {
    pub fn new(opener: Arc<dyn AgentSessionOpener>) -> Self {
        Self::with_optional_status_source(opener, None)
    }

    pub fn with_status_source(
        opener: Arc<dyn AgentSessionOpener>,
        status_source: Arc<dyn AgentSourceStatusProvider>,
    ) -> Self {
        Self::with_optional_status_source(opener, Some(status_source))
    }

    fn with_optional_status_source(
        opener: Arc<dyn AgentSessionOpener>,
        status_source: Option<Arc<dyn AgentSourceStatusProvider>>,
    ) -> Self {
        Self {
            opener,
            status_source,
            previews: Mutex::new(HashMap::new()),
            sequence: AtomicU64::new(0),
        }
    }

    pub fn preview(&self, session: &AgentSession, status: &AgentSourceStatus) -> AgentOpenPreview {
        let access = status.access_state();
        let mut reason = None;
        if status.source != session.source {
            reason = Some("source status does not match the session".into());
        } else if !matches!(
            access,
            SourceAccessState::Ready | SourceAccessState::Degraded
        ) {
            reason = Some(format!("source access is {}", access_name(access)));
        } else if status.session_entry != SessionEntryState::Supported {
            reason = Some(match status.session_entry {
                SessionEntryState::ViewOnly => {
                    "this source exposes view-only history without a live session entry".into()
                }
                SessionEntryState::Unavailable => {
                    "this source has no available session entry".into()
                }
                SessionEntryState::Unknown => {
                    "session entry availability is unknown; no entry was guessed".into()
                }
                SessionEntryState::Supported => unreachable!(),
            });
        } else if session.id.trim().is_empty() {
            reason = Some("session identifier is empty".into());
        } else if session
            .app_version
            .as_deref()
            .map_or(true, |version| version.trim().is_empty())
        {
            reason = Some("application version is unknown; reopen is disabled".into());
        } else if !self.opener.supports(session.source, session) {
            reason = Some("no verified opener supports this session entry".into());
        }
        let can_open = reason.is_none();
        let id = format!(
            "agent-open-preview-{}",
            self.sequence.fetch_add(1, Ordering::Relaxed) + 1
        );
        let action = if can_open {
            format!(
                "Open the existing {} session only; do not resend prompts, run tools, or switch branches",
                session.source.display_name()
            )
        } else {
            "View saved metadata only".into()
        };
        let preview = AgentOpenPreview {
            id,
            source: session.source,
            session_id: session.id.clone(),
            session_entry: status.session_entry,
            can_open,
            uri: session.uri.clone(),
            reason,
            action,
            will_resend_prompt: false,
            will_run_tools: false,
            will_switch_branch: false,
        };
        self.previews.lock().expect("preview lock poisoned").insert(
            preview.id.clone(),
            PendingOpen {
                preview: preview.clone(),
                session: session.clone(),
            },
        );
        preview
    }

    pub fn preview_for(&self, preview_id: &str) -> Option<AgentOpenPreview> {
        self.previews
            .lock()
            .expect("preview lock poisoned")
            .get(preview_id)
            .map(|pending| pending.preview.clone())
    }

    /// Drops every pending preview for one source so disabled or revoked
    /// sources do not leave reopen work queued.
    pub fn invalidate_source(&self, source: AgentSource) -> usize {
        let mut previews = self.previews.lock().expect("preview lock poisoned");
        let before = previews.len();
        previews.retain(|_, pending| pending.preview.source != source);
        before - previews.len()
    }

    pub fn forget_preview(&self, preview_id: &str) -> bool {
        self.previews
            .lock()
            .expect("preview lock poisoned")
            .remove(preview_id)
            .is_some()
    }

    pub fn open(
        &self,
        request: &SessionOpenRequest,
        confirmation: &ConfirmedSessionOpen,
    ) -> SessionOpenReceipt {
        if !confirmation.explicit {
            return open_receipt(
                confirmation,
                SessionOpenResult::Denied,
                "opening requires explicit confirmation",
            );
        }
        if confirmation.source != request.source || confirmation.session_id != request.session_id {
            return open_receipt(
                confirmation,
                SessionOpenResult::Denied,
                "confirmation does not match the requested session",
            );
        }
        let pending = self
            .previews
            .lock()
            .expect("preview lock poisoned")
            .get(&confirmation.preview_id)
            .cloned();
        let Some(pending) = pending else {
            return open_receipt(
                confirmation,
                SessionOpenResult::Denied,
                "preview is missing or was already consumed",
            );
        };
        let preview = &pending.preview;
        if preview.source != request.source
            || preview.session_id != request.session_id
            || preview.uri != request.uri
        {
            return open_receipt(
                confirmation,
                SessionOpenResult::Denied,
                "request does not match the confirmed preview",
            );
        }
        let consumed = self
            .previews
            .lock()
            .expect("preview lock poisoned")
            .remove(&preview.id);
        if consumed.is_none() {
            return open_receipt(
                confirmation,
                SessionOpenResult::Denied,
                "preview is missing or was already consumed",
            );
        }
        if !preview.can_open {
            return open_receipt(
                confirmation,
                SessionOpenResult::Unsupported,
                preview
                    .reason
                    .as_deref()
                    .unwrap_or("session entry is not supported"),
            );
        }
        if let Some(status_source) = &self.status_source {
            let Some(status) = status_source.current_status(preview.source) else {
                return open_receipt(
                    confirmation,
                    SessionOpenResult::Unavailable,
                    "source status is unavailable before opening",
                );
            };
            let (result, message) = revalidation_failure(&status, preview.source);
            if let Some(result) = result {
                return open_receipt(confirmation, result, message);
            }
            if !self.opener.supports(preview.source, &pending.session) {
                return open_receipt(
                    confirmation,
                    SessionOpenResult::Unsupported,
                    "no verified opener supports this session entry",
                );
            }
        }
        let result = self.opener.open(request);
        let message = match result {
            SessionOpenResult::Opened => "existing session opened without prompt or tool replay",
            SessionOpenResult::Denied => "opener denied the request",
            SessionOpenResult::Unsupported => "opener does not support this session entry",
            SessionOpenResult::Unavailable => "session entry is currently unavailable",
            SessionOpenResult::Failed => "opener failed",
            SessionOpenResult::Unknown => "opener result is unknown; verify before retrying",
        };
        SessionOpenReceipt {
            preview_id: preview.id.clone(),
            source: Some(request.source),
            session_id: Some(request.session_id.clone()),
            result,
            message: message.into(),
            existing_session_only: result == SessionOpenResult::Opened,
            sent_prompt: false,
            ran_tools: false,
            switched_branch: false,
        }
    }
}

fn revalidation_failure(
    status: &AgentSourceStatus,
    expected_source: AgentSource,
) -> (Option<SessionOpenResult>, &'static str) {
    if status.source != expected_source {
        return (
            Some(SessionOpenResult::Unavailable),
            "source identity changed before opening",
        );
    }
    match status.access_state() {
        SourceAccessState::Ready | SourceAccessState::Degraded => {}
        SourceAccessState::Revoked
        | SourceAccessState::Disabled
        | SourceAccessState::Deleted
        | SourceAccessState::Unauthorized => {
            return (
                Some(SessionOpenResult::Denied),
                "source access was withdrawn before opening",
            );
        }
        SourceAccessState::Unsupported => {
            return (
                Some(SessionOpenResult::Unsupported),
                "source session entry is unsupported",
            );
        }
        SourceAccessState::NotConfigured
        | SourceAccessState::Unavailable
        | SourceAccessState::Unknown => {
            return (
                Some(SessionOpenResult::Unavailable),
                "source access or identity could not be verified before opening",
            );
        }
    }
    match status.session_entry {
        SessionEntryState::Supported => (None, ""),
        SessionEntryState::ViewOnly => (
            Some(SessionOpenResult::Denied),
            "source was downgraded to view-only before opening",
        ),
        SessionEntryState::Unavailable | SessionEntryState::Unknown => (
            Some(SessionOpenResult::Unavailable),
            "session entry could not be verified before opening",
        ),
    }
}

fn open_receipt(
    confirmation: &ConfirmedSessionOpen,
    result: SessionOpenResult,
    message: &str,
) -> SessionOpenReceipt {
    SessionOpenReceipt {
        preview_id: confirmation.preview_id.clone(),
        source: Some(confirmation.source),
        session_id: Some(confirmation.session_id.clone()),
        result,
        message: message.into(),
        existing_session_only: false,
        sent_prompt: false,
        ran_tools: false,
        switched_branch: false,
    }
}

fn access_name(access: SourceAccessState) -> &'static str {
    match access {
        SourceAccessState::Ready => "ready",
        SourceAccessState::Degraded => "degraded",
        SourceAccessState::Disabled => "disabled",
        SourceAccessState::Revoked => "revoked",
        SourceAccessState::Deleted => "deleted",
        SourceAccessState::NotConfigured => "not configured",
        SourceAccessState::Unauthorized => "unauthorized",
        SourceAccessState::Unavailable => "unavailable",
        SourceAccessState::Unsupported => "unsupported",
        SourceAccessState::Unknown => "unknown",
    }
}
