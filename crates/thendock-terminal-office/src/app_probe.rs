use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use crate::probe::{AppInfo, AppProbe, FileProbe, OfficeSuite, OfficeSuiteSelection, ProbeError};
use crate::system_probe::SystemFileProbe;

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemAppProbe;

impl AppProbe for SystemAppProbe {
    fn probe(&self, app_id: &str) -> Result<AppInfo, ProbeError> {
        let selection = OfficeSuiteSelection::from_environment()
            .map_err(|error| ProbeError::new(error.to_string()))?;
        probe_with_selection(app_id, selection)
    }
}

/// System app probe whose Office suite selection is resolved dynamically at
/// probe time (while still letting `THENDOCK_OFFICE_SUITE` override it).
pub struct DynamicOfficeSuiteAppProbe {
    preference: Arc<dyn Fn() -> OfficeSuiteSelection + Send + Sync>,
}

impl DynamicOfficeSuiteAppProbe {
    pub fn new(preference: Arc<dyn Fn() -> OfficeSuiteSelection + Send + Sync>) -> Self {
        Self { preference }
    }
}

impl AppProbe for DynamicOfficeSuiteAppProbe {
    fn probe(&self, app_id: &str) -> Result<AppInfo, ProbeError> {
        let selection = OfficeSuiteSelection::from_environment_or((self.preference)())
            .map_err(|error| ProbeError::new(error.to_string()))?;
        probe_with_selection(app_id, selection)
    }
}

fn probe_with_selection(
    app_id: &str,
    selection: OfficeSuiteSelection,
) -> Result<AppInfo, ProbeError> {
    let Some(canonical) = canonical_app_id(app_id) else {
        return Ok(AppInfo::missing());
    };
    if is_office_app(canonical) {
        let selected = select_office_installation(
            selection,
            || find_microsoft_executable(canonical),
            || find_wps_executable(canonical),
        );
        let Some((suite, executable)) = selected else {
            return Ok(AppInfo::missing());
        };
        let (version, version_source) = probe_version(&executable, Some(suite));
        return Ok(AppInfo::installed_in_suite(
            executable,
            version,
            version_source,
            suite,
        ));
    }
    let executable_name = executable_name(canonical);
    let Some(executable) = find_generic_executable(canonical, executable_name) else {
        return Ok(AppInfo::missing());
    };
    let (version, version_source) = probe_version(&executable, None);
    Ok(AppInfo::installed(executable, version, version_source))
}

pub(crate) fn canonical_app_id(app_id: &str) -> Option<&'static str> {
    let normalized = app_id.trim().to_ascii_lowercase();
    let normalized = normalized.strip_suffix(".exe").unwrap_or(&normalized);
    match normalized {
        "powershell" | "pwsh" => Some("powershell"),
        "windows-terminal" | "windows_terminal" | "windowsterminal" | "wt" => {
            Some("windows-terminal")
        }
        "wsl" | "wslhost" => Some("wsl"),
        "tabby" => Some("tabby"),
        "pebrel" => Some("pebrel"),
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
            "wsl" => "wsl.exe",
            "tabby" => "Tabby.exe",
            "pebrel" => "pebrel.exe",
            _ => "",
        }
    }
    #[cfg(not(windows))]
    {
        match canonical {
            "powershell" => "pwsh",
            "windows-terminal" => "wt",
            "wsl" => "wsl",
            "tabby" => "tabby",
            "pebrel" => "pebrel",
            _ => "",
        }
    }
}

fn is_office_app(canonical: &str) -> bool {
    matches!(canonical, "word" | "excel" | "powerpoint")
}

fn select_office_installation<M, W>(
    selection: OfficeSuiteSelection,
    microsoft: M,
    wps: W,
) -> Option<(OfficeSuite, PathBuf)>
where
    M: FnOnce() -> Option<PathBuf>,
    W: FnOnce() -> Option<PathBuf>,
{
    match selection {
        OfficeSuiteSelection::Microsoft => microsoft().map(|path| (OfficeSuite::Microsoft, path)),
        OfficeSuiteSelection::Wps => wps().map(|path| (OfficeSuite::Wps, path)),
        OfficeSuiteSelection::Auto => microsoft()
            .map(|path| (OfficeSuite::Microsoft, path))
            .or_else(|| wps().map(|path| (OfficeSuite::Wps, path))),
    }
}

fn find_generic_executable(canonical: &str, executable_name: &str) -> Option<PathBuf> {
    if let Some(path) = registry_app_paths(executable_name)
        .into_iter()
        .find(|path| path.is_file())
    {
        return Some(path);
    }
    if let Some(path) = known_generic_candidates(canonical, executable_name)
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

fn known_generic_candidates(canonical: &str, executable_name: &str) -> Vec<PathBuf> {
    let program_files = env::var_os("ProgramFiles").map(PathBuf::from);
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
        "wsl" => {
            if let Some(root) = env::var_os("SystemRoot").map(PathBuf::from) {
                candidates.push(root.join("System32").join(executable_name));
            }
            candidates.push(PathBuf::from(r"C:\Windows\System32").join(executable_name));
        }
        "tabby" => {
            for base in [&program_files, &local_app_data].into_iter().flatten() {
                candidates.push(base.join("Programs").join("Tabby").join(executable_name));
                candidates.push(base.join("Tabby").join(executable_name));
            }
        }
        "pebrel" => {
            for base in [&program_files, &local_app_data].into_iter().flatten() {
                candidates.push(base.join("Programs").join("Pebrel").join(executable_name));
                candidates.push(base.join("Pebrel").join(executable_name));
            }
        }
        _ => {}
    }
    candidates
}

fn microsoft_executable_name(canonical: &str) -> &'static str {
    #[cfg(windows)]
    {
        match canonical {
            "word" => "WINWORD.EXE",
            "excel" => "EXCEL.EXE",
            "powerpoint" => "POWERPNT.EXE",
            _ => "",
        }
    }
    #[cfg(not(windows))]
    {
        match canonical {
            "word" => "winword",
            "excel" => "excel",
            "powerpoint" => "powerpnt",
            _ => "",
        }
    }
}

fn wps_executable_name(canonical: &str) -> &'static str {
    #[cfg(windows)]
    {
        match canonical {
            "word" => "wps.exe",
            "excel" => "et.exe",
            "powerpoint" => "wpp.exe",
            _ => "",
        }
    }
    #[cfg(not(windows))]
    {
        match canonical {
            "word" => "wps",
            "excel" => "et",
            "powerpoint" => "wpp",
            _ => "",
        }
    }
}

fn wps_prog_id(canonical: &str) -> &'static str {
    match canonical {
        "word" => "KWPS.Application",
        "excel" => "KET.Application",
        "powerpoint" => "KWPP.Application",
        _ => "",
    }
}

fn find_microsoft_executable(canonical: &str) -> Option<PathBuf> {
    let executable_name = microsoft_executable_name(canonical);
    if let Some(path) = registry_app_paths(executable_name)
        .into_iter()
        .find(|path| matches_microsoft_executable(canonical, path) && path.is_file())
    {
        return Some(path);
    }
    known_microsoft_candidates(executable_name)
        .into_iter()
        .find(|path| path.is_file())
        .or_else(|| {
            env::var_os("PATH")
                .into_iter()
                .flat_map(|paths| env::split_paths(&paths).collect::<Vec<_>>())
                .map(|directory| directory.join(executable_name))
                .find(|path| path.is_file())
        })
}

fn known_microsoft_candidates(executable_name: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let program_files = env::var_os("ProgramFiles").map(PathBuf::from);
    let program_files_x86 = env::var_os("ProgramFiles(x86)").map(PathBuf::from);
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
    candidates
}

fn matches_microsoft_executable(canonical: &str, path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(microsoft_executable_name(canonical)))
}

fn find_wps_executable(canonical: &str) -> Option<PathBuf> {
    let executable_name = wps_executable_name(canonical);
    for registry_name in [executable_name, "ksolaunch.exe"] {
        if let Some(candidate) = registry_app_paths(registry_name)
            .into_iter()
            .find_map(|path| resolve_wps_server_path(&path, executable_name))
        {
            return Some(candidate);
        }
    }
    #[cfg(windows)]
    {
        if let Some(candidate) = registry_wps_local_server(canonical)
            .and_then(|path| resolve_wps_server_path(&path, executable_name))
        {
            return Some(candidate);
        }
    }
    if let Some(path) = wps_candidate_paths(&wps_install_roots(), executable_name)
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

fn wps_install_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for variable in [
        "ProgramW6432",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "LOCALAPPDATA",
    ] {
        if let Some(path) = env::var_os(variable).map(PathBuf::from) {
            if !roots.iter().any(|existing: &PathBuf| {
                existing
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&path.to_string_lossy())
            }) {
                roots.push(path);
            }
        }
    }
    roots
}

fn wps_candidate_paths(roots: &[PathBuf], executable_name: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for root in roots {
        let install_root = root.join("Kingsoft").join("WPS Office");
        candidates.push(install_root.join("office6").join(executable_name));
        if let Ok(entries) = fs::read_dir(&install_root) {
            let mut versions: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            versions.sort_by_key(|path| std::cmp::Reverse(natural_version_key(path)));
            candidates.extend(
                versions
                    .into_iter()
                    .map(|version| version.join("office6").join(executable_name)),
            );
        }
        candidates.push(
            root.join("WPS Office")
                .join("office6")
                .join(executable_name),
        );
    }
    candidates
}

fn natural_version_key(path: &Path) -> (Vec<u64>, String) {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let parts = name
        .split('.')
        .map_while(|part| part.parse::<u64>().ok())
        .collect();
    (parts, name.to_owned())
}

fn resolve_wps_server_path(path: &Path, executable_name: &str) -> Option<PathBuf> {
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(executable_name))
        && path.is_file()
    {
        return Some(path.to_path_buf());
    }
    let parent = path.parent()?;
    let mut candidates = vec![
        parent.join("office6").join(executable_name),
        parent.join(executable_name),
    ];
    if let Some(grandparent) = parent.parent() {
        candidates.push(grandparent.join("office6").join(executable_name));
        candidates.push(
            grandparent
                .join("WPS Office")
                .join("office6")
                .join(executable_name),
        );
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

fn probe_version(
    executable: &Path,
    office_suite: Option<OfficeSuite>,
) -> (Option<String>, Option<String>) {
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
    if let Some(version) = office_registry_version_fallback(office_suite, registry_office_version) {
        return (Some(version), Some("windows_registry".to_owned()));
    }
    (None, None)
}

fn office_registry_version_fallback(
    office_suite: Option<OfficeSuite>,
    lookup: impl FnOnce() -> Option<String>,
) -> Option<String> {
    (office_suite == Some(OfficeSuite::Microsoft))
        .then(lookup)
        .flatten()
}

#[cfg(windows)]
fn registry_app_paths(executable_name: &str) -> Vec<PathBuf> {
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
    let mut paths_found = Vec::new();
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let root = RegKey::predef(hive);
        for path in &paths {
            let Ok(key) = root.open_subkey(path) else {
                continue;
            };
            let Ok(value) = key.get_value::<String, _>("") else {
                continue;
            };
            if let Some(path) = executable_from_local_server(&value) {
                paths_found.push(path);
            }
        }
    }
    paths_found
}

#[cfg(not(windows))]
fn registry_app_paths(_executable_name: &str) -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(windows)]
fn registry_wps_local_server(canonical: &str) -> Option<PathBuf> {
    wps_local_server_path_with_lookup(canonical, &registry_class_string)
}

#[cfg(windows)]
fn wps_local_server_path_with_lookup(
    canonical: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    let prog_id = wps_prog_id(canonical);
    if prog_id.is_empty() {
        return None;
    }
    let mut candidates = Vec::new();
    let cur_version_path = format!("{prog_id}\\CurVer");
    if let Some(cur_version) = lookup(&cur_version_path) {
        let trimmed = cur_version.trim().trim_matches('"');
        if !trimmed.is_empty() {
            candidates.push(trimmed.to_owned());
        }
    }
    candidates.push(prog_id.to_owned());
    for candidate in candidates {
        let Some(clsid) = lookup(&format!("{candidate}\\CLSID")) else {
            continue;
        };
        let clsid = clsid.trim().trim_matches('"');
        if clsid.is_empty() {
            continue;
        }
        let Some(server) = lookup(&format!("CLSID\\{clsid}\\LocalServer32")) else {
            continue;
        };
        if let Some(path) = executable_from_local_server(&server) {
            return Some(path);
        }
    }
    None
}

#[cfg(windows)]
fn registry_class_string(path: &str) -> Option<String> {
    use winreg::enums::{HKEY_CLASSES_ROOT, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
    use winreg::RegKey;

    for flags in [
        KEY_READ | KEY_WOW64_64KEY,
        KEY_READ | KEY_WOW64_32KEY,
        KEY_READ,
    ] {
        let root = RegKey::predef(HKEY_CLASSES_ROOT);
        let Ok(key) = root.open_subkey_with_flags(path, flags) else {
            continue;
        };
        let Ok(value) = key.get_value::<String, _>("") else {
            continue;
        };
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    None
}

#[cfg(not(windows))]
fn registry_wps_local_server(_canonical: &str) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn executable_from_local_server(command: &str) -> Option<PathBuf> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let executable = if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        &rest[..end]
    } else {
        let lower = trimmed.to_ascii_lowercase();
        let end = lower
            .find(".exe")
            .map(|index| index + 4)
            .unwrap_or_else(|| trimmed.find(char::is_whitespace).unwrap_or(trimmed.len()));
        &trimmed[..end]
    };
    let path = PathBuf::from(executable.trim());
    path.is_absolute().then_some(path)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn office_suite_selection_defaults_to_auto_and_rejects_unknown_values() {
        assert_eq!(
            OfficeSuiteSelection::parse(None).unwrap(),
            OfficeSuiteSelection::Auto
        );
        assert_eq!(
            OfficeSuiteSelection::parse(Some("  ")).unwrap(),
            OfficeSuiteSelection::Auto
        );
        assert_eq!(
            OfficeSuiteSelection::parse(Some(" AUTO ")).unwrap(),
            OfficeSuiteSelection::Auto
        );
        assert_eq!(
            OfficeSuiteSelection::parse(Some("microsoft")).unwrap(),
            OfficeSuiteSelection::Microsoft
        );
        assert_eq!(
            OfficeSuiteSelection::parse(Some("WPS")).unwrap(),
            OfficeSuiteSelection::Wps
        );
        let error = OfficeSuiteSelection::parse(Some("kingsoft")).unwrap_err();
        assert!(error.to_string().contains("THENDOCK_OFFICE_SUITE"));
        assert!(error
            .to_string()
            .contains("expected auto, microsoft or wps"));
        assert!(!error.to_string().contains("Kingsoft"));
    }

    #[test]
    fn automatic_discovery_prefers_microsoft_and_explicit_suites_never_fall_back() {
        let microsoft = || Some(PathBuf::from(r"C:\Synthetic\WINWORD.EXE"));
        let wps = || Some(PathBuf::from(r"C:\Synthetic\wps.exe"));
        assert_eq!(
            select_office_installation(OfficeSuiteSelection::Auto, microsoft, wps),
            Some((
                OfficeSuite::Microsoft,
                PathBuf::from(r"C:\Synthetic\WINWORD.EXE")
            ))
        );
        assert_eq!(
            select_office_installation(OfficeSuiteSelection::Auto, || None, wps),
            Some((OfficeSuite::Wps, PathBuf::from(r"C:\Synthetic\wps.exe")))
        );
        assert_eq!(
            select_office_installation(OfficeSuiteSelection::Auto, || None, || None),
            None
        );
        assert_eq!(
            select_office_installation(OfficeSuiteSelection::Microsoft, || None, wps),
            None
        );
        assert_eq!(
            select_office_installation(OfficeSuiteSelection::Microsoft, microsoft, || None),
            Some((
                OfficeSuite::Microsoft,
                PathBuf::from(r"C:\Synthetic\WINWORD.EXE")
            ))
        );
        assert_eq!(
            select_office_installation(OfficeSuiteSelection::Wps, microsoft, || None),
            None
        );
        assert_eq!(
            select_office_installation(OfficeSuiteSelection::Wps, microsoft, wps),
            Some((OfficeSuite::Wps, PathBuf::from(r"C:\Synthetic\wps.exe")))
        );
    }

    #[test]
    fn wps_candidate_discovery_uses_versioned_public_install_roots() {
        let temp = tempfile::tempdir().unwrap();
        let install = temp.path().join("Kingsoft").join("WPS Office");
        let old = install.join("11.2.0.1").join("office6");
        let new = install.join("12.1.0.30323").join("office6");
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(old.join("wps.exe"), b"synthetic old").unwrap();
        fs::write(new.join("wps.exe"), b"synthetic new").unwrap();
        let candidates = wps_candidate_paths(&[temp.path().to_path_buf()], "wps.exe");
        let existing = candidates
            .into_iter()
            .find(|path| path.is_file())
            .expect("versioned WPS candidate");
        assert_eq!(existing, new.join("wps.exe"));
    }

    #[cfg(windows)]
    #[test]
    fn wps_launcher_resolves_to_the_expected_office6_executable() {
        let temp = tempfile::tempdir().unwrap();
        let version = temp.path().join("12.1.0.30323");
        let office6 = version.join("office6");
        fs::create_dir_all(&office6).unwrap();
        let launcher = version.join("ksolaunch.exe");
        fs::write(&launcher, b"synthetic launcher").unwrap();
        fs::write(office6.join("wps.exe"), b"synthetic writer").unwrap();
        assert_eq!(
            resolve_wps_server_path(&launcher, "wps.exe"),
            Some(office6.join("wps.exe"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn local_server_commands_are_parsed_as_executable_and_arguments() {
        assert_eq!(
            executable_from_local_server(r#""C:\Synthetic\WPS\office6\wps.exe" /Automation"#),
            Some(PathBuf::from(r"C:\Synthetic\WPS\office6\wps.exe"))
        );
        assert_eq!(
            executable_from_local_server(r"C:\Synthetic\WPS\office6\et.exe /Embedding"),
            Some(PathBuf::from(r"C:\Synthetic\WPS\office6\et.exe"))
        );
        assert_eq!(
            executable_from_local_server(r"relative\wps.exe /Automation"),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn wps_com_local_server_lookup_uses_suite_specific_progids() {
        assert_eq!(wps_prog_id("word"), "KWPS.Application");
        assert_eq!(wps_prog_id("excel"), "KET.Application");
        assert_eq!(wps_prog_id("powerpoint"), "KWPP.Application");
        let lookup = |path: &str| match path {
            r"KWPS.Application\CLSID" => Some("{WPS-WRITER-CLSID}".to_owned()),
            r"CLSID\{WPS-WRITER-CLSID}\LocalServer32" => Some(
                r#""C:\Synthetic\WPS Office\12.1.0.30323\office6\wps.exe" /Automation"#.to_owned(),
            ),
            _ => None,
        };
        assert_eq!(
            wps_local_server_path_with_lookup("word", &lookup),
            Some(PathBuf::from(
                r"C:\Synthetic\WPS Office\12.1.0.30323\office6\wps.exe"
            ))
        );
    }

    #[test]
    fn microsoft_registry_version_fallback_is_never_used_for_wps() {
        let called = Cell::new(false);
        let version = office_registry_version_fallback(Some(OfficeSuite::Wps), || {
            called.set(true);
            Some("16.0.0.1".to_owned())
        });
        assert_eq!(version, None);
        assert!(!called.get());

        let version = office_registry_version_fallback(Some(OfficeSuite::Microsoft), || {
            Some("16.0.0.1".to_owned())
        });
        assert_eq!(version.as_deref(), Some("16.0.0.1"));
    }

    #[test]
    fn from_environment_or_uses_fallback_when_env_unset_and_env_takes_precedence() {
        // Test the pure selection helper without mutating process env concurrently.
        let fallback = OfficeSuiteSelection::Wps;
        assert_eq!(
            select_office_installation(
                fallback,
                || Some(PathBuf::from(r"C:\Synthetic\WINWORD.EXE")),
                || Some(PathBuf::from(r"C:\Synthetic\wps.exe")),
            ),
            Some((OfficeSuite::Wps, PathBuf::from(r"C:\Synthetic\wps.exe")))
        );
        if std::env::var_os(crate::probe::OFFICE_SUITE_ENV).is_none() {
            assert_eq!(
                OfficeSuiteSelection::from_environment_or(OfficeSuiteSelection::Wps).unwrap(),
                OfficeSuiteSelection::Wps
            );
            assert_eq!(
                OfficeSuiteSelection::from_environment_or(OfficeSuiteSelection::Microsoft).unwrap(),
                OfficeSuiteSelection::Microsoft
            );
        }
        let probe = DynamicOfficeSuiteAppProbe::new(Arc::new(|| OfficeSuiteSelection::Wps));
        assert!(!probe.probe("unknown-app").unwrap().installed);
    }
}
