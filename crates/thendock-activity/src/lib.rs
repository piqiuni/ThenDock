//! Windows foreground activity timelines, periodic workspace inventories and gaps.

mod collector;
mod config;
mod context;
mod engine;
mod error;
mod git_version;
mod identity;
mod marker;
mod model;
mod provider;
mod sink;

#[cfg(windows)]
pub mod windows;

pub use collector::ActivityCollector;
pub use config::{ActivityConfig, CollectorConfig};
pub use context::extract_live_restore_target;
pub use engine::ActivityEngine;
pub use error::{ActivityError, ActivityResult};
pub use git_version::{
    derive_project_name, probe_file_version_at, probe_git_at, DEFAULT_MAX_INLINE_HASH_BYTES,
};
pub use marker::{
    FileRunMarkerStore, LifecycleState, MemoryRunMarkerStore, OpenActivityCheckpoint,
    OpenGapCheckpoint, RunMarker, RunMarkerStore,
};
pub use model::{
    ActivityEvent, ActivitySegment, ProviderEvent, ProviderSample, WindowInfo, WindowMatchingHints,
    WorkspaceState,
};
pub use provider::{ActivityProvider, ProviderEventSender};
pub use sink::{ActivitySink, ContextStoreSink, MemoryActivitySink};

/// Decode a structured activity segment from a core observation payload.
pub fn decode_activity_segment(
    observation: &thendock_core::Observation,
) -> ActivityResult<ActivitySegment> {
    if observation.source.kind != thendock_core::SourceKind::Activity {
        return Err(ActivityError::Core(thendock_core::CoreError::InvalidInput(
            "observation source is not activity".to_owned(),
        )));
    }
    Ok(serde_json::from_value(observation.payload.clone())?)
}
