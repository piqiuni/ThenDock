#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDirectory,
    [Parameter(Mandatory)][string]$ThendockExe,
    [Parameter(Mandatory)][string]$DataDir,
    [Parameter(Mandatory)][int]$ProcessId,
    [Parameter(Mandatory)][string]$ReadyFile,
    [ValidateSet(
        'activity', 'screen_capture', 'ocr', 'indexing', 'compression',
        'agent_adapters', 'restore_adapters', 'mcp'
    )]
    [string[]]$Module = @(
        'activity', 'screen_capture', 'ocr', 'agent_adapters',
        'restore_adapters', 'mcp'
    ),
    [ValidateRange(2, 3600)][int]$BaselineSeconds = 4,
    [ValidateRange(2, 3600)][int]$ActiveSeconds = 4,
    [ValidateRange(0, 600)][int]$SettleSeconds = 2,
    [ValidateRange(0, 20)][int]$Cycles = 2,
    [ValidateRange(1, 60)][int]$SampleIntervalSeconds = 1,
    [ValidateRange(0, 256)][double]$MemoryReturnToleranceMb = 4.0,
    [ValidateRange(0, 16)][int]$ThreadHandleTolerance = 0,
    [ValidateRange(1, 5)][int]$OwnershipDiagnosticSamples = 3,
    [ValidateRange(0, 1000)][int]$OwnershipDiagnosticIntervalMilliseconds = 125,
    [switch]$SessionStdin,
    [switch]$AuthorizedDedicatedEnvironment
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')
. (Join-Path $PSScriptRoot 'thendock-runtime-session.ps1')
. (Join-Path $PSScriptRoot 'module-resource-ownership.ps1')
$LifecycleModuleNames = @(
    'activity', 'screen_capture', 'ocr', 'indexing', 'compression',
    'agent_adapters', 'restore_adapters', 'mcp'
)
$healthClient = $null
$runtimeSession = $null
$readyEndpoint = $null
$ownershipWorker = $null

if (-not $AuthorizedDedicatedEnvironment) {
    [Console]::Error.WriteLine(
        'error: module lifecycle measurement requires -AuthorizedDedicatedEnvironment on a dedicated isolated Windows desktop.'
    )
    exit 2
}
if (-not $SessionStdin) {
    [Console]::Error.WriteLine(
        'error: module lifecycle measurement requires one-time UI session credentials; pass -SessionStdin and supply the launcher JSON only through a controlled stdin pipe.'
    )
    exit 2
}
if (-not $IsWindows) {
    [Console]::Error.WriteLine('error: module lifecycle measurement requires Windows.')
    exit 2
}

function Stop-Measurement {
    param([string]$Code, [int]$ExitCode = 2)
    $errorRecord = [InvalidOperationException]::new($Code)
    $errorRecord.Data['exit_code'] = $ExitCode
    throw $errorRecord
}

function Close-MeasurementSessionClient {
    if ($null -ne $script:healthClient) {
        $script:healthClient.Dispose()
        $script:healthClient = $null
    }
    $script:runtimeSession = $null
}

function Invoke-ThendockJson {
    param([string[]]$Arguments)
    $output = & $ThendockExe --data-dir $DataDir @Arguments 2>$null
    if ($LASTEXITCODE -ne 0) {
        Stop-Measurement "thendock command failed for module lifecycle measurement" 3
    }
    try {
        return (($output -join "`n") | ConvertFrom-Json -Depth 32)
    } catch {
        Stop-Measurement "thendock returned invalid JSON for module lifecycle measurement" 3
    }
}

function Set-ModuleEnabled {
    param([string]$Name, [bool]$Enabled, [int]$TimeoutSeconds = 15)
    $flag = if ($Enabled) { '--enable' } else { '--disable' }
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    do {
        $state = Invoke-ThendockJson -Arguments @('modules', $flag, $Name, '--json')
        if ($state.fail_closed -eq $true) {
            Stop-Measurement "module configuration is fail-closed" 3
        }
        $configured = @($state.configured_modules)
        $effective = @($state.effective_modules)
        $configuredReady = if ($Enabled) { $configured -contains $Name } else { $configured -notcontains $Name }
        if ($configuredReady) {
            return $state
        }
        Start-Sleep -Milliseconds 250
    } while ([DateTime]::UtcNow -lt $deadline)
    Stop-Measurement "module configuration did not converge" 3
}

function Restore-ModuleConfiguration {
    param([string[]]$OriginalModules)
    foreach ($name in $LifecycleModuleNames) {
        $enabled = $OriginalModules -contains $name
        [void](Set-ModuleEnabled -Name $name -Enabled $enabled)
    }
}

function Set-IsolatedModuleTopology {
    param([string]$Target)

    $required = @()
    if ($Target -eq 'screen_capture') {
        $required = @('activity')
    }

    foreach ($name in $LifecycleModuleNames) {
        if ($name -eq $Target) { continue }
        $enabled = $required -contains $name
        [void](Set-ModuleEnabled -Name $name -Enabled $enabled)
    }
    foreach ($name in $LifecycleModuleNames) {
        if ($name -eq $Target) { continue }
        Wait-RuntimeModuleState -Name $name -Effective ($required -contains $name)
    }
}

function Get-RuntimeProcessAttribution {
    param([int]$RootId)
    $rows = @(
        Get-CimInstance Win32_Process -Property `
            ProcessId, ParentProcessId, Name, CreationDate -ErrorAction Stop
    )
    $processes = foreach ($row in $rows) {
        $created = 0L
        if ($row.CreationDate -is [DateTime]) {
            $date = [DateTime]$row.CreationDate
            if ($date.Kind -eq [DateTimeKind]::Local) { $date = $date.ToUniversalTime() }
            elseif ($date.Kind -eq [DateTimeKind]::Unspecified) {
                $date = [DateTime]::SpecifyKind($date, [DateTimeKind]::Utc)
            }
            $created = $date.ToFileTimeUtc()
        }
        [pscustomobject]@{
            Id = [int]$row.ProcessId
            ParentId = [int]$row.ParentProcessId
            Name = [string]$row.Name
            CreatedFileTime = [long]$created
        }
    }
    return Get-ProcessTreeAttribution `
        -Processes @($processes) `
        -RootIds @($RootId)
}

function Get-ListenerCount {
    param([int[]]$TreeIds)
    $set = [Collections.Generic.HashSet[int]]::new()
    foreach ($id in $TreeIds) { [void]$set.Add($id) }
    $lines = & netstat.exe -ano -p tcp 2>$null
    $count = 0
    foreach ($line in $lines) {
        $fields = ([string]$line).Trim() -split '\s+'
        if ($fields.Count -ge 5 -and
            $fields[3].ToUpperInvariant() -eq 'LISTENING' -and
            $set.Contains([int]$fields[-1])) {
            $count += 1
        }
    }
    return $count
}

function Get-RuntimeSupplement {
    $attribution = Get-RuntimeProcessAttribution -RootId $ProcessId
    $ids = @($attribution.IncludedIds)
    $threads = 0
    $handles = 0
    foreach ($id in $ids) {
        $process = Get-Process -Id $id -ErrorAction Stop
        $threads += $process.Threads.Count
        $handles += $process.HandleCount
    }
    $health = Get-ThendockRuntimeHealth `
        -Client $script:healthClient `
        -Origin $script:readyEndpoint.Origin
    $readback = ConvertTo-ThendockRuntimeReadback -Health $health
    return [pscustomobject]@{
        ProcessCount = $ids.Count
        Threads = $threads
        Handles = $handles
        Listeners = Get-ListenerCount -TreeIds $ids
        BufferedFrameBytes = $readback.BufferedFrameBytes
        BufferStatus = $readback.BufferStatus
        CaptureLive = [bool]$readback.CaptureLive
        ActivityLive = [bool]$readback.ActivityLive
        ConfiguredModules = @($readback.ConfiguredModules)
        EffectiveModules = @($readback.EffectiveModules)
        RuntimeStatus = [string]$readback.RuntimeStatus
        ExcludedHostCount = [int]$attribution.ExcludedHostIds.Count
        ExcludedHosts = @($attribution.ExcludedHostNames)
    }
}

function Wait-RuntimeModuleState {
    param(
        [string]$Name,
        [bool]$Effective,
        [int]$TimeoutSeconds = 15
    )
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    do {
        $supplement = Get-RuntimeSupplement
        $isEffective = @($supplement.EffectiveModules) -contains $Name
        if ($isEffective -eq $Effective) {
            return
        }
        Start-Sleep -Milliseconds 250
    } while ([DateTime]::UtcNow -lt $deadline)
    Stop-Measurement "running ThenDock did not apply module $Name=$($Effective.ToString().ToLowerInvariant())" 3
}

$pwshPath = (Get-Process -Id $PID).Path
$measureScript = Join-Path $PSScriptRoot 'measure-windows-beta.ps1'

function Measure-Phase {
    param(
        [string]$ModuleName,
        [string]$Phase,
        [int]$DurationSeconds,
        [int]$Cycle,
        [AllowNull()][object]$OwnershipSnapshots = $null
    )
    $safeLabel = Assert-SafeLabel -Value "$ModuleName-$Phase-$Cycle" -Name 'phase'
    $rawName = "$safeLabel.json"
    $rawPath = Join-Path $rawDirectory $rawName
    $ownershipSnapshot = New-UnavailableModuleOwnershipSnapshot `
        -Reason 'diagnostic_not_started'
    $diagnosticRequest = $null
    $strictProcess = $null
    $strictStdout = $null
    $strictStderr = $null
    try {
        if ($null -ne $script:ownershipWorker) {
            try {
                $diagnosticRequest = Start-ModuleOwnershipDiagnosticRequest `
                    -Worker $script:ownershipWorker `
                    -RootProcessId $ProcessId `
                    -ExpectedExecutable $ThendockExe `
                    -Samples $OwnershipDiagnosticSamples `
                    -SampleIntervalMilliseconds $OwnershipDiagnosticIntervalMilliseconds
            } catch {
                Stop-ModuleOwnershipDiagnosticWorker `
                    -Worker $script:ownershipWorker
                $script:ownershipWorker = $null
            }
        }
        if ($null -eq $diagnosticRequest -and $null -eq $script:ownershipWorker) {
            try {
                $script:ownershipWorker =
                    Start-ModuleOwnershipDiagnosticWorker
                $diagnosticRequest = Start-ModuleOwnershipDiagnosticRequest `
                    -Worker $script:ownershipWorker `
                    -RootProcessId $ProcessId `
                    -ExpectedExecutable $ThendockExe `
                    -Samples $OwnershipDiagnosticSamples `
                    -SampleIntervalMilliseconds $OwnershipDiagnosticIntervalMilliseconds
            } catch {
                Stop-ModuleOwnershipDiagnosticWorker `
                    -Worker $script:ownershipWorker
                $script:ownershipWorker = $null
                $diagnosticRequest = $null
            }
        }

        $strictInfo = [Diagnostics.ProcessStartInfo]::new()
        $strictInfo.FileName = $pwshPath
        $strictInfo.UseShellExecute = $false
        $strictInfo.CreateNoWindow = $true
        $strictInfo.RedirectStandardOutput = $true
        $strictInfo.RedirectStandardError = $true
        foreach ($argument in @(
            '-NoProfile', '-File', $measureScript,
            '-Stage', 'Collection',
            '-ProcessId', [string]$ProcessId,
            '-DurationSeconds', [string]$DurationSeconds,
            '-SampleIntervalSeconds', [string]$SampleIntervalSeconds,
            '-ScenarioKind', 'custom',
            '-ScenarioName', $safeLabel,
            '-Policy', 'balanced',
            '-OutputPath', $rawPath
        )) {
            [void]$strictInfo.ArgumentList.Add($argument)
        }
        $strictProcess = [Diagnostics.Process]::Start($strictInfo)
        $strictStdout = $strictProcess.StandardOutput.ReadToEndAsync()
        $strictStderr = $strictProcess.StandardError.ReadToEndAsync()
        while (-not $strictProcess.HasExited) {
            if ($null -ne $diagnosticRequest -and
                $diagnosticRequest.ReadTask.IsCompleted) {
                $completed = Complete-ModuleOwnershipDiagnosticRequest `
                    -Request $diagnosticRequest
                $ownershipSnapshot = $completed.Snapshot
                if (-not $completed.WorkerHealthy) {
                    Stop-ModuleOwnershipDiagnosticWorker `
                        -Worker $script:ownershipWorker -NoWait
                    $script:ownershipWorker = $null
                }
                $diagnosticRequest = $null
            }
            [void]$strictProcess.WaitForExit(25)
        }
        [void]$strictProcess.WaitForExit()
        $strictExitCode = $strictProcess.ExitCode
        [void]$strictStdout.GetAwaiter().GetResult()
        [void]$strictStderr.GetAwaiter().GetResult()
        if ($null -ne $diagnosticRequest) {
            $ownershipSnapshot = New-UnavailableModuleOwnershipSnapshot `
                -Reason 'diagnostic_did_not_complete_inside_phase'
            Stop-ModuleOwnershipDiagnosticWorker `
                -Worker $script:ownershipWorker -NoWait
            $script:ownershipWorker = $null
            $diagnosticRequest = $null
        }
        if ($strictExitCode -ne 0 -or
            -not (Test-Path -LiteralPath $rawPath -PathType Leaf)) {
            Stop-Measurement "windowed process-tree measurement did not complete" 3
        }
        $document = (Get-Content -LiteralPath $rawPath -Raw |
            ConvertFrom-Json -Depth 32 -DateKind String)
        if ($document.kind -ne 'thendock.windows_beta_measurement' -or
            $document.dataset_ready -ne $true) {
            Stop-Measurement "windowed process-tree measurement was incomplete" 3
        }
        $metrics = $document.summary.metrics
        $supplement = Get-RuntimeSupplement
    } finally {
        if ($null -ne $strictProcess -and -not $strictProcess.HasExited) {
            try { $strictProcess.Kill() } catch {}
            [void]$strictProcess.WaitForExit(1000)
        }
        if ($null -ne $diagnosticRequest) {
            Stop-ModuleOwnershipDiagnosticWorker `
                -Worker $script:ownershipWorker -NoWait
            $script:ownershipWorker = $null
        }
        if ($null -ne $strictProcess) {
            try { $strictProcess.Dispose() } catch {}
        }
    }
    if ($null -ne $OwnershipSnapshots) {
        [void]$OwnershipSnapshots.Add([pscustomobject]@{
            Module = $ModuleName
            Phase = $Phase
            Cycle = $Cycle
            Snapshot = $ownershipSnapshot
        })
    }
    return [ordered]@{
        schema_version = 1
        module = $ModuleName
        phase = $Phase
        cycle = $Cycle
        data_origin = 'automated_harness'
        authorized_dedicated_environment = $true
        timestamp = [DateTimeOffset]::UtcNow.ToString('o')
        sample_count = [int]$document.summary.sample_count
        private_working_set_mean_mb = [double]$metrics.private_working_set_mb.mean
        private_working_set_peak_mb = [double]$metrics.private_working_set_mb.peak
        cpu_mean_pct = [double]$metrics.cpu_pct.mean
        cpu_peak_pct = [double]$metrics.cpu_pct.peak
        disk_write_bytes_delta = [double]$metrics.disk_write_bytes_delta.total
        threads = [int]$supplement.Threads
        handles = [int]$supplement.Handles
        listeners = [int]$supplement.Listeners
        buffered_frame_bytes = $supplement.BufferedFrameBytes
        buffer_metric_status = $supplement.BufferStatus
        process_count = [int]$supplement.ProcessCount
        capture_live = [bool]$supplement.CaptureLive
        activity_live = [bool]$supplement.ActivityLive
        configured_modules = @($supplement.ConfiguredModules)
        effective_modules = @($supplement.EffectiveModules)
        excluded_os_host_process_count = [int]$supplement.ExcludedHostCount
        excluded_os_host_processes = @($supplement.ExcludedHosts)
        ownership_identity_snapshot = $ownershipSnapshot.SafeSummary
        raw_measurement_file = "raw/$rawName"
    }
}

function Get-ClosedReasons {
    param([object]$Baseline, [object]$Candidate)
    $reasons = [Collections.Generic.List[string]]::new()
    if ([double]$Candidate.private_working_set_mean_mb -gt
        ([double]$Baseline.private_working_set_mean_mb + $MemoryReturnToleranceMb)) {
        $reasons.Add('private_working_set_above_baseline')
    }
    if ([int]$Candidate.threads -gt ([int]$Baseline.threads + $ThreadHandleTolerance)) {
        $reasons.Add('threads_above_baseline')
    }
    if ([int]$Candidate.handles -gt ([int]$Baseline.handles + $ThreadHandleTolerance)) {
        $reasons.Add('handles_above_baseline')
    }
    if ([int]$Candidate.listeners -gt [int]$Baseline.listeners) {
        $reasons.Add('listeners_above_baseline')
    }
    if ($null -ne $Candidate.buffered_frame_bytes -and
        $null -ne $Baseline.buffered_frame_bytes -and
        [uint64]$Candidate.buffered_frame_bytes -gt [uint64]$Baseline.buffered_frame_bytes) {
        $reasons.Add('buffered_bytes_above_baseline')
    }
    return @($reasons)
}

if ($BaselineSeconds -lt $SampleIntervalSeconds -or $ActiveSeconds -lt $SampleIntervalSeconds) {
    [Console]::Error.WriteLine('error: measurement phases must be at least SampleIntervalSeconds.')
    exit 2
}

try {
    $resolvedExe = [IO.Path]::GetFullPath($ThendockExe)
    if (-not (Test-Path -LiteralPath $resolvedExe -PathType Leaf) -or
        [IO.Path]::GetFileName($resolvedExe) -ine 'thendock.exe') {
        Stop-Measurement 'measurement_executable_invalid' 2
    }
    $resolvedData = Resolve-ThendockIsolatedDataDirectory -Path $DataDir
    try {
        $target = Get-Process -Id $ProcessId -ErrorAction Stop
    } catch {
        Stop-Measurement 'measurement_process_unavailable' 2
    }
    if ($null -eq $target.Path -or
        -not ([StringComparer]::OrdinalIgnoreCase.Equals(
            [IO.Path]::GetFullPath($target.Path), $resolvedExe))) {
        Stop-Measurement 'measurement_process_identity_invalid' 2
    }
    $output = Resolve-ThendockOutputDirectoryWithoutCreation -Path $OutputDirectory
    $ThendockExe = $resolvedExe
    $DataDir = $resolvedData
} catch {
    $explicitCode = $_.Exception.Data['exit_code']
    $reason = if ($null -ne $explicitCode) {
        $_.Exception.Message
    } else {
        'measurement_inputs_invalid'
    }
    [Console]::Error.WriteLine("error: $reason")
    exit 2
}

try {
    $readyEndpoint = Get-ThendockReadyEndpoint `
        -ReadyFile $ReadyFile `
        -RootProcessId $ProcessId `
        -ExpectedExecutable $ThendockExe
} catch {
    $explicitCode = $_.Exception.Data['exit_code']
    $reason = if ($null -ne $explicitCode) {
        $_.Exception.Message
    } else {
        'measurement endpoint failed safety validation'
    }
    [Console]::Error.WriteLine("error: $reason")
    $exitCode = if ($null -ne $explicitCode -and [int]$explicitCode -eq 2) { 2 } else { 3 }
    exit $exitCode
}

try {
    $runtimeSession = Read-ThendockSessionFromPipe
    $healthClient = New-ThendockRuntimeHttpClient `
        -Session $runtimeSession `
        -Origin $readyEndpoint.Origin
} catch {
    $explicitCode = $_.Exception.Data['exit_code']
    $reason = if ($null -ne $explicitCode) {
        $_.Exception.Message
    } else {
        'runtime readback session initialization failed'
    }
    [Console]::Error.WriteLine("error: $reason")
    Close-MeasurementSessionClient
    $exitCode = if ($null -ne $explicitCode -and [int]$explicitCode -eq 2) { 2 } else { 3 }
    exit $exitCode
}

try {
    $initialStatus = Invoke-ThendockJson -Arguments @('modules', '--json')
    if ($initialStatus.fail_closed -eq $true) {
        Stop-Measurement 'module configuration is unavailable; reset defaults in the isolated environment first' 3
    }
    $originalModules = @($initialStatus.configured_modules)
    $consent = Invoke-ThendockJson -Arguments @('consent', '--json')
    if ($consent.consent -ne 'granted') {
        Stop-Measurement 'explicit recording consent is required before real module measurement' 3
    }
    if ((Get-RuntimeSupplement).RuntimeStatus -ne 'running') {
        Stop-Measurement 'isolated ThenDock runtime must be running before module measurement' 3
    }
} catch {
    $explicitCode = $_.Exception.Data['exit_code']
    $reason = if ($null -ne $explicitCode) {
        $_.Exception.Message
    } else {
        'authenticated runtime state readback failed'
    }
    [Console]::Error.WriteLine("error: $reason")
    Close-MeasurementSessionClient
    $exitCode = if ($null -ne $explicitCode -and [int]$explicitCode -eq 2) { 2 } else { 3 }
    exit $exitCode
}

try {
    $output = Resolve-ThendockOutputDirectoryWithoutCreation -Path $output
    $rawDirectory = Join-Path $output 'raw'
    [void][IO.Directory]::CreateDirectory($rawDirectory)
    $validatedRaw = Resolve-ThendockOutputDirectoryWithoutCreation `
        -Path $rawDirectory
    if (-not [StringComparer]::OrdinalIgnoreCase.Equals(
            $validatedRaw, $rawDirectory
        )) {
        Stop-Measurement 'output_directory_invalid' 2
    }
} catch {
    [Console]::Error.WriteLine('error: measurement output directory could not be created')
    Close-MeasurementSessionClient
    exit 2
}

try {
    $script:ownershipWorker = Start-ModuleOwnershipDiagnosticWorker `
        -WaitForReady
} catch {
    $script:ownershipWorker = $null
}

$moduleReports = [Collections.Generic.List[object]]::new()
$failed = $false
$configurationMayHaveChanged = $false
try {
    foreach ($name in $Module) {
        $observations = [Collections.Generic.List[object]]::new()
        $ownershipSnapshots = [Collections.Generic.List[object]]::new()
        $configurationMayHaveChanged = $true
        Set-IsolatedModuleTopology -Target $name
        [void](Set-ModuleEnabled -Name $name -Enabled $false)
        Wait-RuntimeModuleState -Name $name -Effective $false
        Start-Sleep -Seconds $SettleSeconds
        $baseline = Measure-Phase -ModuleName $name -Phase 'closed_baseline' `
            -DurationSeconds $BaselineSeconds -Cycle 0 `
            -OwnershipSnapshots $ownershipSnapshots
        $observations.Add($baseline)

        [void](Set-ModuleEnabled -Name $name -Enabled $true)
        Wait-RuntimeModuleState -Name $name -Effective $true
        Start-Sleep -Seconds $SettleSeconds
        $enabled = Measure-Phase -ModuleName $name -Phase 'enabled' `
            -DurationSeconds $ActiveSeconds -Cycle 0 `
            -OwnershipSnapshots $ownershipSnapshots
        $observations.Add($enabled)
        $stable = Measure-Phase -ModuleName $name -Phase 'stable' `
            -DurationSeconds $ActiveSeconds -Cycle 0 `
            -OwnershipSnapshots $ownershipSnapshots
        $observations.Add($stable)

        [void](Set-ModuleEnabled -Name $name -Enabled $false)
        Wait-RuntimeModuleState -Name $name -Effective $false
        Start-Sleep -Seconds $SettleSeconds
        $disabled = Measure-Phase -ModuleName $name -Phase 'disabled' `
            -DurationSeconds $BaselineSeconds -Cycle 0 `
            -OwnershipSnapshots $ownershipSnapshots
        $observations.Add($disabled)

        for ($cycle = 1; $cycle -le $Cycles; $cycle++) {
            [void](Set-ModuleEnabled -Name $name -Enabled $true)
            Wait-RuntimeModuleState -Name $name -Effective $true
            Start-Sleep -Seconds $SettleSeconds
            $observations.Add((Measure-Phase -ModuleName $name -Phase 'repeat_cycle_active' `
                -DurationSeconds $ActiveSeconds -Cycle $cycle `
                -OwnershipSnapshots $ownershipSnapshots))
            [void](Set-ModuleEnabled -Name $name -Enabled $false)
            Wait-RuntimeModuleState -Name $name -Effective $false
            Start-Sleep -Seconds $SettleSeconds
            $observations.Add((Measure-Phase -ModuleName $name -Phase 'repeat_cycle_closed' `
                -DurationSeconds $BaselineSeconds -Cycle $cycle `
                -OwnershipSnapshots $ownershipSnapshots))
        }
        $closed = @($observations | Where-Object {
            $_.phase -in @('closed_baseline', 'disabled', 'repeat_cycle_closed')
        })
        $unreturned = [Collections.Generic.List[string]]::new()
        foreach ($sample in ($closed | Where-Object { $_.phase -ne 'closed_baseline' })) {
            foreach ($reason in (Get-ClosedReasons -Baseline $baseline -Candidate $sample)) {
                if (-not $unreturned.Contains($reason)) { $unreturned.Add($reason) }
            }
        }
        $activated = @($observations | Where-Object {
            $_.phase -in @('enabled', 'stable', 'repeat_cycle_active') -and
            ([double]$_.private_working_set_mean_mb -gt
                ([double]$baseline.private_working_set_mean_mb + $MemoryReturnToleranceMb) -or
             [int]$_.threads -gt ([int]$baseline.threads + $ThreadHandleTolerance) -or
             [int]$_.handles -gt ([int]$baseline.handles + $ThreadHandleTolerance) -or
             [int]$_.listeners -gt [int]$baseline.listeners)
        }).Count
        $returned = $unreturned.Count -eq 0
        $verdict = if (-not $returned) {
            'not_returned'
        } elseif ($activated -gt 0) {
            'activated_and_returned'
        } else {
            'returned_without_observable_resident_delta'
        }
        $ownershipDiagnostic = Get-ModuleOwnershipDiagnostic `
            -PhaseSnapshots @($ownershipSnapshots) `
            -ClosedReasons @($unreturned)
        $moduleReports.Add([ordered]@{
            module = $name
            verdict = $verdict
            resources_returned = $returned
            activation_observed = $activated -gt 0
            isolated_module_under_test = $true
            prerequisite_modules = if ($name -eq 'screen_capture') { @('activity') } else { @() }
            unreturned_reason = if ($returned) { $null } else { @($unreturned) }
            ownership_diagnostic = $ownershipDiagnostic
            observations = @($observations)
        })
    }
} catch {
    $explicitCode = $_.Exception.Data['exit_code']
    $reason = if ($null -ne $explicitCode) {
        $_.Exception.Message
    } else {
        "unexpected module lifecycle measurement failure"
    }
    [Console]::Error.WriteLine("error: $reason")
    $failed = $true
} finally {
    if ($configurationMayHaveChanged) {
        try {
            Restore-ModuleConfiguration -OriginalModules $originalModules
        } catch {
            $failed = $true
        }
    }
    Close-MeasurementSessionClient
    Stop-ModuleOwnershipDiagnosticWorker -Worker $script:ownershipWorker
    $script:ownershipWorker = $null
}

$expectedPhaseCount = Get-ModuleLifecycleExpectedPhaseCount `
    -ModuleCount $Module.Count -Cycles $Cycles
$report = New-ModuleLifecycleReport `
    -ModuleReports @($moduleReports) `
    -Failed $failed `
    -ExpectedPhaseCount $expectedPhaseCount `
    -OwnershipDiagnosticSamples $OwnershipDiagnosticSamples `
    -OwnershipDiagnosticIntervalMilliseconds `
        $OwnershipDiagnosticIntervalMilliseconds
$passed = $report.status -eq 'PASS'
$reportPath = Join-Path $output 'module-lifecycle-report.json'
Write-SafeJson -ResolvedPath $reportPath -Value $report
Write-Output $report.status
Write-Output 'report=module-lifecycle-report.json'
if (-not $passed) { exit 1 }
