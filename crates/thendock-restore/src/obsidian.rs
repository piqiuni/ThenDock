use std::collections::HashSet;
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
    "The file fingerprint required to verify the Obsidian note is unavailable; restore was not started.";

pub struct ObsidianAdapter {
    launcher: Arc<dyn ProcessLauncher>,
    installation: Arc<dyn InstallationProbe>,
    file_probe: Arc<dyn FileProbe>,
    version_probe: Arc<dyn VersionProbe>,
}

impl ObsidianAdapter {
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
                "No valid Obsidian vault/note URI or local note target was recorded.",
            ));
        };
        let installation = match self.installation.probe(AppKind::Obsidian) {
            Ok(info) if info.installed => info,
            Ok(info) => {
                return Ok(unavailable_item(
                    observation,
                    format!(
                        "Obsidian installation was not found. {}",
                        info.detail.unwrap_or_default()
                    )
                    .trim(),
                ));
            }
            Err(_) => {
                return Ok(unavailable_item(
                    observation,
                    "Obsidian installation could not be verified; restore is unavailable.",
                ));
            }
        };

        let mut reasons = Vec::new();
        let mut version_diff: Option<VersionDiff> = None;
        let mut note_fingerprint = None;
        if let Some(note_path) = request.note_path.as_deref() {
            match self.file_probe.probe(note_path) {
                Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::File => {
                    let (fp, probed) = match self.capture_fingerprint(note_path, &meta) {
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
                                "The recorded note changed since capture; confirm restoring the current version."
                                    .to_owned(),
                            );
                            version_diff = Some(diff);
                        }
                        VersionAssessment::Unknown { reason, .. } => {
                            reasons.push(reason);
                        }
                        VersionAssessment::Unchanged { .. } => {}
                    }
                    note_fingerprint = Some(fp);
                }
                _ => {
                    return Ok(unavailable_item(
                        observation,
                        "The recorded Obsidian note file is missing or unreadable.",
                    ));
                }
            }
        }

        let state = ObsidianExecutionState {
            schema: 1,
            uri: request.uri,
            note_path: request.note_path,
            note_fingerprint,
        };
        let spec = build_launch_spec(&installation, &state.uri);
        Ok(RestorePlanItem {
            id: format!("obsidian-preview-{}", observation.id),
            observation_id: observation.id.clone(),
            adapter_id: "obsidian".into(),
            title: observation
                .title
                .clone()
                .unwrap_or_else(|| "Obsidian note".into()),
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
                "Obsidian preview state is missing or invalid; preview again before restoring.",
                false,
            ));
        };
        let Some(validated_uri) = validate_obsidian_uri(&state.uri) else {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "Obsidian URI failed safety validation; nothing was launched.",
                false,
            ));
        };
        let installation = match self.installation.probe(AppKind::Obsidian) {
            Ok(info) if info.installed => info,
            Ok(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Skipped,
                    "Obsidian is no longer available; nothing was launched.",
                    false,
                ));
            }
            Err(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "Obsidian installation could not be verified before launch.",
                    false,
                ));
            }
        };

        if let Some(note_path) = state.note_path.as_deref() {
            let meta = match self.file_probe.probe(note_path) {
                Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::File => meta,
                _ => {
                    return Ok(item_result(
                        item,
                        RestoreStatus::Failed,
                        "The recorded Obsidian note is no longer available; nothing was launched.",
                        false,
                    ));
                }
            };
            let Some(expected) = state.note_fingerprint.as_ref() else {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "Obsidian preview did not contain a verifiable note fingerprint; preview again.",
                    false,
                ));
            };
            let (current, _) = match self.capture_fingerprint(note_path, &meta) {
                Ok(pair) => pair,
                Err(reason) => {
                    return Ok(item_result(item, RestoreStatus::Failed, reason, false));
                }
            };
            if &current != expected {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "The recorded Obsidian note changed after preview; preview again before restoring.",
                    false,
                ));
            }
        }

        let spec = build_launch_spec(&installation, &validated_uri);
        match self.launcher.launch(&spec) {
            Ok(outcome) if outcome.started => Ok(item_result(
                item,
                RestoreStatus::Succeeded,
                "Obsidian open URI was sent directly to the executable; active vault/note readback is unsupported and cannot be verified.",
                false,
            )),
            Ok(outcome) => Ok(item_result(
                item,
                RestoreStatus::Failed,
                outcome
                    .message
                    .unwrap_or_else(|| "Obsidian process did not start.".to_owned()),
                false,
            )),
            Err(error) => Ok(item_result(
                item,
                RestoreStatus::Failed,
                format!("Obsidian launch failed: {error}"),
                false,
            )),
        }
    }
}

impl RestoreAdapter for ObsidianAdapter {
    fn adapter_id(&self) -> &str {
        "obsidian"
    }

    fn capabilities(&self) -> Capabilities {
        let (reopen, notes) = match self.installation.probe(AppKind::Obsidian) {
            Ok(info) if info.installed => (
                if info.executable.is_some() {
                    CapabilitySupport::Supported
                } else {
                    CapabilitySupport::Partial
                },
                "Obsidian detected; launches validated obsidian://open URIs without shell mediation."
                    .to_owned(),
            ),
            Ok(_) => (
                CapabilitySupport::Unsupported,
                "Obsidian installation was not detected.".to_owned(),
            ),
            Err(_) => (
                CapabilitySupport::Unknown,
                "Obsidian installation status could not be verified.".to_owned(),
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
        is_obsidian_observation(observation)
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
            "Obsidian does not provide independent active vault/note readback.",
            false,
        ))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct TargetFingerprint {
    metadata: Option<VersionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_hash: Option<VersionEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ObsidianExecutionState {
    schema: u32,
    uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note_fingerprint: Option<TargetFingerprint>,
}

struct ObsidianRequest {
    uri: String,
    note_path: Option<PathBuf>,
    historical_version: Option<VersionEvidence>,
    historical_git: Option<GitEvidence>,
}

fn is_obsidian_token(value: &str) -> bool {
    let normalized = value.trim().to_ascii_lowercase();
    matches!(
        normalized.strip_suffix(".exe").unwrap_or(&normalized),
        "obsidian"
    )
}

fn is_obsidian_observation(observation: &Observation) -> bool {
    if is_obsidian_token(&observation.source.adapter) {
        return true;
    }
    let adapter = observation.source.adapter.trim().to_ascii_lowercase();
    let matches_app = observation.app.as_deref().is_some_and(is_obsidian_token)
        || observation
            .restore
            .as_ref()
            .and_then(|r| r.app.as_deref())
            .is_some_and(is_obsidian_token);
    if !matches_app {
        return false;
    }
    matches!(adapter.as_str(), "" | "editor" | "document" | "note")
        || matches!(
            observation.source.kind,
            SourceKind::Activity | SourceKind::Editor | SourceKind::File
        )
}

fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

fn decode_uri_component(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn valid_vault_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 128
        || trimmed.chars().any(char::is_control)
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("://")
        || trimmed.contains("..")
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn valid_relative_note_path(raw: &str) -> Option<String> {
    let normalized = raw.trim().replace('\\', "/");
    if normalized.is_empty()
        || normalized.chars().count() > 512
        || normalized.chars().any(char::is_control)
        || normalized.contains("://")
        || normalized.starts_with('/')
    {
        return None;
    }
    if normalized.len() >= 2
        && normalized.as_bytes()[0].is_ascii_alphabetic()
        && normalized.as_bytes()[1] == b':'
    {
        return None;
    }
    if normalized
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    Some(normalized)
}

fn valid_absolute_note_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 512
        || trimmed.chars().any(char::is_control)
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
    if trimmed.split(['/', '\\']).any(|segment| segment == "..")
        || Path::new(trimmed)
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

pub fn build_obsidian_open_uri(
    vault: Option<&str>,
    file: Option<&str>,
    path: Option<&str>,
) -> Option<String> {
    let mut params = Vec::new();
    if let Some(vault_raw) = vault {
        let vault_clean = valid_vault_name(vault_raw)?;
        params.push(format!("vault={}", encode_uri_component(&vault_clean)));
    }
    if let Some(file_raw) = file {
        let file_clean = valid_relative_note_path(file_raw)?;
        params.push(format!("file={}", encode_uri_component(&file_clean)));
    }
    if let Some(path_raw) = path {
        let path_clean = valid_absolute_note_path(path_raw)?;
        params.push(format!("path={}", encode_uri_component(&path_clean)));
    }
    if params.is_empty() {
        return None;
    }
    // Reject bare `vault` without either `file` or `path` only? Allow `vault`+`file` or `path`.
    if file.is_none() && path.is_none() {
        return None;
    }
    Some(format!("obsidian://open?{}", params.join("&")))
}

pub fn validate_obsidian_uri(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains('#')
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let query = lower
        .strip_prefix("obsidian://open?")
        .map(|_| &trimmed["obsidian://open?".len()..])?;
    if query.is_empty() {
        return None;
    }
    let mut seen = HashSet::new();
    let mut vault = None;
    let mut file = None;
    let mut path = None;
    for pair in query.split('&') {
        let (key, val) = pair.split_once('=')?;
        if key.is_empty() || val.is_empty() || !seen.insert(key) {
            return None;
        }
        let decoded = decode_uri_component(val)?;
        match key {
            "vault" => vault = Some(valid_vault_name(&decoded)?),
            "file" => file = Some(valid_relative_note_path(&decoded)?),
            "path" => path = Some(valid_absolute_note_path(&decoded)?),
            _ => return None,
        }
    }
    build_obsidian_open_uri(vault.as_deref(), file.as_deref(), path.as_deref())
}

fn parse_request(observation: &Observation) -> Option<ObsidianRequest> {
    let target = observation.restore.as_ref()?;
    let meta = target.metadata.as_object();
    let note_path = meta
        .and_then(|m| m.get("note_path").and_then(serde_json::Value::as_str))
        .and_then(valid_absolute_note_path)
        .or_else(|| {
            if !target.value.to_ascii_lowercase().starts_with("obsidian://") {
                valid_absolute_note_path(&target.value)
            } else {
                None
            }
        })
        .map(PathBuf::from);
    let uri = if target.value.to_ascii_lowercase().starts_with("obsidian://") {
        validate_obsidian_uri(&target.value)?
    } else {
        let vault = meta.and_then(|m| m.get("vault").and_then(serde_json::Value::as_str));
        let file = meta.and_then(|m| m.get("file").and_then(serde_json::Value::as_str));
        build_obsidian_open_uri(vault, file, None)
            .or_else(|| build_obsidian_open_uri(None, None, Some(target.value.trim())))?
    };
    Some(ObsidianRequest {
        uri,
        note_path,
        historical_version: observation.version.clone(),
        historical_git: observation.git.clone(),
    })
}

fn parse_state(item: &RestorePlanItem) -> Option<ObsidianExecutionState> {
    let state: ObsidianExecutionState =
        serde_json::from_str(item.current_state.as_deref()?).ok()?;
    (state.schema == 1 && !state.uri.is_empty()).then_some(state)
}

fn build_launch_spec(installation: &InstallationInfo, validated_uri: &str) -> CommandSpec {
    let program = installation
        .executable
        .clone()
        .unwrap_or_else(|| PathBuf::from("Obsidian.exe"));
    CommandSpec::new(program).arg(validated_uri)
}

fn unavailable_item(observation: &Observation, reason: &str) -> RestorePlanItem {
    RestorePlanItem {
        id: format!("obsidian-preview-{}", observation.id),
        observation_id: observation.id.clone(),
        adapter_id: "obsidian".into(),
        title: observation
            .title
            .clone()
            .unwrap_or_else(|| "Obsidian note".into()),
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

    struct FakeInstall(InstallationInfo);
    impl InstallationProbe for FakeInstall {
        fn probe(&self, app: AppKind) -> CoreResult<InstallationInfo> {
            assert_eq!(app, AppKind::Obsidian);
            Ok(self.0.clone())
        }
    }

    #[derive(Default)]
    struct RecordingLauncher(Mutex<Vec<CommandSpec>>);
    impl ProcessLauncher for RecordingLauncher {
        fn launch(&self, spec: &CommandSpec) -> CoreResult<LaunchOutcome> {
            self.0.lock().unwrap().push(spec.clone());
            Ok(LaunchOutcome::started(Some(99)))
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
                    size: 64,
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
    fn encodes_unicode_uris_and_blocks_injection_and_traversal() {
        let uri = build_obsidian_open_uri(Some("研究笔记"), Some("项目/架构设计.md"), None)
            .expect("valid unicode obsidian uri");
        assert!(uri.starts_with("obsidian://open?vault="));
        assert!(validate_obsidian_uri(&uri).is_some());
        assert_eq!(validate_obsidian_uri(&uri).as_deref(), Some(uri.as_str()));

        // Reject traversal, unknown params, shell/control injection, wrong scheme.
        for bad in [
            "obsidian://open?vault=demo&file=../../secret.md",
            "obsidian://open?vault=demo&file=a.md&exec=calc",
            "obsidian://open?vault=a/b&file=note.md",
            "obsidian://open?vault=demo&file=note.md\r\n--evil",
            "obsidian://new?vault=demo&file=note.md",
            "https://example.test/obsidian",
        ] {
            assert!(validate_obsidian_uri(bad).is_none(), "should reject: {bad}");
        }
    }

    #[test]
    fn preview_execute_verify_enforces_fingerprint_and_returns_unverified() {
        let note = PathBuf::from(r"C:\synthetic\vault\设计.md");
        let launcher = Arc::new(RecordingLauncher::default());
        let file_probe = Arc::new(DynamicFileProbe {
            file: note.clone(),
            present: Mutex::new(true),
        });
        let version_probe = Arc::new(DynamicVersionProbe(Mutex::new("hash-v1".into())));
        let adapter = ObsidianAdapter::new(
            launcher.clone(),
            Arc::new(FakeInstall(InstallationInfo::installed(
                "C:/synthetic/Obsidian.exe",
                None,
                "test",
            ))),
            file_probe.clone(),
            version_probe.clone(),
        );
        let now = Utc::now();
        let obs = Observation {
            id: "obs-obsidian-1".into(),
            device_id: "dev".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "window:obsidian".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("设计 - 知识库 - Obsidian".into()),
            app: Some("obsidian".into()),
            project: None,
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: Some(RestoreTarget {
                kind: "obsidian_note".into(),
                value: build_obsidian_open_uri(Some("知识库"), Some("设计.md"), None).unwrap(),
                app: Some("obsidian".into()),
                metadata: serde_json::json!({
                    "vault": "知识库",
                    "file": "设计.md",
                    "note_path": note.display().to_string(),
                }),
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
        assert!(launcher.0.lock().unwrap()[0].args[0]
            .to_string_lossy()
            .starts_with("obsidian://open?"));

        let verified = adapter.verify(&item).expect("verify");
        assert_eq!(verified.status, RestoreStatus::Unknown);
        assert!(!verified.verified);

        *version_probe.0.lock().unwrap() = "hash-v2".into();
        let changed = adapter.execute(&item).expect("changed");
        assert_eq!(changed.status, RestoreStatus::Failed);
        assert_eq!(launcher.0.lock().unwrap().len(), 1);

        *version_probe.0.lock().unwrap() = "hash-v1".into();
        *file_probe.present.lock().unwrap() = false;
        let missing = adapter.execute(&item).expect("missing");
        assert_eq!(missing.status, RestoreStatus::Failed);
        assert_eq!(launcher.0.lock().unwrap().len(), 1);
    }
}
