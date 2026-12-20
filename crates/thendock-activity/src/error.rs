use thendock_core::{CoreError, Timestamp};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ActivityError {
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    #[error("activity engine is not running")]
    NotRunning,
    #[error("activity engine is already running")]
    AlreadyRunning,
    #[error("event at {at} precedes the last observed time {last_observed_at}")]
    OutOfOrder {
        at: Timestamp,
        last_observed_at: Timestamp,
    },
    #[error("invalid lifecycle marker: {0}")]
    InvalidMarker(String),
    #[error("lifecycle marker I/O error: {0}")]
    MarkerIo(String),
    #[error("provider error: {0}")]
    Provider(String),
    #[error("collector command channel is closed")]
    CollectorClosed,
    #[error("collector worker failed: {0}")]
    Worker(String),
    #[error(transparent)]
    Core(#[from] CoreError),
}

pub type ActivityResult<T> = Result<T, ActivityError>;

impl ActivityError {
    pub fn marker(error: impl std::fmt::Display) -> Self {
        Self::MarkerIo(error.to_string())
    }

    pub fn provider(error: impl std::fmt::Display) -> Self {
        Self::Provider(error.to_string())
    }
}

impl From<serde_json::Error> for ActivityError {
    fn from(error: serde_json::Error) -> Self {
        Self::Core(CoreError::from(error))
    }
}
