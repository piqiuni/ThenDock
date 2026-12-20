use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use thendock_core::{CoreError, CoreResult, DeleteFilter, VisualEvidence};

/// Lifecycle phase reported by an OCR worker.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OcrPhase {
    Disabled,
    Idle,
    Indexing,
    Cancelled,
    Error,
}

/// Progress for the currently running idle-processing pass.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OcrProgress {
    pub completed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    #[serde(default)]
    pub pending_items: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_item_id: Option<String>,
}

/// Current OCR state. The default state is always off with no progress.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OcrStatus {
    pub enabled: bool,
    pub phase: OcrPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<OcrProgress>,
    #[serde(default)]
    pub indexed_items: usize,
    #[serde(default)]
    pub pending_items: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl OcrStatus {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            phase: OcrPhase::Disabled,
            progress: None,
            indexed_items: 0,
            pending_items: 0,
            last_error: None,
        }
    }
}

impl Default for OcrStatus {
    fn default() -> Self {
        Self::disabled()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OcrAction {
    /// Start idle processing only after higher-priority capture work.
    Enable,
    /// Stop the worker, cancel queued tasks and release OCR resources.
    Disable,
    /// Cancel pending work without deleting already derived text.
    Cancel,
    /// Remove derived OCR text and pending items as part of deletion.
    ClearDerived,
}

/// Read/control boundary supplied by the privacy/OCR integration.
///
/// The UI never synthesizes an enabled state. `DisabledOcr` reports off with
/// `progress: None`; an OCR worker must implement `control` explicitly.
pub trait OcrStatusProvider: Send + Sync {
    fn status(&self) -> OcrStatus;

    fn control(&self, _action: OcrAction) -> CoreResult<OcrStatus> {
        Err(CoreError::Unavailable(
            "OCR controls are not configured".to_owned(),
        ))
    }

    fn pause_for_delete(&self, _filter: &DeleteFilter) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }

    fn resume_after_delete(&self) -> CoreResult<OcrStatus> {
        Ok(self.status())
    }

    fn worker_running(&self) -> bool {
        false
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct DisabledOcr;

impl OcrStatusProvider for DisabledOcr {
    fn status(&self) -> OcrStatus {
        OcrStatus::disabled()
    }
}

pub trait OcrEngine: Send + Sync {
    fn recognize(&self, evidence: &VisualEvidence) -> CoreResult<String>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SyntheticOcrEngine;

impl OcrEngine for SyntheticOcrEngine {
    fn recognize(&self, evidence: &VisualEvidence) -> CoreResult<String> {
        Ok(format!("synthetic OCR for {} [连接] 超时!", evidence.id))
    }
}

pub trait OcrIndexStore: Send + Sync {
    fn list_ocr_evidence(&self) -> CoreResult<Vec<VisualEvidence>>;
    fn write_ocr_text(&self, evidence_id: &str, text: &str) -> CoreResult<bool>;
    fn clear_all_ocr_text(&self) -> CoreResult<usize>;
    fn matching_ocr_ids(&self, filter: &DeleteFilter) -> CoreResult<Vec<String>>;
}

struct OcrRuntime {
    status: OcrStatus,
    queue: VecDeque<String>,
    total: usize,
    completed: usize,
}

struct OcrInner {
    store: Arc<dyn OcrIndexStore>,
    engine: Arc<dyn OcrEngine>,
    delay: Duration,
    runtime: Mutex<OcrRuntime>,
    worker: Mutex<Option<tokio::task::JoinHandle<()>>>,
    generation: AtomicU64,
    foreground_busy: AtomicBool,
    idle_notify: tokio::sync::Notify,
    paused_for_delete: AtomicBool,
}

#[derive(Clone)]
pub struct OcrService {
    inner: Arc<OcrInner>,
}

impl OcrService {
    pub fn new(store: Arc<dyn OcrIndexStore>, engine: Arc<dyn OcrEngine>, delay: Duration) -> Self {
        Self {
            inner: Arc::new(OcrInner {
                store,
                engine,
                delay,
                runtime: Mutex::new(OcrRuntime {
                    status: OcrStatus::disabled(),
                    queue: VecDeque::new(),
                    total: 0,
                    completed: 0,
                }),
                worker: Mutex::new(None),
                generation: AtomicU64::new(0),
                foreground_busy: AtomicBool::new(false),
                idle_notify: tokio::sync::Notify::new(),
                paused_for_delete: AtomicBool::new(false),
            }),
        }
    }

    pub fn set_foreground_busy(&self, busy: bool) {
        self.inner.foreground_busy.store(busy, Ordering::SeqCst);
        if !busy {
            self.inner.idle_notify.notify_waiters();
        }
    }

    fn runtime(&self) -> std::sync::MutexGuard<'_, OcrRuntime> {
        self.inner
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn stop_worker(&self) -> u64 {
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(handle) = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            handle.abort();
        }
        self.inner.generation.load(Ordering::SeqCst)
    }

    fn enable(&self) -> CoreResult<OcrStatus> {
        let evidence = self.inner.store.list_ocr_evidence()?;
        let total = evidence.len();
        let mut pending: Vec<VisualEvidence> = evidence
            .into_iter()
            .filter(|item| item.ocr_text.is_none())
            .collect();
        pending.sort_by(|left, right| {
            right
                .captured_at
                .cmp(&left.captured_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        let indexed_items = total.saturating_sub(pending.len());
        let generation = self.stop_worker();
        self.inner.paused_for_delete.store(false, Ordering::SeqCst);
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
            runtime.queue = pending.into_iter().map(|item| item.id).collect();
            runtime.total = total;
            runtime.completed = indexed_items;
            runtime.status = status.clone();
        }
        self.spawn_worker(generation);
        Ok(status)
    }

    fn disable(&self) -> OcrStatus {
        self.stop_worker();
        let mut runtime = self.runtime();
        runtime.queue.clear();
        runtime.status = OcrStatus {
            enabled: false,
            phase: OcrPhase::Disabled,
            progress: None,
            indexed_items: runtime.status.indexed_items,
            pending_items: 0,
            last_error: None,
        };
        runtime.status.clone()
    }

    fn cancel(&self) -> OcrStatus {
        self.stop_worker();
        let mut runtime = self.runtime();
        let pending = runtime.queue.len();
        runtime.queue.clear();
        runtime.status.phase = OcrPhase::Cancelled;
        runtime.status.pending_items = pending;
        if let Some(progress) = runtime.status.progress.as_mut() {
            progress.pending_items = pending;
            progress.current_item_id = None;
        }
        runtime.status.clone()
    }

    fn clear_derived(&self) -> CoreResult<OcrStatus> {
        self.stop_worker();
        self.inner.store.clear_all_ocr_text()?;
        let mut runtime = self.runtime();
        runtime.queue.clear();
        runtime.total = 0;
        runtime.completed = 0;
        runtime.status = OcrStatus::disabled();
        Ok(runtime.status.clone())
    }

    fn spawn_worker(&self, generation: u64) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let inner = Arc::clone(&self.inner);
        let join = handle.spawn(async move { worker_loop(inner, generation).await });
        *self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(join);
    }

    pub fn wait_until_idle(&self) -> bool {
        let worker = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        worker.as_ref().map_or(true, |handle| handle.is_finished())
            && !self.inner.foreground_busy.load(Ordering::SeqCst)
    }
}

impl OcrStatusProvider for OcrService {
    fn status(&self) -> OcrStatus {
        self.runtime().status.clone()
    }

    fn control(&self, action: OcrAction) -> CoreResult<OcrStatus> {
        match action {
            OcrAction::Enable => self.enable(),
            OcrAction::Disable => Ok(self.disable()),
            OcrAction::Cancel => Ok(self.cancel()),
            OcrAction::ClearDerived => self.clear_derived(),
        }
    }

    fn pause_for_delete(&self, filter: &DeleteFilter) -> CoreResult<Vec<String>> {
        let ids = self.inner.store.matching_ocr_ids(filter)?;
        self.stop_worker();
        self.inner.paused_for_delete.store(true, Ordering::SeqCst);
        let mut runtime = self.runtime();
        runtime.queue.retain(|id| !ids.contains(id));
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
        if let Some(progress) = runtime.status.progress.as_mut() {
            progress.pending_items = pending;
        }
        runtime.status.pending_items = pending;
        Ok(ids)
    }

    fn resume_after_delete(&self) -> CoreResult<OcrStatus> {
        self.inner.paused_for_delete.store(false, Ordering::SeqCst);
        if self.status().enabled {
            self.enable()
        } else {
            Ok(self.status())
        }
    }

    fn worker_running(&self) -> bool {
        !self.wait_until_idle()
    }
}

async fn worker_loop(inner: Arc<OcrInner>, generation: u64) {
    loop {
        if inner.generation.load(Ordering::SeqCst) != generation
            || inner.paused_for_delete.load(Ordering::SeqCst)
        {
            return;
        }
        while inner.foreground_busy.load(Ordering::SeqCst) {
            inner.idle_notify.notified().await;
            if inner.generation.load(Ordering::SeqCst) != generation {
                return;
            }
        }

        let next = {
            let mut runtime = inner
                .runtime
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if !runtime.status.enabled {
                return;
            }
            let Some(id) = runtime.queue.pop_front() else {
                let completed = runtime.completed;
                runtime.status.phase = OcrPhase::Idle;
                runtime.status.pending_items = 0;
                if let Some(progress) = runtime.status.progress.as_mut() {
                    progress.completed = completed;
                    progress.pending_items = 0;
                    progress.percent = Some(100.0);
                    progress.current_item_id = None;
                }
                return;
            };
            runtime.status.phase = OcrPhase::Indexing;
            runtime.status.pending_items = runtime.queue.len();
            let completed = runtime.completed;
            let total = runtime.total;
            let pending = runtime.queue.len();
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
            id
        };

        if !inner.delay.is_zero() {
            tokio::time::sleep(inner.delay).await;
        }
        if inner.generation.load(Ordering::SeqCst) != generation
            || inner.paused_for_delete.load(Ordering::SeqCst)
        {
            return;
        }
        let evidence = inner
            .store
            .list_ocr_evidence()
            .ok()
            .and_then(|items| items.into_iter().find(|item| item.id == next));
        let result = match evidence {
            None => Ok(None),
            Some(evidence) => {
                let engine = Arc::clone(&inner.engine);
                match tokio::task::spawn_blocking(move || engine.recognize(&evidence)).await {
                    Ok(Ok(text)) => Ok(Some(text)),
                    Ok(Err(error)) => Err(error),
                    Err(error) => Err(CoreError::Unavailable(error.to_string())),
                }
            }
        };
        if inner.generation.load(Ordering::SeqCst) != generation
            || inner.paused_for_delete.load(Ordering::SeqCst)
        {
            return;
        }
        let written = match result {
            Ok(None) => false,
            Ok(Some(text)) => match inner.store.write_ocr_text(&next, &text) {
                Ok(written) => written,
                Err(error) => {
                    set_worker_error(&inner, error);
                    return;
                }
            },
            Err(error) => {
                set_worker_error(&inner, error);
                return;
            }
        };
        update_worker_progress(&inner, written, generation);
    }
}

fn set_worker_error(inner: &OcrInner, error: CoreError) {
    let mut runtime = inner
        .runtime
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    runtime.status.phase = OcrPhase::Error;
    runtime.status.last_error = Some(error.to_string());
    let pending = runtime.queue.len();
    runtime.status.pending_items = pending;
    if let Some(progress) = runtime.status.progress.as_mut() {
        progress.pending_items = pending;
        progress.current_item_id = None;
    }
}

fn update_worker_progress(inner: &OcrInner, written: bool, generation: u64) {
    let mut runtime = inner
        .runtime
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if inner.generation.load(Ordering::SeqCst) != generation {
        return;
    }
    runtime.completed = runtime.completed.saturating_add(1);
    if written {
        runtime.status.indexed_items = runtime.status.indexed_items.saturating_add(1);
    }
    runtime.status.pending_items = runtime.queue.len();
    let completed = runtime.completed;
    let total = runtime.total;
    let pending = runtime.queue.len();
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
    if pending == 0 {
        runtime.status.phase = OcrPhase::Idle;
    }
}
