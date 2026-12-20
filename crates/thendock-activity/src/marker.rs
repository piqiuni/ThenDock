use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use thendock_core::{GapReason, Timestamp};

use crate::{ActivityError, ActivityResult, WindowInfo};

const MARKER_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    Running,
    Clean,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenActivityCheckpoint {
    pub segment_id: String,
    pub start: Timestamp,
    pub window: WindowInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenGapCheckpoint {
    pub gap_id: String,
    pub start: Timestamp,
    pub reason: GapReason,
    pub detail: Option<String>,
}

/// Durable proof of either a running session or a clean shutdown.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunMarker {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub device_id: String,
    pub state: LifecycleState,
    pub started_at: Timestamp,
    pub last_heartbeat: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_activity: Option<OpenActivityCheckpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_gap: Option<OpenGapCheckpoint>,
}

impl RunMarker {
    pub fn running(
        device_id: impl Into<String>,
        started_at: Timestamp,
        last_heartbeat: Timestamp,
        open_activity: Option<OpenActivityCheckpoint>,
        open_gap: Option<OpenGapCheckpoint>,
    ) -> Self {
        Self {
            schema_version: MARKER_SCHEMA_VERSION,
            device_id: device_id.into(),
            state: LifecycleState::Running,
            started_at,
            last_heartbeat,
            stopped_at: None,
            open_activity,
            open_gap,
        }
    }
}

pub trait RunMarkerStore: Send + Sync {
    fn read_marker(&self) -> ActivityResult<Option<RunMarker>>;
    fn write_marker(&self, marker: &RunMarker) -> ActivityResult<()>;
    fn clear_marker(&self) -> ActivityResult<()>;
}

#[derive(Debug, Clone, Default)]
pub struct MemoryRunMarkerStore {
    marker: Arc<Mutex<Option<RunMarker>>>,
}

impl MemoryRunMarkerStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn marker(&self) -> Option<RunMarker> {
        self.marker
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

impl RunMarkerStore for MemoryRunMarkerStore {
    fn read_marker(&self) -> ActivityResult<Option<RunMarker>> {
        Ok(self.marker())
    }

    fn write_marker(&self, marker: &RunMarker) -> ActivityResult<()> {
        *self
            .marker
            .lock()
            .map_err(|_| ActivityError::MarkerIo("marker lock poisoned".to_owned()))? =
            Some(marker.clone());
        Ok(())
    }

    fn clear_marker(&self) -> ActivityResult<()> {
        *self
            .marker
            .lock()
            .map_err(|_| ActivityError::MarkerIo("marker lock poisoned".to_owned()))? = None;
        Ok(())
    }
}

/// Small JSON file marker. Writes use a temporary file and rename so a crash
/// during checkpointing leaves the prior complete marker in place.
#[derive(Debug, Clone)]
pub struct FileRunMarkerStore {
    path: PathBuf,
}

impl FileRunMarkerStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl RunMarkerStore for FileRunMarkerStore {
    fn read_marker(&self) -> ActivityResult<Option<RunMarker>> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(ActivityError::marker(error)),
        };
        let marker: RunMarker = serde_json::from_slice(&bytes)
            .map_err(|error| ActivityError::InvalidMarker(error.to_string()))?;
        if marker.schema_version != MARKER_SCHEMA_VERSION {
            return Err(ActivityError::InvalidMarker(format!(
                "unsupported marker schema version {}",
                marker.schema_version
            )));
        }
        Ok(Some(marker))
    }

    fn write_marker(&self, marker: &RunMarker) -> ActivityResult<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(ActivityError::marker)?;
        }
        let bytes = serde_json::to_vec(marker).map_err(ActivityError::marker)?;
        let tmp_path = self
            .path
            .with_extension(format!("tmp-{}", std::process::id()));
        {
            use std::io::Write;
            let mut file = fs::File::create(&tmp_path).map_err(ActivityError::marker)?;
            file.write_all(&bytes).map_err(ActivityError::marker)?;
            file.sync_all().map_err(ActivityError::marker)?;
        }
        if let Err(error) = fs::rename(&tmp_path, &self.path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(ActivityError::marker(error));
        }
        Ok(())
    }

    fn clear_marker(&self) -> ActivityResult<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(ActivityError::marker(error)),
        }
    }
}

fn default_schema_version() -> u32 {
    MARKER_SCHEMA_VERSION
}
