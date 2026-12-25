use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thendock_core::{CoreError, CoreResult};

/// Default periodic sampling interval for the active display.
pub const DEFAULT_ACTIVE_INTERVAL_SECS: u64 = 60;
/// Default polling interval used to look for changes on change-only displays.
pub const DEFAULT_CHANGE_POLL_INTERVAL_SECS: u64 = 5;
/// Default longest edge of a stored thumbnail.
pub const DEFAULT_THUMBNAIL_MAX_EDGE: u32 = 320;
/// Default JPEG quality for adaptive main frames.
pub const DEFAULT_JPEG_QUALITY: u8 = 78;
/// Default JPEG quality for adaptive thumbnails.
pub const DEFAULT_THUMBNAIL_JPEG_QUALITY: u8 = 70;
/// Default minimum JPEG quality used during adaptive step-down.
pub const DEFAULT_MIN_JPEG_QUALITY: u8 = 55;
/// Default target byte budget for adaptive main frames.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 350_000;
/// Default target byte budget for adaptive thumbnails.
pub const DEFAULT_MAX_THUMBNAIL_BYTES: usize = 25_000;
/// Default maximum dHash Hamming distance treated as a near-duplicate frame.
pub const DEFAULT_PERCEPTUAL_DEDUP_MAX_DISTANCE: u32 = 2;

/// Stored image format selected by `CompressionPolicy`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CaptureImageFormat {
    #[default]
    Png,
    AdaptiveJpeg,
}

/// Adaptive compression and perceptual deduplication settings.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CompressionPolicy {
    pub enabled: bool,
    pub format: CaptureImageFormat,
    pub jpeg_quality: u8,
    pub thumbnail_jpeg_quality: u8,
    pub min_jpeg_quality: u8,
    pub max_frame_bytes: Option<usize>,
    pub max_thumbnail_bytes: Option<usize>,
    pub perceptual_dedup_max_distance: u32,
}

impl Default for CompressionPolicy {
    fn default() -> Self {
        Self::lossless()
    }
}

impl CompressionPolicy {
    /// Lossless PNG with exact content-hash deduplication only.
    pub fn lossless() -> Self {
        Self {
            enabled: false,
            format: CaptureImageFormat::Png,
            jpeg_quality: DEFAULT_JPEG_QUALITY,
            thumbnail_jpeg_quality: DEFAULT_THUMBNAIL_JPEG_QUALITY,
            min_jpeg_quality: DEFAULT_MIN_JPEG_QUALITY,
            max_frame_bytes: None,
            max_thumbnail_bytes: None,
            perceptual_dedup_max_distance: 0,
        }
    }

    /// Adaptive JPEG compression with bounded dHash near-duplicate suppression.
    pub fn adaptive() -> Self {
        Self {
            enabled: true,
            format: CaptureImageFormat::AdaptiveJpeg,
            jpeg_quality: DEFAULT_JPEG_QUALITY,
            thumbnail_jpeg_quality: DEFAULT_THUMBNAIL_JPEG_QUALITY,
            min_jpeg_quality: DEFAULT_MIN_JPEG_QUALITY,
            max_frame_bytes: Some(DEFAULT_MAX_FRAME_BYTES),
            max_thumbnail_bytes: Some(DEFAULT_MAX_THUMBNAIL_BYTES),
            perceptual_dedup_max_distance: DEFAULT_PERCEPTUAL_DEDUP_MAX_DISTANCE,
        }
    }

    pub fn validate(&self) -> CoreResult<()> {
        for (name, quality) in [
            ("jpeg_quality", self.jpeg_quality),
            ("thumbnail_jpeg_quality", self.thumbnail_jpeg_quality),
            ("min_jpeg_quality", self.min_jpeg_quality),
        ] {
            if !(1..=100).contains(&quality) {
                return Err(CoreError::InvalidInput(format!(
                    "{name} must be between 1 and 100"
                )));
            }
        }
        if self.enabled && self.format == CaptureImageFormat::AdaptiveJpeg {
            if self.min_jpeg_quality > self.jpeg_quality {
                return Err(CoreError::InvalidInput(
                    "min_jpeg_quality must not exceed jpeg_quality".into(),
                ));
            }
            if self.min_jpeg_quality > self.thumbnail_jpeg_quality {
                return Err(CoreError::InvalidInput(
                    "min_jpeg_quality must not exceed thumbnail_jpeg_quality".into(),
                ));
            }
        }
        if self.perceptual_dedup_max_distance > 64 {
            return Err(CoreError::InvalidInput(
                "perceptual_dedup_max_distance must be between 0 and 64".into(),
            ));
        }
        if self.max_frame_bytes == Some(0) {
            return Err(CoreError::InvalidInput(
                "max_frame_bytes must be greater than zero".into(),
            ));
        }
        if self.max_thumbnail_bytes == Some(0) {
            return Err(CoreError::InvalidInput(
                "max_thumbnail_bytes must be greater than zero".into(),
            ));
        }
        Ok(())
    }
}

/// Per-display scheduling mode.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DisplayCadence {
    /// Periodic while active; change-only while not active.
    #[default]
    Auto,
    /// Poll for visual changes using the configured change-poll interval.
    OnChange,
    /// Sample periodically using the given interval, whether active or not.
    Interval { seconds: u64 },
}

/// User controls for one display. Displays absent from `CapturePolicy::displays`
/// use the default: enabled with adaptive `Auto` cadence.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DisplayPolicy {
    pub enabled: bool,
    pub cadence: DisplayCadence,
}

impl Default for DisplayPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            cadence: DisplayCadence::Auto,
        }
    }
}

impl DisplayPolicy {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            cadence: DisplayCadence::Auto,
        }
    }

    pub fn with_cadence(cadence: DisplayCadence) -> Self {
        Self {
            enabled: true,
            cadence,
        }
    }
}

/// Effective cadence after accounting for which display is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveCadence {
    Interval(u64),
    OnChange,
}

/// Global capture defaults plus optional per-display overrides.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CapturePolicy {
    pub active_interval_secs: u64,
    pub change_poll_interval_secs: u64,
    pub thumbnail_max_edge: u32,
    pub compression: CompressionPolicy,
    pub displays: BTreeMap<String, DisplayPolicy>,
}

impl Default for CapturePolicy {
    fn default() -> Self {
        Self {
            active_interval_secs: DEFAULT_ACTIVE_INTERVAL_SECS,
            change_poll_interval_secs: DEFAULT_CHANGE_POLL_INTERVAL_SECS,
            thumbnail_max_edge: DEFAULT_THUMBNAIL_MAX_EDGE,
            compression: CompressionPolicy::lossless(),
            displays: BTreeMap::new(),
        }
    }
}

impl CapturePolicy {
    /// Production capture policy with adaptive JPEG compression and perceptual dedup.
    pub fn production() -> Self {
        Self {
            compression: CompressionPolicy::adaptive(),
            ..Self::default()
        }
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.active_interval_secs == 0 {
            return Err(CoreError::InvalidInput(
                "active_interval_secs must be greater than zero".into(),
            ));
        }
        if self.change_poll_interval_secs == 0 {
            return Err(CoreError::InvalidInput(
                "change_poll_interval_secs must be greater than zero".into(),
            ));
        }
        if self.thumbnail_max_edge == 0 {
            return Err(CoreError::InvalidInput(
                "thumbnail_max_edge must be greater than zero".into(),
            ));
        }
        self.compression.validate()?;
        for (display_id, policy) in &self.displays {
            if let DisplayCadence::Interval { seconds } = policy.cadence {
                if seconds == 0 {
                    return Err(CoreError::InvalidInput(format!(
                        "display {display_id} interval must be greater than zero"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn display(&self, display_id: &str) -> DisplayPolicy {
        self.displays.get(display_id).copied().unwrap_or_default()
    }

    pub fn is_enabled(&self, display_id: &str) -> bool {
        self.display(display_id).enabled
    }

    pub fn set_display_enabled(&mut self, display_id: impl Into<String>, enabled: bool) {
        let entry = self.displays.entry(display_id.into()).or_default();
        entry.enabled = enabled;
    }

    pub fn set_display_cadence(
        &mut self,
        display_id: impl Into<String>,
        cadence: DisplayCadence,
    ) -> CoreResult<()> {
        if matches!(cadence, DisplayCadence::Interval { seconds: 0 }) {
            return Err(CoreError::InvalidInput(
                "display interval must be greater than zero".into(),
            ));
        }
        self.displays.entry(display_id.into()).or_default().cadence = cadence;
        Ok(())
    }

    pub fn set_display_interval(
        &mut self,
        display_id: impl Into<String>,
        seconds: u64,
    ) -> CoreResult<()> {
        self.set_display_cadence(display_id, DisplayCadence::Interval { seconds })
    }

    pub fn effective_cadence(&self, display_id: &str, is_active: bool) -> EffectiveCadence {
        let policy = self.display(display_id);
        match policy.cadence {
            DisplayCadence::Auto if is_active => {
                EffectiveCadence::Interval(self.active_interval_secs)
            }
            DisplayCadence::Auto | DisplayCadence::OnChange => EffectiveCadence::OnChange,
            DisplayCadence::Interval { seconds } => EffectiveCadence::Interval(seconds),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_per_display_overrides_choose_expected_cadence() {
        let mut policy = CapturePolicy::default();
        assert_eq!(policy.active_interval_secs, 60);
        assert_eq!(
            policy.effective_cadence("left", true),
            EffectiveCadence::Interval(60)
        );
        assert_eq!(
            policy.effective_cadence("left", false),
            EffectiveCadence::OnChange
        );

        policy.set_display_interval("right", 15).unwrap();
        assert_eq!(
            policy.effective_cadence("right", true),
            EffectiveCadence::Interval(15)
        );
        policy
            .set_display_cadence("right", DisplayCadence::OnChange)
            .unwrap();
        assert_eq!(
            policy.effective_cadence("right", true),
            EffectiveCadence::OnChange
        );
        policy.set_display_enabled("right", false);
        assert!(!policy.is_enabled("right"));
    }

    #[test]
    fn invalid_intervals_are_rejected() {
        let mut policy = CapturePolicy::default();
        assert!(policy.set_display_interval("left", 0).is_err());
        policy.active_interval_secs = 0;
        assert!(policy.validate().is_err());
        policy.active_interval_secs = 60;
        policy.change_poll_interval_secs = 0;
        assert!(policy.validate().is_err());
        policy.change_poll_interval_secs = 5;
        policy.thumbnail_max_edge = 0;
        assert!(policy.validate().is_err());
    }
}
