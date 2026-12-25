use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;
use thendock_app::{AppConfig, AppRuntime};
use thendock_core::{
    AgentGrant, Capabilities, ContextStore, Observation, PermissionScope, PermissionSet,
    RecordingState, SearchQuery, SourceKind, SourceRef, SyntheticScene, Timestamp,
};
use thendock_mcp::GrantStore;
use thendock_privacy::RecordingConsentState;
use thendock_ui::UiSessionSecret;

const PASSPHRASE: &str = "synthetic-alpha-privacy-passphrase";
const HISTORY_SECRET: &str = "SYNTH_ALPHA_PRIVACY_HISTORY_5E7A";

fn config(data_dir: &Path) -> AppConfig {
    AppConfig::isolated(data_dir).with_passphrase(PASSPHRASE, true)
}

fn at(seconds: u32) -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, seconds)
        .single()
        .expect("valid synthetic timestamp")
}

fn history_scene() -> SyntheticScene {
    SyntheticScene {
        schema_version: 1,
        observations: vec![Observation {
            id: "obs-alpha-privacy-history".into(),
            device_id: "device-synthetic-privacy".into(),
            source: SourceRef::new(SourceKind::Editor, "fixture-editor")
                .with_version("synthetic-1.0"),
            object_id: "synthetic://alpha-privacy/history".into(),
            observed_at: at(0),
            recorded_at: at(1),
            capabilities: Capabilities::all_supported(),
            title: Some(format!("Synthetic historical note {HISTORY_SECRET}")),
            app: Some("FixtureEditor".into()),
            project: Some("fixture-privacy".into()),
            uri: Some("synthetic://alpha-privacy/history".into()),
            searchable_text: Some(format!("synthetic body {HISTORY_SECRET}")),
            version: None,
            git: None,
            restore: None,
            payload: json!({"synthetic": true}),
        }],
        snapshots: Vec::new(),
        visual_evidence: Vec::new(),
        gaps: Vec::new(),
    }
}

fn prepare_data_dir(temp: &TempDir) -> PathBuf {
    let data_dir = temp.path().join("data");
    let runtime = AppRuntime::open(config(&data_dir)).expect("prepare synthetic runtime");
    runtime
        .store()
        .import_scene(&history_scene())
        .expect("import synthetic history");
    let mut permissions = PermissionSet::new();
    permissions.extend([
        PermissionScope::SearchMetadata,
        PermissionScope::Manage,
        PermissionScope::ReadScreenshot,
    ]);
    runtime
        .grants()
        .put(AgentGrant {
            principal_id: "local-user".into(),
            permissions,
            ..AgentGrant::default()
        })
        .expect("grant isolated UI principal");
    drop(runtime);
    data_dir
}

fn run_ui_with_session(binary: &str, data_dir: &Path, mode: &str, no_runtime: bool) -> Output {
    let session = UiSessionSecret::generate().expect("generate UI session");
    let mut command = command(binary, data_dir);
    command.args([
        mode,
        "--session-stdin",
        "--duration",
        "1",
        "--agent-id",
        "local-user",
    ]);
    if no_runtime {
        command.arg("--no-runtime");
    }
    command.arg("--json");
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("start {mode}: {error}"));
    let mut stdin = child.stdin.take().expect("UI session stdin");
    session
        .write_stdin(&mut stdin)
        .expect("write UI session credential");
    drop(stdin);
    child.wait_with_output().expect("wait for UI child")
}

fn command(binary: &str, data_dir: &Path) -> Command {
    let mut command = Command::new(binary);
    for name in [
        "THENDOCK_DATA_DIR",
        "THENDOCK_PASSPHRASE",
        "THENDOCK_KEY_PROVIDER",
        "THENDOCK_TEST_FAST_KDF",
        "THENDOCK_UI_BIND",
        "THENDOCK_UI_AGENT_ID",
        "THENDOCK_CAPTURE_TICK_INTERVAL_SECS",
        "THENDOCK_RETENTION_PURGE_INTERVAL_SECS",
        "THENDOCK_MCP_AGENT_ID",
    ] {
        command.env_remove(name);
    }
    command
        .env("THENDOCK_DATA_DIR", data_dir)
        .env("THENDOCK_PASSPHRASE", PASSPHRASE)
        .env("THENDOCK_TEST_FAST_KDF", "1")
        .env("THENDOCK_CAPTURE_TICK_INTERVAL_SECS", "1");
    command
}

fn assert_success(output: &Output, label: &str) {
    assert!(
        output.status.success(),
        "{label} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(DIGITS[(byte >> 4) as usize] as char);
        encoded.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    encoded
}

fn assert_history_present(runtime: &AppRuntime) {
    let result = runtime
        .store()
        .search(&SearchQuery {
            text: Some(HISTORY_SECRET.into()),
            limit: Some(20),
            ..SearchQuery::default()
        })
        .expect("search existing synthetic history");
    assert_eq!(result.observations.len(), 1);
    assert_eq!(
        result.observations[0].observation.id,
        "obs-alpha-privacy-history"
    );
}

#[test]
fn consent_defaults_closed_persists_and_corruption_keeps_history_viewable() {
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    {
        let runtime = AppRuntime::open(config(&data_dir)).expect("open isolated runtime");
        runtime.store().import_scene(&history_scene()).unwrap();
        assert_eq!(
            runtime.recording_consent(),
            RecordingConsentState::Undecided
        );
        assert_eq!(runtime.recording().state().unwrap(), RecordingState::Paused);
        assert!(!runtime.recording().capture_consent_granted().unwrap());
        assert!(runtime.recording().resume_manual().is_err());
        assert_history_present(&runtime);

        assert_eq!(
            runtime.decline_recording_consent().unwrap(),
            RecordingConsentState::Denied
        );
        assert_eq!(runtime.recording().state().unwrap(), RecordingState::Paused);
    }
    {
        let runtime = AppRuntime::open(config(&data_dir)).expect("reopen declined runtime");
        assert_eq!(runtime.recording_consent(), RecordingConsentState::Denied);
        assert_eq!(runtime.recording().state().unwrap(), RecordingState::Paused);
        assert!(runtime.recording().resume_manual().is_err());
        assert_history_present(&runtime);

        assert_eq!(
            runtime.grant_recording_consent().unwrap(),
            RecordingConsentState::Granted
        );
        assert_eq!(runtime.recording().state().unwrap(), RecordingState::Active);
        assert!(runtime.recording().capture_consent_granted().unwrap());
    }
    {
        let runtime = AppRuntime::open(config(&data_dir)).expect("reopen granted runtime");
        assert_eq!(runtime.recording_consent(), RecordingConsentState::Granted);
        assert_eq!(runtime.recording().state().unwrap(), RecordingState::Active);
        assert_eq!(
            runtime.decline_recording_consent().unwrap(),
            RecordingConsentState::Denied
        );
    }

    let consent_record = data_dir
        .join("policy")
        .join(format!("{}.tdj", hex_encode(b"recording-consent-v1")));
    let mut encrypted = fs::read(&consent_record).unwrap();
    assert!(!String::from_utf8_lossy(&encrypted).contains("denied"));
    *encrypted.last_mut().unwrap() ^= 0x01;
    fs::write(&consent_record, encrypted).unwrap();

    let unknown = AppRuntime::open(config(&data_dir)).expect("open with unknown consent state");
    assert_eq!(unknown.recording_consent(), RecordingConsentState::Unknown);
    assert_eq!(unknown.recording().state().unwrap(), RecordingState::Paused);
    assert!(!unknown.recording().capture_consent_granted().unwrap());
    assert!(unknown.recording().resume_manual().is_err());
    assert_history_present(&unknown);
}

#[test]
fn startup_modes_do_not_start_collection_without_consent() {
    let temp = TempDir::new().unwrap();
    let data_dir = prepare_data_dir(&temp);
    let binary = env!("CARGO_BIN_EXE_thendock");

    for mode in ["run", "ui"] {
        let output = run_ui_with_session(binary, &data_dir, mode, false);
        assert_success(&output, mode);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let events: Vec<Value> = stdout
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect();
        let started = events
            .iter()
            .find(|event| event["event"] == "started")
            .unwrap_or_else(|| panic!("{mode} did not report started: {stdout}"));
        assert_eq!(started["runtime"]["running"], true);
        assert_eq!(started["runtime"]["recording_state"], "paused");
        assert_eq!(started["runtime"]["activity"]["live"], false);
        assert_eq!(started["runtime"]["capture"]["live"], false);
        assert!(started["runtime"]["capture_status"].is_null());
    }

    for mode in ["run", "ui"] {
        let output = run_ui_with_session(binary, &data_dir, mode, true);
        assert_success(&output, mode);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let event: Value = stdout
            .lines()
            .find_map(|line| serde_json::from_str::<Value>(line).ok())
            .expect("disabled runtime event");
        assert_eq!(event["event"], "disabled");
        assert_eq!(event["runtime"]["running"], false);
        assert_eq!(event["runtime"]["activity"]["live"], false);
        assert_eq!(event["runtime"]["capture"]["live"], false);
    }

    let runtime = AppRuntime::open(config(&data_dir)).expect("verify unchanged data");
    assert_eq!(
        runtime.recording_consent(),
        RecordingConsentState::Undecided
    );
    let stats = runtime.store().stats().unwrap();
    assert_eq!(stats.observations, 1);
    assert_eq!(stats.snapshots, 0);
    assert_eq!(stats.visual_evidence, 0);
    assert_eq!(stats.gaps, 0);
    assert_history_present(&runtime);
    drop(runtime);

    let initial = command(binary, &data_dir)
        .args(["consent", "--json"])
        .output()
        .unwrap();
    assert_success(&initial, "read consent");
    let initial: Value = serde_json::from_slice(&initial.stdout).unwrap();
    assert_eq!(initial["consent"], "undecided");
    assert_eq!(initial["capture_consent_granted"], false);

    let grant = command(binary, &data_dir)
        .args(["consent", "--grant", "--json"])
        .output()
        .unwrap();
    assert_success(&grant, "grant consent");
    let grant: Value = serde_json::from_slice(&grant.stdout).unwrap();
    assert_eq!(grant["consent"], "granted");
    assert_eq!(grant["capture_consent_granted"], true);

    let decline = command(binary, &data_dir)
        .args(["consent", "--decline", "--json"])
        .output()
        .unwrap();
    assert_success(&decline, "decline consent");
    let decline: Value = serde_json::from_slice(&decline.stdout).unwrap();
    assert_eq!(decline["consent"], "denied");
    assert_eq!(decline["capture_consent_granted"], false);
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn get_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child is still owned")
    }

    fn take(&mut self) -> Child {
        self.0.take().expect("child is still owned")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_isolated_ui(
    data_dir: &Path,
    ready_path: &Path,
    no_runtime: bool,
) -> (ChildGuard, UiSessionSecret) {
    let session = UiSessionSecret::generate().expect("generate UI session");
    let mut command = command(env!("CARGO_BIN_EXE_thendock"), data_dir);
    command.args([
        "ui",
        "--session-stdin",
        "--duration",
        "30",
        "--agent-id",
        "local-user",
        "--ready-file",
        ready_path.to_str().unwrap(),
        "--json",
    ]);
    if no_runtime {
        command.arg("--no-runtime");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn isolated UI");
    let mut stdin = child.stdin.take().expect("UI session stdin");
    session
        .write_stdin(&mut stdin)
        .expect("write UI session credential");
    (ChildGuard::new(child), session)
}

fn session_client(session: &UiSessionSecret, base_url: &str) -> reqwest::Client {
    let mut wire = Vec::new();
    session.write_stdin(&mut wire).expect("session JSON");
    let value: Value = serde_json::from_slice(&wire).expect("session value");
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        format!("Bearer {}", value["bearer_token"].as_str().expect("bearer"))
            .parse()
            .expect("authorization header"),
    );
    headers.insert(
        "x-thendock-csrf",
        value["csrf_token"]
            .as_str()
            .expect("csrf")
            .parse()
            .expect("csrf header"),
    );
    headers.insert(
        reqwest::header::ORIGIN,
        base_url.parse().expect("origin header"),
    );
    reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .build()
        .expect("isolated HTTP client")
}

async fn wait_for_ready_url(child: &mut ChildGuard, ready_path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(contents) = fs::read_to_string(ready_path) {
            let value = contents.trim().to_owned();
            if !value.is_empty() {
                return value;
            }
        }
        if let Some(status) = child.get_mut().try_wait().unwrap() {
            panic!("UI exited early with {status}");
        }
        assert!(
            Instant::now() < deadline,
            "UI did not become ready within 20 seconds"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn close_and_wait(mut guard: ChildGuard, client: &reqwest::Client, base_url: &str) {
    let response = client
        .post(format!("{base_url}/api/window/close"))
        .json(&json!({}))
        .send()
        .await
        .expect("close isolated UI");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let mut child = guard.take();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "UI did not exit cleanly\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_argument_ui_stays_paused_and_explicit_grant_requires_no_runtime_mode() {
    let temp = TempDir::new().unwrap();
    let data_dir = prepare_data_dir(&temp);
    let ready_path = temp.path().join("ui-paused-ready.txt");
    let (mut no_args, no_args_session) = spawn_isolated_ui(&data_dir, &ready_path, false);
    let base_url = wait_for_ready_url(&mut no_args, &ready_path).await;
    let client = session_client(&no_args_session, &base_url);
    let health: Value = client
        .get(format!("{base_url}/healthz"))
        .send()
        .await
        .expect("health response")
        .error_for_status()
        .expect("health status")
        .json()
        .await
        .expect("health JSON");
    assert_eq!(health["runtime"]["status"], "paused");
    assert_eq!(health["runtime"]["recording_state"], "paused");
    assert_eq!(health["runtime"]["activity"]["live"], false);
    assert_eq!(health["runtime"]["capture"]["live"], false);
    assert_eq!(health["runtime"]["capture"]["runs"], 0);
    assert_eq!(health["metadata"]["records"]["observations"], 1);
    close_and_wait(no_args, &client, &base_url).await;

    let ready_path = temp.path().join("ui-no-runtime-ready.txt");
    let (mut ui, ui_session) = spawn_isolated_ui(&data_dir, &ready_path, true);
    let base_url = wait_for_ready_url(&mut ui, &ready_path).await;
    let client = session_client(&ui_session, &base_url);
    let session: Value = client
        .get(format!("{base_url}/api/session"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["tray"]["consent"], "undecided");
    assert_eq!(session["tray"]["paused"], true);
    assert_eq!(session["stats"]["observations"], 1);
    let html = client
        .get(format!("{base_url}/"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains("id=\"consent-panel\""));
    assert!(html.contains("id=\"consent-grant\""));
    assert!(html.contains("id=\"consent-decline\""));

    let resume = client
        .post(format!("{base_url}/api/tray"))
        .json(&json!({"paused": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(resume.status(), reqwest::StatusCode::FORBIDDEN);
    let unchanged: Value = client
        .get(format!("{base_url}/api/session"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unchanged["tray"]["consent"], "undecided");
    assert_eq!(unchanged["tray"]["paused"], true);

    let granted: Value = client
        .post(format!("{base_url}/api/consent"))
        .json(&json!({"decision": "grant"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(granted["consent"], "granted");
    assert_eq!(granted["paused"], false);
    let health: Value = client
        .get(format!("{base_url}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["runtime"]["status"], "stopped");
    assert_eq!(health["runtime"]["activity"]["live"], false);
    assert_eq!(health["runtime"]["capture"]["live"], false);
    assert_eq!(health["metadata"]["records"]["visual_evidence"], 0);

    let declined: Value = client
        .post(format!("{base_url}/api/consent"))
        .json(&json!({"decision": "decline"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(declined["consent"], "denied");
    assert_eq!(declined["paused"], true);
    let history: Value = client
        .get(format!("{base_url}/api/quick-search"))
        .query(&[("q", HISTORY_SECRET), ("limit", "20")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history["observations"].as_array().unwrap().len(), 1);
    close_and_wait(ui, &client, &base_url).await;
}
