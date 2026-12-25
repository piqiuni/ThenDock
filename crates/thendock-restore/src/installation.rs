use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thendock_core::CoreResult;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AppKind {
    Chrome,
    Edge,
    DoubaoBrowser,
    VSCode,
    VSCodeInsiders,
    Zed,
    Obsidian,
    Zotero,
    FileExplorer,
}

impl AppKind {
    pub fn adapter_id(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Edge => "edge",
            Self::DoubaoBrowser => "doubao-browser",
            Self::VSCode => "vscode",
            Self::VSCodeInsiders => "vscode-insiders",
            Self::Zed => "zed",
            Self::Obsidian => "obsidian",
            Self::Zotero => "zotero",
            Self::FileExplorer => "file-explorer",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Chrome => "Google Chrome",
            Self::Edge => "Microsoft Edge",
            Self::DoubaoBrowser => "Doubao Browser",
            Self::VSCode => "Visual Studio Code",
            Self::VSCodeInsiders => "Visual Studio Code - Insiders",
            Self::Zed => "Zed",
            Self::Obsidian => "Obsidian",
            Self::Zotero => "Zotero",
            Self::FileExplorer => "Windows File Explorer",
        }
    }

    fn override_env(self) -> &'static str {
        match self {
            Self::Chrome => "THENDOCK_CHROME_PATH",
            Self::Edge => "THENDOCK_EDGE_PATH",
            Self::DoubaoBrowser => "THENDOCK_DOUBAO_BROWSER_PATH",
            Self::VSCode => "THENDOCK_VSCODE_PATH",
            Self::VSCodeInsiders => "THENDOCK_VSCODE_INSIDERS_PATH",
            Self::Zed => "THENDOCK_ZED_PATH",
            Self::Obsidian => "THENDOCK_OBSIDIAN_PATH",
            Self::Zotero => "THENDOCK_ZOTERO_PATH",
            Self::FileExplorer => "THENDOCK_EXPLORER_PATH",
        }
    }

    fn executable_names(self) -> &'static [&'static str] {
        match self {
            Self::Chrome => &["chrome.exe", "chrome"],
            Self::Edge => &["msedge.exe", "msedge"],
            Self::DoubaoBrowser => &["DoubaoBrowser.exe", "doubaobrowser.exe"],
            // Prefer the native executable over the .cmd shim on Windows.
            Self::VSCode => &["Code.exe", "code.exe", "code"],
            Self::VSCodeInsiders => &[
                "Code - Insiders.exe",
                "code - insiders.exe",
                "code-insiders",
            ],
            Self::Zed => &["zed.exe", "Zed.exe", "zed"],
            Self::Obsidian => &["Obsidian.exe", "obsidian.exe", "obsidian"],
            Self::Zotero => &["zotero.exe", "Zotero.exe", "zotero"],
            Self::FileExplorer => &["explorer.exe"],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallationInfo {
    pub installed: bool,
    pub executable: Option<PathBuf>,
    pub version: Option<String>,
    pub source: Option<String>,
    pub detail: Option<String>,
}

impl InstallationInfo {
    pub fn missing(detail: impl Into<String>) -> Self {
        Self {
            installed: false,
            executable: None,
            version: None,
            source: None,
            detail: Some(detail.into()),
        }
    }

    pub fn installed(
        executable: impl Into<PathBuf>,
        version: Option<String>,
        source: impl Into<String>,
    ) -> Self {
        Self {
            installed: true,
            executable: Some(executable.into()),
            version,
            source: Some(source.into()),
            detail: None,
        }
    }
}

pub trait InstallationProbe: Send + Sync {
    fn probe(&self, app: AppKind) -> CoreResult<InstallationInfo>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemInstallationProbe;

impl InstallationProbe for SystemInstallationProbe {
    fn probe(&self, app: AppKind) -> CoreResult<InstallationInfo> {
        if let Some(path) = env::var_os(app.override_env()).map(PathBuf::from) {
            if path.is_file() {
                let version = detect_version(app, &path);
                return Ok(InstallationInfo::installed(path, version, "env"));
            }
        }

        for (path, source) in common_paths(app) {
            if path.is_file() {
                let version = detect_version(app, &path);
                return Ok(InstallationInfo::installed(path, version, source));
            }
        }

        for directory in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
            for name in app.executable_names() {
                let candidate = directory.join(name);
                if candidate.is_file() {
                    let version = detect_version(app, &candidate);
                    return Ok(InstallationInfo::installed(candidate, version, "PATH"));
                }
            }
        }

        Ok(InstallationInfo::missing(format!(
            "{} executable was not found in common locations or PATH",
            app.display_name()
        )))
    }
}

fn common_paths(app: AppKind) -> Vec<(PathBuf, &'static str)> {
    let mut roots = Vec::new();
    for variable in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(root) = env::var_os(variable) {
            roots.push(PathBuf::from(root));
        }
    }
    let mut paths = Vec::new();
    for root in roots {
        match app {
            AppKind::Chrome => {
                paths.push((
                    root.join("Google/Chrome/Application/chrome.exe"),
                    "common_path",
                ));
            }
            AppKind::Edge => {
                paths.push((
                    root.join("Microsoft/Edge/Application/msedge.exe"),
                    "common_path",
                ));
            }
            AppKind::DoubaoBrowser => {
                paths.push((
                    root.join("DoubaoBrowser/Application/DoubaoBrowser.exe"),
                    "common_path",
                ));
                paths.push((
                    root.join("ByteDance/DoubaoBrowser/Application/DoubaoBrowser.exe"),
                    "common_path",
                ));
                paths.push((
                    root.join("Programs/DoubaoBrowser/Application/DoubaoBrowser.exe"),
                    "common_path",
                ));
            }
            AppKind::VSCode => {
                paths.push((
                    root.join("Programs/Microsoft VS Code/Code.exe"),
                    "common_path",
                ));
                paths.push((root.join("Microsoft VS Code/Code.exe"), "common_path"));
            }
            AppKind::VSCodeInsiders => {
                paths.push((
                    root.join("Programs/Microsoft VS Code Insiders/Code - Insiders.exe"),
                    "common_path",
                ));
                paths.push((
                    root.join("Microsoft VS Code Insiders/Code - Insiders.exe"),
                    "common_path",
                ));
            }
            AppKind::Zed => {
                paths.push((root.join("Programs/Zed/Zed.exe"), "common_path"));
                paths.push((root.join("Programs/Zed/bin/zed.exe"), "common_path"));
                paths.push((root.join("Zed/Zed.exe"), "common_path"));
            }
            AppKind::Obsidian => {
                paths.push((root.join("Obsidian/Obsidian.exe"), "common_path"));
                paths.push((root.join("Programs/Obsidian/Obsidian.exe"), "common_path"));
            }
            AppKind::Zotero => {
                paths.push((root.join("Zotero/zotero.exe"), "common_path"));
                paths.push((root.join("Programs/Zotero/zotero.exe"), "common_path"));
            }
            AppKind::FileExplorer => {
                if let Some(sys_root) = env::var_os("SystemRoot") {
                    paths.push((PathBuf::from(sys_root).join("explorer.exe"), "system_root"));
                }
                paths.push((PathBuf::from(r"C:\Windows\explorer.exe"), "common_path"));
            }
        }
    }
    paths
}

fn detect_version(app: AppKind, executable: &Path) -> Option<String> {
    match app {
        AppKind::VSCode | AppKind::VSCodeInsiders => vscode_package_version(executable),
        AppKind::Chrome | AppKind::Edge | AppKind::DoubaoBrowser => version_directory(executable),
        AppKind::Zed | AppKind::Obsidian | AppKind::Zotero | AppKind::FileExplorer => None,
    }
}

fn version_directory(executable: &Path) -> Option<String> {
    let app_dir = executable.parent()?;
    let mut best: Option<(Vec<u64>, String)> = None;
    for entry in fs::read_dir(app_dir).ok()?.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(parts) = name
            .split('.')
            .map(str::parse)
            .collect::<Result<Vec<u64>, _>>()
        else {
            continue;
        };
        if parts.is_empty() {
            continue;
        }
        let key = parts;
        if best.as_ref().map_or(true, |(current, _)| key > *current) {
            best = Some((key, name));
        }
    }
    best.map(|(_, name)| name)
}

fn vscode_package_version(executable: &Path) -> Option<String> {
    let root = executable.parent()?;
    for relative in [
        "resources/app/package.json",
        "../../resources/app/package.json",
    ] {
        let Ok(text) = fs::read_to_string(root.join(relative)) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if let Some(version) = value.get("version").and_then(|v| v.as_str()) {
            return Some(version.to_owned());
        }
    }
    None
}
