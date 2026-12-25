mod antigravity;
mod chatgpt_web;
mod cherry_studio;
mod claude_code;
mod codex;
mod cursor;
mod opencode;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::AdapterWarningCode;

pub use antigravity::AntigravityAdapter;
pub use chatgpt_web::ChatGptWebAdapter;
pub use cherry_studio::CherryStudioAdapter;
pub use claude_code::ClaudeCodeAdapter;
pub use codex::CodexAdapter;
pub use cursor::CursorAdapter;
pub use opencode::OpenCodeAdapter;

pub const CODEX_SESSIONS_ENV: &str = "THENDOCK_CODEX_SESSIONS_DIR";
pub const CLAUDE_PROJECTS_ENV: &str = "THENDOCK_CLAUDE_PROJECTS_DIR";
pub const CURSOR_STORAGE_ENV: &str = "THENDOCK_CURSOR_STORAGE_PATH";
pub const AGENT_EXPORT_ENV: &str = "THENDOCK_CHATGPT_EXPORT_PATH";
pub const ANTIGRAVITY_DIR_ENV: &str = "THENDOCK_ANTIGRAVITY_DIR";
pub const OPENCODE_DIR_ENV: &str = "THENDOCK_OPENCODE_DIR";
pub const CHERRY_STUDIO_DIR_ENV: &str = "THENDOCK_CHERRY_STUDIO_DIR";

const MAX_HISTORY_FILE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct LocalAdapterConfig {
    pub path: Option<PathBuf>,
    pub authorized: bool,
    pub app_version: Option<String>,
}

impl LocalAdapterConfig {
    pub fn explicit(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
            authorized: true,
            app_version: None,
        }
    }

    pub fn unconfigured() -> Self {
        Self::default()
    }

    pub fn from_env(env_var: &str) -> Self {
        match env::var_os(env_var).filter(|value| !value.is_empty()) {
            Some(path) => Self::explicit(path),
            None => Self::unconfigured(),
        }
    }

    pub fn with_authorization(mut self, authorized: bool) -> Self {
        self.authorized = authorized;
        self
    }

    pub fn with_app_version(mut self, version: impl Into<String>) -> Self {
        self.app_version = Some(version.into());
        self
    }
}

pub(crate) struct ScanOutcome {
    pub files: Vec<PathBuf>,
    pub warnings: Vec<AdapterWarningCode>,
    pub missing: bool,
}

fn scan_dir(
    directory: &Path,
    extension: &str,
    files: &mut Vec<PathBuf>,
    warnings: &mut Vec<AdapterWarningCode>,
) {
    let Ok(entries) = fs::read_dir(directory) else {
        warnings.push(AdapterWarningCode::UnreadableEntry);
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let Ok(kind) = entry.file_type() else {
            warnings.push(AdapterWarningCode::UnreadableEntry);
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            scan_dir(&path, extension, files, warnings);
        } else if kind.is_file()
            && path
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case(extension))
        {
            files.push(path);
        }
    }
}

pub(crate) fn collect_history_files(path: &Path, extension: &str) -> ScanOutcome {
    let Ok(metadata) = fs::metadata(path) else {
        return ScanOutcome {
            files: Vec::new(),
            warnings: Vec::new(),
            missing: true,
        };
    };
    let mut files = Vec::new();
    let mut warnings = Vec::new();
    if metadata.is_file() {
        files.push(path.to_path_buf());
    } else if metadata.is_dir() {
        scan_dir(path, extension, &mut files, &mut warnings);
    }
    ScanOutcome {
        files,
        warnings,
        missing: false,
    }
}

pub(crate) fn read_history_file(path: &Path) -> Result<String, AdapterWarningCode> {
    let metadata = fs::metadata(path).map_err(|_| AdapterWarningCode::UnreadableEntry)?;
    if metadata.len() > MAX_HISTORY_FILE_BYTES {
        return Err(AdapterWarningCode::FileTooLarge);
    }
    let bytes = fs::read(path).map_err(|_| AdapterWarningCode::UnreadableEntry)?;
    String::from_utf8(bytes).map_err(|_| AdapterWarningCode::InvalidEncoding)
}
