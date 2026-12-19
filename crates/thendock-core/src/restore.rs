use serde::{Deserialize, Serialize};

use crate::{SourceKind, Timestamp, VersionEvidence};

/// Preview disposition for one selected item.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RestoreDisposition {
    Reopenable,
    ViewOnly,
    NeedsConfirmation,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VersionDiff {
    pub changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<VersionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<VersionEvidence>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RestorePlanItem {
    pub id: String,
    pub observation_id: String,
    pub adapter_id: String,
    pub title: String,
    pub source_kind: SourceKind,
    pub disposition: RestoreDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Human-readable action that would run only after explicit confirmation.
    pub proposed_action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_diff: Option<VersionDiff>,
}

/// Preview-only plan. Building or cancelling a plan must have no side effects.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RestorePlan {
    pub id: String,
    pub created_at: Timestamp,
    #[serde(default)]
    pub items: Vec<RestorePlanItem>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RestoreStatus {
    Succeeded,
    Skipped,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoreItemResult {
    pub item_id: String,
    pub status: RestoreStatus,
    pub message: String,
    /// True when the adapter or engine verified the resulting state.
    #[serde(default)]
    pub verified: bool,
}

/// Confirmation binds execution to a previewed plan and selected items.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoreConfirmation {
    pub plan_id: String,
    pub approved_item_ids: Vec<String>,
    pub confirmed_at: Timestamp,
    /// Required for overwrite or other destructive actions.
    #[serde(default)]
    pub second_confirmation: bool,
}
