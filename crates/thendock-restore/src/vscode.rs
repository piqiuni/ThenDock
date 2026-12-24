use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thendock_core::{
    Capabilities, CapabilitySupport, CoreError, CoreResult, GitEvidence, Observation,
    RestoreAdapter, RestoreDisposition, RestoreItemResult, RestorePlanItem, RestoreStatus,
    RestoreTarget, SourceKind, VersionDiff, VersionEvidence, WindowBounds,
};

use crate::installation::{AppKind, InstallationInfo, InstallationProbe, SystemInstallationProbe};
use crate::launcher::{CommandSpec, ProcessLauncher, SystemProcessLauncher};
use crate::native::{run_with_timeout, DEFAULT_INSPECTION_TIMEOUT};
use crate::version::{
    assess_versioned_file, file_metadata_evidence, FileKind, FileMetadata, FileProbe,
    FileProbeResult, FileTargetCheck, SystemFileProbe, SystemVersionProbe, VersionProbe,
};

const DEFAULT_NEW_WINDOW_VERIFY_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_NEW_WINDOW_POLL_INTERVAL: Duration = Duration::from_millis(100);
const REQUIRED_CONTENT_HASH_UNAVAILABLE: &str = "The file content hash required for trusted Visual Studio Code identity and version revalidation is unavailable; restore was not started. Make the file readable and preview again.";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct EditorPosition {
    pub line: u32,
    pub column: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenEditorFile {
    pub path: PathBuf,
    pub position: Option<EditorPosition>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditorWindowState {
    pub window_id: String,
    pub profile: Option<String>,
    pub workspace_root: Option<PathBuf>,
    pub workspace_file: Option<PathBuf>,
    pub open_files: Vec<OpenEditorFile>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditorSessionState {
    pub windows: Vec<EditorWindowState>,
}

pub trait EditorSessionInspector: Send + Sync {
    fn inspect(&self) -> CoreResult<EditorSessionState>;

    fn focus_window(&self, _window: &EditorWindowState) -> CoreResult<()> {
        Err(CoreError::Unavailable(
            "focusing an existing Visual Studio Code window is not supported".into(),
        ))
    }

    fn place_window(&self, _window: &EditorWindowState, _bounds: WindowBounds) -> CoreResult<()> {
        Err(CoreError::Unavailable(
            "positioning an existing Visual Studio Code window is not supported".into(),
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorOsProfile {
    Default,
    Named(String),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorOsWindow {
    pub window_id: String,
    pub profile: EditorOsProfile,
    pub workspace_root: Option<PathBuf>,
    pub workspace_file: Option<PathBuf>,
    pub open_files: Vec<OpenEditorFile>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditorOsSnapshot {
    pub windows: Vec<EditorOsWindow>,
}

/// Raw, read-only editor window facts supplied by a platform backend.
pub trait EditorOsBackend: Send + Sync {
    fn inspect(&self) -> CoreResult<EditorOsSnapshot>;

    /// Optional focus support. Implementations must revalidate the window
    /// identity, profile and recorded targets before changing window state.
    fn focus_window(&self, _window: &EditorWindowState) -> CoreResult<()> {
        Err(CoreError::Unavailable(
            "focusing an existing Visual Studio Code window is not supported".into(),
        ))
    }

    /// Optional positioning support with the same revalidation requirement.
    fn place_window(&self, _window: &EditorWindowState, _bounds: WindowBounds) -> CoreResult<()> {
        Err(CoreError::Unavailable(
            "positioning an existing Visual Studio Code window is not supported".into(),
        ))
    }
}

pub struct NativeEditorInspector {
    backend: Arc<dyn EditorOsBackend>,
    timeout: Duration,
}

impl NativeEditorInspector {
    pub fn new(backend: Arc<dyn EditorOsBackend>, timeout: Duration) -> Self {
        Self { backend, timeout }
    }

    pub fn with_default_timeout(backend: Arc<dyn EditorOsBackend>) -> Self {
        Self::new(backend, DEFAULT_INSPECTION_TIMEOUT)
    }

    #[cfg(windows)]
    pub fn windows_system() -> Self {
        Self::with_default_timeout(Arc::new(crate::windows_native::WindowsNativeOsBackend))
    }

    #[cfg(not(windows))]
    pub fn windows_system() -> Self {
        Self::with_default_timeout(Arc::new(UnsupportedEditorOsBackend))
    }

    fn inspect_native(&self) -> CoreResult<EditorSessionState> {
        let backend = Arc::clone(&self.backend);
        let snapshot =
            run_with_timeout(self.timeout, "editor inspection", move || backend.inspect())?;
        let mut windows = Vec::with_capacity(snapshot.windows.len());
        for window in snapshot.windows {
            let profile = match window.profile {
                EditorOsProfile::Default => None,
                EditorOsProfile::Named(profile) if !profile.trim().is_empty() => Some(profile),
                EditorOsProfile::Named(_) | EditorOsProfile::Unknown => {
                    return Err(CoreError::Unavailable(
                        "Visual Studio Code window profile identity could not be verified; existing-window reuse is unavailable."
                            .into(),
                    ));
                }
            };
            windows.push(EditorWindowState {
                window_id: window.window_id,
                profile,
                workspace_root: window.workspace_root,
                workspace_file: window.workspace_file,
                open_files: window
                    .open_files
                    .into_iter()
                    .filter(|file| !file.path.as_os_str().is_empty())
                    .collect(),
            });
        }
        Ok(EditorSessionState { windows })
    }
}

impl EditorSessionInspector for NativeEditorInspector {
    fn inspect(&self) -> CoreResult<EditorSessionState> {
        self.inspect_native()
    }

    fn focus_window(&self, window: &EditorWindowState) -> CoreResult<()> {
        let backend = Arc::clone(&self.backend);
        let window = window.clone();
        run_with_timeout(self.timeout, "editor window focus", move || {
            backend.focus_window(&window)
        })
    }

    fn place_window(&self, window: &EditorWindowState, bounds: WindowBounds) -> CoreResult<()> {
        let backend = Arc::clone(&self.backend);
        let window = window.clone();
        run_with_timeout(self.timeout, "editor window placement", move || {
            backend.place_window(&window, bounds)
        })
    }
}

#[cfg(not(windows))]
struct UnsupportedEditorOsBackend;

#[cfg(not(windows))]
impl EditorOsBackend for UnsupportedEditorOsBackend {
    fn inspect(&self) -> CoreResult<EditorOsSnapshot> {
        Err(CoreError::Unavailable(
            "native Visual Studio Code window inspection is only implemented on Windows".into(),
        ))
    }
}

pub struct VSCodeAdapter {
    launcher: Arc<dyn ProcessLauncher>,
    inspector: Arc<dyn EditorSessionInspector>,
    installation: Arc<dyn InstallationProbe>,
    file_probe: Arc<dyn FileProbe>,
    version_probe: Arc<dyn VersionProbe>,
    new_window_verify_timeout: Duration,
    new_window_poll_interval: Duration,
}

impl VSCodeAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(NativeEditorInspector::windows_system()),
            Arc::new(SystemInstallationProbe),
            Arc::new(SystemFileProbe),
            Arc::new(SystemVersionProbe::default().with_content_hash(true)),
        )
    }

    pub fn new(
        launcher: Arc<dyn ProcessLauncher>,
        inspector: Arc<dyn EditorSessionInspector>,
        installation: Arc<dyn InstallationProbe>,
        file_probe: Arc<dyn FileProbe>,
        version_probe: Arc<dyn VersionProbe>,
    ) -> Self {
        Self {
            launcher,
            inspector,
            installation,
            file_probe,
            version_probe,
            new_window_verify_timeout: DEFAULT_NEW_WINDOW_VERIFY_TIMEOUT,
            new_window_poll_interval: DEFAULT_NEW_WINDOW_POLL_INTERVAL,
        }
    }

    pub fn with_new_window_verification(
        mut self,
        timeout: Duration,
        poll_interval: Duration,
    ) -> Self {
        self.new_window_verify_timeout = timeout;
        self.new_window_poll_interval = poll_interval.min(timeout);
        self
    }
}

impl VSCodeAdapter {
    fn capture_fingerprint(
        &self,
        path: &Path,
        metadata: &FileMetadata,
    ) -> Result<TargetFingerprint, &'static str> {
        let content_hash = self
            .version_probe
            .probe(path)
            .map_err(|_| REQUIRED_CONTENT_HASH_UNAVAILABLE)?
            .content_hash
            .ok_or(REQUIRED_CONTENT_HASH_UNAVAILABLE)?;
        Ok(TargetFingerprint {
            metadata: Some(file_metadata_evidence(metadata)),
            content_hash: Some(content_hash),
        })
    }

    fn fingerprint_unavailable_or_changed(
        &self,
        path: &Path,
        metadata: &FileMetadata,
        expected: Option<&TargetFingerprint>,
    ) -> Option<&'static str> {
        let Some(expected) = expected else {
            return Some("The preview did not contain a confirmable file identity; preview again.");
        };
        let current = match self.capture_fingerprint(path, metadata) {
            Ok(current) => current,
            Err(reason) => return Some(reason),
        };
        (&current != expected).then_some(
            "A recorded file changed after preview; preview the current version again before restoring.",
        )
    }

    fn prepare_file_position(&self, file: &mut StateFile, reasons: &mut Vec<String>) {
        let Some(position) = file.position else {
            file.launch_position = None;
            file.position_status = None;
            return;
        };
        let validation = validate_local_position(&file.path, position);
        file.position_status = Some(validation);
        match validation {
            PositionValidation::Valid => {
                file.launch_position = Some(position);
            }
            PositionValidation::OutOfBounds => {
                file.launch_position = None;
                push_unique(
                    reasons,
                    "A requested editor line or column is outside the current file; the file will open without a position jump and the location cannot be verified.",
                );
            }
            PositionValidation::Unavailable => {
                file.launch_position = None;
                push_unique(
                    reasons,
                    "A requested editor line or column could not be checked against the file; the file will open without a position jump and the location cannot be verified.",
                );
            }
        }
    }

    fn verify_item(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        let Some(state) = parse_state(item) else {
            return Ok(item_result(
                item,
                RestoreStatus::Unknown,
                "Verification could not parse the Visual Studio Code preview state.",
                false,
            ));
        };
        if let Some(root) = state.workspace_root.as_deref() {
            if !matches!(
                self.file_probe.probe(root),
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::Directory
            ) {
                return Ok(item_result(
                    item,
                    RestoreStatus::Unknown,
                    "The recorded workspace folder is no longer available; check Visual Studio Code before retrying.",
                    false,
                ));
            }
        }
        if let Some(file) = state.workspace_file.as_deref() {
            let metadata = match self.file_probe.probe(file) {
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::File => {
                    metadata
                }
                _ => {
                    return Ok(item_result(
                        item,
                        RestoreStatus::Unknown,
                        "The recorded workspace file is no longer available; check Visual Studio Code before retrying.",
                        false,
                    ));
                }
            };
            if let Some(reason) = self.fingerprint_unavailable_or_changed(
                file,
                &metadata,
                state.workspace_file_fingerprint.as_ref(),
            ) {
                return Ok(item_result(item, RestoreStatus::Unknown, reason, false));
            }
        }
        for file in &state.files {
            let metadata = match self.file_probe.probe(&file.path) {
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::File => {
                    metadata
                }
                _ => {
                    return Ok(item_result(
                        item,
                        RestoreStatus::Unknown,
                        "A recorded file is no longer available; check Visual Studio Code before retrying.",
                        false,
                    ));
                }
            };
            if let Some(reason) = self.fingerprint_unavailable_or_changed(
                &file.path,
                &metadata,
                file.fingerprint.as_ref(),
            ) {
                return Ok(item_result(item, RestoreStatus::Unknown, reason, false));
            }
        }
        let session = match self.inspector.inspect() {
            Ok(session) => session,
            Err(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Unknown,
                    "Editor session inspection is unavailable; Visual Studio Code state could not be verified. Check the editor before retrying.",
                    false,
                ))
            }
        };
        let matched = match_existing_window(
            &session,
            state.profile.as_deref(),
            state.workspace_root.as_deref(),
            state.workspace_file.as_deref(),
            &state.files,
        );
        match matched {
            ExistingMatchOutcome::Found(matched) if matched.all_files_open => Ok(item_result(
                item,
                RestoreStatus::Succeeded,
                "Verified the unique matching Visual Studio Code window, recorded files, and requested positions through a fresh editor readback.",
                true,
            )),
            ExistingMatchOutcome::Found(matched) if matched.all_objects_open => Ok(item_result(
                item,
                RestoreStatus::Succeeded,
                "Verified the recorded Visual Studio Code objects in the unique matching window, but the requested line or column could not be independently read back.",
                false,
            )),
            ExistingMatchOutcome::Ambiguous => Ok(item_result(
                item,
                RestoreStatus::Unknown,
                "Multiple Visual Studio Code windows match the recorded target; the correct window and position could not be identified without acting on an ambiguous target.",
                false,
            )),
            ExistingMatchOutcome::None | ExistingMatchOutcome::Found(_) => Ok(item_result(
                item,
                RestoreStatus::Unknown,
                "The matching Visual Studio Code window or files were not confirmed; check the editor before retrying.",
                false,
            )),
        }
    }
}

fn parse_state(item: &RestorePlanItem) -> Option<VSCodeExecutionState> {
    let state = item
        .current_state
        .as_deref()
        .and_then(|state| serde_json::from_str::<VSCodeExecutionState>(state).ok())?;
    if state.schema > 2 {
        return None;
    }
    let has_workspace = state.workspace_root.is_some() || state.workspace_file.is_some();
    (has_workspace || !state.files.is_empty()).then_some(state)
}

fn item_result(
    item: &RestorePlanItem,
    status: RestoreStatus,
    message: impl Into<String>,
    verified: bool,
) -> RestoreItemResult {
    RestoreItemResult {
        item_id: item.id.clone(),
        status,
        message: message.into(),
        verified,
    }
}

fn unavailable_item(observation: &Observation, reason: &str) -> RestorePlanItem {
    RestorePlanItem {
        id: format!("vscode-preview-{}", observation.id),
        observation_id: observation.id.clone(),
        adapter_id: "vscode".into(),
        title: observation
            .title
            .clone()
            .unwrap_or_else(|| "Visual Studio Code target".into()),
        source_kind: observation.source.kind,
        disposition: RestoreDisposition::Unavailable,
        reason: Some(reason.to_owned()),
        proposed_action: "No action; captured evidence remains view-only.".into(),
        current_state: None,
        version_diff: None,
    }
}

fn plan_title(observation: &Observation, request: &ParsedRequest) -> String {
    if let Some(title) = observation.title.clone() {
        return title;
    }
    if let Some(path) = request
        .files
        .first()
        .map(|file| file.path.as_path())
        .or(request.workspace_file.as_deref())
        .or(request.workspace_root.as_deref())
    {
        if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
            return name.to_owned();
        }
    }
    "Visual Studio Code target".into()
}

struct ExistingMatch<'a> {
    window: &'a EditorWindowState,
    workspace_matched: bool,
    all_objects_open: bool,
    all_files_open: bool,
}

enum ExistingMatchOutcome<'a> {
    Found(ExistingMatch<'a>),
    Ambiguous,
    None,
}

fn match_existing_window<'a>(
    session: &'a EditorSessionState,
    profile: Option<&str>,
    workspace_root: Option<&Path>,
    workspace_file: Option<&Path>,
    files: &[StateFile],
) -> ExistingMatchOutcome<'a> {
    let candidates: Vec<&EditorWindowState> = session
        .windows
        .iter()
        .filter(|window| window.profile.as_deref() == profile)
        .collect();
    let has_workspace = workspace_root.is_some() || workspace_file.is_some();
    if has_workspace {
        let matches = candidates
            .into_iter()
            .filter(|window| {
                workspace_root
                    .map(|root| {
                        window
                            .workspace_root
                            .as_deref()
                            .is_some_and(|candidate| paths_equal(candidate, root))
                    })
                    .unwrap_or(true)
                    && workspace_file
                        .map(|file| {
                            window
                                .workspace_file
                                .as_deref()
                                .is_some_and(|candidate| paths_equal(candidate, file))
                        })
                        .unwrap_or(true)
            })
            .map(|window| {
                let all_objects_open = open_objects_cover(window, files);
                ExistingMatch {
                    workspace_matched: true,
                    all_objects_open,
                    all_files_open: all_objects_open && open_files_cover(window, files),
                    window,
                }
            })
            .collect();
        return select_unique_match(matches, |matched| {
            (
                usize::from(matched.all_files_open),
                open_object_count(matched.window, files),
            )
        });
    }
    if files.is_empty() {
        return ExistingMatchOutcome::None;
    }
    let matches = candidates
        .into_iter()
        .filter_map(|window| {
            let all_objects_open = open_objects_cover(window, files);
            let object_count = open_object_count(window, files);
            (object_count > 0).then_some(ExistingMatch {
                window,
                workspace_matched: false,
                all_objects_open,
                all_files_open: all_objects_open && open_files_cover(window, files),
            })
        })
        .collect();
    select_unique_match(matches, |matched| {
        (
            usize::from(matched.all_files_open),
            open_object_count(matched.window, files),
        )
    })
}

fn select_unique_match<'a>(
    mut matches: Vec<ExistingMatch<'a>>,
    score: impl Fn(&ExistingMatch<'a>) -> (usize, usize),
) -> ExistingMatchOutcome<'a> {
    let Some(best_score) = matches.iter().map(&score).max() else {
        return ExistingMatchOutcome::None;
    };
    let mut best = matches
        .drain(..)
        .filter(|matched| score(matched) == best_score);
    let Some(only) = best.next() else {
        return ExistingMatchOutcome::None;
    };
    if best.next().is_some() {
        ExistingMatchOutcome::Ambiguous
    } else {
        ExistingMatchOutcome::Found(only)
    }
}

fn open_files_cover(window: &EditorWindowState, files: &[StateFile]) -> bool {
    files.iter().all(|file| open_file_matches(window, file))
}

fn open_objects_cover(window: &EditorWindowState, files: &[StateFile]) -> bool {
    files.iter().all(|file| open_object_matches(window, file))
}

fn open_object_count(window: &EditorWindowState, files: &[StateFile]) -> usize {
    files
        .iter()
        .filter(|file| open_object_matches(window, file))
        .count()
}

fn open_object_matches(window: &EditorWindowState, file: &StateFile) -> bool {
    window
        .open_files
        .iter()
        .any(|open| paths_equal(&open.path, &file.path))
}

fn open_file_matches(window: &EditorWindowState, file: &StateFile) -> bool {
    window.open_files.iter().any(|open| {
        if !paths_equal(&open.path, &file.path) {
            return false;
        }
        match (file.position, open.position) {
            (Some(expected), Some(actual)) => {
                file.position_status == Some(PositionValidation::Valid) && expected == actual
            }
            (Some(_), None) => false,
            (None, _) => true,
        }
    })
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    } else {
        left == right
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchMode {
    ReuseExisting,
    NewWindow,
}

fn planned_commands(
    installation: &InstallationInfo,
    state: &VSCodeExecutionState,
    workspace_matched: bool,
    mode: LaunchMode,
) -> Vec<CommandSpec> {
    let program = installation
        .executable
        .clone()
        .unwrap_or_else(|| PathBuf::from("code"));
    let mut commands = Vec::new();
    let has_workspace = state.workspace_root.is_some() || state.workspace_file.is_some();
    let mut fresh_window = mode == LaunchMode::NewWindow;
    if has_workspace && !workspace_matched {
        if let Some(workspace) = state
            .workspace_file
            .as_ref()
            .or(state.workspace_root.as_ref())
        {
            commands.push(build_command(
                &program,
                state,
                None,
                workspace,
                !fresh_window,
            ));
            fresh_window = false;
        }
    }
    for file in &state.files {
        commands.push(build_command(
            &program,
            state,
            file.launch_position,
            &file.path,
            !fresh_window,
        ));
        fresh_window = false;
    }
    commands
}

fn build_command(
    program: &Path,
    state: &VSCodeExecutionState,
    position: Option<EditorPosition>,
    path: &Path,
    reuse_window: bool,
) -> CommandSpec {
    let mut spec = CommandSpec::new(program.to_path_buf());
    if let Some(profile) = state.profile.as_deref() {
        spec = spec.arg_pair("--profile", profile);
    }
    if let Some(remote) = state.remote_target.as_deref() {
        spec = spec.arg_pair("--remote", remote);
    }
    spec = spec.arg(if reuse_window {
        "--reuse-window"
    } else {
        "--new-window"
    });
    if let Some(position) = position {
        let goto = format!("{}:{}:{}", path.display(), position.line, position.column);
        spec.arg_pair("--goto", goto)
    } else {
        spec.arg(path.as_os_str().to_os_string())
    }
}

impl VSCodeAdapter {
    fn place_window_for_bounds(
        &self,
        window: &EditorWindowState,
        bounds: Option<WindowBounds>,
    ) -> CoreResult<Option<&'static str>> {
        let Some(bounds) = bounds else {
            return Ok(None);
        };
        match self.inspector.place_window(window, bounds) {
            Ok(()) => Ok(Some("window positioned for the current display")),
            Err(CoreError::Unavailable(_)) => Ok(Some(
                "window positioning is unavailable; visibility could not be adjusted",
            )),
            Err(error) => Err(error),
        }
    }

    fn wait_for_new_target_window(
        &self,
        state: &VSCodeExecutionState,
        workspace_first: bool,
        baseline_window_ids: &HashSet<String>,
    ) -> Option<EditorWindowState> {
        let deadline = Instant::now() + self.new_window_verify_timeout;
        loop {
            if let Ok(session) = self.inspector.inspect() {
                let fresh_session = EditorSessionState {
                    windows: session
                        .windows
                        .into_iter()
                        .filter(|window| !baseline_window_ids.contains(&window.window_id))
                        .collect(),
                };
                let first_file = (!workspace_first)
                    .then(|| state.files.first())
                    .flatten()
                    .map(std::slice::from_ref)
                    .unwrap_or(&[]);
                if let ExistingMatchOutcome::Found(matched) = match_existing_window(
                    &fresh_session,
                    state.profile.as_deref(),
                    state.workspace_root.as_deref(),
                    state.workspace_file.as_deref(),
                    first_file,
                ) {
                    let first_target_ready = if workspace_first {
                        matched.workspace_matched
                    } else {
                        matched.all_objects_open
                    };
                    if first_target_ready {
                        return Some(matched.window.clone());
                    }
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            if self.new_window_poll_interval.is_zero() {
                thread::yield_now();
            } else {
                thread::sleep(self.new_window_poll_interval.min(deadline - now));
            }
        }
    }

    fn probe_vscode_installation(&self, prefer_insiders: bool) -> CoreResult<InstallationInfo> {
        let (primary, fallback) = if prefer_insiders {
            (AppKind::VSCodeInsiders, AppKind::VSCode)
        } else {
            (AppKind::VSCode, AppKind::VSCodeInsiders)
        };
        match self.installation.probe(primary) {
            Ok(info) if info.installed => Ok(info),
            Ok(primary_missing) => match self.installation.probe(fallback) {
                Ok(info) if info.installed => Ok(info),
                Ok(_) | Err(_) => Ok(primary_missing),
            },
            Err(error) => Err(error),
        }
    }

    fn execute_item(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        let Some(state) = parse_state(item) else {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "Visual Studio Code preview state is missing or invalid; preview again before restoring.",
                false,
            ));
        };
        let installation = match self.probe_vscode_installation(state.prefer_insiders) {
            Ok(info) if info.installed => info,
            Ok(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Skipped,
                    "Visual Studio Code is no longer available; nothing was launched.",
                    false,
                ))
            }
            Err(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "Visual Studio Code installation could not be verified before launch.",
                    false,
                ))
            }
        };

        let valid_workspace_root = state.workspace_root.clone().filter(|root| {
            matches!(
                self.file_probe.probe(root),
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::Directory
            )
        });
        let valid_workspace_file = match state.workspace_file.as_ref() {
            Some(file) => match self.file_probe.probe(file) {
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::File => {
                    if let Some(reason) = self.fingerprint_unavailable_or_changed(
                        file,
                        &metadata,
                        state.workspace_file_fingerprint.as_ref(),
                    ) {
                        return Ok(item_result(item, RestoreStatus::Failed, reason, false));
                    }
                    Some(file.clone())
                }
                _ => None,
            },
            None => None,
        };
        let mut valid_files = Vec::new();
        let mut missing_files = 0_usize;
        for file in &state.files {
            match self.file_probe.probe(&file.path) {
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::File => {
                    if let Some(reason) = self.fingerprint_unavailable_or_changed(
                        &file.path,
                        &metadata,
                        file.fingerprint.as_ref(),
                    ) {
                        return Ok(item_result(item, RestoreStatus::Failed, reason, false));
                    }
                    valid_files.push(file.clone());
                }
                _ => missing_files += 1,
            }
        }
        let has_workspace = valid_workspace_root.is_some() || valid_workspace_file.is_some();
        if !has_workspace && valid_files.is_empty() {
            return Ok(item_result(
                item,
                RestoreStatus::Skipped,
                "The recorded Visual Studio Code workspace and files are no longer available; nothing was launched.",
                false,
            ));
        }

        let mut state = state;
        let skipped_files = state.skipped_files.max(missing_files);
        state.workspace_root = valid_workspace_root;
        state.workspace_file = valid_workspace_file;
        state.files = valid_files;
        let (session, inspector_degraded) = match self.inspector.inspect() {
            Ok(session) => (Some(session), false),
            Err(_) => (None, true),
        };
        let baseline_window_ids = session.as_ref().map(|session| {
            session
                .windows
                .iter()
                .map(|window| window.window_id.clone())
                .collect::<HashSet<_>>()
        });
        let mut ambiguous_existing = false;
        let mut existing = session.as_ref().and_then(|session| {
            match match_existing_window(
                session,
                state.profile.as_deref(),
                state.workspace_root.as_deref(),
                state.workspace_file.as_deref(),
                &state.files,
            ) {
                ExistingMatchOutcome::Found(matched) => Some(matched),
                ExistingMatchOutcome::Ambiguous => {
                    ambiguous_existing = true;
                    None
                }
                ExistingMatchOutcome::None => None,
            }
        });
        let mut notes: Vec<String> = Vec::new();
        if ambiguous_existing {
            notes.push(
                "multiple matching windows made reuse ambiguous; a separate new window was requested"
                    .into(),
            );
        }
        if existing
            .as_ref()
            .is_some_and(|matched| matched.all_files_open)
        {
            let matched_window = existing
                .as_ref()
                .expect("checked existing match")
                .window
                .clone();
            match self.place_window_for_bounds(&matched_window, state.adapted_bounds) {
                Ok(Some(note)) => notes.push(note.into()),
                Ok(None) => {}
                Err(CoreError::NotFound(_)) => {
                    existing = None;
                    notes.push(
                        "matched window disappeared before placement; reopening current targets"
                            .into(),
                    );
                }
                Err(error) => {
                    return Ok(item_result(
                        item,
                        RestoreStatus::Failed,
                        format!(
                            "The existing window was matched, but positioning it for the current display failed: {error}. No duplicate window was launched."
                        ),
                        false,
                    ));
                }
            }
            if existing.is_some() {
                match self.inspector.focus_window(&matched_window) {
                    Ok(()) => notes.push("window focused".into()),
                    Err(CoreError::Unavailable(_)) => {
                        notes.push("window reused without focus support".into())
                    }
                    Err(CoreError::NotFound(_)) => {
                        existing = None;
                        notes.push(
                            "matched window disappeared before reuse; reopening current targets"
                                .into(),
                        );
                    }
                    Err(_) => notes.push("window reused; focus request failed".into()),
                }
            }
            if existing.is_some() {
                return Ok(item_result(
                    item,
                    RestoreStatus::Succeeded,
                    format!(
                        "Reused existing Visual Studio Code window without launching duplicates ({}).",
                        notes.join("; ")
                    ),
                    true,
                ));
            }
        }
        if let Some(matched) = existing.as_ref() {
            let matched_window = matched.window.clone();
            match self.inspector.focus_window(&matched_window) {
                Ok(()) => {
                    notes.push("matched window focused before opening remaining targets".into())
                }
                Err(CoreError::Unavailable(_)) => {
                    notes.push("matched window reused without focus support".into())
                }
                Err(CoreError::NotFound(_)) => {
                    existing = None;
                    notes.push(
                        "matched window disappeared before opening remaining targets; reopening current targets"
                            .into(),
                    );
                }
                Err(_) => notes.push("matched window reuse requested; focus failed".into()),
            }
        }
        let workspace_matched = existing
            .as_ref()
            .is_some_and(|matched| matched.workspace_matched);
        let launch_mode = if existing.is_some() {
            LaunchMode::ReuseExisting
        } else {
            LaunchMode::NewWindow
        };
        let commands = planned_commands(&installation, &state, workspace_matched, launch_mode);
        if commands.is_empty() {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "No Visual Studio Code launch command could be planned for the remaining targets.",
                false,
            ));
        }
        let workspace_first = launch_mode == LaunchMode::NewWindow
            && (state.workspace_root.is_some() || state.workspace_file.is_some())
            && !workspace_matched;

        for (index, command) in commands.iter().enumerate() {
            match self.launcher.launch(command) {
                Ok(outcome) if outcome.started => {
                    if index == 0 && launch_mode == LaunchMode::NewWindow && commands.len() > 1 {
                        let Some(baseline_window_ids) = baseline_window_ids.as_ref() else {
                            return Ok(item_result(
                                item,
                                RestoreStatus::Unknown,
                                "Existing Visual Studio Code windows could not be inspected before creating a new window, so the new window could not be distinguished safely. No reuse command was sent for the remaining targets.",
                                false,
                            ));
                        };
                        let Some(new_window) = self.wait_for_new_target_window(
                            &state,
                            workspace_first,
                            baseline_window_ids,
                        ) else {
                            return Ok(item_result(
                                item,
                                RestoreStatus::Unknown,
                                "Visual Studio Code created a new window, but the new target window could not be independently verified before applying the remaining targets. No reuse command was sent; inspect the editor before retrying.",
                                false,
                            ));
                        };
                        if let Err(error) = self.inspector.focus_window(&new_window) {
                            return Ok(item_result(
                                item,
                                RestoreStatus::Unknown,
                                format!(
                                    "Visual Studio Code created and verified a new target window, but it could not be focused before applying the remaining targets ({error}). No reuse command was sent; inspect the editor before retrying."
                                ),
                                false,
                            ));
                        }
                        notes.push(
                            "verified and focused the new target window before reusing it for remaining targets"
                                .into(),
                        );
                    }
                }
                Ok(outcome) => {
                    let message = outcome
                        .message
                        .unwrap_or_else(|| "Visual Studio Code launch did not start.".into());
                    return Ok(item_result(
                        item,
                        if index == 0 {
                            RestoreStatus::Failed
                        } else {
                            RestoreStatus::Unknown
                        },
                        if index == 0 {
                            message
                        } else {
                            format!(
                                "Earlier launch steps succeeded, but a later step did not start: {message}. Inspect Visual Studio Code before retrying."
                            )
                        },
                        false,
                    ));
                }
                Err(error) => {
                    return Ok(item_result(
                        item,
                        if index == 0 {
                            RestoreStatus::Failed
                        } else {
                            RestoreStatus::Unknown
                        },
                        if index == 0 {
                            format!("Visual Studio Code launch failed: {error}")
                        } else {
                            format!(
                                "Earlier launch steps succeeded, but a later step failed: {error}. Inspect Visual Studio Code before retrying."
                            )
                        },
                        false,
                    ))
                }
            }
        }

        if skipped_files > 0 {
            notes.push(format!("{skipped_files} recorded file(s) were skipped"));
        }
        if inspector_degraded || state.inspector_degraded {
            notes.push("existing-window inspection was unavailable; no reuse was assumed".into());
        }
        let refreshed = self.inspector.inspect().ok();
        let refreshed_match = refreshed.as_ref().map(|session| {
            match_existing_window(
                session,
                state.profile.as_deref(),
                state.workspace_root.as_deref(),
                state.workspace_file.as_deref(),
                &state.files,
            )
        });
        let matched = match refreshed_match.as_ref() {
            Some(ExistingMatchOutcome::Found(matched)) if matched.all_files_open => Some(matched),
            _ => None,
        };
        let objects_confirmed = matches!(
            refreshed_match.as_ref(),
            Some(ExistingMatchOutcome::Found(matched)) if matched.all_objects_open
        );
        if matches!(refreshed_match, Some(ExistingMatchOutcome::Ambiguous)) {
            notes.push(
                "the final readback matched multiple windows and could not identify a unique target"
                    .into(),
            );
        }
        if let Some(matched) = matched.as_ref() {
            match self.place_window_for_bounds(matched.window, state.adapted_bounds) {
                Ok(Some(note)) => notes.push(note.into()),
                Ok(None) => {}
                Err(error) => {
                    return Ok(item_result(
                        item,
                        RestoreStatus::Unknown,
                        format!(
                            "Visual Studio Code opened the targets, but positioning the window failed: {error}. Inspect the editor before retrying."
                        ),
                        false,
                    ));
                }
            }
            match self.inspector.focus_window(matched.window) {
                Ok(()) => notes.push("window focused".into()),
                Err(CoreError::Unavailable(_)) => notes.push("focusing is unavailable".into()),
                Err(_) => notes.push("focus request failed".into()),
            }
        } else if state.adapted_bounds.is_some() {
            notes.push(
                "adapted window bounds could not be applied because the editor was not inspectable"
                    .into(),
            );
        }
        let verified = matched.is_some();
        let suffix = if notes.is_empty() {
            String::new()
        } else {
            format!(" ({})", notes.join("; "))
        };
        let requested_position = state.files.iter().any(|file| file.position.is_some());
        Ok(item_result(
            item,
            RestoreStatus::Succeeded,
            if verified {
                format!(
                    "Verified the unique Visual Studio Code window, recorded objects, and requested line/column positions through a fresh readback{suffix}."
                )
            } else if objects_confirmed && requested_position {
                format!(
                    "Visual Studio Code opened the recorded objects in the unique target window, but the requested line/column could not be independently verified{suffix}."
                )
            } else if objects_confirmed {
                format!(
                    "Visual Studio Code opened the recorded objects in the unique target window{suffix}."
                )
            } else {
                format!(
                    "Visual Studio Code launch commands were accepted{suffix}; the final window, object, or position state could not be uniquely verified."
                )
            },
            verified,
        ))
    }
}

impl RestoreAdapter for VSCodeAdapter {
    fn adapter_id(&self) -> &str {
        "vscode"
    }

    fn capabilities(&self) -> Capabilities {
        let (reopen, notes) = match self.probe_vscode_installation(false) {
            Ok(info) if info.installed => (
                if info.executable.is_some() {
                    CapabilitySupport::Supported
                } else {
                    CapabilitySupport::Partial
                },
                format!(
                    "Visual Studio Code {} detected; existing-window reuse depends on the configured editor session inspector.",
                    info.version.as_deref().unwrap_or("(version unknown)")
                ),
            ),
            Ok(_) => (
                CapabilitySupport::Unsupported,
                "Visual Studio Code installation was not detected.".into(),
            ),
            Err(_) => (
                CapabilitySupport::Unknown,
                "Visual Studio Code installation status could not be verified.".into(),
            ),
        };
        Capabilities {
            record: CapabilitySupport::Unsupported,
            search: CapabilitySupport::Unsupported,
            reopen,
            locate: CapabilitySupport::Partial,
            notes: Some(notes),
        }
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        is_vscode_observation(observation)
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.preview_observation(observation)
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.execute_item(item)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.verify_item(item)
    }
}

#[derive(Debug, Clone)]
struct RequestedFile {
    path: PathBuf,
    position: Option<EditorPosition>,
    historical_version: Option<VersionEvidence>,
    historical_git: Option<GitEvidence>,
}

#[derive(Debug, Clone, Default)]
struct ParsedRequest {
    profile: Option<String>,
    remote_target: Option<String>,
    prefer_insiders: bool,
    workspace_root: Option<PathBuf>,
    workspace_file: Option<PathBuf>,
    files: Vec<RequestedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct StateFile {
    path: PathBuf,
    #[serde(default)]
    position: Option<EditorPosition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch_position: Option<EditorPosition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    position_status: Option<PositionValidation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fingerprint: Option<TargetFingerprint>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum PositionValidation {
    Valid,
    OutOfBounds,
    Unavailable,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct TargetFingerprint {
    metadata: Option<VersionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_hash: Option<VersionEvidence>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct VSCodeExecutionState {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    remote_target: Option<String>,
    #[serde(default)]
    prefer_insiders: bool,
    #[serde(default)]
    workspace_root: Option<PathBuf>,
    #[serde(default)]
    workspace_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_file_fingerprint: Option<TargetFingerprint>,
    #[serde(default)]
    files: Vec<StateFile>,
    #[serde(default)]
    skipped_files: usize,
    #[serde(default)]
    existing_window_id: Option<String>,
    #[serde(default)]
    reuse_mode: String,
    #[serde(default)]
    version_status: String,
    #[serde(default)]
    inspector_degraded: bool,
    #[serde(default)]
    adapted_bounds: Option<WindowBounds>,
    #[serde(default)]
    summary: String,
}

pub fn parse_editor_position(value: &serde_json::Value) -> Option<EditorPosition> {
    if let Some(text) = value.as_str() {
        let mut parts = text.trim().split(':');
        let line = parts.next()?.parse::<u32>().ok()?;
        let column = parts.next().and_then(|part| part.parse().ok()).unwrap_or(1);
        return valid_position(line, column);
    }
    let object = value.as_object()?;
    if let Some(nested) = object.get("position").or_else(|| object.get("cursor")) {
        if let Some(position) = parse_editor_position(nested) {
            return Some(position);
        }
    }
    let line = object
        .get("line")
        .or_else(|| object.get("line_number"))
        .and_then(json_u32)?;
    let column = object
        .get("column")
        .or_else(|| object.get("character"))
        .or_else(|| object.get("col"))
        .and_then(json_u32)
        .unwrap_or(1);
    valid_position(line, column)
}

fn json_u32(value: &serde_json::Value) -> Option<u32> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .and_then(|number| u32::try_from(number).ok())
}

fn valid_position(line: u32, column: u32) -> Option<EditorPosition> {
    (line > 0 && column > 0).then_some(EditorPosition { line, column })
}

fn validate_local_position(path: &Path, position: EditorPosition) -> PositionValidation {
    let Ok(file) = File::open(path) else {
        return PositionValidation::Unavailable;
    };
    let mut reader = BufReader::new(file);
    let mut line_bytes = Vec::new();
    let mut line_number = 0_u32;
    let mut ended_with_newline = false;
    loop {
        line_bytes.clear();
        match reader.read_until(b'\n', &mut line_bytes) {
            Ok(0) => {
                return if line_number == 0 {
                    if position.line == 1 && position.column == 1 {
                        PositionValidation::Valid
                    } else {
                        PositionValidation::OutOfBounds
                    }
                } else if ended_with_newline
                    && position.line == line_number.saturating_add(1)
                    && position.column == 1
                {
                    PositionValidation::Valid
                } else {
                    PositionValidation::OutOfBounds
                };
            }
            Ok(_) => {
                ended_with_newline = line_bytes.ends_with(b"\n");
                line_number = line_number.saturating_add(1);
                if line_number != position.line {
                    continue;
                }
                let content = strip_line_ending(&line_bytes);
                let columns = String::from_utf8_lossy(content).encode_utf16().count();
                let max_column = columns.saturating_add(1);
                return if usize::try_from(position.column).is_ok_and(|value| value <= max_column) {
                    PositionValidation::Valid
                } else {
                    PositionValidation::OutOfBounds
                };
            }
            Err(_) => return PositionValidation::Unavailable,
        }
    }
}

fn strip_line_ending(mut line: &[u8]) -> &[u8] {
    if line.ends_with(b"\n") {
        line = &line[..line.len() - 1];
    }
    if line.ends_with(b"\r") {
        line = &line[..line.len() - 1];
    }
    line
}

fn extract_target(observation: &Observation) -> Option<RestoreTarget> {
    if let Some(mut target) = observation.restore.clone() {
        if target.value.trim().is_empty() {
            if let Some(uri) = observation.uri.clone() {
                target.value = uri;
            } else if !observation.object_id.trim().is_empty() {
                target.value = observation.object_id.clone();
            }
        }
        if target.value.trim().is_empty()
            && target.workspace_root.is_none()
            && !target
                .metadata
                .get("files")
                .is_some_and(serde_json::Value::is_array)
            && !target
                .metadata
                .get("open_files")
                .is_some_and(serde_json::Value::is_array)
            && target
                .metadata
                .get("workspace_root")
                .and_then(serde_json::Value::as_str)
                .map_or(true, |value| value.trim().is_empty())
            && target
                .metadata
                .get("workspace_file")
                .and_then(serde_json::Value::as_str)
                .map_or(true, |value| value.trim().is_empty())
        {
            return None;
        }
        return Some(target);
    }
    let value = observation.uri.clone().or_else(|| {
        (!observation.object_id.trim().is_empty()).then(|| observation.object_id.clone())
    })?;
    let kind = if observation.source.kind == SourceKind::Workspace {
        "workspace"
    } else {
        "file"
    };
    Some(RestoreTarget {
        kind: kind.into(),
        value,
        app: observation.app.clone(),
        metadata: observation.payload.clone(),
        ..RestoreTarget::default()
    })
}

fn parse_request(observation: &Observation) -> Option<ParsedRequest> {
    let target = extract_target(observation)?;
    let mut request = ParsedRequest {
        profile: target
            .profile
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| string_field(&target.metadata, &["profile", "vscode_profile"]))
            .or_else(|| string_field(&observation.payload, &["profile", "vscode_profile"]))
            .map(|value| value.trim().to_owned()),
        remote_target: target
            .remote_target
            .clone()
            .filter(|value| !value.trim().is_empty()),
        prefer_insiders: prefers_vscode_insiders(observation),
        ..ParsedRequest::default()
    };

    let kind = target.kind.trim().to_ascii_lowercase();
    let value_path = nonempty_path(&target.value);
    if matches!(
        kind.as_str(),
        "workspace" | "workspace_root" | "folder" | "directory"
    ) {
        if let Some(path) = value_path {
            if is_workspace_file(&path) {
                request.workspace_file = Some(path);
            } else {
                request.workspace_root = Some(path);
            }
        }
    } else if kind == "workspace_file" {
        if let Some(path) = value_path {
            if is_workspace_file(&path) {
                request.workspace_file = Some(path);
            } else {
                request.files.push(RequestedFile {
                    path,
                    position: target.position.as_ref().and_then(parse_editor_position),
                    historical_version: None,
                    historical_git: None,
                });
            }
        }
    } else if let Some(path) = value_path {
        request.files.push(RequestedFile {
            path,
            position: target.position.as_ref().and_then(parse_editor_position),
            historical_version: None,
            historical_git: None,
        });
    }
    if let Some(root) = target.workspace_root.as_deref().and_then(nonempty_path) {
        assign_workspace_candidate(&mut request, root);
    }
    if request.workspace_root.is_none() && request.workspace_file.is_none() {
        for key in ["workspace_root", "workspace_file"] {
            let candidate = string_field(&target.metadata, &[key])
                .or_else(|| string_field(&observation.payload, &[key]))
                .and_then(|value| nonempty_path(&value));
            if let Some(candidate) = candidate {
                assign_workspace_candidate(&mut request, candidate);
            }
        }
    }

    let metadata_files = target
        .metadata
        .get("files")
        .or_else(|| target.metadata.get("open_files"))
        .or_else(|| observation.payload.get("files"))
        .or_else(|| observation.payload.get("open_files"));
    if let Some(files) = metadata_files.and_then(|value| value.as_array()) {
        for value in files {
            if let Some(file) = parse_requested_file(value) {
                if !request
                    .files
                    .iter()
                    .any(|existing| paths_equal(&existing.path, &file.path))
                {
                    request.files.push(file);
                }
            }
        }
    }
    if let Some(primary) = request.files.first_mut() {
        if primary.historical_version.is_none() {
            primary.historical_version = observation.version.clone();
        }
        if primary.historical_git.is_none() {
            primary.historical_git = observation.git.clone();
        }
    }
    if request.workspace_root.is_none()
        && request.workspace_file.is_none()
        && request.files.is_empty()
    {
        return None;
    }
    Some(request)
}

fn parse_requested_file(value: &serde_json::Value) -> Option<RequestedFile> {
    if let Some(text) = value.as_str() {
        let path = nonempty_path(text)?;
        return Some(RequestedFile {
            path,
            position: None,
            historical_version: None,
            historical_git: None,
        });
    }
    let object = value.as_object()?;
    let path = ["path", "file", "value"]
        .iter()
        .find_map(|key| object.get(*key).and_then(|candidate| candidate.as_str()))
        .and_then(nonempty_path)?;
    let position = object
        .get("position")
        .or_else(|| object.get("cursor"))
        .and_then(parse_editor_position)
        .or_else(|| parse_editor_position(value));
    let historical_version = object
        .get("version")
        .and_then(|value| serde_json::from_value::<VersionEvidence>(value.clone()).ok());
    let historical_git = object
        .get("git")
        .and_then(|value| serde_json::from_value::<GitEvidence>(value.clone()).ok())
        .or_else(|| {
            object
                .get("git_commit")
                .and_then(|value| value.as_str())
                .map(|commit| GitEvidence {
                    commit: Some(commit.to_owned()),
                    ..GitEvidence::default()
                })
        });
    Some(RequestedFile {
        path,
        position,
        historical_version,
        historical_git,
    })
}

fn string_field(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(|candidate| candidate.as_str())
            .map(str::to_owned)
    })
}

fn nonempty_path(value: &str) -> Option<PathBuf> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

fn assign_workspace_candidate(request: &mut ParsedRequest, path: PathBuf) {
    if is_workspace_file(&path) {
        request.workspace_file.get_or_insert(path);
    } else {
        request.workspace_root.get_or_insert(path);
    }
}

fn is_workspace_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("code-workspace"))
}

fn normalize_vscode_token(value: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in value.trim().to_ascii_lowercase().chars() {
        let mapped = if ch == '_' || ch == ' ' { '-' } else { ch };
        if mapped == '-' {
            if !last_dash {
                out.push('-');
                last_dash = true;
            }
        } else {
            out.push(mapped);
            last_dash = false;
        }
    }
    out.strip_suffix(".exe").unwrap_or(&out).to_owned()
}

fn is_insiders_token(value: &str) -> bool {
    matches!(
        normalize_vscode_token(value).as_str(),
        "vscode-insiders"
            | "vs-code-insiders"
            | "visual-studio-code-insiders"
            | "code-insiders"
            | "code-insiders-exe"
            | "visual-studio-code-insiders-exe"
    )
}

fn is_vscode_token(value: &str) -> bool {
    is_insiders_token(value)
        || matches!(
            normalize_vscode_token(value).as_str(),
            "vscode"
                | "vs-code"
                | "visual-studio-code"
                | "code"
                | "code-exe"
                | "visual-studio-code-exe"
        )
}

fn prefers_vscode_insiders(observation: &Observation) -> bool {
    observation.app.as_deref().is_some_and(is_insiders_token)
        || is_insiders_token(&observation.source.adapter)
        || observation.restore.as_ref().is_some_and(|restore| {
            restore.app.as_deref().is_some_and(is_insiders_token)
                || restore
                    .metadata
                    .get("channel")
                    .and_then(|value| value.as_str())
                    .is_some_and(|channel| channel.eq_ignore_ascii_case("insiders"))
        })
}

fn is_vscode_observation(observation: &Observation) -> bool {
    let adapter = normalize_vscode_token(&observation.source.adapter);
    if is_vscode_token(&observation.source.adapter) {
        return true;
    }
    let activity_restore = observation.source.kind == SourceKind::Activity
        && observation.restore.as_ref().is_some_and(|restore| {
            matches!(
                restore.kind.to_ascii_lowercase().as_str(),
                "workspace" | "file" | "directory"
            )
        });
    if !matches!(adapter.as_str(), "" | "editor" | "code-editor") && !activity_restore {
        return false;
    }
    observation.app.as_deref().is_some_and(is_vscode_token)
        || observation
            .restore
            .as_ref()
            .and_then(|restore| restore.app.as_deref())
            .is_some_and(is_vscode_token)
}

#[derive(Debug, Default)]
struct TargetScan {
    workspace_available: bool,
    workspace_missing: bool,
    valid_files: Vec<StateFile>,
    missing_files: usize,
    unreadable_files: usize,
    changed_files: usize,
    unknown_metadata_files: usize,
    checked_unchanged: usize,
    primary_diff: Option<VersionDiff>,
    reasons: Vec<String>,
}

impl TargetScan {
    fn unavailable_reason(&self) -> Option<String> {
        if !self.valid_files.is_empty() || self.workspace_available {
            return None;
        }
        if let Some(reason) = self.reasons.first() {
            return Some(reason.clone());
        }
        if self.missing_files > 0 || self.workspace_missing {
            return Some(
                "The recorded Visual Studio Code workspace and files are no longer available."
                    .into(),
            );
        }
        None
    }
}

impl VSCodeAdapter {
    fn scan_targets(&self, request: &ParsedRequest) -> TargetScan {
        let mut scan = TargetScan::default();
        if let Some(workspace_file) = request.workspace_file.as_deref() {
            scan.workspace_available = matches!(
                self.file_probe.probe(workspace_file),
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::File
            );
            if !scan.workspace_available {
                scan.workspace_missing = true;
                push_unique(
                    &mut scan.reasons,
                    "The recorded workspace file is missing and will be skipped.",
                );
            }
        } else if let Some(workspace_root) = request.workspace_root.as_deref() {
            scan.workspace_available = matches!(
                self.file_probe.probe(workspace_root),
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::Directory
            );
            if !scan.workspace_available {
                scan.workspace_missing = true;
                push_unique(
                    &mut scan.reasons,
                    "The recorded workspace folder is missing and will be skipped.",
                );
            }
        }

        let mut unknown_history_reasons = Vec::new();
        for file in &request.files {
            let has_history = file.historical_version.is_some()
                || file
                    .historical_git
                    .as_ref()
                    .and_then(|git| git.commit.as_deref())
                    .is_some();
            match assess_versioned_file(
                &file.path,
                file.historical_version.as_ref(),
                file.historical_git.as_ref(),
                self.file_probe.as_ref(),
                self.version_probe.as_ref(),
            ) {
                FileTargetCheck::Missing | FileTargetCheck::WrongKind { .. } => {
                    scan.missing_files += 1;
                }
                FileTargetCheck::ProbeError { reason } => {
                    scan.unreadable_files += 1;
                    push_unique(&mut scan.reasons, &reason);
                }
                FileTargetCheck::Unchanged { .. } => {
                    scan.checked_unchanged += 1;
                    scan.valid_files.push(StateFile {
                        path: file.path.clone(),
                        position: file.position,
                        launch_position: None,
                        position_status: None,
                        fingerprint: None,
                    });
                }
                FileTargetCheck::Changed { diff, .. } => {
                    scan.changed_files += 1;
                    if scan.primary_diff.is_none() {
                        scan.primary_diff = Some(diff);
                    }
                    scan.valid_files.push(StateFile {
                        path: file.path.clone(),
                        position: file.position,
                        launch_position: None,
                        position_status: None,
                        fingerprint: None,
                    });
                }
                FileTargetCheck::Unknown { reason, .. } => {
                    if has_history {
                        unknown_history_reasons.push(reason);
                    } else {
                        scan.unknown_metadata_files += 1;
                        if request.files.len() == 1 {
                            unknown_history_reasons.push(reason);
                        }
                    }
                    scan.valid_files.push(StateFile {
                        path: file.path.clone(),
                        position: file.position,
                        launch_position: None,
                        position_status: None,
                        fingerprint: None,
                    });
                }
            }
        }

        if scan.missing_files > 0 {
            let message = if scan.valid_files.is_empty() && scan.workspace_available {
                "All recorded files are missing; only the workspace can be reopened."
            } else if scan.valid_files.is_empty() {
                "The recorded files are missing."
            } else {
                "One or more recorded files are missing and will be skipped; only available targets will be opened."
            };
            push_unique(&mut scan.reasons, message);
        }
        if scan.unreadable_files > 0 {
            push_unique(
                &mut scan.reasons,
                "One or more recorded files could not be inspected and will be skipped.",
            );
        }
        if scan.changed_files > 0 {
            if let Some(diff) = &scan.primary_diff {
                push_unique(&mut scan.reasons, &diff.summary);
            }
            if scan.changed_files > 1 {
                push_unique(
                    &mut scan.reasons,
                    &format!(
                        "{} files changed since capture; their current versions will be opened without overwriting or rolling back.",
                        scan.changed_files
                    ),
                );
            }
        }
        for reason in unknown_history_reasons {
            push_unique(&mut scan.reasons, &reason);
        }
        if scan.unknown_metadata_files > 0 && request.files.len() > 1 {
            push_unique(
                &mut scan.reasons,
                &format!(
                    "{} recorded files have no version metadata; their current on-disk versions will be opened as-is without overwriting or rolling back.",
                    scan.unknown_metadata_files
                ),
            );
        }
        scan
    }
}

fn push_unique(reasons: &mut Vec<String>, reason: &str) {
    let trimmed = reason.trim();
    if !trimmed.is_empty() && !reasons.iter().any(|existing| existing == trimmed) {
        reasons.push(trimmed.to_owned());
    }
}

impl VSCodeAdapter {
    fn preview_observation(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        let Some(request) = parse_request(observation) else {
            return Ok(unavailable_item(
                observation,
                "No Visual Studio Code workspace or file target was recorded.",
            ));
        };
        let installation = match self.probe_vscode_installation(request.prefer_insiders) {
            Ok(info) if info.installed => info,
            Ok(info) => {
                return Ok(unavailable_item(
                    observation,
                    format!(
                        "Visual Studio Code installation was not found. {}",
                        info.detail.unwrap_or_default()
                    )
                    .trim(),
                ))
            }
            Err(_) => {
                return Ok(unavailable_item(
                    observation,
                    "Visual Studio Code installation could not be verified; restore is unavailable until the executable can be checked.",
                ))
            }
        };

        let mut scan = self.scan_targets(&request);
        if let Some(reason) = scan.unavailable_reason() {
            return Ok(unavailable_item(observation, &reason));
        }
        let mut position_reasons = Vec::new();
        for file in &mut scan.valid_files {
            match self.file_probe.probe(&file.path) {
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::File => {
                    file.fingerprint =
                        Some(match self.capture_fingerprint(&file.path, &metadata) {
                            Ok(fingerprint) => fingerprint,
                            Err(reason) => return Ok(unavailable_item(observation, reason)),
                        });
                }
                _ => {
                    return Ok(unavailable_item(
                        observation,
                        "A recorded Visual Studio Code file could not be re-read for identity verification.",
                    ));
                }
            }
            self.prepare_file_position(file, &mut position_reasons);
        }
        for reason in position_reasons {
            push_unique(&mut scan.reasons, &reason);
        }
        let (session, inspector_degraded) = match self.inspector.inspect() {
            Ok(session) => (Some(session), false),
            Err(_) => (None, true),
        };
        if inspector_degraded {
            push_unique(
                &mut scan.reasons,
                "Existing Visual Studio Code windows could not be inspected; a separate new window will be requested without claiming reuse or location verification.",
            );
        }
        let valid_workspace_root = scan
            .workspace_available
            .then(|| request.workspace_root.clone())
            .flatten();
        let valid_workspace_file = scan
            .workspace_available
            .then(|| request.workspace_file.clone())
            .flatten();
        let workspace_file_fingerprint = match valid_workspace_file.as_deref() {
            Some(file) => match self.file_probe.probe(file) {
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::File => {
                    Some(match self.capture_fingerprint(file, &metadata) {
                        Ok(fingerprint) => fingerprint,
                        Err(reason) => return Ok(unavailable_item(observation, reason)),
                    })
                }
                _ => {
                    return Ok(unavailable_item(
                        observation,
                        "The Visual Studio Code workspace file could not be re-read for identity verification.",
                    ));
                }
            },
            None => None,
        };
        let existing_outcome = session.as_ref().map(|session| {
            match_existing_window(
                session,
                request.profile.as_deref(),
                valid_workspace_root.as_deref(),
                valid_workspace_file.as_deref(),
                &scan.valid_files,
            )
        });
        let ambiguous_existing = matches!(&existing_outcome, Some(ExistingMatchOutcome::Ambiguous));
        if ambiguous_existing {
            push_unique(
                &mut scan.reasons,
                "Multiple matching Visual Studio Code windows made reuse ambiguous; confirmation will request a separate new window without acting on one of the ambiguous windows.",
            );
        }
        let existing = match existing_outcome {
            Some(ExistingMatchOutcome::Found(matched)) => Some(matched),
            Some(ExistingMatchOutcome::Ambiguous) | Some(ExistingMatchOutcome::None) | None => None,
        };
        let existing_window_id = existing
            .as_ref()
            .map(|matched| matched.window.window_id.clone());
        let workspace_matched = existing
            .as_ref()
            .is_some_and(|matched| matched.workspace_matched);
        let reuse_existing = existing
            .as_ref()
            .is_some_and(|matched| matched.all_files_open)
            && (valid_workspace_root.is_some()
                || valid_workspace_file.is_some()
                || !scan.valid_files.is_empty());
        let launch_mode = if existing.is_some() {
            LaunchMode::ReuseExisting
        } else {
            LaunchMode::NewWindow
        };
        let reuse_mode = if reuse_existing {
            "reuse_existing"
        } else if existing_window_id.is_some() {
            "reuse_window"
        } else if ambiguous_existing {
            "new_window_ambiguous"
        } else if inspector_degraded {
            "new_window_inspection_unavailable"
        } else {
            "new_window"
        };
        let has_unknown = scan.unknown_metadata_files > 0
            || scan
                .reasons
                .iter()
                .any(|reason| reason.to_ascii_lowercase().contains("unknown"));
        let version_status = if scan.primary_diff.is_some() {
            "changed"
        } else if has_unknown {
            "unknown"
        } else if scan.checked_unchanged > 0 {
            "unchanged"
        } else {
            "workspace_only"
        };
        let mut state = VSCodeExecutionState {
            schema: 2,
            profile: request.profile.clone(),
            remote_target: request.remote_target.clone(),
            prefer_insiders: request.prefer_insiders,
            workspace_root: valid_workspace_root,
            workspace_file: valid_workspace_file,
            workspace_file_fingerprint,
            files: scan.valid_files,
            skipped_files: scan.missing_files + scan.unreadable_files,
            existing_window_id: existing_window_id.clone(),
            reuse_mode: reuse_mode.into(),
            version_status: version_status.into(),
            inspector_degraded,
            adapted_bounds: None,
            summary: String::new(),
        };
        state.summary = format!(
            "editor=vscode{}; profile={}; version={}; reuse={}; existing_window={}",
            if state.prefer_insiders {
                "(insiders)"
            } else {
                ""
            },
            state.profile.as_deref().unwrap_or("default"),
            state.version_status,
            state.reuse_mode,
            state.existing_window_id.as_deref().unwrap_or("none")
        );
        let proposed_action = if reuse_existing {
            "Reuse the existing Visual Studio Code window; the recorded targets are already open."
                .to_owned()
        } else {
            let commands = planned_commands(&installation, &state, workspace_matched, launch_mode);
            if commands.is_empty() {
                "Review the Visual Studio Code target before restoring.".into()
            } else {
                commands
                    .iter()
                    .map(CommandSpec::display_command)
                    .collect::<Vec<_>>()
                    .join(" then ")
            }
        };

        Ok(RestorePlanItem {
            id: format!("vscode-preview-{}", observation.id),
            observation_id: observation.id.clone(),
            adapter_id: "vscode".into(),
            title: plan_title(observation, &request),
            source_kind: observation.source.kind,
            disposition: RestoreDisposition::Reopenable,
            reason: (!scan.reasons.is_empty()).then(|| scan.reasons.join(" ")),
            proposed_action,
            current_state: Some(serde_json::to_string(&state)?),
            version_diff: scan.primary_diff,
        })
    }
}

#[cfg(test)]
mod activity_restore_tests {
    use super::*;
    use chrono::Utc;
    use thendock_core::{Capabilities, RestoreTarget, SourceRef};

    #[test]
    fn activity_observations_with_restore_targets_match_vscode_adapter() {
        let now = Utc::now();
        let obs = Observation {
            id: "act-vscode-1".into(),
            device_id: "device-synthetic".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "window:exe:c:/vscode/code.exe".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("lib.rs - Visual Studio Code".into()),
            app: Some("Code".into()),
            project: None,
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: Some(RestoreTarget {
                kind: "file".into(),
                value: r"C:\repo\src\lib.rs".into(),
                app: Some("vscode".into()),
                ..RestoreTarget::default()
            }),
            payload: serde_json::json!({}),
        };
        assert!(is_vscode_observation(&obs));
        let mut no_restore = obs.clone();
        no_restore.restore = None;
        assert!(!is_vscode_observation(&no_restore));
    }

    #[test]
    fn insiders_tokens_and_channel_probe_insiders_before_stable_with_fallback() {
        use std::sync::Mutex;

        assert!(is_vscode_token("Code - Insiders.exe"));
        assert!(is_vscode_token("Visual Studio Code - Insiders"));
        assert!(is_vscode_token("vscode_insiders"));
        assert!(is_insiders_token("Code - Insiders.exe"));
        assert!(!is_insiders_token("Code.exe"));

        let now = Utc::now();
        let mut obs = Observation {
            id: "act-insiders-1".into(),
            device_id: "device-synthetic".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "window:insiders".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("lib.rs - Visual Studio Code - Insiders".into()),
            app: Some("vscode".into()),
            project: None,
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: Some(RestoreTarget {
                kind: "file".into(),
                value: r"C:\repo\src\lib.rs".into(),
                app: Some("vscode".into()),
                metadata: serde_json::json!({ "channel": "insiders" }),
                ..RestoreTarget::default()
            }),
            payload: serde_json::json!({}),
        };
        assert!(is_vscode_observation(&obs));
        assert!(prefers_vscode_insiders(&obs));
        obs.restore.as_mut().unwrap().metadata = serde_json::json!({});
        assert!(!prefers_vscode_insiders(&obs));
        obs.app = Some("Code - Insiders.exe".into());
        assert!(prefers_vscode_insiders(&obs));

        struct RecordingProbe {
            order: Mutex<Vec<AppKind>>,
            insiders_installed: bool,
            stable_installed: bool,
        }
        impl InstallationProbe for RecordingProbe {
            fn probe(&self, app: AppKind) -> CoreResult<InstallationInfo> {
                self.order.lock().unwrap().push(app);
                match app {
                    AppKind::VSCodeInsiders if self.insiders_installed => {
                        Ok(InstallationInfo::installed(
                            "C:/synthetic/Code - Insiders.exe",
                            Some("1.100.0-insider".into()),
                            "test",
                        ))
                    }
                    AppKind::VSCode if self.stable_installed => Ok(InstallationInfo::installed(
                        "C:/synthetic/Code.exe",
                        Some("1.99.0".into()),
                        "test",
                    )),
                    _ => Ok(InstallationInfo::missing("missing")),
                }
            }
        }
        struct NoopInspector;
        impl EditorSessionInspector for NoopInspector {
            fn inspect(&self) -> CoreResult<EditorSessionState> {
                Ok(EditorSessionState::default())
            }
        }
        struct NoopLauncher;
        impl ProcessLauncher for NoopLauncher {
            fn launch(&self, _spec: &CommandSpec) -> CoreResult<crate::LaunchOutcome> {
                Ok(crate::LaunchOutcome::started(None))
            }
        }
        let probe = Arc::new(RecordingProbe {
            order: Mutex::new(Vec::new()),
            insiders_installed: true,
            stable_installed: false,
        });
        let adapter = VSCodeAdapter::new(
            Arc::new(NoopLauncher),
            Arc::new(NoopInspector),
            probe.clone(),
            Arc::new(SystemFileProbe),
            Arc::new(SystemVersionProbe::default()),
        );
        let picked = adapter.probe_vscode_installation(true).expect("insiders");
        assert_eq!(
            picked.executable.as_deref(),
            Some(Path::new("C:/synthetic/Code - Insiders.exe"))
        );
        assert_eq!(*probe.order.lock().unwrap(), vec![AppKind::VSCodeInsiders]);
        assert_eq!(adapter.capabilities().reopen, CapabilitySupport::Supported);
        assert_eq!(
            *probe.order.lock().unwrap(),
            vec![
                AppKind::VSCodeInsiders,
                AppKind::VSCode,
                AppKind::VSCodeInsiders
            ]
        );
    }
}
