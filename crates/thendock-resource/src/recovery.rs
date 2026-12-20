use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thendock_core::{Gap, GapReason};

use crate::{ResourceError, ResourceResult};

pub const RUN_MARKER_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunMarkerState {
    pub schema_version: u32,
    pub run_id: String,
    pub started_at: DateTime<Utc>,
    pub last_heartbeat: DateTime<Utc>,
    pub clean_shutdown: bool,
}

#[derive(Debug)]
pub struct RunMarker {
    path: PathBuf,
    state: RunMarkerState,
}

#[derive(Debug)]
pub struct RecoveryOutcome {
    pub marker: RunMarker,
    pub crash_gap: Option<Gap>,
}

impl RunMarker {
    pub fn begin(
        path: impl AsRef<Path>,
        run_id: impl Into<String>,
        started_at: DateTime<Utc>,
    ) -> ResourceResult<Self> {
        let path = path.as_ref().to_path_buf();
        let run_id = valid_run_id(run_id.into())?;
        if path.exists() {
            return Err(ResourceError::InvalidState(
                "run marker already exists; call open_or_recover".to_owned(),
            ));
        }
        let state = RunMarkerState {
            schema_version: RUN_MARKER_SCHEMA_VERSION,
            run_id,
            started_at,
            last_heartbeat: started_at,
            clean_shutdown: false,
        };
        write_marker(&path, &state)?;
        Ok(Self { path, state })
    }

    pub fn open_or_recover(
        path: impl AsRef<Path>,
        run_id: impl Into<String>,
        started_at: DateTime<Utc>,
    ) -> ResourceResult<RecoveryOutcome> {
        let path = path.as_ref().to_path_buf();
        let run_id = valid_run_id(run_id.into())?;
        let previous = if path.exists() {
            Some(read_marker(&path)?)
        } else {
            None
        };
        let crash_gap = previous.as_ref().and_then(|old| {
            if old.clean_shutdown {
                None
            } else {
                let gap_end = started_at.max(old.last_heartbeat);
                Some(Gap {
                    id: format!(
                        "crash-{}-{}",
                        old.last_heartbeat.timestamp_millis(),
                        gap_end.timestamp_millis()
                    ),
                    device_id: None,
                    start: old.last_heartbeat,
                    end: gap_end,
                    reason: GapReason::Crash,
                    detail: Some("unclean shutdown detected from run marker".to_owned()),
                })
            }
        });
        let state = RunMarkerState {
            schema_version: RUN_MARKER_SCHEMA_VERSION,
            run_id,
            started_at,
            last_heartbeat: started_at,
            clean_shutdown: false,
        };
        write_marker(&path, &state)?;
        Ok(RecoveryOutcome {
            marker: Self { path, state },
            crash_gap,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn state(&self) -> &RunMarkerState {
        &self.state
    }

    pub fn heartbeat(&mut self, now: DateTime<Utc>) -> ResourceResult<()> {
        if now < self.state.last_heartbeat {
            return Err(ResourceError::InvalidInput(
                "heartbeat cannot move backwards".to_owned(),
            ));
        }
        self.state.last_heartbeat = now;
        self.state.clean_shutdown = false;
        write_marker(&self.path, &self.state)
    }

    pub fn finish_cleanly(mut self, now: DateTime<Utc>) -> ResourceResult<()> {
        if now < self.state.last_heartbeat {
            return Err(ResourceError::InvalidInput(
                "clean shutdown cannot move backwards".to_owned(),
            ));
        }
        self.state.last_heartbeat = now;
        self.state.clean_shutdown = true;
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

fn valid_run_id(run_id: String) -> ResourceResult<String> {
    if run_id.trim().is_empty() {
        return Err(ResourceError::InvalidInput(
            "run id cannot be empty".to_owned(),
        ));
    }
    Ok(run_id)
}

fn read_marker(path: &Path) -> ResourceResult<RunMarkerState> {
    let bytes = fs::read(path)?;
    let state: RunMarkerState = serde_json::from_slice(&bytes)?;
    if state.schema_version != RUN_MARKER_SCHEMA_VERSION {
        return Err(ResourceError::InvalidState(format!(
            "unsupported run marker schema {}",
            state.schema_version
        )));
    }
    if state.run_id.trim().is_empty() || state.last_heartbeat < state.started_at {
        return Err(ResourceError::InvalidState(
            "run marker timestamps or id are invalid".to_owned(),
        ));
    }
    Ok(state)
}

fn write_marker(path: &Path, state: &RunMarkerState) -> ResourceResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| ResourceError::InvalidInput("marker path has no file name".to_owned()))?;
    let temp = path.with_file_name(format!(".{file_name}.tmp"));
    let mut bytes = serde_json::to_vec_pretty(state)?;
    bytes.push(b'\n');
    {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    if path.exists() {
        fs::remove_file(path)?;
    }
    fs::rename(&temp, path)?;
    Ok(())
}
