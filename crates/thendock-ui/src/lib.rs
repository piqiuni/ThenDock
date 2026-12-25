//! Offline local management panel for ThenDock.
//!
//! The crate owns only the UI boundary. It reads through the shared
//! [`thendock_core::ContextStore`] and [`thendock_core::BlobStore`] contracts,
//! so the same query and authorization behavior can be shared with the CLI.

pub mod activity_summary;
mod assets;
pub mod demo;
pub mod hotkey;
pub mod lifecycle;
pub mod management;
pub mod modules;
pub mod ocr;
mod restore;
pub mod server;
pub mod session;
pub mod settings;
pub mod shell;
pub mod timeline;

pub use activity_summary::{
    summarize_activity, ActivityDaySummary, ActivityDurationBucket, ActivityGapSummary,
    ActivitySummaryRequest, ActivitySummaryResult,
};
pub use assets::{
    APP_JS, ASK_PANEL_JS, INDEX_HTML, MODULES_PANEL_JS, QUICK_SEARCH_CSS, QUICK_SEARCH_HTML,
    QUICK_SEARCH_JS, RESTORE_PANEL_JS, SETTINGS_PANEL_JS, SHELL_BRIDGE_JS, STYLES_CSS,
    SUMMARY_PANEL_JS,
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
pub use management::{
    GrantRevokeRequest, PrivacyRuleMutation, StoragePurgeResponse, UiAgentSourceSetting,
    UiAgentSourceUpdate, UiAiProviderSetting, UiAiProviderUpdate, UiBackupCreateRequest,
    UiBackupCreateResponse, UiBackupRestoreRequest, UiBackupRestoreResponse, UiBackupVerifyRequest,
    UiBackupVerifyResponse, UiDisplayCaptureSetting, UiDisplayPolicyUpdate, UiExportRequest,
    UiExportResponse, UiManagementProvider, UiPrivacyTemplate, UiSettingsSnapshot, UiStorageUsage,
    UiUserPreferences, DEFAULT_MONTHLY_STORAGE_BUDGET_MB, DEFAULT_OFFICE_SUITE_PREFERENCE,
    DEFAULT_QUICK_SEARCH_HOTKEY, DEFAULT_RETENTION_DAYS, KNOWN_AGENT_SOURCES,
    MAX_UI_BACKUP_ARCHIVE_BYTES,
};
pub use modules::{
    UiModulePanel, UiModuleProvider, UiModuleToggleRequest, UiResourceStats, UiRuntimeResourceStats,
};
pub use ocr::{
    DisabledOcr, OcrAction, OcrEngine, OcrIndexStore, OcrPhase, OcrProgress, OcrService, OcrStatus,
    OcrStatusProvider, SyntheticOcrEngine,
};
pub use server::{
    canonical_evidence_path, canonical_thumbnail_path, EvidenceDetail, SessionSnapshot,
    UiHealthProvider, UiServer, UiServerConfig, UiServerError, UiServerOptions, UiService,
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
