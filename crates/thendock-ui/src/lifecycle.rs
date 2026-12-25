use std::{
    future::Future,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
};

use serde::{Deserialize, Serialize};
use thendock_core::{CoreError, CoreResult};
use tokio::sync::watch;

/// Bridge used by the production UI to pause and resume the same recording
/// lifecycle owned by the application runtime.
pub trait TrayControl: Send + Sync {
    fn paused(&self) -> CoreResult<bool>;
    fn set_paused(&self, paused: bool) -> CoreResult<()>;

    fn pause_for(&self, _duration: std::time::Duration) -> CoreResult<()> {
        Err(CoreError::Unavailable(
            "timed_pause_control_unavailable".into(),
        ))
    }

    /// Existing pause-only controls remain valid and represent an already
    /// consented process. Production controls override all three methods.
    fn consent(&self) -> CoreResult<RecordingConsentState> {
        Ok(RecordingConsentState::Granted)
    }

    fn grant_consent(&self) -> CoreResult<RecordingConsentState> {
        Err(CoreError::Unavailable(
            "recording_consent_control_unavailable".into(),
        ))
    }

    fn decline_consent(&self) -> CoreResult<RecordingConsentState> {
        Err(CoreError::Unavailable(
            "recording_consent_control_unavailable".into(),
        ))
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecordingConsentState {
    #[default]
    Undecided,
    Granted,
    Denied,
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    Light,
    Dark,
    #[default]
    System,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedTheme {
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WindowClosePolicy {
    #[default]
    StopServer,
    KeepServerRunning,
}

impl ThemePreference {
    pub fn resolve(self, system_dark: bool) -> ResolvedTheme {
        match self {
            Self::Light => ResolvedTheme::Light,
            Self::Dark => ResolvedTheme::Dark,
            Self::System if system_dark => ResolvedTheme::Dark,
            Self::System => ResolvedTheme::Light,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrayStatus {
    pub running: bool,
    pub paused: bool,
    pub active_devices: usize,
    #[serde(default)]
    pub consent: RecordingConsentState,
}

pub struct TrayRuntime {
    running: AtomicBool,
    paused: AtomicBool,
    active_devices: AtomicUsize,
    control: Option<Arc<dyn TrayControl>>,
}

impl TrayRuntime {
    pub fn new() -> Self {
        Self {
            running: AtomicBool::new(true),
            paused: AtomicBool::new(false),
            active_devices: AtomicUsize::new(1),
            control: None,
        }
    }

    pub fn with_control(control: Arc<dyn TrayControl>) -> Self {
        let paused = control.paused().unwrap_or(false);
        Self {
            running: AtomicBool::new(true),
            paused: AtomicBool::new(paused),
            active_devices: AtomicUsize::new(1),
            control: Some(control),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        let _ = self.try_set_paused(paused);
    }

    pub fn try_set_paused(&self, paused: bool) -> CoreResult<()> {
        if !self.running.load(Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(control) = &self.control {
            control.set_paused(paused)?;
        }
        self.paused.store(paused, Ordering::SeqCst);
        Ok(())
    }

    pub fn try_grant_consent(&self) -> CoreResult<()> {
        self.control
            .as_ref()
            .ok_or_else(|| CoreError::Unavailable("recording_consent_control_unavailable".into()))?
            .grant_consent()
            .map(|_| ())
    }

    pub fn try_decline_consent(&self) -> CoreResult<()> {
        self.control
            .as_ref()
            .ok_or_else(|| CoreError::Unavailable("recording_consent_control_unavailable".into()))?
            .decline_consent()
            .map(|_| ())
    }

    pub fn status(&self) -> TrayStatus {
        let (paused, consent) = match &self.control {
            Some(control) => (
                control.paused().unwrap_or(true),
                control.consent().unwrap_or(RecordingConsentState::Unknown),
            ),
            None => (
                self.paused.load(Ordering::SeqCst),
                RecordingConsentState::Granted,
            ),
        };
        TrayStatus {
            running: self.running.load(Ordering::SeqCst),
            paused,
            active_devices: self.active_devices.load(Ordering::SeqCst),
            consent,
        }
    }
}

impl Default for TrayRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for TrayRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TrayRuntime")
            .field("status", &self.status())
            .finish()
    }
}

#[derive(Debug)]
pub struct UiLifecycle {
    tray: Arc<TrayRuntime>,
    shutdown: watch::Sender<bool>,
    closed: AtomicBool,
    window_close_policy: WindowClosePolicy,
}

impl UiLifecycle {
    pub fn new(tray: Arc<TrayRuntime>) -> Self {
        Self::with_window_close_policy(tray, WindowClosePolicy::StopServer)
    }

    fn with_window_close_policy(
        tray: Arc<TrayRuntime>,
        window_close_policy: WindowClosePolicy,
    ) -> Self {
        let (shutdown, _) = watch::channel(false);
        Self {
            tray,
            shutdown,
            closed: AtomicBool::new(false),
            window_close_policy,
        }
    }

    pub fn with_control(control: Arc<dyn TrayControl>) -> Self {
        Self::new(Arc::new(TrayRuntime::with_control(control)))
    }

    pub fn with_control_and_window_close_policy(
        control: Arc<dyn TrayControl>,
        window_close_policy: WindowClosePolicy,
    ) -> Self {
        Self::with_window_close_policy(
            Arc::new(TrayRuntime::with_control(control)),
            window_close_policy,
        )
    }

    pub fn tray(&self) -> Arc<TrayRuntime> {
        Arc::clone(&self.tray)
    }

    pub fn request_close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.shutdown.send(true);
        }
    }

    /// In detached mode the HTTP server and background controller remain alive
    /// until the host requests shutdown.
    pub fn window_close_stops_server(&self) -> bool {
        self.window_close_policy == WindowClosePolicy::StopServer
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn shutdown_signal(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut receiver = self.shutdown.subscribe();
        async move {
            if *receiver.borrow() {
                return;
            }
            while receiver.changed().await.is_ok() {
                if *receiver.borrow() {
                    return;
                }
            }
        }
    }
}
