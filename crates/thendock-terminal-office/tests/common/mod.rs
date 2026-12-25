#![allow(dead_code)]

use std::path::PathBuf;

use chrono::{TimeZone, Utc};
use thendock_core::Timestamp;

pub fn ts() -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0)
        .single()
        .expect("valid synthetic timestamp")
}

pub fn workspace_dir(name: &str) -> PathBuf {
    PathBuf::from(format!(r"C:\Synthetic\ThenDock\Workspaces\{name}"))
}

pub fn document_path(name: &str) -> PathBuf {
    PathBuf::from(format!(r"C:\Synthetic\ThenDock\Documents\{name}"))
}
