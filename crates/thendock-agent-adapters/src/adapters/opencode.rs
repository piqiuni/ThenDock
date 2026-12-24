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
    OPENCODE_DIR_ENV,
};

#[derive(Debug, Clone)]
pub struct OpenCodeAdapter {
    config: LocalAdapterConfig,
}

impl OpenCodeAdapter {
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
            config: LocalAdapterConfig::from_env(OPENCODE_DIR_ENV),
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
            source: AgentSource::OpenCode,
            authorization,
            availability,
            capabilities,
            session_entry,
            version: adapter_version(AgentSource::OpenCode, self.config.app_version.as_deref()),
            access_override: None,
            reason: reason.map(str::to_owned),
        }
    }
}

impl AgentSourceAdapter for OpenCodeAdapter {
    fn source(&self) -> AgentSource {
        AgentSource::OpenCode
    }

    fn describe(&self) -> AgentSourceStatus {
        let capabilities = local_capabilities(
            CapabilitySupport::Supported,
            "read-only authorized OpenCode session history; open requires confirmation or falls back to view_only",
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
                Some("OpenCode local history access is not authorized or configured"),
            );
        }
        let path = self.config.path.as_ref().expect("checked above");
        if !path.exists() {
            return self.status(
                AuthorizationState::Authorized,
                AvailabilityState::Unavailable,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("configured OpenCode history location is unavailable"),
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
        let json_scan = crate::adapters::collect_history_files(path, "json");
        let jsonl_scan = crate::adapters::collect_history_files(path, "jsonl");
        if json_scan.missing && jsonl_scan.missing {
            status.availability = AvailabilityState::Unavailable;
            status.capabilities = thendock_core::Capabilities::unknown();
            status.reason = Some("configured OpenCode history location is unavailable".into());
            return AdapterLoad {
                status,
                sessions: Vec::new(),
                warnings: Vec::new(),
            };
        }
        let mut warnings = json_scan.warnings;
        warnings.extend(jsonl_scan.warnings);
        let mut sessions = Vec::new();

        for file in json_scan.files {
            match crate::adapters::read_history_file(&file) {
                Ok(text) => match parse_opencode_json(&text) {
                    Ok(loaded) => {
                        for session in loaded {
                            push_unique_session(&mut sessions, &mut warnings, session);
                        }
                    }
                    Err(codes) => warnings.extend(codes),
                },
                Err(code) => warnings.push(code),
            }
        }
        for file in jsonl_scan.files {
            match crate::adapters::read_history_file(&file) {
                Ok(text) => match parse_opencode_jsonl(&text) {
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
            status.reason = Some("OpenCode session history could not be interpreted safely".into());
        } else if !warnings.is_empty() {
            status.availability = AvailabilityState::Degraded;
            status.capabilities = degraded_capabilities(CapabilitySupport::Supported);
            status.reason = Some("some OpenCode history records were skipped safely".into());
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

fn role_from(value: Option<&Value>, fallback: &str) -> AgentMessageRole {
    match value.and_then(Value::as_str).unwrap_or(fallback) {
        "user" => AgentMessageRole::User,
        "system" | "developer" => AgentMessageRole::System,
        "tool" => AgentMessageRole::Tool,
        _ => AgentMessageRole::Assistant,
    }
}

fn parse_opencode_session_object(
    object: &Map<String, Value>,
) -> Result<AgentSession, Vec<AdapterWarningCode>> {
    let session_id = ["id", "sessionID", "session_id"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| vec![AdapterWarningCode::MissingSessionId])?;

    let mut assembler = SessionAssembler::new(AgentSource::OpenCode, session_id);
    if assembler.session.cwd.is_none() {
        assembler.session.cwd = object
            .get("directory")
            .or_else(|| object.get("cwd"))
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if assembler.session.project.is_none() {
        assembler.session.project = object
            .get("projectID")
            .or_else(|| object.get("project"))
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if assembler.session.app_version.is_none() {
        assembler.session.app_version = object
            .get("version")
            .or_else(|| object.get("app_version"))
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if let Some(time_obj) = object.get("time").and_then(Value::as_object) {
        if assembler.session.started_at.is_none() {
            assembler.session.started_at = time_obj.get("created").and_then(parse_timestamp);
        }
        if assembler.session.updated_at.is_none() {
            assembler.session.updated_at = time_obj.get("updated").and_then(parse_timestamp);
        }
    }
    assembler.apply_metadata(object);

    if let Some(messages) = object.get("messages").and_then(Value::as_array) {
        for msg in messages {
            let Some(msg_obj) = msg.as_object() else {
                continue;
            };
            let info = msg_obj
                .get("info")
                .and_then(Value::as_object)
                .unwrap_or(msg_obj);
            let role = role_from(info.get("role"), "assistant");
            let msg_ts = info
                .get("time")
                .and_then(Value::as_object)
                .and_then(|t| t.get("created"))
                .and_then(parse_timestamp)
                .or_else(|| timestamp_field(info, &["created_at", "timestamp"]));
            let msg_id = info.get("id").and_then(Value::as_str).map(str::to_owned);

            if let Some(parts) = msg_obj.get("parts").and_then(Value::as_array) {
                let mut text_parts = Vec::new();
                for part in parts {
                    let Some(part_obj) = part.as_object() else {
                        continue;
                    };
                    let part_type = part_obj.get("type").and_then(Value::as_str).unwrap_or("");
                    if part_type == "tool" {
                        let tool_name = part_obj
                            .get("tool")
                            .or_else(|| part_obj.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("tool");
                        let call_id = part_obj
                            .get("callID")
                            .or_else(|| part_obj.get("call_id"))
                            .or_else(|| part_obj.get("id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let state = part_obj.get("state").and_then(Value::as_object);
                        let input_val = state
                            .and_then(|s| s.get("input"))
                            .or_else(|| part_obj.get("input"));
                        let output_val = state
                            .and_then(|s| s.get("output"))
                            .or_else(|| part_obj.get("output"));
                        let event_id = call_id.clone().unwrap_or_else(|| {
                            format!(
                                "{}:tool:{}",
                                assembler.session.id,
                                assembler.session.tool_events.len() + 1
                            )
                        });
                        let evidence = tool_evidence(tool_name, &event_id, input_val, output_val);
                        assembler.add_tool_call(
                            call_id.clone(),
                            tool_name,
                            input_val.and_then(raw_text),
                            msg_ts,
                            evidence,
                        );
                        if output_val.is_some() {
                            let status = state
                                .and_then(|s| s.get("status"))
                                .and_then(Value::as_str)
                                .map(|s| match s {
                                    "error" => ToolStatus::Error,
                                    "completed" | "success" => ToolStatus::Success,
                                    _ => ToolStatus::Unknown,
                                });
                            assembler.add_tool_result(
                                call_id,
                                Some(tool_name.to_owned()),
                                output_val.and_then(raw_text),
                                msg_ts,
                                status,
                                crate::parser::Evidence::default(),
                            );
                        }
                    } else if let Some(text) = part_obj
                        .get("text")
                        .or_else(|| part_obj.get("content"))
                        .and_then(content_text)
                    {
                        text_parts.push(text);
                    }
                }
                if !text_parts.is_empty() {
                    assembler.add_message(role, text_parts.join("\n"), msg_ts, msg_id);
                }
            } else if let Some(text) = msg_obj
                .get("content")
                .or_else(|| msg_obj.get("text"))
                .and_then(content_text)
            {
                assembler.add_message(role, text, msg_ts, msg_id);
            }
        }
    }

    assembler
        .finish()
        .ok_or_else(|| vec![AdapterWarningCode::InvalidRecord])
}

fn parse_opencode_json(text: &str) -> Result<Vec<AgentSession>, Vec<AdapterWarningCode>> {
    let value: Value =
        serde_json::from_str(text).map_err(|_| vec![AdapterWarningCode::InvalidJson])?;
    let Some(object) = value.as_object() else {
        return Err(vec![AdapterWarningCode::InvalidRecord]);
    };
    if object.get("schema").and_then(Value::as_str) == Some("thendock.opencode.sessions.v1") {
        let Some(items) = object.get("sessions").and_then(Value::as_array) else {
            return Err(vec![AdapterWarningCode::UnknownSchema]);
        };
        let mut sessions = Vec::new();
        let mut warnings = Vec::new();
        for item in items {
            let Some(item_obj) = item.as_object() else {
                warnings.push(AdapterWarningCode::InvalidRecord);
                continue;
            };
            match parse_opencode_session_object(item_obj) {
                Ok(session) => sessions.push(session),
                Err(codes) => warnings.extend(codes),
            }
        }
        if sessions.is_empty() && !warnings.is_empty() {
            return Err(warnings);
        }
        return Ok(sessions);
    }
    let has_opencode_field = ["sessionID", "projectID", "directory", "messages", "time"]
        .iter()
        .any(|key| object.contains_key(*key));
    if !has_opencode_field {
        return Err(vec![AdapterWarningCode::UnknownSchema]);
    }
    parse_opencode_session_object(object).map(|session| vec![session])
}

fn parse_opencode_jsonl(text: &str) -> Result<AgentSession, Vec<AdapterWarningCode>> {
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
        let session_id = ["sessionID", "session_id", "id"]
            .iter()
            .find_map(|key| object.get(*key).and_then(Value::as_str))
            .filter(|v| !v.trim().is_empty());
        if let Some(session_id) = session_id {
            if assembler.is_none() {
                assembler = Some(SessionAssembler::new(AgentSource::OpenCode, session_id));
            }
        }
        let Some(assembler) = assembler.as_mut() else {
            warnings.push(AdapterWarningCode::MissingSessionId);
            continue;
        };
        if assembler.session.cwd.is_none() {
            assembler.session.cwd = object
                .get("directory")
                .or_else(|| object.get("cwd"))
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        assembler.apply_metadata(object);
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("message");
        let ts = timestamp_field(object, &["timestamp", "created_at"]);
        match kind {
            "session_meta" | "metadata" => {}
            "tool_call" | "tool" => {
                let tool_name = object
                    .get("name")
                    .or_else(|| object.get("tool"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let call_id = object
                    .get("callID")
                    .or_else(|| object.get("call_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let input_val = object.get("input").or_else(|| object.get("arguments"));
                let output_val = object.get("output");
                let event_id = call_id.clone().unwrap_or_else(|| {
                    format!(
                        "{}:tool:{}",
                        assembler.session.id,
                        assembler.session.tool_events.len() + 1
                    )
                });
                let evidence = tool_evidence(tool_name, &event_id, input_val, output_val);
                assembler.add_tool_call(
                    call_id,
                    tool_name,
                    input_val.and_then(raw_text),
                    ts,
                    evidence,
                );
            }
            _ => {
                if let Some(text) = object
                    .get("content")
                    .or_else(|| object.get("text"))
                    .and_then(content_text)
                {
                    let role = role_from(object.get("role"), kind);
                    assembler.add_message(role, text, ts, None);
                }
            }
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
