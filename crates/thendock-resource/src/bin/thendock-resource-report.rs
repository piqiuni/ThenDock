use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use thendock_resource::{
    build_report, render_markdown, BenchmarkDataset, ResourceBudgets, ResourcePolicy,
};

const USAGE: &str = "\
thendock-resource-report - evaluate synthetic or sanitized Windows Beta samples

USAGE:
  thendock-resource-report --input <dataset.json|-> [OPTIONS]

OPTIONS:
  -i, --input <path>       Benchmark dataset JSON; use - for stdin
  -p, --preset <name>      power-saver | balanced | full | custom
  -b, --budgets <path>     ResourceBudgets JSON for custom policy
  -o, --output <path>      Write JSON report; use - for stdout
      --markdown <path>    Write sanitized Markdown report; use - for stdout
      --fail-on-budget     Exit with code 3 when any budget check fails
  -h, --help               Print this help
  -V, --version            Print version

Default policy: balanced. Without output files, JSON is written to stdout.";

#[derive(Default)]
struct Cli {
    input: Option<String>,
    preset: Option<String>,
    budgets: Option<PathBuf>,
    output: Option<PathBuf>,
    markdown: Option<PathBuf>,
    fail_on_budget: bool,
    help: bool,
    version: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("error: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let cli = parse_args(env::args().skip(1).collect())?;
    if cli.help {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    if cli.version {
        println!("thendock-resource-report {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }
    let input = cli
        .input
        .as_deref()
        .ok_or_else(|| "missing --input".to_owned())?;
    if matches!(cli.output.as_deref(), Some(path) if path == Path::new("-"))
        && matches!(cli.markdown.as_deref(), Some(path) if path == Path::new("-"))
    {
        return Err("--output - and --markdown - cannot both use stdout".to_owned());
    }
    let policy = select_policy(cli.preset.as_deref(), cli.budgets.as_deref())?;
    let text = read_text(input)?;
    let dataset = BenchmarkDataset::from_json_str(&text).map_err(|error| error.to_string())?;
    let report = build_report(&dataset, &policy.budgets).map_err(|error| error.to_string())?;
    let mut json = serde_json::to_string_pretty(&report)
        .map_err(|error| format!("failed to serialize report: {error}"))?;
    json.push('\n');
    let markdown = render_markdown(&report);
    let stdout_json = match cli.output.as_deref() {
        Some(path) if path == Path::new("-") => true,
        Some(path) => {
            write_text(path, &json)?;
            false
        }
        None => cli.markdown.is_none(),
    };
    let stdout_markdown = match cli.markdown.as_deref() {
        Some(path) if path == Path::new("-") => true,
        Some(path) => {
            write_text(path, &markdown)?;
            false
        }
        None => false,
    };
    if stdout_json {
        print!("{json}");
    }
    if stdout_markdown {
        print!("{markdown}");
    }
    if cli.fail_on_budget && !report.passed {
        eprintln!("budget checks failed; report was still written");
        return Ok(ExitCode::from(3));
    }
    Ok(ExitCode::SUCCESS)
}

fn parse_args(args: Vec<String>) -> Result<Cli, String> {
    let mut cli = Cli::default();
    let mut index = 0;
    while index < args.len() {
        let raw = &args[index];
        let (flag, inline) = match raw.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (raw.as_str(), None),
        };
        let value = |index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline {
                return Ok(value.to_owned());
            }
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| format!("`{flag}` needs a value"))
        };
        match flag {
            "-i" | "--input" => cli.input = Some(value(&mut index)?),
            "-p" | "--preset" => cli.preset = Some(value(&mut index)?),
            "-b" | "--budgets" => cli.budgets = Some(PathBuf::from(value(&mut index)?)),
            "-o" | "--output" => cli.output = Some(PathBuf::from(value(&mut index)?)),
            "--markdown" => cli.markdown = Some(PathBuf::from(value(&mut index)?)),
            "--fail-on-budget" if inline.is_none() => cli.fail_on_budget = true,
            "-h" | "--help" if inline.is_none() => cli.help = true,
            "-V" | "--version" if inline.is_none() => cli.version = true,
            _ if !raw.starts_with('-') && cli.input.is_none() => cli.input = Some(raw.clone()),
            _ => return Err(format!("unknown option `{raw}`")),
        }
        index += 1;
    }
    Ok(cli)
}

fn select_policy(
    preset: Option<&str>,
    budgets_path: Option<&Path>,
) -> Result<ResourcePolicy, String> {
    if let Some(path) = budgets_path {
        if !matches!(preset, None | Some("custom")) {
            return Err("--budgets requires --preset custom (or omit --preset)".to_owned());
        }
        let text = read_text(&path.to_string_lossy())?;
        let budgets: ResourceBudgets = serde_json::from_str(&text)
            .map_err(|error| format!("invalid budgets JSON: {error}"))?;
        let policy = ResourcePolicy::custom(budgets);
        policy.validate().map_err(|error| error.to_string())?;
        return Ok(policy);
    }
    let policy = match preset.unwrap_or("balanced") {
        "power-saver" | "power_saver" | "powersaver" => ResourcePolicy::power_saver(),
        "balanced" => ResourcePolicy::balanced(),
        "full" => ResourcePolicy::full(),
        "custom" => return Err("--preset custom requires --budgets".to_owned()),
        other => return Err(format!("unknown preset `{other}`")),
    };
    policy.validate().map_err(|error| error.to_string())?;
    Ok(policy)
}

fn read_text(path: &str) -> Result<String, String> {
    if path == "-" {
        let mut text = String::new();
        io::stdin()
            .read_to_string(&mut text)
            .map_err(|error| format!("failed to read stdin: {error}"))?;
        return Ok(text);
    }
    fs::read_to_string(path).map_err(|error| format!("failed to read `{path}`: {error}"))
}

fn write_text(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("failed to create `{}`: {error}", parent.display()))?;
        }
    }
    fs::write(path, text).map_err(|error| format!("failed to write `{}`: {error}", path.display()))
}
