use std::path::{Component, Path, PathBuf};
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
    compare_version_evidence, file_metadata_evidence, FileKind, FileMetadata, FileProbe,
    FileProbeResult, ProbedVersion, SystemFileProbe, SystemVersionProbe, VersionAssessment,
    VersionProbe,
};

const REQUIRED_FINGERPRINT_UNAVAILABLE: &str =
    "The file fingerprint required to verify the project file is unavailable; restore was not started.";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CreativeApp {
    Blender,
    AutodeskFusion,
    BambuStudio,
    Lightroom,
    TeXworks,
}

impl CreativeApp {
    pub fn from_token(value: &str) -> Option<Self> {
        let lower = value.trim().to_ascii_lowercase();
        let stripped = lower.strip_suffix(".exe").unwrap_or(&lower).trim();
        match stripped {
            "blender" => Some(Self::Blender),
            "fusion360" | "fusion" | "autodesk fusion" | "autodesk-fusion" | "autodesk_fusion" => {
                Some(Self::AutodeskFusion)
            }
            "bambu-studio" | "bambu_studio" | "bambustudio" | "bambu studio" => {
                Some(Self::BambuStudio)
            }
            "lightroom" | "lightroomcc" | "adobe lightroom" | "adobe lightroom classic" => {
                Some(Self::Lightroom)
            }
            "texworks" => Some(Self::TeXworks),
            _ => None,
        }
    }

    pub fn from_app_kind(kind: AppKind) -> Option<Self> {
        match kind {
            AppKind::Blender => Some(Self::Blender),
            AppKind::AutodeskFusion => Some(Self::AutodeskFusion),
            AppKind::BambuStudio => Some(Self::BambuStudio),
            AppKind::Lightroom => Some(Self::Lightroom),
            AppKind::TeXworks => Some(Self::TeXworks),
            _ => None,
        }
    }

    pub fn app_kind(self) -> AppKind {
        match self {
            Self::Blender => AppKind::Blender,
            Self::AutodeskFusion => AppKind::AutodeskFusion,
            Self::BambuStudio => AppKind::BambuStudio,
            Self::Lightroom => AppKind::Lightroom,
            Self::TeXworks => AppKind::TeXworks,
        }
    }

    pub fn allowed_extensions(self) -> &'static [&'static str] {
        match self {
            Self::Blender => &["blend"],
            Self::AutodeskFusion => &["f3d", "f3z", "step", "stp", "iges", "igs"],
            Self::BambuStudio => &["3mf", "stl", "step", "stp", "obj"],
            Self::Lightroom => &["lrcat", "dng", "cr2", "cr3", "nef", "arw", "raf"],
            Self::TeXworks => &["tex", "bib", "cls", "sty"],
        }
    }
}

pub fn validate_creative_project_path(app: CreativeApp, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 512
        || trimmed.chars().any(char::is_control)
        || trimmed.starts_with('-')
        || trimmed.starts_with("\\\\")
        || trimmed.starts_with("//")
        || trimmed.contains("://")
    {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let is_windows_abs = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if !is_windows_abs && !Path::new(trimmed).is_absolute() {
        return None;
    }
    let path = Path::new(trimmed);
    if trimmed.split(['/', '\\']).any(|segment| segment == "..")
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if matches!(
        ext.as_str(),
        "exe" | "bat" | "cmd" | "ps1" | "js" | "vbs" | "lnk" | "msi"
    ) {
        return None;
    }
    app.allowed_extensions()
        .contains(&ext.as_str())
        .then(|| path.to_path_buf())
}

pub struct CreativeProjectAdapter {
    launcher: Arc<dyn ProcessLauncher>,
    installation: Arc<dyn InstallationProbe>,
    file_probe: Arc<dyn FileProbe>,
    version_probe: Arc<dyn VersionProbe>,
}

impl CreativeProjectAdapter {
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
        metadata: &FileMetadata,
    ) -> Result<(TargetFingerprint, ProbedVersion), &'static str> {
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
                "No valid local creative project file target was recorded.",
            ));
        };
        let app_kind = request.app.app_kind();
        let installation = match self.installation.probe(app_kind) {
            Ok(info) if info.installed => info,
            Ok(info) => {
                return Ok(unavailable_item(
                    observation,
                    format!(
                        "{} installation was not found. {}",
                        app_kind.display_name(),
                        info.detail.unwrap_or_default()
                    )
                    .trim(),
                ));
            }
            Err(_) => {
                return Ok(unavailable_item(
                    observation,
                    "Application installation could not be verified; restore is unavailable.",
                ));
            }
        };

        let meta = match self.file_probe.probe(&request.project_path) {
            Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::File => meta,
            _ => {
                return Ok(unavailable_item(
                    observation,
                    "The recorded creative project file is missing or not a regular file.",
                ));
            }
        };
        let (fingerprint, probed) = match self.capture_fingerprint(&request.project_path, &meta) {
            Ok(pair) => pair,
            Err(reason) => return Ok(unavailable_item(observation, reason)),
        };

        let mut reasons = Vec::new();
        let mut version_diff: Option<VersionDiff> = None;
        match compare_version_evidence(
            request.historical_version.as_ref(),
            request.historical_git.as_ref(),
            &probed,
        ) {
            VersionAssessment::Changed { diff } => {
                reasons.push(
                    "The project file changed since capture; confirm opening the current version."
                        .to_owned(),
                );
                version_diff = Some(diff);
            }
            VersionAssessment::Unknown { reason, .. } => {
                reasons.push(reason);
            }
            VersionAssessment::Unchanged { .. } => {}
        }

        let state = CreativeExecutionState {
            schema: 1,
            app_kind,
            project_path: request.project_path.clone(),
            fingerprint,
        };
        let spec = build_launch_spec(&installation, app_kind, &request.project_path);
        Ok(RestorePlanItem {
            id: format!("creative-preview-{}", observation.id),
            observation_id: observation.id.clone(),
            adapter_id: "creative-project".into(),
            title: observation
                .title
                .clone()
                .unwrap_or_else(|| app_kind.display_name().to_owned()),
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
                "Creative project preview state is missing or invalid; preview again before restoring.",
                false,
            ));
        };
        let Some(app) = CreativeApp::from_app_kind(state.app_kind) else {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "Recorded application kind is not supported for creative project restore.",
                false,
            ));
        };
        let Some(project_path) =
            validate_creative_project_path(app, &state.project_path.to_string_lossy())
        else {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "Recorded project path failed safety validation; nothing was launched.",
                false,
            ));
        };
        let installation = match self.installation.probe(state.app_kind) {
            Ok(info) if info.installed => info,
            Ok(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Skipped,
                    format!(
                        "{} is no longer available; nothing was launched.",
                        state.app_kind.display_name()
                    ),
                    false,
                ));
            }
            Err(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "Application availability could not be verified before launch.",
                    false,
                ));
            }
        };

        let meta = match self.file_probe.probe(&project_path) {
            Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::File => meta,
            _ => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "The recorded project file is no longer available; nothing was launched.",
                    false,
                ));
            }
        };
        let (current, _) = match self.capture_fingerprint(&project_path, &meta) {
            Ok(pair) => pair,
            Err(reason) => return Ok(item_result(item, RestoreStatus::Failed, reason, false)),
        };
        if current != state.fingerprint {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "The recorded project file changed after preview; preview again before restoring.",
                false,
            ));
        }

        let spec = build_launch_spec(&installation, state.app_kind, &project_path);
        match self.launcher.launch(&spec) {
            Ok(outcome) if outcome.started => Ok(item_result(
                item,
                RestoreStatus::Succeeded,
                format!(
                    "{} launch command was accepted; active project readback is unsupported and cannot be verified.",
                    state.app_kind.display_name()
                ),
                false,
            )),
            Ok(outcome) => Ok(item_result(
                item,
                RestoreStatus::Failed,
                outcome
                    .message
                    .unwrap_or_else(|| "Application process did not start.".to_owned()),
                false,
            )),
            Err(error) => Ok(item_result(
                item,
                RestoreStatus::Failed,
                format!("Application launch failed: {error}"),
                false,
            )),
        }
    }
}

impl RestoreAdapter for CreativeProjectAdapter {
    fn adapter_id(&self) -> &str {
        "creative-project"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            record: CapabilitySupport::Unsupported,
            search: CapabilitySupport::Unsupported,
            reopen: CapabilitySupport::Supported,
            locate: CapabilitySupport::Partial,
            notes: Some(
                "Generic local creative project file restore with SHA-256 fingerprint revalidation for Blender, Autodesk Fusion, Bambu Studio, Lightroom, and TeXworks."
                    .to_owned(),
            ),
        }
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        if !matches!(
            observation.source.kind,
            SourceKind::Activity | SourceKind::File | SourceKind::Workspace | SourceKind::Editor
        ) {
            return false;
        }
        let Some(restore) = observation.restore.as_ref() else {
            return false;
        };
        let kind = restore.kind.trim().to_ascii_lowercase();
        let app_match = resolve_creative_app(observation).is_some();
        app_match && matches!(kind.as_str(), "creative_project" | "file")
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
            "Creative applications do not provide independent active project readback.",
            false,
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct TargetFingerprint {
    metadata: Option<VersionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_hash: Option<VersionEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CreativeExecutionState {
    schema: u32,
    app_kind: AppKind,
    project_path: PathBuf,
    fingerprint: TargetFingerprint,
}

struct CreativeRequest {
    app: CreativeApp,
    project_path: PathBuf,
    historical_version: Option<VersionEvidence>,
    historical_git: Option<GitEvidence>,
}

fn resolve_creative_app(observation: &Observation) -> Option<CreativeApp> {
    observation
        .restore
        .as_ref()
        .and_then(|restore| restore.app.as_deref())
        .and_then(CreativeApp::from_token)
        .or_else(|| observation.app.as_deref().and_then(CreativeApp::from_token))
}

fn parse_request(observation: &Observation) -> Option<CreativeRequest> {
    let app = resolve_creative_app(observation)?;
    let target = observation.restore.as_ref()?;
    let project_path = validate_creative_project_path(app, &target.value)?;
    Some(CreativeRequest {
        app,
        project_path,
        historical_version: observation.version.clone(),
        historical_git: observation.git.clone(),
    })
}

fn parse_state(item: &RestorePlanItem) -> Option<CreativeExecutionState> {
    let state: CreativeExecutionState =
        serde_json::from_str(item.current_state.as_deref()?).ok()?;
    (state.schema == 1 && state.fingerprint.content_hash.is_some()).then_some(state)
}

fn build_launch_spec(
    installation: &InstallationInfo,
    app_kind: AppKind,
    project_path: &Path,
) -> CommandSpec {
    let fallback = match app_kind {
        AppKind::Blender => "blender.exe",
        AppKind::AutodeskFusion => "Fusion360.exe",
        AppKind::BambuStudio => "bambu-studio.exe",
        AppKind::Lightroom => "Lightroom.exe",
        AppKind::TeXworks => "texworks.exe",
        _ => "app.exe",
    };
    let program = installation
        .executable
        .clone()
        .unwrap_or_else(|| PathBuf::from(fallback));
    CommandSpec::new(program).arg(project_path)
}

fn unavailable_item(observation: &Observation, reason: &str) -> RestorePlanItem {
    RestorePlanItem {
        id: format!("creative-preview-{}", observation.id),
        observation_id: observation.id.clone(),
        adapter_id: "creative-project".into(),
        title: observation
            .title
            .clone()
            .unwrap_or_else(|| "Creative project".into()),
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
    use crate::version::evidence_content_hash;

    struct FakeInstall;
    impl InstallationProbe for FakeInstall {
        fn probe(&self, app: AppKind) -> CoreResult<InstallationInfo> {
            Ok(InstallationInfo::installed(
                format!("C:/synthetic/{}.exe", app.adapter_id()),
                None,
                "test",
            ))
        }
    }

    #[derive(Default)]
    struct RecordingLauncher(Mutex<Vec<CommandSpec>>);
    impl ProcessLauncher for RecordingLauncher {
        fn launch(&self, spec: &CommandSpec) -> CoreResult<LaunchOutcome> {
            self.0.lock().unwrap().push(spec.clone());
            Ok(LaunchOutcome::started(Some(777)))
        }
    }

    struct DynamicFileProbe {
        file: PathBuf,
        present: Mutex<bool>,
    }
    impl FileProbe for DynamicFileProbe {
        fn probe(&self, path: &Path) -> CoreResult<FileProbeResult> {
            if path == self.file && *self.present.lock().unwrap() {
                Ok(FileProbeResult::Present(FileMetadata {
                    kind: FileKind::File,
                    size: 128,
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

    #[test]
    fn validates_allowed_extensions_and_rejects_unsafe_paths_and_executables() {
        assert!(
            validate_creative_project_path(CreativeApp::Blender, r"C:\art\scene.blend").is_some()
        );
        assert!(
            validate_creative_project_path(CreativeApp::AutodeskFusion, r"C:\cad\arm.f3d")
                .is_some()
        );
        assert!(
            validate_creative_project_path(CreativeApp::BambuStudio, r"C:\print\box.3mf").is_some()
        );
        assert!(
            validate_creative_project_path(CreativeApp::Lightroom, r"C:\photo\main.lrcat")
                .is_some()
        );
        assert!(
            validate_creative_project_path(CreativeApp::TeXworks, r"C:\docs\paper.tex").is_some()
        );

        for (app, bad) in [
            (CreativeApp::Blender, r"\\server\share\scene.blend"),
            (CreativeApp::Blender, r"C:\art\..\scene.blend"),
            (CreativeApp::Blender, r"C:\art\script.exe"),
            (CreativeApp::TeXworks, r"C:\docs\run.ps1"),
            (CreativeApp::BambuStudio, r"C:\print\run.cmd"),
            (CreativeApp::Lightroom, r"C:\photo\scene.blend"),
            (CreativeApp::AutodeskFusion, "relative/arm.f3d"),
            (CreativeApp::TeXworks, "-output=paper.tex"),
        ] {
            assert!(
                validate_creative_project_path(app, bad).is_none(),
                "should reject {bad} for {app:?}"
            );
        }
    }

    #[test]
    fn detects_version_drift_blocks_toctou_and_missing_file_and_launches_honestly() {
        let project = PathBuf::from(r"C:\synthetic\scene.blend");
        let launcher = Arc::new(RecordingLauncher::default());
        let file_probe = Arc::new(DynamicFileProbe {
            file: project.clone(),
            present: Mutex::new(true),
        });
        let version_probe = Arc::new(DynamicVersionProbe(Mutex::new("hash-v2".into())));
        let adapter = CreativeProjectAdapter::new(
            launcher.clone(),
            Arc::new(FakeInstall),
            file_probe.clone(),
            version_probe.clone(),
        );
        let now = Utc::now();
        let obs = Observation {
            id: "obs-blender-1".into(),
            device_id: "dev".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "window:blender".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("scene.blend - Blender".into()),
            app: Some("blender".into()),
            project: None,
            uri: None,
            searchable_text: None,
            version: Some(evidence_content_hash("hash-v1")),
            git: None,
            restore: Some(RestoreTarget {
                kind: "creative_project".into(),
                value: project.display().to_string(),
                app: Some("blender".into()),
                ..RestoreTarget::default()
            }),
            payload: serde_json::json!({}),
        };
        assert!(adapter.can_handle(&obs));
        let item = adapter.preview(&obs).expect("preview");
        assert_eq!(item.disposition, RestoreDisposition::Reopenable);
        assert!(item.version_diff.as_ref().is_some_and(|d| d.changed));

        let ok = adapter.execute(&item).expect("execute");
        assert_eq!(ok.status, RestoreStatus::Succeeded);
        assert!(!ok.verified);
        assert_eq!(launcher.0.lock().unwrap().len(), 1);
        assert_eq!(
            adapter.verify(&item).expect("verify").status,
            RestoreStatus::Unknown
        );

        // TOCTOU hash change after preview aborts launch.
        *version_probe.0.lock().unwrap() = "hash-v3".into();
        let drift = adapter.execute(&item).expect("toctou");
        assert_eq!(drift.status, RestoreStatus::Failed);
        assert_eq!(launcher.0.lock().unwrap().len(), 1);

        // Missing file aborts launch.
        *version_probe.0.lock().unwrap() = "hash-v2".into();
        *file_probe.present.lock().unwrap() = false;
        let missing = adapter.execute(&item).expect("missing");
        assert_eq!(missing.status, RestoreStatus::Failed);
        assert_eq!(launcher.0.lock().unwrap().len(), 1);
    }
}
