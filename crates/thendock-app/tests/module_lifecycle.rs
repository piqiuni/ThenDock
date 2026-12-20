use std::io::{BufRead, Cursor, Read};
use std::process::Command;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;
use thendock_app::{adapters, AppConfig, AppRuntime};
use thendock_core::AgentGrant;
use thendock_mcp::{McpServerConfig, RestoreBackend, ServiceError};
use thendock_resource::ResourceModule;

#[test]
fn adapter_mcp_and_ocr_resource_boundaries_follow_persisted_switches() {
    let temp = TempDir::new().expect("temporary data directory");
    let config = AppConfig::isolated(temp.path().join("data"))
        .with_passphrase("synthetic-module-boundary-passphrase", true);
    let runtime = AppRuntime::open(config).expect("open isolated runtime");
    let modules = runtime.modules();

    let default_ocr = runtime.module_availability(ResourceModule::Ocr);
    assert!(!default_ocr.allowed);
    assert!(default_ocr
        .reasons
        .iter()
        .any(|reason| matches!(reason, thendock_resource::ModuleBlockReason::UserDisabled)));
    assert!(
        modules
            .set_enabled(ResourceModule::Ocr, true)
            .expect("enable synthetic OCR configuration")
            .availability(ResourceModule::Ocr)
            .allowed
    );

    let adapters = adapters::assemble(runtime.resource_source());
    let grant = AgentGrant::default();
    modules
        .set_enabled(ResourceModule::RestoreAdapters, false)
        .expect("disable restore adapters");
    let error = adapters
        .restore
        .preview(&*runtime.store(), &grant, &[], false)
        .expect_err("disabled restore adapter must fail closed");
    assert!(matches!(error, ServiceError::Unavailable(_)));

    modules
        .set_enabled(ResourceModule::RestoreAdapters, true)
        .expect("enable restore adapters");
    modules
        .set_enabled(ResourceModule::AgentAdapters, false)
        .expect("disable agent adapters");
    let error = match adapters.agent_registry() {
        Ok(_) => panic!("disabled agent adapter registry must fail closed"),
        Err(error) => error,
    };
    assert!(matches!(error, ServiceError::Unavailable(_)));
    modules
        .set_enabled(ResourceModule::AgentAdapters, true)
        .expect("enable agent adapters");
    assert!(adapters.agent_registry().is_ok());

    modules
        .set_enabled(ResourceModule::Mcp, false)
        .expect("disable MCP");
    let error = runtime
        .serve_mcp(
            McpServerConfig::default(),
            Cursor::new(Vec::<u8>::new()),
            &mut Vec::<u8>::new(),
        )
        .expect_err("disabled MCP must not serve");
    assert!(error.to_string().contains("mcp"));
}

fn module_cli(data_dir: &std::path::Path, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_thendock-cli"))
        .args(["--data-dir", data_dir.to_str().expect("UTF-8 temp path")])
        .args(args)
        .env("THENDOCK_KEY_PROVIDER", "passphrase")
        .env("THENDOCK_PASSPHRASE", "synthetic-module-cli-passphrase")
        .env("THENDOCK_TEST_FAST_KDF", "1")
        .output()
        .expect("run isolated module CLI");
    assert!(
        output.status.success(),
        "module CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("module CLI JSON")
}

#[test]
fn production_cli_switches_persist_dependency_state_and_fail_closed_when_corrupt() {
    let temp = TempDir::new().expect("temporary data directory");
    let data_dir = temp.path().join("data");

    let initial = module_cli(&data_dir, &["modules", "--json"]);
    assert_eq!(initial["fail_closed"], false);
    assert!(initial["effective_modules"]
        .as_array()
        .expect("effective modules")
        .iter()
        .any(|module| module == "activity"));
    assert!(!initial["effective_modules"]
        .as_array()
        .expect("effective modules")
        .iter()
        .any(|module| module == "ocr"));

    let disabled = module_cli(&data_dir, &["modules", "--disable", "activity", "--json"]);
    assert!(!disabled["configured_modules"]
        .as_array()
        .expect("configured modules")
        .iter()
        .any(|module| module == "activity"));
    assert!(!disabled["effective_modules"]
        .as_array()
        .expect("effective modules")
        .iter()
        .any(|module| module == "activity" || module == "screen_capture"));
    assert_eq!(
        disabled["dependency_blocked_modules"]["screen_capture"],
        serde_json::json!(["activity"])
    );

    let reopened = module_cli(&data_dir, &["modules", "--json"]);
    assert!(!reopened["configured_modules"]
        .as_array()
        .expect("configured modules")
        .iter()
        .any(|module| module == "activity"));
    assert!(!reopened["effective_modules"]
        .as_array()
        .expect("effective modules")
        .iter()
        .any(|module| module == "screen_capture"));

    let enabled = module_cli(&data_dir, &["modules", "--enable", "activity", "--json"]);
    assert!(enabled["effective_modules"]
        .as_array()
        .expect("effective modules")
        .iter()
        .any(|module| module == "screen_capture"));

    let policy_dir = data_dir.join("policy");
    let record = std::fs::read_dir(&policy_dir)
        .expect("policy directory")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|value| value.to_str()) == Some("tdj"))
        .expect("encrypted module record");
    let mut bytes = std::fs::read(&record).expect("read encrypted module record");
    *bytes.last_mut().expect("encrypted module bytes") ^= 1;
    std::fs::write(&record, bytes).expect("corrupt synthetic module record");
    let corrupted = module_cli(&data_dir, &["modules", "--json"]);
    assert_eq!(corrupted["fail_closed"], true);
    assert!(corrupted["effective_modules"]
        .as_array()
        .expect("effective modules")
        .is_empty());

    let reset = module_cli(&data_dir, &["modules", "--reset-defaults", "--json"]);
    assert_eq!(reset["fail_closed"], false);
    assert!(reset["effective_modules"]
        .as_array()
        .expect("effective modules")
        .iter()
        .any(|module| module == "activity"));
    assert!(reset["effective_modules"]
        .as_array()
        .expect("effective modules")
        .iter()
        .any(|module| module == "mcp"));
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
fn external_module_disable_stops_an_idle_production_mcp_process() {
    let temp = TempDir::new().expect("temporary data directory");
    let config = AppConfig::isolated(temp.path().join("data"))
        .with_passphrase("synthetic-mcp-module-passphrase", true);
    let runtime = Arc::new(AppRuntime::open(config.clone()).expect("open primary runtime"));
    let external = AppRuntime::open(config).expect("open external module writer");
    assert!(external.module_availability(ResourceModule::Mcp).allowed);

    let (release_tx, release_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let serving_runtime = runtime.clone();
    std::thread::spawn(move || {
        let result = serving_runtime.serve_mcp(
            McpServerConfig::default(),
            BlockingReader {
                release: release_rx,
            },
            Vec::<u8>::new(),
        );
        let _ = result_tx.send(result);
    });
    std::thread::sleep(Duration::from_millis(150));
    external
        .modules()
        .set_enabled(ResourceModule::Mcp, false)
        .expect("disable MCP from another runtime");
    let result = result_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("idle MCP process did not observe disabled module");
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("mcp"));
    drop(release_tx);
}
