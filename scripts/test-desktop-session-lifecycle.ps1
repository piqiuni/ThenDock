#Requires -Version 7.0
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$mainScript = Join-Path $PSScriptRoot 'verify-desktop-session-lifecycle.ps1'
$commonScript = Join-Path $PSScriptRoot 'desktop-session-lifecycle-common.ps1'
$windowsCommon = Join-Path $PSScriptRoot 'windows-beta-common.ps1'
. $windowsCommon
. $commonScript

function Assert-Test {
    param([bool]$Condition, [string]$Message)
    if (-not $Condition) { throw "desktop lifecycle self-test failed: $Message" }
}

function Assert-FailureCode {
    param([string[]]$Codes, [string]$Expected)
    Assert-Test (@($Codes) -contains $Expected) "missing expected failure code $Expected"
}

function Assert-NoSensitiveText {
    param([string]$Text, [string]$Label)
    foreach ($field in @(
        '"window_title"', '"command_line"', '"bearer"', '"csrf"',
        '"executable_path"', '"profile_directory"', '"process_id"', '"title"'
    )) {
        Assert-Test ($Text.IndexOf($field, [StringComparison]::OrdinalIgnoreCase) -lt 0) `
            "$Label contains forbidden field $field"
    }
    foreach ($value in @($env:USERNAME, $env:COMPUTERNAME)) {
        if (-not [string]::IsNullOrWhiteSpace($value) -and $value.Length -ge 4) {
            Assert-Test ($Text.IndexOf($value, [StringComparison]::OrdinalIgnoreCase) -lt 0) `
                "$Label contains a host or user identifier"
        }
    }
}

function New-Snapshot {
    param(
        [bool]$TrayAlive = $true,
        [int]$OwnedProcesses = 1,
        [int]$UiProcesses = 0,
        [int]$WebviewProcesses = 0,
        [int]$MainWindows = 0,
        [int]$QuickWindows = 0,
        [int]$OtherWindows = 0,
        [int]$Listeners = 0,
        [int]$Profiles = 0,
        [double]$MemoryMb = 80.0,
        [double]$VramMb = 0.0,
        [AllowNull()][object]$HandleCount = 100,
        [string]$ListenersStatus = 'measured',
        [string]$ProfilesStatus = 'measured',
        [string]$HandlesStatus = 'measured',
        [string]$MemoryStatus = 'measured',
        [string]$VramStatus = 'measured',
        [string]$IdentityStatus = 'measured',
        [bool]$Loopback = $true,
        [string[]]$UiIdentities = @()
    )
    $metrics = [ordered]@{
        handles = $HandlesStatus
        private_working_set = $MemoryStatus
        dedicated_vram = $VramStatus
    }
    $report = [ordered]@{
        timestamp_utc = '2026-12-23T00:00:00.0000000+00:00'
        tray_root_alive = $TrayAlive
        owned_process_count = $OwnedProcesses
        owned_process_identity_complete = $IdentityStatus -eq 'measured'
        excluded_os_host_process_count = 0
        excluded_os_host_process_names = @()
        ui_root_process_count = $UiProcesses
        webview_process_count = $WebviewProcesses
        other_owned_process_count = 0
        visible_window_counts = [ordered]@{
            main = $MainWindows
            quick_search = $QuickWindows
            other = $OtherWindows
        }
        managed_listener_count = $Listeners
        managed_listener_ports = if ($Listeners -eq 1) { @(50000) } else { @() }
        all_managed_listeners_loopback = $Loopback
        new_temporary_profile_directory_count = $Profiles
        handle_count = $HandleCount
        private_working_set_mb = $MemoryMb
        dedicated_vram_mb = $VramMb
        shared_gpu_memory_mb = 0.0
        metric_status = [ordered]@{
            listeners = $ListenersStatus
            temporary_profiles = $ProfilesStatus
            handles = $HandlesStatus
            private_working_set = $MemoryStatus
            dedicated_vram = $VramStatus
            process_identities = $IdentityStatus
        }
    }
    return [pscustomobject]@{
        Report = $report
        RootAlive = $TrayAlive
        ProcessIds = @(100, 101)
        Identities = @('100:1', '101:2')
        UiIdentities = @($UiIdentities)
        MainHandles = @(10)
        QuickHandles = @(11)
        NewTemporaryProfileNames = @()
    }
}

$scratch = Join-Path $repoRoot "tmp\desktop-session-selftest-$([guid]::NewGuid().ToString('N'))"
[void][IO.Directory]::CreateDirectory($scratch)
$syntheticProcessIds = [Collections.Generic.List[int]]::new()
$syntheticIdentities = [Collections.Generic.List[string]]::new()

try {
    foreach ($scriptPath in @($mainScript, $commonScript)) {
        $tokens = $null
        $parseErrors = $null
        [System.Management.Automation.Language.Parser]::ParseFile(
            $scriptPath,
            [ref]$tokens,
            [ref]$parseErrors
        ) | Out-Null
        Assert-Test ($parseErrors.Count -eq 0) `
            "$([IO.Path]::GetFileName($scriptPath)) has a syntax error"
    }

    Initialize-ThenDockDesktopLifecycleNative
    Assert-Test (@(
        [ThenDockDesktopLifecycleNative]::SnapshotProcesses() |
            Where-Object { $_.Id -eq $PID } |
            Select-Object -First 1
    ).Count -eq 1) 'native process snapshot cannot observe this process'

    $cold = New-Snapshot
    $closedGood = @(Get-DesktopClosedFailures `
        -Observation $cold -ExpectTrayRoot $true -ColdBaseline $cold.Report)
    Assert-Test ($closedGood.Count -eq 0) 'valid closed baseline was rejected'

    $residualProcess = New-Snapshot -UiProcesses 1 -OwnedProcesses 2
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $residualProcess `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    ) 'ui_process_residue'
    $residualWebview = New-Snapshot -WebviewProcesses 1 -OwnedProcesses 2
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $residualWebview `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    ) 'webview_process_residue'
    $residualListener = New-Snapshot -Listeners 1
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $residualListener `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    ) 'listener_residue'
    $residualProfile = New-Snapshot -Profiles 1
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $residualProfile `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    ) 'temporary_profile_residue'
    $overMemory = New-Snapshot -MemoryMb 200.1
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $overMemory `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    ) 'memory_budget_exceeded'
    $residualVram = New-Snapshot -VramMb 2.0
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $residualVram `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    ) 'dedicated_vram_not_near_zero'
    $missingVram = New-Snapshot -VramMb 0.0 -VramStatus 'unknown:gpu_unavailable'
    $missingVram.Report.dedicated_vram_mb = $null
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $missingVram `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    ) 'missing_metric:dedicated_vram'
    $missingIdentity = New-Snapshot `
        -IdentityStatus 'unknown:process_creation_time_unavailable'
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $missingIdentity `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    ) 'missing_metric:process_identities'

    $emptyGpu = Get-DesktopGpuMemoryFromDataset `
        -Rows @() -ProcessIds @(101) -DatasetAvailable
    Assert-Test (
        $emptyGpu.status -eq 'unknown:gpu_process_memory_dataset_empty' -and
        $null -eq $emptyGpu.dedicated_vram_mb
    ) 'empty GPU counter dataset must be unknown, not measured zero'
    $emptyGpuObservation = New-Snapshot -VramStatus $emptyGpu.status
    $emptyGpuObservation.Report.dedicated_vram_mb = $null
    $emptyGpuObservation.Report.shared_gpu_memory_mb = $null
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $emptyGpuObservation `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    ) 'missing_metric:dedicated_vram'

    $noOwnedGpu = Get-DesktopGpuMemoryFromDataset -Rows @() -ProcessIds @()
    Assert-Test (
        $noOwnedGpu.status -eq 'not_applicable:no_owned_processes' -and
        $noOwnedGpu.dedicated_vram_mb -eq 0.0
    ) 'no-owned-process GPU zero must be explicitly labeled'
    $noOwned = New-Snapshot `
        -TrayAlive $false -OwnedProcesses 0 -MemoryMb 0.0 -HandleCount 0 `
        -VramMb 0.0 -VramStatus 'not_applicable:no_owned_processes'
    $noOwnedFailures = @(
        Get-DesktopClosedFailures -Observation $noOwned `
            -ExpectTrayRoot $false -ColdBaseline $cold.Report
    )
    Assert-Test ($noOwnedFailures.Count -eq 0) `
        'explicit no-owned-process GPU zero was rejected'

    $nonMatchingGpu = Get-DesktopGpuMemoryFromDataset `
        -Rows @([pscustomobject]@{
            Name = 'pid_999_luid_0x0_0x0_phys_0_eng_0_engtype_3D'
            DedicatedUsage = 4096
            SharedUsage = 4096
        }) `
        -ProcessIds @(101) `
        -DatasetAvailable
    Assert-Test (
        $nonMatchingGpu.status -eq 'measured' -and
        $nonMatchingGpu.dedicated_vram_mb -eq 0.0 -and
        $nonMatchingGpu.shared_gpu_memory_mb -eq 0.0
    ) 'present GPU dataset with no matching row must remain measured zero'

    $openGood = New-Snapshot `
        -OwnedProcesses 4 -UiProcesses 1 -WebviewProcesses 2 -MainWindows 1 `
        -Listeners 1 -Profiles 1 -MemoryMb 140.0 -UiIdentities @('101:2')
    $openGoodFailures = @(
        Get-DesktopOpenFailures -Observation $openGood `
            -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 0 -RequireWebView2
    )
    Assert-Test ($openGoodFailures.Count -eq 0) 'valid open observation was rejected'
    $serializedProbe = [ordered]@{
        before = $cold.Report
        opened = $openGood.Report
        closed = $cold.Report
    } | ConvertTo-Json -Depth 16
    Assert-NoSensitiveText -Text $serializedProbe -Label 'sanitized lifecycle snapshots'
    $missingWebview = New-Snapshot `
        -OwnedProcesses 2 -UiProcesses 1 -WebviewProcesses 0 -MainWindows 1 `
        -Listeners 1 -Profiles 1 -UiIdentities @('101:2')
    Assert-FailureCode @(
        Get-DesktopOpenFailures -Observation $missingWebview `
            -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 0 -RequireWebView2
    ) 'webview_process_missing'
    $nonLoopback = New-Snapshot `
        -OwnedProcesses 4 -UiProcesses 1 -WebviewProcesses 2 -MainWindows 1 `
        -Listeners 1 -Profiles 1 -Loopback $false -UiIdentities @('101:2')
    Assert-FailureCode @(
        Get-DesktopOpenFailures -Observation $nonLoopback `
            -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 0 -RequireWebView2
    ) 'non_loopback_managed_listener'

    $differentUi = New-Snapshot `
        -OwnedProcesses 4 -UiProcesses 1 -WebviewProcesses 2 -MainWindows 1 `
        -Listeners 1 -Profiles 1 -UiIdentities @('999:9')
    Assert-FailureCode @(
        Test-DesktopReuseObservation -First $openGood -Reused $differentUi
    ) 'ui_process_changed_on_reuse'

    $shortCycles = @(
        [pscustomobject]@{ round = 1; status = 'PASS' }
    )
    Assert-FailureCode @(
        Get-DesktopCycleSeriesFailures `
            -Cycles $shortCycles -ColdBaseline $cold
    ) 'fewer_than_20_cycles'

    $wrongExitCaught = $false
    try {
        Assert-DesktopExpectedExitCode -Actual 7 -Expected 0 -Label 'synthetic-child'
    } catch {
        $wrongExitCaught = $true
    }
    Assert-Test $wrongExitCaught 'wrong non-zero exit code was not rejected'

    $pwshPath = (Get-Process -Id $PID).Path
    $marker = Join-Path $scratch 'child.pid'
    $childEncoded = [Convert]::ToBase64String(
        [Text.Encoding]::Unicode.GetBytes('Start-Sleep -Seconds 45')
    )
    $rootCode = @"
`$child = Start-Process -FilePath '$pwshPath' -ArgumentList @('-NoProfile','-EncodedCommand','$childEncoded') -PassThru -WindowStyle Hidden
[IO.File]::WriteAllText('$marker', [string]`$child.Id)
Start-Sleep -Seconds 45
"@
    $rootEncoded = [Convert]::ToBase64String(
        [Text.Encoding]::Unicode.GetBytes($rootCode)
    )
    $root = Start-Process -FilePath $pwshPath `
        -ArgumentList @('-NoProfile', '-EncodedCommand', $rootEncoded) `
        -PassThru -WindowStyle Hidden
    $syntheticProcessIds.Add($root.Id)
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    while (-not (Test-Path -LiteralPath $marker -PathType Leaf) -and
        [DateTime]::UtcNow -lt $deadline) {
        Start-Sleep -Milliseconds 100
    }
    Assert-Test (Test-Path -LiteralPath $marker -PathType Leaf) `
        'synthetic nested process did not start'
    $rootIdentity = Get-DesktopRootIdentity -ProcessId $root.Id
    Assert-Test (-not [string]::IsNullOrEmpty($rootIdentity)) `
        'synthetic root identity was unavailable'
    $syntheticIdentities.Add($rootIdentity)
    $beforeCrash = Get-DesktopOwnedProcessSet `
        -RootProcessId $root.Id -RootIdentity $rootIdentity
    Assert-Test ($beforeCrash.ProcessIds.Count -ge 2) `
        'nested synthetic process was not attributed to the run-owned tree'
    foreach ($identity in $beforeCrash.Identities) {
        $syntheticIdentities.Add($identity)
    }
    $identityParts = $rootIdentity.Split(':', 2)
    $rejectedStop = Stop-DesktopOwnedIdentity `
        -ProcessId $root.Id `
        -CreatedFileTime ([long]$identityParts[1] + 1L)
    Start-Sleep -Milliseconds 250
    Assert-Test (
        $rejectedStop.Outcome -eq 'identity_mismatch' -and
        -not $rejectedStop.Terminated -and
        -not $root.HasExited
    ) 'identity reuse was not rejected before termination'
    [void](Stop-DesktopOwnedIdentities -Identities @($rootIdentity) -Force)
    Start-Sleep -Milliseconds 500
    $afterCrash = Get-DesktopOwnedProcessSet `
        -RootProcessId $root.Id `
        -RootIdentity $rootIdentity `
        -KnownOwnedIdentities $beforeCrash.Identities
    Assert-Test (-not $afterCrash.RootAlive) 'synthetic root should be gone'
    Assert-Test ($afterCrash.ProcessIds.Count -ge 1) `
        'known orphaned descendant was lost after parent exit'
    Assert-Test ($afterCrash.ProcessIds -notcontains $root.Id) `
        'dead root was incorrectly counted as a live owned process'

    $cleanupRoot = Join-Path $scratch 'profiles'
    [void][IO.Directory]::CreateDirectory($cleanupRoot)
    $ownedProfile = Join-Path $cleanupRoot 'thendock-ui-session-123-0123456789abcdef0123456789abcdef'
    $foreignProfile = Join-Path $cleanupRoot 'thendock-ui-session-456-fedcba9876543210fedcba9876543210'
    $invalidProfile = Join-Path $cleanupRoot 'thendock-ui-session-123-not-a-profile'
    foreach ($path in @($ownedProfile, $foreignProfile, $invalidProfile)) {
        [void][IO.Directory]::CreateDirectory($path)
    }
    $removed = Remove-DesktopNewProfileDirectories `
        -InitialProfileNames @() `
        -SeenProcessIds @(123) `
        -TempRoot $cleanupRoot
    Assert-Test ($removed -eq 1) 'profile cleanup did not remove exactly the run-owned profile'
    Assert-Test (-not (Test-Path -LiteralPath $ownedProfile)) `
        'run-owned temporary profile remained'
    Assert-Test (Test-Path -LiteralPath $foreignProfile) `
        'profile cleanup removed an unowned process directory'
    Assert-Test (Test-Path -LiteralPath $invalidProfile) `
        'profile cleanup removed a directory that did not match the product pattern'

    $blockedOutput = Join-Path $scratch 'blocked.json'
    & $pwshPath -NoProfile -File $mainScript `
        -ThendockExe (Join-Path $scratch 'missing-thendock.exe') `
        -OutputPath $blockedOutput 1>$null 2>$null
    $blockedExit = $LASTEXITCODE
    Assert-Test ($blockedExit -eq 4) 'unauthorized invocation must exit 4'
    Assert-Test (Test-Path -LiteralPath $blockedOutput -PathType Leaf) `
        'unauthorized invocation did not write a BLOCKED report'
    $blockedText = [IO.File]::ReadAllText($blockedOutput, [Text.Encoding]::UTF8)
    $blocked = $blockedText | ConvertFrom-Json -Depth 32
    Assert-Test ($blocked.status -eq 'BLOCKED') 'unauthorized report status must be BLOCKED'
    Assert-Test ($blocked.authorized_dedicated_environment -eq $false) `
        'unauthorized report must record authorization=false'
    Assert-NoSensitiveText -Text $blockedText -Label 'BLOCKED report'

    $invalidOutput = Join-Path $scratch 'invalid-authorized.json'
    & $pwshPath -NoProfile -File $mainScript `
        -AuthorizedDedicatedEnvironment `
        -ThendockExe (Join-Path $scratch 'missing-thendock.exe') `
        -CampaignId synthetic-campaign `
        -CandidateSha256 ('a' * 64) `
        -CandidateRevision ('b' * 40) `
        -DeviceAlias synthetic-device `
        -ModuleConfigurationSha256 ('c' * 64) `
        -OutputPath $invalidOutput 1>$null 2>$null
    $invalidAuthorizedExit = $LASTEXITCODE
    Assert-Test ($invalidAuthorizedExit -eq 2) `
        'authorized invocation with an invalid executable must exit 2'
    Assert-Test (-not (Test-Path -LiteralPath $invalidOutput)) `
        'authorized validation failure created output or started a desktop process'

    $mainSource = [IO.File]::ReadAllText($mainScript, [Text.Encoding]::UTF8)
    foreach ($requiredSource in @(
        '-AuthorizedDedicatedEnvironment',
        '-RequireWebView2',
        'host_crash',
        'ui_crash',
        'twenty_cycles'
    )) {
        Assert-Test ($mainSource.Contains($requiredSource, [StringComparison]::Ordinal)) `
            "main harness lost required control: $requiredSource"
    }
    $commonSource = [IO.File]::ReadAllText($commonScript, [Text.Encoding]::UTF8)
    Assert-Test ($commonSource.Contains('$script:DesktopMemoryLimitMb = 200.0')) `
        'memory limit was weakened'
    Assert-Test ($commonSource.Contains('($Cycles.Count -lt 20)')) `
        'cycle-count gate was weakened'

    $result = [ordered]@{
        schema_version = 1
        kind = 'thendock.desktop_session_lifecycle_selftest'
        status = 'PASS'
        synthetic_fixture_only = $true
        syntax_valid = $true
        native_type_loaded = $true
        residue_detection = @(
            'ui_process', 'webview_process', 'listener',
            'temporary_profile', 'memory_budget', 'dedicated_vram'
        )
        missing_metric_rejected = $true
        empty_gpu_dataset_rejected = $true
        no_owned_process_gpu_zero_labeled = $true
        present_gpu_dataset_no_match_measured_zero = $true
        non_loopback_rejected = $true
        wrong_exit_rejected = $true
        identity_reuse_rejected_before_termination = $true
        cleanup_limited_to_explicit_identity = $true
        raw_window_titles_not_serialized = $true
        known_orphan_detectable_after_parent_crash = $true
        bounded_profile_cleanup = $true
        unauthorized_exit_code = $blockedExit
        unauthorized_side_effects = $false
        invalid_authorized_exit_code = $invalidAuthorizedExit
        real_acceptance_claimed = $false
    }
    $resultJson = $result | ConvertTo-Json -Depth 16
    Assert-NoSensitiveText -Text $resultJson -Label 'self-test result'
    Write-Output $resultJson
} finally {
    try {
        if ($syntheticIdentities.Count -gt 0) {
            [void](Stop-DesktopOwnedIdentities -Identities @($syntheticIdentities) -Force)
        }
    } catch {}
    foreach ($processId in $syntheticProcessIds) {
        try {
            $process = Get-Process -Id $processId -ErrorAction Stop
            if (-not $process.HasExited) { $process.Kill() }
        } catch {}
    }
    $full = [IO.Path]::GetFullPath($scratch)
    $expectedParent = [IO.Path]::TrimEndingDirectorySeparator(
        [IO.Path]::GetFullPath((Join-Path $repoRoot 'tmp'))
    ) + [IO.Path]::DirectorySeparatorChar
    if ($full.StartsWith($expectedParent, [StringComparison]::OrdinalIgnoreCase) -and
        [IO.Path]::GetFileName($full) -match '^desktop-session-selftest-[0-9a-f]{32}$' -and
        (Test-Path -LiteralPath $full)) {
        $item = Get-Item -LiteralPath $full -Force
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
            Remove-Item -LiteralPath $full -Recurse -Force
        }
    }
}
