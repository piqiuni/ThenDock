mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use thendock_core::{AgentGrant, SearchResult};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("thendock-mcp-e2e-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_bin(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_thendock-mcp-fixture"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn binary_cli_and_mcp_share_synthetic_service_and_safe_audit() {
    let temp = TempDir::new();
    let scene_path = temp.path().join("scene.json");
    let grants_path = temp.path().join("grants.json");
    let audit_path = temp.path().join("audit.jsonl");
    fs::write(
        &scene_path,
        serde_json::to_vec(&common::test_scene()).unwrap(),
    )
    .unwrap();
    let base = [
        "--scene",
        scene_path.to_str().unwrap(),
        "--grant-file",
        grants_path.to_str().unwrap(),
        "--audit-file",
        audit_path.to_str().unwrap(),
    ];
    let mut admin_args = base.to_vec();
    admin_args.extend([
        "grant",
        "--bootstrap-admin",
        "--agent-id",
        common::ADMIN,
        "--permission",
        "manage,search_metadata",
        "--json",
    ]);
    let output = run_bin(&admin_args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let admin: AgentGrant = serde_json::from_slice(&output.stdout).unwrap();
    assert!(admin
        .permissions
        .contains(&thendock_core::PermissionScope::Manage));

    let mut agent_args = base.to_vec();
    agent_args.extend([
        "grant",
        "--caller-id",
        common::ADMIN,
        "--agent-id",
        common::AGENT_A,
        "--permission",
        "search_metadata,read_file_content",
        "--source",
        "editor",
        "--project",
        "proj-a",
        "--json",
    ]);
    assert!(run_bin(&agent_args).status.success());

    let mut search_args = base.to_vec();
    search_args.extend([
        "search",
        "--agent-id",
        common::AGENT_A,
        "--query",
        "E_BUILD_500",
        "--json",
    ]);
    let output = run_bin(&search_args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: SearchResult = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result.observations.len(), 1);
    assert_eq!(result.observations[0].observation.id, "obs-file-a");
    assert!(result.observations[0]
        .observation
        .searchable_text
        .as_deref()
        .unwrap()
        .contains("E_BUILD_500"));

    let mut serve_args = base.to_vec();
    serve_args.extend(["serve", "--agent-id", common::AGENT_A]);
    let lines = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "search_context", "arguments": {"text": "E_BUILD_500"}}
        }),
    ];
    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let mut child = Command::new(env!("CARGO_BIN_EXE_thendock-mcp-fixture"))
        .args(&serve_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let responses = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 2);
    assert_eq!(
        responses[1]["result"]["structuredContent"]["observations"][0]["observation"]["id"],
        "obs-file-a"
    );

    let audit = fs::read_to_string(&audit_path).unwrap();
    assert!(audit.contains("\"action\":\"search\""));
    for forbidden in [
        "E_BUILD_500",
        "PAYLOAD_SECRET",
        "hunter2",
        "SCREEN_OCR_SECRET",
        "PNG_SECRET_BYTES",
    ] {
        assert!(!audit.contains(forbidden), "audit leaked {forbidden}");
    }
}
