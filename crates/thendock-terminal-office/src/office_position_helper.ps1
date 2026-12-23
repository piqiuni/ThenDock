$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function New-RestoreOutcome([bool]$verified, [string]$detail) {
    return [pscustomobject]@{
        verified = $verified
        detail = $detail
    }
}

function Write-RestoreResult([bool]$verified, [string]$detail) {
    [Console]::Out.Write((New-RestoreOutcome $verified $detail | ConvertTo-Json -Compress))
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

function Test-ExecutableVersion(
    [string]$suite,
    [string]$executable,
    [string]$expectedVersion
) {
    $expected = $expectedVersion.Trim()
    if ([string]::IsNullOrWhiteSpace($expected)) {
        return ($suite -ne 'wps')
    }
    try {
        $actual = [Diagnostics.FileVersionInfo]::GetVersionInfo($executable).FileVersion
        if ([string]::IsNullOrWhiteSpace($actual)) {
            return $false
        }
        return [string]::Equals(
            $actual.Trim(),
            $expected,
            [StringComparison]::OrdinalIgnoreCase
        )
    } catch {
        return $false
    }
}

function Get-UniqueMatchingDocument($documents, [string]$wantedDocument) {
    $matches = @()
    foreach ($candidate in @($documents)) {
        if ($null -eq $candidate) {
            continue
        }
        try {
            if (Test-SamePath ([string]$candidate.FullName) $wantedDocument) {
                $matches += $candidate
            }
        } catch {
            $null = $_
        }
    }
    if ($matches.Count -eq 0) {
        return [pscustomobject]@{ status = 'document_not_open'; document = $null }
    }
    if ($matches.Count -gt 1) {
        return [pscustomobject]@{ status = 'ambiguous_open_target'; document = $null }
    }
    return [pscustomobject]@{ status = 'unique'; document = $matches[0] }
}

function Test-WordPositionReadback(
    $snapshot,
    $wantedPosition,
    [int]$expectedParagraphStart,
    [int]$expectedSelectionStart
) {
    $requestedFields = 0
    $verifiedFields = 0
    if ($null -ne $wantedPosition.page) {
        $requestedFields += 1
        if ([int]$snapshot.page -ne [int]$wantedPosition.page) {
            return New-RestoreOutcome $false 'word_page_unverified'
        }
        $verifiedFields += 1
    }
    if ($null -ne $wantedPosition.offset -and $null -eq $wantedPosition.paragraph) {
        return New-RestoreOutcome $false 'word_offset_without_paragraph'
    }
    if ($null -ne $wantedPosition.paragraph) {
        $requestedFields += 1
        if ($expectedParagraphStart -lt 0 -or
            $expectedSelectionStart -lt 0 -or
            [int]$snapshot.paragraphStart -ne $expectedParagraphStart -or
            [int]$snapshot.selectionStart -ne $expectedSelectionStart -or
            [int]$snapshot.selectionEnd -ne $expectedSelectionStart) {
            return New-RestoreOutcome $false 'word_paragraph_unverified'
        }
        $verifiedFields += 1
    }
    if ($null -ne $wantedPosition.scroll_percent) {
        $requestedFields += 1
        $wantedScroll = [int][Math]::Round([double]$wantedPosition.scroll_percent)
        if ([int]$snapshot.scrollPercent -ne $wantedScroll) {
            return New-RestoreOutcome $false 'word_scroll_unverified'
        }
        $verifiedFields += 1
    }
    if ($requestedFields -eq 0) {
        return New-RestoreOutcome $false 'position_not_recorded'
    }
    if ($verifiedFields -ne $requestedFields) {
        return New-RestoreOutcome $false 'word_combined_position_unverified'
    }
    if ($requestedFields -gt 1) {
        return New-RestoreOutcome $true 'word_combined_position_verified'
    }
    if ($null -ne $wantedPosition.page) {
        return New-RestoreOutcome $true 'word_page_verified'
    }
    if ($null -ne $wantedPosition.paragraph) {
        return New-RestoreOutcome $true 'word_paragraph_verified'
    }
    return New-RestoreOutcome $true 'word_scroll_verified'
}

function Test-ExcelPositionReadback(
    [string]$actualWorkbook,
    [string]$actualSheet,
    [string]$actualCell,
    [string]$wantedWorkbook,
    [string]$wantedSheet,
    [string]$wantedCell
) {
    if (-not (Test-SamePath $actualWorkbook $wantedWorkbook)) {
        return New-RestoreOutcome $false 'excel_workbook_unverified'
    }
    if ($actualSheet -cne $wantedSheet -or $actualCell -cne $wantedCell) {
        return New-RestoreOutcome $false 'excel_sheet_cell_unverified'
    }
    return New-RestoreOutcome $true 'excel_sheet_cell_verified'
}

function Test-PowerPointPositionReadback(
    [string]$actualPresentation,
    [int]$actualSlide,
    [string]$wantedPresentation,
    [int]$wantedSlide
) {
    if (-not (Test-SamePath $actualPresentation $wantedPresentation)) {
        return New-RestoreOutcome $false 'powerpoint_presentation_unverified'
    }
    if ($actualSlide -ne $wantedSlide) {
        return New-RestoreOutcome $false 'powerpoint_slide_unverified'
    }
    return New-RestoreOutcome $true 'powerpoint_slide_verified'
}

$rotSource = @'
using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;

namespace ThenDockOfficeAutomation {
    public static class RunningObjects {
        [DllImport("ole32.dll", PreserveSig = false)]
        private static extern void GetRunningObjectTable(
            int reserved,
            out IRunningObjectTable table
        );

        [DllImport("ole32.dll", PreserveSig = false)]
        private static extern void CreateBindCtx(int reserved, out IBindCtx context);

        private static string Normalize(string value) {
            string normalized = value.Trim();
            if (normalized.StartsWith("\\\\?\\")) {
                normalized = normalized.Substring(4);
            }
            if (normalized.StartsWith("\\??\\")) {
                normalized = normalized.Substring(4);
            }
            return normalized;
        }

        private static bool IsWanted(
            string displayName,
            string progId,
            string wantedDocument
        ) {
            string normalized = Normalize(displayName);
            if (string.Equals(
                normalized,
                wantedDocument,
                StringComparison.OrdinalIgnoreCase
            )) {
                return true;
            }
            string wantedName = Path.GetFileName(wantedDocument);
            if (string.Equals(
                normalized,
                wantedName,
                StringComparison.OrdinalIgnoreCase
            )) {
                return true;
            }
            return displayName.IndexOf(
                progId,
                StringComparison.OrdinalIgnoreCase
            ) >= 0;
        }

        public static bool Probe() {
            IRunningObjectTable table;
            GetRunningObjectTable(0, out table);
            IBindCtx context;
            CreateBindCtx(0, out context);
            return table != null && context != null;
        }

        public static object[] GetObjects(string progId, string wantedDocument) {
            IRunningObjectTable table;
            GetRunningObjectTable(0, out table);
            IEnumMoniker enumerator;
            table.EnumRunning(out enumerator);
            IBindCtx context;
            CreateBindCtx(0, out context);
            Type progType = Type.GetTypeFromProgID(progId);
            Guid expectedClass = progType == null ? Guid.Empty : progType.GUID;
            IMoniker[] monikers = new IMoniker[1];
            List<object> results = new List<object>();
            IntPtr fetched = Marshal.AllocHGlobal(sizeof(int));
            try {
                while (enumerator.Next(1, monikers, fetched) == 0 &&
                    Marshal.ReadInt32(fetched) == 1) {
                    string displayName;
                    try {
                        monikers[0].GetDisplayName(context, null, out displayName);
                    } catch {
                        continue;
                    }
                    bool matchesClass = false;
                    if (expectedClass != Guid.Empty) {
                        try {
                            Guid actualClass;
                            monikers[0].GetClassID(out actualClass);
                            matchesClass = actualClass == expectedClass;
                        } catch {
                            matchesClass = false;
                        }
                    }
                    if (displayName == null ||
                        (!matchesClass &&
                            !IsWanted(displayName, progId, wantedDocument))) {
                        continue;
                    }
                    object value;
                    try {
                        table.GetObject(monikers[0], out value);
                    } catch {
                        continue;
                    }
                    if (value != null) {
                        results.Add(value);
                    }
                }
            } finally {
                Marshal.FreeHGlobal(fetched);
            }
            return results.ToArray();
        }
    }

    public static class NativeWindow {
        [DllImport("user32.dll")]
        public static extern uint GetWindowThreadProcessId(
            IntPtr window,
            out uint processId
        );

        public static bool Probe() {
            uint processId;
            GetWindowThreadProcessId(IntPtr.Zero, out processId);
            return true;
        }
    }
}
'@

function Initialize-OfficeAutomationInterop {
    if ($null -eq ('ThenDockOfficeAutomation.RunningObjects' -as [type])) {
        Add-Type -TypeDefinition $rotSource -Language CSharp
    }
}

function Get-ComIdentityKey($value) {
    try {
        $unknown = [Runtime.InteropServices.Marshal]::GetIUnknownForObject($value)
        try {
            return $unknown.ToInt64().ToString()
        } finally {
            $null = [Runtime.InteropServices.Marshal]::Release($unknown)
        }
    } catch {
        return $null
    }
}

function Add-CandidateObject($destination, $value) {
    if ($null -eq $value) {
        return
    }
    $key = Get-ComIdentityKey $value
    if ($null -eq $key) {
        $key = "fallback-$($destination.Count)"
    }
    if (-not $destination.ContainsKey($key)) {
        $destination[$key] = $value
    }
}

function Get-CandidateObjects([string]$progId, [string]$wantedDocument) {
    $candidates = @{}
    try {
        foreach ($candidate in @([ThenDockOfficeAutomation.RunningObjects]::GetObjects(
            $progId,
            $wantedDocument
        ))) {
            Add-CandidateObject $candidates $candidate
        }
    } catch {
        $null = $_
    }
    try {
        Add-CandidateObject $candidates ([Runtime.InteropServices.Marshal]::GetActiveObject($progId))
    } catch {
        $null = $_
    }
    return @($candidates.Values)
}

function Get-ApplicationForCandidate($candidate, [string]$collectionName) {
    if ($null -eq $candidate) {
        return $null
    }
    try {
        $collection = $candidate.$collectionName
        if ($null -ne $collection) {
            return $candidate
        }
    } catch {
        $null = $_
    }
    try {
        $application = $candidate.Application
        if ($null -ne $application) {
            return $application
        }
    } catch {
        $null = $_
    }
    return $null
}

function Get-ApplicationHandle($application) {
    $sources = @()
    $sources += $application
    try {
        if ($null -ne $application.ActiveWindow) {
            $sources += $application.ActiveWindow
        }
    } catch {
        $null = $_
    }
    foreach ($source in $sources) {
        foreach ($name in @('Hwnd', 'HWND')) {
            try {
                $value = $source.$name
                if ($null -eq $value) {
                    continue
                }
                $handle = [IntPtr][int64]$value
                if ($handle -ne [IntPtr]::Zero) {
                    return $handle
                }
            } catch {
                $null = $_
            }
        }
    }
    return [IntPtr]::Zero
}

function Get-ApplicationIdentity($application) {
    $directory = $null
    foreach ($property in @('Path')) {
        try {
            $value = [string]$application.$property
            if (-not [string]::IsNullOrWhiteSpace($value)) {
                $directory = $value
                break
            }
        } catch {
            $null = $_
        }
    }
    if ([string]::IsNullOrWhiteSpace($directory)) {
        try {
            $directory = [string]$application.Application.Path
        } catch {
            $directory = $null
        }
    }
    $processId = 0
    try {
        $handle = Get-ApplicationHandle $application
        if ($handle -ne [IntPtr]::Zero) {
            [uint32]$nativeProcessId = 0
            $null = [ThenDockOfficeAutomation.NativeWindow]::GetWindowThreadProcessId(
                $handle,
                [ref]$nativeProcessId
            )
            $processId = [int64]$nativeProcessId
        }
    } catch {
        $processId = 0
    }
    return [pscustomobject]@{
        directory = $directory
        processId = $processId
    }
}

function Get-OpenDocuments($application, [string]$collectionName) {
    $documents = @()
    try {
        foreach ($candidate in @($application.$collectionName)) {
            if ($null -ne $candidate) {
                $documents += $candidate
            }
        }
    } catch {
        $null = $_
    }
    return $documents
}

function Test-UniqueProcessList(
    $processes,
    [string]$executable,
    [int]$wantedProcessId
) {
    $matching = @()
    foreach ($candidate in @($processes)) {
        try {
            $path = [string]$candidate.ExecutablePath
            if (-not [string]::IsNullOrWhiteSpace($path) -and
                (Test-SamePath $path $executable)) {
                $matching += [int]$candidate.ProcessId
            }
        } catch {
            $null = $_
        }
    }
    return $matching.Count -eq 1 -and $matching[0] -eq $wantedProcessId
}

function Test-SoleTargetProcess([string]$executable, [int]$wantedProcessId) {
    try {
        $processes = @(Get-CimInstance Win32_Process -Property ProcessId, ExecutablePath)
        return Test-UniqueProcessList $processes $executable $wantedProcessId
    } catch {
        return $false
    }
}

function Resolve-UniqueOfficeTarget(
    [string]$progId,
    [string]$app,
    [string]$suite,
    [string]$executable,
    [string]$document,
    [int]$wantedProcessId,
    [string]$applicationVersion,
    [DateTime]$deadline
) {
    $collectionName = switch ($app) {
        'word' { 'Documents' }
        'excel' { 'Workbooks' }
        'powerpoint' { 'Presentations' }
        default { '' }
    }
    if ([string]::IsNullOrWhiteSpace($collectionName)) {
        return [pscustomobject]@{
            status = 'unsupported_application'
            application = $null
            document = $null
        }
    }
    $wantedDirectory = [IO.Path]::GetDirectoryName($executable)
    $soleProcessPinned = Test-SoleTargetProcess $executable $wantedProcessId
    do {
        $applications = @{}
        $documents = @{}
        $sawMatchingProcess = $false
        foreach ($candidate in @(Get-CandidateObjects $progId $document)) {
            $application = Get-ApplicationForCandidate $candidate $collectionName
            if ($null -eq $application) {
                continue
            }
            $identity = Get-ApplicationIdentity $application
            $effectiveProcessId = [int64]$identity.processId
            if ($effectiveProcessId -eq 0 -and $soleProcessPinned) {
                $effectiveProcessId = [int64]$wantedProcessId
            }
            if ($effectiveProcessId -ne [int64]$wantedProcessId) {
                continue
            }
            $sawMatchingProcess = $true
            if ([string]::IsNullOrWhiteSpace($identity.directory)) {
                return [pscustomobject]@{
                    status = 'application_identity_unavailable'
                    application = $null
                    document = $null
                }
            }
            if (-not (Test-ApplicationDirectory $identity.directory $wantedDirectory)) {
                return [pscustomobject]@{
                    status = 'application_identity_mismatch'
                    application = $null
                    document = $null
                }
            }
            if (-not (Test-ExecutableVersion $suite $executable $applicationVersion)) {
                return [pscustomobject]@{
                    status = 'application_version_unverified'
                    application = $null
                    document = $null
                }
            }
            $applicationKey = [string]$identity.processId
            if (-not $applications.ContainsKey($applicationKey)) {
                $applications[$applicationKey] = $application
            }
            $candidateFullName = $null
            try {
                $candidateFullName = [string]$candidate.FullName
            } catch {
                $candidateFullName = $null
            }
            if (-not [string]::IsNullOrWhiteSpace($candidateFullName) -and
                (Test-SamePath $candidateFullName $document)) {
                Add-CandidateObject $documents $candidate
            }
        }
        foreach ($application in @($applications.Values)) {
            foreach ($candidate in @(Get-OpenDocuments $application $collectionName)) {
                try {
                    if (Test-SamePath ([string]$candidate.FullName) $document) {
                        Add-CandidateObject $documents $candidate
                    }
                } catch {
                    $null = $_
                }
            }
        }
        $matching = Get-UniqueMatchingDocument @($documents.Values) $document
        if ($matching.status -eq 'ambiguous_open_target') {
            return [pscustomobject]@{
                status = $matching.status
                application = $null
                document = $null
            }
        }
        if ($matching.status -eq 'unique') {
            $application = $applications.Values | Select-Object -First 1
            return [pscustomobject]@{
                status = 'unique'
                application = $application
                document = $matching.document
            }
        }
        if ([DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Milliseconds 250
        }
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($sawMatchingProcess) {
        return [pscustomobject]@{
            status = 'document_not_open'
            application = $null
            document = $null
        }
    }
    return [pscustomobject]@{
        status = 'target_process_unavailable'
        application = $null
        document = $null
    }
}

function Get-WordPositionSnapshot($application) {
    $selection = $application.Selection
    $paragraphStart = [int]$selection.Range.Paragraphs.Item(1).Range.Start
    return [pscustomobject]@{
        page = [int]$selection.Information(3)
        selectionStart = [int]$selection.Start
        selectionEnd = [int]$selection.End
        paragraphStart = $paragraphStart
        scrollPercent = [int]$application.ActiveWindow.VerticalPercentScrolled
    }
}

function Test-WordActiveDocument($application, $document) {
    try {
        return Test-SamePath `
            ([string]$application.ActiveDocument.FullName) `
            ([string]$document.FullName)
    } catch {
        return $false
    }
}

function Invoke-WordPositionRestore(
    $application,
    $document,
    $wantedPosition
) {
    $expectedParagraphStart = -1
    $expectedSelectionStart = -1
    if ($null -ne $wantedPosition.offset -and $null -eq $wantedPosition.paragraph) {
        return New-RestoreOutcome $false 'word_offset_without_paragraph'
    }
    if ($null -ne $wantedPosition.paragraph) {
        $paragraphNumber = [int]$wantedPosition.paragraph
        if ($paragraphNumber -lt 1 -or $paragraphNumber -gt [int]$document.Paragraphs.Count) {
            return New-RestoreOutcome $false 'word_paragraph_out_of_range'
        }
        $paragraph = $document.Paragraphs.Item($paragraphNumber)
        $expectedParagraphStart = [int]$paragraph.Range.Start
        $characterCount = [int]$paragraph.Range.Characters.Count
        $offset = 0
        if ($null -ne $wantedPosition.offset) {
            $offset = [int]$wantedPosition.offset
        }
        if ($offset -lt 0 -or $offset -ge $characterCount) {
            return New-RestoreOutcome $false 'word_offset_out_of_range'
        }
        $expectedSelectionStart = $expectedParagraphStart + $offset
    }
    try {
        $null = $document.Activate()
    } catch {
        return New-RestoreOutcome $false 'word_document_activation_unavailable'
    }
    if (-not (Test-WordActiveDocument $application $document)) {
        return New-RestoreOutcome $false 'word_active_document_unverified'
    }
    if ($null -ne $wantedPosition.page) {
        $requestedPage = [int]$wantedPosition.page
        if ($requestedPage -lt 1 -or
            $requestedPage -gt [int]$document.ComputeStatistics(2)) {
            return New-RestoreOutcome $false 'word_page_out_of_range'
        }
        $null = $application.Selection.GoTo(1, 1, $requestedPage)
    }
    if ($expectedSelectionStart -ge 0) {
        $targetRange = $document.Range($expectedSelectionStart, $expectedSelectionStart)
        $null = $targetRange.Select()
    }
    if ($null -ne $wantedPosition.scroll_percent) {
        $requestedPercent = [int][Math]::Round([double]$wantedPosition.scroll_percent)
        $application.ActiveWindow.VerticalPercentScrolled = $requestedPercent
    }
    $snapshot = Get-WordPositionSnapshot $application
    if (-not (Test-WordActiveDocument $application $document)) {
        return New-RestoreOutcome $false 'word_active_document_unverified'
    }
    return Test-WordPositionReadback `
        $snapshot `
        $wantedPosition `
        $expectedParagraphStart `
        $expectedSelectionStart
}

function Invoke-ExcelPositionRestore(
    $application,
    $workbook,
    [string]$wantedDocument,
    $wantedPosition
) {
    $sheetName = [string]$wantedPosition.sheet
    $cellAddress = ([string]$wantedPosition.cell).Replace('$', '').ToUpperInvariant()
    try {
        $null = $workbook.Activate()
        $worksheet = $workbook.Worksheets.Item($sheetName)
        $null = $worksheet.Activate()
        $range = $worksheet.Range($cellAddress)
        $null = $range.Select()
        $null = $application.Goto($range, $true)
    } catch {
        return New-RestoreOutcome $false 'excel_sheet_cell_unavailable'
    }
    try {
        $actualWorkbook = [string]$application.ActiveWorkbook.FullName
        $actualSheet = [string]$application.ActiveSheet.Name
        $actualCell = ([string]$application.ActiveCell.Address($false, $false)).Replace('$', '').ToUpperInvariant()
    } catch {
        return New-RestoreOutcome $false 'excel_readback_unavailable'
    }
    return Test-ExcelPositionReadback `
        $actualWorkbook `
        $actualSheet `
        $actualCell `
        $wantedDocument `
        $sheetName `
        $cellAddress
}

function Invoke-PowerPointPositionRestore(
    $application,
    $presentation,
    [string]$wantedDocument,
    $wantedPosition
) {
    $requestedSlide = [int]$wantedPosition.slide
    if ($requestedSlide -lt 1 -or $requestedSlide -gt [int]$presentation.Slides.Count) {
        return New-RestoreOutcome $false 'powerpoint_slide_out_of_range'
    }
    try {
        $window = $presentation.Windows.Item(1)
        $null = $window.Activate()
        $slide = $presentation.Slides.Item($requestedSlide)
        $null = $slide.Select()
        $actualPresentation = [string]$application.ActiveWindow.Presentation.FullName
        $actualSlide = [int]$application.ActiveWindow.View.Slide.SlideIndex
    } catch {
        return New-RestoreOutcome $false 'powerpoint_readback_unavailable'
    }
    return Test-PowerPointPositionReadback `
        $actualPresentation `
        $actualSlide `
        $wantedDocument `
        $requestedSlide
}

function Invoke-OfficePositionRestore {
    try {
        $app = [string]$env:THENDOCK_OFFICE_RESTORE_APP
        $suite = [string]$env:THENDOCK_OFFICE_RESTORE_SUITE
        $wantedExecutable = [IO.Path]::GetFullPath([string]$env:THENDOCK_OFFICE_RESTORE_EXECUTABLE)
        $wantedDocument = [IO.Path]::GetFullPath([string]$env:THENDOCK_OFFICE_RESTORE_DOCUMENT)
        $wantedPosition = ([string]$env:THENDOCK_OFFICE_RESTORE_POSITION) | ConvertFrom-Json
        $wantedProcessId = 0
        if (-not [int]::TryParse(
            [string]$env:THENDOCK_OFFICE_RESTORE_PROCESS_ID,
            [ref]$wantedProcessId
        ) -or $wantedProcessId -le 0) {
            Write-RestoreResult $false 'launch_process_unverified'
        }
        $wantedVersion = [string]$env:THENDOCK_OFFICE_RESTORE_VERSION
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
        if ($suite -eq 'wps' -and [string]::IsNullOrWhiteSpace($wantedVersion)) {
            Write-RestoreResult $false 'application_version_unverified'
        }
        if (-not (Test-ExecutableVersion $suite $wantedExecutable $wantedVersion)) {
            Write-RestoreResult $false 'application_version_unverified'
        }
        Initialize-OfficeAutomationInterop
        $deadline = [DateTime]::UtcNow.AddSeconds(24)
        $target = Resolve-UniqueOfficeTarget `
            $progId `
            $app `
            $suite `
            $wantedExecutable `
            $wantedDocument `
            $wantedProcessId `
            $wantedVersion `
            $deadline
        if ($target.status -ne 'unique') {
            Write-RestoreResult $false $target.status
        }
        $outcome = switch ($app) {
            'word' {
                Invoke-WordPositionRestore $target.application $target.document $wantedPosition
            }
            'excel' {
                Invoke-ExcelPositionRestore `
                    $target.application `
                    $target.document `
                    $wantedDocument `
                    $wantedPosition
            }
            'powerpoint' {
                Invoke-PowerPointPositionRestore `
                    $target.application `
                    $target.document `
                    $wantedDocument `
                    $wantedPosition
            }
            default {
                New-RestoreOutcome $false 'unsupported_application'
            }
        }
        Write-RestoreResult ([bool]$outcome.verified) ([string]$outcome.detail)
    } catch {
        Write-RestoreResult $false 'automation_failed'
    }
}
