use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use thendock_core::{CoreError, CoreResult};

use crate::{AgentSession, AgentSessionOpener, AgentSource, SessionOpenRequest, SessionOpenResult};

pub const CODEX_EXECUTABLE_ENV: &str = "THENDOCK_CODEX_EXECUTABLE";
pub const CLAUDE_EXECUTABLE_ENV: &str = "THENDOCK_CLAUDE_EXECUTABLE";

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
    fn launch(&self, command: &AgentSessionLaunchCommand) -> CoreResult<()>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemAgentSessionCommandLauncher;

impl AgentSessionCommandLauncher for SystemAgentSessionCommandLauncher {
    fn launch(&self, command: &AgentSessionLaunchCommand) -> CoreResult<()> {
        Command::new(&command.program)
            .args(&command.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(CoreError::Io)
    }
}

/// Launches only the vendor's existing-session resume command for a configured
/// native executable. It accepts no prompt, tool, branch, URI, or shell text.
pub struct SupportedAgentSessionOpener {
    codex: Option<PathBuf>,
    claude_code: Option<PathBuf>,
    launcher: Arc<dyn AgentSessionCommandLauncher>,
}

impl SupportedAgentSessionOpener {
    pub fn new(launcher: Arc<dyn AgentSessionCommandLauncher>) -> Self {
        Self {
            codex: None,
            claude_code: None,
            launcher,
        }
    }

    pub fn from_env() -> Self {
        Self::new(Arc::new(SystemAgentSessionCommandLauncher))
            .with_program(
                AgentSource::Codex,
                executable_from_env(CODEX_EXECUTABLE_ENV),
            )
            .with_program(
                AgentSource::ClaudeCode,
                executable_from_env(CLAUDE_EXECUTABLE_ENV),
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
            AgentSource::Cursor | AgentSource::ChatGptWeb => {}
        }
        self
    }

    fn program(&self, source: AgentSource) -> Option<&Path> {
        match source {
            AgentSource::Codex => self.codex.as_deref(),
            AgentSource::ClaudeCode => self.claude_code.as_deref(),
            AgentSource::Cursor | AgentSource::ChatGptWeb => None,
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
            AgentSource::Cursor | AgentSource::ChatGptWeb => return None,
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
        assert_eq!(
            *launcher.commands.lock().unwrap(),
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
        for source in [AgentSource::Cursor, AgentSource::ChatGptWeb] {
            assert!(!opener.supports(source, &session(source, "view-only-id", Some("synthetic"))));
            assert_eq!(
                opener.open(&request(source, "view-only-id")),
                SessionOpenResult::Unsupported
            );
        }
        for invalid in ["", "--last", "line\nbreak", " surrounding "] {
            assert_eq!(
                opener.open(&request(AgentSource::Codex, invalid)),
                SessionOpenResult::Unsupported
            );
        }
        assert!(launcher.commands.lock().unwrap().is_empty());
    }

    #[test]
    fn launch_failure_is_reported_without_retrying_or_claiming_success() {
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
    }
}
