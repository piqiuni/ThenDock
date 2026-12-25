use serde::{Deserialize, Serialize};
use thendock_core::{
    DisplayInfo, GitEvidence, RestoreTarget, Timestamp, VersionEvidence, WindowBounds,
};

/// Short-lived hints used only to correlate windows within one running process.
/// Neither value is ever used as a cross-restart stable identity.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowMatchingHints {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hwnd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// Raw window description supplied by a platform provider or synthetic test.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WindowInfo {
    pub app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_id: Option<String>,
    #[serde(default)]
    pub matching_hints: WindowMatchingHints,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<VersionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitEvidence>,
}

impl WindowInfo {
    pub fn new(app: impl Into<String>, stable_id: Option<String>) -> Self {
        Self {
            app: app.into(),
            title: None,
            stable_id,
            matching_hints: WindowMatchingHints::default(),
            focused: false,
            minimized: false,
            visible: true,
            bounds: None,
            virtual_desktop: None,
            restore: None,
            project: None,
            version: None,
            git: None,
        }
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_hints(mut self, hwnd: Option<u64>, pid: Option<u32>) -> Self {
        self.matching_hints = WindowMatchingHints { hwnd, pid };
        self
    }

    pub fn with_bounds(mut self, bounds: WindowBounds) -> Self {
        self.bounds = Some(bounds);
        self
    }

    pub fn with_virtual_desktop(mut self, desktop: impl Into<String>) -> Self {
        self.virtual_desktop = Some(desktop.into());
        self
    }

    pub fn with_minimized(mut self, minimized: bool) -> Self {
        self.minimized = minimized;
        self
    }

    pub fn with_focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    pub fn with_restore(mut self, restore: RestoreTarget) -> Self {
        self.restore = Some(restore);
        self
    }

    pub fn with_project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    pub fn with_version(mut self, version: VersionEvidence) -> Self {
        self.version = Some(version);
        self
    }

    pub fn with_git(mut self, git: GitEvidence) -> Self {
        self.git = Some(git);
        self
    }
}

/// Workspace inventory captured at one actual observation time.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<WindowInfo>,
    #[serde(default)]
    pub windows: Vec<WindowInfo>,
    #[serde(default)]
    pub displays: Vec<DisplayInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_desktop: Option<String>,
}

/// One lightweight provider poll.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProviderSample {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<WindowInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<bool>,
}

/// Asynchronous notification sent by a provider. Payload-free invalidations
/// let callbacks trigger a fresh sample without trusting callback timestamps.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ProviderEvent {
    ForegroundChanged(WindowInfo),
    ForegroundInvalidated,
}

/// Event accepted by the pure engine. `at` is passed separately to preserve
/// monotonic observation time even when a payload carries an older input time.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ActivityEvent {
    ForegroundChanged(Option<WindowInfo>),
    InputActivity { last_input_at: Timestamp },
    LockChanged(bool),
    Paused(bool),
}

/// Decoded payload stored on a `SourceKind::Activity` observation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActivitySegment {
    pub id: String,
    pub object_id: String,
    pub stable_id: Option<String>,
    pub app: String,
    pub title: Option<String>,
    pub start: Timestamp,
    pub end: Timestamp,
    pub observed_at: Timestamp,
    pub recorded_at: Timestamp,
    pub duration_ms: i64,
    pub day_key: String,
    pub split_index: u32,
    pub matching_hints: WindowMatchingHints,
    pub bounds: Option<WindowBounds>,
    pub virtual_desktop: Option<String>,
}

fn default_true() -> bool {
    true
}
