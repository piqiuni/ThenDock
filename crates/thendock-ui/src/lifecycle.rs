use std::{
    future::Future,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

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

#[derive(Debug)]
pub struct TrayRuntime {
    running: AtomicBool,
    paused: AtomicBool,
    active_devices: AtomicUsize,
}

impl TrayRuntime {
    pub fn new() -> Self {
        Self {
            running: AtomicBool::new(true),
            paused: AtomicBool::new(false),
            active_devices: AtomicUsize::new(1),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        if self.running.load(Ordering::SeqCst) {
            self.paused.store(paused, Ordering::SeqCst);
        }
    }

    pub fn status(&self) -> TrayStatus {
        TrayStatus {
            running: self.running.load(Ordering::SeqCst),
            paused: self.paused.load(Ordering::SeqCst),
            active_devices: self.active_devices.load(Ordering::SeqCst),
        }
    }
}

impl Default for TrayRuntime {
    fn default() -> Self {
        Self::new()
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
