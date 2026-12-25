//! Production composition root for ThenDock Beta.
//!
//! This crate owns the real encrypted persistence, privacy lifecycle, blob
//! store, adapter assembly and shared application service used by the
//! `thendock`, `thendock-cli` and `thendock-mcp` binaries.

pub mod adapters;
mod autostart;
pub mod backup;
mod capture;
pub mod cli;
pub mod config;
mod diagnostic_browser;
pub mod doctor;
mod dpi;
pub mod encrypted_store;
pub mod export;
pub mod grants;
mod keyring;
pub mod modules;
mod ocr;
#[cfg(windows)]
mod process_job;
pub mod quick_search;
pub mod runtime;
mod runtime_support;
pub mod scheduler;
mod storage_budget;
mod system_signals;
mod tray;
mod ui_host;
mod ui_preferences;

pub use config::{AppConfig, KeySource};
pub use doctor::DoctorReport;
pub use encrypted_store::EncryptedSqliteContextStore;
pub use grants::{EncryptedRunMarkerStore, PersistentGrantStore};
pub use runtime::{AppRuntime, UiRunOptions};
pub use scheduler::{
    ActivityFactory, CaptureContextProvider, CaptureFactory, ConsentSource, RuntimeScheduler,
    RuntimeSchedulerConfig, RuntimeSchedulerError, RuntimeSchedulerHooks, RuntimeSchedulerStatus,
    RuntimeTaskStatus, SchedulerActivity, SchedulerCapture, SchedulerCaptureSummary,
    SchedulerRetention,
};
