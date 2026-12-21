use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use chrono::Utc;
use thendock_core::{
    Capabilities, CoreError, CoreResult, DisplayInfo, Observation, RestoreAdapter,
    RestoreConfirmation, RestoreDisposition, RestorePlan, RestoreStatus, RestoreTarget, SourceKind,
    SourceRef, WindowBounds,
};
use thendock_restore::{
    bounds_visible_on_any_display, AppKind, BrowserAdapter, BrowserKind, BrowserSessionInspector,
    BrowserSessionQuery, BrowserSessionState, BrowserTabState, BrowserWindowState, CommandSpec,
    InstallationInfo, InstallationProbe, LaunchOutcome, ProcessLauncher, RestoreEngine,
    RestoreEngineConfig, StaticDisplayTopology,
};

struct FakeInstallation {
    apps: Mutex<HashMap<AppKind, InstallationInfo>>,
}

impl FakeInstallation {
    fn both_installed() -> Self {
        let mut apps = HashMap::new();
        apps.insert(
            AppKind::Chrome,
            InstallationInfo::installed(
                PathBuf::from("C:/synthetic/chrome.exe"),
                Some("135.0.0.1".into()),
                "test",
            ),
        );
        apps.insert(
            AppKind::Edge,
            InstallationInfo::installed(
                PathBuf::from("C:/synthetic/msedge.exe"),
                Some("135.0.0.2".into()),
                "test",
            ),
        );
        Self {
            apps: Mutex::new(apps),
        }
    }

    fn missing(kind: AppKind) -> Self {
        let mut apps = HashMap::new();
        apps.insert(
            kind,
            InstallationInfo::missing("synthetic missing executable"),
        );
        Self {
            apps: Mutex::new(apps),
        }
    }
}

impl InstallationProbe for FakeInstallation {
    fn probe(&self, app: AppKind) -> CoreResult<InstallationInfo> {
        Ok(self
            .apps
            .lock()
            .unwrap()
            .get(&app)
            .cloned()
            .unwrap_or_else(|| InstallationInfo::missing("synthetic not configured")))
    }
}

#[derive(Default)]
struct RecordingLauncher {
    calls: Mutex<Vec<CommandSpec>>,
    error: Mutex<Option<String>>,
    fail_contains: Mutex<Option<String>>,
    on_launch: Mutex<Option<LaunchCallback>>,
    attempts: AtomicUsize,
}

type LaunchCallback = Arc<dyn Fn(&CommandSpec) + Send + Sync>;

impl RecordingLauncher {
    fn commands(&self) -> Vec<CommandSpec> {
        self.calls.lock().unwrap().clone()
    }

    fn set_fail_contains(&self, needle: &str) {
        *self.fail_contains.lock().unwrap() = Some(needle.into());
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }

    fn set_on_launch(&self, callback: LaunchCallback) {
        *self.on_launch.lock().unwrap() = Some(callback);
    }
}

impl ProcessLauncher for RecordingLauncher {
    fn launch(&self, spec: &CommandSpec) -> CoreResult<LaunchOutcome> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = self.error.lock().unwrap().clone() {
            return Err(CoreError::Unavailable(error));
        }
        if let Some(needle) = self.fail_contains.lock().unwrap().clone() {
            if spec.display_command().contains(&needle) {
                return Err(CoreError::Unavailable(format!(
                    "synthetic launch failure for {needle}"
                )));
            }
        }
        self.calls.lock().unwrap().push(spec.clone());
        if let Some(callback) = self.on_launch.lock().unwrap().clone() {
            callback(spec);
        }
        Ok(LaunchOutcome::started(Some(4242)))
    }
}

struct FakeBrowserInspector {
    state: Mutex<BrowserSessionState>,
    tab_groups: bool,
    window_tab_open: bool,
    fail_inspect: Mutex<Option<String>>,
    fail_group: Mutex<Option<String>>,
    inspect_calls: AtomicUsize,
    focus_calls: AtomicUsize,
    apply_group_calls: AtomicUsize,
    open_window_calls: AtomicUsize,
}

impl FakeBrowserInspector {
    fn new() -> Self {
        Self {
            state: Mutex::new(BrowserSessionState::default()),
            tab_groups: false,
            window_tab_open: false,
            fail_inspect: Mutex::new(None),
            fail_group: Mutex::new(None),
            inspect_calls: AtomicUsize::new(0),
            focus_calls: AtomicUsize::new(0),
            apply_group_calls: AtomicUsize::new(0),
            open_window_calls: AtomicUsize::new(0),
        }
    }

    fn with_tab_groups() -> Self {
        let mut inspector = Self::new();
        inspector.tab_groups = true;
        inspector
    }

    fn with_window_open() -> Self {
        let mut inspector = Self::new();
        inspector.window_tab_open = true;
        inspector
    }

    fn add_tab(&self, tab: BrowserTabState) {
        self.state.lock().unwrap().tabs.push(tab);
    }

    fn add_window(&self, window: BrowserWindowState) {
        self.state.lock().unwrap().windows.push(window);
    }

    fn set_fail_inspect(&self, message: &str) {
        *self.fail_inspect.lock().unwrap() = Some(message.into());
    }

    fn set_fail_group(&self, message: &str) {
        *self.fail_group.lock().unwrap() = Some(message.into());
    }
}

impl BrowserSessionInspector for FakeBrowserInspector {
    fn inspect(&self, _query: &BrowserSessionQuery) -> CoreResult<BrowserSessionState> {
        self.inspect_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(message) = self.fail_inspect.lock().unwrap().clone() {
            return Err(CoreError::Unavailable(message));
        }
        Ok(self.state.lock().unwrap().clone())
    }

    fn supports_tab_groups(&self) -> bool {
        self.tab_groups
    }

    fn supports_window_tab_open(&self) -> bool {
        self.window_tab_open
    }

    fn focus_tab(&self, _tab: &BrowserTabState) -> CoreResult<()> {
        self.focus_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn open_tab_in_window(
        &self,
        window: &BrowserWindowState,
        url: &str,
        tab_group: Option<&str>,
    ) -> CoreResult<Option<BrowserTabState>> {
        self.open_window_calls.fetch_add(1, Ordering::SeqCst);
        let tab = BrowserTabState {
            browser: window.browser,
            profile: window.profile.clone(),
            window_id: window.window_id.clone(),
            tab_id: format!("reused-in-{}", window.window_id),
            url: url.into(),
            tab_group: tab_group.map(str::to_owned),
        };
        self.add_tab(tab.clone());
        Ok(Some(tab))
    }

    fn apply_tab_group(&self, tab: &BrowserTabState, group: &str) -> CoreResult<()> {
        self.apply_group_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(message) = self.fail_group.lock().unwrap().clone() {
            return Err(CoreError::InvalidInput(message));
        }
        let mut state = self.state.lock().unwrap();
        for existing in &mut state.tabs {
            if existing.browser == tab.browser
                && existing.profile == tab.profile
                && existing.tab_id == tab.tab_id
            {
                existing.tab_group = Some(group.into());
                return Ok(());
            }
        }
        Err(CoreError::NotFound("synthetic tab".into()))
    }
}

fn colored_observation(
    id: &str,
    kind: BrowserKind,
    profile: Option<&str>,
    url: &str,
    tab_group: Option<&str>,
) -> Observation {
    Observation {
        id: id.into(),
        device_id: "device-synthetic".into(),
        source: SourceRef::new(SourceKind::Browser, kind.adapter_id()),
        object_id: format!("url:{id}"),
        observed_at: Utc::now(),
        recorded_at: Utc::now(),
        capabilities: Capabilities::unknown(),
        title: Some(format!("synthetic tab {id}")),
        app: Some(kind.display_name().into()),
        project: None,
        uri: Some(url.into()),
        searchable_text: None,
        version: None,
        git: None,
        restore: Some(RestoreTarget {
            kind: "url".into(),
            value: url.into(),
            app: Some(kind.display_name().into()),
            profile: profile.map(str::to_owned),
            window_id: None,
            tab_group: tab_group.map(str::to_owned),
            position: None,
            workspace_root: None,
            remote_target: None,
            metadata: serde_json::json!({}),
        }),
        payload: serde_json::json!({}),
    }
}

fn confirmation(plan: &RestorePlan) -> RestoreConfirmation {
    RestoreConfirmation {
        plan_id: plan.id.clone(),
        approved_item_ids: plan.items.iter().map(|item| item.id.clone()).collect(),
        confirmed_at: plan.created_at,
        second_confirmation: false,
    }
}

fn arg_strings(spec: &CommandSpec) -> Vec<String> {
    spec.args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn tab(
    browser: BrowserKind,
    profile: &str,
    window_id: &str,
    tab_id: &str,
    url: &str,
    group: Option<&str>,
) -> BrowserTabState {
    BrowserTabState {
        browser,
        profile: profile.into(),
        window_id: window_id.into(),
        tab_id: tab_id.into(),
        url: url.into(),
        tab_group: group.map(str::to_owned),
    }
}

fn window(browser: BrowserKind, profile: &str, window_id: &str) -> BrowserWindowState {
    BrowserWindowState {
        browser,
        profile: profile.into(),
        window_id: window_id.into(),
    }
}

fn engine_with_adapter(adapter: Arc<BrowserAdapter>) -> RestoreEngine {
    RestoreEngine::new(vec![adapter as Arc<dyn RestoreAdapter>])
}

#[test]
fn chrome_and_edge_keep_browser_and_profile_identity_separate() {
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeBrowserInspector::new());
    inspector.add_tab(tab(
        BrowserKind::Edge,
        "Work",
        "edge-window",
        "edge-tab",
        "https://example.test/shared",
        None,
    ));
    inspector.add_tab(tab(
        BrowserKind::Chrome,
        "Personal",
        "chrome-personal",
        "chrome-personal-tab",
        "https://example.test/shared",
        None,
    ));
    let installation = Arc::new(FakeInstallation::both_installed());
    let chrome = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector.clone(),
        installation.clone(),
    ));
    let edge = Arc::new(BrowserAdapter::edge(
        launcher.clone(),
        inspector.clone(),
        installation,
    ));
    let chrome_observation = colored_observation(
        "chrome-work",
        BrowserKind::Chrome,
        Some("Work"),
        "https://example.test/shared",
        None,
    );
    let edge_observation = colored_observation(
        "edge-work",
        BrowserKind::Edge,
        Some("Work"),
        "https://example.test/shared",
        None,
    );
    assert!(chrome.can_handle(&chrome_observation));
    assert!(!chrome.can_handle(&edge_observation));
    assert!(edge.can_handle(&edge_observation));
    assert!(!edge.can_handle(&chrome_observation));

    let engine = engine_with_adapter(chrome);
    let plan = engine.build_plan(std::slice::from_ref(&chrome_observation));
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 0);

    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert_eq!(launcher.attempts(), 1);
    let commands = launcher.commands();
    assert!(commands[0]
        .program
        .to_string_lossy()
        .to_ascii_lowercase()
        .contains("chrome"));
    let args = arg_strings(&commands[0]);
    assert!(args.contains(&"--profile-directory=Work".into()));
    assert!(args.contains(&"--new-tab".into()));
    assert!(args.contains(&"https://example.test/shared".into()));

    inspector.add_tab(tab(
        BrowserKind::Chrome,
        "Work",
        "chrome-work-window",
        "chrome-work-tab",
        "https://example.test/shared",
        None,
    ));
    let plan = engine.build_plan(&[chrome_observation]);
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].message.contains("Reused existing"));
    assert_eq!(launcher.attempts(), 1);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn edge_launch_preserves_explicit_isolated_user_data_directory() {
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeBrowserInspector::new());
    let installation = Arc::new(FakeInstallation::both_installed());
    let edge = Arc::new(BrowserAdapter::edge(
        launcher.clone(),
        inspector,
        installation,
    ));
    let engine = engine_with_adapter(edge);
    let mut observation = colored_observation(
        "edge-isolated",
        BrowserKind::Edge,
        Some("ThenDock-Restore"),
        "https://example.test/synthetic",
        None,
    );
    let user_data_dir = std::env::temp_dir()
        .join("thendock-edge-isolated-profile")
        .display()
        .to_string();
    observation
        .restore
        .as_mut()
        .expect("edge restore target")
        .metadata["user_data_dir"] = serde_json::json!(user_data_dir);

    let plan = engine.build_plan(std::slice::from_ref(&observation));
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    assert_eq!(launcher.attempts(), 0);
    assert!(!plan.items[0].proposed_action.contains(&user_data_dir));

    let _ = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(launcher.attempts(), 1);
    let args = arg_strings(&launcher.commands()[0]);
    assert!(args.contains(&format!("--user-data-dir={user_data_dir}")));
    assert!(args.contains(&"--profile-directory=ThenDock-Restore".into()));

    observation
        .restore
        .as_mut()
        .expect("edge restore target")
        .metadata["user_data_dir"] = serde_json::json!("relative-profile");
    let rejected = engine.build_plan(&[observation]);
    assert_eq!(
        rejected.items[0].disposition,
        RestoreDisposition::Unavailable
    );
    assert_eq!(launcher.attempts(), 1);
}

#[test]
fn preview_explains_dispositions_and_cancel_has_no_side_effects() {
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeBrowserInspector::new());
    inspector.add_tab(tab(
        BrowserKind::Chrome,
        "Work",
        "window-1",
        "tab-1",
        "https://example.test/a",
        None,
    ));
    let adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector.clone(),
        Arc::new(FakeInstallation::both_installed()),
    ));
    let mut conflicting = colored_observation(
        "conflict",
        BrowserKind::Chrome,
        Some("Work"),
        "https://example.test/a",
        None,
    );
    conflicting.app = Some("Microsoft Edge".into());
    assert!(!adapter.can_handle(&conflicting));

    let engine = engine_with_adapter(adapter);
    let plan = engine.build_plan(&[
        colored_observation(
            "valid",
            BrowserKind::Chrome,
            Some("Work"),
            "https://example.test/a",
            None,
        ),
        colored_observation(
            "missing-profile",
            BrowserKind::Chrome,
            None,
            "https://example.test/b",
            None,
        ),
        colored_observation(
            "unsafe-url",
            BrowserKind::Chrome,
            Some("Work"),
            "javascript:alert(1)",
            None,
        ),
    ]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    assert!(plan.items[0]
        .proposed_action
        .contains("Reuse the existing Google Chrome tab"));
    assert_eq!(plan.items[1].disposition, RestoreDisposition::Unavailable);
    assert!(plan.items[1]
        .reason
        .as_deref()
        .unwrap()
        .contains("profile identity"));
    assert_eq!(plan.items[2].disposition, RestoreDisposition::Unavailable);
    assert!(plan.items[2].reason.as_deref().unwrap().contains("scheme"));
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 0);
    assert_eq!(inspector.apply_group_calls.load(Ordering::SeqCst), 0);
    assert_eq!(inspector.open_window_calls.load(Ordering::SeqCst), 0);

    engine.cancel_plan(&plan).unwrap();
    let error = engine
        .confirm(&plan, confirmation(&plan))
        .expect_err("cancelled previews cannot execute");
    assert!(matches!(error, CoreError::InvalidInput(_)));
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 0);

    let missing_engine = engine_with_adapter(Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector.clone(),
        Arc::new(FakeInstallation::missing(AppKind::Chrome)),
    )));
    let missing_plan = missing_engine.build_plan(&[colored_observation(
        "missing-install",
        BrowserKind::Chrome,
        Some("Work"),
        "https://example.test/a",
        None,
    )]);
    assert_eq!(
        missing_plan.items[0].disposition,
        RestoreDisposition::Unavailable
    );
    assert!(missing_plan.items[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("installation was not found"));
}

#[test]
fn existing_tab_groups_are_preserved_or_applied_without_duplicate_tabs() {
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeBrowserInspector::with_tab_groups());
    inspector.add_tab(tab(
        BrowserKind::Chrome,
        "Work",
        "window-1",
        "tab-grouped",
        "https://example.test/grouped",
        Some("Research"),
    ));
    let adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector.clone(),
        Arc::new(FakeInstallation::both_installed()),
    ));
    let engine = engine_with_adapter(adapter);
    let observation = colored_observation(
        "grouped",
        BrowserKind::Chrome,
        Some("Work"),
        "https://example.test/grouped",
        Some("Research"),
    );
    let plan = engine.build_plan(std::slice::from_ref(&observation));
    assert!(plan.items[0].reason.is_none());
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("\"tab_group_mode\":\"preserve_existing\""));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].message.contains("tab group preserved"));
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.apply_group_calls.load(Ordering::SeqCst), 0);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 1);

    let read_only_groups = Arc::new(FakeBrowserInspector::new());
    read_only_groups.add_tab(tab(
        BrowserKind::Chrome,
        "Work",
        "window-1",
        "tab-already-grouped",
        "https://example.test/grouped",
        Some("Research"),
    ));
    let reader_adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        read_only_groups.clone(),
        Arc::new(FakeInstallation::both_installed()),
    ));
    let reader_engine = engine_with_adapter(reader_adapter);
    let plan = reader_engine.build_plan(std::slice::from_ref(&observation));
    assert!(plan.items[0].reason.is_none());
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("preserve_existing"));
    let report = reader_engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].message.contains("tab group preserved"));

    let ungrouped = Arc::new(FakeBrowserInspector::with_tab_groups());
    ungrouped.add_tab(tab(
        BrowserKind::Chrome,
        "Work",
        "window-1",
        "tab-ungrouped",
        "https://example.test/grouped",
        None,
    ));
    let group_adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        ungrouped.clone(),
        Arc::new(FakeInstallation::both_installed()),
    ));
    let group_engine = engine_with_adapter(group_adapter);
    let plan = group_engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("apply_to_existing"));
    let report = group_engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(ungrouped.apply_group_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        ungrouped.state.lock().unwrap().tabs[0].tab_group.as_deref(),
        Some("Research")
    );
}

#[test]
fn matched_window_receives_tab_and_is_reused_before_launching() {
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeBrowserInspector::with_window_open());
    inspector.add_window(window(BrowserKind::Edge, "Work", "wrong-browser"));
    inspector.add_window(window(BrowserKind::Chrome, "Personal", "wrong-profile"));
    inspector.add_window(window(BrowserKind::Chrome, "Work", "matched-window"));
    let adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector.clone(),
        Arc::new(FakeInstallation::both_installed()),
    ));
    let engine = engine_with_adapter(adapter);
    let plan = engine.build_plan(&[colored_observation(
        "reuse-window",
        BrowserKind::Chrome,
        Some("Work"),
        "https://example.test/window",
        Some("Research"),
    )]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("\"action\":\"reuse_window\""));
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.open_window_calls.load(Ordering::SeqCst), 0);

    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.open_window_calls.load(Ordering::SeqCst), 1);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 1);
    assert_eq!(inspector.apply_group_calls.load(Ordering::SeqCst), 0);
    let state = inspector.state.lock().unwrap();
    assert_eq!(state.tabs.len(), 1);
    assert_eq!(state.tabs[0].window_id, "matched-window");
    assert_eq!(state.tabs[0].profile, "Work");
    assert_eq!(state.tabs[0].tab_group.as_deref(), Some("Research"));
}

#[test]
fn launch_uses_adapted_bounds_and_restores_available_tab_group() {
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeBrowserInspector::with_tab_groups());
    let inspector_for_launch = inspector.clone();
    launcher.set_on_launch(Arc::new(move |_spec| {
        inspector_for_launch.add_tab(tab(
            BrowserKind::Chrome,
            "Work",
            "launched-window",
            "launched-tab",
            "https://example.test/display",
            None,
        ));
    }));
    let historical_displays = vec![
        display("primary", 0, 0, 1920, 1080, 1.0, true),
        display("secondary", 1920, 0, 1920, 1080, 1.0, false),
    ];
    let current_displays = vec![display("primary", 0, 0, 1920, 1080, 1.0, true)];
    let adapter = Arc::new(
        BrowserAdapter::chrome(
            launcher.clone(),
            inspector.clone(),
            Arc::new(FakeInstallation::both_installed()),
        )
        .with_display_topology(Arc::new(StaticDisplayTopology::new(
            current_displays.clone(),
        ))),
    );
    let mut observation = colored_observation(
        "display",
        BrowserKind::Chrome,
        Some("Work"),
        "https://example.test/display",
        Some("Research"),
    );
    observation.payload = serde_json::json!({
        "bounds": WindowBounds {
            x: 2100,
            y: 120,
            width: 1200,
            height: 800,
        },
        "historical_displays": historical_displays,
    });
    let engine = engine_with_adapter(adapter);
    let plan = engine.build_plan(&[observation]);
    let state: serde_json::Value =
        serde_json::from_str(plan.items[0].current_state.as_deref().unwrap()).unwrap();
    let adapted: WindowBounds = serde_json::from_value(state["adapted_bounds"].clone()).unwrap();
    assert_eq!(
        adapted,
        WindowBounds {
            x: 360,
            y: 140,
            width: 1200,
            height: 800,
        }
    );
    assert!(bounds_visible_on_any_display(adapted, &current_displays));

    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(launcher.attempts(), 1);
    let args = arg_strings(&launcher.commands()[0]);
    assert!(args.contains(&"--window-position=360,140".into()));
    assert!(args.contains(&"--window-size=1200,800".into()));
    assert_eq!(inspector.apply_group_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        inspector.state.lock().unwrap().tabs[0].tab_group.as_deref(),
        Some("Research")
    );
}

fn display(
    id: &str,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
    primary: bool,
) -> DisplayInfo {
    DisplayInfo {
        id: id.into(),
        bounds: Some(WindowBounds {
            x,
            y,
            width,
            height,
        }),
        scale_factor: Some(scale),
        primary,
    }
}

#[test]
fn one_item_failure_does_not_abort_others_and_plan_is_not_reused() {
    let launcher = Arc::new(RecordingLauncher::default());
    launcher.set_fail_contains("first.example");
    let adapter = Arc::new(BrowserAdapter::edge(
        launcher.clone(),
        Arc::new(FakeBrowserInspector::new()),
        Arc::new(FakeInstallation::both_installed()),
    ));
    let engine = engine_with_adapter(adapter);
    let plan = engine.build_plan(&[
        colored_observation(
            "first",
            BrowserKind::Edge,
            Some("Work"),
            "https://first.example/",
            None,
        ),
        colored_observation(
            "second",
            BrowserKind::Edge,
            Some("Work"),
            "https://second.example/",
            None,
        ),
    ]);
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Failed);
    assert_eq!(report.results[1].status, RestoreStatus::Succeeded);
    assert_eq!(
        report.counts(),
        thendock_restore::RestoreReportCounts {
            succeeded: 1,
            skipped: 0,
            failed: 1,
            unknown: 0,
        }
    );
    assert_eq!(launcher.attempts(), 2);
    assert_eq!(launcher.commands().len(), 1);
    assert!(launcher.commands()[0]
        .display_command()
        .contains("second.example"));

    let duplicate = engine
        .confirm(&plan, confirmation(&plan))
        .expect_err("a plan can only be confirmed once");
    assert!(matches!(duplicate, CoreError::InvalidInput(_)));
    assert_eq!(launcher.attempts(), 2);
}

#[test]
fn timeout_verifies_once_and_unknown_is_not_blindly_retried() {
    let config = RestoreEngineConfig {
        item_timeout: Duration::from_millis(50),
        ..RestoreEngineConfig::default()
    };
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeBrowserInspector::new());
    let inspector_for_launch = inspector.clone();
    launcher.set_on_launch(Arc::new(move |_spec| {
        inspector_for_launch.add_tab(tab(
            BrowserKind::Chrome,
            "Work",
            "slow-window",
            "slow-tab",
            "https://slow.example/confirmed",
            None,
        ));
        thread::sleep(Duration::from_millis(180));
    }));
    let adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector.clone(),
        Arc::new(FakeInstallation::both_installed()),
    ));
    let engine = engine_with_adapter(adapter).with_config(config.clone());
    let plan = engine.build_plan(&[colored_observation(
        "confirmed",
        BrowserKind::Chrome,
        Some("Work"),
        "https://slow.example/confirmed",
        None,
    )]);
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert!(report.results[0]
        .message
        .to_ascii_lowercase()
        .contains("verification confirmed"));
    assert_eq!(launcher.attempts(), 1);

    let unresolved_launcher = Arc::new(RecordingLauncher::default());
    unresolved_launcher.set_on_launch(Arc::new(|_spec| {
        thread::sleep(Duration::from_millis(180));
    }));
    let unresolved_adapter = Arc::new(BrowserAdapter::edge(
        unresolved_launcher.clone(),
        Arc::new(FakeBrowserInspector::new()),
        Arc::new(FakeInstallation::both_installed()),
    ));
    let unresolved_engine = engine_with_adapter(unresolved_adapter).with_config(config);
    let plan = unresolved_engine.build_plan(&[colored_observation(
        "unresolved",
        BrowserKind::Edge,
        Some("Work"),
        "https://slow.example/unresolved",
        None,
    )]);
    let report = unresolved_engine
        .confirm(&plan, confirmation(&plan))
        .unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Unknown);
    assert!(!report.results[0].verified);
    assert!(report.results[0].message.contains("inspect"));
    assert_eq!(unresolved_launcher.attempts(), 1);
}

#[test]
fn inspector_outage_degrades_to_one_launch_without_false_verification() {
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeBrowserInspector::new());
    inspector.set_fail_inspect("synthetic inspector outage");
    let adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector,
        Arc::new(FakeInstallation::both_installed()),
    ));
    let engine = engine_with_adapter(adapter);
    let plan = engine.build_plan(&[colored_observation(
        "degraded",
        BrowserKind::Chrome,
        Some("Work"),
        "https://example.test/degraded",
        Some("Research"),
    )]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    let reason = plan.items[0].reason.as_deref().unwrap();
    assert!(reason.contains("could not be inspected"));
    assert!(reason.contains("tab groups"));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(!report.results[0].verified);
    assert!(report.results[0].message.contains("could not be verified"));
    assert_eq!(launcher.attempts(), 1);
}

#[test]
fn failed_tab_group_change_is_unknown_and_not_retried() {
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeBrowserInspector::with_tab_groups());
    inspector.add_tab(tab(
        BrowserKind::Chrome,
        "Work",
        "window-1",
        "tab-1",
        "https://example.test/group-failure",
        None,
    ));
    inspector.set_fail_group("synthetic group failure");
    let adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector.clone(),
        Arc::new(FakeInstallation::both_installed()),
    ));
    let engine = engine_with_adapter(adapter);
    let plan = engine.build_plan(&[colored_observation(
        "group-failure",
        BrowserKind::Chrome,
        Some("Work"),
        "https://example.test/group-failure",
        Some("Research"),
    )]);
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Unknown);
    assert!(!report.results[0].verified);
    assert!(report.results[0].message.contains("inspect"));
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.apply_group_calls.load(Ordering::SeqCst), 1);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 0);
}
