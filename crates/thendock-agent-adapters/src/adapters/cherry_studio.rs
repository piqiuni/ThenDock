use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::{Map, Value};
use thendock_core::CapabilitySupport;

use crate::parser::{content_text, parse_timestamp, timestamp_field, SessionAssembler};
use crate::registry::AgentSourceAdapter;
use crate::{
    adapter_version, aggregate_warnings, degraded_capabilities, local_capabilities, AdapterLoad,
    AdapterWarningCode, AgentMessageRole, AgentSession, AgentSource, AgentSourceStatus,
    AuthorizationState, AvailabilityState, LocalAdapterConfig, SessionEntryState,
    CHERRY_STUDIO_DIR_ENV,
};

#[derive(Debug, Clone)]
pub struct CherryStudioAdapter {
    config: LocalAdapterConfig,
}

impl CherryStudioAdapter {
    pub fn new(history_path: impl Into<PathBuf>) -> Self {
        Self {
            config: LocalAdapterConfig::explicit(history_path),
        }
    }

    pub fn unconfigured() -> Self {
        Self {
            config: LocalAdapterConfig::unconfigured(),
        }
    }

    pub fn from_env() -> Self {
        Self {
            config: LocalAdapterConfig::from_env(CHERRY_STUDIO_DIR_ENV),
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
            source: AgentSource::CherryStudio,
            authorization,
            availability,
            capabilities,
            session_entry,
            version: adapter_version(
                AgentSource::CherryStudio,
                self.config.app_version.as_deref(),
            ),
            access_override: None,
            reason: reason.map(str::to_owned),
        }
    }
}

impl AgentSourceAdapter for CherryStudioAdapter {
    fn source(&self) -> AgentSource {
        AgentSource::CherryStudio
    }

    fn describe(&self) -> AgentSourceStatus {
        let capabilities = local_capabilities(
            CapabilitySupport::ViewOnly,
            "read-only authorized Cherry Studio backups and exports; never resends messages or imports provider keys",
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
                Some("Cherry Studio local history access is not authorized or configured"),
            );
        }
        let path = self.config.path.as_ref().expect("checked above");
        if !path.exists() {
            return self.status(
                AuthorizationState::Authorized,
                AvailabilityState::Unavailable,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("configured Cherry Studio history location is unavailable"),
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
        let json_scan = crate::adapters::collect_history_files(path, "json");
        let jsonl_scan = crate::adapters::collect_history_files(path, "jsonl");
        if json_scan.missing && jsonl_scan.missing {
            status.availability = AvailabilityState::Unavailable;
            status.capabilities = thendock_core::Capabilities::unknown();
            status.session_entry = SessionEntryState::Unknown;
            status.reason = Some("configured Cherry Studio history location is unavailable".into());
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
            if file
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
            {
                continue;
            }
            match crate::adapters::read_history_file(&file) {
                Ok(text) => match parse_cherry_studio_json(&text) {
                    Ok(parsed) => {
                        for session in parsed {
                            push_unique_session(&mut sessions, &mut warnings, session);
                        }
                    }
                    Err(codes) => warnings.extend(codes),
                },
                Err(code) => warnings.push(code),
            }
        }
        for file in jsonl_scan.files {
            if file
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            {
                continue;
            }
            match crate::adapters::read_history_file(&file) {
                Ok(text) => match parse_cherry_studio_jsonl(&text) {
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
                Some("Cherry Studio session history could not be interpreted safely".into());
        } else if !warnings.is_empty() {
            status.availability = AvailabilityState::Degraded;
            status.capabilities = degraded_capabilities(CapabilitySupport::ViewOnly);
            status.reason = Some("some Cherry Studio history records were skipped safely".into());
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

fn is_forbidden_secret_field(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "providers" | "apikey" | "api_key" | "settings" | "llm" | "tokens"
    )
}

fn extract_id(object: &Map<String, Value>) -> Option<&str> {
    ["topic_id", "session_id", "conversation_id", "id"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty())
}

fn cherry_role(value: Option<&Value>) -> AgentMessageRole {
    match value
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("user" | "human") => AgentMessageRole::User,
        Some("system" | "developer") => AgentMessageRole::System,
        Some("tool") => AgentMessageRole::Tool,
        _ => AgentMessageRole::Assistant,
    }
}

fn cherry_timestamp(object: &Map<String, Value>) -> Option<thendock_core::Timestamp> {
    timestamp_field(
        object,
        &[
            "createdAt",
            "updatedAt",
            "created_at",
            "updated_at",
            "timestamp",
        ],
    )
}

fn block_text(block: &Map<String, Value>) -> Option<String> {
    let block_type = block
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    // Explicitly skip image/base64/file binary blocks.
    if let Some(kind) = block_type.as_deref() {
        if matches!(kind, "image" | "file" | "error" | "citation") {
            return None;
        }
        if !matches!(kind, "main_text" | "text" | "thinking") {
            return None;
        }
    }
    block
        .get("content")
        .or_else(|| block.get("text"))
        .and_then(content_text)
}

fn build_block_maps(
    raw_blocks: Option<&Value>,
) -> (HashMap<String, String>, HashMap<String, Vec<String>>) {
    let mut by_id = HashMap::new();
    let mut by_message = HashMap::new();
    let Some(items) = raw_blocks.and_then(Value::as_array) else {
        return (by_id, by_message);
    };
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(text) = block_text(obj) else {
            continue;
        };
        if let Some(id) = obj.get("id").and_then(Value::as_str) {
            by_id.insert(id.to_owned(), text.clone());
        }
        if let Some(msg_id) = obj
            .get("messageId")
            .or_else(|| obj.get("message_id"))
            .and_then(Value::as_str)
        {
            by_message
                .entry(msg_id.to_owned())
                .or_insert_with(Vec::new)
                .push(text);
        }
    }
    (by_id, by_message)
}

fn extract_message_text(
    msg_obj: &Map<String, Value>,
    msg_id: Option<&str>,
    blocks_by_id: &HashMap<String, String>,
    blocks_by_message: &HashMap<String, Vec<String>>,
) -> Option<String> {
    if let Some(text) = msg_obj
        .get("content")
        .or_else(|| msg_obj.get("text"))
        .and_then(content_text)
    {
        return Some(text);
    }
    let mut parts = Vec::new();
    if let Some(inline_blocks) = msg_obj.get("blocks").and_then(Value::as_array) {
        for block in inline_blocks {
            if let Some(block_obj) = block.as_object() {
                if let Some(text) = block_text(block_obj) {
                    parts.push(text);
                }
            } else if let Some(block_id) = block.as_str() {
                if let Some(text) = blocks_by_id.get(block_id) {
                    parts.push(text.clone());
                }
            }
        }
    }
    if parts.is_empty() {
        if let Some(block_ids) = msg_obj
            .get("blockIds")
            .or_else(|| msg_obj.get("block_ids"))
            .and_then(Value::as_array)
        {
            for id_val in block_ids {
                if let Some(id) = id_val.as_str() {
                    if let Some(text) = blocks_by_id.get(id) {
                        parts.push(text.clone());
                    }
                }
            }
        }
    }
    if parts.is_empty() {
        if let Some(id) = msg_id {
            if let Some(msg_parts) = blocks_by_message.get(id) {
                parts.extend(msg_parts.iter().cloned());
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn sanitize_metadata(object: &Map<String, Value>) -> Map<String, Value> {
    // Only copy allowlisted non-secret session metadata fields.
    let mut clean = Map::new();
    for (key, value) in object {
        if is_forbidden_secret_field(key) {
            continue;
        }
        if matches!(
            key.as_str(),
            "title"
                | "name"
                | "project"
                | "cwd"
                | "app_version"
                | "started_at"
                | "updated_at"
                | "created_at"
                | "timestamp"
                | "createdAt"
                | "updatedAt"
        ) {
            clean.insert(key.clone(), value.clone());
        }
    }
    clean
}

fn parse_topic_object(
    object: &Map<String, Value>,
    blocks_by_id: &HashMap<String, String>,
    blocks_by_message: &HashMap<String, Vec<String>>,
) -> Result<AgentSession, AdapterWarningCode> {
    let Some(session_id) = extract_id(object) else {
        return Err(AdapterWarningCode::MissingSessionId);
    };
    let mut assembler = SessionAssembler::new(AgentSource::CherryStudio, session_id);
    let safe_meta = sanitize_metadata(object);
    assembler.apply_metadata(&safe_meta);
    if let Some(started) = timestamp_field(object, &["createdAt", "created_at", "started_at"]) {
        assembler.session.started_at.get_or_insert(started);
    }
    if let Some(updated) = timestamp_field(object, &["updatedAt", "updated_at", "timestamp"]) {
        assembler.session.updated_at.get_or_insert(updated);
    }
    if let Some(messages) = object.get("messages").and_then(Value::as_array) {
        for message in messages {
            let Some(msg_obj) = message.as_object() else {
                continue;
            };
            let msg_id = msg_obj.get("id").and_then(Value::as_str);
            let Some(text) = extract_message_text(msg_obj, msg_id, blocks_by_id, blocks_by_message)
            else {
                continue;
            };
            let role = cherry_role(msg_obj.get("role"));
            let ts = cherry_timestamp(msg_obj);
            assembler.add_message(role, text, ts, msg_id.map(str::to_owned));
        }
    }
    assembler.finish().ok_or(AdapterWarningCode::InvalidRecord)
}

fn parse_cherry_studio_json(text: &str) -> Result<Vec<AgentSession>, Vec<AdapterWarningCode>> {
    let value: Value =
        serde_json::from_str(text).map_err(|_| vec![AdapterWarningCode::InvalidJson])?;
    let Some(object) = value.as_object() else {
        return Err(vec![AdapterWarningCode::InvalidRecord]);
    };
    if let Some(schema) = object.get("schema").and_then(Value::as_str) {
        if schema != "thendock.cherry_studio.session.v1" {
            return Err(vec![AdapterWarningCode::UnknownSchema]);
        }
    }

    let mut sessions = Vec::new();
    let mut warnings = Vec::new();

    if let Some(indexed_db) = object.get("indexedDB").and_then(Value::as_object) {
        let (blocks_by_id, blocks_by_message) = build_block_maps(indexed_db.get("message_blocks"));
        if let Some(topics) = indexed_db.get("topics").and_then(Value::as_array) {
            for topic in topics {
                match topic.as_object() {
                    Some(topic_obj) => {
                        match parse_topic_object(topic_obj, &blocks_by_id, &blocks_by_message) {
                            Ok(session) => sessions.push(session),
                            Err(code) => warnings.push(code),
                        }
                    }
                    None => warnings.push(AdapterWarningCode::InvalidRecord),
                }
            }
            if !sessions.is_empty() || !warnings.is_empty() {
                return if sessions.is_empty() {
                    Err(warnings)
                } else {
                    Ok(sessions)
                };
            }
        }
    }

    let (blocks_by_id, blocks_by_message) = build_block_maps(object.get("message_blocks"));
    for key in ["topics", "conversations", "sessions"] {
        if let Some(items) = object.get(key).and_then(Value::as_array) {
            for item in items {
                match item.as_object() {
                    Some(item_obj) => {
                        match parse_topic_object(item_obj, &blocks_by_id, &blocks_by_message) {
                            Ok(session) => sessions.push(session),
                            Err(code) => warnings.push(code),
                        }
                    }
                    None => warnings.push(AdapterWarningCode::InvalidRecord),
                }
            }
            return if sessions.is_empty() {
                if warnings.is_empty() {
                    warnings.push(AdapterWarningCode::UnknownSchema);
                }
                Err(warnings)
            } else {
                Ok(sessions)
            };
        }
    }

    if !object.contains_key("messages") {
        return Err(vec![AdapterWarningCode::UnknownSchema]);
    }
    match parse_topic_object(object, &blocks_by_id, &blocks_by_message) {
        Ok(session) => Ok(vec![session]),
        Err(code) => Err(vec![code]),
    }
}

fn parse_cherry_studio_jsonl(text: &str) -> Result<AgentSession, Vec<AdapterWarningCode>> {
    let mut assembler: Option<SessionAssembler> = None;
    let mut warnings = Vec::new();
    let empty_blocks = HashMap::new();
    let empty_by_msg = HashMap::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            warnings.push(AdapterWarningCode::InvalidJson);
            continue;
        };
        let Some(object) = value.as_object() else {
            warnings.push(AdapterWarningCode::InvalidRecord);
            continue;
        };
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if matches!(kind, "session_meta" | "topic_meta" | "metadata") {
            if let Some(session_id) = extract_id(object) {
                if assembler.is_none() {
                    assembler = Some(SessionAssembler::new(AgentSource::CherryStudio, session_id));
                }
            }
            if let Some(assembler) = assembler.as_mut() {
                let safe_meta = sanitize_metadata(object);
                assembler.apply_metadata(&safe_meta);
                if let Some(started) = cherry_timestamp(object) {
                    assembler.session.started_at.get_or_insert(started);
                }
            }
            continue;
        }
        if assembler.is_none() {
            if let Some(session_id) = extract_id(object) {
                assembler = Some(SessionAssembler::new(AgentSource::CherryStudio, session_id));
            }
        }
        let Some(assembler) = assembler.as_mut() else {
            warnings.push(AdapterWarningCode::MissingSessionId);
            continue;
        };
        if matches!(kind, "message" | "user" | "assistant" | "system") {
            let msg_id = object.get("id").and_then(Value::as_str);
            if let Some(text) = extract_message_text(object, msg_id, &empty_blocks, &empty_by_msg) {
                let role = object
                    .get("role")
                    .map(|val| cherry_role(Some(val)))
                    .unwrap_or_else(|| cherry_role(Some(&Value::String(kind.to_owned()))));
                let ts = object
                    .get("timestamp")
                    .or_else(|| object.get("createdAt"))
                    .or_else(|| object.get("created_at"))
                    .and_then(parse_timestamp);
                assembler.add_message(role, text, ts, msg_id.map(str::to_owned));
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
