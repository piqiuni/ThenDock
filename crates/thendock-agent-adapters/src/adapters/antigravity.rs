use std::collections::HashSet;
use std::path::PathBuf;

use serde_json::{Map, Value};
use thendock_core::CapabilitySupport;

use crate::parser::{
    content_text, parse_timestamp, raw_text, timestamp_field, tool_evidence, SessionAssembler,
};
use crate::registry::AgentSourceAdapter;
use crate::{
    adapter_version, aggregate_warnings, degraded_capabilities, local_capabilities, AdapterLoad,
    AdapterWarningCode, AgentMessageRole, AgentSession, AgentSource, AgentSourceStatus,
    AuthorizationState, AvailabilityState, LocalAdapterConfig, SessionEntryState, ToolStatus,
    ANTIGRAVITY_DIR_ENV,
};

#[derive(Debug, Clone)]
pub struct AntigravityAdapter {
    config: LocalAdapterConfig,
}

impl AntigravityAdapter {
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
            config: LocalAdapterConfig::from_env(ANTIGRAVITY_DIR_ENV),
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
            source: AgentSource::Antigravity,
            authorization,
            availability,
            capabilities,
            session_entry,
            version: adapter_version(AgentSource::Antigravity, self.config.app_version.as_deref()),
            access_override: None,
            reason: reason.map(str::to_owned),
        }
    }
}

impl AgentSourceAdapter for AntigravityAdapter {
    fn source(&self) -> AgentSource {
        AgentSource::Antigravity
    }

    fn describe(&self) -> AgentSourceStatus {
        let capabilities = local_capabilities(
            CapabilitySupport::ViewOnly,
            "read-only authorized Antigravity (agy) transcripts; no verified session resume flag",
        );
        if !self.config.authorized || self.config.path.is_none() {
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
                Some("Antigravity local history access is not authorized or configured"),
            );
        }
        let path = self.config.path.as_ref().expect("checked above");
        if !path.exists() {
            return self.status(
                AuthorizationState::Authorized,
                AvailabilityState::Unavailable,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("configured Antigravity history location is unavailable"),
            );
        }
        self.status(
            AuthorizationState::Authorized,
            AvailabilityState::Available,
            capabilities,
            SessionEntryState::ViewOnly,
            None,
        )
    }

    fn load(&self) -> AdapterLoad {
        let mut status = self.describe();
        if status.authorization != AuthorizationState::Authorized
            || status.availability != AvailabilityState::Available
        {
            return AdapterLoad {
                status,
                sessions: Vec::new(),
                warnings: Vec::new(),
            };
        }
        let path = self.config.path.as_ref().expect("checked above");
        let jsonl_scan = crate::adapters::collect_history_files(path, "jsonl");
        let json_scan = crate::adapters::collect_history_files(path, "json");
        if jsonl_scan.missing && json_scan.missing {
            status.availability = AvailabilityState::Unavailable;
            status.capabilities = thendock_core::Capabilities::unknown();
            status.reason = Some("configured Antigravity history location is unavailable".into());
            return AdapterLoad {
                status,
                sessions: Vec::new(),
                warnings: Vec::new(),
            };
        }
        let mut warnings = jsonl_scan.warnings;
        warnings.extend(json_scan.warnings);

        // Skip transcript_full.jsonl when a sibling transcript.jsonl exists in the same folder.
        let compact_dirs: HashSet<PathBuf> = jsonl_scan
            .files
            .iter()
            .filter(|file| {
                file.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.eq_ignore_ascii_case("transcript.jsonl"))
            })
            .filter_map(|file| file.parent().map(PathBuf::from))
            .collect();

        let mut sessions = Vec::new();
        for file in jsonl_scan.files {
            let skip_full = file
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("transcript_full.jsonl"))
                && file
                    .parent()
                    .is_some_and(|parent| compact_dirs.contains(parent));
            if skip_full {
                continue;
            }
            match crate::adapters::read_history_file(&file) {
                Ok(text) => match parse_antigravity_jsonl(&text) {
                    Ok(session) => push_unique_session(&mut sessions, &mut warnings, session),
                    Err(codes) => warnings.extend(codes),
                },
                Err(code) => warnings.push(code),
            }
        }
        for file in json_scan.files {
            match crate::adapters::read_history_file(&file) {
                Ok(text) => match parse_antigravity_json(&text) {
                    Ok(session) => push_unique_session(&mut sessions, &mut warnings, session),
                    Err(codes) => warnings.extend(codes),
                },
                Err(code) => warnings.push(code),
            }
        }

        let warnings = aggregate_warnings(warnings);
        if !warnings.is_empty() && sessions.is_empty() {
            status.availability = AvailabilityState::Unknown;
            status.capabilities = thendock_core::Capabilities::unknown();
            status.session_entry = SessionEntryState::Unknown;
            status.reason =
                Some("Antigravity session history could not be interpreted safely".into());
        } else if !warnings.is_empty() {
            status.availability = AvailabilityState::Degraded;
            status.capabilities = degraded_capabilities(CapabilitySupport::ViewOnly);
            status.reason = Some("some Antigravity history records were skipped safely".into());
        }
        AdapterLoad {
            status,
            sessions,
            warnings,
        }
    }
}

fn push_unique_session(
    sessions: &mut Vec<AgentSession>,
    warnings: &mut Vec<AdapterWarningCode>,
    session: AgentSession,
) {
    if sessions.iter().any(|existing| existing.id == session.id) {
        warnings.push(AdapterWarningCode::DuplicateSession);
    } else {
        sessions.push(session);
    }
}

fn extract_session_id(object: &Map<String, Value>) -> Option<&str> {
    ["session_id", "conversation_id", "id"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty())
}

fn role_from(value: Option<&Value>, kind: &str) -> AgentMessageRole {
    match value.and_then(Value::as_str).unwrap_or(kind) {
        "user" => AgentMessageRole::User,
        "system" | "developer" => AgentMessageRole::System,
        "tool" => AgentMessageRole::Tool,
        _ => AgentMessageRole::Assistant,
    }
}

fn parse_antigravity_jsonl(text: &str) -> Result<AgentSession, Vec<AdapterWarningCode>> {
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
            if let Some(session_id) =
                extract_session_id(payload).or_else(|| extract_session_id(object))
            {
                if assembler.is_none() {
                    assembler = Some(SessionAssembler::new(AgentSource::Antigravity, session_id));
                }
            }
            if let Some(assembler) = assembler.as_mut() {
                assembler.apply_metadata(payload);
                if let Some(started) = timestamp_field(object, &["timestamp", "created_at"]) {
                    assembler.session.started_at.get_or_insert(started);
                }
            }
            continue;
        }
        if assembler.is_none() {
            if let Some(session_id) =
                extract_session_id(object).or_else(|| extract_session_id(payload))
            {
                assembler = Some(SessionAssembler::new(AgentSource::Antigravity, session_id));
            }
        }
        let Some(assembler) = assembler.as_mut() else {
            warnings.push(AdapterWarningCode::MissingSessionId);
            continue;
        };
        let timestamp = timestamp_field(object, &["timestamp", "created_at"])
            .or_else(|| timestamp_field(payload, &["timestamp", "created_at"]));
        match kind {
            "message" | "user" | "assistant" | "system" => {
                let content = payload.get("content").or_else(|| object.get("content"));
                let text = content
                    .and_then(content_text)
                    .or_else(|| payload.get("text").and_then(content_text));
                if let Some(text) = text {
                    let id = payload.get("id").and_then(Value::as_str).map(str::to_owned);
                    assembler.add_message(
                        role_from(payload.get("role").or_else(|| object.get("role")), kind),
                        text,
                        timestamp,
                        id,
                    );
                }
            }
            "tool_call" | "tool_use" | "function_call" => {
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
                    .or_else(|| payload.get("args"));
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
            "tool_result" | "function_call_output" => {
                let call_id = payload
                    .get("call_id")
                    .or_else(|| payload.get("tool_use_id"))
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
                let (name, input_raw) = matched
                    .map(|event| (event.name.clone(), event.input.clone()))
                    .unwrap_or_else(|| ("tool".into(), None));
                let input_value = input_raw
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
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

fn parse_antigravity_json(text: &str) -> Result<AgentSession, Vec<AdapterWarningCode>> {
    let value: Value =
        serde_json::from_str(text).map_err(|_| vec![AdapterWarningCode::InvalidJson])?;
    let Some(object) = value.as_object() else {
        return Err(vec![AdapterWarningCode::InvalidRecord]);
    };
    if let Some(schema) = object.get("schema").and_then(Value::as_str) {
        if schema != "thendock.antigravity.session.v1" {
            return Err(vec![AdapterWarningCode::UnknownSchema]);
        }
    }
    let has_known_body = ["messages", "tool_events", "files", "git_evidence"]
        .iter()
        .any(|key| object.contains_key(*key));
    if !has_known_body {
        return Err(vec![AdapterWarningCode::UnknownSchema]);
    }
    let Some(session_id) = extract_session_id(object) else {
        return Err(vec![AdapterWarningCode::MissingSessionId]);
    };
    let mut assembler = SessionAssembler::new(AgentSource::Antigravity, session_id);
    assembler.apply_metadata(object);
    if let Some(messages) = object.get("messages").and_then(Value::as_array) {
        for msg in messages {
            let Some(msg_obj) = msg.as_object() else {
                continue;
            };
            let role = role_from(msg_obj.get("role"), "assistant");
            let text = msg_obj
                .get("text")
                .or_else(|| msg_obj.get("content"))
                .and_then(content_text);
            let ts = msg_obj
                .get("created_at")
                .or_else(|| msg_obj.get("timestamp"))
                .and_then(parse_timestamp);
            if let Some(text) = text {
                let id = msg_obj.get("id").and_then(Value::as_str).map(str::to_owned);
                assembler.add_message(role, text, ts, id);
            }
        }
    }
    if let Some(events) = object.get("tool_events").and_then(Value::as_array) {
        for ev in events {
            let Some(ev_obj) = ev.as_object() else {
                continue;
            };
            let name = ev_obj.get("name").and_then(Value::as_str).unwrap_or("tool");
            let call_id = ev_obj
                .get("call_id")
                .or_else(|| ev_obj.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let input_value = ev_obj.get("input").or_else(|| ev_obj.get("arguments"));
            let output_value = ev_obj.get("output");
            let ts = timestamp_field(ev_obj, &["started_at", "timestamp"]);
            let event_id = call_id.clone().unwrap_or_else(|| {
                format!(
                    "{}:tool:{}",
                    assembler.session.id,
                    assembler.session.tool_events.len() + 1
                )
            });
            let evidence = tool_evidence(name, &event_id, input_value, output_value);
            assembler.add_tool_call(call_id, name, input_value.and_then(raw_text), ts, evidence);
        }
    }
    assembler
        .finish()
        .ok_or_else(|| vec![AdapterWarningCode::InvalidRecord])
}
