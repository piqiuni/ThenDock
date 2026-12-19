mod render;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context as _, Result};
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand};
use thendock_core::{
    ContextQuery, ContextStore, DeleteFilter, SearchQuery, SourceKind, SyntheticScene, TimeRange,
};
use thendock_store::SqliteContextStore;

const DEFAULT_STORE: &str = "data/thendock-context.sqlite3";

#[derive(Debug, Parser)]
#[command(
    name = "thendock",
    version,
    about = "Offline local work-context store and query CLI"
)]
struct Cli {
    /// SQLite store path. Defaults to a workspace-local synthetic/dev path.
    #[arg(
        long,
        global = true,
        env = "THENDOCK_STORE",
        default_value = DEFAULT_STORE
    )]
    store: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Import a SyntheticScene JSON file; duplicate ids are skipped.
    Import {
        scene: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Retrieve latest evidence at or before a UTC timestamp.
    Context {
        #[arg(long, value_parser = parse_timestamp)]
        at: DateTime<Utc>,
        #[arg(long)]
        device: Option<String>,
        #[arg(long, value_parser = parse_source_kind)]
        source: Option<SourceKind>,
        #[arg(long)]
        json: bool,
    },
    /// Search normalized text and metadata filters.
    Search {
        query: Option<String>,
        #[arg(long, value_parser = parse_timestamp)]
        from: Option<DateTime<Utc>>,
        #[arg(long, value_parser = parse_timestamp)]
        to: Option<DateTime<Utc>>,
        #[arg(long, value_parser = parse_source_kind)]
        source: Option<SourceKind>,
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        json: bool,
    },
    /// List gaps overlapping an inclusive time range.
    Gaps {
        #[arg(long, required = true, value_parser = parse_timestamp)]
        from: DateTime<Utc>,
        #[arg(long, required = true, value_parser = parse_timestamp)]
        to: DateTime<Utc>,
        #[arg(long)]
        json: bool,
    },
    /// Show record counts.
    Stats {
        #[arg(long)]
        json: bool,
    },
    /// Delete matching records after explicit confirmation.
    Delete {
        #[arg(long, value_parser = parse_timestamp)]
        from: Option<DateTime<Utc>>,
        #[arg(long, value_parser = parse_timestamp)]
        to: Option<DateTime<Utc>>,
        #[arg(long)]
        app: Option<String>,
        #[arg(long = "site", alias = "website")]
        site: Option<String>,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        confirm: bool,
        #[arg(long)]
        json: bool,
    },
}

fn parse_timestamp(value: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .map_err(|error| format!("invalid RFC3339 timestamp: {error}"))
}

fn parse_source_kind(value: &str) -> Result<SourceKind, String> {
    let normalized = value.trim().to_ascii_lowercase().replace('-', "_");
    serde_json::from_value(serde_json::Value::String(normalized))
        .map_err(|_| format!("unknown source kind: {value}"))
}

fn main() -> Result<()> {
    run(Cli::parse())
}

fn run(cli: Cli) -> Result<()> {
    if matches!(cli.command, Command::Delete { confirm: false, .. }) {
        bail!("delete requires explicit --confirm; no records were removed");
    }
    let store = SqliteContextStore::open(&cli.store)
        .with_context(|| format!("failed to open local store {}", cli.store.display()))?;

    match cli.command {
        Command::Import { scene, json } => {
            let scene = read_scene(&scene)?;
            let report = store.import_scene(&scene)?;
            if json {
                print_json(&report)?;
            } else {
                render::import_report(&report);
            }
        }
        Command::Context {
            at,
            device,
            source,
            json,
        } => {
            let result = store.query_context(&ContextQuery {
                at,
                device_id: device,
                source,
            })?;
            if json {
                print_json(&result)?;
            } else {
                render::context(&result);
            }
        }
        Command::Search {
            query,
            from,
            to,
            source,
            app,
            project,
            limit,
            json,
        } => {
            let result = store.search(&SearchQuery {
                text: query,
                from,
                to,
                source,
                app,
                project,
                limit,
            })?;
            if json {
                print_json(&result)?;
            } else {
                render::search(&result);
            }
        }
        Command::Gaps { from, to, json } => {
            let gaps = store.list_gaps(&TimeRange { from, to })?;
            if json {
                print_json(&gaps)?;
            } else {
                render::gaps(&gaps, from, to);
            }
        }
        Command::Stats { json } => {
            let stats = store.stats()?;
            if json {
                print_json(&stats)?;
            } else {
                render::stats(&stats);
            }
        }
        Command::Delete {
            from,
            to,
            app,
            site,
            device,
            confirm: _,
            json,
        } => {
            let report = store.delete(&DeleteFilter {
                from,
                to,
                app,
                website: site,
                device_id: device,
            })?;
            if json {
                print_json(&report)?;
            } else {
                render::delete(&report);
            }
        }
    }
    Ok(())
}

fn read_scene(path: &Path) -> Result<SyntheticScene> {
    let contents = fs::read_to_string(path)
        .with_context(|| format!("failed to read scene {}", path.display()))?;
    serde_json::from_str(&contents)
        .with_context(|| format!("failed to parse SyntheticScene {}", path.display()))
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}
