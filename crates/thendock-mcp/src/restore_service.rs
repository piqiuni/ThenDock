use serde::{Deserialize, Serialize};
use thendock_core::{
    AgentGrant, ContextStore, DeleteFilter, Observation, RestoreConfirmation, RestoreItemResult,
    RestorePlan,
};

use crate::{ServiceError, ServiceResult};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreviewRestoreRequest {
    pub observation_ids: Vec<String>,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RestorePreview {
    pub plan: RestorePlan,
    pub overwrite: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfirmRestoreRequest {
    pub plan_id: String,
    pub approved_item_ids: Vec<String>,
    #[serde(default)]
    pub second_confirmation: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RestoreConfirmationResult {
    pub plan_id: String,
    pub items: Vec<RestoreItemResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CancelRestoreRequest {
    pub plan_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoreCancellation {
    pub plan_id: String,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeleteHistoryRequest {
    #[serde(default)]
    pub filter: DeleteFilter,
    #[serde(default)]
    pub confirm: bool,
    #[serde(default)]
    pub second_confirmation: bool,
}

/// Pluggable restore engine boundary. Preview must not have external side
/// effects; execute is called only after permission, confirmation and pending
/// task checks pass.
pub trait RestoreBackend: Send + Sync {
    fn preview(
        &self,
        store: &dyn ContextStore,
        grant: &AgentGrant,
        observations: &[Observation],
        overwrite: bool,
    ) -> ServiceResult<RestorePlan>;

    fn execute(
        &self,
        store: &dyn ContextStore,
        plan: &RestorePlan,
        confirmation: &RestoreConfirmation,
        overwrite: bool,
    ) -> ServiceResult<Vec<RestoreItemResult>>;
}

#[derive(Debug, Clone)]
pub(crate) struct PendingRestore {
    pub plan: RestorePlan,
    pub overwrite: bool,
    pub restore_was_allowed: bool,
}

pub(crate) fn validate_preview_request(request: &PreviewRestoreRequest) -> ServiceResult<()> {
    if request.observation_ids.is_empty() {
        return Err(ServiceError::InvalidInput(
            "at least one observation_id is required".to_owned(),
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for id in &request.observation_ids {
        if id.trim().is_empty() || !seen.insert(id.as_str()) {
            return Err(ServiceError::InvalidInput(
                "observation_ids must be non-empty and unique".to_owned(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_restore_plan(
    plan: &RestorePlan,
    requested_observation_ids: &[String],
) -> ServiceResult<()> {
    if plan.id.trim().is_empty() {
        return Err(ServiceError::InvalidInput(
            "restore backend returned a plan without an id".to_owned(),
        ));
    }
    if plan.items.is_empty() {
        return Err(ServiceError::InvalidInput(
            "restore backend returned an empty plan".to_owned(),
        ));
    }
    let requested = requested_observation_ids
        .iter()
        .collect::<std::collections::BTreeSet<_>>();
    let mut item_ids = std::collections::BTreeSet::new();
    for item in &plan.items {
        if item.id.trim().is_empty() || !item_ids.insert(item.id.as_str()) {
            return Err(ServiceError::InvalidInput(
                "restore plan item ids must be non-empty and unique".to_owned(),
            ));
        }
        if !requested.contains(&item.observation_id) {
            return Err(ServiceError::PermissionDenied(
                "restore plan contains an observation that was not requested".to_owned(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_confirmation_ids(
    plan: &RestorePlan,
    approved_item_ids: &[String],
) -> ServiceResult<()> {
    if approved_item_ids.is_empty() {
        return Err(ServiceError::InvalidInput(
            "at least one approved_item_id is required".to_owned(),
        ));
    }
    let plan_ids = plan
        .items
        .iter()
        .map(|item| item.id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let mut approved = std::collections::BTreeSet::new();
    for id in approved_item_ids {
        if !approved.insert(id.as_str()) {
            return Err(ServiceError::InvalidInput(
                "approved_item_ids must be unique".to_owned(),
            ));
        }
        if !plan_ids.contains(id.as_str()) {
            return Err(ServiceError::InvalidInput(
                "approved_item_ids does not match the previewed plan".to_owned(),
            ));
        }
    }
    Ok(())
}
