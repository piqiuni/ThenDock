use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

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
    assess_versioned_file, FileKind, FileProbe, FileProbeResult, FileTargetCheck, SystemFileProbe,
    SystemVersionProbe, VersionProbe,
};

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
}

impl VSCodeAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(NativeEditorInspector::windows_system()),
            Arc::new(SystemInstallationProbe),
            Arc::new(SystemFileProbe),
            Arc::new(SystemVersionProbe::default()),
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
        }
    }
}

impl VSCodeAdapter {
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
            if !matches!(
                self.file_probe.probe(file),
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::File
            ) {
                return Ok(item_result(
                    item,
                    RestoreStatus::Unknown,
                    "The recorded workspace file is no longer available; check Visual Studio Code before retrying.",
                    false,
                ));
            }
        }
        for file in &state.files {
            if !matches!(
                self.file_probe.probe(&file.path),
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::File
            ) {
                return Ok(item_result(
                    item,
                    RestoreStatus::Unknown,
                    "A recorded file is no longer available; check Visual Studio Code before retrying.",
                    false,
                ));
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
            Some(matched) if matched.all_files_open => Ok(item_result(
                item,
                RestoreStatus::Succeeded,
                "Verified the matching Visual Studio Code window and recorded files.",
                true,
            )),
            _ => Ok(item_result(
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
    if state.schema > 1 {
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
    all_files_open: bool,
}

fn match_existing_window<'a>(
    session: &'a EditorSessionState,
    profile: Option<&str>,
    workspace_root: Option<&Path>,
    workspace_file: Option<&Path>,
    files: &[StateFile],
) -> Option<ExistingMatch<'a>> {
    let candidates: Vec<&EditorWindowState> = session
        .windows
        .iter()
        .filter(|window| window.profile.as_deref() == profile)
        .collect();
    let has_workspace = workspace_root.is_some() || workspace_file.is_some();
    if has_workspace {
        return candidates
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
            .map(|window| ExistingMatch {
                workspace_matched: true,
                all_files_open: open_files_cover(window, files),
                window,
            })
            .max_by_key(|matched| usize::from(matched.all_files_open));
    }
    if files.is_empty() {
        return None;
    }
    candidates
        .into_iter()
        .map(|window| ExistingMatch {
            window,
            workspace_matched: false,
            all_files_open: open_files_cover(window, files),
        })
        .filter(|matched| matched.all_files_open || open_file_count(matched.window, files) > 0)
        .max_by_key(|matched| {
            (
                usize::from(matched.all_files_open),
                open_file_count(matched.window, files),
            )
        })
}

fn open_files_cover(window: &EditorWindowState, files: &[StateFile]) -> bool {
    files.iter().all(|file| open_file_matches(window, file))
}

fn open_file_count(window: &EditorWindowState, files: &[StateFile]) -> usize {
    files
        .iter()
        .filter(|file| open_file_matches(window, file))
        .count()
}

fn open_file_matches(window: &EditorWindowState, file: &StateFile) -> bool {
    window.open_files.iter().any(|open| {
        if !paths_equal(&open.path, &file.path) {
            return false;
        }
        match (file.position, open.position) {
            (Some(expected), Some(actual)) => expected == actual,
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

fn planned_commands(
    installation: &InstallationInfo,
    state: &VSCodeExecutionState,
    workspace_matched: bool,
) -> Vec<CommandSpec> {
    let program = installation
        .executable
        .clone()
        .unwrap_or_else(|| PathBuf::from("code"));
    let mut commands = Vec::new();
    let has_workspace = state.workspace_root.is_some() || state.workspace_file.is_some();
    if has_workspace && !workspace_matched {
        if let Some(workspace) = state
            .workspace_file
            .as_ref()
            .or(state.workspace_root.as_ref())
        {
            commands.push(build_command(&program, state, None, workspace));
        }
    }
    for file in &state.files {
        commands.push(build_command(&program, state, file.position, &file.path));
    }
    commands
}

fn build_command(
    program: &Path,
    state: &VSCodeExecutionState,
    position: Option<EditorPosition>,
    path: &Path,
) -> CommandSpec {
    let mut spec = CommandSpec::new(program.to_path_buf());
    if let Some(profile) = state.profile.as_deref() {
        spec = spec.arg_pair("--profile", profile);
    }
    if let Some(remote) = state.remote_target.as_deref() {
        spec = spec.arg_pair("--remote", remote);
    }
    spec = spec.arg("--reuse-window");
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

    fn execute_item(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        let Some(state) = parse_state(item) else {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "Visual Studio Code preview state is missing or invalid; preview again before restoring.",
                false,
            ));
        };
        let installation = match self.installation.probe(AppKind::VSCode) {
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
        let valid_workspace_file = state.workspace_file.clone().filter(|file| {
            matches!(
                self.file_probe.probe(file),
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::File
            )
        });
        let mut valid_files = Vec::new();
        let mut missing_files = 0_usize;
        for file in &state.files {
            if matches!(
                self.file_probe.probe(&file.path),
                Ok(FileProbeResult::Present(metadata)) if metadata.kind == FileKind::File
            ) {
                valid_files.push(file.clone());
            } else {
                missing_files += 1;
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
        let mut existing = session.as_ref().and_then(|session| {
            match_existing_window(
                session,
                state.profile.as_deref(),
                state.workspace_root.as_deref(),
                state.workspace_file.as_deref(),
                &state.files,
            )
        });
        let mut notes: Vec<String> = Vec::new();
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
        let commands = planned_commands(&installation, &state, workspace_matched);
        if commands.is_empty() {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "No Visual Studio Code launch command could be planned for the remaining targets.",
                false,
            ));
        }

        for (index, command) in commands.iter().enumerate() {
            match self.launcher.launch(command) {
                Ok(outcome) if outcome.started => {}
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
            notes.push(
                "existing-window inspection was unavailable, so reuse was best effort".into(),
            );
        }
        let refreshed = self.inspector.inspect().ok();
        let matched = refreshed.as_ref().and_then(|session| {
            match_existing_window(
                session,
                state.profile.as_deref(),
                state.workspace_root.as_deref(),
                state.workspace_file.as_deref(),
                &state.files,
            )
            .filter(|matched| matched.all_files_open)
        });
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
        Ok(item_result(
            item,
            RestoreStatus::Succeeded,
            if verified {
                format!(
                    "Opened Visual Studio Code with --reuse-window and verified the recorded targets{suffix}."
                )
            } else {
                format!(
                    "Visual Studio Code launch commands were accepted{suffix}; the window may still be starting, so the final state was not verified."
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
        let (reopen, notes) = match self.installation.probe(AppKind::VSCode) {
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
    workspace_root: Option<PathBuf>,
    workspace_file: Option<PathBuf>,
    files: Vec<RequestedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct StateFile {
    path: PathBuf,
    #[serde(default)]
    position: Option<EditorPosition>,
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
    workspace_root: Option<PathBuf>,
    #[serde(default)]
    workspace_file: Option<PathBuf>,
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
    value
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|ch| if ch == '_' || ch == ' ' { '-' } else { ch })
        .collect()
}

fn is_vscode_token(value: &str) -> bool {
    matches!(
        normalize_vscode_token(value).as_str(),
        "vscode"
            | "vs-code"
            | "visual-studio-code"
            | "code"
            | "code-exe"
            | "visual-studio-code-exe"
    )
}

fn is_vscode_observation(observation: &Observation) -> bool {
    let adapter = normalize_vscode_token(&observation.source.adapter);
    if is_vscode_token(&observation.source.adapter) {
        return true;
    }
    if !matches!(adapter.as_str(), "" | "editor" | "code-editor") {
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
        let installation = match self.installation.probe(AppKind::VSCode) {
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
        let (session, inspector_degraded) = match self.inspector.inspect() {
            Ok(session) => (Some(session), false),
            Err(_) => (None, true),
        };
        if inspector_degraded {
            push_unique(
                &mut scan.reasons,
                "Existing Visual Studio Code windows could not be inspected; opening with --reuse-window is best effort.",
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
        let existing = session.as_ref().and_then(|session| {
            match_existing_window(
                session,
                request.profile.as_deref(),
                valid_workspace_root.as_deref(),
                valid_workspace_file.as_deref(),
                &scan.valid_files,
            )
        });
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
        let reuse_mode = if reuse_existing {
            "reuse_existing"
        } else if existing_window_id.is_some() {
            "reuse_window"
        } else if inspector_degraded {
            "best_effort_reuse_window"
        } else {
            "reuse_window"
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
            schema: 1,
            profile: request.profile.clone(),
            remote_target: request.remote_target.clone(),
            workspace_root: valid_workspace_root,
            workspace_file: valid_workspace_file,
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
            "editor=vscode; profile={}; version={}; reuse={}; existing_window={}",
            state.profile.as_deref().unwrap_or("default"),
            state.version_status,
            state.reuse_mode,
            state.existing_window_id.as_deref().unwrap_or("none")
        );
        let proposed_action = if reuse_existing {
            "Reuse the existing Visual Studio Code window; the recorded targets are already open."
                .to_owned()
        } else {
            let commands = planned_commands(&installation, &state, workspace_matched);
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
