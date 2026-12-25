use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use thendock_core::{
    Capabilities, CoreError, CoreResult, GitEvidence, Observation, RestoreAdapter,
    RestoreConfirmation, RestorePlan, RestoreStatus, RestoreTarget, SourceKind, SourceRef,
};
use thendock_restore::{
    file_metadata_evidence, AppKind, BrowserAdapter, BrowserKind, BrowserOsBackend,
    BrowserOsSnapshot, BrowserOsTab, BrowserOsWindow, BrowserSessionInspector, BrowserSessionQuery,
    BrowserTabState, CommandSpec, EditorOsBackend, EditorOsProfile, EditorOsSnapshot,
    EditorOsWindow, EditorPosition, EditorSessionInspector, EditorWindowState, FileKind,
    FileMetadata, FileProbe, FileProbeResult, InstallationInfo, InstallationProbe, LaunchOutcome,
    NativeBrowserInspector, NativeEditorInspector, OpenEditorFile, ProcessLauncher, RestoreEngine,
    SystemFileProbe, SystemVersionProbe, VSCodeAdapter,
};

const TIMEOUT: Duration = Duration::from_millis(200);
const SLOW_BACKEND: Duration = Duration::from_millis(600);

struct FakeInstallation;

impl InstallationProbe for FakeInstallation {
    fn probe(&self, app: AppKind) -> CoreResult<InstallationInfo> {
        let executable = match app {
            AppKind::Chrome => "C:/synthetic/chrome.exe",
            AppKind::Edge => "C:/synthetic/msedge.exe",
            AppKind::DoubaoBrowser => "C:/synthetic/DoubaoBrowser.exe",
            AppKind::VSCode => "C:/synthetic/Code.exe",
            AppKind::VSCodeInsiders => "C:/synthetic/Code - Insiders.exe",
            AppKind::Zed => "C:/synthetic/zed.exe",
            AppKind::Obsidian => "C:/synthetic/Obsidian.exe",
            AppKind::Zotero => "C:/synthetic/zotero.exe",
            AppKind::FileExplorer => "C:/Windows/explorer.exe",
            AppKind::Blender => "C:/synthetic/blender.exe",
            AppKind::AutodeskFusion => "C:/synthetic/Fusion360.exe",
            AppKind::BambuStudio => "C:/synthetic/bambu-studio.exe",
            AppKind::Lightroom => "C:/synthetic/Lightroom.exe",
            AppKind::TeXworks => "C:/synthetic/texworks.exe",
        };
        Ok(InstallationInfo::installed(
            PathBuf::from(executable),
            Some("synthetic".into()),
            "test",
        ))
    }
}

#[derive(Default)]
struct RecordingLauncher {
    calls: Mutex<Vec<CommandSpec>>,
    attempts: AtomicUsize,
}

impl RecordingLauncher {
    fn commands(&self) -> Vec<CommandSpec> {
        self.calls.lock().unwrap().clone()
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }
}

impl ProcessLauncher for RecordingLauncher {
    fn launch(&self, spec: &CommandSpec) -> CoreResult<LaunchOutcome> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        self.calls.lock().unwrap().push(spec.clone());
        Ok(LaunchOutcome::started(Some(4100)))
    }
}

#[derive(Clone, Copy)]
enum FocusOutcome {
    Ok,
    NotFound,
}

struct FakeBrowserOsBackend {
    fallback: Mutex<BrowserOsSnapshot>,
    snapshots: Mutex<VecDeque<BrowserOsSnapshot>>,
    delay: Mutex<Duration>,
    focus_outcome: Mutex<FocusOutcome>,
    focused_tabs: Mutex<Vec<BrowserTabState>>,
    inspect_calls: AtomicUsize,
    focus_calls: AtomicUsize,
}

impl FakeBrowserOsBackend {
    fn new(snapshot: BrowserOsSnapshot) -> Self {
        Self {
            fallback: Mutex::new(snapshot),
            snapshots: Mutex::new(VecDeque::new()),
            delay: Mutex::new(Duration::ZERO),
            focus_outcome: Mutex::new(FocusOutcome::Ok),
            focused_tabs: Mutex::new(Vec::new()),
            inspect_calls: AtomicUsize::new(0),
            focus_calls: AtomicUsize::new(0),
        }
    }

    fn sequence(snapshots: impl IntoIterator<Item = BrowserOsSnapshot>) -> Self {
        let backend = Self::new(BrowserOsSnapshot::default());
        *backend.snapshots.lock().unwrap() = snapshots.into_iter().collect();
        backend
    }

    fn set_delay(&self, delay: Duration) {
        *self.delay.lock().unwrap() = delay;
    }

    fn set_focus_outcome(&self, outcome: FocusOutcome) {
        *self.focus_outcome.lock().unwrap() = outcome;
    }
}

impl BrowserOsBackend for FakeBrowserOsBackend {
    fn inspect(&self, _browser: BrowserKind) -> CoreResult<BrowserOsSnapshot> {
        self.inspect_calls.fetch_add(1, Ordering::SeqCst);
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            thread::sleep(delay);
        }
        if let Some(snapshot) = self.snapshots.lock().unwrap().pop_front() {
            return Ok(snapshot);
        }
        Ok(self.fallback.lock().unwrap().clone())
    }

    fn focus_tab(&self, _tab: &BrowserTabState) -> CoreResult<()> {
        self.focus_calls.fetch_add(1, Ordering::SeqCst);
        self.focused_tabs.lock().unwrap().push(_tab.clone());
        match *self.focus_outcome.lock().unwrap() {
            FocusOutcome::Ok => Ok(()),
            FocusOutcome::NotFound => Err(CoreError::NotFound("synthetic tab disappeared".into())),
        }
    }
}

struct FakeEditorOsBackend {
    fallback: Mutex<EditorOsSnapshot>,
    snapshots: Mutex<VecDeque<EditorOsSnapshot>>,
    delay: Mutex<Duration>,
    fail_next_focus: AtomicBool,
    focused_windows: Mutex<Vec<String>>,
    focus_calls: AtomicUsize,
    place_calls: AtomicUsize,
    inspect_calls: AtomicUsize,
}

impl FakeEditorOsBackend {
    fn new(snapshot: EditorOsSnapshot) -> Self {
        Self {
            fallback: Mutex::new(snapshot),
            snapshots: Mutex::new(VecDeque::new()),
            delay: Mutex::new(Duration::ZERO),
            fail_next_focus: AtomicBool::new(false),
            focused_windows: Mutex::new(Vec::new()),
            focus_calls: AtomicUsize::new(0),
            place_calls: AtomicUsize::new(0),
            inspect_calls: AtomicUsize::new(0),
        }
    }

    fn set_delay(&self, delay: Duration) {
        *self.delay.lock().unwrap() = delay;
    }

    fn fail_next_focus(&self) {
        self.fail_next_focus.store(true, Ordering::SeqCst);
    }
}

impl EditorOsBackend for FakeEditorOsBackend {
    fn inspect(&self) -> CoreResult<EditorOsSnapshot> {
        self.inspect_calls.fetch_add(1, Ordering::SeqCst);
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            thread::sleep(delay);
        }
        if let Some(snapshot) = self.snapshots.lock().unwrap().pop_front() {
            return Ok(snapshot);
        }
        Ok(self.fallback.lock().unwrap().clone())
    }

    fn focus_window(&self, window: &EditorWindowState) -> CoreResult<()> {
        self.focus_calls.fetch_add(1, Ordering::SeqCst);
        self.focused_windows
            .lock()
            .unwrap()
            .push(window.window_id.clone());
        if self.fail_next_focus.swap(false, Ordering::SeqCst) {
            return Err(CoreError::NotFound(
                "synthetic editor window disappeared".into(),
            ));
        }
        Ok(())
    }

    fn place_window(
        &self,
        _window: &EditorWindowState,
        _bounds: thendock_core::WindowBounds,
    ) -> CoreResult<()> {
        self.place_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn browser_observation(id: &str, kind: BrowserKind, profile: &str, url: &str) -> Observation {
    Observation {
        id: id.into(),
        device_id: "device-synthetic".into(),
        source: SourceRef::new(SourceKind::Browser, kind.adapter_id()),
        object_id: format!("url:{id}"),
        observed_at: Utc::now(),
        recorded_at: Utc::now(),
        capabilities: Capabilities::unknown(),
        title: Some(format!("synthetic {id}")),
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
            profile: Some(profile.into()),
            ..RestoreTarget::default()
        }),
        payload: serde_json::json!({}),
    }
}

fn browser_tab(
    _browser: BrowserKind,
    _profile: &str,
    _window_id: &str,
    tab_id: &str,
    url: &str,
) -> BrowserOsTab {
    BrowserOsTab {
        tab_id: tab_id.into(),
        url: Some(url.into()),
        tab_group: None,
    }
}

fn browser_window(
    browser: BrowserKind,
    window_id: &str,
    profile: Option<&str>,
    tabs: Option<Vec<BrowserOsTab>>,
) -> BrowserOsWindow {
    BrowserOsWindow {
        browser: Some(browser),
        window_id: window_id.into(),
        profile: profile.map(str::to_owned),
        tabs,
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

fn synthetic_version(path: &Path) -> serde_json::Value {
    let FileProbeResult::Present(metadata) = SystemFileProbe.probe(path).unwrap() else {
        panic!("synthetic file metadata must be present");
    };
    serde_json::to_value(file_metadata_evidence(&metadata)).unwrap()
}

fn editor_observation(
    id: &str,
    profile: Option<&str>,
    workspace_root: Option<&Path>,
    file: Option<(&Path, Option<(u32, u32)>)>,
) -> Observation {
    let mut metadata = serde_json::Map::new();
    if let Some((path, position)) = file {
        let mut entry = serde_json::Map::new();
        entry.insert("path".into(), serde_json::json!(path.display().to_string()));
        entry.insert("version".into(), synthetic_version(path));
        if let Some((line, column)) = position {
            entry.insert(
                "position".into(),
                serde_json::json!({"line": line, "column": column}),
            );
        }
        metadata.insert(
            "files".into(),
            serde_json::Value::Array(vec![serde_json::Value::Object(entry)]),
        );
    }
    let target = if let Some(root) = workspace_root {
        RestoreTarget {
            kind: "workspace".into(),
            value: root.display().to_string(),
            profile: profile.map(str::to_owned),
            metadata: serde_json::Value::Object(metadata),
            ..RestoreTarget::default()
        }
    } else {
        RestoreTarget {
            kind: "file".into(),
            value: file
                .map(|(path, _)| path.display().to_string())
                .unwrap_or_default(),
            profile: profile.map(str::to_owned),
            position: file.and_then(|(_, position)| {
                position.map(|(line, column)| serde_json::json!({"line": line, "column": column}))
            }),
            metadata: serde_json::Value::Object(metadata),
            ..RestoreTarget::default()
        }
    };
    Observation {
        id: id.into(),
        device_id: "device-synthetic".into(),
        source: SourceRef::new(SourceKind::Editor, "vscode"),
        object_id: format!("object-{id}"),
        observed_at: Utc::now(),
        recorded_at: Utc::now(),
        capabilities: Capabilities::unknown(),
        title: Some(format!("synthetic {id}")),
        app: Some("Visual Studio Code".into()),
        project: None,
        uri: None,
        searchable_text: None,
        version: None,
        git: None,
        restore: Some(target),
        payload: serde_json::json!({}),
    }
}

#[test]
fn native_browser_reuses_only_the_verified_browser_profile_and_tab() {
    let url = "https://example.test/shared";
    let snapshot = BrowserOsSnapshot {
        windows: vec![
            browser_window(
                BrowserKind::Chrome,
                "chrome-personal",
                Some("Personal"),
                Some(vec![browser_tab(
                    BrowserKind::Chrome,
                    "Personal",
                    "chrome-personal",
                    "personal-tab",
                    url,
                )]),
            ),
            browser_window(
                BrowserKind::Edge,
                "edge-work",
                Some("Work"),
                Some(vec![browser_tab(
                    BrowserKind::Edge,
                    "Work",
                    "edge-work",
                    "edge-tab",
                    url,
                )]),
            ),
            browser_window(
                BrowserKind::Chrome,
                "chrome-work",
                Some("Work"),
                Some(vec![browser_tab(
                    BrowserKind::Chrome,
                    "Work",
                    "chrome-work",
                    "work-tab",
                    url,
                )]),
            ),
        ],
    };
    let backend = Arc::new(FakeBrowserOsBackend::new(snapshot));
    let inspector = Arc::new(NativeBrowserInspector::new(backend.clone(), TIMEOUT));
    let launcher = Arc::new(RecordingLauncher::default());
    let adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector,
        Arc::new(FakeInstallation),
    ));
    let engine = RestoreEngine::new(vec![adapter as Arc<dyn RestoreAdapter>]);
    let observation = browser_observation("work", BrowserKind::Chrome, "Work", url);

    let plan = engine.build_plan(std::slice::from_ref(&observation));
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("\"action\":\"reuse_tab\""));
    assert!(plan.items[0].reason.is_none());
    assert_eq!(launcher.attempts(), 0);

    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(launcher.attempts(), 0);
    assert!(backend.inspect_calls.load(Ordering::SeqCst) > 0);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
    let focused = backend.focused_tabs.lock().unwrap();
    assert_eq!(focused[0].browser, BrowserKind::Chrome);
    assert_eq!(focused[0].profile, "Work");
    assert_eq!(focused[0].tab_id, "work-tab");
}

#[test]
fn native_browser_without_uia_degrades_without_claiming_verified_reuse() {
    let url = "https://example.test/no-uia";
    let backend = Arc::new(FakeBrowserOsBackend::new(BrowserOsSnapshot {
        windows: vec![browser_window(
            BrowserKind::Chrome,
            "chrome-work",
            Some("Work"),
            None,
        )],
    }));
    let inspector = Arc::new(NativeBrowserInspector::new(backend, TIMEOUT));
    let launcher = Arc::new(RecordingLauncher::default());
    let adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector,
        Arc::new(FakeInstallation),
    ));
    let engine = RestoreEngine::new(vec![adapter as Arc<dyn RestoreAdapter>]);
    let observation = browser_observation("no-uia", BrowserKind::Chrome, "Work", url);

    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("could not be inspected"));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(!report.results[0].verified);
    assert!(report.results[0].message.contains("could not be verified"));
    assert_eq!(launcher.attempts(), 1);
    let args = arg_strings(&launcher.commands()[0]);
    assert!(args.contains(&"--profile-directory=Work".into()));
    assert!(args.contains(&"--new-tab".into()));
    assert!(args.contains(&url.into()));
}

#[test]
fn native_browser_does_not_guess_unknown_profile_or_tab_url() {
    let url = "https://example.test/unknown";
    let query = BrowserSessionQuery {
        browser: BrowserKind::Chrome,
        profile: "Work".into(),
        url: url.into(),
        window_id: None,
    };
    let cases = vec![
        browser_window(
            BrowserKind::Chrome,
            "unknown-profile",
            None,
            Some(vec![browser_tab(
                BrowserKind::Chrome,
                "Work",
                "unknown-profile",
                "tab",
                url,
            )]),
        ),
        browser_window(
            BrowserKind::Chrome,
            "unknown-url",
            Some("Work"),
            Some(vec![BrowserOsTab {
                tab_id: "tab".into(),
                url: None,
                tab_group: None,
            }]),
        ),
        browser_window(
            BrowserKind::Chrome,
            "no-tabs",
            Some("Work"),
            Some(Vec::new()),
        ),
    ];
    for window in cases {
        let inspector = NativeBrowserInspector::new(
            Arc::new(FakeBrowserOsBackend::new(BrowserOsSnapshot {
                windows: vec![window],
            })),
            TIMEOUT,
        );
        assert!(matches!(
            inspector.inspect(&query),
            Err(CoreError::Unavailable(_))
        ));
    }

    let inspector = NativeBrowserInspector::new(
        Arc::new(FakeBrowserOsBackend::new(BrowserOsSnapshot {
            windows: vec![browser_window(
                BrowserKind::Chrome,
                "known-other-profile",
                Some("Personal"),
                Some(vec![browser_tab(
                    BrowserKind::Chrome,
                    "Personal",
                    "known-other-profile",
                    "personal-tab",
                    url,
                )]),
            )],
        })),
        TIMEOUT,
    );
    let state = inspector.inspect(&query).unwrap();
    assert!(state.tabs.is_empty());
    assert!(state.windows.is_empty());
}

#[test]
fn native_browser_window_disappearing_before_execute_reopens_instead_of_reusing() {
    let url = "https://example.test/disappeared";
    let snapshot = BrowserOsSnapshot {
        windows: vec![browser_window(
            BrowserKind::Chrome,
            "chrome-work",
            Some("Work"),
            Some(vec![browser_tab(
                BrowserKind::Chrome,
                "Work",
                "chrome-work",
                "tab",
                url,
            )]),
        )],
    };
    let backend = Arc::new(FakeBrowserOsBackend::sequence([
        snapshot.clone(),
        snapshot,
        BrowserOsSnapshot::default(),
    ]));
    let inspector = Arc::new(NativeBrowserInspector::new(backend.clone(), TIMEOUT));
    let launcher = Arc::new(RecordingLauncher::default());
    let adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector,
        Arc::new(FakeInstallation),
    ));
    let engine = RestoreEngine::new(vec![adapter as Arc<dyn RestoreAdapter>]);
    let observation = browser_observation("disappeared", BrowserKind::Chrome, "Work", url);

    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("\"action\":\"reuse_tab\""));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(!report.results[0].verified);
    assert_eq!(launcher.attempts(), 1);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 0);
    assert!(arg_strings(&launcher.commands()[0]).contains(&"--profile-directory=Work".into()));
}

#[test]
fn native_browser_tab_disappearing_before_focus_is_unknown() {
    let url = "https://example.test/stale-tab";
    let snapshot = BrowserOsSnapshot {
        windows: vec![browser_window(
            BrowserKind::Chrome,
            "chrome-work",
            Some("Work"),
            Some(vec![browser_tab(
                BrowserKind::Chrome,
                "Work",
                "chrome-work",
                "tab",
                url,
            )]),
        )],
    };
    let backend = Arc::new(FakeBrowserOsBackend::sequence([
        snapshot.clone(),
        snapshot.clone(),
        snapshot,
        BrowserOsSnapshot::default(),
    ]));
    let inspector = Arc::new(NativeBrowserInspector::new(backend.clone(), TIMEOUT));
    let launcher = Arc::new(RecordingLauncher::default());
    let adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector,
        Arc::new(FakeInstallation),
    ));
    let engine = RestoreEngine::new(vec![adapter as Arc<dyn RestoreAdapter>]);
    let observation = browser_observation("stale-tab", BrowserKind::Chrome, "Work", url);

    let plan = engine.build_plan(&[observation]);
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Unknown);
    assert!(!report.results[0].verified);
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn native_browser_focus_failure_is_confirmed_by_reinspection_without_relaunch() {
    let url = "https://example.test/focus-failed";
    let snapshot = BrowserOsSnapshot {
        windows: vec![browser_window(
            BrowserKind::Chrome,
            "chrome-work",
            Some("Work"),
            Some(vec![browser_tab(
                BrowserKind::Chrome,
                "Work",
                "chrome-work",
                "tab",
                url,
            )]),
        )],
    };
    let backend = Arc::new(FakeBrowserOsBackend::new(snapshot));
    backend.set_focus_outcome(FocusOutcome::NotFound);
    let inspector = Arc::new(NativeBrowserInspector::new(backend.clone(), TIMEOUT));
    let launcher = Arc::new(RecordingLauncher::default());
    let adapter = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        inspector,
        Arc::new(FakeInstallation),
    ));
    let engine = RestoreEngine::new(vec![adapter as Arc<dyn RestoreAdapter>]);
    let observation = browser_observation("focus-failed", BrowserKind::Chrome, "Work", url);

    let plan = engine.build_plan(&[observation]);
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert!(report.results[0]
        .message
        .contains("Verification confirmed completion"));
    assert_eq!(launcher.attempts(), 0);
    assert!(backend.inspect_calls.load(Ordering::SeqCst) > 0);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn native_inspection_timeout_degrades_one_item_without_failing_the_next() {
    let slow_url = "https://slow.example/restore";
    let fast_url = "https://fast.example/restore";
    let slow_backend = Arc::new(FakeBrowserOsBackend::new(BrowserOsSnapshot::default()));
    slow_backend.set_delay(SLOW_BACKEND);
    let slow_inspector = Arc::new(NativeBrowserInspector::new(slow_backend, TIMEOUT));
    let query = BrowserSessionQuery {
        browser: BrowserKind::Chrome,
        profile: "Work".into(),
        url: slow_url.into(),
        window_id: None,
    };
    let started = Instant::now();
    assert!(matches!(
        slow_inspector.inspect(&query),
        Err(CoreError::Unavailable(_))
    ));
    assert!(started.elapsed() < SLOW_BACKEND);

    let fast_backend = Arc::new(FakeBrowserOsBackend::new(BrowserOsSnapshot {
        windows: vec![browser_window(
            BrowserKind::Edge,
            "edge-work",
            Some("Work"),
            Some(vec![browser_tab(
                BrowserKind::Edge,
                "Work",
                "edge-work",
                "fast-tab",
                fast_url,
            )]),
        )],
    }));
    // The slow item intentionally exercises the 40 ms timeout. The healthy
    // next item must not inherit that tiny budget and time out under parallel
    // workspace test scheduling.
    let fast_inspector = Arc::new(NativeBrowserInspector::new(
        fast_backend.clone(),
        Duration::from_secs(1),
    ));
    let launcher = Arc::new(RecordingLauncher::default());
    let chrome = Arc::new(BrowserAdapter::chrome(
        launcher.clone(),
        slow_inspector,
        Arc::new(FakeInstallation),
    ));
    let edge = Arc::new(BrowserAdapter::edge(
        launcher.clone(),
        fast_inspector,
        Arc::new(FakeInstallation),
    ));
    let engine = RestoreEngine::new(vec![
        chrome as Arc<dyn RestoreAdapter>,
        edge as Arc<dyn RestoreAdapter>,
    ]);
    let plan = engine.build_plan(&[
        browser_observation("slow", BrowserKind::Chrome, "Work", slow_url),
        browser_observation("fast", BrowserKind::Edge, "Work", fast_url),
    ]);
    assert!(plan.items[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("could not be inspected"));
    assert!(plan.items[1]
        .current_state
        .as_deref()
        .unwrap()
        .contains("\"action\":\"reuse_tab\""));

    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(!report.results[0].verified);
    assert_eq!(report.results[1].status, RestoreStatus::Succeeded);
    assert!(report.results[1].verified);
    assert_eq!(launcher.attempts(), 1);
    assert!(launcher.commands()[0]
        .display_command()
        .contains("slow.example"));
    assert_eq!(fast_backend.focus_calls.load(Ordering::SeqCst), 1);
}

fn editor_adapter(
    backend: Arc<FakeEditorOsBackend>,
    launcher: Arc<RecordingLauncher>,
) -> VSCodeAdapter {
    VSCodeAdapter::new(
        launcher,
        Arc::new(NativeEditorInspector::new(backend, TIMEOUT)),
        Arc::new(FakeInstallation),
        Arc::new(SystemFileProbe),
        Arc::new(SystemVersionProbe::default().with_content_hash(true)),
    )
    .with_new_window_verification(Duration::from_millis(50), Duration::from_millis(1))
}

#[test]
fn production_system_constructors_wire_native_adapters_without_side_effects() {
    assert_eq!(
        BrowserAdapter::system(BrowserKind::Chrome).adapter_id(),
        "chrome"
    );
    assert_eq!(BrowserAdapter::chrome_system().adapter_id(), "chrome");
    assert_eq!(BrowserAdapter::edge_system().adapter_id(), "edge");
    assert_eq!(VSCodeAdapter::system().adapter_id(), "vscode");
}

#[test]
fn native_editor_reuses_the_verified_profile_workspace_and_position() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let file = root.join("src").join("main.rs");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "synthetic editor line\n".repeat(12)).unwrap();
    let position = (12, 4);
    let observation = editor_observation(
        "reuse",
        Some("Work"),
        Some(&root),
        Some((&file, Some(position))),
    );
    let open = OpenEditorFile {
        path: file.clone(),
        position: Some(EditorPosition {
            line: position.0,
            column: position.1,
        }),
    };
    let backend = Arc::new(FakeEditorOsBackend::new(EditorOsSnapshot {
        windows: vec![
            EditorOsWindow {
                window_id: "hwnd:2:pid:22".into(),
                profile: EditorOsProfile::Named("Personal".into()),
                workspace_root: Some(root.clone()),
                workspace_file: None,
                open_files: vec![open.clone()],
            },
            EditorOsWindow {
                window_id: "hwnd:1:pid:11".into(),
                profile: EditorOsProfile::Named("Work".into()),
                workspace_root: Some(root.clone()),
                workspace_file: None,
                open_files: vec![open],
            },
        ],
    }));
    let launcher = Arc::new(RecordingLauncher::default());
    let engine = RestoreEngine::new(vec![
        Arc::new(editor_adapter(backend.clone(), launcher.clone())) as Arc<dyn RestoreAdapter>,
    ]);

    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("\"reuse_mode\":\"reuse_existing\""));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(launcher.attempts(), 0);
    assert!(backend.inspect_calls.load(Ordering::SeqCst) > 0);
    assert_eq!(backend.place_calls.load(Ordering::SeqCst), 0);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        backend.focused_windows.lock().unwrap().as_slice(),
        &["hwnd:1:pid:11".to_owned()]
    );
}

#[test]
fn native_editor_without_verified_window_facts_reopens_current_file_with_goto() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("main.rs");
    fs::write(&file, "synthetic editor line\n".repeat(7)).unwrap();
    let observation = editor_observation("unknown-facts", None, None, Some((&file, Some((7, 3)))));
    let backend = Arc::new(FakeEditorOsBackend::new(EditorOsSnapshot {
        windows: vec![EditorOsWindow {
            window_id: "hwnd:9:pid:90".into(),
            profile: EditorOsProfile::Default,
            workspace_root: None,
            workspace_file: None,
            open_files: Vec::new(),
        }],
    }));
    let launcher = Arc::new(RecordingLauncher::default());
    let engine = RestoreEngine::new(vec![
        Arc::new(editor_adapter(backend.clone(), launcher.clone())) as Arc<dyn RestoreAdapter>,
    ]);

    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("\"reuse_mode\":\"new_window\""));
    assert!(plan.items[0].proposed_action.contains("--new-window"));
    assert!(plan.items[0].proposed_action.contains("--goto"));
    assert!(!plan.items[0].proposed_action.contains("--reuse-window"));

    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(!report.results[0].verified);
    assert!(report.results[0]
        .message
        .contains("could not be uniquely verified"));
    assert_eq!(launcher.attempts(), 1);
    let command = &launcher.commands()[0];
    let args = arg_strings(command);
    assert!(args.contains(&"--new-window".into()));
    assert!(args.contains(&"--goto".into()));
    assert!(args.contains(&format!("{}:7:3", file.display())));
    assert!(!args.iter().any(|arg| arg.contains("--reuse-window")));
}

#[test]
fn native_editor_unknown_profile_degrades_without_guessing_default_profile() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("main.rs");
    fs::write(&file, "synthetic editor line\n".repeat(5)).unwrap();
    let observation = editor_observation("unknown-profile", None, None, Some((&file, None)));
    let backend = Arc::new(FakeEditorOsBackend::new(EditorOsSnapshot {
        windows: vec![EditorOsWindow {
            window_id: "hwnd:8:pid:80".into(),
            profile: EditorOsProfile::Unknown,
            workspace_root: None,
            workspace_file: None,
            open_files: vec![OpenEditorFile {
                path: file.clone(),
                position: None,
            }],
        }],
    }));
    let launcher = Arc::new(RecordingLauncher::default());
    let engine = RestoreEngine::new(vec![
        Arc::new(editor_adapter(backend, launcher.clone())) as Arc<dyn RestoreAdapter>
    ]);

    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("could not be inspected"));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(!report.results[0].verified);
    assert_eq!(launcher.attempts(), 1);
    assert!(arg_strings(&launcher.commands()[0]).contains(&"--new-window".into()));
}

#[test]
fn native_editor_window_disappearing_before_focus_reopens_current_target() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("main.rs");
    fs::write(&file, "synthetic editor line\n".repeat(5)).unwrap();
    let observation =
        editor_observation("window-vanished", None, None, Some((&file, Some((5, 2)))));
    let backend = Arc::new(FakeEditorOsBackend::new(EditorOsSnapshot {
        windows: vec![EditorOsWindow {
            window_id: "hwnd:7:pid:70".into(),
            profile: EditorOsProfile::Default,
            workspace_root: None,
            workspace_file: None,
            open_files: vec![OpenEditorFile {
                path: file.clone(),
                position: Some(EditorPosition { line: 5, column: 2 }),
            }],
        }],
    }));
    backend.fail_next_focus();
    let launcher = Arc::new(RecordingLauncher::default());
    let engine = RestoreEngine::new(vec![
        Arc::new(editor_adapter(backend.clone(), launcher.clone())) as Arc<dyn RestoreAdapter>,
    ]);

    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("\"reuse_mode\":\"reuse_existing\""));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(launcher.attempts(), 1);
    let args = arg_strings(&launcher.commands()[0]);
    assert!(args.contains(&"--new-window".into()));
    assert!(args.contains(&"--goto".into()));
    assert!(args.contains(&format!("{}:5:2", file.display())));
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn native_editor_reports_changed_file_and_git_head_but_only_opens_current_version() {
    let temp = tempfile::tempdir().unwrap();
    let git = temp.path().join(".git");
    fs::create_dir_all(git.join("refs").join("heads")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        git.join("refs").join("heads").join("main"),
        "2222222222222222222222222222222222222222\n",
    )
    .unwrap();
    let file = temp.path().join("src").join("main.rs");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        "synthetic editor line one\nsynthetic editor line two\nsynthetic changed line\n",
    )
    .unwrap();

    let historical = FileMetadata {
        kind: FileKind::File,
        size: 4,
        modified_at: Some(Utc.timestamp_millis_opt(1).unwrap()),
    };
    let mut observation = editor_observation("changed", None, None, Some((&file, Some((3, 2)))));
    observation.version = Some(file_metadata_evidence(&historical));
    observation.git = Some(GitEvidence {
        commit: Some("1111111111111111111111111111111111111111".into()),
        ..GitEvidence::default()
    });
    let backend = Arc::new(FakeEditorOsBackend::new(EditorOsSnapshot::default()));
    let launcher = Arc::new(RecordingLauncher::default());
    let engine = RestoreEngine::new(vec![
        Arc::new(editor_adapter(backend, launcher.clone())) as Arc<dyn RestoreAdapter>
    ]);

    let plan = engine.build_plan(&[observation]);
    let item = &plan.items[0];
    let diff = item.version_diff.as_ref().expect("version diff");
    assert!(diff.changed);
    assert!(diff.summary.contains("file size changed"));
    assert!(diff.summary.contains("Git HEAD changed"));
    assert!(diff.summary.contains("current on-disk version"));
    assert!(item
        .reason
        .as_deref()
        .unwrap()
        .contains("current on-disk version"));
    assert!(item.proposed_action.contains("--new-window"));
    assert!(item.proposed_action.contains("--goto"));

    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert!(!report.results[0].verified);
    assert_eq!(launcher.attempts(), 1);
    let args = arg_strings(&launcher.commands()[0]);
    assert!(args.contains(&"--new-window".into()));
    assert!(args.contains(&"--goto".into()));
    assert!(!args.iter().any(|arg| {
        let lowered = arg.to_ascii_lowercase();
        lowered.contains("checkout") || lowered.contains("reset") || lowered.contains("branch")
    }));
}

#[test]
fn native_editor_inspection_timeout_degrades_to_unverified_current_version() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("main.rs");
    fs::write(&file, "fn main() {}\n").unwrap();
    let observation = editor_observation("slow-editor", None, None, Some((&file, None)));
    let backend = Arc::new(FakeEditorOsBackend::new(EditorOsSnapshot::default()));
    backend.set_delay(SLOW_BACKEND);
    let inspector = NativeEditorInspector::new(backend.clone(), TIMEOUT);
    let started = Instant::now();
    assert!(matches!(
        EditorSessionInspector::inspect(&inspector),
        Err(CoreError::Unavailable(_))
    ));
    assert!(started.elapsed() < SLOW_BACKEND);

    let launcher = Arc::new(RecordingLauncher::default());
    let engine = RestoreEngine::new(vec![
        Arc::new(editor_adapter(backend, launcher.clone())) as Arc<dyn RestoreAdapter>
    ]);
    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("could not be inspected"));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(!report.results[0].verified);
    assert_eq!(launcher.attempts(), 1);
    assert!(arg_strings(&launcher.commands()[0]).contains(&"--new-window".into()));
}
