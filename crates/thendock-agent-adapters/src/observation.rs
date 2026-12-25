use serde_json::json;
use thendock_core::{
    Observation, RestoreTarget, SourceKind, SourceRef, Timestamp, VersionEvidence,
};

use crate::{AgentSession, AgentSourceStatus};

/// Builds a metadata-only core observation. Prompts, replies, tool output and
/// task labels are intentionally absent from both text and payload.
pub fn session_observation(
    session: &AgentSession,
    status: &AgentSourceStatus,
    device_id: &str,
    recorded_at: Timestamp,
) -> Option<Observation> {
    let observed_at = session.observed_at()?;
    let source = SourceRef::new(SourceKind::Agent, session.source.adapter_id())
        .with_version(env!("CARGO_PKG_VERSION"));
    let merged_git = session.merged_git_evidence();
    let mut metadata_text = Vec::new();
    for value in [
        Some(session.id.as_str()),
        session.title.as_deref(),
        session.project.as_deref(),
        session.cwd.as_deref(),
        Some(session.source.display_name()),
    ]
    .into_iter()
    .flatten()
    {
        if !value.is_empty() {
            metadata_text.push(value.to_owned());
        }
    }
    metadata_text.extend(session.files.iter().map(|file| file.path.clone()));
    if let Some(git) = &merged_git {
        metadata_text.extend(
            [&git.repository, &git.branch, &git.worktree, &git.commit]
                .into_iter()
                .flatten()
                .cloned(),
        );
    }
    let files: Vec<_> = session
        .files
        .iter()
        .map(|file| json!({"path": file.path, "operation": file.operation, "origin": file.origin}))
        .collect();
    let git_provenance: Vec<_> = session
        .git_evidence
        .iter()
        .map(|item| json!({"evidence": item.evidence, "origin": item.origin}))
        .collect();
    let version = session
        .app_version
        .as_deref()
        .map(|value| VersionEvidence {
            kind: "app_version".into(),
            value: value.into(),
            detail: Some("explicitly reported in session metadata".into()),
            observed_at: None,
        })
        .or_else(|| status.version.application.clone())
        .unwrap_or_else(|| status.version.adapter.clone());
    let restore = RestoreTarget {
        kind: "agent_session".into(),
        value: session.id.clone(),
        app: Some(session.source.display_name().into()),
        workspace_root: session.cwd.clone(),
        metadata: json!({
            "source": session.source.adapter_id(),
            "session_id": session.id,
            "url": session.uri,
            "open_only": true,
            "entry": status.session_entry,
        }),
        ..RestoreTarget::default()
    };
    Some(Observation {
        id: format!("agent_observation:{}:{}", session.source, session.id),
        device_id: device_id.into(),
        source,
        object_id: format!("agent_session:{}:{}", session.source, session.id),
        observed_at,
        recorded_at,
        capabilities: status.capabilities.clone(),
        title: session.title.clone(),
        app: Some(session.source.display_name().into()),
        project: session.project.clone().or_else(|| session.cwd.clone()),
        uri: session.uri.clone(),
        searchable_text: Some(metadata_text.join("\n")),
        version: Some(version),
        git: merged_git,
        restore: Some(restore),
        payload: json!({
            "metadata_only": true,
            "source": session.source,
            "session_id": session.id,
            "access": status.access_state(),
            "message_count": session.messages.len(),
            "tool_event_count": session.tool_events.len(),
            "task_progress_count": session.task_progress.len(),
            "files": files,
            "git_provenance": git_provenance,
            "content_requires": "read_conversation_content",
        }),
    })
}
