//! Shared contracts for ThenDock.
//!
//! This crate is the integration surface between the store, capture modules,
//! adapters, UI, CLI and MCP server. It contains data types and traits only;
//! implementations live in the feature crates.

mod error;
mod model;
mod permission;
mod privacy;
mod query;
mod restore;
mod traits;

pub use error::{CoreError, CoreResult};
pub use model::{
    Capabilities, CapabilitySupport, DeleteFilter, DeleteReport, DisplayInfo, Gap, GapReason,
    GitEvidence, ImportReport, Observation, RestoreTarget, SourceKind, SourceRef, StoreStats,
    SyntheticScene, Timestamp, VersionEvidence, VisualEvidence, WindowBounds, WindowSnapshot,
    WorkspaceSnapshot,
};
pub use permission::{
    AgentGrant, AuditAction, AuditEvent, AuditOutcome, PermissionScope, PermissionSet, Principal,
    PrincipalKind,
};
pub use privacy::{ExclusionKind, ExclusionRule, PrivacyDecision, RecordingState, RetentionPolicy};
pub use query::{
    ContextQuery, ContextResult, ObservationHit, SearchHit, SearchQuery, SearchResult, SnapshotHit,
    TimeRange, VisualEvidenceHit, VisualSearchHit,
};
pub use restore::{
    RestoreConfirmation, RestoreDisposition, RestoreItemResult, RestorePlan, RestorePlanItem,
    RestoreStatus, VersionDiff,
};
pub use traits::{BlobStore, Clock, ContextStore, RestoreAdapter, SystemClock};
