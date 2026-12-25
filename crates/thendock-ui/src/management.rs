use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thendock_core::{
    AgentGrant, AuditEvent, CoreError, CoreResult, DeleteReport, ExclusionRule, PermissionScope,
};

use crate::{server::AppState, UiService};

pub const DEFAULT_RETENTION_DAYS: u32 = 30;
pub const MIN_RETENTION_DAYS: u32 = 1;
pub const MAX_RETENTION_DAYS: u32 = 3650;
pub const DEFAULT_MONTHLY_STORAGE_BUDGET_MB: u64 = 5000;
pub const MIN_MONTHLY_STORAGE_BUDGET_MB: u64 = 100;
pub const MAX_MONTHLY_STORAGE_BUDGET_MB: u64 = 100_000;
pub const DEFAULT_QUICK_SEARCH_HOTKEY: &str = "Ctrl+Alt+K";
pub const DEFAULT_OFFICE_SUITE_PREFERENCE: &str = "auto";
const DEFAULT_AUDIT_LIMIT: usize = 50;
const MAX_AUDIT_LIMIT: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct UiUserPreferences {
    pub retention_days: u32,
    pub monthly_storage_budget_mb: u64,
    pub autostart_enabled: bool,
    pub quick_search_hotkey: String,
    pub office_suite_preference: String,
}

impl Default for UiUserPreferences {
    fn default() -> Self {
        Self {
            retention_days: DEFAULT_RETENTION_DAYS,
            monthly_storage_budget_mb: DEFAULT_MONTHLY_STORAGE_BUDGET_MB,
            autostart_enabled: false,
            quick_search_hotkey: DEFAULT_QUICK_SEARCH_HOTKEY.to_owned(),
            office_suite_preference: DEFAULT_OFFICE_SUITE_PREFERENCE.to_owned(),
        }
    }
}

impl UiUserPreferences {
    pub fn validate(&self) -> CoreResult<()> {
        if !(MIN_RETENTION_DAYS..=MAX_RETENTION_DAYS).contains(&self.retention_days) {
            return Err(CoreError::InvalidInput(format!(
                "retention_days must be between {MIN_RETENTION_DAYS} and {MAX_RETENTION_DAYS}"
            )));
        }
        if !(MIN_MONTHLY_STORAGE_BUDGET_MB..=MAX_MONTHLY_STORAGE_BUDGET_MB)
            .contains(&self.monthly_storage_budget_mb)
        {
            return Err(CoreError::InvalidInput(format!(
                "monthly_storage_budget_mb must be between {MIN_MONTHLY_STORAGE_BUDGET_MB} and {MAX_MONTHLY_STORAGE_BUDGET_MB}"
            )));
        }
        let hotkey = self.quick_search_hotkey.trim();
        if hotkey.is_empty() || hotkey.len() > 64 || hotkey.chars().any(char::is_control) {
            return Err(CoreError::InvalidInput(
                "quick_search_hotkey must be 1..=64 printable characters".to_owned(),
            ));
        }
        crate::hotkey::GlobalHotkey::parse(hotkey).map_err(CoreError::InvalidInput)?;
        if !matches!(
            self.office_suite_preference.as_str(),
            "auto" | "microsoft" | "wps"
        ) {
            return Err(CoreError::InvalidInput(
                "office_suite_preference must be auto, microsoft, or wps".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiStorageUsage {
    pub used_bytes: u64,
    pub disk_free_bytes: u64,
    pub monthly_budget_bytes: u64,
    pub disk_reserve_bytes: u64,
    pub monthly_budget_exceeded: bool,
    pub low_disk: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiDisplayCaptureSetting {
    pub display_id: String,
    #[serde(default)]
    pub primary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_factor_pct: Option<u32>,
    pub enabled: bool,
    pub cadence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiDisplayPolicyUpdate {
    pub display_id: String,
    pub enabled: bool,
    pub cadence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
}

impl UiDisplayPolicyUpdate {
    pub fn validate(&self) -> CoreResult<()> {
        let id = self.display_id.trim();
        if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
            return Err(CoreError::InvalidInput(
                "display_id must be 1..=128 printable characters".to_owned(),
            ));
        }
        match self.cadence.as_str() {
            "auto" | "on_change" => Ok(()),
            "interval" => match self.interval_secs {
                Some(seconds) if (5..=3600).contains(&seconds) => Ok(()),
                _ => Err(CoreError::InvalidInput(
                    "interval_secs must be between 5 and 3600 when cadence is interval".to_owned(),
                )),
            },
            _ => Err(CoreError::InvalidInput(
                "cadence must be auto, on_change, or interval".to_owned(),
            )),
        }
    }
}

pub const KNOWN_AGENT_SOURCES: [&str; 7] = [
    "antigravity",
    "chatgpt_web",
    "cherry_studio",
    "claude_code",
    "codex",
    "cursor",
    "opencode",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiPrivacyTemplate {
    pub id: String,
    pub name: String,
    pub description: String,
    pub rule_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiAgentSourceSetting {
    pub source: String,
    pub enabled: bool,
    pub configured: bool,
    pub managed_by_env: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiAgentSourceUpdate {
    pub source: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl UiAgentSourceUpdate {
    pub fn validate(&self) -> CoreResult<()> {
        if !KNOWN_AGENT_SOURCES.contains(&self.source.as_str()) {
            return Err(CoreError::InvalidInput(
                "unknown agent source identifier".to_owned(),
            ));
        }
        let cleaned = self.path.as_deref().map(str::trim).unwrap_or("");
        if self.enabled && cleaned.is_empty() {
            return Err(CoreError::InvalidInput(
                "path is required when enabling an agent source".to_owned(),
            ));
        }
        if cleaned.len() > 1024 || cleaned.chars().any(char::is_control) {
            return Err(CoreError::InvalidInput(
                "agent source path must be 1..=1024 printable characters".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiAiProviderSetting {
    pub enabled: bool,
    pub source: String,
    pub managed_by_env: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_name: Option<String>,
    pub arg_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiAiProviderUpdate {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
}

impl UiAiProviderUpdate {
    pub fn validate(&self) -> CoreResult<()> {
        if self.args.len() > 32 {
            return Err(CoreError::InvalidInput(
                "AI provider supports at most 32 arguments".to_owned(),
            ));
        }
        if self
            .args
            .iter()
            .any(|arg| arg.len() > 256 || arg.chars().any(char::is_control))
        {
            return Err(CoreError::InvalidInput(
                "AI provider arguments must be printable and <= 256 chars".to_owned(),
            ));
        }
        let program = self.program.as_deref().map(str::trim).unwrap_or("");
        if self.enabled && program.is_empty() {
            return Err(CoreError::InvalidInput(
                "program is required when enabling AI provider".to_owned(),
            ));
        }
        if program.len() > 512 || program.chars().any(char::is_control) {
            return Err(CoreError::InvalidInput(
                "AI provider program must be printable and <= 512 chars".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UiSettingsSnapshot {
    pub preferences: UiUserPreferences,
    pub privacy_rules: Vec<ExclusionRule>,
    pub storage: UiStorageUsage,
    pub grants: Vec<AgentGrant>,
    pub recent_audit: Vec<AuditEvent>,
    #[serde(default)]
    pub displays: Vec<UiDisplayCaptureSetting>,
    #[serde(default)]
    pub privacy_templates: Vec<UiPrivacyTemplate>,
    #[serde(default)]
    pub agent_sources: Vec<UiAgentSourceSetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_provider: Option<UiAiProviderSetting>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PrivacyRuleMutation {
    Add { rule: ExclusionRule },
    Update { rule: ExclusionRule },
    Toggle { id: String, enabled: bool },
    Remove { id: String },
    ResetDefaults,
    ApplyTemplate { template_id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GrantRevokeRequest {
    pub principal_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoragePurgeResponse {
    pub deleted: DeleteReport,
    pub storage: UiStorageUsage,
}

#[derive(Debug, Default, Deserialize)]
struct AuditParams {
    limit: Option<usize>,
}

pub trait UiManagementProvider: Send + Sync {
    fn settings_snapshot(&self) -> CoreResult<UiSettingsSnapshot>;
    fn update_preferences(&self, prefs: UiUserPreferences) -> CoreResult<UiUserPreferences>;
    fn mutate_privacy_rule(&self, mutation: PrivacyRuleMutation) -> CoreResult<Vec<ExclusionRule>>;
    fn purge_storage(&self) -> CoreResult<(DeleteReport, UiStorageUsage)>;
    fn revoke_grant(&self, principal_id: &str) -> CoreResult<Vec<AgentGrant>>;
    fn recent_audit(&self, limit: usize) -> CoreResult<Vec<AuditEvent>>;
    fn update_display_policy(
        &self,
        _update: UiDisplayPolicyUpdate,
    ) -> CoreResult<Vec<UiDisplayCaptureSetting>> {
        Err(CoreError::Unavailable(
            "per-display capture policy is unavailable in this session".to_owned(),
        ))
    }
    fn update_agent_source(
        &self,
        _update: UiAgentSourceUpdate,
    ) -> CoreResult<Vec<UiAgentSourceSetting>> {
        Err(CoreError::Unavailable(
            "agent source configuration is unavailable in this session".to_owned(),
        ))
    }
    fn update_ai_provider(&self, _update: UiAiProviderUpdate) -> CoreResult<UiAiProviderSetting> {
        Err(CoreError::Unavailable(
            "AI provider configuration is unavailable in this session".to_owned(),
        ))
    }
}

struct ManagementApiError(CoreError);

impl From<CoreError> for ManagementApiError {
    fn from(error: CoreError) -> Self {
        Self(error)
    }
}

impl IntoResponse for ManagementApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            CoreError::PermissionDenied(_) => (StatusCode::FORBIDDEN, "permission_denied"),
            CoreError::InvalidInput(_) => (StatusCode::BAD_REQUEST, "invalid_input"),
            CoreError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            CoreError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            CoreError::Storage(_) | CoreError::Io(_) | CoreError::Serialization(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
        };
        (
            status,
            Json(json!({"error": {"code": code, "message": self.0.to_string()}})),
        )
            .into_response()
    }
}

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/settings", get(settings_snapshot))
        .route("/api/settings/preferences", post(update_preferences))
        .route("/api/settings/privacy-rules", post(mutate_privacy_rule))
        .route("/api/settings/storage/purge", post(purge_storage))
        .route("/api/settings/grants/revoke", post(revoke_grant))
        .route("/api/settings/displays", post(update_display_policy))
        .route("/api/settings/agent-sources", post(update_agent_source))
        .route("/api/settings/ai-provider", post(update_ai_provider))
        .route("/api/settings/audit", get(recent_audit))
}

fn require_manage_provider(
    service: &UiService,
) -> Result<&dyn UiManagementProvider, ManagementApiError> {
    let grant = service.current_grant()?;
    if !grant.allows(PermissionScope::Manage, service.now()) {
        return Err(CoreError::PermissionDenied(
            "manage permission is required for settings".to_owned(),
        )
        .into());
    }
    service.management.as_deref().ok_or_else(|| {
        CoreError::Unavailable("settings management is unavailable in this session".to_owned())
            .into()
    })
}

async fn settings_snapshot(
    State(state): State<AppState>,
) -> Result<Json<UiSettingsSnapshot>, ManagementApiError> {
    let provider = require_manage_provider(&state.service)?;
    Ok(Json(provider.settings_snapshot()?))
}

async fn update_preferences(
    State(state): State<AppState>,
    Json(prefs): Json<UiUserPreferences>,
) -> Result<Json<UiUserPreferences>, ManagementApiError> {
    let provider = require_manage_provider(&state.service)?;
    prefs.validate()?;
    Ok(Json(provider.update_preferences(prefs)?))
}

async fn mutate_privacy_rule(
    State(state): State<AppState>,
    Json(mutation): Json<PrivacyRuleMutation>,
) -> Result<Json<Vec<ExclusionRule>>, ManagementApiError> {
    let provider = require_manage_provider(&state.service)?;
    Ok(Json(provider.mutate_privacy_rule(mutation)?))
}

async fn purge_storage(
    State(state): State<AppState>,
) -> Result<Json<StoragePurgeResponse>, ManagementApiError> {
    let provider = require_manage_provider(&state.service)?;
    let (deleted, storage) = provider.purge_storage()?;
    Ok(Json(StoragePurgeResponse { deleted, storage }))
}

async fn revoke_grant(
    State(state): State<AppState>,
    Json(request): Json<GrantRevokeRequest>,
) -> Result<Json<Vec<AgentGrant>>, ManagementApiError> {
    let provider = require_manage_provider(&state.service)?;
    if request.principal_id.trim().is_empty() {
        return Err(CoreError::InvalidInput("principal_id must not be empty".to_owned()).into());
    }
    Ok(Json(provider.revoke_grant(request.principal_id.trim())?))
}

async fn update_display_policy(
    State(state): State<AppState>,
    Json(update): Json<UiDisplayPolicyUpdate>,
) -> Result<Json<Vec<UiDisplayCaptureSetting>>, ManagementApiError> {
    let provider = require_manage_provider(&state.service)?;
    update.validate()?;
    Ok(Json(provider.update_display_policy(update)?))
}

async fn update_agent_source(
    State(state): State<AppState>,
    Json(update): Json<UiAgentSourceUpdate>,
) -> Result<Json<Vec<UiAgentSourceSetting>>, ManagementApiError> {
    let provider = require_manage_provider(&state.service)?;
    update.validate()?;
    Ok(Json(provider.update_agent_source(update)?))
}

async fn update_ai_provider(
    State(state): State<AppState>,
    Json(update): Json<UiAiProviderUpdate>,
) -> Result<Json<UiAiProviderSetting>, ManagementApiError> {
    let provider = require_manage_provider(&state.service)?;
    update.validate()?;
    Ok(Json(provider.update_ai_provider(update)?))
}

async fn recent_audit(
    State(state): State<AppState>,
    Query(params): Query<AuditParams>,
) -> Result<Json<Vec<AuditEvent>>, ManagementApiError> {
    let provider = require_manage_provider(&state.service)?;
    let limit = params
        .limit
        .unwrap_or(DEFAULT_AUDIT_LIMIT)
        .clamp(1, MAX_AUDIT_LIMIT);
    Ok(Json(provider.recent_audit(limit)?))
}
