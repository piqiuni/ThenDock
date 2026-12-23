use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use thendock_core::{CoreError, CoreResult};
use thendock_ui::{
    UiPresentation, UiServer, UiServerConfig, UiServerError, UiService, UiSessionLaunch,
    UiSessionSecret, UiShellCommand,
};
use tokio::sync::{watch, Mutex};

#[cfg(windows)]
use crate::process_job::KillOnCloseJob;

const SESSION_STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) enum UiSessionOpen {
    Started,
    Focused,
}

pub(crate) trait UiChildHandle: Send {
    fn is_running(&mut self) -> bool;
    fn focus(&mut self) -> CoreResult<()>;
    fn supports_commands(&self) -> bool {
        false
    }
    fn send_command(&mut self, _command: &UiShellCommand) -> CoreResult<()> {
        Err(CoreError::Unavailable(
            "ui_child_commands_unavailable".into(),
        ))
    }
    fn terminate(&mut self);
}

pub(crate) trait UiChildLauncher: Send + Sync {
    fn launch(&self, session: &UiSessionLaunch) -> CoreResult<Box<dyn UiChildHandle>>;
}

pub(crate) trait UiServiceFactory: Send + Sync {
    fn create(&self) -> CoreResult<UiService>;
}

struct ActiveUiSession {
    child: Box<dyn UiChildHandle>,
    stop: watch::Sender<bool>,
    join: tokio::task::JoinHandle<Result<(), UiServerError>>,
}

pub(crate) struct OnDemandUiHost {
    bind: SocketAddr,
    factory: Arc<dyn UiServiceFactory>,
    launcher: Arc<dyn UiChildLauncher>,
    active: Mutex<Option<ActiveUiSession>>,
}

impl OnDemandUiHost {
    pub(crate) fn new(
        bind: SocketAddr,
        factory: Arc<dyn UiServiceFactory>,
        launcher: Arc<dyn UiChildLauncher>,
    ) -> Self {
        Self {
            bind,
            factory,
            launcher,
            active: Mutex::new(None),
        }
    }

    pub(crate) async fn open(&self) -> CoreResult<UiSessionOpen> {
        let mut active = self.active.lock().await;
        if let Some(session) = active.as_mut() {
            if !session.join.is_finished() && session.child.is_running() {
                if session.child.supports_commands() {
                    if session
                        .child
                        .send_command(&UiShellCommand::ShowMain { target: None })
                        .is_ok()
                    {
                        return Ok(UiSessionOpen::Focused);
                    }
                } else {
                    session.child.focus()?;
                    return Ok(UiSessionOpen::Focused);
                }
            }
            if let Some(expired) = active.take() {
                stop_session(expired).await;
            }
        }
        self.start_session(&mut active, UiPresentation::Main).await
    }

    pub(crate) async fn dispatch(&self, command: UiShellCommand) -> CoreResult<()> {
        let mut active = self.active.lock().await;
        if let Some(session) = active.as_mut() {
            if !session.join.is_finished() && session.child.is_running() {
                if !session.child.supports_commands() {
                    if matches!(&command, UiShellCommand::ShowMain { .. }) {
                        session.child.focus()?;
                        return Ok(());
                    }
                    return Err(CoreError::Unavailable(
                        "ui_child_commands_unavailable".into(),
                    ));
                }
                match session.child.send_command(&command) {
                    Ok(()) => return Ok(()),
                    Err(error) => {
                        if matches!(&command, UiShellCommand::ShowMain { .. }) {
                            session.child.focus()?;
                            return Ok(());
                        }
                        if let Some(expired) = active.take() {
                            stop_session(expired).await;
                        }
                        let _ = error;
                    }
                }
            } else if let Some(expired) = active.take() {
                stop_session(expired).await;
            }
        }

        let presentation = match command {
            UiShellCommand::OpenQuickSearch | UiShellCommand::FocusQuickSearch => {
                UiPresentation::QuickSearch
            }
            UiShellCommand::ShowMain { .. } => UiPresentation::Main,
            UiShellCommand::CloseQuickSearch => return Ok(()),
        };
        self.start_session(&mut active, presentation).await?;
        Ok(())
    }

    async fn start_session(
        &self,
        active: &mut Option<ActiveUiSession>,
        presentation: UiPresentation,
    ) -> CoreResult<UiSessionOpen> {
        let secret = UiSessionSecret::generate().map_err(|error| {
            CoreError::Unavailable(format!("ui_session_credentials_unavailable: {error}"))
        })?;
        let service = self.factory.create()?;
        let theme = service.theme();
        let server = UiServer::bind_with_session(
            service,
            UiServerConfig {
                bind: self.bind,
                theme,
            },
            secret,
        )
        .await
        .map_err(|error| CoreError::Unavailable(format!("ui_session_bind_failed: {error}")))?;
        let launch = server
            .session_launch()
            .map_err(|error| {
                CoreError::Unavailable(format!("ui_session_launch_unavailable: {error}"))
            })?
            .with_presentation(presentation);
        let (stop, mut stop_rx) = watch::channel(false);
        let join = tokio::spawn(async move {
            server
                .run_with_shutdown(async move {
                    let _ = stop_rx.wait_for(|stop| *stop).await;
                })
                .await
        });
        let child = match self.launcher.launch(&launch) {
            Ok(child) => child,
            Err(error) => {
                let _ = stop.send(true);
                let _ = tokio::time::timeout(SESSION_STOP_TIMEOUT, join).await;
                return Err(error);
            }
        };
        *active = Some(ActiveUiSession { child, stop, join });
        Ok(UiSessionOpen::Started)
    }

    pub(crate) async fn reap_exited(&self) {
        let mut active = self.active.lock().await;
        let expired = active
            .as_mut()
            .is_some_and(|session| session.join.is_finished() || !session.child.is_running());
        if expired {
            if let Some(session) = active.take() {
                stop_session(session).await;
            }
        }
    }

    pub(crate) async fn monitor(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return;
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(50)) => {
                    self.reap_exited().await;
                }
            }
        }
    }

    pub(crate) async fn shutdown(&self) {
        if let Some(session) = self.active.lock().await.take() {
            stop_session(session).await;
        }
    }
}

async fn stop_session(mut session: ActiveUiSession) {
    let _ = session.stop.send(true);
    session.child.terminate();
    let _ = tokio::time::timeout(SESSION_STOP_TIMEOUT, &mut session.join).await;
}

pub(crate) struct UiProcessChildLauncher {
    program: PathBuf,
}

pub(crate) struct UnavailableUiChildLauncher;

impl UiChildLauncher for UnavailableUiChildLauncher {
    fn launch(&self, _session: &UiSessionLaunch) -> CoreResult<Box<dyn UiChildHandle>> {
        Err(CoreError::Unavailable(
            "ui_child_executable_unavailable".into(),
        ))
    }
}

impl UiProcessChildLauncher {
    pub(crate) fn system() -> Option<Self> {
        let executable = std::env::current_exe().ok()?;
        let directory = executable.parent()?;
        Self::in_directory(directory)
    }

    fn in_directory(directory: &Path) -> Option<Self> {
        ["thendock-ui.exe", "thendock-ui"]
            .into_iter()
            .map(|name| directory.join(name))
            .find(|candidate| candidate.is_file())
            .map(|program| Self { program })
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

            command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        }
        command
    }
}

#[cfg(windows)]
fn resume_suspended_process(process_id: u32) -> CoreResult<()> {
    use std::mem::size_of;

    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        return Err(CoreError::Unavailable(
            "ui_child_thread_snapshot_failed".into(),
        ));
    }

    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut resumed = 0_u32;
    let mut present = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while present {
        if entry.th32OwnerProcessID == process_id {
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                unsafe {
                    CloseHandle(snapshot);
                }
                return Err(CoreError::Unavailable("ui_child_thread_open_failed".into()));
            }
            let previous = unsafe { ResumeThread(thread) };
            unsafe {
                CloseHandle(thread);
            }
            if previous == u32::MAX {
                unsafe {
                    CloseHandle(snapshot);
                }
                return Err(CoreError::Unavailable(
                    "ui_child_thread_resume_failed".into(),
                ));
            }
            resumed += 1;
        }
        present = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe {
        CloseHandle(snapshot);
    }

    if resumed == 0 {
        return Err(CoreError::Unavailable(
            "ui_child_thread_resume_unavailable".into(),
        ));
    }
    Ok(())
}

fn reap_spawned_child(child: &mut Child) {
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.kill();
    }
    let _ = child.wait();
}

#[cfg(windows)]
fn contain_spawned_ui_child<A, R>(
    child: &mut Child,
    assign_job: A,
    resume: R,
) -> CoreResult<KillOnCloseJob>
where
    A: FnOnce(&Child) -> CoreResult<KillOnCloseJob>,
    R: FnOnce(u32) -> CoreResult<()>,
{
    let job = match assign_job(child) {
        Ok(job) => job,
        Err(error) => {
            reap_spawned_child(child);
            return Err(error);
        }
    };
    if let Err(error) = resume(child.id()) {
        job.terminate();
        reap_spawned_child(child);
        return Err(error);
    }
    Ok(job)
}

struct ProcessUiChild {
    child: Child,
    stdin: Option<ChildStdin>,
    #[cfg(windows)]
    job: KillOnCloseJob,
    terminated: bool,
}

impl UiChildHandle for ProcessUiChild {
    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn focus(&mut self) -> CoreResult<()> {
        focus_process_window(self.child.id())
    }

    fn supports_commands(&self) -> bool {
        true
    }

    fn send_command(&mut self, command: &UiShellCommand) -> CoreResult<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| CoreError::Unavailable("ui_child_command_channel_unavailable".into()))?;
        serde_json::to_writer(&mut *stdin, command)
            .map_err(|_| CoreError::Unavailable("ui_child_command_encode_failed".into()))?;
        stdin
            .write_all(b"\n")
            .and_then(|()| stdin.flush())
            .map_err(|_| CoreError::Unavailable("ui_child_command_write_failed".into()))
    }

    fn terminate(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        #[cfg(windows)]
        self.job.terminate();
        reap_spawned_child(&mut self.child);
    }
}

impl Drop for ProcessUiChild {
    fn drop(&mut self) {
        UiChildHandle::terminate(self);
    }
}

impl UiChildLauncher for UiProcessChildLauncher {
    fn launch(&self, session: &UiSessionLaunch) -> CoreResult<Box<dyn UiChildHandle>> {
        let mut child = self
            .command()
            .spawn()
            .map_err(|error| CoreError::Unavailable(format!("ui_child_launch_failed: {error}")))?;
        #[cfg(windows)]
        let job = contain_spawned_ui_child(
            &mut child,
            |child| KillOnCloseJob::assign(child, "ui_child"),
            resume_suspended_process,
        )?;
        let mut stdin = match child.stdin.take() {
            Some(stdin) => stdin,
            None => {
                #[cfg(windows)]
                job.terminate();
                reap_spawned_child(&mut child);
                return Err(CoreError::Unavailable("ui_child_stdin_unavailable".into()));
            }
        };
        let write_result = session
            .write_stdin(&mut stdin)
            .map_err(|_| CoreError::Unavailable("ui_child_credential_write_failed".into()));
        if let Err(error) = write_result {
            #[cfg(windows)]
            job.terminate();
            reap_spawned_child(&mut child);
            return Err(error);
        }
        Ok(Box::new(ProcessUiChild {
            child,
            stdin: Some(stdin),
            #[cfg(windows)]
            job,
            terminated: false,
        }))
    }
}

#[cfg(windows)]
pub(crate) fn focus_process_window(process_id: u32) -> CoreResult<()> {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowLongW, GetWindowThreadProcessId, IsWindowVisible,
        SetForegroundWindow, ShowWindowAsync, GWL_EXSTYLE, GW_OWNER, SW_RESTORE, WS_EX_TOOLWINDOW,
    };

    struct Search {
        process_id: u32,
        matches: Vec<HWND>,
    }

    unsafe extern "system" fn find_owner(hwnd: HWND, parameter: LPARAM) -> BOOL {
        if parameter == 0 || hwnd.is_null() || IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let search = &mut *(parameter as *mut Search);
        if !GetWindow(hwnd, GW_OWNER).is_null()
            || (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW) != 0
        {
            return 1;
        }
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner != search.process_id {
            return 1;
        }
        if search.matches.len() < 2 {
            search.matches.push(hwnd);
        }
        1
    }

    let mut search = Search {
        process_id,
        matches: Vec::new(),
    };
    unsafe {
        EnumWindows(Some(find_owner), (&mut search as *mut Search) as LPARAM);
    }
    let hwnd = match search.matches.as_slice() {
        [hwnd] => *hwnd,
        [] => return Err(CoreError::Unavailable("ui_child_window_unavailable".into())),
        _ => return Err(CoreError::Unavailable("ui_child_window_ambiguous".into())),
    };
    unsafe {
        let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        if SetForegroundWindow(hwnd) == 0 {
            return Err(CoreError::Unavailable("ui_child_focus_failed".into()));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn focus_process_window(_process_id: u32) -> CoreResult<()> {
    Err(CoreError::Unavailable("ui_child_focus_unavailable".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener as StdTcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;

    use serde_json::Value;

    struct DemoServiceFactory;

    impl UiServiceFactory for DemoServiceFactory {
        fn create(&self) -> CoreResult<UiService> {
            Ok(UiService::demo())
        }
    }

    #[derive(Default)]
    struct FakeState {
        launches: AtomicUsize,
        focuses: AtomicUsize,
        running: AtomicBool,
        commands_enabled: AtomicBool,
        launch_json: StdMutex<Vec<Value>>,
        commands: StdMutex<Vec<UiShellCommand>>,
    }

    struct FakeLauncher {
        state: Arc<FakeState>,
        fail: bool,
    }

    struct FakeChild {
        state: Arc<FakeState>,
    }

    impl UiChildHandle for FakeChild {
        fn is_running(&mut self) -> bool {
            self.state.running.load(Ordering::SeqCst)
        }

        fn focus(&mut self) -> CoreResult<()> {
            self.state.focuses.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn supports_commands(&self) -> bool {
            self.state.commands_enabled.load(Ordering::SeqCst)
        }

        fn send_command(&mut self, command: &UiShellCommand) -> CoreResult<()> {
            if !self.supports_commands() {
                return Err(CoreError::Unavailable(
                    "ui_child_commands_unavailable".into(),
                ));
            }
            self.state
                .commands
                .lock()
                .expect("commands lock")
                .push(command.clone());
            Ok(())
        }

        fn terminate(&mut self) {
            self.state.running.store(false, Ordering::SeqCst);
        }
    }

    impl UiChildLauncher for FakeLauncher {
        fn launch(&self, session: &UiSessionLaunch) -> CoreResult<Box<dyn UiChildHandle>> {
            let mut wire = Vec::new();
            session
                .write_stdin(&mut wire)
                .map_err(|error| CoreError::Unavailable(error.to_string()))?;
            let value: Value = serde_json::from_slice(&wire)
                .map_err(|error| CoreError::Unavailable(error.to_string()))?;
            self.state.launches.fetch_add(1, Ordering::SeqCst);
            self.state
                .launch_json
                .lock()
                .expect("json lock")
                .push(value);
            if self.fail {
                return Err(CoreError::Unavailable("synthetic_launch_failure".into()));
            }
            self.state.running.store(true, Ordering::SeqCst);
            Ok(Box::new(FakeChild {
                state: Arc::clone(&self.state),
            }))
        }
    }

    fn unused_loopback_port() -> SocketAddr {
        let listener = StdTcpListener::bind("127.0.0.1:0").expect("temporary listener");
        listener.local_addr().expect("temporary address")
    }

    async fn assert_port_closed(address: SocketAddr) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if tokio::net::TcpStream::connect(address).await.is_err() {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "listener {address} remained open"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn repeated_open_reuses_one_session_and_child_exit_closes_listener() {
        let state = Arc::new(FakeState::default());
        let host = Arc::new(OnDemandUiHost::new(
            "127.0.0.1:0".parse().expect("loopback"),
            Arc::new(DemoServiceFactory),
            Arc::new(FakeLauncher {
                state: Arc::clone(&state),
                fail: false,
            }),
        ));

        assert!(matches!(
            host.open().await.expect("first open"),
            UiSessionOpen::Started
        ));
        assert!(matches!(
            host.open().await.expect("second open"),
            UiSessionOpen::Focused
        ));
        assert_eq!(state.launches.load(Ordering::SeqCst), 1);
        assert_eq!(state.focuses.load(Ordering::SeqCst), 1);
        let first = state.launch_json.lock().expect("json lock")[0].clone();
        let endpoint = first["endpoint"].as_str().expect("endpoint");
        let bearer = first["bearer_token"].as_str().expect("bearer");
        assert_eq!(bearer.len(), 64);
        assert!(!endpoint.contains(bearer));
        let address: SocketAddr = endpoint
            .strip_prefix("http://")
            .expect("http endpoint")
            .parse()
            .expect("socket address");

        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client")
            .get(format!("{endpoint}/api/session"))
            .bearer_auth(bearer)
            .send()
            .await
            .expect("session response");
        assert_eq!(response.status(), reqwest::StatusCode::OK);

        state.running.store(false, Ordering::SeqCst);
        host.reap_exited().await;
        assert_port_closed(address).await;

        assert!(matches!(
            host.open().await.expect("third open"),
            UiSessionOpen::Started
        ));
        assert_eq!(state.launches.load(Ordering::SeqCst), 2);
        host.shutdown().await;
    }

    #[tokio::test]
    async fn failed_child_launch_releases_the_new_listener() {
        let state = Arc::new(FakeState::default());
        let host = OnDemandUiHost::new(
            "127.0.0.1:0".parse().expect("loopback"),
            Arc::new(DemoServiceFactory),
            Arc::new(FakeLauncher {
                state: Arc::clone(&state),
                fail: true,
            }),
        );
        assert!(matches!(
            host.open().await,
            Err(CoreError::Unavailable(message)) if message == "synthetic_launch_failure"
        ));
        let launch = state.launch_json.lock().expect("json lock")[0].clone();
        let address: SocketAddr = launch["endpoint"]
            .as_str()
            .expect("endpoint")
            .strip_prefix("http://")
            .expect("http endpoint")
            .parse()
            .expect("socket address");
        assert_port_closed(address).await;
        assert!(host.active.lock().await.is_none());
    }

    #[test]
    fn unused_port_helper_stays_loopback_only() {
        let address = unused_loopback_port();
        assert!(address.ip().is_loopback());
    }

    #[test]
    fn production_child_command_never_places_credentials_in_argv() {
        let launcher = UiProcessChildLauncher {
            program: PathBuf::from("synthetic-ui-child.exe"),
        };
        let command = launcher.command();
        assert_eq!(command.get_args().count(), 0);
    }

    #[test]
    fn production_child_launcher_uses_only_the_packaged_webview_shell() {
        let directory = tempfile::TempDir::new().expect("temp dir");
        std::fs::write(directory.path().join("thendock-ui-gpui.exe"), b"synthetic")
            .expect("unused GPUI prototype");
        assert!(UiProcessChildLauncher::in_directory(directory.path()).is_none());
        std::fs::write(directory.path().join("thendock-ui.exe"), b"synthetic")
            .expect("production UI placeholder");
        assert_eq!(
            UiProcessChildLauncher::in_directory(directory.path())
                .expect("production UI launcher")
                .program,
            directory.path().join("thendock-ui.exe")
        );
    }

    #[cfg(windows)]
    fn spawn_suspended_test_child() -> Child {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

        Command::new("cmd.exe")
            .args(["/D", "/C", "exit", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()
            .expect("spawn suspended synthetic UI child")
    }

    #[cfg(windows)]
    #[test]
    fn ui_child_is_job_assigned_before_suspended_execution_resumes() {
        let mut child = spawn_suspended_test_child();
        assert!(child.try_wait().expect("probe suspended child").is_none());
        let job = contain_spawned_ui_child(
            &mut child,
            |child| KillOnCloseJob::assign(child, "ui_child"),
            resume_suspended_process,
        )
        .expect("contain synthetic UI child");
        assert!(child.wait().expect("wait resumed child").success());
        drop(job);
    }

    #[cfg(windows)]
    #[test]
    fn ui_child_containment_failures_reap_the_spawned_child() {
        let mut assignment_failure = spawn_suspended_test_child();
        let result = contain_spawned_ui_child(
            &mut assignment_failure,
            |_| {
                Err(CoreError::Unavailable(
                    "synthetic_job_assignment_failed".into(),
                ))
            },
            |_| Ok(()),
        );
        assert!(result.is_err());
        assert!(assignment_failure
            .try_wait()
            .expect("probe assignment-failure child")
            .is_some());

        let mut resume_failure = spawn_suspended_test_child();
        let result = contain_spawned_ui_child(
            &mut resume_failure,
            |child| KillOnCloseJob::assign(child, "ui_child"),
            |_| Err(CoreError::Unavailable("synthetic_resume_failed".into())),
        );
        assert!(result.is_err());
        assert!(resume_failure
            .try_wait()
            .expect("probe resume-failure child")
            .is_some());
    }

    #[tokio::test]
    async fn quick_search_commands_reuse_one_quick_session_and_send_target_to_main() {
        use thendock_ui::QuickSearchTarget;

        let state = Arc::new(FakeState::default());
        state.commands_enabled.store(true, Ordering::SeqCst);
        let host = Arc::new(OnDemandUiHost::new(
            "127.0.0.1:0".parse().expect("loopback"),
            Arc::new(DemoServiceFactory),
            Arc::new(FakeLauncher {
                state: Arc::clone(&state),
                fail: false,
            }),
        ));

        host.dispatch(UiShellCommand::OpenQuickSearch)
            .await
            .expect("open quick search");
        host.dispatch(UiShellCommand::FocusQuickSearch)
            .await
            .expect("focus quick search");
        let target = QuickSearchTarget::Observation {
            observation_id: "obs-synthetic".to_owned(),
        };
        host.dispatch(UiShellCommand::ShowMain {
            target: Some(target.clone()),
        })
        .await
        .expect("show main target");
        host.dispatch(UiShellCommand::CloseQuickSearch)
            .await
            .expect("close quick search");

        assert_eq!(state.launches.load(Ordering::SeqCst), 1);
        let launch = state.launch_json.lock().expect("launch lock")[0].clone();
        assert_eq!(launch["presentation"], "quick_search");
        assert_eq!(
            *state.commands.lock().expect("commands lock"),
            vec![
                UiShellCommand::FocusQuickSearch,
                UiShellCommand::ShowMain {
                    target: Some(target)
                },
                UiShellCommand::CloseQuickSearch,
            ]
        );
        host.shutdown().await;
    }
}
