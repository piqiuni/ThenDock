use std::sync::{
    mpsc::{self, RecvTimeoutError, Sender},
    Arc, Mutex,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use chrono::Duration as ChronoDuration;
use serde::{Deserialize, Serialize};
use thendock_capture::{CaptureContext, CaptureOutcome, CaptureStatus};
use thendock_core::{Clock, DeleteReport, RecordingState, RetentionPolicy, Timestamp};
use thendock_privacy::{
    EncryptedRecordingConsentStore, RecordingConsentSnapshot, RecordingConsentState,
    RecordingController,
};
use thendock_resource::{ModuleStateSnapshot, ModuleStateSource, ResourceModule};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RuntimeSchedulerError {
    #[error("invalid scheduler configuration: {0}")]
    InvalidConfig(String),
    #[error("scheduler thread failed: {0}")]
    Thread(String),
    #[error("scheduler worker is unavailable")]
    WorkerUnavailable,
    #[error("recording controller failed: {0}")]
    Recording(String),
}

#[derive(Debug, Clone)]
pub struct RuntimeSchedulerConfig {
    pub capture_tick_interval: Duration,
    pub retention_purge_interval: Duration,
    pub activity_retry_interval: Duration,
    pub supervisor_poll_interval: Duration,
    pub resource_signal_poll_interval: Duration,
    pub agent_sync_interval: Duration,
}

impl Default for RuntimeSchedulerConfig {
    fn default() -> Self {
        Self {
            capture_tick_interval: Duration::from_secs(5),
            retention_purge_interval: Duration::from_secs(3600),
            activity_retry_interval: Duration::from_secs(5),
            supervisor_poll_interval: Duration::from_millis(250),
            resource_signal_poll_interval: Duration::from_secs(5),
            agent_sync_interval: Duration::from_secs(300),
        }
    }
}

impl RuntimeSchedulerConfig {
    pub fn validate(&self) -> Result<(), RuntimeSchedulerError> {
        for (name, value) in [
            ("capture_tick_interval", self.capture_tick_interval),
            ("retention_purge_interval", self.retention_purge_interval),
            ("activity_retry_interval", self.activity_retry_interval),
            ("supervisor_poll_interval", self.supervisor_poll_interval),
            (
                "resource_signal_poll_interval",
                self.resource_signal_poll_interval,
            ),
            ("agent_sync_interval", self.agent_sync_interval),
        ] {
            if value.is_zero() {
                return Err(RuntimeSchedulerError::InvalidConfig(format!(
                    "{name} must be greater than zero"
                )));
            }
            if ChronoDuration::from_std(value).is_err() {
                return Err(RuntimeSchedulerError::InvalidConfig(format!(
                    "{name} is out of range"
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeTaskStatus {
    pub live: bool,
    pub runs: u64,
    pub failures: u64,
    pub last_run_at: Option<Timestamp>,
    pub next_run_at: Option<Timestamp>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct SchedulerCaptureSummary {
    pub running: bool,
    pub known_displays: usize,
    pub enabled_displays: usize,
    pub open_sessions: usize,
    pub buffered_frame_bytes: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentSyncSummary {
    pub configured_sources: usize,
    pub synced_sources: usize,
    pub observations_inserted: usize,
    pub duplicates_skipped: usize,
    pub synced_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeSchedulerStatus {
    pub running: bool,
    pub paused: bool,
    pub recording_state: RecordingState,
    pub activity: RuntimeTaskStatus,
    pub capture: RuntimeTaskStatus,
    pub retention: RuntimeTaskStatus,
    #[serde(default)]
    pub agent_sync: RuntimeTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_agent_sync: Option<AgentSyncSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_state: Option<ModuleStateSnapshot>,
    pub capture_status: Option<SchedulerCaptureSummary>,
    pub last_purge: Option<DeleteReport>,
    pub last_error: Option<String>,
    pub started_at: Option<Timestamp>,
    pub stopped_at: Option<Timestamp>,
    pub shutdown_reason: Option<String>,
}

impl Default for RuntimeSchedulerStatus {
    fn default() -> Self {
        Self {
            running: false,
            paused: false,
            recording_state: RecordingState::Active,
            activity: RuntimeTaskStatus::default(),
            capture: RuntimeTaskStatus::default(),
            retention: RuntimeTaskStatus::default(),
            agent_sync: RuntimeTaskStatus::default(),
            last_agent_sync: None,
            module_state: None,
            capture_status: None,
            last_purge: None,
            last_error: None,
            started_at: None,
            stopped_at: None,
            shutdown_reason: None,
        }
    }
}

impl RuntimeSchedulerStatus {
    pub fn summary(&self) -> String {
        let state = match (self.running, self.paused) {
            (false, _) => "stopped",
            (true, true) => "paused",
            (true, false) => "running",
        };
        format!(
            "state={state} recording={} activity_live={} capture_live={} capture_ticks={} retention_runs={} failures={}",
            recording_state_name(self.recording_state),
            self.activity.live,
            self.capture.live,
            self.capture.runs,
            self.retention.runs,
            self.activity.failures + self.capture.failures + self.retention.failures
        )
    }

    pub fn render_text(&self) -> String {
        let mut lines = vec![
            format!("runtime: {}", self.summary()),
            format!(
                "activity: live={} starts={} failures={} last_error={}",
                self.activity.live,
                self.activity.runs,
                self.activity.failures,
                self.activity.last_error.as_deref().unwrap_or("none")
            ),
            format!(
                "capture: live={} ticks={} failures={} sessions={} last_error={}",
                self.capture.live,
                self.capture.runs,
                self.capture.failures,
                self.capture_status
                    .as_ref()
                    .map(|status| status.open_sessions)
                    .unwrap_or(0),
                self.capture.last_error.as_deref().unwrap_or("none")
            ),
            format!(
                "retention: runs={} failures={} last_error={}",
                self.retention.runs,
                self.retention.failures,
                self.retention.last_error.as_deref().unwrap_or("none")
            ),
        ];
        if let Some(modules) = &self.module_state {
            let effective = modules
                .effective_modules
                .iter()
                .map(|module| module.as_str())
                .collect::<Vec<_>>()
                .join(",");
            lines.push(format!(
                "modules: fail_closed={} effective={}",
                modules.fail_closed,
                if effective.is_empty() {
                    "none".to_owned()
                } else {
                    effective
                }
            ));
        }
        if let Some(error) = &self.last_error {
            lines.push(format!("last_error: {error}"));
        }
        lines.join("\n")
    }
}

fn recording_state_name(state: RecordingState) -> &'static str {
    match state {
        RecordingState::Active => "active",
        RecordingState::Paused => "paused",
        RecordingState::Locked => "locked",
        RecordingState::Idle => "idle",
    }
}

pub trait SchedulerActivity: Send {
    fn set_paused(&mut self, paused: bool) -> Result<(), String>;
    fn health(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), String>;
}

pub trait SchedulerCapture: Send {
    fn start(&mut self) -> Result<(), String>;
    fn tick(&mut self, context: &CaptureContext) -> Result<CaptureOutcome, String>;
    fn set_compression_enabled(&mut self, _enabled: bool) {}
    fn purge_expired(
        &mut self,
        _now: Timestamp,
        _retention: RetentionPolicy,
    ) -> Result<(), String> {
        Ok(())
    }
    fn status(&self) -> Option<CaptureStatus> {
        None
    }
    fn stop(&mut self) -> Result<(), String>;
}

pub trait SchedulerRetention: Send + Sync {
    fn retention_policy(&self) -> Result<RetentionPolicy, String> {
        Ok(RetentionPolicy::default())
    }
    fn purge(&self, now: Timestamp) -> Result<DeleteReport, String>;
}

pub trait SchedulerAgentSync: Send + Sync {
    fn sync(&self, now: Timestamp) -> Result<AgentSyncSummary, String>;
}

pub trait CaptureContextProvider: Send + Sync {
    fn context(&self, recording_state: RecordingState) -> Result<CaptureContext, String>;
}

pub trait ConsentSource: Send + Sync {
    fn snapshot(&self) -> RecordingConsentSnapshot;
}

impl ConsentSource for EncryptedRecordingConsentStore {
    fn snapshot(&self) -> RecordingConsentSnapshot {
        EncryptedRecordingConsentStore::snapshot(self)
    }
}

pub type ActivityFactory =
    Arc<dyn Fn() -> Result<Box<dyn SchedulerActivity>, String> + Send + Sync>;
pub type CaptureFactory = Arc<dyn Fn() -> Result<Box<dyn SchedulerCapture>, String> + Send + Sync>;
pub type ModuleStateObserver = Arc<dyn Fn(&ModuleStateSnapshot) + Send + Sync>;
pub type ResourceSignalEvaluator = Arc<dyn Fn(Timestamp) -> ModuleStateSnapshot + Send + Sync>;

#[derive(Clone)]
pub struct RuntimeSchedulerHooks {
    pub activity_factory: ActivityFactory,
    pub capture_factory: CaptureFactory,
    pub retention: Arc<dyn SchedulerRetention>,
    pub context: Arc<dyn CaptureContextProvider>,
    pub consent_source: Option<Arc<dyn ConsentSource>>,
    pub module_source: Option<Arc<dyn ModuleStateSource>>,
    pub module_observer: Option<ModuleStateObserver>,
    pub resource_signal_evaluator: Option<ResourceSignalEvaluator>,
    pub agent_sync: Option<Arc<dyn SchedulerAgentSync>>,
}

impl RuntimeSchedulerHooks {
    pub fn new(
        activity_factory: ActivityFactory,
        capture_factory: CaptureFactory,
        retention: Arc<dyn SchedulerRetention>,
        context: Arc<dyn CaptureContextProvider>,
    ) -> Self {
        Self {
            activity_factory,
            capture_factory,
            retention,
            context,
            consent_source: None,
            module_source: None,
            module_observer: None,
            resource_signal_evaluator: None,
            agent_sync: None,
        }
    }

    pub fn with_consent_source(mut self, consent_source: Arc<dyn ConsentSource>) -> Self {
        self.consent_source = Some(consent_source);
        self
    }

    pub fn with_module_source(mut self, module_source: Arc<dyn ModuleStateSource>) -> Self {
        self.module_source = Some(module_source);
        self
    }

    pub fn with_module_observer(mut self, observer: ModuleStateObserver) -> Self {
        self.module_observer = Some(observer);
        self
    }

    pub fn with_resource_signal_evaluator(mut self, evaluator: ResourceSignalEvaluator) -> Self {
        self.resource_signal_evaluator = Some(evaluator);
        self
    }

    pub fn with_agent_sync(mut self, agent_sync: Arc<dyn SchedulerAgentSync>) -> Self {
        self.agent_sync = Some(agent_sync);
        self
    }
}

#[derive(Default)]
struct Lifecycle {
    command: Option<Sender<Command>>,
    worker: Option<JoinHandle<()>>,
}

enum Command {
    Pause(Sender<Result<RuntimeSchedulerStatus, RuntimeSchedulerError>>),
    Resume(Sender<Result<RuntimeSchedulerStatus, RuntimeSchedulerError>>),
    Stop,
    RecordingChanged,
}

pub struct RuntimeScheduler {
    config: RuntimeSchedulerConfig,
    clock: Arc<dyn Clock>,
    recording: Arc<RecordingController>,
    hooks: RuntimeSchedulerHooks,
    status: Arc<Mutex<RuntimeSchedulerStatus>>,
    lifecycle: Mutex<Lifecycle>,
}

impl RuntimeScheduler {
    pub fn new(
        config: RuntimeSchedulerConfig,
        clock: Arc<dyn Clock>,
        recording: Arc<RecordingController>,
        hooks: RuntimeSchedulerHooks,
    ) -> Result<Self, RuntimeSchedulerError> {
        config.validate()?;
        Ok(Self {
            config,
            clock,
            recording,
            hooks,
            status: Arc::new(Mutex::new(RuntimeSchedulerStatus::default())),
            lifecycle: Mutex::new(Lifecycle::default()),
        })
    }

    pub fn config(&self) -> &RuntimeSchedulerConfig {
        &self.config
    }

    pub fn status(&self) -> RuntimeSchedulerStatus {
        let mut status = lock_status(&self.status);
        if let Ok(recording) = self.recording.status() {
            status.recording_state = recording.state;
            status.paused = recording.state == RecordingState::Paused;
        }
        status.clone()
    }

    pub fn start(&self) -> Result<RuntimeSchedulerStatus, RuntimeSchedulerError> {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .map_err(|_| RuntimeSchedulerError::Thread("scheduler lock poisoned".into()))?;
        if lifecycle.worker.is_some() {
            drop(lifecycle);
            return Ok(self.status());
        }
        let (command_tx, command_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let worker_context = WorkerContext {
            config: self.config.clone(),
            clock: self.clock.clone(),
            recording: self.recording.clone(),
            hooks: self.hooks.clone(),
            status: self.status.clone(),
        };
        let subscription_tx = command_tx.clone();
        let worker = thread::Builder::new()
            .name("thendock-runtime-scheduler".to_owned())
            .spawn(move || run_worker(worker_context, command_rx, subscription_tx, ready_tx))
            .map_err(|error| RuntimeSchedulerError::Thread(error.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => {
                lifecycle.command = Some(command_tx);
                lifecycle.worker = Some(worker);
                drop(lifecycle);
                Ok(self.status())
            }
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error)
            }
            Err(error) => {
                let _ = worker.join();
                Err(RuntimeSchedulerError::Thread(error.to_string()))
            }
        }
    }

    pub fn stop(&self) -> Result<RuntimeSchedulerStatus, RuntimeSchedulerError> {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .map_err(|_| RuntimeSchedulerError::Thread("scheduler lock poisoned".into()))?;
        let Some(worker) = lifecycle.worker.take() else {
            drop(lifecycle);
            return Ok(self.status());
        };
        if let Some(command) = lifecycle.command.take() {
            let _ = command.send(Command::Stop);
        }
        if worker.join().is_err() {
            let mut status = lock_status(&self.status);
            status.running = false;
            status.stopped_at = Some(self.clock.now());
            status.last_error = Some("scheduler worker panicked".to_owned());
            drop(status);
            return Err(RuntimeSchedulerError::Thread(
                "scheduler worker panicked".to_owned(),
            ));
        }
        drop(lifecycle);
        Ok(self.status())
    }

    pub fn pause(&self) -> Result<RuntimeSchedulerStatus, RuntimeSchedulerError> {
        self.send_recording_command(true)
    }

    pub fn resume(&self) -> Result<RuntimeSchedulerStatus, RuntimeSchedulerError> {
        self.send_recording_command(false)
    }

    fn send_recording_command(
        &self,
        paused: bool,
    ) -> Result<RuntimeSchedulerStatus, RuntimeSchedulerError> {
        let lifecycle = self
            .lifecycle
            .lock()
            .map_err(|_| RuntimeSchedulerError::Thread("scheduler lock poisoned".into()))?;
        let Some(command) = lifecycle.command.as_ref() else {
            if paused {
                self.recording
                    .pause_manual()
                    .map_err(|error| RuntimeSchedulerError::Recording(error.to_string()))?;
            } else {
                self.recording
                    .resume_manual()
                    .map_err(|error| RuntimeSchedulerError::Recording(error.to_string()))?;
            }
            drop(lifecycle);
            return Ok(self.status());
        };
        let (completion_tx, completion_rx) = mpsc::channel();
        command
            .send(if paused {
                Command::Pause(completion_tx)
            } else {
                Command::Resume(completion_tx)
            })
            .map_err(|_| RuntimeSchedulerError::WorkerUnavailable)?;
        let result = completion_rx
            .recv()
            .map_err(|_| RuntimeSchedulerError::WorkerUnavailable)?;
        drop(lifecycle);
        result
    }
}

impl Drop for RuntimeScheduler {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[derive(Clone)]
struct WorkerContext {
    config: RuntimeSchedulerConfig,
    clock: Arc<dyn Clock>,
    recording: Arc<RecordingController>,
    hooks: RuntimeSchedulerHooks,
    status: Arc<Mutex<RuntimeSchedulerStatus>>,
}

struct LiveTasks {
    activity: Option<Box<dyn SchedulerActivity>>,
    activity_paused: Option<bool>,
    next_activity_attempt: Option<Timestamp>,
    next_pause_sync: Option<Timestamp>,
    capture: Option<Box<dyn SchedulerCapture>>,
    capture_compression_enabled: Option<bool>,
    next_capture_attempt: Option<Timestamp>,
    next_capture: Option<Timestamp>,
    next_retention: Option<Timestamp>,
    next_signal_poll: Option<Timestamp>,
    next_agent_sync: Option<Timestamp>,
    capture_state: RecordingState,
}

impl LiveTasks {
    fn new(now: Timestamp, capture_state: RecordingState) -> Self {
        Self {
            activity: None,
            activity_paused: None,
            next_activity_attempt: Some(now),
            next_pause_sync: None,
            capture: None,
            capture_compression_enabled: None,
            next_capture_attempt: Some(now),
            next_capture: (capture_state == RecordingState::Active).then_some(now),
            next_retention: Some(now),
            next_signal_poll: Some(now),
            next_agent_sync: Some(now),
            capture_state,
        }
    }
}

fn lock_status(
    status: &Arc<Mutex<RuntimeSchedulerStatus>>,
) -> std::sync::MutexGuard<'_, RuntimeSchedulerStatus> {
    status
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn run_worker(
    context: WorkerContext,
    commands: mpsc::Receiver<Command>,
    subscription_commands: Sender<Command>,
    ready: Sender<Result<(), RuntimeSchedulerError>>,
) {
    let started_at = context.clock.now();
    let initial_state = context.recording.state().unwrap_or(RecordingState::Paused);
    let subscription_id = context
        .recording
        .subscribe(move |_| {
            let _ = subscription_commands.send(Command::RecordingChanged);
        })
        .ok();
    {
        let mut status = lock_status(&context.status);
        *status = RuntimeSchedulerStatus {
            running: true,
            paused: initial_state == RecordingState::Paused,
            recording_state: initial_state,
            started_at: Some(started_at),
            ..RuntimeSchedulerStatus::default()
        };
    }
    let mut live = LiveTasks::new(started_at, initial_state);
    let mut last_state = initial_state;
    let mut last_consent_snapshot = None;
    let mut wait_for_control = false;
    let mut ready = Some(ready);

    let shutdown_reason = loop {
        let control = if wait_for_control {
            match commands.recv_timeout(context.config.supervisor_poll_interval) {
                Ok(command) => Some(Ok(command)),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(Err(())),
            }
        } else {
            match commands.try_recv() {
                Ok(command) => Some(Ok(command)),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
            }
        };
        let mut completion = None;
        match control {
            Some(Err(())) => break "control_channel_closed".to_owned(),
            Some(Ok(Command::Stop)) => break "stop_requested".to_owned(),
            Some(Ok(Command::Pause(ack))) => match context.recording.pause_manual() {
                Ok(recording) => {
                    last_state = recording.state;
                    completion = Some(ack);
                }
                Err(error) => {
                    let _ = ack.send(Err(RuntimeSchedulerError::Recording(error.to_string())));
                }
            },
            Some(Ok(Command::Resume(ack))) => match context.recording.resume_manual() {
                Ok(recording) => {
                    last_state = recording.state;
                    completion = Some(ack);
                }
                Err(error) => {
                    let _ = ack.send(Err(RuntimeSchedulerError::Recording(error.to_string())));
                }
            },
            Some(Ok(Command::RecordingChanged)) | None => {}
        }

        let now = context.clock.now();
        let consent_allowed = reconcile_persisted_consent(&context, &mut last_consent_snapshot);
        let controller_ok = refresh_recording_state(&context, &mut last_state);
        let consent_granted =
            sync_capture_consent(&context, &mut live, now, controller_ok, consent_allowed);
        if let Some(evaluator) = context.hooks.resource_signal_evaluator.as_ref() {
            if live.next_signal_poll.is_some_and(|due| now >= due) {
                let _ = evaluator(now);
                live.next_signal_poll = Some(add_interval(
                    now,
                    context.config.resource_signal_poll_interval,
                ));
            }
        }
        let module_state = context
            .hooks
            .module_source
            .as_ref()
            .map(|source| source.snapshot());
        if let (Some(state), Some(observer)) = (
            module_state.as_ref(),
            context.hooks.module_observer.as_ref(),
        ) {
            observer(state);
        }
        let activity_enabled = module_enabled(module_state.as_ref(), ResourceModule::Activity);
        let capture_enabled = module_enabled(module_state.as_ref(), ResourceModule::ScreenCapture);
        let agent_adapters_enabled =
            module_enabled(module_state.as_ref(), ResourceModule::AgentAdapters);
        let compression_enabled =
            module_enabled(module_state.as_ref(), ResourceModule::Compression);
        let interval_multiplier = module_state
            .as_ref()
            .map_or(1.0, ModuleStateSnapshot::capture_interval_multiplier);
        sync_module_switches(&context, &mut live, activity_enabled, capture_enabled, now);
        check_activity_health(&context, &mut live, now);
        ensure_activity(
            &context,
            &mut live,
            last_state,
            consent_granted && activity_enabled,
            now,
        );
        ensure_capture(
            &context,
            &mut live,
            last_state,
            consent_granted && capture_enabled,
            now,
        );
        sync_capture_compression(&mut live, compression_enabled);
        sync_activity_pause(&context, &mut live, last_state, now);
        run_retention_if_due(&context, &mut live, now);
        run_agent_sync_if_due(
            &context,
            &mut live,
            consent_granted && last_state == RecordingState::Active && agent_adapters_enabled,
            now,
        );
        if controller_ok {
            run_capture_if_due(
                &context,
                &mut live,
                last_state,
                consent_granted && capture_enabled,
                interval_multiplier,
                now,
            );
        } else {
            record_global_error(
                &context,
                "recording state unavailable; capture skipped".to_owned(),
            );
        }
        publish_worker_status(
            &context,
            &live,
            last_state,
            true,
            None,
            module_state.as_ref(),
        );
        if let Some(ack) = completion {
            let _ = ack.send(Ok(context_status(&context)));
        }
        if let Some(ready) = ready.take() {
            if ready.send(Ok(())).is_err() {
                break "startup_cancelled".to_owned();
            }
        }
        wait_for_control = true;
    };

    cleanup_worker(&context, Some(&mut live), subscription_id, &shutdown_reason);
}

fn module_enabled(state: Option<&ModuleStateSnapshot>, module: ResourceModule) -> bool {
    state.map_or(true, |state| {
        !state.fail_closed && state.effective_modules.contains(&module)
    })
}

fn sync_module_switches(
    context: &WorkerContext,
    live: &mut LiveTasks,
    activity_enabled: bool,
    capture_enabled: bool,
    now: Timestamp,
) {
    if !activity_enabled {
        if let Some(mut activity) = live.activity.take() {
            if let Err(error) = activity.stop() {
                record_task_error(
                    context,
                    TaskKind::Activity,
                    format!("activity stop after module disable: {error}"),
                );
                live.activity = Some(activity);
            } else {
                live.activity_paused = None;
                live.next_pause_sync = None;
                live.next_activity_attempt = Some(now);
            }
        }
        let mut status = lock_status(&context.status);
        status.activity.live = live.activity.is_some();
    }
    if !capture_enabled {
        if let Some(mut capture) = live.capture.take() {
            if let Err(error) = capture.stop() {
                record_task_error(
                    context,
                    TaskKind::Capture,
                    format!("capture stop after module disable: {error}"),
                );
                update_capture_status(context, capture.as_ref());
                live.capture = Some(capture);
            } else {
                update_capture_status(context, capture.as_ref());
                live.capture_compression_enabled = None;
                live.next_capture_attempt = Some(now);
                live.next_capture = None;
                live.capture_state = RecordingState::Paused;
            }
        }
        let mut status = lock_status(&context.status);
        status.capture.live = live.capture.is_some();
    }
}

fn sync_capture_compression(live: &mut LiveTasks, compression_enabled: bool) {
    if let Some(capture) = live.capture.as_mut() {
        if live.capture_compression_enabled != Some(compression_enabled) {
            capture.set_compression_enabled(compression_enabled);
            live.capture_compression_enabled = Some(compression_enabled);
        }
    }
}

enum TaskKind {
    Activity,
    Capture,
    Retention,
    AgentSync,
}

fn refresh_recording_state(context: &WorkerContext, last_state: &mut RecordingState) -> bool {
    match context.recording.status() {
        Ok(recording) => {
            *last_state = recording.state;
            true
        }
        Err(error) => {
            record_global_error(context, format!("recording controller failed: {error}"));
            false
        }
    }
}

fn reconcile_persisted_consent(
    context: &WorkerContext,
    last_snapshot: &mut Option<RecordingConsentSnapshot>,
) -> bool {
    if let Some(source) = &context.hooks.consent_source {
        let snapshot = source.snapshot();
        let changed = last_snapshot.as_ref() != Some(&snapshot);
        let result = match snapshot.state {
            RecordingConsentState::Granted if changed => context
                .recording
                .grant_capture_consent()
                .map(|_| ())
                .map_err(|error| error.to_string()),
            RecordingConsentState::Granted => Ok(()),
            RecordingConsentState::Undecided
            | RecordingConsentState::Denied
            | RecordingConsentState::Unknown => context
                .recording
                .revoke_capture_consent()
                .map(|_| ())
                .map_err(|error| error.to_string()),
        };
        if let Err(error) = result {
            record_global_error(
                context,
                format!("persistent recording consent reconcile failed: {error}"),
            );
            return false;
        }
        if snapshot.state != RecordingConsentState::Unknown {
            *last_snapshot = Some(snapshot);
        }
    }
    match context.recording.capture_consent_granted() {
        Ok(granted) => granted,
        Err(error) => {
            record_global_error(
                context,
                format!("recording consent state unavailable; capture stopped: {error}"),
            );
            false
        }
    }
}

fn sync_capture_consent(
    context: &WorkerContext,
    live: &mut LiveTasks,
    now: Timestamp,
    controller_ok: bool,
    consent_allowed: bool,
) -> bool {
    let granted = controller_ok && consent_allowed;
    if granted {
        return true;
    }

    if let Some(mut capture) = live.capture.take() {
        if let Err(error) = capture.stop() {
            record_task_error(
                context,
                TaskKind::Capture,
                format!("capture stop after consent rejection: {error}"),
            );
        }
        update_capture_status(context, capture.as_ref());
        live.capture_compression_enabled = None;
    }
    if let Some(mut activity) = live.activity.take() {
        if let Err(error) = activity.stop() {
            record_task_error(
                context,
                TaskKind::Activity,
                format!("activity stop after consent rejection: {error}"),
            );
        }
    }
    live.activity_paused = None;
    live.next_pause_sync = None;
    live.next_activity_attempt = Some(now);
    live.next_capture_attempt = Some(now);
    live.next_capture = None;
    live.capture_state = RecordingState::Paused;
    false
}

fn check_activity_health(context: &WorkerContext, live: &mut LiveTasks, now: Timestamp) {
    let failure = live
        .activity
        .as_mut()
        .and_then(|activity| activity.health().err());
    let Some(error) = failure else {
        return;
    };
    record_task_error(
        context,
        TaskKind::Activity,
        format!("activity provider failed: {error}"),
    );
    if let Some(mut activity) = live.activity.take() {
        if let Err(stop_error) = activity.stop() {
            record_task_error(
                context,
                TaskKind::Activity,
                format!("activity stop after failure: {stop_error}"),
            );
        }
    }
    live.activity_paused = None;
    live.next_pause_sync = None;
    live.next_activity_attempt = Some(add_interval(now, context.config.activity_retry_interval));
}

fn ensure_activity(
    context: &WorkerContext,
    live: &mut LiveTasks,
    recording_state: RecordingState,
    consent_granted: bool,
    now: Timestamp,
) {
    if !consent_granted
        || live.activity.is_some()
        || !live
            .next_activity_attempt
            .is_some_and(|attempt| now >= attempt)
    {
        return;
    }
    {
        let mut status = lock_status(&context.status);
        status.activity.runs += 1;
        status.activity.last_run_at = Some(now);
    }
    match (context.hooks.activity_factory)() {
        Ok(mut activity) => {
            let paused = recording_state == RecordingState::Paused;
            if let Err(error) = activity.set_paused(paused) {
                record_task_error(
                    context,
                    TaskKind::Activity,
                    format!("activity pause sync failed: {error}"),
                );
                let _ = activity.stop();
                live.next_activity_attempt =
                    Some(add_interval(now, context.config.activity_retry_interval));
                return;
            }
            live.activity = Some(activity);
            live.activity_paused = Some(paused);
            live.next_activity_attempt = None;
            live.next_pause_sync = None;
            let mut status = lock_status(&context.status);
            status.activity.live = true;
            status.activity.last_error = None;
        }
        Err(error) => {
            record_task_error(
                context,
                TaskKind::Activity,
                format!("activity start failed: {error}"),
            );
            live.next_activity_attempt =
                Some(add_interval(now, context.config.activity_retry_interval));
        }
    }
}

fn ensure_capture(
    context: &WorkerContext,
    live: &mut LiveTasks,
    recording_state: RecordingState,
    consent_granted: bool,
    now: Timestamp,
) {
    if !consent_granted
        || live.capture.is_some()
        || !live
            .next_capture_attempt
            .is_some_and(|attempt| now >= attempt)
    {
        return;
    }
    match (context.hooks.capture_factory)() {
        Ok(mut capture) => {
            if let Err(error) = capture.start() {
                record_task_error(
                    context,
                    TaskKind::Capture,
                    format!("capture start failed: {error}"),
                );
                let _ = capture.stop();
                live.next_capture_attempt =
                    Some(add_interval(now, context.config.activity_retry_interval));
                return;
            }
            update_capture_status(context, capture.as_ref());
            live.capture = Some(capture);
            live.capture_compression_enabled = None;
            live.next_capture_attempt = None;
            live.next_capture = (recording_state == RecordingState::Active).then_some(now);
            let mut status = lock_status(&context.status);
            status.capture.live = true;
            status.capture.last_error = None;
        }
        Err(error) => {
            record_task_error(
                context,
                TaskKind::Capture,
                format!("capture assembly failed: {error}"),
            );
            live.next_capture_attempt =
                Some(add_interval(now, context.config.activity_retry_interval));
        }
    }
}

fn sync_activity_pause(
    context: &WorkerContext,
    live: &mut LiveTasks,
    recording_state: RecordingState,
    now: Timestamp,
) {
    let desired = recording_state == RecordingState::Paused;
    if live.activity.is_none() || live.activity_paused == Some(desired) {
        return;
    }
    if live.next_pause_sync.is_some_and(|attempt| now < attempt) {
        return;
    }
    let result = live
        .activity
        .as_mut()
        .expect("checked above")
        .set_paused(desired);
    match result {
        Ok(()) => {
            live.activity_paused = Some(desired);
            live.next_pause_sync = None;
            let mut status = lock_status(&context.status);
            status.activity.last_error = None;
        }
        Err(error) => {
            record_task_error(
                context,
                TaskKind::Activity,
                format!("activity pause sync failed: {error}"),
            );
            live.next_pause_sync = Some(add_interval(now, context.config.activity_retry_interval));
        }
    }
}

fn run_retention_if_due(context: &WorkerContext, live: &mut LiveTasks, now: Timestamp) {
    if !live.next_retention.is_some_and(|due| now >= due) {
        return;
    }
    {
        let mut status = lock_status(&context.status);
        status.retention.runs += 1;
        status.retention.last_run_at = Some(now);
    }
    match context.hooks.retention.retention_policy() {
        Ok(policy) => {
            if let Some(capture) = live.capture.as_mut() {
                if let Err(error) = capture.purge_expired(now, policy) {
                    record_task_error(
                        context,
                        TaskKind::Capture,
                        format!("capture retention cleanup failed: {error}"),
                    );
                }
            }
        }
        Err(error) => {
            record_task_error(
                context,
                TaskKind::Retention,
                format!("retention policy unavailable: {error}"),
            );
        }
    }
    match context.hooks.retention.purge(now) {
        Ok(report) => {
            let mut status = lock_status(&context.status);
            status.last_purge = Some(report);
            status.retention.last_error = None;
        }
        Err(error) => {
            record_task_error(
                context,
                TaskKind::Retention,
                format!("retention purge failed: {error}"),
            );
        }
    }
    live.next_retention = Some(add_interval(
        context.clock.now(),
        context.config.retention_purge_interval,
    ));
}

fn run_agent_sync_if_due(
    context: &WorkerContext,
    live: &mut LiveTasks,
    allowed: bool,
    now: Timestamp,
) {
    let Some(agent_sync) = context.hooks.agent_sync.as_ref() else {
        let mut status = lock_status(&context.status);
        status.agent_sync.live = false;
        return;
    };
    {
        let mut status = lock_status(&context.status);
        status.agent_sync.live = allowed;
    }
    if !allowed {
        return;
    }
    if !live.next_agent_sync.is_some_and(|due| now >= due) {
        return;
    }
    {
        let mut status = lock_status(&context.status);
        status.agent_sync.runs += 1;
        status.agent_sync.last_run_at = Some(now);
    }
    match agent_sync.sync(now) {
        Ok(summary) => {
            let mut status = lock_status(&context.status);
            status.last_agent_sync = Some(summary);
            status.agent_sync.last_error = None;
        }
        Err(error) => {
            record_task_error(
                context,
                TaskKind::AgentSync,
                format!("agent sync failed: {error}"),
            );
        }
    }
    live.next_agent_sync = Some(add_interval(
        context.clock.now(),
        context.config.agent_sync_interval,
    ));
}

fn run_capture_if_due(
    context: &WorkerContext,
    live: &mut LiveTasks,
    recording_state: RecordingState,
    module_enabled: bool,
    interval_multiplier: f64,
    now: Timestamp,
) {
    if !module_enabled {
        live.next_capture = None;
        return;
    }
    if live.capture_state != recording_state {
        let was_active = live.capture_state == RecordingState::Active;
        live.capture_state = recording_state;
        if recording_state == RecordingState::Active {
            live.next_capture = Some(now);
        } else {
            if was_active {
                tick_capture(context, live, recording_state, now);
            }
            live.next_capture = None;
        }
    }
    if recording_state != RecordingState::Active {
        live.next_capture = None;
        return;
    }
    if live.capture.is_some() && live.next_capture.is_none() {
        live.next_capture = Some(now);
    }
    if !live.next_capture.is_some_and(|due| now >= due) {
        return;
    }
    tick_capture(context, live, recording_state, now);
    let scaled_interval = scale_duration(context.config.capture_tick_interval, interval_multiplier);
    live.next_capture = Some(add_interval(context.clock.now(), scaled_interval));
}

fn scale_duration(base: Duration, multiplier: f64) -> Duration {
    let factor = if multiplier.is_finite() {
        multiplier.clamp(0.1, 60.0)
    } else {
        1.0
    };
    let nanos = (base.as_secs_f64() * factor * 1_000_000_000.0).round();
    if !nanos.is_finite() || nanos < 1_000_000.0 {
        Duration::from_millis(1)
    } else {
        Duration::from_nanos(nanos.min(u64::MAX as f64) as u64)
    }
}

fn tick_capture(
    context: &WorkerContext,
    live: &mut LiveTasks,
    recording_state: RecordingState,
    now: Timestamp,
) {
    let Some(capture) = live.capture.as_mut() else {
        return;
    };
    {
        let mut status = lock_status(&context.status);
        status.capture.runs += 1;
        status.capture.last_run_at = Some(now);
    }
    let result = match context.hooks.context.context(recording_state) {
        Ok(capture_context) => capture.tick(&capture_context),
        Err(error) => {
            let fallback_state = if recording_state == RecordingState::Active {
                RecordingState::Locked
            } else {
                recording_state
            };
            let _ = capture.tick(&CaptureContext {
                recording_state: fallback_state,
                ..CaptureContext::default()
            });
            Err(error)
        }
    };
    match result {
        Ok(_) => {
            let mut status = lock_status(&context.status);
            status.capture.last_error = None;
        }
        Err(error) => {
            record_task_error(
                context,
                TaskKind::Capture,
                format!("capture tick failed: {error}"),
            );
        }
    }
    update_capture_status(context, capture.as_ref());
}

fn record_task_error(context: &WorkerContext, task: TaskKind, message: String) {
    let message = sanitize_error(message);
    let mut status = lock_status(&context.status);
    let task_status = match task {
        TaskKind::Activity => &mut status.activity,
        TaskKind::Capture => &mut status.capture,
        TaskKind::Retention => &mut status.retention,
        TaskKind::AgentSync => &mut status.agent_sync,
    };
    task_status.failures += 1;
    task_status.last_error = Some(message.clone());
    status.last_error = Some(message);
}

fn record_global_error(context: &WorkerContext, message: String) {
    lock_status(&context.status).last_error = Some(sanitize_error(message));
}

fn sanitize_error(message: String) -> String {
    let single_line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= 240 {
        return single_line;
    }
    single_line.chars().take(237).collect::<String>() + "..."
}

fn update_capture_status(context: &WorkerContext, capture: &dyn SchedulerCapture) {
    let summary = capture.status().map(|status| SchedulerCaptureSummary {
        running: status.running,
        known_displays: status.known_displays,
        enabled_displays: status.enabled_displays,
        open_sessions: status.open_sessions,
        buffered_frame_bytes: status.buffered_frame_bytes,
    });
    lock_status(&context.status).capture_status = summary;
}

fn publish_worker_status(
    context: &WorkerContext,
    live: &LiveTasks,
    recording_state: RecordingState,
    running: bool,
    shutdown: Option<(&str, Timestamp)>,
    module_state: Option<&ModuleStateSnapshot>,
) {
    let mut status = lock_status(&context.status);
    status.running = running;
    status.paused = recording_state == RecordingState::Paused;
    status.recording_state = recording_state;
    status.activity.live = live.activity.is_some();
    status.capture.live = live.capture.is_some();
    status.retention.live = running;
    status.activity.next_run_at = if live.activity.is_some() {
        live.next_pause_sync
    } else {
        live.next_activity_attempt
    };
    status.capture.next_run_at = if live.capture.is_some() {
        live.next_capture
    } else {
        live.next_capture_attempt
    };
    status.retention.next_run_at = live.next_retention;
    status.agent_sync.next_run_at = if status.agent_sync.live {
        live.next_agent_sync
    } else {
        None
    };
    if !running {
        status.agent_sync.live = false;
    }
    status.module_state = module_state.cloned();
    if let Some((reason, stopped_at)) = shutdown {
        status.stopped_at = Some(stopped_at);
        status.shutdown_reason = Some(reason.to_owned());
    }
}

fn cleanup_worker(
    context: &WorkerContext,
    mut live: Option<&mut LiveTasks>,
    subscription_id: Option<u64>,
    shutdown_reason: &str,
) {
    if let Some(tasks) = live.as_deref_mut() {
        if let Some(mut capture) = tasks.capture.take() {
            let status = capture.status().map(|status| SchedulerCaptureSummary {
                running: status.running,
                known_displays: status.known_displays,
                enabled_displays: status.enabled_displays,
                open_sessions: status.open_sessions,
                buffered_frame_bytes: status.buffered_frame_bytes,
            });
            if let Err(error) = capture.stop() {
                record_task_error(
                    context,
                    TaskKind::Capture,
                    format!("capture shutdown failed: {error}"),
                );
            }
            let final_status = capture.status().map(|status| SchedulerCaptureSummary {
                running: status.running,
                known_displays: status.known_displays,
                enabled_displays: status.enabled_displays,
                open_sessions: status.open_sessions,
                buffered_frame_bytes: status.buffered_frame_bytes,
            });
            lock_status(&context.status).capture_status = final_status.or(status);
        }
        if let Some(mut activity) = tasks.activity.take() {
            if let Err(error) = activity.stop() {
                record_task_error(
                    context,
                    TaskKind::Activity,
                    format!("activity shutdown failed: {error}"),
                );
            }
        }
        tasks.activity_paused = None;
        tasks.next_activity_attempt = None;
        tasks.next_capture_attempt = None;
        tasks.next_capture = None;
        tasks.next_retention = None;
        tasks.next_signal_poll = None;
        tasks.next_agent_sync = None;
    }
    if let Some(id) = subscription_id {
        let _ = context.recording.unsubscribe(id);
    }
    let recording_state = context.recording.state().unwrap_or(RecordingState::Paused);
    let stopped_at = context.clock.now();
    if let Some(tasks) = live.as_deref() {
        let module_state = context
            .hooks
            .module_source
            .as_ref()
            .map(|source| source.snapshot());
        publish_worker_status(
            context,
            tasks,
            recording_state,
            false,
            Some((shutdown_reason, stopped_at)),
            module_state.as_ref(),
        );
    } else {
        let mut status = lock_status(&context.status);
        status.running = false;
        status.paused = recording_state == RecordingState::Paused;
        status.recording_state = recording_state;
        status.activity.live = false;
        status.capture.live = false;
        status.retention.live = false;
        status.stopped_at = Some(stopped_at);
        status.shutdown_reason = Some(shutdown_reason.to_owned());
    }
}

fn add_interval(now: Timestamp, interval: Duration) -> Timestamp {
    let delta = ChronoDuration::from_std(interval).unwrap_or_else(|_| ChronoDuration::seconds(1));
    now.checked_add_signed(delta).unwrap_or(now)
}

fn context_status(context: &WorkerContext) -> RuntimeSchedulerStatus {
    lock_status(&context.status).clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Instant;

    use chrono::{TimeZone, Utc};
    use thendock_activity::{
        ActivityCollector, ActivityConfig, ActivityProvider, ActivityResult, CollectorConfig,
        MemoryActivitySink, MemoryRunMarkerStore, ProviderEvent, ProviderEventSender,
        ProviderSample, WorkspaceState,
    };
    use thendock_core::{
        Capabilities, ContextStore, Observation, SearchQuery, SourceKind, SourceRef, StoreStats,
        SyntheticScene, VisualEvidence,
    };
    use thendock_privacy::{LifecycleService, NoopPendingTasks};

    use crate::config::AppConfig;
    use crate::runtime_support::StoreLifecycleRetention;
    use crate::AppRuntime;

    fn t0() -> Timestamp {
        Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0)
            .single()
            .expect("valid timestamp")
    }

    struct ManualClock {
        now: Mutex<Timestamp>,
    }

    impl ManualClock {
        fn new(now: Timestamp) -> Arc<Self> {
            Arc::new(Self {
                now: Mutex::new(now),
            })
        }

        fn advance(&self, duration: ChronoDuration) {
            *self.now.lock().expect("clock lock") += duration;
        }
    }

    impl Clock for ManualClock {
        fn now(&self) -> Timestamp {
            *self.now.lock().expect("clock lock")
        }
    }

    fn fast_config(capture: Duration, retention: Duration) -> RuntimeSchedulerConfig {
        RuntimeSchedulerConfig {
            capture_tick_interval: capture,
            retention_purge_interval: retention,
            activity_retry_interval: Duration::from_secs(60),
            supervisor_poll_interval: Duration::from_millis(5),
            resource_signal_poll_interval: Duration::from_secs(60),
            agent_sync_interval: Duration::from_secs(300),
        }
    }

    fn wait_until(label: &str, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if condition() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for {label}");
    }

    struct FixedContext;

    impl CaptureContextProvider for FixedContext {
        fn context(&self, recording_state: RecordingState) -> Result<CaptureContext, String> {
            Ok(CaptureContext {
                recording_state,
                ..CaptureContext::default()
            })
        }
    }

    #[derive(Default)]
    struct ActivityState {
        creates: AtomicUsize,
        stops: AtomicUsize,
        live: AtomicBool,
        paused: AtomicBool,
        pause_updates: Mutex<Vec<bool>>,
    }

    struct FakeActivity {
        state: Arc<ActivityState>,
    }

    impl SchedulerActivity for FakeActivity {
        fn set_paused(&mut self, paused: bool) -> Result<(), String> {
            self.state.paused.store(paused, Ordering::SeqCst);
            self.state
                .pause_updates
                .lock()
                .expect("pause log")
                .push(paused);
            Ok(())
        }

        fn stop(&mut self) -> Result<(), String> {
            self.state.stops.fetch_add(1, Ordering::SeqCst);
            self.state.live.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    #[derive(Default)]
    struct CaptureState {
        creates: AtomicUsize,
        starts: AtomicUsize,
        stops: AtomicUsize,
        ticks: AtomicUsize,
        active_ticks: AtomicUsize,
        paused_ticks: AtomicUsize,
        live: AtomicBool,
        fail_ticks: AtomicBool,
        in_tick: AtomicBool,
        overlap: AtomicBool,
        states: Mutex<Vec<RecordingState>>,
    }

    struct FakeCapture {
        state: Arc<CaptureState>,
    }

    impl SchedulerCapture for FakeCapture {
        fn start(&mut self) -> Result<(), String> {
            self.state.starts.fetch_add(1, Ordering::SeqCst);
            self.state.live.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn tick(&mut self, context: &CaptureContext) -> Result<CaptureOutcome, String> {
            if self.state.in_tick.swap(true, Ordering::SeqCst) {
                self.state.overlap.store(true, Ordering::SeqCst);
            }
            self.state.ticks.fetch_add(1, Ordering::SeqCst);
            self.state
                .states
                .lock()
                .expect("state log")
                .push(context.recording_state);
            match context.recording_state {
                RecordingState::Active => {
                    self.state.active_ticks.fetch_add(1, Ordering::SeqCst);
                }
                RecordingState::Paused => {
                    self.state.paused_ticks.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
            thread::sleep(Duration::from_millis(1));
            let failed = self.state.fail_ticks.load(Ordering::SeqCst);
            self.state.in_tick.store(false, Ordering::SeqCst);
            if failed {
                return Err("synthetic capture failure\nwith detail".to_owned());
            }
            Ok(CaptureOutcome {
                sampled_at: Utc.timestamp_opt(0, 0).single().expect("epoch"),
                events: Vec::new(),
                gap_ids_touched: Vec::new(),
            })
        }

        fn status(&self) -> Option<CaptureStatus> {
            Some(CaptureStatus {
                running: self.state.live.load(Ordering::SeqCst),
                known_displays: 1,
                enabled_displays: 1,
                open_sessions: 0,
                buffered_frame_bytes: 0,
            })
        }

        fn stop(&mut self) -> Result<(), String> {
            self.state.stops.fetch_add(1, Ordering::SeqCst);
            self.state.live.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    #[derive(Default)]
    struct RetentionState {
        runs: AtomicUsize,
        failures: AtomicUsize,
        fail_next: AtomicBool,
        in_purge: AtomicBool,
        overlap: AtomicBool,
        last_reports: Mutex<Vec<DeleteReport>>,
    }

    struct FakeRetention {
        state: Arc<RetentionState>,
    }

    impl SchedulerRetention for FakeRetention {
        fn purge(&self, _now: Timestamp) -> Result<DeleteReport, String> {
            if self.state.in_purge.swap(true, Ordering::SeqCst) {
                self.state.overlap.store(true, Ordering::SeqCst);
            }
            self.state.runs.fetch_add(1, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(1));
            self.state.in_purge.store(false, Ordering::SeqCst);
            if self.state.fail_next.swap(false, Ordering::SeqCst) {
                self.state.failures.fetch_add(1, Ordering::SeqCst);
                return Err("synthetic retention failure".to_owned());
            }
            let report = DeleteReport {
                derived_items: 1,
                ..DeleteReport::default()
            };
            self.state
                .last_reports
                .lock()
                .expect("report log")
                .push(report.clone());
            Ok(report)
        }
    }

    fn fake_hooks(
        activity: Arc<ActivityState>,
        capture: Arc<CaptureState>,
        retention: Arc<RetentionState>,
    ) -> RuntimeSchedulerHooks {
        let activity_factory: ActivityFactory = Arc::new(move || {
            activity.creates.fetch_add(1, Ordering::SeqCst);
            activity.live.store(true, Ordering::SeqCst);
            Ok(Box::new(FakeActivity {
                state: activity.clone(),
            }) as Box<dyn SchedulerActivity>)
        });
        let capture_factory: CaptureFactory = Arc::new(move || {
            capture.creates.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeCapture {
                state: capture.clone(),
            }) as Box<dyn SchedulerCapture>)
        });
        RuntimeSchedulerHooks::new(
            activity_factory,
            capture_factory,
            Arc::new(FakeRetention { state: retention }),
            Arc::new(FixedContext),
        )
    }

    fn test_scheduler(
        config: RuntimeSchedulerConfig,
        clock: Arc<dyn Clock>,
        recording: Arc<RecordingController>,
        hooks: RuntimeSchedulerHooks,
    ) -> RuntimeScheduler {
        RuntimeScheduler::new(config, clock, recording, hooks).expect("scheduler")
    }

    #[test]
    fn rapid_repeated_start_and_stop_are_idempotent_and_release_tasks() {
        let clock = ManualClock::new(t0());
        let recording = Arc::new(RecordingController::with_clock(clock.clone()));
        let activity = Arc::new(ActivityState::default());
        let capture = Arc::new(CaptureState::default());
        let retention = Arc::new(RetentionState::default());
        let scheduler = test_scheduler(
            fast_config(Duration::from_secs(60), Duration::from_secs(3600)),
            clock.clone(),
            recording,
            fake_hooks(activity.clone(), capture.clone(), retention),
        );

        let first = scheduler.start().expect("first start");
        let second = scheduler.start().expect("second start");
        assert!(first.running && second.running);
        wait_until("activity and capture live", || {
            activity.live.load(Ordering::SeqCst) && capture.live.load(Ordering::SeqCst)
        });
        assert_eq!(activity.creates.load(Ordering::SeqCst), 1);
        assert_eq!(capture.creates.load(Ordering::SeqCst), 1);
        scheduler.stop().expect("first stop");
        scheduler.stop().expect("second stop");
        assert_eq!(activity.stops.load(Ordering::SeqCst), 1);
        assert_eq!(capture.stops.load(Ordering::SeqCst), 1);
        assert!(!activity.live.load(Ordering::SeqCst));
        assert!(!capture.live.load(Ordering::SeqCst));
        assert!(!scheduler.status().running);

        for _ in 0..5 {
            scheduler.start().expect("restart");
            wait_until("replacement tasks live", || {
                activity.live.load(Ordering::SeqCst) && capture.live.load(Ordering::SeqCst)
            });
            scheduler.stop().expect("restart stop");
        }
        assert_eq!(activity.creates.load(Ordering::SeqCst), 6);
        assert_eq!(capture.creates.load(Ordering::SeqCst), 6);
        assert_eq!(activity.stops.load(Ordering::SeqCst), 6);
        assert_eq!(capture.stops.load(Ordering::SeqCst), 6);
        let ticks = capture.ticks.load(Ordering::SeqCst);
        clock.advance(ChronoDuration::seconds(120));
        thread::sleep(Duration::from_millis(30));
        assert_eq!(capture.ticks.load(Ordering::SeqCst), ticks);
        assert!(scheduler.status().stopped_at.is_some());
    }

    #[test]
    fn pause_resume_uses_shared_state_without_overlapping_or_catching_up_ticks() {
        let clock = ManualClock::new(t0());
        let recording = Arc::new(RecordingController::with_clock(clock.clone()));
        let activity = Arc::new(ActivityState::default());
        let capture = Arc::new(CaptureState::default());
        let retention = Arc::new(RetentionState::default());
        let scheduler = test_scheduler(
            fast_config(Duration::from_secs(10), Duration::from_secs(3600)),
            clock.clone(),
            recording.clone(),
            fake_hooks(activity.clone(), capture.clone(), retention),
        );

        scheduler.start().expect("start");
        wait_until("initial active capture tick", || {
            capture.active_ticks.load(Ordering::SeqCst) >= 1 && activity.live.load(Ordering::SeqCst)
        });
        clock.advance(ChronoDuration::seconds(10));
        wait_until("second scheduled capture tick", || {
            capture.active_ticks.load(Ordering::SeqCst) >= 2
        });
        let active_before_pause = capture.active_ticks.load(Ordering::SeqCst);

        let paused = scheduler.pause().expect("pause");
        assert!(paused.paused);
        assert_eq!(paused.recording_state, RecordingState::Paused);
        assert!(activity.paused.load(Ordering::SeqCst));
        assert!(capture.paused_ticks.load(Ordering::SeqCst) >= 1);
        assert_eq!(
            capture.active_ticks.load(Ordering::SeqCst),
            active_before_pause
        );

        clock.advance(ChronoDuration::seconds(60));
        thread::sleep(Duration::from_millis(40));
        assert_eq!(
            capture.active_ticks.load(Ordering::SeqCst),
            active_before_pause
        );
        assert!(activity.paused.load(Ordering::SeqCst));

        let resumed = scheduler.resume().expect("resume");
        assert!(!resumed.paused);
        assert_eq!(resumed.recording_state, RecordingState::Active);
        assert!(!activity.paused.load(Ordering::SeqCst));
        wait_until("one immediate tick after resume", || {
            capture.active_ticks.load(Ordering::SeqCst) > active_before_pause
        });
        thread::sleep(Duration::from_millis(30));
        assert_eq!(
            capture.active_ticks.load(Ordering::SeqCst),
            active_before_pause + 1,
            "paused time must not cause catch-up ticks"
        );
        clock.advance(ChronoDuration::seconds(10));
        wait_until("next normal tick", || {
            capture.active_ticks.load(Ordering::SeqCst) >= active_before_pause + 2
        });
        scheduler.stop().expect("stop");
        assert!(!capture.overlap.load(Ordering::SeqCst));
        let pause_updates = activity.pause_updates.lock().expect("pause log").clone();
        assert!(pause_updates.ends_with(&[true, false]));
    }

    #[test]
    fn retention_keeps_running_while_capture_is_paused() {
        let clock = ManualClock::new(t0());
        let recording = Arc::new(RecordingController::with_clock(clock.clone()));
        let activity = Arc::new(ActivityState::default());
        let capture = Arc::new(CaptureState::default());
        let retention = Arc::new(RetentionState::default());
        let scheduler = test_scheduler(
            fast_config(Duration::from_secs(10), Duration::from_secs(20)),
            clock.clone(),
            recording,
            fake_hooks(activity, capture.clone(), retention.clone()),
        );
        scheduler.start().expect("start");
        wait_until("initial purge and tick", || {
            retention.runs.load(Ordering::SeqCst) >= 1
                && capture.active_ticks.load(Ordering::SeqCst) >= 1
        });
        scheduler.pause().expect("pause");
        let active_ticks = capture.active_ticks.load(Ordering::SeqCst);
        clock.advance(ChronoDuration::seconds(20));
        wait_until("purge during pause", || {
            retention.runs.load(Ordering::SeqCst) >= 2
        });
        assert_eq!(capture.active_ticks.load(Ordering::SeqCst), active_ticks);
        let status = scheduler.status();
        assert!(status.paused);
        assert_eq!(status.retention.failures, 0);
        assert!(!retention.overlap.load(Ordering::SeqCst));
        scheduler.stop().expect("stop");
    }

    #[test]
    fn external_recording_controller_changes_wake_and_pause_activity() {
        let clock = ManualClock::new(t0());
        let recording = Arc::new(RecordingController::with_clock(clock.clone()));
        let activity = Arc::new(ActivityState::default());
        let capture = Arc::new(CaptureState::default());
        let retention = Arc::new(RetentionState::default());
        let scheduler = test_scheduler(
            fast_config(Duration::from_secs(10), Duration::from_secs(3600)),
            clock,
            recording.clone(),
            fake_hooks(activity.clone(), capture, retention),
        );
        scheduler.start().expect("start");
        wait_until("activity live", || activity.live.load(Ordering::SeqCst));
        recording.pause_manual().expect("external pause");
        wait_until("collector paused by controller change", || {
            activity.paused.load(Ordering::SeqCst)
                && scheduler.status().paused
                && scheduler.status().recording_state == RecordingState::Paused
        });
        recording.resume_manual().expect("external resume");
        wait_until("collector resumed by controller change", || {
            !activity.paused.load(Ordering::SeqCst)
                && !scheduler.status().paused
                && scheduler.status().recording_state == RecordingState::Active
        });
        scheduler.stop().expect("stop");
    }

    #[test]
    fn consent_gate_controls_task_creation_and_survives_scheduler_restart() {
        let clock = ManualClock::new(t0());
        let recording = Arc::new(RecordingController::with_clock_and_capture_consent(
            clock.clone(),
            false,
        ));
        let activity = Arc::new(ActivityState::default());
        let capture = Arc::new(CaptureState::default());
        let retention = Arc::new(RetentionState::default());
        let scheduler = test_scheduler(
            fast_config(Duration::from_secs(10), Duration::from_secs(3600)),
            clock,
            recording.clone(),
            fake_hooks(activity.clone(), capture.clone(), retention),
        );

        let unconsented = scheduler.start().expect("start without consent");
        assert!(unconsented.running);
        assert_eq!(unconsented.recording_state, RecordingState::Paused);
        assert!(scheduler.resume().is_err(), "resume must not grant consent");
        assert_eq!(activity.creates.load(Ordering::SeqCst), 0);
        assert_eq!(capture.creates.load(Ordering::SeqCst), 0);
        assert_eq!(capture.ticks.load(Ordering::SeqCst), 0);
        assert!(!activity.live.load(Ordering::SeqCst));
        assert!(!capture.live.load(Ordering::SeqCst));

        recording
            .grant_capture_consent()
            .expect("explicit consent grant");
        wait_until("tasks created after explicit consent", || {
            activity.live.load(Ordering::SeqCst)
                && capture.live.load(Ordering::SeqCst)
                && capture.active_ticks.load(Ordering::SeqCst) >= 1
        });
        assert_eq!(activity.creates.load(Ordering::SeqCst), 1);
        assert_eq!(capture.creates.load(Ordering::SeqCst), 1);

        recording
            .revoke_capture_consent()
            .expect("explicit consent revoke");
        wait_until("tasks stopped after consent revoke", || {
            !activity.live.load(Ordering::SeqCst) && !capture.live.load(Ordering::SeqCst)
        });
        assert_eq!(activity.stops.load(Ordering::SeqCst), 1);
        assert_eq!(capture.stops.load(Ordering::SeqCst), 1);
        scheduler.stop().expect("stop after revoke");

        scheduler.start().expect("restart after revoke");
        assert_eq!(activity.creates.load(Ordering::SeqCst), 1);
        assert_eq!(capture.creates.load(Ordering::SeqCst), 1);
        assert!(!activity.live.load(Ordering::SeqCst));
        assert!(!capture.live.load(Ordering::SeqCst));
        scheduler.stop().expect("final stop");
    }

    #[test]
    fn task_errors_are_isolated_and_successful_jobs_continue_and_recover() {
        let clock = ManualClock::new(t0());
        let recording = Arc::new(RecordingController::with_clock(clock.clone()));
        let activity = Arc::new(ActivityState::default());
        let capture = Arc::new(CaptureState::default());
        capture.fail_ticks.store(true, Ordering::SeqCst);
        let retention = Arc::new(RetentionState::default());
        retention.fail_next.store(true, Ordering::SeqCst);
        let scheduler = test_scheduler(
            fast_config(Duration::from_secs(10), Duration::from_secs(10)),
            clock.clone(),
            recording,
            fake_hooks(activity.clone(), capture.clone(), retention.clone()),
        );

        scheduler.start().expect("start");
        wait_until("initial attempts", || {
            capture.ticks.load(Ordering::SeqCst) >= 1 && retention.runs.load(Ordering::SeqCst) >= 1
        });
        wait_until("activity remains live", || {
            activity.live.load(Ordering::SeqCst)
        });
        clock.advance(ChronoDuration::seconds(10));
        wait_until("retention recovers while capture still fails", || {
            retention.runs.load(Ordering::SeqCst) >= 2 && scheduler.status().capture.failures >= 2
        });
        let mid = scheduler.status();
        assert!(mid.running);
        assert!(mid.activity.live);
        assert!(mid.capture.failures >= 2);
        assert_eq!(mid.retention.failures, 1);
        assert!(mid.capture.last_error.as_deref().is_some_and(|error| {
            error.contains("synthetic capture failure") && !error.contains('\n')
        }));
        assert!(mid.retention.last_error.is_none());

        capture.fail_ticks.store(false, Ordering::SeqCst);
        clock.advance(ChronoDuration::seconds(10));
        wait_until("capture recovers", || {
            capture.ticks.load(Ordering::SeqCst) >= 3
                && scheduler.status().capture.last_error.is_none()
        });
        let recovered = scheduler.status();
        assert_eq!(recovered.retention.failures, 1);
        assert!(recovered.retention.runs >= 3);
        assert!(recovered.retention.live);
        assert_eq!(
            recovered.retention.last_error, None,
            "retention stays healthy after its one-time error"
        );
        scheduler.stop().expect("stop");
    }

    #[derive(Default)]
    struct ProviderState {
        starts: AtomicUsize,
        stops: AtomicUsize,
        listening: AtomicBool,
        sender: Mutex<Option<ProviderEventSender>>,
    }

    struct SyntheticProvider {
        state: Arc<ProviderState>,
    }

    impl ActivityProvider for SyntheticProvider {
        fn start(&mut self, events: ProviderEventSender) -> ActivityResult<()> {
            self.state.starts.fetch_add(1, Ordering::SeqCst);
            self.state.listening.store(true, Ordering::SeqCst);
            *self.state.sender.lock().expect("sender") = Some(events);
            Ok(())
        }

        fn poll(&mut self, now: Timestamp) -> ActivityResult<ProviderSample> {
            Ok(ProviderSample {
                foreground: None,
                last_input_at: Some(now),
                locked: Some(false),
            })
        }

        fn capture_workspace(&mut self, _now: Timestamp) -> ActivityResult<Option<WorkspaceState>> {
            Ok(None)
        }

        fn stop(&mut self) -> ActivityResult<()> {
            self.state.stops.fetch_add(1, Ordering::SeqCst);
            self.state.listening.store(false, Ordering::SeqCst);
            *self.state.sender.lock().expect("sender") = None;
            Ok(())
        }
    }

    struct CollectorActivity {
        collector: Option<ActivityCollector>,
    }

    impl SchedulerActivity for CollectorActivity {
        fn set_paused(&mut self, paused: bool) -> Result<(), String> {
            self.collector
                .as_ref()
                .expect("collector")
                .set_paused(paused)
                .map_err(|error| error.to_string())
        }

        fn stop(&mut self) -> Result<(), String> {
            let Some(collector) = self.collector.take() else {
                return Ok(());
            };
            collector.stop().map_err(|error| error.to_string())
        }
    }

    #[test]
    fn module_shutdown_unregisters_activity_listener_and_stops_capture() {
        let clock = ManualClock::new(t0());
        let recording = Arc::new(RecordingController::with_clock(clock.clone()));
        let provider_state = Arc::new(ProviderState::default());
        let capture = Arc::new(CaptureState::default());
        let retention = Arc::new(RetentionState::default());
        let activity_factory_state = provider_state.clone();
        let activity_clock = clock.clone();
        let sink = Arc::new(MemoryActivitySink::new());
        let markers = Arc::new(MemoryRunMarkerStore::new());
        let activity_factory: ActivityFactory = Arc::new(move || {
            let collector = ActivityCollector::start(
                CollectorConfig {
                    activity: ActivityConfig::default(),
                    poll_interval_ms: 10,
                },
                "synthetic-device",
                activity_clock.clone(),
                sink.clone(),
                markers.clone(),
                SyntheticProvider {
                    state: activity_factory_state.clone(),
                },
            )
            .map_err(|error| error.to_string())?;
            Ok(Box::new(CollectorActivity {
                collector: Some(collector),
            }) as Box<dyn SchedulerActivity>)
        });
        let capture_for_factory = capture.clone();
        let capture_factory: CaptureFactory = Arc::new(move || {
            capture_for_factory.creates.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeCapture {
                state: capture_for_factory.clone(),
            }) as Box<dyn SchedulerCapture>)
        });
        let hooks = RuntimeSchedulerHooks::new(
            activity_factory,
            capture_factory,
            Arc::new(FakeRetention { state: retention }),
            Arc::new(FixedContext),
        );
        let scheduler = test_scheduler(
            fast_config(Duration::from_secs(10), Duration::from_secs(3600)),
            clock.clone(),
            recording,
            hooks,
        );
        scheduler.start().expect("start");
        wait_until("activity provider listener and capture live", || {
            provider_state.listening.load(Ordering::SeqCst) && capture.live.load(Ordering::SeqCst)
        });
        let events = provider_state
            .sender
            .lock()
            .expect("sender")
            .as_ref()
            .cloned()
            .expect("provider event sender");

        let stopped = scheduler.stop().expect("stop");
        assert_eq!(provider_state.starts.load(Ordering::SeqCst), 1);
        assert_eq!(provider_state.stops.load(Ordering::SeqCst), 1);
        assert!(!provider_state.listening.load(Ordering::SeqCst));
        assert!(!events.send(ProviderEvent::ForegroundInvalidated));
        assert_eq!(capture.stops.load(Ordering::SeqCst), 1);
        assert!(!capture.live.load(Ordering::SeqCst));
        assert!(!stopped.running);
        assert!(!stopped.capture.live);
        assert_eq!(stopped.shutdown_reason.as_deref(), Some("stop_requested"));

        let ticks = capture.ticks.load(Ordering::SeqCst);
        clock.advance(ChronoDuration::seconds(60));
        thread::sleep(Duration::from_millis(30));
        assert_eq!(capture.ticks.load(Ordering::SeqCst), ticks);
        scheduler.stop().expect("second stop");
        assert_eq!(provider_state.stops.load(Ordering::SeqCst), 1);
        assert_eq!(capture.stops.load(Ordering::SeqCst), 1);
    }

    fn retention_scene(now: Timestamp) -> SyntheticScene {
        let observation = |id: &str, at: Timestamp, secret: &str| Observation {
            id: id.to_owned(),
            device_id: "synthetic-device".to_owned(),
            source: SourceRef::new(SourceKind::Browser, "synthetic-browser"),
            object_id: format!("object-{id}"),
            observed_at: at,
            recorded_at: at,
            capabilities: Capabilities::all_supported(),
            title: Some(format!("{secret} title")),
            app: Some("SyntheticBrowser".to_owned()),
            project: None,
            uri: Some(format!("https://synthetic.invalid/{id}")),
            searchable_text: Some(format!("{secret} body")),
            version: None,
            git: None,
            restore: None,
            payload: serde_json::Value::Null,
        };
        let evidence = |id: &str, at: Timestamp, blob_id: &str| VisualEvidence {
            id: id.to_owned(),
            device_id: "synthetic-device".to_owned(),
            display_id: "display-synthetic".to_owned(),
            captured_at: at,
            recorded_at: at,
            blob_id: blob_id.to_owned(),
            content_hash: format!("sha256:{id}"),
            width: 8,
            height: 8,
            mime_type: "image/png".to_owned(),
            duplicate_of: None,
            ocr_text: Some(format!("derived-{id}")),
            related_observation_ids: Vec::new(),
        };
        SyntheticScene {
            schema_version: 1,
            observations: vec![
                observation(
                    "obs-old",
                    now - ChronoDuration::days(31),
                    "OLD-RETENTION-SECRET",
                ),
                observation(
                    "obs-boundary30",
                    now - ChronoDuration::days(30),
                    "BOUNDARY30-SECRET",
                ),
                observation(
                    "obs-fresh",
                    now - ChronoDuration::hours(1),
                    "FRESH-RETENTION-SECRET",
                ),
                observation(
                    "obs-shared-old",
                    now - ChronoDuration::days(8),
                    "SHARED-OLD-SECRET",
                ),
                observation(
                    "obs-shared-fresh",
                    now - ChronoDuration::hours(1),
                    "SHARED-FRESH-SECRET",
                ),
                observation(
                    "obs-unique-old",
                    now - ChronoDuration::days(8),
                    "UNIQUE-OLD-SECRET",
                ),
                observation(
                    "obs-boundary7",
                    now - ChronoDuration::days(7),
                    "BOUNDARY7-SECRET",
                ),
                observation("obs-keep6", now - ChronoDuration::days(6), "KEEP6-SECRET"),
            ],
            snapshots: Vec::new(),
            visual_evidence: vec![
                evidence("ve-old", now - ChronoDuration::days(31), "blob-old"),
                evidence(
                    "ve-boundary30",
                    now - ChronoDuration::days(30),
                    "blob-boundary30",
                ),
                evidence("ve-fresh", now - ChronoDuration::hours(1), "blob-fresh"),
                evidence(
                    "ve-shared-old",
                    now - ChronoDuration::days(8),
                    "blob-shared",
                ),
                evidence(
                    "ve-shared-fresh",
                    now - ChronoDuration::hours(1),
                    "blob-shared",
                ),
                evidence(
                    "ve-unique-old",
                    now - ChronoDuration::days(8),
                    "blob-unique",
                ),
                evidence(
                    "ve-boundary7",
                    now - ChronoDuration::days(7),
                    "blob-boundary7",
                ),
                evidence("ve-keep6", now - ChronoDuration::days(6), "blob-keep6"),
            ],
            gaps: Vec::new(),
        }
    }

    #[test]
    fn scheduled_retention_reconciles_boundaries_custom_policy_shared_blobs_and_restart() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-retention-passphrase", true);
        let runtime = AppRuntime::open(config.clone()).expect("open runtime");
        let now = t0();
        let scene = retention_scene(now);
        runtime.store().import_scene(&scene).expect("import scene");
        for evidence in &scene.visual_evidence {
            runtime
                .store()
                .mark_ocr_eligible_for_test(&evidence.id)
                .expect("mark synthetic captured evidence OCR eligible");
            runtime
                .store()
                .ocr_write_text(&evidence.id, &format!("derived-{}", evidence.id))
                .expect("write synthetic derived OCR");
        }
        for blob_id in [
            "blob-old",
            "blob-old-thumb",
            "blob-boundary30",
            "blob-boundary30-thumb",
            "blob-fresh",
            "blob-fresh-thumb",
            "blob-shared",
            "blob-shared-thumb",
            "blob-unique",
            "blob-unique-thumb",
            "blob-boundary7",
            "blob-boundary7-thumb",
            "blob-keep6",
            "blob-keep6-thumb",
            "orphan-main",
            "orphan-main-thumb",
        ] {
            runtime
                .blobs()
                .put(blob_id, b"synthetic-bytes")
                .expect("put blob");
        }
        let store_trait: Arc<dyn ContextStore> = runtime.store();
        let clock = ManualClock::new(now);
        let lifecycle = Arc::new(
            LifecycleService::new(store_trait, Arc::new(NoopPendingTasks), clock.clone())
                .with_retention(RetentionPolicy { days: 30 })
                .expect("retention policy"),
        );
        let retention = Arc::new(StoreLifecycleRetention::new(
            runtime.store(),
            runtime.encrypted_blobs(),
            lifecycle.clone(),
        ));
        let recording = Arc::new(RecordingController::with_clock(clock.clone()));
        let activity = Arc::new(ActivityState::default());
        let capture = Arc::new(CaptureState::default());
        let activity_factory_state = activity.clone();
        let capture_factory_state = capture.clone();
        let hooks = RuntimeSchedulerHooks::new(
            Arc::new(move || {
                activity_factory_state
                    .creates
                    .fetch_add(1, Ordering::SeqCst);
                activity_factory_state.live.store(true, Ordering::SeqCst);
                Ok(Box::new(FakeActivity {
                    state: activity_factory_state.clone(),
                }) as Box<dyn SchedulerActivity>)
            }),
            Arc::new(move || {
                capture_factory_state.creates.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(FakeCapture {
                    state: capture_factory_state.clone(),
                }) as Box<dyn SchedulerCapture>)
            }),
            retention,
            Arc::new(FixedContext),
        );
        let scheduler = test_scheduler(
            fast_config(Duration::from_secs(10), Duration::from_secs(3600)),
            clock.clone(),
            recording,
            hooks,
        );
        scheduler.start().expect("start retention scheduler");
        wait_until("initial scheduled purge", || {
            scheduler.status().retention.runs >= 1 && scheduler.status().last_purge.is_some()
        });
        let report = scheduler.status().last_purge.expect("purge report");
        assert_eq!(report.observations, 2);
        assert_eq!(report.visual_evidence, 2);
        assert!(report.derived_items >= 4);
        assert_eq!(
            runtime.store().stats().expect("stats"),
            StoreStats {
                observations: 6,
                snapshots: 0,
                visual_evidence: 6,
                gaps: 0,
            }
        );
        for secret in ["OLD-RETENTION-SECRET", "BOUNDARY30-SECRET"] {
            let result = runtime
                .store()
                .search(&SearchQuery {
                    text: Some(secret.to_owned()),
                    ..SearchQuery::default()
                })
                .expect("search default boundary");
            assert!(result.observations.is_empty(), "{secret}");
            assert!(result.visual_evidence.is_empty(), "{secret}");
        }
        let fresh_search = runtime
            .store()
            .search(&SearchQuery {
                text: Some("FRESH-RETENTION-SECRET".to_owned()),
                ..SearchQuery::default()
            })
            .expect("search fresh");
        assert_eq!(fresh_search.observations.len(), 1);
        for missing in ["blob-old", "blob-boundary30", "orphan-main"] {
            assert!(
                !runtime.blobs().exists(missing).expect("exists"),
                "{missing}"
            );
            assert!(
                !runtime
                    .blobs()
                    .exists(&format!("{missing}-thumb"))
                    .expect("thumbnail exists"),
                "{missing}-thumb"
            );
        }
        let first_blob_ids = runtime.encrypted_blobs().list_ids().expect("list blobs");
        assert!(first_blob_ids.contains(&"blob-shared".to_owned()));
        assert!(first_blob_ids.contains(&"blob-shared-thumb".to_owned()));
        assert!(!first_blob_ids.contains(&"orphan-main".to_owned()));
        assert!(!first_blob_ids.contains(&"orphan-main-thumb".to_owned()));

        lifecycle
            .set_retention_days(7)
            .expect("set custom retention policy");
        clock.advance(ChronoDuration::hours(1));
        wait_until("custom scheduled purge", || {
            scheduler.status().retention.runs >= 2
        });
        assert_eq!(
            runtime.store().stats().expect("stats after custom purge"),
            StoreStats {
                observations: 3,
                snapshots: 0,
                visual_evidence: 3,
                gaps: 0,
            }
        );
        for secret in ["SHARED-OLD-SECRET", "UNIQUE-OLD-SECRET", "BOUNDARY7-SECRET"] {
            let result = runtime
                .store()
                .search(&SearchQuery {
                    text: Some(secret.to_owned()),
                    ..SearchQuery::default()
                })
                .expect("search custom boundary");
            assert!(result.observations.is_empty(), "{secret}");
            assert!(result.visual_evidence.is_empty(), "{secret}");
        }
        for kept in [
            "blob-fresh",
            "blob-fresh-thumb",
            "blob-shared",
            "blob-shared-thumb",
            "blob-keep6",
            "blob-keep6-thumb",
        ] {
            assert!(runtime.blobs().exists(kept).expect("exists"), "{kept}");
        }
        for removed in [
            "blob-unique",
            "blob-unique-thumb",
            "blob-boundary7",
            "blob-boundary7-thumb",
        ] {
            assert!(
                !runtime.blobs().exists(removed).expect("exists"),
                "{removed}"
            );
        }
        let expected_blob_ids = runtime.encrypted_blobs().list_ids().expect("list blobs");
        assert_eq!(
            expected_blob_ids,
            vec![
                "blob-fresh",
                "blob-fresh-thumb",
                "blob-keep6",
                "blob-keep6-thumb",
                "blob-shared",
                "blob-shared-thumb",
            ]
        );
        let connection = rusqlite::Connection::open(runtime.store().path()).expect("sqlite");
        let rows: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM encrypted_context_records",
                [],
                |row| row.get(0),
            )
            .expect("row count");
        assert_eq!(rows, 6);
        drop(connection);
        scheduler.stop().expect("stop");
        drop(scheduler);
        drop(runtime);

        let restarted = AppRuntime::open(config).expect("restart runtime");
        assert_eq!(
            restarted.store().stats().expect("restart stats"),
            StoreStats {
                observations: 3,
                snapshots: 0,
                visual_evidence: 3,
                gaps: 0,
            }
        );
        assert_eq!(
            restarted
                .encrypted_blobs()
                .list_ids()
                .expect("restart blobs"),
            expected_blob_ids
        );
        let restarted_search = restarted
            .store()
            .search(&SearchQuery {
                text: Some("KEEP6-SECRET".to_owned()),
                ..SearchQuery::default()
            })
            .expect("search after restart");
        assert_eq!(restarted_search.observations.len(), 1);
        assert_eq!(restarted_search.observations[0].observation.id, "obs-keep6");
        let deleted = restarted
            .store()
            .search(&SearchQuery {
                text: Some("UNIQUE-OLD-SECRET".to_owned()),
                ..SearchQuery::default()
            })
            .expect("search deleted after restart");
        assert!(deleted.observations.is_empty());
        assert!(deleted.visual_evidence.is_empty());
        drop(restarted);
    }

    #[test]
    fn scheduler_signal_evaluator_degrades_and_recovers_without_reenabling_user_disabled_module() {
        use thendock_privacy::{PassphraseConfig, PassphraseKeyProvider, RecordingController};
        use thendock_resource::{ResourcePolicy, ResourceSignals};

        struct MutableClock(Mutex<Timestamp>);
        impl MutableClock {
            fn set(&self, at: Timestamp) {
                *self.0.lock().unwrap() = at;
            }
        }
        impl Clock for MutableClock {
            fn now(&self) -> Timestamp {
                *self.0.lock().unwrap()
            }
        }
        struct StubActivity;
        impl SchedulerActivity for StubActivity {
            fn set_paused(&mut self, _paused: bool) -> Result<(), String> {
                Ok(())
            }
            fn stop(&mut self) -> Result<(), String> {
                Ok(())
            }
        }
        struct StubCapture(Arc<Mutex<Vec<bool>>>);
        impl SchedulerCapture for StubCapture {
            fn start(&mut self) -> Result<(), String> {
                Ok(())
            }
            fn tick(&mut self, _context: &CaptureContext) -> Result<CaptureOutcome, String> {
                Ok(CaptureOutcome {
                    sampled_at: t0(),
                    events: Vec::new(),
                    gap_ids_touched: Vec::new(),
                })
            }
            fn set_compression_enabled(&mut self, enabled: bool) {
                self.0.lock().unwrap().push(enabled);
            }
            fn stop(&mut self) -> Result<(), String> {
                Ok(())
            }
        }
        struct StubRetention;
        impl SchedulerRetention for StubRetention {
            fn purge(&self, _now: Timestamp) -> Result<DeleteReport, String> {
                Ok(DeleteReport::default())
            }
        }
        struct StubContext;
        impl CaptureContextProvider for StubContext {
            fn context(&self, state: RecordingState) -> Result<CaptureContext, String> {
                Ok(CaptureContext {
                    recording_state: state,
                    ..CaptureContext::default()
                })
            }
        }

        let temp = tempfile::tempdir().expect("temp dir");
        let keys = PassphraseKeyProvider::create_with_config(
            "synthetic-scheduler-signal-passphrase",
            PassphraseConfig::fast_for_tests(),
        )
        .expect("create key");
        keys.unlock("synthetic-scheduler-signal-passphrase")
            .expect("unlock key");
        let clock = Arc::new(MutableClock(Mutex::new(t0())));
        let modules = Arc::new(crate::modules::ModuleController::new(
            temp.path().join("policy"),
            Arc::new(keys),
            clock.clone(),
            ResourcePolicy::balanced(),
        ));
        // User explicitly disables Indexing; Compression stays user-enabled.
        modules
            .set_enabled(ResourceModule::Indexing, false)
            .expect("disable indexing");
        let next_signal = Arc::new(Mutex::new(ResourceSignals::healthy(t0(), u64::MAX)));
        let signal_ref = next_signal.clone();
        let last_eval_at = Arc::new(Mutex::new(None));
        let last_eval_at_ref = last_eval_at.clone();
        let modules_ref = modules.clone();
        let compression_calls = Arc::new(Mutex::new(Vec::new()));
        let compression_calls_ref = compression_calls.clone();
        let recording = Arc::new(RecordingController::with_clock_and_capture_consent(
            clock.clone(),
            true,
        ));
        let scheduler = RuntimeScheduler::new(
            RuntimeSchedulerConfig {
                capture_tick_interval: Duration::from_secs(60),
                retention_purge_interval: Duration::from_secs(3600),
                activity_retry_interval: Duration::from_millis(50),
                supervisor_poll_interval: Duration::from_millis(10),
                resource_signal_poll_interval: Duration::from_millis(10),
                agent_sync_interval: Duration::from_secs(300),
            },
            clock.clone(),
            recording,
            RuntimeSchedulerHooks::new(
                Arc::new(|| Ok(Box::new(StubActivity) as Box<dyn SchedulerActivity>)),
                Arc::new(move || {
                    Ok(Box::new(StubCapture(compression_calls_ref.clone()))
                        as Box<dyn SchedulerCapture>)
                }),
                Arc::new(StubRetention),
                Arc::new(StubContext),
            )
            .with_module_source(modules.clone())
            .with_resource_signal_evaluator(Arc::new(move |_now| {
                let sample = signal_ref.lock().unwrap().clone();
                let snapshot = modules_ref.evaluate_resource_signals(&sample);
                *last_eval_at_ref.lock().unwrap() = Some(sample.at);
                snapshot
            })),
        )
        .expect("build scheduler");

        scheduler.start().expect("start scheduler");
        let wait_until = |pred: &dyn Fn(&ModuleStateSnapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Some(state) = scheduler.status().module_state.as_ref() {
                    if pred(state) {
                        return state.clone();
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for module state"
                );
                thread::sleep(Duration::from_millis(15));
            }
        };

        // Initial healthy state: Compression allowed, Indexing user-disabled.
        let initial = wait_until(&|state| {
            state
                .effective_modules
                .contains(&ResourceModule::Compression)
                && !state.effective_modules.contains(&ResourceModule::Indexing)
        });
        assert_eq!(initial.capture_interval_multiplier(), 1.0);

        // Battery + high load + gaming: Compression deferred, interval scaled up.
        let t1 = t0() + ChronoDuration::seconds(1);
        clock.set(t1);
        let mut degraded_sig = ResourceSignals::healthy(t1, u64::MAX);
        degraded_sig.on_battery = true;
        degraded_sig.cpu_load_pct = 90.0;
        degraded_sig.gaming = true;
        *next_signal.lock().unwrap() = degraded_sig;
        let degraded = wait_until(&|state| {
            !state
                .effective_modules
                .contains(&ResourceModule::Compression)
                && state.capture_interval_multiplier() >= 4.0
        });
        assert!(!degraded
            .effective_modules
            .contains(&ResourceModule::Indexing));

        // Presentation + low disk: ScreenCapture itself is suspended.
        let t2 = t0() + ChronoDuration::seconds(2);
        clock.set(t2);
        let mut suspended_sig = ResourceSignals::healthy(t2, 1024);
        suspended_sig.presentation = true;
        *next_signal.lock().unwrap() = suspended_sig;
        let suspended = wait_until(&|state| {
            !state
                .effective_modules
                .contains(&ResourceModule::ScreenCapture)
        });
        assert!(!suspended
            .effective_modules
            .contains(&ResourceModule::Indexing));

        // Full healthy recovery past 60s hold: wait until the evaluator observes
        // `t_recover_start`, then advance past the 60s hold and confirm
        // Compression & ScreenCapture recover while user-disabled Indexing stays off.
        let t_recover_start = t0() + ChronoDuration::seconds(3);
        clock.set(t_recover_start);
        *next_signal.lock().unwrap() = ResourceSignals::healthy(t_recover_start, u64::MAX);
        let recover_deadline = Instant::now() + Duration::from_secs(3);
        while *last_eval_at.lock().unwrap() != Some(t_recover_start) {
            assert!(
                Instant::now() < recover_deadline,
                "timed out waiting for t_recover_start evaluation"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let t_recovered = t0() + ChronoDuration::seconds(70);
        clock.set(t_recovered);
        *next_signal.lock().unwrap() = ResourceSignals::healthy(t_recovered, u64::MAX);
        let recovered = wait_until(&|state| {
            state
                .effective_modules
                .contains(&ResourceModule::ScreenCapture)
                && state
                    .effective_modules
                    .contains(&ResourceModule::Compression)
        });
        assert_eq!(recovered.capture_interval_multiplier(), 1.0);
        assert!(!recovered
            .configured_modules
            .contains(&ResourceModule::Indexing));
        assert!(!recovered
            .effective_modules
            .contains(&ResourceModule::Indexing));
        assert!(!recovered.availability(ResourceModule::Indexing).allowed);

        scheduler.stop().expect("stop scheduler");
        let calls = compression_calls.lock().unwrap();
        assert!(calls.contains(&true));
        assert!(calls.contains(&false));
    }

    #[test]
    fn scheduler_agent_sync_imports_incrementally_and_respects_pause_and_module_disable() {
        use std::sync::atomic::AtomicUsize;
        use thendock_privacy::{PassphraseConfig, PassphraseKeyProvider, RecordingController};
        use thendock_resource::ResourcePolicy;

        struct StubActivity;
        impl SchedulerActivity for StubActivity {
            fn set_paused(&mut self, _paused: bool) -> Result<(), String> {
                Ok(())
            }
            fn stop(&mut self) -> Result<(), String> {
                Ok(())
            }
        }
        struct StubCapture;
        impl SchedulerCapture for StubCapture {
            fn start(&mut self) -> Result<(), String> {
                Ok(())
            }
            fn tick(&mut self, _context: &CaptureContext) -> Result<CaptureOutcome, String> {
                Ok(CaptureOutcome {
                    sampled_at: t0(),
                    events: Vec::new(),
                    gap_ids_touched: Vec::new(),
                })
            }
            fn stop(&mut self) -> Result<(), String> {
                Ok(())
            }
        }
        struct StubRetention;
        impl SchedulerRetention for StubRetention {
            fn purge(&self, _now: Timestamp) -> Result<DeleteReport, String> {
                Ok(DeleteReport::default())
            }
        }
        struct StubContext;
        impl CaptureContextProvider for StubContext {
            fn context(&self, state: RecordingState) -> Result<CaptureContext, String> {
                Ok(CaptureContext {
                    recording_state: state,
                    ..CaptureContext::default()
                })
            }
        }
        struct CountingAgentSync(AtomicUsize);
        impl SchedulerAgentSync for CountingAgentSync {
            fn sync(&self, now: Timestamp) -> Result<AgentSyncSummary, String> {
                let run = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(AgentSyncSummary {
                    configured_sources: 1,
                    synced_sources: 1,
                    observations_inserted: usize::from(run == 0),
                    duplicates_skipped: usize::from(run > 0),
                    synced_at: Some(now),
                })
            }
        }

        let temp = tempfile::tempdir().expect("temp dir");
        let keys = PassphraseKeyProvider::create_with_config(
            "synthetic-agent-sync-passphrase",
            PassphraseConfig::fast_for_tests(),
        )
        .expect("create key");
        keys.unlock("synthetic-agent-sync-passphrase")
            .expect("unlock key");
        let clock = ManualClock::new(t0());
        let modules = Arc::new(crate::modules::ModuleController::new(
            temp.path().join("policy"),
            Arc::new(keys),
            clock.clone(),
            ResourcePolicy::balanced(),
        ));
        let recording = Arc::new(RecordingController::with_clock_and_capture_consent(
            clock.clone(),
            true,
        ));
        let sync = Arc::new(CountingAgentSync(AtomicUsize::new(0)));
        let scheduler = RuntimeScheduler::new(
            RuntimeSchedulerConfig {
                capture_tick_interval: Duration::from_secs(60),
                retention_purge_interval: Duration::from_secs(3600),
                activity_retry_interval: Duration::from_millis(50),
                supervisor_poll_interval: Duration::from_millis(10),
                resource_signal_poll_interval: Duration::from_secs(60),
                agent_sync_interval: Duration::from_secs(30),
            },
            clock.clone(),
            recording.clone(),
            RuntimeSchedulerHooks::new(
                Arc::new(|| Ok(Box::new(StubActivity) as Box<dyn SchedulerActivity>)),
                Arc::new(|| Ok(Box::new(StubCapture) as Box<dyn SchedulerCapture>)),
                Arc::new(StubRetention),
                Arc::new(StubContext),
            )
            .with_module_source(modules.clone())
            .with_agent_sync(sync.clone()),
        )
        .expect("build scheduler");

        scheduler.start().expect("start scheduler");
        wait_until("initial agent sync", || {
            scheduler.status().agent_sync.runs >= 1
        });
        assert_eq!(
            scheduler
                .status()
                .last_agent_sync
                .as_ref()
                .map(|s| s.observations_inserted),
            Some(1)
        );
        assert!(scheduler.status().agent_sync.live);

        // Repeat tick after interval skips duplicate cleanly.
        clock.advance(ChronoDuration::seconds(31));
        wait_until("second agent sync", || {
            scheduler.status().agent_sync.runs >= 2
        });
        assert_eq!(
            scheduler
                .status()
                .last_agent_sync
                .as_ref()
                .map(|s| s.duplicates_skipped),
            Some(1)
        );

        // Disabling AgentAdapters halts sync immediately.
        modules
            .set_enabled(ResourceModule::AgentAdapters, false)
            .expect("disable agent adapters");
        wait_until("agent sync stopped by module", || {
            !scheduler.status().agent_sync.live
        });
        let runs_when_disabled = sync.0.load(std::sync::atomic::Ordering::SeqCst);
        clock.advance(ChronoDuration::seconds(60));
        thread::sleep(Duration::from_millis(40));
        assert_eq!(
            sync.0.load(std::sync::atomic::Ordering::SeqCst),
            runs_when_disabled
        );

        // Re-enabling module while paused must still not sync.
        recording.pause_manual().expect("pause");
        modules
            .set_enabled(ResourceModule::AgentAdapters, true)
            .expect("reenable agent adapters");
        clock.advance(ChronoDuration::seconds(60));
        thread::sleep(Duration::from_millis(40));
        assert!(!scheduler.status().agent_sync.live);
        assert_eq!(
            sync.0.load(std::sync::atomic::Ordering::SeqCst),
            runs_when_disabled
        );

        scheduler.stop().expect("stop scheduler");
    }
}
