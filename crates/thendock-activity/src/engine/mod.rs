mod emit;
mod recovery;

use std::sync::Arc;

use chrono::Duration;
use thendock_core::{Clock, RecordingState, SourceKind, SourceRef, SystemClock, Timestamp};

use crate::{
    ActivityConfig, ActivityError, ActivityEvent, ActivityResult, ActivitySink,
    MemoryRunMarkerStore, RunMarkerStore, WindowInfo, WorkspaceState,
};

pub(crate) const ACTIVITY_ADAPTER: &str = "windows-activity";
pub(crate) const SOURCE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub(crate) struct OpenSegment {
    pub id: String,
    pub start: Timestamp,
    pub window: WindowInfo,
}

#[derive(Debug, Clone)]
pub(crate) struct OpenGap {
    pub id: String,
    pub start: Timestamp,
    pub reason: thendock_core::GapReason,
    pub detail: Option<String>,
}

/// Pure, deterministic foreground activity and workspace snapshot engine.
pub struct ActivityEngine {
    pub(crate) config: ActivityConfig,
    pub(crate) device_id: String,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) sink: Arc<dyn ActivitySink>,
    pub(crate) markers: Arc<dyn RunMarkerStore>,
    pub(crate) started_at: Timestamp,
    pub(crate) last_observed_at: Timestamp,
    pub(crate) last_input_at: Option<Timestamp>,
    pub(crate) locked_at: Option<Timestamp>,
    pub(crate) locked: bool,
    pub(crate) paused: bool,
    pub(crate) mode: RecordingState,
    pub(crate) foreground: Option<WindowInfo>,
    pub(crate) open_segment: Option<OpenSegment>,
    pub(crate) open_gap: Option<OpenGap>,
    pub(crate) next_snapshot_at: Timestamp,
    pub(crate) next_heartbeat_at: Timestamp,
    pub(crate) sequence: u64,
    pub(crate) running: bool,
}

impl ActivityEngine {
    pub fn new(
        config: ActivityConfig,
        device_id: impl Into<String>,
        clock: Arc<dyn Clock>,
        sink: Arc<dyn ActivitySink>,
        markers: Arc<dyn RunMarkerStore>,
    ) -> ActivityResult<Self> {
        config.validate()?;
        let device_id = device_id.into();
        if device_id.trim().is_empty() {
            return Err(ActivityError::InvalidConfig(
                "device_id must not be empty".to_owned(),
            ));
        }
        let epoch = Timestamp::from_timestamp(0, 0).expect("epoch is valid");
        Ok(Self {
            config,
            device_id,
            clock,
            sink,
            markers,
            started_at: epoch,
            last_observed_at: epoch,
            last_input_at: None,
            locked_at: None,
            locked: false,
            paused: false,
            mode: RecordingState::Active,
            foreground: None,
            open_segment: None,
            open_gap: None,
            next_snapshot_at: epoch,
            next_heartbeat_at: epoch,
            sequence: 0,
            running: false,
        })
    }

    pub fn with_system_clock(
        config: ActivityConfig,
        device_id: impl Into<String>,
        sink: Arc<dyn ActivitySink>,
        markers: Option<Arc<dyn RunMarkerStore>>,
    ) -> ActivityResult<Self> {
        let markers = markers.unwrap_or_else(|| Arc::new(MemoryRunMarkerStore::new()));
        Self::new(config, device_id, Arc::new(SystemClock), sink, markers)
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn state(&self) -> RecordingState {
        self.mode
    }

    pub fn snapshot_due(&self, at: Timestamp) -> bool {
        self.running && at >= self.next_snapshot_at
    }

    pub fn source_ref() -> SourceRef {
        SourceRef::new(SourceKind::Activity, ACTIVITY_ADAPTER).with_version(SOURCE_VERSION)
    }
}

impl ActivityEngine {
    pub fn start(&mut self, at: Timestamp) -> ActivityResult<()> {
        if self.running {
            return Err(ActivityError::AlreadyRunning);
        }
        self.recover_abnormal_exit(at)?;

        self.started_at = at;
        self.last_observed_at = at;
        self.last_input_at = None;
        self.locked_at = None;
        self.locked = false;
        self.paused = false;
        self.mode = RecordingState::Active;
        self.foreground = None;
        self.open_segment = None;
        self.open_gap = None;
        self.sequence = 0;
        self.next_snapshot_at = at + self.config.snapshot_interval();
        self.next_heartbeat_at = at + self.config.heartbeat_interval();
        self.running = true;
        self.open_unknown_gap(at);
        if let Err(error) = self.write_running_checkpoint(at) {
            self.running = false;
            return Err(error);
        }
        Ok(())
    }

    pub fn handle_event(&mut self, at: Timestamp, event: ActivityEvent) -> ActivityResult<()> {
        self.ensure_running()?;
        self.ensure_monotonic(at)?;

        let idle_transition = self.maybe_transition_to_idle(at)?;
        let structural = match event {
            ActivityEvent::ForegroundChanged(window) => self.apply_foreground(at, window)?,
            ActivityEvent::InputActivity { last_input_at } => {
                self.apply_input(at, last_input_at)?
            }
            ActivityEvent::LockChanged(locked) => self.apply_lock(at, locked)?,
            ActivityEvent::Paused(paused) => self.apply_paused(at, paused)?,
        };
        self.last_observed_at = at;
        self.checkpoint_if_needed(at, idle_transition || structural)?;
        Ok(())
    }

    pub fn set_paused(&mut self, at: Timestamp, paused: bool) -> ActivityResult<()> {
        self.handle_event(at, ActivityEvent::Paused(paused))
    }

    pub fn observe_tick(
        &mut self,
        at: Timestamp,
        workspace: Option<WorkspaceState>,
    ) -> ActivityResult<()> {
        self.ensure_running()?;
        self.ensure_monotonic(at)?;

        let mut structural = self.maybe_transition_to_idle(at)?;

        if at >= self.next_snapshot_at {
            self.next_snapshot_at =
                advance_periodic(self.next_snapshot_at, at, self.config.snapshot_interval());
            if self.mode == RecordingState::Active {
                if let Some(workspace) = workspace {
                    self.emit_workspace_snapshot(at, &workspace)?;
                    structural = true;
                }
            }
        }

        self.last_observed_at = at;
        self.checkpoint_if_needed(at, structural)?;
        Ok(())
    }

    pub fn stop(&mut self, at: Timestamp) -> ActivityResult<()> {
        self.ensure_running()?;
        self.ensure_monotonic(at)?;

        self.close_open_segment(at)?;
        self.close_open_gap(at)?;
        self.foreground = None;
        self.mode = RecordingState::Active;
        self.locked = false;
        self.locked_at = None;
        self.paused = false;
        self.running = false;
        self.last_observed_at = at;
        let marker = crate::RunMarker {
            schema_version: 1,
            device_id: self.device_id.clone(),
            state: crate::LifecycleState::Clean,
            started_at: self.started_at,
            last_heartbeat: at,
            stopped_at: Some(at),
            open_activity: None,
            open_gap: None,
        };
        self.markers.write_marker(&marker)
    }

    pub(crate) fn ensure_running(&self) -> ActivityResult<()> {
        if self.running {
            Ok(())
        } else {
            Err(ActivityError::NotRunning)
        }
    }

    pub(crate) fn ensure_monotonic(&self, at: Timestamp) -> ActivityResult<()> {
        if at < self.last_observed_at {
            Err(ActivityError::OutOfOrder {
                at,
                last_observed_at: self.last_observed_at,
            })
        } else {
            Ok(())
        }
    }
}

pub(crate) fn advance_periodic(due: Timestamp, at: Timestamp, interval: Duration) -> Timestamp {
    if at < due {
        return due;
    }
    let step = interval.num_seconds().max(1);
    let jumps = (at - due).num_seconds() / step + 1;
    due + Duration::seconds(step * jumps)
}
