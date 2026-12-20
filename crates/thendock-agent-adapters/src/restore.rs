use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use thendock_core::{
    Capabilities, CapabilitySupport, CoreResult, Observation, RestoreAdapter, RestoreDisposition,
    RestoreItemResult, RestorePlanItem, RestoreStatus, SourceKind, Timestamp,
};

use crate::{
    adapter_version, AgentOpenPreview, AgentSession, AgentSessionOpener, AgentSource,
    AgentSourceStatus, AuthorizationState, AvailabilityState, ConfirmedSessionOpen,
    SessionEntryState, SessionOpenGate, SessionOpenRequest, SessionOpenResult, SourceAccessState,
};

const RESTORE_ADAPTER_ID: &str = "agent_session";

#[derive(Debug, Clone)]
struct PreparedOpen {
    preview: AgentOpenPreview,
    observation_id: String,
}

pub struct AgentSessionRestoreAdapter {
    gate: SessionOpenGate,
    require_direct_confirmation: bool,
    prepared: Mutex<HashMap<String, PreparedOpen>>,
    confirmed: Mutex<HashMap<String, ConfirmedSessionOpen>>,
}

impl AgentSessionRestoreAdapter {
    pub fn new(opener: Arc<dyn AgentSessionOpener>) -> Self {
        Self::with_gate(SessionOpenGate::new(opener))
    }

    pub fn with_gate(gate: SessionOpenGate) -> Self {
        Self::from_gate(gate, true)
    }

    /// The core restore engine has already validated a time-bounded,
    /// item-scoped confirmation before it calls `execute`. In this mode
    /// the adapter still uses the one-shot preview gate and rechecks source
    /// access immediately before launch.
    pub fn for_restore_engine(opener: Arc<dyn AgentSessionOpener>) -> Self {
        Self::from_gate(SessionOpenGate::new(opener), false)
    }

    pub fn for_restore_engine_with_gate(gate: SessionOpenGate) -> Self {
        Self::from_gate(gate, false)
    }

    fn from_gate(gate: SessionOpenGate, require_direct_confirmation: bool) -> Self {
        Self {
            gate,
            require_direct_confirmation,
            prepared: Mutex::new(HashMap::new()),
            confirmed: Mutex::new(HashMap::new()),
        }
    }

    pub fn confirm_execution(&self, item_id: &str, confirmed_at: Timestamp) -> bool {
        let preview = self.prepared_for(item_id).map(|prepared| prepared.preview);
        let Some(preview) = preview.filter(|preview| preview.can_open) else {
            return false;
        };
        let confirmation = ConfirmedSessionOpen::confirm(&preview, confirmed_at);
        self.confirmed
            .lock()
            .expect("confirmation lock poisoned")
            .insert(preview.id.clone(), confirmation);
        true
    }

    pub fn pending_preview(&self, item_id: &str) -> Option<AgentOpenPreview> {
        self.prepared_for(item_id).map(|prepared| prepared.preview)
    }

    /// Cancels pending reopen work for a disabled or revoked source.
    pub fn invalidate_source(&self, source: AgentSource) -> usize {
        let mut prepared = self.prepared.lock().expect("prepared lock poisoned");
        let preview_ids = prepared
            .iter()
            .filter(|(_, pending)| pending.preview.source == source)
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        prepared.retain(|_, pending| pending.preview.source != source);
        drop(prepared);
        let mut confirmed = self.confirmed.lock().expect("confirmation lock poisoned");
        for id in preview_ids {
            confirmed.remove(&id);
        }
        drop(confirmed);
        self.gate.invalidate_source(source)
    }

    fn prepared_for(&self, item_id: &str) -> Option<PreparedOpen> {
        let prepared = self.prepared.lock().expect("prepared lock poisoned");
        prepared.get(item_id).cloned().or_else(|| {
            prepared
                .values()
                .find(|pending| pending.observation_id == item_id)
                .cloned()
        })
    }
}

fn observation_session(observation: &Observation) -> Option<(AgentSession, AgentSourceStatus)> {
    if observation.source.kind != SourceKind::Agent {
        return None;
    }
    let restore = observation.restore.as_ref()?;
    if restore.kind != "agent_session" || restore.value.trim().is_empty() {
        return None;
    }
    let source = AgentSource::from_adapter_id(&observation.source.adapter)?;
    let entry = restore
        .metadata
        .get("entry")
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or(SessionEntryState::Unknown);
    let access = observation
        .payload
        .get("access")
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or(SourceAccessState::Unknown);
    let uri = restore
        .metadata
        .get("url")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .or_else(|| observation.uri.clone());
    let session = AgentSession {
        id: restore.value.clone(),
        source,
        title: observation.title.clone(),
        project: observation.project.clone(),
        cwd: restore.workspace_root.clone(),
        uri,
        started_at: Some(observation.observed_at),
        updated_at: Some(observation.observed_at),
        app_version: observation
            .version
            .as_ref()
            .filter(|version| version.kind == "app_version")
            .map(|version| version.value.clone()),
        messages: Vec::new(),
        tool_events: Vec::new(),
        task_progress: Vec::new(),
        files: Vec::new(),
        git_evidence: Vec::new(),
    };
    let mut version = adapter_version(source, None);
    if let Some(application) = observation
        .version
        .as_ref()
        .filter(|version| version.kind == "app_version")
    {
        version.application = Some(application.clone());
    }
    let authorization = match access {
        SourceAccessState::Revoked => AuthorizationState::Revoked,
        SourceAccessState::Unauthorized => AuthorizationState::NotAuthorized,
        SourceAccessState::NotConfigured => AuthorizationState::NotConfigured,
        SourceAccessState::Unavailable => AuthorizationState::Unavailable,
        SourceAccessState::Unknown => AuthorizationState::Unknown,
        _ => AuthorizationState::Authorized,
    };
    let availability = match access {
        SourceAccessState::Ready => AvailabilityState::Available,
        SourceAccessState::Degraded => AvailabilityState::Degraded,
        SourceAccessState::Unsupported => AvailabilityState::Unsupported,
        SourceAccessState::Unknown => AvailabilityState::Unknown,
        _ => AvailabilityState::Unavailable,
    };
    let status = AgentSourceStatus {
        source,
        authorization,
        availability,
        capabilities: observation.capabilities.clone(),
        session_entry: entry,
        version,
        access_override: Some(access),
        reason: None,
    };
    Some((session, status))
}

impl RestoreAdapter for AgentSessionRestoreAdapter {
    fn adapter_id(&self) -> &str {
        RESTORE_ADAPTER_ID
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            record: CapabilitySupport::Supported,
            search: CapabilitySupport::Supported,
            reopen: CapabilitySupport::Partial,
            locate: CapabilitySupport::Partial,
            notes: Some(
                "opens an existing authorized agent session only after explicit confirmation"
                    .into(),
            ),
        }
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        observation_session(observation).is_some()
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        let Some((session, status)) = observation_session(observation) else {
            return Ok(RestorePlanItem {
                id: format!("agent-open-invalid:{}", observation.id),
                observation_id: observation.id.clone(),
                adapter_id: RESTORE_ADAPTER_ID.into(),
                title: observation
                    .title
                    .clone()
                    .unwrap_or_else(|| "Agent session".into()),
                source_kind: observation.source.kind,
                disposition: RestoreDisposition::Unavailable,
                reason: Some("observation is not an agent session target".into()),
                proposed_action: "View saved metadata only".into(),
                current_state: None,
                version_diff: None,
            });
        };
        let preview = self.gate.preview(&session, &status);
        let disposition = if preview.can_open {
            RestoreDisposition::Reopenable
        } else {
            RestoreDisposition::ViewOnly
        };
        let mut prepared = self.prepared.lock().expect("prepared lock poisoned");
        let stale_previews = prepared
            .values()
            .filter(|pending| pending.observation_id == observation.id)
            .map(|pending| pending.preview.id.clone())
            .collect::<Vec<_>>();
        prepared.retain(|_, pending| pending.observation_id != observation.id);
        if preview.can_open {
            prepared.insert(
                preview.id.clone(),
                PreparedOpen {
                    preview: preview.clone(),
                    observation_id: observation.id.clone(),
                },
            );
        }
        drop(prepared);
        for stale in stale_previews {
            self.gate.forget_preview(&stale);
        }
        let entry_text = serde_json::to_value(status.session_entry)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".into());
        Ok(RestorePlanItem {
            id: preview.id.clone(),
            observation_id: observation.id.clone(),
            adapter_id: RESTORE_ADAPTER_ID.into(),
            title: observation
                .title
                .clone()
                .unwrap_or_else(|| session.id.clone()),
            source_kind: observation.source.kind,
            disposition,
            reason: preview.reason.clone(),
            proposed_action: preview.action.clone(),
            current_state: Some(format!("session_entry={entry_text}")),
            version_diff: None,
        })
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        if item.adapter_id != RESTORE_ADAPTER_ID {
            return Ok(restore_result(
                item,
                RestoreStatus::Failed,
                "item does not belong to the agent session adapter",
            ));
        }
        let prepared = self.prepared_for(&item.observation_id);
        let Some(prepared) = prepared else {
            return Ok(restore_result(
                item,
                RestoreStatus::Failed,
                "no side-effect-free preview is bound to this item",
            ));
        };
        if prepared.observation_id != item.observation_id {
            return Ok(restore_result(
                item,
                RestoreStatus::Failed,
                "item does not match the previewed observation",
            ));
        }
        let confirmation = if self.require_direct_confirmation {
            self.confirmed
                .lock()
                .expect("confirmation lock poisoned")
                .remove(&prepared.preview.id)
        } else {
            Some(ConfirmedSessionOpen::confirm(
                &prepared.preview,
                chrono::Utc::now(),
            ))
        };
        let Some(confirmation) = confirmation else {
            return Ok(restore_result(
                item,
                RestoreStatus::Failed,
                "explicit confirmation is required before opening a session",
            ));
        };
        self.prepared
            .lock()
            .expect("prepared lock poisoned")
            .remove(&prepared.preview.id);
        let request = SessionOpenRequest {
            source: prepared.preview.source,
            session_id: prepared.preview.session_id,
            uri: prepared.preview.uri,
        };
        let receipt = self.gate.open(&request, &confirmation);
        let status = match receipt.result {
            SessionOpenResult::Opened => RestoreStatus::Succeeded,
            SessionOpenResult::Unsupported | SessionOpenResult::Unavailable => {
                RestoreStatus::Skipped
            }
            SessionOpenResult::Denied | SessionOpenResult::Failed => RestoreStatus::Failed,
            SessionOpenResult::Unknown => RestoreStatus::Unknown,
        };
        Ok(RestoreItemResult {
            item_id: item.id.clone(),
            status,
            message: receipt.message,
            verified: false,
        })
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        Ok(restore_result(
            item,
            RestoreStatus::Unknown,
            "agent session opener cannot verify external application state",
        ))
    }
}

fn restore_result(
    item: &RestorePlanItem,
    status: RestoreStatus,
    message: &str,
) -> RestoreItemResult {
    RestoreItemResult {
        item_id: item.id.clone(),
        status,
        message: message.into(),
        verified: false,
    }
}
