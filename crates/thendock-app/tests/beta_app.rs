use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;
use thendock_app::{AppConfig, AppRuntime};
use thendock_core::{
    Capabilities, ContextStore, CoreError, SearchQuery, SourceKind, SourceRef, SyntheticScene,
    Timestamp, VisualEvidence,
};

const PASSPHRASE: &str = "synthetic-test-passphrase";
const BODY_SECRET: &str = "SYNTH_BODY_SECRET_7F31";
const TITLE_SECRET: &str = "SYNTH_TITLE_SECRET_91AC";
const URL_SECRET: &str = "https://synthetic.invalid/SYNTH_URL_SECRET_42DE";
const OCR_SECRET: &str = "SYNTH_OCR_SECRET_5B60";
const BLOB_SECRET: &str = "SYNTH_BLOB_SECRET_C3D8";

fn at(hour: u32, minute: u32, second: u32) -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 20, hour, minute, second)
        .single()
        .expect("valid synthetic timestamp")
}

fn synthetic_scene() -> SyntheticScene {
    SyntheticScene {
        schema_version: 1,
        observations: vec![thendock_core::Observation {
            id: "obs-synthetic-1".into(),
            device_id: "device-synthetic-1".into(),
            source: SourceRef::new(SourceKind::Editor, "fixture-editor")
                .with_version("synthetic-1.0"),
            object_id: URL_SECRET.into(),
            observed_at: at(10, 0, 0),
            recorded_at: at(10, 0, 1),
            capabilities: Capabilities::all_supported(),
            title: Some(format!("Synthetic {TITLE_SECRET}")),
            app: Some("FixtureEditor".into()),
            project: Some("fixture-project".into()),
            uri: Some(URL_SECRET.into()),
            searchable_text: Some(format!("synthetic body {BODY_SECRET}")),
            version: None,
            git: None,
            restore: None,
            payload: json!({"synthetic": true}),
        }],
        snapshots: Vec::new(),
        visual_evidence: vec![VisualEvidence {
            id: "shot-synthetic-1".into(),
            device_id: "device-synthetic-1".into(),
            display_id: "display-synthetic-1".into(),
            captured_at: at(10, 0, 30),
            recorded_at: at(10, 0, 31),
            blob_id: "blob-synthetic-1".into(),
            content_hash: "sha256:synthetic-shot".into(),
            width: 16,
            height: 16,
            mime_type: "image/png".into(),
            duplicate_of: None,
            ocr_text: Some(format!("synthetic OCR {OCR_SECRET}")),
            related_observation_ids: vec!["obs-synthetic-1".into()],
        }],
        gaps: Vec::new(),
    }
}

fn test_command(binary: &str, data_dir: &Path) -> Command {
    let mut command = Command::new(binary);
    for name in [
        "THENDOCK_DATA_DIR",
        "THENDOCK_PASSPHRASE",
        "THENDOCK_KEY_PROVIDER",
        "THENDOCK_TEST_FAST_KDF",
        "THENDOCK_MCP_AGENT_ID",
        "THENDOCK_UI_AGENT_ID",
        "THENDOCK_CAPTURE_TICK_INTERVAL_SECS",
        "THENDOCK_RETENTION_PURGE_INTERVAL_SECS",
        "THENDOCK_CODEX_SESSIONS_DIR",
        "THENDOCK_CLAUDE_PROJECTS_DIR",
        "THENDOCK_CURSOR_STORAGE_PATH",
        "THENDOCK_CHATGPT_EXPORT_PATH",
    ] {
        command.env_remove(name);
    }
    command
        .env("THENDOCK_DATA_DIR", data_dir)
        .env("THENDOCK_PASSPHRASE", PASSPHRASE)
        .env("THENDOCK_TEST_FAST_KDF", "1");
    command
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

fn scan_data_dir(data_dir: &Path) -> Vec<(PathBuf, String)> {
    let secrets = [
        BODY_SECRET,
        TITLE_SECRET,
        URL_SECRET,
        OCR_SECRET,
        BLOB_SECRET,
    ];
    let mut leaks = Vec::new();
    let mut pending = vec![data_dir.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).expect("read data directory") {
            let entry = entry.expect("directory entry");
            let path = entry.path();
            if entry.file_type().expect("file type").is_dir() {
                if entry.file_name() != "keys" {
                    pending.push(path);
                }
                continue;
            }
            let bytes = fs::read(&path).expect("read data file");
            let text = String::from_utf8_lossy(&bytes);
            for secret in secrets {
                if text.contains(secret) {
                    leaks.push((path.clone(), secret.to_owned()));
                }
            }
        }
    }
    leaks
}

#[test]
fn encrypted_store_requires_unlock_survives_restart_and_rejects_corruption() {
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    let config = AppConfig::isolated(&data_dir).with_passphrase(PASSPHRASE, true);
    {
        let runtime = AppRuntime::open(config.clone()).expect("open encrypted runtime");
        let report = runtime
            .store()
            .import_scene(&synthetic_scene())
            .expect("import encrypted scene");
        assert_eq!(report.observations_inserted, 1);
        assert_eq!(report.visual_evidence_inserted, 1);
        runtime
            .blobs()
            .put("blob-synthetic-1", BLOB_SECRET.as_bytes())
            .expect("write encrypted blob");
        let result = runtime
            .store()
            .search(&SearchQuery {
                text: Some(BODY_SECRET.to_owned()),
                ..SearchQuery::default()
            })
            .expect("search encrypted records");
        assert_eq!(result.observations[0].observation.id, "obs-synthetic-1");
        assert!(
            scan_data_dir(&data_dir).is_empty(),
            "sensitive plaintext found"
        );

        runtime.key_provider().lock();
        assert!(matches!(
            runtime.store().search(&SearchQuery::default()),
            Err(CoreError::PermissionDenied(_))
        ));
        assert!(matches!(
            runtime.blobs().get("blob-synthetic-1"),
            Err(CoreError::PermissionDenied(_))
        ));
    }

    let reopened = AppRuntime::open(config.clone()).expect("restart and unlock");
    let result = reopened
        .store()
        .search(&SearchQuery {
            text: Some(BODY_SECRET.to_owned()),
            ..SearchQuery::default()
        })
        .expect("search after restart");
    assert_eq!(result.observations.len(), 1);
    assert_eq!(
        reopened
            .blobs()
            .get("blob-synthetic-1")
            .expect("read blob after restart"),
        BLOB_SECRET.as_bytes()
    );
    let doctor = reopened.doctor().expect("doctor report");
    assert_eq!(doctor.status, "ok");
    assert_eq!(doctor.metadata.schema_version, 2);
    assert_eq!(doctor.metadata.records.observations, 1);
    assert!(doctor.restore.adapters.contains(&"chrome".to_owned()));
    assert!(doctor
        .restore
        .adapters
        .contains(&"agent_session".to_owned()));
    assert!(!doctor.unknown_capabilities.is_empty());
    drop(reopened);

    let wrong = AppConfig::isolated(&data_dir).with_passphrase("wrong-passphrase", true);
    let error = match AppRuntime::open(wrong) {
        Ok(_) => panic!("wrong passphrase unexpectedly unlocked data"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("failed to unlock"));
    temp.close().expect("close and release data directory");
}

#[test]
fn unsupported_schema_and_missing_key_fail_without_creating_replacement() {
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    let config = AppConfig::isolated(&data_dir).with_passphrase(PASSPHRASE, true);
    {
        let runtime = AppRuntime::open(config.clone()).unwrap();
        runtime.store().import_scene(&synthetic_scene()).unwrap();
    }
    let connection = rusqlite::Connection::open(config.database_path()).unwrap();
    connection
        .pragma_update(None, "user_version", 99_i64)
        .unwrap();
    drop(connection);
    let error = match AppRuntime::open(config.clone()) {
        Ok(_) => panic!("unsupported schema was accepted"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("unsupported encrypted store schema version 99"));

    let key_path = data_dir.join("keys").join("master.tdk");
    fs::remove_file(&key_path).unwrap();
    let error = match AppRuntime::open(config) {
        Ok(_) => panic!("missing key was replaced silently"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("key material is missing"));
    assert!(!key_path.exists(), "a replacement key must not be created");
    temp.close().unwrap();
}

#[test]
fn tampered_ciphertext_fails_closed_without_returning_plaintext() {
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    let config = AppConfig::isolated(&data_dir).with_passphrase(PASSPHRASE, true);
    {
        let runtime = AppRuntime::open(config.clone()).unwrap();
        runtime.store().import_scene(&synthetic_scene()).unwrap();
    }
    let connection = rusqlite::Connection::open(config.database_path()).unwrap();
    let (object_key, mut envelope): (Vec<u8>, Vec<u8>) = connection
        .query_row(
            "SELECT object_key, envelope FROM encrypted_context_records
             WHERE kind = 'observation' LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let last = envelope.len() - 1;
    envelope[last] ^= 0x01;
    connection
        .execute(
            "UPDATE encrypted_context_records SET envelope = ?1
             WHERE kind = 'observation' AND object_key = ?2",
            rusqlite::params![envelope, object_key],
        )
        .unwrap();
    drop(connection);
    let reopened = AppRuntime::open(config).expect("reopen must not decrypt all history");
    assert_eq!(reopened.store().stats().unwrap().observations, 1);
    let error = reopened
        .store()
        .search(&SearchQuery {
            text: Some(BODY_SECRET.to_owned()),
            ..SearchQuery::default()
        })
        .expect_err("tampered ciphertext was accepted");
    let message = format!("{error:#}");
    assert!(message.contains("cannot decrypt"), "{message}");
    assert!(!message.contains(BODY_SECRET), "{message}");
    drop(reopened);
    temp.close().unwrap();
}

#[cfg(windows)]
#[test]
fn windows_dpapi_key_unlocks_and_survives_restart() {
    let temp = TempDir::new().unwrap();
    let config = AppConfig::isolated(temp.path().join("data"));
    {
        let runtime = AppRuntime::open(config.clone()).expect("DPAPI first open");
        let doctor = runtime.doctor().unwrap();
        assert_eq!(doctor.key_provider, "windows-dpapi");
        assert!(doctor.key_unlocked);
    }
    let reopened = AppRuntime::open(config).expect("DPAPI restart");
    assert!(reopened.doctor().unwrap().key_unlocked);
    drop(reopened);
    temp.close().unwrap();
}

fn run_cli_search(data_dir: &Path, agent_id: &str, query: &str) -> Value {
    let output = test_command(env!("CARGO_BIN_EXE_thendock-cli"), data_dir)
        .args([
            "search",
            "--agent-id",
            agent_id,
            "--query",
            query,
            "--limit",
            "50",
            "--json",
        ])
        .output()
        .expect("run thendock-cli");
    assert_success(&output, "CLI search")
}

fn run_mcp_search(data_dir: &Path, agent_id: &str, query: &str) -> Value {
    let mut child = test_command(env!("CARGO_BIN_EXE_thendock-mcp"), data_dir)
        .args(["--agent-id", agent_id])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn thendock-mcp");
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "search_context",
                "arguments": {"text": query, "limit": 50}
            }
        }),
    ]
    .into_iter()
    .map(|value| value.to_string())
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";
    child
        .stdin
        .take()
        .expect("MCP stdin")
        .write_all(requests.as_bytes())
        .expect("write MCP requests");
    let output = child.wait_with_output().expect("wait for MCP");
    assert!(
        output.status.success(),
        "MCP failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let responses = String::from_utf8(output.stdout)
        .expect("MCP stdout UTF-8")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("MCP JSON response"))
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 2);
    responses[1]["result"]["structuredContent"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn production_binaries_share_encrypted_state_and_authorization() {
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    let scene_path = temp.path().join("scene.json");
    fs::write(
        &scene_path,
        serde_json::to_vec_pretty(&synthetic_scene()).unwrap(),
    )
    .unwrap();
    let scene_arg = scene_path.to_str().unwrap();

    let import = test_command(env!("CARGO_BIN_EXE_thendock"), &data_dir)
        .args(["import", scene_arg, "--json"])
        .output()
        .unwrap();
    let imported = assert_success(&import, "production import");
    assert_eq!(imported["observations_inserted"], 1);

    let doctor = test_command(env!("CARGO_BIN_EXE_thendock"), &data_dir)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    let doctor = assert_success(&doctor, "production doctor");
    assert_eq!(doctor["status"], "ok");
    assert_eq!(doctor["key_unlocked"], true);
    assert_eq!(doctor["metadata"]["schema_version"], 2);
    assert_eq!(doctor["metadata"]["records"]["observations"], 1);
    let expected_backend_status = if cfg!(windows) {
        "configured"
    } else {
        "unavailable_on_platform"
    };
    assert_eq!(doctor["capture"]["status"], expected_backend_status);
    assert_eq!(doctor["activity"]["status"], expected_backend_status);
    assert_eq!(doctor["runtime"]["status"], "stopped");
    assert!(!doctor["unknown_capabilities"]
        .as_array()
        .unwrap()
        .is_empty());

    let admin_grant = test_command(env!("CARGO_BIN_EXE_thendock"), &data_dir)
        .args([
            "grant",
            "--bootstrap-admin",
            "--agent-id",
            "admin",
            "--permission",
            "manage,search_metadata,read_file_content,read_screenshot",
            "--json",
        ])
        .output()
        .unwrap();
    assert_success(&admin_grant, "bootstrap admin grant");
    let agent_grant = test_command(env!("CARGO_BIN_EXE_thendock"), &data_dir)
        .args([
            "grant",
            "--caller-id",
            "admin",
            "--agent-id",
            "agent-full",
            "--permission",
            "search_metadata,read_file_content,manage",
            "--json",
        ])
        .output()
        .unwrap();
    assert_success(&agent_grant, "agent grant");

    let cli_full = run_cli_search(&data_dir, "agent-full", BODY_SECRET);
    assert_eq!(
        cli_full["observations"][0]["observation"]["id"],
        "obs-synthetic-1"
    );
    let mcp_full = run_mcp_search(&data_dir, "agent-full", BODY_SECRET);
    assert_eq!(mcp_full, cli_full);

    let ready_path = temp.path().join("ui-ready.txt");
    let mut ui_child = test_command(env!("CARGO_BIN_EXE_thendock"), &data_dir)
        .args([
            "ui",
            "--agent-id",
            "agent-full",
            "--ready-file",
            ready_path.to_str().unwrap(),
            "--no-runtime",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn production UI");
    let deadline = Instant::now() + Duration::from_secs(15);
    let base_url = loop {
        if let Ok(contents) = fs::read_to_string(&ready_path) {
            let value = contents.trim().to_owned();
            if !value.is_empty() {
                break value;
            }
        }
        if let Some(status) = ui_child.try_wait().unwrap() {
            let output = ui_child.wait_with_output().unwrap();
            panic!(
                "UI exited early with {status}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        if Instant::now() >= deadline {
            let _ = ui_child.kill();
            let output = ui_child.wait_with_output().unwrap();
            panic!(
                "UI did not become ready\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("HTTP client");
    let health_response = client
        .get(format!("{base_url}/healthz"))
        .send()
        .await
        .expect("health response");
    assert_eq!(health_response.status(), reqwest::StatusCode::OK);
    let health: Value = health_response.json().await.expect("health JSON");
    assert_eq!(health["status"], "ok");
    assert_eq!(health["metadata"]["schema_version"], 2);

    let ui_full: Value = client
        .get(format!("{base_url}/api/quick-search"))
        .query(&[("q", BODY_SECRET), ("limit", "50")])
        .send()
        .await
        .expect("UI search response")
        .error_for_status()
        .expect("UI search status")
        .json()
        .await
        .expect("UI search JSON");
    assert_eq!(ui_full, cli_full);

    let downgrade = test_command(env!("CARGO_BIN_EXE_thendock"), &data_dir)
        .args([
            "grant",
            "--caller-id",
            "admin",
            "--agent-id",
            "agent-full",
            "--permission",
            "search_metadata,manage",
            "--json",
        ])
        .output()
        .unwrap();
    assert_success(&downgrade, "downgrade shared grant");
    let ui_restricted: Value = client
        .get(format!("{base_url}/api/quick-search"))
        .query(&[("q", BODY_SECRET), ("limit", "50")])
        .send()
        .await
        .expect("UI restricted response")
        .error_for_status()
        .expect("UI restricted status")
        .json()
        .await
        .expect("UI restricted JSON");
    let cli_restricted = run_cli_search(&data_dir, "agent-full", BODY_SECRET);
    let mcp_restricted = run_mcp_search(&data_dir, "agent-full", BODY_SECRET);
    assert_eq!(ui_restricted, cli_restricted);
    assert_eq!(mcp_restricted, cli_restricted);
    assert!(cli_restricted["observations"]
        .as_array()
        .unwrap()
        .is_empty());

    let close_response = client
        .post(format!("{base_url}/api/window/close"))
        .json(&json!({}))
        .send()
        .await
        .expect("close response");
    assert_eq!(close_response.status(), reqwest::StatusCode::OK);
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = ui_child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = ui_child.kill();
            let output = ui_child.wait_with_output().unwrap();
            panic!(
                "UI did not exit after close\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(status.success(), "UI exited with {status}");
    drop(ui_child);
    assert!(
        scan_data_dir(&data_dir).is_empty(),
        "sensitive plaintext found in data directory"
    );
    temp.close().expect("UI and stores released data directory");
}

#[test]
fn run_command_accepts_finite_duration_and_reports_stopped_status() {
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    let grant = test_command(env!("CARGO_BIN_EXE_thendock"), &data_dir)
        .args([
            "grant",
            "--bootstrap-admin",
            "--agent-id",
            "local-user",
            "--permission",
            "manage,search_metadata",
            "--json",
        ])
        .output()
        .unwrap();
    assert_success(&grant, "bootstrap local UI grant");

    let ready_path = temp.path().join("run-ready.txt");
    let output = test_command(env!("CARGO_BIN_EXE_thendock"), &data_dir)
        .args([
            "run",
            "--duration",
            "1",
            "--no-runtime",
            "--agent-id",
            "local-user",
            "--ready-file",
            ready_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run finite duration");
    assert!(
        output.status.success(),
        "run failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let status_line = stdout
        .lines()
        .find_map(|line| serde_json::from_str::<Value>(line).ok())
        .expect("JSON runtime status line");
    assert_eq!(status_line["event"], "disabled");
    assert_eq!(status_line["runtime"]["running"], false);
    assert!(ready_path.exists(), "UI readiness file should be written");
}
