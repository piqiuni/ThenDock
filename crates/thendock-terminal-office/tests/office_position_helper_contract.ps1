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

$script:officeExecutable = 'C:\Synthetic\Suite\wps.exe'
$script:officeDirectory = 'C:\Synthetic\Suite'
$script:officeDocument = 'C:\Synthetic\Workspace\sample.docx'
$script:officeVersion = '12.1.0.30323'
$script:officeProcessId = 200
$script:officeCreationTime = [int64]1700000000000000200

function New-FakeDocument([string]$path) {
    return [pscustomobject]@{ FullName = $path }
}

function New-FakeOfficeApp(
    [int]$processId,
    [object[]]$documents,
    [string]$path = $script:officeDirectory
) {
    return [pscustomobject]@{
        Path = $path
        SyntheticProcessId = $processId
        Documents = @($documents)
    }
}

function New-FakeProcessRecord(
    [int]$processId,
    [int64]$creationTime,
    [string]$path = $script:officeExecutable
) {
    return [pscustomobject]@{
        ProcessId = $processId
        CreationTime = $creationTime
        ExecutablePath = $path
    }
}

function New-FakeProcessSnapshot(
    [int]$processId,
    [int64]$creationTime,
    [object[]]$processes
) {
    return [pscustomobject]@{
        ProcessId = $processId
        CreationTime = $creationTime
        Processes = @($processes)
    }
}

function Invoke-FakeTargetResolution {
    param(
        [scriptblock]$Candidates,
        [scriptblock]$Snapshots,
        [bool]$HandoffAllowed = $false,
        [bool]$VersionAllowed = $true,
        [DateTime]$Deadline = [DateTime]::MinValue,
        [int]$PollMilliseconds = 0,
        [int]$AttemptLimit = 0
    )
    if ($Deadline -eq [DateTime]::MinValue) {
        $Deadline = [DateTime]::UtcNow.AddSeconds(2)
    }
    $identityProvider = {
        param($application)
        return [pscustomobject]@{
            directory = $application.Path
            processId = $application.SyntheticProcessId
        }
    }
    $versionProvider = {
        param($suite, $executable, $version)
        return $VersionAllowed
    }.GetNewClosure()
    return Resolve-UniqueOfficeTarget `
        -ProgId 'KWPS.Application' `
        -App 'word' `
        -Suite 'wps' `
        -Executable $script:officeExecutable `
        -Document $script:officeDocument `
        -WantedProcessId $script:officeProcessId `
        -WantedCreationTime $script:officeCreationTime `
        -ApplicationVersion $script:officeVersion `
        -HandoffAllowed $HandoffAllowed `
        -Deadline $Deadline `
        -CandidateProvider $Candidates `
        -ProcessSnapshotProvider $Snapshots `
        -ApplicationIdentityProvider $identityProvider `
        -VersionProvider $versionProvider `
        -PollMilliseconds $PollMilliseconds `
        -AttemptLimit $AttemptLimit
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

$sleepingServer = $null
$shortLivedLauncher = $null
try {
    $powershellPath = (Get-Process -Id $PID).Path
    $wantedCreationTime =
        [ThenDockOfficeAutomation.NativeWindow]::GetProcessCreationTime($PID)
    $sleepCommand = [Convert]::ToBase64String(
        [Text.Encoding]::Unicode.GetBytes('Start-Sleep -Seconds 30')
    )
    $sleepingServer = Start-Process `
        -FilePath $powershellPath `
        -ArgumentList @(
            '-NoLogo',
            '-NoProfile',
            '-NonInteractive',
            '-EncodedCommand',
            $sleepCommand
        ) `
        -WindowStyle Hidden `
        -PassThru
    for ($attempt = 0; $attempt -lt 50; $attempt += 1) {
        if ([ThenDockOfficeAutomation.NativeWindow]::GetProcessCreationTime(
            $sleepingServer.Id
        ) -gt 0) {
            break
        }
        Start-Sleep -Milliseconds 50
    }

    $liveSnapshot = Get-ProcessSnapshotForTarget $powershellPath $PID
    Assert-Equal $liveSnapshot.ProcessId $PID 'the live snapshot must retain the wanted pid'
    Assert-True (
        $liveSnapshot.Processes.Count -ge 2
    ) 'the live snapshot must include another same-name process'
    Assert-Equal `
        $liveSnapshot.CreationTime `
        $wantedCreationTime `
        'enumeration of another same-name process must not replace the wanted creation time'
    $sleepingCreationTime =
        [ThenDockOfficeAutomation.NativeWindow]::GetProcessCreationTime($sleepingServer.Id)
    Assert-True (
        $liveSnapshot.CreationTime -ne $sleepingCreationTime
    ) 'the wanted process identity must not take a sibling creation time'

    $exitCommand = [Convert]::ToBase64String(
        [Text.Encoding]::Unicode.GetBytes('exit 0')
    )
    $shortLivedLauncher = Start-Process `
        -FilePath $powershellPath `
        -ArgumentList @(
            '-NoLogo',
            '-NoProfile',
            '-NonInteractive',
            '-EncodedCommand',
            $exitCommand
        ) `
        -WindowStyle Hidden `
        -PassThru
    $exitedLauncherPid = $shortLivedLauncher.Id
    Assert-True (
        $shortLivedLauncher.WaitForExit(10000)
    ) 'the synthetic short-lived launcher must exit'

    $exitedSnapshot = Get-ProcessSnapshotForTarget $powershellPath $exitedLauncherPid
    Assert-Equal `
        $exitedSnapshot.ProcessId `
        $exitedLauncherPid `
        'the exited-launcher snapshot must retain the requested pid'
    Assert-True (
        $exitedSnapshot.CreationTime -le 0
    ) "an exited launcher must not inherit a live same-name process creation time (got $($exitedSnapshot.CreationTime) for pid $exitedLauncherPid, hasExited=$($shortLivedLauncher.HasExited))"
    Assert-True (
        $exitedSnapshot.Processes.Count -ge 2
    ) 'the exited-launcher case must observe the live same-name process'
} finally {
    if ($null -ne $sleepingServer -and -not $sleepingServer.HasExited) {
        Stop-Process -Id $sleepingServer.Id -Force
    }
    if ($null -ne $shortLivedLauncher -and -not $shortLivedLauncher.HasExited) {
        Stop-Process -Id $shortLivedLauncher.Id -Force
    }
}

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

$targetDocument = New-FakeDocument $script:officeDocument
$otherDocument = New-FakeDocument 'C:\Synthetic\Workspace\other.docx'
$sameNameDocument = New-FakeDocument 'C:\Synthetic\Archive\sample.docx'
$process200 = New-FakeProcessRecord `
    $script:officeProcessId `
    $script:officeCreationTime
$process202 = New-FakeProcessRecord `
    202 `
    ([int64]1700000000000000202)
$directSnapshot = New-FakeProcessSnapshot `
    $script:officeProcessId `
    $script:officeCreationTime `
    @($process200)
$uniqueApp = New-FakeOfficeApp $script:officeProcessId @($targetDocument)
$uniqueCandidates = ({ param($progId, $document) @($uniqueApp) }).GetNewClosure()
$directSnapshots = ({ param($executable, $processId) $directSnapshot }).GetNewClosure()

$uniqueResolution = Invoke-FakeTargetResolution `
    -Candidates $uniqueCandidates `
    -Snapshots $directSnapshots
Assert-Equal $uniqueResolution.status 'unique' 'one pinned application and document must resolve'
Assert-Equal $uniqueResolution.mode 'direct' 'the launched process path must stay direct'
Assert-Equal $uniqueResolution.processId 200 'the direct resolution must bind the launched pid'

$sameNameApp = New-FakeOfficeApp $script:officeProcessId @($sameNameDocument)
$sameNameCandidates = ({ param($progId, $document) @($sameNameApp) }).GetNewClosure()
$sameNameResolution = Invoke-FakeTargetResolution `
    -Candidates $sameNameCandidates `
    -Snapshots $directSnapshots `
    -Deadline ([DateTime]::UtcNow.AddSeconds(-1))
Assert-Equal $sameNameResolution.status 'document_not_open' 'a same-name file in another directory must not resolve'

$duplicateApp = New-FakeOfficeApp `
    $script:officeProcessId `
    @($targetDocument, (New-FakeDocument $script:officeDocument))
$duplicateCandidates = ({ param($progId, $document) @($duplicateApp) }).GetNewClosure()
$duplicateResolution = Invoke-FakeTargetResolution `
    -Candidates $duplicateCandidates `
    -Snapshots $directSnapshots `
    -Deadline ([DateTime]::UtcNow.AddSeconds(-1))
Assert-Equal $duplicateResolution.status 'ambiguous_open_target' 'two matching open documents must be rejected'

$otherProcess = New-FakeProcessRecord `
    201 `
    ([int64]1700000000000000201) `
    'C:\Synthetic\Suite\wpp.exe'
$otherApp = New-FakeOfficeApp 201 @($otherDocument)
$multiAppSnapshot = New-FakeProcessSnapshot `
    $script:officeProcessId `
    $script:officeCreationTime `
    @($otherProcess, $process200)
$multiAppSnapshots = ({ param($executable, $processId) $multiAppSnapshot }).GetNewClosure()
$multiAppCandidates = ({ param($progId, $document) @($otherApp, $uniqueApp) }).GetNewClosure()
$multiAppResolution = Invoke-FakeTargetResolution `
    -Candidates $multiAppCandidates `
    -Snapshots $multiAppSnapshots
Assert-Equal $multiAppResolution.status 'unique' 'another Office instance must not displace the owned pid'
Assert-Equal `
    $multiAppResolution.application.SyntheticProcessId `
    200 `
    'only the application bound to the launched pid may be selected'

$emptyApp = New-FakeOfficeApp $script:officeProcessId @()
$lateState = [pscustomobject]@{ Calls = 0 }
$lateCandidates = ({
    param($progId, $document)
    $lateState.Calls += 1
    if ($lateState.Calls -eq 1) {
        return @($emptyApp)
    }
    return @($uniqueApp)
}).GetNewClosure()
$lateResolution = Invoke-FakeTargetResolution `
    -Candidates $lateCandidates `
    -Snapshots $directSnapshots `
    -Deadline ([DateTime]::UtcNow.AddSeconds(5))
Assert-Equal $lateResolution.status 'unique' 'a document which opens during polling must resolve'
Assert-True ($lateState.Calls -ge 2) 'resolution must retry until the target document appears'

$missingSnapshot = New-FakeProcessSnapshot $script:officeProcessId -1 @()
$disappearState = [pscustomobject]@{ Calls = 0 }
$disappearingSnapshots = ({
    param($executable, $processId)
    $disappearState.Calls += 1
    if ($disappearState.Calls -eq 1) {
        return $directSnapshot
    }
    return $missingSnapshot
}).GetNewClosure()
$emptyCandidates = ({ param($progId, $document) @($emptyApp) }).GetNewClosure()
$disappearResolution = Invoke-FakeTargetResolution `
    -Candidates $emptyCandidates `
    -Snapshots $disappearingSnapshots `
    -Deadline ([DateTime]::UtcNow.AddSeconds(5))
Assert-Equal `
    $disappearResolution.status `
    'launch_process_unverified' `
    'a launched process which exits during polling must not fall back to an unowned window'

$reusedProcessSnapshot = New-FakeProcessSnapshot `
    $script:officeProcessId `
    ([int64]1700000000000000999) `
    @((New-FakeProcessRecord $script:officeProcessId ([int64]1700000000000000999)))
$reuseState = [pscustomobject]@{ Calls = 0 }
$reusedSnapshots = ({
    param($executable, $processId)
    $reuseState.Calls += 1
    if ($reuseState.Calls -eq 1) {
        return $directSnapshot
    }
    return $reusedProcessSnapshot
}).GetNewClosure()
$reuseResolution = Invoke-FakeTargetResolution `
    -Candidates $uniqueCandidates `
    -Snapshots $reusedSnapshots
Assert-Equal `
    $reuseResolution.status `
    'launch_process_unverified' `
    'pid reuse before the returned target must be rejected'

$manyProcessSnapshot = New-FakeProcessSnapshot `
    $script:officeProcessId `
    $script:officeCreationTime `
    @($process200, $process202)
$soleState = [pscustomobject]@{ Calls = 0 }
$changingSoleSnapshots = ({
    param($executable, $processId)
    $soleState.Calls += 1
    if ($soleState.Calls -eq 1) {
        return $directSnapshot
    }
    return $manyProcessSnapshot
}).GetNewClosure()
$identitylessApp = New-FakeOfficeApp 0 @($targetDocument)
$identitylessCandidates = ({ param($progId, $document) @($identitylessApp) }).GetNewClosure()
$soleRaceResolution = Invoke-FakeTargetResolution `
    -Candidates $identitylessCandidates `
    -Snapshots $changingSoleSnapshots
Assert-Equal `
    $soleRaceResolution.status `
    'launch_process_unverified' `
    'process uniqueness must be recomputed before returning a target'
Assert-True ($soleState.Calls -ge 2) 'the unique-process check must use a fresh snapshot'

$changingState = [pscustomobject]@{ CandidateCalls = 0; ProcessCalls = 0 }
$identitylessEmpty = New-FakeOfficeApp 0 @()
$changingCandidates = ({
    param($progId, $document)
    $changingState.CandidateCalls += 1
    if ($changingState.CandidateCalls -eq 1) {
        return @($identitylessEmpty)
    }
    return @($identitylessApp)
}).GetNewClosure()
$perAttemptSnapshots = ({
    param($executable, $processId)
    $changingState.ProcessCalls += 1
    if ($changingState.ProcessCalls -eq 1) {
        return $directSnapshot
    }
    return $manyProcessSnapshot
}).GetNewClosure()
$perAttemptResolution = Invoke-FakeTargetResolution `
    -Candidates $changingCandidates `
    -Snapshots $perAttemptSnapshots `
    -Deadline ([DateTime]::UtcNow.AddSeconds(5)) `
    -PollMilliseconds 0 `
    -AttemptLimit 2
Assert-True `
    ($perAttemptResolution.status -ne 'unique') `
    'a second Office process on a later poll must invalidate sole-process identity'
Assert-True ($changingState.ProcessCalls -ge 2) 'process uniqueness must be recomputed on every poll'

$timeoutResolution = Invoke-FakeTargetResolution `
    -Candidates $emptyCandidates `
    -Snapshots $directSnapshots `
    -Deadline ([DateTime]::UtcNow.AddSeconds(-1))
Assert-Equal $timeoutResolution.status 'document_not_open' 'polling timeout must stay conservatively unverified'

$unavailableIdentityApp = New-FakeOfficeApp `
    $script:officeProcessId `
    @($targetDocument) `
    ''
$unavailableIdentityCandidates = ({
    param($progId, $document) @($unavailableIdentityApp)
}).GetNewClosure()
$unavailableIdentityResolution = Invoke-FakeTargetResolution `
    -Candidates $unavailableIdentityCandidates `
    -Snapshots $directSnapshots `
    -Deadline ([DateTime]::UtcNow.AddSeconds(-1))
Assert-Equal `
    $unavailableIdentityResolution.status `
    'application_identity_unavailable' `
    'an application without verifiable identity must degrade'

$versionResolution = Invoke-FakeTargetResolution `
    -Candidates $uniqueCandidates `
    -Snapshots $directSnapshots `
    -VersionAllowed $false `
    -Deadline ([DateTime]::UtcNow.AddSeconds(-1))
Assert-Equal `
    $versionResolution.status `
    'application_version_unverified' `
    'an unverified executable version must degrade'

$serverProcess = New-FakeProcessRecord 300 ([int64]1700000000000000300)
$missingLauncherSnapshot = New-FakeProcessSnapshot `
    $script:officeProcessId `
    -1 `
    @($serverProcess)
$serverSnapshot = New-FakeProcessSnapshot `
    300 `
    ([int64]1700000000000000300) `
    @($serverProcess)
$handoffApp = New-FakeOfficeApp 300 @($targetDocument)
$handoffCandidates = ({ param($progId, $document) @($handoffApp) }).GetNewClosure()
$handoffSnapshots = ({
    param($executable, $processId)
    if ($processId -eq 300) {
        return $serverSnapshot
    }
    return $missingLauncherSnapshot
}).GetNewClosure()
$handoffResolution = Invoke-FakeTargetResolution `
    -Candidates $handoffCandidates `
    -Snapshots $handoffSnapshots `
    -HandoffAllowed $true
Assert-Equal $handoffResolution.status 'unique' 'a proven single-instance handoff must resolve'
Assert-Equal $handoffResolution.mode 'handoff' 'the result must identify the handoff path'
Assert-Equal $handoffResolution.processId 300 'handoff must bind the verified server process'

$liveLauncherSnapshot = New-FakeProcessSnapshot `
    $script:officeProcessId `
    $script:officeCreationTime `
    @($process200, $serverProcess)
$liveLauncherHandoffSnapshots = ({
    param($executable, $processId)
    if ($processId -eq 300) {
        return $serverSnapshot
    }
    return $liveLauncherSnapshot
}).GetNewClosure()
$liveLauncherHandoff = Invoke-FakeTargetResolution `
    -Candidates $handoffCandidates `
    -Snapshots $liveLauncherHandoffSnapshots `
    -HandoffAllowed $true
Assert-Equal `
    $liveLauncherHandoff.status `
    'unique' `
    'a live bootstrap process may hand off to one verified server child'
Assert-Equal `
    $liveLauncherHandoff.mode `
    'handoff' `
    'a non-server bootstrap process must not be claimed as the COM target'
Assert-Equal `
    $liveLauncherHandoff.processId `
    300 `
    'live-launcher handoff must bind the actual server process'

$handoffDeniedResolution = Invoke-FakeTargetResolution `
    -Candidates $handoffCandidates `
    -Snapshots $handoffSnapshots `
    -HandoffAllowed $false
Assert-Equal `
    $handoffDeniedResolution.status `
    'launch_process_unverified' `
    'handoff without a known-closed preflight baseline must be rejected'

$serverProcess2 = New-FakeProcessRecord 301 ([int64]1700000000000000301)
$ambiguousServers = New-FakeProcessSnapshot `
    300 `
    ([int64]1700000000000000300) `
    @($serverProcess, $serverProcess2)
$ambiguousServerSnapshots = ({
    param($executable, $processId)
    if ($processId -eq 300) {
        return $ambiguousServers
    }
    return $missingLauncherSnapshot
}).GetNewClosure()
$ambiguousHandoff = Invoke-FakeTargetResolution `
    -Candidates $handoffCandidates `
    -Snapshots $ambiguousServerSnapshots `
    -HandoffAllowed $true
Assert-Equal `
    $ambiguousHandoff.status `
    'launch_process_unverified' `
    'multiple possible server processes must prevent handoff'

Assert-Equal `
    (Get-DocumentOpenBaselineFromCandidates @($uniqueApp) 'Documents' $script:officeDocument) `
    'known_open_or_ambiguous' `
    'a pre-existing exact document must not authorize handoff'
Assert-Equal `
    (Get-DocumentOpenBaselineFromCandidates @($otherApp) 'Documents' $script:officeDocument) `
    'known_closed' `
    'an unrelated open document may still prove the exact target closed'
Assert-Equal `
    (Get-DocumentOpenBaselineFromCandidates @($unavailableIdentityApp) 'Documents' $script:officeDocument) `
    'unknown' `
    'an unreadable application identity must not authorize handoff'

Assert-True (-not (Test-SingleOfficeWindow ([pscustomobject]@{ Count = 2 }))) `
    'multiple Office document windows must remain ambiguous'
Assert-True (Test-SingleOfficeWindow ([pscustomobject]@{ Count = 1 })) `
    'exactly one Office document window may proceed to readback'

Write-Output 'PASS: Office/WPS position helper synthetic contract'
