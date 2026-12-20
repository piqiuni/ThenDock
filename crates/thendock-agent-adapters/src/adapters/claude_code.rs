use std::path::PathBuf;

use serde_json::Value;
use thendock_core::CapabilitySupport;

use crate::parser::{
    content_text, progress_from_value, raw_text, timestamp_field, tool_evidence, Evidence,
    SessionAssembler,
};
use crate::registry::AgentSourceAdapter;
use crate::{
    adapter_version, aggregate_warnings, degraded_capabilities, local_capabilities, AdapterLoad,
    AdapterWarningCode, AgentMessageRole, AgentSource, AgentSourceStatus, AuthorizationState,
    AvailabilityState, EvidenceOrigin, LocalAdapterConfig, SessionEntryState, ToolStatus,
    CLAUDE_PROJECTS_ENV,
};

#[derive(Debug, Clone)]
pub struct ClaudeCodeAdapter {
    config: LocalAdapterConfig,
}

impl ClaudeCodeAdapter {
    pub fn new(projects_dir: impl Into<PathBuf>) -> Self {
        Self {
            config: LocalAdapterConfig::explicit(projects_dir),
        }
    }

    pub fn unconfigured() -> Self {
        Self {
            config: LocalAdapterConfig::unconfigured(),
        }
    }

    pub fn from_env() -> Self {
        Self {
            config: LocalAdapterConfig::from_env(CLAUDE_PROJECTS_ENV),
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
            source: AgentSource::ClaudeCode,
            authorization,
            availability,
            capabilities,
            session_entry,
            version: adapter_version(AgentSource::ClaudeCode, self.config.app_version.as_deref()),
            access_override: None,
            reason: reason.map(str::to_owned),
        }
    }
}

impl AgentSourceAdapter for ClaudeCodeAdapter {
    fn source(&self) -> AgentSource {
        AgentSource::ClaudeCode
    }

    fn describe(&self) -> AgentSourceStatus {
        let capabilities = local_capabilities(
            CapabilitySupport::Supported,
            "read-only authorized Claude Code JSONL transcripts; open requires confirmation",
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
                Some("Claude Code local history access is not authorized or configured"),
            );
        }
        let path = self.config.path.as_ref().expect("checked above");
        if !path.exists() {
            return self.status(
                AuthorizationState::Authorized,
                AvailabilityState::Unavailable,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("configured Claude Code history location is unavailable"),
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
        let scan = crate::adapters::collect_history_files(path, "jsonl");
        if scan.missing {
            status.availability = AvailabilityState::Unavailable;
            status.capabilities = thendock_core::Capabilities::unknown();
            status.reason = Some("configured Claude Code history location is unavailable".into());
            return AdapterLoad {
                status,
                sessions: Vec::new(),
                warnings: Vec::new(),
            };
        }
        let mut warnings = scan.warnings;
        let mut sessions = Vec::new();
        for file in scan.files {
            match crate::adapters::read_history_file(&file) {
                Ok(text) => match parse_claude_file(&text) {
                    Ok(session) => {
                        if sessions
                            .iter()
                            .any(|item: &crate::AgentSession| item.id == session.id)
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
            status.availability = AvailabilityState::Unknown;
            status.capabilities = thendock_core::Capabilities::unknown();
            status.session_entry = SessionEntryState::Unknown;
            status.reason = Some("Claude Code transcripts could not be interpreted safely".into());
        } else if !warnings.is_empty() {
            status.availability = AvailabilityState::Degraded;
            status.capabilities = degraded_capabilities(CapabilitySupport::Supported);
            status.reason = Some("some Claude Code transcripts were skipped safely".into());
        }
        AdapterLoad {
            status,
            sessions,
            warnings,
        }
    }
}

fn claude_role(value: Option<&Value>, kind: &str) -> AgentMessageRole {
    match value.and_then(Value::as_str).unwrap_or(kind) {
        "user" => AgentMessageRole::User,
        "system" => AgentMessageRole::System,
        "tool" => AgentMessageRole::Tool,
        _ => AgentMessageRole::Assistant,
    }
}

fn parse_claude_file(text: &str) -> Result<crate::AgentSession, Vec<AdapterWarningCode>> {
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
        let session_id = ["sessionId", "session_id"]
            .iter()
            .find_map(|key| object.get(*key).and_then(Value::as_str));
        if let Some(session_id) = session_id {
            if assembler.is_none() {
                assembler = Some(SessionAssembler::new(AgentSource::ClaudeCode, session_id));
            }
        }
        let Some(assembler) = assembler.as_mut() else {
            warnings.push(AdapterWarningCode::MissingSessionId);
            continue;
        };
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if !matches!(
            kind,
            "user" | "assistant" | "system" | "progress" | "task_progress"
        ) {
            continue;
        }
        assembler.apply_metadata(object);
        let timestamp = timestamp_field(object, &["timestamp", "created_at"]).or_else(|| {
            object
                .get("message")
                .and_then(Value::as_object)
                .and_then(|message| timestamp_field(message, &["timestamp"]))
        });
        if matches!(kind, "user" | "assistant" | "system") {
            let message = object
                .get("message")
                .and_then(Value::as_object)
                .unwrap_or(object);
            let content = message.get("content").or_else(|| object.get("content"));
            let role = claude_role(message.get("role"), kind);
            let message_id = object
                .get("uuid")
                .or_else(|| message.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            if let Some(Value::Array(blocks)) = content {
                let mut text_parts = Vec::new();
                for block in blocks {
                    let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
                    if block_type == "text" {
                        if let Some(part) = block.get("text").and_then(Value::as_str) {
                            text_parts.push(part.to_owned());
                        }
                    } else if block_type == "tool_use" {
                        let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let call_id = block.get("id").and_then(Value::as_str).map(str::to_owned);
                        let input_value = block.get("input");
                        let input = input_value.and_then(raw_text);
                        let event_id = call_id.clone().unwrap_or_else(|| {
                            format!(
                                "{}:tool:{}",
                                assembler.session.id,
                                assembler.session.tool_events.len() + 1
                            )
                        });
                        let evidence = tool_evidence(name, &event_id, input_value, None);
                        assembler.add_tool_call(call_id, name, input, timestamp, evidence);
                    } else if block_type == "tool_result" {
                        let call_id = block
                            .get("tool_use_id")
                            .or_else(|| block.get("tool_use_Id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let top_level_result = object.get("toolUseResult");
                        let output_value = top_level_result.or_else(|| block.get("content"));
                        let output = output_value.and_then(raw_text);
                        let event_id = call_id.clone().unwrap_or_else(|| "tool-result".into());
                        let matched = call_id.as_deref().and_then(|id| {
                            assembler.session.tool_events.iter().find(|event| {
                                event.call_id.as_deref() == Some(id) || event.id == id
                            })
                        });
                        let (name, input) = matched
                            .map(|event| (event.name.clone(), event.input.clone()))
                            .unwrap_or_else(|| ("tool".into(), None));
                        let input_value = input
                            .as_deref()
                            .and_then(|text| serde_json::from_str::<Value>(text).ok());
                        let evidence =
                            tool_evidence(&name, &event_id, input_value.as_ref(), output_value);
                        let status =
                            block
                                .get("is_error")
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
                            Some(name),
                            output,
                            timestamp,
                            status,
                            evidence,
                        );
                    }
                }
                if !text_parts.is_empty() {
                    assembler.add_message(role, text_parts.join("\n"), timestamp, message_id);
                }
            } else if let Some(text) = content.and_then(content_text) {
                assembler.add_message(role, text, timestamp, message_id);
            }
        } else if matches!(kind, "progress" | "task_progress") {
            let origin = EvidenceOrigin::SessionMetadata {
                field: "task_progress".into(),
            };
            let index = assembler.session.task_progress.len();
            if let Some(progress) = progress_from_value(
                &Value::Object(object.clone()),
                &origin,
                &assembler.session.id,
                index,
            ) {
                assembler.add_explicit_evidence(Evidence {
                    progress: vec![progress],
                    ..Evidence::default()
                });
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
