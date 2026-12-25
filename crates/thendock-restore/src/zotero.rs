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

const MAX_PAGE: u32 = 100_000;
const REQUIRED_FINGERPRINT_UNAVAILABLE: &str =
    "The file fingerprint required to verify the Zotero PDF target is unavailable; restore was not started.";

pub struct ZoteroAdapter {
    launcher: Arc<dyn ProcessLauncher>,
    installation: Arc<dyn InstallationProbe>,
    file_probe: Arc<dyn FileProbe>,
    version_probe: Arc<dyn VersionProbe>,
}

impl ZoteroAdapter {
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
                "No valid Zotero URI or local PDF target was recorded.",
            ));
        };
        let installation = match self.installation.probe(AppKind::Zotero) {
            Ok(info) if info.installed => info,
            Ok(info) => {
                return Ok(unavailable_item(
                    observation,
                    format!(
                        "Zotero installation was not found. {}",
                        info.detail.unwrap_or_default()
                    )
                    .trim(),
                ));
            }
            Err(_) => {
                return Ok(unavailable_item(
                    observation,
                    "Zotero installation could not be verified; restore is unavailable.",
                ));
            }
        };

        let mut reasons = Vec::new();
        let mut version_diff: Option<VersionDiff> = None;
        let mut file_fingerprint = None;
        let target = match request.target {
            ZoteroLaunchTarget::Uri(uri) => ZoteroLaunchTarget::Uri(uri),
            ZoteroLaunchTarget::PdfFile(path) => match self.file_probe.probe(&path) {
                Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::File => {
                    let (fp, probed) = match self.capture_fingerprint(&path, &meta) {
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
                                "The recorded PDF changed since capture; confirm restoring the current version."
                                    .to_owned(),
                            );
                            version_diff = Some(diff);
                        }
                        VersionAssessment::Unknown { reason, .. } => {
                            reasons.push(reason);
                        }
                        VersionAssessment::Unchanged { .. } => {}
                    }
                    file_fingerprint = Some(fp);
                    ZoteroLaunchTarget::PdfFile(path)
                }
                _ => {
                    return Ok(unavailable_item(
                        observation,
                        "The recorded Zotero PDF file is missing or unreadable.",
                    ));
                }
            },
        };

        let state = ZoteroExecutionState {
            schema: 1,
            target,
            file_fingerprint,
        };
        let spec = build_launch_spec(&installation, &state.target);
        Ok(RestorePlanItem {
            id: format!("zotero-preview-{}", observation.id),
            observation_id: observation.id.clone(),
            adapter_id: "zotero".into(),
            title: observation
                .title
                .clone()
                .unwrap_or_else(|| "Zotero item".into()),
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
                "Zotero preview state is missing or invalid; preview again before restoring.",
                false,
            ));
        };
        let validated_target = match &state.target {
            ZoteroLaunchTarget::Uri(uri) => {
                let Some(safe) = validate_zotero_uri(uri) else {
                    return Ok(item_result(
                        item,
                        RestoreStatus::Failed,
                        "Zotero URI failed safety validation; nothing was launched.",
                        false,
                    ));
                };
                ZoteroLaunchTarget::Uri(safe)
            }
            ZoteroLaunchTarget::PdfFile(path) => ZoteroLaunchTarget::PdfFile(path.clone()),
        };
        let installation = match self.installation.probe(AppKind::Zotero) {
            Ok(info) if info.installed => info,
            Ok(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Skipped,
                    "Zotero is no longer available; nothing was launched.",
                    false,
                ));
            }
            Err(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "Zotero installation could not be verified before launch.",
                    false,
                ));
            }
        };

        if let ZoteroLaunchTarget::PdfFile(path) = &validated_target {
            let meta = match self.file_probe.probe(path) {
                Ok(FileProbeResult::Present(meta)) if meta.kind == FileKind::File => meta,
                _ => {
                    return Ok(item_result(
                        item,
                        RestoreStatus::Failed,
                        "The recorded Zotero PDF file is no longer available; nothing was launched.",
                        false,
                    ));
                }
            };
            let Some(expected) = state.file_fingerprint.as_ref() else {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "Zotero preview did not contain a verifiable PDF fingerprint; preview again.",
                    false,
                ));
            };
            let (current, _) = match self.capture_fingerprint(path, &meta) {
                Ok(pair) => pair,
                Err(reason) => {
                    return Ok(item_result(item, RestoreStatus::Failed, reason, false));
                }
            };
            if &current != expected {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "The recorded Zotero PDF changed after preview; preview again before restoring.",
                    false,
                ));
            }
        }

        let spec = build_launch_spec(&installation, &validated_target);
        match self.launcher.launch(&spec) {
            Ok(outcome) if outcome.started => Ok(item_result(
                item,
                RestoreStatus::Succeeded,
                "Zotero launch command was sent directly to the executable; item/page readback is unsupported and cannot be verified.",
                false,
            )),
            Ok(outcome) => Ok(item_result(
                item,
                RestoreStatus::Failed,
                outcome
                    .message
                    .unwrap_or_else(|| "Zotero process did not start.".to_owned()),
                false,
            )),
            Err(error) => Ok(item_result(
                item,
                RestoreStatus::Failed,
                format!("Zotero launch failed: {error}"),
                false,
            )),
        }
    }
}

impl RestoreAdapter for ZoteroAdapter {
    fn adapter_id(&self) -> &str {
        "zotero"
    }

    fn capabilities(&self) -> Capabilities {
        let (reopen, notes) = match self.installation.probe(AppKind::Zotero) {
            Ok(info) if info.installed => (
                if info.executable.is_some() {
                    CapabilitySupport::Supported
                } else {
                    CapabilitySupport::Partial
                },
                "Zotero detected; launches validated zotero:// URIs and local PDFs without shell mediation."
                    .to_owned(),
            ),
            Ok(_) => (
                CapabilitySupport::Unsupported,
                "Zotero installation was not detected.".to_owned(),
            ),
            Err(_) => (
                CapabilitySupport::Unknown,
                "Zotero installation status could not be verified.".to_owned(),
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
        is_zotero_observation(observation)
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
            "Zotero does not provide independent item or PDF page readback.",
            false,
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", content = "value", rename_all = "snake_case")]
enum ZoteroLaunchTarget {
    Uri(String),
    PdfFile(PathBuf),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct TargetFingerprint {
    metadata: Option<VersionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_hash: Option<VersionEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ZoteroExecutionState {
    schema: u32,
    target: ZoteroLaunchTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_fingerprint: Option<TargetFingerprint>,
}

struct ZoteroRequest {
    target: ZoteroLaunchTarget,
    historical_version: Option<VersionEvidence>,
    historical_git: Option<GitEvidence>,
}

fn is_zotero_token(value: &str) -> bool {
    let normalized = value.trim().to_ascii_lowercase();
    matches!(
        normalized.strip_suffix(".exe").unwrap_or(&normalized),
        "zotero"
    )
}

fn is_zotero_observation(observation: &Observation) -> bool {
    if is_zotero_token(&observation.source.adapter) {
        return true;
    }
    let adapter = observation.source.adapter.trim().to_ascii_lowercase();
    let matches_app = observation.app.as_deref().is_some_and(is_zotero_token)
        || observation
            .restore
            .as_ref()
            .and_then(|r| r.app.as_deref())
            .is_some_and(is_zotero_token);
    if !matches_app {
        return false;
    }
    matches!(adapter.as_str(), "" | "document" | "pdf" | "reference")
        || matches!(
            observation.source.kind,
            SourceKind::Activity | SourceKind::File
        )
}

fn is_valid_zotero_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_page_number(raw: &str) -> Option<u32> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u32>()
        .ok()
        .filter(|&page| (1..=MAX_PAGE).contains(&page))
}

fn validate_library_scope<'a>(segments: &'a [&'a str]) -> Option<&'a [&'a str]> {
    match segments {
        ["library", rest @ ..] => Some(rest),
        ["groups", group_id, rest @ ..]
            if !group_id.is_empty() && group_id.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some(rest)
        }
        _ => None,
    }
}

pub fn validate_zotero_uri(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains('#')
        || trimmed.contains("..")
    {
        return None;
    }
    let without_scheme = trimmed.get(.."zotero://".len())?;
    if !without_scheme.eq_ignore_ascii_case("zotero://") {
        return None;
    }
    let body = &trimmed["zotero://".len()..];
    let (path, query) = match body.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (body, None),
    };
    let segments: Vec<&str> = path.split('/').collect();
    if segments.iter().any(|s| s.is_empty()) {
        return None;
    }
    let action = segments.first()?.to_ascii_lowercase();
    match action.as_str() {
        "select" => {
            if query.is_some() {
                return None;
            }
            let rest = validate_library_scope(&segments[1..])?;
            let [kind, key] = rest else {
                return None;
            };
            if !matches!(*kind, "items" | "collections") || !is_valid_zotero_key(key) {
                return None;
            }
            Some(format!("zotero://select/{}", segments[1..].join("/")))
        }
        "open-pdf" => {
            let rest = validate_library_scope(&segments[1..])?;
            let [kind, key] = rest else {
                return None;
            };
            if *kind != "items" || !is_valid_zotero_key(key) {
                return None;
            }
            let mut page: Option<u32> = None;
            let mut annotation: Option<String> = None;
            if let Some(q) = query {
                if q.is_empty() {
                    return None;
                }
                let mut seen = HashSet::new();
                for pair in q.split('&') {
                    let (k, v) = pair.split_once('=')?;
                    if k.is_empty() || v.is_empty() || !seen.insert(k) {
                        return None;
                    }
                    match k {
                        "page" => page = Some(valid_page_number(v)?),
                        "annotation" if is_valid_zotero_key(v) => annotation = Some(v.to_owned()),
                        _ => return None,
                    }
                }
            }
            let base = format!("zotero://open-pdf/{}", segments[1..].join("/"));
            Some(append_open_pdf_params(&base, page, annotation.as_deref()))
        }
        _ => None,
    }
}

fn append_open_pdf_params(base: &str, page: Option<u32>, annotation: Option<&str>) -> String {
    let mut params = Vec::new();
    if let Some(p) = page {
        params.push(format!("page={p}"));
    }
    if let Some(a) = annotation {
        params.push(format!("annotation={a}"));
    }
    if params.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{}", params.join("&"))
    }
}

pub fn build_zotero_uri(
    raw_uri: &str,
    page_override: Option<u32>,
    annotation_override: Option<&str>,
) -> Option<String> {
    let validated = validate_zotero_uri(raw_uri)?;
    if !validated
        .to_ascii_lowercase()
        .starts_with("zotero://open-pdf/")
    {
        return Some(validated);
    }
    let (base, query) = match validated.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (validated.as_str(), None),
    };
    let mut page = None;
    let mut annotation = None;
    if let Some(q) = query {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "page" {
                    page = valid_page_number(v);
                } else if k == "annotation" && is_valid_zotero_key(v) {
                    annotation = Some(v.to_owned());
                }
            }
        }
    }
    if let Some(override_page) = page_override {
        if !(1..=MAX_PAGE).contains(&override_page) {
            return None;
        }
        page = Some(override_page);
    }
    if let Some(override_ann) = annotation_override {
        if !is_valid_zotero_key(override_ann) {
            return None;
        }
        annotation = Some(override_ann.to_owned());
    }
    validate_zotero_uri(&append_open_pdf_params(base, page, annotation.as_deref()))
}

fn valid_absolute_pdf_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 512
        || trimmed.chars().any(char::is_control)
        || !trimmed.to_ascii_lowercase().ends_with(".pdf")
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
    if trimmed.split(['/', '\\']).any(|s| s == "..")
        || Path::new(trimmed)
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

fn parse_request(observation: &Observation) -> Option<ZoteroRequest> {
    let target = observation.restore.as_ref()?;
    let page_override = target
        .position
        .as_ref()
        .and_then(|pos| pos.get("page").and_then(serde_json::Value::as_u64))
        .or_else(|| {
            target
                .metadata
                .get("page")
                .and_then(serde_json::Value::as_u64)
        })
        .and_then(|p| u32::try_from(p).ok());
    let annotation_override = target
        .metadata
        .get("annotation")
        .and_then(serde_json::Value::as_str);

    let launch_target = if target.value.to_ascii_lowercase().starts_with("zotero://") {
        ZoteroLaunchTarget::Uri(build_zotero_uri(
            &target.value,
            page_override,
            annotation_override,
        )?)
    } else {
        ZoteroLaunchTarget::PdfFile(valid_absolute_pdf_path(&target.value)?)
    };
    Some(ZoteroRequest {
        target: launch_target,
        historical_version: observation.version.clone(),
        historical_git: observation.git.clone(),
    })
}

fn parse_state(item: &RestorePlanItem) -> Option<ZoteroExecutionState> {
    let state: ZoteroExecutionState = serde_json::from_str(item.current_state.as_deref()?).ok()?;
    (state.schema == 1).then_some(state)
}

fn build_launch_spec(installation: &InstallationInfo, target: &ZoteroLaunchTarget) -> CommandSpec {
    let program = installation
        .executable
        .clone()
        .unwrap_or_else(|| PathBuf::from("zotero.exe"));
    match target {
        ZoteroLaunchTarget::Uri(uri) => CommandSpec::new(program).arg("-url").arg(uri),
        ZoteroLaunchTarget::PdfFile(path) => CommandSpec::new(program).arg(path),
    }
}

fn unavailable_item(observation: &Observation, reason: &str) -> RestorePlanItem {
    RestorePlanItem {
        id: format!("zotero-preview-{}", observation.id),
        observation_id: observation.id.clone(),
        adapter_id: "zotero".into(),
        title: observation
            .title
            .clone()
            .unwrap_or_else(|| "Zotero item".into()),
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
            assert_eq!(app, AppKind::Zotero);
            Ok(self.0.clone())
        }
    }

    #[derive(Default)]
    struct RecordingLauncher(Mutex<Vec<CommandSpec>>);
    impl ProcessLauncher for RecordingLauncher {
        fn launch(&self, spec: &CommandSpec) -> CoreResult<LaunchOutcome> {
            self.0.lock().unwrap().push(spec.clone());
            Ok(LaunchOutcome::started(Some(101)))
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
    fn validates_select_and_open_pdf_uris_and_rejects_malicious_inputs() {
        assert_eq!(
            validate_zotero_uri("zotero://select/library/items/ABCD1234").as_deref(),
            Some("zotero://select/library/items/ABCD1234")
        );
        assert_eq!(
            validate_zotero_uri("zotero://select/groups/42/collections/COL_9").as_deref(),
            Some("zotero://select/groups/42/collections/COL_9")
        );
        assert_eq!(
            validate_zotero_uri("zotero://open-pdf/library/items/PDF99?page=17&annotation=ANN1")
                .as_deref(),
            Some("zotero://open-pdf/library/items/PDF99?page=17&annotation=ANN1")
        );
        assert_eq!(
            build_zotero_uri("zotero://open-pdf/library/items/PDF99", Some(5), None).as_deref(),
            Some("zotero://open-pdf/library/items/PDF99?page=5")
        );

        for bad in [
            "zotero://open-pdf/library/items/PDF99?page=0",
            "zotero://open-pdf/library/items/PDF99?page=1&cmd=calc",
            "zotero://open-pdf/library/collections/COL1?page=2",
            "zotero://select/library/items/ABCD1234?page=2",
            "zotero://evil/library/items/ABCD1234",
            "zotero://select/library/items/../../etc",
            "zotero://open-pdf/library/items/PDF99?page=1#frag",
            "javascript:alert(1)",
        ] {
            assert!(validate_zotero_uri(bad).is_none(), "should reject: {bad}");
        }
    }

    #[test]
    fn executes_uri_with_url_flag_and_fails_closed_on_changed_local_pdf() {
        let launcher = Arc::new(RecordingLauncher::default());
        let pdf = PathBuf::from(r"C:\synthetic\papers\paper.pdf");
        let file_probe = Arc::new(DynamicFileProbe {
            file: pdf.clone(),
            present: Mutex::new(true),
        });
        let version_probe = Arc::new(DynamicVersionProbe(Mutex::new("pdf-v1".into())));
        let adapter = ZoteroAdapter::new(
            launcher.clone(),
            Arc::new(FakeInstall(InstallationInfo::installed(
                "C:/synthetic/zotero.exe",
                None,
                "test",
            ))),
            file_probe.clone(),
            version_probe.clone(),
        );
        let now = Utc::now();
        let uri_obs = Observation {
            id: "zotero-uri-1".into(),
            device_id: "dev".into(),
            source: SourceRef::new(SourceKind::File, "zotero"),
            object_id: "item:PDF99".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("Paper PDF".into()),
            app: Some("zotero".into()),
            project: None,
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: Some(RestoreTarget {
                kind: "zotero_pdf".into(),
                value: "zotero://open-pdf/library/items/PDF99".into(),
                app: Some("zotero".into()),
                position: Some(serde_json::json!({ "page": 14 })),
                ..RestoreTarget::default()
            }),
            payload: serde_json::json!({}),
        };
        let uri_item = adapter.preview(&uri_obs).expect("uri preview");
        let uri_exec = adapter.execute(&uri_item).expect("uri execute");
        assert_eq!(uri_exec.status, RestoreStatus::Succeeded);
        assert!(!uri_exec.verified);
        assert_eq!(launcher.0.lock().unwrap()[0].args[0], "-url");
        assert_eq!(
            launcher.0.lock().unwrap()[0].args[1],
            "zotero://open-pdf/library/items/PDF99?page=14"
        );
        assert!(!adapter.verify(&uri_item).expect("verify").verified);

        let pdf_obs = Observation {
            id: "zotero-pdf-1".into(),
            restore: Some(RestoreTarget {
                kind: "zotero_pdf".into(),
                value: pdf.display().to_string(),
                app: Some("zotero".into()),
                ..RestoreTarget::default()
            }),
            ..uri_obs
        };
        let pdf_item = adapter.preview(&pdf_obs).expect("pdf preview");
        *version_probe.0.lock().unwrap() = "pdf-v2".into();
        let changed = adapter.execute(&pdf_item).expect("changed pdf");
        assert_eq!(changed.status, RestoreStatus::Failed);
        assert_eq!(launcher.0.lock().unwrap().len(), 1);
    }
}
