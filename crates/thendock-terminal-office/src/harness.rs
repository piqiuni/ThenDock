use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};

use thendock_core::{
    Observation, RestoreAdapter, RestoreConfirmation, RestoreDisposition, RestoreItemResult,
    RestorePlan, RestorePlanItem, RestoreStatus, Timestamp,
};

use crate::safety::sanitize_error_detail;

/// Side-effect-free preview fan-out that keeps one adapter failure isolated.
pub fn preview_plan(
    plan_id: impl Into<String>,
    created_at: Timestamp,
    adapters: &[Box<dyn RestoreAdapter>],
    observations: &[Observation],
) -> RestorePlan {
    let mut items = Vec::with_capacity(observations.len());
    let mut warnings = Vec::new();
    for observation in observations {
        let title = observation
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| format!("Observation {}", observation.id));
        let adapter = adapters.iter().find(|adapter| {
            catch_unwind(AssertUnwindSafe(|| adapter.can_handle(observation))).unwrap_or(false)
        });
        let Some(adapter) = adapter else {
            warnings.push(format!(
                "No adapter could handle observation {}; item marked unavailable.",
                observation.id
            ));
            items.push(unavailable_item(
                observation,
                title,
                "No registered adapter can handle this observation.",
            ));
            continue;
        };
        let adapter_id = adapter.adapter_id().to_owned();
        match catch_unwind(AssertUnwindSafe(|| adapter.preview(observation))) {
            Ok(Ok(item)) => items.push(item),
            Ok(Err(error)) => {
                let detail = sanitize_error_detail(&error.to_string());
                warnings.push(format!(
                    "Adapter {adapter_id} failed to preview observation {}: {detail}",
                    observation.id
                ));
                items.push(unavailable_item(
                    observation,
                    title,
                    "The adapter could not build a restore preview; no action is available.",
                ));
            }
            Err(_) => {
                warnings.push(format!(
                    "Adapter {adapter_id} panicked while previewing observation {}; item marked unavailable.",
                    observation.id
                ));
                items.push(unavailable_item(
                    observation,
                    title,
                    "The adapter panicked while preparing the preview; no action is available.",
                ));
            }
        }
    }
    RestorePlan {
        id: plan_id.into(),
        created_at,
        items,
        warnings,
    }
}

/// Executes only confirmed items, isolating errors and panics per item.
pub fn execute_confirmed(
    plan: &RestorePlan,
    confirmation: &RestoreConfirmation,
    adapters: &[Box<dyn RestoreAdapter>],
) -> Vec<RestoreItemResult> {
    let plan_matches = plan.id == confirmation.plan_id;
    let approved: HashSet<&str> = confirmation
        .approved_item_ids
        .iter()
        .map(String::as_str)
        .collect();
    let mut executed_ids = HashSet::new();
    let mut results = Vec::with_capacity(plan.items.len());
    for item in &plan.items {
        if !plan_matches {
            results.push(skipped_result(
                &item.id,
                "Confirmation does not match the previewed plan; nothing was launched.",
            ));
            continue;
        }
        if !approved.contains(item.id.as_str()) {
            results.push(skipped_result(
                &item.id,
                "Item was not approved; nothing was launched.",
            ));
            continue;
        }
        if !executed_ids.insert(item.id.clone()) {
            results.push(skipped_result(
                &item.id,
                "Duplicate plan item was skipped to prevent a repeated launch.",
            ));
            continue;
        }
        let adapter = adapters.iter().find(|adapter| {
            catch_unwind(AssertUnwindSafe(|| adapter.adapter_id() == item.adapter_id))
                .unwrap_or(false)
        });
        let Some(adapter) = adapter else {
            results.push(failed_result(
                &item.id,
                format!(
                    "No adapter named {} is registered; remaining items continue.",
                    item.adapter_id
                ),
            ));
            continue;
        };
        match catch_unwind(AssertUnwindSafe(|| adapter.execute(item))) {
            Ok(Ok(result)) => results.push(result),
            Ok(Err(error)) => results.push(failed_result(
                &item.id,
                format!(
                    "Adapter execution returned an error: {}; remaining items continue.",
                    sanitize_error_detail(&error.to_string())
                ),
            )),
            Err(_) => results.push(failed_result(
                &item.id,
                "Adapter execution panicked; remaining items continue.".to_owned(),
            )),
        }
    }
    results
}

fn unavailable_item(observation: &Observation, title: String, reason: &str) -> RestorePlanItem {
    RestorePlanItem {
        id: format!("unhandled:{}", observation.id),
        observation_id: observation.id.clone(),
        adapter_id: "unavailable".to_owned(),
        title,
        source_kind: observation.source.kind,
        disposition: RestoreDisposition::Unavailable,
        reason: Some(reason.to_owned()),
        proposed_action: "No action; no process will be launched.".to_owned(),
        current_state: None,
        version_diff: None,
    }
}

fn skipped_result(item_id: &str, message: &str) -> RestoreItemResult {
    RestoreItemResult {
        item_id: item_id.to_owned(),
        status: RestoreStatus::Skipped,
        message: message.to_owned(),
        verified: false,
    }
}

fn failed_result(item_id: &str, message: String) -> RestoreItemResult {
    RestoreItemResult {
        item_id: item_id.to_owned(),
        status: RestoreStatus::Failed,
        message,
        verified: false,
    }
}
