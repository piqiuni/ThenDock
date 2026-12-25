//! Agent-facing application services for ThenDock.
//!
//! CLI, MCP and GUI integrations share [`ApplicationService`]: grants,
//! authorization, redaction, audit logging, restore confirmation, deletion and
//! explicit on-demand AI queries all pass through the same boundary.
//! External AI providers are installed and unloaded explicitly; local search
//! never depends on a provider. See `README.md` for the permission and
//! lifecycle contract.

mod ai;
mod app;
mod audit;
mod cli;
mod encoding;
mod error;
mod grants;
mod mcp;
mod memory_store;
mod pending;
mod query_service;
mod restore_service;
mod time;

pub use ai::{
    AiProviderCitation, AiProviderError, AiProviderResponse, AiRequest, AiSnippet, AskRequest,
    AskResult, AskService, AskStatus, CloudAiProvider, CommandAiProvider, EvidenceCitation,
    EvidenceKind, LocalEvidence, DEFAULT_MAX_AI_SNIPPETS, MAX_AI_SNIPPETS, MAX_SNIPPET_CHARS,
    UNTRUSTED_HISTORY_INSTRUCTION,
};
pub use app::{ApplicationService, ApplicationServiceBuilder, RevokeReport, ShutdownReport};
pub use audit::{
    sanitize_audit_event, AuditDetails, AuditLog, AuditRecorder, InMemoryAuditLog, JsonlAuditLog,
};
pub use cli::{dispatch_cli, extract_global_options, CliAction, GlobalCliOptions};
pub use encoding::{base64_decode, base64_encode, evidence_deep_link, observation_deep_link};
pub use error::{ServiceError, ServiceResult};
pub use grants::{parse_permission, scope_name, AccessController, GrantRegistry, GrantStore};
pub use mcp::{McpRuntimeGate, McpServer, McpServerConfig};
pub use memory_store::{MemoryBlobStore, MemoryContextStore};
pub use pending::{PendingHandle, PendingKind, PendingRegistry};
pub use query_service::{ContextCatalog, EvidenceAccess, EvidencePayload, QueryService};
pub use restore_service::{
    CancelRestoreRequest, ConfirmRestoreRequest, DeleteHistoryRequest, PreviewRestoreRequest,
    RestoreBackend, RestoreCancellation, RestoreConfirmationResult, RestorePreview,
};
pub use time::FixedClock;
