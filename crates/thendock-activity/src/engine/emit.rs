use thendock_core::{
    Capabilities, CapabilitySupport, Gap, GapReason, Observation, RecordingState, Timestamp,
    WindowSnapshot, WorkspaceSnapshot,
};

use super::ActivityEngine;
use crate::identity::{
    normalize_window, object_id_for_window, same_window_instance, split_at_day_boundaries,
    stable_id_for_window, to_window_snapshot,
};
use crate::{
    ActivityResult, ActivitySegment, OpenActivityCheckpoint, OpenGapCheckpoint, RunMarker,
    WindowInfo, WorkspaceState,
};

impl ActivityEngine {
    pub(crate) fn has_recent_input(&self, at: Timestamp) -> bool {
        match self.last_input_at {
            None => true,
            Some(last_input) => at < last_input + self.config.idle_threshold(),
        }
    }

    pub(crate) fn maybe_transition_to_idle(&mut self, at: Timestamp) -> ActivityResult<bool> {
        let Some(last_input) = self.last_input_at else {
            return Ok(false);
        };
        if self.mode != RecordingState::Active || self.has_recent_input(at) {
            return Ok(false);
        }
        let current_start = self
            .open_segment
            .as_ref()
            .map(|segment| segment.start)
            .or_else(|| self.open_gap.as_ref().map(|gap| gap.start))
            .unwrap_or(last_input);
        self.transition_to_idle(last_input.max(current_start))?;
        Ok(true)
    }

    pub(crate) fn checkpoint_if_needed(
        &mut self,
        at: Timestamp,
        structural_change: bool,
    ) -> ActivityResult<()> {
        let heartbeat_due = at >= self.next_heartbeat_at;
        if heartbeat_due {
            self.next_heartbeat_at = super::advance_periodic(
                self.next_heartbeat_at,
                at,
                self.config.heartbeat_interval(),
            );
        }
        if structural_change || heartbeat_due {
            self.write_running_checkpoint(at)?;
        }
        Ok(())
    }

    pub(crate) fn write_running_checkpoint(&self, at: Timestamp) -> ActivityResult<()> {
        let open_activity = self
            .open_segment
            .as_ref()
            .map(|segment| OpenActivityCheckpoint {
                segment_id: segment.id.clone(),
                start: segment.start,
                window: segment.window.clone(),
            });
        let open_gap = self.open_gap.as_ref().map(|gap| OpenGapCheckpoint {
            gap_id: gap.id.clone(),
            start: gap.start,
            reason: gap.reason,
            detail: gap.detail.clone(),
        });
        let marker = RunMarker::running(
            self.device_id.clone(),
            self.started_at,
            at,
            open_activity,
            open_gap,
        );
        self.markers.write_marker(&marker)
    }

    pub(crate) fn apply_foreground(
        &mut self,
        at: Timestamp,
        window: Option<WindowInfo>,
    ) -> ActivityResult<bool> {
        let window = window.map(normalize_window);
        if same_window_instance(self.foreground.as_ref(), window.as_ref()) {
            let mut window = window;
            if let (Some(existing), Some(incoming)) = (self.foreground.as_ref(), window.as_mut()) {
                if stable_id_for_window(incoming).is_none() {
                    incoming.stable_id = stable_id_for_window(existing);
                }
            }
            self.foreground = window.clone();
            if let (Some(segment), Some(window)) = (self.open_segment.as_mut(), window) {
                segment.window = window;
            }
            return Ok(false);
        }

        if self.mode == RecordingState::Active {
            self.close_open_segment(at)?;
            self.close_open_gap(at)?;
            self.foreground = window.clone();
            if let Some(window) = window {
                self.start_segment(at, window);
            } else {
                self.open_unknown_gap(at);
            }
        } else {
            self.foreground = window;
        }
        Ok(true)
    }

    pub(crate) fn apply_input(
        &mut self,
        at: Timestamp,
        last_input_at: Timestamp,
    ) -> ActivityResult<bool> {
        let effective_input = last_input_at.min(at);
        if self
            .last_input_at
            .is_some_and(|previous| effective_input <= previous)
        {
            return Ok(false);
        }
        self.last_input_at = Some(effective_input);
        if self.mode == RecordingState::Idle {
            self.close_open_gap(at)?;
            self.enter_active(at)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn apply_lock(&mut self, at: Timestamp, locked: bool) -> ActivityResult<bool> {
        if self.locked == locked {
            return Ok(false);
        }
        if self.paused {
            self.locked = locked;
            self.locked_at = if locked { Some(at) } else { None };
            return Ok(true);
        }

        if locked {
            self.close_open_segment(at)?;
            self.close_open_gap(at)?;
            self.locked = true;
            self.locked_at = Some(at);
            self.mode = RecordingState::Locked;
            self.start_open_gap(at, GapReason::Locked, Some("Session locked".to_owned()));
        } else {
            self.close_open_gap(at)?;
            self.locked = false;
            let lock_started = self.locked_at.take();
            let resumed = match (self.last_input_at, lock_started) {
                (Some(input), Some(locked_at)) => {
                    input >= locked_at && at - input < self.config.idle_threshold()
                }
                _ => false,
            };
            if resumed {
                self.enter_active(at)?;
            } else {
                self.mode = RecordingState::Idle;
                self.start_open_gap(
                    at,
                    GapReason::Idle,
                    Some("No user input after unlock".to_owned()),
                );
            }
        }
        Ok(true)
    }

    pub(crate) fn apply_paused(&mut self, at: Timestamp, paused: bool) -> ActivityResult<bool> {
        if self.paused == paused {
            return Ok(false);
        }
        if paused {
            self.paused = true;
            self.close_open_segment(at)?;
            self.close_open_gap(at)?;
            self.mode = RecordingState::Paused;
            self.start_open_gap(at, GapReason::Paused, Some("Recording paused".to_owned()));
        } else {
            self.paused = false;
            self.close_open_gap(at)?;
            if self.locked {
                self.mode = RecordingState::Locked;
                self.start_open_gap(at, GapReason::Locked, Some("Session locked".to_owned()));
            } else {
                if self.has_recent_input(at) {
                    self.enter_active(at)?;
                } else {
                    self.mode = RecordingState::Idle;
                    self.start_open_gap(
                        at,
                        GapReason::Idle,
                        Some("No recent user input after resume".to_owned()),
                    );
                }
            }
        }
        Ok(true)
    }

    pub(crate) fn transition_to_idle(&mut self, idle_since: Timestamp) -> ActivityResult<()> {
        self.close_open_segment(idle_since)?;
        self.close_open_gap(idle_since)?;
        self.mode = RecordingState::Idle;
        self.start_open_gap(
            idle_since,
            GapReason::Idle,
            Some("No input within idle threshold".to_owned()),
        );
        Ok(())
    }

    pub(crate) fn enter_active(&mut self, at: Timestamp) -> ActivityResult<()> {
        self.mode = RecordingState::Active;
        if let Some(window) = self.foreground.clone() {
            self.start_segment(at, window);
        } else {
            self.open_unknown_gap(at);
        }
        Ok(())
    }
}

impl ActivityEngine {
    pub(crate) fn emit_gap_range(
        &self,
        id: &str,
        start: Timestamp,
        end: Timestamp,
        reason: GapReason,
        detail: Option<String>,
    ) -> ActivityResult<()> {
        let gap = Gap {
            id: id.to_owned(),
            device_id: Some(self.device_id.clone()),
            start,
            end,
            reason,
            detail,
        };
        self.sink.record_gap(&gap)?;
        Ok(())
    }

    pub(crate) fn emit_workspace_snapshot(
        &mut self,
        at: Timestamp,
        workspace: &WorkspaceState,
    ) -> ActivityResult<()> {
        let sequence = self.next_sequence();
        let id = format!(
            "workspace-{}-{}-{}",
            id_component(&self.device_id),
            at.timestamp_millis(),
            sequence
        );
        let foreground = workspace
            .foreground
            .as_ref()
            .map(|window| normalize_window(window.clone()));
        let mut windows: Vec<WindowSnapshot> = Vec::new();
        if let Some(foreground) = foreground.as_ref() {
            windows.push(to_window_snapshot(foreground, true));
        }
        for window in &workspace.windows {
            let window = normalize_window(window.clone());
            if foreground
                .as_ref()
                .is_some_and(|focused| same_window_instance(Some(&window), Some(focused)))
            {
                continue;
            }
            windows.push(to_window_snapshot(&window, false));
        }
        let snapshot = WorkspaceSnapshot {
            id,
            device_id: self.device_id.clone(),
            observed_at: at,
            recorded_at: self.clock.now(),
            windows,
            virtual_desktop: workspace.virtual_desktop.clone(),
            displays: workspace.displays.clone(),
        };
        self.sink.record_snapshot(&snapshot)?;
        Ok(())
    }
}

fn activity_capabilities() -> Capabilities {
    Capabilities {
        record: CapabilitySupport::Supported,
        search: CapabilitySupport::Supported,
        reopen: CapabilitySupport::Unsupported,
        locate: CapabilitySupport::Supported,
        notes: None,
    }
}

fn id_component(value: &str) -> String {
    let mut component = String::with_capacity(value.len());
    for character in value.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
            component.push(character.to_ascii_lowercase());
        } else {
            component.push('_');
        }
    }
    if component.is_empty() {
        "device".to_owned()
    } else {
        component
    }
}

fn gap_reason_label(reason: GapReason) -> &'static str {
    match reason {
        GapReason::Paused => "paused",
        GapReason::Locked => "locked",
        GapReason::Idle => "idle",
        GapReason::PrivacyExcluded => "privacy-excluded",
        GapReason::PrivacyUncertain => "privacy-uncertain",
        GapReason::CaptureError => "capture-error",
        GapReason::Disabled => "disabled",
        GapReason::Shutdown => "shutdown",
        GapReason::Crash => "crash",
        GapReason::Budget => "budget",
        GapReason::HighLoad => "high-load",
        GapReason::Battery => "battery",
        GapReason::Gaming => "gaming",
        GapReason::Presentation => "presentation",
        GapReason::Unknown => "unknown",
    }
}

impl ActivityEngine {
    pub(crate) fn start_segment(&mut self, at: Timestamp, window: WindowInfo) {
        let sequence = self.next_sequence();
        let id = format!(
            "activity-{}-{}-{}",
            id_component(&self.device_id),
            at.timestamp_millis(),
            sequence
        );
        self.open_segment = Some(super::OpenSegment {
            id,
            start: at,
            window,
        });
    }

    pub(crate) fn open_unknown_gap(&mut self, at: Timestamp) {
        self.start_open_gap(
            at,
            GapReason::Unknown,
            Some("No foreground window observed".to_owned()),
        );
    }

    pub(crate) fn start_open_gap(
        &mut self,
        at: Timestamp,
        reason: GapReason,
        detail: Option<String>,
    ) {
        let sequence = self.next_sequence();
        let id = format!(
            "gap-{}-{}-{}-{}",
            id_component(&self.device_id),
            gap_reason_label(reason),
            at.timestamp_millis(),
            sequence
        );
        self.open_gap = Some(super::OpenGap {
            id,
            start: at,
            reason,
            detail,
        });
    }

    pub(crate) fn close_open_segment(&mut self, end: Timestamp) -> ActivityResult<()> {
        let Some(segment) = self.open_segment.take() else {
            return Ok(());
        };
        if end > segment.start {
            self.emit_segment_range(&segment.id, segment.start, end, &segment.window)?;
        }
        Ok(())
    }

    pub(crate) fn close_open_gap(&mut self, end: Timestamp) -> ActivityResult<()> {
        let Some(gap) = self.open_gap.take() else {
            return Ok(());
        };
        if end > gap.start {
            self.emit_gap_range(&gap.id, gap.start, end, gap.reason, gap.detail)?;
        }
        Ok(())
    }

    pub(crate) fn next_sequence(&mut self) -> u64 {
        self.sequence = self.sequence.saturating_add(1);
        self.sequence
    }

    pub(crate) fn emit_segment_range(
        &self,
        base_id: &str,
        start: Timestamp,
        end: Timestamp,
        window: &WindowInfo,
    ) -> ActivityResult<()> {
        let chunks = split_at_day_boundaries(start, end, self.config.day_boundary_offset_secs);
        let split = chunks.len() > 1;
        let recorded_at = self.clock.now();
        let object_id = object_id_for_window(window);
        let stable_id = stable_id_for_window(window);
        for (chunk_start, chunk_end, day_key, chunk_index) in chunks {
            let id = if split {
                format!("{base_id}:part-{chunk_index}")
            } else {
                base_id.to_owned()
            };
            let duration_ms = (chunk_end - chunk_start).num_milliseconds();
            let segment = ActivitySegment {
                id: id.clone(),
                object_id: object_id.clone(),
                stable_id: stable_id.clone(),
                app: window.app.clone(),
                title: window.title.clone(),
                start: chunk_start,
                end: chunk_end,
                observed_at: chunk_start,
                recorded_at,
                duration_ms,
                day_key,
                split_index: chunk_index,
                matching_hints: window.matching_hints,
                bounds: window.bounds,
                virtual_desktop: window.virtual_desktop.clone(),
            };
            let uri = window
                .restore
                .as_ref()
                .filter(|restore| {
                    matches!(
                        restore.kind.as_str(),
                        "url" | "file" | "workspace" | "office_document" | "directory"
                    ) && !restore.value.trim().is_empty()
                })
                .map(|restore| restore.value.clone());
            let observation = Observation {
                id,
                device_id: self.device_id.clone(),
                source: Self::source_ref(),
                object_id: object_id.clone(),
                observed_at: chunk_start,
                recorded_at,
                capabilities: activity_capabilities(),
                title: window.title.clone(),
                app: Some(window.app.clone()),
                project: window.project.clone(),
                uri,
                searchable_text: None,
                version: window.version.clone(),
                git: window.git.clone(),
                restore: window.restore.clone(),
                payload: serde_json::to_value(&segment)?,
            };
            self.sink.record_observation(&observation)?;
        }
        Ok(())
    }
}
