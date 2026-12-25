use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thendock_core::{
    Capabilities, CapabilitySupport, CoreResult, Observation, RestoreAdapter, RestoreDisposition,
    RestoreItemResult, RestorePlanItem, RestoreStatus, SourceKind,
};

use crate::installation::{AppKind, InstallationInfo, InstallationProbe, SystemInstallationProbe};
use crate::launcher::{CommandSpec, ProcessLauncher, SystemProcessLauncher};
use crate::version::{FileKind, FileProbe, FileProbeResult, SystemFileProbe};

pub struct FileExplorerAdapter {
    launcher: Arc<dyn ProcessLauncher>,
    installation: Arc<dyn InstallationProbe>,
    file_probe: Arc<dyn FileProbe>,
}

impl FileExplorerAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemInstallationProbe),
            Arc::new(SystemFileProbe),
        )
    }

    pub fn new(
        launcher: Arc<dyn ProcessLauncher>,
        installation: Arc<dyn InstallationProbe>,
        file_probe: Arc<dyn FileProbe>,
    ) -> Self {
        Self {
            launcher,
            installation,
            file_probe,
        }
    }

    fn preview_observation(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        let Some(folder) = observation
            .restore
            .as_ref()
            .and_then(|target| validate_local_folder(&target.value))
        else {
            return Ok(unavailable_item(
                observation,
                "No safe local directory target was recorded for Windows File Explorer.",
            ));
        };
        let installation = match self.installation.probe(AppKind::FileExplorer) {
            Ok(info) if info.installed => info,
            Ok(info) => {
                return Ok(unavailable_item(
                    observation,
                    format!(
                        "Windows File Explorer was not found. {}",
                        info.detail.unwrap_or_default()
                    )
                    .trim(),
                ));
            }
            Err(_) => {
                return Ok(unavailable_item(
                    observation,
                    "Windows File Explorer availability could not be verified.",
                ));
            }
        };
        if !matches!(
            self.file_probe.probe(&folder),
            Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::Directory
        ) {
            return Ok(unavailable_item(
                observation,
                "The recorded directory is missing or no longer a folder.",
            ));
        }

        let state = ExplorerExecutionState {
            schema: 1,
            folder: folder.clone(),
        };
        let spec = build_launch_spec(&installation, &folder);
        Ok(RestorePlanItem {
            id: format!("explorer-preview-{}", observation.id),
            observation_id: observation.id.clone(),
            adapter_id: "file-explorer".into(),
            title: observation
                .title
                .clone()
                .unwrap_or_else(|| "File Explorer folder".into()),
            source_kind: observation.source.kind,
            disposition: RestoreDisposition::Reopenable,
            reason: None,
            proposed_action: spec.display_command(),
            current_state: Some(serde_json::to_string(&state)?),
            version_diff: None,
        })
    }

    fn execute_item(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        let Some(state) = parse_state(item) else {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "File Explorer preview state is missing or invalid; preview again before restoring.",
                false,
            ));
        };
        let Some(folder) = validate_local_folder(&state.folder.to_string_lossy()) else {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "Recorded directory failed safety validation; nothing was launched.",
                false,
            ));
        };
        let installation = match self.installation.probe(AppKind::FileExplorer) {
            Ok(info) if info.installed => info,
            Ok(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Skipped,
                    "Windows File Explorer is unavailable; nothing was launched.",
                    false,
                ));
            }
            Err(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "Windows File Explorer availability could not be verified.",
                    false,
                ));
            }
        };
        if !matches!(
            self.file_probe.probe(&folder),
            Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::Directory
        ) {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "The recorded directory is missing or no longer a folder; nothing was launched.",
                false,
            ));
        }

        let spec = build_launch_spec(&installation, &folder);
        match self.launcher.launch(&spec) {
            Ok(outcome) if outcome.started => Ok(item_result(
                item,
                RestoreStatus::Succeeded,
                "Windows File Explorer launch command was accepted; folder window readback is unsupported and cannot be verified.",
                false,
            )),
            Ok(outcome) => Ok(item_result(
                item,
                RestoreStatus::Failed,
                outcome
                    .message
                    .unwrap_or_else(|| "Windows File Explorer did not start.".to_owned()),
                false,
            )),
            Err(error) => Ok(item_result(
                item,
                RestoreStatus::Failed,
                format!("Windows File Explorer launch failed: {error}"),
                false,
            )),
        }
    }
}

impl RestoreAdapter for FileExplorerAdapter {
    fn adapter_id(&self) -> &str {
        "file-explorer"
    }

    fn capabilities(&self) -> Capabilities {
        let (reopen, notes) = match self.installation.probe(AppKind::FileExplorer) {
            Ok(info) if info.installed => (
                CapabilitySupport::Supported,
                "Windows File Explorer detected; opens local folders without shell command strings."
                    .to_owned(),
            ),
            Ok(_) => (
                CapabilitySupport::Unsupported,
                "Windows File Explorer executable was not detected.".to_owned(),
            ),
            Err(_) => (
                CapabilitySupport::Unknown,
                "Windows File Explorer availability could not be verified.".to_owned(),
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
        is_explorer_observation(observation)
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.preview_observation(observation)
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.execute_item(item)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        Ok(item_result(
            item,
            RestoreStatus::Unknown,
            "Windows File Explorer does not provide independent folder window readback.",
            false,
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExplorerExecutionState {
    schema: u32,
    folder: PathBuf,
}

fn is_explorer_token(value: &str) -> bool {
    let lowered = value.trim().to_ascii_lowercase();
    let stripped = lowered.strip_suffix(".exe").unwrap_or(&lowered);
    matches!(stripped, "file-explorer" | "file_explorer" | "explorer")
}

fn is_explorer_observation(observation: &Observation) -> bool {
    if !matches!(
        observation.source.kind,
        SourceKind::Activity | SourceKind::File | SourceKind::Workspace
    ) {
        return false;
    }
    let Some(restore) = observation.restore.as_ref() else {
        return false;
    };
    if !matches!(
        restore.kind.trim().to_ascii_lowercase().as_str(),
        "directory" | "folder" | "workspace"
    ) {
        return false;
    }
    is_explorer_token(&observation.source.adapter)
        || observation.app.as_deref().is_some_and(is_explorer_token)
        || restore.app.as_deref().is_some_and(is_explorer_token)
}

pub fn validate_local_folder(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 512
        || trimmed.chars().any(char::is_control)
        || trimmed.starts_with("\\\\")
        || trimmed.starts_with("//")
        || trimmed.to_ascii_lowercase().starts_with("shell:::")
    {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let is_windows_abs = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if !is_windows_abs {
        return None;
    }
    if trimmed.split(['/', '\\']).any(|segment| segment == "..")
        || Path::new(trimmed)
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

fn parse_state(item: &RestorePlanItem) -> Option<ExplorerExecutionState> {
    let state: ExplorerExecutionState =
        serde_json::from_str(item.current_state.as_deref()?).ok()?;
    (state.schema == 1).then_some(state)
}

fn build_launch_spec(installation: &InstallationInfo, folder: &Path) -> CommandSpec {
    let program = installation
        .executable
        .clone()
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\explorer.exe"));
    CommandSpec::new(program).arg(folder)
}

fn unavailable_item(observation: &Observation, reason: &str) -> RestorePlanItem {
    RestorePlanItem {
        id: format!("explorer-preview-{}", observation.id),
        observation_id: observation.id.clone(),
        adapter_id: "file-explorer".into(),
        title: observation
            .title
            .clone()
            .unwrap_or_else(|| "File Explorer folder".into()),
        source_kind: observation.source.kind,
        disposition: RestoreDisposition::Unavailable,
        reason: Some(reason.to_owned()),
        proposed_action: "No action; captured evidence remains view-only.".into(),
        current_state: None,
        version_diff: None,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use chrono::Utc;
    use thendock_core::{RestoreTarget, SourceRef};

    use crate::launcher::LaunchOutcome;
    use crate::version::FileMetadata;

    struct FakeInstall(InstallationInfo);
    impl InstallationProbe for FakeInstall {
        fn probe(&self, app: AppKind) -> CoreResult<InstallationInfo> {
            assert_eq!(app, AppKind::FileExplorer);
            Ok(self.0.clone())
        }
    }

    #[derive(Default)]
    struct RecordingLauncher(Mutex<Vec<CommandSpec>>);
    impl ProcessLauncher for RecordingLauncher {
        fn launch(&self, spec: &CommandSpec) -> CoreResult<LaunchOutcome> {
            self.0.lock().unwrap().push(spec.clone());
            Ok(LaunchOutcome::started(Some(512)))
        }
    }

    struct DynamicDirProbe {
        dir: PathBuf,
        present: Mutex<bool>,
    }
    impl FileProbe for DynamicDirProbe {
        fn probe(&self, path: &Path) -> CoreResult<FileProbeResult> {
            if path == self.dir && *self.present.lock().unwrap() {
                Ok(FileProbeResult::Present(FileMetadata {
                    kind: FileKind::Directory,
                    size: 0,
                    modified_at: None,
                }))
            } else {
                Ok(FileProbeResult::Missing)
            }
        }
    }

    #[test]
    fn explorer_adapter_rejects_unc_shell_clsid_and_traversal_and_launches_honestly() {
        for bad in [
            r"\\server\share\docs",
            "shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}",
            r"C:\work\..\secret",
            "relative/path",
        ] {
            assert!(validate_local_folder(bad).is_none(), "should reject: {bad}");
        }
        assert!(validate_local_folder(r"C:\Projects\文档").is_some());

        let folder = PathBuf::from(r"C:\Projects\Demo");
        let launcher = Arc::new(RecordingLauncher::default());
        let file_probe = Arc::new(DynamicDirProbe {
            dir: folder.clone(),
            present: Mutex::new(true),
        });
        let adapter = FileExplorerAdapter::new(
            launcher.clone(),
            Arc::new(FakeInstall(InstallationInfo::installed(
                "C:/Windows/explorer.exe",
                None,
                "test",
            ))),
            file_probe.clone(),
        );
        let now = Utc::now();
        let obs = Observation {
            id: "exp-1".into(),
            device_id: "dev".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "window:explorer".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("Demo".into()),
            app: Some("explorer".into()),
            project: None,
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: Some(RestoreTarget {
                kind: "directory".into(),
                value: folder.display().to_string(),
                app: Some("file-explorer".into()),
                ..RestoreTarget::default()
            }),
            payload: serde_json::json!({}),
        };
        assert!(adapter.can_handle(&obs));
        let item = adapter.preview(&obs).expect("preview");
        assert_eq!(item.disposition, RestoreDisposition::Reopenable);

        let result = adapter.execute(&item).expect("execute");
        assert_eq!(result.status, RestoreStatus::Succeeded);
        assert!(!result.verified);
        assert_eq!(launcher.0.lock().unwrap().len(), 1);
        assert!(!adapter.verify(&item).expect("verify").verified);

        *file_probe.present.lock().unwrap() = false;
        let missing = adapter.execute(&item).expect("missing");
        assert_eq!(missing.status, RestoreStatus::Failed);
        assert_eq!(launcher.0.lock().unwrap().len(), 1);
    }
}
