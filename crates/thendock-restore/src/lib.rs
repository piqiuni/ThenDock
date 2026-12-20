//! Preview-first restore planning and application adapters for ThenDock.

mod browser;
mod display;
mod engine;
mod installation;
mod launcher;
mod version;
mod vscode;

pub use browser::{
    BrowserAdapter, BrowserKind, BrowserSessionInspector, BrowserSessionQuery, BrowserSessionState,
    BrowserTabState, BrowserWindowState,
};
pub use display::{
    bounds_visible_on_any_display, fit_bounds_to_displays, AdaptedBounds, DisplayTopology,
    StaticDisplayTopology,
};
pub use engine::{
    attach_bounds_to_state, CancelToken, IdGenerator, RestoreAuthorizer, RestoreEngine,
    RestoreEngineConfig, RestoreReport, RestoreReportCounts, SequentialIdGenerator,
};
pub use installation::{AppKind, InstallationInfo, InstallationProbe, SystemInstallationProbe};
pub use launcher::{CommandSpec, LaunchOutcome, ProcessLauncher, SystemProcessLauncher};
pub use version::{
    assess_versioned_file, compare_version_evidence, evidence_content_hash, evidence_git_head,
    file_metadata_evidence, probe_directory, FileKind, FileMetadata, FileProbe, FileProbeResult,
    FileTargetCheck, ProbedVersion, SystemFileProbe, SystemVersionProbe, VersionAssessment,
    VersionProbe,
};
pub use vscode::{
    parse_editor_position, EditorPosition, EditorSessionInspector, EditorSessionState,
    EditorWindowState, OpenEditorFile, VSCodeAdapter,
};
