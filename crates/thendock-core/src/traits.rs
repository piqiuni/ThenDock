use chrono::Utc;

use crate::{
    Capabilities, ContextQuery, ContextResult, CoreResult, DeleteFilter, DeleteReport, Gap,
    ImportReport, Observation, RestoreItemResult, RestorePlanItem, SearchQuery, SearchResult,
    SyntheticScene, TimeRange, Timestamp, VisualEvidence, WorkspaceSnapshot,
};

/// Injectable clock for deterministic tests.
pub trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Utc::now()
    }
}

/// Persistence and query contract shared by the CLI, GUI, MCP and capture
/// modules. Implementations return `false` from insert methods when an id
/// already exists, which makes scene import idempotent.
pub trait ContextStore: Send + Sync {
    fn insert_observation(&self, observation: &Observation) -> CoreResult<bool>;
    fn insert_workspace_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool>;
    fn insert_visual_evidence(&self, evidence: &VisualEvidence) -> CoreResult<bool>;
    fn insert_gap(&self, gap: &Gap) -> CoreResult<bool>;
    fn import_scene(&self, scene: &SyntheticScene) -> CoreResult<ImportReport>;

    fn query_context(&self, query: &ContextQuery) -> CoreResult<ContextResult>;
    fn search(&self, query: &SearchQuery) -> CoreResult<SearchResult>;
    fn list_gaps(&self, range: &TimeRange) -> CoreResult<Vec<Gap>>;
    fn delete(&self, filter: &DeleteFilter) -> CoreResult<DeleteReport>;
    fn stats(&self) -> CoreResult<crate::StoreStats>;
}

/// Encrypted blob abstraction for screenshots and other binary evidence.
pub trait BlobStore: Send + Sync {
    /// Encrypts plaintext before persisting it under `id`.
    fn put(&self, id: &str, plaintext: &[u8]) -> CoreResult<()>;
    /// Returns decrypted plaintext. Unauthorized access fails before any
    /// content is returned.
    fn get(&self, id: &str) -> CoreResult<Vec<u8>>;
    fn delete(&self, id: &str) -> CoreResult<()>;
    fn exists(&self, id: &str) -> CoreResult<bool>;
}

/// Every application adapter implements these four stages. `preview` must be
/// side-effect free. `execute` runs only after an explicit confirmed plan.
/// When execution times out or is uncertain it should return `Unknown`; the
/// caller calls `verify` before any retry.
pub trait RestoreAdapter: Send + Sync {
    fn adapter_id(&self) -> &str;
    fn capabilities(&self) -> Capabilities;
    fn can_handle(&self, observation: &Observation) -> bool;
    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem>;
    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult>;
    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult>;
}
