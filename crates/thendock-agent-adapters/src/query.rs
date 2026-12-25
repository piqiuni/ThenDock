use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thendock_core::{AgentGrant, PermissionScope, Timestamp};

use crate::{
    AgentMessageRole, AgentSession, AgentSource, EvidenceOrigin, SourceAccessState,
    SourceQueryReport,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthorizedConversation {
    pub session: AgentSession,
    pub grant: AgentGrant,
}

impl AuthorizedConversation {
    pub fn new(session: AgentSession, grant: AgentGrant, now: Timestamp) -> Option<Self> {
        grant
            .allows(PermissionScope::SearchMetadata, now)
            .then_some(Self { session, grant })
    }

    pub fn metadata_only(session: AgentSession) -> Self {
        Self {
            session,
            grant: AgentGrant::read_only_metadata("local-ui"),
        }
    }

    pub fn allows(&self, scope: PermissionScope, now: Timestamp) -> bool {
        self.grant.allows(scope, now)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentSearchQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default)]
    pub sources: Vec<AgentSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default)]
    pub include_content: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContentMatchKind {
    SessionId,
    Title,
    Project,
    WorkingDirectory,
    Uri,
    AppVersion,
    SystemMetadata,
    Prompt,
    Reply,
    SystemMessage,
    ToolName,
    ToolInput,
    ToolResult,
    TaskProgress,
    FilePath,
    GitRepository,
    GitBranch,
    GitWorktree,
    GitCommit,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentContentMatch {
    pub kind: ContentMatchKind,
    pub field: String,
    pub item_id: String,
    pub provenance: EvidenceOrigin,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentSearchHit {
    pub session_id: String,
    pub source: AgentSource,
    pub title: Option<String>,
    pub project: Option<String>,
    pub cwd: Option<String>,
    pub uri: Option<String>,
    pub observed_at: Option<Timestamp>,
    pub matches: Vec<AgentContentMatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentQueryResult {
    pub query: AgentSearchQuery,
    pub hits: Vec<AgentSearchHit>,
    pub per_source: Vec<SourceQueryReport>,
    pub metadata_denied: bool,
    pub content_restricted: bool,
}

#[derive(Debug, Clone, Default)]
pub struct AgentQueryService {
    conversations: Vec<AuthorizedConversation>,
}

impl AgentQueryService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_conversations(conversations: Vec<AuthorizedConversation>) -> Self {
        Self { conversations }
    }

    pub fn conversations(&self) -> &[AuthorizedConversation] {
        &self.conversations
    }

    pub fn push(&mut self, conversation: AuthorizedConversation) {
        self.conversations.push(conversation);
    }

    pub fn add(&mut self, session: AgentSession, grant: AgentGrant, now: Timestamp) -> bool {
        let Some(conversation) = AuthorizedConversation::new(session, grant, now) else {
            return false;
        };
        self.conversations.push(conversation);
        true
    }

    pub fn remove_source(&mut self, source: AgentSource) -> usize {
        let before = self.conversations.len();
        self.conversations
            .retain(|item| item.session.source != source);
        before - self.conversations.len()
    }

    pub fn search(&self, query: &AgentSearchQuery, now: Timestamp) -> AgentQueryResult {
        let needle = query
            .text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let project_filter = query
            .project
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let mut reports: BTreeMap<AgentSource, SourceQueryReport> = BTreeMap::new();
        let mut hits = Vec::new();
        let mut metadata_denied = false;
        let mut content_restricted = false;

        for conversation in &self.conversations {
            let source = conversation.session.source;
            if !query.sources.is_empty() && !query.sources.contains(&source) {
                continue;
            }
            let report = reports.entry(source).or_insert_with(|| SourceQueryReport {
                source,
                enabled: true,
                requested: true,
                access: SourceAccessState::Ready,
                matched_sessions: 0,
                match_count: 0,
                content_restricted: false,
                reason: None,
            });
            if !conversation.allows(PermissionScope::SearchMetadata, now) {
                metadata_denied = true;
                if report.matched_sessions == 0 {
                    report.access = if conversation.grant.revoked {
                        SourceAccessState::Revoked
                    } else {
                        SourceAccessState::Unauthorized
                    };
                    report.reason = Some("conversation metadata access is not granted".into());
                }
                continue;
            }
            report.access = SourceAccessState::Ready;
            report.reason = None;
            if !matches_filters(&conversation.session, query, project_filter) {
                continue;
            }
            let content_allowed =
                conversation.allows(PermissionScope::ReadConversationContent, now);
            if query.include_content && !content_allowed {
                content_restricted = true;
                report.content_restricted = true;
            }
            let matches = match needle {
                Some(needle) => collect_matches(
                    &conversation.session,
                    needle,
                    query.include_content && content_allowed,
                ),
                None => Vec::new(),
            };
            if needle.is_some() && matches.is_empty() {
                continue;
            }
            report.matched_sessions += 1;
            report.match_count += matches.len();
            hits.push(AgentSearchHit {
                session_id: conversation.session.id.clone(),
                source,
                title: conversation.session.title.clone(),
                project: conversation.session.project.clone(),
                cwd: conversation.session.cwd.clone(),
                uri: conversation.session.uri.clone(),
                observed_at: conversation.session.observed_at(),
                matches,
            });
        }

        hits.sort_by(|left, right| {
            right
                .observed_at
                .cmp(&left.observed_at)
                .then_with(|| left.source.cmp(&right.source))
                .then_with(|| left.session_id.cmp(&right.session_id))
        });
        if let Some(limit) = query.limit {
            hits.truncate(limit);
        }
        AgentQueryResult {
            query: query.clone(),
            hits,
            per_source: reports.into_values().collect(),
            metadata_denied,
            content_restricted,
        }
    }
}

fn matches_filters(
    session: &AgentSession,
    query: &AgentSearchQuery,
    project_filter: Option<&str>,
) -> bool {
    if let (Some(from), Some(to)) = (&query.from, &query.to) {
        if from > to {
            return false;
        }
    }
    let observed = session.observed_at();
    if let Some(from) = &query.from {
        if !observed.as_ref().is_some_and(|time| time >= from) {
            return false;
        }
    }
    if let Some(to) = &query.to {
        if !observed.as_ref().is_some_and(|time| time <= to) {
            return false;
        }
    }
    if let Some(filter) = project_filter {
        let filter = filter.to_lowercase();
        let matches = session
            .project
            .as_deref()
            .into_iter()
            .chain(session.cwd.as_deref())
            .any(|value| value.to_lowercase().contains(&filter));
        if !matches {
            return false;
        }
    }
    true
}

fn origin_item_id(origin: &EvidenceOrigin) -> String {
    match origin {
        EvidenceOrigin::ToolCall { event_id } | EvidenceOrigin::ToolResult { event_id } => {
            event_id.clone()
        }
        EvidenceOrigin::MessageMetadata { message_id, .. } => message_id.clone(),
        EvidenceOrigin::SessionMetadata { field } | EvidenceOrigin::StructuredExport { field } => {
            format!("session:{field}")
        }
    }
}

fn matching_snippet(text: &str, needle: &str) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let char_pos = compact
        .to_lowercase()
        .find(&needle.to_lowercase())
        .and_then(|byte| compact.get(..byte))
        .map(|prefix| prefix.chars().count())
        .unwrap_or(0);
    let start = char_pos.saturating_sub(48);
    let total = compact.chars().count();
    let mut snippet: String = compact.chars().skip(start).take(160).collect();
    if start > 0 {
        snippet.insert_str(0, "...");
    }
    if start + 160 < total {
        snippet.push_str("...");
    }
    snippet
}

fn push_match(
    output: &mut Vec<AgentContentMatch>,
    kind: ContentMatchKind,
    field: &str,
    item_id: &str,
    provenance: EvidenceOrigin,
    text: &str,
    needle: &str,
) {
    if text.to_lowercase().contains(&needle.to_lowercase()) {
        output.push(AgentContentMatch {
            kind,
            field: field.into(),
            item_id: item_id.into(),
            provenance,
            snippet: matching_snippet(text, needle),
        });
    }
}

fn collect_matches(
    session: &AgentSession,
    needle: &str,
    include_content: bool,
) -> Vec<AgentContentMatch> {
    let mut matches = Vec::new();
    push_match(
        &mut matches,
        ContentMatchKind::SessionId,
        "id",
        &session.id,
        EvidenceOrigin::SessionMetadata { field: "id".into() },
        session.id.as_str(),
        needle,
    );
    for (kind, field, value) in [
        (ContentMatchKind::Title, "title", session.title.as_deref()),
        (
            ContentMatchKind::Project,
            "project",
            session.project.as_deref(),
        ),
        (
            ContentMatchKind::WorkingDirectory,
            "cwd",
            session.cwd.as_deref(),
        ),
        (ContentMatchKind::Uri, "uri", session.uri.as_deref()),
        (
            ContentMatchKind::AppVersion,
            "app_version",
            session.app_version.as_deref(),
        ),
    ] {
        if let Some(value) = value {
            push_match(
                &mut matches,
                kind,
                field,
                &session.id,
                EvidenceOrigin::SessionMetadata {
                    field: field.into(),
                },
                value,
                needle,
            );
        }
    }
    for file in &session.files {
        push_match(
            &mut matches,
            ContentMatchKind::FilePath,
            "path",
            &origin_item_id(&file.origin),
            file.origin.clone(),
            &file.path,
            needle,
        );
    }
    for attribution in &session.git_evidence {
        for (kind, field, value) in [
            (
                ContentMatchKind::GitRepository,
                "repository",
                attribution.evidence.repository.as_deref(),
            ),
            (
                ContentMatchKind::GitBranch,
                "branch",
                attribution.evidence.branch.as_deref(),
            ),
            (
                ContentMatchKind::GitWorktree,
                "worktree",
                attribution.evidence.worktree.as_deref(),
            ),
            (
                ContentMatchKind::GitCommit,
                "commit",
                attribution.evidence.commit.as_deref(),
            ),
        ] {
            if let Some(value) = value {
                push_match(
                    &mut matches,
                    kind,
                    field,
                    &origin_item_id(&attribution.origin),
                    attribution.origin.clone(),
                    value,
                    needle,
                );
            }
        }
    }
    if !include_content {
        return matches;
    }
    append_content_matches(session, needle, &mut matches);
    matches
}

fn append_content_matches(
    session: &AgentSession,
    needle: &str,
    matches: &mut Vec<AgentContentMatch>,
) {
    for message in &session.messages {
        let kind = match message.role {
            AgentMessageRole::User => ContentMatchKind::Prompt,
            AgentMessageRole::Assistant => ContentMatchKind::Reply,
            AgentMessageRole::System => ContentMatchKind::SystemMessage,
            AgentMessageRole::Tool => ContentMatchKind::ToolResult,
        };
        push_match(
            matches,
            kind,
            "content",
            &message.id,
            EvidenceOrigin::MessageMetadata {
                message_id: message.id.clone(),
                field: "content".into(),
            },
            &message.text,
            needle,
        );
    }
    for event in &session.tool_events {
        push_match(
            matches,
            ContentMatchKind::ToolName,
            "name",
            &event.id,
            EvidenceOrigin::ToolCall {
                event_id: event.id.clone(),
            },
            &event.name,
            needle,
        );
        if let Some(input) = &event.input {
            push_match(
                matches,
                ContentMatchKind::ToolInput,
                "input",
                &event.id,
                EvidenceOrigin::ToolCall {
                    event_id: event.id.clone(),
                },
                input,
                needle,
            );
        }
        if let Some(output) = &event.output {
            push_match(
                matches,
                ContentMatchKind::ToolResult,
                "output",
                &event.id,
                EvidenceOrigin::ToolResult {
                    event_id: event.id.clone(),
                },
                output,
                needle,
            );
        }
    }
    for progress in &session.task_progress {
        push_match(
            matches,
            ContentMatchKind::TaskProgress,
            "label",
            &origin_item_id(&progress.origin),
            progress.origin.clone(),
            &progress.label,
            needle,
        );
    }
}
