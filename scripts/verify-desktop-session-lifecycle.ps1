#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ThendockExe,
    [Parameter(Mandatory)][string]$OutputPath,
    [string]$CampaignId = '',
    [string]$CandidateSha256 = '',
    [string]$CandidateRevision = '',
    [string]$DeviceAlias = '',
    [string]$ModuleConfigurationSha256 = '',
    [string]$ExpectedThendockExeSha256 = '',
    [string]$ExpectedThendockUiExeSha256 = '',
    [switch]$AuthorizedDedicatedEnvironment,
    [ValidateRange(5, 120)][int]$OperationTimeoutSeconds = 30,
    [ValidateRange(20, 100)][int]$CycleCount = 20,
    [ValidateRange(100, 5000)][int]$SettleMilliseconds = 500
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')
. (Join-Path $PSScriptRoot 'desktop-session-lifecycle-common.ps1')

$script:Failures = [Collections.Generic.List[string]]::new()
$script:SeenIdentities = [Collections.Generic.HashSet[string]]::new(
    [StringComparer]::Ordinal
)
$script:ProfileClaims = [ordered]@{}

function Add-DesktopFailure {
    param([Parameter(Mandatory)][string]$Code)
    if (-not $script:Failures.Contains($Code)) {
        [void]$script:Failures.Add($Code)
    }
}

function Add-SeenObservation {
    param([AllowNull()][object]$Observation)
    if ($null -eq $Observation) { return }
    foreach ($identity in @($Observation.Identities)) {
        [void]$script:SeenIdentities.Add([string]$identity)
    }
    foreach ($claim in @($Observation.ProfileClaims)) {
        $script:ProfileClaims[[string]$claim.Name] = $claim
    }
}

function Invoke-ObservedProfileCleanup {
    param([Parameter(Mandatory)][string]$Phase)
    $claims = @($script:ProfileClaims.Values)
    if ($claims.Count -eq 0) {
        return [pscustomobject]@{
            removed = 0
            already_absent = 0
            blocked_owner_live = 0
            blocked_pid_reuse = 0
            invalid_claim = 0
            skipped_reparse = 0
        }
    }
    $cleanup = Remove-DesktopObservedProfileDirectories -Claims $claims
    foreach ($name in @(
        'blocked_owner_live', 'blocked_pid_reuse',
        'invalid_claim', 'skipped_reparse'
    )) {
        if ([int]$cleanup.$name -gt 0) {
            Add-DesktopFailure "$Phase`:$name"
        }
    }
    return $cleanup
}

function Get-PhaseStatus {
    param([AllowEmptyCollection()][string[]]$Reasons)
    if ($Reasons.Count -eq 0) { return 'PASS' }
    return 'FAIL'
}

function Add-PhaseFailures {
    param(
        [Parameter(Mandatory)][string]$Phase,
        [AllowEmptyCollection()][string[]]$Reasons
    )
    foreach ($reason in @($Reasons)) {
        Add-DesktopFailure "$Phase`:$reason"
    }
}

function Get-ObservationForJson {
    param([AllowNull()][object]$Observation)
    if ($null -eq $Observation) { return $null }
    return $Observation.Report
}

function Test-ClosedPredicate {
    param(
        [AllowNull()][object]$Observation,
        [switch]$AllowDeferredProfileReclamation
    )
    if ($null -eq $Observation) { return $false }
    $report = $Observation.Report
    $profileOk = if ($AllowDeferredProfileReclamation) {
        $null -ne $report.new_temporary_profile_directory_count -and
            $report.new_temporary_profile_directory_count -le 1
    } else {
        $report.new_temporary_profile_directory_count -eq 0
    }
    return (
        $report.ui_root_process_count -eq 0 -and
        $report.webview_process_count -eq 0 -and
        $report.visible_window_counts.main -eq 0 -and
        $report.visible_window_counts.quick_search -eq 0 -and
        $report.visible_window_counts.other -eq 0 -and
        $report.managed_listener_count -eq 0 -and
        $profileOk
    )
}

function Test-OpenPredicate {
    param(
        [AllowNull()][object]$Observation,
        [int]$Main = 0,
        [int]$Quick = 0,
        [string[]]$UiIdentities = @()
    )
    if ($null -eq $Observation) { return $false }
    $report = $Observation.Report
    $sameUi = $true
    if ($UiIdentities.Count -gt 0) {
        $expected = (($UiIdentities | Sort-Object) -join '|')
        $actual = ((@($Observation.UiIdentities) | Sort-Object) -join '|')
        $sameUi = $expected -ceq $actual
    }
    return (
        $report.tray_root_alive -and
        $report.ui_root_process_count -eq 1 -and
        $report.webview_process_count -ge 1 -and
        $report.visible_window_counts.main -eq $Main -and
        $report.visible_window_counts.quick_search -eq $Quick -and
        $report.visible_window_counts.other -eq 0 -and
        $report.managed_listener_count -eq 1 -and
        $report.new_temporary_profile_directory_count -eq 1 -and
        $sameUi
    )
}

function Initialize-IsolatedTrayGrant {
    param(
        [Parameter(Mandatory)][string]$Executable,
        [Parameter(Mandatory)][string]$DataDirectory,
        [int]$TimeoutSeconds = 30
    )
    $startInfo = [Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $Executable
    $startInfo.WorkingDirectory = Split-Path -Parent $Executable
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    foreach ($argument in @(
        '--data-dir', $DataDirectory, 'grant',
        '--bootstrap-admin', '--agent-id', 'verify',
        '--permission', 'manage,search_metadata', '--json'
    )) {
        [void]$startInfo.ArgumentList.Add($argument)
    }
    $startInfo.Environment['THENDOCK_DATA_DIR'] = $DataDirectory
    $startInfo.Environment['THENDOCK_KEY_PROVIDER'] = 'dpapi'
    [void]$startInfo.Environment.Remove('THENDOCK_ALLOW_FAST_KDF')
    [void]$startInfo.Environment.Remove('THENDOCK_TEST_FAST_KDF')
    [void]$startInfo.Environment.Remove('THENDOCK_PASSPHRASE')
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $startInfo
    if (-not $process.Start()) {
        throw 'tray_grant_process_start_failed'
    }
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    try {
        if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
            try { $process.Kill($true) } catch {}
            [void]$process.WaitForExit(5000)
            throw 'tray_grant_timeout'
        }
        $null = $stdoutTask.GetAwaiter().GetResult()
        $null = $stderrTask.GetAwaiter().GetResult()
        if ($process.ExitCode -ne 0) {
            throw 'tray_grant_bootstrap_failed'
        }
    } finally {
        $process.Dispose()
    }
}

function Start-IsolatedTray {
    param(
        [Parameter(Mandatory)][string]$Executable,
        [Parameter(Mandatory)][string]$DataDirectory
    )
    $startInfo = [Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $Executable
    $startInfo.WorkingDirectory = Split-Path -Parent $Executable
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    foreach ($argument in @(
        '--data-dir', $DataDirectory, 'tray',
        '--bind', '127.0.0.1:0', '--agent-id', 'verify'
    )) {
        [void]$startInfo.ArgumentList.Add($argument)
    }
    $startInfo.Environment['THENDOCK_DATA_DIR'] = $DataDirectory
    $startInfo.Environment['THENDOCK_KEY_PROVIDER'] = 'dpapi'
    [void]$startInfo.Environment.Remove('THENDOCK_ALLOW_FAST_KDF')
    [void]$startInfo.Environment.Remove('THENDOCK_TEST_FAST_KDF')
    [void]$startInfo.Environment.Remove('THENDOCK_PASSPHRASE')
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $startInfo
    if (-not $process.Start()) {
        throw 'tray_process_start_failed'
    }
    $process | Add-Member -NotePropertyName StandardOutputDrain `
        -NotePropertyValue $process.StandardOutput.ReadToEndAsync()
    $process | Add-Member -NotePropertyName StandardErrorDrain `
        -NotePropertyValue $process.StandardError.ReadToEndAsync()
    return $process
}

function Wait-TrayWindow {
    param(
        [Parameter(Mandatory)][Diagnostics.Process]$Process,
        [Parameter(Mandatory)][int]$TimeoutSeconds
    )
    Initialize-ThenDockDesktopLifecycleNative
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    do {
        if ($Process.HasExited) { return [long]0 }
        $handle = [ThenDockDesktopLifecycleNative]::FindTrayWindow($Process.Id)
        if ($handle -ne 0) { return [long]$handle }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    return [long]0
}

function Wait-ProcessExitBounded {
    param(
        [Parameter(Mandatory)][Diagnostics.Process]$Process,
        [Parameter(Mandatory)][int]$TimeoutSeconds
    )
    if ($Process.WaitForExit($TimeoutSeconds * 1000)) { return $true }
    return $false
}

function Close-ObservedUi {
    param([Parameter(Mandatory)]$Observation)
    Initialize-ThenDockDesktopLifecycleNative
    $posted = 0
    foreach ($handle in @(
        @($Observation.MainHandles) + @($Observation.QuickHandles)
    )) {
        if ([long]$handle -eq 0) { continue }
        if ([ThenDockDesktopLifecycleNative]::PostClose([long]$handle)) {
            $posted++
        }
    }
    return $posted
}

function New-EmptyBlockedReport {
    param([bool]$Authorized)
    return [ordered]@{
        schema_version = 1
        kind = 'thendock.desktop_session_lifecycle'
        data_origin = 'authorized_desktop_harness'
        authorized_dedicated_environment = $Authorized
        status = if ($Authorized) { 'FAIL' } else { 'BLOCKED' }
        real_acceptance_claimed = $false
        automated_desktop_lifecycle_claimed = $false
        manual_requirements_claimed = $false
        authorization_reason = if ($Authorized) { $null } else { 'explicit_dedicated_environment_authorization_required' }
        candidate_binding = $null
        environment = $null
        started_at_utc = [DateTimeOffset]::UtcNow.ToString('o')
        ended_at_utc = $null
        failures = @()
        phases = [ordered]@{}
        cycles = @()
        summary = [ordered]@{
            completed_cycles = 0
            passed_cycles = 0
            required_cycles = 20
        }
        limitations = @(
            'Automated window/session lifecycle only; it does not replace the separately authorized Microsoft Pinyin, multi-display DPI, native-theme, soft-rendering, or full #57 acceptance.'
        )
    }
}

function Get-DesktopEnvironmentFacts {
    $facts = [ordered]@{
        windows_build = [Environment]::OSVersion.Version.Build
        processor_architecture = $null
        logical_processors = [Environment]::ProcessorCount
        webview2_runtime_version = $null
    }
    foreach ($architecture in @('AMD64', 'ARM64', 'X86')) {
        if ($env:PROCESSOR_ARCHITECTURE -ieq $architecture) {
            $facts.processor_architecture = $architecture
            break
        }
    }
    $webViewClient = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    foreach ($registryPath in @(
        "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$webViewClient",
        "HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$webViewClient",
        "HKCU:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$webViewClient"
    )) {
        try {
            $value = (Get-ItemProperty -LiteralPath $registryPath -Name pv -ErrorAction Stop).pv
            if ([string]$value -match '^\d+\.\d+\.\d+\.\d+$') {
                $facts.webview2_runtime_version = [string]$value
                break
            }
        } catch {}
    }
    return $facts
}

function Get-DesktopFileSha256 {
    param([Parameter(Mandatory)][string]$Path)
    $hash = Get-FileHash -LiteralPath $Path -Algorithm SHA256 -ErrorAction Stop
    return $hash.Hash.ToLowerInvariant()
}

try {
    $resolvedOutput = Resolve-SafeOutputPath -Path $OutputPath
} catch {
    [Console]::Error.WriteLine('error: OutputPath failed validation before any desktop operation.')
    exit 2
}

if (-not $IsWindows) {
    [Console]::Error.WriteLine('error: desktop session lifecycle acceptance requires Windows.')
    exit 2
}

if (-not $AuthorizedDedicatedEnvironment) {
    $blocked = New-EmptyBlockedReport -Authorized $false
    $blocked.ended_at_utc = [DateTimeOffset]::UtcNow.ToString('o')
    try {
        Write-SafeJson -ResolvedPath $resolvedOutput -Value $blocked
    } catch {
        [Console]::Error.WriteLine('error: blocked report output failed validation.')
        exit 2
    }
    Write-Output 'BLOCKED: explicit AuthorizedDedicatedEnvironment is required; no tray or UI process was started.'
    exit 4
}

try {
    $campaign = New-WindowsBetaCampaignContext `
        -CampaignId $CampaignId `
        -CandidateSha256 $CandidateSha256 `
        -CandidateRevision $CandidateRevision `
        -DeviceAlias $DeviceAlias `
        -ModuleConfigurationSha256 $ModuleConfigurationSha256 `
        -Required `
        -AuthorizedDedicatedEnvironment
    $resolvedExe = Resolve-SafeOutputPath -Path $ThendockExe
    if (-not (Test-Path -LiteralPath $resolvedExe -PathType Leaf) -or
        [IO.Path]::GetExtension($resolvedExe) -ine '.exe') {
        throw 'ThendockExe must name an existing .exe file.'
    }
    $uiExe = Resolve-SafeOutputPath -Path (
        Join-Path (Split-Path -Parent $resolvedExe) 'thendock-ui.exe'
    )
    if (-not (Test-Path -LiteralPath $uiExe -PathType Leaf)) {
        throw 'thendock-ui.exe must exist beside ThendockExe.'
    }
    if ($resolvedOutput -ieq $resolvedExe -or $resolvedOutput -ieq $uiExe) {
        throw 'OutputPath cannot overwrite a candidate executable.'
    }
    if ($ExpectedThendockExeSha256 -notmatch '^[0-9A-Fa-f]{64}$' -or
        $ExpectedThendockUiExeSha256 -notmatch '^[0-9A-Fa-f]{64}$') {
        throw 'expected launched executable SHA-256 values are required.'
    }
    $actualThendockSha256 = Get-DesktopFileSha256 -Path $resolvedExe
    $actualUiSha256 = Get-DesktopFileSha256 -Path $uiExe
    if ($actualThendockSha256 -ne $ExpectedThendockExeSha256.ToLowerInvariant() -or
        $actualUiSha256 -ne $ExpectedThendockUiExeSha256.ToLowerInvariant()) {
        throw 'launched executable hash does not match the expected candidate binding.'
    }
} catch {
    [Console]::Error.WriteLine('error: invalid executable, campaign binding, or output path.')
    exit 2
}

$startedAt = [DateTimeOffset]::UtcNow
$report = New-EmptyBlockedReport -Authorized $true
$report.status = 'FAIL'
$report.candidate_binding = $campaign
$report.candidate_binding['launched_binaries_verified'] = $true
$report.candidate_binding['launched_binaries'] = @(
    [ordered]@{
        basename = [IO.Path]::GetFileName($resolvedExe)
        sha256 = $actualThendockSha256
    },
    [ordered]@{
        basename = [IO.Path]::GetFileName($uiExe)
        sha256 = $actualUiSha256
    }
)
$report.started_at_utc = $startedAt.ToString('o')
$report.summary.required_cycles = $CycleCount
$report.environment = Get-DesktopEnvironmentFacts
$report.limitations = @(
    'Automated window/session lifecycle only; it does not replace the separately authorized Microsoft Pinyin, multi-display DPI, native-theme, soft-rendering, or full #57 acceptance.',
    'Credentials and session endpoints are never read into or written by this harness; only listener ports and sanitized counts are recorded.',
    'Dedicated VRAM is read from GPU Process Memory counters and may be unavailable on unsupported drivers; an unavailable required metric is a FAIL, never zero.',
    'CandidateSha256 is the caller-declared package campaign identifier; the actual launched executable hashes are independently verified and recorded.'
)

$initialProfiles = @()
$tempDataDirectory = $null
$trayProcess = $null
$trayHandle = [long]0
$rootIdentity = ''
$coldBaseline = $null
$harnessCleanup = [ordered]@{
    attempted = $false
    profiles_removed = 0
    temporary_data_removed = $false
    final_cleanup_processes_stopped = 0
    cleanup_identity_mismatches_rejected = 0
}

$initialExternalForeground = [long]0
try {
    Initialize-ThenDockDesktopLifecycleNative
    $initialExternalForeground = [ThenDockDesktopLifecycleNative]::GetForegroundWindowHandle()
    $initialProfiles = @(Get-DesktopTemporaryProfileNameSet)
    $tempToken = [guid]::NewGuid().ToString('N')
    $tempDataPath = Join-Path ([IO.Path]::GetTempPath()) "thendock-desktop-acceptance-$tempToken"
    $tempDataDirectory = Resolve-SafeDirectoryPath -Path $tempDataPath

    Initialize-IsolatedTrayGrant `
        -Executable $resolvedExe `
        -DataDirectory $tempDataDirectory `
        -TimeoutSeconds $OperationTimeoutSeconds

    $trayProcess = Start-IsolatedTray -Executable $resolvedExe -DataDirectory $tempDataDirectory
    $rootIdentity = Get-DesktopRootIdentity -ProcessId $trayProcess.Id
    if ([string]::IsNullOrEmpty($rootIdentity)) {
        Add-DesktopFailure 'tray_start:root_identity_unavailable'
        throw 'tray_root_identity_unavailable'
    }
    [void]$script:SeenIdentities.Add($rootIdentity)
    $trayHandle = Wait-TrayWindow -Process $trayProcess -TimeoutSeconds $OperationTimeoutSeconds
    if ($trayHandle -eq 0) {
        Add-DesktopFailure 'tray_start:tray_window_not_ready'
        throw 'tray_window_not_ready'
    }

    $cold = Get-DesktopSessionObservation `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $cold
    $coldFailures = @(
        Get-DesktopClosedFailures -Observation $cold -ExpectTrayRoot $true
    )
    Add-PhaseFailures -Phase 'cold_start' -Reasons $coldFailures
    $report.phases.cold_start = [ordered]@{
        status = Get-PhaseStatus -Reasons $coldFailures
        observation = $cold.Report
        failures = $coldFailures
        expected = 'tray process only; no managed listener, UI process, window, or temporary profile'
    }
    if ($coldFailures.Count -gt 0) { throw 'cold_start_failed' }
    $coldBaseline = $cold

    $posted = [ThenDockDesktopLifecycleNative]::PostTrayOpen($trayHandle)
    if (-not $posted) { Add-DesktopFailure 'tray_open:post_failed' }
    $firstOpen = Wait-DesktopObservation `
        -Predicate { param($o) Test-OpenPredicate -Observation $o -Main 1 -Quick 0 } `
        -TimeoutSeconds $OperationTimeoutSeconds `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities $cold.Identities `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $firstOpen
    $firstOpenFailures = @()
    if ($null -eq $firstOpen) {
        $firstOpenFailures += 'observation_unavailable'
    } else {
        $firstOpenFailures += @(
            Get-DesktopOpenFailures -Observation $firstOpen `
                -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 0 -RequireWebView2
        )
    }
    Add-PhaseFailures -Phase 'tray_open' -Reasons $firstOpenFailures
    $report.phases.tray_open = [ordered]@{
        status = Get-PhaseStatus -Reasons $firstOpenFailures
        posted = [bool]$posted
        observation = Get-ObservationForJson $firstOpen
        failures = $firstOpenFailures
    }
    if ($null -eq $firstOpen -or $firstOpenFailures.Count -gt 0) {
        throw 'tray_open_failed'
    }
    $firstUi = @($firstOpen.UiIdentities)

    $posted = [ThenDockDesktopLifecycleNative]::PostTrayOpen($trayHandle)
    Start-Sleep -Milliseconds $SettleMilliseconds
    $repeated = Get-DesktopSessionObservation `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities $firstOpen.Identities `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $repeated
    $repeatedFailures = @(
        Get-DesktopOpenFailures -Observation $repeated `
            -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 0
        Test-DesktopReuseObservation -First $firstOpen -Reused $repeated
    )
    Add-PhaseFailures -Phase 'tray_reuse' -Reasons $repeatedFailures
    $report.phases.tray_reuse = [ordered]@{
        status = Get-PhaseStatus -Reasons $repeatedFailures
        posted = [bool]$posted
        observation = $repeated.Report
        failures = $repeatedFailures
    }

    if ($initialExternalForeground -ne 0 -and
        @($repeated.ProcessIds).Contains([ThenDockDesktopLifecycleNative]::GetForegroundProcessId())) {
        [void][ThenDockDesktopLifecycleNative]::RestoreForegroundWindow($initialExternalForeground)
        Start-Sleep -Milliseconds 200
    }
    $foregroundPid = [ThenDockDesktopLifecycleNative]::GetForegroundProcessId()
    $foregroundExternal = -not @($repeated.ProcessIds).Contains($foregroundPid)
    [ThenDockDesktopLifecycleNative]::SendQuickSearchHotkey()
    $hotkey = Wait-DesktopObservation `
        -Predicate {
            param($o)
            Test-OpenPredicate -Observation $o -Main 1 -Quick 1 -UiIdentities $firstUi
        } `
        -TimeoutSeconds $OperationTimeoutSeconds `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities $repeated.Identities `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $hotkey
    $hotkeyFailures = @()
    if ($null -eq $hotkey) {
        $hotkeyFailures += 'observation_unavailable'
    } else {
        $hotkeyFailures += @(
            Get-DesktopOpenFailures -Observation $hotkey `
                -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 1
            Test-DesktopReuseObservation -First $firstOpen -Reused $hotkey `
                -Roles @('main')
        )
    }
    if (-not $foregroundExternal) {
        $hotkeyFailures += 'cross_app_foreground_not_verified'
    }
    Add-PhaseFailures -Phase 'hotkey_open' -Reasons $hotkeyFailures
    $report.phases.hotkey_open = [ordered]@{
        status = Get-PhaseStatus -Reasons $hotkeyFailures
        foreground_was_external = [bool]$foregroundExternal
        observation = Get-ObservationForJson $hotkey
        failures = $hotkeyFailures
    }
    if ($null -eq $hotkey) { throw 'hotkey_open_observation_unavailable' }

    [ThenDockDesktopLifecycleNative]::SendQuickSearchHotkey()
    Start-Sleep -Milliseconds $SettleMilliseconds
    $hotkeyRepeated = Get-DesktopSessionObservation `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities $hotkey.Identities `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $hotkeyRepeated
    $hotkeyRepeatedFailures = @(
        Get-DesktopOpenFailures -Observation $hotkeyRepeated `
            -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 1
        Test-DesktopReuseObservation -First $hotkey -Reused $hotkeyRepeated `
            -Roles @('main', 'quick_search')
    )
    Add-PhaseFailures -Phase 'hotkey_reuse' -Reasons $hotkeyRepeatedFailures
    $report.phases.hotkey_reuse = [ordered]@{
        status = Get-PhaseStatus -Reasons $hotkeyRepeatedFailures
        observation = $hotkeyRepeated.Report
        failures = $hotkeyRepeatedFailures
    }

    $quickHandles = @($hotkeyRepeated.QuickHandles)
    if ($quickHandles.Count -ne 1) {
        Add-DesktopFailure 'quick_search_close:window_handle_not_unique'
    }
    foreach ($handle in $quickHandles) {
        [void][ThenDockDesktopLifecycleNative]::PostClose([long]$handle)
    }
    $quickClosed = Wait-DesktopObservation `
        -Predicate {
            param($o)
            Test-OpenPredicate -Observation $o -Main 1 -Quick 0 -UiIdentities $firstUi
        } `
        -TimeoutSeconds $OperationTimeoutSeconds `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities $hotkeyRepeated.Identities `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $quickClosed
    $quickClosedFailures = @()
    if ($null -eq $quickClosed) {
        $quickClosedFailures += 'observation_unavailable'
    } else {
        $quickClosedFailures += @(
            Get-DesktopOpenFailures -Observation $quickClosed `
                -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 0
            Test-DesktopReuseObservation -First $firstOpen -Reused $quickClosed
        )
    }
    Add-PhaseFailures -Phase 'quick_search_close' -Reasons $quickClosedFailures
    $report.phases.quick_search_close = [ordered]@{
        status = Get-PhaseStatus -Reasons $quickClosedFailures
        observation = Get-ObservationForJson $quickClosed
        failures = $quickClosedFailures
    }
    if ($null -eq $quickClosed) { throw 'quick_search_close_observation_unavailable' }

    $postedCloseCount = Close-ObservedUi -Observation $quickClosed
    if ($postedCloseCount -lt 1) {
        Add-DesktopFailure 'graceful_close:close_message_not_posted'
    }
    $graceful = Wait-DesktopObservation `
        -Predicate { param($o) Test-ClosedPredicate -Observation $o } `
        -TimeoutSeconds $OperationTimeoutSeconds `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities $quickClosed.Identities `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $graceful
    $gracefulFailures = @()
    if ($null -eq $graceful) {
        $gracefulFailures += 'observation_unavailable'
    } else {
        $gracefulFailures += @(
            Get-DesktopClosedFailures -Observation $graceful `
                -ExpectTrayRoot $true -ColdBaseline $coldBaseline.Report
        )
    }
    Add-PhaseFailures -Phase 'graceful_close' -Reasons $gracefulFailures
    $report.phases.graceful_close = [ordered]@{
        status = Get-PhaseStatus -Reasons $gracefulFailures
        observation = Get-ObservationForJson $graceful
        failures = $gracefulFailures
    }
    if ($null -eq $graceful) { throw 'graceful_close_observation_unavailable' }

    if ($gracefulFailures.Count -gt 0) {
        $residualIdentities = @(
            $graceful.Identities | Where-Object { $_ -cne $rootIdentity }
        )
        if ($residualIdentities.Count -gt 0) {
            [void](Stop-DesktopOwnedIdentities -Identities $residualIdentities -Force)
            Start-Sleep -Milliseconds $SettleMilliseconds
            [void](Invoke-ObservedProfileCleanup -Phase 'graceful_close_cleanup')
        }
    }

    [void][ThenDockDesktopLifecycleNative]::PostTrayOpen($trayHandle)
    $uiCrashOpen = Wait-DesktopObservation `
        -Predicate { param($o) Test-OpenPredicate -Observation $o -Main 1 -Quick 0 } `
        -TimeoutSeconds $OperationTimeoutSeconds `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities $graceful.Identities `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $uiCrashOpen
    $uiCrashFailures = @()
    $uiCrashAfter = $null
    if ($null -eq $uiCrashOpen) {
        $uiCrashFailures += 'open_observation_unavailable'
    } else {
        $uiCrashFailures += @(
            Get-DesktopOpenFailures -Observation $uiCrashOpen `
                -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 0 -RequireWebView2
        )
    }
    if ($null -ne $uiCrashOpen -and $uiCrashFailures.Count -eq 0) {
        [void](Stop-DesktopOwnedIdentities -Identities $uiCrashOpen.UiIdentities -Force)
        $uiCrashAfter = Wait-DesktopObservation `
            -Predicate { param($o) Test-ClosedPredicate -Observation $o } `
            -TimeoutSeconds $OperationTimeoutSeconds `
            -RootProcessId $trayProcess.Id `
            -RootIdentity $rootIdentity `
            -KnownOwnedIdentities $uiCrashOpen.Identities `
            -InitialProfileNames $initialProfiles
        Add-SeenObservation $uiCrashAfter
        if ($null -eq $uiCrashAfter) {
            $uiCrashFailures += 'post_crash_observation_unavailable'
        } else {
            $uiCrashFailures += @(
                Get-DesktopClosedFailures -Observation $uiCrashAfter `
                    -ExpectTrayRoot $true -ColdBaseline $coldBaseline.Report
            )
        }
        if ($null -ne $uiCrashAfter -and -not (Test-ClosedPredicate -Observation $uiCrashAfter)) {
            $residualIdentities = @(
                $uiCrashAfter.Identities | Where-Object { $_ -cne $rootIdentity }
            )
            if ($residualIdentities.Count -gt 0) {
                [void](Stop-DesktopOwnedIdentities -Identities $residualIdentities -Force)
                $report.phases.ui_crash_harness_cleanup_required = $true
                Start-Sleep -Milliseconds $SettleMilliseconds
                [void](Invoke-ObservedProfileCleanup -Phase 'ui_crash_cleanup')
            }
        }
    }
    Add-PhaseFailures -Phase 'ui_crash' -Reasons $uiCrashFailures
    $report.phases.ui_crash = [ordered]@{
        status = Get-PhaseStatus -Reasons $uiCrashFailures
        observation = Get-ObservationForJson $uiCrashAfter
        failures = $uiCrashFailures
        scope = 'run-owned thendock-ui.exe root force-terminated while tray host remained alive'
    }

    $afterUiCrash = Get-DesktopSessionObservation `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities @() `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $afterUiCrash
    if (-not $afterUiCrash.Report.tray_root_alive) {
        Add-DesktopFailure 'ui_crash:tray_did_not_survive_ui_crash'
    }

    [void][ThenDockDesktopLifecycleNative]::PostTrayOpen($trayHandle)
    $restartAfterUiCrash = Wait-DesktopObservation `
        -Predicate { param($o) Test-OpenPredicate -Observation $o -Main 1 -Quick 0 } `
        -TimeoutSeconds $OperationTimeoutSeconds `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities $afterUiCrash.Identities `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $restartAfterUiCrash
    $restartAfterUiCrashFailures = @()
    if ($null -eq $restartAfterUiCrash) {
        $restartAfterUiCrashFailures += 'observation_unavailable'
    } else {
        $restartAfterUiCrashFailures += @(
            Get-DesktopOpenFailures -Observation $restartAfterUiCrash `
                -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 0 -RequireWebView2
        )
        [void](Close-ObservedUi -Observation $restartAfterUiCrash)
        $restartedClosed = Wait-DesktopObservation `
            -Predicate { param($o) Test-ClosedPredicate -Observation $o } `
            -TimeoutSeconds $OperationTimeoutSeconds `
            -RootProcessId $trayProcess.Id `
            -RootIdentity $rootIdentity `
            -KnownOwnedIdentities $restartAfterUiCrash.Identities `
            -InitialProfileNames $initialProfiles
        Add-SeenObservation $restartedClosed
        if ($null -eq $restartedClosed) {
            $restartAfterUiCrashFailures += 'close_observation_unavailable'
        } else {
            $restartAfterUiCrashFailures += @(
                Get-DesktopClosedFailures -Observation $restartedClosed `
                    -ExpectTrayRoot $true -ColdBaseline $coldBaseline.Report
            )
        }
    }
    Add-PhaseFailures -Phase 'restart_after_ui_crash' -Reasons $restartAfterUiCrashFailures
    $report.phases.restart_after_ui_crash = [ordered]@{
        status = Get-PhaseStatus -Reasons $restartAfterUiCrashFailures
        observation = Get-ObservationForJson $restartAfterUiCrash
        failures = $restartAfterUiCrashFailures
    }

    [void][ThenDockDesktopLifecycleNative]::PostTrayOpen($trayHandle)
    $hostCrashOpen = Wait-DesktopObservation `
        -Predicate { param($o) Test-OpenPredicate -Observation $o -Main 1 -Quick 0 } `
        -TimeoutSeconds $OperationTimeoutSeconds `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities @() `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $hostCrashOpen
    $hostCrashFailures = @()
    if ($null -eq $hostCrashOpen) {
        $hostCrashFailures += 'open_observation_unavailable'
    } else {
        $hostCrashFailures += @(
            Get-DesktopOpenFailures -Observation $hostCrashOpen `
                -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 0 -RequireWebView2
        )
    }
    $hostCrashAfter = $null
    if ($null -ne $hostCrashOpen -and $hostCrashFailures.Count -eq 0) {
        [void](Stop-DesktopOwnedIdentities -Identities @($rootIdentity) -Force)
        $hostCrashAfter = Wait-DesktopObservation `
            -Predicate { param($o) Test-ClosedPredicate -Observation $o -AllowDeferredProfileReclamation } `
            -TimeoutSeconds $OperationTimeoutSeconds `
            -RootProcessId $trayProcess.Id `
            -RootIdentity $rootIdentity `
            -KnownOwnedIdentities $hostCrashOpen.Identities `
            -InitialProfileNames $initialProfiles
        Add-SeenObservation $hostCrashAfter
        if ($null -eq $hostCrashAfter) {
            $hostCrashFailures += 'post_crash_observation_unavailable'
        } else {
            $hostCrashFailures += @(
                Get-DesktopClosedFailures -Observation $hostCrashAfter `
                    -ExpectTrayRoot $false -ColdBaseline $coldBaseline.Report `
                    -AllowDeferredProfileReclamation
            )
        }
        if ($null -ne $hostCrashAfter -and
            -not (Test-ClosedPredicate -Observation $hostCrashAfter -AllowDeferredProfileReclamation)) {
            $residualIdentities = @($hostCrashAfter.Identities)
            if ($residualIdentities.Count -gt 0) {
                [void](Stop-DesktopOwnedIdentities -Identities $residualIdentities -Force)
                $report.phases.host_crash_harness_cleanup_required = $true
                Start-Sleep -Milliseconds $SettleMilliseconds
                [void](Invoke-ObservedProfileCleanup -Phase 'host_crash_cleanup')
            }
        }
    }
    Add-PhaseFailures -Phase 'host_crash' -Reasons $hostCrashFailures
    $report.phases.host_crash = [ordered]@{
        status = Get-PhaseStatus -Reasons $hostCrashFailures
        observation = Get-ObservationForJson $hostCrashAfter
        failures = $hostCrashFailures
        scope = 'run-owned tray root force-terminated while UI session was open; kernel KillOnCloseJob terminates all processes immediately while the single crashed UI temporary profile is verified reclaimed by thendock.exe tray on restart_after_host_crash'
    }

    $trayProcess = Start-IsolatedTray -Executable $resolvedExe -DataDirectory $tempDataDirectory
    $rootIdentity = Get-DesktopRootIdentity -ProcessId $trayProcess.Id
    if ([string]::IsNullOrEmpty($rootIdentity)) {
        Add-DesktopFailure 'restart_after_host_crash:root_identity_unavailable'
        throw 'restart_after_host_crash_identity_unavailable'
    }
    [void]$script:SeenIdentities.Add($rootIdentity)
    $trayHandle = Wait-TrayWindow -Process $trayProcess -TimeoutSeconds $OperationTimeoutSeconds
    if ($trayHandle -eq 0) {
        Add-DesktopFailure 'restart_after_host_crash:tray_window_not_ready'
        throw 'restart_after_host_crash_failed'
    }
    $restartedTray = Get-DesktopSessionObservation `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities @() `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $restartedTray
    $restartedTrayFailures = @(
        Get-DesktopClosedFailures -Observation $restartedTray `
            -ExpectTrayRoot $true -ColdBaseline $coldBaseline.Report
    )
    Add-PhaseFailures -Phase 'restart_after_host_crash' -Reasons $restartedTrayFailures
    $report.phases.restart_after_host_crash = [ordered]@{
        status = Get-PhaseStatus -Reasons $restartedTrayFailures
        observation = $restartedTray.Report
        failures = $restartedTrayFailures
    }
    if ($restartedTrayFailures.Count -gt 0) { throw 'restarted_tray_not_clean' }

    $cycles = [Collections.Generic.List[object]]::new()
    $passedCycles = 0
    $knownForCycles = @($restartedTray.Identities)
    for ($round = 1; $round -le $CycleCount; $round++) {
        $openAction = if (($round % 2) -eq 1) { 'tray' } else { 'hotkey' }
        $expectedMain = if ($openAction -eq 'tray') { 1 } else { 0 }
        $expectedQuick = if ($openAction -eq 'tray') { 0 } else { 1 }
        $cycleFailures = [Collections.Generic.List[string]]::new()

        $before = Get-DesktopSessionObservation `
            -RootProcessId $trayProcess.Id `
            -RootIdentity $rootIdentity `
            -KnownOwnedIdentities $knownForCycles `
            -InitialProfileNames $initialProfiles
        Add-SeenObservation $before
        $knownForCycles = @($before.Identities)
        $beforeFailures = @(
            Get-DesktopClosedFailures -Observation $before `
                -ExpectTrayRoot $true -ColdBaseline $coldBaseline.Report
        )
        foreach ($reason in $beforeFailures) { $cycleFailures.Add("before:$reason") }

        if ($openAction -eq 'tray') {
            if (-not [ThenDockDesktopLifecycleNative]::PostTrayOpen($trayHandle)) {
                $cycleFailures.Add('open:post_failed')
            }
        } else {
            [ThenDockDesktopLifecycleNative]::SendQuickSearchHotkey()
        }
        $opened = Wait-DesktopObservation `
            -Predicate {
                param($o)
                Test-OpenPredicate -Observation $o -Main $expectedMain -Quick $expectedQuick
            } `
            -TimeoutSeconds $OperationTimeoutSeconds `
            -RootProcessId $trayProcess.Id `
            -RootIdentity $rootIdentity `
            -KnownOwnedIdentities $knownForCycles `
            -InitialProfileNames $initialProfiles
        Add-SeenObservation $opened
        if ($null -eq $opened) {
            $cycleFailures.Add('open:observation_unavailable')
        } else {
            $knownForCycles = @($opened.Identities)
            $openFailures = @(
                Get-DesktopOpenFailures -Observation $opened `
                    -ExpectedMainWindows $expectedMain `
                    -ExpectedQuickSearchWindows $expectedQuick `
                    -RequireWebView2
            )
            foreach ($reason in $openFailures) { $cycleFailures.Add("open:$reason") }
        }

        $closed = $null
        if ($null -ne $opened) {
            [void](Close-ObservedUi -Observation $opened)
            $closed = Wait-DesktopObservation `
                -Predicate { param($o) Test-ClosedPredicate -Observation $o } `
                -TimeoutSeconds $OperationTimeoutSeconds `
                -RootProcessId $trayProcess.Id `
                -RootIdentity $rootIdentity `
                -KnownOwnedIdentities $knownForCycles `
                -InitialProfileNames $initialProfiles
            Add-SeenObservation $closed
            if ($null -eq $closed) {
                $cycleFailures.Add('close:observation_unavailable')
            } else {
                $knownForCycles = @($closed.Identities)
                $closedFailures = @(
                    Get-DesktopClosedFailures -Observation $closed `
                        -ExpectTrayRoot $true -ColdBaseline $coldBaseline.Report
                )
                foreach ($reason in $closedFailures) {
                    $cycleFailures.Add("close:$reason")
                }
            }
        }

        if ($cycleFailures.Count -gt 0 -and $null -ne $closed) {
            $residual = @($closed.Identities | Where-Object { $_ -cne $rootIdentity })
            if ($residual.Count -gt 0) {
                [void](Stop-DesktopOwnedIdentities -Identities $residual -Force)
                Start-Sleep -Milliseconds $SettleMilliseconds
                [void](Invoke-ObservedProfileCleanup -Phase "cycle_$round`_cleanup")
                $cleanupObservation = Get-DesktopSessionObservation `
                    -RootProcessId $trayProcess.Id `
                    -RootIdentity $rootIdentity `
                    -KnownOwnedIdentities @($rootIdentity) `
                    -InitialProfileNames $initialProfiles
                Add-SeenObservation $cleanupObservation
                $knownForCycles = @($cleanupObservation.Identities)
            }
        }

        $delta = $null
        if ($null -ne $opened -and $null -ne $closed) {
            $handleDelta = if ($null -ne $closed.Report.handle_count -and
                $null -ne $before.Report.handle_count) {
                [int]$closed.Report.handle_count - [int]$before.Report.handle_count
            } else {
                $null
            }
            $workingSetDelta = if ($null -ne $closed.Report.private_working_set_mb -and
                $null -ne $before.Report.private_working_set_mb) {
                [Math]::Round(
                    [double]$closed.Report.private_working_set_mb -
                        [double]$before.Report.private_working_set_mb, 3
                )
            } else {
                $null
            }
            $vramDelta = if ($null -ne $closed.Report.dedicated_vram_mb -and
                $null -ne $before.Report.dedicated_vram_mb) {
                [Math]::Round(
                    [double]$closed.Report.dedicated_vram_mb -
                        [double]$before.Report.dedicated_vram_mb, 3
                )
            } else {
                $null
            }
            $listenerDelta = if ($null -ne $closed.Report.managed_listener_count -and
                $null -ne $before.Report.managed_listener_count) {
                [int]$closed.Report.managed_listener_count -
                    [int]$before.Report.managed_listener_count
            } else {
                $null
            }
            $profileDelta = if (
                $null -ne $closed.Report.new_temporary_profile_directory_count -and
                $null -ne $before.Report.new_temporary_profile_directory_count) {
                [int]$closed.Report.new_temporary_profile_directory_count -
                    [int]$before.Report.new_temporary_profile_directory_count
            } else {
                $null
            }
            $delta = [ordered]@{
                opened_minus_before_process_count =
                    [int]$opened.Report.owned_process_count - [int]$before.Report.owned_process_count
                closed_minus_before_owned_process_count =
                    [int]$closed.Report.owned_process_count - [int]$before.Report.owned_process_count
                closed_minus_before_handle_count = $handleDelta
                closed_minus_before_private_working_set_mb = $workingSetDelta
                closed_minus_before_dedicated_vram_mb = $vramDelta
                closed_minus_before_listener_count = $listenerDelta
                closed_minus_before_temporary_profile_count = $profileDelta
                window_changes = [ordered]@{
                    opened_main_minus_before =
                        [int]$opened.Report.visible_window_counts.main -
                            [int]$before.Report.visible_window_counts.main
                    opened_quick_minus_before =
                        [int]$opened.Report.visible_window_counts.quick_search -
                            [int]$before.Report.visible_window_counts.quick_search
                    closed_main_minus_before =
                        [int]$closed.Report.visible_window_counts.main -
                            [int]$before.Report.visible_window_counts.main
                    closed_quick_minus_before =
                        [int]$closed.Report.visible_window_counts.quick_search -
                            [int]$before.Report.visible_window_counts.quick_search
                }
            }
        }
        $cycleStatus = Get-PhaseStatus -Reasons @($cycleFailures.ToArray())
        if ($cycleStatus -eq 'PASS') { $passedCycles++ }
        foreach ($reason in $cycleFailures) { Add-DesktopFailure "cycle_$round`:$reason" }
        $cycles.Add([ordered]@{
            round = $round
            open_action = $openAction
            status = $cycleStatus
            before = $before.Report
            opened = Get-ObservationForJson $opened
            closed = Get-ObservationForJson $closed
            changes = $delta
            failures = @($cycleFailures)
            harness_cleanup_required = ($cycleFailures.Count -gt 0 -and
                $null -ne $closed -and @(
                    $closed.Identities | Where-Object { $_ -cne $rootIdentity }
                ).Count -gt 0)
        })
    }
    $report.cycles = @($cycles)
    $reportedCycles = @(
        foreach ($cycle in $cycles) {
            [pscustomobject]@{
                round = $cycle.round
                status = $cycle.status
            }
        }
    )
    $seriesFailures = @(
        Get-DesktopCycleSeriesFailures `
            -Cycles $reportedCycles -ColdBaseline $coldBaseline
    )
    Add-PhaseFailures -Phase 'twenty_cycles' -Reasons $seriesFailures
    $report.phases.twenty_cycles = [ordered]@{
        status = Get-PhaseStatus -Reasons $seriesFailures
        requested = $CycleCount
        recorded = $cycles.Count
        passed = $passedCycles
        failures = $seriesFailures
    }
    $report.summary.completed_cycles = $cycles.Count
    $report.summary.passed_cycles = $passedCycles

    $finalClosed = Get-DesktopSessionObservation `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities $knownForCycles `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $finalClosed
    $finalClosedFailures = @(
        Get-DesktopClosedFailures -Observation $finalClosed `
            -ExpectTrayRoot $true -ColdBaseline $coldBaseline.Report
    )
    Add-PhaseFailures -Phase 'final_closed_baseline' -Reasons $finalClosedFailures
    $report.phases.final_closed_baseline = [ordered]@{
        status = Get-PhaseStatus -Reasons $finalClosedFailures
        observation = $finalClosed.Report
        failures = $finalClosedFailures
    }

    if (-not [ThenDockDesktopLifecycleNative]::PostClose($trayHandle)) {
        Add-DesktopFailure 'tray_exit:close_message_not_posted'
    }
    $exited = Wait-ProcessExitBounded -Process $trayProcess `
        -TimeoutSeconds $OperationTimeoutSeconds
    $exitCode = if ($exited) { $trayProcess.ExitCode } else { $null }
    $trayExitFailures = @()
    if (-not $exited) {
        $trayExitFailures += 'exit_timeout'
    } elseif ($exitCode -ne 0) {
        $trayExitFailures += 'nonzero_exit'
    }
    Add-PhaseFailures -Phase 'tray_exit' -Reasons $trayExitFailures
    $report.phases.tray_exit = [ordered]@{
        status = Get-PhaseStatus -Reasons $trayExitFailures
        exited = [bool]$exited
        exit_code = $exitCode
        failures = $trayExitFailures
    }
    $report.summary.tray_exit_code = $exitCode

    $afterTrayExit = Get-DesktopSessionObservation `
        -RootProcessId $trayProcess.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities $knownForCycles `
        -InitialProfileNames $initialProfiles
    Add-SeenObservation $afterTrayExit
    $afterTrayExitFailures = @(
        Get-DesktopClosedFailures -Observation $afterTrayExit `
            -ExpectTrayRoot $false -ColdBaseline $coldBaseline.Report
    )
    Add-PhaseFailures -Phase 'post_tray_exit' -Reasons $afterTrayExitFailures
    $report.phases.post_tray_exit = [ordered]@{
        status = Get-PhaseStatus -Reasons $afterTrayExitFailures
        observation = $afterTrayExit.Report
        failures = $afterTrayExitFailures
    }
} catch {
    Add-DesktopFailure 'run:run_failed'
} finally {
    $harnessCleanup.attempted = $true
    try {
        if ($null -ne $trayProcess -and -not $trayProcess.HasExited) {
            if ($trayHandle -ne 0) {
                [void][ThenDockDesktopLifecycleNative]::PostClose($trayHandle)
                [void](Wait-ProcessExitBounded -Process $trayProcess -TimeoutSeconds 5)
            }
        }
    } catch {
        Add-DesktopFailure 'cleanup:tray_stop_failed'
    }
    try {
        $allKnown = @($script:SeenIdentities)
        if ($null -ne $trayProcess -and -not $trayProcess.HasExited -and
            -not [string]::IsNullOrEmpty($rootIdentity)) {
            $stoppedRoot = Stop-DesktopOwnedIdentities -Identities @($rootIdentity) -Force
            $harnessCleanup.final_cleanup_processes_stopped += [int]$stoppedRoot.stopped
            $harnessCleanup.cleanup_identity_mismatches_rejected +=
                [int]$stoppedRoot.identity_mismatches_rejected
        } elseif ($null -ne $trayProcess -and -not $trayProcess.HasExited) {
            try {
                $trayProcess.Kill($true)
                if ($trayProcess.WaitForExit(5000)) {
                    $harnessCleanup.final_cleanup_processes_stopped += 1
                }
            } catch {}
        }
        if ($allKnown.Count -gt 0) {
            $stoppedKnown = Stop-DesktopOwnedIdentities -Identities $allKnown -Force
            $harnessCleanup.final_cleanup_processes_stopped += [int]$stoppedKnown.stopped
            $harnessCleanup.cleanup_identity_mismatches_rejected +=
                [int]$stoppedKnown.identity_mismatches_rejected
            Start-Sleep -Milliseconds 500
        }
    } catch {
        Add-DesktopFailure 'cleanup:run_owned_process_stop_failed'
    }
    try {
        $profileCleanup = Invoke-ObservedProfileCleanup -Phase 'final_cleanup'
        $harnessCleanup.profiles_removed = [int]$profileCleanup.removed
        $currentProfiles = [Collections.Generic.HashSet[string]]::new(
            [StringComparer]::OrdinalIgnoreCase
        )
        foreach ($name in @(Get-DesktopTemporaryProfileNameSet)) {
            [void]$currentProfiles.Add([string]$name)
        }
        $remainingClaims = @(
            $script:ProfileClaims.Values |
                Where-Object { $currentProfiles.Contains([string]$_.Name) }
        )
        if ($remainingClaims.Count -gt 0) {
            Add-DesktopFailure 'final_cleanup:observed_profile_residue'
        }
    } catch {
        Add-DesktopFailure 'cleanup:temporary_profile_cleanup_failed'
    }
    try {
        if (-not [string]::IsNullOrEmpty($tempDataDirectory) -and
            (Test-Path -LiteralPath $tempDataDirectory -PathType Container)) {
            $fullTempData = [IO.Path]::GetFullPath($tempDataDirectory)
            $tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
            $prefix = $tempRoot.TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
            $leaf = [IO.Path]::GetFileName($fullTempData)
            $item = Get-Item -LiteralPath $fullTempData -Force
            if ($fullTempData.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -and
                $leaf -match '^thendock-desktop-acceptance-[0-9a-f]{32}$' -and
                ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
                Remove-Item -LiteralPath $fullTempData -Recurse -Force
            }
        }
        $harnessCleanup.temporary_data_removed = (
            [string]::IsNullOrEmpty($tempDataDirectory) -or
            -not (Test-Path -LiteralPath $tempDataDirectory)
        )
    } catch {
        Add-DesktopFailure 'cleanup:temporary_data_cleanup_failed'
    }
    $report.summary.harness_cleanup = $harnessCleanup
    $report.ended_at_utc = [DateTimeOffset]::UtcNow.ToString('o')
    $report.failures = @($script:Failures | Sort-Object)
}

$outcome = Resolve-DesktopLifecycleOutcome `
    -FailureCount $script:Failures.Count `
    -CompletedCycles ([int]$report.summary.completed_cycles) `
    -PassedCycles ([int]$report.summary.passed_cycles)
$report.status = $outcome.Status
$report.automated_desktop_lifecycle_claimed = $outcome.AutomatedDesktopLifecycleClaimed
$report.real_acceptance_claimed = $false
$report.manual_requirements_claimed = $false

try {
    Write-SafeJson -ResolvedPath $resolvedOutput -Value $report
} catch {
    [Console]::Error.WriteLine('error: final report could not be written safely.')
    exit 2
}

if ($report.status -eq 'PASS') {
    Write-Output "PASS: $CycleCount desktop open/close cycles completed with required cleanup."
    exit $outcome.ExitCode
}
Write-Output "FAIL: desktop lifecycle acceptance recorded $($script:Failures.Count) failure code(s)."
exit $outcome.ExitCode
