use thendock_core::{AuditOutcome, CoreError};
use thiserror::Error;

/// Errors returned by the shared agent-facing application service.
#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("cancelled: {0}")]
    Cancelled(String),
    #[error("unavailable: {0}")]
    Unavailable(String),
    #[error("second confirmation required: {0}")]
    SecondConfirmationRequired(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serialization(String),
}

impl From<CoreError> for ServiceError {
    fn from(error: CoreError) -> Self {
        match error {
            CoreError::PermissionDenied(message) => Self::PermissionDenied(message),
            CoreError::InvalidInput(message) => Self::InvalidInput(message),
            CoreError::NotFound(message) => Self::NotFound(message),
            CoreError::Unavailable(message) => Self::Unavailable(message),
            CoreError::Storage(message) => Self::Storage(message),
            CoreError::Io(error) => Self::Io(error),
            CoreError::Serialization(message) => Self::Serialization(message),
        }
    }
}

impl From<serde_json::Error> for ServiceError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error.to_string())
    }
}

impl ServiceError {
    /// Stable machine-readable error code used by the CLI and MCP transport.
    pub fn code(&self) -> &'static str {
        match self {
            Self::PermissionDenied(_) => "permission_denied",
            Self::InvalidInput(_) => "invalid_input",
            Self::NotFound(_) => "not_found",
            Self::Cancelled(_) => "cancelled",
            Self::Unavailable(_) => "unavailable",
            Self::SecondConfirmationRequired(_) => "second_confirmation_required",
            Self::Storage(_) => "storage_error",
            Self::Io(_) => "io_error",
            Self::Serialization(_) => "serialization_error",
        }
    }

    pub fn audit_outcome(&self) -> AuditOutcome {
        match self {
            Self::PermissionDenied(_) => AuditOutcome::Denied,
            Self::Cancelled(_) => AuditOutcome::Cancelled,
            Self::InvalidInput(_) | Self::SecondConfirmationRequired(_) => AuditOutcome::Denied,
            Self::NotFound(_)
            | Self::Unavailable(_)
            | Self::Storage(_)
            | Self::Io(_)
            | Self::Serialization(_) => AuditOutcome::Failed,
        }
    }
}

pub type ServiceResult<T> = Result<T, ServiceError>;
