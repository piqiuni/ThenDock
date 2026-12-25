use std::path::PathBuf;

use serde_json::Value;
use thendock_core::CapabilitySupport;

use crate::parser::{content_text, raw_text, timestamp_field, tool_evidence, SessionAssembler};
use crate::registry::AgentSourceAdapter;
use crate::{
    adapter_version, aggregate_warnings, local_capabilities, AdapterLoad, AdapterWarningCode,
    AgentMessageRole, AgentSession, AgentSource, AgentSourceStatus, AuthorizationState,
    AvailabilityState, EvidenceOrigin, LocalAdapterConfig, SessionEntryState, ToolStatus,
    CODEX_SESSIONS_ENV,
};

#[derive(Debug, Clone)]
pub struct CodexAdapter {
    config: LocalAdapterConfig,
}

impl CodexAdapter {
    pub fn new(sessions_dir: impl Into<PathBuf>) -> Self {
        Self {
            config: LocalAdapterConfig::explicit(sessions_dir),
        }
    }

    pub fn unconfigured() -> Self {
        Self {
            config: LocalAdapterConfig::unconfigured(),
        }
    }

    pub fn from_env() -> Self {
        Self {
            config: LocalAdapterConfig::from_env(CODEX_SESSIONS_ENV),
        }
    }

    pub fn with_authorization(mut self, authorized: bool) -> Self {
        self.config = self.config.with_authorization(authorized);
        self
    }

    pub fn with_app_version(mut self, version: impl Into<String>) -> Self {
        self.config = self.config.with_app_version(version);
        self
    }

    fn status(
        &self,
        authorization: AuthorizationState,
        availability: AvailabilityState,
        capabilities: thendock_core::Capabilities,
        session_entry: SessionEntryState,
        reason: Option<&str>,
    ) -> AgentSourceStatus {
        AgentSourceStatus {
            source: AgentSource::Codex,
            authorization,
            availability,
            capabilities,
            session_entry,
            version: adapter_version(AgentSource::Codex, self.config.app_version.as_deref()),
            access_override: None,
            reason: reason.map(str::to_owned),
        }
    }
}

impl AgentSourceAdapter for CodexAdapter {
    fn source(&self) -> AgentSource {
        AgentSource::Codex
    }

    fn describe(&self) -> AgentSourceStatus {
        let capabilities = local_capabilities(
            CapabilitySupport::Supported,
            "read-only authorized Codex JSONL history; open requires confirmation",
        );
        if !self.config.authorized {
            let auth = if self.config.path.is_some() {
                AuthorizationState::NotAuthorized
            } else {
                AuthorizationState::NotConfigured
            };
            return self.status(
                auth,
                AvailabilityState::Unavailable,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("Codex local history access is not authorized or configured"),
            );
        }
        let Some(path) = self.config.path.as_deref() else {
            return self.status(
                AuthorizationState::NotConfigured,
                AvailabilityState::Unavailable,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("Codex history path is not configured"),
            );
        };
        if !path.exists() {
            return self.status(
                AuthorizationState::Authorized,
                AvailabilityState::Unavailable,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("configured Codex history location is unavailable"),
            );
        }
        self.status(
            AuthorizationState::Authorized,
            AvailabilityState::Available,
            capabilities,
            SessionEntryState::Supported,
            None,
        )
    }

    fn load(&self) -> AdapterLoad {
        let mut initial = self.describe();
        if !initial.authorization.eq(&AuthorizationState::Authorized)
            || initial.availability != AvailabilityState::Available
        {
            return AdapterLoad {
                status: initial,
                sessions: Vec::new(),
                warnings: Vec::new(),
            };
        }
        let path = self.config.path.as_ref().expect("checked above");
        let scan = crate::adapters::collect_history_files(path, "jsonl");
        if scan.missing {
            initial.availability = AvailabilityState::Unavailable;
            initial.capabilities = thendock_core::Capabilities::unknown();
            initial.reason = Some("configured Codex history location is unavailable".into());
            return AdapterLoad {
                status: initial,
                sessions: Vec::new(),
                warnings: Vec::new(),
            };
        }
        let mut warnings = scan.warnings;
        let mut sessions = Vec::new();
        for file in scan.files {
            match crate::adapters::read_history_file(&file) {
                Ok(text) => match parse_codex_file(&text) {
                    Ok(session) => {
                        if sessions
                            .iter()
                            .any(|existing: &AgentSession| existing.id == session.id)
                        {
                            warnings.push(AdapterWarningCode::DuplicateSession);
                        } else {
                            sessions.push(session);
                        }
                    }
                    Err(codes) => warnings.extend(codes),
                },
                Err(code) => warnings.push(code),
            }
        }
        let warnings = aggregate_warnings(warnings);
        if !warnings.is_empty() && sessions.is_empty() {
            initial.availability = AvailabilityState::Unknown;
            initial.capabilities = thendock_core::Capabilities::unknown();
            initial.session_entry = SessionEntryState::Unknown;
            initial.reason = Some("Codex session history could not be interpreted safely".into());
        } else if !warnings.is_empty() {
            initial.availability = AvailabilityState::Degraded;
            initial.capabilities = crate::degraded_capabilities(CapabilitySupport::Supported);
            initial.reason = Some("some Codex history records were skipped safely".into());
        }
        AdapterLoad {
            status: initial,
            sessions,
            warnings,
        }
    }
}

fn role_from(value: Option<&Value>) -> AgentMessageRole {
    match value.and_then(Value::as_str).unwrap_or("assistant") {
        "user" => AgentMessageRole::User,
        "system" | "developer" => AgentMessageRole::System,
        "tool" => AgentMessageRole::Tool,
        _ => AgentMessageRole::Assistant,
    }
}

fn parse_codex_file(text: &str) -> Result<AgentSession, Vec<AdapterWarningCode>> {
    let mut assembler: Option<SessionAssembler> = None;
    let mut warnings = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            warnings.push(AdapterWarningCode::InvalidJson);
            continue;
        };
        let Some(object) = value.as_object() else {
            warnings.push(AdapterWarningCode::InvalidRecord);
            continue;
        };
        let payload = object
            .get("payload")
            .and_then(Value::as_object)
            .unwrap_or(object);
        let kind = payload
            .get("type")
            .or_else(|| object.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if matches!(kind, "session_meta" | "metadata" | "structured_metadata") {
            let session_id = ["id", "session_id"]
                .iter()
                .find_map(|key| payload.get(*key).and_then(Value::as_str))
                .or_else(|| object.get("session_id").and_then(Value::as_str));
            if let Some(session_id) = session_id {
                if assembler.is_none() {
                    assembler = Some(SessionAssembler::new(AgentSource::Codex, session_id));
                }
            }
            if let Some(assembler) = assembler.as_mut() {
                assembler.apply_metadata(payload);
                if let Some(started) = timestamp_field(object, &["timestamp"]) {
                    assembler.session.started_at.get_or_insert(started);
                }
            }
            continue;
        }
        if assembler.is_none() {
            if let Some(session_id) = object.get("session_id").and_then(Value::as_str) {
                assembler = Some(SessionAssembler::new(AgentSource::Codex, session_id));
            }
        }
        let Some(assembler) = assembler.as_mut() else {
            warnings.push(AdapterWarningCode::MissingSessionId);
            continue;
        };
        let timestamp = timestamp_field(object, &["timestamp", "created_at"])
            .or_else(|| timestamp_field(payload, &["timestamp", "created_at"]));
        match kind {
            "message" => {
                let content = payload.get("content").or_else(|| object.get("content"));
                let text = content
                    .and_then(content_text)
                    .or_else(|| content_text(&Value::Object(payload.clone())));
                if let Some(text) = text {
                    let id = payload.get("id").and_then(Value::as_str).map(str::to_owned);
                    assembler.add_message(
                        role_from(payload.get("role").or_else(|| object.get("role"))),
                        text,
                        timestamp,
                        id,
                    );
                }
            }
            "tool_call" | "function_call" | "custom_tool_call" | "local_shell_call" => {
                let tool_name = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let call_id = payload
                    .get("call_id")
                    .or_else(|| payload.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let input_value = payload
                    .get("arguments")
                    .or_else(|| payload.get("input"))
                    .or_else(|| payload.get("action"));
                let input = input_value.and_then(raw_text);
                let event_id = call_id.clone().unwrap_or_else(|| {
                    format!(
                        "{}:tool:{}",
                        assembler.session.id,
                        assembler.session.tool_events.len() + 1
                    )
                });
                let evidence = tool_evidence(tool_name, &event_id, input_value, None);
                assembler.add_tool_call(call_id, tool_name, input, timestamp, evidence);
            }
            "tool_result" | "function_call_output" | "custom_tool_call_output" => {
                let call_id = payload
                    .get("call_id")
                    .or_else(|| payload.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let output_value = payload.get("output").or_else(|| payload.get("content"));
                let output = output_value.and_then(raw_text);
                let event_id = call_id.clone().unwrap_or_else(|| "tool-result".into());
                let matched = call_id.as_deref().and_then(|id| {
                    assembler
                        .session
                        .tool_events
                        .iter()
                        .find(|event| event.call_id.as_deref() == Some(id) || event.id == id)
                });
                let (name, input_value) = matched
                    .map(|event| (event.name.clone(), event.input.clone()))
                    .unwrap_or_else(|| ("tool".into(), None));
                let input_value = input_value
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<Value>(text).ok());
                let evidence = tool_evidence(&name, &event_id, input_value.as_ref(), output_value);
                let status = payload
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .map(|is_error| {
                        if is_error {
                            ToolStatus::Error
                        } else {
                            ToolStatus::Success
                        }
                    });
                assembler.add_tool_result(call_id, Some(name), output, timestamp, status, evidence);
            }
            "progress" | "task_progress" => {
                let origin = EvidenceOrigin::SessionMetadata {
                    field: "task_progress".into(),
                };
                if let Some(progress) = crate::parser::progress_from_value(
                    &Value::Object(payload.clone()),
                    &origin,
                    &assembler.session.id,
                    assembler.session.task_progress.len(),
                ) {
                    assembler.add_explicit_evidence(crate::parser::Evidence {
                        progress: vec![progress],
                        ..Default::default()
                    });
                }
            }
            _ => {}
        }
    }
    match assembler.and_then(SessionAssembler::finish) {
        Some(session) => Ok(session),
        None => {
            if warnings.is_empty() {
                warnings.push(AdapterWarningCode::MissingSessionId);
            }
            Err(warnings)
        }
    }
}
