use std::path::{Path, PathBuf};

use thiserror::Error;

pub const OFFICE_SUITE_ENV: &str = "THENDOCK_OFFICE_SUITE";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OfficeSuite {
    Microsoft,
    Wps,
}

impl OfficeSuite {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Microsoft => "Microsoft Office",
            Self::Wps => "WPS Office",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Microsoft => "microsoft",
            Self::Wps => "wps",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfficeSuiteSelection {
    Auto,
    Microsoft,
    Wps,
}

impl OfficeSuiteSelection {
    pub fn parse(value: Option<&str>) -> Result<Self, ProbeError> {
        match value.map(str::trim).filter(|value| !value.is_empty()) {
            None => Ok(Self::Auto),
            Some(value) if value.eq_ignore_ascii_case("auto") => Ok(Self::Auto),
            Some(value) if value.eq_ignore_ascii_case("microsoft") => Ok(Self::Microsoft),
            Some(value) if value.eq_ignore_ascii_case("wps") => Ok(Self::Wps),
            Some(_) => Err(ProbeError::new(format!(
                "invalid {OFFICE_SUITE_ENV}; expected auto, microsoft or wps"
            ))),
        }
    }

    pub fn from_environment() -> Result<Self, ProbeError> {
        Self::from_environment_or(Self::Auto)
    }

    pub fn from_environment_or(fallback: Self) -> Result<Self, ProbeError> {
        match std::env::var(OFFICE_SUITE_ENV) {
            Ok(value) if !value.trim().is_empty() => Self::parse(Some(&value)),
            Ok(_) | Err(std::env::VarError::NotPresent) => Ok(fallback),
            Err(std::env::VarError::NotUnicode(_)) => Err(ProbeError::new(format!(
                "invalid {OFFICE_SUITE_ENV}; expected UTF-8 auto, microsoft or wps"
            ))),
        }
    }
}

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
    pub office_suite: Option<OfficeSuite>,
}

impl AppInfo {
    pub fn missing() -> Self {
        Self {
            installed: false,
            executable: None,
            version: None,
            version_source: None,
            office_suite: None,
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
            office_suite: None,
        }
    }

    pub fn installed_in_suite(
        executable: impl Into<PathBuf>,
        version: Option<String>,
        version_source: Option<String>,
        office_suite: OfficeSuite,
    ) -> Self {
        Self {
            installed: true,
            executable: Some(executable.into()),
            version,
            version_source,
            office_suite: Some(office_suite),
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
