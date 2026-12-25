//! Resource governance, module lifecycle, crash recovery and benchmark
//! reporting for ThenDock Beta.

pub mod error;
pub mod lifecycle;
pub mod maintenance;
pub mod policy;
pub mod recovery;
pub mod report;
pub mod storage;

pub use error::{ResourceError, ResourceResult};
pub use lifecycle::{
    FakeModule, LifecycleOperation, ManagedModule, ModuleActionOutcome, ModuleLifecyclePhase,
    ModuleLifecycleReport, ModuleManager, ModuleResourceObservation, ModuleResources,
    ModuleSnapshot,
};
pub use maintenance::{DeletionLedger, IndexCandidate, RebuildPlan};
pub use policy::{
    DegradationTrigger, GovernanceDecision, ModuleAvailability, ModuleBlockReason,
    ModuleStateSnapshot, ModuleStateSource, ResourceBudgets, ResourceGovernor, ResourceModule,
    ResourcePolicy, ResourcePreset, ResourceSignals,
};
pub use recovery::{RecoveryOutcome, RunMarker, RunMarkerState};
pub use report::{
    build_report, render_markdown, sanitize_text, BenchmarkDataset, BenchmarkMetadata,
    BenchmarkReport, BudgetCheck, DataOrigin, ResourceSample, ScenarioKind, ScenarioReport,
    ScenarioRun, SummaryStats,
};
pub use storage::{
    estimate_monthly_storage, MonthlyStorageEstimate, StorageBreakdown, StorageProfile,
};
