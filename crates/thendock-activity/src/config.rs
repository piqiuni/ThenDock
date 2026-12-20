use chrono::Duration;
use serde::{Deserialize, Serialize};

use crate::{ActivityError, ActivityResult};

/// Timing controls for the deterministic activity engine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivityConfig {
    /// Workspace snapshots are due at this interval while recording is active.
    pub snapshot_interval_secs: u64,
    /// Continuous input silence that marks time as idle.
    pub idle_threshold_secs: u64,
    /// How often an in-progress segment or gap checkpoint is persisted.
    pub heartbeat_interval_secs: u64,
    /// Offset from UTC for splitting activity segments at local midnight.
    /// For example UTC+8 is 28800 seconds. Defaults to UTC (0).
    pub day_boundary_offset_secs: i32,
}

impl Default for ActivityConfig {
    fn default() -> Self {
        Self {
            snapshot_interval_secs: 300,
            idle_threshold_secs: 300,
            heartbeat_interval_secs: 30,
            day_boundary_offset_secs: 0,
        }
    }
}

impl ActivityConfig {
    pub fn validate(&self) -> ActivityResult<()> {
        if self.snapshot_interval_secs == 0 {
            return Err(ActivityError::InvalidConfig(
                "snapshot_interval_secs must be greater than zero".to_owned(),
            ));
        }
        if self.idle_threshold_secs == 0 {
            return Err(ActivityError::InvalidConfig(
                "idle_threshold_secs must be greater than zero".to_owned(),
            ));
        }
        if self.heartbeat_interval_secs == 0 {
            return Err(ActivityError::InvalidConfig(
                "heartbeat_interval_secs must be greater than zero".to_owned(),
            ));
        }
        if !(-86_400..=86_400).contains(&self.day_boundary_offset_secs) {
            return Err(ActivityError::InvalidConfig(
                "day_boundary_offset_secs must be within -86400..=86400".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn snapshot_interval(&self) -> Duration {
        Duration::seconds(self.snapshot_interval_secs as i64)
    }

    pub fn idle_threshold(&self) -> Duration {
        Duration::seconds(self.idle_threshold_secs as i64)
    }

    pub fn heartbeat_interval(&self) -> Duration {
        Duration::seconds(self.heartbeat_interval_secs as i64)
    }
}

/// Configuration used by the background collector.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CollectorConfig {
    pub activity: ActivityConfig,
    pub poll_interval_ms: u64,
}

impl Default for CollectorConfig {
    fn default() -> Self {
        Self {
            activity: ActivityConfig::default(),
            poll_interval_ms: 250,
        }
    }
}

impl CollectorConfig {
    pub fn validate(&self) -> ActivityResult<()> {
        self.activity.validate()?;
        if !(10..=60_000).contains(&self.poll_interval_ms) {
            return Err(ActivityError::InvalidConfig(
                "poll_interval_ms must be within 10..=60000".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.poll_interval_ms)
    }
}
