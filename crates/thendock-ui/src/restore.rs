use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::json;
use thendock_core::{CoreError, CoreResult};
use thendock_mcp::{
    CancelRestoreRequest, ConfirmRestoreRequest, PreviewRestoreRequest, RestoreCancellation,
    RestoreConfirmationResult, RestorePreview,
};

use crate::{
    server::{service_to_core, AppState},
    UiService,
};

struct RestoreApiError(CoreError);

impl From<CoreError> for RestoreApiError {
    fn from(error: CoreError) -> Self {
        Self(error)
    }
}

impl IntoResponse for RestoreApiError {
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
        .route("/api/restore/preview", post(preview_restore))
        .route("/api/restore/confirm", post(confirm_restore))
        .route("/api/restore/cancel", post(cancel_restore))
}

async fn preview_restore(
    axum::extract::State(state): axum::extract::State<AppState>,
    Json(request): Json<PreviewRestoreRequest>,
) -> Result<Json<RestorePreview>, RestoreApiError> {
    Ok(Json(state.service.preview_restore_for_current(request)?))
}

async fn confirm_restore(
    axum::extract::State(state): axum::extract::State<AppState>,
    Json(request): Json<ConfirmRestoreRequest>,
) -> Result<Json<RestoreConfirmationResult>, RestoreApiError> {
    Ok(Json(state.service.confirm_restore_for_current(request)?))
}

async fn cancel_restore(
    axum::extract::State(state): axum::extract::State<AppState>,
    Json(request): Json<CancelRestoreRequest>,
) -> Result<Json<RestoreCancellation>, RestoreApiError> {
    Ok(Json(state.service.cancel_restore_for_current(request)?))
}

impl UiService {
    pub fn preview_restore_for_current(
        &self,
        request: PreviewRestoreRequest,
    ) -> CoreResult<RestorePreview> {
        let (application, principal) = self.application_context()?;
        application
            .preview_restore(&principal, request)
            .map_err(service_to_core)
    }

    pub fn confirm_restore_for_current(
        &self,
        request: ConfirmRestoreRequest,
    ) -> CoreResult<RestoreConfirmationResult> {
        let (application, principal) = self.application_context()?;
        application
            .confirm_restore(&principal, request)
            .map_err(service_to_core)
    }

    pub fn cancel_restore_for_current(
        &self,
        request: CancelRestoreRequest,
    ) -> CoreResult<RestoreCancellation> {
        let (application, principal) = self.application_context()?;
        application
            .cancel_restore(&principal, request)
            .map_err(service_to_core)
    }
}
