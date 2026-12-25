use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::Duration as ChronoDuration;
use thendock_activity::{
    ActivityCollector, ActivityConfig, ActivityError, ActivityProvider, ActivityResult,
    ActivitySink, CollectorConfig, ContextStoreSink, ProviderEventSender, ProviderSample,
    RunMarkerStore, WindowInfo, WorkspaceState,
};
use thendock_capture::{
    thumbnail_blob_id, CaptureContext, CaptureEngine, CaptureOutcome, CaptureStatus,
};
use thendock_core::{
    BlobStore, Clock, ContextStore, CoreResult, DeleteReport, DisplayInfo, Gap, GapReason,
    Observation, RecordingState, RetentionPolicy, Timestamp, WindowSnapshot, WorkspaceSnapshot,
};
use thendock_privacy::{
    EncryptedBlobStore, EncryptedRecordingConsentStore, ExclusionPolicy, LifecycleService,
    RecordingController, WindowContext,
};
use thendock_resource::{ModuleStateSource, ResourceModule};

use crate::adapters::AdapterAssembly;
use crate::capture;
use crate::config::AppConfig;
use crate::encrypted_store::EncryptedSqliteContextStore;
use crate::grants::EncryptedRunMarkerStore;
use crate::ocr::ProductionOcrService;
use crate::scheduler::{
    ActivityFactory, AgentSyncSummary, CaptureContextProvider, CaptureFactory, ConsentSource,
    RuntimeScheduler, RuntimeSchedulerConfig, RuntimeSchedulerError, RuntimeSchedulerHooks,
    SchedulerActivity, SchedulerAgentSync, SchedulerCapture, SchedulerRetention,
};
use crate::storage_budget::StorageBudgetMonitor;
use crate::system_signals::default_signal_probe;

const MAX_RELATED_OBSERVATIONS: usize = 8;
const RELATED_OBSERVATION_TTL_SECS: i64 = 60;

#[derive(Default)]
struct Inventory {
    ready: bool,
    error: Option<String>,
    windows: Vec<WindowInfo>,
    foreground: Option<WindowInfo>,
    displays: Vec<DisplayInfo>,
    locked: Option<bool>,
    last_input_at: Option<Timestamp>,
    virtual_desktop: Option<String>,
    recent_observations: VecDeque<(Timestamp, String)>,
}

pub(crate) struct SharedActivityState {
    inner: Mutex<Inventory>,
}

impl SharedActivityState {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(Inventory::default()),
        }
    }

    fn reset(&self) {
        *self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Inventory::default();
    }

    fn update_sample(&self, sample: ProviderSample) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if sample.foreground.is_some() {
            inner.foreground = sample.foreground;
        }
        if sample.last_input_at.is_some() {
            inner.last_input_at = sample.last_input_at;
        }
        if sample.locked.is_some() {
            inner.locked = sample.locked;
        }
        inner.error = None;
    }

    fn update_workspace(&self, workspace: WorkspaceState) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.windows = workspace.windows;
        if let Some(foreground) = workspace.foreground {
            inner.foreground = Some(foreground);
        }
        inner.displays = workspace.displays;
        inner.virtual_desktop = workspace.virtual_desktop;
        inner.ready = true;
        inner.error = None;
    }

    fn mark_error(&self, message: impl Into<String>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.ready = false;
        inner.error = Some(message.into());
    }

    fn invalidate(&self, message: impl Into<String>) {
        self.mark_error(message);
    }

    fn health(&self) -> Result<(), String> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &inner.error {
            return Err(error.clone());
        }
        if !inner.ready {
            return Err("window privacy inventory is not ready".to_owned());
        }
        Ok(())
    }

    fn capture_context(
        &self,
        recording_state: RecordingState,
        idle_threshold: ChronoDuration,
        now: Timestamp,
    ) -> Result<CaptureContext, String> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(error) = &inner.error {
            return Err(error.clone());
        }
        if !inner.ready {
            return Err("window privacy inventory is not ready".to_owned());
        }
        let locked = inner
            .locked
            .ok_or_else(|| "session lock state is unavailable".to_owned())?;
        let effective_state = if recording_state != RecordingState::Active {
            recording_state
        } else if locked {
            RecordingState::Locked
        } else if inner.last_input_at.is_some_and(|last| {
            last.checked_add_signed(idle_threshold)
                .is_some_and(|idle_at| now >= idle_at)
        }) {
            RecordingState::Idle
        } else {
            RecordingState::Active
        };
        let foreground = inner.foreground.clone();
        let mut windows = inner.windows.clone();
        if let Some(foreground) = &foreground {
            windows.retain(|window| !same_window(window, foreground));
            windows.push(foreground.clone());
        }
        let snapshots = windows
            .iter()
            .map(|window| {
                let focused = foreground
                    .as_ref()
                    .is_some_and(|current| same_window(window, current));
                to_window_snapshot(window, focused)
            })
            .collect();
        let active_display_id = active_display_for(foreground.as_ref(), &inner.displays);
        let related_observation_ids = if effective_state == RecordingState::Active {
            let cutoff = now - ChronoDuration::seconds(RELATED_OBSERVATION_TTL_SECS);
            let mut seen = BTreeSet::new();
            inner
                .recent_observations
                .iter()
                .rev()
                .filter(|(at, _)| *at >= cutoff && *at <= now)
                .filter(|(_, id)| seen.insert(id.clone()))
                .map(|(_, id)| id.clone())
                .collect()
        } else {
            Vec::new()
        };
        Ok(CaptureContext {
            recording_state: effective_state,
            active_display_id,
            windows: snapshots,
            related_observation_ids,
            budget_exhausted: false,
        })
    }

    fn record_allowed_observation(&self, at: Timestamp, observation_id: String) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.recent_observations.push_back((at, observation_id));
        while inner.recent_observations.len() > MAX_RELATED_OBSERVATIONS {
            inner.recent_observations.pop_front();
        }
    }
}

pub(crate) struct PrivacyTrackingActivitySink<S> {
    inner: S,
    policy: Arc<RwLock<ExclusionPolicy>>,
    inventory: Arc<SharedActivityState>,
}

impl<S> PrivacyTrackingActivitySink<S> {
    pub(crate) fn new(
        inner: S,
        policy: Arc<RwLock<ExclusionPolicy>>,
        inventory: Arc<SharedActivityState>,
    ) -> Self {
        Self {
            inner,
            policy,
            inventory,
        }
    }

    fn current_policy(&self) -> ExclusionPolicy {
        self.policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

fn website_from_observation(observation: &Observation) -> Option<String> {
    observation
        .uri
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            observation
                .restore
                .as_ref()
                .filter(|restore| {
                    restore.kind.eq_ignore_ascii_case("url") && !restore.value.trim().is_empty()
                })
                .map(|restore| restore.value.clone())
        })
}

fn website_from_snapshot_window(window: &WindowSnapshot) -> Option<String> {
    window
        .restore
        .as_ref()
        .filter(|restore| {
            restore.kind.eq_ignore_ascii_case("url") && !restore.value.trim().is_empty()
        })
        .map(|restore| restore.value.clone())
}

impl<S: ActivitySink> ActivitySink for PrivacyTrackingActivitySink<S> {
    fn record_observation(&self, observation: &Observation) -> CoreResult<bool> {
        let policy = self.current_policy();
        let website = website_from_observation(observation);
        let context = WindowContext {
            process: observation.app.clone(),
            title: observation.title.clone(),
            website,
        };
        if !policy.evaluate_window(&context).allowed {
            let duration_ms = observation
                .payload
                .get("duration_ms")
                .and_then(|value| value.as_i64())
                .unwrap_or(0)
                .max(0);
            let end = observation
                .observed_at
                .checked_add_signed(ChronoDuration::milliseconds(duration_ms))
                .unwrap_or(observation.observed_at);
            let gap = Gap {
                id: format!("gap-privacy-{}", observation.id),
                device_id: Some(observation.device_id.clone()),
                start: observation.observed_at,
                end,
                reason: GapReason::PrivacyExcluded,
                detail: Some("Activity excluded by privacy policy".to_owned()),
            };
            return self.inner.record_gap(&gap);
        }
        let inserted = self.inner.record_observation(observation)?;
        if inserted {
            self.inventory
                .record_allowed_observation(observation.observed_at, observation.id.clone());
        }
        Ok(inserted)
    }

    fn record_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool> {
        let policy = self.current_policy();
        let mut sanitized = snapshot.clone();
        for window in &mut sanitized.windows {
            let context = WindowContext {
                process: Some(window.app.clone()),
                title: window.title.clone(),
                website: website_from_snapshot_window(window),
            };
            if !policy.evaluate_window(&context).allowed {
                window.title = None;
                window.restore = None;
            }
        }
        self.inner.record_snapshot(&sanitized)
    }

    fn record_gap(&self, gap: &Gap) -> CoreResult<bool> {
        self.inner.record_gap(gap)
    }
}

pub(crate) struct InventoryActivityProvider<P> {
    inner: P,
    clock: Arc<dyn Clock>,
    inventory: Arc<SharedActivityState>,
}

impl<P> InventoryActivityProvider<P> {
    pub(crate) fn new(
        inner: P,
        clock: Arc<dyn Clock>,
        inventory: Arc<SharedActivityState>,
    ) -> Self {
        Self {
            inner,
            clock,
            inventory,
        }
    }
}

impl<P: ActivityProvider> ActivityProvider for InventoryActivityProvider<P> {
    fn start(&mut self, events: ProviderEventSender) -> ActivityResult<()> {
        self.inventory.reset();
        self.inner.start(events)?;
        let now = self.clock.now();
        match self.inner.poll(now) {
            Ok(sample) => self.inventory.update_sample(sample),
            Err(error) => {
                self.inventory
                    .mark_error(format!("initial provider sample failed: {error}"));
                let _ = self.inner.stop();
                return Err(error);
            }
        }
        match self.inner.capture_workspace(now) {
            Ok(Some(workspace)) => self.inventory.update_workspace(workspace),
            Ok(None) => {
                let message = "initial workspace inventory was empty";
                self.inventory.mark_error(message);
                let _ = self.inner.stop();
                return Err(ActivityError::provider(message));
            }
            Err(error) => {
                self.inventory
                    .mark_error(format!("initial workspace inventory failed: {error}"));
                let _ = self.inner.stop();
                return Err(error);
            }
        }
        Ok(())
    }

    fn poll(&mut self, now: Timestamp) -> ActivityResult<ProviderSample> {
        match self.inner.poll(now) {
            Ok(sample) => {
                self.inventory.update_sample(sample.clone());
                Ok(sample)
            }
            Err(error) => {
                self.inventory
                    .mark_error(format!("provider poll failed: {error}"));
                Err(error)
            }
        }
    }

    fn capture_workspace(&mut self, now: Timestamp) -> ActivityResult<Option<WorkspaceState>> {
        match self.inner.capture_workspace(now) {
            Ok(Some(workspace)) => {
                self.inventory.update_workspace(workspace.clone());
                Ok(Some(workspace))
            }
            Ok(None) => {
                let message = "workspace inventory was empty";
                self.inventory.mark_error(message);
                Err(ActivityError::provider(message))
            }
            Err(error) => {
                self.inventory
                    .mark_error(format!("workspace inventory failed: {error}"));
                Err(error)
            }
        }
    }

    fn stop(&mut self) -> ActivityResult<()> {
        let result = self.inner.stop();
        self.inventory.invalidate("activity provider stopped");
        result
    }
}

struct CollectedActivity {
    collector: Option<ActivityCollector>,
    inventory: Arc<SharedActivityState>,
}

impl CollectedActivity {
    fn new(collector: ActivityCollector, inventory: Arc<SharedActivityState>) -> Self {
        Self {
            collector: Some(collector),
            inventory,
        }
    }
}

impl SchedulerActivity for CollectedActivity {
    fn set_paused(&mut self, paused: bool) -> Result<(), String> {
        self.collector
            .as_ref()
            .ok_or_else(|| "activity collector is stopped".to_owned())?
            .set_paused(paused)
            .map_err(|error| error.to_string())
    }

    fn health(&mut self) -> Result<(), String> {
        self.inventory.health()
    }

    fn stop(&mut self) -> Result<(), String> {
        let Some(collector) = self.collector.take() else {
            return Ok(());
        };
        collector.stop().map_err(|error| error.to_string())
    }
}

struct RuntimeCaptureTask {
    engine: Option<CaptureEngine>,
    ocr: Arc<ProductionOcrService>,
    display_policies: Arc<crate::capture::DisplayPolicyStore>,
    applied_display_policy_revision: u64,
}

impl RuntimeCaptureTask {
    fn new(
        engine: CaptureEngine,
        ocr: Arc<ProductionOcrService>,
        display_policies: Arc<crate::capture::DisplayPolicyStore>,
        applied_display_policy_revision: u64,
    ) -> Self {
        Self {
            engine: Some(engine),
            ocr,
            display_policies,
            applied_display_policy_revision,
        }
    }
}

struct OcrForegroundGuard<'a>(&'a ProductionOcrService);

impl Drop for OcrForegroundGuard<'_> {
    fn drop(&mut self) {
        self.0.set_foreground_busy(false);
    }
}

impl SchedulerCapture for RuntimeCaptureTask {
    fn start(&mut self) -> Result<(), String> {
        let engine = self
            .engine
            .as_mut()
            .ok_or_else(|| "capture engine is stopped".to_owned())?;
        engine.start();
        Ok(())
    }

    fn tick(&mut self, context: &CaptureContext) -> Result<CaptureOutcome, String> {
        self.ocr.set_foreground_busy(true);
        let _guard = OcrForegroundGuard(&self.ocr);
        let engine = self
            .engine
            .as_mut()
            .ok_or_else(|| "capture engine is stopped".to_owned())?;
        let current_revision = self.display_policies.revision();
        if current_revision != self.applied_display_policy_revision {
            let overrides = self.display_policies.snapshot();
            capture::apply_display_policy_overrides(engine, &overrides)
                .map_err(|error| error.to_string())?;
            self.applied_display_policy_revision = current_revision;
        }
        engine.tick(context).map_err(|error| error.to_string())
    }

    fn set_compression_enabled(&mut self, enabled: bool) {
        if let Some(engine) = self.engine.as_mut() {
            engine.set_compression_enabled(enabled);
        }
    }

    fn purge_expired(&mut self, now: Timestamp, retention: RetentionPolicy) -> Result<(), String> {
        let engine = self
            .engine
            .as_mut()
            .ok_or_else(|| "capture engine is stopped".to_owned())?;
        engine
            .purge_expired(now, retention)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn status(&self) -> Option<CaptureStatus> {
        self.engine.as_ref().map(CaptureEngine::status)
    }

    fn stop(&mut self) -> Result<(), String> {
        if let Some(engine) = self.engine.as_mut() {
            engine.stop().map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

pub(crate) struct RuntimeCaptureContextProvider {
    inventory: Arc<SharedActivityState>,
    clock: Arc<dyn Clock>,
    idle_threshold: ChronoDuration,
    storage_budget: Arc<StorageBudgetMonitor>,
}

impl RuntimeCaptureContextProvider {
    fn new(
        inventory: Arc<SharedActivityState>,
        clock: Arc<dyn Clock>,
        idle_threshold: ChronoDuration,
        storage_budget: Arc<StorageBudgetMonitor>,
    ) -> Self {
        Self {
            inventory,
            clock,
            idle_threshold,
            storage_budget,
        }
    }
}

impl CaptureContextProvider for RuntimeCaptureContextProvider {
    fn context(&self, recording_state: RecordingState) -> Result<CaptureContext, String> {
        let now = self.clock.now();
        let mut context =
            self.inventory
                .capture_context(recording_state, self.idle_threshold, now)?;
        context.budget_exhausted = self.storage_budget.sample(now).budget_exhausted;
        Ok(context)
    }
}

pub(crate) struct StoreLifecycleRetention {
    store: Arc<EncryptedSqliteContextStore>,
    blobs: Arc<EncryptedBlobStore>,
    lifecycle: Arc<LifecycleService>,
    storage_budget: Option<Arc<StorageBudgetMonitor>>,
}

impl StoreLifecycleRetention {
    pub(crate) fn new(
        store: Arc<EncryptedSqliteContextStore>,
        blobs: Arc<EncryptedBlobStore>,
        lifecycle: Arc<LifecycleService>,
    ) -> Self {
        Self {
            store,
            blobs,
            lifecycle,
            storage_budget: None,
        }
    }

    pub(crate) fn with_storage_budget(mut self, storage_budget: Arc<StorageBudgetMonitor>) -> Self {
        self.storage_budget = Some(storage_budget);
        self
    }
}

fn same_window(left: &WindowInfo, right: &WindowInfo) -> bool {
    if let (Some(left_hwnd), Some(right_hwnd)) =
        (left.matching_hints.hwnd, right.matching_hints.hwnd)
    {
        return left_hwnd == right_hwnd;
    }
    if let (Some(left), Some(right)) = (left.stable_id.as_deref(), right.stable_id.as_deref()) {
        if !left.trim().is_empty() && left.trim() == right.trim() {
            return true;
        }
    }
    left.app.eq_ignore_ascii_case(&right.app)
        && left.title == right.title
        && left.matching_hints.pid == right.matching_hints.pid
}

fn to_window_snapshot(window: &WindowInfo, focused: bool) -> WindowSnapshot {
    WindowSnapshot {
        app: if window.app.trim().is_empty() {
            "unknown".to_owned()
        } else {
            window.app.clone()
        },
        title: window.title.clone(),
        stable_id: safe_stable_id(window),
        pid: window.matching_hints.pid,
        focused,
        minimized: window.minimized,
        visible: window.visible,
        bounds: window.bounds,
        virtual_desktop: window.virtual_desktop.clone(),
        restore: window.restore.clone(),
    }
}

fn safe_stable_id(window: &WindowInfo) -> Option<String> {
    let raw = window.stable_id.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if let Some(hwnd) = window.matching_hints.hwnd {
        if lower == hwnd.to_string()
            || lower == format!("{hwnd:x}")
            || lower == format!("0x{hwnd:x}")
        {
            return None;
        }
    }
    if lower.bytes().all(|byte| byte.is_ascii_digit())
        || lower.starts_with("0x") && lower[2..].bytes().all(|byte| byte.is_ascii_hexdigit())
        || lower.starts_with("hwnd")
        || lower.starts_with("window_handle")
        || lower.starts_with("window-handle")
        || lower.starts_with("handle:")
        || lower.starts_with("handle=")
    {
        return None;
    }
    Some(raw.to_owned())
}

fn active_display_for(foreground: Option<&WindowInfo>, displays: &[DisplayInfo]) -> Option<String> {
    if let Some(bounds) = foreground.and_then(|window| window.bounds) {
        let center_x = i64::from(bounds.x) + i64::from(bounds.width) / 2;
        let center_y = i64::from(bounds.y) + i64::from(bounds.height) / 2;
        if let Some(display) = displays.iter().find(|display| {
            display.bounds.is_some_and(|display_bounds| {
                let left = i64::from(display_bounds.x);
                let top = i64::from(display_bounds.y);
                center_x >= left
                    && center_x < left + i64::from(display_bounds.width)
                    && center_y >= top
                    && center_y < top + i64::from(display_bounds.height)
            })
        }) {
            return Some(display.id.clone());
        }
    }
    displays
        .iter()
        .find(|display| display.primary)
        .or_else(|| displays.first())
        .map(|display| display.id.clone())
}

pub(crate) struct ProductionRuntimeDependencies {
    pub clock: Arc<dyn Clock>,
    pub store: Arc<EncryptedSqliteContextStore>,
    pub blobs: Arc<EncryptedBlobStore>,
    pub recording: Arc<RecordingController>,
    pub consent_store: Arc<EncryptedRecordingConsentStore>,
    pub modules: Arc<crate::modules::ModuleController>,
    pub ocr: Arc<ProductionOcrService>,
    pub policy: Arc<RwLock<ExclusionPolicy>>,
    pub lifecycle: Arc<LifecycleService>,
    pub markers: Arc<EncryptedRunMarkerStore>,
    pub adapters: Arc<AdapterAssembly>,
    pub storage_budget: Arc<StorageBudgetMonitor>,
    pub display_policies: Arc<crate::capture::DisplayPolicyStore>,
    #[cfg(test)]
    pub signal_probe: Option<Arc<dyn crate::system_signals::ResourceSignalProbe>>,
}

struct RuntimeAgentSync {
    adapters: Arc<AdapterAssembly>,
    store: Arc<EncryptedSqliteContextStore>,
    device_id: String,
}

impl SchedulerAgentSync for RuntimeAgentSync {
    fn sync(&self, now: Timestamp) -> Result<AgentSyncSummary, String> {
        let configured_sources = self
            .adapters
            .agent_configuration_snapshot()
            .values()
            .filter(|&&configured| configured)
            .count();
        if configured_sources == 0 {
            return Ok(AgentSyncSummary {
                configured_sources: 0,
                synced_sources: 0,
                observations_inserted: 0,
                duplicates_skipped: 0,
                synced_at: Some(now),
            });
        }
        let (refresh, observations) = {
            let mut registry = self
                .adapters
                .agent_registry()
                .map_err(|error| error.to_string())?;
            let refresh = registry.refresh();
            let observations = registry.observations(&self.device_id, now);
            (refresh, observations)
        };
        let report = self
            .store
            .import_scene(&thendock_core::SyntheticScene {
                schema_version: 1,
                observations,
                snapshots: Vec::new(),
                visual_evidence: Vec::new(),
                gaps: Vec::new(),
            })
            .map_err(|error| error.to_string())?;
        Ok(AgentSyncSummary {
            configured_sources,
            synced_sources: refresh.entries.len(),
            observations_inserted: report.observations_inserted,
            duplicates_skipped: report.duplicates_skipped,
            synced_at: Some(now),
        })
    }
}

pub(crate) fn build_production_scheduler(
    config: &AppConfig,
    dependencies: ProductionRuntimeDependencies,
) -> Result<RuntimeScheduler, RuntimeSchedulerError> {
    let ProductionRuntimeDependencies {
        clock,
        store,
        blobs,
        recording,
        consent_store,
        modules,
        ocr,
        policy,
        lifecycle,
        markers,
        adapters,
        storage_budget,
        display_policies,
        #[cfg(test)]
        signal_probe,
    } = dependencies;
    let inventory = Arc::new(SharedActivityState::new());
    let idle_threshold = ActivityConfig::default().idle_threshold();
    let collector_config = CollectorConfig {
        activity: ActivityConfig {
            snapshot_interval_secs: config.capture_tick_interval_secs,
            ..ActivityConfig::default()
        },
        ..CollectorConfig::default()
    };
    let store_for_activity: Arc<dyn ContextStore> = store.clone();
    let markers_for_activity: Arc<dyn RunMarkerStore> = markers;
    let activity_clock = clock.clone();
    let activity_inventory = inventory.clone();
    let activity_policy = policy.clone();
    let activity_device_id = config.device_id.clone();
    let activity_factory: ActivityFactory = Arc::new(move || {
        #[cfg(windows)]
        {
            let sink = Arc::new(PrivacyTrackingActivitySink::new(
                ContextStoreSink::new(store_for_activity.clone()),
                activity_policy.clone(),
                activity_inventory.clone(),
            ));
            let provider = InventoryActivityProvider::new(
                thendock_activity::windows::WindowsActivityProvider::new(),
                activity_clock.clone(),
                activity_inventory.clone(),
            );
            let collector = ActivityCollector::start(
                collector_config.clone(),
                activity_device_id.clone(),
                activity_clock.clone(),
                sink,
                markers_for_activity.clone(),
                provider,
            )
            .map_err(|error| error.to_string())?;
            Ok(Box::new(CollectedActivity::new(
                collector,
                activity_inventory.clone(),
            )) as Box<dyn SchedulerActivity>)
        }
        #[cfg(not(windows))]
        {
            let _ = (
                store_for_activity,
                markers_for_activity,
                activity_clock,
                activity_inventory,
                activity_policy,
                activity_device_id,
                collector_config,
            );
            Err("Windows activity provider is unavailable on this platform".to_owned())
        }
    });
    let capture_device_id = config.device_id.clone();
    let capture_clock = clock.clone();
    let capture_store = store.clone();
    let capture_blobs: Arc<dyn BlobStore> = blobs.clone();
    let capture_recording = recording.clone();
    let capture_policy = policy;
    let capture_ocr = ocr.clone();
    let capture_modules = modules.clone();
    let capture_display_policies = display_policies;
    let capture_factory: CaptureFactory = Arc::new(move || {
        let compression_enabled = capture_modules
            .availability(ResourceModule::Compression)
            .allowed;
        let mut engine = capture::build_capture_engine(
            capture_device_id.clone(),
            capture_clock.clone(),
            capture_store.clone(),
            capture_blobs.clone(),
            capture_recording.clone(),
            capture_policy.clone(),
            capture_ocr.clone(),
        )
        .map_err(|error| error.to_string())?;
        engine.set_compression_enabled(compression_enabled);
        let revision = capture_display_policies.revision();
        let overrides = capture_display_policies.snapshot();
        capture::apply_display_policy_overrides(&mut engine, &overrides)
            .map_err(|error| error.to_string())?;
        Ok(Box::new(RuntimeCaptureTask::new(
            engine,
            capture_ocr.clone(),
            capture_display_policies.clone(),
            revision,
        )) as Box<dyn SchedulerCapture>)
    });
    let context = Arc::new(RuntimeCaptureContextProvider::new(
        inventory,
        clock.clone(),
        idle_threshold,
        storage_budget.clone(),
    ));
    let store_for_observer = store.clone();
    let agent_sync: Arc<dyn SchedulerAgentSync> = Arc::new(RuntimeAgentSync {
        adapters,
        store: store.clone(),
        device_id: config.device_id.clone(),
    });
    let retention = Arc::new(
        StoreLifecycleRetention::new(store, blobs, lifecycle)
            .with_storage_budget(storage_budget.clone()),
    );
    let consent_source: Arc<dyn ConsentSource> = consent_store;
    #[cfg(test)]
    let signal_probe = signal_probe.unwrap_or_else(|| default_signal_probe(storage_budget));
    #[cfg(not(test))]
    let signal_probe = default_signal_probe(storage_budget);
    let modules_for_signals = modules.clone();
    let resource_signal_evaluator: crate::scheduler::ResourceSignalEvaluator =
        Arc::new(move |now| {
            let signals = signal_probe.sample(now);
            modules_for_signals.evaluate_resource_signals(&signals)
        });
    let module_source: Arc<dyn ModuleStateSource> = modules;
    let ocr_for_modules = ocr;
    let last_indexing_allowed = Mutex::new(None);
    let module_observer: crate::scheduler::ModuleStateObserver = Arc::new(move |state| {
        let _ = ocr_for_modules.sync_module_availability();
        let indexing_allowed =
            !state.fail_closed && state.effective_modules.contains(&ResourceModule::Indexing);
        let transitioned_to_enabled = {
            let mut last = last_indexing_allowed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let transitioned = *last != Some(true) && indexing_allowed;
            *last = Some(indexing_allowed);
            transitioned
        };
        store_for_observer.set_indexing_enabled(indexing_allowed);
        if indexing_allowed && (transitioned_to_enabled || store_for_observer.search_index_dirty())
        {
            let _ = store_for_observer.sync_search_index(64);
        }
    });
    RuntimeScheduler::new(
        RuntimeSchedulerConfig {
            capture_tick_interval: Duration::from_secs(config.capture_tick_interval_secs),
            retention_purge_interval: Duration::from_secs(config.retention_purge_interval_secs),
            agent_sync_interval: Duration::from_secs(config.agent_sync_interval_secs),
            ..RuntimeSchedulerConfig::default()
        },
        clock,
        recording,
        RuntimeSchedulerHooks::new(activity_factory, capture_factory, retention, context)
            .with_consent_source(consent_source)
            .with_module_source(module_source)
            .with_module_observer(module_observer)
            .with_resource_signal_evaluator(resource_signal_evaluator)
            .with_agent_sync(agent_sync),
    )
}

impl SchedulerRetention for StoreLifecycleRetention {
    fn retention_policy(&self) -> Result<RetentionPolicy, String> {
        self.lifecycle
            .retention_policy()
            .map_err(|error| error.to_string())
    }

    fn purge(&self, now: Timestamp) -> Result<DeleteReport, String> {
        let result =
            purge_expired_and_reconcile_blobs(&self.store, &self.blobs, &self.lifecycle, now)
                .map_err(|error| error.to_string());
        if let Some(budget) = &self.storage_budget {
            budget.invalidate();
        }
        result
    }
}

pub(crate) fn purge_expired_and_reconcile_blobs(
    store: &EncryptedSqliteContextStore,
    blobs: &EncryptedBlobStore,
    lifecycle: &LifecycleService,
    now: Timestamp,
) -> CoreResult<DeleteReport> {
    let purge_result = lifecycle.purge_expired(now);
    let cleanup_result = cleanup_orphaned_blobs(store, blobs);
    match (purge_result, cleanup_result) {
        (Ok(report), Ok(())) => Ok(report),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
    }
}

fn cleanup_orphaned_blobs<B>(store: &EncryptedSqliteContextStore, blobs: &B) -> CoreResult<()>
where
    B: BlobInventory + ?Sized,
{
    let mut referenced = BTreeSet::new();
    for evidence in store.all_visual_evidence()? {
        referenced.insert(evidence.blob_id.clone());
        referenced.insert(thumbnail_blob_id(&evidence.blob_id));
    }
    cleanup_unreferenced_blobs(&referenced, blobs).map(|_| ())
}

trait BlobInventory {
    fn list_ids(&self) -> CoreResult<Vec<String>>;
    fn delete(&self, id: &str) -> CoreResult<()>;
}

impl BlobInventory for EncryptedBlobStore {
    fn list_ids(&self) -> CoreResult<Vec<String>> {
        EncryptedBlobStore::list_ids(self)
    }

    fn delete(&self, id: &str) -> CoreResult<()> {
        BlobStore::delete(self, id)
    }
}

fn cleanup_unreferenced_blobs<B>(referenced: &BTreeSet<String>, blobs: &B) -> CoreResult<usize>
where
    B: BlobInventory + ?Sized,
{
    let mut removed = 0;
    for id in blobs.list_ids()? {
        if !referenced.contains(&id) {
            blobs.delete(&id)?;
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use chrono::{TimeZone, Utc};
    use thendock_core::{CoreError, SystemClock, WindowBounds};

    fn t0() -> Timestamp {
        Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0)
            .single()
            .expect("timestamp")
    }

    fn sensitive_window() -> WindowInfo {
        WindowInfo::new(
            "KeePassXC",
            Some("exe:c:/synthetic/keepassxc.exe".to_owned()),
        )
        .with_title("Synthetic vault")
        .with_hints(Some(42), Some(7))
        .with_focused(true)
        .with_bounds(WindowBounds {
            x: 100,
            y: 100,
            width: 600,
            height: 400,
        })
    }

    fn display() -> DisplayInfo {
        DisplayInfo {
            id: "display-synthetic".to_owned(),
            bounds: Some(WindowBounds {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }),
            scale_factor: Some(1.0),
            primary: true,
        }
    }

    #[test]
    fn capture_context_fails_closed_and_preserves_privacy_windows_and_states() {
        let inventory = SharedActivityState::new();
        let now = t0();
        assert!(inventory.health().is_err());
        assert!(inventory
            .capture_context(RecordingState::Active, ChronoDuration::minutes(5), now)
            .is_err());
        let sensitive = sensitive_window();
        let sibling = sensitive
            .clone()
            .with_title("Synthetic other vault")
            .with_hints(Some(43), Some(7));
        inventory.update_sample(ProviderSample {
            foreground: Some(sensitive.clone()),
            last_input_at: Some(now),
            locked: Some(false),
        });
        inventory.update_workspace(WorkspaceState {
            foreground: Some(sensitive.clone()),
            windows: vec![sensitive.clone(), sibling],
            displays: vec![display()],
            virtual_desktop: Some("desktop-synthetic".to_owned()),
        });
        let context = inventory
            .capture_context(RecordingState::Active, ChronoDuration::minutes(5), now)
            .expect("ready context");
        assert_eq!(context.recording_state, RecordingState::Active);
        assert_eq!(
            context.active_display_id.as_deref(),
            Some("display-synthetic")
        );
        assert_eq!(context.windows.len(), 2);
        let focused = context
            .windows
            .iter()
            .find(|window| window.focused)
            .expect("focused window");
        assert_eq!(focused.app, "KeePassXC");
        assert_eq!(focused.title.as_deref(), Some("Synthetic vault"));
        assert_eq!(
            focused.stable_id.as_deref(),
            Some("exe:c:/synthetic/keepassxc.exe")
        );

        inventory.update_sample(ProviderSample {
            foreground: None,
            last_input_at: None,
            locked: Some(true),
        });
        let locked = inventory
            .capture_context(RecordingState::Active, ChronoDuration::minutes(5), now)
            .expect("locked context");
        assert_eq!(locked.recording_state, RecordingState::Locked);
        let paused_while_locked = inventory
            .capture_context(RecordingState::Paused, ChronoDuration::minutes(5), now)
            .expect("paused context while locked");
        assert_eq!(paused_while_locked.recording_state, RecordingState::Paused);

        inventory.update_sample(ProviderSample {
            foreground: None,
            last_input_at: Some(now),
            locked: Some(false),
        });
        let paused_after_unlock = inventory
            .capture_context(RecordingState::Paused, ChronoDuration::minutes(5), now)
            .expect("paused context after unlock");
        assert_eq!(paused_after_unlock.recording_state, RecordingState::Paused);
        inventory.update_sample(ProviderSample {
            foreground: None,
            last_input_at: Some(now - ChronoDuration::minutes(6)),
            locked: Some(false),
        });
        let idle = inventory
            .capture_context(RecordingState::Active, ChronoDuration::minutes(5), now)
            .expect("idle context");
        assert_eq!(idle.recording_state, RecordingState::Idle);

        inventory.mark_error("synthetic provider failure");
        assert!(inventory.health().is_err());
        assert!(inventory
            .capture_context(RecordingState::Active, ChronoDuration::minutes(5), now)
            .is_err());
    }

    struct PrimedProvider {
        sample: ProviderSample,
        workspace: WorkspaceState,
        stopped: Arc<AtomicBool>,
    }

    impl ActivityProvider for PrimedProvider {
        fn start(&mut self, _events: ProviderEventSender) -> ActivityResult<()> {
            Ok(())
        }

        fn poll(&mut self, _now: Timestamp) -> ActivityResult<ProviderSample> {
            Ok(self.sample.clone())
        }

        fn capture_workspace(&mut self, _now: Timestamp) -> ActivityResult<Option<WorkspaceState>> {
            Ok(Some(self.workspace.clone()))
        }

        fn stop(&mut self) -> ActivityResult<()> {
            self.stopped.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn inventory_provider_primes_privacy_inventory_and_invalidates_on_stop() {
        let now = t0();
        let sensitive = sensitive_window();
        let stopped = Arc::new(AtomicBool::new(false));
        let inventory = Arc::new(SharedActivityState::new());
        let mut provider = InventoryActivityProvider::new(
            PrimedProvider {
                sample: ProviderSample {
                    foreground: Some(sensitive.clone()),
                    last_input_at: Some(now),
                    locked: Some(false),
                },
                workspace: WorkspaceState {
                    foreground: Some(sensitive),
                    windows: vec![sensitive_window()],
                    displays: vec![display()],
                    virtual_desktop: None,
                },
                stopped: stopped.clone(),
            },
            Arc::new(SystemClock),
            inventory.clone(),
        );
        provider
            .start(ProviderEventSender::new(|_| true))
            .expect("start provider");
        assert!(inventory.health().is_ok());
        let context = inventory
            .capture_context(RecordingState::Active, ChronoDuration::minutes(5), now)
            .expect("primed context");
        assert_eq!(context.windows.len(), 1);
        assert_eq!(context.windows[0].app, "KeePassXC");
        provider.stop().expect("stop provider");
        assert!(stopped.load(Ordering::SeqCst));
        assert!(inventory.health().is_err());
    }

    struct FlakyBlobInventory {
        files: Mutex<BTreeSet<String>>,
        failures_left: AtomicUsize,
        attempted: Mutex<Vec<String>>,
    }

    impl BlobInventory for FlakyBlobInventory {
        fn list_ids(&self) -> CoreResult<Vec<String>> {
            Ok(self
                .files
                .lock()
                .expect("files lock")
                .iter()
                .cloned()
                .collect())
        }

        fn delete(&self, id: &str) -> CoreResult<()> {
            self.attempted
                .lock()
                .expect("attempt lock")
                .push(id.to_owned());
            if self
                .failures_left
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
            {
                return Err(CoreError::Unavailable(
                    "synthetic_blob_delete_failure".into(),
                ));
            }
            self.files.lock().expect("files lock").remove(id);
            Ok(())
        }
    }

    #[test]
    fn orphan_reconciliation_preserves_references_and_retries_after_delete_failure() {
        let referenced = BTreeSet::from(["keep".to_owned(), "keep-thumb".to_owned()]);
        let blobs = FlakyBlobInventory {
            files: Mutex::new(BTreeSet::from([
                "keep".to_owned(),
                "keep-thumb".to_owned(),
                "orphan".to_owned(),
                "orphan-thumb".to_owned(),
            ])),
            failures_left: AtomicUsize::new(1),
            attempted: Mutex::new(Vec::new()),
        };

        let error = cleanup_unreferenced_blobs(&referenced, &blobs).unwrap_err();
        assert!(error.to_string().contains("synthetic_blob_delete_failure"));
        assert_eq!(blobs.files.lock().expect("files lock").len(), 4);
        assert_eq!(
            *blobs.attempted.lock().expect("attempt lock"),
            vec!["orphan"]
        );

        let removed = cleanup_unreferenced_blobs(&referenced, &blobs).unwrap();
        assert_eq!(removed, 2);
        assert_eq!(*blobs.files.lock().expect("files lock"), referenced);
        assert_eq!(
            *blobs.attempted.lock().expect("attempt lock"),
            vec!["orphan", "orphan", "orphan-thumb"]
        );
    }

    #[test]
    fn privacy_tracking_sink_blocks_sensitive_urls_and_links_allowed_observations() {
        use thendock_activity::MemoryActivitySink;
        use thendock_core::{Capabilities, RestoreTarget, SourceKind, SourceRef};

        let now = t0();
        let inventory = Arc::new(SharedActivityState::new());
        inventory.update_sample(ProviderSample {
            foreground: Some(WindowInfo::new("msedge", None).with_focused(true)),
            last_input_at: Some(now),
            locked: Some(false),
        });
        inventory.update_workspace(WorkspaceState {
            foreground: Some(WindowInfo::new("msedge", None).with_focused(true)),
            windows: vec![WindowInfo::new("msedge", None).with_focused(true)],
            displays: vec![display()],
            virtual_desktop: None,
        });
        struct ArcMemorySink(Arc<thendock_activity::MemoryActivitySink>);
        impl ActivitySink for ArcMemorySink {
            fn record_observation(&self, observation: &Observation) -> CoreResult<bool> {
                self.0.record_observation(observation)
            }
            fn record_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool> {
                self.0.record_snapshot(snapshot)
            }
            fn record_gap(&self, gap: &Gap) -> CoreResult<bool> {
                self.0.record_gap(gap)
            }
        }
        let inner = Arc::new(MemoryActivitySink::new());
        let sink = PrivacyTrackingActivitySink::new(
            ArcMemorySink(inner.clone()),
            Arc::new(RwLock::new(ExclusionPolicy::with_defaults())),
            inventory.clone(),
        );

        let allowed = Observation {
            id: "obs-allowed-1".into(),
            device_id: "device-synthetic".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "window:msedge".into(),
            observed_at: now - ChronoDuration::seconds(5),
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("Docs - Microsoft Edge".into()),
            app: Some("msedge".into()),
            project: None,
            uri: Some("https://docs.example.test/guide".into()),
            searchable_text: None,
            version: None,
            git: None,
            restore: Some(RestoreTarget {
                kind: "url".into(),
                value: "https://docs.example.test/guide".into(),
                app: Some("edge".into()),
                ..RestoreTarget::default()
            }),
            payload: serde_json::json!({ "duration_ms": 2000 }),
        };
        let blocked = Observation {
            id: "obs-blocked-1".into(),
            title: Some("Dashboard - Microsoft Edge".into()),
            project: Some("secret-project".into()),
            uri: Some("https://login.example.test/sso".into()),
            git: Some(thendock_core::GitEvidence {
                repository: Some(r"C:\Private\secret-repo".into()),
                branch: Some("secret-branch".into()),
                worktree: Some(r"C:\Private\secret-wt".into()),
                commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
            }),
            version: Some(thendock_core::VersionEvidence {
                kind: "content_hash".into(),
                value: "sha256:secret".into(),
                detail: None,
                observed_at: Some(now),
            }),
            restore: Some(RestoreTarget {
                kind: "url".into(),
                value: "https://login.example.test/sso".into(),
                app: Some("edge".into()),
                ..RestoreTarget::default()
            }),
            ..allowed.clone()
        };

        assert!(sink.record_observation(&allowed).expect("allowed insert"));
        assert!(sink.record_observation(&blocked).expect("blocked gap"));
        let observations = inner.observations();
        let gaps = inner.gaps();
        assert_eq!(observations.len(), 1);
        assert_eq!(observations[0].id, "obs-allowed-1");
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].reason, GapReason::PrivacyExcluded);
        let detail = gaps[0].detail.as_deref().unwrap_or_default();
        assert!(!detail.contains("login.example.test"));
        assert!(!detail.contains("secret-repo"));
        assert!(!detail.contains("secret-branch"));
        assert!(!detail.contains("sha256:secret"));

        let context = inventory
            .capture_context(RecordingState::Active, ChronoDuration::minutes(5), now)
            .expect("capture context");
        assert_eq!(context.related_observation_ids, vec!["obs-allowed-1"]);

        // Sensitive snapshot windows are stripped before persistence.
        let snapshot = WorkspaceSnapshot {
            id: "snap-1".into(),
            device_id: "device-synthetic".into(),
            observed_at: now,
            recorded_at: now,
            windows: vec![WindowSnapshot {
                app: "msedge".into(),
                title: Some("Dashboard - Microsoft Edge".into()),
                stable_id: Some("exe:c:/edge/msedge.exe".into()),
                pid: Some(11),
                focused: true,
                minimized: false,
                visible: true,
                bounds: Some(WindowBounds {
                    x: 0,
                    y: 0,
                    width: 800,
                    height: 600,
                }),
                virtual_desktop: None,
                restore: Some(RestoreTarget {
                    kind: "url".into(),
                    value: "https://login.example.test/sso".into(),
                    app: Some("edge".into()),
                    ..RestoreTarget::default()
                }),
            }],
            virtual_desktop: None,
            displays: vec![display()],
        };
        assert!(sink.record_snapshot(&snapshot).expect("snapshot insert"));
        let saved = inner.snapshots();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].windows[0].title, None);
        assert_eq!(saved[0].windows[0].restore, None);
    }
}
