use thendock_core::{GapReason, Timestamp};

use super::ActivityEngine;
use crate::identity::normalize_window;
use crate::{ActivityError, ActivityResult, LifecycleState};

impl ActivityEngine {
    pub(crate) fn recover_abnormal_exit(&self, at: Timestamp) -> ActivityResult<()> {
        let Some(marker) = self.markers.read_marker()? else {
            return Ok(());
        };
        if marker.schema_version != 1 {
            return Err(ActivityError::InvalidMarker(format!(
                "unsupported marker schema version {}",
                marker.schema_version
            )));
        }
        if marker.state != LifecycleState::Running {
            return Ok(());
        }
        if marker.device_id != self.device_id {
            return Ok(());
        }
        if marker.open_activity.is_some() && marker.open_gap.is_some() {
            return Err(ActivityError::InvalidMarker(
                "marker contains both an open activity and an open gap".to_owned(),
            ));
        }
        if marker.last_heartbeat < marker.started_at {
            return Err(ActivityError::InvalidMarker(
                "last heartbeat precedes marker start".to_owned(),
            ));
        }
        if marker.last_heartbeat > at {
            return Err(ActivityError::InvalidMarker(
                "last heartbeat is later than the new session start".to_owned(),
            ));
        }

        let heartbeat = marker.last_heartbeat;
        if let Some(open) = marker.open_activity {
            if open.start > heartbeat {
                return Err(ActivityError::InvalidMarker(
                    "open activity starts after the last heartbeat".to_owned(),
                ));
            }
            if open.start < heartbeat {
                let window = normalize_window(open.window);
                self.emit_segment_range(&open.segment_id, open.start, heartbeat, &window)?;
            }
        }
        if let Some(open) = marker.open_gap {
            if open.start > heartbeat {
                return Err(ActivityError::InvalidMarker(
                    "open gap starts after the last heartbeat".to_owned(),
                ));
            }
            if open.start < heartbeat {
                self.emit_gap_range(
                    &open.gap_id,
                    open.start,
                    heartbeat,
                    open.reason,
                    open.detail,
                )?;
            }
        }

        if heartbeat < at {
            let crash_id = format!(
                "gap-{}-crash-{}-{}",
                id_component(&self.device_id),
                heartbeat.timestamp_millis(),
                at.timestamp_millis()
            );
            self.emit_gap_range(
                &crash_id,
                heartbeat,
                at,
                GapReason::Crash,
                Some("Previous session ended without a clean shutdown".to_owned()),
            )?;
        }
        Ok(())
    }
}

fn id_component(value: &str) -> String {
    let component: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if component.is_empty() {
        "device".to_owned()
    } else {
        component
    }
}
