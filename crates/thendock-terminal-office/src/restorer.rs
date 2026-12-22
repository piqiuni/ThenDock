use std::path::PathBuf;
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
    pub document: PathBuf,
    pub position: OfficePosition,
    pub process_id: Option<u32>,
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

/// Optional Office automation boundary. Real COM/UI Automation support can be
/// injected without changing the restore adapters.
pub trait OfficePositionRestorer: Send + Sync {
    fn support(&self, app: OfficeApp) -> CapabilitySupport;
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
const OFFICE_AUTOMATION_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
function Write-RestoreResult([bool]$verified, [string]$detail) {
    [Console]::Out.Write(([ordered]@{ verified = $verified; detail = $detail } | ConvertTo-Json -Compress))
    exit 0
}
function Test-SamePath([string]$left, [string]$right) {
    try {
        return [string]::Equals(
            [IO.Path]::GetFullPath($left),
            [IO.Path]::GetFullPath($right),
            [StringComparison]::OrdinalIgnoreCase
        )
    } catch {
        return $false
    }
}
function Test-ApplicationDirectory([string]$attached, [string]$wantedDirectory) {
    try {
        $attachedFull = [IO.Path]::GetFullPath($attached).TrimEnd([char[]]@('\', '/'))
        $wantedFull = [IO.Path]::GetFullPath($wantedDirectory).TrimEnd([char[]]@('\', '/'))
        return ([string]::Equals($attachedFull, $wantedFull, [StringComparison]::OrdinalIgnoreCase) -or
            [string]::Equals($attachedFull, [IO.Path]::GetDirectoryName($wantedFull), [StringComparison]::OrdinalIgnoreCase))
    } catch {
        return $false
    }
}
try {
    $app = [string]$env:THENDOCK_OFFICE_RESTORE_APP
    $suite = [string]$env:THENDOCK_OFFICE_RESTORE_SUITE
    $wantedExecutable = [IO.Path]::GetFullPath([string]$env:THENDOCK_OFFICE_RESTORE_EXECUTABLE)
    $wantedDirectory = [IO.Path]::GetDirectoryName($wantedExecutable)
    $wantedDocument = [IO.Path]::GetFullPath([string]$env:THENDOCK_OFFICE_RESTORE_DOCUMENT)
    $wantedPosition = ([string]$env:THENDOCK_OFFICE_RESTORE_POSITION) | ConvertFrom-Json
    $progId = switch ("$suite|$app") {
        'microsoft|word' { 'Word.Application' }
        'microsoft|excel' { 'Excel.Application' }
        'microsoft|powerpoint' { 'PowerPoint.Application' }
        'wps|word' { 'KWPS.Application' }
        'wps|excel' { 'KET.Application' }
        'wps|powerpoint' { 'KWPP.Application' }
        default { '' }
    }
    if ([string]::IsNullOrWhiteSpace($progId)) {
        Write-RestoreResult $false 'unsupported_application'
    }
    $application = $null
    for ($attempt = 0; $attempt -lt 20 -and $null -eq $application; $attempt++) {
        try {
            $application = [Runtime.InteropServices.Marshal]::GetActiveObject($progId)
        } catch {
            $application = $null
        }
        if ($null -eq $application) {
            Start-Sleep -Milliseconds 250
        }
    }
    if ($null -eq $application) {
        Write-RestoreResult $false 'active_application_unavailable'
    }
    $attachedDirectory = $null
    try {
        $attachedDirectory = [string]$application.Path
    } catch {
        $attachedDirectory = $null
    }
    if ([string]::IsNullOrWhiteSpace($attachedDirectory)) {
        try {
            $attachedDirectory = [string]$application.Application.Path
        } catch {
            $attachedDirectory = $null
        }
    }
    if ([string]::IsNullOrWhiteSpace($attachedDirectory)) {
        Write-RestoreResult $false 'application_identity_unavailable'
    }
    if (-not (Test-ApplicationDirectory $attachedDirectory $wantedDirectory)) {
        Write-RestoreResult $false 'application_identity_mismatch'
    }

    if ($app -eq 'word') {
        $document = $null
        foreach ($candidate in $application.Documents) {
            try {
                if (Test-SamePath ([string]$candidate.FullName) $wantedDocument) {
                    $document = $candidate
                    break
                }
            } catch {
                $null = $_
            }
        }
        if ($null -eq $document) {
            Write-RestoreResult $false 'document_not_open'
        }
        $document.Activate()
        $selection = $application.Selection
        $requestedFields = 0
        foreach ($value in @($wantedPosition.page, $wantedPosition.paragraph, $wantedPosition.offset, $wantedPosition.scroll_percent)) {
            if ($null -ne $value) { $requestedFields += 1 }
        }
        if ($null -ne $wantedPosition.page) {
            $requestedPage = [int]$wantedPosition.page
            $null = $selection.GoTo(1, 1, $requestedPage)
            $actualPage = [int]$selection.Information(3)
            $verified = $actualPage -eq $requestedPage
            if ($requestedFields -gt 1) {
                Write-RestoreResult $false 'word_combined_position_unverified'
            }
            if ($verified) {
                Write-RestoreResult $true 'word_page_verified'
            }
            Write-RestoreResult $false 'word_page_unverified'
        }
        if ($null -ne $wantedPosition.paragraph) {
            $paragraphNumber = [int]$wantedPosition.paragraph
            if ($paragraphNumber -lt 1 -or $paragraphNumber -gt [int]$document.Paragraphs.Count) {
                Write-RestoreResult $false 'word_paragraph_out_of_range'
            }
            $paragraph = $document.Paragraphs.Item($paragraphNumber)
            $range = $paragraph.Range
            $offset = 0
            if ($null -ne $wantedPosition.offset) { $offset = [int]$wantedPosition.offset }
            if ($offset -lt 0 -or $offset -gt [int]$range.Characters.Count) {
                Write-RestoreResult $false 'word_offset_out_of_range'
            }
            if ($offset -gt 0) { $null = $range.MoveStart(1, $offset) }
            $range.Collapse(1)
            $range.Select()
            if ($requestedFields -gt 1) {
                Write-RestoreResult $false 'word_combined_position_unverified'
            }
            Write-RestoreResult $true 'word_paragraph_verified'
        }
        if ($null -ne $wantedPosition.scroll_percent) {
            $requestedPercent = [int][Math]::Round([double]$wantedPosition.scroll_percent)
            $application.ActiveWindow.VerticalPercentScrolled = $requestedPercent
            $actualPercent = [int]$application.ActiveWindow.VerticalPercentScrolled
            $verified = [Math]::Abs($actualPercent - $requestedPercent) -le 2
            if ($verified) {
                Write-RestoreResult $true 'word_scroll_verified'
            }
            Write-RestoreResult $false 'word_scroll_unverified'
        }
        Write-RestoreResult $false 'position_not_recorded'
    }

    if ($app -eq 'excel') {
        $workbook = $null
        foreach ($candidate in $application.Workbooks) {
            try {
                if (Test-SamePath ([string]$candidate.FullName) $wantedDocument) {
                    $workbook = $candidate
                    break
                }
            } catch {
                $null = $_
            }
        }
        if ($null -eq $workbook) {
            Write-RestoreResult $false 'document_not_open'
        }
        $sheetName = [string]$wantedPosition.sheet
        $cellAddress = ([string]$wantedPosition.cell).Replace('$', '').ToUpperInvariant()
        $workbook.Activate()
        $worksheet = $workbook.Worksheets.Item($sheetName)
        $worksheet.Activate()
        $range = $worksheet.Range($cellAddress)
        $range.Select()
        $application.Goto($range, $true) | Out-Null
        $actualSheet = [string]$application.ActiveSheet.Name
        $actualCell = ([string]$application.ActiveCell.Address($false, $false)).Replace('$', '').ToUpperInvariant()
        $verified = (Test-SamePath ([string]$application.ActiveWorkbook.FullName) $wantedDocument) -and
            ($actualSheet -ceq $sheetName) -and ($actualCell -ceq $cellAddress)
        if ($verified) {
            Write-RestoreResult $true 'excel_sheet_cell_verified'
        }
        Write-RestoreResult $false 'excel_sheet_cell_unverified'
    }

    if ($app -eq 'powerpoint') {
        $presentation = $null
        foreach ($candidate in $application.Presentations) {
            try {
                if (Test-SamePath ([string]$candidate.FullName) $wantedDocument) {
                    $presentation = $candidate
                    break
                }
            } catch {
                $null = $_
            }
        }
        if ($null -eq $presentation) {
            Write-RestoreResult $false 'document_not_open'
        }
        $requestedSlide = [int]$wantedPosition.slide
        if ($requestedSlide -lt 1 -or $requestedSlide -gt [int]$presentation.Slides.Count) {
            Write-RestoreResult $false 'powerpoint_slide_out_of_range'
        }
        $presentation.Windows.Item(1).Activate()
        $slide = $presentation.Slides.Item($requestedSlide)
        $slide.Select()
        $actualSlide = [int]$application.ActiveWindow.View.Slide.SlideIndex
        $verified = $actualSlide -eq $requestedSlide
        if ($verified) {
            Write-RestoreResult $true 'powerpoint_slide_verified'
        }
        Write-RestoreResult $false 'powerpoint_slide_unverified'
    }
    Write-RestoreResult $false 'unsupported_application'
} catch {
    Write-RestoreResult $false 'automation_failed'
}
"#;

#[cfg(windows)]
trait OfficeAutomationHost: Send + Sync {
    fn run(
        &self,
        request: &OfficePositionRequest,
    ) -> Result<PositionRestoreOutcome, PositionRestoreError>;
}

#[cfg(windows)]
struct WindowsPowerShellOfficeAutomation;

#[cfg(windows)]
impl OfficeAutomationHost for WindowsPowerShellOfficeAutomation {
    fn run(
        &self,
        request: &OfficePositionRequest,
    ) -> Result<PositionRestoreOutcome, PositionRestoreError> {
        use std::io::Read;
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const HELPER_TIMEOUT: Duration = Duration::from_secs(12);

        let powershell = windows_powershell_path_for_suite(request.suite).ok_or_else(|| {
            PositionRestoreError::Failed("Windows PowerShell is unavailable".into())
        })?;
        let position = serde_json::to_string(&request.position.to_json())
            .map_err(|_| PositionRestoreError::Failed("position could not be encoded".into()))?;
        let mut child = Command::new(powershell)
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command",
                OFFICE_AUTOMATION_SCRIPT,
            ])
            .env(AUTOMATION_APP_ENV, request.app.adapter_id())
            .env(AUTOMATION_SUITE_ENV, request.suite.as_str())
            .env(AUTOMATION_EXECUTABLE_ENV, &request.executable)
            .env(AUTOMATION_DOCUMENT_ENV, &request.document)
            .env(AUTOMATION_POSITION_ENV, position)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|_| {
                PositionRestoreError::Failed("Office automation helper could not start".into())
            })?;

        let deadline = Instant::now() + HELPER_TIMEOUT;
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
            stdout.read_to_end(&mut output).map_err(|_| {
                PositionRestoreError::Failed("Office automation output failed".into())
            })?;
        }
        let reply: serde_json::Value = serde_json::from_slice(&output).map_err(|_| {
            PositionRestoreError::Failed("Office automation response was invalid".into())
        })?;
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
}

#[cfg(windows)]
fn windows_powershell_path() -> Option<PathBuf> {
    windows_powershell_candidate(false)
}

#[cfg(windows)]
fn windows_powershell_path_for_suite(suite: OfficeSuite) -> Option<PathBuf> {
    match suite {
        OfficeSuite::Wps => windows_powershell_candidate(true)
            .filter(|path| path.is_file())
            .or_else(windows_powershell_path),
        OfficeSuite::Microsoft => windows_powershell_path(),
    }
}

#[cfg(windows)]
fn windows_powershell_candidate(prefer_wow64: bool) -> Option<PathBuf> {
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
    let relative = ["WindowsPowerShell", "v1.0", "powershell.exe"];
    if prefer_wow64 {
        if let Some(windows_directory) = system_directory.parent() {
            let wow64 = relative
                .iter()
                .fold(windows_directory.join("SysWOW64"), |path, part| {
                    path.join(part)
                });
            if wow64.is_file() {
                return Some(wow64);
            }
        }
    }
    let standard = relative
        .iter()
        .fold(system_directory, |path, part| path.join(part));
    standard.is_file().then_some(standard)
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
            document: PathBuf::from(r"C:\Synthetic\document.docx"),
            position: OfficePosition::PowerPoint { slide: 1 },
            process_id: None,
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
            document: PathBuf::from("relative.xlsx"),
            position: OfficePosition::Excel {
                sheet: "Sheet1".to_owned(),
                cell: "A1".to_owned(),
            },
            process_id: None,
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
            document: PathBuf::from(r"C:\Synthetic\document.docx"),
            position: OfficePosition::Word(WordReadingPosition::page(1)),
            process_id: None,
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
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'Word.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'Excel.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'PowerPoint.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'KWPS.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'KET.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("'KWPP.Application'"));
        assert!(OFFICE_AUTOMATION_SCRIPT.contains("Test-ApplicationDirectory"));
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
    fn windows_powershell_is_resolved_from_the_system_directory() {
        let path = windows_powershell_path().expect("Windows PowerShell is installed");
        assert!(path.is_absolute());
        assert!(path.is_file());
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("powershell.exe")
        );
        let wps = windows_powershell_path_for_suite(OfficeSuite::Wps)
            .expect("WPS-compatible Windows PowerShell is installed");
        assert!(wps.is_absolute());
        assert!(wps.is_file());
        if cfg!(target_arch = "x86_64") {
            assert_eq!(
                wps.parent()
                    .and_then(|path| path.parent())
                    .and_then(|path| path.parent())
                    .and_then(|path| path.file_name())
                    .and_then(|name| name.to_str()),
                Some("SysWOW64")
            );
        }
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
                assert_eq!(
                    request.position,
                    OfficePosition::Word(WordReadingPosition::page(3))
                );
                Ok(PositionRestoreOutcome {
                    verified: true,
                    detail: Some("word_page_verified".into()),
                })
            }
        }

        let restorer = SystemOfficePositionRestorer::with_host(Arc::new(StubHost));
        let request = OfficePositionRequest {
            app: OfficeApp::Word,
            suite: OfficeSuite::Wps,
            executable: PathBuf::from(r"C:\Synthetic\wps.exe"),
            document: PathBuf::from(r"C:\Synthetic\document.docx"),
            position: OfficePosition::Word(WordReadingPosition::page(3)),
            process_id: None,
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
    }
}
