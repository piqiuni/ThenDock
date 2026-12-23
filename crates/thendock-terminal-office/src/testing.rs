use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use thendock_core::CapabilitySupport;

use crate::launcher::{LaunchError, LaunchOutcome, LaunchRequest, ProcessLauncher};
use crate::office::OfficeApp;
use crate::probe::{AppInfo, AppProbe, FileMetadata, FileProbe, OfficeSuite, ProbeError};
use crate::restorer::{
    OfficeDocumentOpenBaseline, OfficePositionRequest, OfficePositionRestorer,
    PositionRestoreError, PositionRestoreOutcome,
};

#[derive(Debug)]
pub struct FakeProcessLauncher {
    launches: Mutex<Vec<LaunchRequest>>,
    failures: Mutex<HashMap<String, String>>,
    next_pid: AtomicU32,
}

impl Default for FakeProcessLauncher {
    fn default() -> Self {
        Self {
            launches: Mutex::new(Vec::new()),
            failures: Mutex::new(HashMap::new()),
            next_pid: AtomicU32::new(4_000),
        }
    }
}

impl FakeProcessLauncher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fail_program(&self, program: impl AsRef<Path>, message: impl Into<String>) {
        let key = program
            .as_ref()
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        self.failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, message.into());
    }

    pub fn requests(&self) -> Vec<LaunchRequest> {
        self.launches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn call_count(&self) -> usize {
        self.launches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn clear(&self) {
        self.launches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

impl ProcessLauncher for FakeProcessLauncher {
    fn launch(&self, request: &LaunchRequest) -> Result<LaunchOutcome, LaunchError> {
        self.launches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(request.clone());
        let programs = request.program.to_string_lossy().to_ascii_lowercase();
        let file_name = request
            .program
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let failures = self
            .failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(message) = failures.get(&file_name).or_else(|| failures.get(&programs)) {
            return Err(LaunchError::Rejected(message.clone()));
        }
        let pid = self.next_pid.fetch_add(1, Ordering::Relaxed);
        Ok(LaunchOutcome {
            pid: Some(pid),
            process_creation_time_100ns: Some(1_700_000_000_000_000_000_u64 + u64::from(pid)),
        })
    }
}

#[derive(Debug, Default)]
pub struct FakeFileProbe {
    entries: Mutex<BTreeMap<PathBuf, FileMetadata>>,
    failures: Mutex<HashMap<PathBuf, String>>,
}

impl FakeFileProbe {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, path: impl Into<PathBuf>, metadata: FileMetadata) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(path.into(), metadata);
    }

    pub fn insert_file(&self, path: impl Into<PathBuf>, size: u64, modified_ms: Option<i64>) {
        self.insert(path, FileMetadata::file(size, modified_ms));
    }

    pub fn insert_dir(&self, path: impl Into<PathBuf>, modified_ms: Option<i64>) {
        self.insert(path, FileMetadata::directory(modified_ms));
    }

    pub fn fail(&self, path: impl Into<PathBuf>, message: impl Into<String>) {
        self.failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(path.into(), message.into());
    }
}

impl FileProbe for FakeFileProbe {
    fn metadata(&self, path: &Path) -> Result<FileMetadata, ProbeError> {
        if let Some(message) = self
            .failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path)
        {
            return Err(ProbeError::new(message.clone()));
        }
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path)
            .cloned()
            .unwrap_or_else(FileMetadata::missing))
    }
}

#[derive(Debug, Default)]
pub struct FakeAppProbe {
    entries: Mutex<HashMap<String, AppInfo>>,
    failures: Mutex<HashMap<String, String>>,
}

impl FakeAppProbe {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, app_id: impl Into<String>, info: AppInfo) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(normalize_key(&app_id.into()), info);
    }

    pub fn insert_installed(
        &self,
        app_id: impl Into<String>,
        executable: impl Into<PathBuf>,
        version: Option<&str>,
    ) {
        let app_id = app_id.into();
        let executable = executable.into();
        let info = match office_suite_from_executable(&executable) {
            Some(suite) => AppInfo::installed_in_suite(
                executable,
                version.map(str::to_owned),
                version.map(|_| "fake_probe".to_owned()),
                suite,
            ),
            None => AppInfo::installed(
                executable,
                version.map(str::to_owned),
                version.map(|_| "fake_probe".to_owned()),
            ),
        };
        self.insert(app_id, info);
    }

    pub fn insert_installed_in_suite(
        &self,
        app_id: impl Into<String>,
        executable: impl Into<PathBuf>,
        version: Option<&str>,
        suite: OfficeSuite,
    ) {
        self.insert(
            app_id,
            AppInfo::installed_in_suite(
                executable,
                version.map(str::to_owned),
                version.map(|_| "fake_probe".to_owned()),
                suite,
            ),
        );
    }

    pub fn fail(&self, app_id: impl Into<String>, message: impl Into<String>) {
        self.failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(normalize_key(&app_id.into()), message.into());
    }
}

impl AppProbe for FakeAppProbe {
    fn probe(&self, app_id: &str) -> Result<AppInfo, ProbeError> {
        let key = normalize_key(app_id);
        if let Some(message) = self
            .failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
        {
            return Err(ProbeError::new(message.clone()));
        }
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
            .unwrap_or_else(AppInfo::missing))
    }
}

fn normalize_key(key: &str) -> String {
    let lowered = key.trim().to_ascii_lowercase();
    lowered.strip_suffix(".exe").unwrap_or(&lowered).to_owned()
}

fn office_suite_from_executable(path: &Path) -> Option<OfficeSuite> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())?
        .to_ascii_lowercase();
    match name.as_str() {
        "winword.exe" | "winword" | "excel.exe" | "excel" | "powerpnt.exe" | "powerpnt" => {
            Some(OfficeSuite::Microsoft)
        }
        "wps.exe" | "wps" | "et.exe" | "et" | "wpp.exe" | "wpp" => Some(OfficeSuite::Wps),
        _ => None,
    }
}

#[derive(Debug, Default)]
pub struct FakeOfficePositionRestorer {
    supports: Mutex<HashMap<OfficeApp, CapabilitySupport>>,
    outcomes: Mutex<HashMap<OfficeApp, Result<PositionRestoreOutcome, PositionRestoreError>>>,
    requests: Mutex<Vec<OfficePositionRequest>>,
    baseline: Mutex<Option<OfficeDocumentOpenBaseline>>,
}

impl FakeOfficePositionRestorer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_support(&self, app: OfficeApp, support: CapabilitySupport) {
        self.supports
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(app, support);
    }

    pub fn set_success(&self, app: OfficeApp, verified: bool) {
        self.set_outcome(app, verified, None);
    }

    pub fn set_outcome(&self, app: OfficeApp, verified: bool, detail: Option<&str>) {
        self.outcomes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                app,
                Ok(PositionRestoreOutcome {
                    verified,
                    detail: detail.map(str::to_owned),
                }),
            );
    }

    pub fn set_failure(&self, app: OfficeApp, message: impl Into<String>) {
        self.outcomes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(app, Err(PositionRestoreError::Failed(message.into())));
    }

    pub fn set_document_open_baseline(&self, baseline: OfficeDocumentOpenBaseline) {
        *self
            .baseline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(baseline);
    }

    pub fn requests(&self) -> Vec<OfficePositionRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl OfficePositionRestorer for FakeOfficePositionRestorer {
    fn support(&self, app: OfficeApp) -> CapabilitySupport {
        self.supports
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&app)
            .copied()
            .unwrap_or(CapabilitySupport::Unsupported)
    }

    fn document_open_baseline(
        &self,
        _app: OfficeApp,
        _suite: OfficeSuite,
        _executable: &Path,
        _application_version: Option<&str>,
        _document: &Path,
    ) -> OfficeDocumentOpenBaseline {
        self.baseline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .unwrap_or(OfficeDocumentOpenBaseline::Unknown)
    }

    fn restore_position(
        &self,
        request: &OfficePositionRequest,
    ) -> Result<PositionRestoreOutcome, PositionRestoreError> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(request.clone());
        if let Some(outcome) = self
            .outcomes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&request.app)
        {
            return outcome.clone();
        }
        match self.support(request.app) {
            CapabilitySupport::Supported | CapabilitySupport::Partial => {
                Ok(PositionRestoreOutcome {
                    verified: true,
                    detail: None,
                })
            }
            _ => Err(PositionRestoreError::Unsupported(
                request.app.display_name().to_owned(),
            )),
        }
    }
}
