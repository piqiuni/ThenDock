use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{TimeZone, Utc};
use thendock_agent_adapters::{
    AdapterLoad, AdapterVersion, AgentSession, AgentSessionOpener, AgentSource, AgentSourceAdapter,
    AgentSourceStatus, AuthorizationState, AvailabilityState, SessionEntryState,
    SessionOpenRequest, SessionOpenResult,
};
use thendock_core::{Capabilities, CapabilitySupport, Timestamp, VersionEvidence};

pub fn ts(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> Timestamp {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, 0)
        .single()
        .expect("synthetic UTC timestamp")
}

pub fn ready_status(source: AgentSource, entry: SessionEntryState) -> AgentSourceStatus {
    AgentSourceStatus {
        source,
        authorization: AuthorizationState::Authorized,
        availability: AvailabilityState::Available,
        capabilities: Capabilities {
            record: CapabilitySupport::Supported,
            search: CapabilitySupport::Supported,
            reopen: if entry == SessionEntryState::Supported {
                CapabilitySupport::Supported
            } else {
                CapabilitySupport::ViewOnly
            },
            locate: CapabilitySupport::Partial,
            notes: None,
        },
        session_entry: entry,
        version: AdapterVersion {
            adapter: VersionEvidence {
                kind: "adapter_version".into(),
                value: "test".into(),
                detail: None,
                observed_at: None,
            },
            application: None,
        },
        access_override: None,
        reason: None,
    }
}

#[derive(Clone)]
pub struct FakeAdapter {
    pub status: AgentSourceStatus,
    pub sessions: Vec<AgentSession>,
    pub load_count: Arc<AtomicUsize>,
}

impl FakeAdapter {
    pub fn new(source: AgentSource, entry: SessionEntryState, sessions: Vec<AgentSession>) -> Self {
        Self {
            status: ready_status(source, entry),
            sessions,
            load_count: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl AgentSourceAdapter for FakeAdapter {
    fn source(&self) -> AgentSource {
        self.status.source
    }

    fn describe(&self) -> AgentSourceStatus {
        self.status.clone()
    }

    fn load(&self) -> AdapterLoad {
        self.load_count.fetch_add(1, Ordering::SeqCst);
        AdapterLoad {
            status: self.status.clone(),
            sessions: self.sessions.clone(),
            warnings: Vec::new(),
        }
    }
}

#[derive(Clone)]
pub struct FakeOpener {
    pub supports: bool,
    pub calls: Arc<Mutex<Vec<SessionOpenRequest>>>,
}

impl FakeOpener {
    pub fn supported() -> Self {
        Self {
            supports: true,
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().expect("opener calls lock").len()
    }
}

impl AgentSessionOpener for FakeOpener {
    fn supports(&self, _source: AgentSource, session: &AgentSession) -> bool {
        self.supports && !session.id.trim().is_empty()
    }

    fn open(&self, request: &SessionOpenRequest) -> SessionOpenResult {
        self.calls
            .lock()
            .expect("opener calls lock")
            .push(request.clone());
        SessionOpenResult::Opened
    }
}

pub fn minimal_session(
    source: AgentSource,
    id: &str,
    title: &str,
    prompt: &str,
    reply: &str,
    at: Timestamp,
) -> AgentSession {
    AgentSession {
        id: id.into(),
        source,
        title: Some(title.into()),
        project: Some("synthetic-project".into()),
        cwd: Some("/synthetic/project".into()),
        uri: None,
        started_at: Some(at),
        updated_at: Some(at),
        app_version: Some("1.0-synthetic".into()),
        messages: vec![
            thendock_agent_adapters::AgentMessage {
                id: format!("{id}:prompt"),
                role: thendock_agent_adapters::AgentMessageRole::User,
                text: prompt.into(),
                created_at: Some(at),
            },
            thendock_agent_adapters::AgentMessage {
                id: format!("{id}:reply"),
                role: thendock_agent_adapters::AgentMessageRole::Assistant,
                text: reply.into(),
                created_at: Some(at),
            },
        ],
        tool_events: Vec::new(),
        task_progress: Vec::new(),
        files: Vec::new(),
        git_evidence: Vec::new(),
    }
}
