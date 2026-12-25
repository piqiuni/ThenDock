//! Read-only adapters for authorized AI agent session history.

mod adapters;
mod model;
mod observation;
mod open;
mod opener;
mod parser;
mod query;
mod registry;
mod restore;
mod status;

pub use adapters::{
    AntigravityAdapter, ChatGptWebAdapter, CherryStudioAdapter, ClaudeCodeAdapter, CodexAdapter,
    CursorAdapter, LocalAdapterConfig, OpenCodeAdapter, AGENT_EXPORT_ENV, ANTIGRAVITY_DIR_ENV,
    CHERRY_STUDIO_DIR_ENV, CLAUDE_PROJECTS_ENV, CODEX_SESSIONS_ENV, CURSOR_STORAGE_ENV,
    OPENCODE_DIR_ENV,
};
pub use model::{
    AgentMessage, AgentMessageRole, AgentSession, AgentSource, EvidenceOrigin, FileOperation,
    FileReference, GitAttribution, TaskProgress, TaskStatus, ToolEvent, ToolStatus,
};
pub use observation::session_observation;
pub use open::{
    AgentOpenPreview, AgentSessionOpener, ConfirmedSessionOpen, SessionOpenGate,
    SessionOpenReceipt, SessionOpenRequest, SessionOpenResult,
};
pub use opener::{
    AgentSessionCommandLauncher, AgentSessionLaunchCommand, AgentSessionTerminalMode,
    SupportedAgentSessionOpener, SystemAgentSessionCommandLauncher, CLAUDE_EXECUTABLE_ENV,
    CODEX_EXECUTABLE_ENV, OPENCODE_EXECUTABLE_ENV,
};
pub use query::{
    AgentContentMatch, AgentQueryResult, AgentQueryService, AgentSearchHit, AgentSearchQuery,
    AuthorizedConversation, ContentMatchKind,
};
pub use registry::{
    AgentSourceAdapter, AgentSourceRegistry, AgentSourceStatusProvider, DeleteConfirmation,
    RefreshReport, SourceQueryReport, SourceRefreshEntry,
};
pub use restore::AgentSessionRestoreAdapter;
pub(crate) use status::{
    adapter_version, aggregate_warnings, degraded_capabilities, local_capabilities,
};
pub use status::{
    AdapterLoad, AdapterVersion, AdapterWarning, AdapterWarningCode, AgentSourceStatus,
    AuthorizationState, AvailabilityState, CapabilityMatrixEntry, SessionEntryState,
    SourceAccessState,
};
