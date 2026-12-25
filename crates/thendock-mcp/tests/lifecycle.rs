mod common;

use std::io::{BufRead, Cursor, Read};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use common::{grant, principal, Harness, ADMIN, AGENT_A};
use serde_json::{json, Value};
use thendock_core::{
    AgentGrant, ContextStore, Observation, PermissionScope, PrincipalKind, RestoreConfirmation,
    RestoreDisposition, RestoreItemResult, RestorePlan, RestorePlanItem, SearchQuery,
};
use thendock_mcp::{
    AiProviderError, AiProviderResponse, AiRequest, ApplicationService, AskRequest, AskStatus,
    CloudAiProvider, McpRuntimeGate, McpServer, McpServerConfig, PreviewRestoreRequest,
    RestoreBackend, ServiceError, ServiceResult,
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

struct FailingReader;

impl Read for FailingReader {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "synthetic input failure",
        ))
    }
}

impl BufRead for FailingReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "synthetic input failure",
        ))
    }

    fn consume(&mut self, _amount: usize) {}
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

#[test]
fn interruptible_mcp_preserves_eof_error_propagation_and_shutdown_idempotence() {
    let h = Harness::new();
    let app = h.app();
    let independent = h.app();
    let gate = Arc::new(ToggleGate(AtomicBool::new(true)));
    let server = McpServer::new(app.clone(), McpServerConfig::default()).with_runtime_gate(gate);

    server
        .serve_interruptible(Cursor::new(Vec::<u8>::new()), Vec::<u8>::new())
        .expect("EOF should end the interruptible server normally");
    assert!(!app.is_enabled());
    assert!(independent.is_enabled());
    let _ = app.shutdown();

    let error = server
        .serve_interruptible(FailingReader, Vec::<u8>::new())
        .expect_err("reader error must propagate from the interruptible server");
    assert!(matches!(error, ServiceError::Io(_)));
    assert!(!app.is_enabled());
    assert!(independent.is_enabled());
    let _ = app.shutdown();
}

#[derive(Default)]
struct BlockingRestoreBackend {
    preview_calls: AtomicUsize,
    execute_calls: AtomicUsize,
    entered: AtomicBool,
    release: AtomicBool,
}

impl RestoreBackend for BlockingRestoreBackend {
    fn preview(
        &self,
        _store: &dyn ContextStore,
        _grant: &AgentGrant,
        observations: &[Observation],
        _overwrite: bool,
    ) -> ServiceResult<RestorePlan> {
        self.preview_calls.fetch_add(1, Ordering::SeqCst);
        self.entered.store(true, Ordering::SeqCst);
        while !self.release.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(RestorePlan {
            id: "synthetic-blocked-plan".into(),
            created_at: chrono::Utc::now(),
            items: observations
                .iter()
                .map(|observation| RestorePlanItem {
                    id: format!("item-{}", observation.id),
                    observation_id: observation.id.clone(),
                    adapter_id: "synthetic-blocking-adapter".into(),
                    title: "synthetic blocked preview".into(),
                    source_kind: observation.source.kind,
                    disposition: RestoreDisposition::Reopenable,
                    reason: None,
                    proposed_action: "do not execute in this test".into(),
                    current_state: None,
                    version_diff: None,
                })
                .collect(),
            warnings: Vec::new(),
        })
    }

    fn execute(
        &self,
        _store: &dyn ContextStore,
        _plan: &RestorePlan,
        _confirmation: &RestoreConfirmation,
        _overwrite: bool,
    ) -> ServiceResult<Vec<RestoreItemResult>> {
        self.execute_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
}

#[test]
fn runtime_gate_cancels_blocking_tool_call_and_rejects_the_next_request() {
    let h = Harness::new();
    let backend = Arc::new(BlockingRestoreBackend::default());
    let app = ApplicationService::builder(h.store.clone())
        .catalog(h.store.clone())
        .blob_store(h.blobs.clone())
        .grant_store(h.grants.clone())
        .audit_log(h.audit.clone())
        .clock(h.clock.clone())
        .restore_backend(backend.clone())
        .build();
    let gate = Arc::new(ToggleGate(AtomicBool::new(true)));
    let server = McpServer::new(
        app.clone(),
        McpServerConfig {
            configured_agent_id: Some(ADMIN.into()),
            allow_tool_agent_id: false,
        },
    )
    .with_runtime_gate(gate.clone());
    let lines = [
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "preview_restore",
                "arguments": {"observation_ids": ["obs-file-a"], "overwrite": false}
            }
        }),
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "preview_restore",
                "arguments": {"observation_ids": ["obs-file-a"], "overwrite": false}
            }
        }),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";

    let (result_tx, result_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let result = server.serve_interruptible(Cursor::new(lines), &mut output);
        let _ = result_tx.send((result, output));
    });
    let entered_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !backend.entered.load(Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < entered_deadline,
            "blocking preview was not entered"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    gate.0.store(false, Ordering::SeqCst);
    let disabled_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while app.is_enabled() {
        assert!(
            std::time::Instant::now() < disabled_deadline,
            "gate watcher did not shut down the application while the tool call was blocked"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    backend.release.store(true, Ordering::SeqCst);

    let (result, output) = result_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("interruptible MCP did not return after blocked work was cancelled");
    assert!(matches!(result, Err(ServiceError::Unavailable(_))));
    assert_eq!(backend.preview_calls.load(Ordering::SeqCst), 1);
    assert_eq!(backend.execute_calls.load(Ordering::SeqCst), 0);
    assert_eq!(app.pending_count().unwrap(), 0);
    let responses = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["error"]["code"], -32007);
    assert_eq!(responses[0]["error"]["data"]["code"], "unavailable");
}

#[derive(Default)]
struct BlockingAiProvider {
    query_calls: AtomicUsize,
    entered: AtomicBool,
    unloaded: AtomicBool,
}

impl CloudAiProvider for BlockingAiProvider {
    fn query(&self, _request: AiRequest) -> Result<AiProviderResponse, AiProviderError> {
        self.query_calls.fetch_add(1, Ordering::SeqCst);
        self.entered.store(true, Ordering::SeqCst);
        while !self.unloaded.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Deliberately return late success: AskService must still discard it
        // when shutdown was requested while the provider call was in flight.
        Ok(AiProviderResponse {
            answer: "late answer that must not escape".into(),
            citations: Vec::new(),
        })
    }

    fn unload(&self) {
        self.unloaded.store(true, Ordering::SeqCst);
    }
}

#[test]
fn runtime_gate_unloads_inflight_ai_and_discards_its_late_answer() {
    let h = Harness::new();
    let provider = Arc::new(BlockingAiProvider::default());
    let app = h.app_with_provider(Some(provider.clone()));
    let gate = Arc::new(ToggleGate(AtomicBool::new(true)));
    let server = McpServer::new(
        app.clone(),
        McpServerConfig {
            configured_agent_id: Some(ADMIN.into()),
            allow_tool_agent_id: false,
        },
    )
    .with_runtime_gate(gate.clone());
    let ask = json!({
        "jsonrpc": "2.0",
        "method": "tools/call",
        "params": {
            "name": "ask_ai",
            "arguments": {
                "question": "Build notes",
                "max_snippets": 5,
                "include_screenshots": false
            }
        }
    });
    let first = {
        let mut value = ask.clone();
        value["id"] = json!(1);
        value
    };
    let second = {
        let mut value = ask;
        value["id"] = json!(2);
        value
    };
    let input = format!("{}\n{}\n", first, second);
    let (result_tx, result_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let result = server.serve_interruptible(Cursor::new(input), &mut output);
        let _ = result_tx.send((result, output));
    });
    let entered_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !provider.entered.load(Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < entered_deadline,
            "blocking AI request was not entered"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    gate.0.store(false, Ordering::SeqCst);
    let unload_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !provider.unloaded.load(Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < unload_deadline,
            "gate watcher did not unload the in-flight AI provider"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let (result, output) = result_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("blocking AI call did not return after gate disable");
    assert!(matches!(result, Err(ServiceError::Unavailable(_))));
    assert_eq!(provider.query_calls.load(Ordering::SeqCst), 1);
    assert!(!app.is_enabled());
    let responses = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 1);
    assert_eq!(
        responses[0]["result"]["structuredContent"]["status"],
        "offline"
    );
    assert_eq!(
        responses[0]["result"]["structuredContent"]["error_code"],
        "ai_disabled"
    );
    assert!(!responses[0].to_string().contains("late answer"));
}
