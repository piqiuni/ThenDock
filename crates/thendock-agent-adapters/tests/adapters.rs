mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::{minimal_session, ready_status, ts, FakeAdapter, FakeOpener};
use serde_json::{json, Value};
use tempfile::tempdir;
use thendock_agent_adapters::{
    session_observation, AdapterWarningCode, AgentSearchQuery, AgentSource, AgentSourceAdapter,
    AgentSourceRegistry, AuthorizationState, AvailabilityState, ChatGptWebAdapter,
    ClaudeCodeAdapter, CodexAdapter, ConfirmedSessionOpen, CursorAdapter, DeleteConfirmation,
    EvidenceOrigin, FileOperation, FileReference, SessionEntryState, SessionOpenGate,
    SessionOpenRequest, SessionOpenResult, SourceAccessState, TaskStatus, ToolStatus,
};
use thendock_core::{AgentGrant, CapabilitySupport, PermissionScope};

fn write_text(directory: &Path, name: &str, content: &str) -> PathBuf {
    let path = directory.join(name);
    fs::write(&path, content).expect("write synthetic fixture");
    path
}

fn codex_lines(session_id: &str, prompt: &str) -> String {
    [
        json!({
            "timestamp": "2026-12-20T10:00:00Z",
            "type": "session_meta",
            "payload": {
                "id": session_id,
                "title": "Codex synthetic",
                "cwd": "/synthetic/codex",
                "app_version": "codex-synthetic-1"
            }
        }),
        json!({
            "timestamp": "2026-12-20T10:01:00Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "id": "codex-msg-1",
                "content": [{"type": "input_text", "text": prompt}]
            }
        }),
    ]
    .into_iter()
    .map(|line| line.to_string())
    .collect::<Vec<_>>()
    .join("\n")
}

fn claude_lines(session_id: &str, text: &str) -> String {
    [
        json!({
            "type": "user",
            "sessionId": session_id,
            "cwd": "/synthetic/claude",
            "timestamp": "2026-12-20T11:00:00Z",
            "message": {"role": "user", "content": text}
        }),
        json!({
            "type": "assistant",
            "sessionId": session_id,
            "timestamp": "2026-12-20T11:01:00Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "Reply"}]}
        }),
    ]
    .into_iter()
    .map(|line| line.to_string())
    .collect::<Vec<_>>()
    .join("\n")
}

fn chatgpt_export(id: &str, prompt: &str) -> Value {
    json!({
        "id": id,
        "title": "ChatGPT synthetic",
        "create_time": 1797670000,
        "update_time": 1797670300,
        "mapping": {
            "root": {"parent": null, "children": ["n1"], "message": null},
            "n1": {
                "parent": "root",
                "children": ["n2"],
                "message": {
                    "id": "chatgpt-m1",
                    "author": {"role": "user"},
                    "content": {"content_type": "text", "parts": [prompt]},
                    "create_time": 1797670010
                }
            },
            "n2": {
                "parent": "n1",
                "children": [],
                "message": {
                    "id": "chatgpt-m2",
                    "author": {"role": "assistant"},
                    "content": {"content_type": "text", "parts": ["Assistant reply"]},
                    "create_time": 1797670020
                }
            }
        }
    })
}

#[test]
fn four_sources_report_authorization_entry_and_unknown_degradation() {
    let temp = tempdir().expect("tempdir");
    let root = temp.path();

    let codex_dir = root.join("codex");
    fs::create_dir(&codex_dir).unwrap();
    write_text(
        &codex_dir,
        "valid.jsonl",
        &codex_lines("codex-1", "Synthetic prompt"),
    );
    let codex = CodexAdapter::new(&codex_dir);
    let loaded = codex.load();
    assert_eq!(loaded.status.access_state(), SourceAccessState::Ready);
    assert_eq!(loaded.status.session_entry, SessionEntryState::Supported);
    assert_eq!(loaded.sessions.len(), 1);

    write_text(&codex_dir, "broken.jsonl", "{not-json");
    let degraded = codex.load();
    assert_eq!(degraded.status.access_state(), SourceAccessState::Degraded);
    assert_eq!(degraded.sessions.len(), 1);
    assert!(degraded
        .warnings
        .iter()
        .any(|warning| warning.code == AdapterWarningCode::InvalidJson));

    let bad_codex = root.join("bad-codex");
    fs::create_dir(&bad_codex).unwrap();
    write_text(&bad_codex, "broken.jsonl", "{not-json");
    let unknown = CodexAdapter::new(&bad_codex).load();
    assert_eq!(unknown.status.access_state(), SourceAccessState::Unknown);
    assert_eq!(unknown.status.session_entry, SessionEntryState::Unknown);
    assert!(unknown.sessions.is_empty());
    assert_eq!(
        codex.with_authorization(false).describe().access_state(),
        SourceAccessState::Unauthorized
    );

    let claude_dir = root.join("claude");
    fs::create_dir(&claude_dir).unwrap();
    write_text(
        &claude_dir,
        "valid.jsonl",
        &claude_lines("claude-1", "Claude prompt"),
    );
    let claude = ClaudeCodeAdapter::new(&claude_dir);
    let loaded = claude.load();
    assert_eq!(loaded.status.access_state(), SourceAccessState::Ready);
    assert_eq!(loaded.status.session_entry, SessionEntryState::Supported);
    assert_eq!(loaded.sessions[0].messages.len(), 2);
    write_text(&claude_dir, "broken.jsonl", "[]");
    assert_eq!(
        claude.load().status.access_state(),
        SourceAccessState::Degraded
    );
    assert_eq!(
        claude.with_authorization(false).describe().authorization,
        AuthorizationState::NotAuthorized
    );

    let cursor_session = minimal_session(
        AgentSource::Cursor,
        "cursor-1",
        "Cursor synthetic",
        "Cursor prompt",
        "Cursor reply",
        ts(2026, 12, 20, 12, 0),
    );
    let cursor_path = write_text(
        root,
        "cursor_sessions.json",
        &json!({
            "schema": "thendock.cursor.sessions.v1",
            "schema_version": 1,
            "sessions": [cursor_session]
        })
        .to_string(),
    );
    let cursor = CursorAdapter::new_json(&cursor_path);
    let loaded = cursor.load();
    assert_eq!(loaded.status.access_state(), SourceAccessState::Ready);
    assert_eq!(loaded.status.session_entry, SessionEntryState::ViewOnly);
    assert_eq!(
        loaded.status.capabilities.reopen,
        CapabilitySupport::ViewOnly
    );
    assert_eq!(loaded.sessions.len(), 1);

    let unknown_cursor = write_text(root, "unknown.json", r#"{"schema":"other"}"#);
    let unknown = CursorAdapter::new_json(&unknown_cursor).load();
    assert_eq!(unknown.status.access_state(), SourceAccessState::Unknown);
    assert!(unknown
        .warnings
        .iter()
        .any(|warning| warning.code == AdapterWarningCode::UnknownSchema));

    let chatgpt_path = write_text(
        root,
        "chatgpt.json",
        &chatgpt_export("chatgpt-1", "Web prompt").to_string(),
    );
    let chatgpt = ChatGptWebAdapter::new(&chatgpt_path);
    let loaded = chatgpt.load();
    assert_eq!(loaded.status.access_state(), SourceAccessState::Ready);
    assert_eq!(loaded.status.session_entry, SessionEntryState::ViewOnly);
    assert_eq!(loaded.sessions.len(), 1);
    assert_eq!(loaded.sessions[0].messages.len(), 2);
    assert_eq!(
        chatgpt.with_authorization(false).describe().access_state(),
        SourceAccessState::Unauthorized
    );
    let unconfigured = ChatGptWebAdapter::unconfigured().describe();
    assert_eq!(
        unconfigured.authorization,
        AuthorizationState::NotConfigured
    );
    assert_eq!(unconfigured.availability, AvailabilityState::Unsupported);

    let corrupt_chatgpt = write_text(root, "corrupt-chatgpt.json", "{");
    let broken = ChatGptWebAdapter::new(&corrupt_chatgpt).load();
    assert_eq!(broken.status.access_state(), SourceAccessState::Unknown);
    assert!(broken.sessions.is_empty());
}

#[test]
fn codex_history_keeps_explicit_provenance_and_never_uses_time_proximity() {
    let temp = tempdir().unwrap();
    let patch = "*** Begin Patch\n*** Update File: src/widget.rs\n@@\n-old\n+new\n*** End Patch";
    let arguments = json!({"input": patch}).to_string();
    let result = json!({
        "content": "ok",
        "files": [{
            "path": "src/from_result.rs",
            "operation": "read",
            "sha256": "sha256:abc"
        }],
        "git": {
            "repository": "synthetic/repo",
            "branch": "feat/synthetic",
            "worktree": "/synthetic/worktree",
            "commit": "abcdef1234567"
        },
        "progress": [{
            "id": "tool-progress",
            "label": "Verify build",
            "status": "in_progress",
            "updated_at": "2026-12-20T10:04:00Z"
        }]
    })
    .to_string();
    let lines = [
        json!({
            "timestamp": "2026-12-20T10:00:00Z",
            "type": "session_meta",
            "payload": {
                "id": "codex-rich",
                "title": "Rich Codex",
                "cwd": "/synthetic/codex"
            }
        }),
        json!({
            "timestamp": "2026-12-20T10:01:00Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "id": "msg-prompt",
                "content": [{"type": "input_text", "text": "SYNTHETIC_NEEDLE prompt"}]
            }
        }),
        json!({
            "timestamp": "2026-12-20T10:02:00Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "id": "msg-reply",
                "content": [{"type": "output_text", "text": "SYNTHETIC_NEEDLE reply"}]
            }
        }),
        json!({
            "timestamp": "2026-12-20T10:03:00Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "id": "msg-mention",
                "content": "I edited src/not_attributed.rs at the same time"
            }
        }),
        json!({
            "timestamp": "2026-12-20T10:04:00Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "apply_patch",
                "call_id": "call-patch",
                "arguments": arguments
            }
        }),
        json!({
            "timestamp": "2026-12-20T10:05:00Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call-patch",
                "output": result
            }
        }),
    ];
    let history = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let directory = temp.path().join("codex-rich");
    fs::create_dir(&directory).unwrap();
    write_text(&directory, "rich.jsonl", &history);

    let loaded = CodexAdapter::new(&directory).load();
    assert_eq!(loaded.status.access_state(), SourceAccessState::Ready);
    let session = &loaded.sessions[0];
    assert!(session.files.iter().any(|file| file.path == "src/widget.rs"
        && file.operation == FileOperation::Modified
        && matches!(file.origin, EvidenceOrigin::ToolCall { .. })));
    assert!(session
        .files
        .iter()
        .any(|file| file.path == "src/from_result.rs"
            && file.operation == FileOperation::Read
            && matches!(file.origin, EvidenceOrigin::ToolResult { .. })));
    assert!(session
        .files
        .iter()
        .all(|file| file.path != "src/not_attributed.rs"));
    let git = session.merged_git_evidence().unwrap();
    assert_eq!(git.repository.as_deref(), Some("synthetic/repo"));
    assert_eq!(git.branch.as_deref(), Some("feat/synthetic"));
    assert_eq!(git.worktree.as_deref(), Some("/synthetic/worktree"));
    assert_eq!(git.commit.as_deref(), Some("abcdef1234567"));
    let event = &session.tool_events[0];
    assert_eq!(event.status, ToolStatus::Unknown);
    assert_eq!(event.task_progress[0].status, TaskStatus::InProgress);
    assert_eq!(event.task_progress[0].label, "Verify build");
}

#[test]
fn cross_source_query_enforces_content_grant_disable_revoke_and_delete() {
    let now = ts(2026, 12, 20, 13, 0);
    let mut registry = AgentSourceRegistry::new();
    for source in AgentSource::ALL {
        let session = minimal_session(
            source,
            &format!("{}-1", source.adapter_id()),
            "Synthetic work",
            "SHARED_NEEDLE prompt",
            "Synthetic reply",
            now,
        );
        registry.register(FakeAdapter::new(
            source,
            SessionEntryState::Supported,
            vec![session],
        ));
    }
    assert_eq!(registry.refresh().entries.len(), 4);
    assert_eq!(registry.all_sessions().len(), 4);

    let query = AgentSearchQuery {
        text: Some("SHARED_NEEDLE".into()),
        include_content: true,
        ..Default::default()
    };
    let metadata_only = AgentGrant::read_only_metadata("agent-a");
    let denied = registry.query(&query, &metadata_only, now);
    assert!(denied.hits.is_empty());
    assert!(denied.content_restricted);

    let mut content_grant = metadata_only;
    content_grant
        .permissions
        .insert(PermissionScope::ReadConversationContent);
    let allowed = registry.query(&query, &content_grant, now);
    assert_eq!(allowed.hits.len(), 4);

    registry.disable_source(AgentSource::Codex).unwrap();
    let after_disable = registry.query(&query, &content_grant, now);
    assert_eq!(after_disable.hits.len(), 3);
    let codex = after_disable
        .per_source
        .iter()
        .find(|report| report.source == AgentSource::Codex)
        .unwrap();
    assert!(!codex.enabled);
    assert_eq!(codex.access, SourceAccessState::Disabled);

    registry.revoke_source(AgentSource::ClaudeCode).unwrap();
    let after_revoke = registry.query(&query, &content_grant, now);
    assert_eq!(after_revoke.hits.len(), 2);
    assert!(after_revoke
        .per_source
        .iter()
        .any(|report| report.source == AgentSource::ClaudeCode
            && report.access == SourceAccessState::Revoked));

    let single_confirmation = DeleteConfirmation::new(AgentSource::Cursor).confirm();
    assert!(registry.delete_confirmed(&single_confirmation).is_err());
    let confirmed = single_confirmation.second_confirm();
    assert_eq!(registry.delete_confirmed(&confirmed).unwrap(), 1);
    let after_delete = registry.query(&query, &content_grant, now);
    assert_eq!(after_delete.hits.len(), 1);
    assert!(after_delete
        .per_source
        .iter()
        .any(|report| report.source == AgentSource::Cursor
            && report.access == SourceAccessState::Deleted));
}

#[test]
fn session_open_requires_fresh_explicit_confirmation_and_never_replays_actions() {
    let now = ts(2026, 12, 20, 14, 0);
    let opener = FakeOpener::supported();
    let gate = SessionOpenGate::new(Arc::new(opener.clone()));
    let session = minimal_session(
        AgentSource::Codex,
        "codex-open-1",
        "Open me",
        "Synthetic prompt",
        "Synthetic reply",
        now,
    );
    let supported = ready_status(AgentSource::Codex, SessionEntryState::Supported);
    let preview = gate.preview(&session, &supported);
    assert!(preview.can_open);
    assert_eq!(opener.call_count(), 0);
    assert!(!preview.will_resend_prompt);
    assert!(!preview.will_run_tools);
    assert!(!preview.will_switch_branch);

    let request = SessionOpenRequest {
        source: AgentSource::Codex,
        session_id: session.id.clone(),
        uri: session.uri.clone(),
    };
    let unconfirmed = ConfirmedSessionOpen {
        preview_id: preview.id.clone(),
        source: AgentSource::Codex,
        session_id: session.id.clone(),
        confirmed_at: now,
        explicit: false,
    };
    let denied = gate.open(&request, &unconfirmed);
    assert_eq!(denied.result, SessionOpenResult::Denied);
    assert_eq!(opener.call_count(), 0);

    let confirmation = ConfirmedSessionOpen::confirm(&preview, now);
    let opened = gate.open(&request, &confirmation);
    assert_eq!(opened.result, SessionOpenResult::Opened);
    assert_eq!(opener.call_count(), 1);
    assert!(opened.existing_session_only);
    assert!(!opened.sent_prompt && !opened.ran_tools && !opened.switched_branch);
    let reused = gate.open(&request, &confirmation);
    assert_eq!(reused.result, SessionOpenResult::Denied);
    assert_eq!(opener.call_count(), 1);

    let view_only = ready_status(AgentSource::ChatGptWeb, SessionEntryState::ViewOnly);
    let web_session = minimal_session(
        AgentSource::ChatGptWeb,
        "chatgpt-open-1",
        "Read only",
        "Synthetic prompt",
        "Synthetic reply",
        now,
    );
    let blocked = gate.preview(&web_session, &view_only);
    assert!(!blocked.can_open);
    assert!(blocked.reason.unwrap().contains("view-only"));
}

#[test]
fn core_observation_never_copies_prompts_replies_or_tool_outputs() {
    let now = ts(2026, 12, 20, 15, 0);
    let prompt = "PRIVATE_PROMPT_SENTINEL_19b6";
    let reply = "PRIVATE_REPLY_SENTINEL_f381";
    let mut session = minimal_session(
        AgentSource::Cursor,
        "cursor-observation-1",
        "Visible title",
        prompt,
        reply,
        now,
    );
    session.files.push(FileReference {
        path: "src/explicit.rs".into(),
        operation: FileOperation::Read,
        origin: EvidenceOrigin::MessageMetadata {
            message_id: "message-1".into(),
            field: "files".into(),
        },
        content_hash: None,
    });
    let observation = session_observation(
        &session,
        &ready_status(AgentSource::Cursor, SessionEntryState::ViewOnly),
        "device-synthetic",
        now,
    )
    .unwrap();
    let serialized = serde_json::to_string(&observation).unwrap();
    assert!(!serialized.contains(prompt));
    assert!(!serialized.contains(reply));
    assert!(serialized.contains("src/explicit.rs"));
    assert!(serialized.contains("Visible title"));
    assert_eq!(observation.payload["metadata_only"], Value::Bool(true));
}
