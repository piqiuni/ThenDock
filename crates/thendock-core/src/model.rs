use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{CoreError, CoreResult};

/// All persistence uses UTC. Display code converts to local time.
pub type Timestamp = DateTime<Utc>;

/// High-level source family used for filtering and per-source query results.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Activity,
    Workspace,
    Screen,
    Browser,
    Editor,
    Terminal,
    Office,
    Agent,
    File,
    Other,
}

impl fmt::Display for SourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = serde_json::to_value(self)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "other".to_owned());
        f.write_str(&text)
    }
}

/// Source family plus the concrete adapter and version basis.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceRef {
    pub kind: SourceKind,
    /// Concrete adapter, for example `chrome`, `vscode`, `codex` or `system`.
    pub adapter: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

impl SourceRef {
    pub fn new(kind: SourceKind, adapter: impl Into<String>) -> Self {
        Self {
            kind,
            adapter: adapter.into(),
            version: None,
        }
    }

    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
    }
}

/// Capability level reported by a source or adapter.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySupport {
    Supported,
    Partial,
    ViewOnly,
    Unsupported,
    Unknown,
}

/// Four independent capabilities every adapter must declare.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Capabilities {
    pub record: CapabilitySupport,
    pub search: CapabilitySupport,
    pub reopen: CapabilitySupport,
    pub locate: CapabilitySupport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl Capabilities {
    pub fn all_supported() -> Self {
        Self {
            record: CapabilitySupport::Supported,
            search: CapabilitySupport::Supported,
            reopen: CapabilitySupport::Supported,
            locate: CapabilitySupport::Supported,
            notes: None,
        }
    }

    pub fn view_only() -> Self {
        Self {
            record: CapabilitySupport::Supported,
            search: CapabilitySupport::Supported,
            reopen: CapabilitySupport::Unsupported,
            locate: CapabilitySupport::Unsupported,
            notes: None,
        }
    }

    pub fn unknown() -> Self {
        Self {
            record: CapabilitySupport::Unknown,
            search: CapabilitySupport::Unknown,
            reopen: CapabilitySupport::Unknown,
            locate: CapabilitySupport::Unknown,
            notes: None,
        }
    }
}

/// Evidence used to compare a historical object with its current version.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VersionEvidence {
    /// Examples: `file_metadata`, `git_head`, `app_version`, `content_hash`.
    pub kind: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<Timestamp>,
}

/// Git facts attached only when they were explicitly observed or reported.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// Recovery entry. It says what could be reopened; it never means the target
/// has already been reopened or that file contents were backed up.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RestoreTarget {
    /// Examples: `url`, `file`, `workspace`, `directory`, `office_document`,
    /// `agent_session`.
    pub kind: String,
    /// URL, canonical path, session id or other adapter-specific identifier.
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_group: Option<String>,
    /// Position inside the target: line/column, sheet/cell, slide or scroll.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    /// Remote destination metadata only. Credentials must never be stored here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_target: Option<String>,
    #[serde(default)]
    pub metadata: Value,
}

impl Default for RestoreTarget {
    fn default() -> Self {
        Self {
            kind: String::new(),
            value: String::new(),
            app: None,
            profile: None,
            window_id: None,
            tab_group: None,
            position: None,
            workspace_root: None,
            remote_target: None,
            metadata: Value::Null,
        }
    }
}

/// Structured observation tied to a stable object identity and real time.
///
/// Optional fields that are absent mean "unknown", never "inferred". Window
/// handles and process ids, when present in payloads, are short-lived matching
/// hints and must not be used as cross-restart object identities.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Observation {
    pub id: String,
    pub device_id: String,
    pub source: SourceRef,
    /// Stable object identity such as canonical path, URL, workspace id or
    /// session id. Never use a bare window handle across restarts.
    pub object_id: String,
    /// When the source actually observed this fact.
    pub observed_at: Timestamp,
    /// When ThenDock stored this record.
    pub recorded_at: Timestamp,
    pub capabilities: Capabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    /// Text that is explicitly allowed to be indexed for this observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub searchable_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<VersionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<RestoreTarget>,
    #[serde(default)]
    pub payload: Value,
}

impl Observation {
    pub fn payload_as<T: serde::de::DeserializeOwned>(&self) -> CoreResult<T> {
        serde_json::from_value(self.payload.clone()).map_err(CoreError::from)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DisplayInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<WindowBounds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_factor: Option<f64>,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WindowSnapshot {
    pub app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Stable identity when one is known. `pid` is only a short-lived hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub minimized: bool,
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<WindowBounds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_desktop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<RestoreTarget>,
}

/// Periodic list of foreground, background and minimized windows.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceSnapshot {
    pub id: String,
    pub device_id: String,
    pub observed_at: Timestamp,
    pub recorded_at: Timestamp,
    #[serde(default)]
    pub windows: Vec<WindowSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_desktop: Option<String>,
    #[serde(default)]
    pub displays: Vec<DisplayInfo>,
}

/// Visual evidence is separate from structured observations. The blob is
/// stored encrypted by a `BlobStore`; `blob_id` is an opaque key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VisualEvidence {
    pub id: String,
    pub device_id: String,
    pub display_id: String,
    /// Actual sample time, which can precede the query time.
    pub captured_at: Timestamp,
    pub recorded_at: Timestamp,
    pub blob_id: String,
    pub content_hash: String,
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
    /// When a frame was deduplicated, still keep this sample row and point it
    /// at the original evidence that owns the pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<String>,
    /// Derived OCR text, present only when OCR was enabled at processing time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_text: Option<String>,
    #[serde(default)]
    pub related_observation_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GapReason {
    Paused,
    Locked,
    Idle,
    PrivacyExcluded,
    PrivacyUncertain,
    CaptureError,
    Disabled,
    Shutdown,
    Crash,
    Budget,
    HighLoad,
    Battery,
    Gaming,
    Presentation,
    Unknown,
}

/// Missing interval. `detail` must describe a safe reason only; never put
/// sensitive titles, URLs, paths, OCR text or credentials here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Gap {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub start: Timestamp,
    pub end: Timestamp,
    pub reason: GapReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Local import format used by synthetic tests and `thendock import`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SyntheticScene {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub observations: Vec<Observation>,
    #[serde(default)]
    pub snapshots: Vec<WorkspaceSnapshot>,
    #[serde(default)]
    pub visual_evidence: Vec<VisualEvidence>,
    #[serde(default)]
    pub gaps: Vec<Gap>,
}

impl Default for SyntheticScene {
    fn default() -> Self {
        Self {
            schema_version: default_schema_version(),
            observations: Vec::new(),
            snapshots: Vec::new(),
            visual_evidence: Vec::new(),
            gaps: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportReport {
    #[serde(default)]
    pub observations_inserted: usize,
    #[serde(default)]
    pub snapshots_inserted: usize,
    #[serde(default)]
    pub visual_evidence_inserted: usize,
    #[serde(default)]
    pub gaps_inserted: usize,
    #[serde(default)]
    pub duplicates_skipped: usize,
}

/// Filter used for explicit, confirmed deletions. Empty fields match all.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeleteFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeleteReport {
    #[serde(default)]
    pub observations: usize,
    #[serde(default)]
    pub snapshots: usize,
    #[serde(default)]
    pub visual_evidence: usize,
    #[serde(default)]
    pub gaps: usize,
    #[serde(default)]
    pub derived_items: usize,
    #[serde(default)]
    pub cancelled_tasks: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoreStats {
    #[serde(default)]
    pub observations: usize,
    #[serde(default)]
    pub snapshots: usize,
    #[serde(default)]
    pub visual_evidence: usize,
    #[serde(default)]
    pub gaps: usize,
}

fn default_true() -> bool {
    true
}

fn default_schema_version() -> u32 {
    1
}
