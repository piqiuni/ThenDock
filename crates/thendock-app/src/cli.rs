use std::io::{self, BufReader, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context as _, Result};
use serde::Serialize;
use serde_json::json;
use thendock_core::{ContextStore, CoreError, SyntheticScene};
use thendock_mcp::{CliAction, McpServerConfig, ServiceError};
use thendock_resource::{ModuleStateSnapshot, ResourceModule};
use thendock_ui::{ThemePreference, UiSessionSecret};

use crate::config::AppConfig;
use crate::ocr::{handle_internal_worker_entry, prewarm_worker_runtime};
use crate::runtime::AppRuntime;

const HELP: &str = "\
ThenDock Beta production app

Usage:
  thendock [--data-dir DIR] doctor [--json]
  thendock [--data-dir DIR] import SCENE.json [--json]
  thendock [--data-dir DIR] stats [--json]
  thendock [--data-dir DIR] maintenance [--json]
  thendock [--data-dir DIR] consent [--grant|--decline] [--json]
  thendock [--data-dir DIR] modules [--enable A,B] [--disable A,B] [--reset-defaults] [--json]
  thendock [--data-dir DIR] agents status [--json]
  thendock [--data-dir DIR] agents sync [--device-id ID] [--json]
  thendock [--data-dir DIR] export --agent-id ID [--format markdown|json] [--output FILE] [--force] [--from RFC3339] [--to RFC3339] [--project NAME] [--app NAME] [--source KIND] [--include-content] [--limit N] [--json]
  thendock [--data-dir DIR] backup create --output FILE [--passphrase-stdin] [--force] [--json]
  thendock backup verify --input FILE [--passphrase-stdin] [--json]
  thendock [--data-dir DIR] backup restore --input FILE --target-dir DIR [--passphrase-stdin] [--target-key-provider passphrase|dpapi] [--force] [--json]
  thendock [--data-dir DIR] run --session-stdin [--duration SECONDS] [--bind ADDR] [--agent-id ID] [--theme system|light|dark] [--ready-file FILE] [--no-runtime] [--diagnostic-browser] [--json]
  thendock [--data-dir DIR] ui --session-stdin [--duration SECONDS] [--bind ADDR] [--agent-id ID] [--theme system|light|dark] [--ready-file FILE] [--no-runtime] [--diagnostic-browser] [--json]
  thendock [--data-dir DIR] tray [--duration SECONDS] [--bind ADDR] [--agent-id ID] [--theme system|light|dark] [--diagnostic-browser] [--json]
  thendock [--data-dir DIR] mcp --agent-id ID [--allow-tool-agent-id]
  thendock [--data-dir DIR] grant --bootstrap-admin --agent-id ID --permission manage,search_metadata [--json]
  thendock [--data-dir DIR] <search|context|gaps|evidence|preview-restore|confirm-restore|delete-history|ask|grant|revoke|audit|list-grants> ...
  thendock-cli ...                 same production CLI, explicit CLI entry point
  thendock-mcp --agent-id ID       raw MCP JSON-RPC over stdio

Environment:
  THENDOCK_DATA_DIR                isolated data directory (default: user local app data)
  THENDOCK_KEY_PROVIDER            auto | dpapi | passphrase
  THENDOCK_PASSPHRASE              passphrase for non-DPAPI or isolated key mode
  THENDOCK_BACKUP_PASSPHRASE       passphrase for encrypted backup create/verify/restore
  THENDOCK_RESTORE_TARGET_PASSPHRASE optional target passphrase during backup restore
  THENDOCK_UI_BIND                 loopback bind address (default: 127.0.0.1:0)
  THENDOCK_UI_AGENT_ID             UI grant principal (default: local-user)
  THENDOCK_DEVICE_ID               device id stored with new observations
  THENDOCK_CODEX_SESSIONS_DIR      explicit authorized Codex JSONL directory
  THENDOCK_CLAUDE_PROJECTS_DIR     explicit authorized Claude Code projects directory
  THENDOCK_CURSOR_STORAGE_PATH     explicit authorized Cursor snapshot/database path
  THENDOCK_CHATGPT_EXPORT_PATH     explicit authorized ChatGPT export JSON
  THENDOCK_ANTIGRAVITY_DIR         explicit authorized Antigravity (agy) directory
  THENDOCK_OPENCODE_DIR            explicit authorized OpenCode directory
  THENDOCK_CHERRY_STUDIO_DIR       explicit authorized Cherry Studio backup/session directory
  THENDOCK_CODEX_EXECUTABLE        explicit native Codex executable for resume
  THENDOCK_CLAUDE_EXECUTABLE       explicit native Claude Code executable for resume
  THENDOCK_OPENCODE_EXECUTABLE     explicit native OpenCode executable for resume
  THENDOCK_OFFICE_SUITE            Office restore suite: auto|microsoft|wps (default: auto)
  THENDOCK_CAPTURE_TICK_INTERVAL_SECS  capture scheduler tick interval (default: 5)
  THENDOCK_RETENTION_PURGE_INTERVAL_SECS  background purge interval (default: 3600)

Runtime modules:
  activity, screen_capture, ocr, indexing, compression, agent_adapters,
  restore_adapters, mcp. Capture requires an effective activity module.

UI theme is stored encrypted per data directory; --theme sets that stored preference.
Legacy --scene, --grant-file, --audit-file and in-memory stores are not accepted.
";

pub fn run_main_entry() -> ExitCode {
    crate::dpi::enable_per_monitor_dpi_awareness();
    let raw = std::env::args().skip(1).collect::<Vec<_>>();
    if let Some(exit_code) = handle_internal_worker_entry(&raw) {
        return exit_code;
    }
    let json_errors = raw.iter().any(|arg| arg == "--json");
    let executable = std::env::args()
        .next()
        .and_then(|path| {
            std::path::Path::new(&path)
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_ascii_lowercase())
        })
        .unwrap_or_else(|| "thendock".to_owned());
    match run_app(raw, &executable) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report_error(&error, json_errors);
            ExitCode::from(1)
        }
    }
}

pub fn run_mcp_entry() -> ExitCode {
    crate::dpi::enable_per_monitor_dpi_awareness();
    let raw = std::env::args().skip(1).collect::<Vec<_>>();
    if let Some(exit_code) = handle_internal_worker_entry(&raw) {
        return exit_code;
    }
    match run_mcp_binary(raw) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report_error(&error, false);
            ExitCode::from(1)
        }
    }
}

fn run_app(raw: Vec<String>, executable: &str) -> Result<()> {
    let (data_dir, args) = extract_data_dir(raw)?;
    if args.is_empty() {
        if executable.contains("cli") {
            print!("{HELP}");
            return Ok(());
        }
        return run_ui_command(data_dir, Vec::new(), false);
    }
    match args[0].as_str() {
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(())
        }
        "doctor" => run_doctor(data_dir, &args[1..]),
        "import" => run_import(data_dir, &args[1..]),
        "stats" => run_stats(data_dir, &args[1..]),
        "maintenance" => run_maintenance(data_dir, &args[1..]),
        "consent" => run_consent(data_dir, &args[1..]),
        "modules" => run_modules(data_dir, &args[1..]),
        "agents" => run_agents(data_dir, &args[1..]),
        "export" => run_export(data_dir, &args[1..]),
        "backup" => run_backup(data_dir, &args[1..]),
        "run" | "ui" => run_ui_command(data_dir, args[1..].to_vec(), false),
        "tray" => run_ui_command(data_dir, args[1..].to_vec(), true),
        "mcp" | "serve" => run_mcp_command(data_dir, &args[1..]),
        _ => run_application_cli(data_dir, &args),
    }
}

fn extract_data_dir(raw: Vec<String>) -> Result<(Option<PathBuf>, Vec<String>)> {
    let mut data_dir = None;
    let mut remaining = Vec::new();
    let mut index = 0;
    while index < raw.len() {
        let arg = &raw[index];
        if arg == "--data-dir" {
            index += 1;
            let value = raw
                .get(index)
                .ok_or_else(|| anyhow!("--data-dir requires a value"))?;
            if value.trim().is_empty() {
                bail!("--data-dir must not be empty");
            }
            data_dir = Some(PathBuf::from(value));
        } else if let Some(value) = arg.strip_prefix("--data-dir=") {
            if value.trim().is_empty() {
                bail!("--data-dir must not be empty");
            }
            data_dir = Some(PathBuf::from(value));
        } else {
            remaining.push(arg.clone());
        }
        index += 1;
    }
    Ok((data_dir, remaining))
}

fn build_config(data_dir: Option<PathBuf>) -> Result<AppConfig> {
    let mut config = AppConfig::from_env().map_err(anyhow::Error::msg)?;
    if let Some(data_dir) = data_dir {
        config.data_dir = data_dir;
    }
    Ok(config)
}

fn run_doctor(data_dir: Option<PathBuf>, args: &[String]) -> Result<()> {
    let json = parse_only_flag(args, "--json", "doctor")?;
    let runtime = AppRuntime::open(build_config(data_dir)?)?;
    let report = runtime.doctor()?;
    if !report.data_dir_writable {
        bail!("data directory is not writable: {}", report.data_dir);
    }
    if json {
        print_json(&report)
    } else {
        println!("{}", report.render_text());
        Ok(())
    }
}

fn run_import(data_dir: Option<PathBuf>, args: &[String]) -> Result<()> {
    let json = args.iter().any(|arg| arg == "--json");
    let paths = args
        .iter()
        .filter(|arg| arg.as_str() != "--json")
        .collect::<Vec<_>>();
    if paths.len() != 1 {
        bail!("usage: thendock import SCENE.json [--json]");
    }
    let contents = std::fs::read_to_string(paths[0])
        .with_context(|| format!("failed to read scene {}", paths[0]))?;
    let scene: SyntheticScene = serde_json::from_str(&contents)
        .with_context(|| format!("failed to parse SyntheticScene {}", paths[0]))?;
    let runtime = AppRuntime::open(build_config(data_dir)?)?;
    let report = runtime.store().import_scene(&scene)?;
    if json {
        print_json(&report)
    } else {
        println!(
            "imported {} observations, {} snapshots, {} visual evidence, {} gaps; skipped {} duplicates",
            report.observations_inserted,
            report.snapshots_inserted,
            report.visual_evidence_inserted,
            report.gaps_inserted,
            report.duplicates_skipped
        );
        Ok(())
    }
}

fn run_stats(data_dir: Option<PathBuf>, args: &[String]) -> Result<()> {
    let json = parse_only_flag(args, "--json", "stats")?;
    let runtime = AppRuntime::open(build_config(data_dir)?)?;
    let stats = runtime.store().stats()?;
    if json {
        print_json(&stats)
    } else {
        println!(
            "observations={} snapshots={} visual_evidence={} gaps={}",
            stats.observations, stats.snapshots, stats.visual_evidence, stats.gaps
        );
        Ok(())
    }
}

fn run_agents(data_dir: Option<PathBuf>, args: &[String]) -> Result<()> {
    let action = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| anyhow!("agents requires status or sync"))?;
    if !matches!(action, "status" | "sync") {
        bail!("unknown agents action `{action}`; expected status or sync");
    }
    let json = args.iter().any(|arg| arg == "--json");
    let mut device_id = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
            "--device-id" if action == "sync" => {
                index += 1;
                let value = args
                    .get(index)
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| anyhow!("--device-id requires a non-empty value"))?;
                if value.len() > 128 || value.chars().any(char::is_control) {
                    bail!("--device-id must be at most 128 characters without control characters");
                }
                device_id = Some(value.clone());
                index += 1;
            }
            option => bail!("unknown option `{option}` for agents {action}"),
        }
    }
    let runtime = AppRuntime::open(build_config(data_dir)?)?;
    if action == "status" {
        let sources = runtime.agent_capability_matrix()?;
        if json {
            print_json(&json!({ "sources": sources }))
        } else {
            for source in sources {
                println!(
                    "{} access={:?} entry={:?} adapter_version={} application_version={}",
                    source.source,
                    source.access,
                    source.session_entry,
                    source.adapter_version.value,
                    source
                        .application_version
                        .as_ref()
                        .map(|version| version.value.as_str())
                        .unwrap_or("unknown")
                );
            }
            Ok(())
        }
    } else {
        let device_id = device_id.unwrap_or_else(|| runtime.config().device_id.clone());
        let (refresh, import) = runtime.sync_agent_observations(&device_id)?;
        if json {
            print_json(&json!({
                "refresh": refresh,
                "import": import,
            }))
        } else {
            println!(
                "agent metadata imported: observations={} duplicates_skipped={}",
                import.observations_inserted, import.duplicates_skipped
            );
            Ok(())
        }
    }
}

fn run_maintenance(data_dir: Option<PathBuf>, args: &[String]) -> Result<()> {
    let json = parse_only_flag(args, "--json", "maintenance")?;
    let runtime = AppRuntime::open(build_config(data_dir)?)?;
    let report = runtime.purge_expired()?;
    if json {
        print_json(&report)
    } else {
        println!(
            "purged {} observations, {} snapshots, {} visual evidence, {} gaps",
            report.observations, report.snapshots, report.visual_evidence, report.gaps
        );
        Ok(())
    }
}

fn run_export(data_dir: Option<PathBuf>, args: &[String]) -> Result<()> {
    let mut agent_id: Option<String> = None;
    let mut format = crate::export::ExportFormat::Markdown;
    let mut output_path: Option<PathBuf> = None;
    let mut force = false;
    let mut from = None;
    let mut to = None;
    let mut project = None;
    let mut app = None;
    let mut source = None;
    let mut include_content = false;
    let mut limit = crate::export::DEFAULT_EXPORT_LIMIT;
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let (name, inline) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v.to_owned())),
            _ => (arg, None),
        };
        let next_value = |idx: &mut usize, inline: Option<String>, flag: &str| -> Result<String> {
            match inline {
                Some(v) => Ok(v),
                None => {
                    *idx += 1;
                    args.get(*idx)
                        .cloned()
                        .ok_or_else(|| anyhow!("{flag} requires a value"))
                }
            }
        };
        match name {
            "--json" if inline.is_none() => json = true,
            "--force" if inline.is_none() => force = true,
            "--include-content" if inline.is_none() => include_content = true,
            "--agent-id" => agent_id = Some(next_value(&mut index, inline, "--agent-id")?),
            "--format" => {
                let raw = next_value(&mut index, inline, "--format")?;
                format = crate::export::ExportFormat::parse(&raw)?;
            }
            "--output" => {
                output_path = Some(PathBuf::from(next_value(&mut index, inline, "--output")?))
            }
            "--from" => {
                let raw = next_value(&mut index, inline, "--from")?;
                from = Some(
                    chrono::DateTime::parse_from_rfc3339(raw.trim())
                        .map(|dt| dt.with_timezone(&chrono::Utc))
                        .map_err(|_| anyhow!("invalid --from RFC3339 timestamp `{raw}`"))?,
                );
            }
            "--to" => {
                let raw = next_value(&mut index, inline, "--to")?;
                to = Some(
                    chrono::DateTime::parse_from_rfc3339(raw.trim())
                        .map(|dt| dt.with_timezone(&chrono::Utc))
                        .map_err(|_| anyhow!("invalid --to RFC3339 timestamp `{raw}`"))?,
                );
            }
            "--project" => project = Some(next_value(&mut index, inline, "--project")?),
            "--app" => app = Some(next_value(&mut index, inline, "--app")?),
            "--source" => {
                let raw = next_value(&mut index, inline, "--source")?;
                source = Some(parse_export_source(&raw)?);
            }
            "--limit" => {
                let raw = next_value(&mut index, inline, "--limit")?;
                limit = raw
                    .parse::<usize>()
                    .map_err(|_| anyhow!("invalid --limit `{raw}`"))?;
            }
            other => bail!("unknown option `{other}` for export"),
        }
        index += 1;
    }
    let principal_id = agent_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| anyhow!("export requires --agent-id"))?;
    let runtime = AppRuntime::open(build_config(data_dir)?)?;
    let principal = thendock_core::Principal {
        id: principal_id,
        kind: thendock_core::PrincipalKind::User,
        display_name: None,
    };
    let options = crate::export::ExportOptions {
        format,
        from,
        to,
        project,
        app,
        source,
        include_content,
        limit,
    };
    let bundle = runtime.export_history(&principal, &options)?;
    if let Some(path) = output_path {
        if path.exists() && !force {
            bail!(
                "refusing to overwrite existing file {} without --force",
                path.display()
            );
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, bundle.content.as_bytes())
            .with_context(|| format!("failed to write export to {}", path.display()))?;
        if json {
            print_json(&json!({
                "output": path.display().to_string(),
                "format": bundle.format,
                "filename": bundle.filename,
                "observation_count": bundle.observation_count,
                "visual_evidence_count": bundle.visual_evidence_count,
                "gap_count": bundle.gap_count,
                "excluded_filtered": bundle.excluded_filtered,
                "redacted": bundle.redacted,
            }))
        } else {
            println!(
                "exported {} observations, {} visual metadata, {} gaps (filtered {}) to {}",
                bundle.observation_count,
                bundle.visual_evidence_count,
                bundle.gap_count,
                bundle.excluded_filtered,
                path.display()
            );
            Ok(())
        }
    } else if json {
        print_json(&bundle)
    } else {
        print!("{}", bundle.content);
        Ok(())
    }
}

fn parse_export_source(raw: &str) -> Result<thendock_core::SourceKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "activity" => Ok(thendock_core::SourceKind::Activity),
        "workspace" => Ok(thendock_core::SourceKind::Workspace),
        "screen" => Ok(thendock_core::SourceKind::Screen),
        "browser" => Ok(thendock_core::SourceKind::Browser),
        "editor" => Ok(thendock_core::SourceKind::Editor),
        "terminal" => Ok(thendock_core::SourceKind::Terminal),
        "office" => Ok(thendock_core::SourceKind::Office),
        "agent" => Ok(thendock_core::SourceKind::Agent),
        "file" => Ok(thendock_core::SourceKind::File),
        "other" => Ok(thendock_core::SourceKind::Other),
        other => bail!("unknown source kind `{other}`"),
    }
}

fn read_backup_passphrase(passphrase_stdin: bool) -> Result<String> {
    let raw = if passphrase_stdin {
        let mut line = String::new();
        io::stdin()
            .read_line(&mut line)
            .context("failed to read backup passphrase from stdin")?;
        line.trim_end_matches(&['\r', '\n'][..]).to_owned()
    } else {
        std::env::var("THENDOCK_BACKUP_PASSPHRASE").map_err(|_| {
            anyhow!("backup passphrase required; pass --passphrase-stdin or set THENDOCK_BACKUP_PASSPHRASE")
        })?
    };
    if raw.len() < 8 {
        bail!("backup passphrase must contain at least 8 characters");
    }
    Ok(raw)
}

fn run_backup(data_dir: Option<PathBuf>, args: &[String]) -> Result<()> {
    let action = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| anyhow!("backup requires create, verify, or restore"))?;
    if !matches!(action, "create" | "verify" | "restore") {
        bail!("unknown backup action `{action}`; expected create, verify, or restore");
    }
    let mut output_path: Option<PathBuf> = None;
    let mut input_path: Option<PathBuf> = None;
    let mut target_dir: Option<PathBuf> = None;
    let mut target_key_mode = crate::backup::RestoreKeyMode::Passphrase;
    let mut passphrase_stdin = false;
    let mut force = false;
    let mut json = false;
    let mut index = 1;
    while index < args.len() {
        let arg = args[index].as_str();
        let (name, inline) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v.to_owned())),
            _ => (arg, None),
        };
        if name == "--passphrase" {
            bail!(
                "--passphrase CLI argument is forbidden; use --passphrase-stdin or THENDOCK_BACKUP_PASSPHRASE"
            );
        }
        let next_value = |idx: &mut usize, inline: Option<String>, flag: &str| -> Result<String> {
            match inline {
                Some(v) => Ok(v),
                None => {
                    *idx += 1;
                    args.get(*idx)
                        .cloned()
                        .ok_or_else(|| anyhow!("{flag} requires a value"))
                }
            }
        };
        match name {
            "--json" if inline.is_none() => json = true,
            "--force" if inline.is_none() => force = true,
            "--passphrase-stdin" if inline.is_none() => passphrase_stdin = true,
            "--output" if action == "create" => {
                output_path = Some(PathBuf::from(next_value(&mut index, inline, "--output")?));
            }
            "--input" if matches!(action, "verify" | "restore") => {
                input_path = Some(PathBuf::from(next_value(&mut index, inline, "--input")?));
            }
            "--target-dir" if action == "restore" => {
                target_dir = Some(PathBuf::from(next_value(
                    &mut index,
                    inline,
                    "--target-dir",
                )?));
            }
            "--target-key-provider" if action == "restore" => {
                let raw = next_value(&mut index, inline, "--target-key-provider")?;
                target_key_mode = crate::backup::RestoreKeyMode::parse(&raw)?;
            }
            other => bail!("unknown option `{other}` for backup {action}"),
        }
        index += 1;
    }
    let fast_kdf = std::env::var("THENDOCK_TEST_FAST_KDF").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "fast"
        )
    });
    match action {
        "create" => {
            let output_path =
                output_path.ok_or_else(|| anyhow!("backup create requires --output FILE"))?;
            let passphrase = read_backup_passphrase(passphrase_stdin)?;
            let runtime = AppRuntime::open(build_config(data_dir)?)?;
            let (archive, summary) = runtime.create_backup_bytes(&passphrase, fast_kdf)?;
            crate::backup::write_backup_file(&output_path, &archive, force)?;
            if json {
                print_json(&json!({
                    "output": output_path.display().to_string(),
                    "schema_version": summary.schema_version,
                    "created_at": summary.created_at,
                    "entry_count": summary.entry_count,
                    "archive_bytes": summary.archive_bytes,
                    "archive_sha256": summary.archive_sha256,
                    "plaintext_temp_files_written": summary.plaintext_temp_files_written,
                }))
            } else {
                println!(
                    "created encrypted backup {} ({} entries, {} bytes, sha256={})",
                    output_path.display(),
                    summary.entry_count,
                    summary.archive_bytes,
                    summary.archive_sha256
                );
                Ok(())
            }
        }
        "verify" => {
            let input_path =
                input_path.ok_or_else(|| anyhow!("backup verify requires --input FILE"))?;
            let passphrase = read_backup_passphrase(passphrase_stdin)?;
            let bytes = std::fs::read(&input_path)
                .with_context(|| format!("failed to read backup {}", input_path.display()))?;
            let result = crate::backup::verify_backup_bytes(&bytes, &passphrase)?;
            if json {
                print_json(&result)
            } else {
                println!(
                    "backup valid: {} entries, {} bytes, sha256={}",
                    result.entry_count, result.total_entry_bytes, result.archive_sha256
                );
                Ok(())
            }
        }
        "restore" => {
            let input_path =
                input_path.ok_or_else(|| anyhow!("backup restore requires --input FILE"))?;
            let target_dir =
                target_dir.ok_or_else(|| anyhow!("backup restore requires --target-dir DIR"))?;
            let backup_passphrase = read_backup_passphrase(passphrase_stdin)?;
            let target_passphrase = std::env::var("THENDOCK_RESTORE_TARGET_PASSPHRASE")
                .ok()
                .filter(|v| v.len() >= 8)
                .unwrap_or_else(|| backup_passphrase.clone());
            let bytes = std::fs::read(&input_path)
                .with_context(|| format!("failed to read backup {}", input_path.display()))?;
            let report = crate::backup::restore_backup_bytes(
                &bytes,
                &backup_passphrase,
                &target_passphrase,
                &target_dir,
                target_key_mode,
                force,
                fast_kdf,
            )?;
            if json {
                print_json(&report)
            } else {
                println!(
                    "restored {} entries ({} observations) to {} (key={})",
                    report.entry_count, report.observations, report.target_dir, report.key_provider
                );
                Ok(())
            }
        }
        _ => unreachable!(),
    }
}

fn run_consent(data_dir: Option<PathBuf>, args: &[String]) -> Result<()> {
    let mut grant = false;
    let mut decline = false;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--grant" => grant = true,
            "--decline" => decline = true,
            "--json" => json = true,
            _ => bail!("unknown option `{arg}` for consent"),
        }
    }
    if grant && decline {
        bail!("--grant and --decline cannot be used together");
    }
    let runtime = AppRuntime::open(build_config(data_dir)?)?;
    let consent = if grant {
        runtime.grant_recording_consent()?
    } else if decline {
        runtime.decline_recording_consent()?
    } else {
        runtime.recording_consent()
    };
    if json {
        print_json(&serde_json::json!({
            "consent": consent,
            "capture_consent_granted": runtime.recording().capture_consent_granted()?,
        }))
    } else {
        println!("recording consent: {}", consent.as_str());
        Ok(())
    }
}

fn run_modules(data_dir: Option<PathBuf>, args: &[String]) -> Result<()> {
    let mut enable = Vec::new();
    let mut disable = Vec::new();
    let mut reset_defaults = false;
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "--json" => json = true,
            "--reset-defaults" => reset_defaults = true,
            "--enable" | "--disable" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| anyhow!("{arg} requires a comma-separated module list"))?;
                let modules = parse_module_list(value)?;
                if arg == "--enable" {
                    enable.extend(modules);
                } else {
                    disable.extend(modules);
                }
            }
            _ => bail!("unknown option `{arg}` for modules"),
        }
        index += 1;
    }
    if reset_defaults && (!enable.is_empty() || !disable.is_empty()) {
        bail!("--reset-defaults cannot be combined with --enable or --disable");
    }
    if enable.iter().any(|module| disable.contains(module)) {
        bail!("a module cannot be enabled and disabled in the same command");
    }
    let runtime = AppRuntime::open(build_config(data_dir)?)?;
    let state = if reset_defaults {
        runtime.modules().reset_defaults()?
    } else if !enable.is_empty() || !disable.is_empty() {
        let current = runtime.module_state();
        if current.fail_closed {
            bail!(
                "runtime module configuration unavailable; use --reset-defaults to restore safe defaults"
            );
        }
        let mut configured = current.configured_modules;
        for module in disable {
            configured.remove(&module);
        }
        for module in enable {
            configured.insert(module);
        }
        runtime.modules().set_configured(configured)?
    } else {
        runtime.module_state()
    };
    if json {
        print_json(&state)
    } else {
        print_module_state(&state);
        Ok(())
    }
}

fn parse_module_list(value: &str) -> Result<Vec<ResourceModule>> {
    let mut modules = Vec::new();
    for item in value.split(',') {
        let module = ResourceModule::parse(item)
            .ok_or_else(|| anyhow!("unknown runtime module `{item}`"))?;
        if !modules.contains(&module) {
            modules.push(module);
        }
    }
    if modules.is_empty() {
        bail!("module list cannot be empty");
    }
    Ok(modules)
}

fn print_module_state(state: &ModuleStateSnapshot) {
    for module in ResourceModule::ALL {
        let availability = state.availability(module);
        let configured = if state.configured_modules.contains(&module) {
            "yes"
        } else {
            "no"
        };
        let effective = if state.effective_modules.contains(&module) {
            "yes"
        } else {
            "no"
        };
        let reasons = availability
            .reasons
            .iter()
            .map(|reason| match reason {
                thendock_resource::ModuleBlockReason::UserDisabled => "user_disabled",
                thendock_resource::ModuleBlockReason::DependencyDisabled { .. } => {
                    "dependency_disabled"
                }
                thendock_resource::ModuleBlockReason::PolicyDeferred { .. } => "policy_deferred",
                thendock_resource::ModuleBlockReason::ConfigurationUnavailable => {
                    "configuration_unavailable"
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        println!(
            "{}: configured={configured} effective={effective} blocked_by={}",
            module.as_str(),
            if reasons.is_empty() {
                "none"
            } else {
                reasons.as_str()
            }
        );
    }
}

fn parse_only_flag(args: &[String], flag: &str, command: &str) -> Result<bool> {
    let mut matched = false;
    for arg in args {
        if arg == flag {
            matched = true;
        } else {
            bail!("unknown option `{arg}` for {command}");
        }
    }
    Ok(matched)
}

fn run_ui_command(data_dir: Option<PathBuf>, args: Vec<String>, native_tray: bool) -> Result<()> {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        print!("{HELP}");
        return Ok(());
    }
    let mut config = build_config(data_dir)?;
    let mut ready_file = None;
    let mut theme = None;
    let mut duration = None;
    let mut runtime_enabled = true;
    let mut json_status = false;
    let mut session_from_stdin = false;
    let mut diagnostic_browser = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (arg, None),
        };
        if matches!(
            name,
            "--no-runtime" | "--json" | "--session-stdin" | "--diagnostic-browser"
        ) {
            if inline.is_some() {
                bail!("{name} does not accept a value");
            }
            if name == "--no-runtime" {
                if native_tray {
                    bail!("tray requires the production runtime and does not accept --no-runtime");
                }
                runtime_enabled = false;
            } else if name == "--json" {
                json_status = true;
            } else if name == "--diagnostic-browser" {
                diagnostic_browser = true;
            } else {
                if native_tray {
                    bail!("tray manages its own on-demand UI session and does not accept --session-stdin");
                }
                session_from_stdin = true;
            }
            index += 1;
            continue;
        }
        if !matches!(
            name,
            "--bind" | "--agent-id" | "--theme" | "--ready-file" | "--duration"
        ) {
            bail!("unknown option `{arg}` for run/ui");
        }
        let value = match inline {
            Some(value) => value,
            None => {
                index += 1;
                args.get(index)
                    .cloned()
                    .ok_or_else(|| anyhow!("{name} requires a value"))?
            }
        };
        match name {
            "--bind" => {
                config.ui_bind = value
                    .parse::<SocketAddr>()
                    .map_err(|error| anyhow!("invalid --bind `{value}`: {error}"))?;
            }
            "--agent-id" => {
                if value.trim().is_empty() {
                    bail!("--agent-id must not be empty");
                }
                config.ui_agent_id = value;
            }
            "--theme" => {
                theme = Some(parse_theme(&value)?);
            }
            "--ready-file" => ready_file = Some(PathBuf::from(value)),
            "--duration" => {
                let seconds = value
                    .parse::<u64>()
                    .map_err(|_| anyhow!("invalid --duration `{value}`: expected seconds"))?;
                if seconds == 0 {
                    bail!("--duration must be greater than zero");
                }
                duration = Some(std::time::Duration::from_secs(seconds));
            }
            _ => unreachable!(),
        }
        index += 1;
    }
    let bind = config.ui_bind;
    let agent_id = config.ui_agent_id.clone();
    let session = if native_tray {
        None
    } else if session_from_stdin {
        Some(
            UiSessionSecret::read_stdin(&mut io::stdin().lock())
                .context("failed to read UI session credentials from stdin")?,
        )
    } else {
        bail!(
            "run/ui requires --session-stdin; the trusted parent supplies the per-launch UI session over stdin"
        );
    };
    prewarm_worker_runtime();
    let runtime = Arc::new(AppRuntime::open(config)?);
    let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to initialize UI runtime")?;
    let options = crate::runtime::UiRunOptions {
        duration,
        runtime_enabled,
        json_status,
        diagnostic_browser,
    };
    if native_tray {
        tokio_runtime.block_on(
            runtime
                .serve_native_tray_with_optional_theme(bind, agent_id, theme, ready_file, options),
        )
    } else {
        tokio_runtime
            .block_on(runtime.serve_ui_with_optional_theme_and_session(
                bind,
                agent_id,
                theme,
                ready_file,
                options,
                session.expect("validated non-tray session credential"),
            ))
            .map(|_| ())
    }
}

fn parse_theme(value: &str) -> Result<ThemePreference> {
    match value.to_ascii_lowercase().as_str() {
        "system" => Ok(ThemePreference::System),
        "light" => Ok(ThemePreference::Light),
        "dark" => Ok(ThemePreference::Dark),
        other => bail!("unknown theme `{other}`; use system, light or dark"),
    }
}

fn parse_mcp_config(args: &[String], allow_env_identity: bool) -> Result<McpServerConfig> {
    let mut configured_agent_id = if allow_env_identity {
        std::env::var("THENDOCK_MCP_AGENT_ID")
            .ok()
            .filter(|value| !value.trim().is_empty())
    } else {
        None
    };
    let mut allow_tool_agent_id = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        match name {
            "--agent-id" => {
                let value = match inline {
                    Some(value) => value,
                    None => {
                        index += 1;
                        args.get(index)
                            .cloned()
                            .ok_or_else(|| anyhow!("--agent-id requires a value"))?
                    }
                };
                if value.trim().is_empty() {
                    bail!("--agent-id must not be empty");
                }
                configured_agent_id = Some(value);
            }
            "--allow-tool-agent-id" if inline.is_none() => allow_tool_agent_id = true,
            _ => bail!("unknown option `{arg}` for mcp"),
        }
        index += 1;
    }
    if configured_agent_id.is_none() && !allow_tool_agent_id {
        bail!("MCP server requires --agent-id unless --allow-tool-agent-id is set");
    }
    Ok(McpServerConfig {
        configured_agent_id,
        allow_tool_agent_id,
    })
}

fn run_mcp_command(data_dir: Option<PathBuf>, args: &[String]) -> Result<()> {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        print!("{HELP}");
        return Ok(());
    }
    let config = parse_mcp_config(args, true)?;
    let runtime = AppRuntime::open(build_config(data_dir)?)?;
    if let Some(agent_id) = config.configured_agent_id.as_deref() {
        runtime.ensure_grant(agent_id)?;
    }
    runtime.serve_mcp(config, BufReader::new(io::stdin()), io::stdout())
}

fn run_mcp_binary(raw: Vec<String>) -> Result<()> {
    let (data_dir, args) = extract_data_dir(raw)?;
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        print!("{HELP}");
        return Ok(());
    }
    run_mcp_command(data_dir, &args)
}

fn run_application_cli(data_dir: Option<PathBuf>, args: &[String]) -> Result<()> {
    let forbidden = [
        "--scene",
        "--grant-file",
        "--audit-file",
        "--ai-command",
        "--ai-arg",
    ];
    for arg in args {
        let name = arg.split_once('=').map(|(name, _)| name).unwrap_or(arg);
        if forbidden.contains(&name) {
            bail!(
                "legacy option `{name}` is disabled in the production entry point; \
                 data and grants come from THENDOCK_DATA_DIR"
            );
        }
    }
    let runtime = AppRuntime::open(build_config(data_dir)?)?;
    let app = runtime.application();
    match thendock_mcp::dispatch_cli(app.as_ref(), args).map_err(anyhow::Error::new)? {
        CliAction::Print { stdout, .. } => {
            let mut output = io::stdout().lock();
            writeln!(output, "{stdout}")?;
            output.flush()?;
            Ok(())
        }
        CliAction::Serve(config) => {
            if let Some(agent_id) = config.configured_agent_id.as_deref() {
                runtime.ensure_grant(agent_id)?;
            }
            runtime.serve_mcp(config, BufReader::new(io::stdin()), io::stdout())
        }
    }
}

fn print_json<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn report_error(error: &anyhow::Error, json: bool) {
    if json {
        let body = serde_json::json!({
            "error": {
                "code": error_code(error),
                "message": error.to_string(),
            }
        });
        eprintln!("{body}");
    } else {
        eprintln!("error: {error:#}");
    }
}

fn error_code(error: &anyhow::Error) -> &'static str {
    if let Some(error) = error.downcast_ref::<ServiceError>() {
        return error.code();
    }
    if let Some(error) = error.downcast_ref::<CoreError>() {
        return match error {
            CoreError::PermissionDenied(_) => "permission_denied",
            CoreError::InvalidInput(_) => "invalid_input",
            CoreError::NotFound(_) => "not_found",
            CoreError::Unavailable(_) => "unavailable",
            CoreError::Storage(_) => "storage_error",
            CoreError::Io(_) => "io_error",
            CoreError::Serialization(_) => "serialization_error",
        };
    }
    "startup_error"
}
