$ErrorActionPreference = 'Stop'

$helper = Join-Path $PSScriptRoot '..\src\office_position_helper.ps1'
. $helper

function Assert-True([bool]$condition, [string]$message) {
    if (-not $condition) {
        throw $message
    }
}

function Assert-Equal($actual, $expected, [string]$message) {
    if ($actual -ne $expected) {
        throw "$message (expected '$expected', got '$actual')"
    }
}

Initialize-OfficeAutomationInterop
Assert-True (
    $null -ne ('ThenDockOfficeAutomation.RunningObjects' -as [type])
) 'the fixed interop helper must compile under Windows PowerShell'
Assert-True (
    [ThenDockOfficeAutomation.RunningObjects]::Probe()
) 'the read-only ROT interop entry points must resolve without enumerating objects'
Assert-True (
    [ThenDockOfficeAutomation.NativeWindow]::Probe()
) 'the window-to-process interop entry point must resolve without inspecting a window'

$sameNameElsewhere = [pscustomobject]@{
    FullName = 'C:\Synthetic\Archive\sample.docx'
}
$wanted = [pscustomobject]@{
    FullName = 'C:\Synthetic\Workspace\sample.docx'
}
$unique = Get-UniqueMatchingDocument @($sameNameElsewhere, $wanted) $wanted.FullName
Assert-Equal $unique.status 'unique' 'same-name document in another directory must not match'
Assert-True ($unique.document -eq $wanted) 'the exact path document must be selected'

$missing = Get-UniqueMatchingDocument @($sameNameElsewhere) $wanted.FullName
Assert-Equal $missing.status 'document_not_open' 'a missing target must degrade conservatively'

$duplicate = [pscustomobject]@{
    FullName = 'C:\Synthetic\Workspace\sample.docx'
}
$ambiguous = Get-UniqueMatchingDocument @($wanted, $duplicate) $wanted.FullName
Assert-Equal $ambiguous.status 'ambiguous_open_target' 'two matching documents must be rejected'

Assert-True (
    Test-ApplicationDirectory 'C:\Synthetic\Office' 'C:\Synthetic\Office'
) 'matching application directories must pass'
Assert-True (
    -not (Test-ApplicationDirectory 'C:\Other\Office' 'C:\Synthetic\Office')
) 'a different application directory must fail'
Assert-True (
    -not (Test-ExecutableVersion 'wps' 'C:\Synthetic\wps.exe' '')
) 'WPS without an observed executable version must remain unverified'
$processes = @(
    [pscustomobject]@{ ProcessId = 200; ExecutablePath = 'C:\Synthetic\wps.exe' },
    [pscustomobject]@{ ProcessId = 201; ExecutablePath = 'C:\Other\wps.exe' }
)
Assert-True (
    Test-UniqueProcessList $processes 'C:\Synthetic\wps.exe' 200
) 'one exact-path target process may identify a COM object without a window handle'
$duplicateProcess = @(
    [pscustomobject]@{ ProcessId = 200; ExecutablePath = 'C:\Synthetic\wps.exe' },
    [pscustomobject]@{ ProcessId = 202; ExecutablePath = 'C:\Synthetic\wps.exe' }
)
Assert-True (
    -not (Test-UniqueProcessList $duplicateProcess 'C:\Synthetic\wps.exe' 200)
) 'multiple processes for the same executable must not be treated as a unique target'

$wordWanted = [pscustomobject]@{
    page = 3
    paragraph = 2
    offset = 4
    scroll_percent = 55
}
$wordDocument = [pscustomobject]@{
    FullName = 'C:\Synthetic\Workspace\report.docx'
}
$wordApplication = [pscustomobject]@{
    ActiveDocument = [pscustomobject]@{
        FullName = 'C:\Synthetic\Workspace\report.docx'
    }
}
Assert-True (
    Test-WordActiveDocument $wordApplication $wordDocument
) 'the active Word document must match the selected target path'
$wordApplication.ActiveDocument = [pscustomobject]@{
    FullName = 'C:\Synthetic\Workspace\other.docx'
}
Assert-True (
    -not (Test-WordActiveDocument $wordApplication $wordDocument)
) 'a different active Word document must reject the readback'
$wordSnapshot = [pscustomobject]@{
    page = 3
    paragraphStart = 100
    selectionStart = 104
    selectionEnd = 104
    scrollPercent = 55
}
$wordMatch = Test-WordPositionReadback $wordSnapshot $wordWanted 100 104
Assert-True $wordMatch.verified 'a matching combined Word snapshot must verify'
Assert-Equal $wordMatch.detail 'word_combined_position_verified' 'combined Word detail'

$wordBadSelection = [pscustomobject]@{
    page = 3
    paragraphStart = 100
    selectionStart = 105
    selectionEnd = 105
    scrollPercent = 55
}
$wordMismatch = Test-WordPositionReadback $wordBadSelection $wordWanted 100 104
Assert-True (-not $wordMismatch.verified) 'a mismatched selected paragraph must fail'
Assert-Equal $wordMismatch.detail 'word_paragraph_unverified' 'paragraph readback detail'

$wordBadScroll = [pscustomobject]@{
    page = 3
    paragraphStart = 100
    selectionStart = 104
    selectionEnd = 104
    scrollPercent = 54
}
$scrollMismatch = Test-WordPositionReadback $wordBadScroll $wordWanted 100 104
Assert-True (-not $scrollMismatch.verified) 'a mismatched scroll position must fail'

$excelWanted = [pscustomobject]@{
    sheet = 'Budget'
    cell = 'B7'
}
$excelMatch = Test-ExcelPositionReadback `
    'C:\Synthetic\Budget.xlsx' `
    'Budget' `
    'B7' `
    'C:\Synthetic\Budget.xlsx' `
    $excelWanted.sheet `
    $excelWanted.cell
Assert-True $excelMatch.verified 'matching Excel readback must verify'

$excelMismatch = Test-ExcelPositionReadback `
    'C:\Synthetic\Budget.xlsx' `
    'Other' `
    'B7' `
    'C:\Synthetic\Budget.xlsx' `
    $excelWanted.sheet `
    $excelWanted.cell
Assert-True (-not $excelMismatch.verified) 'a different active Excel sheet must fail'

$powerPointMatch = Test-PowerPointPositionReadback `
    'C:\Synthetic\Deck.pptx' `
    2 `
    'C:\Synthetic\Deck.pptx' `
    2
Assert-True $powerPointMatch.verified 'matching PowerPoint readback must verify'

$powerPointMismatch = Test-PowerPointPositionReadback `
    'C:\Synthetic\Deck.pptx' `
    3 `
    'C:\Synthetic\Deck.pptx' `
    2
Assert-True (-not $powerPointMismatch.verified) 'a different active slide must fail'

Write-Output 'PASS: Office/WPS position helper synthetic contract'
