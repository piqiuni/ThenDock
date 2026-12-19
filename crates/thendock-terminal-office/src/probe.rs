use std::path::{Path, PathBuf};

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMetadata {
    pub exists: bool,
    pub is_file: bool,
    pub is_dir: bool,
    pub size: u64,
    pub modified_ms: Option<i64>,
    pub content_hash: Option<String>,
}

impl FileMetadata {
    pub fn missing() -> Self {
        Self {
            exists: false,
            is_file: false,
            is_dir: false,
            size: 0,
            modified_ms: None,
            content_hash: None,
        }
    }

    pub fn file(size: u64, modified_ms: Option<i64>) -> Self {
        Self {
            exists: true,
            is_file: true,
            is_dir: false,
            size,
            modified_ms,
            content_hash: None,
        }
    }

    pub fn directory(modified_ms: Option<i64>) -> Self {
        Self {
            exists: true,
            is_file: false,
            is_dir: true,
            size: 0,
            modified_ms,
            content_hash: None,
        }
    }

    pub fn with_hash(mut self, hash: impl Into<String>) -> Self {
        self.content_hash = Some(hash.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    pub installed: bool,
    pub executable: Option<PathBuf>,
    pub version: Option<String>,
    pub version_source: Option<String>,
}

impl AppInfo {
    pub fn missing() -> Self {
        Self {
            installed: false,
            executable: None,
            version: None,
            version_source: None,
        }
    }

    pub fn installed(
        executable: impl Into<PathBuf>,
        version: Option<String>,
        version_source: Option<String>,
    ) -> Self {
        Self {
            installed: true,
            executable: Some(executable.into()),
            version,
            version_source,
        }
    }
}

#[derive(Debug, Clone, Error)]
#[error("probe failed: {0}")]
pub struct ProbeError(pub String);

impl ProbeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

pub trait FileProbe: Send + Sync {
    fn metadata(&self, path: &Path) -> Result<FileMetadata, ProbeError>;

    fn exists(&self, path: &Path) -> Result<bool, ProbeError> {
        Ok(self.metadata(path)?.exists)
    }

    fn file_version(&self, _path: &Path) -> Result<Option<String>, ProbeError> {
        Ok(None)
    }
}

pub trait AppProbe: Send + Sync {
    fn probe(&self, app_id: &str) -> Result<AppInfo, ProbeError>;
}
