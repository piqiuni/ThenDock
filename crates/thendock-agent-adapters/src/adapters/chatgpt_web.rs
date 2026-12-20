use std::path::PathBuf;

use serde_json::{Map, Value};
use thendock_core::CapabilitySupport;

use crate::parser::{
    content_text, extract_explicit_evidence, raw_text, timestamp_field, tool_evidence,
    SessionAssembler,
};
use crate::registry::AgentSourceAdapter;
use crate::{
    adapter_version, aggregate_warnings, degraded_capabilities, local_capabilities, AdapterLoad,
    AdapterWarningCode, AgentMessageRole, AgentSource, AgentSourceStatus, AuthorizationState,
    AvailabilityState, EvidenceOrigin, LocalAdapterConfig, SessionEntryState, ToolStatus,
    AGENT_EXPORT_ENV,
};

#[derive(Debug, Clone)]
pub struct ChatGptWebAdapter {
    config: LocalAdapterConfig,
}

impl ChatGptWebAdapter {
    pub fn unconfigured() -> Self {
        Self {
            config: LocalAdapterConfig::unconfigured(),
        }
    }

    pub fn new(export_path: impl Into<PathBuf>) -> Self {
        Self {
            config: LocalAdapterConfig::explicit(export_path),
        }
    }

    pub fn from_env() -> Self {
        Self {
            config: LocalAdapterConfig::from_env(AGENT_EXPORT_ENV),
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
            source: AgentSource::ChatGptWeb,
            authorization,
            availability,
            capabilities,
            session_entry,
            version: adapter_version(AgentSource::ChatGptWeb, self.config.app_version.as_deref()),
            access_override: None,
            reason: reason.map(str::to_owned),
        }
    }
}

impl AgentSourceAdapter for ChatGptWebAdapter {
    fn source(&self) -> AgentSource {
        AgentSource::ChatGptWeb
    }

    fn describe(&self) -> AgentSourceStatus {
        if self.config.path.is_none() {
            let reason =
                "ChatGPT Web has no official local session API; configure an authorized export";
            let mut capabilities = thendock_core::Capabilities::unknown();
            capabilities.notes = Some(reason.into());
            return self.status(
                AuthorizationState::NotConfigured,
                AvailabilityState::Unsupported,
                capabilities,
                SessionEntryState::Unavailable,
                Some(reason),
            );
        }
        if !self.config.authorized {
            return self.status(
                AuthorizationState::NotAuthorized,
                AvailabilityState::Unavailable,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("ChatGPT Web export access is not authorized"),
            );
        }
        let path = self.config.path.as_ref().expect("checked above");
        if !path.is_file() {
            return self.status(
                AuthorizationState::Authorized,
                AvailabilityState::Unavailable,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("configured ChatGPT Web export file is unavailable"),
            );
        }
        self.status(
            AuthorizationState::Authorized,
            AvailabilityState::Available,
            local_capabilities(
                CapabilitySupport::ViewOnly,
                "user-supplied ChatGPT export snapshot; no live session reopen",
            ),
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
        let mut warnings = Vec::new();
        let mut sessions = Vec::new();
        match crate::adapters::read_history_file(path) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(value) => parse_export(&value, &mut sessions, &mut warnings),
                Err(_) => warnings.push(AdapterWarningCode::InvalidJson),
            },
            Err(code) => warnings.push(code),
        }
        let warnings = aggregate_warnings(warnings);
        if !warnings.is_empty() && sessions.is_empty() {
            status.availability = AvailabilityState::Unknown;
            status.capabilities = thendock_core::Capabilities::unknown();
            status.session_entry = SessionEntryState::Unknown;
            status.reason = Some("ChatGPT export could not be interpreted safely".into());
        } else if !warnings.is_empty() {
            status.availability = AvailabilityState::Degraded;
            status.capabilities = degraded_capabilities(CapabilitySupport::ViewOnly);
            status.reason = Some("some ChatGPT conversations were skipped safely".into());
        }
        AdapterLoad {
            status,
            sessions,
            warnings,
        }
    }
}

fn walk_mapping(
    mapping: &Map<String, Value>,
    id: &str,
    visited: &mut std::collections::HashSet<String>,
    ordered: &mut Vec<Value>,
) {
    if !visited.insert(id.into()) {
        return;
    }
    let Some(node) = mapping.get(id) else {
        return;
    };
    ordered.push(node.clone());
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children.iter().filter_map(Value::as_str) {
            walk_mapping(mapping, child, visited, ordered);
        }
    }
}

fn ordered_mapping_nodes(mapping: &Map<String, Value>) -> Vec<Value> {
    let roots: Vec<_> = mapping
        .iter()
        .filter(|(_, node)| {
            node.get("parent")
                .and_then(Value::as_str)
                .map_or(true, |parent| !mapping.contains_key(parent))
        })
        .map(|(id, _)| id.clone())
        .collect();
    let starts = if roots.is_empty() {
        mapping.keys().cloned().collect::<Vec<_>>()
    } else {
        roots
    };
    let mut visited = std::collections::HashSet::new();
    let mut ordered = Vec::new();
    for id in starts {
        walk_mapping(mapping, &id, &mut visited, &mut ordered);
    }
    ordered
}

fn role_from_message(value: Option<&Value>) -> AgentMessageRole {
    match value.and_then(Value::as_str).unwrap_or("assistant") {
        "user" => AgentMessageRole::User,
        "system" | "developer" => AgentMessageRole::System,
        "tool" => AgentMessageRole::Tool,
        _ => AgentMessageRole::Assistant,
    }
}

fn conversation_id(object: &Map<String, Value>) -> Option<&str> {
    ["id", "conversation_id"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
        .filter(|id| !id.trim().is_empty())
}

fn parse_export(
    value: &Value,
    sessions: &mut Vec<crate::AgentSession>,
    warnings: &mut Vec<AdapterWarningCode>,
) {
    let conversations = match value {
        Value::Array(items) => items,
        Value::Object(object) => match object.get("conversations").and_then(Value::as_array) {
            Some(items) => items,
            None if object.contains_key("mapping") || object.contains_key("messages") => {
                match parse_conversation(value) {
                    Ok(session) => sessions.push(session),
                    Err(code) => warnings.push(code),
                }
                return;
            }
            None => {
                warnings.push(AdapterWarningCode::UnknownSchema);
                return;
            }
        },
        _ => {
            warnings.push(AdapterWarningCode::UnknownSchema);
            return;
        }
    };
    for item in conversations {
        match parse_conversation(item) {
            Ok(session) => {
                if sessions
                    .iter()
                    .any(|existing: &crate::AgentSession| existing.id == session.id)
                {
                    warnings.push(AdapterWarningCode::DuplicateSession);
                } else {
                    sessions.push(session);
                }
            }
            Err(code) => warnings.push(code),
        }
    }
}

fn parse_conversation(value: &Value) -> Result<crate::AgentSession, AdapterWarningCode> {
    let object = value.as_object().ok_or(AdapterWarningCode::InvalidRecord)?;
    let id = conversation_id(object).ok_or(AdapterWarningCode::MissingSessionId)?;
    let mut assembler = SessionAssembler::new(AgentSource::ChatGptWeb, id);
    assembler.apply_metadata(object);
    if let Some(mapping) = object.get("mapping").and_then(Value::as_object) {
        let nodes = ordered_mapping_nodes(mapping);
        if nodes.is_empty() {
            return Err(AdapterWarningCode::InvalidRecord);
        }
        for node in nodes {
            if let Some(message) = node.get("message").and_then(Value::as_object) {
                apply_export_message(&mut assembler, message);
            }
        }
    } else if let Some(messages) = object.get("messages").and_then(Value::as_array) {
        if messages.is_empty() {
            return Err(AdapterWarningCode::InvalidRecord);
        }
        for message in messages {
            if let Some(message) = message.as_object() {
                apply_export_message(&mut assembler, message);
            }
        }
    } else {
        return Err(AdapterWarningCode::InvalidRecord);
    }
    assembler.finish().ok_or(AdapterWarningCode::InvalidRecord)
}

fn apply_export_message(assembler: &mut SessionAssembler, message: &Map<String, Value>) {
    let message_id = message
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            format!(
                "{}:message:{}",
                assembler.session.id,
                assembler.session.messages.len() + 1
            )
        });
    let role_name = message
        .get("author")
        .and_then(Value::as_object)
        .and_then(|author| author.get("role"))
        .or_else(|| message.get("role"));
    let timestamp = timestamp_field(
        message,
        &["create_time", "timestamp", "updated_at", "update_time"],
    );
    let content = message.get("content");
    let text = content.and_then(content_text);
    let metadata = message.get("metadata").and_then(Value::as_object);
    let mut metadata_evidence = metadata
        .map(|metadata| {
            extract_explicit_evidence(
                &Value::Object(metadata.clone()),
                &EvidenceOrigin::MessageMetadata {
                    message_id: message_id.clone(),
                    field: "metadata".into(),
                },
                None,
            )
        })
        .unwrap_or_default();
    if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in tool_calls {
            let function = call.get("function").and_then(Value::as_object);
            let name = function
                .and_then(|function| function.get("name"))
                .or_else(|| call.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let call_id = call
                .get("id")
                .or_else(|| call.get("call_id"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let input_value = function
                .and_then(|function| function.get("arguments"))
                .or_else(|| call.get("arguments"))
                .or_else(|| call.get("input"));
            let event_id = call_id.clone().unwrap_or_else(|| {
                format!(
                    "{}:tool:{}",
                    assembler.session.id,
                    assembler.session.tool_events.len() + 1
                )
            });
            let evidence = tool_evidence(name, &event_id, input_value, None);
            assembler.add_tool_call(
                call_id,
                name,
                input_value.and_then(raw_text),
                timestamp,
                evidence,
            );
        }
    }
    let role = role_from_message(role_name);
    let recipient = message.get("recipient").and_then(Value::as_str);
    if role == AgentMessageRole::Tool || recipient == Some("tool") {
        let call_id = metadata
            .and_then(|metadata| {
                metadata
                    .get("tool_call_id")
                    .or_else(|| metadata.get("call_id"))
            })
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(Some(message_id.clone()));
        let name = metadata
            .and_then(|metadata| metadata.get("name").or_else(|| metadata.get("tool_name")))
            .and_then(Value::as_str)
            .unwrap_or("tool");
        let event_id = call_id.clone().unwrap_or_else(|| message_id.clone());
        let output_value = metadata
            .and_then(|metadata| metadata.get("output"))
            .or(content);
        let mut evidence = tool_evidence(name, &event_id, None, output_value);
        if !metadata_evidence.files.is_empty() {
            evidence.files.append(&mut metadata_evidence.files);
        }
        if !metadata_evidence.git.is_empty() {
            evidence.git.append(&mut metadata_evidence.git);
        }
        if !metadata_evidence.progress.is_empty() {
            evidence.progress.append(&mut metadata_evidence.progress);
        }
        let status = metadata
            .and_then(|metadata| metadata.get("is_error"))
            .and_then(Value::as_bool)
            .map(|is_error| {
                if is_error {
                    ToolStatus::Error
                } else {
                    ToolStatus::Success
                }
            });
        assembler.add_tool_result(
            call_id,
            Some(name.into()),
            text.or_else(|| output_value.and_then(raw_text)),
            timestamp,
            status,
            evidence,
        );
        return;
    }
    if let Some(text) = text {
        assembler.add_message(role, text, timestamp, Some(message_id));
    }
    assembler.add_explicit_evidence(metadata_evidence);
}
