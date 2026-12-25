//! Preview-first restore planning and application adapters for ThenDock.

mod browser;
mod creative;
mod display;
mod engine;
mod explorer;
mod installation;
mod launcher;
mod native;
mod obsidian;
mod version;
mod vscode;
#[cfg(windows)]
mod windows_native;
mod zed;
mod zotero;

pub use browser::{
    BrowserAdapter, BrowserKind, BrowserOsBackend, BrowserOsSnapshot, BrowserOsTab,
    BrowserOsWindow, BrowserSessionInspector, BrowserSessionQuery, BrowserSessionState,
    BrowserTabState, BrowserWindowState, NativeBrowserInspector,
};
pub use creative::{validate_creative_project_path, CreativeApp, CreativeProjectAdapter};
pub use display::{
    bounds_visible_on_any_display, fit_bounds_to_displays, AdaptedBounds, DisplayTopology,
    StaticDisplayTopology,
};
pub use engine::{
    attach_bounds_to_state, CancelToken, IdGenerator, RestoreAuthorizer, RestoreEngine,
    RestoreEngineConfig, RestoreReport, RestoreReportCounts, SequentialIdGenerator,
};
pub use explorer::{validate_local_folder, FileExplorerAdapter};
pub use installation::{AppKind, InstallationInfo, InstallationProbe, SystemInstallationProbe};
pub use launcher::{CommandSpec, LaunchOutcome, ProcessLauncher, SystemProcessLauncher};
pub use obsidian::{build_obsidian_open_uri, validate_obsidian_uri, ObsidianAdapter};
pub use version::{
    assess_versioned_file, compare_version_evidence, evidence_content_hash, evidence_git_head,
    file_metadata_evidence, probe_directory, FileKind, FileMetadata, FileProbe, FileProbeResult,
    FileTargetCheck, ProbedVersion, SystemFileProbe, SystemVersionProbe, VersionAssessment,
    VersionProbe,
};
pub use vscode::{
    parse_editor_position, EditorOsBackend, EditorOsProfile, EditorOsSnapshot, EditorOsWindow,
    EditorPosition, EditorSessionInspector, EditorSessionState, EditorWindowState,
    NativeEditorInspector, OpenEditorFile, VSCodeAdapter,
};
#[cfg(windows)]
pub use windows_native::WindowsNativeOsBackend;
pub use zed::ZedAdapter;
pub use zotero::{build_zotero_uri, validate_zotero_uri, ZoteroAdapter};
