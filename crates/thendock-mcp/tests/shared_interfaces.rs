mod common;

use common::{grant, principal, query_time, Harness, AGENT_A};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use thendock_core::{
    ContextQuery, ContextResult, PermissionScope, PrincipalKind, SearchQuery, SearchResult,
    SourceKind,
};
use thendock_mcp::{dispatch_cli, ApplicationService, CliAction, McpServer, McpServerConfig};

fn cli_json<T: DeserializeOwned>(app: &ApplicationService, args: &[&str]) -> T {
    let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let CliAction::Print { stdout, json: true } = dispatch_cli(app, &args).unwrap() else {
        panic!("expected JSON CLI output");
    };
    serde_json::from_str(&stdout).unwrap()
}

fn mcp_tool(app: &ApplicationService, name: &str, arguments: Value) -> Value {
    let server = McpServer::new(
        app.clone(),
        McpServerConfig {
            configured_agent_id: Some(AGENT_A.into()),
            allow_tool_agent_id: false,
        },
    );
    let response = server
        .process_value(json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }))
        .unwrap();
    response["result"]["structuredContent"].clone()
}

#[test]
fn cli_mcp_and_gui_principal_share_search_results() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[
            PermissionScope::SearchMetadata,
            PermissionScope::ReadFileContent,
        ],
        &[SourceKind::Editor],
        &["proj-a"],
    ));
    let app = h.app();
    let direct: SearchResult = app
        .search(
            &principal(AGENT_A, PrincipalKind::User),
            SearchQuery {
                text: Some("E_BUILD_500".into()),
                ..SearchQuery::default()
            },
        )
        .unwrap();
    let cli: SearchResult = cli_json(
        &app,
        &[
            "search",
            "--agent-id",
            AGENT_A,
            "--query",
            "E_BUILD_500",
            "--json",
        ],
    );
    let mcp: SearchResult = serde_json::from_value(mcp_tool(
        &app,
        "search_context",
        json!({"text": "E_BUILD_500"}),
    ))
    .unwrap();
    assert_eq!(direct.observations.len(), 1);
    assert_eq!(cli, direct);
    assert_eq!(mcp, direct);
}

#[test]
fn cli_mcp_and_gui_principal_share_context_results() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[PermissionScope::SearchMetadata],
        &[SourceKind::Editor],
        &["proj-a"],
    ));
    let app = h.app();
    let at = query_time().to_rfc3339();
    let direct: ContextResult = app
        .context_at(
            &principal(AGENT_A, PrincipalKind::User),
            ContextQuery::at(query_time()),
        )
        .unwrap();
    let cli: ContextResult = cli_json(
        &app,
        &["context", "--agent-id", AGENT_A, "--at", &at, "--json"],
    );
    let mcp: ContextResult =
        serde_json::from_value(mcp_tool(&app, "context_at", json!({"at": at}))).unwrap();
    assert_eq!(direct.observations.len(), 1);
    assert_eq!(cli, direct);
    assert_eq!(mcp, direct);
}
