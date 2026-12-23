use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::sync::Arc;

use thendock_core::CapabilitySupport;
use thiserror::Error;

use crate::office::{executable_matches_suite, OfficeApp};
use crate::positions::OfficePosition;
use crate::probe::OfficeSuite;

#[derive(Debug, Clone, PartialEq)]
pub struct OfficePositionRequest {
    pub app: OfficeApp,
    pub suite: OfficeSuite,
    pub executable: PathBuf,
    pub application_version: Option<String>,
    pub document: PathBuf,
    pub position: OfficePosition,
    pub process_id: Option<u32>,
    pub process_creation_time_100ns: Option<u64>,
    pub handoff_allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionRestoreOutcome {
    pub verified: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Error)]
pub enum PositionRestoreError {
    #[error("position restore is unsupported for {0}")]
    Unsupported(String),
    #[error("position restore failed: {0}")]
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfficeDocumentOpenBaseline {
    KnownClosed,
    KnownOpenOrAmbiguous,
    Unknown,
}

/// Optional Office automation boundary. Real COM/UI Automation support can be
/// injected without changing the restore adapters.
pub trait OfficePositionRestorer: Send + Sync {
    fn support(&self, app: OfficeApp) -> CapabilitySupport;
    fn document_open_baseline(
        &self,
        _app: OfficeApp,
        _suite: OfficeSuite,
        _executable: &Path,
        _application_version: Option<&str>,
        _document: &Path,
    ) -> OfficeDocumentOpenBaseline {
        OfficeDocumentOpenBaseline::Unknown
    }
    fn restore_position(
        &self,
        request: &OfficePositionRequest,
    ) -> Result<PositionRestoreOutcome, PositionRestoreError>;
}

/// Explicit degraded implementation for callers that choose not to enable
/// Office position automation.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoOfficePositionRestorer;

impl OfficePositionRestorer for NoOfficePositionRestorer {
    fn support(&self, _app: OfficeApp) -> CapabilitySupport {
        CapabilitySupport::Unsupported
    }

    fn restore_position(
        &self,
        request: &OfficePositionRequest,
    ) -> Result<PositionRestoreOutcome, PositionRestoreError> {
        Err(PositionRestoreError::Unsupported(
            request.app.display_name().to_owned(),
        ))
    }
}

/// Production Microsoft Office/WPS position adapter. On Windows it uses a
/// fixed, non-interactive PowerShell COM helper with suite-specific ProgIDs.
/// It verifies the attached application directory against the selected
/// executable, attaches to the already open document, changes only its
/// view/selection and reports whether the requested location could be read
/// back. It never creates another suite/application, opens a document, edits
/// contents or runs commands from historical data.
pub struct SystemOfficePositionRestorer {
    #[cfg(windows)]
    host: Arc<dyn OfficeAutomationHost>,
}

impl Default for SystemOfficePositionRestorer {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemOfficePositionRestorer {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            Self {
                host: Arc::new(WindowsPowerShellOfficeAutomation),
            }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }

    #[cfg(all(test, windows))]
    fn with_host(host: Arc<dyn OfficeAutomationHost>) -> Self {
        Self { host }
    }
}

impl OfficePositionRestorer for SystemOfficePositionRestorer {
    fn support(&self, _app: OfficeApp) -> CapabilitySupport {
        #[cfg(windows)]
        {
            if windows_powershell_path().is_some() {
                CapabilitySupport::Partial
            } else {
                CapabilitySupport::Unsupported
            }
        }
        #[cfg(not(windows))]
        {
            CapabilitySupport::Unsupported
        }
    }

    fn document_open_baseline(
        &self,
        app: OfficeApp,
        suite: OfficeSuite,
        executable: &Path,
        application_version: Option<&str>,
        document: &Path,
    ) -> OfficeDocumentOpenBaseline {
        #[cfg(windows)]
        {
            if !executable_matches_suite(app, suite, executable)
                || !executable.is_absolute()
                || !document.is_absolute()
                || (suite == OfficeSuite::Wps
                    && application_version
                        .map(str::trim)
                        .unwrap_or_default()
                        .is_empty())
            {
                return OfficeDocumentOpenBaseline::Unknown;
            }
            self.host
                .document_open_baseline(app, suite, executable, application_version, document)
        }
        #[cfg(not(windows))]
        {
            let _ = (app, suite, executable, application_version, document);
            OfficeDocumentOpenBaseline::Unknown
        }
    }

    fn restore_position(
        &self,
        request: &OfficePositionRequest,
    ) -> Result<PositionRestoreOutcome, PositionRestoreError> {
        #[cfg(windows)]
        {
            if !position_matches_app(&request.position, request.app) {
                return Err(PositionRestoreError::Failed(
                    "position does not match the Office application".into(),
                ));
            }
            if !executable_matches_suite(request.app, request.suite, &request.executable) {
                return Err(PositionRestoreError::Failed(
                    "executable does not match the selected Office suite".into(),
                ));
            }
            if !request.executable.is_absolute() {
                return Err(PositionRestoreError::Failed(
                    "Office position restore requires an absolute executable path".into(),
                ));
            }
            if !request.document.is_absolute() {
                return Err(PositionRestoreError::Failed(
                    "Office position restore requires an absolute document path".into(),
                ));
            }
            if request.suite == OfficeSuite::Wps
                && request
                    .application_version
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default()
                    .is_empty()
            {
                return Err(PositionRestoreError::Failed(
                    "WPS position readback requires the observed executable version".into(),
                ));
            }
            let Some(process_id) = request.process_id else {
                return Err(PositionRestoreError::Failed(
                    "Office position restore requires the launched process id".into(),
                ));
            };
            if process_id == 0 {
                return Err(PositionRestoreError::Failed(
                    "Office position restore requires a nonzero launched process id".into(),
                ));
            }
            let Some(creation_time) = request.process_creation_time_100ns else {
                return Err(PositionRestoreError::Failed(
                    "Office position restore requires the launched process creation time".into(),
                ));
            };
            if creation_time == 0 {
                return Err(PositionRestoreError::Failed(
                    "Office position restore requires a nonzero process creation time".into(),
                ));
            }
            self.host.run(request)
        }
        #[cfg(not(windows))]
        {
            let _ = request;
            Err(PositionRestoreError::Unsupported(
                request.app.display_name().to_owned(),
            ))
        }
    }
}

fn position_matches_app(position: &OfficePosition, app: OfficeApp) -> bool {
    matches!(
        (position, app),
        (OfficePosition::Word(_), OfficeApp::Word)
            | (OfficePosition::Excel { .. }, OfficeApp::Excel)
            | (OfficePosition::PowerPoint { .. }, OfficeApp::PowerPoint)
    )
}

#[cfg(windows)]
const AUTOMATION_APP_ENV: &str = "THENDOCK_OFFICE_RESTORE_APP";
#[cfg(windows)]
const AUTOMATION_SUITE_ENV: &str = "THENDOCK_OFFICE_RESTORE_SUITE";
#[cfg(windows)]
const AUTOMATION_EXECUTABLE_ENV: &str = "THENDOCK_OFFICE_RESTORE_EXECUTABLE";
#[cfg(windows)]
const AUTOMATION_DOCUMENT_ENV: &str = "THENDOCK_OFFICE_RESTORE_DOCUMENT";
#[cfg(windows)]
const AUTOMATION_POSITION_ENV: &str = "THENDOCK_OFFICE_RESTORE_POSITION";
#[cfg(windows)]
const AUTOMATION_PROCESS_ID_ENV: &str = "THENDOCK_OFFICE_RESTORE_PROCESS_ID";
#[cfg(windows)]
const AUTOMATION_VERSION_ENV: &str = "THENDOCK_OFFICE_RESTORE_VERSION";
#[cfg(windows)]
const AUTOMATION_PROCESS_CREATION_ENV: &str = "THENDOCK_OFFICE_RESTORE_PROCESS_CREATION_TIME";
#[cfg(windows)]
const AUTOMATION_HANDOFF_ENV: &str = "THENDOCK_OFFICE_RESTORE_HANDOFF_ALLOWED";
#[cfg(windows)]
const BASELINE_APP_ENV: &str = "THENDOCK_OFFICE_BASELINE_APP";
#[cfg(windows)]
const BASELINE_SUITE_ENV: &str = "THENDOCK_OFFICE_BASELINE_SUITE";
#[cfg(windows)]
const BASELINE_EXECUTABLE_ENV: &str = "THENDOCK_OFFICE_BASELINE_EXECUTABLE";
#[cfg(windows)]
const BASELINE_DOCUMENT_ENV: &str = "THENDOCK_OFFICE_BASELINE_DOCUMENT";
#[cfg(windows)]
const BASELINE_VERSION_ENV: &str = "THENDOCK_OFFICE_BASELINE_VERSION";

#[cfg(windows)]
const OFFICE_AUTOMATION_SCRIPT: &str = concat!(
    include_str!("office_position_helper.ps1"),
    "\nInvoke-OfficePositionRestore\n"
);
#[cfg(windows)]
const OFFICE_BASELINE_SCRIPT: &str = concat!(
    include_str!("office_position_helper.ps1"),
    "\nInvoke-OfficePositionBaseline\n"
);

#[cfg(windows)]
trait OfficeAutomationHost: Send + Sync {
    fn run(
        &self,
        request: &OfficePositionRequest,
    ) -> Result<PositionRestoreOutcome, PositionRestoreError>;

    fn document_open_baseline(
        &self,
        _app: OfficeApp,
        _suite: OfficeSuite,
        _executable: &Path,
        _application_version: Option<&str>,
        _document: &Path,
    ) -> OfficeDocumentOpenBaseline {
        OfficeDocumentOpenBaseline::Unknown
    }
}

#[cfg(windows)]
struct WindowsPowerShellOfficeAutomation;

#[cfg(windows)]
impl OfficeAutomationHost for WindowsPowerShellOfficeAutomation {
    fn run(
        &self,
        request: &OfficePositionRequest,
    ) -> Result<PositionRestoreOutcome, PositionRestoreError> {
        let position = serde_json::to_string(&request.position.to_json())
            .map_err(|_| PositionRestoreError::Failed("position could not be encoded".into()))?;
        let reply = run_office_helper(
            OFFICE_AUTOMATION_SCRIPT,
            std::time::Duration::from_secs(30),
            |command| {
                command
                    .env(AUTOMATION_APP_ENV, request.app.adapter_id())
                    .env(AUTOMATION_SUITE_ENV, request.suite.as_str())
                    .env(AUTOMATION_EXECUTABLE_ENV, &request.executable)
                    .env(
                        AUTOMATION_VERSION_ENV,
                        request.application_version.as_deref().unwrap_or_default(),
                    )
                    .env(AUTOMATION_DOCUMENT_ENV, &request.document)
                    .env(AUTOMATION_POSITION_ENV, position)
                    .env(
                        AUTOMATION_PROCESS_ID_ENV,
                        request.process_id.unwrap_or_default().to_string(),
                    )
                    .env(
                        AUTOMATION_PROCESS_CREATION_ENV,
                        request
                            .process_creation_time_100ns
                            .unwrap_or_default()
                            .to_string(),
                    )
                    .env(
                        AUTOMATION_HANDOFF_ENV,
                        if request.handoff_allowed { "1" } else { "0" },
                    );
            },
        )?;
        let verified = reply
            .get("verified")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| {
                PositionRestoreError::Failed("Office automation response was invalid".into())
            })?;
        let detail = reply
            .get("detail")
            .and_then(serde_json::Value::as_str)
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 80
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            })
            .map(str::to_owned);
        Ok(PositionRestoreOutcome { verified, detail })
    }

    fn document_open_baseline(
        &self,
        app: OfficeApp,
        suite: OfficeSuite,
        executable: &Path,
        application_version: Option<&str>,
        document: &Path,
    ) -> OfficeDocumentOpenBaseline {
        let Ok(reply) = run_office_helper(
            OFFICE_BASELINE_SCRIPT,
            std::time::Duration::from_secs(8),
            |command| {
                command
                    .env(BASELINE_APP_ENV, app.adapter_id())
                    .env(BASELINE_SUITE_ENV, suite.as_str())
                    .env(BASELINE_EXECUTABLE_ENV, executable)
                    .env(
                        BASELINE_VERSION_ENV,
                        application_version.unwrap_or_default(),
                    )
                    .env(BASELINE_DOCUMENT_ENV, document);
            },
        ) else {
            return OfficeDocumentOpenBaseline::Unknown;
        };
        match reply.get("status").and_then(serde_json::Value::as_str) {
            Some("known_closed") => OfficeDocumentOpenBaseline::KnownClosed,
            Some("known_open_or_ambiguous") => OfficeDocumentOpenBaseline::KnownOpenOrAmbiguous,
            _ => OfficeDocumentOpenBaseline::Unknown,
        }
    }
}

#[cfg(windows)]
fn run_office_helper(
    script: &str,
    helper_timeout: std::time::Duration,
    configure: impl FnOnce(&mut std::process::Command),
) -> Result<serde_json::Value, PositionRestoreError> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let powershell = windows_powershell_path()
        .ok_or_else(|| PositionRestoreError::Failed("Windows PowerShell is unavailable".into()))?;
    let mut command = Command::new(powershell);
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-STA",
        "-Command",
        script,
    ]);
    configure(&mut command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|_| {
            PositionRestoreError::Failed("Office automation helper could not start".into())
        })?;

    let deadline = Instant::now() + helper_timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PositionRestoreError::Failed(
                    "Office automation helper timed out".into(),
                ));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PositionRestoreError::Failed(
                    "Office automation helper could not be monitored".into(),
                ));
            }
        }
    };
    if !status.success() {
        return Err(PositionRestoreError::Failed(
            "Office automation helper failed".into(),
        ));
    }
    let mut output = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout
            .read_to_end(&mut output)
            .map_err(|_| PositionRestoreError::Failed("Office automation output failed".into()))?;
    }
    serde_json::from_slice(&output)
        .map_err(|_| PositionRestoreError::Failed("Office automation response was invalid".into()))
}

#[cfg(windows)]
fn windows_powershell_path() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut buffer = vec![0_u16; 1024];
    let length = unsafe {
        GetSystemDirectoryW(
            buffer.as_mut_ptr(),
            u32::try_from(buffer.len()).expect("system directory buffer fits in u32"),
        )
    };
    if length == 0 || usize::try_from(length).ok()? >= buffer.len() {
        return None;
    }
    buffer.truncate(usize::try_from(length).ok()?);
    let system_directory = PathBuf::from(OsString::from_wide(&buffer));
    let candidate = system_directory
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    candidate.is_file().then_some(candidate)
}

#[cfg(test)]
mod system_restorer_tests {
    use super::*;
    use crate::WordReadingPosition;

    #[test]
    fn rejects_mismatched_application_and_relative_document_before_hosting() {
        let restorer = SystemOfficePositionRestorer::new();
        let mismatch = OfficePositionRequest {
            app: OfficeApp::Word,
            suite: OfficeSuite::Microsoft,
            executable: PathBuf::from(r"C:\Synthetic\WINWORD.EXE"),
            application_version: Some("16.0.0".into()),
            document: PathBuf::from(r"C:\Synthetic\document.docx"),
            position: OfficePosition::PowerPoint { slide: 1 },
            process_id: Some(101),
            process_creation_time_100ns: Some(1_700_000_000_000_000_101),
            handoff_allowed: false,
        };
        assert!(matches!(
            restorer.restore_position(&mismatch),
            Err(PositionRestoreError::Failed(message))
                if message.contains("does not match")
        ));

        let relative = OfficePositionRequest {
            app: OfficeApp::Excel,
            suite: OfficeSuite::Microsoft,
            executable: PathBuf::from(r"C:\Synthetic\EXCEL.EXE"),
            application_version: Some("16.0.0".into()),
            document: PathBuf::from("relative.xlsx"),
            position: OfficePosition::Excel {
                sheet: "Sheet1".to_owned(),
                cell: "A1".to_owned(),
            },
            process_id: Some(102),
            process_creation_time_100ns: Some(1_700_000_000_000_000_102),
            handoff_allowed: false,
        };
        #[cfg(windows)]
        assert!(matches!(
            restorer.restore_position(&relative),
            Err(PositionRestoreError::Failed(message))
                if message.contains("absolute document path")
        ));
        #[cfg(not(windows))]
        assert!(matches!(
            restorer.restore_position(&relative),
            Err(PositionRestoreError::Unsupported(_))
        ));

        let wrong_suite = OfficePositionRequest {
            app: OfficeApp::Word,
            suite: OfficeSuite::Wps,
            executable: PathBuf::from(r"C:\Synthetic\WINWORD.EXE"),
            application_version: Some("12.1.0.30323".into()),
            document: PathBuf::from(r"C:\Synthetic\document.docx"),
            position: OfficePosition::Word(WordReadingPosition::page(1)),
            process_id: Some(103),
            process_creation_time_100ns: Some(1_700_000_000_000_000_103),
            handoff_allowed: false,
        };
        #[cfg(windows)]
        assert!(matches!(
            restorer.restore_position(&wrong_suite),
            Err(PositionRestoreError::Failed(message))
                if message.contains("selected Office suite")
        ));
    }

    #[cfg(windows)]
    #[test]
    fn fixed_script_reads_data_only_from_environment_and_never_creates_office() {
        assert!(
            OFFICE_AUTOMATION_SCRIPT.contains("[Runtime.InteropServices.Marshal]::GetActiveObject")
        );
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("$env:THENDOCK_OFFICE_RESTORE_APP"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("$env:THENDOCK_OFFICE_RESTORE_SUITE"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("$env:THENDOCK_OFFICE_RESTORE_EXECUTABLE"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("$env:THENDOCK_OFFICE_RESTORE_DOCUMENT"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("$env:THENDOCK_OFFICE_RESTORE_POSITION"));
        assert!(
            OFFICE_AUTOMATION_SCRIPT.contains("$env:THENDOCK_OFFICE_RESTORE_PROCESS_CREATION_TIME")
        );
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("$env:THENDOCK_OFFICE_RESTORE_HANDOFF_ALLOWED"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'Word.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'Excel.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'PowerPoint.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'KWPS.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'KET.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'KWPP.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("Test-ApplicationDirectory"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("Resolve-UniqueOfficeTarget"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("Get-UniqueMatchingDocument"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("AddSeconds(24)"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'application_identity_mismatch'"));
        assert!(!OFFICE_AUTOMATION_SCRIPT.contains("New-Object -ComObject"));
        assert!(!OFFICE_AUTOMATION_SCRIPT.contains("Workbooks.Open"));
        assert!(!OFFICE_AUTOMATION_SCRIPT.contains("Documents.Open"));
        assert!(!OFFICE_AUTOMATION_SCRIPT.contains("Presentations.Open"));
        assert!(!OFFICE_AUTOMATION_SCRIPT.contains("Invoke-Expression"));
        assert!(!OFFICE_AUTOMATION_SCRIPT.contains(".Save"));
        assert!(!OFFICE_AUTOMATION_SCRIPT.contains(".TypeText"));
        assert!(!OFFICE_AUTOMATION_SCRIPT.contains(".Paste"));
        assert!(!OFFICE_AUTOMATION_SCRIPT.contains(".Delete"));
    }

    #[cfg(windows)]
    #[test]
    fn helper_pins_the_launched_process_and_verifies_word_readback() {
        assert!(
            OFFICE_AUTOMATION_SCRIPT.contains("THENDOCK_OFFICE_RESTORE_PROCESS_ID"),
            "the helper must identify the application launched for this confirmed restore"
        );
        assert!(
            OFFICE_AUTOMATION_SCRIPT.contains("Get-UniqueMatchingDocument"),
            "multiple matching instances or documents must be rejected conservatively"
        );
        assert!(
            OFFICE_AUTOMATION_SCRIPT.contains("Test-WordPositionReadback"),
            "Word success must come from an independent selection readback"
        );
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("THENDOCK_OFFICE_RESTORE_VERSION"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("THENDOCK_OFFICE_RESTORE_PROCESS_CREATION_TIME"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("Test-ResolvedTargetIdentity"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("Get-DocumentOpenBaselineFromCandidates"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("word_multi_window_ambiguous"));
    }

    #[cfg(windows)]
    #[test]
    fn helper_synthetic_contract_covers_ambiguity_unavailable_and_readback() {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("office_position_helper_contract.ps1");
        let output = std::process::Command::new(
            windows_powershell_path().expect("Windows PowerShell is installed"),
        )
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
        ])
        .arg("-File")
        .arg(&script)
        .output()
        .expect("run the synthetic Office helper contract");
        assert!(
            output.status.success(),
            "Office helper contract failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(windows)]
    #[test]
    fn helper_entry_without_launch_pid_returns_conservative_json() {
        let directory = tempfile::tempdir().expect("temporary helper directory");
        let script = directory.path().join("entry.ps1");
        std::fs::write(&script, OFFICE_AUTOMATION_SCRIPT).expect("write synthetic entry script");
        let output = std::process::Command::new(
            windows_powershell_path().expect("Windows PowerShell is installed"),
        )
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
        ])
        .arg("-File")
        .arg(&script)
        .env(AUTOMATION_APP_ENV, "word")
        .env(AUTOMATION_SUITE_ENV, "wps")
        .env(AUTOMATION_EXECUTABLE_ENV, r"C:\Synthetic\wps.exe")
        .env(AUTOMATION_DOCUMENT_ENV, r"C:\Synthetic\document.docx")
        .env(AUTOMATION_POSITION_ENV, r#"{"page":1}"#)
        .env(AUTOMATION_PROCESS_ID_ENV, "")
        .env(AUTOMATION_PROCESS_CREATION_ENV, "")
        .env(AUTOMATION_VERSION_ENV, "12.1.0.30323")
        .env(AUTOMATION_HANDOFF_ENV, "0")
        .output()
        .expect("run the Office helper entry");
        assert!(output.status.success(), "{output:?}");
        let reply: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("valid helper JSON");
        assert_eq!(reply["verified"], serde_json::Value::Bool(false));
        assert_eq!(reply["detail"], "launch_process_unverified");
    }

    #[cfg(windows)]
    #[test]
    fn helper_baseline_entry_rejects_invalid_identity_without_touching_office() {
        let directory = tempfile::tempdir().expect("temporary baseline helper directory");
        let script = directory.path().join("baseline.ps1");
        std::fs::write(&script, OFFICE_BASELINE_SCRIPT).expect("write baseline entry script");
        let output = std::process::Command::new(
            windows_powershell_path().expect("Windows PowerShell is installed"),
        )
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
        ])
        .arg("-File")
        .arg(&script)
        .env(BASELINE_APP_ENV, "unsupported")
        .env(BASELINE_SUITE_ENV, "wps")
        .env(BASELINE_EXECUTABLE_ENV, r"C:\Synthetic\wps.exe")
        .env(BASELINE_DOCUMENT_ENV, r"C:\Synthetic\document.docx")
        .env(BASELINE_VERSION_ENV, "12.1.0.30323")
        .output()
        .expect("run the Office baseline helper entry");
        assert!(output.status.success(), "{output:?}");
        let reply: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("valid baseline helper JSON");
        assert_eq!(reply["status"], "unknown");
    }

    #[cfg(windows)]
    #[test]
    fn missing_launch_process_is_rejected_before_the_com_helper_runs() {
        let restorer = SystemOfficePositionRestorer::new();
        let mut request = OfficePositionRequest {
            app: OfficeApp::Word,
            suite: OfficeSuite::Microsoft,
            executable: PathBuf::from(r"C:\Synthetic\WINWORD.EXE"),
            application_version: Some("16.0.0".into()),
            document: PathBuf::from(r"C:\Synthetic\document.docx"),
            position: OfficePosition::Word(WordReadingPosition::page(1)),
            process_id: None,
            process_creation_time_100ns: Some(1_700_000_000_000_000_105),
            handoff_allowed: false,
        };
        assert!(matches!(
            restorer.restore_position(&request),
            Err(PositionRestoreError::Failed(message))
                if message.contains("launched process id")
        ));

        request.suite = OfficeSuite::Wps;
        request.executable = PathBuf::from(r"C:\Synthetic\wps.exe");
        request.application_version = None;
        request.process_id = Some(101);
        request.process_creation_time_100ns = Some(1_700_000_000_000_000_101);
        assert!(matches!(
            restorer.restore_position(&request),
            Err(PositionRestoreError::Failed(message))
                if message.contains("observed executable version")
        ));

        request.suite = OfficeSuite::Microsoft;
        request.executable = PathBuf::from(r"C:\Synthetic\WINWORD.EXE");
        request.application_version = Some("16.0.0".into());
        request.process_creation_time_100ns = None;
        assert!(matches!(
            restorer.restore_position(&request),
            Err(PositionRestoreError::Failed(message))
                if message.contains("process creation time")
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_powershell_is_resolved_from_the_system_directory() {
        let path = windows_powershell_path().expect("Windows PowerShell is installed");
        assert!(path.is_absolute());
        assert!(path.is_file());
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("powershell.exe")
        );
    }

    #[cfg(windows)]
    #[test]
    fn system_host_returns_verified_result_without_launching_real_office() {
        struct StubHost;
        impl OfficeAutomationHost for StubHost {
            fn run(
                &self,
                request: &OfficePositionRequest,
            ) -> Result<PositionRestoreOutcome, PositionRestoreError> {
                assert_eq!(request.app, OfficeApp::Word);
                assert_eq!(request.suite, OfficeSuite::Wps);
                assert_eq!(request.application_version.as_deref(), Some("12.1.0.30323"));
                assert_eq!(request.process_id, Some(104));
                assert!(request.handoff_allowed);
                assert_eq!(
                    request.process_creation_time_100ns,
                    Some(1_700_000_000_000_000_104)
                );
                assert_eq!(
                    request.position,
                    OfficePosition::Word(WordReadingPosition::page(3))
                );
                Ok(PositionRestoreOutcome {
                    verified: true,
                    detail: Some("word_page_verified".into()),
                })
            }

            fn document_open_baseline(
                &self,
                app: OfficeApp,
                suite: OfficeSuite,
                executable: &Path,
                application_version: Option<&str>,
                document: &Path,
            ) -> OfficeDocumentOpenBaseline {
                assert_eq!(app, OfficeApp::Word);
                assert_eq!(suite, OfficeSuite::Wps);
                assert_eq!(executable, Path::new(r"C:\Synthetic\wps.exe"));
                assert_eq!(application_version, Some("12.1.0.30323"));
                assert_eq!(document, Path::new(r"C:\Synthetic\document.docx"));
                OfficeDocumentOpenBaseline::KnownClosed
            }
        }

        let restorer = SystemOfficePositionRestorer::with_host(Arc::new(StubHost));
        let request = OfficePositionRequest {
            app: OfficeApp::Word,
            suite: OfficeSuite::Wps,
            executable: PathBuf::from(r"C:\Synthetic\wps.exe"),
            application_version: Some("12.1.0.30323".into()),
            document: PathBuf::from(r"C:\Synthetic\document.docx"),
            position: OfficePosition::Word(WordReadingPosition::page(3)),
            process_id: Some(104),
            process_creation_time_100ns: Some(1_700_000_000_000_000_104),
            handoff_allowed: true,
        };
        assert_eq!(
            restorer.restore_position(&request).unwrap(),
            PositionRestoreOutcome {
                verified: true,
                detail: Some("word_page_verified".into())
            }
        );
        assert_eq!(
            restorer.support(OfficeApp::Word),
            CapabilitySupport::Partial
        );
        assert_eq!(
            restorer.document_open_baseline(
                OfficeApp::Word,
                OfficeSuite::Wps,
                Path::new(r"C:\Synthetic\wps.exe"),
                Some("12.1.0.30323"),
                Path::new(r"C:\Synthetic\document.docx"),
            ),
            OfficeDocumentOpenBaseline::KnownClosed
        );
    }
}
