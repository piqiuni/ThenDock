mod common;

use common::{grant, principal, query_time, Harness, ADMIN, AGENT_A, AGENT_B};
use serde_json::{json, Value};
use thendock_core::{AgentGrant, ContextQuery, PermissionScope, PrincipalKind, SearchQuery};
use thendock_mcp::{dispatch_cli, CliAction, McpServer, McpServerConfig, ServiceError};

#[test]
fn default_cli_grant_is_metadata_only() {
    let h = Harness::new();
    let app = h.app();
    let args = [
        "grant",
        "--caller-id",
        ADMIN,
        "--agent-id",
        "default-agent",
        "--json",
    ]
    .map(str::to_owned);
    let CliAction::Print { stdout, .. } = dispatch_cli(&app, &args).unwrap() else {
        panic!("expected CLI output");
    };
    let stored: AgentGrant = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        stored.permissions,
        [PermissionScope::SearchMetadata].into_iter().collect()
    );
    assert!(!stored.revoked);

    let caller = principal("default-agent", PrincipalKind::Cli);
    let metadata = app
        .search(
            &caller,
            SearchQuery {
                text: Some("Build notes".into()),
                ..SearchQuery::default()
            },
        )
        .unwrap();
    assert_eq!(metadata.observations.len(), 1);
    assert!(metadata.observations[0]
        .observation
        .searchable_text
        .is_none());
    assert!(metadata.observations[0].observation.payload.is_null());
    assert!(metadata.observations[0].snippet.is_none());
    let hidden = app
        .search(
            &caller,
            SearchQuery {
                text: Some("E_BUILD_500".into()),
                ..SearchQuery::default()
            },
        )
        .unwrap();
    assert!(hidden.observations.is_empty());
    assert!(matches!(
        app.get_evidence(&caller, "ev-1").unwrap_err(),
        ServiceError::PermissionDenied(_)
    ));
    let context = app
        .context_at(&caller, ContextQuery::at(query_time()))
        .unwrap();
    assert!(context
        .visual_evidence
        .iter()
        .all(|hit| hit.evidence.ocr_text.is_none()));
}

fn call_tool(server: &McpServer, args: Value) -> Value {
    server
        .process_value(json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {"name": "search_context", "arguments": args}
        }))
        .unwrap()
}

#[test]
fn mcp_identity_is_pinned_and_unknown_grants_are_denied() {
    let h = Harness::new();
    h.put_grant(grant(
        AGENT_A,
        &[PermissionScope::SearchMetadata],
        &[],
        &["proj-a"],
    ));
    let app = h.app();
    let pinned = McpServer::new(
        app.clone(),
        McpServerConfig {
            configured_agent_id: Some(AGENT_A.into()),
            allow_tool_agent_id: true,
        },
    );
    let spoofed = call_tool(&pinned, json!({"text": "Build notes", "agent_id": AGENT_B}));
    assert_eq!(spoofed["error"]["data"]["code"], "permission_denied");
    let allowed = call_tool(&pinned, json!({"text": "Build notes"}));
    assert_eq!(
        allowed["result"]["structuredContent"]["observations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let unpinned = McpServer::new(app.clone(), McpServerConfig::default());
    let switched = call_tool(
        &unpinned,
        json!({"text": "Build notes", "agent_id": AGENT_A}),
    );
    assert_eq!(switched["error"]["data"]["code"], "permission_denied");
    let error = app
        .search(
            &principal("unknown-agent", PrincipalKind::Mcp),
            SearchQuery::default(),
        )
        .unwrap_err();
    assert!(matches!(error, ServiceError::PermissionDenied(_)));
}
