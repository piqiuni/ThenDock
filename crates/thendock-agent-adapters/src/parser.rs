use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Map, Value};
use thendock_core::{GitEvidence, Timestamp};

use crate::{
    AgentMessage, AgentMessageRole, AgentSession, AgentSource, EvidenceOrigin, FileOperation,
    FileReference, GitAttribution, TaskProgress, TaskStatus, ToolEvent, ToolStatus,
};

pub(crate) fn parse_timestamp(value: &Value) -> Option<Timestamp> {
    match value {
        Value::String(text) => DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|parsed| parsed.with_timezone(&Utc)),
        Value::Number(number) => {
            let raw = number.as_f64()?;
            if !raw.is_finite() {
                return None;
            }
            if raw.abs() >= 100_000_000_000.0 {
                let millis = raw as i64;
                Utc.timestamp_millis_opt(millis).single()
            } else {
                let seconds = raw.floor() as i64;
                let nanos = ((raw - raw.floor()) * 1_000_000_000.0).round() as u32;
                Utc.timestamp_opt(seconds, nanos.min(999_999_999)).single()
            }
        }
        _ => None,
    }
}

pub(crate) fn timestamp_field(object: &Map<String, Value>, keys: &[&str]) -> Option<Timestamp> {
    keys.iter()
        .find_map(|key| object.get(*key).and_then(parse_timestamp))
}

pub(crate) fn content_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()).filter(|text| !text.is_empty()),
        Value::Array(items) => {
            let parts: Vec<_> = items.iter().filter_map(content_text).collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        Value::Object(object) => {
            for key in ["text", "output_text", "input_text", "content", "parts"] {
                if let Some(text) = object.get(key).and_then(content_text) {
                    return Some(text);
                }
            }
            None
        }
        _ => None,
    }
}

pub(crate) fn raw_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => serde_json::to_string(other).ok(),
    }
}

pub(crate) fn parse_json_text(value: &Value) -> Option<Value> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                serde_json::from_str(trimmed).ok()
            } else {
                None
            }
        }
        Value::Object(_) | Value::Array(_) => Some(value.clone()),
        _ => None,
    }
}

#[derive(Default)]
pub(crate) struct Evidence {
    pub files: Vec<FileReference>,
    pub git: Vec<GitAttribution>,
    pub progress: Vec<TaskProgress>,
}

impl Evidence {
    fn extend(&mut self, other: Evidence) {
        for file in other.files {
            if !self.files.contains(&file) {
                self.files.push(file);
            }
        }
        for item in other.git {
            if !self.git.contains(&item) {
                self.git.push(item);
            }
        }
        for item in other.progress {
            if !self.progress.iter().any(|existing| existing.id == item.id) {
                self.progress.push(item);
            }
        }
    }
}

fn parse_operation(value: Option<&Value>, default: FileOperation) -> FileOperation {
    let Some(text) = value.and_then(Value::as_str) else {
        return default;
    };
    match text.to_ascii_lowercase().as_str() {
        "read" | "read_file" | "view" => FileOperation::Read,
        "add" | "added" | "create" | "created" | "write_file" => FileOperation::Added,
        "edit" | "edited" | "modify" | "modified" | "write" | "written" | "edit_file" => {
            FileOperation::Modified
        }
        "delete" | "deleted" | "remove" | "removed" | "delete_file" => FileOperation::Deleted,
        "reference" | "referenced" | "mention" => FileOperation::Referenced,
        _ => FileOperation::Unknown,
    }
}

fn file_from_value(
    value: &Value,
    origin: &EvidenceOrigin,
    default_operation: FileOperation,
) -> Option<FileReference> {
    match value {
        Value::String(path) if !path.is_empty() => Some(FileReference {
            path: path.clone(),
            operation: default_operation,
            origin: origin.clone(),
            content_hash: None,
        }),
        Value::Object(object) => {
            let path = ["path", "file_path", "file", "notebook_path"]
                .iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str))?;
            if path.is_empty() {
                return None;
            }
            Some(FileReference {
                path: path.into(),
                operation: parse_operation(
                    object.get("operation").or_else(|| object.get("action")),
                    default_operation,
                ),
                origin: origin.clone(),
                content_hash: ["sha256", "content_hash", "hash"]
                    .iter()
                    .find_map(|key| object.get(*key).and_then(Value::as_str))
                    .map(str::to_owned),
            })
        }
        _ => None,
    }
}

pub(crate) fn git_from_value(
    value: &Value,
    origin: &EvidenceOrigin,
    evidence: &mut GitEvidence,
) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let mut found = false;
    for (target, keys) in [
        (&mut evidence.repository, &["repository", "repo"][..]),
        (&mut evidence.branch, &["branch"][..]),
        (&mut evidence.worktree, &["worktree", "work_tree"][..]),
        (&mut evidence.commit, &["commit", "head"][..]),
    ] {
        if target.is_none() {
            if let Some(text) = keys
                .iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str))
            {
                *target = Some(text.into());
                found = true;
            }
        }
    }
    let _ = origin;
    found
}

fn parse_task_status(value: Option<&Value>) -> TaskStatus {
    match value
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("pending" | "todo") => TaskStatus::Pending,
        Some("in_progress" | "in-progress" | "running" | "active") => TaskStatus::InProgress,
        Some("completed" | "complete" | "done" | "success") => TaskStatus::Completed,
        Some("blocked") => TaskStatus::Blocked,
        Some("cancelled" | "canceled") => TaskStatus::Cancelled,
        _ => TaskStatus::Unknown,
    }
}

pub(crate) fn progress_from_value(
    value: &Value,
    origin: &EvidenceOrigin,
    event_id: &str,
    index: usize,
) -> Option<TaskProgress> {
    match value {
        Value::String(label) if !label.is_empty() => Some(TaskProgress {
            id: format!("{event_id}:progress:{index}"),
            label: label.clone(),
            status: TaskStatus::Unknown,
            updated_at: None,
            origin: origin.clone(),
        }),
        Value::Object(object) => {
            let label = ["label", "text", "step", "title", "message"]
                .iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str))?;
            Some(TaskProgress {
                id: object
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{event_id}:progress:{index}")),
                label: label.into(),
                status: parse_task_status(object.get("status")),
                updated_at: timestamp_field(object, &["updated_at", "timestamp", "at"]),
                origin: origin.clone(),
            })
        }
        _ => None,
    }
}

pub(crate) fn parse_patch_files(text: &str, origin: &EvidenceOrigin) -> Vec<FileReference> {
    let mut files = Vec::new();
    for line in text.lines() {
        for (prefix, operation) in [
            ("*** Add File: ", FileOperation::Added),
            ("*** Update File: ", FileOperation::Modified),
            ("*** Delete File: ", FileOperation::Deleted),
        ] {
            if let Some(path) = line.strip_prefix(prefix).map(str::trim) {
                if !path.is_empty() {
                    files.push(FileReference {
                        path: path.into(),
                        operation,
                        origin: origin.clone(),
                        content_hash: None,
                    });
                }
            }
        }
    }
    files
}

pub(crate) fn extract_explicit_evidence(
    value: &Value,
    origin: &EvidenceOrigin,
    tool_name: Option<&str>,
) -> Evidence {
    let Some(object) = value.as_object() else {
        return Evidence::default();
    };
    let mut output = Evidence::default();
    let tool_lower = tool_name.unwrap_or_default().to_ascii_lowercase();
    let default_op = if tool_lower.contains("read") {
        FileOperation::Read
    } else if tool_lower.contains("edit")
        || tool_lower.contains("write")
        || tool_lower.contains("patch")
    {
        FileOperation::Modified
    } else {
        FileOperation::Referenced
    };
    if tool_name.is_some() {
        for key in ["file_path", "notebook_path", "path"] {
            if let Some(path) = object.get(key).and_then(Value::as_str) {
                if let Some(file) = file_from_value(&Value::String(path.into()), origin, default_op)
                {
                    output.files.push(file);
                }
            }
        }
    }
    for key in ["files", "file_references"] {
        if let Some(value) = object.get(key) {
            let values: Vec<_> = match value {
                Value::Array(items) => items.iter().collect(),
                _ => vec![value],
            };
            for item in values {
                if let Some(file) = file_from_value(item, origin, default_op) {
                    output.files.push(file);
                }
            }
        }
    }
    let mut git = GitEvidence::default();
    for key in ["git", "git_evidence"] {
        if let Some(value) = object.get(key) {
            let values: Vec<_> = match value {
                Value::Array(items) => items.iter().collect(),
                _ => vec![value],
            };
            for item in values {
                git_from_value(item, origin, &mut git);
            }
        }
    }
    let mut direct = Map::new();
    for (target, keys) in [
        ("repository", ["git_repository"].as_slice()),
        ("branch", ["git_branch"].as_slice()),
        ("worktree", ["git_worktree"].as_slice()),
        ("commit", ["git_commit"].as_slice()),
    ] {
        for key in keys {
            if let Some(value) = object.get(*key).cloned() {
                direct.insert(target.into(), value);
                break;
            }
        }
    }
    git_from_value(&Value::Object(direct), origin, &mut git);
    if git != GitEvidence::default() {
        output.git.push(GitAttribution {
            evidence: git,
            origin: origin.clone(),
        });
    }
    for key in ["task_progress", "progress", "plan"] {
        if let Some(value) = object.get(key) {
            let values: Vec<_> = match value {
                Value::Array(items) => items.iter().collect(),
                _ => vec![value],
            };
            for (index, item) in values.into_iter().enumerate() {
                let event_id = match origin {
                    EvidenceOrigin::ToolCall { event_id }
                    | EvidenceOrigin::ToolResult { event_id } => event_id.as_str(),
                    _ => "session",
                };
                if let Some(item) = progress_from_value(item, origin, event_id, index) {
                    output.progress.push(item);
                }
            }
        }
    }
    output
}

fn is_hex_commit(text: &str) -> bool {
    (7..=64).contains(&text.len()) && text.chars().all(|ch| ch.is_ascii_hexdigit())
}

pub(crate) fn git_from_command_output(
    command: &str,
    output: &str,
    origin: &EvidenceOrigin,
) -> Option<GitAttribution> {
    let tokens: Vec<_> = command.split_whitespace().collect();
    let git_index = tokens.iter().position(|token| {
        *token == "git"
            || token.ends_with("/git")
            || token.ends_with("\\git.exe")
            || *token == "git.exe"
    })?;
    let mut index = git_index + 1;
    while index < tokens.len() && tokens[index].starts_with('-') {
        if ["-C", "-c", "--git-dir", "--work-tree"].contains(&tokens[index]) {
            index += 2;
        } else {
            index += 1;
        }
    }
    let subcommand = *tokens.get(index)?;
    let args = &tokens[index + 1..];
    let lines: Vec<_> = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let first = *lines.first()?;
    if first.starts_with("fatal:") || first.starts_with("error:") {
        return None;
    }
    let mut evidence = GitEvidence::default();
    match subcommand {
        "rev-parse" => {
            if args.contains(&"--show-toplevel") {
                evidence.worktree = Some(first.into());
            } else if args.contains(&"--git-common-dir") || args.contains(&"--absolute-git-dir") {
                evidence.repository = Some(first.into());
            } else if args.contains(&"--show-current")
                || (args.contains(&"--abbrev-ref") && args.contains(&"HEAD"))
                || (args.contains(&"--symbolic-full-name") && args.contains(&"HEAD"))
            {
                if first != "HEAD" {
                    evidence.branch = Some(first.trim_start_matches("refs/heads/").into());
                }
            } else if args.contains(&"HEAD") && is_hex_commit(first) {
                evidence.commit = Some(first.into());
            }
        }
        "branch" if args.contains(&"--show-current") => {
            evidence.branch = Some(first.into());
        }
        "status"
            if args.iter().any(|arg| {
                *arg == "-sb" || *arg == "--short" || arg.starts_with("--porcelain")
            }) =>
        {
            if let Some(header) = lines.iter().find(|line| line.starts_with("## ")) {
                let body = header.trim_start_matches("## ").trim();
                if body.starts_with("No commits yet on ") {
                    evidence.branch = Some(body.trim_start_matches("No commits yet on ").into());
                } else if !body.starts_with("HEAD (no branch)") {
                    evidence.branch = Some(
                        body.split("...")
                            .next()
                            .unwrap_or(body)
                            .split_whitespace()
                            .next()
                            .unwrap_or(body)
                            .into(),
                    );
                }
            }
        }
        "worktree" if args.first() == Some(&"list") => {
            for line in lines {
                if let Some(value) = line.strip_prefix("worktree ") {
                    if evidence.worktree.is_none() {
                        evidence.worktree = Some(value.into());
                    }
                } else if let Some(value) = line.strip_prefix("HEAD ") {
                    if is_hex_commit(value) && evidence.commit.is_none() {
                        evidence.commit = Some(value.into());
                    }
                } else if let Some(value) = line.strip_prefix("branch ") {
                    if evidence.branch.is_none() {
                        evidence.branch = Some(value.trim_start_matches("refs/heads/").into());
                    }
                }
            }
        }
        _ => {}
    }
    (evidence != GitEvidence::default()).then(|| GitAttribution {
        evidence,
        origin: origin.clone(),
    })
}

pub(crate) struct SessionAssembler {
    pub session: AgentSession,
    message_seq: usize,
    tool_seq: usize,
}

impl SessionAssembler {
    pub fn new(source: AgentSource, id: impl Into<String>) -> Self {
        Self {
            session: AgentSession {
                id: id.into(),
                source,
                title: None,
                project: None,
                cwd: None,
                uri: None,
                started_at: None,
                updated_at: None,
                app_version: None,
                messages: Vec::new(),
                tool_events: Vec::new(),
                task_progress: Vec::new(),
                files: Vec::new(),
                git_evidence: Vec::new(),
            },
            message_seq: 0,
            tool_seq: 0,
        }
    }

    pub fn apply_metadata(&mut self, object: &Map<String, Value>) {
        if self.session.title.is_none() {
            self.session.title = ["title", "name"]
                .iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str))
                .map(str::to_owned);
        }
        if self.session.project.is_none() {
            self.session.project = object
                .get("project")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if self.session.cwd.is_none() {
            self.session.cwd = object.get("cwd").and_then(Value::as_str).map(str::to_owned);
        }
        if self.session.uri.is_none() {
            self.session.uri = ["uri", "url"]
                .iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str))
                .map(str::to_owned);
        }
        if self.session.app_version.is_none() {
            self.session.app_version = ["app_version", "cli_version"]
                .iter()
                .find_map(|key| object.get(*key).and_then(Value::as_str))
                .map(str::to_owned);
        }
        let started = timestamp_field(
            object,
            &["started_at", "created_at", "create_time", "timestamp"],
        );
        let updated = timestamp_field(object, &["updated_at", "last_updated_at", "update_time"]);
        if self.session.started_at.is_none() {
            self.session.started_at = started;
        }
        if self.session.updated_at.is_none() {
            self.session.updated_at = updated;
        }
        let evidence = extract_explicit_evidence(
            &Value::Object(object.clone()),
            &EvidenceOrigin::SessionMetadata {
                field: "structured_metadata".into(),
            },
            None,
        );
        self.absorb_session_evidence(evidence);
    }

    fn absorb_session_evidence(&mut self, evidence: Evidence) {
        for file in evidence.files {
            if !self.session.files.contains(&file) {
                self.session.files.push(file);
            }
        }
        for item in evidence.git {
            if !self.session.git_evidence.contains(&item) {
                self.session.git_evidence.push(item);
            }
        }
        for item in evidence.progress {
            if !self
                .session
                .task_progress
                .iter()
                .any(|existing| existing.id == item.id)
            {
                self.session.task_progress.push(item);
            }
        }
    }

    pub fn add_message(
        &mut self,
        role: AgentMessageRole,
        text: impl Into<String>,
        created_at: Option<Timestamp>,
        id: Option<String>,
    ) {
        let text = text.into();
        if text.is_empty() {
            return;
        }
        self.message_seq += 1;
        self.session.messages.push(AgentMessage {
            id: id.unwrap_or_else(|| format!("{}:message:{}", self.session.id, self.message_seq)),
            role,
            text,
            created_at,
        });
    }

    pub fn add_tool_call(
        &mut self,
        call_id: Option<String>,
        name: impl Into<String>,
        input: Option<String>,
        started_at: Option<Timestamp>,
        mut evidence: Evidence,
    ) -> String {
        self.tool_seq += 1;
        let id = call_id
            .clone()
            .unwrap_or_else(|| format!("{}:tool:{}", self.session.id, self.tool_seq));
        if let Some(existing) = self
            .session
            .tool_events
            .iter_mut()
            .find(|event| event.call_id == call_id && call_id.is_some() || event.id == id)
        {
            existing.name = name.into();
            existing.input = input;
            existing.started_at = started_at;
            for file in evidence.files {
                if !existing.files.contains(&file) {
                    existing.files.push(file);
                }
            }
            for item in evidence.git {
                if !existing.git.contains(&item) {
                    existing.git.push(item);
                }
            }
            for item in evidence.progress {
                if !existing
                    .task_progress
                    .iter()
                    .any(|known| known.id == item.id)
                {
                    existing.task_progress.push(item);
                }
            }
            return existing.id.clone();
        }
        let name = name.into();
        self.session.tool_events.push(ToolEvent {
            id: id.clone(),
            call_id,
            name,
            status: ToolStatus::Pending,
            input,
            output: None,
            started_at,
            completed_at: None,
            files: std::mem::take(&mut evidence.files),
            git: std::mem::take(&mut evidence.git),
            task_progress: std::mem::take(&mut evidence.progress),
        });
        id
    }

    pub fn add_tool_result(
        &mut self,
        call_id: Option<String>,
        name: Option<String>,
        output: Option<String>,
        completed_at: Option<Timestamp>,
        status: Option<ToolStatus>,
        evidence: Evidence,
    ) {
        let Some(call_id) = call_id else {
            self.tool_seq += 1;
            let mut event = ToolEvent {
                id: format!("{}:tool-result:{}", self.session.id, self.tool_seq),
                call_id: None,
                name: name.unwrap_or_else(|| "unknown".into()),
                status: status.unwrap_or(ToolStatus::Unknown),
                input: None,
                output,
                started_at: None,
                completed_at,
                files: Vec::new(),
                git: Vec::new(),
                task_progress: Vec::new(),
            };
            Self::append_tool_evidence(&mut event, evidence, &mut self.session);
            self.session.tool_events.push(event);
            return;
        };
        if let Some(index) = self.session.tool_events.iter().position(|event| {
            event.call_id.as_deref() == Some(call_id.as_str()) || event.id == call_id
        }) {
            let mut event = self.session.tool_events.remove(index);
            event.output = output;
            event.completed_at = completed_at;
            event.status = status.unwrap_or(ToolStatus::Unknown);
            Self::append_tool_evidence(&mut event, evidence, &mut self.session);
            self.session.tool_events.insert(index, event);
        } else {
            let mut event = ToolEvent {
                id: call_id.clone(),
                call_id: Some(call_id),
                name: name.unwrap_or_else(|| "unknown".into()),
                status: status.unwrap_or(ToolStatus::Unknown),
                input: None,
                output,
                started_at: None,
                completed_at,
                files: Vec::new(),
                git: Vec::new(),
                task_progress: Vec::new(),
            };
            Self::append_tool_evidence(&mut event, evidence, &mut self.session);
            self.session.tool_events.push(event);
        }
    }

    fn append_tool_evidence(event: &mut ToolEvent, evidence: Evidence, session: &mut AgentSession) {
        for file in evidence.files {
            if !event.files.contains(&file) {
                event.files.push(file.clone());
            }
            if !session.files.contains(&file) {
                session.files.push(file);
            }
        }
        for item in evidence.git {
            if !event.git.contains(&item) {
                event.git.push(item.clone());
            }
            if !session.git_evidence.contains(&item) {
                session.git_evidence.push(item);
            }
        }
        for item in evidence.progress {
            if !event
                .task_progress
                .iter()
                .any(|existing| existing.id == item.id)
            {
                event.task_progress.push(item.clone());
            }
            if !session
                .task_progress
                .iter()
                .any(|existing| existing.id == item.id)
            {
                session.task_progress.push(item);
            }
        }
    }

    pub fn add_explicit_evidence(&mut self, evidence: Evidence) {
        self.absorb_session_evidence(evidence);
    }

    pub fn finish(self) -> Option<AgentSession> {
        finalize_session(self.session)
    }
}

pub(crate) fn finalize_session(mut session: AgentSession) -> Option<AgentSession> {
    if session.id.trim().is_empty() {
        return None;
    }
    for event in &session.tool_events {
        for file in &event.files {
            if !session.files.contains(file) {
                session.files.push(file.clone());
            }
        }
        for item in &event.git {
            if !session.git_evidence.contains(item) {
                session.git_evidence.push(item.clone());
            }
        }
        for item in &event.task_progress {
            if !session
                .task_progress
                .iter()
                .any(|existing| existing.id == item.id)
            {
                session.task_progress.push(item.clone());
            }
        }
    }
    let mut times: Vec<Timestamp> = Vec::new();
    for message in &session.messages {
        if let Some(time) = message.created_at {
            times.push(time);
        }
    }
    for event in &session.tool_events {
        if let Some(time) = event.started_at.or(event.completed_at) {
            times.push(time);
        }
    }
    for item in &session.task_progress {
        if let Some(time) = item.updated_at {
            times.push(time);
        }
    }
    if let Some(first) = times.iter().min().copied() {
        session.started_at.get_or_insert(first);
    }
    if let Some(last) = times.iter().max().copied() {
        session.updated_at.get_or_insert(last);
    }
    session.observed_at().map(|_| session)
}

pub(crate) fn tool_evidence(
    tool_name: &str,
    event_id: &str,
    input: Option<&Value>,
    output: Option<&Value>,
) -> Evidence {
    let mut evidence = Evidence::default();
    let call_origin = EvidenceOrigin::ToolCall {
        event_id: event_id.into(),
    };
    let result_origin = EvidenceOrigin::ToolResult {
        event_id: event_id.into(),
    };
    if let Some(input) = input {
        let parsed_input = parse_json_text(input);
        let structured_input = parsed_input.as_ref().unwrap_or(input);
        evidence.extend(extract_explicit_evidence(
            structured_input,
            &call_origin,
            Some(tool_name),
        ));
        let patch_text = structured_input
            .get("input")
            .and_then(Value::as_str)
            .or_else(|| structured_input.get("patch").and_then(Value::as_str))
            .or_else(|| input.as_str());
        if let Some(text) = patch_text {
            for file in parse_patch_files(text, &call_origin) {
                if !evidence.files.contains(&file) {
                    evidence.files.push(file);
                }
            }
        }
    }
    if let Some(output) = output {
        let parsed = parse_json_text(output).unwrap_or_else(|| output.clone());
        evidence.extend(extract_explicit_evidence(
            &parsed,
            &result_origin,
            Some(tool_name),
        ));
        let parsed_input = input.and_then(parse_json_text);
        let command = input.and_then(|value| {
            let structured = parsed_input.as_ref().unwrap_or(value);
            ["command", "cmd"]
                .iter()
                .find_map(|key| structured.get(*key).and_then(Value::as_str))
        });
        let output_text = content_text(output).or_else(|| raw_text(output));
        if let (Some(command), Some(output_text)) = (command, output_text) {
            if let Some(git) = git_from_command_output(command, &output_text, &result_origin) {
                if !evidence.git.contains(&git) {
                    evidence.git.push(git);
                }
            }
        }
    }
    evidence
}
