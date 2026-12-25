use std::collections::{BTreeSet, VecDeque};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Condvar, Mutex,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use thendock_core::{CoreError, CoreResult, DeleteFilter};
use thendock_resource::ResourceModule;
use thendock_ui::{OcrAction, OcrPhase, OcrProgress, OcrStatus, OcrStatusProvider};

use crate::encrypted_store::EncryptedSqliteContextStore;
use crate::modules::ModuleController;

const WAKE_INTERVAL: Duration = Duration::from_millis(50);
const IDLE_MODULE_POLL_INTERVAL: Duration = Duration::from_millis(500);

pub(crate) trait ProductionOcrEngine: Send + Sync {
    /// Establishes any process or runtime boundary before work is admitted.
    fn prepare(&self, _cancellation: &OcrCancellation) -> CoreResult<()> {
        Ok(())
    }

    fn recognize(
        &self,
        evidence_id: &str,
        image_bytes: Vec<u8>,
        cancellation: &OcrCancellation,
    ) -> CoreResult<String>;

    /// Releases engine objects, language pack handles and caches.
    fn unload(&self) {}
}

struct CancellationInner {
    cancelled: AtomicBool,
    modules: Option<Arc<ModuleController>>,
    wake: Mutex<()>,
    wake_condition: Condvar,
}

#[derive(Clone)]
pub(crate) struct OcrCancellation {
    inner: Arc<CancellationInner>,
}

impl OcrCancellation {
    fn new(modules: Arc<ModuleController>) -> Self {
        Self {
            inner: Arc::new(CancellationInner {
                cancelled: AtomicBool::new(false),
                modules: Some(modules),
                wake: Mutex::new(()),
                wake_condition: Condvar::new(),
            }),
        }
    }

    #[cfg(windows)]
    fn detached() -> Self {
        Self {
            inner: Arc::new(CancellationInner {
                cancelled: AtomicBool::new(false),
                modules: None,
                wake: Mutex::new(()),
                wake_condition: Condvar::new(),
            }),
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
            || self
                .inner
                .modules
                .as_ref()
                .is_some_and(|modules| !modules.availability(ResourceModule::Ocr).allowed)
    }

    fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        self.notify();
    }

    fn notify(&self) {
        let _guard = self
            .inner
            .wake
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.inner.wake_condition.notify_all();
    }

    fn wait_timeout(&self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        loop {
            if self.is_cancelled() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline.saturating_duration_since(now);
            let guard = self
                .inner
                .wake
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = self
                .inner
                .wake_condition
                .wait_timeout(guard, remaining.min(WAKE_INTERVAL));
        }
    }
}

struct OcrRuntime {
    status: OcrStatus,
    queue: VecDeque<String>,
    known_ids: BTreeSet<String>,
    total: usize,
    completed: usize,
    paused_for_delete: bool,
}

struct ActiveWorker {
    cancellation: OcrCancellation,
    handle: JoinHandle<()>,
}

struct ProductionOcrInner {
    store: Arc<EncryptedSqliteContextStore>,
    modules: Arc<ModuleController>,
    engine: Arc<dyn ProductionOcrEngine>,
    delay: Duration,
    runtime: Mutex<OcrRuntime>,
    runtime_wake: Condvar,
    worker: Mutex<Option<ActiveWorker>>,
    generation: AtomicU64,
    foreground_busy: AtomicBool,
    last_module_allowed: Mutex<Option<bool>>,
    module_transition: Mutex<()>,
}

pub(crate) struct ProductionOcrService {
    inner: Arc<ProductionOcrInner>,
}

impl ProductionOcrService {
    pub(crate) fn new(
        store: Arc<EncryptedSqliteContextStore>,
        modules: Arc<ModuleController>,
        engine: Arc<dyn ProductionOcrEngine>,
        delay: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(ProductionOcrInner {
                store,
                modules,
                engine,
                delay,
                runtime: Mutex::new(OcrRuntime {
                    status: OcrStatus::disabled(),
                    queue: VecDeque::new(),
                    known_ids: BTreeSet::new(),
                    total: 0,
                    completed: 0,
                    paused_for_delete: false,
                }),
                runtime_wake: Condvar::new(),
                worker: Mutex::new(None),
                generation: AtomicU64::new(0),
                foreground_busy: AtomicBool::new(false),
                last_module_allowed: Mutex::new(None),
                module_transition: Mutex::new(()),
            }),
        }
    }

    pub(crate) fn set_foreground_busy(&self, busy: bool) {
        self.inner.foreground_busy.store(busy, Ordering::SeqCst);
        if !busy {
            if let Some(worker) = self
                .inner
                .worker
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
            {
                worker.cancellation.notify();
            }
        }
    }

    /// Adds newly captured evidence to an already enabled OCR pass without a
    /// history scan. Disabled, cancelled, paused or failed passes learn about
    /// the evidence through the full reconciliation on the next enable.
    pub(crate) fn evidence_captured(&self, evidence_id: &str) -> bool {
        let _transition = self
            .inner
            .module_transition
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.inner.modules.availability(ResourceModule::Ocr).allowed {
            return false;
        }
        let mut runtime = self.runtime();
        if !runtime.status.enabled
            || runtime.paused_for_delete
            || !matches!(runtime.status.phase, OcrPhase::Idle | OcrPhase::Indexing)
        {
            return false;
        }
        if !runtime.known_ids.insert(evidence_id.to_owned()) {
            return false;
        }
        runtime.queue.push_back(evidence_id.to_owned());
        runtime.total = runtime.total.saturating_add(1);
        let pending = runtime.queue.len();
        let completed = runtime.completed;
        let total = runtime.total;
        runtime.status.pending_items = pending;
        if let Some(progress) = runtime.status.progress.as_mut() {
            progress.completed = completed;
            progress.total = Some(total);
            progress.pending_items = pending;
            progress.percent = Some(if total == 0 {
                100.0
            } else {
                completed as f64 * 100.0 / total as f64
            });
        }
        drop(runtime);
        self.inner.runtime_wake.notify_one();
        true
    }

    pub(crate) fn shutdown(&self) {
        let _transition = self
            .inner
            .module_transition
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = self.disable_internal();
    }

    fn runtime(&self) -> std::sync::MutexGuard<'_, OcrRuntime> {
        self.inner
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn raw_status(&self) -> OcrStatus {
        self.runtime().status.clone()
    }

    fn refresh_idle_counts(&self) {
        let idle = {
            let runtime = self.runtime();
            runtime.status.enabled
                && runtime.status.phase == OcrPhase::Idle
                && runtime.queue.is_empty()
        };
        if !idle {
            return;
        }
        let Ok(derived) = self.inner.store.ocr_derived_ids() else {
            return;
        };
        let mut runtime = self.runtime();
        if runtime.status.enabled
            && runtime.status.phase == OcrPhase::Idle
            && runtime.queue.is_empty()
        {
            runtime.status.indexed_items = derived.len();
            runtime.status.pending_items = 0;
            if let Some(progress) = runtime.status.progress.as_mut() {
                progress.completed = derived.len();
                progress.total = Some(derived.len());
                progress.pending_items = 0;
                progress.percent = Some(100.0);
                progress.current_item_id = None;
            }
        }
    }

    fn stop_worker(&self) -> u64 {
        let generation = self
            .inner
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        let active = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(active) = active {
            active.cancellation.cancel();
            self.inner.runtime_wake.notify_all();
            let _ = active.handle.join();
        }
        self.inner.engine.unload();
        generation
    }

    fn set_error(&self, error: impl Into<String>) -> OcrStatus {
        let mut runtime = self.runtime();
        let pending = runtime.queue.len();
        runtime.status.phase = OcrPhase::Error;
        runtime.status.last_error = Some(error.into());
        runtime.status.pending_items = pending;
        if let Some(progress) = runtime.status.progress.as_mut() {
            progress.pending_items = pending;
            progress.current_item_id = None;
        }
        runtime.status.clone()
    }

    fn enable_internal(&self) -> CoreResult<OcrStatus> {
        if !self.inner.modules.availability(ResourceModule::Ocr).allowed {
            return Err(CoreError::PermissionDenied(
                "runtime module `ocr` is disabled or deferred".into(),
            ));
        }
        let generation = self.stop_worker();
        let evidence = match self.inner.store.ocr_eligible_evidence() {
            Ok(evidence) => evidence,
            Err(error) => {
                self.set_error(error.to_string());
                return Err(error);
            }
        };
        let derived = match self.inner.store.ocr_derived_ids() {
            Ok(ids) => ids.into_iter().collect::<BTreeSet<_>>(),
            Err(error) => {
                self.set_error(error.to_string());
                return Err(error);
            }
        };
        let total = evidence.len();
        let indexed_items = evidence
            .iter()
            .filter(|item| derived.contains(&item.id))
            .count();
        let pending: Vec<String> = evidence
            .into_iter()
            .filter(|item| !derived.contains(&item.id))
            .map(|item| item.id)
            .collect();
        let pending_items = pending.len();
        let percent = Some(if total == 0 {
            100.0
        } else {
            indexed_items as f64 * 100.0 / total as f64
        });
        let status = OcrStatus {
            enabled: true,
            phase: OcrPhase::Idle,
            progress: Some(OcrProgress {
                completed: indexed_items,
                total: Some(total),
                pending_items,
                percent,
                current_item_id: None,
            }),
            indexed_items,
            pending_items,
            last_error: None,
        };
        {
            let mut runtime = self.runtime();
            runtime.known_ids = pending.iter().cloned().collect();
            runtime.queue = pending.into();
            runtime.total = total;
            runtime.completed = indexed_items;
            runtime.status = status.clone();
            runtime.paused_for_delete = false;
        }
        self.spawn_worker(generation)?;
        Ok(status)
    }

    fn spawn_worker(&self, generation: u64) -> CoreResult<()> {
        let cancellation = OcrCancellation::new(self.inner.modules.clone());
        let inner = self.inner.clone();
        let worker_cancellation = cancellation.clone();
        let handle = match thread::Builder::new()
            .name("thendock-ocr".into())
            .spawn(move || worker_loop(inner, generation, worker_cancellation))
        {
            Ok(handle) => handle,
            Err(error) => {
                let status = self.set_error(format!("ocr_worker_start_failed:{error}"));
                let _ = status;
                return Err(CoreError::Unavailable(
                    "local OCR worker could not start".into(),
                ));
            }
        };
        *self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ActiveWorker {
            cancellation,
            handle,
        });
        Ok(())
    }

    fn disable_internal(&self) -> OcrStatus {
        self.stop_worker();
        let indexed_items = self
            .inner
            .store
            .ocr_derived_ids()
            .map(|ids| ids.len())
            .unwrap_or_else(|_| self.raw_status().indexed_items);
        let mut runtime = self.runtime();
        runtime.queue.clear();
        runtime.known_ids.clear();
        runtime.paused_for_delete = false;
        runtime.status = OcrStatus {
            enabled: false,
            phase: OcrPhase::Disabled,
            progress: None,
            indexed_items,
            pending_items: 0,
            last_error: None,
        };
        runtime.status.clone()
    }

    fn cancel_internal(&self) -> OcrStatus {
        self.stop_worker();
        let indexed_items = self
            .inner
            .store
            .ocr_derived_ids()
            .map(|ids| ids.len())
            .unwrap_or_else(|_| self.raw_status().indexed_items);
        let mut runtime = self.runtime();
        let pending = runtime.queue.len();
        runtime.queue.clear();
        runtime.known_ids.clear();
        runtime.status.enabled = true;
        runtime.status.phase = OcrPhase::Cancelled;
        runtime.status.indexed_items = indexed_items;
        runtime.status.pending_items = pending;
        if let Some(progress) = runtime.status.progress.as_mut() {
            progress.pending_items = pending;
            progress.current_item_id = None;
        }
        runtime.status.clone()
    }

    fn clear_derived_internal(&self) -> CoreResult<OcrStatus> {
        self.stop_worker();
        self.inner.store.ocr_clear_all_derived_text()?;
        let mut runtime = self.runtime();
        runtime.queue.clear();
        runtime.known_ids.clear();
        runtime.total = 0;
        runtime.completed = 0;
        runtime.paused_for_delete = false;
        runtime.status = OcrStatus::disabled();
        Ok(runtime.status.clone())
    }

    /// Reconciles the persisted module state without touching persistent
    /// configuration. A false -> true transition starts one on-demand pass.
    pub(crate) fn sync_module_availability(&self) -> CoreResult<OcrStatus> {
        let _transition = self
            .inner
            .module_transition
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let allowed = self.inner.modules.availability(ResourceModule::Ocr).allowed;
        let previous = *self
            .inner
            .last_module_allowed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !allowed {
            if previous != Some(false) {
                let _ = self.disable_internal();
            }
            *self
                .inner
                .last_module_allowed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(false);
            return Ok(self.raw_status());
        }
        if previous != Some(true) {
            *self
                .inner
                .last_module_allowed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(true);
            return self.enable_internal();
        }
        Ok(self.raw_status())
    }

    #[cfg(test)]
    pub(crate) fn wait_until_idle(&self) -> bool {
        let status = self.raw_status();
        status.phase == OcrPhase::Idle && !self.inner.foreground_busy.load(Ordering::SeqCst)
    }

    fn persist_enabled(&self, enabled: bool) -> CoreResult<()> {
        self.inner
            .modules
            .set_enabled(ResourceModule::Ocr, enabled)
            .map(|_| ())
    }
}

impl Drop for ProductionOcrService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl OcrStatusProvider for ProductionOcrService {
    fn status(&self) -> OcrStatus {
        if let Err(error) = self.sync_module_availability() {
            self.set_error(error.to_string())
        } else {
            self.refresh_idle_counts();
            self.raw_status()
        }
    }

    fn control(&self, action: OcrAction) -> CoreResult<OcrStatus> {
        let _transition = self
            .inner
            .module_transition
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match action {
            OcrAction::Enable => {
                self.persist_enabled(true)?;
                *self
                    .inner
                    .last_module_allowed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(true);
                self.enable_internal()
            }
            OcrAction::Disable => {
                let persisted = self.persist_enabled(false);
                let status = self.disable_internal();
                *self
                    .inner
                    .last_module_allowed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(persisted.is_err());
                persisted?;
                Ok(status)
            }
            OcrAction::Cancel => Ok(self.cancel_internal()),
            OcrAction::ClearDerived => {
                let persisted = self.persist_enabled(false);
                let status = self.clear_derived_internal()?;
                *self
                    .inner
                    .last_module_allowed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(persisted.is_err());
                persisted?;
                Ok(status)
            }
        }
    }

    fn pause_for_delete(&self, filter: &DeleteFilter) -> CoreResult<Vec<String>> {
        let _transition = self
            .inner
            .module_transition
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ids = self.inner.store.ocr_matching_eligible_ids(filter)?;
        self.stop_worker();
        let mut runtime = self.runtime();
        runtime.paused_for_delete = true;
        runtime.queue.retain(|id| !ids.contains(id));
        runtime.known_ids.retain(|id| !ids.contains(id));
        if runtime
            .status
            .progress
            .as_ref()
            .and_then(|progress| progress.current_item_id.as_ref())
            .is_some_and(|id| ids.contains(id))
        {
            if let Some(progress) = runtime.status.progress.as_mut() {
                progress.current_item_id = None;
            }
        }
        let pending = runtime.queue.len();
        runtime.status.pending_items = pending;
        if let Some(progress) = runtime.status.progress.as_mut() {
            progress.pending_items = pending;
        }
        Ok(ids)
    }

    fn resume_after_delete(&self) -> CoreResult<OcrStatus> {
        let _transition = self
            .inner
            .module_transition
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let was_enabled = {
            let mut runtime = self.runtime();
            runtime.paused_for_delete = false;
            runtime.status.enabled
        };
        if !was_enabled {
            return Ok(self.raw_status());
        }
        let allowed = self.inner.modules.availability(ResourceModule::Ocr).allowed;
        if allowed {
            self.enable_internal()
        } else {
            let _ = self.disable_internal();
            *self
                .inner
                .last_module_allowed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(false);
            Ok(self.raw_status())
        }
    }

    fn worker_running(&self) -> bool {
        self.inner
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_some_and(|worker| !worker.handle.is_finished())
    }
}

fn worker_loop(inner: Arc<ProductionOcrInner>, generation: u64, cancellation: OcrCancellation) {
    struct EngineGuard<'a>(&'a dyn ProductionOcrEngine);
    impl Drop for EngineGuard<'_> {
        fn drop(&mut self) {
            self.0.unload();
        }
    }
    let _engine_guard = EngineGuard(inner.engine.as_ref());
    if let Err(error) = inner.engine.prepare(&cancellation) {
        worker_error(&inner, generation, error.to_string());
        return;
    }
    'worker: loop {
        if generation != inner.generation.load(Ordering::SeqCst) {
            return;
        }
        if cancellation.is_cancelled() {
            module_cancel_finish(&inner, generation);
            return;
        }
        while inner.foreground_busy.load(Ordering::SeqCst) {
            if cancellation.wait_timeout(Duration::from_secs(1)) {
                module_cancel_finish(&inner, generation);
                return;
            }
        }
        let next = {
            let mut runtime = inner
                .runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if generation != inner.generation.load(Ordering::SeqCst) {
                return;
            }
            if !runtime.status.enabled || runtime.paused_for_delete {
                return;
            }
            match runtime.queue.pop_front() {
                Some(id) => {
                    runtime.status.phase = OcrPhase::Indexing;
                    let completed = runtime.completed;
                    let total = runtime.total;
                    let pending = runtime.queue.len();
                    runtime.status.pending_items = pending;
                    if let Some(progress) = runtime.status.progress.as_mut() {
                        progress.completed = completed;
                        progress.total = Some(total);
                        progress.pending_items = pending;
                        progress.percent = Some(if total == 0 {
                            100.0
                        } else {
                            completed as f64 * 100.0 / total as f64
                        });
                        progress.current_item_id = Some(id.clone());
                    }
                    Some(id)
                }
                None => {
                    runtime.status.phase = OcrPhase::Idle;
                    runtime.status.pending_items = 0;
                    let completed = runtime.completed;
                    if let Some(progress) = runtime.status.progress.as_mut() {
                        progress.completed = completed;
                        progress.pending_items = 0;
                        progress.percent = Some(100.0);
                        progress.current_item_id = None;
                    }
                    let _ = inner
                        .runtime_wake
                        .wait_timeout(runtime, IDLE_MODULE_POLL_INTERVAL)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    None
                }
            }
        };
        let Some(next) = next else {
            continue 'worker;
        };

        if cancellation.wait_timeout(inner.delay) {
            module_cancel_finish(&inner, generation);
            return;
        }
        let evidence = inner
            .store
            .ocr_eligible_evidence_by_id(&next)
            .ok()
            .flatten();
        let result = match evidence {
            None => Ok(None),
            Some(evidence) => match inner.store.ocr_read_image(&next) {
                Ok(image) => inner
                    .engine
                    .recognize(&evidence.id, image, &cancellation)
                    .map(Some),
                Err(CoreError::NotFound(_)) => Ok(None),
                Err(error) => Err(error),
            },
        };
        if generation != inner.generation.load(Ordering::SeqCst) {
            return;
        }
        if cancellation.is_cancelled() {
            module_cancel_finish(&inner, generation);
            return;
        }
        let written = match result {
            Ok(None) => false,
            Ok(Some(text)) => match inner.store.ocr_write_text(&next, &text) {
                Ok(written) => written,
                Err(error) => {
                    worker_error(&inner, generation, error.to_string());
                    return;
                }
            },
            Err(error) => {
                worker_error(&inner, generation, error.to_string());
                return;
            }
        };
        let mut runtime = inner
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if generation != inner.generation.load(Ordering::SeqCst) {
            return;
        }
        runtime.known_ids.remove(&next);
        runtime.completed = runtime.completed.saturating_add(1);
        if written {
            runtime.status.indexed_items = runtime.status.indexed_items.saturating_add(1);
        }
        let pending = runtime.queue.len();
        let completed = runtime.completed;
        let total = runtime.total;
        runtime.status.pending_items = pending;
        if let Some(progress) = runtime.status.progress.as_mut() {
            progress.completed = completed;
            progress.total = Some(total);
            progress.pending_items = pending;
            progress.percent = Some(if total == 0 {
                100.0
            } else {
                (completed as f64 * 100.0 / total as f64).min(100.0)
            });
            progress.current_item_id = None;
        }
        if runtime.queue.is_empty() {
            runtime.status.phase = OcrPhase::Idle;
        }
    }
}

fn worker_error(inner: &ProductionOcrInner, generation: u64, message: String) {
    let mut runtime = inner
        .runtime
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if generation != inner.generation.load(Ordering::SeqCst) {
        return;
    }
    let pending = runtime.queue.len();
    runtime.status.phase = OcrPhase::Error;
    runtime.status.last_error = Some(message);
    runtime.status.pending_items = pending;
    if let Some(progress) = runtime.status.progress.as_mut() {
        progress.pending_items = pending;
        progress.current_item_id = None;
    }
}

fn module_cancel_finish(inner: &ProductionOcrInner, generation: u64) {
    if generation != inner.generation.load(Ordering::SeqCst) {
        return;
    }
    if inner.modules.availability(ResourceModule::Ocr).allowed {
        return;
    }
    {
        let mut runtime = inner
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        runtime.queue.clear();
        runtime.known_ids.clear();
        runtime.status.enabled = false;
        runtime.status.phase = OcrPhase::Disabled;
        runtime.status.progress = None;
        runtime.status.pending_items = 0;
        runtime.status.last_error = None;
    }
    *inner
        .last_module_allowed
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(false);
}

pub(crate) const DEFAULT_OCR_WORKER_TIMEOUT: Duration = Duration::from_secs(60);
const OCR_WORKER_FLAG: &str = "--thendock-internal-ocr-worker";
const OCR_RUNTIME_PREWARM_FLAG: &str = "--thendock-internal-runtime-prewarm";

pub(crate) fn handle_internal_worker_entry(raw: &[String]) -> Option<std::process::ExitCode> {
    if raw.len() == 1 && raw[0] == OCR_RUNTIME_PREWARM_FLAG {
        return Some(std::process::ExitCode::SUCCESS);
    }
    if !raw.iter().any(|argument| argument == OCR_WORKER_FLAG) {
        return None;
    }
    if raw.len() != 1 {
        return Some(std::process::ExitCode::from(2));
    }
    #[cfg(windows)]
    {
        Some(out_of_process::run_worker_stdio())
    }
    #[cfg(not(windows))]
    {
        Some(std::process::ExitCode::from(1))
    }
}

pub(crate) fn prewarm_worker_runtime() {
    #[cfg(windows)]
    {
        out_of_process::prewarm_worker_runtime();
    }
}

pub(crate) fn production_ocr_engine(
    config: &crate::config::AppConfig,
) -> Arc<dyn ProductionOcrEngine> {
    #[cfg(windows)]
    {
        match config.ocr_worker_mode() {
            crate::config::OcrWorkerMode::IsolatedInProcess => {
                Arc::new(windows_ocr::WindowsLocalOcrEngine::new())
            }
            crate::config::OcrWorkerMode::ExternalWorker {
                executable,
                request_timeout,
            } => Arc::new(out_of_process::OutOfProcessOcrEngine::new(
                executable.clone().or_else(|| std::env::current_exe().ok()),
                *request_timeout,
            )),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = config;
        Arc::new(UnavailableOcrEngine)
    }
}

#[cfg(not(windows))]
struct UnavailableOcrEngine;

#[cfg(not(windows))]
impl ProductionOcrEngine for UnavailableOcrEngine {
    fn recognize(
        &self,
        _evidence_id: &str,
        _image_bytes: Vec<u8>,
        _cancellation: &OcrCancellation,
    ) -> CoreResult<String> {
        Err(CoreError::Unavailable(
            "Windows local OCR is unavailable on this platform".into(),
        ))
    }
}

#[cfg(windows)]
mod out_of_process;

#[cfg(windows)]
mod windows_ocr {
    use std::collections::BTreeMap;
    use std::io::Cursor;
    use std::sync::Mutex;
    use std::thread::ThreadId;
    use std::time::Duration;

    use thendock_core::{CoreError, CoreResult};
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Security::Cryptography::CryptographicBuffer;
    use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
    use windows_future::AsyncStatus;

    use super::{OcrCancellation, ProductionOcrEngine};

    const OCR_POLL_INTERVAL: Duration = Duration::from_millis(50);

    pub(super) struct WindowsLocalOcrEngine {
        preferred_language: Option<String>,
        engines: Mutex<BTreeMap<String, OcrEngine>>,
        winrt_ownership: Mutex<Option<(ThreadId, bool)>>,
    }

    impl WindowsLocalOcrEngine {
        pub(super) fn new() -> Self {
            let preferred_language = std::env::var("THENDOCK_OCR_LANGUAGE")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            Self {
                preferred_language,
                engines: Mutex::new(BTreeMap::new()),
                winrt_ownership: Mutex::new(None),
            }
        }

        #[cfg(test)]
        pub(super) fn with_language(language: impl Into<String>) -> Self {
            Self {
                preferred_language: Some(language.into()),
                engines: Mutex::new(BTreeMap::new()),
                winrt_ownership: Mutex::new(None),
            }
        }

        #[cfg(test)]
        pub(super) fn loaded_language_count(&self) -> usize {
            self.engines
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len()
        }

        fn engine_for_languages(&self) -> CoreResult<Vec<(String, OcrEngine)>> {
            let mut cache = self
                .engines
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !cache.is_empty() {
                if let Some(preferred) = &self.preferred_language {
                    if let Some(engine) = cache
                        .iter()
                        .find(|(tag, _)| tag.eq_ignore_ascii_case(preferred))
                        .map(|(_, engine)| engine.clone())
                    {
                        return Ok(vec![(preferred.clone(), engine)]);
                    }
                    cache.clear();
                } else {
                    return Ok(cache
                        .iter()
                        .map(|(tag, engine)| (tag.clone(), engine.clone()))
                        .collect());
                }
            }
            let installed = installed_languages()?;
            if installed.is_empty() {
                return Err(CoreError::Unavailable(
                    "no installed local OCR language pack is available".into(),
                ));
            }
            let selected = match &self.preferred_language {
                Some(preferred) => installed
                    .into_iter()
                    .filter(|(tag, _)| tag.eq_ignore_ascii_case(preferred))
                    .collect::<Vec<_>>(),
                None => installed,
            };
            if selected.is_empty() {
                return Err(CoreError::Unavailable(
                    "requested local OCR language pack is not installed".into(),
                ));
            }
            for (tag, language) in selected {
                if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&language) {
                    cache.insert(tag, engine);
                }
            }
            if cache.is_empty() {
                return Err(CoreError::Unavailable(
                    "installed local OCR language pack could not be loaded".into(),
                ));
            }
            Ok(cache
                .iter()
                .map(|(tag, engine)| (tag.clone(), engine.clone()))
                .collect())
        }

        fn recognize_one(
            &self,
            tag: &str,
            engine: &OcrEngine,
            bitmap: &SoftwareBitmap,
            cancellation: &OcrCancellation,
        ) -> CoreResult<String> {
            let maximum = OcrEngine::MaxImageDimension()
                .map_err(|_| ocr_error("windows_ocr_dimension_unavailable"))?;
            let width = u32::try_from(
                bitmap
                    .PixelWidth()
                    .map_err(|_| ocr_error("windows_ocr_bitmap_invalid"))?,
            )
            .map_err(|_| ocr_error("windows_ocr_bitmap_invalid"))?;
            let height = u32::try_from(
                bitmap
                    .PixelHeight()
                    .map_err(|_| ocr_error("windows_ocr_bitmap_invalid"))?,
            )
            .map_err(|_| ocr_error("windows_ocr_bitmap_invalid"))?;
            if width > maximum || height > maximum {
                return Err(CoreError::InvalidInput(
                    "ocr_image_exceeds_max_dimension".into(),
                ));
            }
            let operation = engine
                .RecognizeAsync(bitmap)
                .map_err(|_| ocr_error(&format!("windows_ocr_{tag}_start_failed")))?;
            loop {
                if cancellation.is_cancelled() {
                    let _ = operation.Cancel();
                    return Err(CoreError::Unavailable("ocr_cancelled".into()));
                }
                match operation
                    .Status()
                    .map_err(|_| ocr_error("windows_ocr_status_unavailable"))?
                {
                    AsyncStatus::Started => std::thread::sleep(OCR_POLL_INTERVAL),
                    AsyncStatus::Completed => {
                        let result = operation
                            .GetResults()
                            .map_err(|_| ocr_error("windows_ocr_result_unavailable"))?;
                        let lines = result
                            .Lines()
                            .map_err(|_| ocr_error("windows_ocr_lines_unavailable"))?;
                        let count = lines
                            .Size()
                            .map_err(|_| ocr_error("windows_ocr_lines_unavailable"))?;
                        let mut values = Vec::with_capacity(count as usize);
                        for index in 0..count {
                            let line = lines
                                .GetAt(index)
                                .map_err(|_| ocr_error("windows_ocr_lines_unavailable"))?;
                            let text = line
                                .Text()
                                .map_err(|_| ocr_error("windows_ocr_text_unavailable"))?;
                            values.push(text.to_string_lossy());
                        }
                        return Ok(normalize_ocr_text(&values));
                    }
                    AsyncStatus::Canceled => {
                        return Err(CoreError::Unavailable("ocr_cancelled".into()));
                    }
                    _ => {
                        return Err(ocr_error("windows_ocr_engine_failed"));
                    }
                }
            }
        }

        fn ensure_winrt(&self) -> CoreResult<()> {
            let current = std::thread::current().id();
            let mut ownership = self
                .winrt_ownership
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((owner, _)) = *ownership {
                return if owner == current {
                    Ok(())
                } else {
                    Err(ocr_error("windows_ocr_thread_affinity_violation"))
                };
            }
            let initialized = initialize_winrt()?;
            *ownership = Some((current, initialized));
            Ok(())
        }

        fn release(&self) {
            self.engines
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
            if let Some((owner, initialized)) = self
                .winrt_ownership
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                if initialized && owner == std::thread::current().id() {
                    unsafe {
                        RoUninitialize();
                    }
                }
            }
        }
    }

    impl Drop for WindowsLocalOcrEngine {
        fn drop(&mut self) {
            self.release();
        }
    }

    impl ProductionOcrEngine for WindowsLocalOcrEngine {
        fn recognize(
            &self,
            _evidence_id: &str,
            image_bytes: Vec<u8>,
            cancellation: &OcrCancellation,
        ) -> CoreResult<String> {
            if cancellation.is_cancelled() {
                return Err(CoreError::Unavailable("ocr_cancelled".into()));
            }
            self.ensure_winrt()?;
            let bgra = decode_image_to_bgra(&image_bytes)?;
            let width = i32::try_from(bgra.width)
                .map_err(|_| CoreError::InvalidInput("ocr_image_dimensions_overflow".into()))?;
            let height = i32::try_from(bgra.height)
                .map_err(|_| CoreError::InvalidInput("ocr_image_dimensions_overflow".into()))?;
            let buffer = CryptographicBuffer::CreateFromByteArray(&bgra.bytes)
                .map_err(|_| ocr_error("windows_ocr_buffer_unavailable"))?;
            let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
                &buffer,
                BitmapPixelFormat::Bgra8,
                width,
                height,
                BitmapAlphaMode::Premultiplied,
            )
            .map_err(|_| ocr_error("windows_ocr_bitmap_unavailable"))?;
            let engines = self.engine_for_languages()?;
            let mut best = String::new();
            let mut best_score = 0_usize;
            let mut saw_result = false;
            for (tag, engine) in engines {
                match self.recognize_one(&tag, &engine, &bitmap, cancellation) {
                    Ok(text) => {
                        saw_result = true;
                        let score = ocr_score(&text);
                        if score > best_score || (best.is_empty() && !text.is_empty()) {
                            best = text;
                            best_score = score;
                        }
                    }
                    Err(CoreError::Unavailable(reason)) if reason == "ocr_cancelled" => {
                        return Err(CoreError::Unavailable(reason));
                    }
                    Err(_) => {}
                }
            }
            if cancellation.is_cancelled() {
                return Err(CoreError::Unavailable("ocr_cancelled".into()));
            }
            if !saw_result {
                return Err(ocr_error("windows_ocr_recognition_failed"));
            }
            Ok(best)
        }

        fn unload(&self) {
            self.release();
        }
    }

    fn initialize_winrt() -> CoreResult<bool> {
        let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        if initialized.is_ok() {
            Ok(true)
        } else if initialized
            .err()
            .is_some_and(|error| error.code().0 == 0x8001_0106_u32 as i32)
        {
            Ok(false)
        } else {
            Err(ocr_error("windows_ocr_runtime_unavailable"))
        }
    }

    fn installed_languages() -> CoreResult<Vec<(String, Language)>> {
        let languages = OcrEngine::AvailableRecognizerLanguages()
            .map_err(|_| ocr_error("windows_ocr_languages_unavailable"))?;
        let count = languages
            .Size()
            .map_err(|_| ocr_error("windows_ocr_languages_unavailable"))?;
        let mut values = Vec::with_capacity(count as usize);
        for index in 0..count {
            let language = languages
                .GetAt(index)
                .map_err(|_| ocr_error("windows_ocr_languages_unavailable"))?;
            let tag = language
                .LanguageTag()
                .map_err(|_| ocr_error("windows_ocr_languages_unavailable"))?
                .to_string_lossy();
            if !tag.is_empty() {
                values.push((tag, language));
            }
        }
        values.sort_by(|left, right| {
            language_priority(&right.0)
                .cmp(&language_priority(&left.0))
                .then_with(|| left.0.cmp(&right.0))
        });
        Ok(values)
    }

    #[cfg(test)]
    pub(super) fn installed_language_tags() -> CoreResult<Vec<String>> {
        Ok(installed_languages()?
            .into_iter()
            .map(|(tag, _)| tag)
            .collect())
    }

    fn language_priority(tag: &str) -> u8 {
        let normalized = tag.to_ascii_lowercase();
        if normalized.starts_with("zh-hans") {
            4
        } else if normalized.starts_with("en") {
            3
        } else if normalized.starts_with("zh") {
            2
        } else {
            1
        }
    }

    fn ocr_error(code: &str) -> CoreError {
        CoreError::Unavailable(code.to_owned())
    }

    const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

    pub(super) fn decode_image_to_bgra(bytes: &[u8]) -> CoreResult<DecodedImage> {
        if bytes.starts_with(PNG_SIGNATURE) {
            return decode_png_to_bgra(bytes);
        }
        let image = image::load_from_memory(bytes)
            .map_err(|_| CoreError::InvalidInput("ocr_image_invalid".into()))?
            .to_rgba8();
        let (width, height) = image.dimensions();
        if width == 0 || height == 0 {
            return Err(CoreError::InvalidInput("ocr_image_empty".into()));
        }
        let raw = image.into_raw();
        let mut bgra = Vec::with_capacity(raw.len());
        for pixel in raw.chunks_exact(4) {
            let alpha = u16::from(pixel[3]);
            bgra.push(((u16::from(pixel[2]) * alpha + 127) / 255) as u8);
            bgra.push(((u16::from(pixel[1]) * alpha + 127) / 255) as u8);
            bgra.push(((u16::from(pixel[0]) * alpha + 127) / 255) as u8);
            bgra.push(pixel[3]);
        }
        let expected = usize::try_from(width)
            .ok()
            .and_then(|width| {
                usize::try_from(height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| CoreError::InvalidInput("ocr_image_dimensions_overflow".into()))?;
        if bgra.len() != expected {
            return Err(CoreError::InvalidInput(
                "ocr_image_pixel_buffer_invalid".into(),
            ));
        }
        Ok(DecodedImage {
            width,
            height,
            bytes: bgra,
        })
    }

    pub(super) struct DecodedImage {
        pub(super) width: u32,
        pub(super) height: u32,
        pub(super) bytes: Vec<u8>,
    }

    fn decode_png_to_bgra(bytes: &[u8]) -> CoreResult<DecodedImage> {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder
            .read_info()
            .map_err(|_| CoreError::InvalidInput("ocr_image_png_invalid".into()))?;
        let buffer_size = reader
            .output_buffer_size()
            .ok_or_else(|| CoreError::InvalidInput("ocr_image_png_too_large".into()))?;
        let mut buffer = vec![0_u8; buffer_size];
        let frame = reader
            .next_frame(&mut buffer)
            .map_err(|_| CoreError::InvalidInput("ocr_image_png_invalid".into()))?;
        buffer.truncate(frame.buffer_size());
        if frame.width == 0 || frame.height == 0 {
            return Err(CoreError::InvalidInput("ocr_image_empty".into()));
        }
        let mut bgra = Vec::with_capacity(buffer.len() / 3 * 4);
        match (frame.color_type, frame.bit_depth) {
            (png::ColorType::Rgba, png::BitDepth::Eight) => {
                for pixel in buffer.chunks_exact(4) {
                    let alpha = u16::from(pixel[3]);
                    bgra.push(((u16::from(pixel[2]) * alpha + 127) / 255) as u8);
                    bgra.push(((u16::from(pixel[1]) * alpha + 127) / 255) as u8);
                    bgra.push(((u16::from(pixel[0]) * alpha + 127) / 255) as u8);
                    bgra.push(pixel[3]);
                }
            }
            (png::ColorType::Rgb, png::BitDepth::Eight) => {
                for pixel in buffer.chunks_exact(3) {
                    bgra.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
                }
            }
            (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => {
                for pixel in buffer.chunks_exact(2) {
                    let value = ((u16::from(pixel[0]) * u16::from(pixel[1]) + 127) / 255) as u8;
                    bgra.extend_from_slice(&[value, value, value, pixel[1]]);
                }
            }
            (png::ColorType::Grayscale, png::BitDepth::Eight) => {
                for value in buffer {
                    bgra.extend_from_slice(&[value, value, value, 255]);
                }
            }
            _ => {
                return Err(CoreError::InvalidInput(
                    "ocr_image_png_format_unsupported".into(),
                ));
            }
        }
        let expected = usize::try_from(frame.width)
            .ok()
            .and_then(|width| {
                usize::try_from(frame.height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| CoreError::InvalidInput("ocr_image_dimensions_overflow".into()))?;
        if bgra.len() != expected {
            return Err(CoreError::InvalidInput(
                "ocr_image_pixel_buffer_invalid".into(),
            ));
        }
        Ok(DecodedImage {
            width: frame.width,
            height: frame.height,
            bytes: bgra,
        })
    }

    fn normalize_ocr_text(lines: &[String]) -> String {
        lines
            .iter()
            .map(|line| normalize_line(line))
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn normalize_line(line: &str) -> String {
        let parts = line.split_whitespace().collect::<Vec<_>>();
        let mut result = String::new();
        for part in parts {
            if let (Some(previous), Some(next)) = (result.chars().last(), part.chars().next()) {
                if !(is_cjk(previous) && is_cjk(next)) {
                    result.push(' ');
                }
            }
            result.push_str(part);
        }
        result
    }

    fn is_cjk(character: char) -> bool {
        matches!(
            character as u32,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F
        )
    }

    fn ocr_score(text: &str) -> usize {
        text.chars()
            .filter(|character| character.is_alphanumeric())
            .count()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::Barrier;

    use super::*;
    use crate::capture::RuntimeEvidenceSink;
    use crate::config::AppConfig;
    use crate::runtime::AppRuntime;
    use thendock_capture::EvidenceSink;
    use thendock_core::{ContextStore, DeleteFilter, SearchQuery, VisualEvidence};

    // Production OCR tests spawn local workers with tight convergence bounds;
    // serialize them so unrelated tests cannot starve worker scheduling.
    static OCR_TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn serial_ocr_test() -> std::sync::MutexGuard<'static, ()> {
        OCR_TEST_SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    struct FakeOcrEngine {
        delay_nanos: AtomicU64,
        calls: AtomicUsize,
        active: AtomicUsize,
        peak_active: AtomicUsize,
        unloaded: AtomicUsize,
    }

    impl FakeOcrEngine {
        fn new(delay: Duration) -> Self {
            Self {
                delay_nanos: AtomicU64::new(
                    u64::try_from(delay.as_nanos()).expect("synthetic OCR delay fits in u64"),
                ),
                calls: AtomicUsize::new(0),
                active: AtomicUsize::new(0),
                peak_active: AtomicUsize::new(0),
                unloaded: AtomicUsize::new(0),
            }
        }

        fn set_delay(&self, delay: Duration) {
            self.delay_nanos.store(
                u64::try_from(delay.as_nanos()).expect("synthetic OCR delay fits in u64"),
                Ordering::SeqCst,
            );
        }
    }

    impl ProductionOcrEngine for FakeOcrEngine {
        fn recognize(
            &self,
            evidence_id: &str,
            image_bytes: Vec<u8>,
            cancellation: &OcrCancellation,
        ) -> CoreResult<String> {
            assert!(!image_bytes.is_empty());
            self.calls.fetch_add(1, Ordering::SeqCst);
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak_active.fetch_max(active, Ordering::SeqCst);
            let deadline =
                Instant::now() + Duration::from_nanos(self.delay_nanos.load(Ordering::SeqCst));
            while Instant::now() < deadline {
                if cancellation.is_cancelled() {
                    self.active.fetch_sub(1, Ordering::SeqCst);
                    return Err(CoreError::Unavailable("ocr_cancelled".into()));
                }
                thread::sleep(Duration::from_millis(5));
            }
            self.active.fetch_sub(1, Ordering::SeqCst);
            if cancellation.is_cancelled() {
                return Err(CoreError::Unavailable("ocr_cancelled".into()));
            }
            Ok(format!("recognized {evidence_id} masked"))
        }

        fn unload(&self) {
            self.unloaded.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn fixture() -> (tempfile::TempDir, AppConfig, Arc<AppRuntime>) {
        let temp = tempfile::tempdir().expect("temporary OCR data directory");
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-production-ocr-passphrase", true);
        let runtime = Arc::new(AppRuntime::open(config.clone()).expect("open isolated runtime"));
        (temp, config, runtime)
    }

    fn seed_evidence(
        runtime: &AppRuntime,
        id: &str,
        captured_at: thendock_core::Timestamp,
        prefilled: Option<&str>,
    ) -> VisualEvidence {
        seed_evidence_bytes(
            runtime,
            id,
            captured_at,
            prefilled,
            b"masked-synthetic-image-bytes",
            2,
            2,
        )
    }

    fn seed_evidence_bytes(
        runtime: &AppRuntime,
        id: &str,
        captured_at: thendock_core::Timestamp,
        prefilled: Option<&str>,
        image_bytes: &[u8],
        width: u32,
        height: u32,
    ) -> VisualEvidence {
        let evidence = prepared_evidence(
            runtime,
            id,
            captured_at,
            prefilled,
            image_bytes,
            width,
            height,
        );
        assert!(runtime
            .store()
            .insert_captured_visual_evidence(&evidence)
            .expect("store captured evidence with OCR eligibility"));
        evidence
    }

    fn prepared_evidence(
        runtime: &AppRuntime,
        id: &str,
        captured_at: thendock_core::Timestamp,
        prefilled: Option<&str>,
        image_bytes: &[u8],
        width: u32,
        height: u32,
    ) -> VisualEvidence {
        let blob_id = format!("blob-{id}");
        runtime
            .blobs()
            .put(&blob_id, image_bytes)
            .expect("store synthetic masked bytes");
        let evidence = VisualEvidence {
            id: id.to_owned(),
            device_id: "synthetic-device".into(),
            display_id: "synthetic-display".into(),
            captured_at,
            recorded_at: captured_at,
            blob_id,
            content_hash: format!("sha256:{id}"),
            width,
            height,
            mime_type: "image/png".into(),
            duplicate_of: None,
            ocr_text: prefilled.map(str::to_owned),
            related_observation_ids: Vec::new(),
        };
        evidence
    }

    fn service(
        runtime: &AppRuntime,
        engine: Arc<FakeOcrEngine>,
        delay: Duration,
    ) -> ProductionOcrService {
        ProductionOcrService::new(runtime.store(), runtime.modules(), engine, delay)
    }

    fn wait_for<P>(provider: &P, condition: impl Fn(&OcrStatus) -> bool) -> OcrStatus
    where
        P: OcrStatusProvider + ?Sized,
    {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = provider.status();
            if condition(&status) {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "OCR did not converge: {status:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn production_ocr_does_not_treat_prefilled_text_as_recognition_and_clear_restores_it() {
        let _serial = serial_ocr_test();
        let (_temp, _config, runtime) = fixture();
        let engine = Arc::new(FakeOcrEngine::new(Duration::from_millis(80)));
        let service = service(&runtime, engine.clone(), Duration::from_millis(0));

        assert_eq!(service.status().phase, OcrPhase::Disabled);
        seed_evidence(
            &runtime,
            "ocr-prefilled",
            chrono::Utc::now(),
            Some("PREFILLED_SOURCE_TEXT"),
        );
        let enabled = service
            .control(OcrAction::Enable)
            .expect("enable production OCR");
        assert_eq!(enabled.indexed_items, 0);
        assert_eq!(enabled.pending_items, 1);
        assert_eq!(engine.calls.load(Ordering::SeqCst), 0);

        let completed = wait_for(&service, |status| {
            status.phase == OcrPhase::Idle && status.indexed_items == 1
        });
        assert!(service.wait_until_idle());
        assert!(
            service.worker_running(),
            "enabled OCR keeps one idle worker ready for newly captured evidence"
        );
        assert_eq!(completed.pending_items, 0);
        assert_eq!(engine.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            runtime.store().all_visual_evidence().expect("evidence")[0]
                .ocr_text
                .as_deref(),
            Some("recognized ocr-prefilled masked")
        );
        assert_eq!(
            runtime.store().ocr_derived_ids().expect("derived ids"),
            vec!["ocr-prefilled"]
        );
        let hit = runtime
            .store()
            .search(&SearchQuery {
                text: Some("recognized ocr-prefilled".into()),
                ..SearchQuery::default()
            })
            .expect("search recognized OCR");
        assert_eq!(hit.visual_evidence.len(), 1);

        let cleared = service
            .control(OcrAction::ClearDerived)
            .expect("clear derived OCR");
        assert_eq!(cleared.phase, OcrPhase::Disabled);
        assert_eq!(cleared.indexed_items, 0);
        assert_eq!(
            runtime.store().all_visual_evidence().expect("evidence")[0]
                .ocr_text
                .as_deref(),
            Some("PREFILLED_SOURCE_TEXT")
        );
        assert!(runtime
            .store()
            .ocr_derived_ids()
            .expect("derived ids")
            .is_empty());
        assert!(runtime
            .store()
            .search(&SearchQuery {
                text: Some("recognized ocr-prefilled".into()),
                ..SearchQuery::default()
            })
            .expect("search cleared OCR")
            .visual_evidence
            .is_empty());
        assert!(engine.unloaded.load(Ordering::SeqCst) >= 1);
        assert!(!runtime.module_availability(ResourceModule::Ocr).allowed);
    }

    #[test]
    fn enabled_empty_ocr_wakes_for_new_captured_evidence_without_restart() {
        let _serial = serial_ocr_test();
        let (_temp, _config, runtime) = fixture();
        let engine = Arc::new(FakeOcrEngine::new(Duration::from_millis(5)));
        let service = Arc::new(service(&runtime, engine.clone(), Duration::from_millis(0)));
        let enabled = service
            .control(OcrAction::Enable)
            .expect("enable OCR on empty store");
        assert!(enabled.enabled);
        assert_eq!(enabled.phase, OcrPhase::Idle);
        assert_eq!(enabled.indexed_items, 0);
        assert_eq!(enabled.pending_items, 0);
        assert_eq!(enabled.progress.as_ref().and_then(|p| p.total), Some(0));
        thread::sleep(Duration::from_millis(40));
        assert!(
            service.worker_running(),
            "empty enabled OCR keeps its idle worker available"
        );

        let sink = RuntimeEvidenceSink::new(runtime.store(), runtime.blobs(), service.clone());
        let evidence = prepared_evidence(
            &runtime,
            "ocr-live",
            chrono::Utc::now(),
            None,
            b"synthetic-masked-live-bytes",
            2,
            2,
        );
        sink.save_evidence(&evidence)
            .expect("save live captured evidence");
        let completed = wait_for(service.as_ref(), |status| {
            status.phase == OcrPhase::Idle && status.indexed_items == 1 && status.pending_items == 0
        });
        assert_eq!(completed.progress.as_ref().and_then(|p| p.total), Some(1));
        assert_eq!(engine.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            runtime.store().ocr_derived_ids().expect("derived ids"),
            vec!["ocr-live"]
        );
        assert_eq!(
            runtime.store().all_visual_evidence().expect("evidence")[0]
                .ocr_text
                .as_deref(),
            Some("recognized ocr-live masked")
        );
        assert!(service.worker_running());
        service.control(OcrAction::Disable).expect("disable OCR");
        assert!(!service.worker_running());
    }

    #[test]
    fn dropping_enabled_service_releases_idle_worker_and_engine() {
        let _serial = serial_ocr_test();
        let (_temp, _config, runtime) = fixture();
        let engine = Arc::new(FakeOcrEngine::new(Duration::from_millis(5)));
        let service = Arc::new(service(&runtime, engine.clone(), Duration::from_millis(0)));
        service
            .control(OcrAction::Enable)
            .expect("enable OCR on empty store");
        assert!(service.worker_running());
        let inner = Arc::downgrade(&service.inner);
        let unloaded = engine.unloaded.load(Ordering::SeqCst);

        drop(service);

        assert_eq!(
            inner.strong_count(),
            0,
            "enabled idle worker must not keep the OCR service alive after drop"
        );
        assert!(engine.unloaded.load(Ordering::SeqCst) > unloaded);
    }

    #[test]
    fn disabled_ocr_does_not_enqueue_new_capture_and_reenable_catches_up() {
        let _serial = serial_ocr_test();
        let (_temp, _config, runtime) = fixture();
        let engine = Arc::new(FakeOcrEngine::new(Duration::from_millis(5)));
        let service = Arc::new(service(&runtime, engine.clone(), Duration::from_millis(0)));
        let sink = RuntimeEvidenceSink::new(runtime.store(), runtime.blobs(), service.clone());
        let now = chrono::Utc::now();
        let first = prepared_evidence(
            &runtime,
            "ocr-before-enable",
            now,
            None,
            b"synthetic-first",
            2,
            2,
        );
        sink.save_evidence(&first).expect("save while disabled");
        thread::sleep(Duration::from_millis(40));
        assert_eq!(engine.calls.load(Ordering::SeqCst), 0);
        assert!(runtime
            .store()
            .ocr_derived_ids()
            .expect("derived disabled")
            .is_empty());

        service.control(OcrAction::Enable).expect("enable OCR");
        wait_for(service.as_ref(), |status| {
            status.phase == OcrPhase::Idle && status.indexed_items == 1
        });
        assert_eq!(engine.calls.load(Ordering::SeqCst), 1);
        service.control(OcrAction::Disable).expect("disable OCR");
        let second = prepared_evidence(
            &runtime,
            "ocr-while-disabled",
            now + chrono::Duration::seconds(1),
            None,
            b"synthetic-second",
            2,
            2,
        );
        sink.save_evidence(&second).expect("save after disable");
        thread::sleep(Duration::from_millis(60));
        assert_eq!(engine.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            runtime
                .store()
                .ocr_derived_ids()
                .expect("derived after disable"),
            vec!["ocr-before-enable"]
        );

        service.control(OcrAction::Enable).expect("reenable OCR");
        wait_for(service.as_ref(), |status| {
            status.phase == OcrPhase::Idle && status.indexed_items == 2
        });
        assert_eq!(engine.calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            runtime
                .store()
                .ocr_derived_ids()
                .expect("derived after catch-up"),
            vec!["ocr-before-enable", "ocr-while-disabled"]
        );
        service.control(OcrAction::Disable).expect("final disable");
    }

    #[test]
    fn concurrent_enable_and_capture_enqueues_the_new_evidence_exactly_once() {
        let _serial = serial_ocr_test();
        let (_temp, _config, runtime) = fixture();
        let engine = Arc::new(FakeOcrEngine::new(Duration::from_millis(20)));
        let service = Arc::new(service(&runtime, engine.clone(), Duration::from_millis(0)));
        let sink = Arc::new(RuntimeEvidenceSink::new(
            runtime.store(),
            runtime.blobs(),
            service.clone(),
        ));
        let evidence = prepared_evidence(
            &runtime,
            "ocr-enable-race",
            chrono::Utc::now(),
            None,
            b"synthetic-race-bytes",
            2,
            2,
        );
        let barrier = Arc::new(Barrier::new(2));
        let enabling_service = service.clone();
        let first_barrier = barrier.clone();
        let enable_thread = thread::spawn(move || {
            first_barrier.wait();
            enabling_service
                .control(OcrAction::Enable)
                .expect("enable OCR during capture");
        });
        let saving_sink = sink.clone();
        let second_barrier = barrier;
        let capture_thread = thread::spawn(move || {
            second_barrier.wait();
            saving_sink
                .save_evidence(&evidence)
                .expect("save capture during enable");
        });
        enable_thread.join().expect("enable thread");
        capture_thread.join().expect("capture thread");
        wait_for(service.as_ref(), |status| {
            status.phase == OcrPhase::Idle && status.indexed_items == 1 && status.pending_items == 0
        });
        thread::sleep(Duration::from_millis(60));
        assert_eq!(
            engine.calls.load(Ordering::SeqCst),
            1,
            "scan and capture notification must not enqueue the same evidence twice"
        );
        assert_eq!(
            runtime.store().ocr_derived_ids().expect("derived ids"),
            vec!["ocr-enable-race"]
        );
        service.control(OcrAction::Disable).expect("disable OCR");
    }

    #[test]
    fn progress_cancel_and_restart_resume_only_remaining_ocr_items() {
        let _serial = serial_ocr_test();
        let (temp, config, runtime) = fixture();
        let now = chrono::Utc::now();
        seed_evidence(&runtime, "ocr-new", now, None);
        seed_evidence(
            &runtime,
            "ocr-old",
            now - chrono::Duration::seconds(10),
            None,
        );
        let first_engine = Arc::new(FakeOcrEngine::new(Duration::from_millis(90)));
        let first = service(&runtime, first_engine.clone(), Duration::from_millis(0));
        first.control(OcrAction::Enable).expect("enable OCR");
        let indexing = wait_for(&first, |status| {
            status.indexed_items == 1
                && status.phase == OcrPhase::Indexing
                && status
                    .progress
                    .as_ref()
                    .and_then(|progress| progress.current_item_id.as_ref())
                    .is_some()
        });
        assert_eq!(
            indexing
                .progress
                .as_ref()
                .and_then(|progress| progress.current_item_id.as_deref()),
            Some("ocr-old")
        );
        let cancelled = first.control(OcrAction::Cancel).expect("cancel OCR");
        assert_eq!(cancelled.phase, OcrPhase::Cancelled);
        assert_eq!(cancelled.indexed_items, 1);
        assert!(!first.worker_running());
        assert!(first_engine.unloaded.load(Ordering::SeqCst) >= 1);
        assert_eq!(
            runtime.store().ocr_derived_ids().expect("first result"),
            vec!["ocr-new"]
        );
        drop(first);
        drop(runtime);
        let _guard = temp;

        let restarted = Arc::new(AppRuntime::open(config).expect("reopen runtime"));
        let second_engine = Arc::new(FakeOcrEngine::new(Duration::from_millis(5)));
        let second = service(&restarted, second_engine.clone(), Duration::from_millis(0));
        let continued = second.status();
        assert!(continued.enabled, "persisted OCR module should resume");
        let idle = wait_for(&second, |status| {
            status.phase == OcrPhase::Idle && status.indexed_items == 2
        });
        assert!(second.worker_running());
        assert_eq!(idle.pending_items, 0);
        assert_eq!(
            restarted
                .store()
                .ocr_derived_ids()
                .expect("restart results"),
            vec!["ocr-new", "ocr-old"]
        );
        assert_eq!(second_engine.calls.load(Ordering::SeqCst), 1);
        let disabled = second.control(OcrAction::Disable).expect("disable OCR");
        assert_eq!(disabled.phase, OcrPhase::Disabled);
        assert!(second_engine.unloaded.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn external_module_disable_cancels_inflight_ocr_and_releases_worker_and_engine() {
        let _serial = serial_ocr_test();
        let (_temp, config, runtime) = fixture();
        seed_evidence(&runtime, "ocr-blocked", chrono::Utc::now(), None);
        let engine = Arc::new(FakeOcrEngine::new(Duration::from_secs(30)));
        let service = Arc::new(service(&runtime, engine.clone(), Duration::from_millis(0)));
        service.control(OcrAction::Enable).expect("enable OCR");
        let active_deadline = Instant::now() + Duration::from_secs(2);
        while engine.active.load(Ordering::SeqCst) != 1 {
            assert!(Instant::now() < active_deadline, "OCR engine never started");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(engine.peak_active.load(Ordering::SeqCst), 1);
        let external = AppRuntime::open(config).expect("external module writer");
        external
            .modules()
            .set_enabled(ResourceModule::Ocr, false)
            .expect("disable OCR from another runtime");
        let disabled = wait_for(service.as_ref(), |status| {
            status.phase == OcrPhase::Disabled
        });
        assert!(!disabled.enabled);
        assert_eq!(disabled.pending_items, 0);
        assert!(!service.worker_running());
        assert_eq!(engine.active.load(Ordering::SeqCst), 0);
        assert!(engine.unloaded.load(Ordering::SeqCst) >= 1);
        assert!(runtime
            .store()
            .ocr_derived_ids()
            .expect("derived ids")
            .is_empty());
        let sink = RuntimeEvidenceSink::new(runtime.store(), runtime.blobs(), service.clone());
        let after_disable = prepared_evidence(
            &runtime,
            "ocr-after-disable",
            chrono::Utc::now() + chrono::Duration::seconds(1),
            None,
            b"synthetic-after-disable",
            2,
            2,
        );
        sink.save_evidence(&after_disable)
            .expect("save while module is externally disabled");
        thread::sleep(Duration::from_millis(80));
        assert_eq!(
            engine.calls.load(Ordering::SeqCst),
            1,
            "disabled module must not enqueue the new capture"
        );
        assert!(runtime
            .store()
            .ocr_derived_ids()
            .expect("derived after disabled capture")
            .is_empty());

        engine.set_delay(Duration::from_millis(5));
        external
            .modules()
            .set_enabled(ResourceModule::Ocr, true)
            .expect("reenable OCR from another runtime");
        assert!(service.status().enabled);
        wait_for(service.as_ref(), |status| {
            status.phase == OcrPhase::Idle && status.indexed_items == 2
        });
        assert_eq!(engine.calls.load(Ordering::SeqCst), 3);
        assert_eq!(
            runtime.store().ocr_derived_ids().expect("catch-up ids"),
            vec!["ocr-after-disable", "ocr-blocked"]
        );
        service
            .control(OcrAction::Disable)
            .expect("final OCR disable");
    }

    #[test]
    fn manual_delete_and_retention_cascade_remove_ocr_text_index_and_eligibility() {
        let _serial = serial_ocr_test();
        let (_temp, _config, runtime) = fixture();
        let now = chrono::Utc::now();
        let recent = seed_evidence(&runtime, "ocr-recent", now, None);
        let expired = seed_evidence(
            &runtime,
            "ocr-expired",
            now - chrono::Duration::days(31),
            None,
        );
        let engine = Arc::new(FakeOcrEngine::new(Duration::from_millis(5)));
        let service = service(&runtime, engine, Duration::from_millis(0));
        service.control(OcrAction::Enable).expect("enable OCR");
        wait_for(&service, |status| {
            status.phase == OcrPhase::Idle && status.indexed_items == 2
        });
        assert!(service.worker_running());
        assert_eq!(
            runtime.store().ocr_index_row_count().expect("index rows"),
            2
        );

        let report = runtime
            .store()
            .delete(&DeleteFilter {
                from: Some(recent.captured_at),
                to: Some(recent.captured_at),
                ..DeleteFilter::default()
            })
            .expect("delete recent evidence");
        assert_eq!(report.visual_evidence, 1);
        assert_eq!(report.derived_items, 1);
        assert_eq!(
            runtime
                .store()
                .ocr_derived_ids()
                .expect("remaining derived"),
            vec![expired.id.clone()]
        );
        assert_eq!(
            runtime.store().ocr_index_row_count().expect("index rows"),
            1
        );
        assert!(runtime
            .store()
            .search(&SearchQuery {
                text: Some("recognized ocr-recent".into()),
                ..SearchQuery::default()
            })
            .expect("search deleted OCR")
            .visual_evidence
            .is_empty());

        let purge = runtime.purge_expired().expect("retention purge");
        assert_eq!(purge.visual_evidence, 1);
        assert!(runtime
            .store()
            .ocr_derived_ids()
            .expect("derived after expiry")
            .is_empty());
        assert!(runtime
            .store()
            .ocr_eligible_evidence()
            .expect("eligibility after expiry")
            .is_empty());
        assert_eq!(
            runtime.store().ocr_index_row_count().expect("index rows"),
            0
        );
        let status = service.status();
        assert_eq!(status.indexed_items, 0);
    }

    #[test]
    fn imported_or_unmasked_evidence_is_never_admitted_to_production_ocr() {
        let _serial = serial_ocr_test();
        let (_temp, _config, runtime) = fixture();
        let now = chrono::Utc::now();
        runtime
            .blobs()
            .put("blob-imported", b"synthetic-unmasked-import")
            .expect("store imported fixture");
        let evidence = VisualEvidence {
            id: "ocr-imported".into(),
            device_id: "synthetic-device".into(),
            display_id: "synthetic-display".into(),
            captured_at: now,
            recorded_at: now,
            blob_id: "blob-imported".into(),
            content_hash: "sha256:imported".into(),
            width: 2,
            height: 2,
            mime_type: "image/png".into(),
            duplicate_of: None,
            ocr_text: None,
            related_observation_ids: Vec::new(),
        };
        assert!(runtime
            .store()
            .insert_visual_evidence(&evidence)
            .expect("import ineligible evidence"));
        let engine = Arc::new(FakeOcrEngine::new(Duration::from_millis(5)));
        let service = service(&runtime, engine.clone(), Duration::from_millis(0));
        let enabled = service.control(OcrAction::Enable).expect("enable OCR");
        assert_eq!(enabled.indexed_items, 0);
        assert_eq!(enabled.pending_items, 0);
        thread::sleep(Duration::from_millis(30));
        assert_eq!(engine.calls.load(Ordering::SeqCst), 0);
        assert!(runtime.store().ocr_read_image(&evidence.id).is_err());
    }

    #[test]
    fn tampered_ocr_provenance_fails_closed_before_recognition() {
        let _serial = serial_ocr_test();
        let (_temp, _config, runtime) = fixture();
        seed_evidence(&runtime, "ocr-tampered", chrono::Utc::now(), None);
        let connection =
            rusqlite::Connection::open(runtime.store().path()).expect("open OCR index connection");
        let (object_key, mut envelope): (Vec<u8>, Vec<u8>) = connection
            .query_row(
                "SELECT object_key, envelope FROM encrypted_ocr_index",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("read synthetic OCR envelope");
        *envelope.last_mut().expect("non-empty envelope") ^= 1;
        connection
            .execute(
                "UPDATE encrypted_ocr_index SET envelope = ?1 WHERE object_key = ?2",
                rusqlite::params![envelope.as_slice(), object_key.as_slice()],
            )
            .expect("tamper synthetic OCR envelope");
        drop(connection);

        let engine = Arc::new(FakeOcrEngine::new(Duration::from_millis(5)));
        let service = service(&runtime, engine.clone(), Duration::from_millis(0));
        assert!(service.control(OcrAction::Enable).is_err());
        assert_eq!(service.status().phase, OcrPhase::Error);
        assert_eq!(engine.calls.load(Ordering::SeqCst), 0);
        assert!(!service.worker_running());
    }

    #[cfg(windows)]
    #[test]
    fn runtime_module_observer_enables_persisted_ocr_without_an_http_request() {
        struct HealthyProbe;
        impl crate::system_signals::ResourceSignalProbe for HealthyProbe {
            fn sample(&self, now: thendock_core::Timestamp) -> thendock_resource::ResourceSignals {
                thendock_resource::ResourceSignals::healthy(now, u64::MAX)
            }
        }

        let _serial = serial_ocr_test();
        let temp = tempfile::TempDir::new().expect("temp dir");
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-ocr-observer-passphrase", true);
        let runtime = AppRuntime::open_with_signal_probe_for_test(config, Arc::new(HealthyProbe))
            .expect("open runtime with deterministic healthy signal probe");
        seed_evidence_bytes(
            &runtime,
            "ocr-observer",
            chrono::Utc::now(),
            None,
            include_bytes!("../tests/fixtures/ocr-blank.png"),
            320,
            120,
        );
        runtime
            .modules()
            .set_enabled(ResourceModule::Ocr, true)
            .expect("persist OCR module enable");
        runtime.start_runtime().expect("start production scheduler");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if runtime
                .store()
                .ocr_derived_ids()
                .expect("derived OCR")
                .iter()
                .any(|id| id == "ocr-observer")
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "module observer did not start persisted OCR"
            );
            thread::sleep(Duration::from_millis(20));
        }
        let provider = runtime.ocr();
        let idle = wait_for(provider.as_ref(), |status| status.phase == OcrPhase::Idle);
        assert!(idle.enabled);
        runtime.stop_runtime().expect("stop production scheduler");
    }

    #[cfg(windows)]
    #[test]
    fn production_runtime_replaces_disabled_ocr_placeholder_with_local_system_ocr() {
        let _serial = serial_ocr_test();
        let (_temp, config, runtime) = fixture();
        let installed = windows_ocr::installed_language_tags().expect("installed OCR languages");
        let has_english = installed
            .iter()
            .any(|tag| tag.to_ascii_lowercase().starts_with("en"));
        let has_chinese = installed
            .iter()
            .any(|tag| tag.to_ascii_lowercase().starts_with("zh"));
        let now = chrono::Utc::now();
        let provider = runtime.ocr();
        assert_eq!(provider.status().phase, OcrPhase::Disabled);
        assert!(!runtime.module_availability(ResourceModule::Ocr).allowed);
        let enabled = provider
            .control(OcrAction::Enable)
            .expect("enable local system OCR on an empty store");
        assert_eq!(enabled.indexed_items, 0);
        assert_eq!(enabled.pending_items, 0);
        assert_eq!(enabled.progress.as_ref().and_then(|p| p.total), Some(0));

        let sink =
            RuntimeEvidenceSink::new(runtime.store(), runtime.blobs(), runtime.ocr_service());
        let mut expected = 1_usize;
        sink.save_evidence(&prepared_evidence(
            &runtime,
            "ocr-blank",
            now,
            None,
            include_bytes!("../tests/fixtures/ocr-blank.png"),
            320,
            120,
        ))
        .expect("capture blank evidence after OCR enable");
        if has_english {
            sink.save_evidence(&prepared_evidence(
                &runtime,
                "ocr-english",
                now - chrono::Duration::seconds(1),
                Some("PREFILLED_SOURCE_TEXT"),
                include_bytes!("../tests/fixtures/ocr-english.png"),
                960,
                320,
            ))
            .expect("capture English evidence after OCR enable");
            expected += 1;
        }
        if has_chinese {
            sink.save_evidence(&prepared_evidence(
                &runtime,
                "ocr-chinese",
                now - chrono::Duration::seconds(2),
                None,
                include_bytes!("../tests/fixtures/ocr-chinese.png"),
                960,
                320,
            ))
            .expect("capture Chinese evidence after OCR enable");
            expected += 1;
        }
        let completed = wait_for(provider.as_ref(), |status| {
            status.phase == OcrPhase::Idle && status.indexed_items == expected
        });
        assert_eq!(completed.pending_items, 0);
        assert_eq!(completed.indexed_items, expected);
        let evidence = runtime.store().all_visual_evidence().expect("evidence");
        let by_id = evidence
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(by_id["ocr-blank"].ocr_text.as_deref(), Some(""));
        if has_english {
            assert!(by_id["ocr-english"]
                .ocr_text
                .as_deref()
                .is_some_and(|text| text.to_ascii_uppercase().contains("HELLO DOCK 2026")));
            assert!(!by_id["ocr-english"]
                .ocr_text
                .as_deref()
                .unwrap_or_default()
                .contains("PREFILLED_SOURCE_TEXT"));
            assert_eq!(
                runtime
                    .store()
                    .search(&SearchQuery {
                        text: Some("HELLO DOCK".into()),
                        ..SearchQuery::default()
                    })
                    .expect("search local OCR")
                    .visual_evidence
                    .len(),
                1
            );
        }
        if has_chinese {
            assert!(by_id["ocr-chinese"]
                .ocr_text
                .as_deref()
                .is_some_and(|text| text.contains("工作现场") && text.contains("测试")));
            assert_eq!(
                runtime
                    .store()
                    .search(&SearchQuery {
                        text: Some("工作现场".into()),
                        ..SearchQuery::default()
                    })
                    .expect("search Chinese OCR")
                    .visual_evidence
                    .len(),
                1
            );
        }
        assert_eq!(
            runtime
                .store()
                .ocr_derived_ids()
                .expect("derived ids")
                .len(),
            expected
        );
        let disabled = provider
            .control(OcrAction::Disable)
            .expect("disable local system OCR");
        assert_eq!(disabled.phase, OcrPhase::Disabled);
        assert!(!provider.worker_running());
        assert!(
            runtime
                .store()
                .ocr_derived_ids()
                .expect("persisted derived ids")
                .len()
                == expected
        );
        drop(provider);
        drop(runtime);

        let reopened = AppRuntime::open(config).expect("reopen after OCR disable");
        assert_eq!(reopened.ocr().status().phase, OcrPhase::Disabled);
        assert!(!reopened.module_availability(ResourceModule::Ocr).allowed);
    }

    #[cfg(windows)]
    #[test]
    fn windows_ocr_reads_synthetic_english_and_chinese_images_locally() {
        let _serial = serial_ocr_test();
        let english = include_bytes!("../tests/fixtures/ocr-english.png");
        let chinese = include_bytes!("../tests/fixtures/ocr-chinese.png");
        let (_temp, cancellation) = enabled_cancellation();
        let installed = windows_ocr::installed_language_tags().expect("installed OCR languages");
        if let Some(english_tag) = installed
            .iter()
            .find(|tag| tag.to_ascii_lowercase().starts_with("en"))
        {
            let english_engine =
                windows_ocr::WindowsLocalOcrEngine::with_language(english_tag.clone());
            let english_text = english_engine
                .recognize("synthetic-ocr", english.to_vec(), &cancellation)
                .expect("local English OCR");
            assert!(
                english_text
                    .to_ascii_uppercase()
                    .contains("HELLO DOCK 2026"),
                "{english_text}"
            );
            assert_eq!(english_engine.loaded_language_count(), 1);
            english_engine.unload();
            assert_eq!(english_engine.loaded_language_count(), 0);
        } else {
            eprintln!("SKIPPED: local en-* OCR language pack is not installed");
        }
        if let Some(chinese_tag) = installed
            .iter()
            .find(|tag| tag.to_ascii_lowercase().starts_with("zh"))
        {
            let chinese_engine =
                windows_ocr::WindowsLocalOcrEngine::with_language(chinese_tag.clone());
            let chinese_text = chinese_engine
                .recognize("synthetic-ocr", chinese.to_vec(), &cancellation)
                .expect("local Chinese OCR");
            assert!(chinese_text.contains("工作现场"), "{chinese_text}");
            assert!(chinese_text.contains("测试"), "{chinese_text}");
            assert_eq!(chinese_engine.loaded_language_count(), 1);
            chinese_engine.unload();
            assert_eq!(chinese_engine.loaded_language_count(), 0);
        } else {
            eprintln!("BLOCKED: local zh-* OCR language pack is not installed");
        }
        let missing_tag = if installed
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case("zz-ZZ-SyntheticMissing"))
        {
            "zz-ZZ-SyntheticMissing2"
        } else {
            "zz-ZZ-SyntheticMissing"
        };
        let missing = windows_ocr::WindowsLocalOcrEngine::with_language(missing_tag);
        let error = missing
            .recognize(
                "synthetic-ocr",
                include_bytes!("../tests/fixtures/ocr-english.png").to_vec(),
                &cancellation,
            )
            .expect_err("missing language must fail");
        assert!(error.to_string().contains("language pack"), "{error}");
    }

    #[cfg(windows)]
    fn enabled_cancellation() -> (tempfile::TempDir, OcrCancellation) {
        let temp = tempfile::tempdir().expect("temporary OCR key directory");
        let provider = thendock_privacy::PassphraseKeyProvider::create_with_config(
            "synthetic-ocr-test-key",
            thendock_privacy::PassphraseConfig::fast_for_tests(),
        )
        .expect("synthetic key");
        provider
            .unlock("synthetic-ocr-test-key")
            .expect("unlock synthetic key");
        let provider: Arc<dyn thendock_privacy::KeyProvider> = Arc::new(provider);
        let modules = Arc::new(ModuleController::new(
            temp.path().join("policy"),
            provider,
            Arc::new(thendock_core::SystemClock),
            thendock_resource::ResourcePolicy::balanced(),
        ));
        modules
            .set_enabled(ResourceModule::Ocr, true)
            .expect("enable synthetic OCR");
        (temp, OcrCancellation::new(modules))
    }

    #[cfg(windows)]
    #[test]
    fn windows_ocr_decoder_accepts_both_png_and_jpeg_frames() {
        let frame =
            thendock_capture::RawFrame::solid(32, 24, [40, 120, 200, 255]).expect("solid frame");
        let png = thendock_capture::encode_png_rgba(frame.width, frame.height, &frame.rgba)
            .expect("encode png");
        let jpeg = thendock_capture::encode_jpeg_rgba(frame.width, frame.height, &frame.rgba, 80)
            .expect("encode jpeg");
        let decoded_png = windows_ocr::decode_image_to_bgra(&png).expect("decode png");
        let decoded_jpeg = windows_ocr::decode_image_to_bgra(&jpeg).expect("decode jpeg");
        assert_eq!((decoded_png.width, decoded_png.height), (32, 24));
        assert_eq!((decoded_jpeg.width, decoded_jpeg.height), (32, 24));
        assert_eq!(decoded_png.bytes.len(), 32 * 24 * 4);
        assert_eq!(decoded_jpeg.bytes.len(), 32 * 24 * 4);
        assert!(windows_ocr::decode_image_to_bgra(b"not-an-image").is_err());
    }
}
