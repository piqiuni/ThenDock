use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use thendock_core::CapabilitySupport;

use crate::parser::finalize_session;
use crate::registry::AgentSourceAdapter;
use crate::{
    adapter_version, aggregate_warnings, degraded_capabilities, local_capabilities, AdapterLoad,
    AdapterWarningCode, AgentSession, AgentSource, AgentSourceStatus, AuthorizationState,
    AvailabilityState, LocalAdapterConfig, SessionEntryState, CURSOR_STORAGE_ENV,
};

#[derive(Debug, Clone, Copy)]
enum CursorFormat {
    Sqlite,
    Json,
}

#[derive(Debug, Clone)]
pub struct CursorAdapter {
    config: LocalAdapterConfig,
    format: Option<CursorFormat>,
}

impl CursorAdapter {
    pub fn new(storage_path: impl Into<PathBuf>) -> Self {
        Self {
            config: LocalAdapterConfig::explicit(storage_path),
            format: None,
        }
    }

    pub fn new_sqlite(storage_path: impl Into<PathBuf>) -> Self {
        Self {
            config: LocalAdapterConfig::explicit(storage_path),
            format: Some(CursorFormat::Sqlite),
        }
    }

    pub fn new_json(export_path: impl Into<PathBuf>) -> Self {
        Self {
            config: LocalAdapterConfig::explicit(export_path),
            format: Some(CursorFormat::Json),
        }
    }

    pub fn unconfigured() -> Self {
        Self {
            config: LocalAdapterConfig::unconfigured(),
            format: None,
        }
    }

    pub fn from_env() -> Self {
        Self {
            config: LocalAdapterConfig::from_env(CURSOR_STORAGE_ENV),
            format: None,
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

    fn format_for_path(&self, path: &Path) -> Option<CursorFormat> {
        if let Some(format) = self.format {
            return Some(format);
        }
        if path.is_dir() {
            if path.join("state.vscdb").is_file() {
                return Some(CursorFormat::Sqlite);
            }
            if path.join("cursor_sessions.json").is_file() {
                return Some(CursorFormat::Json);
            }
            return None;
        }
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        if name.eq_ignore_ascii_case("state.vscdb")
            || matches!(
                extension.to_ascii_lowercase().as_str(),
                "db" | "sqlite" | "sqlite3"
            )
        {
            Some(CursorFormat::Sqlite)
        } else if extension.eq_ignore_ascii_case("json") {
            Some(CursorFormat::Json)
        } else {
            None
        }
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
            source: AgentSource::Cursor,
            authorization,
            availability,
            capabilities,
            session_entry,
            version: adapter_version(AgentSource::Cursor, self.config.app_version.as_deref()),
            access_override: None,
            reason: reason.map(str::to_owned),
        }
    }
}

fn parse_cursor_session(
    value: &Value,
    expected_id: Option<&str>,
) -> Result<AgentSession, AdapterWarningCode> {
    let Some(object) = value.as_object() else {
        return Err(AdapterWarningCode::InvalidRecord);
    };
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .ok_or(AdapterWarningCode::MissingSessionId)?;
    if id.trim().is_empty() || expected_id.is_some_and(|expected| expected != id) {
        return Err(AdapterWarningCode::InvalidRecord);
    }
    if let Some(source) = object.get("source") {
        if source.as_str() != Some(AgentSource::Cursor.adapter_id()) {
            return Err(AdapterWarningCode::InvalidRecord);
        }
    }
    let mut normalized = object.clone();
    normalized
        .entry("source")
        .or_insert_with(|| Value::String(AgentSource::Cursor.adapter_id().into()));
    let session: AgentSession = serde_json::from_value(Value::Object(normalized))
        .map_err(|_| AdapterWarningCode::InvalidRecord)?;
    finalize_session(session).ok_or(AdapterWarningCode::InvalidRecord)
}

fn load_sqlite(
    path: &Path,
    sessions: &mut Vec<AgentSession>,
    warnings: &mut Vec<AdapterWarningCode>,
) {
    let Ok(connection) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        warnings.push(AdapterWarningCode::UnreadableEntry);
        return;
    };
    let Ok(mut statement) =
        connection.prepare("SELECT id, content_json FROM agent_sessions ORDER BY id")
    else {
        warnings.push(AdapterWarningCode::UnreadableEntry);
        return;
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        warnings.push(AdapterWarningCode::UnreadableEntry);
        return;
    };
    for row in rows {
        let Ok((id, content)) = row else {
            warnings.push(AdapterWarningCode::UnreadableEntry);
            continue;
        };
        match serde_json::from_str::<Value>(&content)
            .map_err(|_| AdapterWarningCode::InvalidJson)
            .and_then(|value| parse_cursor_session(&value, Some(&id)))
        {
            Ok(session) => sessions.push(session),
            Err(code) => warnings.push(code),
        }
    }
}

fn load_json(
    path: &Path,
    sessions: &mut Vec<AgentSession>,
    warnings: &mut Vec<AdapterWarningCode>,
) {
    let text = match crate::adapters::read_history_file(path) {
        Ok(text) => text,
        Err(code) => {
            warnings.push(code);
            return;
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(_) => {
            warnings.push(AdapterWarningCode::InvalidJson);
            return;
        }
    };
    let recognized = value.as_object().is_some_and(|object| {
        object.get("schema").and_then(Value::as_str) == Some("thendock.cursor.sessions.v1")
            && object.get("schema_version").and_then(Value::as_u64) == Some(1)
    });
    let Some(items) = value
        .get("sessions")
        .and_then(Value::as_array)
        .filter(|_| recognized)
    else {
        warnings.push(AdapterWarningCode::UnknownSchema);
        return;
    };
    for item in items {
        match parse_cursor_session(item, None) {
            Ok(session) => sessions.push(session),
            Err(code) => warnings.push(code),
        }
    }
}

fn sqlite_schema_check(path: &Path) -> Result<bool, ()> {
    let connection =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|_| ())?;
    let table_exists: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'agent_sessions'",
            [],
            |row| row.get(0),
        )
        .map_err(|_| ())?;
    if table_exists == 0 {
        return Ok(false);
    }
    let mut statement = connection
        .prepare("PRAGMA table_info(agent_sessions)")
        .map_err(|_| ())?;
    let columns: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|_| ())?
        .filter_map(Result::ok)
        .collect();
    Ok(columns.iter().any(|column| column == "id")
        && columns.iter().any(|column| column == "content_json"))
}

impl AgentSourceAdapter for CursorAdapter {
    fn source(&self) -> AgentSource {
        AgentSource::Cursor
    }

    fn describe(&self) -> AgentSourceStatus {
        let capabilities = local_capabilities(
            CapabilitySupport::ViewOnly,
            "read-only Cursor snapshot; no verified session entry is available",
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
                Some("Cursor storage access is not authorized or configured"),
            );
        }
        let path = self.config.path.as_ref().expect("checked above");
        if !path.exists() {
            return self.status(
                AuthorizationState::Authorized,
                AvailabilityState::Unavailable,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("configured Cursor storage location is unavailable"),
            );
        }
        let Some(format) = self.format_for_path(path) else {
            return self.status(
                AuthorizationState::Authorized,
                AvailabilityState::Unknown,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("unrecognized Cursor storage layout; no sessions were guessed"),
            );
        };
        if matches!(format, CursorFormat::Sqlite) && !matches!(sqlite_schema_check(path), Ok(true))
        {
            return self.status(
                AuthorizationState::Authorized,
                AvailabilityState::Unknown,
                thendock_core::Capabilities::unknown(),
                SessionEntryState::Unknown,
                Some("unrecognized Cursor SQLite schema; no sessions were guessed"),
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
        let Some((format, backend_path)) = self.resolve_backend_path(path) else {
            return AdapterLoad {
                status,
                sessions: Vec::new(),
                warnings: Vec::new(),
            };
        };
        let mut warnings = Vec::new();
        let mut sessions = Vec::new();
        match format {
            CursorFormat::Sqlite => load_sqlite(&backend_path, &mut sessions, &mut warnings),
            CursorFormat::Json => load_json(&backend_path, &mut sessions, &mut warnings),
        }
        let warnings = aggregate_warnings(warnings);
        if !warnings.is_empty() && sessions.is_empty() {
            status.availability = AvailabilityState::Unknown;
            status.capabilities = thendock_core::Capabilities::unknown();
            status.session_entry = SessionEntryState::Unknown;
            status.reason = Some("Cursor session data could not be interpreted safely".into());
        } else if !warnings.is_empty() {
            status.availability = AvailabilityState::Degraded;
            status.capabilities = degraded_capabilities(CapabilitySupport::ViewOnly);
            status.reason = Some("some Cursor session records were skipped safely".into());
        }
        AdapterLoad {
            status,
            sessions,
            warnings,
        }
    }
}

impl CursorAdapter {
    fn resolve_backend_path(&self, path: &Path) -> Option<(CursorFormat, PathBuf)> {
        let format = self.format_for_path(path)?;
        if path.is_dir() {
            let file = match format {
                CursorFormat::Sqlite => path.join("state.vscdb"),
                CursorFormat::Json => path.join("cursor_sessions.json"),
            };
            file.is_file().then_some((format, file))
        } else {
            Some((format, path.to_path_buf()))
        }
    }
}
