use std::{
    future::Future,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
};

use serde::{Deserialize, Serialize};
use thendock_core::CoreResult;
use tokio::sync::watch;

/// Bridge used by the production UI to pause and resume the same recording
/// lifecycle owned by the application runtime.
pub trait TrayControl: Send + Sync {
    fn paused(&self) -> CoreResult<bool>;
    fn set_paused(&self, paused: bool) -> CoreResult<()>;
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

    pub fn status(&self) -> TrayStatus {
        let paused = self
            .control
            .as_ref()
            .and_then(|control| control.paused().ok())
            .unwrap_or_else(|| self.paused.load(Ordering::SeqCst));
        TrayStatus {
            running: self.running.load(Ordering::SeqCst),
            paused,
            active_devices: self.active_devices.load(Ordering::SeqCst),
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
}

impl UiLifecycle {
    pub fn new(tray: Arc<TrayRuntime>) -> Self {
        let (shutdown, _) = watch::channel(false);
        Self {
            tray,
            shutdown,
            closed: AtomicBool::new(false),
        }
    }

    pub fn with_control(control: Arc<dyn TrayControl>) -> Self {
        Self::new(Arc::new(TrayRuntime::with_control(control)))
    }

    pub fn tray(&self) -> Arc<TrayRuntime> {
        Arc::clone(&self.tray)
    }

    pub fn request_close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.shutdown.send(true);
        }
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
