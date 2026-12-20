mod common;

use std::io::{BufRead, Cursor, Read};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use common::{grant, principal, Harness, AGENT_A};
use serde_json::{json, Value};
use thendock_core::{PermissionScope, PrincipalKind, SearchQuery};
use thendock_mcp::{
    AiProviderError, AiProviderResponse, AiRequest, AskRequest, AskStatus, CloudAiProvider,
    McpRuntimeGate, McpServer, McpServerConfig, PreviewRestoreRequest, ServiceError,
};

struct TrackingProvider {
    calls: Arc<AtomicUsize>,
    unloaded: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
}

impl CloudAiProvider for TrackingProvider {
    fn query(&self, _request: AiRequest) -> Result<AiProviderResponse, AiProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(AiProviderResponse {
            answer: "ok".into(),
            citations: Vec::new(),
        })
    }

    fn unload(&self) {
        self.unloaded.store(true, Ordering::SeqCst);
    }
}

impl Drop for TrackingProvider {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

fn tracking_provider() -> (
    Arc<TrackingProvider>,
    Arc<AtomicUsize>,
    Arc<AtomicBool>,
    Arc<AtomicBool>,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let unloaded = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let provider = Arc::new(TrackingProvider {
        calls: calls.clone(),
        unloaded: unloaded.clone(),
        dropped: dropped.clone(),
    });
    (provider, calls, unloaded, dropped)
}

#[test]
fn shutdown_releases_resources_and_restarts_on_demand() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[PermissionScope::SearchMetadata, PermissionScope::Restore],
        &[],
        &["proj-a"],
    ));
    let (provider, calls, unloaded, dropped) = tracking_provider();
    let app = h.app_with_provider(Some(provider));
    let caller = principal(AGENT_A, PrincipalKind::User);
    app.preview_restore(
        &caller,
        PreviewRestoreRequest {
            observation_ids: vec!["obs-file-a".into()],
            overwrite: false,
        },
    )
    .unwrap();
    assert_eq!(app.pending_count().unwrap(), 1);
    let report = app.shutdown();
    assert_eq!(report.cancelled_tasks, 1);
    assert!(report.provider_unloaded);
    assert!(!app.is_enabled());
    assert_eq!(app.pending_count().unwrap(), 0);
    assert!(unloaded.load(Ordering::SeqCst));
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let query = || SearchQuery {
        text: Some("Build notes".into()),
        ..SearchQuery::default()
    };
    assert!(matches!(
        app.search(&caller, query()),
        Err(ServiceError::Unavailable(_))
    ));

    app.enable();
    assert!(app.is_enabled());
    assert_eq!(app.search(&caller, query()).unwrap().observations.len(), 1);
    let (provider2, calls2, unloaded2, dropped2) = tracking_provider();
    app.enable_ai(provider2).unwrap();
    let ask = || AskRequest {
        question: "Build notes".into(),
        max_snippets: None,
        include_screenshots: false,
        search: SearchQuery::default(),
    };
    assert_eq!(
        app.ask_ai(&caller, ask()).unwrap().status,
        AskStatus::Answered
    );
    assert_eq!(calls2.load(Ordering::SeqCst), 1);
    assert!(app.disable_ai());
    assert!(unloaded2.load(Ordering::SeqCst));
    assert!(dropped2.load(Ordering::SeqCst));
    assert!(app.is_enabled());
    let fallback = app.ask_ai(&caller, ask()).unwrap();
    assert_eq!(fallback.status, AskStatus::Offline);
    assert_eq!(fallback.error_code.as_deref(), Some("ai_disabled"));
    assert!(!fallback.local_results.is_empty());
    assert_eq!(calls2.load(Ordering::SeqCst), 1);
    assert!(app.search(&caller, query()).is_ok());
}

#[test]
fn mcp_serve_starts_locally_and_shuts_down_on_eof() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[PermissionScope::SearchMetadata],
        &[],
        &["proj-a"],
    ));
    let (provider, calls, unloaded, dropped) = tracking_provider();
    let app = h.app_with_provider(Some(provider));
    let server = McpServer::new(
        app.clone(),
        McpServerConfig {
            configured_agent_id: Some(AGENT_A.into()),
            allow_tool_agent_id: false,
        },
    );
    let lines = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "search_context", "arguments": {"text": "Build notes"}}
        }),
    ];
    let input = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let mut output = Vec::new();
    server.serve(Cursor::new(input), &mut output).unwrap();
    let responses = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 3);
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "thendock-mcp");
    assert!(responses[1]["result"]["tools"].as_array().unwrap().len() >= 8);
    assert_eq!(
        responses[2]["result"]["structuredContent"]["observations"][0]["observation"]["id"],
        "obs-file-a"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(unloaded.load(Ordering::SeqCst));
    assert!(dropped.load(Ordering::SeqCst));
    assert!(!app.is_enabled());
}

struct ToggleGate(AtomicBool);

impl McpRuntimeGate for ToggleGate {
    fn available(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[test]
fn mcp_runtime_gate_rejects_start_and_follow_up_requests_when_disabled() {
    let h = Harness::new();
    let app = h.app();
    let gate = Arc::new(ToggleGate(AtomicBool::new(false)));
    let server = McpServer::new(
        app.clone(),
        McpServerConfig {
            configured_agent_id: Some(AGENT_A.into()),
            allow_tool_agent_id: false,
        },
    )
    .with_runtime_gate(gate.clone());

    let error = server
        .serve(Cursor::new(Vec::<u8>::new()), &mut Vec::<u8>::new())
        .expect_err("disabled MCP must stop before consuming input");
    assert!(matches!(error, ServiceError::Unavailable(_)));
    assert!(
        app.is_enabled(),
        "disabled MCP must not shut down a shared service"
    );

    gate.0.store(true, Ordering::SeqCst);
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {}
    });
    let response = server
        .process_value(initialize.clone())
        .expect("initialize response");
    assert_eq!(response["result"]["serverInfo"]["name"], "thendock-mcp");

    gate.0.store(false, Ordering::SeqCst);
    let disabled = server
        .process_value(initialize)
        .expect("disabled request response");
    assert_eq!(disabled["error"]["code"], -32001);
    assert!(disabled["error"]["message"]
        .as_str()
        .is_some_and(|text| text.contains("disabled")));
}

struct BlockingReader {
    release: mpsc::Receiver<()>,
}

impl Read for BlockingReader {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        let _ = self.release.recv();
        Ok(0)
    }
}

impl BufRead for BlockingReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        let _ = self.release.recv();
        Ok(&[])
    }

    fn consume(&mut self, _amount: usize) {}
}

#[test]
fn interruptible_mcp_serve_exits_and_shuts_down_when_gate_closes_while_idle() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[PermissionScope::SearchMetadata, PermissionScope::Restore],
        &[],
        &["proj-a"],
    ));
    let app = h.app();
    let caller = principal(AGENT_A, PrincipalKind::User);
    app.preview_restore(
        &caller,
        PreviewRestoreRequest {
            observation_ids: vec!["obs-file-a".into()],
            overwrite: false,
        },
    )
    .unwrap();
    assert_eq!(app.pending_count().unwrap(), 1);
    let gate = Arc::new(ToggleGate(AtomicBool::new(true)));
    let server =
        McpServer::new(app.clone(), McpServerConfig::default()).with_runtime_gate(gate.clone());
    let (release_tx, release_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = server.serve_interruptible(
            BlockingReader {
                release: release_rx,
            },
            Vec::<u8>::new(),
        );
        let _ = result_tx.send(result);
    });
    std::thread::sleep(Duration::from_millis(100));
    assert!(app.is_enabled());
    gate.0.store(false, Ordering::SeqCst);
    let result = result_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("interruptible MCP should exit after module disable");
    assert!(matches!(result, Err(ServiceError::Unavailable(_))));
    assert!(!app.is_enabled());
    assert_eq!(app.pending_count().unwrap(), 0);
    drop(release_tx);
}
