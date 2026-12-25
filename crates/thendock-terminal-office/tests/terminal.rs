mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::{ts, workspace_dir};
use thendock_core::{
    CapabilitySupport, Observation, RestoreAdapter, RestoreConfirmation, RestoreDisposition,
    RestorePlan, RestorePlanItem, RestoreStatus,
};
use thendock_restore::RestoreEngine;
use thendock_terminal_office::testing::{FakeAppProbe, FakeFileProbe, FakeProcessLauncher};
use thendock_terminal_office::{
    build_terminal_observation, execute_confirmed, LaunchRequest, PebrelAdapter, PowerShellAdapter,
    TabbyAdapter, TerminalApp, TerminalObservationSpec, WindowsTerminalAdapter, WslAdapter,
};

struct Fixture {
    launcher: Arc<FakeProcessLauncher>,
    files: Arc<FakeFileProbe>,
    apps: Arc<FakeAppProbe>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            launcher: Arc::new(FakeProcessLauncher::new()),
            files: Arc::new(FakeFileProbe::new()),
            apps: Arc::new(FakeAppProbe::new()),
        }
    }

    fn powershell(&self) -> PowerShellAdapter {
        PowerShellAdapter::new(self.launcher.clone(), self.files.clone(), self.apps.clone())
    }

    fn windows_terminal(&self) -> WindowsTerminalAdapter {
        WindowsTerminalAdapter::new(self.launcher.clone(), self.files.clone(), self.apps.clone())
    }
}

fn args(request: &LaunchRequest) -> Vec<String> {
    request
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn plan(items: Vec<RestorePlanItem>) -> RestorePlan {
    RestorePlan {
        id: "plan-terminal".to_owned(),
        created_at: ts(),
        items,
        warnings: Vec::new(),
    }
}

fn confirmation(plan_id: &str, approved: Vec<String>) -> RestoreConfirmation {
    RestoreConfirmation {
        plan_id: plan_id.to_owned(),
        approved_item_ids: approved,
        confirmed_at: ts(),
        second_confirmation: false,
    }
}

fn run_engine_roundtrip(
    fixture: &Fixture,
    adapter: Arc<dyn RestoreAdapter>,
    observation: Observation,
) {
    let engine = RestoreEngine::new(vec![adapter]);
    let plan = engine.build_plan(&[observation]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    assert_eq!(fixture.launcher.call_count(), 0);
    let confirmation = RestoreConfirmation {
        plan_id: plan.id.clone(),
        approved_item_ids: vec![plan.items[0].id.clone()],
        confirmed_at: chrono::Utc::now(),
        second_confirmation: false,
    };
    let report = engine
        .confirm(&plan, confirmation)
        .expect("confirmed launch");
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert_eq!(fixture.launcher.call_count(), 1);
    let replay = RestoreConfirmation {
        plan_id: plan.id.clone(),
        approved_item_ids: vec![plan.items[0].id.clone()],
        confirmed_at: chrono::Utc::now(),
        second_confirmation: false,
    };
    assert!(engine.confirm(&plan, replay).is_err());
    assert_eq!(fixture.launcher.call_count(), 1);
}

#[test]
fn powershell_preview_is_side_effect_free_and_confirm_opens_exact_args() {
    let fixture = Fixture::new();
    let cwd = workspace_dir("demo");
    let exe = PathBuf::from(r"C:\Fake\PowerShell\pwsh.exe");
    fixture.files.insert_dir(cwd.clone(), None);
    fixture
        .apps
        .insert_installed("powershell", exe.clone(), Some("7.4.6"));
    let observation = build_terminal_observation(
        TerminalObservationSpec::new(
            "terminal-ps-1",
            "device-synthetic",
            TerminalApp::PowerShell,
            cwd.clone(),
            ts(),
        )
        .with_title("Synthetic project")
        .with_app_version("7.4.6"),
    )
    .unwrap();
    let adapter = fixture.powershell();
    assert!(adapter.can_handle(&observation));
    let capabilities = adapter.capabilities();
    assert_eq!(capabilities.record, CapabilitySupport::Supported);
    assert_eq!(capabilities.reopen, CapabilitySupport::Supported);
    assert_eq!(capabilities.locate, CapabilitySupport::Supported);
    assert!(capabilities.notes.as_deref().unwrap().contains("7.4.6"));

    let item = adapter.preview(&observation).unwrap();
    assert_eq!(item.adapter_id, "powershell");
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    let state = item.current_state.as_deref().unwrap();
    assert!(state.contains(cwd.to_str().unwrap()));
    assert!(state.contains("Remote target: none"));
    assert!(state.contains("7.4.6"));
    assert_eq!(fixture.launcher.call_count(), 0);

    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation("plan-terminal", vec![item.id.clone()]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, RestoreStatus::Succeeded);
    assert!(!results[0].verified);
    assert!(results[0].message.contains("not independently verified"));
    assert_eq!(fixture.launcher.call_count(), 1);
    let request = &fixture.launcher.requests()[0];
    assert_eq!(request.program, exe);
    assert_eq!(
        args(request),
        vec![
            "-NoExit".to_owned(),
            "-WorkingDirectory".to_owned(),
            cwd.to_string_lossy().into_owned(),
        ]
    );
    assert!(!args(request).iter().any(|arg| {
        arg.eq_ignore_ascii_case("/c")
            || arg.eq_ignore_ascii_case("-command")
            || arg.to_ascii_lowercase().contains("cmd.exe")
    }));
    let verified = adapters[0].verify(&item).unwrap();
    assert_eq!(verified.status, RestoreStatus::Succeeded);
    assert!(!verified.verified);
}

#[test]
fn windows_terminal_confirms_with_d_argument_and_records_version() {
    let fixture = Fixture::new();
    let cwd = workspace_dir("terminal-tab");
    let exe = PathBuf::from(r"C:\Fake\WindowsTerminal\wt.exe");
    fixture.files.insert_dir(cwd.clone(), None);
    fixture
        .apps
        .insert_installed("windows-terminal", exe.clone(), Some("1.22.0"));
    let observation = build_terminal_observation(
        TerminalObservationSpec::new(
            "terminal-wt-1",
            "device-synthetic",
            TerminalApp::WindowsTerminal,
            cwd.clone(),
            ts(),
        )
        .with_shell("pwsh")
        .with_app_version("1.22.0"),
    )
    .unwrap();
    let adapter = fixture.windows_terminal();
    assert!(adapter.can_handle(&observation));
    assert!(adapter
        .capabilities()
        .notes
        .as_deref()
        .unwrap()
        .contains("1.22.0"));
    let item = adapter.preview(&observation).unwrap();
    assert_eq!(item.adapter_id, "windows-terminal");
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    assert_eq!(fixture.launcher.call_count(), 0);

    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation("plan-terminal", vec![item.id.clone()]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Succeeded);
    let request = &fixture.launcher.requests()[0];
    assert_eq!(request.program, exe);
    assert_eq!(
        args(request),
        vec!["-d".to_owned(), cwd.to_string_lossy().into_owned(),]
    );
}

#[test]
fn remote_target_is_view_only_and_never_launches_even_after_approval() {
    let fixture = Fixture::new();
    let cwd = workspace_dir("remote-project");
    let remote = "ssh://deploy@example.test:2222/srv/app";
    fixture.files.insert_dir(cwd.clone(), None);
    fixture.apps.insert_installed(
        "windows-terminal",
        r"C:\Fake\WindowsTerminal\wt.exe",
        Some("1.22.0"),
    );
    let observation = build_terminal_observation(
        TerminalObservationSpec::new(
            "terminal-remote-1",
            "device-synthetic",
            TerminalApp::WindowsTerminal,
            cwd.clone(),
            ts(),
        )
        .with_remote_target(remote),
    )
    .unwrap();
    let adapter = fixture.windows_terminal();
    let item = adapter.preview(&observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::ViewOnly);
    let reason = item.reason.as_deref().unwrap();
    assert!(reason.contains("will not reconnect"));
    assert!(reason.contains("replay commands"));
    let state = item.current_state.as_deref().unwrap();
    assert!(state.contains(cwd.to_str().unwrap()));
    assert!(state.contains(remote));
    assert_eq!(fixture.launcher.call_count(), 0);

    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation("plan-terminal", vec![item.id.clone()]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Skipped);
    assert!(!results[0].verified);
    assert_eq!(fixture.launcher.call_count(), 0);
    assert!(fixture.launcher.requests().is_empty());
}

#[test]
fn missing_directory_and_missing_app_are_unavailable_without_launching() {
    let fixture = Fixture::new();
    let cwd = workspace_dir("missing-case");
    fixture
        .apps
        .insert_installed("powershell", r"C:\Fake\PowerShell\pwsh.exe", None);
    let missing_dir = build_terminal_observation(TerminalObservationSpec::new(
        "terminal-missing-dir",
        "device-synthetic",
        TerminalApp::PowerShell,
        cwd.clone(),
        ts(),
    ))
    .unwrap();
    let adapter = fixture.powershell();
    let missing_item = adapter.preview(&missing_dir).unwrap();
    assert_eq!(missing_item.disposition, RestoreDisposition::Unavailable);
    assert!(missing_item
        .reason
        .as_deref()
        .unwrap()
        .contains("working directory is missing"));
    let preview_plan = plan(vec![missing_item.clone()]);
    let approved = confirmation("plan-terminal", vec![missing_item.id.clone()]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Skipped);
    assert_eq!(fixture.launcher.call_count(), 0);

    let missing_app_fixture = Fixture::new();
    missing_app_fixture.files.insert_dir(cwd.clone(), None);
    let missing_app = build_terminal_observation(TerminalObservationSpec::new(
        "terminal-missing-app",
        "device-synthetic",
        TerminalApp::PowerShell,
        cwd,
        ts(),
    ))
    .unwrap();
    let adapter = missing_app_fixture.powershell();
    let item = adapter.preview(&missing_app).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Unavailable);
    assert!(item.reason.as_deref().unwrap().contains("not installed"));
    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation("plan-terminal", vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(missing_app_fixture.launcher.call_count(), 0);
}

#[test]
fn credential_and_command_like_payloads_are_not_stored_logged_or_executed() {
    let secret = "PASSWORD_SENTINEL_8f1a";
    let command = "COMMAND_SENTINEL_4c2b";
    let cwd = workspace_dir("safe-project");
    let unsafe_remote = format!("ssh://deploy:{secret}@example.test/app");
    let build_error = build_terminal_observation(
        TerminalObservationSpec::new(
            "unsafe-build",
            "device-synthetic",
            TerminalApp::PowerShell,
            cwd.clone(),
            ts(),
        )
        .with_remote_target(unsafe_remote),
    )
    .unwrap_err();
    assert!(!build_error.to_string().contains(secret));
    let shell_error = build_terminal_observation(
        TerminalObservationSpec::new(
            "unsafe-shell",
            "device-synthetic",
            TerminalApp::PowerShell,
            cwd.clone(),
            ts(),
        )
        .with_shell(format!("pwsh -Command {command}")),
    )
    .unwrap_err();
    assert!(!shell_error.to_string().contains(command));

    let fixture = Fixture::new();
    fixture.files.insert_dir(cwd.clone(), None);
    fixture
        .apps
        .insert_installed("powershell", r"C:\Fake\PowerShell\pwsh.exe", None);
    let mut observation = build_terminal_observation(TerminalObservationSpec::new(
        "terminal-safe-payload",
        "device-synthetic",
        TerminalApp::PowerShell,
        cwd.clone(),
        ts(),
    ))
    .unwrap();
    observation.payload = serde_json::json!({
        "cwd": cwd.to_string_lossy(),
        "command": command,
        "last_command": command,
        "password": secret,
        "token": secret
    });
    observation.restore.as_mut().unwrap().metadata = serde_json::json!({
        "cwd": cwd.to_string_lossy(),
        "shell": "pwsh",
        "command": command,
        "credentials": secret
    });
    let adapter = fixture.powershell();
    let item = adapter.preview(&observation).unwrap();
    let item_json = serde_json::to_string(&item).unwrap();
    assert!(!item_json.contains(secret));
    assert!(!item_json.contains(command));
    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation("plan-terminal", vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    let result_json = serde_json::to_string(&results).unwrap();
    assert!(!result_json.contains(secret));
    assert!(!result_json.contains(command));
    let requests = fixture.launcher.requests();
    assert_eq!(requests.len(), 1);
    let request_debug = format!("{requests:?}");
    assert!(!request_debug.contains(secret));
    assert!(!request_debug.contains(command));
    assert_eq!(
        args(&requests[0]),
        vec![
            "-NoExit".to_owned(),
            "-WorkingDirectory".to_owned(),
            cwd.to_string_lossy().into_owned(),
        ]
    );
}

#[test]
fn credential_like_remote_metadata_is_withheld_and_stays_view_only() {
    let fixture = Fixture::new();
    let cwd = workspace_dir("withheld-remote");
    let secret = "REMOTE_SECRET_SENTINEL_1122";
    fixture.files.insert_dir(cwd.clone(), None);
    fixture
        .apps
        .insert_installed("windows-terminal", r"C:\Fake\WindowsTerminal\wt.exe", None);
    let mut observation = build_terminal_observation(TerminalObservationSpec::new(
        "terminal-withheld",
        "device-synthetic",
        TerminalApp::WindowsTerminal,
        cwd,
        ts(),
    ))
    .unwrap();
    observation.restore.as_mut().unwrap().remote_target =
        Some(format!("ssh://user:{secret}@example.test/app"));
    let adapter = fixture.windows_terminal();
    let item = adapter.preview(&observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::ViewOnly);
    let serialized = serde_json::to_string(&item).unwrap();
    assert!(!serialized.contains(secret));
    assert!(serialized.contains("[withheld: credential-like metadata]"));
    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation("plan-terminal", vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Skipped);
    assert!(!serde_json::to_string(&results).unwrap().contains(secret));
    assert_eq!(fixture.launcher.call_count(), 0);
}

#[test]
fn restore_engine_confirms_terminal_targets_once_with_normalized_item_ids() {
    let powershell = Fixture::new();
    let powershell_cwd = workspace_dir("engine-powershell");
    let powershell_exe = PathBuf::from(r"C:\Fake\PowerShell\pwsh.exe");
    powershell.files.insert_dir(powershell_cwd.clone(), None);
    powershell
        .apps
        .insert_installed("powershell", powershell_exe, Some("7.4.6"));
    let powershell_observation = build_terminal_observation(TerminalObservationSpec::new(
        "engine-terminal-powershell",
        "device-synthetic",
        TerminalApp::PowerShell,
        powershell_cwd,
        ts(),
    ))
    .unwrap();
    run_engine_roundtrip(
        &powershell,
        Arc::new(powershell.powershell()),
        powershell_observation,
    );

    let windows_terminal = Fixture::new();
    let windows_terminal_cwd = workspace_dir("engine-windows-terminal");
    let windows_terminal_exe = PathBuf::from(r"C:\Fake\Terminal\wt.exe");
    windows_terminal
        .files
        .insert_dir(windows_terminal_cwd.clone(), None);
    windows_terminal.apps.insert_installed(
        "windows-terminal",
        windows_terminal_exe,
        Some("1.25.1"),
    );
    let windows_terminal_observation = build_terminal_observation(TerminalObservationSpec::new(
        "engine-terminal-windows-terminal",
        "device-synthetic",
        TerminalApp::WindowsTerminal,
        windows_terminal_cwd,
        ts(),
    ))
    .unwrap();
    run_engine_roundtrip(
        &windows_terminal,
        Arc::new(windows_terminal.windows_terminal()),
        windows_terminal_observation,
    );
}

#[test]
fn wsl_tabby_and_pebrel_launch_safely_validate_distro_and_block_remote_targets() {
    // WSL with valid distro and POSIX path.
    let wsl_fx = Fixture::new();
    let wsl_exe = PathBuf::from(r"C:\Windows\System32\wsl.exe");
    wsl_fx
        .apps
        .insert_installed("wsl", wsl_exe.clone(), Some("2.0"));
    let mut wsl_obs = build_terminal_observation(TerminalObservationSpec::new(
        "wsl-1",
        "device-synthetic",
        TerminalApp::Wsl,
        PathBuf::from("/home/dev/project"),
        ts(),
    ))
    .unwrap();
    wsl_obs.restore.as_mut().unwrap().metadata = serde_json::json!({ "distro": "Ubuntu-24.04" });
    let wsl = WslAdapter::new(
        wsl_fx.launcher.clone(),
        wsl_fx.files.clone(),
        wsl_fx.apps.clone(),
    );
    let wsl_item = wsl.preview(&wsl_obs).unwrap();
    assert_eq!(wsl_item.disposition, RestoreDisposition::Reopenable);
    let res = execute_confirmed(
        &plan(vec![wsl_item.clone()]),
        &confirmation("plan-terminal", vec![wsl_item.id.clone()]),
        &[Box::new(wsl)],
    );
    assert_eq!(res[0].status, RestoreStatus::Succeeded);
    assert!(!res[0].verified);
    let req = &wsl_fx.launcher.requests()[0];
    assert_eq!(req.program, wsl_exe);
    assert_eq!(
        args(req),
        vec!["-d", "Ubuntu-24.04", "--cd", "/home/dev/project"]
    );

    // Invalid WSL distro fails closed to Unavailable.
    let mut bad_wsl_obs = wsl_obs.clone();
    bad_wsl_obs.id = "wsl-bad-distro".into();
    bad_wsl_obs.restore.as_mut().unwrap().metadata = serde_json::json!({ "distro": "--exec=calc" });
    let wsl_check = WslAdapter::new(
        wsl_fx.launcher.clone(),
        wsl_fx.files.clone(),
        wsl_fx.apps.clone(),
    );
    assert_eq!(
        wsl_check.preview(&bad_wsl_obs).unwrap().disposition,
        RestoreDisposition::Unavailable
    );

    // Tabby open <dir> and remote target ViewOnly.
    let tabby_fx = Fixture::new();
    let tabby_cwd = workspace_dir("tabby-proj");
    let tabby_exe = PathBuf::from(r"C:\Fake\Tabby\Tabby.exe");
    tabby_fx.files.insert_dir(tabby_cwd.clone(), None);
    tabby_fx
        .apps
        .insert_installed("tabby", tabby_exe.clone(), Some("1.0"));
    let tabby_obs = build_terminal_observation(TerminalObservationSpec::new(
        "tabby-1",
        "device-synthetic",
        TerminalApp::Tabby,
        tabby_cwd.clone(),
        ts(),
    ))
    .unwrap();
    let tabby = TabbyAdapter::new(
        tabby_fx.launcher.clone(),
        tabby_fx.files.clone(),
        tabby_fx.apps.clone(),
    );
    let tabby_item = tabby.preview(&tabby_obs).unwrap();
    assert_eq!(tabby_item.disposition, RestoreDisposition::Reopenable);
    let tabby_res = execute_confirmed(
        &plan(vec![tabby_item.clone()]),
        &confirmation("plan-terminal", vec![tabby_item.id.clone()]),
        &[Box::new(tabby)],
    );
    assert_eq!(tabby_res[0].status, RestoreStatus::Succeeded);
    assert_eq!(
        args(&tabby_fx.launcher.requests()[0]),
        vec!["open".to_owned(), tabby_cwd.to_string_lossy().into_owned()]
    );

    let tabby_remote = build_terminal_observation(
        TerminalObservationSpec::new(
            "tabby-remote",
            "device-synthetic",
            TerminalApp::Tabby,
            tabby_cwd.clone(),
            ts(),
        )
        .with_remote_target("ssh://dev@example.test:22/srv"),
    )
    .unwrap();
    let tabby_remote_adapter = TabbyAdapter::new(
        tabby_fx.launcher.clone(),
        tabby_fx.files.clone(),
        tabby_fx.apps.clone(),
    );
    assert_eq!(
        tabby_remote_adapter
            .preview(&tabby_remote)
            .unwrap()
            .disposition,
        RestoreDisposition::ViewOnly
    );

    // Pebrel --cwd <dir> and remote target ViewOnly.
    let pebrel_fx = Fixture::new();
    let pebrel_cwd = workspace_dir("pebrel-proj");
    let pebrel_exe = PathBuf::from(r"C:\Fake\Pebrel\pebrel.exe");
    pebrel_fx.files.insert_dir(pebrel_cwd.clone(), None);
    pebrel_fx
        .apps
        .insert_installed("pebrel", pebrel_exe.clone(), Some("0.9"));
    let pebrel_obs = build_terminal_observation(TerminalObservationSpec::new(
        "pebrel-1",
        "device-synthetic",
        TerminalApp::Pebrel,
        pebrel_cwd.clone(),
        ts(),
    ))
    .unwrap();
    let pebrel = PebrelAdapter::new(
        pebrel_fx.launcher.clone(),
        pebrel_fx.files.clone(),
        pebrel_fx.apps.clone(),
    );
    let pebrel_item = pebrel.preview(&pebrel_obs).unwrap();
    assert_eq!(pebrel_item.disposition, RestoreDisposition::Reopenable);
    let pebrel_res = execute_confirmed(
        &plan(vec![pebrel_item.clone()]),
        &confirmation("plan-terminal", vec![pebrel_item.id.clone()]),
        &[Box::new(pebrel)],
    );
    assert_eq!(pebrel_res[0].status, RestoreStatus::Succeeded);
    assert_eq!(
        args(&pebrel_fx.launcher.requests()[0]),
        vec![
            "--cwd".to_owned(),
            pebrel_cwd.to_string_lossy().into_owned()
        ]
    );
}
