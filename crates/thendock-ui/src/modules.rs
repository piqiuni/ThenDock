use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thendock_core::{
    CoreError, CoreResult, PermissionScope, RecordingState, StoreStats, Timestamp,
};
use thendock_resource::{ModuleAvailability, ModuleStateSnapshot, ResourceModule};

use crate::{server::AppState, UiService};

/// Runtime-owned module and resource data consumed by a controlled UI session.
///
/// Implementations must read the shared production module controller so an
/// external process changing configuration is reflected on the next request.
pub trait UiModuleProvider: Send + Sync {
    fn module_state(&self) -> CoreResult<ModuleStateSnapshot>;
    fn set_module_enabled(
        &self,
        module: ResourceModule,
        enabled: bool,
    ) -> CoreResult<ModuleStateSnapshot>;
    fn reset_modules(&self) -> CoreResult<ModuleStateSnapshot>;
    fn resource_stats(&self) -> CoreResult<UiResourceStats>;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UiModulePanel {
    pub state: ModuleStateSnapshot,
    /// All eight modules in stable product order, including blocked reasons.
    pub modules: Vec<ModuleAvailability>,
}

impl UiModulePanel {
    pub fn from_state(state: ModuleStateSnapshot) -> Self {
        let modules = ResourceModule::ALL
            .iter()
            .copied()
            .map(|module| state.availability(module))
            .collect();
        Self { state, modules }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UiResourceStats {
    pub observed_at: Timestamp,
    pub store: StoreStats,
    pub modules: ModuleStateSnapshot,
    pub runtime: UiRuntimeResourceStats,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiRuntimeResourceStats {
    pub scheduler_running: bool,
    pub scheduler_paused: bool,
    pub recording_state: RecordingState,
    pub activity_live: bool,
    pub activity_runs: u64,
    pub activity_failures: u64,
    pub capture_live: bool,
    pub capture_runs: u64,
    pub capture_failures: u64,
    pub retention_live: bool,
    pub retention_runs: u64,
    pub retention_failures: u64,
    pub capture_running: bool,
    pub known_displays: usize,
    pub enabled_displays: usize,
    pub open_sessions: usize,
    pub buffered_frame_bytes: usize,
    #[serde(default)]
    pub agent_sync_live: bool,
    #[serde(default)]
    pub agent_sync_runs: u64,
    #[serde(default)]
    pub agent_sync_configured_sources: usize,
    #[serde(default)]
    pub agent_sync_observations_inserted: usize,
    #[serde(default)]
    pub agent_sync_last_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UiModuleToggleRequest {
    pub module: ResourceModule,
    pub enabled: bool,
}

struct ModuleApiError(CoreError);

impl From<CoreError> for ModuleApiError {
    fn from(error: CoreError) -> Self {
        Self(error)
    }
}

impl IntoResponse for ModuleApiError {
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
        .route("/api/modules", get(module_panel))
        .route("/api/modules/toggle", post(toggle_module))
        .route("/api/modules/reset", post(reset_modules))
        .route("/api/resources", get(resource_stats))
}

async fn module_panel(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> Result<Json<UiModulePanel>, ModuleApiError> {
    Ok(Json(state.service.module_panel_for_current()?))
}

async fn toggle_module(
    axum::extract::State(state): axum::extract::State<AppState>,
    Json(request): Json<UiModuleToggleRequest>,
) -> Result<Json<UiModulePanel>, ModuleApiError> {
    Ok(Json(state.service.set_module_enabled_for_current(
        request.module,
        request.enabled,
    )?))
}

async fn reset_modules(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> Result<Json<UiModulePanel>, ModuleApiError> {
    Ok(Json(state.service.reset_modules_for_current()?))
}

async fn resource_stats(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> Result<Json<UiResourceStats>, ModuleApiError> {
    Ok(Json(state.service.resource_stats_for_current()?))
}

impl UiService {
    fn require_manage_for_modules(&self) -> CoreResult<()> {
        let grant = self.current_grant()?;
        if !grant.allows(PermissionScope::Manage, self.now()) {
            return Err(CoreError::PermissionDenied(
                "manage permission is required for module and resource control".to_owned(),
            ));
        }
        Ok(())
    }

    fn module_provider(&self) -> CoreResult<&std::sync::Arc<dyn UiModuleProvider>> {
        self.modules.as_ref().ok_or_else(|| {
            CoreError::Unavailable(
                "runtime module provider is not configured for this UI session".to_owned(),
            )
        })
    }

    pub fn module_panel_for_current(&self) -> CoreResult<UiModulePanel> {
        self.require_manage_for_modules()?;
        let state = self.module_provider()?.module_state()?;
        Ok(UiModulePanel::from_state(state))
    }

    pub fn set_module_enabled_for_current(
        &self,
        module: ResourceModule,
        enabled: bool,
    ) -> CoreResult<UiModulePanel> {
        self.require_manage_for_modules()?;
        let state = self
            .module_provider()?
            .set_module_enabled(module, enabled)?;
        Ok(UiModulePanel::from_state(state))
    }

    pub fn reset_modules_for_current(&self) -> CoreResult<UiModulePanel> {
        self.require_manage_for_modules()?;
        let state = self.module_provider()?.reset_modules()?;
        Ok(UiModulePanel::from_state(state))
    }

    pub fn resource_stats_for_current(&self) -> CoreResult<UiResourceStats> {
        self.require_manage_for_modules()?;
        self.module_provider()?.resource_stats()
    }
}
