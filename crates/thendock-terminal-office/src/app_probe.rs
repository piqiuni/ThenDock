use std::env;
use std::path::{Path, PathBuf};

use crate::probe::{AppInfo, AppProbe, FileProbe, ProbeError};
use crate::system_probe::SystemFileProbe;

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemAppProbe;

impl AppProbe for SystemAppProbe {
    fn probe(&self, app_id: &str) -> Result<AppInfo, ProbeError> {
        let Some(canonical) = canonical_app_id(app_id) else {
            return Ok(AppInfo::missing());
        };
        let executable_name = executable_name(canonical);
        let Some(executable) = find_executable(canonical, executable_name) else {
            return Ok(AppInfo::missing());
        };
        let (version, version_source) = probe_version(canonical, &executable);
        Ok(AppInfo::installed(executable, version, version_source))
    }
}

pub(crate) fn canonical_app_id(app_id: &str) -> Option<&'static str> {
    let normalized = app_id.trim().to_ascii_lowercase();
    let normalized = normalized.strip_suffix(".exe").unwrap_or(&normalized);
    match normalized {
        "powershell" | "pwsh" => Some("powershell"),
        "windows-terminal" | "windows_terminal" | "windowsterminal" | "wt" => {
            Some("windows-terminal")
        }
        "word" | "winword" | "microsoft word" => Some("word"),
        "excel" | "microsoft excel" => Some("excel"),
        "powerpoint" | "powerpnt" | "microsoft powerpoint" => Some("powerpoint"),
        _ => None,
    }
}

pub(crate) fn executable_name(canonical: &str) -> &'static str {
    #[cfg(windows)]
    {
        match canonical {
            "powershell" => "pwsh.exe",
            "windows-terminal" => "wt.exe",
            "word" => "WINWORD.EXE",
            "excel" => "EXCEL.EXE",
            "powerpoint" => "POWERPNT.EXE",
            _ => "",
        }
    }
    #[cfg(not(windows))]
    {
        match canonical {
            "powershell" => "pwsh",
            "windows-terminal" => "wt",
            "word" => "winword",
            "excel" => "excel",
            "powerpoint" => "powerpnt",
            _ => "",
        }
    }
}

fn find_executable(canonical: &str, executable_name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(path) = registry_app_path(executable_name) {
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(path) = known_candidates(canonical, executable_name)
        .into_iter()
        .find(|path| path.is_file())
    {
        return Some(path);
    }
    env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| env::split_paths(&paths).collect::<Vec<_>>())
        .map(|directory| directory.join(executable_name))
        .find(|path| path.is_file())
}

fn known_candidates(canonical: &str, executable_name: &str) -> Vec<PathBuf> {
    let program_files = env::var_os("ProgramFiles").map(PathBuf::from);
    let program_files_x86 = env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let local_app_data = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let mut candidates = Vec::new();
    match canonical {
        "powershell" => {
            if let Some(base) = &program_files {
                for folder in ["7", "7-preview", "6"] {
                    candidates.push(base.join("PowerShell").join(folder).join(executable_name));
                }
            }
            if let Some(base) = &local_app_data {
                candidates.push(
                    base.join("Microsoft")
                        .join("WindowsApps")
                        .join(executable_name),
                );
            }
        }
        "windows-terminal" => {
            if let Some(base) = &local_app_data {
                candidates.push(
                    base.join("Microsoft")
                        .join("WindowsApps")
                        .join(executable_name),
                );
            }
        }
        "word" | "excel" | "powerpoint" => {
            for base in [program_files.as_ref(), program_files_x86.as_ref()]
                .into_iter()
                .flatten()
            {
                for suffix in [
                    ["Microsoft Office", "root", "Office16"].as_slice(),
                    ["Microsoft Office", "Office16"].as_slice(),
                    ["Microsoft Office", "root", "Office15"].as_slice(),
                ] {
                    let mut path = base.clone();
                    for part in suffix {
                        path.push(part);
                    }
                    candidates.push(path.join(executable_name));
                }
            }
        }
        _ => {}
    }
    candidates
}

fn probe_version(canonical: &str, executable: &Path) -> (Option<String>, Option<String>) {
    if let Ok(Some(version)) = SystemFileProbe.file_version(executable) {
        return (
            Some(version),
            Some(if cfg!(windows) {
                "windows_file_version".to_owned()
            } else {
                "file_version".to_owned()
            }),
        );
    }
    if matches!(canonical, "word" | "excel" | "powerpoint") {
        if let Some(version) = registry_office_version() {
            return (Some(version), Some("windows_registry".to_owned()));
        }
    }
    (None, None)
}

#[cfg(windows)]
fn registry_app_path(executable_name: &str) -> Option<PathBuf> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    let paths = [
        format!(
            "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{executable_name}"
        ),
        format!(
            "SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{executable_name}"
        ),
    ];
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let root = RegKey::predef(hive);
        for path in &paths {
            let Ok(key) = root.open_subkey(path) else {
                continue;
            };
            let Ok(value) = key.get_value::<String, _>("") else {
                continue;
            };
            let trimmed = value.trim().trim_matches('"');
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn registry_app_path(_executable_name: &str) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn registry_office_version() -> Option<String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let root = RegKey::predef(hive);
        let Ok(key) = root.open_subkey("SOFTWARE\\Microsoft\\Office\\ClickToRun\\Configuration")
        else {
            continue;
        };
        if let Ok(version) = key.get_value::<String, _>("VersionToReport") {
            if !version.trim().is_empty() {
                return Some(version);
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn registry_office_version() -> Option<String> {
    None
}
