use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use thendock_core::{
    Capabilities, CoreError, CoreResult, DisplayInfo, GitEvidence, Observation, RestoreAdapter,
    RestoreConfirmation, RestoreDisposition, RestorePlan, RestoreStatus, RestoreTarget, SourceKind,
    SourceRef, WindowBounds,
};
use thendock_restore::{
    evidence_content_hash, evidence_git_head, file_metadata_evidence, parse_editor_position,
    AppKind, CommandSpec, EditorPosition, EditorSessionInspector, EditorSessionState,
    EditorWindowState, FileKind, FileMetadata, FileProbe, FileProbeResult, InstallationInfo,
    InstallationProbe, LaunchOutcome, OpenEditorFile, ProbedVersion, ProcessLauncher,
    RestoreEngine, StaticDisplayTopology, VSCodeAdapter, VersionProbe,
};

struct FakeInstallation(InstallationInfo);

impl FakeInstallation {
    fn installed() -> Self {
        Self(InstallationInfo::installed(
            PathBuf::from("C:/synthetic/Code.exe"),
            Some("1.99.0".into()),
            "test",
        ))
    }

    fn missing() -> Self {
        Self(InstallationInfo::missing("synthetic missing editor"))
    }
}

impl InstallationProbe for FakeInstallation {
    fn probe(&self, _app: AppKind) -> CoreResult<InstallationInfo> {
        Ok(self.0.clone())
    }
}

#[derive(Default)]
struct FakeFs {
    entries: Mutex<HashMap<PathBuf, FileMetadata>>,
    errors: Mutex<HashMap<PathBuf, String>>,
    hash_errors: Mutex<HashMap<PathBuf, String>>,
    omit_hashes: Mutex<HashSet<PathBuf>>,
    git_heads: Mutex<HashMap<PathBuf, String>>,
}

impl FakeFs {
    fn add_file(&self, path: &str, size: u64, mtime_ms: i64) {
        self.entries.lock().unwrap().insert(
            path.into(),
            FileMetadata {
                kind: FileKind::File,
                size,
                modified_at: Some(Utc.timestamp_millis_opt(mtime_ms).unwrap()),
            },
        );
    }

    fn add_dir(&self, path: &str) {
        self.entries.lock().unwrap().insert(
            path.into(),
            FileMetadata {
                kind: FileKind::Directory,
                size: 0,
                modified_at: None,
            },
        );
    }

    fn remove(&self, path: &str) {
        self.entries.lock().unwrap().remove(Path::new(path));
    }

    fn set_git_head(&self, path: &str, commit: &str) {
        self.git_heads
            .lock()
            .unwrap()
            .insert(path.into(), commit.into());
    }

    fn set_probe_error(&self, path: &str, message: &str) {
        self.errors
            .lock()
            .unwrap()
            .insert(path.into(), message.into());
    }

    fn set_hash_error(&self, path: &str, message: &str) {
        self.hash_errors
            .lock()
            .unwrap()
            .insert(path.into(), message.into());
    }

    fn omit_content_hash(&self, path: &str) {
        self.omit_hashes.lock().unwrap().insert(path.into());
    }
}

impl FileProbe for FakeFs {
    fn probe(&self, path: &Path) -> CoreResult<FileProbeResult> {
        if let Some(message) = self.errors.lock().unwrap().get(path).cloned() {
            return Err(CoreError::Unavailable(message));
        }
        Ok(self
            .entries
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .map(FileProbeResult::Present)
            .unwrap_or(FileProbeResult::Missing))
    }
}

impl VersionProbe for FakeFs {
    fn probe(&self, path: &Path) -> CoreResult<ProbedVersion> {
        if let Some(message) = self.errors.lock().unwrap().get(path).cloned() {
            return Err(CoreError::Unavailable(message));
        }
        if let Some(message) = self.hash_errors.lock().unwrap().get(path).cloned() {
            return Err(CoreError::Unavailable(message));
        }
        let Some(metadata) = self.entries.lock().unwrap().get(path).cloned() else {
            return Ok(ProbedVersion::default());
        };
        let git_head = self
            .git_heads
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .map(|commit| evidence_git_head(&commit, None));
        let content_hash = (!self.omit_hashes.lock().unwrap().contains(path)).then(|| {
            evidence_content_hash(&format!(
                "{:064x}",
                metadata.size.wrapping_add(
                    metadata
                        .modified_at
                        .map_or(0, |time| time.timestamp_millis() as u64)
                )
            ))
        });
        Ok(ProbedVersion {
            metadata: Some(file_metadata_evidence(&metadata)),
            content_hash,
            git_head,
        })
    }
}

#[derive(Default)]
struct RecordingLauncher {
    calls: Mutex<Vec<CommandSpec>>,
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

    fn set_on_launch(&self, callback: LaunchCallback) {
        *self.on_launch.lock().unwrap() = Some(callback);
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }
}

impl ProcessLauncher for RecordingLauncher {
    fn launch(&self, spec: &CommandSpec) -> CoreResult<LaunchOutcome> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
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
        Ok(LaunchOutcome::started(Some(5151)))
    }
}

struct FakeEditorInspector {
    state: Mutex<EditorSessionState>,
    fail_inspect: Mutex<Option<String>>,
    place_error: Mutex<Option<String>>,
    focus_calls: AtomicUsize,
    focused_windows: Mutex<Vec<String>>,
    placements: Mutex<Vec<(String, WindowBounds)>>,
}

impl FakeEditorInspector {
    fn new() -> Self {
        Self {
            state: Mutex::new(EditorSessionState::default()),
            fail_inspect: Mutex::new(None),
            place_error: Mutex::new(None),
            focus_calls: AtomicUsize::new(0),
            focused_windows: Mutex::new(Vec::new()),
            placements: Mutex::new(Vec::new()),
        }
    }

    fn add_window(&self, window: EditorWindowState) {
        self.state.lock().unwrap().windows.push(window);
    }

    fn set_open_file(&self, window_id: &str, path: &Path, position: Option<EditorPosition>) {
        let mut state = self.state.lock().unwrap();
        let Some(window) = state
            .windows
            .iter_mut()
            .find(|window| window.window_id == window_id)
        else {
            return;
        };
        window.open_files.retain(|open| open.path != path);
        window.open_files.push(OpenEditorFile {
            path: path.to_path_buf(),
            position,
        });
    }

    fn set_fail_inspect(&self, message: &str) {
        *self.fail_inspect.lock().unwrap() = Some(message.into());
    }

    fn set_place_error(&self, message: &str) {
        *self.place_error.lock().unwrap() = Some(message.into());
    }
}

impl EditorSessionInspector for FakeEditorInspector {
    fn inspect(&self) -> CoreResult<EditorSessionState> {
        if let Some(message) = self.fail_inspect.lock().unwrap().clone() {
            return Err(CoreError::Unavailable(message));
        }
        Ok(self.state.lock().unwrap().clone())
    }

    fn focus_window(&self, window: &EditorWindowState) -> CoreResult<()> {
        self.focus_calls.fetch_add(1, Ordering::SeqCst);
        self.focused_windows
            .lock()
            .unwrap()
            .push(window.window_id.clone());
        Ok(())
    }

    fn place_window(&self, window: &EditorWindowState, bounds: WindowBounds) -> CoreResult<()> {
        if let Some(message) = self.place_error.lock().unwrap().clone() {
            return Err(CoreError::InvalidInput(message));
        }
        self.placements
            .lock()
            .unwrap()
            .push((window.window_id.clone(), bounds));
        Ok(())
    }
}

fn base_observation(id: &str) -> Observation {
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
        restore: None,
        payload: serde_json::json!({}),
    }
}

fn workspace_target(root: &str) -> RestoreTarget {
    RestoreTarget {
        kind: "workspace".into(),
        value: root.into(),
        app: Some("Visual Studio Code".into()),
        ..RestoreTarget::default()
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

fn adapter(
    launcher: Arc<RecordingLauncher>,
    inspector: Arc<FakeEditorInspector>,
    fs: &Arc<FakeFs>,
) -> VSCodeAdapter {
    let launcher: Arc<dyn ProcessLauncher> = launcher;
    let inspector: Arc<dyn EditorSessionInspector> = inspector;
    let file_probe: Arc<dyn FileProbe> = fs.clone();
    let version_probe: Arc<dyn VersionProbe> = fs.clone();
    VSCodeAdapter::new(
        launcher,
        inspector,
        Arc::new(FakeInstallation::installed()),
        file_probe,
        version_probe,
    )
    .with_new_window_verification(Duration::from_millis(50), Duration::from_millis(1))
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

fn file_record(size: u64, mtime_ms: i64) -> (FileMetadata, serde_json::Value) {
    let metadata = FileMetadata {
        kind: FileKind::File,
        size,
        modified_at: Some(Utc.timestamp_millis_opt(mtime_ms).unwrap()),
    };
    let evidence = file_metadata_evidence(&metadata);
    (metadata, serde_json::to_value(evidence).unwrap())
}

fn write_synthetic_lines(path: &Path, line_count: u32) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut content = String::new();
    for line in 1..=line_count {
        content.push_str(&format!("synthetic editor line {line}\n"));
    }
    std::fs::write(path, content).unwrap();
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn assert_required_hash_failure(path: &str, configure: impl FnOnce(&FakeFs)) {
    let fs = Arc::new(FakeFs::default());
    fs.add_file(path, 10, 1_700_000_000_000);
    configure(&fs);
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    let mut observation = base_observation("required-hash");
    observation.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: path.into(),
        ..RestoreTarget::default()
    });
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);

    let plan = engine.build_plan(&[observation]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Unavailable);
    assert!(
        plan.items[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("content hash required"),
        "unexpected reason: {:?}",
        plan.items[0].reason
    );
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Skipped);
    assert!(!report.results[0].verified);
    assert_eq!(launcher.attempts(), 0);
}

#[test]
fn parse_editor_position_accepts_strings_objects_and_rejects_invalid_values() {
    assert_eq!(
        parse_editor_position(&serde_json::json!("12:4")),
        Some(EditorPosition {
            line: 12,
            column: 4
        })
    );
    assert_eq!(
        parse_editor_position(&serde_json::json!("7")),
        Some(EditorPosition { line: 7, column: 1 })
    );
    assert_eq!(
        parse_editor_position(&serde_json::json!({
            "line_number": "9",
            "character": 3
        })),
        Some(EditorPosition { line: 9, column: 3 })
    );
    assert_eq!(
        parse_editor_position(&serde_json::json!({
            "cursor": { "line": 4, "column": 2 }
        })),
        Some(EditorPosition { line: 4, column: 2 })
    );
    for invalid in [
        serde_json::json!("0:1"),
        serde_json::json!({"line": -1, "column": 1}),
        serde_json::json!({"line": 2, "column": 0}),
        serde_json::json!("not-a-position"),
    ] {
        assert_eq!(parse_editor_position(&invalid), None);
    }
}

#[test]
fn preview_keeps_workspace_profile_remote_files_positions_and_is_side_effect_free() {
    let fs = Arc::new(FakeFs::default());
    let temp = tempfile::tempdir().unwrap();
    let root_path = temp.path().join("ws");
    let main_path = root_path.join("src").join("main.rs");
    let readme_path = root_path.join("README.md");
    std::fs::create_dir_all(&root_path).unwrap();
    write_synthetic_lines(&main_path, 12);
    write_synthetic_lines(&readme_path, 3);
    let root = path_text(&root_path);
    let main = path_text(&main_path);
    let readme = path_text(&readme_path);
    fs.add_dir(&root);
    fs.add_file(&main, 10, 1_700_000_000_000);
    fs.add_file(&readme, 4, 1_700_000_000_000);
    let (_, main_v) = file_record(10, 1_700_000_000_000);
    let (_, readme_v) = file_record(4, 1_700_000_000_000);
    let mut observation = base_observation("workspace");
    observation.restore = Some(RestoreTarget {
        kind: "workspace".into(),
        value: root.clone(),
        profile: Some("Work".into()),
        remote_target: Some("ssh-remote+dev".into()),
        metadata: serde_json::json!({
            "files": [
                {"path": main.clone(), "position": "12:4", "version": main_v},
                {"path": readme.clone(), "position": {"line": 3, "column": 2}, "version": readme_v}
            ]
        }),
        ..RestoreTarget::default()
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    let adapter = adapter(launcher.clone(), inspector.clone(), &fs);
    let engine = RestoreEngine::new(vec![Arc::new(adapter) as Arc<dyn RestoreAdapter>]);
    let plan = engine.build_plan(&[observation]);
    let item = &plan.items[0];
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    assert!(item.reason.is_none());
    assert!(item.proposed_action.contains("--profile Work"));
    assert!(item.proposed_action.contains("--remote ssh-remote+dev"));
    assert!(item.proposed_action.contains("--reuse-window"));
    assert!(item.proposed_action.contains(&format!("{main}:12:4")));
    assert!(item.proposed_action.contains(&format!("{readme}:3:2")));
    let state: serde_json::Value =
        serde_json::from_str(item.current_state.as_deref().unwrap()).unwrap();
    assert_eq!(state["files"].as_array().unwrap().len(), 2);
    assert_eq!(state["files"][0]["position"]["line"], 12);
    assert_eq!(state["files"][1]["position"]["column"], 2);
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 0);
    assert!(inspector.placements.lock().unwrap().is_empty());

    engine.cancel_plan(&plan).unwrap();
    assert!(matches!(
        engine.confirm(&plan, confirmation(&plan)),
        Err(CoreError::InvalidInput(_))
    ));
    assert_eq!(launcher.attempts(), 0);
}

#[test]
fn matching_window_reuses_open_files_and_restores_changed_position() {
    let fs = Arc::new(FakeFs::default());
    let temp = tempfile::tempdir().unwrap();
    let root_path = temp.path().join("ws");
    let main_path = root_path.join("src").join("main.rs");
    std::fs::create_dir_all(&root_path).unwrap();
    write_synthetic_lines(&main_path, 12);
    let root = path_text(&root_path);
    let main = path_text(&main_path);
    fs.add_dir(&root);
    fs.add_file(&main, 10, 1_700_000_000_000);
    let (_, main_v) = file_record(10, 1_700_000_000_000);
    let path = main_path.clone();
    let inspector = Arc::new(FakeEditorInspector::new());
    inspector.add_window(EditorWindowState {
        window_id: "win-1".into(),
        profile: Some("Work".into()),
        workspace_root: Some(root_path.clone()),
        workspace_file: None,
        open_files: vec![OpenEditorFile {
            path: path.clone(),
            position: Some(EditorPosition {
                line: 12,
                column: 4,
            }),
        }],
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let callback_inspector = inspector.clone();
    let callback_path = path.clone();
    launcher.set_on_launch(Arc::new(move |_spec| {
        callback_inspector.set_open_file(
            "win-1",
            &callback_path,
            Some(EditorPosition {
                line: 12,
                column: 4,
            }),
        );
    }));
    let mut observation = base_observation("existing");
    observation.restore = Some(RestoreTarget {
        profile: Some("Work".into()),
        metadata: serde_json::json!({
            "files": [{"path": main.clone(), "position": "12:4", "version": main_v}]
        }),
        ..workspace_target(&root)
    });
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector.clone(), &fs)) as Arc<dyn RestoreAdapter>,
    ]);
    let plan = engine.build_plan(&[observation.clone()]);
    let item = &plan.items[0];
    assert!(item.reason.is_none());
    assert!(item
        .current_state
        .as_deref()
        .unwrap()
        .contains("reuse_existing"));
    assert!(item.proposed_action.contains("Reuse the existing"));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 1);

    inspector.set_open_file("win-1", &path, Some(EditorPosition { line: 5, column: 1 }));
    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("reuse_window"));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(launcher.attempts(), 1);
    let args = arg_strings(&launcher.commands()[0]);
    assert!(args.contains(&"--reuse-window".into()));
    assert!(args.contains(&"--goto".into()));
    assert!(args.contains(&format!("{main}:12:4")));
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 3);
}

#[test]
fn launch_reuses_window_and_restores_workspace_file_and_position_then_verifies() {
    let fs = Arc::new(FakeFs::default());
    let temp = tempfile::tempdir().unwrap();
    let root_path = temp.path().join("ws");
    let main_path = root_path.join("src").join("main.rs");
    std::fs::create_dir_all(&root_path).unwrap();
    write_synthetic_lines(&main_path, 12);
    let root = path_text(&root_path);
    let main = path_text(&main_path);
    fs.add_dir(&root);
    fs.add_file(&main, 10, 1_700_000_000_000);
    let (_, main_v) = file_record(10, 1_700_000_000_000);
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    let callback_inspector = inspector.clone();
    let added = Arc::new(AtomicUsize::new(0));
    let callback_root = root_path.clone();
    let callback_file = main_path.clone();
    launcher.set_on_launch(Arc::new(move |_spec| {
        if added.fetch_add(1, Ordering::SeqCst) == 0 {
            callback_inspector.add_window(EditorWindowState {
                window_id: "launched-window".into(),
                profile: Some("Work".into()),
                workspace_root: Some(callback_root.clone()),
                workspace_file: None,
                open_files: vec![OpenEditorFile {
                    path: callback_file.clone(),
                    position: Some(EditorPosition {
                        line: 12,
                        column: 4,
                    }),
                }],
            });
        }
    }));
    let mut observation = base_observation("launch");
    observation.restore = Some(RestoreTarget {
        profile: Some("Work".into()),
        metadata: serde_json::json!({
            "files": [{"path": main.clone(), "position": "12:4", "version": main_v}]
        }),
        ..workspace_target(&root)
    });
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector.clone(), &fs)) as Arc<dyn RestoreAdapter>,
    ]);
    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0].proposed_action.contains(" then "));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(launcher.attempts(), 2);
    let commands = launcher.commands();
    let workspace_args = arg_strings(&commands[0]);
    assert!(workspace_args.contains(&"--profile".into()));
    assert!(workspace_args.contains(&"Work".into()));
    assert!(workspace_args.contains(&"--new-window".into()));
    assert!(!workspace_args.contains(&"--reuse-window".into()));
    let file_args = arg_strings(&commands[1]);
    assert!(file_args.contains(&"--reuse-window".into()));
    assert!(file_args.contains(&"--goto".into()));
    assert!(file_args.contains(&format!("{main}:12:4")));
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn changed_metadata_and_git_head_warn_and_open_current_version() {
    let fs = Arc::new(FakeFs::default());
    let temp = tempfile::tempdir().unwrap();
    let main_path = temp.path().join("ws").join("src").join("main.rs");
    write_synthetic_lines(&main_path, 8);
    let main = path_text(&main_path);
    fs.add_file(&main, 9, 1_700_000_002_000);
    fs.set_git_head(&main, "2222222222222222222222222222222222222222");
    let (historical_meta, _) = file_record(5, 1_700_000_000_000);
    let historical = file_metadata_evidence(&historical_meta);
    let mut observation = base_observation("changed");
    observation.version = Some(historical);
    observation.git = Some(GitEvidence {
        commit: Some("1111111111111111111111111111111111111111".into()),
        ..GitEvidence::default()
    });
    observation.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: main.clone(),
        position: Some(serde_json::json!("8:2")),
        ..RestoreTarget::default()
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);
    let plan = engine.build_plan(&[observation]);
    let item = &plan.items[0];
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    let diff = item.version_diff.as_ref().expect("version diff");
    assert!(diff.changed);
    assert!(diff.summary.contains("file size changed"));
    assert!(diff.summary.contains("Git HEAD changed"));
    assert!(diff.summary.contains("current on-disk version"));
    assert!(diff.summary.contains("nothing is overwritten"));
    assert!(item.reason.as_deref().unwrap().contains("Git HEAD changed"));
    assert!(item.proposed_action.contains(&format!("{main}:8:2")));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert_eq!(launcher.attempts(), 1);
    assert!(launcher.commands()[0]
        .display_command()
        .contains(&format!("{main}:8:2")));
}

#[test]
fn missing_file_is_skipped_while_available_workspace_and_files_restore() {
    let fs = Arc::new(FakeFs::default());
    let root = "C:/synthetic/ws";
    let valid = "C:/synthetic/ws/src/valid.rs";
    let missing = "C:/synthetic/ws/src/missing.rs";
    fs.add_dir(root);
    fs.add_file(valid, 10, 1_700_000_000_000);
    let (_, valid_v) = file_record(10, 1_700_000_000_000);
    let (_, missing_v) = file_record(7, 1_700_000_000_000);
    let mut observation = base_observation("partial-missing");
    observation.restore = Some(RestoreTarget {
        metadata: serde_json::json!({
            "files": [
                {"path": valid, "version": valid_v},
                {"path": missing, "version": missing_v}
            ]
        }),
        ..workspace_target(root)
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    let callback_inspector = inspector.clone();
    let callback_root = PathBuf::from(root);
    let callback_file = PathBuf::from(valid);
    let launches = Arc::new(AtomicUsize::new(0));
    launcher.set_on_launch(Arc::new(move |_spec| {
        match launches.fetch_add(1, Ordering::SeqCst) {
            0 => callback_inspector.add_window(EditorWindowState {
                window_id: "new-partial-window".into(),
                profile: None,
                workspace_root: Some(callback_root.clone()),
                workspace_file: None,
                open_files: Vec::new(),
            }),
            1 => callback_inspector.set_open_file("new-partial-window", &callback_file, None),
            _ => panic!("unexpected third Visual Studio Code launch"),
        }
    }));
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);
    let plan = engine.build_plan(&[observation]);
    let item = &plan.items[0];
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    assert!(item
        .reason
        .as_deref()
        .unwrap()
        .contains("One or more recorded files are missing"));
    let state: serde_json::Value =
        serde_json::from_str(item.current_state.as_deref().unwrap()).unwrap();
    assert_eq!(state["files"].as_array().unwrap().len(), 1);
    assert_eq!(state["files"][0]["path"], valid);
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0]
        .message
        .contains("1 recorded file(s) were skipped"));
    assert_eq!(launcher.attempts(), 2);
    assert!(launcher
        .commands()
        .iter()
        .all(|command| !command.display_command().contains(missing)));
}

#[test]
fn all_files_missing_keeps_workspace_only_and_missing_file_alone_is_unavailable() {
    let fs = Arc::new(FakeFs::default());
    let root = "C:/synthetic/ws";
    let missing = "C:/synthetic/ws/src/missing.rs";
    fs.add_dir(root);
    let (_, missing_v) = file_record(7, 1_700_000_000_000);
    let mut workspace_obs = base_observation("workspace-only");
    workspace_obs.restore = Some(RestoreTarget {
        metadata: serde_json::json!({
            "files": [{"path": missing, "version": missing_v}]
        }),
        ..workspace_target(root)
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);
    let plan = engine.build_plan(&[workspace_obs]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    assert!(plan.items[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("only the workspace"));
    let state: serde_json::Value =
        serde_json::from_str(plan.items[0].current_state.as_deref().unwrap()).unwrap();
    assert!(state["files"].as_array().unwrap().is_empty());
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert_eq!(launcher.attempts(), 1);
    assert!(launcher.commands()[0]
        .display_command()
        .contains("C:/synthetic/ws"));

    let mut file_obs = base_observation("missing-alone");
    file_obs.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: missing.into(),
        ..RestoreTarget::default()
    });
    let plan = engine.build_plan(&[file_obs]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Unavailable);
    assert!(plan.items[0].reason.as_deref().unwrap().contains("missing"));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Skipped);
    assert_eq!(launcher.attempts(), 1);
}

#[test]
fn confirmation_revalidates_target_and_skips_file_removed_after_preview() {
    let fs = Arc::new(FakeFs::default());
    let main = "C:/synthetic/ws/src/main.rs";
    fs.add_file(main, 10, 1_700_000_000_000);
    let (_, main_v) = file_record(10, 1_700_000_000_000);
    let mut observation = base_observation("removed");
    observation.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: main.into(),
        metadata: serde_json::json!({"version": main_v}),
        ..RestoreTarget::default()
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);
    let plan = engine.build_plan(&[observation]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    fs.remove(main);
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Skipped);
    assert!(report.results[0].message.contains("missing"));
    assert_eq!(launcher.attempts(), 0);
}

#[test]
fn confirmation_rejects_file_changed_after_preview_without_launching() {
    let fs = Arc::new(FakeFs::default());
    let root = "C:/synthetic/ws";
    let main = "C:/synthetic/ws/src/main.rs";
    fs.add_dir(root);
    fs.add_file(main, 10, 1_700_000_000_000);
    let mut observation = base_observation("changed-after-preview");
    observation.restore = Some(RestoreTarget {
        metadata: serde_json::json!({
            "files": [{"path": main, "position": "12:4"}]
        }),
        ..workspace_target(root)
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);
    let plan = engine.build_plan(&[observation]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);

    fs.add_file(main, 11, 1_700_000_001_000);
    assert!(matches!(
        FileProbe::probe(&*fs, Path::new(main)),
        Ok(FileProbeResult::Present(metadata)) if metadata.size == 11
    ));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();

    assert!(!report.results[0].verified);
    assert!(
        report.results[0]
            .message
            .to_ascii_lowercase()
            .contains("preview"),
        "unexpected confirmation result: {}; preview state: {}",
        report.results[0].message,
        plan.items[0].current_state.as_deref().unwrap_or_default()
    );
    assert_eq!(launcher.attempts(), 0);
}

#[test]
fn required_content_hash_missing_or_failing_degrades_before_launch() {
    assert_required_hash_failure("C:/synthetic/missing-hash.rs", |fs| {
        fs.omit_content_hash("C:/synthetic/missing-hash.rs");
    });
    assert_required_hash_failure("C:/synthetic/failed-hash.rs", |fs| {
        fs.set_hash_error(
            "C:/synthetic/failed-hash.rs",
            "synthetic required content hash failure",
        );
    });
}

#[test]
fn content_hash_failure_after_preview_blocks_confirmation_without_launch() {
    let path = "C:/synthetic/hash-lost-after-preview.rs";
    let fs = Arc::new(FakeFs::default());
    fs.add_file(path, 10, 1_700_000_000_000);
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    let mut observation = base_observation("hash-lost-after-preview");
    observation.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: path.into(),
        ..RestoreTarget::default()
    });
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);
    let plan = engine.build_plan(&[observation]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);

    fs.set_hash_error(path, "synthetic hash unavailable at confirmation");
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();

    assert_eq!(report.results[0].status, RestoreStatus::Skipped);
    assert!(!report.results[0].verified);
    assert!(report.results[0].message.contains("content hash required"));
    assert_eq!(launcher.attempts(), 0);
}

#[test]
fn later_launch_step_failure_is_unknown_and_verified_before_reporting() {
    let fs = Arc::new(FakeFs::default());
    let root = "C:/synthetic/ws";
    let main = "C:/synthetic/ws/src/main.rs";
    fs.add_dir(root);
    fs.add_file(main, 10, 1_700_000_000_000);
    let (_, main_v) = file_record(10, 1_700_000_000_000);
    let mut observation = base_observation("partial-launch");
    observation.restore = Some(RestoreTarget {
        metadata: serde_json::json!({
            "files": [{"path": main, "version": main_v}]
        }),
        ..workspace_target(root)
    });
    let launcher = Arc::new(RecordingLauncher::default());
    launcher.set_fail_contains("main.rs");
    let inspector = Arc::new(FakeEditorInspector::new());
    let callback_inspector = inspector.clone();
    let callback_root = PathBuf::from(root);
    launcher.set_on_launch(Arc::new(move |_spec| {
        callback_inspector.add_window(EditorWindowState {
            window_id: "new-workspace-only-window".into(),
            profile: None,
            workspace_root: Some(callback_root.clone()),
            workspace_file: None,
            open_files: Vec::new(),
        });
    }));
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);
    let plan = engine.build_plan(&[observation]);
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Unknown);
    assert!(!report.results[0].verified);
    assert!(report.results[0].message.contains("inspect"));
    assert_eq!(launcher.attempts(), 2);
    assert_eq!(launcher.commands().len(), 1);
    assert!(launcher.commands()[0]
        .display_command()
        .contains("C:/synthetic/ws"));
}

#[test]
fn editor_window_uses_adapted_bounds_on_single_display() {
    let fs = Arc::new(FakeFs::default());
    let root = "C:/synthetic/ws";
    fs.add_dir(root);
    let inspector = Arc::new(FakeEditorInspector::new());
    inspector.add_window(EditorWindowState {
        window_id: "win-1".into(),
        profile: None,
        workspace_root: Some(PathBuf::from(root)),
        workspace_file: None,
        open_files: Vec::new(),
    });
    let historical_displays = vec![
        display("primary", 0, 0, 1920, 1080, 1.0, true),
        display("secondary", 1920, 0, 1920, 1080, 1.0, false),
    ];
    let current_displays = vec![display("primary", 0, 0, 1920, 1080, 1.0, true)];
    let mut observation = base_observation("display");
    observation.restore = Some(workspace_target(root));
    observation.payload = serde_json::json!({
        "bounds": WindowBounds {
            x: 2100,
            y: 120,
            width: 1200,
            height: 800,
        },
        "historical_displays": historical_displays,
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector.clone(), &fs)) as Arc<dyn RestoreAdapter>,
    ])
    .with_display_topology(Arc::new(StaticDisplayTopology::new(current_displays)));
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
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        inspector.placements.lock().unwrap().as_slice(),
        &[("win-1".to_owned(), adapted)]
    );
}

#[test]
fn placement_failure_after_reuse_is_reported_as_failed_without_launch() {
    let fs = Arc::new(FakeFs::default());
    let root = "C:/synthetic/ws";
    fs.add_dir(root);
    let inspector = Arc::new(FakeEditorInspector::new());
    inspector.add_window(EditorWindowState {
        window_id: "win-1".into(),
        profile: None,
        workspace_root: Some(PathBuf::from(root)),
        workspace_file: None,
        open_files: Vec::new(),
    });
    inspector.set_place_error("synthetic placement failure");
    let displays = vec![display("primary", 0, 0, 1920, 1080, 1.0, true)];
    let mut observation = base_observation("placement-failure");
    observation.restore = Some(workspace_target(root));
    observation.payload = serde_json::json!({
        "bounds": WindowBounds { x: 100, y: 100, width: 800, height: 600 },
        "historical_displays": displays,
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector.clone(), &fs)) as Arc<dyn RestoreAdapter>,
    ])
    .with_display_topology(Arc::new(StaticDisplayTopology::new(vec![display(
        "primary", 0, 0, 1920, 1080, 1.0, true,
    )])));
    let plan = engine.build_plan(&[observation]);
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Failed);
    assert!(!report.results[0].verified);
    assert!(report.results[0].message.contains("positioning"));
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn missing_editor_installation_is_unavailable_and_skips_confirmation() {
    let fs = Arc::new(FakeFs::default());
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    let launcher_dyn: Arc<dyn ProcessLauncher> = launcher.clone();
    let inspector_dyn: Arc<dyn EditorSessionInspector> = inspector;
    let file_probe: Arc<dyn FileProbe> = fs.clone();
    let version_probe: Arc<dyn VersionProbe> = fs;
    let adapter = VSCodeAdapter::new(
        launcher_dyn,
        inspector_dyn,
        Arc::new(FakeInstallation::missing()),
        file_probe,
        version_probe,
    );
    let engine = RestoreEngine::new(vec![Arc::new(adapter) as Arc<dyn RestoreAdapter>]);
    let mut observation = base_observation("missing-editor");
    observation.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: "C:/synthetic/ws/main.rs".into(),
        ..RestoreTarget::default()
    });
    let plan = engine.build_plan(&[observation]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Unavailable);
    assert!(plan.items[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("installation was not found"));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Skipped);
    assert_eq!(launcher.attempts(), 0);
}

#[test]
fn unreadable_file_probe_error_is_explained_and_skipped() {
    let fs = Arc::new(FakeFs::default());
    let root = "C:/synthetic/ws";
    let valid = "C:/synthetic/ws/src/valid.rs";
    let unreadable = "C:/synthetic/ws/src/unreadable.rs";
    fs.add_dir(root);
    fs.add_file(valid, 10, 1_700_000_000_000);
    fs.set_probe_error(unreadable, "synthetic permission failure");
    let (_, valid_v) = file_record(10, 1_700_000_000_000);
    let (_, unreadable_v) = file_record(4, 1_700_000_000_000);
    let mut observation = base_observation("probe-error");
    observation.restore = Some(RestoreTarget {
        metadata: serde_json::json!({
            "files": [
                {"path": valid, "version": valid_v},
                {"path": unreadable, "version": unreadable_v}
            ]
        }),
        ..workspace_target(root)
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    let callback_inspector = inspector.clone();
    let callback_root = PathBuf::from(root);
    let callback_file = PathBuf::from(valid);
    let launches = Arc::new(AtomicUsize::new(0));
    launcher.set_on_launch(Arc::new(move |_spec| {
        match launches.fetch_add(1, Ordering::SeqCst) {
            0 => callback_inspector.add_window(EditorWindowState {
                window_id: "new-unreadable-skipped-window".into(),
                profile: None,
                workspace_root: Some(callback_root.clone()),
                workspace_file: None,
                open_files: Vec::new(),
            }),
            1 => callback_inspector.set_open_file(
                "new-unreadable-skipped-window",
                &callback_file,
                None,
            ),
            _ => panic!("unexpected third Visual Studio Code launch"),
        }
    }));
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);
    let plan = engine.build_plan(&[observation]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    let reason = plan.items[0].reason.as_deref().unwrap();
    assert!(reason.contains("could not be inspected"));
    assert!(reason.contains("File metadata probe failed"));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0]
        .message
        .contains("1 recorded file(s) were skipped"));
    assert!(launcher
        .commands()
        .iter()
        .all(|command| !command.display_command().contains(unreadable)));
}

#[test]
fn editor_inspector_outage_is_best_effort_and_never_claims_verification() {
    let fs = Arc::new(FakeFs::default());
    let temp = tempfile::tempdir().unwrap();
    let main_path = temp.path().join("ws").join("src").join("main.rs");
    write_synthetic_lines(&main_path, 2);
    let main = path_text(&main_path);
    fs.add_file(&main, 10, 1_700_000_000_000);
    let launcher = Arc::new(RecordingLauncher::default());
    let inspector = Arc::new(FakeEditorInspector::new());
    inspector.set_fail_inspect("synthetic editor inspector outage");
    let mut observation = base_observation("degraded");
    observation.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: main,
        position: Some(serde_json::json!("2:1")),
        ..RestoreTarget::default()
    });
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);
    let plan = engine.build_plan(&[observation]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    assert!(plan.items[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("could not be inspected"));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(!report.results[0].verified);
    assert!(report.results[0]
        .message
        .contains("could not be uniquely verified"));
    assert_eq!(launcher.attempts(), 1);
}

#[test]
fn same_named_files_are_bound_to_the_recorded_workspace_not_the_basename() {
    let fs = Arc::new(FakeFs::default());
    let temp = tempfile::tempdir().unwrap();
    let root_a = temp.path().join("workspace-a");
    let root_b = temp.path().join("workspace-b");
    let file_a = root_a.join("src").join("main.rs");
    let file_b = root_b.join("src").join("main.rs");
    write_synthetic_lines(&file_a, 2);
    write_synthetic_lines(&file_b, 2);
    let root_a_text = path_text(&root_a);
    let root_b_text = path_text(&root_b);
    let file_a_text = path_text(&file_a);
    let file_b_text = path_text(&file_b);
    fs.add_dir(&root_a_text);
    fs.add_dir(&root_b_text);
    fs.add_file(&file_a_text, 10, 1_700_000_000_000);
    fs.add_file(&file_b_text, 10, 1_700_000_000_000);

    let inspector = Arc::new(FakeEditorInspector::new());
    inspector.add_window(EditorWindowState {
        window_id: "workspace-b-window".into(),
        profile: None,
        workspace_root: Some(root_b),
        workspace_file: None,
        open_files: vec![OpenEditorFile {
            path: file_b,
            position: Some(EditorPosition { line: 2, column: 2 }),
        }],
    });
    inspector.add_window(EditorWindowState {
        window_id: "workspace-a-window".into(),
        profile: None,
        workspace_root: Some(root_a.clone()),
        workspace_file: None,
        open_files: vec![OpenEditorFile {
            path: file_a,
            position: Some(EditorPosition { line: 2, column: 2 }),
        }],
    });
    let mut observation = base_observation("same-basename");
    observation.restore = Some(RestoreTarget {
        metadata: serde_json::json!({
            "files": [{"path": file_a_text, "position": "2:2"}]
        }),
        ..workspace_target(&root_a_text)
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector.clone(), &fs)) as Arc<dyn RestoreAdapter>,
    ]);

    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("\"existing_window_id\":\"workspace-a-window\""));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(launcher.attempts(), 0);
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn ambiguous_multi_window_matches_open_a_new_window_without_touching_either() {
    let fs = Arc::new(FakeFs::default());
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("src").join("main.rs");
    write_synthetic_lines(&file, 4);
    let file_text = path_text(&file);
    fs.add_file(&file_text, 10, 1_700_000_000_000);
    let inspector = Arc::new(FakeEditorInspector::new());
    for window_id in ["duplicate-one", "duplicate-two"] {
        inspector.add_window(EditorWindowState {
            window_id: window_id.into(),
            profile: None,
            workspace_root: None,
            workspace_file: None,
            open_files: vec![OpenEditorFile {
                path: file.clone(),
                position: Some(EditorPosition { line: 2, column: 2 }),
            }],
        });
    }
    let mut observation = base_observation("ambiguous");
    observation.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: file_text,
        position: Some(serde_json::json!("2:2")),
        ..RestoreTarget::default()
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector.clone(), &fs)) as Arc<dyn RestoreAdapter>,
    ]);

    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("Multiple matching Visual Studio Code windows"));
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("\"reuse_mode\":\"new_window_ambiguous\""));
    assert!(plan.items[0].proposed_action.contains("--new-window"));
    assert!(!plan.items[0].proposed_action.contains("--reuse-window"));

    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(!report.results[0].verified);
    assert!(report.results[0].message.contains("multiple windows"));
    assert_eq!(launcher.attempts(), 1);
    let args = arg_strings(&launcher.commands()[0]);
    assert!(args.contains(&"--new-window".into()));
    assert!(!args.contains(&"--reuse-window".into()));
    assert_eq!(inspector.focus_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn ambiguous_windows_wait_for_and_verify_a_new_window_before_reuse_launch() {
    let fs = Arc::new(FakeFs::default());
    let temp = tempfile::tempdir().unwrap();
    let file_a = temp.path().join("src").join("a.rs");
    let file_b = temp.path().join("src").join("b.rs");
    write_synthetic_lines(&file_a, 4);
    write_synthetic_lines(&file_b, 4);
    let file_a_text = path_text(&file_a);
    let file_b_text = path_text(&file_b);
    fs.add_file(&file_a_text, 10, 1_700_000_000_000);
    fs.add_file(&file_b_text, 10, 1_700_000_000_000);
    let inspector = Arc::new(FakeEditorInspector::new());
    for window_id in ["duplicate-one", "duplicate-two"] {
        inspector.add_window(EditorWindowState {
            window_id: window_id.into(),
            profile: None,
            workspace_root: None,
            workspace_file: None,
            open_files: vec![OpenEditorFile {
                path: file_a.clone(),
                position: Some(EditorPosition { line: 2, column: 2 }),
            }],
        });
    }
    let launcher = Arc::new(RecordingLauncher::default());
    let launch_inspector = inspector.clone();
    let launch_a = file_a.clone();
    let launch_b = file_b.clone();
    let launches = Arc::new(AtomicUsize::new(0));
    launcher.set_on_launch(Arc::new(move |_spec| {
        match launches.fetch_add(1, Ordering::SeqCst) {
            0 => launch_inspector.add_window(EditorWindowState {
                window_id: "verified-new".into(),
                profile: None,
                workspace_root: None,
                workspace_file: None,
                open_files: vec![OpenEditorFile {
                    path: launch_a.clone(),
                    position: Some(EditorPosition { line: 2, column: 2 }),
                }],
            }),
            1 => {
                assert_eq!(launch_inspector.focus_calls.load(Ordering::SeqCst), 1);
                launch_inspector.set_open_file(
                    "verified-new",
                    &launch_b,
                    Some(EditorPosition { line: 2, column: 2 }),
                );
            }
            _ => panic!("unexpected third Visual Studio Code launch"),
        }
    }));
    let mut observation = base_observation("ambiguous-multi-target");
    observation.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: file_a_text.clone(),
        position: Some(serde_json::json!("2:2")),
        metadata: serde_json::json!({
            "files": [
                {"path": file_a_text, "position": "2:2"},
                {"path": file_b_text, "position": "2:2"}
            ]
        }),
        ..RestoreTarget::default()
    });
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector.clone(), &fs)) as Arc<dyn RestoreAdapter>,
    ]);

    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("\"reuse_mode\":\"new_window_ambiguous\""));
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();

    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(launcher.attempts(), 2);
    let commands = launcher.commands();
    let first = arg_strings(&commands[0]);
    let second = arg_strings(&commands[1]);
    assert!(first.contains(&"--new-window".into()));
    assert!(!first.contains(&"--reuse-window".into()));
    assert!(second.contains(&"--reuse-window".into()));
    assert!(!second.contains(&"--new-window".into()));
    assert_eq!(
        inspector.focused_windows.lock().unwrap().as_slice(),
        &["verified-new".to_owned(), "verified-new".to_owned()]
    );
}

#[test]
fn unverified_new_window_withholds_every_reuse_launch() {
    let fs = Arc::new(FakeFs::default());
    let temp = tempfile::tempdir().unwrap();
    let file_a = temp.path().join("src").join("a.rs");
    let file_b = temp.path().join("src").join("b.rs");
    write_synthetic_lines(&file_a, 4);
    write_synthetic_lines(&file_b, 4);
    let file_a_text = path_text(&file_a);
    let file_b_text = path_text(&file_b);
    fs.add_file(&file_a_text, 10, 1_700_000_000_000);
    fs.add_file(&file_b_text, 10, 1_700_000_000_000);
    let inspector = Arc::new(FakeEditorInspector::new());
    let launcher = Arc::new(RecordingLauncher::default());
    let mut observation = base_observation("new-window-not-verified");
    observation.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: file_a_text.clone(),
        position: Some(serde_json::json!("2:2")),
        metadata: serde_json::json!({
            "files": [
                {"path": file_a_text, "position": "2:2"},
                {"path": file_b_text, "position": "2:2"}
            ]
        }),
        ..RestoreTarget::default()
    });
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);

    let plan = engine.build_plan(&[observation]);
    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();

    assert_eq!(report.results[0].status, RestoreStatus::Unknown);
    assert!(!report.results[0].verified);
    assert!(report.results[0]
        .message
        .contains("No reuse command was sent"));
    assert_eq!(launcher.attempts(), 1);
    let commands = launcher.commands();
    assert_eq!(commands.len(), 1);
    let args = arg_strings(&commands[0]);
    assert!(args.contains(&"--new-window".into()));
    assert!(!args.contains(&"--reuse-window".into()));
}

#[test]
fn out_of_bounds_position_opens_only_the_object_and_never_claims_location() {
    let fs = Arc::new(FakeFs::default());
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("src").join("main.rs");
    write_synthetic_lines(&file, 2);
    let file_text = path_text(&file);
    fs.add_file(&file_text, 10, 1_700_000_000_000);
    let inspector = Arc::new(FakeEditorInspector::new());
    let callback_inspector = inspector.clone();
    let callback_file = file.clone();
    let launcher = Arc::new(RecordingLauncher::default());
    launcher.set_on_launch(Arc::new(move |_spec| {
        callback_inspector.add_window(EditorWindowState {
            window_id: "opened-at-safe-default".into(),
            profile: None,
            workspace_root: None,
            workspace_file: None,
            open_files: vec![OpenEditorFile {
                path: callback_file.clone(),
                position: Some(EditorPosition { line: 1, column: 1 }),
            }],
        });
    }));
    let mut observation = base_observation("out-of-bounds");
    observation.restore = Some(RestoreTarget {
        kind: "file".into(),
        value: file_text,
        position: Some(serde_json::json!("99:1")),
        ..RestoreTarget::default()
    });
    let engine = RestoreEngine::new(vec![
        Arc::new(adapter(launcher.clone(), inspector, &fs)) as Arc<dyn RestoreAdapter>
    ]);

    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("outside the current file"));
    assert!(!plan.items[0].proposed_action.contains("--goto"));
    let state: serde_json::Value =
        serde_json::from_str(plan.items[0].current_state.as_deref().unwrap()).unwrap();
    assert_eq!(state["files"][0]["position_status"], "out_of_bounds");

    let report = engine.confirm(&plan, confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(!report.results[0].verified);
    assert!(report.results[0]
        .message
        .contains("could not be independently verified"));
    assert_eq!(launcher.attempts(), 1);
    assert!(!arg_strings(&launcher.commands()[0]).contains(&"--goto".into()));
}
