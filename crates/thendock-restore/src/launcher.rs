use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use thendock_core::{CoreError, CoreResult};

/// A process invocation expressed as an executable and argument vector.
///
/// Adapters never build shell command strings. Tests can inspect the exact
/// argument array without launching an application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub working_dir: Option<PathBuf>,
}

impl CommandSpec {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            working_dir: None,
        }
    }

    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn arg_pair(mut self, first: impl Into<OsString>, second: impl Into<OsString>) -> Self {
        self.args.push(first.into());
        self.args.push(second.into());
        self
    }

    pub fn working_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.working_dir = Some(path.into());
        self
    }

    /// Safe, display-only rendering. It is never passed to a shell.
    pub fn display_command(&self) -> String {
        let mut parts = vec![quote_display(&self.program.to_string_lossy())];
        parts.extend(
            self.args
                .iter()
                .map(|arg| quote_display(&arg.to_string_lossy())),
        );
        parts.join(" ")
    }
}

fn quote_display(value: &str) -> String {
    if value.is_empty()
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '"' | '\''))
    {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        value.to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchOutcome {
    pub started: bool,
    pub pid: Option<u32>,
    pub message: Option<String>,
}

impl LaunchOutcome {
    pub fn started(pid: Option<u32>) -> Self {
        Self {
            started: true,
            pid,
            message: None,
        }
    }

    pub fn not_started(message: impl Into<String>) -> Self {
        Self {
            started: false,
            pid: None,
            message: Some(message.into()),
        }
    }
}

pub trait ProcessLauncher: Send + Sync {
    fn launch(&self, spec: &CommandSpec) -> CoreResult<LaunchOutcome>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemProcessLauncher;

impl ProcessLauncher for SystemProcessLauncher {
    fn launch(&self, spec: &CommandSpec) -> CoreResult<LaunchOutcome> {
        if spec.program.as_os_str().is_empty() {
            return Err(CoreError::InvalidInput(
                "launch executable must not be empty".into(),
            ));
        }
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(working_dir) = &spec.working_dir {
            command.current_dir(working_dir);
        }
        let child = command.spawn().map_err(CoreError::Io)?;
        Ok(LaunchOutcome::started(Some(child.id())))
    }
}
