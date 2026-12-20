use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::Arc;

use thendock_mcp::{
    dispatch_cli, extract_global_options, ApplicationService, AuditLog, CliAction, CloudAiProvider,
    CommandAiProvider, GrantRegistry, GrantStore, InMemoryAuditLog, JsonlAuditLog, McpServer,
    MemoryContextStore, ServiceError, ServiceResult,
};

fn main() -> ExitCode {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match run(args.clone()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if args.iter().any(|arg| arg == "--json") {
                let body = serde_json::json!({
                    "error": {"code": error.code(), "message": error.to_string()}
                });
                eprintln!("{body}");
            } else {
                eprintln!("error: {error}");
            }
            ExitCode::from(1)
        }
    }
}

fn run(args: Vec<String>) -> ServiceResult<()> {
    let (remaining, global) = extract_global_options(&args)?;
    if global.scene.is_none() {
        return Err(ServiceError::InvalidInput(
            "thendock-mcp-fixture requires --scene FILE; production MCP is thendock-mcp.exe"
                .to_owned(),
        ));
    }
    let store = Arc::new(match global.scene.as_ref() {
        Some(path) => MemoryContextStore::from_scene_file(path)?,
        None => unreachable!("scene presence checked above"),
    });
    let grants = Arc::new(match global.grant_file.as_ref() {
        Some(path) => GrantRegistry::open(path)?,
        None => GrantRegistry::in_memory(),
    });
    let audit_log: Arc<dyn AuditLog> = match global.audit_file.as_ref() {
        Some(path) => Arc::new(JsonlAuditLog::open(path)?),
        None => Arc::new(InMemoryAuditLog::new()),
    };
    let mut builder = ApplicationService::builder(store.clone())
        .catalog(store.clone())
        .grant_store(grants.clone() as Arc<dyn GrantStore>)
        .audit_log(audit_log);
    let is_ask = remaining.first().map(String::as_str) == Some("ask");
    if is_ask {
        if let Some(program) = global.ai_command {
            let provider = CommandAiProvider::new(program, global.ai_args);
            builder = builder.ai_provider(Arc::new(provider) as Arc<dyn CloudAiProvider>);
        }
    }
    let app = builder.build();
    match dispatch_cli(&app, &args)? {
        CliAction::Print { stdout, .. } => {
            let mut output = io::stdout().lock();
            writeln!(output, "{stdout}")?;
            output.flush()?;
            Ok(())
        }
        CliAction::Serve(config) => {
            McpServer::new(app, config).serve(io::stdin().lock(), io::stdout().lock())
        }
    }
}

#[allow(dead_code)]
fn _error_is_send_sync(error: ServiceError) -> ServiceError {
    error
}
