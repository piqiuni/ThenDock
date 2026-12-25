use std::collections::{BTreeSet, HashMap};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use chrono::Duration as ChronoDuration;
use serde::{Deserialize, Serialize};
use thendock_core::{
    Clock, CoreError, CoreResult, DisplayInfo, Observation, PermissionScope, RestoreAdapter,
    RestoreConfirmation, RestoreDisposition, RestoreItemResult, RestorePlan, RestorePlanItem,
    RestoreStatus, SystemClock, Timestamp, WindowBounds,
};

use crate::display::{fit_bounds_to_displays, DisplayTopology};

pub type RestoreAuthorizer = Arc<
    dyn Fn(
            PermissionScope,
            &RestorePlan,
            &RestorePlanItem,
            &RestoreConfirmation,
        ) -> CoreResult<bool>
        + Send
        + Sync,
>;

pub trait IdGenerator: Send + Sync {
    fn next_id(&self, prefix: &str) -> String;
}

#[derive(Debug, Default)]
pub struct SequentialIdGenerator {
    next: AtomicU64,
}

impl SequentialIdGenerator {
    pub fn new() -> Self {
        Self::default()
    }
}

impl IdGenerator for SequentialIdGenerator {
    fn next_id(&self, prefix: &str) -> String {
        let value = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        format!("{prefix}-{value:06}")
    }
}

#[derive(Debug, Clone)]
pub struct RestoreEngineConfig {
    pub confirmation_ttl: ChronoDuration,
    pub max_clock_skew: ChronoDuration,
    pub item_timeout: Duration,
}

impl Default for RestoreEngineConfig {
    fn default() -> Self {
        Self {
            confirmation_ttl: ChronoDuration::minutes(5),
            max_clock_skew: ChronoDuration::seconds(30),
            item_timeout: Duration::from_secs(15),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoreReport {
    pub plan_id: String,
    pub executed_at: Timestamp,
    pub results: Vec<RestoreItemResult>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoreReportCounts {
    pub succeeded: usize,
    pub skipped: usize,
    pub failed: usize,
    pub unknown: usize,
}

impl RestoreReport {
    pub fn counts(&self) -> RestoreReportCounts {
        let mut counts = RestoreReportCounts::default();
        for result in &self.results {
            match result.status {
                RestoreStatus::Succeeded => counts.succeeded += 1,
                RestoreStatus::Skipped => counts.skipped += 1,
                RestoreStatus::Failed => counts.failed += 1,
                RestoreStatus::Unknown => counts.unknown += 1,
            }
        }
        counts
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanStatus {
    Ready,
    Used,
    Cancelled,
}

#[derive(Debug, Clone)]
struct StoredPlan {
    plan: RestorePlan,
    observations: HashMap<String, Observation>,
    historical_displays: Vec<DisplayInfo>,
    status: PlanStatus,
}

pub struct RestoreEngine {
    adapters: Vec<Arc<dyn RestoreAdapter>>,
    authorizer: Option<RestoreAuthorizer>,
    clock: Arc<dyn Clock>,
    id_generator: Arc<dyn IdGenerator>,
    displays: Option<Arc<dyn DisplayTopology>>,
    config: RestoreEngineConfig,
    plans: Mutex<HashMap<String, StoredPlan>>,
}

impl RestoreEngine {
    pub fn new(adapters: Vec<Arc<dyn RestoreAdapter>>) -> Self {
        Self {
            adapters,
            authorizer: None,
            clock: Arc::new(SystemClock),
            id_generator: Arc::new(SequentialIdGenerator::new()),
            displays: None,
            config: RestoreEngineConfig::default(),
            plans: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_authorizer<F>(mut self, authorizer: F) -> Self
    where
        F: Fn(
                PermissionScope,
                &RestorePlan,
                &RestorePlanItem,
                &RestoreConfirmation,
            ) -> CoreResult<bool>
            + Send
            + Sync
            + 'static,
    {
        self.authorizer = Some(Arc::new(authorizer));
        self
    }

    pub fn with_authorizer_arc(mut self, authorizer: RestoreAuthorizer) -> Self {
        self.authorizer = Some(authorizer);
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_id_generator(mut self, generator: Arc<dyn IdGenerator>) -> Self {
        self.id_generator = generator;
        self
    }

    pub fn with_display_topology(mut self, topology: Arc<dyn DisplayTopology>) -> Self {
        self.displays = Some(topology);
        self
    }

    pub fn with_config(mut self, config: RestoreEngineConfig) -> Self {
        self.config = config;
        self
    }

    pub fn adapter_ids(&self) -> Vec<String> {
        self.adapters
            .iter()
            .map(|adapter| adapter.adapter_id().to_owned())
            .collect()
    }
}

impl RestoreEngine {
    fn execute_item(
        &self,
        adapter: &Arc<dyn RestoreAdapter>,
        item: &RestorePlanItem,
    ) -> RestoreItemResult {
        let worker_adapter = Arc::clone(adapter);
        let worker_item = item.clone();
        let call = call_with_timeout(self.config.item_timeout, "execute", move || {
            worker_adapter.execute(&worker_item)
        });
        match call {
            WorkerCall::Returned(Ok(mut result)) => {
                result.item_id = item.id.clone();
                if result.status == RestoreStatus::Unknown {
                    self.verify_after_unknown(
                        adapter,
                        item,
                        format!(
                            "Adapter reported an unknown outcome{}. Verification did not confirm completion; inspect the application before retrying.",
                            if result.message.trim().is_empty() {
                                String::new()
                            } else {
                                format!(": {}", result.message)
                            }
                        ),
                    )
                } else {
                    result
                }
            }
            WorkerCall::Returned(Err(error)) => result_for(
                item,
                RestoreStatus::Failed,
                format!("Adapter execution failed: {error}"),
                false,
            ),
            WorkerCall::Timeout => self.verify_after_unknown(
                adapter,
                item,
                "Execution timed out. Verification did not confirm completion; inspect the application before retrying.".into(),
            ),
            WorkerCall::Panicked => {
                match self.try_verify(adapter, item) {
                    Some(verified)
                        if verified.status == RestoreStatus::Succeeded && verified.verified =>
                    {
                        result_for(
                        item,
                        RestoreStatus::Succeeded,
                        format!(
                            "Adapter panicked, but verification confirmed completion: {}",
                            verified.message
                        ),
                        true,
                    )
                    }
                    _ => result_for(
                        item,
                        RestoreStatus::Unknown,
                        "Restore adapter panicked during execution and verification did not confirm completion; inspect the target before retrying.".into(),
                        false,
                    ),
                }
            }
            WorkerCall::SpawnFailed(message) => result_for(
                item,
                RestoreStatus::Failed,
                format!("Could not start restore worker: {message}"),
                false,
            ),
        }
    }

    fn verify_after_unknown(
        &self,
        adapter: &Arc<dyn RestoreAdapter>,
        item: &RestorePlanItem,
        uncertain_message: String,
    ) -> RestoreItemResult {
        match self.try_verify(adapter, item) {
            Some(verified) if verified.status == RestoreStatus::Succeeded && verified.verified => {
                result_for(
                    item,
                    RestoreStatus::Succeeded,
                    format!(
                        "{} Verification confirmed completion: {}",
                        uncertain_prefix(&uncertain_message),
                        verified.message
                    ),
                    true,
                )
            }
            Some(verified) => result_for(
                item,
                RestoreStatus::Unknown,
                format!(
                    "{} Verification returned {}: {}",
                    uncertain_message,
                    status_label(verified.status),
                    verified.message
                ),
                false,
            ),
            None => result_for(item, RestoreStatus::Unknown, uncertain_message, false),
        }
    }

    fn try_verify(
        &self,
        adapter: &Arc<dyn RestoreAdapter>,
        item: &RestorePlanItem,
    ) -> Option<RestoreItemResult> {
        let worker_adapter = Arc::clone(adapter);
        let worker_item = item.clone();
        let call = call_with_timeout(self.config.item_timeout, "verify", move || {
            worker_adapter.verify(&worker_item)
        });
        match call {
            WorkerCall::Returned(Ok(result)) => Some(result),
            _ => None,
        }
    }
}

fn uncertain_prefix(message: &str) -> String {
    let trimmed = message.trim();
    let sentence_end = trimmed.find(". Verification").unwrap_or(trimmed.len());
    trimmed[..sentence_end].trim_end_matches('.').to_owned() + "."
}

fn status_label(status: RestoreStatus) -> &'static str {
    match status {
        RestoreStatus::Succeeded => "succeeded",
        RestoreStatus::Skipped => "skipped",
        RestoreStatus::Failed => "failed",
        RestoreStatus::Unknown => "unknown",
    }
}

fn result_for(
    item: &RestorePlanItem,
    status: RestoreStatus,
    message: String,
    verified: bool,
) -> RestoreItemResult {
    RestoreItemResult {
        item_id: item.id.clone(),
        status,
        message,
        verified,
    }
}

enum WorkerMessage<T> {
    Returned(CoreResult<T>),
    Panicked,
}

enum WorkerCall<T> {
    Returned(CoreResult<T>),
    Timeout,
    Panicked,
    SpawnFailed(String),
}

fn call_with_timeout<T, F>(timeout: Duration, label: &'static str, operation: F) -> WorkerCall<T>
where
    T: Send + 'static,
    F: FnOnce() -> CoreResult<T> + Send + 'static,
{
    let (sender, receiver) = mpsc::sync_channel(1);
    let thread_name = format!("thendock-restore-{label}");
    let spawn = thread::Builder::new().name(thread_name).spawn(move || {
        let message = match catch_unwind(AssertUnwindSafe(operation)) {
            Ok(result) => WorkerMessage::Returned(result),
            Err(_) => WorkerMessage::Panicked,
        };
        let _ = sender.send(message);
    });
    if let Err(error) = spawn {
        return WorkerCall::SpawnFailed(error.to_string());
    }
    match receiver.recv_timeout(timeout) {
        Ok(WorkerMessage::Returned(result)) => WorkerCall::Returned(result),
        Ok(WorkerMessage::Panicked) => WorkerCall::Panicked,
        Err(mpsc::RecvTimeoutError::Timeout) => WorkerCall::Timeout,
        Err(mpsc::RecvTimeoutError::Disconnected) => WorkerCall::Panicked,
    }
}

enum Revalidation {
    Ready(Box<RestorePlanItem>),
    Skip(String),
    Fail(String),
}

impl RestoreEngine {
    fn validate_confirmation(
        &self,
        plan: &RestorePlan,
        confirmation: &RestoreConfirmation,
    ) -> CoreResult<BTreeSet<String>> {
        if confirmation.plan_id != plan.id {
            return Err(CoreError::InvalidInput(
                "confirmation does not match the previewed plan id".into(),
            ));
        }
        let known: BTreeSet<&str> = plan.items.iter().map(|item| item.id.as_str()).collect();
        let mut approved = BTreeSet::new();
        for item_id in &confirmation.approved_item_ids {
            if !known.contains(item_id.as_str()) {
                return Err(CoreError::InvalidInput(format!(
                    "confirmation contains unknown restore item `{item_id}`"
                )));
            }
            if !approved.insert(item_id.clone()) {
                return Err(CoreError::InvalidInput(format!(
                    "confirmation contains duplicate restore item `{item_id}`"
                )));
            }
        }
        let now = self.clock.now();
        if confirmation.confirmed_at > now + self.config.max_clock_skew {
            return Err(CoreError::InvalidInput(
                "confirmation timestamp is in the future".into(),
            ));
        }
        if plan.created_at > now + self.config.max_clock_skew {
            return Err(CoreError::InvalidInput(
                "preview timestamp is in the future".into(),
            ));
        }
        if confirmation.confirmed_at < plan.created_at - self.config.max_clock_skew {
            return Err(CoreError::InvalidInput(
                "confirmation predates the previewed plan".into(),
            ));
        }
        if now - confirmation.confirmed_at > self.config.confirmation_ttl {
            return Err(CoreError::InvalidInput(
                "confirmation is stale; preview again before restoring".into(),
            ));
        }
        Ok(approved)
    }

    fn claim_plan(
        &self,
        plan: &RestorePlan,
        confirmation: &RestoreConfirmation,
    ) -> CoreResult<StoredPlan> {
        let mut plans = self
            .plans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(stored) = plans.get_mut(&plan.id) else {
            return Err(CoreError::InvalidInput(
                "restore plan was not built by this engine".into(),
            ));
        };
        if stored.plan != *plan {
            return Err(CoreError::InvalidInput(
                "restore plan does not match the previewed plan".into(),
            ));
        }
        if confirmation.plan_id != stored.plan.id {
            return Err(CoreError::InvalidInput(
                "confirmation does not match the previewed plan id".into(),
            ));
        }
        match stored.status {
            PlanStatus::Ready => {}
            PlanStatus::Used => {
                return Err(CoreError::InvalidInput(
                    "restore plan has already been confirmed".into(),
                ))
            }
            PlanStatus::Cancelled => {
                return Err(CoreError::InvalidInput("restore plan was cancelled".into()))
            }
        }
        stored.status = PlanStatus::Used;
        Ok(stored.clone())
    }

    fn authorize(
        &self,
        scope: PermissionScope,
        plan: &RestorePlan,
        item: &RestorePlanItem,
        confirmation: &RestoreConfirmation,
    ) -> bool {
        let Some(authorizer) = &self.authorizer else {
            return scope != PermissionScope::Overwrite;
        };
        catch_unwind(AssertUnwindSafe(|| {
            authorizer(scope, plan, item, confirmation).unwrap_or(false)
        }))
        .unwrap_or(false)
    }

    fn revalidate_item(
        &self,
        original: &RestorePlanItem,
        observation: &Observation,
        adapter: &Arc<dyn RestoreAdapter>,
        historical_displays: &[DisplayInfo],
    ) -> CoreResult<Revalidation> {
        let worker_adapter = Arc::clone(adapter);
        let worker_observation = observation.clone();
        let call = call_with_timeout(self.config.item_timeout, "preview", move || {
            worker_adapter.preview(&worker_observation)
        });
        let preview = match call {
            WorkerCall::Returned(Ok(item)) => item,
            WorkerCall::Returned(Err(error)) => {
                return Ok(Revalidation::Fail(format!(
                    "Target revalidation failed: {error}"
                )))
            }
            WorkerCall::Timeout => {
                return Ok(Revalidation::Fail(
                    "Target revalidation timed out; nothing was executed.".into(),
                ))
            }
            WorkerCall::Panicked => {
                return Ok(Revalidation::Fail(
                    "Adapter panicked while revalidating the target; nothing was executed.".into(),
                ))
            }
            WorkerCall::SpawnFailed(message) => return Err(CoreError::Unavailable(message)),
        };
        let mut warnings = Vec::new();
        let mut effective = self.normalize_preview_item(
            preview,
            observation,
            adapter,
            Some(&original.id),
            historical_displays,
            &mut warnings,
        );
        if matches!(
            effective.disposition,
            RestoreDisposition::Unavailable | RestoreDisposition::ViewOnly
        ) {
            let reason = effective
                .reason
                .clone()
                .unwrap_or_else(|| "Target is no longer available for restore.".into());
            return Ok(Revalidation::Skip(reason));
        }
        if effective.disposition == RestoreDisposition::NeedsConfirmation
            && original.disposition != RestoreDisposition::NeedsConfirmation
        {
            return Ok(Revalidation::Fail(
                "Target now requires a fresh preview and confirmation; nothing was executed."
                    .into(),
            ));
        }
        if preview_contract_changed(original, &effective) {
            return Ok(Revalidation::Fail(
                "The target identity or version changed between preview and confirmation; nothing was executed. Preview the current target again before confirming."
                    .into(),
            ));
        }
        effective.id = original.id.clone();
        Ok(Revalidation::Ready(Box::new(effective)))
    }
}

fn preview_contract_changed(original: &RestorePlanItem, current: &RestorePlanItem) -> bool {
    // Adapters encode preview-time identity and version in this opaque contract.
    // Drift invalidates the user's confirmation instead of silently adopting it.
    original.current_state != current.current_state
        || original.version_diff != current.version_diff
        || original.proposed_action != current.proposed_action
}

impl RestoreEngine {
    /// Build a preview-only restore plan. Calling this method never invokes an
    /// adapter's `execute` method or a process launcher.
    pub fn build_plan(&self, observations: &[Observation]) -> RestorePlan {
        self.build_plan_with_displays(observations, &[])
    }

    pub fn build_plan_with_displays(
        &self,
        observations: &[Observation],
        historical_displays: &[DisplayInfo],
    ) -> RestorePlan {
        let created_at = self.clock.now();
        let plan_id = self.allocate_plan_id();
        let mut items = Vec::with_capacity(observations.len());
        let mut warnings = Vec::new();
        let mut observations_by_item = HashMap::new();

        for (index, observation) in observations.iter().enumerate() {
            let item_id = format!("{plan_id}-item-{:04}", index + 1);
            let adapter = self.find_matching_adapter(observation);
            let raw_item = match adapter {
                Some(adapter) => {
                    self.preview_for_plan(observation, adapter, historical_displays, &mut warnings)
                }
                None => {
                    let adapter_name = if observation.source.adapter.trim().is_empty() {
                        "unknown".to_owned()
                    } else {
                        observation.source.adapter.clone()
                    };
                    warnings.push(format!(
                        "No restore adapter was registered for observation {} (adapter: {}).",
                        observation.id, adapter_name
                    ));
                    unavailable_item(
                        observation,
                        &adapter_name,
                        format!("No restore adapter is registered for `{adapter_name}`."),
                        "View captured evidence only.".into(),
                    )
                }
            };
            let mut item = raw_item;
            item.id = item_id.clone();
            item.observation_id = observation.id.clone();
            item.source_kind = observation.source.kind;
            if item.title.trim().is_empty() {
                item.title = observation
                    .title
                    .clone()
                    .unwrap_or_else(|| observation.object_id.clone());
            }
            if item.proposed_action.trim().is_empty() {
                item.proposed_action = "Review this target before restoring.".into();
            }
            observations_by_item.insert(item_id, observation.clone());
            items.push(item);
        }

        let plan = RestorePlan {
            id: plan_id.clone(),
            created_at,
            items,
            warnings,
        };
        let stored = StoredPlan {
            plan: plan.clone(),
            observations: observations_by_item,
            historical_displays: historical_displays.to_vec(),
            status: PlanStatus::Ready,
        };
        self.plans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(plan_id, stored);
        plan
    }

    /// Explicitly discard a preview. This only updates the in-memory single-use
    /// guard and never touches applications or targets.
    pub fn cancel_plan(&self, plan: &RestorePlan) -> CoreResult<()> {
        let mut plans = self
            .plans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(stored) = plans.get_mut(&plan.id) else {
            return Err(CoreError::NotFound(format!("restore plan {}", plan.id)));
        };
        match stored.status {
            PlanStatus::Ready => {
                stored.status = PlanStatus::Cancelled;
                Ok(())
            }
            PlanStatus::Cancelled => Ok(()),
            PlanStatus::Used => Err(CoreError::InvalidInput(
                "a confirmed restore plan cannot be cancelled".into(),
            )),
        }
    }

    fn allocate_plan_id(&self) -> String {
        let plans = self
            .plans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            let candidate = self.id_generator.next_id("restore-plan");
            if !plans.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    fn find_matching_adapter(&self, observation: &Observation) -> Option<Arc<dyn RestoreAdapter>> {
        self.adapters.iter().find_map(|adapter| {
            let matches =
                catch_unwind(AssertUnwindSafe(|| adapter.can_handle(observation))).unwrap_or(false);
            matches.then(|| Arc::clone(adapter))
        })
    }

    fn adapter_by_id(&self, adapter_id: &str) -> Option<Arc<dyn RestoreAdapter>> {
        self.adapters
            .iter()
            .find(|adapter| adapter.adapter_id() == adapter_id)
            .cloned()
    }

    fn preview_for_plan(
        &self,
        observation: &Observation,
        adapter: Arc<dyn RestoreAdapter>,
        historical_displays: &[DisplayInfo],
        warnings: &mut Vec<String>,
    ) -> RestorePlanItem {
        let preview = catch_unwind(AssertUnwindSafe(|| adapter.preview(observation)));
        match preview {
            Ok(Ok(item)) => self.normalize_preview_item(
                item,
                observation,
                &adapter,
                None,
                historical_displays,
                warnings,
            ),
            Ok(Err(error)) => {
                warnings.push(format!(
                    "Restore adapter `{}` could not preview observation {}.",
                    adapter.adapter_id(),
                    observation.id
                ));
                unavailable_item(
                    observation,
                    adapter.adapter_id(),
                    format!("Preview failed: {error}"),
                    "No action can be taken until preview succeeds.".into(),
                )
            }
            Err(_) => {
                warnings.push(format!(
                    "Restore adapter `{}` panicked while previewing observation {}.",
                    adapter.adapter_id(),
                    observation.id
                ));
                unavailable_item(
                    observation,
                    adapter.adapter_id(),
                    "Restore adapter panicked while building the preview.".into(),
                    "No action can be taken for this item.".into(),
                )
            }
        }
    }

    fn normalize_preview_item(
        &self,
        mut item: RestorePlanItem,
        observation: &Observation,
        adapter: &Arc<dyn RestoreAdapter>,
        preserved_id: Option<&str>,
        historical_displays: &[DisplayInfo],
        warnings: &mut Vec<String>,
    ) -> RestorePlanItem {
        item.id = preserved_id.unwrap_or_default().to_owned();
        item.observation_id = observation.id.clone();
        item.adapter_id = adapter.adapter_id().to_owned();
        item.source_kind = observation.source.kind;
        if item.title.trim().is_empty() {
            item.title = observation
                .title
                .clone()
                .unwrap_or_else(|| observation.object_id.clone());
        }
        if item.proposed_action.trim().is_empty() {
            item.proposed_action = "Review this target before restoring.".into();
        }
        self.attach_adapted_bounds(&mut item, observation, historical_displays, warnings);
        item
    }

    fn attach_adapted_bounds(
        &self,
        item: &mut RestorePlanItem,
        observation: &Observation,
        historical_displays: &[DisplayInfo],
        warnings: &mut Vec<String>,
    ) {
        let Some(topology) = &self.displays else {
            return;
        };
        let Some(historical_bounds) = historical_bounds(observation) else {
            return;
        };
        let displays_for_observation = if historical_displays.is_empty() {
            observation_historical_displays(observation)
        } else {
            historical_displays.to_vec()
        };
        let current_displays = match topology.current_displays() {
            Ok(displays) => displays,
            Err(_) => {
                warnings.push(format!(
                    "Current display topology was unavailable for observation {}.",
                    observation.id
                ));
                return;
            }
        };
        match fit_bounds_to_displays(
            historical_bounds,
            &displays_for_observation,
            &current_displays,
        ) {
            Some(adapted) => {
                item.current_state =
                    Some(attach_bounds_to_state(item.current_state.take(), adapted));
            }
            None => warnings.push(format!(
                "No usable current display was available to adapt bounds for observation {}.",
                observation.id
            )),
        }
    }
}

fn unavailable_item(
    observation: &Observation,
    adapter_id: &str,
    reason: String,
    proposed_action: String,
) -> RestorePlanItem {
    RestorePlanItem {
        id: String::new(),
        observation_id: observation.id.clone(),
        adapter_id: adapter_id.to_owned(),
        title: observation
            .title
            .clone()
            .unwrap_or_else(|| observation.object_id.clone()),
        source_kind: observation.source.kind,
        disposition: RestoreDisposition::Unavailable,
        reason: Some(reason),
        proposed_action,
        current_state: None,
        version_diff: None,
    }
}

fn historical_bounds(observation: &Observation) -> Option<WindowBounds> {
    let mut candidates = Vec::new();
    if let Some(restore) = &observation.restore {
        candidates.push(&restore.metadata);
    }
    candidates.push(&observation.payload);
    for value in candidates {
        for candidate in [
            value.get("bounds"),
            value.get("window_bounds"),
            value.pointer("/window/bounds"),
            value.pointer("/restore/bounds"),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(bounds) = serde_json::from_value::<WindowBounds>(candidate.clone()) {
                return Some(bounds);
            }
        }
    }
    None
}

fn observation_historical_displays(observation: &Observation) -> Vec<DisplayInfo> {
    let mut candidates = Vec::new();
    if let Some(restore) = &observation.restore {
        candidates.push(&restore.metadata);
    }
    candidates.push(&observation.payload);
    for value in candidates {
        for key in ["historical_displays", "displays"] {
            if let Some(candidate) = value.get(key) {
                if let Ok(displays) = serde_json::from_value::<Vec<DisplayInfo>>(candidate.clone())
                {
                    if !displays.is_empty() {
                        return displays;
                    }
                }
            }
        }
    }
    Vec::new()
}

pub fn attach_bounds_to_state(current_state: Option<String>, bounds: WindowBounds) -> String {
    let Ok(bounds_value) = serde_json::to_value(bounds) else {
        return current_state.unwrap_or_default();
    };
    if let Some(existing) = current_state.as_deref() {
        if let Ok(serde_json::Value::Object(mut map)) =
            serde_json::from_str::<serde_json::Value>(existing)
        {
            map.insert("adapted_bounds".into(), bounds_value.clone());
            if let Ok(serialized) = serde_json::to_string(&serde_json::Value::Object(map)) {
                return serialized;
            }
        }
        let suffix = format!("adapted_bounds={bounds_value}");
        if existing.trim().is_empty() {
            return suffix;
        }
        if existing.contains("adapted_bounds=") {
            return existing.to_owned();
        }
        return format!("{}; {suffix}", existing.trim_end_matches(';'));
    }
    format!("adapted_bounds={bounds_value}")
}

impl RestoreEngine {
    pub fn confirm(
        &self,
        plan: &RestorePlan,
        confirmation: RestoreConfirmation,
    ) -> CoreResult<RestoreReport> {
        let cancel = CancelToken::new();
        self.confirm_cancellable(plan, confirmation, &cancel)
    }

    pub fn confirm_cancellable(
        &self,
        plan: &RestorePlan,
        confirmation: RestoreConfirmation,
        cancel: &CancelToken,
    ) -> CoreResult<RestoreReport> {
        let approved = self.validate_confirmation(plan, &confirmation)?;
        let stored = self.claim_plan(plan, &confirmation)?;
        let mut results = Vec::with_capacity(stored.plan.items.len());
        let mut permission_denied = false;

        for item in &stored.plan.items {
            if !approved.contains(&item.id) {
                results.push(result_for(
                    item,
                    RestoreStatus::Skipped,
                    "Not approved in the restore confirmation.".into(),
                    false,
                ));
                continue;
            }
            if matches!(
                item.disposition,
                RestoreDisposition::Unavailable | RestoreDisposition::ViewOnly
            ) {
                results.push(result_for(
                    item,
                    RestoreStatus::Skipped,
                    item.reason
                        .clone()
                        .unwrap_or_else(|| "This item cannot be reopened.".into()),
                    false,
                ));
                continue;
            }
            if permission_denied {
                results.push(result_for(
                    item,
                    RestoreStatus::Skipped,
                    "Restore permission is no longer available.".into(),
                    false,
                ));
                continue;
            }
            if cancel.is_cancelled() {
                results.push(result_for(
                    item,
                    RestoreStatus::Skipped,
                    "Restore was cancelled before this item started.".into(),
                    false,
                ));
                continue;
            }

            if !self.authorize(PermissionScope::Restore, plan, item, &confirmation) {
                permission_denied = true;
                results.push(result_for(
                    item,
                    RestoreStatus::Failed,
                    "Restore permission was not reauthorized for confirmation.".into(),
                    false,
                ));
                continue;
            }
            if item.disposition == RestoreDisposition::NeedsConfirmation {
                if !confirmation.second_confirmation {
                    results.push(result_for(
                        item,
                        RestoreStatus::Failed,
                        "Overwrite requires second_confirmation.".into(),
                        false,
                    ));
                    continue;
                }
                if !self.authorize(PermissionScope::Overwrite, plan, item, &confirmation) {
                    results.push(result_for(
                        item,
                        RestoreStatus::Failed,
                        "Overwrite permission was not granted.".into(),
                        false,
                    ));
                    continue;
                }
            }

            let Some(observation) = stored.observations.get(&item.id) else {
                results.push(result_for(
                    item,
                    RestoreStatus::Failed,
                    "Preview context for this item was missing.".into(),
                    false,
                ));
                continue;
            };
            let Some(adapter) = self.adapter_by_id(&item.adapter_id) else {
                results.push(result_for(
                    item,
                    RestoreStatus::Failed,
                    "The matching restore adapter is no longer registered.".into(),
                    false,
                ));
                continue;
            };

            let effective = match self.revalidate_item(
                item,
                observation,
                &adapter,
                &stored.historical_displays,
            ) {
                Ok(Revalidation::Ready(item)) => *item,
                Ok(Revalidation::Skip(message)) => {
                    results.push(result_for(item, RestoreStatus::Skipped, message, false));
                    continue;
                }
                Ok(Revalidation::Fail(message)) => {
                    results.push(result_for(item, RestoreStatus::Failed, message, false));
                    continue;
                }
                Err(error) => {
                    results.push(result_for(
                        item,
                        RestoreStatus::Failed,
                        format!("Target revalidation failed: {error}"),
                        false,
                    ));
                    continue;
                }
            };

            results.push(self.execute_item(&adapter, &effective));
        }

        Ok(RestoreReport {
            plan_id: plan.id.clone(),
            executed_at: self.clock.now(),
            results,
            cancelled: cancel.is_cancelled(),
        })
    }
}
