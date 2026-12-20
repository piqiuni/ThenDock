//! Smart screen evidence capture for ThenDock.
//!
//! The capture engine owns per-display scheduling, unchanged-frame
//! deduplication, privacy blocking, gap recording and encrypted blob lifecycle.
//! Automated tests in this crate use synthetic displays and storage only.

pub mod engine;
pub mod frame;
pub mod policy;
pub mod privacy_adapter;
pub mod traits;

#[cfg(windows)]
pub mod windows;

pub use engine::{
    CaptureContext, CaptureEngine, CaptureEvent, CaptureOutcome, CaptureStatus, DeletionReport,
    ExpiryReport,
};
pub use frame::{
    content_hash_rgba, encode_png_rgba, make_thumbnail, perceptual_dhash_rgba, thumbnail_blob_id,
    RawFrame,
};
pub use policy::{
    CapturePolicy, DisplayCadence, DisplayPolicy, EffectiveCadence, DEFAULT_ACTIVE_INTERVAL_SECS,
    DEFAULT_CHANGE_POLL_INTERVAL_SECS, DEFAULT_THUMBNAIL_MAX_EDGE,
};
pub use privacy_adapter::{
    PrivacyPolicyGate, SnapshotPrivacySource, WindowPrivacyFacts, WindowPrivacySource,
};
pub use traits::{
    DisplayPrivacy, DisplaySession, EvidenceRemovalReason, EvidenceSink, MaskRegion, OcrInput,
    PrivacyGate, ScreenSource,
};

#[cfg(windows)]
pub use windows::WindowsScreenSource;
