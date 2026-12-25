use thiserror::Error;

#[derive(Debug, Error)]
pub enum ResourceError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serialization(String),
    #[error("module not found: {0}")]
    ModuleNotFound(String),
    #[error("module `{module}` {operation} failed: {message}")]
    ModuleOperation {
        module: String,
        operation: String,
        message: String,
    },
    #[error("invalid persisted state: {0}")]
    InvalidState(String),
}

impl From<serde_json::Error> for ResourceError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error.to_string())
    }
}

pub type ResourceResult<T> = Result<T, ResourceError>;
