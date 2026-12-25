mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::{minimal_session, ready_status, ts, FakeAdapter, FakeOpener};
use serde_json::{json, Value};
use tempfile::tempdir;
use thendock_agent_adapters::{
    session_observation, AdapterWarningCode, AgentSearchQuery, AgentSource, AgentSourceAdapter,
    AgentSourceRegistry, AntigravityAdapter, AuthorizationState, AvailabilityState,
    ChatGptWebAdapter, CherryStudioAdapter, ClaudeCodeAdapter, CodexAdapter, ConfirmedSessionOpen,
    CursorAdapter, DeleteConfirmation, EvidenceOrigin, FileOperation, FileReference,
    OpenCodeAdapter, SessionEntryState, SessionOpenGate, SessionOpenRequest, SessionOpenResult,
    SourceAccessState, TaskStatus, ToolStatus,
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
                "project": "codex-synthetic-project",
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
            "project": "claude-synthetic-project",
            "cwd": "/synthetic/claude",
            "app_version": "claude-synthetic-2",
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
        "project": "chatgpt-synthetic-project",
        "app_version": "chatgpt-synthetic-3",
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
    assert_eq!(loaded.sessions[0].id, "codex-1");
    assert_eq!(loaded.sessions[0].source, AgentSource::Codex);
    assert_eq!(
        loaded.sessions[0].project.as_deref(),
        Some("codex-synthetic-project")
    );
    assert_eq!(
        loaded.sessions[0].app_version.as_deref(),
        Some("codex-synthetic-1")
    );
    assert_eq!(codex.load().sessions[0].id, loaded.sessions[0].id);
    let codex_observation = session_observation(
        &loaded.sessions[0],
        &loaded.status,
        "device-synthetic",
        ts(2026, 12, 20, 12, 30),
    )
    .unwrap();
    assert_eq!(
        codex_observation.version.as_ref().unwrap().value,
        "codex-synthetic-1"
    );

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
    assert_eq!(loaded.sessions[0].id, "claude-1");
    assert_eq!(loaded.sessions[0].source, AgentSource::ClaudeCode);
    assert_eq!(
        loaded.sessions[0].project.as_deref(),
        Some("claude-synthetic-project")
    );
    assert_eq!(
        loaded.sessions[0].app_version.as_deref(),
        Some("claude-synthetic-2")
    );
    assert_eq!(claude.load().sessions[0].id, loaded.sessions[0].id);
    let claude_observation = session_observation(
        &loaded.sessions[0],
        &loaded.status,
        "device-synthetic",
        ts(2026, 12, 20, 12, 30),
    )
    .unwrap();
    assert_eq!(
        claude_observation.version.as_ref().unwrap().value,
        "claude-synthetic-2"
    );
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
    assert_eq!(loaded.sessions[0].id, "cursor-1");
    assert_eq!(loaded.sessions[0].source, AgentSource::Cursor);
    assert_eq!(
        loaded.sessions[0].project.as_deref(),
        Some("synthetic-project")
    );
    assert_eq!(
        loaded.sessions[0].app_version.as_deref(),
        Some("1.0-synthetic")
    );
    assert_eq!(cursor.load().sessions[0].id, loaded.sessions[0].id);
    let cursor_observation = session_observation(
        &loaded.sessions[0],
        &loaded.status,
        "device-synthetic",
        ts(2026, 12, 20, 12, 30),
    )
    .unwrap();
    assert_eq!(
        cursor_observation.version.as_ref().unwrap().value,
        "1.0-synthetic"
    );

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
    assert_eq!(loaded.sessions[0].id, "chatgpt-1");
    assert_eq!(loaded.sessions[0].source, AgentSource::ChatGptWeb);
    assert_eq!(
        loaded.sessions[0].project.as_deref(),
        Some("chatgpt-synthetic-project")
    );
    assert_eq!(
        loaded.sessions[0].app_version.as_deref(),
        Some("chatgpt-synthetic-3")
    );
    assert_eq!(chatgpt.load().sessions[0].id, loaded.sessions[0].id);
    let chatgpt_observation = session_observation(
        &loaded.sessions[0],
        &loaded.status,
        "device-synthetic",
        ts(2026, 12, 20, 12, 30),
    )
    .unwrap();
    assert_eq!(
        chatgpt_observation.version.as_ref().unwrap().value,
        "chatgpt-synthetic-3"
    );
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
    assert_eq!(registry.refresh().entries.len(), AgentSource::ALL.len());
    assert_eq!(registry.all_sessions().len(), AgentSource::ALL.len());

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
    assert_eq!(allowed.hits.len(), AgentSource::ALL.len());

    registry.disable_source(AgentSource::Codex).unwrap();
    let after_disable = registry.query(&query, &content_grant, now);
    assert_eq!(after_disable.hits.len(), AgentSource::ALL.len() - 1);
    let codex = after_disable
        .per_source
        .iter()
        .find(|report| report.source == AgentSource::Codex)
        .unwrap();
    assert!(!codex.enabled);
    assert_eq!(codex.access, SourceAccessState::Disabled);

    registry.revoke_source(AgentSource::ClaudeCode).unwrap();
    let after_revoke = registry.query(&query, &content_grant, now);
    assert_eq!(after_revoke.hits.len(), AgentSource::ALL.len() - 2);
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
    assert_eq!(after_delete.hits.len(), AgentSource::ALL.len() - 3);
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

    let mut unknown_version = minimal_session(
        AgentSource::Codex,
        "codex-unknown-version",
        "Unknown version",
        "Synthetic prompt",
        "Synthetic reply",
        now,
    );
    unknown_version.app_version = None;
    let blocked = gate.preview(&unknown_version, &supported);
    assert!(!blocked.can_open);
    assert!(blocked.reason.unwrap().contains("version is unknown"));
}

#[test]
fn reopen_rechecks_live_source_access_and_consumes_revoked_previews() {
    let now = ts(2026, 12, 20, 14, 30);
    let session = minimal_session(
        AgentSource::Codex,
        "codex-recheck-1",
        "Recheck live access",
        "Synthetic prompt",
        "Synthetic reply",
        now,
    );
    let registry = Arc::new(Mutex::new(AgentSourceRegistry::new().with_adapter(
        FakeAdapter::new(
            AgentSource::Codex,
            SessionEntryState::Supported,
            vec![session.clone()],
        ),
    )));
    assert_eq!(registry.lock().unwrap().refresh().entries[0].sessions, 1);
    let opener = FakeOpener::supported();
    let gate = SessionOpenGate::with_status_source(Arc::new(opener.clone()), registry.clone());
    let status = registry
        .lock()
        .unwrap()
        .source_status(AgentSource::Codex)
        .unwrap();
    let preview = gate.preview(&session, &status);
    assert!(preview.can_open);
    let confirmation = ConfirmedSessionOpen::confirm(&preview, now);
    let request = SessionOpenRequest {
        source: AgentSource::Codex,
        session_id: session.id.clone(),
        uri: session.uri.clone(),
    };

    registry
        .lock()
        .unwrap()
        .disable_source(AgentSource::Codex)
        .unwrap();
    let denied = gate.open(&request, &confirmation);
    assert_eq!(denied.result, SessionOpenResult::Denied);
    assert!(denied.message.contains("withdrawn"));
    assert_eq!(opener.call_count(), 0);
    assert!(gate.preview_for(&preview.id).is_none());

    registry
        .lock()
        .unwrap()
        .enable_source(AgentSource::Codex)
        .unwrap();
    let consumed = gate.open(&request, &confirmation);
    assert_eq!(consumed.result, SessionOpenResult::Denied);
    assert!(consumed.message.contains("already consumed"));
    assert_eq!(opener.call_count(), 0);

    let status = registry
        .lock()
        .unwrap()
        .source_status(AgentSource::Codex)
        .unwrap();
    let revoked_preview = gate.preview(&session, &status);
    let revoked_confirmation = ConfirmedSessionOpen::confirm(&revoked_preview, now);
    registry
        .lock()
        .unwrap()
        .revoke_source(AgentSource::Codex)
        .unwrap();
    assert_eq!(
        gate.open(&request, &revoked_confirmation).result,
        SessionOpenResult::Denied
    );
    assert_eq!(opener.call_count(), 0);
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

#[test]
fn antigravity_adapter_requires_auth_dedups_full_transcript_and_stays_view_only() {
    let unconfigured = AntigravityAdapter::unconfigured();
    assert_eq!(
        unconfigured.describe().authorization,
        AuthorizationState::NotConfigured
    );
    assert!(unconfigured.load().sessions.is_empty());

    let dir = tempdir().unwrap();
    let unauthorized = AntigravityAdapter::new(dir.path()).with_authorization(false);
    assert_eq!(
        unauthorized.describe().authorization,
        AuthorizationState::NotAuthorized
    );
    assert!(unauthorized.load().sessions.is_empty());

    let session_dir = dir.path().join("conv-1");
    fs::create_dir_all(&session_dir).unwrap();
    fs::write(
        session_dir.join("transcript.jsonl"),
        [
            r#"{"type":"session_meta","session_id":"agy-syn-1","title":"AGY Synthetic","cwd":"C:/repo/demo","git":{"repository":"C:/repo/demo","branch":"main","worktree":"C:/repo/wt","commit":"0123456789abcdef"},"timestamp":"2026-12-24T10:00:00Z"}"#,
            r#"{"type":"message","role":"user","content":"Check build","timestamp":"2026-12-24T10:00:01Z"}"#,
            r#"{"type":"tool_call","call_id":"tc-1","name":"read_file","arguments":{"path":"src/lib.rs"},"timestamp":"2026-12-24T10:00:02Z"}"#,
            r#"{"type":"tool_result","call_id":"tc-1","output":"ok","is_error":false,"timestamp":"2026-12-24T10:00:03Z"}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    // Sibling transcript_full.jsonl should be skipped so session is not duplicated.
    fs::write(
        session_dir.join("transcript_full.jsonl"),
        r#"{"type":"session_meta","session_id":"agy-syn-1","title":"Duplicate"}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("session-json.json"),
        serde_json::json!({
            "schema": "thendock.antigravity.session.v1",
            "id": "agy-syn-2",
            "title": "AGY JSON",
            "created_at": "2026-12-24T10:05:00Z",
            "messages": [{"role": "assistant", "text": "Done"}]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(dir.path().join("broken.jsonl"), "{not-json").unwrap();

    let adapter = AntigravityAdapter::new(dir.path());
    let loaded = adapter.load();
    assert_eq!(loaded.status.session_entry, SessionEntryState::ViewOnly);
    assert_eq!(loaded.status.availability, AvailabilityState::Degraded);
    assert_eq!(loaded.sessions.len(), 2);
    let s1 = loaded
        .sessions
        .iter()
        .find(|s| s.id == "agy-syn-1")
        .unwrap();
    assert_eq!(s1.source, AgentSource::Antigravity);
    assert_eq!(s1.title.as_deref(), Some("AGY Synthetic"));
    assert!(s1
        .git_evidence
        .iter()
        .any(|g| g.evidence.commit.as_deref() == Some("0123456789abcdef")));
    assert!(s1.files.iter().any(|f| f.path == "src/lib.rs"));

    // ViewOnly source cannot open directly via SessionOpenGate.
    let opener = Arc::new(FakeOpener::supported());
    let gate = SessionOpenGate::new(opener.clone());
    let preview = gate.preview(s1, &loaded.status);
    assert!(!preview.can_open);
    assert_eq!(opener.call_count(), 0);
}

#[test]
fn opencode_adapter_parses_json_and_jsonl_and_respects_disable_revoke() {
    let unconfigured = OpenCodeAdapter::unconfigured();
    assert_eq!(
        unconfigured.describe().authorization,
        AuthorizationState::NotConfigured
    );
    assert!(unconfigured.load().sessions.is_empty());

    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("session-1.json"),
        serde_json::json!({
            "id": "oc-syn-1",
            "projectID": "proj-demo",
            "directory": "C:/repo/demo",
            "title": "OpenCode Synthetic",
            "version": "1.2.3",
            "time": { "created": 1766570400000_i64, "updated": 1766570460000_i64 },
            "git": { "branch": "feat/demo", "commit": "abcdef1234567890" },
            "messages": [
                {
                    "info": { "id": "m1", "role": "user", "time": { "created": 1766570401000_i64 } },
                    "parts": [{ "type": "text", "text": "Inspect Cargo.toml" }]
                },
                {
                    "info": { "id": "m2", "role": "assistant", "time": { "created": 1766570402000_i64 } },
                    "parts": [
                        { "type": "tool", "tool": "read_file", "callID": "c1", "state": { "status": "completed", "input": { "path": "Cargo.toml" }, "output": "ok" } },
                        { "type": "text", "text": "Looks clean." }
                    ]
                }
            ]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("session-2.jsonl"),
        [
            r#"{"type":"session_meta","sessionID":"oc-syn-2","title":"OC JSONL","directory":"C:/repo/two","timestamp":"2026-12-24T10:00:00Z"}"#,
            r#"{"type":"message","role":"user","content":"Ping","timestamp":"2026-12-24T10:00:05Z"}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    let adapter = OpenCodeAdapter::new(dir.path());
    let loaded = adapter.load();
    assert_eq!(loaded.status.session_entry, SessionEntryState::Supported);
    assert_eq!(loaded.status.availability, AvailabilityState::Available);
    assert_eq!(loaded.sessions.len(), 2);
    let s1 = loaded.sessions.iter().find(|s| s.id == "oc-syn-1").unwrap();
    assert_eq!(s1.source, AgentSource::OpenCode);
    assert_eq!(s1.project.as_deref(), Some("proj-demo"));
    assert_eq!(s1.cwd.as_deref(), Some("C:/repo/demo"));
    assert!(s1.files.iter().any(|f| f.path == "Cargo.toml"));
    assert!(s1.started_at.is_some() && s1.updated_at.is_some());

    let mut registry = AgentSourceRegistry::new().with_adapter(adapter);
    assert_eq!(registry.refresh().entries.len(), 1);
    registry.disable_source(AgentSource::OpenCode).unwrap();
    assert!(registry.all_sessions().is_empty());
    registry.enable_source(AgentSource::OpenCode).unwrap();
    registry.refresh();
    assert_eq!(registry.all_sessions().len(), 2);
    registry.revoke_source(AgentSource::OpenCode).unwrap();
    assert!(registry.all_sessions().is_empty());
}

#[test]
fn cherry_studio_adapter_is_read_only_ignores_provider_secrets_and_requires_authorization() {
    let unconfigured = CherryStudioAdapter::unconfigured();
    assert_eq!(
        unconfigured.describe().authorization,
        AuthorizationState::NotConfigured
    );
    assert!(unconfigured.load().sessions.is_empty());

    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("backup.json"),
        serde_json::json!({
            "providers": [
                { "id": "openai", "apiKey": "sk-synthetic-secret-never-import" }
            ],
            "indexedDB": {
                "topics": [
                    {
                        "id": "topic-1",
                        "name": "Architecture Review",
                        "createdAt": 1766570400000_i64,
                        "updatedAt": 1766570460000_i64,
                        "messages": [
                            { "id": "m-1", "role": "user", "createdAt": 1766570401000_i64, "blockIds": ["b-1", "b-img"] },
                            { "id": "m-2", "role": "assistant", "createdAt": 1766570402000_i64 }
                        ]
                    }
                ],
                "message_blocks": [
                    { "id": "b-1", "messageId": "m-1", "type": "main_text", "content": "Review storage encryption." },
                    { "id": "b-img", "messageId": "m-1", "type": "image", "content": "data:image/png;base64,AAAA" },
                    { "id": "b-2", "messageId": "m-2", "type": "main_text", "content": "Looks solid." }
                ]
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("topic-2.jsonl"),
        [
            r#"{"type":"topic_meta","topic_id":"topic-2","title":"Followup","api_key":"sk-synthetic-secret-never-import","created_at":"2026-12-24T10:10:00Z"}"#,
            r#"{"type":"message","role":"user","content":"Check tests","timestamp":"2026-12-24T10:10:05Z"}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    let unauthorized = CherryStudioAdapter::new(dir.path()).with_authorization(false);
    assert_eq!(
        unauthorized.describe().authorization,
        AuthorizationState::NotAuthorized
    );
    assert!(unauthorized.load().sessions.is_empty());

    let adapter = CherryStudioAdapter::new(dir.path());
    let loaded = adapter.load();
    assert_eq!(loaded.status.session_entry, SessionEntryState::ViewOnly);
    assert_eq!(loaded.status.availability, AvailabilityState::Available);
    assert_eq!(loaded.sessions.len(), 2);

    let t1 = loaded.sessions.iter().find(|s| s.id == "topic-1").unwrap();
    assert_eq!(t1.source, AgentSource::CherryStudio);
    assert_eq!(t1.title.as_deref(), Some("Architecture Review"));
    assert_eq!(t1.messages.len(), 2);
    assert!(!t1.messages[0].text.contains("base64"));

    // Verify secrets never appear in serialized sessions or core observations.
    let serialized_sessions = serde_json::to_string(&loaded.sessions).unwrap();
    assert!(!serialized_sessions.contains("sk-synthetic-secret-never-import"));
    let obs = session_observation(t1, &loaded.status, "dev-syn", ts(2026, 12, 24, 10, 20))
        .expect("core observation");
    let serialized_obs = serde_json::to_string(&obs).unwrap();
    assert!(!serialized_obs.contains("sk-synthetic-secret-never-import"));
    assert!(!serialized_obs.contains("Review storage encryption"));

    // ViewOnly source cannot be opened or replayed through SessionOpenGate.
    let opener = Arc::new(FakeOpener::supported());
    let gate = SessionOpenGate::new(opener.clone());
    let preview = gate.preview(t1, &loaded.status);
    assert!(!preview.can_open);
    assert_eq!(opener.call_count(), 0);
}
