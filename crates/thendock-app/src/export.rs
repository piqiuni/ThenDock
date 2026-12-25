use std::fmt::Write as _;

use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use thendock_core::{
    CoreError, CoreResult, Gap, Observation, PermissionScope, Principal, SearchQuery, SourceKind,
    TimeRange, Timestamp, VisualEvidence,
};
use thendock_privacy::WindowContext;

use crate::runtime::AppRuntime;

pub const DEFAULT_EXPORT_LIMIT: usize = 500;
pub const MAX_EXPORT_LIMIT: usize = 5_000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Markdown,
    Json,
}

impl ExportFormat {
    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "markdown" | "md" => Ok(Self::Markdown),
            "json" => Ok(Self::Json),
            other => Err(CoreError::InvalidInput(format!(
                "unsupported export format `{other}`; expected markdown or json"
            ))),
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Json => "json",
        }
    }

    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Markdown => "text/markdown; charset=utf-8",
            Self::Json => "application/json; charset=utf-8",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub format: ExportFormat,
    pub from: Option<Timestamp>,
    pub to: Option<Timestamp>,
    pub project: Option<String>,
    pub app: Option<String>,
    pub source: Option<SourceKind>,
    pub include_content: bool,
    pub limit: usize,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Markdown,
            from: None,
            to: None,
            project: None,
            app: None,
            source: None,
            include_content: false,
            limit: DEFAULT_EXPORT_LIMIT,
        }
    }
}

impl ExportOptions {
    pub fn validate(&self) -> CoreResult<()> {
        if self.limit == 0 || self.limit > MAX_EXPORT_LIMIT {
            return Err(CoreError::InvalidInput(format!(
                "export limit must be between 1 and {MAX_EXPORT_LIMIT}"
            )));
        }
        if let (Some(from), Some(to)) = (self.from, self.to) {
            if from > to {
                return Err(CoreError::InvalidInput(
                    "export `from` timestamp must not exceed `to`".to_owned(),
                ));
            }
        }
        if self
            .project
            .as_deref()
            .is_some_and(|p| p.len() > 256 || p.chars().any(char::is_control))
        {
            return Err(CoreError::InvalidInput(
                "invalid export project filter".to_owned(),
            ));
        }
        if self
            .app
            .as_deref()
            .is_some_and(|a| a.len() > 128 || a.chars().any(char::is_control))
        {
            return Err(CoreError::InvalidInput(
                "invalid export app filter".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportBundle {
    pub format: ExportFormat,
    pub filename: String,
    pub mime_type: String,
    pub content: String,
    pub observation_count: usize,
    pub visual_evidence_count: usize,
    pub gap_count: usize,
    pub excluded_filtered: usize,
    pub redacted: bool,
}

#[derive(Debug, Serialize)]
struct RedactedExportDocument {
    schema: &'static str,
    exported_at: Timestamp,
    redacted: bool,
    include_content: bool,
    excluded_filtered: usize,
    observations: Vec<RedactedObservation>,
    gaps: Vec<RedactedGap>,
    visual_evidence: Vec<RedactedVisualEvidence>,
}

#[derive(Debug, Serialize)]
struct RedactedObservation {
    id: String,
    source: SourceKind,
    observed_at: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    searchable_text: Option<String>,
}

#[derive(Debug, Serialize)]
struct RedactedGap {
    id: String,
    start: Timestamp,
    end: Timestamp,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Debug, Serialize)]
struct RedactedVisualEvidence {
    id: String,
    captured_at: Timestamp,
    display_id: String,
    width: u32,
    height: u32,
    mime_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ocr_text: Option<String>,
}

impl AppRuntime {
    /// Generates an on-demand, redacted Markdown or JSON export strictly within
    /// `principal`'s live permission grant and active exclusion policy.
    pub fn export_history(
        &self,
        principal: &Principal,
        options: &ExportOptions,
    ) -> CoreResult<ExportBundle> {
        options.validate()?;
        let now = self.clock().now();
        let grant = self
            .application()
            .access()
            .authorize(principal, PermissionScope::SearchMetadata)
            .map_err(service_err_to_core)?;
        let search_query = SearchQuery {
            text: None,
            from: options.from,
            to: options.to,
            source: options.source,
            app: options.app.clone(),
            project: options.project.clone(),
            limit: Some(options.limit),
        };
        let search_result = self
            .application()
            .search(principal, search_query)
            .map_err(service_err_to_core)?;

        let range = TimeRange {
            from: options
                .from
                .unwrap_or_else(|| Utc.timestamp_opt(0, 0).single().expect("epoch")),
            to: options.to.unwrap_or(now),
        };
        let gaps: Vec<Gap> = if options.project.is_none() && options.app.is_none() {
            self.application()
                .list_gaps(principal, range)
                .map_err(service_err_to_core)?
                .into_iter()
                .take(options.limit)
                .collect()
        } else {
            Vec::new()
        };

        let policy = self.current_policy_snapshot();
        let mut excluded_filtered = 0_usize;
        let mut observations = Vec::new();
        for hit in search_result.observations {
            let obs = hit.observation;
            let ctx = WindowContext {
                process: obs.app.clone(),
                title: obs.title.clone(),
                website: obs.uri.clone(),
            };
            if !policy.evaluate_window(&ctx).allowed {
                excluded_filtered += 1;
                continue;
            }
            observations.push(redact_observation(&obs, options.include_content));
        }

        let screenshot_allowed = grant.allows(PermissionScope::ReadScreenshot, now);
        let visual_evidence: Vec<RedactedVisualEvidence> = search_result
            .visual_evidence
            .into_iter()
            .map(|hit| {
                redact_visual_evidence(&hit.evidence, options.include_content && screenshot_allowed)
            })
            .collect();

        let redacted_gaps: Vec<RedactedGap> = gaps.iter().map(redact_gap).collect();

        let observation_count = observations.len();
        let visual_evidence_count = visual_evidence.len();
        let gap_count = redacted_gaps.len();

        let doc = RedactedExportDocument {
            schema: "thendock.redacted_export.v1",
            exported_at: now,
            redacted: true,
            include_content: options.include_content,
            excluded_filtered,
            observations,
            gaps: redacted_gaps,
            visual_evidence,
        };

        let content = match options.format {
            ExportFormat::Json => serde_json::to_string_pretty(&doc)
                .map_err(|error| CoreError::Serialization(error.to_string()))?,
            ExportFormat::Markdown => render_markdown(&doc),
        };

        let stamp = now.format("%Y%m%dT%H%M%SZ");
        let filename = format!("thendock-export-{stamp}.{}", options.format.extension());

        let mut details = thendock_mcp::AuditDetails::new();
        details.code("tool", "export_history");
        details.count("observations", observation_count);
        details.count("visual_evidence", visual_evidence_count);
        details.count("items", gap_count);
        details.count("bytes", content.len());
        let event = thendock_core::AuditEvent {
            id: format!("export-{}", now.timestamp_millis()),
            at: now,
            principal_id: principal.id.clone(),
            action: thendock_core::AuditAction::ContextQuery,
            outcome: thendock_core::AuditOutcome::Allowed,
            object_ids: Vec::new(),
            detail: details.finish(),
        };
        let _ = thendock_mcp::AuditLog::append(self.audit().as_ref(), event);

        Ok(ExportBundle {
            format: options.format,
            filename,
            mime_type: options.format.mime_type().to_owned(),
            content,
            observation_count,
            visual_evidence_count,
            gap_count,
            excluded_filtered,
            redacted: true,
        })
    }
}

fn service_err_to_core(error: thendock_mcp::ServiceError) -> CoreError {
    match error {
        thendock_mcp::ServiceError::PermissionDenied(msg) => CoreError::PermissionDenied(msg),
        thendock_mcp::ServiceError::InvalidInput(msg) => CoreError::InvalidInput(msg),
        thendock_mcp::ServiceError::NotFound(msg) => CoreError::NotFound(msg),
        thendock_mcp::ServiceError::Cancelled(msg) => CoreError::Unavailable(msg),
        thendock_mcp::ServiceError::Unavailable(msg) => CoreError::Unavailable(msg),
        thendock_mcp::ServiceError::SecondConfirmationRequired(msg) => {
            CoreError::PermissionDenied(msg)
        }
        thendock_mcp::ServiceError::Storage(msg) => CoreError::Storage(msg),
        thendock_mcp::ServiceError::Io(err) => CoreError::Io(err),
        thendock_mcp::ServiceError::Serialization(msg) => CoreError::Serialization(msg),
    }
}

fn redact_observation(obs: &Observation, include_content: bool) -> RedactedObservation {
    RedactedObservation {
        id: obs.id.clone(),
        source: obs.source.kind,
        observed_at: obs.observed_at,
        app: obs.app.as_deref().map(redact_text),
        project: obs.project.as_deref().map(redact_text),
        title: obs.title.as_deref().map(redact_text),
        uri: obs.uri.as_deref().map(redact_url),
        searchable_text: include_content
            .then(|| obs.searchable_text.as_deref().map(redact_text))
            .flatten(),
    }
}

fn redact_gap(gap: &Gap) -> RedactedGap {
    RedactedGap {
        id: gap.id.clone(),
        start: gap.start,
        end: gap.end,
        reason: format!("{:?}", gap.reason),
        detail: gap.detail.as_deref().map(redact_text),
    }
}

fn redact_visual_evidence(ev: &VisualEvidence, include_ocr: bool) -> RedactedVisualEvidence {
    RedactedVisualEvidence {
        id: ev.id.clone(),
        captured_at: ev.captured_at,
        display_id: ev.display_id.clone(),
        width: ev.width,
        height: ev.height,
        mime_type: ev.mime_type.clone(),
        ocr_text: include_ocr
            .then(|| ev.ocr_text.as_deref().map(redact_text))
            .flatten(),
    }
}

fn render_markdown(doc: &RedactedExportDocument) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# ThenDock Redacted History Export");
    let _ = writeln!(out);
    let _ = writeln!(out, "- Exported at: {}", doc.exported_at.to_rfc3339());
    let _ = writeln!(out, "- Redacted: {}", doc.redacted);
    let _ = writeln!(out, "- Include content: {}", doc.include_content);
    let _ = writeln!(out, "- Observations: {}", doc.observations.len());
    let _ = writeln!(out, "- Gaps: {}", doc.gaps.len());
    let _ = writeln!(
        out,
        "- Visual evidence (metadata only): {}",
        doc.visual_evidence.len()
    );
    let _ = writeln!(out, "- Excluded rules filtered: {}", doc.excluded_filtered);
    let _ = writeln!(out);

    let _ = writeln!(out, "## Observations");
    let _ = writeln!(out);
    if doc.observations.is_empty() {
        let _ = writeln!(out, "_No observations in authorized scope._");
    } else {
        for obs in &doc.observations {
            let title = obs.title.as_deref().unwrap_or("(untitled)");
            let app = obs.app.as_deref().unwrap_or("unknown");
            let project = obs.project.as_deref().unwrap_or("-");
            let _ = writeln!(
                out,
                "- `{}` | {:?} | app=`{}` | project=`{}` | {}",
                obs.observed_at.to_rfc3339(),
                obs.source,
                app,
                project,
                title
            );
            if let Some(uri) = obs.uri.as_deref() {
                let _ = writeln!(out, "  - URI: {uri}");
            }
            if let Some(text) = obs.searchable_text.as_deref() {
                let _ = writeln!(out, "  - Text: {text}");
            }
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "## Gaps");
    let _ = writeln!(out);
    if doc.gaps.is_empty() {
        let _ = writeln!(out, "_No gaps in authorized scope._");
    } else {
        for gap in &doc.gaps {
            let detail = gap.detail.as_deref().unwrap_or("");
            if detail.is_empty() {
                let _ = writeln!(
                    out,
                    "- `{}` -> `{}` | {}",
                    gap.start.to_rfc3339(),
                    gap.end.to_rfc3339(),
                    gap.reason
                );
            } else {
                let _ = writeln!(
                    out,
                    "- `{}` -> `{}` | {} | {}",
                    gap.start.to_rfc3339(),
                    gap.end.to_rfc3339(),
                    gap.reason,
                    detail
                );
            }
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "## Visual Evidence (Metadata Only)");
    let _ = writeln!(out);
    if doc.visual_evidence.is_empty() {
        let _ = writeln!(out, "_No visual evidence in authorized scope._");
    } else {
        for ev in &doc.visual_evidence {
            let _ = writeln!(
                out,
                "- `{}` | `{}` | {}x{} | {}",
                ev.captured_at.to_rfc3339(),
                ev.display_id,
                ev.width,
                ev.height,
                ev.mime_type
            );
            if let Some(ocr) = ev.ocr_text.as_deref() {
                let _ = writeln!(out, "  - OCR: {ocr}");
            }
        }
    }
    out
}

pub fn redact_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some(scheme_pos) = trimmed.find("://") else {
        return redact_text(trimmed);
    };
    let scheme = &trimmed[..scheme_pos + 3];
    let rest = &trimmed[scheme_pos + 3..];
    // Strip userinfo (user:pass@host -> host).
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let clean_authority = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let tail = &rest[authority_end..];
    let (path, suffix) = match tail.find(['?', '#']) {
        Some(pos) => (&tail[..pos], "?[REDACTED]"),
        None => (tail, ""),
    };
    redact_text(&format!("{scheme}{clean_authority}{path}{suffix}"))
}

pub fn redact_text(input: &str) -> String {
    let mut text = redact_urls_inline(input);
    text = redact_bearer_tokens(&text);
    text = redact_kv_secrets(&text);
    text = redact_prefixed_keys(&text);
    text = redact_emails(&text);
    text = redact_user_home_paths(&text);
    text
}

fn redact_urls_inline(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("://") {
        let start = rest[..pos]
            .rfind(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | '"' | '\'' | '<' | ','))
            .map(|idx| idx + 1)
            .unwrap_or(0);
        let scheme = &rest[start..pos];
        if !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            out.push_str(&rest[..start]);
            let after_scheme = &rest[pos + 3..];
            let url_end = after_scheme
                .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\'' | '>'))
                .unwrap_or(after_scheme.len());
            let full_url = &rest[start..pos + 3 + url_end];
            // Strip userinfo and query/fragment without recursing into redact_text.
            let body = &full_url[scheme.len() + 3..];
            let authority_end = body.find(['/', '?', '#']).unwrap_or(body.len());
            let authority = &body[..authority_end];
            let clean_auth = authority
                .rsplit_once('@')
                .map(|(_, h)| h)
                .unwrap_or(authority);
            let tail = &body[authority_end..];
            let (path, suffix) = match tail.find(['?', '#']) {
                Some(idx) => (&tail[..idx], "?[REDACTED]"),
                None => (tail, ""),
            };
            out.push_str(scheme);
            out.push_str("://");
            out.push_str(clean_auth);
            out.push_str(path);
            out.push_str(suffix);
            rest = &rest[pos + 3 + url_end..];
        } else {
            out.push_str(&rest[..pos + 3]);
            rest = &rest[pos + 3..];
        }
    }
    out.push_str(rest);
    out
}

fn redact_bearer_tokens(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0_usize;
    while let Some(rel) = lower[cursor..].find("bearer ") {
        let start = cursor + rel;
        out.push_str(&input[cursor..start]);
        let after = start + "bearer ".len();
        let token_len = input[after..]
            .bytes()
            .take_while(|b| {
                !b.is_ascii_whitespace() && !matches!(b, b',' | b';' | b'"' | b'\'' | b')')
            })
            .count();
        if token_len > 0 {
            out.push_str("Bearer [REDACTED]");
            cursor = after + token_len;
        } else {
            out.push_str(&input[start..after]);
            cursor = after;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn redact_kv_secrets(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let keys = [
        "password=",
        "token=",
        "secret=",
        "api_key=",
        "apikey=",
        "authorization=",
    ];
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0_usize;
    while cursor < input.len() {
        let best = keys
            .iter()
            .filter_map(|key| lower[cursor..].find(key).map(|pos| (pos, *key)))
            .min_by_key(|(pos, _)| *pos);
        let Some((rel, key)) = best else {
            out.push_str(&input[cursor..]);
            break;
        };
        let start = cursor + rel;
        out.push_str(&input[cursor..start]);
        let val_start = start + key.len();
        let val_len = input[val_start..]
            .bytes()
            .take_while(|b| {
                !b.is_ascii_whitespace()
                    && !matches!(b, b'&' | b';' | b',' | b'"' | b'\'' | b')' | b']')
            })
            .count();
        out.push_str(&input[start..val_start]);
        out.push_str("[REDACTED]");
        cursor = val_start + val_len;
    }
    out
}

fn redact_prefixed_keys(input: &str) -> String {
    let prefixes = ["sk-", "ghp_", "gho_", "AIza", "xoxb-", "AKIA"];
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0_usize;
    while cursor < input.len() {
        let next = prefixes
            .iter()
            .filter_map(|p| input[cursor..].find(p).map(|rel| (rel, *p)))
            .min_by_key(|(rel, _)| *rel);
        let Some((rel, prefix)) = next else {
            out.push_str(&input[cursor..]);
            break;
        };
        let start = cursor + rel;
        let preceded_by_ident = input[..start]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_');
        let after = start + prefix.len();
        let tail_len = input[after..]
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            .count();
        out.push_str(&input[cursor..start]);
        if !preceded_by_ident && tail_len >= 8 {
            out.push_str("[REDACTED_KEY]");
            cursor = after + tail_len;
        } else {
            out.push_str(&input[start..after]);
            cursor = after;
        }
    }
    out
}

fn redact_emails(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut token_start = None;
    for (idx, ch) in input.char_indices() {
        let is_delim = ch.is_whitespace()
            || matches!(
                ch,
                '<' | '>' | '(' | ')' | '[' | ']' | '"' | '\'' | ',' | ';' | ':'
            );
        if is_delim {
            if let Some(start) = token_start.take() {
                push_email_or_raw(&mut out, &input[start..idx]);
            }
            out.push(ch);
        } else if token_start.is_none() {
            token_start = Some(idx);
        }
    }
    if let Some(start) = token_start {
        push_email_or_raw(&mut out, &input[start..]);
    }
    out
}

fn push_email_or_raw(out: &mut String, token: &str) {
    if let Some((local, domain)) = token.split_once('@') {
        let looks_email = !local.is_empty()
            && !domain.is_empty()
            && !domain.contains('@')
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
            && local
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
            && domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
        if looks_email {
            out.push_str("[REDACTED_EMAIL]");
            return;
        }
    }
    out.push_str(token);
}

fn redact_user_home_paths(input: &str) -> String {
    let mut out = input.to_owned();
    for marker in [r":\Users\", ":/Users/", r":\users\", ":/users/"] {
        let mut rebuilt = String::with_capacity(out.len());
        let mut cursor = 0_usize;
        while let Some(rel) = out[cursor..].find(marker) {
            let marker_start = cursor + rel;
            let has_drive =
                marker_start > 0 && out.as_bytes()[marker_start - 1].is_ascii_alphabetic();
            if !has_drive {
                rebuilt.push_str(&out[cursor..marker_start + marker.len()]);
                cursor = marker_start + marker.len();
                continue;
            }
            let sep = if marker.contains('\\') { '\\' } else { '/' };
            let after_users = marker_start + marker.len();
            let rest = &out[after_users..];
            if let Some(next_sep) = rest.find(['\\', '/']) {
                rebuilt.push_str(&out[cursor..marker_start - 1]);
                rebuilt.push_str("<USER_HOME>");
                rebuilt.push(sep);
                cursor = after_users + next_sep + 1;
            } else {
                rebuilt.push_str(&out[cursor..after_users]);
                cursor = after_users;
            }
        }
        rebuilt.push_str(&out[cursor..]);
        out = rebuilt;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_text_masks_tokens_keys_urls_emails_and_user_homes() {
        let raw = "Bearer eyJhbGciOiJIUzI1NiJ9.abc sk-1234567890abcdef alice@example.test \
                   https://user:pw@docs.example.test/path?token=xyz&x=1 \
                   password=hunter2 C:\\Users\\Alice\\docs\\spec.md";
        let clean = redact_text(raw);
        for leaked in [
            "eyJhbGciOiJIUzI1NiJ9",
            "sk-1234567890abcdef",
            "alice@example.test",
            "user:pw@",
            "token=xyz",
            "hunter2",
            "C:\\Users\\Alice\\",
        ] {
            assert!(!clean.contains(leaked), "leaked `{leaked}` in `{clean}`");
        }
        assert!(clean.contains("<USER_HOME>\\docs\\spec.md"));
        assert!(clean.contains("[REDACTED_EMAIL]"));
        assert!(clean.contains("https://docs.example.test/path?[REDACTED]"));
    }
}
