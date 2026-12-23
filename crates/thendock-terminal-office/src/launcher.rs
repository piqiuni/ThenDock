use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

use thiserror::Error;

/// Explicit program plus argv array. No shell command string is accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRequest {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

impl LaunchRequest {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
        }
    }

    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchOutcome {
    pub pid: Option<u32>,
    pub process_creation_time_100ns: Option<u64>,
}

#[derive(Debug, Error)]
pub enum LaunchError {
    #[error("failed to start {program}: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("launch rejected: {0}")]
    Rejected(String),
}

pub trait ProcessLauncher: Send + Sync {
    fn launch(&self, request: &LaunchRequest) -> Result<LaunchOutcome, LaunchError>;
}

/// Real launcher backed by `std::process::Command` with direct argv passing.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemProcessLauncher;

impl ProcessLauncher for SystemProcessLauncher {
    fn launch(&self, request: &LaunchRequest) -> Result<LaunchOutcome, LaunchError> {
        let child = Command::new(&request.program)
            .args(&request.args)
            .spawn()
            .map_err(|source| LaunchError::Spawn {
                program: request.program.display().to_string(),
                source,
            })?;
        Ok(LaunchOutcome {
            pid: Some(child.id()),
            process_creation_time_100ns: process_creation_time(&child),
        })
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn system_launcher_captures_process_creation_time_with_the_pid() {
        let outcome = SystemProcessLauncher
            .launch(
                &LaunchRequest::new(PathBuf::from(r"C:\Windows\System32\cmd.exe"))
                    .args(["/C", "exit", "0"]),
            )
            .expect("launch synthetic system process");
        assert!(outcome.pid.is_some_and(|pid| pid > 0));
        assert!(outcome
            .process_creation_time_100ns
            .is_some_and(|creation| creation > 0));
    }
}

fn process_creation_time(child: &std::process::Child) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetProcessTimes;

        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let captured = unsafe {
            GetProcessTimes(
                child.as_raw_handle(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        if captured == 0 {
            return None;
        }
        Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
    }
    #[cfg(not(windows))]
    {
        let _ = child;
        None
    }
}
