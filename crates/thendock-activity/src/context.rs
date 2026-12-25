//! Bounded foreground context extraction for live restore targets and website privacy facts.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use thendock_core::RestoreTarget;

/// Extracts a conservative, privacy-aware `RestoreTarget` for the currently
/// focused window without issuing any external calls or inventing missing data.
pub fn extract_live_restore_target(
    app: &str,
    title: Option<&str>,
    cmdline_args: &[String],
    browser_url: Option<&str>,
    path_exists: impl Fn(&Path) -> bool,
) -> Option<RestoreTarget> {
    let app_key = normalize_app_key(app);
    match app_key.as_str() {
        "chrome"
        | "google chrome"
        | "msedge"
        | "edge"
        | "microsoft edge"
        | "doubaobrowser"
        | "doubao_browser"
        | "doubao-browser"
        | "doubao browser"
        | "\u{8c46}\u{5305}\u{6d4f}\u{89c8}\u{5668}" => {
            let canonical = if matches!(app_key.as_str(), "chrome" | "google chrome") {
                "chrome"
            } else if matches!(
                app_key.as_str(),
                "doubaobrowser"
                    | "doubao_browser"
                    | "doubao-browser"
                    | "doubao browser"
                    | "\u{8c46}\u{5305}\u{6d4f}\u{89c8}\u{5668}"
            ) {
                "doubao-browser"
            } else {
                "edge"
            };
            extract_browser_target(canonical, title, cmdline_args, browser_url, &path_exists)
        }
        "zed" | "zed-editor" | "zed editor" => extract_zed_target(cmdline_args, &path_exists),
        "code"
        | "code - insiders"
        | "code-insiders"
        | "vscode"
        | "vscode-insiders"
        | "visual studio code"
        | "visual studio code - insiders" => {
            extract_vscode_target(&app_key, cmdline_args, &path_exists)
        }
        "winword" | "word" | "excel" | "powerpnt" | "powerpoint" | "wps" | "et" | "wpp" => {
            extract_office_target(&app_key, cmdline_args, &path_exists)
        }
        "windowsterminal" | "wt" | "pwsh" | "powershell" | "tabby" | "pebrel" => {
            let canonical = match app_key.as_str() {
                "windowsterminal" | "wt" => "windows-terminal",
                "tabby" => "tabby",
                "pebrel" => "pebrel",
                _ => "powershell",
            };
            extract_terminal_target(canonical, title, cmdline_args, &path_exists)
        }
        "wsl" | "wslhost" => extract_wsl_target(cmdline_args, &path_exists),
        "explorer" => extract_explorer_target(cmdline_args, browser_url, &path_exists),
        "obsidian" => extract_obsidian_target(title, cmdline_args, &path_exists),
        "zotero" => extract_zotero_target(title, cmdline_args, &path_exists),
        "blender"
        | "fusion360"
        | "fusion"
        | "autodesk fusion"
        | "bambu-studio"
        | "bambu_studio"
        | "bambustudio"
        | "lightroom"
        | "lightroomcc"
        | "adobe lightroom"
        | "adobe lightroom classic"
        | "texworks" => extract_creative_project_target(&app_key, cmdline_args, &path_exists),
        _ => None,
    }
}

fn normalize_app_key(app: &str) -> String {
    let trimmed = app.trim().to_ascii_lowercase();
    trimmed
        .strip_suffix(".exe")
        .unwrap_or(&trimmed)
        .trim()
        .to_owned()
}

fn contains_private_browser_marker(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("incognito")
        || lower.contains("inprivate")
        || value.contains("\u{65e0}\u{75d5}")
        || value.contains("\u{9690}\u{79c1}\u{6a21}\u{5f0f}")
        || value.contains("\u{9690}\u{79c1}\u{6d4f}\u{89c8}")
        || value.contains("\u{9690}\u{79c1}\u{7a97}\u{53e3}")
        || value.contains("\u{79c1}\u{5bc6}\u{6d4f}\u{89c8}")
}

fn valid_http_url(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty()
        || value.chars().any(char::is_control)
        || value.chars().any(char::is_whitespace)
    {
        return None;
    }
    let lower = value.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..host_end];
    if host.is_empty() || host.starts_with(':') || host.contains('@') {
        return None;
    }
    Some(value.to_owned())
}

fn valid_profile_name(raw: &str) -> bool {
    let value = raw.trim();
    !value.is_empty()
        && value.len() <= 64
        && !value.contains("..")
        && !value.contains('/')
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '.'))
}

fn split_option<'a>(arg: &'a str, flag: &str) -> Option<Option<&'a str>> {
    if arg.eq_ignore_ascii_case(flag) {
        Some(None)
    } else if arg.len() > flag.len()
        && arg[..flag.len()].eq_ignore_ascii_case(flag)
        && arg.as_bytes()[flag.len()] == b'='
    {
        Some(Some(&arg[flag.len() + 1..]))
    } else {
        None
    }
}

fn extract_browser_target(
    canonical_app: &str,
    title: Option<&str>,
    cmdline_args: &[String],
    browser_url: Option<&str>,
    path_exists: &impl Fn(&Path) -> bool,
) -> Option<RestoreTarget> {
    if title.is_some_and(contains_private_browser_marker) {
        return None;
    }
    let url = browser_url.and_then(valid_http_url)?;
    let mut profile: Option<String> = None;
    let mut profile_conflict = false;
    let mut user_data_dir: Option<String> = None;
    let mut index = 1_usize;
    while index < cmdline_args.len() {
        let arg = cmdline_args[index].as_str();
        if let Some(inline) =
            split_option(arg, "--incognito").or_else(|| split_option(arg, "--inprivate"))
        {
            inline?;
        }
        if let Some(inline) = split_option(arg, "--profile-directory") {
            let value = inline.or_else(|| {
                index += 1;
                cmdline_args.get(index).map(String::as_str)
            });
            match value.filter(|v| valid_profile_name(v)) {
                Some(v) => {
                    let trimmed = v.trim().to_owned();
                    if profile
                        .as_deref()
                        .is_some_and(|existing| existing != trimmed)
                    {
                        profile_conflict = true;
                    } else {
                        profile = Some(trimmed);
                    }
                }
                None => profile_conflict = true,
            }
        } else if let Some(inline) = split_option(arg, "--user-data-dir") {
            let value = inline.or_else(|| {
                index += 1;
                cmdline_args.get(index).map(String::as_str)
            });
            if let Some(v) = value
                .map(str::trim)
                .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
            {
                if path_exists(Path::new(v)) {
                    user_data_dir = Some(v.to_owned());
                }
            }
        }
        index += 1;
    }
    if profile_conflict {
        profile = None;
    }
    let mut metadata = Map::new();
    if let Some(dir) = user_data_dir {
        metadata.insert("user_data_dir".to_owned(), Value::String(dir));
    }
    Some(RestoreTarget {
        kind: "url".to_owned(),
        value: url,
        app: Some(canonical_app.to_owned()),
        profile,
        metadata: Value::Object(metadata),
        ..RestoreTarget::default()
    })
}

fn extract_vscode_target(
    app_key: &str,
    cmdline_args: &[String],
    path_exists: &impl Fn(&Path) -> bool,
) -> Option<RestoreTarget> {
    let mut profile: Option<String> = None;
    let mut user_data_dir: Option<String> = None;
    let mut workspace_files = Vec::<PathBuf>::new();
    let mut paths = Vec::<PathBuf>::new();
    let mut index = 1_usize;
    while index < cmdline_args.len() {
        let arg = cmdline_args[index].as_str();
        if let Some(inline) = split_option(arg, "--profile") {
            let value = inline.or_else(|| {
                index += 1;
                cmdline_args.get(index).map(String::as_str)
            });
            if let Some(v) = value.filter(|v| valid_profile_name(v)) {
                profile = Some(v.trim().to_owned());
            }
        } else if let Some(inline) = split_option(arg, "--user-data-dir") {
            let value = inline.or_else(|| {
                index += 1;
                cmdline_args.get(index).map(String::as_str)
            });
            if let Some(v) = value
                .map(str::trim)
                .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
            {
                if path_exists(Path::new(v)) {
                    user_data_dir = Some(v.to_owned());
                }
            }
        } else if arg == "--goto" || arg == "-g" {
            index += 1;
            if let Some(raw) = cmdline_args.get(index) {
                let candidate = strip_vscode_goto_suffix(raw);
                let path = Path::new(candidate);
                if looks_absolute_path(candidate) && path_exists(path) {
                    paths.push(path.to_path_buf());
                }
            }
        } else if arg.starts_with('-') {
            if matches!(
                arg,
                "--folder-uri" | "--file-uri" | "--locale" | "--extensions-dir" | "--log"
            ) {
                index += 1;
            }
        } else if looks_absolute_path(arg) {
            let path = Path::new(arg);
            if path_exists(path) {
                if arg.to_ascii_lowercase().ends_with(".code-workspace") {
                    workspace_files.push(path.to_path_buf());
                } else {
                    paths.push(path.to_path_buf());
                }
            }
        }
        index += 1;
    }

    let mut metadata = Map::new();
    if let Some(dir) = user_data_dir {
        metadata.insert("user_data_dir".to_owned(), Value::String(dir));
    }
    if app_key.contains("insiders") {
        metadata.insert("channel".to_owned(), Value::String("insiders".to_owned()));
    }

    if workspace_files.len() == 1 {
        let value = workspace_files[0].to_string_lossy().into_owned();
        return Some(RestoreTarget {
            kind: "workspace".to_owned(),
            value: value.clone(),
            app: Some("vscode".to_owned()),
            profile,
            workspace_root: workspace_files[0]
                .parent()
                .map(|p| p.to_string_lossy().into_owned()),
            metadata: Value::Object(metadata),
            ..RestoreTarget::default()
        });
    }
    if paths.len() == 1 {
        let path = &paths[0];
        let is_file = path.extension().is_some();
        let value = path.to_string_lossy().into_owned();
        return Some(RestoreTarget {
            kind: if is_file { "file" } else { "workspace" }.to_owned(),
            value: value.clone(),
            app: Some("vscode".to_owned()),
            profile,
            workspace_root: if is_file {
                path.parent().map(|p| p.to_string_lossy().into_owned())
            } else {
                Some(value)
            },
            metadata: Value::Object(metadata),
            ..RestoreTarget::default()
        });
    }
    None
}

fn strip_vscode_goto_suffix(raw: &str) -> &str {
    parse_path_and_optional_position(raw).0
}

fn parse_path_and_optional_position(raw: &str) -> (&str, Option<(u32, u32)>) {
    // Strip trailing `:line` or `:line:column` without breaking `C:\...`.
    let parts: Vec<&str> = raw.rsplitn(3, ':').collect();
    if parts.len() == 3
        && !parts[0].is_empty()
        && !parts[1].is_empty()
        && parts[0].chars().all(|c| c.is_ascii_digit())
        && parts[1].chars().all(|c| c.is_ascii_digit())
    {
        let cut = raw.len() - parts[0].len() - parts[1].len() - 2;
        if cut >= 2 {
            let line = parts[1].parse::<u32>().ok().filter(|&v| v > 0);
            let col = parts[0].parse::<u32>().ok().filter(|&v| v > 0);
            return (&raw[..cut], line.zip(col));
        }
    }
    if parts.len() >= 2 && !parts[0].is_empty() && parts[0].chars().all(|c| c.is_ascii_digit()) {
        let cut = raw.len() - parts[0].len() - 1;
        if cut >= 2 {
            let line = parts[0].parse::<u32>().ok().filter(|&v| v > 0);
            return (&raw[..cut], line.map(|l| (l, 1)));
        }
    }
    (raw, None)
}

fn extract_zed_target(
    cmdline_args: &[String],
    path_exists: &impl Fn(&Path) -> bool,
) -> Option<RestoreTarget> {
    let mut matches = Vec::<(PathBuf, Option<(u32, u32)>)>::new();
    let mut index = 1_usize;
    while index < cmdline_args.len() {
        let arg = cmdline_args[index].as_str();
        if matches!(
            arg,
            "-n" | "--new"
                | "-a"
                | "--add"
                | "-r"
                | "--reuse"
                | "-w"
                | "--wait"
                | "-f"
                | "--foreground"
                | "-h"
                | "--help"
                | "-v"
                | "--version"
        ) {
            index += 1;
            continue;
        }
        if matches!(arg, "--user-data-dir" | "--diff" | "--log") {
            index += 2;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        let (candidate, pos) = parse_path_and_optional_position(arg.trim());
        let path = Path::new(candidate);
        if looks_absolute_path(candidate) && path_exists(path) {
            matches.push((path.to_path_buf(), pos));
        }
        index += 1;
    }
    if matches.len() != 1 {
        return None;
    }
    let (path, pos) = matches.remove(0);
    let is_file = path.extension().is_some();
    let value = path.to_string_lossy().into_owned();
    let workspace_root = if is_file {
        path.parent().map(|p| p.to_string_lossy().into_owned())
    } else {
        Some(value.clone())
    };
    let position = pos.map(|(line, column)| {
        serde_json::json!({
            "line": line,
            "column": column,
        })
    });
    Some(RestoreTarget {
        kind: if is_file { "file" } else { "workspace" }.to_owned(),
        value,
        app: Some("zed".to_owned()),
        workspace_root,
        position,
        metadata: Value::Object(Map::new()),
        ..RestoreTarget::default()
    })
}

fn extract_office_target(
    app_key: &str,
    cmdline_args: &[String],
    path_exists: &impl Fn(&Path) -> bool,
) -> Option<RestoreTarget> {
    let (canonical, suite, extensions): (&str, &str, &[&str]) = match app_key {
        "winword" | "word" => (
            "word",
            "microsoft",
            &["doc", "docx", "docm", "dot", "dotx", "dotm", "rtf", "odt"],
        ),
        "wps" => (
            "word",
            "wps",
            &[
                "doc", "docx", "docm", "dot", "dotx", "dotm", "rtf", "odt", "wps",
            ],
        ),
        "excel" => (
            "excel",
            "microsoft",
            &["xls", "xlsx", "xlsm", "xlsb", "xlt", "xltx", "xltm"],
        ),
        "et" => (
            "excel",
            "wps",
            &["xls", "xlsx", "xlsm", "xlsb", "xlt", "xltx", "xltm", "et"],
        ),
        "powerpnt" | "powerpoint" => (
            "powerpoint",
            "microsoft",
            &[
                "ppt", "pptx", "pptm", "pps", "ppsx", "ppsm", "pot", "potx", "potm",
            ],
        ),
        "wpp" => (
            "powerpoint",
            "wps",
            &[
                "ppt", "pptx", "pptm", "pps", "ppsx", "ppsm", "pot", "potx", "potm", "dps",
            ],
        ),
        _ => return None,
    };

    let mut matches = Vec::<String>::new();
    for arg in cmdline_args.iter().skip(1) {
        let trimmed = arg.trim();
        if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with('-') {
            continue;
        }
        if !looks_absolute_path(trimmed) {
            continue;
        }
        let path = Path::new(trimmed);
        let ext_ok = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                extensions
                    .iter()
                    .any(|allowed| ext.eq_ignore_ascii_case(allowed))
            });
        if ext_ok
            && path_exists(path)
            && !matches
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            matches.push(trimmed.to_owned());
        }
    }
    if matches.len() != 1 {
        return None;
    }
    let mut metadata = Map::new();
    metadata.insert("suite".to_owned(), Value::String(suite.to_owned()));
    Some(RestoreTarget {
        kind: "office_document".to_owned(),
        value: matches.remove(0),
        app: Some(canonical.to_owned()),
        metadata: Value::Object(metadata),
        ..RestoreTarget::default()
    })
}

fn extract_terminal_target(
    canonical_app: &str,
    title: Option<&str>,
    cmdline_args: &[String],
    path_exists: &impl Fn(&Path) -> bool,
) -> Option<RestoreTarget> {
    // Only accept explicit starting-directory flags or a bare directory path in
    // the window title. Never copy arbitrary commands or credentials.
    let mut index = 1_usize;
    while index < cmdline_args.len() {
        let arg = cmdline_args[index].as_str();
        if matches!(arg, "-d" | "--startingDirectory" | "--cwd" | "--dir")
            || (canonical_app == "tabby" && arg.eq_ignore_ascii_case("open"))
        {
            index += 1;
            if let Some(value) = cmdline_args.get(index) {
                let trimmed = value.trim();
                if looks_absolute_path(trimmed) && path_exists(Path::new(trimmed)) {
                    return Some(RestoreTarget {
                        kind: "directory".to_owned(),
                        value: trimmed.to_owned(),
                        app: Some(canonical_app.to_owned()),
                        metadata: Value::Object(Map::new()),
                        ..RestoreTarget::default()
                    });
                }
            }
        } else if let Some(Some(value)) = split_option(arg, "--startingDirectory")
            .or_else(|| split_option(arg, "--cwd"))
            .or_else(|| split_option(arg, "--dir"))
        {
            let trimmed = value.trim();
            if looks_absolute_path(trimmed) && path_exists(Path::new(trimmed)) {
                return Some(RestoreTarget {
                    kind: "directory".to_owned(),
                    value: trimmed.to_owned(),
                    app: Some(canonical_app.to_owned()),
                    metadata: Value::Object(Map::new()),
                    ..RestoreTarget::default()
                });
            }
        } else if matches!(
            arg.to_ascii_lowercase().as_str(),
            "-command" | "-c" | "-encodedcommand" | "-enc" | "-e" | "--exec" | "ssh" | "--"
        ) {
            // Stop scanning past shell command payloads or ssh targets so secrets never leak.
            break;
        }
        index += 1;
    }

    if let Some(title_text) = title {
        let candidate = title_text.trim();
        if looks_absolute_path(candidate)
            && !candidate.chars().any(char::is_control)
            && path_exists(Path::new(candidate))
        {
            return Some(RestoreTarget {
                kind: "directory".to_owned(),
                value: candidate.to_owned(),
                app: Some(canonical_app.to_owned()),
                metadata: Value::Object(Map::new()),
                ..RestoreTarget::default()
            });
        }
    }
    None
}

fn is_valid_wsl_distro(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && !raw.starts_with('-')
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn is_safe_wsl_posix_path(raw: &str) -> bool {
    raw.starts_with('/')
        && raw.len() <= 512
        && !raw.chars().any(char::is_control)
        && !raw.split('/').any(|segment| segment == "..")
}

fn extract_wsl_target(
    cmdline_args: &[String],
    path_exists: &impl Fn(&Path) -> bool,
) -> Option<RestoreTarget> {
    let mut distro: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut index = 1_usize;
    while index < cmdline_args.len() {
        let arg = cmdline_args[index].as_str();
        if matches!(
            arg.to_ascii_lowercase().as_str(),
            "-e" | "--exec" | "--" | "-u" | "--user" | "-c" | "--command"
        ) {
            break;
        }
        if matches!(arg, "-d" | "--distribution") {
            index += 1;
            if let Some(value) = cmdline_args.get(index) {
                let trimmed = value.trim();
                if is_valid_wsl_distro(trimmed) {
                    distro = Some(trimmed.to_owned());
                }
            }
        } else if let Some(Some(value)) = split_option(arg, "--distribution") {
            let trimmed = value.trim();
            if is_valid_wsl_distro(trimmed) {
                distro = Some(trimmed.to_owned());
            }
        } else if arg == "--cd" {
            index += 1;
            if let Some(value) = cmdline_args.get(index) {
                let trimmed = value.trim();
                if is_safe_wsl_posix_path(trimmed)
                    || (looks_absolute_path(trimmed)
                        && !trimmed.starts_with("\\\\")
                        && !trimmed.chars().any(char::is_control)
                        && path_exists(Path::new(trimmed)))
                {
                    cwd = Some(trimmed.to_owned());
                }
            }
        } else if let Some(Some(value)) = split_option(arg, "--cd") {
            let trimmed = value.trim();
            if is_safe_wsl_posix_path(trimmed)
                || (looks_absolute_path(trimmed)
                    && !trimmed.starts_with("\\\\")
                    && !trimmed.chars().any(char::is_control)
                    && path_exists(Path::new(trimmed)))
            {
                cwd = Some(trimmed.to_owned());
            }
        }
        index += 1;
    }
    let cwd = cwd?;
    let mut metadata = Map::new();
    if let Some(name) = distro {
        metadata.insert("distro".to_owned(), Value::String(name));
    }
    Some(RestoreTarget {
        kind: "directory".to_owned(),
        value: cwd,
        app: Some("wsl".to_owned()),
        metadata: Value::Object(metadata),
        ..RestoreTarget::default()
    })
}

fn decode_file_url_bytes(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub(crate) fn parse_file_url_to_local_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || trimmed.to_ascii_lowercase().starts_with("shell:::")
    {
        return None;
    }
    let prefix = trimmed.get(.."file:///".len())?;
    if !prefix.eq_ignore_ascii_case("file:///") {
        return None;
    }
    let rest = &trimmed["file:///".len()..];
    // Reject UNC-style file:////server/share paths and query/fragment suffixes.
    if rest.starts_with('/') || rest.contains('?') || rest.contains('#') {
        return None;
    }
    let decoded = decode_file_url_bytes(rest)?;
    if decoded.chars().any(char::is_control) || decoded.starts_with("\\\\") {
        return None;
    }
    let win_path = decoded.replace('/', "\\");
    let bytes = win_path.as_bytes();
    let is_windows_abs =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    if !is_windows_abs || win_path.split('\\').any(|seg| seg == "..") {
        return None;
    }
    Some(win_path)
}

fn safe_local_explorer_folder(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty()
        || trimmed.chars().count() > 512
        || trimmed.chars().any(char::is_control)
        || trimmed.starts_with("\\\\")
        || trimmed.starts_with("//")
        || trimmed.to_ascii_lowercase().starts_with("shell:::")
    {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let is_windows_abs = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if !is_windows_abs || trimmed.split(['/', '\\']).any(|seg| seg == "..") {
        return None;
    }
    Some(trimmed.to_owned())
}

fn extract_explorer_target(
    cmdline_args: &[String],
    explorer_folder: Option<&str>,
    path_exists: &impl Fn(&Path) -> bool,
) -> Option<RestoreTarget> {
    if let Some(folder) = explorer_folder.and_then(safe_local_explorer_folder) {
        if path_exists(Path::new(&folder)) {
            return Some(RestoreTarget {
                kind: "directory".to_owned(),
                value: folder.clone(),
                app: Some("file-explorer".to_owned()),
                workspace_root: Some(folder),
                metadata: Value::Object(Map::new()),
                ..RestoreTarget::default()
            });
        }
    }
    let mut folders = Vec::<String>::new();
    for arg in cmdline_args.iter().skip(1) {
        let mut candidate = arg.trim();
        let lower = candidate.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("/root,") {
            candidate = &candidate[candidate.len() - rest.len()..];
        } else if let Some(rest) = lower.strip_prefix("/e,") {
            candidate = &candidate[candidate.len() - rest.len()..];
        } else if candidate.starts_with('/') {
            continue;
        }
        if let Some(folder) = safe_local_explorer_folder(candidate) {
            if path_exists(Path::new(&folder)) {
                folders.push(folder);
            }
        }
    }
    if folders.len() == 1 {
        let folder = folders.remove(0);
        return Some(RestoreTarget {
            kind: "directory".to_owned(),
            value: folder.clone(),
            app: Some("file-explorer".to_owned()),
            workspace_root: Some(folder),
            metadata: Value::Object(Map::new()),
            ..RestoreTarget::default()
        });
    }
    None
}

fn encode_uri_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

fn is_safe_obsidian_uri_arg(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains('#')
        || trimmed.contains("..")
        || trimmed.contains("%2e%2e")
        || trimmed.contains("%2E%2E")
    {
        return false;
    }
    if !trimmed
        .get(.."obsidian://open?".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("obsidian://open?"))
    {
        return false;
    }
    let query = &trimmed["obsidian://open?".len()..];
    if query.is_empty() {
        return false;
    }
    let mut has_target = false;
    for pair in query.split('&') {
        let Some((key, val)) = pair.split_once('=') else {
            return false;
        };
        if val.is_empty() || !matches!(key, "vault" | "file" | "path") {
            return false;
        }
        if matches!(key, "file" | "path") {
            has_target = true;
        }
    }
    has_target
}

fn discover_obsidian_vault_root(
    note_path: &Path,
    path_exists: &impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let mut dir = note_path.parent()?;
    for _ in 0..8 {
        if path_exists(&dir.join(".obsidian")) {
            return Some(dir.to_path_buf());
        }
        dir = dir.parent()?;
    }
    None
}

fn extract_obsidian_target(
    title: Option<&str>,
    cmdline_args: &[String],
    path_exists: &impl Fn(&Path) -> bool,
) -> Option<RestoreTarget> {
    for arg in cmdline_args.iter().skip(1) {
        let trimmed = arg.trim();
        if is_safe_obsidian_uri_arg(trimmed) {
            return Some(RestoreTarget {
                kind: "obsidian_note".to_owned(),
                value: trimmed.to_owned(),
                app: Some("obsidian".to_owned()),
                metadata: Value::Object(Map::new()),
                ..RestoreTarget::default()
            });
        }
    }

    let mut note_paths = Vec::<PathBuf>::new();
    for arg in cmdline_args.iter().skip(1) {
        let trimmed = arg.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') || !looks_absolute_path(trimmed) {
            continue;
        }
        let path = Path::new(trimmed);
        let ext_ok = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("canvas")
            });
        if ext_ok && path_exists(path) {
            note_paths.push(path.to_path_buf());
        }
    }
    if note_paths.len() == 1 {
        let note_path = note_paths.remove(0);
        let note_str = note_path.to_string_lossy().into_owned();
        let vault_root = discover_obsidian_vault_root(&note_path, path_exists);
        let mut metadata = Map::new();
        metadata.insert("note_path".to_owned(), Value::String(note_str.clone()));
        let value = if let Some(root) = vault_root.as_deref() {
            if let (Some(vault_name), Ok(rel)) = (
                root.file_name().and_then(|n| n.to_str()),
                note_path.strip_prefix(root),
            ) {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                metadata.insert("vault".to_owned(), Value::String(vault_name.to_owned()));
                metadata.insert("file".to_owned(), Value::String(rel_str.clone()));
                format!(
                    "obsidian://open?vault={}&file={}",
                    encode_uri_component(vault_name),
                    encode_uri_component(&rel_str)
                )
            } else {
                note_str
            }
        } else {
            note_str
        };
        return Some(RestoreTarget {
            kind: "obsidian_note".to_owned(),
            value,
            app: Some("obsidian".to_owned()),
            workspace_root: vault_root.map(|root| root.to_string_lossy().into_owned()),
            metadata: Value::Object(metadata),
            ..RestoreTarget::default()
        });
    }

    if let Some(title_text) = title {
        let parts: Vec<&str> = title_text.trim().split(" - ").map(str::trim).collect();
        if parts.len() == 3 && parts[2].eq_ignore_ascii_case("Obsidian") {
            let note = parts[0];
            let vault = parts[1];
            let valid_seg = |s: &str| {
                !s.is_empty()
                    && s.chars().count() <= 128
                    && !s.chars().any(char::is_control)
                    && !s.contains("..")
                    && !s.contains("://")
                    && !s.contains('/')
                    && !s.contains('\\')
            };
            if valid_seg(note) && valid_seg(vault) {
                let mut metadata = Map::new();
                metadata.insert("vault".to_owned(), Value::String(vault.to_owned()));
                metadata.insert("file".to_owned(), Value::String(note.to_owned()));
                return Some(RestoreTarget {
                    kind: "obsidian_note".to_owned(),
                    value: format!(
                        "obsidian://open?vault={}&file={}",
                        encode_uri_component(vault),
                        encode_uri_component(note)
                    ),
                    app: Some("obsidian".to_owned()),
                    metadata: Value::Object(metadata),
                    ..RestoreTarget::default()
                });
            }
        }
    }
    None
}

fn is_valid_zotero_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn is_safe_zotero_uri_arg(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains('#')
        || trimmed.contains("..")
    {
        return false;
    }
    if !trimmed
        .get(.."zotero://".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("zotero://"))
    {
        return false;
    }
    let body = &trimmed["zotero://".len()..];
    let (path, query) = match body.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (body, None),
    };
    let segments: Vec<&str> = path.split('/').collect();
    if segments.iter().any(|s| s.is_empty()) {
        return false;
    }
    let Some(action) = segments.first() else {
        return false;
    };
    let rest = match segments.get(1..) {
        Some(["library", tail @ ..]) => tail,
        Some(["groups", gid, tail @ ..])
            if !gid.is_empty() && gid.bytes().all(|b| b.is_ascii_digit()) =>
        {
            tail
        }
        _ => return false,
    };
    if action.eq_ignore_ascii_case("select") {
        query.is_none()
            && matches!(rest, ["items" | "collections", key] if is_valid_zotero_key(key))
    } else if action.eq_ignore_ascii_case("open-pdf") {
        if !matches!(rest, ["items", key] if is_valid_zotero_key(key)) {
            return false;
        }
        match query {
            None => true,
            Some(q) if !q.is_empty() => q.split('&').all(|pair| {
                let Some((k, v)) = pair.split_once('=') else {
                    return false;
                };
                match k {
                    "page" => v
                        .parse::<u32>()
                        .ok()
                        .is_some_and(|p| (1..=100_000).contains(&p)),
                    "annotation" => is_valid_zotero_key(v),
                    _ => false,
                }
            }),
            Some(_) => false,
        }
    } else {
        false
    }
}

fn parse_pdf_page_from_title(title: &str) -> Option<u32> {
    let parse_leading_digits = |slice: &str| {
        let digits: String = slice
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        digits
            .parse::<u32>()
            .ok()
            .filter(|&p| (1..=100_000).contains(&p))
    };
    let lower = title.to_ascii_lowercase();
    for marker in ["page ", "p. ", "p."] {
        if let Some(idx) = lower.find(marker) {
            if let Some(page) = parse_leading_digits(&lower[idx + marker.len()..]) {
                return Some(page);
            }
        }
    }
    if let Some(start) = title.find('\u{7b2c}') {
        let rest = &title[start + '\u{7b2c}'.len_utf8()..];
        let trimmed = rest.trim_start();
        let digits_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 {
            let after = trimmed[digits_len..].trim_start();
            if after.starts_with('\u{9875}') {
                return trimmed[..digits_len]
                    .parse::<u32>()
                    .ok()
                    .filter(|&p| (1..=100_000).contains(&p));
            }
        }
    }
    None
}

fn extract_zotero_target(
    title: Option<&str>,
    cmdline_args: &[String],
    path_exists: &impl Fn(&Path) -> bool,
) -> Option<RestoreTarget> {
    for arg in cmdline_args.iter().skip(1) {
        let trimmed = arg.trim();
        if is_safe_zotero_uri_arg(trimmed) {
            return Some(RestoreTarget {
                kind: if trimmed
                    .to_ascii_lowercase()
                    .starts_with("zotero://open-pdf/")
                {
                    "zotero_pdf"
                } else {
                    "zotero_item"
                }
                .to_owned(),
                value: trimmed.to_owned(),
                app: Some("zotero".to_owned()),
                metadata: Value::Object(Map::new()),
                ..RestoreTarget::default()
            });
        }
    }

    let mut pdfs = Vec::<PathBuf>::new();
    for arg in cmdline_args.iter().skip(1) {
        let trimmed = arg.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') || !looks_absolute_path(trimmed) {
            continue;
        }
        let path = Path::new(trimmed);
        let ext_ok = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
        if ext_ok && path_exists(path) {
            pdfs.push(path.to_path_buf());
        }
    }
    if pdfs.len() == 1 {
        let pdf = pdfs.remove(0);
        let position = title
            .and_then(parse_pdf_page_from_title)
            .map(|page| serde_json::json!({ "page": page }));
        return Some(RestoreTarget {
            kind: "zotero_pdf".to_owned(),
            value: pdf.to_string_lossy().into_owned(),
            app: Some("zotero".to_owned()),
            workspace_root: pdf.parent().map(|p| p.to_string_lossy().into_owned()),
            position,
            metadata: Value::Object(Map::new()),
            ..RestoreTarget::default()
        });
    }
    None
}

fn extract_creative_project_target(
    app_key: &str,
    cmdline_args: &[String],
    path_exists: &impl Fn(&Path) -> bool,
) -> Option<RestoreTarget> {
    let (canonical_app, allowed_exts): (&str, &[&str]) = match app_key {
        "blender" => ("blender", &["blend"]),
        "fusion360" | "fusion" | "autodesk fusion" => (
            "autodesk-fusion",
            &["f3d", "f3z", "step", "stp", "iges", "igs"],
        ),
        "bambu-studio" | "bambu_studio" | "bambustudio" => {
            ("bambu-studio", &["3mf", "stl", "step", "stp", "obj"])
        }
        "lightroom" | "lightroomcc" | "adobe lightroom" | "adobe lightroom classic" => (
            "lightroom",
            &["lrcat", "dng", "cr2", "cr3", "nef", "arw", "raf"],
        ),
        "texworks" => ("texworks", &["tex", "bib", "cls", "sty"]),
        _ => return None,
    };
    let mut candidates = Vec::<(PathBuf, String)>::new();
    for arg in cmdline_args.iter().skip(1) {
        let trimmed = arg.trim();
        if trimmed.is_empty()
            || trimmed.len() > 512
            || trimmed.starts_with('-')
            || trimmed.starts_with('/')
            || trimmed.chars().any(char::is_control)
            || trimmed.starts_with("\\\\")
            || trimmed.starts_with("//")
            || trimmed.contains("://")
            || !looks_absolute_path(trimmed)
            || trimmed.split(['/', '\\']).any(|seg| seg == "..")
        {
            continue;
        }
        let path = Path::new(trimmed);
        let Some(ext) = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
        else {
            continue;
        };
        if allowed_exts.contains(&ext.as_str()) && path_exists(path) {
            candidates.push((path.to_path_buf(), ext));
        }
    }
    if candidates.len() != 1 {
        return None;
    }
    let (file_path, ext) = candidates.remove(0);
    let mut metadata = Map::new();
    metadata.insert("extension".to_owned(), Value::String(ext));
    Some(RestoreTarget {
        kind: "creative_project".to_owned(),
        value: file_path.to_string_lossy().into_owned(),
        app: Some(canonical_app.to_owned()),
        workspace_root: file_path
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned()),
        metadata: Value::Object(metadata),
        ..RestoreTarget::default()
    })
}

fn looks_absolute_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || value.starts_with("\\\\")
}

#[cfg(windows)]
#[derive(Debug, Clone, Default)]
pub(crate) struct EnrichedForegroundContext {
    pub(crate) restore: Option<RestoreTarget>,
    pub(crate) project: Option<String>,
    pub(crate) version: Option<thendock_core::VersionEvidence>,
    pub(crate) git: Option<thendock_core::GitEvidence>,
}

#[cfg(windows)]
type TargetCacheKey = (u64, u32, Option<String>);
#[cfg(windows)]
type TargetCacheEntry = (std::time::Instant, EnrichedForegroundContext);

#[cfg(windows)]
pub(crate) struct ForegroundContextEnricher {
    target_cache: std::collections::HashMap<TargetCacheKey, TargetCacheEntry>,
    cmdline_cache: std::collections::HashMap<(u32, i64), Vec<String>>,
    git_version: crate::git_version::GitVersionEnricher,
}

#[cfg(windows)]
impl ForegroundContextEnricher {
    const MAX_TARGET_CACHE: usize = 32;
    const MAX_CMDLINE_CACHE: usize = 64;
    const TARGET_TTL: std::time::Duration = std::time::Duration::from_secs(3);

    pub(crate) fn new() -> Self {
        Self {
            target_cache: std::collections::HashMap::new(),
            cmdline_cache: std::collections::HashMap::new(),
            git_version: crate::git_version::GitVersionEnricher::new(),
        }
    }

    pub(crate) fn enrich(
        &mut self,
        hwnd: windows::Win32::Foundation::HWND,
        pid: u32,
        app: &str,
        title: Option<&str>,
    ) -> EnrichedForegroundContext {
        let key = (hwnd.0 as usize as u64, pid, title.map(str::to_owned));
        let now = std::time::Instant::now();
        if let Some((stored_at, cached)) = self.target_cache.get(&key) {
            if now.duration_since(*stored_at) < Self::TARGET_TTL {
                return cached.clone();
            }
        }
        let app_key = normalize_app_key(app);
        let is_supported = matches!(
            app_key.as_str(),
            "chrome"
                | "google chrome"
                | "msedge"
                | "edge"
                | "microsoft edge"
                | "doubaobrowser"
                | "doubao_browser"
                | "doubao-browser"
                | "doubao browser"
                | "\u{8c46}\u{5305}\u{6d4f}\u{89c8}\u{5668}"
                | "zed"
                | "zed-editor"
                | "zed editor"
                | "code"
                | "code - insiders"
                | "code-insiders"
                | "vscode"
                | "vscode-insiders"
                | "visual studio code"
                | "visual studio code - insiders"
                | "winword"
                | "word"
                | "excel"
                | "powerpnt"
                | "powerpoint"
                | "wps"
                | "et"
                | "wpp"
                | "windowsterminal"
                | "wt"
                | "pwsh"
                | "powershell"
                | "wsl"
                | "wslhost"
                | "tabby"
                | "pebrel"
                | "explorer"
                | "obsidian"
                | "zotero"
                | "blender"
                | "fusion360"
                | "fusion"
                | "autodesk fusion"
                | "bambu-studio"
                | "bambu_studio"
                | "bambustudio"
                | "lightroom"
                | "lightroomcc"
                | "adobe lightroom"
                | "adobe lightroom classic"
                | "texworks"
        );
        let computed = if !is_supported {
            EnrichedForegroundContext::default()
        } else {
            let cmdline_args = self.cached_cmdline_args(pid);
            let browser_url = if matches!(
                app_key.as_str(),
                "chrome"
                    | "google chrome"
                    | "msedge"
                    | "edge"
                    | "microsoft edge"
                    | "doubaobrowser"
                    | "doubao_browser"
                    | "doubao-browser"
                    | "doubao browser"
                    | "\u{8c46}\u{5305}\u{6d4f}\u{89c8}\u{5668}"
            ) && !title.is_some_and(contains_private_browser_marker)
            {
                unsafe { windows_uia::active_browser_url(hwnd) }
            } else if app_key == "explorer" {
                unsafe { windows_uia::active_explorer_folder(hwnd) }
            } else {
                None
            };
            let restore = extract_live_restore_target(
                app,
                title,
                &cmdline_args,
                browser_url.as_deref(),
                |path| path.exists(),
            );
            let (project, version, git) = restore
                .as_ref()
                .map(|target| self.git_version.enrich(target, chrono::Utc::now()))
                .unwrap_or((None, None, None));
            EnrichedForegroundContext {
                restore,
                project,
                version,
                git,
            }
        };
        if self.target_cache.len() >= Self::MAX_TARGET_CACHE {
            self.target_cache.clear();
        }
        self.target_cache.insert(key, (now, computed.clone()));
        computed
    }

    fn cached_cmdline_args(&mut self, pid: u32) -> Vec<String> {
        let created = unsafe { windows_uia::process_creation_filetime(pid) }.unwrap_or(0);
        let key = (pid, created);
        if created > 0 {
            if let Some(cached) = self.cmdline_cache.get(&key) {
                return cached.clone();
            }
        }
        let args = unsafe { windows_uia::query_process_cmdline_args(pid) }.unwrap_or_default();
        if created > 0 {
            if self.cmdline_cache.len() >= Self::MAX_CMDLINE_CACHE {
                self.cmdline_cache.clear();
            }
            self.cmdline_cache.insert(key, args.clone());
        }
        args
    }
}

#[cfg(windows)]
mod windows_uia {
    use std::ffi::c_void;

    use windows::core::{IUnknown, BSTR, PCWSTR, VARIANT};
    use windows::Win32::Foundation::{CloseHandle, LocalFree, FILETIME, HLOCAL, HWND};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, EOAC_NONE,
        RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::System::Wmi::{
        IWbemClassObject, IWbemLocator, WbemLocator, WBEM_FLAG_FORWARD_ONLY,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement,
        IUIAutomationValuePattern, TreeScope_Descendants, UIA_ControlTypePropertyId,
        UIA_EditControlTypeId, UIA_NamePropertyId, UIA_ValuePatternId, UIA_PROPERTY_ID,
    };
    use windows::Win32::UI::Shell::CommandLineToArgvW;

    use super::{contains_private_browser_marker, valid_http_url};

    const MAX_UIA_ELEMENTS: i32 = 128;

    pub(super) unsafe fn process_creation_filetime(pid: u32) -> Option<i64> {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(handle);
        ok.then(|| ((i64::from(creation.dwHighDateTime)) << 32) | i64::from(creation.dwLowDateTime))
    }

    pub(super) unsafe fn query_process_cmdline_args(pid: u32) -> Option<Vec<String>> {
        let locator: IWbemLocator =
            CoCreateInstance(&WbemLocator, None::<&IUnknown>, CLSCTX_INPROC_SERVER).ok()?;
        let namespace = BSTR::from("ROOT\\CIMV2");
        let empty = BSTR::new();
        let services = locator
            .ConnectServer(&namespace, &empty, &empty, &empty, 0, &empty, None)
            .ok()?;
        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
        .ok()?;
        let query = format!("SELECT CommandLine FROM Win32_Process WHERE ProcessId = {pid}");
        let enumerator = services
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(query.as_str()),
                WBEM_FLAG_FORWARD_ONLY,
                None,
            )
            .ok()?;
        let mut objects = [None];
        let mut returned = 0_u32;
        let _ = enumerator.Next(1, &mut objects, &mut returned);
        if returned == 0 {
            return None;
        }
        let object = objects[0].as_ref()?;
        let cmdline = wmi_string(object, "CommandLine")?;
        split_command_line(&cmdline)
    }

    unsafe fn wmi_string(object: &IWbemClassObject, field: &str) -> Option<String> {
        let wide: Vec<u16> = field.encode_utf16().chain(Some(0)).collect();
        let mut value = VARIANT::default();
        object
            .Get(PCWSTR(wide.as_ptr()), 0, &mut value, None, None)
            .ok()?;
        BSTR::try_from(&value).ok().map(|text| text.to_string())
    }

    fn split_command_line(command_line: &str) -> Option<Vec<String>> {
        let wide: Vec<u16> = command_line.encode_utf16().chain(Some(0)).collect();
        let mut count = 0_i32;
        let argv = unsafe { CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut count) };
        if argv.is_null() || count <= 0 {
            return None;
        }
        let args = (0..count as usize)
            .map(|index| unsafe { (*argv.add(index)).to_string() }.ok())
            .collect::<Option<Vec<_>>>();
        unsafe {
            LocalFree(HLOCAL(argv.cast::<c_void>()));
        }
        args
    }

    fn property_condition(
        automation: &IUIAutomation,
        property: UIA_PROPERTY_ID,
        value: VARIANT,
    ) -> Option<IUIAutomationCondition> {
        unsafe { automation.CreatePropertyCondition(property, &value) }.ok()
    }

    fn element_value(element: &IUIAutomationElement) -> Option<String> {
        let pattern =
            unsafe { element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
                .ok()?;
        let value = unsafe { pattern.CurrentValue() }.ok()?.to_string();
        let value = value.trim();
        (!value.is_empty() && !value.chars().any(char::is_control)).then(|| value.to_owned())
    }

    fn known_address_bar_name(value: &str) -> bool {
        let trimmed = value.trim();
        let normalized = trimmed.to_ascii_lowercase();
        normalized == "address and search bar"
            || normalized == "address bar"
            || normalized == "search or enter web address"
            || trimmed == "\u{5730}\u{5740}\u{548c}\u{641c}\u{7d22}\u{680f}"
            || trimmed == "\u{5730}\u{5740}\u{680f}"
    }

    fn normalize_ui_address(value: &str) -> Option<String> {
        let value = value.trim();
        if let Some(url) = valid_http_url(value) {
            return Some(url);
        }
        if value.is_empty()
            || value.chars().any(char::is_control)
            || value.chars().any(char::is_whitespace)
        {
            return None;
        }
        let lower = value.to_ascii_lowercase();
        let host_end = lower.find(['/', '?', '#']).unwrap_or(lower.len());
        let authority = &lower[..host_end];
        let loopback = authority == "localhost"
            || authority.starts_with("localhost:")
            || authority == "127.0.0.1"
            || authority.starts_with("127.0.0.1:")
            || authority == "[::1]"
            || authority.starts_with("[::1]:");
        let scheme = if loopback { "http://" } else { "https://" };
        valid_http_url(&format!("{scheme}{value}"))
    }

    pub(super) unsafe fn active_explorer_folder(hwnd: HWND) -> Option<String> {
        use windows::core::Interface;
        use windows::Win32::System::Com::CLSCTX_ALL;
        use windows::Win32::UI::Shell::{IShellWindows, IWebBrowserApp, ShellWindows};

        let shell_windows: IShellWindows =
            CoCreateInstance(&ShellWindows, None::<&IUnknown>, CLSCTX_ALL).ok()?;
        let count = shell_windows.Count().ok()?;
        if count <= 0 || count > 64 {
            return None;
        }
        for index in 0..count {
            let Ok(dispatch) = shell_windows.Item(&VARIANT::from(index)) else {
                continue;
            };
            let Ok(browser) = dispatch.cast::<IWebBrowserApp>() else {
                continue;
            };
            let Ok(browser_hwnd) = browser.HWND() else {
                continue;
            };
            if browser_hwnd.0 as usize != hwnd.0 as usize {
                continue;
            }
            let Ok(url) = browser.LocationURL() else {
                return None;
            };
            let local = super::parse_file_url_to_local_path(&url.to_string())?;
            return std::path::Path::new(&local).is_dir().then_some(local);
        }
        None
    }

    pub(super) unsafe fn active_browser_url(hwnd: HWND) -> Option<String> {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None::<&IUnknown>, CLSCTX_INPROC_SERVER).ok()?;
        let root = automation.ElementFromHandle(hwnd).ok()?;
        if root
            .CurrentName()
            .ok()
            .is_some_and(|name| contains_private_browser_marker(&name.to_string()))
        {
            return None;
        }
        for marker in [
            "Incognito",
            "InPrivate",
            "\u{65e0}\u{75d5}",
            "\u{9690}\u{79c1}\u{6a21}\u{5f0f}",
            "\u{9690}\u{79c1}\u{6d4f}\u{89c8}",
            "\u{9690}\u{79c1}\u{7a97}\u{53e3}",
            "\u{79c1}\u{5bc6}\u{6d4f}\u{89c8}",
        ] {
            if let Some(condition) =
                property_condition(&automation, UIA_NamePropertyId, VARIANT::from(marker))
            {
                if root.FindFirst(TreeScope_Descendants, &condition).is_ok() {
                    return None;
                }
            }
        }
        let edit = property_condition(
            &automation,
            UIA_ControlTypePropertyId,
            VARIANT::from(UIA_EditControlTypeId.0),
        )?;
        let elements = root.FindAll(TreeScope_Descendants, &edit).ok()?;
        let count = elements.Length().ok()?;
        if count <= 0 || count > MAX_UIA_ELEMENTS {
            return None;
        }
        let identifiers = ["omnibox", "addressbar-input", "address-bar", "addressbar"];
        let mut candidates = Vec::new();
        for index in 0..count {
            let Ok(element) = elements.GetElement(index) else {
                continue;
            };
            let automation_id = element
                .CurrentAutomationId()
                .ok()
                .map(|value| value.to_string())
                .unwrap_or_default();
            let name = element
                .CurrentName()
                .ok()
                .map(|value| value.to_string())
                .unwrap_or_default();
            if !identifiers
                .iter()
                .any(|known| automation_id.eq_ignore_ascii_case(known))
                && !known_address_bar_name(&name)
            {
                continue;
            }
            if let Some(url) =
                element_value(&element).and_then(|value| normalize_ui_address(&value))
            {
                if !candidates.contains(&url) {
                    candidates.push(url);
                }
            }
        }
        (candidates.len() == 1).then(|| candidates.remove(0))
    }
}

#[cfg(test)]
mod tests {
    use super::extract_live_restore_target;
    use std::path::Path;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn browser_extracts_url_and_profile_and_rejects_private_windows() {
        let target = extract_live_restore_target(
            "msedge",
            Some("Docs - Microsoft Edge"),
            &args(&["msedge.exe", "--profile-directory=Profile 1"]),
            Some("https://docs.example.test/page"),
            |_| true,
        )
        .expect("edge url target");
        assert_eq!(target.kind, "url");
        assert_eq!(target.value, "https://docs.example.test/page");
        assert_eq!(target.app.as_deref(), Some("edge"));
        assert_eq!(target.profile.as_deref(), Some("Profile 1"));

        assert!(extract_live_restore_target(
            "chrome",
            Some("Secret - Google Chrome (Incognito)"),
            &args(&["chrome.exe"]),
            Some("https://docs.example.test/private"),
            |_| true,
        )
        .is_none());

        assert!(extract_live_restore_target(
            "msedge",
            Some("Normal - Microsoft Edge"),
            &args(&["msedge.exe", "--inprivate"]),
            Some("https://docs.example.test/private"),
            |_| true,
        )
        .is_none());
    }

    #[test]
    fn vscode_and_office_and_wps_extract_existing_paths_only() {
        let code_target = extract_live_restore_target(
            "Code",
            Some("lib.rs - demo - Visual Studio Code"),
            &args(&["Code.exe", "--profile", "Work", r"C:\repo\demo\src\lib.rs"]),
            None,
            |p| p == Path::new(r"C:\repo\demo\src\lib.rs"),
        )
        .expect("vscode file target");
        assert_eq!(code_target.kind, "file");
        assert_eq!(code_target.app.as_deref(), Some("vscode"));
        assert_eq!(code_target.profile.as_deref(), Some("Work"));
        assert_eq!(code_target.value, r"C:\repo\demo\src\lib.rs");

        let wps_target = extract_live_restore_target(
            "et",
            Some("budget.xlsx - WPS"),
            &args(&["et.exe", "/n", r"C:\docs\budget.xlsx"]),
            None,
            |p| p == Path::new(r"C:\docs\budget.xlsx"),
        )
        .expect("wps excel target");
        assert_eq!(wps_target.kind, "office_document");
        assert_eq!(wps_target.app.as_deref(), Some("excel"));
        assert_eq!(wps_target.metadata["suite"], "wps");
        assert_eq!(wps_target.value, r"C:\docs\budget.xlsx");

        assert!(extract_live_restore_target(
            "WINWORD",
            Some("missing.docx"),
            &args(&["WINWORD.EXE", r"C:\docs\missing.docx"]),
            None,
            |_| false,
        )
        .is_none());

        let insiders_target = extract_live_restore_target(
            "Code - Insiders",
            Some("main.rs - demo - Visual Studio Code - Insiders"),
            &args(&["Code - Insiders.exe", r"C:\repo\demo\src\main.rs"]),
            None,
            |p| p == Path::new(r"C:\repo\demo\src\main.rs"),
        )
        .expect("insiders file target");
        assert_eq!(insiders_target.app.as_deref(), Some("vscode"));
        assert_eq!(insiders_target.metadata["channel"], "insiders");
    }

    #[test]
    fn terminal_extracts_directory_without_leaking_commands_or_secrets() {
        let wt = extract_live_restore_target(
            "WindowsTerminal",
            Some("Terminal"),
            &args(&["wt.exe", "-d", r"C:\work\proj"]),
            None,
            |p| p == Path::new(r"C:\work\proj"),
        )
        .expect("wt directory");
        assert_eq!(wt.kind, "directory");
        assert_eq!(wt.app.as_deref(), Some("windows-terminal"));
        assert_eq!(wt.value, r"C:\work\proj");

        assert!(extract_live_restore_target(
            "pwsh",
            Some("PowerShell"),
            &args(&[
                "pwsh.exe",
                "-Command",
                "curl https://secret.invalid -d C:\\work\\secret"
            ]),
            None,
            |_| true,
        )
        .is_none());
    }

    #[test]
    fn zed_extracts_file_position_and_workspace_and_doubao_browser_enforces_privacy() {
        let zed_file = extract_live_restore_target(
            "zed",
            Some("main.rs - Zed"),
            &args(&[
                "zed.exe",
                "--new",
                "--user-data-dir",
                r"C:\tmp\zed-profile",
                r"C:\repo\demo\src\main.rs:42:7",
            ]),
            None,
            |p| p == Path::new(r"C:\repo\demo\src\main.rs"),
        )
        .expect("zed file target");
        assert_eq!(zed_file.kind, "file");
        assert_eq!(zed_file.app.as_deref(), Some("zed"));
        assert_eq!(zed_file.value, r"C:\repo\demo\src\main.rs");
        assert_eq!(
            zed_file.position,
            Some(serde_json::json!({ "line": 42, "column": 7 }))
        );

        let zed_ws = extract_live_restore_target(
            "Zed Editor",
            Some("demo - Zed"),
            &args(&["Zed.exe", r"C:\repo\demo"]),
            None,
            |p| p == Path::new(r"C:\repo\demo"),
        )
        .expect("zed workspace");
        assert_eq!(zed_ws.kind, "workspace");
        assert_eq!(zed_ws.app.as_deref(), Some("zed"));

        // GitVersionEnricher populates git/version/project for Zed file targets.
        let root = std::env::temp_dir().join(format!("thendock-zed-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let git_dir = root.join(".git/refs/heads");
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            git_dir.join("main"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        let file = root.join("lib.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let zed_repo_target = extract_live_restore_target(
            "zed",
            Some("lib.rs - Zed"),
            &["zed.exe".to_owned(), format!("{}:1:1", file.display())],
            None,
            |p| p.exists(),
        )
        .expect("zed repo file");
        let mut enricher = crate::git_version::GitVersionEnricher::new();
        let (project, version, git) = enricher.enrich(&zed_repo_target, chrono::Utc::now());
        assert!(project.is_some());
        assert!(version.is_some());
        assert_eq!(
            git.and_then(|g| g.commit).as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        let _ = std::fs::remove_dir_all(&root);

        // Doubao Browser works like Chromium and excludes Chinese private windows.
        let doubao = extract_live_restore_target(
            "豆包浏览器",
            Some("文档 - 豆包浏览器"),
            &args(&["DoubaoBrowser.exe", "--profile-directory=Default"]),
            Some("https://docs.example.test/doubao"),
            |_| true,
        )
        .expect("doubao browser url");
        assert_eq!(doubao.app.as_deref(), Some("doubao-browser"));
        assert_eq!(doubao.kind, "url");
        assert_eq!(doubao.value, "https://docs.example.test/doubao");

        for private_title in [
            "无痕模式 - 豆包浏览器",
            "隐私浏览 - DoubaoBrowser",
            "隐私窗口",
        ] {
            assert!(extract_live_restore_target(
                "doubaobrowser",
                Some(private_title),
                &args(&["DoubaoBrowser.exe"]),
                Some("https://docs.example.test/private"),
                |_| true,
            )
            .is_none());
        }

        // Plain desktop Doubao app is never treated as a browser.
        assert!(extract_live_restore_target(
            "doubao",
            Some("Chat - 豆包"),
            &args(&["Doubao.exe"]),
            Some("https://docs.example.test/ignore"),
            |_| true,
        )
        .is_none());
    }

    #[test]
    fn obsidian_and_zotero_extract_safe_targets_and_reject_injections() {
        let obs_uri = extract_live_restore_target(
            "obsidian",
            Some("Note - Vault - Obsidian"),
            &args(&[
                "Obsidian.exe",
                "obsidian://open?vault=%E7%9F%A5%E8%AF%86%E5%BA%93&file=design.md",
            ]),
            None,
            |_| false,
        )
        .expect("obsidian uri");
        assert_eq!(obs_uri.app.as_deref(), Some("obsidian"));
        assert_eq!(obs_uri.kind, "obsidian_note");

        let obs_title = extract_live_restore_target(
            "Obsidian",
            Some("架构 - 研究库 - Obsidian"),
            &args(&["Obsidian.exe"]),
            None,
            |_| false,
        )
        .expect("obsidian title");
        assert!(obs_title.value.starts_with("obsidian://open?vault="));
        assert_eq!(obs_title.metadata["vault"], "研究库");
        assert_eq!(obs_title.metadata["file"], "架构");

        assert!(extract_live_restore_target(
            "obsidian",
            None,
            &args(&["Obsidian.exe", "obsidian://open?vault=v&file=../../evil.md"]),
            None,
            |_| false,
        )
        .is_none());

        let z_uri = extract_live_restore_target(
            "zotero",
            Some("Zotero"),
            &args(&["zotero.exe", "zotero://open-pdf/library/items/KEY12?page=8"]),
            None,
            |_| false,
        )
        .expect("zotero uri");
        assert_eq!(z_uri.app.as_deref(), Some("zotero"));
        assert_eq!(z_uri.kind, "zotero_pdf");

        let z_pdf = extract_live_restore_target(
            "zotero",
            Some("Paper - 第 12 页 - Zotero"),
            &args(&["zotero.exe", r"C:\papers\study.pdf"]),
            None,
            |p| p == Path::new(r"C:\papers\study.pdf"),
        )
        .expect("zotero pdf");
        assert_eq!(z_pdf.position, Some(serde_json::json!({ "page": 12 })));

        assert!(extract_live_restore_target(
            "zotero",
            None,
            &args(&["zotero.exe", "zotero://open-pdf/library/items/KEY12?page=0"]),
            None,
            |_| false,
        )
        .is_none());
    }

    #[test]
    fn wsl_tabby_pebrel_and_explorer_enforce_privacy_and_path_safety() {
        let wsl = extract_live_restore_target(
            "wsl",
            Some("Ubuntu"),
            &args(&[
                "wsl.exe",
                "-d",
                "Ubuntu-24.04",
                "--cd",
                "/home/dev/project",
                "-e",
                "sh",
                "-c",
                "curl https://secret.invalid",
            ]),
            None,
            |_| false,
        )
        .expect("wsl target");
        assert_eq!(wsl.app.as_deref(), Some("wsl"));
        assert_eq!(wsl.value, "/home/dev/project");
        assert_eq!(wsl.metadata["distro"], "Ubuntu-24.04");

        // Secret after -u / --exec must never be parsed as --cd.
        assert!(extract_live_restore_target(
            "wsl",
            Some("WSL"),
            &args(&["wsl.exe", "-u", "root", "--cd", "/root/secret"]),
            None,
            |_| false,
        )
        .is_none());

        let tabby = extract_live_restore_target(
            "tabby",
            Some("Tabby"),
            &args(&["Tabby.exe", "open", r"C:\work\tabby"]),
            None,
            |p| p == Path::new(r"C:\work\tabby"),
        )
        .expect("tabby target");
        assert_eq!(tabby.app.as_deref(), Some("tabby"));
        assert_eq!(tabby.value, r"C:\work\tabby");

        assert!(extract_live_restore_target(
            "tabby",
            Some("Tabby"),
            &args(&["Tabby.exe", "ssh", "user@host", "--cwd", r"C:\work\ignore"]),
            None,
            |_| true,
        )
        .is_none());

        let pebrel = extract_live_restore_target(
            "pebrel",
            Some("Pebrel"),
            &args(&["pebrel.exe", "--cwd", r"C:\work\pebrel"]),
            None,
            |p| p == Path::new(r"C:\work\pebrel"),
        )
        .expect("pebrel target");
        assert_eq!(pebrel.app.as_deref(), Some("pebrel"));
        assert_eq!(pebrel.value, r"C:\work\pebrel");

        assert_eq!(
            super::parse_file_url_to_local_path("file:///C:/Projects/%E6%96%87%E6%A1%A3"),
            Some(r"C:\Projects\文档".to_owned())
        );
        for bad_url in [
            "file:////server/share/secret",
            "file:///C:/work/../secret",
            "shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}",
            "https://example.test/dir",
        ] {
            assert!(
                super::parse_file_url_to_local_path(bad_url).is_none(),
                "should reject: {bad_url}"
            );
        }

        let explorer = extract_live_restore_target(
            "explorer",
            Some("Demo"),
            &args(&["explorer.exe"]),
            Some(r"C:\Projects\Demo"),
            |p| p == Path::new(r"C:\Projects\Demo"),
        )
        .expect("explorer target");
        assert_eq!(explorer.app.as_deref(), Some("file-explorer"));
        assert_eq!(explorer.value, r"C:\Projects\Demo");

        assert!(extract_live_restore_target(
            "explorer",
            Some("Program Manager"),
            &args(&["explorer.exe"]),
            None,
            |_| true,
        )
        .is_none());
    }

    #[test]
    fn creative_apps_extract_whitelisted_local_files_and_reject_unsafe_inputs() {
        for (app, path, expected_app, expected_ext) in [
            ("blender", r"C:\art\scene.blend", "blender", "blend"),
            ("fusion360", r"C:\cad\arm.f3d", "autodesk-fusion", "f3d"),
            ("bambu-studio", r"C:\print\box.3mf", "bambu-studio", "3mf"),
            ("lightroom", r"C:\photo\main.lrcat", "lightroom", "lrcat"),
            ("texworks", r"C:\docs\paper.tex", "texworks", "tex"),
        ] {
            let target = extract_live_restore_target(
                app,
                Some("Project"),
                &args(&["app.exe", path]),
                None,
                |p| p == Path::new(path),
            )
            .unwrap_or_else(|| panic!("expected target for {app}"));
            assert_eq!(target.kind, "creative_project");
            assert_eq!(target.app.as_deref(), Some(expected_app));
            assert_eq!(target.value, path);
            assert_eq!(
                target.metadata.get("extension").and_then(|v| v.as_str()),
                Some(expected_ext)
            );
        }

        // Reject UNC, traversal, executable extensions, and multi-file ambiguity.
        assert!(extract_live_restore_target(
            "blender",
            Some("UNC"),
            &args(&["blender.exe", r"\\server\share\scene.blend"]),
            None,
            |_| true,
        )
        .is_none());
        assert!(extract_live_restore_target(
            "blender",
            Some("Traversal"),
            &args(&["blender.exe", r"C:\art\..\scene.blend"]),
            None,
            |_| true,
        )
        .is_none());
        assert!(extract_live_restore_target(
            "texworks",
            Some("Script"),
            &args(&["texworks.exe", r"C:\docs\evil.ps1"]),
            None,
            |_| true,
        )
        .is_none());
        assert!(extract_live_restore_target(
            "blender",
            Some("Two"),
            &args(&["blender.exe", r"C:\art\a.blend", r"C:\art\b.blend"]),
            None,
            |_| true,
        )
        .is_none());
    }
}
