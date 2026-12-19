use serde::{Deserialize, Serialize};

use crate::{Gap, Observation, SourceKind, Timestamp, VisualEvidence, WorkspaceSnapshot};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct TimeRange {
    pub from: Timestamp,
    pub to: Timestamp,
}

/// Point-in-time context query. Implementations must only select records with
/// `observed_at <= at` and report the real sampling time and time delta.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContextQuery {
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceKind>,
}

impl ContextQuery {
    pub fn at(at: Timestamp) -> Self {
        Self {
            at,
            device_id: None,
            source: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ObservationHit {
    pub observation: Observation,
    /// `query_at - observed_at`, in seconds. Always >= 0.
    pub delta_seconds: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SnapshotHit {
    pub snapshot: WorkspaceSnapshot,
    /// `query_at - observed_at`, in seconds. Always >= 0.
    pub delta_seconds: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VisualEvidenceHit {
    pub evidence: VisualEvidence,
    /// `query_at - captured_at`, in seconds. Always >= 0.
    pub delta_seconds: i64,
}

/// Result of a point-in-time query. Empty lists plus `missing_sources` make
/// absence explicit instead of silently filling gaps with later records.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContextResult {
    pub query_at: Timestamp,
    #[serde(default)]
    pub observations: Vec<ObservationHit>,
    #[serde(default)]
    pub snapshots: Vec<SnapshotHit>,
    #[serde(default)]
    pub visual_evidence: Vec<VisualEvidenceHit>,
    #[serde(default)]
    pub gaps: Vec<Gap>,
    #[serde(default)]
    pub missing_sources: Vec<SourceKind>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SearchQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchHit {
    pub observation: Observation,
    #[serde(default)]
    pub matched_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VisualSearchHit {
    pub evidence: VisualEvidence,
    pub matched_field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchResult {
    pub query: SearchQuery,
    #[serde(default)]
    pub observations: Vec<SearchHit>,
    #[serde(default)]
    pub visual_evidence: Vec<VisualSearchHit>,
}
