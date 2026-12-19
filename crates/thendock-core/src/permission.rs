use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{SourceKind, Timestamp};

/// Separate authority scopes shared by GUI, CLI, MCP and adapters.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum PermissionScope {
    /// Titles, timestamps, apps and other metadata needed for authorized search.
    SearchMetadata,
    /// Original screenshot pixels.
    ReadScreenshot,
    /// Conversation bodies, prompts and replies.
    ReadConversationContent,
    /// File contents beyond metadata.
    ReadFileContent,
    /// Reopening a target after a confirmed preview.
    Restore,
    /// Deleting history.
    Delete,
    /// Overwriting an existing file or record.
    Overwrite,
    /// Managing agents, plugins, policies and grants.
    Manage,
}

pub type PermissionSet = BTreeSet<PermissionScope>;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    User,
    Cli,
    Mcp,
    Agent,
    Plugin,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Principal {
    pub id: String,
    pub kind: PrincipalKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// Per-agent grant. External agents default to metadata search only when a
/// grant exists, and never inherit user-level write permissions implicitly.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentGrant {
    pub principal_id: String,
    #[serde(default)]
    pub permissions: PermissionSet,
    #[serde(default)]
    pub source_filter: Vec<SourceKind>,
    #[serde(default)]
    pub project_filter: Vec<String>,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
}

impl AgentGrant {
    pub fn allows(&self, scope: PermissionScope, now: Timestamp) -> bool {
        if self.revoked {
            return false;
        }
        if self.expires_at.is_some_and(|expires| expires <= now) {
            return false;
        }
        self.permissions.contains(&scope)
    }

    pub fn read_only_metadata(principal_id: impl Into<String>) -> Self {
        let mut permissions = PermissionSet::new();
        permissions.insert(PermissionScope::SearchMetadata);
        Self {
            principal_id: principal_id.into(),
            permissions,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuditAction {
    ContextQuery,
    Search,
    ReadEvidence,
    ReadScreenshot,
    ReadContent,
    RestorePreview,
    RestoreConfirm,
    Delete,
    Overwrite,
    GrantChanged,
    Revoke,
    AiQuery,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Allowed,
    Denied,
    Cancelled,
    Failed,
    Unknown,
}

/// Minimal audit record. `detail` is metadata only: no prompt, reply, OCR,
/// document body, screenshot or credential may ever be placed here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditEvent {
    pub id: String,
    pub at: Timestamp,
    pub principal_id: String,
    pub action: AuditAction,
    pub outcome: AuditOutcome,
    #[serde(default)]
    pub object_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
