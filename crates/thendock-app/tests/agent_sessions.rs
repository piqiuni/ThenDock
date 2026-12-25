use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use chrono::{Duration, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;

const PASSPHRASE: &str = "synthetic-agent-session-test-passphrase";
const PROMPT_SENTINEL: &str = "SYNTHETIC_AGENT_CONVERSATION_SENTINEL_A11";

fn command(binary: &str, data_dir: &Path, sources: &[(&str, &Path)]) -> Command {
    let mut command = Command::new(binary);
    for name in [
        "THENDOCK_DATA_DIR",
        "THENDOCK_PASSPHRASE",
        "THENDOCK_KEY_PROVIDER",
        "THENDOCK_TEST_FAST_KDF",
        "THENDOCK_DEVICE_ID",
        "THENDOCK_MCP_AGENT_ID",
        "THENDOCK_UI_AGENT_ID",
        "THENDOCK_CODEX_SESSIONS_DIR",
        "THENDOCK_CLAUDE_PROJECTS_DIR",
        "THENDOCK_CURSOR_STORAGE_PATH",
        "THENDOCK_CHATGPT_EXPORT_PATH",
        "THENDOCK_CODEX_EXECUTABLE",
        "THENDOCK_CLAUDE_EXECUTABLE",
    ] {
        command.env_remove(name);
    }
    command
        .env("THENDOCK_DATA_DIR", data_dir)
        .env("THENDOCK_PASSPHRASE", PASSPHRASE)
        .env("THENDOCK_TEST_FAST_KDF", "1");
    for (name, value) in sources {
        command.env(name, value);
    }
    command
}

fn run_json(command: &mut Command, context: &str) -> Value {
    let output = command.output().expect("run isolated ThenDock CLI");
    assert_success(&output, context)
}

fn assert_success(output: &Output, context: &str) -> Value {
    assert!(
        output.status.success(),
        "{context} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{context} returned invalid JSON: {error}\nstdout: {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn write_fixtures(root: &Path) -> Vec<(&'static str, std::path::PathBuf)> {
    let codex_dir = root.join("codex");
    let claude_dir = root.join("claude");
    fs::create_dir_all(&codex_dir).unwrap();
    fs::create_dir_all(&claude_dir).unwrap();

    let codex_time = (Utc::now() - Duration::hours(4)).to_rfc3339();
    fs::write(
        codex_dir.join("synthetic.jsonl"),
        [
            json!({
                "timestamp": codex_time,
                "type": "session_meta",
                "payload": {
                    "id": "codex-production-1",
                    "title": "Codex synthetic session",
                    "project": "codex-synthetic-project",
                    "cwd": "/synthetic/codex",
                    "app_version": "codex-synthetic-1"
                }
            })
            .to_string(),
            json!({
                "timestamp": codex_time,
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "id": "codex-production-message",
                    "content": [{"type": "input_text", "text": PROMPT_SENTINEL}]
                }
            })
            .to_string(),
        ]
        .join("\n"),
    )
    .unwrap();

    let claude_time = (Utc::now() - Duration::hours(3)).to_rfc3339();
    fs::write(
        claude_dir.join("synthetic.jsonl"),
        [
            json!({
                "type": "user",
                "sessionId": "claude-production-1",
                "title": "Claude synthetic session",
                "project": "claude-synthetic-project",
                "cwd": "/synthetic/claude",
                "app_version": "claude-synthetic-2",
                "timestamp": claude_time,
                "message": {"role": "user", "content": PROMPT_SENTINEL}
            })
            .to_string(),
            json!({
                "type": "assistant",
                "sessionId": "claude-production-1",
                "timestamp": claude_time,
                "message": {"role": "assistant", "content": [{"type": "text", "text": "Synthetic reply"}]}
            })
            .to_string(),
        ]
        .join("\n"),
    )
    .unwrap();

    let cursor_path = root.join("cursor-sessions.json");
    let cursor_time = (Utc::now() - Duration::hours(2)).to_rfc3339();
    fs::write(
        &cursor_path,
        json!({
            "schema": "thendock.cursor.sessions.v1",
            "schema_version": 1,
            "sessions": [{
                "id": "cursor-production-1",
                "source": "cursor",
                "title": "Cursor synthetic session",
                "project": "cursor-synthetic-project",
                "cwd": "/synthetic/cursor",
                "started_at": cursor_time,
                "updated_at": cursor_time,
                "app_version": "cursor-synthetic-3",
                "messages": [{
                    "id": "cursor-production-message",
                    "role": "user",
                    "text": PROMPT_SENTINEL
                }]
            }]
        })
        .to_string(),
    )
    .unwrap();

    let chatgpt_path = root.join("chatgpt-export.json");
    let unix = (Utc::now() - Duration::hours(1)).timestamp();
    fs::write(
        &chatgpt_path,
        json!({
            "id": "chatgpt-production-1",
            "title": "ChatGPT synthetic session",
            "project": "chatgpt-synthetic-project",
            "app_version": "chatgpt-synthetic-4",
            "create_time": unix,
            "update_time": unix,
            "mapping": {
                "root": {"parent": null, "children": ["n1"], "message": null},
                "n1": {
                    "parent": "root",
                    "children": [],
                    "message": {
                        "id": "chatgpt-production-message",
                        "author": {"role": "user"},
                        "content": {"content_type": "text", "parts": [PROMPT_SENTINEL]},
                        "create_time": unix
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    vec![
        ("THENDOCK_CODEX_SESSIONS_DIR", codex_dir),
        ("THENDOCK_CLAUDE_PROJECTS_DIR", claude_dir),
        ("THENDOCK_CURSOR_STORAGE_PATH", cursor_path),
        ("THENDOCK_CHATGPT_EXPORT_PATH", chatgpt_path),
    ]
}

fn directory_contains(root: &Path, needle: &str) -> bool {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                pending.push(path);
            } else if fs::read(&path)
                .unwrap_or_default()
                .windows(needle.len())
                .any(|window| window == needle.as_bytes())
            {
                return true;
            }
        }
    }
    false
}

#[test]
fn production_agent_sync_persists_metadata_only_and_keeps_reopen_preview_side_effect_free() {
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    let sources = write_fixtures(temp.path());
    let source_refs = sources
        .iter()
        .map(|(name, path)| (*name, path.as_path()))
        .collect::<Vec<_>>();
    let opener = temp.path().join("synthetic-codex-opener.exe");
    fs::write(&opener, b"synthetic executable placeholder").unwrap();
    let binary = env!("CARGO_BIN_EXE_thendock");

    let mut status_command = command(binary, &data_dir, &source_refs);
    status_command.args(["agents", "status", "--json"]);
    let status = run_json(&mut status_command, "agent status");
    let source_rows = status["sources"].as_array().unwrap();
    assert_eq!(source_rows.len(), 7);
    for source in source_rows {
        let name = source["source"].as_str().unwrap();
        if matches!(name, "antigravity" | "opencode" | "cherry_studio") {
            assert_eq!(source["access"], "not_configured");
        } else {
            assert_eq!(source["access"], "ready");
        }
    }
    assert!(source_rows
        .iter()
        .any(|source| source["source"] == "codex" && source["session_entry"] == "supported"));
    assert!(source_rows.iter().any(|source| {
        source["source"] == "claude_code" && source["session_entry"] == "supported"
    }));
    assert!(source_rows
        .iter()
        .any(|source| source["source"] == "cursor" && source["session_entry"] == "view_only"));
    assert!(source_rows.iter().any(|source| {
        source["source"] == "chatgpt_web" && source["session_entry"] == "view_only"
    }));

    let mut sync_command = command(binary, &data_dir, &source_refs);
    sync_command.args([
        "agents",
        "sync",
        "--device-id",
        "device-synthetic-agent",
        "--json",
    ]);
    let synced = run_json(&mut sync_command, "agent metadata sync");
    assert_eq!(synced["import"]["observations_inserted"], 4);
    assert_eq!(synced["refresh"]["entries"].as_array().unwrap().len(), 7);

    let mut repeat_command = command(binary, &data_dir, &source_refs);
    repeat_command.args(["agents", "sync", "--json"]);
    let repeated = run_json(&mut repeat_command, "repeat agent metadata sync");
    assert_eq!(repeated["import"]["observations_inserted"], 0);
    assert_eq!(repeated["import"]["duplicates_skipped"], 4);

    let mut grant_command = command(binary, &data_dir, &source_refs);
    grant_command.args([
        "grant",
        "--bootstrap-admin",
        "--agent-id",
        "reader",
        "--permission",
        "manage,search_metadata,restore",
        "--json",
    ]);
    run_json(&mut grant_command, "grant metadata reader");

    let mut search_command = command(binary, &data_dir, &source_refs);
    search_command.args([
        "search",
        "--agent-id",
        "reader",
        "--query",
        "synthetic session",
        "--limit",
        "20",
        "--json",
    ]);
    let search = run_json(&mut search_command, "search imported agent metadata");
    assert_eq!(search["observations"].as_array().unwrap().len(), 4);
    let serialized = serde_json::to_string(&search).unwrap();
    assert!(!serialized.contains(PROMPT_SENTINEL));
    assert!(
        !directory_contains(&data_dir, PROMPT_SENTINEL),
        "conversation content leaked in plaintext into the encrypted data directory"
    );
    assert_eq!(search["visual_evidence"].as_array().unwrap().len(), 0);

    let mut preview_command = command(binary, &data_dir, &source_refs);
    preview_command.env("THENDOCK_CODEX_EXECUTABLE", &opener);
    preview_command.args([
        "preview-restore",
        "--agent-id",
        "reader",
        "--observation-id",
        "agent_observation:codex:codex-production-1",
        "--json",
    ]);
    let preview = run_json(&mut preview_command, "preview Codex session reopen");
    assert_eq!(preview["plan"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(preview["plan"]["items"][0]["disposition"], "reopenable");
    let action = preview["plan"]["items"][0]["proposed_action"]
        .as_str()
        .unwrap()
        .to_ascii_lowercase();
    assert!(action.contains("existing codex session only"));
    assert!(action.contains("do not resend prompts"));
    let serialized = serde_json::to_string(&preview).unwrap();
    assert!(!serialized.contains(PROMPT_SENTINEL));
    assert_eq!(
        opener.metadata().unwrap().len(),
        b"synthetic executable placeholder".len() as u64
    );
}
