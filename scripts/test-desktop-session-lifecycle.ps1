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
    Assert-Test ($Text -notmatch '(?i)\b[A-Za-z]:[\\/]') `
        "$Label contains a local filesystem path"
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
        [string[]]$UiIdentities = @(),
        [long]$MainHandle = 10,
        [long]$QuickHandle = 11,
        [int]$WindowProcessId = 101,
        [string]$WindowProcessIdentity = '101:2'
    )
    $mainBindings = if ($MainWindows -gt 0) {
        @([pscustomobject]@{
            Handle = $MainHandle
            ProcessId = $WindowProcessId
            ProcessIdentity = $WindowProcessIdentity
        })
    } else {
        @()
    }
    $quickBindings = if ($QuickWindows -gt 0) {
        @([pscustomobject]@{
            Handle = $QuickHandle
            ProcessId = $WindowProcessId
            ProcessIdentity = $WindowProcessIdentity
        })
    } else {
        @()
    }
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
        verified_temporary_profile_claim_count = $Profiles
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
        MainHandles = @($mainBindings | ForEach-Object { [long]$_.Handle })
        QuickHandles = @($quickBindings | ForEach-Object { [long]$_.Handle })
        MainWindowBindings = @($mainBindings)
        QuickWindowBindings = @($quickBindings)
        NewTemporaryProfileNames = @()
        ProfileClaims = @()
    }
}

$scratch = Join-Path $repoRoot "tmp\desktop-session-selftest-$([guid]::NewGuid().ToString('N'))"
[void][IO.Directory]::CreateDirectory($scratch)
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
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $residualVram `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    ) 'dedicated_vram_not_returned_to_baseline'
    $elevatedBaseline = New-Snapshot -VramMb 1.5
    $elevatedClosed = New-Snapshot -VramMb 1.5
    $elevatedFailures = @(
        Get-DesktopClosedFailures -Observation $elevatedClosed `
            -ExpectTrayRoot $true -ColdBaseline $elevatedBaseline.Report
    )
    Assert-FailureCode $elevatedFailures 'dedicated_vram_not_near_zero'
    Assert-Test ($elevatedFailures -notcontains
        'dedicated_vram_not_returned_to_baseline') `
        'baseline-relative VRAM gate masked the absolute ceiling regression'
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
    $unverifiedProfile = New-Snapshot `
        -OwnedProcesses 4 -UiProcesses 1 -WebviewProcesses 2 -MainWindows 1 `
        -Listeners 1 -Profiles 1 -UiIdentities @('101:2')
    $unverifiedProfile.Report.verified_temporary_profile_claim_count = 0
    Assert-FailureCode @(
        Get-DesktopOpenFailures -Observation $unverifiedProfile `
            -ExpectedMainWindows 1 -ExpectedQuickSearchWindows 0 -RequireWebView2
    ) 'verified_temporary_profile_claim_count_not_one'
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
    $sameWindowReuse = New-Snapshot `
        -OwnedProcesses 4 -UiProcesses 1 -WebviewProcesses 2 -MainWindows 1 `
        -Listeners 1 -Profiles 1 -UiIdentities @('101:2') `
        -MainHandle 10 -WindowProcessId 101 -WindowProcessIdentity '101:2'
    $sameWindowFailures = @(
        Test-DesktopReuseObservation `
            -First $openGood -Reused $sameWindowReuse -Roles @('main')
    )
    Assert-Test ($sameWindowFailures.Count -eq 0) `
        'unchanged main window was not recognized as reused'
    $recreatedWindow = New-Snapshot `
        -OwnedProcesses 4 -UiProcesses 1 -WebviewProcesses 2 -MainWindows 1 `
        -Listeners 1 -Profiles 1 -UiIdentities @('101:2') `
        -MainHandle 12 -WindowProcessId 101 -WindowProcessIdentity '101:2'
    Assert-FailureCode @(
        Test-DesktopReuseObservation `
            -First $openGood -Reused $recreatedWindow -Roles @('main')
    ) 'main_window_identity_changed_on_reuse'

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

    $verifiedClaims = @(
        Get-DesktopVerifiedProfileClaims `
            -ProfileNames @(
                'thendock-ui-session-123-0123456789abcdef0123456789abcdef',
                'thendock-ui-session-999-abcdef0123456789abcdef0123456789',
                'thendock-ui-session-not-a-product-name'
            ) `
            -UiProcessRows @(
                [pscustomobject]@{
                    Id = 123
                    Name = 'thendock-ui.exe'
                    CreatedFileTime = 456L
                }
            )
    )
    Assert-Test (
        $verifiedClaims.Count -eq 1 -and
        $verifiedClaims[0].Name -eq
            'thendock-ui-session-123-0123456789abcdef0123456789abcdef' -and
        $verifiedClaims[0].UiIdentity -eq '123:456'
    ) 'profile name was claimed without a matching live UI identity'

    $cleanupRoot = Join-Path $scratch 'profiles'
    [void][IO.Directory]::CreateDirectory($cleanupRoot)
    $unusedPid = 2147483000
    while (@(Get-Process -Id $unusedPid -ErrorAction SilentlyContinue).Count -gt 0) {
        $unusedPid--
    }
    $ownedProfileName =
        "thendock-ui-session-$unusedPid-0123456789abcdef0123456789abcdef"
    $ownedProfile = Join-Path $cleanupRoot $ownedProfileName
    $foreignProfile = Join-Path $cleanupRoot 'thendock-ui-session-456-fedcba9876543210fedcba9876543210'
    $invalidProfile = Join-Path $cleanupRoot 'thendock-ui-session-123-not-a-profile'
    foreach ($path in @($ownedProfile, $foreignProfile, $invalidProfile)) {
        [void][IO.Directory]::CreateDirectory($path)
    }
    $profileCleanup = Remove-DesktopObservedProfileDirectories `
        -Claims @([pscustomobject]@{
            Name = $ownedProfileName
            UiIdentity = "$unusedPid`:1"
        }) `
        -TempRoot $cleanupRoot
    Assert-Test ($profileCleanup.removed -eq 1) `
        'profile cleanup did not remove exactly the verified claimed profile'
    Assert-Test (-not (Test-Path -LiteralPath $ownedProfile)) `
        'run-owned temporary profile remained'
    Assert-Test (Test-Path -LiteralPath $foreignProfile) `
        'profile cleanup removed an unowned process directory'
    Assert-Test (Test-Path -LiteralPath $invalidProfile) `
        'profile cleanup removed a directory that did not match the product pattern'

    $liveProfileName =
        "thendock-ui-session-$PID-fedcba9876543210fedcba9876543210"
    $liveProfile = Join-Path $cleanupRoot $liveProfileName
    [void][IO.Directory]::CreateDirectory($liveProfile)
    $currentIdentity = Get-DesktopRootIdentity -ProcessId $PID
    $liveOwnerCleanup = Remove-DesktopObservedProfileDirectories `
        -Claims @([pscustomobject]@{
            Name = $liveProfileName
            UiIdentity = $currentIdentity
        }) `
        -TempRoot $cleanupRoot
    Assert-Test (
        $liveOwnerCleanup.blocked_owner_live -eq 1 -and
        (Test-Path -LiteralPath $liveProfile)
    ) 'profile cleanup deleted a directory while its verified UI identity was live'
    $reusedPidCleanup = Remove-DesktopObservedProfileDirectories `
        -Claims @([pscustomobject]@{
            Name = $liveProfileName
            UiIdentity = "$PID`:1"
        }) `
        -TempRoot $cleanupRoot
    Assert-Test (
        $reusedPidCleanup.blocked_pid_reuse -eq 1 -and
        (Test-Path -LiteralPath $liveProfile)
    ) 'profile cleanup did not reject a reused PID'
    Remove-Item -LiteralPath $liveProfile -Recurse -Force

    $junctionTarget = Join-Path $scratch 'junction-target'
    [void][IO.Directory]::CreateDirectory($junctionTarget)
    $junctionMarker = Join-Path $junctionTarget 'keep.txt'
    [IO.File]::WriteAllText($junctionMarker, 'keep')
    $junctionName =
        "thendock-ui-session-$unusedPid-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    $junctionProfile = Join-Path $cleanupRoot $junctionName
    [void](New-Item -ItemType Junction -Path $junctionProfile -Target $junctionTarget)
    $junctionCleanup = Remove-DesktopObservedProfileDirectories `
        -Claims @([pscustomobject]@{
            Name = $junctionName
            UiIdentity = "$unusedPid`:1"
        }) `
        -TempRoot $cleanupRoot
    Assert-Test (
        $junctionCleanup.skipped_reparse -eq 1 -and
        (Test-Path -LiteralPath $junctionProfile) -and
        (Test-Path -LiteralPath $junctionMarker)
    ) 'profile cleanup followed a reparse point'
    [IO.Directory]::Delete($junctionProfile) | Out-Null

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

    $candidateFixture = Join-Path $scratch 'candidate-fixture'
    [void][IO.Directory]::CreateDirectory($candidateFixture)
    $candidateExe = Join-Path $candidateFixture 'thendock.exe'
    $candidateUi = Join-Path $candidateFixture 'thendock-ui.exe'
    [IO.File]::WriteAllBytes($candidateExe, [byte[]](1, 2, 3, 4))
    [IO.File]::WriteAllBytes($candidateUi, [byte[]](5, 6, 7, 8))
    $candidateUiHashFile = Get-FileHash -LiteralPath $candidateUi -Algorithm SHA256
    $candidateUiHash = $candidateUiHashFile.Hash.ToLowerInvariant()
    $mismatchOutput = Join-Path $scratch 'candidate-mismatch.json'
    & $pwshPath -NoProfile -File $mainScript `
        -AuthorizedDedicatedEnvironment `
        -ThendockExe $candidateExe `
        -CampaignId synthetic-campaign `
        -CandidateSha256 ('a' * 64) `
        -CandidateRevision ('b' * 40) `
        -DeviceAlias synthetic-device `
        -ModuleConfigurationSha256 ('c' * 64) `
        -ExpectedThendockExeSha256 ('0' * 64) `
        -ExpectedThendockUiExeSha256 $candidateUiHash `
        -OutputPath $mismatchOutput 1>$null 2>$null
    $candidateMismatchExit = $LASTEXITCODE
    Assert-Test ($candidateMismatchExit -eq 2) `
        'launched binary hash mismatch must exit before desktop orchestration'
    Assert-Test (-not (Test-Path -LiteralPath $mismatchOutput)) `
        'binary hash mismatch created a report or launched a process'

    $candidateExeHashFile = Get-FileHash -LiteralPath $candidateExe -Algorithm SHA256
    $candidateExeHash = $candidateExeHashFile.Hash.ToLowerInvariant()
    $orchestrationOutput = Join-Path $scratch 'orchestration-fail.json'
    & $pwshPath -NoProfile -File $mainScript `
        -AuthorizedDedicatedEnvironment `
        -ThendockExe $candidateExe `
        -CampaignId synthetic-campaign `
        -CandidateSha256 ('a' * 64) `
        -CandidateRevision ('b' * 40) `
        -DeviceAlias synthetic-device `
        -ModuleConfigurationSha256 ('c' * 64) `
        -ExpectedThendockExeSha256 $candidateExeHash `
        -ExpectedThendockUiExeSha256 $candidateUiHash `
        -OutputPath $orchestrationOutput `
        -OperationTimeoutSeconds 5 1>$null 2>$null
    $orchestrationExit = $LASTEXITCODE
    Assert-Test ($orchestrationExit -eq 3) `
        'matching hashes followed by a non-startable fixture must exit 3'
    Assert-Test (Test-Path -LiteralPath $orchestrationOutput -PathType Leaf) `
        'error-exit orchestration path did not write a FAIL report'
    $orchestrationText = [IO.File]::ReadAllText(
        $orchestrationOutput,
        [Text.Encoding]::UTF8
    )
    $orchestration = $orchestrationText | ConvertFrom-Json -Depth 32
    Assert-Test (
        $orchestration.status -eq 'FAIL' -and
        $orchestration.candidate_binding.launched_binaries_verified -eq $true -and
        @($orchestration.candidate_binding.launched_binaries).Count -eq 2 -and
        $orchestration.candidate_binding.launched_binaries[0].basename -eq
            'thendock.exe' -and
        $orchestration.candidate_binding.launched_binaries[0].sha256 -eq
            $candidateExeHash -and
        $orchestration.candidate_binding.launched_binaries[1].basename -eq
            'thendock-ui.exe' -and
        $orchestration.candidate_binding.launched_binaries[1].sha256 -eq
            $candidateUiHash
    ) 'real orchestration report did not retain verified binary binding'
    Assert-NoSensitiveText -Text $orchestrationText -Label 'orchestration FAIL report'

    $residualFailures = @(
        Get-DesktopClosedFailures -Observation $residualProcess `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    )
    $residualOutcome = Resolve-DesktopLifecycleOutcome `
        -FailureCount $residualFailures.Count `
        -CompletedCycles 20 -PassedCycles 20
    Assert-Test (
        $residualOutcome.Status -eq 'FAIL' -and
        $residualOutcome.ExitCode -eq 3 -and
        -not $residualOutcome.AutomatedDesktopLifecycleClaimed
    ) 'orchestration outcome did not fail on residual process evidence'
    $missingSampleFailures = @(
        Get-DesktopClosedFailures -Observation $emptyGpuObservation `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    )
    $missingSampleOutcome = Resolve-DesktopLifecycleOutcome `
        -FailureCount $missingSampleFailures.Count `
        -CompletedCycles 20 -PassedCycles 20
    Assert-Test (
        $missingSampleOutcome.Status -eq 'FAIL' -and
        $missingSampleOutcome.ExitCode -eq 3 -and
        -not $missingSampleOutcome.AutomatedDesktopLifecycleClaimed
    ) 'orchestration outcome did not fail on missing GPU evidence'
    $passOutcome = Resolve-DesktopLifecycleOutcome `
        -FailureCount 0 -CompletedCycles 20 -PassedCycles 20
    Assert-Test (
        $passOutcome.Status -eq 'PASS' -and
        $passOutcome.ExitCode -eq 0 -and
        $passOutcome.AutomatedDesktopLifecycleClaimed
    ) 'orchestration outcome did not accept a complete clean run'

    $mainSource = [IO.File]::ReadAllText($mainScript)
    Assert-Test (-not $mainSource.Contains('$uiCrashOpenFailures', [StringComparison]::Ordinal)) `
        'verify-desktop-session-lifecycle.ps1 must not reference undefined $uiCrashOpenFailures'
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $residualProfile `
            -ExpectTrayRoot $true -ColdBaseline $cold.Report
    ) 'temporary_profile_residue'
    $deferredHostCrash = New-Snapshot `
        -TrayAlive $false -OwnedProcesses 0 -MemoryMb 0.0 -HandleCount 0 `
        -VramMb 0.0 -VramStatus 'not_applicable:no_owned_processes' -Profiles 1
    Assert-Test (@(
        Get-DesktopClosedFailures -Observation $deferredHostCrash `
            -ExpectTrayRoot $false -ColdBaseline $cold.Report `
            -AllowDeferredProfileReclamation
    ).Count -eq 0) 'deferred host_crash profile reclamation rejected single crashed profile'
    $deferredHostCrashTwoProfiles = New-Snapshot `
        -TrayAlive $false -OwnedProcesses 0 -MemoryMb 0.0 -HandleCount 0 `
        -VramMb 0.0 -VramStatus 'not_applicable:no_owned_processes' -Profiles 2
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $deferredHostCrashTwoProfiles `
            -ExpectTrayRoot $false -ColdBaseline $cold.Report `
            -AllowDeferredProfileReclamation
    ) 'temporary_profile_residue'
    $deferredHostCrashResidualUi = New-Snapshot `
        -TrayAlive $false -OwnedProcesses 1 -UiProcesses 1 -MemoryMb 20.0 -HandleCount 10 `
        -VramMb 0.0 -Profiles 1
    Assert-FailureCode @(
        Get-DesktopClosedFailures -Observation $deferredHostCrashResidualUi `
            -ExpectTrayRoot $false -ColdBaseline $cold.Report `
            -AllowDeferredProfileReclamation
    ) 'ui_process_residue'
    $initIndex = $mainSource.IndexOf('Initialize-ThenDockDesktopLifecycleNative', [StringComparison]::Ordinal)
    $firstNativeUse = $mainSource.IndexOf('[ThenDockDesktopLifecycleNative]::', [StringComparison]::Ordinal)
    $tryIndex = $mainSource.IndexOf('$trayProcess = Start-IsolatedTray', [StringComparison]::Ordinal)
    $rootIdAfterStart = $mainSource.IndexOf('$rootIdentity = Get-DesktopRootIdentity', $tryIndex, [StringComparison]::Ordinal)
    $waitAfterStart = $mainSource.IndexOf('$trayHandle = Wait-TrayWindow', $tryIndex, [StringComparison]::Ordinal)
    Assert-Test ($initIndex -ge 0 -and $initIndex -lt $firstNativeUse) `
        'verify-desktop-session-lifecycle.ps1 must initialize native helpers before first use'
    Assert-Test ($rootIdAfterStart -gt $tryIndex -and $rootIdAfterStart -lt $waitAfterStart) `
        'verify-desktop-session-lifecycle.ps1 must capture tray root identity before Wait-TrayWindow'
    Assert-Test ($mainSource.Contains('cross_app_foreground_not_verified', [StringComparison]::Ordinal)) `
        'verify-desktop-session-lifecycle.ps1 must still enforce external foreground check for hotkey_open'

    foreach ($snippet in @(
        'Initialize-IsolatedTrayGrant',
        "'grant'",
        "'--bootstrap-admin'",
        "'--agent-id', 'verify'",
        "'manage,search_metadata'"
    )) {
        Assert-Test ($mainSource.Contains($snippet, [StringComparison]::Ordinal)) `
            "verify-desktop-session-lifecycle.ps1 missing isolated grant bootstrap: $snippet"
    }
    Assert-Test (-not $mainSource.Contains('consent --grant', [StringComparison]::Ordinal) -and
        -not $mainSource.Contains("'consent'", [StringComparison]::Ordinal)) `
        'verify-desktop-session-lifecycle.ps1 must keep recording consent undecided'

    $zombieChild = Start-Process -FilePath (Get-Process -Id $PID).Path `
        -ArgumentList @('-NoProfile', '-NonInteractive', '-Command', 'exit 0') `
        -WindowStyle Hidden -PassThru
    try {
        $zombieIdentity = Get-DesktopRootIdentity -ProcessId $zombieChild.Id
        if ([string]::IsNullOrEmpty($zombieIdentity)) {
            # If the child exited before creation time could be queried, test with a brief sleep.
            $zombieChild.Dispose()
            $zombieChild = Start-Process -FilePath (Get-Process -Id $PID).Path `
                -ArgumentList @('-NoProfile', '-NonInteractive', '-Command', 'Start-Sleep -Milliseconds 600') `
                -WindowStyle Hidden -PassThru
            $zombieIdentity = Get-DesktopRootIdentity -ProcessId $zombieChild.Id
        }
        Assert-Test (-not [string]::IsNullOrEmpty($zombieIdentity)) `
            'failed to capture identity of short-lived zombie child'
        Assert-Test ($zombieChild.WaitForExit(10000)) `
            'short-lived zombie child did not exit'
        $zombieStop = Stop-DesktopOwnedIdentities -Identities @($zombieIdentity) -Force
        Assert-Test ($zombieStop.already_gone -eq 1 -and $zombieStop.stopped -eq 0) `
            "zombie handle was not treated as already_exited (already_gone=$($zombieStop.already_gone) stopped=$($zombieStop.stopped))"
    } finally {
        if ($null -ne $zombieChild) {
            if (-not $zombieChild.HasExited) {
                try { $zombieChild.Kill($true) } catch {}
                [void]$zombieChild.WaitForExit(5000)
            }
            $zombieChild.Dispose()
        }
    }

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
        vram_absolute_ceiling_independent_of_baseline = $true
        non_loopback_rejected = $true
        wrong_exit_rejected = $true
        same_window_reuse_verified = $true
        recreated_window_with_same_ui_pid_rejected = $true
        identity_reuse_rejected_before_termination = $true
        cleanup_limited_to_explicit_identity = $true
        verified_profile_claim_requires_live_ui_identity = $true
        unverified_profile_rejected = $true
        profile_cleanup_preserves_unrelated_same_prefix = $true
        profile_cleanup_blocks_live_owner_and_pid_reuse = $true
        profile_cleanup_rejects_reparse = $true
        raw_window_titles_not_serialized = $true
        known_orphan_detectable_after_parent_crash = $true
        bounded_profile_cleanup = $true
        unauthorized_exit_code = $blockedExit
        unauthorized_side_effects = $false
        invalid_authorized_exit_code = $invalidAuthorizedExit
        candidate_binary_mismatch_exit_code = $candidateMismatchExit
        matched_binary_launch_failure_exit_code = $orchestrationExit
        matched_binary_binding_recorded = $true
        orchestration_failure_exit_code = $residualOutcome.ExitCode
        orchestration_missing_sample_exit_code = $missingSampleOutcome.ExitCode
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
