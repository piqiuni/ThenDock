//! Offline local management panel for ThenDock.
//!
//! The crate owns only the UI boundary. It reads through the shared
//! [`thendock_core::ContextStore`] and [`thendock_core::BlobStore`] contracts,
//! so the same query and authorization behavior can be shared with the CLI.

mod assets;
pub mod demo;
pub mod hotkey;
pub mod lifecycle;
pub mod modules;
pub mod ocr;
mod restore;
pub mod server;
pub mod session;
pub mod settings;
pub mod shell;
pub mod timeline;

pub use assets::{
    APP_JS, INDEX_HTML, MODULES_PANEL_JS, QUICK_SEARCH_CSS, QUICK_SEARCH_HTML, QUICK_SEARCH_JS,
    RESTORE_PANEL_JS, SHELL_BRIDGE_JS, STYLES_CSS,
};
pub use demo::{MemoryBlobStore, MemoryContextStore};
pub use hotkey::{
    platform_hotkey_registrar, GlobalHotkey, GlobalHotkeyRegistrar, HotkeyCallback, HotkeyError,
    HotkeyKey, HotkeyModifier, HotkeyRegistration, UnsupportedHotkeyRegistrar,
};
pub use lifecycle::{
    RecordingConsentState, ResolvedTheme, ThemePreference, TrayControl, TrayRuntime, TrayStatus,
    UiLifecycle, WindowClosePolicy,
};
pub use modules::{
    UiModulePanel, UiModuleProvider, UiModuleToggleRequest, UiResourceStats, UiRuntimeResourceStats,
};
pub use ocr::{
    DisabledOcr, OcrAction, OcrEngine, OcrIndexStore, OcrPhase, OcrProgress, OcrService, OcrStatus,
    OcrStatusProvider, SyntheticOcrEngine,
};
pub use server::{
    canonical_evidence_path, EvidenceDetail, SessionSnapshot, UiHealthProvider, UiServer,
    UiServerConfig, UiServerError, UiServerOptions, UiService,
};
pub use session::{UiPresentation, UiSessionLaunch, UiSessionSecret};
pub use settings::UiSettingsStore;
pub use shell::{
    QuickSearchActivation, QuickSearchController, QuickSearchTarget, UiShellCommand, UiShellHost,
};
pub use timeline::{
    build_timeline, EvidenceValidity, SourceLane, SourceState, TimelineBucket, TimelineGranularity,
    TimelineItem, TimelineItemKind, TimelineRequest, TimelineResult,
};
