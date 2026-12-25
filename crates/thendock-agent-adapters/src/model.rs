use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thendock_core::{GitEvidence, Timestamp};

/// Supported read-only agent history sources.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum AgentSource {
    Codex,
    ClaudeCode,
    Cursor,
    #[serde(rename = "chatgpt_web")]
    ChatGptWeb,
    Antigravity,
    #[serde(rename = "opencode")]
    OpenCode,
    CherryStudio,
}

impl AgentSource {
    pub const ALL: [Self; 7] = [
        Self::Codex,
        Self::ClaudeCode,
        Self::Cursor,
        Self::ChatGptWeb,
        Self::Antigravity,
        Self::OpenCode,
        Self::CherryStudio,
    ];

    pub const fn adapter_id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::ClaudeCode => "claude_code",
            Self::Cursor => "cursor",
            Self::ChatGptWeb => "chatgpt_web",
            Self::Antigravity => "antigravity",
            Self::OpenCode => "opencode",
            Self::CherryStudio => "cherry_studio",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::ClaudeCode => "Claude Code",
            Self::Cursor => "Cursor",
            Self::ChatGptWeb => "ChatGPT Web",
            Self::Antigravity => "Antigravity (agy)",
            Self::OpenCode => "OpenCode",
            Self::CherryStudio => "Cherry Studio",
        }
    }

    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Codex => crate::CODEX_SESSIONS_ENV,
            Self::ClaudeCode => crate::CLAUDE_PROJECTS_ENV,
            Self::Cursor => crate::CURSOR_STORAGE_ENV,
            Self::ChatGptWeb => crate::AGENT_EXPORT_ENV,
            Self::Antigravity => crate::ANTIGRAVITY_DIR_ENV,
            Self::OpenCode => crate::OPENCODE_DIR_ENV,
            Self::CherryStudio => crate::CHERRY_STUDIO_DIR_ENV,
        }
    }

    pub fn from_adapter_id(id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|source| source.adapter_id() == id)
    }
}

impl fmt::Display for AgentSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.adapter_id())
    }
}

impl FromStr for AgentSource {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::from_adapter_id(value).ok_or_else(|| format!("unknown agent source: {value}"))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentMessage {
    pub id: String,
    pub role: AgentMessageRole,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Pending,
    Running,
    Success,
    Error,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FileOperation {
    Read,
    Added,
    Modified,
    Deleted,
    Referenced,
    #[default]
    Unknown,
}

/// Provenance for file and Git facts. Facts come only from explicit structured
/// fields or tool output, never from timestamp proximity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvidenceOrigin {
    ToolCall { event_id: String },
    ToolResult { event_id: String },
    MessageMetadata { message_id: String, field: String },
    SessionMetadata { field: String },
    StructuredExport { field: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileReference {
    pub path: String,
    #[serde(default)]
    pub operation: FileOperation,
    pub origin: EvidenceOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    InProgress,
    Completed,
    Blocked,
    Cancelled,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskProgress {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Timestamp>,
    pub origin: EvidenceOrigin,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitAttribution {
    pub evidence: GitEvidence,
    pub origin: EvidenceOrigin,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolEvent {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub status: ToolStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<Timestamp>,
    #[serde(default)]
    pub files: Vec<FileReference>,
    #[serde(default)]
    pub git: Vec<GitAttribution>,
    #[serde(default)]
    pub task_progress: Vec<TaskProgress>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentSession {
    pub id: String,
    pub source: AgentSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    #[serde(default)]
    pub messages: Vec<AgentMessage>,
    #[serde(default)]
    pub tool_events: Vec<ToolEvent>,
    #[serde(default)]
    pub task_progress: Vec<TaskProgress>,
    #[serde(default)]
    pub files: Vec<FileReference>,
    #[serde(default)]
    pub git_evidence: Vec<GitAttribution>,
}

impl AgentSession {
    pub fn observed_at(&self) -> Option<Timestamp> {
        self.updated_at.or(self.started_at)
    }

    /// Combines explicit Git facts into the single core value. Full provenance
    /// remains in `git_evidence`; missing facts stay absent.
    pub fn merged_git_evidence(&self) -> Option<GitEvidence> {
        if self.git_evidence.is_empty() {
            return None;
        }
        let mut merged = GitEvidence::default();
        for attribution in &self.git_evidence {
            if merged.repository.is_none() {
                merged.repository = attribution.evidence.repository.clone();
            }
            if merged.branch.is_none() {
                merged.branch = attribution.evidence.branch.clone();
            }
            if merged.worktree.is_none() {
                merged.worktree = attribution.evidence.worktree.clone();
            }
            if merged.commit.is_none() {
                merged.commit = attribution.evidence.commit.clone();
            }
        }
        if merged == GitEvidence::default() {
            None
        } else {
            Some(merged)
        }
    }
}
