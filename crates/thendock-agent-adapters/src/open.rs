use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use thendock_core::Timestamp;

use crate::{AgentSession, AgentSource, AgentSourceStatus, SessionEntryState, SourceAccessState};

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

pub struct SessionOpenGate {
    opener: Arc<dyn AgentSessionOpener>,
    previews: Mutex<HashMap<String, AgentOpenPreview>>,
    sequence: AtomicU64,
}

impl SessionOpenGate {
    pub fn new(opener: Arc<dyn AgentSessionOpener>) -> Self {
        Self {
            opener,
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
        self.previews
            .lock()
            .expect("preview lock poisoned")
            .insert(preview.id.clone(), preview.clone());
        preview
    }

    pub fn preview_for(&self, preview_id: &str) -> Option<AgentOpenPreview> {
        self.previews
            .lock()
            .expect("preview lock poisoned")
            .get(preview_id)
            .cloned()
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
        let preview = self
            .previews
            .lock()
            .expect("preview lock poisoned")
            .get(&confirmation.preview_id)
            .cloned();
        let Some(preview) = preview else {
            return open_receipt(
                confirmation,
                SessionOpenResult::Denied,
                "preview is missing or was already consumed",
            );
        };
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
            preview_id: preview.id,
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
