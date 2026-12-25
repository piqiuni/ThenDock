use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thendock_core::{AgentGrant, Capabilities, CoreError, CoreResult, Observation, Timestamp};

use crate::{
    observation::session_observation, AdapterLoad, AdapterWarning, AgentQueryResult,
    AgentQueryService, AgentSearchQuery, AgentSession, AgentSource, AgentSourceStatus,
    AuthorizationState, AvailabilityState, CapabilityMatrixEntry, SessionEntryState,
    SourceAccessState,
};

pub trait AgentSourceAdapter: Send + Sync {
    fn source(&self) -> AgentSource;
    fn describe(&self) -> AgentSourceStatus;
    fn load(&self) -> AdapterLoad;
}

pub trait AgentSourceStatusProvider: Send + Sync {
    fn current_status(&self, source: AgentSource) -> Option<AgentSourceStatus>;
}

impl AgentSourceStatusProvider for std::sync::Mutex<AgentSourceRegistry> {
    fn current_status(&self, source: AgentSource) -> Option<AgentSourceStatus> {
        self.lock().ok()?.source_status(source)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeleteConfirmation {
    pub source: AgentSource,
    pub confirmed: bool,
    pub second_confirmation: bool,
}

impl DeleteConfirmation {
    pub fn new(source: AgentSource) -> Self {
        Self {
            source,
            confirmed: false,
            second_confirmation: false,
        }
    }

    pub fn confirm(mut self) -> Self {
        self.confirmed = true;
        self
    }

    pub fn second_confirm(mut self) -> Self {
        self.second_confirmation = true;
        self
    }

    pub fn is_fully_confirmed(&self) -> bool {
        self.confirmed && self.second_confirmation
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceQueryReport {
    pub source: AgentSource,
    pub enabled: bool,
    pub requested: bool,
    pub access: SourceAccessState,
    pub matched_sessions: usize,
    pub match_count: usize,
    pub content_restricted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceRefreshEntry {
    pub source: AgentSource,
    pub access: SourceAccessState,
    pub sessions: usize,
    #[serde(default)]
    pub warnings: Vec<AdapterWarning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RefreshReport {
    pub entries: Vec<SourceRefreshEntry>,
}

pub struct AgentSourceRegistry {
    adapters: BTreeMap<AgentSource, Arc<dyn AgentSourceAdapter>>,
    enabled: BTreeMap<AgentSource, bool>,
    revoked: BTreeSet<AgentSource>,
    deleted: BTreeSet<AgentSource>,
    statuses: BTreeMap<AgentSource, AgentSourceStatus>,
    sessions: BTreeMap<AgentSource, Vec<AgentSession>>,
}

impl Default for AgentSourceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentSourceRegistry {
    pub fn new() -> Self {
        Self {
            adapters: BTreeMap::new(),
            enabled: BTreeMap::new(),
            revoked: BTreeSet::new(),
            deleted: BTreeSet::new(),
            statuses: BTreeMap::new(),
            sessions: BTreeMap::new(),
        }
    }

    pub fn with_adapter(mut self, adapter: impl AgentSourceAdapter + 'static) -> Self {
        self.register(adapter);
        self
    }

    pub fn register(&mut self, adapter: impl AgentSourceAdapter + 'static) {
        let source = adapter.source();
        let described = adapter.describe();
        self.adapters.insert(source, Arc::new(adapter));
        self.enabled.entry(source).or_insert(true);
        self.statuses.insert(source, described);
        self.sessions.entry(source).or_default().clear();
    }

    pub fn sources(&self) -> Vec<AgentSource> {
        self.adapters.keys().copied().collect()
    }

    pub fn is_enabled(&self, source: AgentSource) -> bool {
        self.enabled.get(&source).copied().unwrap_or(false)
    }

    pub fn is_revoked(&self, source: AgentSource) -> bool {
        self.revoked.contains(&source)
    }

    pub fn is_deleted(&self, source: AgentSource) -> bool {
        self.deleted.contains(&source)
    }

    pub fn set_enabled(&mut self, source: AgentSource, enabled: bool) -> CoreResult<()> {
        self.require_source(source)?;
        self.enabled.insert(source, enabled);
        if !enabled {
            self.sessions.entry(source).or_default().clear();
        }
        self.refresh_status_cache(source);
        Ok(())
    }

    pub fn disable_source(&mut self, source: AgentSource) -> CoreResult<()> {
        self.set_enabled(source, false)
    }

    pub fn enable_source(&mut self, source: AgentSource) -> CoreResult<()> {
        self.set_enabled(source, true)
    }

    pub fn revoke_source(&mut self, source: AgentSource) -> CoreResult<()> {
        self.require_source(source)?;
        self.revoked.insert(source);
        self.sessions.entry(source).or_default().clear();
        self.refresh_status_cache(source);
        Ok(())
    }

    pub fn clear_revocation(&mut self, source: AgentSource) -> CoreResult<()> {
        self.require_source(source)?;
        self.revoked.remove(&source);
        self.refresh_status_cache(source);
        Ok(())
    }

    pub fn clear_deleted(&mut self, source: AgentSource) -> CoreResult<()> {
        self.require_source(source)?;
        self.deleted.remove(&source);
        self.refresh_status_cache(source);
        Ok(())
    }

    pub fn delete_confirmed(&mut self, confirmation: &DeleteConfirmation) -> CoreResult<usize> {
        self.require_source(confirmation.source)?;
        if !confirmation.is_fully_confirmed() {
            return Err(CoreError::PermissionDenied(
                "deleting cached agent history requires explicit and second confirmation".into(),
            ));
        }
        let removed = self.sessions.entry(confirmation.source).or_default().len();
        self.sessions
            .entry(confirmation.source)
            .or_default()
            .clear();
        self.deleted.insert(confirmation.source);
        self.refresh_status_cache(confirmation.source);
        Ok(removed)
    }

    fn require_source(&self, source: AgentSource) -> CoreResult<()> {
        self.adapters
            .contains_key(&source)
            .then_some(())
            .ok_or_else(|| CoreError::NotFound(format!("agent source {source} is not registered")))
    }

    fn effective_status(
        &self,
        source: AgentSource,
        mut status: AgentSourceStatus,
    ) -> AgentSourceStatus {
        if self.revoked.contains(&source) {
            status.authorization = AuthorizationState::Revoked;
            status.availability = AvailabilityState::Unavailable;
            status.capabilities = Capabilities::unknown();
            status.session_entry = SessionEntryState::Unknown;
            status.access_override = Some(SourceAccessState::Revoked);
            status.reason = Some("source authorization was revoked".into());
        } else if !self.is_enabled(source) {
            status.availability = AvailabilityState::Unavailable;
            status.capabilities = Capabilities::unknown();
            status.session_entry = SessionEntryState::Unknown;
            status.access_override = Some(SourceAccessState::Disabled);
            status.reason = Some("source is disabled".into());
        } else if self.deleted.contains(&source) {
            status.availability = AvailabilityState::Unavailable;
            status.capabilities = Capabilities::unknown();
            status.session_entry = SessionEntryState::Unknown;
            status.access_override = Some(SourceAccessState::Deleted);
            status.reason = Some("cached sessions for this source were deleted".into());
        }
        status
    }

    fn refresh_status_cache(&mut self, source: AgentSource) {
        let base = self.adapters.get(&source).map(|adapter| adapter.describe());
        if let Some(status) = base {
            let effective = self.effective_status(source, status);
            self.statuses.insert(source, effective);
        }
    }

    pub fn source_status(&self, source: AgentSource) -> Option<AgentSourceStatus> {
        if let Some(status) = self.statuses.get(&source) {
            return Some(status.clone());
        }
        self.adapters
            .get(&source)
            .map(|adapter| self.effective_status(source, adapter.describe()))
    }

    pub fn capability_matrix(&self) -> Vec<CapabilityMatrixEntry> {
        self.sources()
            .into_iter()
            .filter_map(|source| {
                let status = self.source_status(source)?;
                Some(CapabilityMatrixEntry {
                    source,
                    enabled: self.is_enabled(source),
                    access: status.access_state(),
                    capabilities: status.capabilities.clone(),
                    session_entry: status.session_entry,
                    adapter_version: status.version.adapter.clone(),
                    application_version: status.version.application.clone(),
                    reason: status.reason.clone(),
                })
            })
            .collect()
    }

    pub fn refresh(&mut self) -> RefreshReport {
        let sources = self.sources();
        let mut entries = Vec::with_capacity(sources.len());
        for source in sources {
            let base = self
                .adapters
                .get(&source)
                .expect("source came from adapter map")
                .describe();
            let status = self.effective_status(source, base);
            if !matches!(
                status.access_state(),
                SourceAccessState::Ready | SourceAccessState::Degraded
            ) {
                self.statuses.insert(source, status.clone());
                self.sessions.entry(source).or_default().clear();
                entries.push(SourceRefreshEntry {
                    source,
                    access: status.access_state(),
                    sessions: 0,
                    warnings: Vec::new(),
                    reason: status.reason.clone(),
                });
                continue;
            }
            let load = self
                .adapters
                .get(&source)
                .expect("source came from adapter map")
                .load();
            let status = self.effective_status(source, load.status.clone());
            let usable = matches!(
                status.access_state(),
                SourceAccessState::Ready | SourceAccessState::Degraded
            );
            let session_count = if usable { load.sessions.len() } else { 0 };
            self.statuses.insert(source, status);
            self.sessions
                .insert(source, if usable { load.sessions } else { Vec::new() });
            entries.push(SourceRefreshEntry {
                source,
                access: self
                    .statuses
                    .get(&source)
                    .map(|item| item.access_state())
                    .unwrap_or(SourceAccessState::Unknown),
                sessions: session_count,
                warnings: load.warnings,
                reason: self
                    .statuses
                    .get(&source)
                    .and_then(|item| item.reason.clone()),
            });
        }
        RefreshReport { entries }
    }

    pub fn sessions_for(&self, source: AgentSource) -> &[AgentSession] {
        self.sessions.get(&source).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn all_sessions(&self) -> Vec<&AgentSession> {
        self.sources()
            .into_iter()
            .filter_map(|source| self.sessions.get(&source))
            .flatten()
            .collect()
    }

    pub fn observations(&self, device_id: &str, recorded_at: Timestamp) -> Vec<Observation> {
        let mut observations = Vec::new();
        for source in self.sources() {
            let Some(status) = self.source_status(source) else {
                continue;
            };
            for session in self.sessions_for(source) {
                if let Some(observation) =
                    session_observation(session, &status, device_id, recorded_at)
                {
                    observations.push(observation);
                }
            }
        }
        observations
    }

    pub fn query(
        &self,
        query: &AgentSearchQuery,
        grant: &AgentGrant,
        now: Timestamp,
    ) -> AgentQueryResult {
        let mut conversations = Vec::new();
        for source in self.sources() {
            let Some(status) = self.source_status(source) else {
                continue;
            };
            if !matches!(
                status.access_state(),
                SourceAccessState::Ready | SourceAccessState::Degraded
            ) {
                continue;
            }
            for session in self.sessions_for(source) {
                conversations.push(crate::AuthorizedConversation {
                    session: session.clone(),
                    grant: grant.clone(),
                });
            }
        }
        let service = AgentQueryService::from_conversations(conversations);
        let mut result = service.search(query, now);
        let mut reports: BTreeMap<AgentSource, SourceQueryReport> = result
            .per_source
            .drain(..)
            .map(|report| (report.source, report))
            .collect();
        let metadata_allowed = grant.allows(thendock_core::PermissionScope::SearchMetadata, now);
        let content_allowed =
            grant.allows(thendock_core::PermissionScope::ReadConversationContent, now);
        if !metadata_allowed {
            result.metadata_denied = true;
        }
        if query.include_content && !content_allowed {
            result.content_restricted = true;
        }
        for source in self.sources() {
            let requested = query.sources.is_empty() || query.sources.contains(&source);
            let status = self
                .source_status(source)
                .unwrap_or_else(|| AgentSourceStatus::unknown(source, "source status unavailable"));
            let source_access = status.access_state();
            if let Some(report) = reports.get_mut(&source) {
                report.enabled = self.is_enabled(source);
                report.requested = requested;
                if report.access == SourceAccessState::Ready
                    && source_access != SourceAccessState::Ready
                {
                    report.access = source_access;
                    report.reason = status.reason.clone();
                }
                continue;
            }
            let denied_access = if grant.revoked {
                SourceAccessState::Revoked
            } else {
                SourceAccessState::Unauthorized
            };
            let status_is_available = matches!(
                source_access,
                SourceAccessState::Ready | SourceAccessState::Degraded
            );
            let access = if status_is_available && !metadata_allowed {
                denied_access
            } else {
                source_access
            };
            let reason = if status_is_available && !metadata_allowed {
                Some("conversation metadata access is not granted".into())
            } else {
                status.reason.clone()
            };
            reports.insert(
                source,
                SourceQueryReport {
                    source,
                    enabled: self.is_enabled(source),
                    requested,
                    access,
                    matched_sessions: 0,
                    match_count: 0,
                    content_restricted: query.include_content && !content_allowed,
                    reason,
                },
            );
        }
        result.per_source = reports.into_values().collect();
        result
    }

    pub fn search(
        &self,
        query: &AgentSearchQuery,
        grant: &AgentGrant,
        now: Timestamp,
    ) -> AgentQueryResult {
        self.query(query, grant, now)
    }
}
