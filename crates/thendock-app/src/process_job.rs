use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::process::Child;

use thendock_core::{CoreError, CoreResult};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

pub(crate) struct KillOnCloseJob(usize);

impl KillOnCloseJob {
    pub(crate) fn assign(child: &Child, code_prefix: &'static str) -> CoreResult<Self> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(CoreError::Unavailable(format!(
                "{code_prefix}_job_creation_failed"
            )));
        }
        let job = Self(handle as usize);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                job.handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            return Err(CoreError::Unavailable(format!(
                "{code_prefix}_job_configuration_failed"
            )));
        }
        let assigned =
            unsafe { AssignProcessToJobObject(job.handle(), child.as_raw_handle() as HANDLE) };
        if assigned == 0 {
            return Err(CoreError::Unavailable(format!(
                "{code_prefix}_job_assignment_failed"
            )));
        }
        Ok(job)
    }

    pub(crate) fn terminate(&self) {
        unsafe {
            TerminateJobObject(self.handle(), 1);
        }
    }

    fn handle(&self) -> HANDLE {
        self.0 as HANDLE
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_SYNCHRONIZE,
    };

    use super::*;

    struct SyntheticTree {
        parent: Child,
        job: Option<KillOnCloseJob>,
        descendant: HANDLE,
    }

    impl SyntheticTree {
        fn spawn(code_prefix: &'static str) -> Self {
            let script = concat!(
                "$null = [Console]::ReadLine();",
                "$child = Start-Process ",
                "-FilePath (Join-Path $env:SystemRoot 'System32\\ping.exe') ",
                "-ArgumentList @('-n','30','127.0.0.1') ",
                "-WindowStyle Hidden -PassThru;",
                "[Console]::Out.WriteLine($child.Id);",
                "[Console]::Out.Flush();",
                "Wait-Process -Id $child.Id -ErrorAction SilentlyContinue"
            );
            let mut parent = Command::new("powershell.exe")
                .args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    script,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .expect("spawn synthetic parent");
            let job = KillOnCloseJob::assign(&parent, code_prefix).expect("assign parent to job");

            let mut input = parent.stdin.take().expect("parent stdin");
            input.write_all(b"\n").expect("release parent");
            drop(input);
            let mut output = BufReader::new(parent.stdout.take().expect("parent stdout"));
            let mut line = String::new();
            output.read_line(&mut line).expect("read descendant pid");
            let descendant_pid = line.trim().parse::<u32>().expect("numeric descendant pid");
            let descendant = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, descendant_pid) };
            assert!(!descendant.is_null(), "open synthetic descendant");
            assert_ne!(
                unsafe { WaitForSingleObject(descendant, 0) },
                WAIT_OBJECT_0,
                "synthetic descendant exited before containment check"
            );
            Self {
                parent,
                job: Some(job),
                descendant,
            }
        }

        fn close_handle(&mut self) {
            self.job.take();
        }

        fn terminate_job(&self) {
            self.job.as_ref().expect("job still open").terminate();
        }

        fn descendant(&self) -> HANDLE {
            self.descendant
        }
    }

    impl Drop for SyntheticTree {
        fn drop(&mut self) {
            self.job.take();
            if !self.descendant.is_null() {
                unsafe {
                    WaitForSingleObject(self.descendant, 5_000);
                    CloseHandle(self.descendant);
                }
            }
            let _ = self.parent.kill();
            let _ = self.parent.wait();
        }
    }

    #[test]
    fn closing_one_job_kills_exactly_its_owned_descendant_tree() {
        let mut owned = SyntheticTree::spawn("owned");
        let unrelated = SyntheticTree::spawn("unrelated");

        owned.close_handle();
        assert_eq!(
            unsafe { WaitForSingleObject(owned.descendant(), 5_000) },
            WAIT_OBJECT_0,
            "closing the host job handle must terminate owned descendants"
        );
        assert_ne!(
            unsafe { WaitForSingleObject(unrelated.descendant(), 0) },
            WAIT_OBJECT_0,
            "an independent run-owned tree must remain alive"
        );

        unrelated.terminate_job();
        let started = std::time::Instant::now();
        assert_eq!(
            unsafe { WaitForSingleObject(unrelated.descendant(), 5_000) },
            WAIT_OBJECT_0,
            "explicit job termination must terminate the complete owned tree"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
