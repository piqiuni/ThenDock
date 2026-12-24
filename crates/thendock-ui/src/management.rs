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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UiSettingsSnapshot {
    pub preferences: UiUserPreferences,
    pub privacy_rules: Vec<ExclusionRule>,
    pub storage: UiStorageUsage,
    pub grants: Vec<AgentGrant>,
    pub recent_audit: Vec<AuditEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PrivacyRuleMutation {
    Add { rule: ExclusionRule },
    Update { rule: ExclusionRule },
    Toggle { id: String, enabled: bool },
    Remove { id: String },
    ResetDefaults,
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
