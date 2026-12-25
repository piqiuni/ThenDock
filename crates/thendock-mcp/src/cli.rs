use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde_json::Value;
use thendock_core::{
    AgentGrant, ContextQuery, DeleteFilter, PermissionScope, PermissionSet, Principal,
    PrincipalKind, SearchQuery, SearchResult, SourceKind, TimeRange, Timestamp,
};

use crate::{
    parse_permission, ApplicationService, AskRequest, ConfirmRestoreRequest, DeleteHistoryRequest,
    McpServerConfig, PreviewRestoreRequest, ServiceError, ServiceResult,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GlobalCliOptions {
    pub scene: Option<PathBuf>,
    pub grant_file: Option<PathBuf>,
    pub audit_file: Option<PathBuf>,
    pub ai_command: Option<PathBuf>,
    pub ai_args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Print { stdout: String, json: bool },
    Serve(McpServerConfig),
}

/// Removes binary-level options so the remaining argv can be dispatched
/// against an already constructed application service.
pub fn extract_global_options(args: &[String]) -> ServiceResult<(Vec<String>, GlobalCliOptions)> {
    let mut remaining = Vec::new();
    let mut options = GlobalCliOptions::default();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        let takes_value = matches!(
            name,
            "--scene" | "--grant-file" | "--audit-file" | "--ai-command" | "--ai-arg"
        );
        if !takes_value {
            remaining.push(arg.clone());
            index += 1;
            continue;
        }
        let value = match inline_value {
            Some(value) => value,
            None => {
                index += 1;
                args.get(index)
                    .cloned()
                    .ok_or_else(|| ServiceError::InvalidInput(format!("{name} requires a value")))?
            }
        };
        match name {
            "--scene" => options.scene = Some(PathBuf::from(value)),
            "--grant-file" => options.grant_file = Some(PathBuf::from(value)),
            "--audit-file" => options.audit_file = Some(PathBuf::from(value)),
            "--ai-command" => options.ai_command = Some(PathBuf::from(value)),
            "--ai-arg" => options.ai_args.push(value),
            _ => unreachable!(),
        }
        index += 1;
    }
    Ok((remaining, options))
}

struct ParsedFlags {
    values: BTreeMap<String, Vec<String>>,
    bools: BTreeSet<String>,
}

impl ParsedFlags {
    fn value(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|values| values.last())
            .map(String::as_str)
    }

    fn required(&self, name: &str) -> ServiceResult<&str> {
        self.value(name)
            .ok_or_else(|| ServiceError::InvalidInput(format!("missing required option {name}")))
    }

    fn many(&self, name: &str) -> Vec<String> {
        self.values.get(name).cloned().unwrap_or_default()
    }

    fn flag(&self, name: &str) -> bool {
        self.bools.contains(name)
    }
}

fn parse_flags(
    args: &[String],
    value_flags: &[&str],
    bool_flags: &[&str],
) -> ServiceResult<ParsedFlags> {
    let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut bools = BTreeSet::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        if value_flags.contains(&name) {
            let value = match inline_value {
                Some(value) => value,
                None => {
                    index += 1;
                    args.get(index).cloned().ok_or_else(|| {
                        ServiceError::InvalidInput(format!("{name} requires a value"))
                    })?
                }
            };
            values.entry(name.to_owned()).or_default().push(value);
        } else if bool_flags.contains(&name) && inline_value.is_none() {
            bools.insert(name.to_owned());
        } else {
            return Err(ServiceError::InvalidInput(format!(
                "unknown or malformed option `{arg}`"
            )));
        }
        index += 1;
    }
    Ok(ParsedFlags { values, bools })
}

pub fn dispatch_cli(app: &ApplicationService, raw_args: &[String]) -> ServiceResult<CliAction> {
    let (args, _) = extract_global_options(raw_args)?;
    let Some(command) = args.first().map(String::as_str) else {
        return Err(ServiceError::InvalidInput(
            "missing command; use --help".to_owned(),
        ));
    };
    let rest = &args[1..];
    match command {
        "help" | "--help" | "-h" => Ok(CliAction::Print {
            stdout: usage().to_owned(),
            json: false,
        }),
        "serve" => dispatch_serve(rest),
        "search" => dispatch_search(app, rest),
        "context" => dispatch_context(app, rest),
        "gaps" => dispatch_gaps(app, rest),
        "evidence" | "get-evidence" => dispatch_evidence(app, rest),
        "preview-restore" => dispatch_preview_restore(app, rest),
        "confirm-restore" => dispatch_confirm_restore(app, rest),
        "delete" | "delete-history" => dispatch_delete(app, rest),
        "ask" => dispatch_ask(app, rest),
        "grant" => dispatch_grant(app, rest),
        "revoke" => dispatch_revoke(app, rest),
        "audit" => dispatch_audit(app, rest),
        "list-grants" | "grants" => dispatch_list_grants(app, rest),
        other => Err(ServiceError::InvalidInput(format!(
            "unknown command `{other}`; use --help"
        ))),
    }
}

fn dispatch_serve(args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(args, &["--agent-id"], &["--allow-tool-agent-id"])?;
    Ok(CliAction::Serve(McpServerConfig {
        configured_agent_id: flags.value("--agent-id").map(str::to_owned),
        allow_tool_agent_id: flags.flag("--allow-tool-agent-id"),
    }))
}

fn dispatch_search(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(
        args,
        &[
            "--agent-id",
            "--query",
            "--text",
            "--from",
            "--to",
            "--source",
            "--app",
            "--project",
            "--limit",
        ],
        &["--json"],
    )?;
    if flags.value("--query").is_some() && flags.value("--text").is_some() {
        return Err(ServiceError::InvalidInput(
            "use only one of --query or --text".to_owned(),
        ));
    }
    let query = SearchQuery {
        text: flags
            .value("--query")
            .or_else(|| flags.value("--text"))
            .map(str::to_owned),
        from: flags.value("--from").map(parse_time).transpose()?,
        to: flags.value("--to").map(parse_time).transpose()?,
        source: flags.value("--source").map(parse_source).transpose()?,
        app: flags.value("--app").map(str::to_owned),
        project: flags.value("--project").map(str::to_owned),
        limit: flags.value("--limit").map(parse_usize).transpose()?,
    };
    let principal = cli_principal(flags.required("--agent-id")?);
    let result = app.search(&principal, query)?;
    if flags.flag("--json") {
        print_json(&result)
    } else {
        Ok(CliAction::Print {
            stdout: format_search(&result),
            json: false,
        })
    }
}

fn dispatch_context(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(
        args,
        &["--agent-id", "--at", "--device-id", "--source"],
        &["--json"],
    )?;
    let query = ContextQuery {
        at: parse_time(flags.required("--at")?)?,
        device_id: flags.value("--device-id").map(str::to_owned),
        source: flags.value("--source").map(parse_source).transpose()?,
    };
    let principal = cli_principal(flags.required("--agent-id")?);
    let result = app.context_at(&principal, query)?;
    if flags.flag("--json") {
        print_json(&result)
    } else {
        let mut lines = vec![
            format!("context at {}", result.query_at),
            format!(
                "{} observations, {} snapshots, {} visual evidence, {} gaps",
                result.observations.len(),
                result.snapshots.len(),
                result.visual_evidence.len(),
                result.gaps.len()
            ),
        ];
        for hit in &result.observations {
            lines.push(format!(
                "- {} {} ({}, delta {}s)",
                hit.observation.id,
                hit.observation.title.as_deref().unwrap_or("<untitled>"),
                hit.observation.source.kind,
                hit.delta_seconds
            ));
        }
        Ok(CliAction::Print {
            stdout: lines.join("\n"),
            json: false,
        })
    }
}

fn dispatch_gaps(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(args, &["--agent-id", "--from", "--to"], &["--json"])?;
    let range = TimeRange {
        from: parse_time(flags.required("--from")?)?,
        to: parse_time(flags.required("--to")?)?,
    };
    let principal = cli_principal(flags.required("--agent-id")?);
    let gaps = app.list_gaps(&principal, range)?;
    if flags.flag("--json") {
        print_json(&gaps)
    } else {
        let lines = if gaps.is_empty() {
            "no gaps".to_owned()
        } else {
            gaps.iter()
                .map(|gap| format!("- {} {}..{} {:?}", gap.id, gap.start, gap.end, gap.reason))
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(CliAction::Print {
            stdout: lines,
            json: false,
        })
    }
}

fn dispatch_evidence(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(args, &["--agent-id", "--evidence-id"], &["--json"])?;
    let principal = cli_principal(flags.required("--agent-id")?);
    let payload = app.get_evidence(&principal, flags.required("--evidence-id")?)?;
    if flags.flag("--json") {
        print_json(&payload)
    } else {
        Ok(CliAction::Print {
            stdout: format!(
                "evidence {} ({}, {} base64 bytes, {})",
                payload.evidence.id,
                payload.mime_type,
                payload.bytes_base64.len(),
                payload.deep_link
            ),
            json: false,
        })
    }
}

fn dispatch_ask(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(
        args,
        &[
            "--agent-id",
            "--question",
            "--max-snippets",
            "--from",
            "--to",
            "--source",
            "--app",
            "--project",
            "--limit",
        ],
        &["--include-screenshots", "--json"],
    )?;
    let request = AskRequest {
        question: flags.required("--question")?.to_owned(),
        max_snippets: flags.value("--max-snippets").map(parse_usize).transpose()?,
        include_screenshots: flags.flag("--include-screenshots"),
        search: SearchQuery {
            text: None,
            from: flags.value("--from").map(parse_time).transpose()?,
            to: flags.value("--to").map(parse_time).transpose()?,
            source: flags.value("--source").map(parse_source).transpose()?,
            app: flags.value("--app").map(str::to_owned),
            project: flags.value("--project").map(str::to_owned),
            limit: flags.value("--limit").map(parse_usize).transpose()?,
        },
    };
    let principal = cli_principal(flags.required("--agent-id")?);
    let result = app.ask_ai(&principal, request)?;
    if flags.flag("--json") {
        print_json(&result)
    } else {
        let mut lines = vec![format!("status: {:?}", result.status)];
        if let Some(answer) = result.answer.as_deref() {
            lines.push(answer.to_owned());
        }
        if let Some(code) = result.error_code.as_deref() {
            lines.push(format!("error: {code}"));
        }
        lines.push(format!("local results: {}", result.local_results.len()));
        for citation in &result.citations {
            lines.push(format!(
                "citation: {} ({})",
                citation.evidence_id, citation.deep_link
            ));
        }
        Ok(CliAction::Print {
            stdout: lines.join("\n"),
            json: false,
        })
    }
}

fn dispatch_preview_restore(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(
        args,
        &["--agent-id", "--observation-id"],
        &["--overwrite", "--json"],
    )?;
    let request = PreviewRestoreRequest {
        observation_ids: flags.many("--observation-id"),
        overwrite: flags.flag("--overwrite"),
    };
    let principal = cli_principal(flags.required("--agent-id")?);
    let preview = app.preview_restore(&principal, request)?;
    if flags.flag("--json") {
        print_json(&preview)
    } else {
        let mut lines = vec![format!(
            "restore plan {} ({} items, overwrite={})",
            preview.plan.id,
            preview.plan.items.len(),
            preview.overwrite
        )];
        for item in &preview.plan.items {
            lines.push(format!(
                "- {} {} [{:?}]: {}",
                item.id, item.title, item.disposition, item.proposed_action
            ));
        }
        Ok(CliAction::Print {
            stdout: lines.join("\n"),
            json: false,
        })
    }
}

fn dispatch_confirm_restore(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(
        args,
        &["--agent-id", "--plan-id", "--approved-item-id"],
        &["--second-confirmation", "--json"],
    )?;
    let request = ConfirmRestoreRequest {
        plan_id: flags.required("--plan-id")?.to_owned(),
        approved_item_ids: flags.many("--approved-item-id"),
        second_confirmation: flags.flag("--second-confirmation"),
    };
    let principal = cli_principal(flags.required("--agent-id")?);
    let result = app.confirm_restore(&principal, request)?;
    if flags.flag("--json") {
        print_json(&result)
    } else {
        let mut lines = vec![format!("restore plan {} completed", result.plan_id)];
        for item in &result.items {
            lines.push(format!(
                "- {} {:?}: {} (verified={})",
                item.item_id, item.status, item.message, item.verified
            ));
        }
        Ok(CliAction::Print {
            stdout: lines.join("\n"),
            json: false,
        })
    }
}

fn dispatch_delete(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(
        args,
        &[
            "--agent-id",
            "--from",
            "--to",
            "--app",
            "--website",
            "--device-id",
        ],
        &["--confirm", "--second-confirmation", "--json"],
    )?;
    let request = DeleteHistoryRequest {
        filter: DeleteFilter {
            from: flags.value("--from").map(parse_time).transpose()?,
            to: flags.value("--to").map(parse_time).transpose()?,
            app: flags.value("--app").map(str::to_owned),
            website: flags.value("--website").map(str::to_owned),
            device_id: flags.value("--device-id").map(str::to_owned),
        },
        confirm: flags.flag("--confirm"),
        second_confirmation: flags.flag("--second-confirmation"),
    };
    let principal = cli_principal(flags.required("--agent-id")?);
    let report = app.delete_history(&principal, request)?;
    if flags.flag("--json") {
        print_json(&report)
    } else {
        Ok(CliAction::Print {
            stdout: format!(
                "deleted {} observations, {} snapshots, {} visual evidence, {} gaps, {} derived items",
                report.observations,
                report.snapshots,
                report.visual_evidence,
                report.gaps,
                report.derived_items
            ),
            json: false,
        })
    }
}

fn dispatch_grant(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(
        args,
        &[
            "--agent-id",
            "--caller-id",
            "--permission",
            "--source",
            "--project",
            "--expires-at",
        ],
        &["--bootstrap-admin", "--json"],
    )?;
    let target_id = flags.required("--agent-id")?.to_owned();
    let mut permissions = PermissionSet::new();
    for value in split_many(flags.many("--permission")) {
        permissions.insert(parse_permission(&value)?);
    }
    if permissions.is_empty() {
        permissions.insert(PermissionScope::SearchMetadata);
    }
    let mut source_filter = Vec::new();
    for value in split_many(flags.many("--source")) {
        let source = parse_source(&value)?;
        if !source_filter.contains(&source) {
            source_filter.push(source);
        }
    }
    let project_filter = split_many(flags.many("--project"));
    let expires_at = flags.value("--expires-at").map(parse_time).transpose()?;
    let grant = AgentGrant {
        principal_id: target_id,
        permissions,
        source_filter,
        project_filter,
        revoked: false,
        expires_at,
    };
    let stored = if flags.flag("--bootstrap-admin") {
        if !grant.permissions.contains(&PermissionScope::Manage) {
            return Err(ServiceError::InvalidInput(
                "--bootstrap-admin requires the manage permission".to_owned(),
            ));
        }
        app.bootstrap_grant(grant)?
    } else {
        let caller_id = flags.value("--caller-id").unwrap_or("local-admin");
        let caller = cli_principal(caller_id);
        app.set_grant(&caller, grant)?
    };
    if flags.flag("--json") {
        print_json(&stored)
    } else {
        Ok(CliAction::Print {
            stdout: format!(
                "grant {} permissions={}",
                stored.principal_id,
                stored.permissions.len()
            ),
            json: false,
        })
    }
}

fn dispatch_revoke(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(args, &["--agent-id", "--caller-id"], &["--json"])?;
    let target_id = flags.required("--agent-id")?;
    let caller_id = flags.value("--caller-id").unwrap_or("local-admin");
    let report = app.revoke_agent(&cli_principal(caller_id), target_id)?;
    if flags.flag("--json") {
        print_json(&report)
    } else {
        Ok(CliAction::Print {
            stdout: format!(
                "revoked {} (cancelled_tasks={})",
                report.principal_id, report.cancelled_tasks
            ),
            json: false,
        })
    }
}

fn dispatch_audit(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(args, &["--caller-id"], &["--json"])?;
    let caller_id = flags.value("--caller-id").unwrap_or("local-admin");
    let events = app.audit_events(&cli_principal(caller_id))?;
    if flags.flag("--json") {
        print_json(&events)
    } else {
        let lines = events
            .iter()
            .map(|event| {
                format!(
                    "- {} {} {:?} {:?} {:?}",
                    event.id, event.at, event.principal_id, event.action, event.outcome
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok(CliAction::Print {
            stdout: if lines.is_empty() {
                "no audit events".to_owned()
            } else {
                lines
            },
            json: false,
        })
    }
}

fn dispatch_list_grants(app: &ApplicationService, args: &[String]) -> ServiceResult<CliAction> {
    let flags = parse_flags(args, &["--caller-id"], &["--json"])?;
    let caller_id = flags.value("--caller-id").unwrap_or("local-admin");
    let grants = app.list_grants(&cli_principal(caller_id))?;
    if flags.flag("--json") {
        print_json(&grants)
    } else {
        let lines = grants
            .iter()
            .map(|grant| {
                format!(
                    "- {} permissions={} revoked={}",
                    grant.principal_id,
                    grant.permissions.len(),
                    grant.revoked
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok(CliAction::Print {
            stdout: if lines.is_empty() {
                "no grants".to_owned()
            } else {
                lines
            },
            json: false,
        })
    }
}

fn cli_principal(id: &str) -> Principal {
    Principal {
        id: id.to_owned(),
        kind: PrincipalKind::Cli,
        display_name: None,
    }
}

fn parse_time(value: &str) -> ServiceResult<Timestamp> {
    DateTime::parse_from_rfc3339(value)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|_| ServiceError::InvalidInput(format!("invalid RFC3339 timestamp `{value}`")))
}

fn parse_source(value: &str) -> ServiceResult<SourceKind> {
    let normalized = value.trim().to_ascii_lowercase();
    serde_json::from_value::<SourceKind>(Value::String(normalized))
        .map_err(|_| ServiceError::InvalidInput(format!("unknown source `{value}`")))
}

fn parse_usize(value: &str) -> ServiceResult<usize> {
    value.parse::<usize>().map_err(|_| {
        ServiceError::InvalidInput(format!("expected a non-negative integer, got `{value}`"))
    })
}

fn split_many(values: Vec<String>) -> Vec<String> {
    values
        .into_iter()
        .flat_map(|value| {
            value
                .split(',')
                .map(str::trim)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|value| !value.is_empty())
        .collect()
}

fn print_json<T: serde::Serialize>(value: &T) -> ServiceResult<CliAction> {
    Ok(CliAction::Print {
        stdout: serde_json::to_string(value)?,
        json: true,
    })
}

fn format_search(result: &SearchResult) -> String {
    let mut lines = vec![format!(
        "{} observations, {} visual evidence",
        result.observations.len(),
        result.visual_evidence.len()
    )];
    for hit in &result.observations {
        lines.push(format!(
            "- {} {} ({}, observed {})",
            hit.observation.id,
            hit.observation.title.as_deref().unwrap_or("<untitled>"),
            hit.observation.source.kind,
            hit.observation.observed_at
        ));
    }
    for hit in &result.visual_evidence {
        lines.push(format!(
            "- {} visual evidence ({}, captured {})",
            hit.evidence.id, hit.evidence.mime_type, hit.evidence.captured_at
        ));
    }
    lines.join("\n")
}

fn usage() -> &'static str {
    "thendock-mcp [--scene FILE] [--grant-file FILE] [--audit-file FILE] <command>\n\
\n\
Commands:\n\
  serve --agent-id ID [--allow-tool-agent-id]\n\
  search --agent-id ID [--query TEXT] [--from TIME] [--to TIME] [--source KIND] [--app NAME] [--project NAME] [--limit N] [--json]\n\
  context --agent-id ID --at TIME [--device-id ID] [--source KIND] [--json]\n\
  gaps --agent-id ID --from TIME --to TIME [--json]\n\
  evidence --agent-id ID --evidence-id ID [--json]\n\
  preview-restore --agent-id ID --observation-id ID... [--overwrite] [--json]\n\
  confirm-restore --agent-id ID --plan-id ID --approved-item-id ID... [--second-confirmation] [--json]\n\
  delete-history --agent-id ID [--from TIME] [--to TIME] [--app NAME] [--website NAME] [--device-id ID] --confirm --second-confirmation [--json]\n\
  ask --agent-id ID --question TEXT [--max-snippets N] [--include-screenshots] [--json]\n\
  grant --bootstrap-admin --agent-id ID --permission manage,... [--source KIND] [--project NAME] [--json]\n\
  grant --caller-id ADMIN --agent-id ID [--permission ...] [--expires-at TIME] [--grant-file FILE] [--json]\n\
  revoke --caller-id ADMIN --agent-id ID [--json]\n\
  audit --caller-id ADMIN [--json]\n\
  list-grants --caller-id ADMIN [--json]\n\
\n\
Global options:\n\
  --scene FILE         load synthetic SyntheticScene JSON into the built-in memory store\n\
  --grant-file FILE    persist per-agent grants as JSON\n\
  --audit-file FILE    append metadata-only audit events as JSONL\n\
  --ai-command EXE     explicit ask-only provider process (JSON stdin/stdout)\n\
  --ai-arg VALUE       argument passed to --ai-command (repeatable)\n\
  --json               machine-readable single JSON document on stdout\n"
}
