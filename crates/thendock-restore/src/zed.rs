use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thendock_core::{
    Capabilities, CapabilitySupport, CoreResult, GitEvidence, Observation, RestoreAdapter,
    RestoreDisposition, RestoreItemResult, RestorePlanItem, RestoreStatus, SourceKind, VersionDiff,
    VersionEvidence,
};

use crate::installation::{AppKind, InstallationInfo, InstallationProbe, SystemInstallationProbe};
use crate::launcher::{CommandSpec, ProcessLauncher, SystemProcessLauncher};
use crate::version::{
    compare_version_evidence, file_metadata_evidence, FileKind, FileProbe, FileProbeResult,
    SystemFileProbe, SystemVersionProbe, VersionAssessment, VersionProbe,
};
use crate::vscode::{parse_editor_position, EditorPosition};

const REQUIRED_FINGERPRINT_UNAVAILABLE: &str =
    "The file fingerprint required to verify the Zed target is unavailable; restore was not started.";

pub struct ZedAdapter {
    launcher: Arc<dyn ProcessLauncher>,
    installation: Arc<dyn InstallationProbe>,
    file_probe: Arc<dyn FileProbe>,
    version_probe: Arc<dyn VersionProbe>,
}

impl ZedAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemInstallationProbe),
            Arc::new(SystemFileProbe),
            Arc::new(SystemVersionProbe::default().with_content_hash(true)),
        )
    }

    pub fn new(
        launcher: Arc<dyn ProcessLauncher>,
        installation: Arc<dyn InstallationProbe>,
        file_probe: Arc<dyn FileProbe>,
        version_probe: Arc<dyn VersionProbe>,
    ) -> Self {
        Self {
            launcher,
            installation,
            file_probe,
            version_probe,
        }
    }

    fn capture_fingerprint(
        &self,
        path: &Path,
        metadata: &crate::version::FileMetadata,
    ) -> Result<(TargetFingerprint, crate::version::ProbedVersion), &'static str> {
        let probed = self
            .version_probe
            .probe(path)
            .map_err(|_| REQUIRED_FINGERPRINT_UNAVAILABLE)?;
        let content_hash = probed
            .content_hash
            .clone()
            .ok_or(REQUIRED_FINGERPRINT_UNAVAILABLE)?;
        Ok((
            TargetFingerprint {
                metadata: Some(file_metadata_evidence(metadata)),
                content_hash: Some(content_hash),
            },
            probed,
        ))
    }

    fn preview_observation(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        let Some(request) = parse_request(observation) else {
            return Ok(unavailable_item(
                observation,
                "No Zed workspace or file target was recorded.",
            ));
        };
        let installation = match self.installation.probe(AppKind::Zed) {
            Ok(info) if info.installed => info,
            Ok(info) => {
                return Ok(unavailable_item(
                    observation,
                    format!(
                        "Zed installation was not found. {}",
                        info.detail.unwrap_or_default()
                    )
                    .trim(),
                ));
            }
            Err(_) => {
                return Ok(unavailable_item(
                    observation,
                    "Zed installation could not be verified; restore is unavailable.",
                ));
            }
        };

        let mut reasons = Vec::new();
        let workspace_root = match request.workspace_root {
            Some(path) => match self.file_probe.probe(&path) {
                Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::Directory => {
                    Some(path)
                }
                _ if request.file.is_some() => {
                    reasons.push(
                        "The recorded workspace folder is unavailable; only the recorded file will be requested."
                            .to_owned(),
                    );
                    None
                }
                _ => {
                    return Ok(unavailable_item(
                        observation,
                        "The recorded Zed workspace folder is missing or unreadable.",
                    ));
                }
            },
            None => None,
        };

        let mut file_fingerprint = None;
        let mut version_diff: Option<VersionDiff> = None;
        let file = match request.file {
            Some(path) => match self.file_probe.probe(&path) {
                Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::File => {
                    let (fingerprint, probed) = match self.capture_fingerprint(&path, &meta) {
                        Ok(pair) => pair,
                        Err(reason) => return Ok(unavailable_item(observation, reason)),
                    };
                    match compare_version_evidence(
                        request.historical_version.as_ref(),
                        request.historical_git.as_ref(),
                        &probed,
                    ) {
                        VersionAssessment::Changed { diff } => {
                            reasons.push(
                                "The recorded file changed since capture; confirm restoring the current version."
                                    .to_owned(),
                            );
                            version_diff = Some(diff);
                        }
                        VersionAssessment::Unknown { reason, .. } => {
                            reasons.push(reason);
                        }
                        VersionAssessment::Unchanged { .. } => {}
                    }
                    file_fingerprint = Some(fingerprint);
                    Some(path)
                }
                _ => {
                    return Ok(unavailable_item(
                        observation,
                        "The recorded Zed file is missing or unreadable.",
                    ));
                }
            },
            None => None,
        };

        if workspace_root.is_none() && file.is_none() {
            return Ok(unavailable_item(
                observation,
                "No readable Zed workspace or file remains to restore.",
            ));
        }

        let state = ZedExecutionState {
            schema: 1,
            workspace_root,
            file,
            position: request.position,
            file_fingerprint,
        };
        let spec = build_launch_spec(&installation, &state);
        Ok(RestorePlanItem {
            id: format!("zed-preview-{}", observation.id),
            observation_id: observation.id.clone(),
            adapter_id: "zed".into(),
            title: plan_title(observation, &state),
            source_kind: observation.source.kind,
            disposition: RestoreDisposition::Reopenable,
            reason: (!reasons.is_empty()).then(|| reasons.join(" ")),
            proposed_action: spec.display_command(),
            current_state: Some(serde_json::to_string(&state)?),
            version_diff,
        })
    }

    fn execute_item(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        let Some(state) = parse_state(item) else {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "Zed preview state is missing or invalid; preview again before restoring.",
                false,
            ));
        };
        let installation = match self.installation.probe(AppKind::Zed) {
            Ok(info) if info.installed => info,
            Ok(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Skipped,
                    "Zed is no longer available; nothing was launched.",
                    false,
                ));
            }
            Err(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "Zed installation could not be verified before launch.",
                    false,
                ));
            }
        };

        if let Some(root) = state.workspace_root.as_deref() {
            if !matches!(
                self.file_probe.probe(root),
                Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::Directory
            ) {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "The recorded Zed workspace folder is no longer available; nothing was launched.",
                    false,
                ));
            }
        }
        if let Some(file) = state.file.as_deref() {
            let meta = match self.file_probe.probe(file) {
                Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::File => meta,
                _ => {
                    return Ok(item_result(
                        item,
                        RestoreStatus::Failed,
                        "The recorded Zed file is no longer available; nothing was launched.",
                        false,
                    ));
                }
            };
            let Some(expected) = state.file_fingerprint.as_ref() else {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "Zed preview did not contain a verifiable file fingerprint; preview again.",
                    false,
                ));
            };
            let (current, _) = match self.capture_fingerprint(file, &meta) {
                Ok(pair) => pair,
                Err(reason) => {
                    return Ok(item_result(item, RestoreStatus::Failed, reason, false));
                }
            };
            if &current != expected {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "The recorded Zed file changed after preview; preview again before restoring.",
                    false,
                ));
            }
        }

        let spec = build_launch_spec(&installation, &state);
        match self.launcher.launch(&spec) {
            Ok(outcome) if outcome.started => Ok(item_result(
                item,
                RestoreStatus::Succeeded,
                "Zed launch command was accepted; window, file, and cursor position readback is unsupported and cannot be verified.",
                false,
            )),
            Ok(outcome) => Ok(item_result(
                item,
                RestoreStatus::Failed,
                outcome
                    .message
                    .unwrap_or_else(|| "Zed process did not start.".to_owned()),
                false,
            )),
            Err(error) => Ok(item_result(
                item,
                RestoreStatus::Failed,
                format!("Zed launch failed: {error}"),
                false,
            )),
        }
    }
}

impl RestoreAdapter for ZedAdapter {
    fn adapter_id(&self) -> &str {
        "zed"
    }

    fn capabilities(&self) -> Capabilities {
        let (reopen, notes) = match self.installation.probe(AppKind::Zed) {
            Ok(info) if info.installed => (
                if info.executable.is_some() {
                    CapabilitySupport::Supported
                } else {
                    CapabilitySupport::Partial
                },
                "Zed detected; launch is supported, window and cursor position readback are unsupported."
                    .to_owned(),
            ),
            Ok(_) => (
                CapabilitySupport::Unsupported,
                "Zed installation was not detected.".to_owned(),
            ),
            Err(_) => (
                CapabilitySupport::Unknown,
                "Zed installation status could not be verified.".to_owned(),
            ),
        };
        Capabilities {
            record: CapabilitySupport::Unsupported,
            search: CapabilitySupport::Unsupported,
            reopen,
            locate: CapabilitySupport::Unsupported,
            notes: Some(notes),
        }
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        is_zed_observation(observation)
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
            "Zed does not provide independent window, file, or cursor position readback.",
            false,
        ))
    }
}

#[derive(Debug, Clone, Default)]
struct ZedRequest {
    workspace_root: Option<PathBuf>,
    file: Option<PathBuf>,
    position: Option<EditorPosition>,
    historical_version: Option<VersionEvidence>,
    historical_git: Option<GitEvidence>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct TargetFingerprint {
    metadata: Option<VersionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_hash: Option<VersionEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ZedExecutionState {
    schema: u32,
    #[serde(default)]
    workspace_root: Option<PathBuf>,
    #[serde(default)]
    file: Option<PathBuf>,
    #[serde(default)]
    position: Option<EditorPosition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_fingerprint: Option<TargetFingerprint>,
}

fn normalize_zed_token(value: &str) -> String {
    let lowered = value
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|ch| if ch == '_' || ch == ' ' { '-' } else { ch })
        .collect::<String>();
    lowered.strip_suffix(".exe").unwrap_or(&lowered).to_owned()
}

fn is_zed_token(value: &str) -> bool {
    matches!(
        normalize_zed_token(value).as_str(),
        "zed" | "zed-editor" | "zed-exe" | "zed-editor-exe"
    )
}

fn is_zed_observation(observation: &Observation) -> bool {
    if is_zed_token(&observation.source.adapter) {
        return true;
    }
    let adapter = normalize_zed_token(&observation.source.adapter);
    let activity_restore = observation.source.kind == SourceKind::Activity
        && observation.restore.as_ref().is_some_and(|restore| {
            matches!(
                restore.kind.to_ascii_lowercase().as_str(),
                "workspace" | "file" | "directory"
            )
        });
    if !matches!(adapter.as_str(), "" | "editor" | "code-editor")
        && observation.source.kind != SourceKind::Editor
        && !activity_restore
    {
        return false;
    }
    observation.app.as_deref().is_some_and(is_zed_token)
        || observation
            .restore
            .as_ref()
            .and_then(|restore| restore.app.as_deref())
            .is_some_and(is_zed_token)
}

fn nonempty_path(value: &str) -> Option<PathBuf> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

fn parse_request(observation: &Observation) -> Option<ZedRequest> {
    let target = observation.restore.as_ref()?;
    let kind = target.kind.trim().to_ascii_lowercase();
    let value_path = nonempty_path(&target.value);
    let mut request = ZedRequest {
        position: target.position.as_ref().and_then(parse_editor_position),
        historical_version: observation.version.clone(),
        historical_git: observation.git.clone(),
        ..ZedRequest::default()
    };
    if matches!(
        kind.as_str(),
        "workspace" | "workspace_root" | "directory" | "folder"
    ) {
        request.workspace_root = value_path;
    } else if let Some(path) = value_path {
        request.file = Some(path);
        request.workspace_root = target.workspace_root.as_deref().and_then(nonempty_path);
    }
    if request.workspace_root.is_none() && request.file.is_none() {
        return None;
    }
    Some(request)
}

fn parse_state(item: &RestorePlanItem) -> Option<ZedExecutionState> {
    let state: ZedExecutionState = serde_json::from_str(item.current_state.as_deref()?).ok()?;
    if state.schema != 1 {
        return None;
    }
    (state.workspace_root.is_some() || state.file.is_some()).then_some(state)
}

fn build_launch_spec(installation: &InstallationInfo, state: &ZedExecutionState) -> CommandSpec {
    let program = installation
        .executable
        .clone()
        .unwrap_or_else(|| PathBuf::from("zed.exe"));
    let mut spec = CommandSpec::new(program).arg("--new");
    if let Some(root) = state.workspace_root.as_deref() {
        spec = spec.arg(root);
    }
    if let Some(file) = state.file.as_deref() {
        let arg = match state.position {
            Some(pos) => format!("{}:{}:{}", file.display(), pos.line, pos.column),
            None => file.display().to_string(),
        };
        spec = spec.arg(arg);
    }
    spec
}

fn plan_title(observation: &Observation, state: &ZedExecutionState) -> String {
    if let Some(title) = observation.title.clone() {
        return title;
    }
    state
        .file
        .as_deref()
        .or(state.workspace_root.as_deref())
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| "Zed target".into())
}

fn unavailable_item(observation: &Observation, reason: &str) -> RestorePlanItem {
    RestorePlanItem {
        id: format!("zed-preview-{}", observation.id),
        observation_id: observation.id.clone(),
        adapter_id: "zed".into(),
        title: observation
            .title
            .clone()
            .unwrap_or_else(|| "Zed target".into()),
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
    use crate::version::{evidence_content_hash, FileMetadata, ProbedVersion};

    struct FakeInstall(InstallationInfo);
    impl InstallationProbe for FakeInstall {
        fn probe(&self, app: AppKind) -> CoreResult<InstallationInfo> {
            assert_eq!(app, AppKind::Zed);
            Ok(self.0.clone())
        }
    }

    #[derive(Default)]
    struct RecordingLauncher(Mutex<Vec<CommandSpec>>);
    impl ProcessLauncher for RecordingLauncher {
        fn launch(&self, spec: &CommandSpec) -> CoreResult<LaunchOutcome> {
            self.0.lock().unwrap().push(spec.clone());
            Ok(LaunchOutcome::started(Some(4242)))
        }
    }

    struct DynamicFileProbe {
        dir: PathBuf,
        file: PathBuf,
        file_present: Mutex<bool>,
    }
    impl FileProbe for DynamicFileProbe {
        fn probe(&self, path: &Path) -> CoreResult<FileProbeResult> {
            if path == self.dir {
                Ok(FileProbeResult::Present(FileMetadata {
                    kind: FileKind::Directory,
                    size: 0,
                    modified_at: None,
                }))
            } else if path == self.file && *self.file_present.lock().unwrap() {
                Ok(FileProbeResult::Present(FileMetadata {
                    kind: FileKind::File,
                    size: 16,
                    modified_at: None,
                }))
            } else {
                Ok(FileProbeResult::Missing)
            }
        }
    }

    struct DynamicVersionProbe(Mutex<String>);
    impl VersionProbe for DynamicVersionProbe {
        fn probe(&self, _path: &Path) -> CoreResult<ProbedVersion> {
            Ok(ProbedVersion {
                content_hash: Some(evidence_content_hash(&self.0.lock().unwrap())),
                ..ProbedVersion::default()
            })
        }
    }

    fn zed_obs(dir: &Path, file: &Path) -> Observation {
        let now = Utc::now();
        Observation {
            id: "zed-obs-1".into(),
            device_id: "dev-synthetic".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "window:zed".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("main.rs - Zed".into()),
            app: Some("zed".into()),
            project: None,
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: Some(RestoreTarget {
                kind: "file".into(),
                value: file.display().to_string(),
                app: Some("zed".into()),
                workspace_root: Some(dir.display().to_string()),
                position: Some(serde_json::json!({ "line": 12, "column": 4 })),
                ..RestoreTarget::default()
            }),
            payload: serde_json::json!({}),
        }
    }

    #[test]
    fn preview_execute_and_verify_behave_honestly_and_block_changed_files() {
        let dir = PathBuf::from(r"C:\synthetic\repo");
        let file = dir.join("main.rs");
        let launcher = Arc::new(RecordingLauncher::default());
        let file_probe = Arc::new(DynamicFileProbe {
            dir: dir.clone(),
            file: file.clone(),
            file_present: Mutex::new(true),
        });
        let version_probe = Arc::new(DynamicVersionProbe(Mutex::new("aaaa".into())));
        let adapter = ZedAdapter::new(
            launcher.clone(),
            Arc::new(FakeInstall(InstallationInfo::installed(
                "C:/synthetic/zed.exe",
                None,
                "test",
            ))),
            file_probe.clone(),
            version_probe.clone(),
        );
        let obs = zed_obs(&dir, &file);
        assert!(adapter.can_handle(&obs));

        let plan_item = adapter.preview(&obs).expect("preview");
        assert_eq!(plan_item.disposition, RestoreDisposition::Reopenable);
        assert!(plan_item.proposed_action.contains("--new"));
        assert!(plan_item.proposed_action.contains(":12:4"));

        let exec_ok = adapter.execute(&plan_item).expect("execute");
        assert_eq!(exec_ok.status, RestoreStatus::Succeeded);
        assert!(!exec_ok.verified);
        assert_eq!(launcher.0.lock().unwrap().len(), 1);

        let verify = adapter.verify(&plan_item).expect("verify");
        assert_eq!(verify.status, RestoreStatus::Unknown);
        assert!(!verify.verified);

        // Changed file after preview fails closed without launching.
        *version_probe.0.lock().unwrap() = "bbbb".into();
        let exec_changed = adapter.execute(&plan_item).expect("execute changed");
        assert_eq!(exec_changed.status, RestoreStatus::Failed);
        assert_eq!(launcher.0.lock().unwrap().len(), 1);

        // Missing file after preview fails closed without launching.
        *version_probe.0.lock().unwrap() = "aaaa".into();
        *file_probe.file_present.lock().unwrap() = false;
        let exec_missing = adapter.execute(&plan_item).expect("execute missing");
        assert_eq!(exec_missing.status, RestoreStatus::Failed);
        assert_eq!(launcher.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn zed_rejects_unrelated_observations() {
        let now = Utc::now();
        let obs = Observation {
            id: "other-1".into(),
            device_id: "dev".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "win".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("Notepad".into()),
            app: Some("notepad".into()),
            project: None,
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: None,
            payload: serde_json::json!({}),
        };
        assert!(!is_zed_observation(&obs));
    }
}
