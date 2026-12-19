use serde::{Deserialize, Serialize};
use thendock_core::{Capabilities, CapabilitySupport, VersionEvidence};

use crate::{AgentSession, AgentSource};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthorizationState {
    Authorized,
    NotAuthorized,
    Revoked,
    NotConfigured,
    Unavailable,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AvailabilityState {
    Available,
    Degraded,
    Unavailable,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionEntryState {
    Supported,
    ViewOnly,
    Unavailable,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceAccessState {
    Ready,
    Degraded,
    Disabled,
    Revoked,
    Deleted,
    NotConfigured,
    Unauthorized,
    Unavailable,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdapterVersion {
    pub adapter: VersionEvidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application: Option<VersionEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentSourceStatus {
    pub source: AgentSource,
    pub authorization: AuthorizationState,
    pub availability: AvailabilityState,
    pub capabilities: Capabilities,
    pub session_entry: SessionEntryState,
    pub version: AdapterVersion,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_override: Option<SourceAccessState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl AgentSourceStatus {
    pub fn unknown(source: AgentSource, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        let mut capabilities = Capabilities::unknown();
        capabilities.notes = Some(reason.clone());
        Self {
            source,
            authorization: AuthorizationState::Unknown,
            availability: AvailabilityState::Unknown,
            capabilities,
            session_entry: SessionEntryState::Unknown,
            version: adapter_version(source, None),
            access_override: None,
            reason: Some(reason),
        }
    }

    pub fn access_state(&self) -> SourceAccessState {
        if let Some(access) = self.access_override {
            return access;
        }
        match self.authorization {
            AuthorizationState::NotConfigured => SourceAccessState::NotConfigured,
            AuthorizationState::NotAuthorized => SourceAccessState::Unauthorized,
            AuthorizationState::Revoked => SourceAccessState::Revoked,
            AuthorizationState::Unavailable => SourceAccessState::Unavailable,
            AuthorizationState::Unknown => SourceAccessState::Unknown,
            AuthorizationState::Authorized => match self.availability {
                AvailabilityState::Available => SourceAccessState::Ready,
                AvailabilityState::Degraded => SourceAccessState::Degraded,
                AvailabilityState::Unavailable => SourceAccessState::Unavailable,
                AvailabilityState::Unsupported => SourceAccessState::Unsupported,
                AvailabilityState::Unknown => SourceAccessState::Unknown,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapabilityMatrixEntry {
    pub source: AgentSource,
    pub enabled: bool,
    pub access: SourceAccessState,
    pub capabilities: Capabilities,
    pub session_entry: SessionEntryState,
    pub adapter_version: VersionEvidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_version: Option<VersionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AdapterWarningCode {
    UnreadableEntry,
    FileTooLarge,
    InvalidEncoding,
    InvalidJson,
    InvalidRecord,
    MissingSessionId,
    DuplicateSession,
    UnknownSchema,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdapterWarning {
    pub code: AdapterWarningCode,
    pub occurrences: usize,
}

#[derive(Debug, Clone)]
pub struct AdapterLoad {
    pub status: AgentSourceStatus,
    pub sessions: Vec<AgentSession>,
    pub warnings: Vec<AdapterWarning>,
}

pub(crate) fn adapter_version_evidence(source: AgentSource) -> VersionEvidence {
    VersionEvidence {
        kind: "adapter_version".into(),
        value: env!("CARGO_PKG_VERSION").into(),
        detail: Some(format!(
            "thendock-agent-adapters {} adapter",
            source.adapter_id()
        )),
        observed_at: None,
    }
}

pub(crate) fn adapter_version(source: AgentSource, application: Option<&str>) -> AdapterVersion {
    AdapterVersion {
        adapter: adapter_version_evidence(source),
        application: application.map(|value| VersionEvidence {
            kind: "app_version".into(),
            value: value.into(),
            detail: Some("explicit configuration or authorized session metadata".into()),
            observed_at: None,
        }),
    }
}

pub(crate) fn local_capabilities(
    reopen: CapabilitySupport,
    notes: impl Into<String>,
) -> Capabilities {
    Capabilities {
        record: CapabilitySupport::Supported,
        search: CapabilitySupport::Supported,
        reopen,
        locate: CapabilitySupport::Partial,
        notes: Some(notes.into()),
    }
}

pub(crate) fn degraded_capabilities(reopen: CapabilitySupport) -> Capabilities {
    Capabilities {
        record: CapabilitySupport::Partial,
        search: CapabilitySupport::Partial,
        reopen,
        locate: CapabilitySupport::Partial,
        notes: Some("some authorized history records were skipped safely".into()),
    }
}

pub(crate) fn aggregate_warnings(
    warnings: impl IntoIterator<Item = AdapterWarningCode>,
) -> Vec<AdapterWarning> {
    let mut counts = std::collections::BTreeMap::<String, (AdapterWarningCode, usize)>::new();
    for code in warnings {
        let entry = counts.entry(format!("{code:?}")).or_insert((code, 0));
        entry.1 += 1;
    }
    counts
        .into_values()
        .map(|(code, occurrences)| AdapterWarning { code, occurrences })
        .collect()
}
