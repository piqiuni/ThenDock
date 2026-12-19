use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExclusionKind {
    Process,
    WindowTitle,
    Website,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExclusionRule {
    pub id: String,
    pub kind: ExclusionKind,
    pub pattern: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub builtin: bool,
}

impl ExclusionRule {
    pub fn new(
        id: impl Into<String>,
        kind: ExclusionKind,
        pattern: impl Into<String>,
        builtin: bool,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            pattern: pattern.into(),
            enabled: true,
            builtin,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecordingState {
    Active,
    Paused,
    Locked,
    Idle,
}

/// Outcome of privacy screening before capture or persistence. A negative
/// decision carries a safe reason only, never the sensitive content itself.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrivacyDecision {
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PrivacyDecision {
    pub fn allow() -> Self {
        Self {
            allowed: true,
            reason: None,
        }
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            allowed: false,
            reason: Some(reason.into()),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetentionPolicy {
    /// Default 30 days.
    pub days: u32,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self { days: 30 }
    }
}

fn default_true() -> bool {
    true
}
