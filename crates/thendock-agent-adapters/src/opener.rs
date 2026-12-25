use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::Duration;

use thendock_core::{CoreError, CoreResult};

use crate::{AgentSession, AgentSessionOpener, AgentSource, SessionOpenRequest, SessionOpenResult};

pub const CODEX_EXECUTABLE_ENV: &str = "THENDOCK_CODEX_EXECUTABLE";
pub const CLAUDE_EXECUTABLE_ENV: &str = "THENDOCK_CLAUDE_EXECUTABLE";
pub const OPENCODE_EXECUTABLE_ENV: &str = "THENDOCK_OPENCODE_EXECUTABLE";

const STARTUP_OBSERVATION: Duration = Duration::from_secs(1);

#[cfg(windows)]
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSessionTerminalMode {
    InheritInteractive,
    NewConsole,
}

#[derive(Clone, PartialEq, Eq)]
pub struct AgentSessionLaunchCommand {
    program: PathBuf,
    args: Vec<String>,
}

impl AgentSessionLaunchCommand {
    fn new(program: PathBuf, args: Vec<String>) -> Self {
        Self { program, args }
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn args(&self) -> &[String] {
        &self.args
    }

    pub const fn terminal_mode(&self) -> AgentSessionTerminalMode {
        #[cfg(windows)]
        {
            AgentSessionTerminalMode::NewConsole
        }
        #[cfg(not(windows))]
        {
            AgentSessionTerminalMode::InheritInteractive
        }
    }
}

impl fmt::Debug for AgentSessionLaunchCommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentSessionLaunchCommand")
            .field("program", &self.program)
            .field("args", &self.args)
            .finish()
    }
}

pub trait AgentSessionCommandLauncher: Send + Sync {
    /// Returns success only after the interactive child is observed still
    /// running beyond its startup-failure window.
    fn launch(&self, command: &AgentSessionLaunchCommand) -> CoreResult<()>;
}

#[derive(Debug, Clone, Copy)]
pub struct SystemAgentSessionCommandLauncher {
    startup_observation: Duration,
}

impl Default for SystemAgentSessionCommandLauncher {
    fn default() -> Self {
        Self {
            startup_observation: STARTUP_OBSERVATION,
        }
    }
}

impl AgentSessionCommandLauncher for SystemAgentSessionCommandLauncher {
    fn launch(&self, command: &AgentSessionLaunchCommand) -> CoreResult<()> {
        let mut process = Command::new(&command.program);
        process.args(&command.args);
        match command.terminal_mode() {
            AgentSessionTerminalMode::NewConsole => {
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;

                    // Leave stdio at the default so Windows initializes it to
                    // the new console's TTY handles rather than parent pipes or NUL.
                    process.creation_flags(CREATE_NEW_CONSOLE);
                }
                #[cfg(not(windows))]
                {
                    return Err(CoreError::Unavailable(
                        "new_console_not_supported_on_this_platform".into(),
                    ));
                }
            }
            AgentSessionTerminalMode::InheritInteractive => {}
        }
        let mut child = process.spawn().map_err(|error| {
            CoreError::Unavailable(format!(
                "interactive_agent_terminal_unavailable:{}",
                error.kind()
            ))
        })?;
        observe_startup(&mut child, self.startup_observation)?;
        release_running_child(child);
        Ok(())
    }
}

trait StartupProcess {
    fn poll_exit_code(&mut self) -> std::io::Result<Option<i32>>;
}

impl StartupProcess for Child {
    fn poll_exit_code(&mut self) -> std::io::Result<Option<i32>> {
        self.try_wait()
            .map(|status| status.map(|status| status.code().unwrap_or(-1)))
    }
}

fn observe_startup(process: &mut impl StartupProcess, observation: Duration) -> CoreResult<()> {
    if !observation.is_zero() {
        std::thread::sleep(observation);
    }
    match process.poll_exit_code()? {
        None => Ok(()),
        Some(code) => Err(CoreError::Unavailable(format!(
            "agent_session_exited_before_ready:code={code}"
        ))),
    }
}

fn release_running_child(child: Child) {
    #[cfg(not(windows))]
    {
        std::thread::spawn(move || {
            let mut child = child;
            let _ = child.wait();
        });
    }
    #[cfg(windows)]
    {
        drop(child);
    }
}

/// Launches only the vendor's existing-session resume command for a configured
/// native executable. It accepts no prompt, tool, branch, URI, or shell text.
pub struct SupportedAgentSessionOpener {
    codex: Option<PathBuf>,
    claude_code: Option<PathBuf>,
    opencode: Option<PathBuf>,
    launcher: Arc<dyn AgentSessionCommandLauncher>,
}

impl SupportedAgentSessionOpener {
    pub fn new(launcher: Arc<dyn AgentSessionCommandLauncher>) -> Self {
        Self {
            codex: None,
            claude_code: None,
            opencode: None,
            launcher,
        }
    }

    pub fn from_env() -> Self {
        Self::new(Arc::new(SystemAgentSessionCommandLauncher::default()))
            .with_program(
                AgentSource::Codex,
                executable_from_env(CODEX_EXECUTABLE_ENV),
            )
            .with_program(
                AgentSource::ClaudeCode,
                executable_from_env(CLAUDE_EXECUTABLE_ENV),
            )
            .with_program(
                AgentSource::OpenCode,
                executable_from_env(OPENCODE_EXECUTABLE_ENV),
            )
    }

    pub fn with_program(
        mut self,
        source: AgentSource,
        program: Option<impl Into<PathBuf>>,
    ) -> Self {
        let program = program.map(Into::into);
        match source {
            AgentSource::Codex => self.codex = program,
            AgentSource::ClaudeCode => self.claude_code = program,
            AgentSource::OpenCode => self.opencode = program,
            AgentSource::Cursor
            | AgentSource::ChatGptWeb
            | AgentSource::Antigravity
            | AgentSource::CherryStudio => {}
        }
        self
    }

    fn program(&self, source: AgentSource) -> Option<&Path> {
        match source {
            AgentSource::Codex => self.codex.as_deref(),
            AgentSource::ClaudeCode => self.claude_code.as_deref(),
            AgentSource::OpenCode => self.opencode.as_deref(),
            AgentSource::Cursor
            | AgentSource::ChatGptWeb
            | AgentSource::Antigravity
            | AgentSource::CherryStudio => None,
        }
    }

    fn command(&self, source: AgentSource, session_id: &str) -> Option<AgentSessionLaunchCommand> {
        let program = self.program(source)?;
        if !program.is_absolute() || !program.is_file() || !valid_session_id(session_id) {
            return None;
        }
        let args = match source {
            AgentSource::Codex => vec!["resume".to_owned(), session_id.to_owned()],
            AgentSource::ClaudeCode => vec!["--resume".to_owned(), session_id.to_owned()],
            AgentSource::OpenCode => vec!["--session".to_owned(), session_id.to_owned()],
            AgentSource::Cursor
            | AgentSource::ChatGptWeb
            | AgentSource::Antigravity
            | AgentSource::CherryStudio => return None,
        };
        Some(AgentSessionLaunchCommand::new(program.to_path_buf(), args))
    }
}

impl fmt::Debug for SupportedAgentSessionOpener {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SupportedAgentSessionOpener")
            .field("codex_configured", &self.codex.is_some())
            .field("claude_code_configured", &self.claude_code.is_some())
            .field("opencode_configured", &self.opencode.is_some())
            .finish_non_exhaustive()
    }
}

impl AgentSessionOpener for SupportedAgentSessionOpener {
    fn supports(&self, source: AgentSource, session: &AgentSession) -> bool {
        session.source == source
            && session
                .app_version
                .as_deref()
                .is_some_and(|version| !version.trim().is_empty())
            && self.command(source, &session.id).is_some()
    }

    fn open(&self, request: &SessionOpenRequest) -> SessionOpenResult {
        let Some(command) = self.command(request.source, &request.session_id) else {
            return SessionOpenResult::Unsupported;
        };
        match self.launcher.launch(&command) {
            Ok(()) => SessionOpenResult::Opened,
            Err(_) => SessionOpenResult::Failed,
        }
    }
}

fn executable_from_env(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn valid_session_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value.trim() == value
        && !value.starts_with('-')
        && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tempfile::tempdir;

    use super::*;

    #[derive(Default)]
    struct RecordingLauncher {
        commands: Mutex<Vec<AgentSessionLaunchCommand>>,
        fail: bool,
    }

    impl AgentSessionCommandLauncher for RecordingLauncher {
        fn launch(&self, command: &AgentSessionLaunchCommand) -> CoreResult<()> {
            self.commands.lock().unwrap().push(command.clone());
            if self.fail {
                Err(CoreError::Unavailable("synthetic_launch_failure".into()))
            } else {
                Ok(())
            }
        }
    }

    struct FakeStartupProcess {
        exit_code: Option<i32>,
    }

    impl StartupProcess for FakeStartupProcess {
        fn poll_exit_code(&mut self) -> std::io::Result<Option<i32>> {
            Ok(self.exit_code)
        }
    }

    fn session(source: AgentSource, id: &str, version: Option<&str>) -> AgentSession {
        AgentSession {
            id: id.into(),
            source,
            title: None,
            project: None,
            cwd: None,
            uri: None,
            started_at: None,
            updated_at: None,
            app_version: version.map(str::to_owned),
            messages: Vec::new(),
            tool_events: Vec::new(),
            task_progress: Vec::new(),
            files: Vec::new(),
            git_evidence: Vec::new(),
        }
    }

    fn request(source: AgentSource, id: &str) -> SessionOpenRequest {
        SessionOpenRequest {
            source,
            session_id: id.into(),
            uri: None,
        }
    }

    #[test]
    fn launches_only_the_official_resume_argv_for_supported_sources() {
        let temp = tempdir().unwrap();
        let codex = temp.path().join("codex.exe");
        let claude = temp.path().join("claude.exe");
        std::fs::write(&codex, b"synthetic").unwrap();
        std::fs::write(&claude, b"synthetic").unwrap();
        let launcher = Arc::new(RecordingLauncher::default());
        let opener = SupportedAgentSessionOpener::new(launcher.clone())
            .with_program(AgentSource::Codex, Some(&codex))
            .with_program(AgentSource::ClaudeCode, Some(&claude));

        let codex_session = session(
            AgentSource::Codex,
            "codex-synthetic-1",
            Some("1.0-synthetic"),
        );
        let claude_session = session(
            AgentSource::ClaudeCode,
            "claude-synthetic-1",
            Some("2.0-synthetic"),
        );
        assert!(opener.supports(AgentSource::Codex, &codex_session));
        assert!(opener.supports(AgentSource::ClaudeCode, &claude_session));
        assert_eq!(
            opener.open(&request(AgentSource::Codex, &codex_session.id)),
            SessionOpenResult::Opened
        );
        assert_eq!(
            opener.open(&request(AgentSource::ClaudeCode, &claude_session.id)),
            SessionOpenResult::Opened
        );
        let commands = launcher.commands.lock().unwrap();
        let expected_mode = if cfg!(windows) {
            AgentSessionTerminalMode::NewConsole
        } else {
            AgentSessionTerminalMode::InheritInteractive
        };
        assert_eq!(commands[0].terminal_mode(), expected_mode);
        assert_eq!(commands[1].terminal_mode(), expected_mode);
        assert_eq!(
            *commands,
            vec![
                AgentSessionLaunchCommand::new(
                    codex,
                    vec!["resume".into(), "codex-synthetic-1".into()]
                ),
                AgentSessionLaunchCommand::new(
                    claude,
                    vec!["--resume".into(), "claude-synthetic-1".into()]
                )
            ]
        );
    }

    #[test]
    fn rejects_unknown_versions_view_only_sources_missing_programs_and_option_ids() {
        let temp = tempdir().unwrap();
        let codex = temp.path().join("codex.exe");
        std::fs::write(&codex, b"synthetic").unwrap();
        let launcher = Arc::new(RecordingLauncher::default());
        let opener = SupportedAgentSessionOpener::new(launcher.clone())
            .with_program(AgentSource::Codex, Some(&codex));

        assert!(!opener.supports(
            AgentSource::Codex,
            &session(AgentSource::Codex, "codex-no-version", None)
        ));
        assert!(!opener.supports(
            AgentSource::ClaudeCode,
            &session(
                AgentSource::ClaudeCode,
                "claude-not-configured",
                Some("2.0")
            )
        ));
        for source in [
            AgentSource::Cursor,
            AgentSource::ChatGptWeb,
            AgentSource::Antigravity,
            AgentSource::CherryStudio,
        ] {
            assert!(!opener.supports(source, &session(source, "view-only-id", Some("synthetic"))));
            assert_eq!(
                opener.open(&request(source, "view-only-id")),
                SessionOpenResult::Unsupported
            );
        }
        let opencode = temp.path().join("opencode.exe");
        std::fs::write(&opencode, b"synthetic").unwrap();
        let opencode_opener = SupportedAgentSessionOpener::new(launcher.clone())
            .with_program(AgentSource::OpenCode, Some(&opencode));
        let oc_session = session(AgentSource::OpenCode, "oc-synthetic-1", Some("1.0"));
        assert!(opencode_opener.supports(AgentSource::OpenCode, &oc_session));
        assert_eq!(
            opencode_opener.open(&request(AgentSource::OpenCode, &oc_session.id)),
            SessionOpenResult::Opened
        );
        assert_eq!(
            launcher.commands.lock().unwrap().last().unwrap(),
            &AgentSessionLaunchCommand::new(
                opencode,
                vec!["--session".into(), "oc-synthetic-1".into()]
            )
        );
        launcher.commands.lock().unwrap().clear();
        for invalid in ["", "--last", "line\nbreak", " surrounding "] {
            assert_eq!(
                opener.open(&request(AgentSource::Codex, invalid)),
                SessionOpenResult::Unsupported
            );
        }
        assert!(launcher.commands.lock().unwrap().is_empty());
    }

    #[test]
    fn launch_and_terminal_failures_are_reported_without_claiming_success() {
        let temp = tempdir().unwrap();
        let codex = temp.path().join("codex.exe");
        std::fs::write(&codex, b"synthetic").unwrap();
        let launcher = Arc::new(RecordingLauncher {
            fail: true,
            ..Default::default()
        });
        let opener = SupportedAgentSessionOpener::new(launcher.clone())
            .with_program(AgentSource::Codex, Some(&codex));
        assert_eq!(
            opener.open(&request(AgentSource::Codex, "codex-synthetic-1")),
            SessionOpenResult::Failed
        );
        assert_eq!(launcher.commands.lock().unwrap().len(), 1);

        let missing = temp.path().join("missing-terminal-program.exe");
        let system = SystemAgentSessionCommandLauncher {
            startup_observation: Duration::ZERO,
        };
        let error = system
            .launch(&AgentSessionLaunchCommand::new(
                missing,
                vec!["resume".into(), "codex-synthetic-1".into()],
            ))
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("interactive_agent_terminal_unavailable"));
    }

    #[test]
    fn startup_verification_accepts_running_and_rejects_fast_exit() {
        let mut running = FakeStartupProcess { exit_code: None };
        assert!(observe_startup(&mut running, Duration::ZERO).is_ok());

        let mut exited = FakeStartupProcess { exit_code: Some(1) };
        let error = observe_startup(&mut exited, Duration::ZERO).unwrap_err();
        assert!(error
            .to_string()
            .contains("agent_session_exited_before_ready:code=1"));
    }
}
