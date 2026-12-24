use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use thendock_core::{
    Capabilities, CapabilitySupport, CoreResult, Observation, RestoreAdapter, RestoreDisposition,
    RestoreItemResult, RestorePlanItem, RestoreStatus, SourceKind, VersionDiff, VersionEvidence,
};

use crate::app_probe::{DynamicOfficeSuiteAppProbe, SystemAppProbe};
use crate::launcher::{LaunchRequest, ProcessLauncher, SystemProcessLauncher};
use crate::positions::{parse_office_position, OfficePosition};
use crate::probe::{AppProbe, FileProbe, OfficeSuite, OfficeSuiteSelection};
use crate::restorer::{
    OfficeDocumentOpenBaseline, OfficePositionRequest, OfficePositionRestorer,
    SystemOfficePositionRestorer,
};
use crate::system_probe::SystemFileProbe;
use crate::version::compare_file_version;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OfficeApp {
    Word,
    Excel,
    PowerPoint,
}

impl OfficeApp {
    pub const fn adapter_id(self) -> &'static str {
        match self {
            Self::Word => "word",
            Self::Excel => "excel",
            Self::PowerPoint => "powerpoint",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Word => "Word",
            Self::Excel => "Excel",
            Self::PowerPoint => "PowerPoint",
        }
    }

    pub const fn position_label(self) -> &'static str {
        match self {
            Self::Word => "reading",
            Self::Excel => "sheet/cell",
            Self::PowerPoint => "slide",
        }
    }

    pub fn from_identifier(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        let normalized = normalized.strip_suffix(".exe").unwrap_or(&normalized);
        match normalized {
            "word" | "winword" | "microsoft word" | "wps" | "kwps" | "wps writer" => {
                Some(Self::Word)
            }
            "excel" | "microsoft excel" | "et" | "ket" | "wps spreadsheets" => Some(Self::Excel),
            "powerpoint"
            | "powerpnt"
            | "microsoft powerpoint"
            | "wpp"
            | "kwpp"
            | "wps presentation" => Some(Self::PowerPoint),
            _ => None,
        }
    }

    fn compatible_extension(self, path: &Path) -> bool {
        let Some(extension) = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| extension.to_ascii_lowercase())
        else {
            return false;
        };
        match self {
            Self::Word => matches!(
                extension.as_str(),
                "doc" | "docx" | "docm" | "dot" | "dotx" | "dotm" | "rtf" | "odt"
            ),
            Self::Excel => matches!(
                extension.as_str(),
                "xls" | "xlsx" | "xlsm" | "xlsb" | "xlt" | "xltx" | "xltm"
            ),
            Self::PowerPoint => {
                matches!(
                    extension.as_str(),
                    "ppt" | "pptx" | "pptm" | "pps" | "ppsx" | "ppsm" | "pot" | "potx" | "potm"
                )
            }
        }
    }
}

#[derive(Debug, Clone)]
enum PreparedPosition {
    Attempt(OfficePosition),
    Degraded(String),
    NotRecorded,
}

#[derive(Debug, Clone)]
struct PreparedOfficeAction {
    observation_id: String,
    suite: OfficeSuite,
    executable: PathBuf,
    app_version: Option<String>,
    document: PathBuf,
    position: PreparedPosition,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BoundOfficeIdentity {
    suite: OfficeSuite,
    executable: PathBuf,
    version: Option<String>,
}

enum OfficeIdentityCheck {
    Bound,
    Matched,
    SuiteChanged,
    ExecutableOrVersionChanged,
}

struct OfficeAdapter {
    app: OfficeApp,
    launcher: Arc<dyn ProcessLauncher>,
    files: Arc<dyn FileProbe>,
    apps: Arc<dyn AppProbe>,
    restorer: Arc<dyn OfficePositionRestorer>,
    identity_binding: Mutex<Option<BoundOfficeIdentity>>,
    prepared: Mutex<HashMap<String, PreparedOfficeAction>>,
    outcomes: Mutex<HashMap<String, RestoreItemResult>>,
}

impl OfficeAdapter {
    fn new(
        app: OfficeApp,
        launcher: Arc<dyn ProcessLauncher>,
        files: Arc<dyn FileProbe>,
        apps: Arc<dyn AppProbe>,
        restorer: Arc<dyn OfficePositionRestorer>,
    ) -> Self {
        Self {
            app,
            launcher,
            files,
            apps,
            restorer,
            identity_binding: Mutex::new(None),
            prepared: Mutex::new(HashMap::new()),
            outcomes: Mutex::new(HashMap::new()),
        }
    }

    fn bind_identity(
        &self,
        suite: OfficeSuite,
        executable: &Path,
        version: &Option<String>,
    ) -> OfficeIdentityCheck {
        let mut binding = self
            .identity_binding
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match binding.as_ref() {
            None => {
                *binding = Some(BoundOfficeIdentity {
                    suite,
                    executable: executable.to_path_buf(),
                    version: version.clone(),
                });
                OfficeIdentityCheck::Bound
            }
            Some(bound) if bound.suite != suite => OfficeIdentityCheck::SuiteChanged,
            Some(bound)
                if !same_executable(&bound.executable, executable) || bound.version != *version =>
            {
                OfficeIdentityCheck::ExecutableOrVersionChanged
            }
            Some(_) => OfficeIdentityCheck::Matched,
        }
    }
}

pub(crate) fn executable_matches_suite(app: OfficeApp, suite: OfficeSuite, path: &Path) -> bool {
    let expected = match (suite, app) {
        (OfficeSuite::Microsoft, OfficeApp::Word) => "winword.exe",
        (OfficeSuite::Microsoft, OfficeApp::Excel) => "excel.exe",
        (OfficeSuite::Microsoft, OfficeApp::PowerPoint) => "powerpnt.exe",
        (OfficeSuite::Wps, OfficeApp::Word) => "wps.exe",
        (OfficeSuite::Wps, OfficeApp::Excel) => "et.exe",
        (OfficeSuite::Wps, OfficeApp::PowerPoint) => "wpp.exe",
    };
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(expected))
}

fn same_executable(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn application_name(suite: OfficeSuite, app: OfficeApp) -> &'static str {
    match (suite, app) {
        (OfficeSuite::Microsoft, OfficeApp::Word) => "Microsoft Office Word",
        (OfficeSuite::Microsoft, OfficeApp::Excel) => "Microsoft Office Excel",
        (OfficeSuite::Microsoft, OfficeApp::PowerPoint) => "Microsoft Office PowerPoint",
        (OfficeSuite::Wps, OfficeApp::Word) => "WPS Office Writer",
        (OfficeSuite::Wps, OfficeApp::Excel) => "WPS Office Spreadsheets",
        (OfficeSuite::Wps, OfficeApp::PowerPoint) => "WPS Office Presentation",
    }
}

fn skipped_result(item_id: &str, message: &str) -> RestoreItemResult {
    RestoreItemResult {
        item_id: item_id.to_owned(),
        status: RestoreStatus::Skipped,
        message: message.to_owned(),
        verified: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn unavailable_item(
    id: String,
    observation: &Observation,
    app: OfficeApp,
    title: String,
    reason: &str,
    current_state: Option<String>,
    version_diff: Option<VersionDiff>,
) -> RestorePlanItem {
    RestorePlanItem {
        id,
        observation_id: observation.id.clone(),
        adapter_id: app.adapter_id().to_owned(),
        title,
        source_kind: SourceKind::Office,
        disposition: RestoreDisposition::Unavailable,
        reason: Some(reason.to_owned()),
        proposed_action: "No action; nothing was opened, modified or overwritten.".to_owned(),
        current_state,
        version_diff,
    }
}

fn unavailable_item_with_diff(
    id: String,
    observation: &Observation,
    app: OfficeApp,
    title: String,
    reason: &str,
    current_state: Option<String>,
    version_diff: VersionDiff,
) -> RestorePlanItem {
    unavailable_item(
        id,
        observation,
        app,
        title,
        reason,
        current_state,
        Some(version_diff),
    )
}

fn unavailable_diff(previous: Option<&VersionEvidence>, summary: &str) -> VersionDiff {
    VersionDiff {
        changed: true,
        previous: previous.cloned(),
        current: None,
        summary: summary.to_owned(),
    }
}

fn diff_state(diff: &VersionDiff) -> String {
    if diff.changed {
        "changed or unverified; current version will be opened without modification".to_owned()
    } else {
        "unchanged; matches recorded evidence".to_owned()
    }
}

impl OfficeAdapter {
    fn capabilities(&self) -> Capabilities {
        let app_id = self.app.adapter_id();
        let locate = self.restorer.support(self.app);
        let version_text = match self.apps.probe(app_id) {
            Ok(info) if info.installed => {
                let application = info
                    .office_suite
                    .map(|suite| application_name(suite, self.app))
                    .unwrap_or("Office suite unknown");
                format!(
                    "{application} version: {} (source: {})",
                    info.version.as_deref().unwrap_or("unknown"),
                    info.version_source.as_deref().unwrap_or("unknown"),
                )
            }
            Ok(_) => format!("{} not detected", self.app.display_name()),
            Err(_) => format!("{} capability probe unavailable", self.app.display_name()),
        };
        Capabilities {
            record: CapabilitySupport::Supported,
            search: CapabilitySupport::Partial,
            reopen: CapabilitySupport::Supported,
            locate,
            notes: Some(format!(
                "{version_text}; metadata search only; {}",
                locate_capability_note(locate)
            )),
        }
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        if !matches!(
            observation.source.kind,
            SourceKind::Office | SourceKind::Activity
        ) {
            return false;
        }
        let Some(restore) = &observation.restore else {
            return false;
        };
        if !matches!(restore.kind.as_str(), "office_document" | "document") {
            return false;
        }
        if let Some(app) = OfficeApp::from_identifier(&observation.source.adapter) {
            return app == self.app;
        }
        restore
            .app
            .as_deref()
            .and_then(OfficeApp::from_identifier)
            .is_some_and(|app| app == self.app)
    }
}

fn locate_capability_note(support: CapabilitySupport) -> String {
    match support {
        CapabilitySupport::Supported => {
            "position locate interface reports supported".to_owned()
        }
        CapabilitySupport::Partial => {
            "position locate interface reports partial; position restore will be attempted".to_owned()
        }
        CapabilitySupport::ViewOnly => {
            "degraded: position locate interface is view-only; documents reopen without position restore".to_owned()
        }
        CapabilitySupport::Unsupported => {
            "degraded: no Office position locate interface is available; documents reopen without position restore".to_owned()
        }
        CapabilitySupport::Unknown => {
            "degraded: position locate capability is unknown; documents reopen without position restore".to_owned()
        }
    }
}

fn support_short(support: CapabilitySupport) -> &'static str {
    match support {
        CapabilitySupport::Supported => "Supported",
        CapabilitySupport::Partial => "Partial",
        CapabilitySupport::ViewOnly => "ViewOnly",
        CapabilitySupport::Unsupported => "Unsupported",
        CapabilitySupport::Unknown => "Unknown",
    }
}

impl OfficeAdapter {
    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        let app_id = self.app.adapter_id();
        let item_id = format!("{app_id}:{}", observation.id);
        let title = observation
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| format!("{} document", self.app.display_name()));
        if !self.can_handle(observation) {
            self.remove_prepared(&item_id);
            return Ok(unavailable_item(
                item_id,
                observation,
                self.app,
                title,
                "This observation is not a supported Office document target.",
                None,
                None,
            ));
        }
        let restore = observation
            .restore
            .as_ref()
            .expect("can_handle checked restore");
        let Some(document) = extract_document(observation, restore) else {
            self.remove_prepared(&item_id);
            return Ok(unavailable_item(
                item_id,
                observation,
                self.app,
                title,
                "No usable document path was recorded.",
                None,
                None,
            ));
        };
        if document.chars().any(char::is_control) {
            self.remove_prepared(&item_id);
            return Ok(unavailable_item(
                item_id,
                observation,
                self.app,
                title,
                "The recorded document path contains invalid control characters.",
                None,
                None,
            ));
        }
        let document_path = PathBuf::from(&document);
        if !self.app.compatible_extension(&document_path) {
            self.remove_prepared(&item_id);
            return Ok(unavailable_item(
                item_id,
                observation,
                self.app,
                title,
                &format!(
                    "Unavailable: document type does not match {}.",
                    self.app.display_name()
                ),
                Some(format!("Document: {document}; file type mismatch")),
                None,
            ));
        }
        let metadata = match self.files.metadata(&document_path) {
            Ok(metadata) => metadata,
            Err(_) => {
                self.remove_prepared(&item_id);
                return Ok(unavailable_item(
                    item_id,
                    observation,
                    self.app,
                    title,
                    "Unavailable: document metadata could not be verified; nothing was opened or modified.",
                    Some(format!("Document: {document}; metadata could not be verified")),
                    Some(unavailable_diff(
                        observation.version.as_ref(),
                        "Document metadata could not be verified; no document will be opened, modified or overwritten.",
                    )),
                ));
            }
        };
        if !metadata.exists {
            self.remove_prepared(&item_id);
            return Ok(unavailable_item(
                item_id,
                observation,
                self.app,
                title,
                "Unavailable: document is missing; nothing was opened or overwritten.",
                Some(format!("Document: {document} (missing)")),
                Some(unavailable_diff(
                    observation.version.as_ref(),
                    "Document is missing; current file metadata is unavailable.",
                )),
            ));
        }
        if !metadata.is_file {
            self.remove_prepared(&item_id);
            return Ok(unavailable_item(
                item_id,
                observation,
                self.app,
                title,
                "Unavailable: document path is not a regular file.",
                Some(format!("Document: {document} (not a regular file)")),
                Some(unavailable_diff(
                    observation.version.as_ref(),
                    "Document path is not a regular file; current file metadata is unavailable.",
                )),
            ));
        }
        let current_file_version = if observation
            .version
            .as_ref()
            .is_some_and(|version| version.kind.eq_ignore_ascii_case("file_version"))
        {
            self.files.file_version(&document_path).ok().flatten()
        } else {
            None
        };
        let version_diff = compare_file_version(
            observation.version.as_ref(),
            &metadata,
            current_file_version.as_deref(),
        );
        let app_id = self.app.adapter_id();
        let (app_available, app_state, app_identity, unavailable_reason) =
            match self.apps.probe(app_id) {
            Ok(info) if info.installed => {
                let Some(suite) = info.office_suite else {
                    self.remove_prepared(&item_id);
                    return Ok(unavailable_item_with_diff(
                        item_id,
                        observation,
                        self.app,
                        title,
                        "Unavailable: Office suite identity is unknown; nothing was opened or modified.",
                        Some(format!(
                            "Document: {document}; Application: suite unknown; Version: {}",
                            diff_state(&version_diff)
                        )),
                        version_diff,
                    ));
                };
                let Some(executable) = info.executable.clone() else {
                    self.remove_prepared(&item_id);
                    return Ok(unavailable_item_with_diff(
                        item_id,
                        observation,
                        self.app,
                        title,
                        "Unavailable: Office executable identity is unknown; nothing was opened or modified.",
                        Some(format!(
                            "Document: {document}; Application: {} without executable; Version: {}",
                            suite.display_name(),
                            diff_state(&version_diff)
                        )),
                        version_diff,
                    ));
                };
                if !executable_matches_suite(self.app, suite, &executable) {
                    self.remove_prepared(&item_id);
                    return Ok(unavailable_item_with_diff(
                        item_id,
                        observation,
                        self.app,
                        title,
                        "Unavailable: selected executable does not match the declared Office suite; nothing was opened or modified.",
                        Some(format!(
                            "Document: {document}; Application: {} but executable identity mismatched; Version: {}",
                            suite.display_name(),
                            diff_state(&version_diff)
                        )),
                        version_diff,
                    ));
                }
                match self.bind_identity(suite, &executable, &info.version) {
                    OfficeIdentityCheck::Bound | OfficeIdentityCheck::Matched => {}
                    OfficeIdentityCheck::SuiteChanged => {
                        self.remove_prepared(&item_id);
                        return Ok(unavailable_item_with_diff(
                            item_id,
                            observation,
                            self.app,
                            title,
                            "Unavailable: selected Office suite changed after preview; preview again in a fresh runtime. Nothing was opened or modified.",
                            Some(format!(
                                "Document: {document}; Application: suite changed; Version: {}",
                                diff_state(&version_diff)
                            )),
                            version_diff,
                        ));
                    }
                    OfficeIdentityCheck::ExecutableOrVersionChanged => {
                        self.remove_prepared(&item_id);
                        return Ok(unavailable_item_with_diff(
                            item_id,
                            observation,
                            self.app,
                            title,
                            "Unavailable: Office executable or version changed after preview; preview again in a fresh runtime. Nothing was opened or modified.",
                            Some(format!(
                                "Document: {document}; Application: executable or version changed; Version: {}",
                                diff_state(&version_diff)
                            )),
                            version_diff,
                        ));
                    }
                }
                (
                    true,
                    format!(
                        "{} {}",
                        application_name(suite, self.app),
                        info.version.as_deref().unwrap_or("(version unknown)")
                    ),
                    Some((executable, suite, info.version.clone())),
                    None,
                )
            }
            Ok(_) => (
                false,
                format!("{} (not installed)", self.app.display_name()),
                None,
                Some(format!(
                    "Unavailable: {} is not installed; nothing was opened or modified.",
                    self.app.display_name()
                )),
            ),
            Err(error) => (
                false,
                format!("{} (availability probe failed)", self.app.display_name()),
                None,
                Some(format!(
                    "Unavailable: {} availability could not be verified ({error}); nothing was opened or modified.",
                    self.app.display_name(),
                )),
            ),
        };
        if !app_available {
            self.remove_prepared(&item_id);
            let reason = unavailable_reason.expect("unavailable app has a reason");
            return Ok(unavailable_item_with_diff(
                item_id,
                observation,
                self.app,
                title,
                &reason,
                Some(format!(
                    "Document: {document}; Application: {app_state}; Version: {}",
                    diff_state(&version_diff)
                )),
                version_diff,
            ));
        }
        let (executable, suite, app_version) =
            app_identity.expect("available Office app has identity");
        let locate = self.restorer.support(self.app);
        let (prepared_position, position_state, reason) =
            match extract_position(restore, &observation.payload) {
                None => (
                    PreparedPosition::NotRecorded,
                    "not recorded; default position".to_owned(),
                    Some(format!(
                        "Degraded: no saved {} position was recorded; the document will open at the default position.",
                        self.app.position_label()
                    )),
                ),
                Some(raw) => match parse_office_position(self.app, &raw) {
                    Err(error) => {
                        let detail = format!(
                            "saved {} position metadata is invalid and will not be restored ({error})",
                            self.app.position_label()
                        );
                        (
                            PreparedPosition::Degraded(detail.clone()),
                            detail.clone(),
                            Some(format!("Degraded: {detail}.")),
                        )
                    }
                    Ok(position)
                        if matches!(
                            locate,
                            CapabilitySupport::Supported | CapabilitySupport::Partial
                        ) =>
                    {
                        let description = position.describe();
                        (
                            PreparedPosition::Attempt(position),
                            format!(
                                "{description} (locate {} will be attempted)",
                                support_short(locate)
                            ),
                            None,
                        )
                    }
                    Ok(position) => {
                        let detail = format!(
                            "saved {} position will not be restored because locate capability is {}; the document will open at the default position",
                            position.describe(),
                            support_short(locate)
                        );
                        (
                            PreparedPosition::Degraded(detail.clone()),
                            detail.clone(),
                            Some(format!("Degraded: {detail}.")),
                        )
                    }
                },
            };
        self.store_prepared(
            &item_id,
            PreparedOfficeAction {
                observation_id: observation.id.clone(),
                suite,
                executable,
                app_version,
                document: document_path.clone(),
                position: prepared_position.clone(),
            },
        );
        let version_state = diff_state(&version_diff);
        let application_label = application_name(suite, self.app);
        let locate_state = format!(
            "{} ({})",
            support_short(locate),
            locate_capability_note(locate)
        );
        let proposed_action = match &prepared_position {
            PreparedPosition::Attempt(position) => format!(
                "After confirmation, open the current version of {document} in {} and attempt to restore {}. Document content is never modified or overwritten.",
                application_label,
                position.describe()
            ),
            PreparedPosition::Degraded(_) | PreparedPosition::NotRecorded => format!(
                "After confirmation, open the current version of {document} in {} at the default position. Document content is never modified or overwritten.",
                application_label
            ),
        };
        Ok(RestorePlanItem {
            id: item_id,
            observation_id: observation.id.clone(),
            adapter_id: app_id.to_owned(),
            title,
            source_kind: SourceKind::Office,
            disposition: RestoreDisposition::Reopenable,
            reason,
            proposed_action,
            current_state: Some(format!(
                "Document: {document}; Application: {app_state}; Version: {version_state}; Position: {position_state}; Locate: {locate_state}"
            )),
            version_diff: Some(version_diff),
        })
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        let app_id = self.app.adapter_id();
        if item.adapter_id != app_id {
            return Ok(skipped_result(
                &item.id,
                "Item belongs to a different adapter; nothing was launched.",
            ));
        }
        let Some(action) = self.take_prepared(&item.id, &item.observation_id) else {
            return Ok(skipped_result(
                &item.id,
                "A matching confirmed preview is required; no Office document was opened.",
            ));
        };
        let current_identity = matches!(
            self.apps.probe(app_id),
            Ok(info)
                if info.installed
                    && info.office_suite == Some(action.suite)
                    && info.version == action.app_version
                    && info.executable.as_deref().is_some_and(|executable| {
                        same_executable(executable, &action.executable)
                            && executable_matches_suite(self.app, action.suite, executable)
                    })
        );
        if !current_identity {
            let result = skipped_result(
                &item.id,
                "Office suite, executable, or version identity changed or became unknown after preview; nothing was launched.",
            );
            self.store_outcome(item.id.clone(), result.clone());
            return Ok(result);
        }
        let application_label = match action
            .app_version
            .as_deref()
            .map(str::trim)
            .filter(|version| !version.is_empty())
        {
            Some(version) => format!(
                "{} version {version}",
                application_name(action.suite, self.app)
            ),
            None => format!(
                "{} (version unavailable)",
                application_name(action.suite, self.app)
            ),
        };
        let document_ready = matches!(
            self.files.metadata(&action.document),
            Ok(metadata) if metadata.exists && metadata.is_file
        );
        if !document_ready {
            let result = skipped_result(
                &item.id,
                "Document is no longer available or could not be verified; nothing was opened, modified or overwritten.",
            );
            self.store_outcome(item.id.clone(), result.clone());
            return Ok(result);
        }
        let handoff_allowed = matches!(&action.position, PreparedPosition::Attempt(_))
            && self.restorer.document_open_baseline(
                self.app,
                action.suite,
                &action.executable,
                action.app_version.as_deref(),
                &action.document,
            ) == OfficeDocumentOpenBaseline::KnownClosed;
        let request = LaunchRequest::new(action.executable.clone()).arg(action.document.clone());
        let result = match self.launcher.launch(&request) {
            Err(error) => RestoreItemResult {
                item_id: item.id.clone(),
                status: RestoreStatus::Failed,
                message: format!(
                    "Failed to open the current document in {}: {}",
                    application_label,
                    crate::safety::sanitize_error_detail(&error.to_string())
                ),
                verified: false,
            },
            Ok(outcome) => match &action.position {
                PreparedPosition::Attempt(position) => {
                    let description = position.describe();
                    let restore_request = OfficePositionRequest {
                        app: self.app,
                        suite: action.suite,
                        executable: action.executable.clone(),
                        application_version: action.app_version.clone(),
                        document: action.document.clone(),
                        position: position.clone(),
                        process_id: outcome.pid,
                        process_creation_time_100ns: outcome.process_creation_time_100ns,
                        handoff_allowed,
                    };
                    match self.restorer.restore_position(&restore_request) {
                        Ok(position_outcome) if position_outcome.verified => RestoreItemResult {
                            item_id: item.id.clone(),
                            status: RestoreStatus::Succeeded,
                            message: format!(
                                "Opened the current document in {} and restored {}; location verified.",
                                application_label,
                                description
                            ),
                            verified: true,
                        },
                        Ok(position_outcome) => {
                            let readback_status = position_readback_status(
                                position_outcome.detail.as_deref(),
                            )
                            .map(|detail| format!(" (readback status: {detail})"))
                            .unwrap_or_default();
                            RestoreItemResult {
                                item_id: item.id.clone(),
                                status: RestoreStatus::Succeeded,
                                message: format!(
                                    "Opened the current document in {} and requested {}; location was not independently verified{}.",
                                    application_label, description, readback_status
                                ),
                                verified: false,
                            }
                        }
                        Err(error) => RestoreItemResult {
                            item_id: item.id.clone(),
                            status: RestoreStatus::Failed,
                            message: format!(
                                "Partial restore: opened the current document in {}, but restoring {} failed: {}; location was not verified.",
                                application_label,
                                description,
                                crate::safety::sanitize_error_detail(&error.to_string())
                            ),
                            verified: false,
                        },
                    }
                }
                PreparedPosition::Degraded(detail) => RestoreItemResult {
                    item_id: item.id.clone(),
                    status: if outcome.pid.is_some() {
                        RestoreStatus::Succeeded
                    } else {
                        RestoreStatus::Unknown
                    },
                    message: format!(
                        "Opened the current document in {}; position was not restored: {} (degraded; location not verified).",
                        application_label,
                        detail
                    ),
                    verified: false,
                },
                PreparedPosition::NotRecorded => RestoreItemResult {
                    item_id: item.id.clone(),
                    status: if outcome.pid.is_some() {
                        RestoreStatus::Succeeded
                    } else {
                        RestoreStatus::Unknown
                    },
                    message: format!(
                        "Opened the current document in {} at the default position; no saved position was available (location not verified).",
                        application_label
                    ),
                    verified: false,
                },
            },
        };
        self.store_outcome(item.id.clone(), result.clone());
        Ok(result)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        let outcome = self
            .outcomes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&item.id)
            .cloned();
        Ok(outcome.unwrap_or_else(|| RestoreItemResult {
            item_id: item.id.clone(),
            status: RestoreStatus::Unknown,
            message: "No executed result is available to verify.".to_owned(),
            verified: false,
        }))
    }

    fn remove_prepared(&self, item_id: &str) -> Option<PreparedOfficeAction> {
        self.prepared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(item_id)
    }

    fn take_prepared(&self, item_id: &str, observation_id: &str) -> Option<PreparedOfficeAction> {
        let mut prepared = self
            .prepared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if prepared.contains_key(item_id) {
            return prepared.remove(item_id);
        }
        let key = prepared
            .iter()
            .find(|(_, action)| action.observation_id == observation_id)
            .map(|(key, _)| key.clone())?;
        prepared.remove(&key)
    }

    fn store_prepared(&self, item_id: &str, action: PreparedOfficeAction) {
        let mut prepared = self
            .prepared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if prepared.len() >= 512 && !prepared.contains_key(item_id) {
            if let Some(oldest) = prepared.keys().next().cloned() {
                prepared.remove(&oldest);
            }
        }
        prepared.insert(item_id.to_owned(), action);
    }

    fn store_outcome(&self, item_id: String, result: RestoreItemResult) {
        self.outcomes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(item_id, result);
    }
}

fn extract_document(
    observation: &Observation,
    restore: &thendock_core::RestoreTarget,
) -> Option<String> {
    if !restore.value.trim().is_empty() {
        return Some(restore.value.clone());
    }
    for source in [&restore.metadata, &observation.payload] {
        if let Some(object) = source.as_object() {
            for key in ["document_path", "path", "file"] {
                if let Some(path) = object.get(key).and_then(Value::as_str) {
                    if !path.trim().is_empty() {
                        return Some(path.to_owned());
                    }
                }
            }
        }
    }
    None
}

fn extract_position(restore: &thendock_core::RestoreTarget, payload: &Value) -> Option<Value> {
    if let Some(position) = restore.position.as_ref().filter(|value| !value.is_null()) {
        return Some(position_candidate(position).unwrap_or_else(|| position.clone()));
    }
    for source in [&restore.metadata, payload] {
        if let Some(value) = position_candidate(source) {
            return Some(value);
        }
    }
    None
}

fn position_candidate(value: &Value) -> Option<Value> {
    if value.is_number() {
        return Some(value.clone());
    }
    let object = value.as_object()?;
    for key in ["position", "reading_position", "readingPosition"] {
        if let Some(candidate) = object.get(key) {
            if !candidate.is_null() {
                return Some(candidate.clone());
            }
        }
    }
    let has_position_key = [
        "page",
        "page_number",
        "paragraph",
        "offset",
        "scroll_percent",
        "sheet",
        "worksheet",
        "cell",
        "address",
        "slide",
        "slide_number",
    ]
    .iter()
    .any(|key| object.contains_key(*key));
    if has_position_key {
        Some(value.clone())
    } else {
        None
    }
}

fn position_readback_status(detail: Option<&str>) -> Option<&str> {
    let detail = detail?.trim();
    (!detail.is_empty()
        && detail.len() <= 80
        && detail
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
    .then_some(detail)
}

pub struct WordAdapter {
    inner: OfficeAdapter,
}

impl WordAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemFileProbe),
            Arc::new(SystemAppProbe),
            Arc::new(SystemOfficePositionRestorer::new()),
        )
    }

    pub fn system_with_suite_preference(
        preference: Arc<dyn Fn() -> OfficeSuiteSelection + Send + Sync>,
    ) -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemFileProbe),
            Arc::new(DynamicOfficeSuiteAppProbe::new(preference)),
            Arc::new(SystemOfficePositionRestorer::new()),
        )
    }

    pub fn new(
        launcher: Arc<dyn ProcessLauncher>,
        files: Arc<dyn FileProbe>,
        apps: Arc<dyn AppProbe>,
        restorer: Arc<dyn OfficePositionRestorer>,
    ) -> Self {
        Self {
            inner: OfficeAdapter::new(OfficeApp::Word, launcher, files, apps, restorer),
        }
    }
}

impl RestoreAdapter for WordAdapter {
    fn adapter_id(&self) -> &str {
        self.inner.app.adapter_id()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        self.inner.can_handle(observation)
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.inner.preview(observation)
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.execute(item)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.verify(item)
    }
}

pub struct ExcelAdapter {
    inner: OfficeAdapter,
}

impl ExcelAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemFileProbe),
            Arc::new(SystemAppProbe),
            Arc::new(SystemOfficePositionRestorer::new()),
        )
    }

    pub fn system_with_suite_preference(
        preference: Arc<dyn Fn() -> OfficeSuiteSelection + Send + Sync>,
    ) -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemFileProbe),
            Arc::new(DynamicOfficeSuiteAppProbe::new(preference)),
            Arc::new(SystemOfficePositionRestorer::new()),
        )
    }

    pub fn new(
        launcher: Arc<dyn ProcessLauncher>,
        files: Arc<dyn FileProbe>,
        apps: Arc<dyn AppProbe>,
        restorer: Arc<dyn OfficePositionRestorer>,
    ) -> Self {
        Self {
            inner: OfficeAdapter::new(OfficeApp::Excel, launcher, files, apps, restorer),
        }
    }
}

impl RestoreAdapter for ExcelAdapter {
    fn adapter_id(&self) -> &str {
        self.inner.app.adapter_id()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        self.inner.can_handle(observation)
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.inner.preview(observation)
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.execute(item)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.verify(item)
    }
}

pub struct PowerPointAdapter {
    inner: OfficeAdapter,
}

impl PowerPointAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemFileProbe),
            Arc::new(SystemAppProbe),
            Arc::new(SystemOfficePositionRestorer::new()),
        )
    }

    pub fn system_with_suite_preference(
        preference: Arc<dyn Fn() -> OfficeSuiteSelection + Send + Sync>,
    ) -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemFileProbe),
            Arc::new(DynamicOfficeSuiteAppProbe::new(preference)),
            Arc::new(SystemOfficePositionRestorer::new()),
        )
    }

    pub fn new(
        launcher: Arc<dyn ProcessLauncher>,
        files: Arc<dyn FileProbe>,
        apps: Arc<dyn AppProbe>,
        restorer: Arc<dyn OfficePositionRestorer>,
    ) -> Self {
        Self {
            inner: OfficeAdapter::new(OfficeApp::PowerPoint, launcher, files, apps, restorer),
        }
    }
}

impl RestoreAdapter for PowerPointAdapter {
    fn adapter_id(&self) -> &str {
        self.inner.app.adapter_id()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        self.inner.can_handle(observation)
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.inner.preview(observation)
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.execute(item)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.verify(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_readback_status_accepts_only_fixed_safe_tokens() {
        assert_eq!(
            position_readback_status(Some("word_combined_position_unverified")),
            Some("word_combined_position_unverified")
        );
        assert_eq!(
            position_readback_status(Some("ambiguous_open_target")),
            Some("ambiguous_open_target")
        );
        assert_eq!(
            position_readback_status(Some("application_version_unverified")),
            Some("application_version_unverified")
        );
        assert_eq!(position_readback_status(Some(" C:/private/path ")), None);
        assert_eq!(position_readback_status(Some("two words")), None);
        assert_eq!(position_readback_status(None), None);
    }

    #[test]
    fn system_adapters_use_the_platform_office_position_restorer() {
        let expected = SystemOfficePositionRestorer::new();
        for (app, actual) in [
            (
                OfficeApp::Word,
                WordAdapter::system()
                    .inner
                    .restorer
                    .support(OfficeApp::Word),
            ),
            (
                OfficeApp::Excel,
                ExcelAdapter::system()
                    .inner
                    .restorer
                    .support(OfficeApp::Excel),
            ),
            (
                OfficeApp::PowerPoint,
                PowerPointAdapter::system()
                    .inner
                    .restorer
                    .support(OfficeApp::PowerPoint),
            ),
        ] {
            assert_eq!(actual, expected.support(app));
        }
    }
}

#[cfg(test)]
mod activity_restore_tests {
    use super::*;
    use chrono::Utc;
    use thendock_core::{Capabilities, RestoreTarget, SourceRef};

    #[test]
    fn office_adapter_accepts_activity_observations_with_office_target() {
        let now = Utc::now();
        let obs = Observation {
            id: "act-office-1".into(),
            device_id: "device-synthetic".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "window:exe:c:/wps/et.exe".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("sheet.xlsx".into()),
            app: Some("et".into()),
            project: None,
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: Some(RestoreTarget {
                kind: "office_document".into(),
                value: r"C:\docs\sheet.xlsx".into(),
                app: Some("excel".into()),
                ..RestoreTarget::default()
            }),
            payload: serde_json::json!({}),
        };
        assert!(ExcelAdapter::system().can_handle(&obs));
        let mut no_restore = obs.clone();
        no_restore.restore = None;
        assert!(!ExcelAdapter::system().can_handle(&no_restore));
    }
}
