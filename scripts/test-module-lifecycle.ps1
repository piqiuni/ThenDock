#Requires -Version 7.0
[CmdletBinding()]
param([string]$ThendockExe)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$measureScript = Join-Path $PSScriptRoot 'measure-module-lifecycle.ps1'
$sessionMeasureScript = Join-Path $PSScriptRoot 'measure-module-lifecycle-session.ps1'
$measureWindowsScript = Join-Path $PSScriptRoot 'measure-windows-beta.ps1'
$commonScript = Join-Path $PSScriptRoot 'windows-beta-common.ps1'
$sessionHelper = Join-Path $PSScriptRoot 'thendock-runtime-session.ps1'
$ownershipScript = Join-Path $PSScriptRoot 'module-resource-ownership.ps1'
$ownershipWorkerScript = Join-Path $PSScriptRoot 'measure-module-ownership-diagnostic.ps1'
$pwshPath = (Get-Process -Id $PID).Path
$token = [guid]::NewGuid().ToString('N')
$tempRoot = [IO.Path]::TrimEndingDirectorySeparator(
    [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
) + [IO.Path]::DirectorySeparatorChar
$scratch = Join-Path ([IO.Path]::GetTempPath()) "then-dock-module-selftest-$token"
$capturedOutput = [Collections.Generic.List[string]]::new()
$runningProcesses = [Collections.Generic.List[Diagnostics.Process]]::new()
$allCredentials = [Collections.Generic.List[string]]::new()
$junctionParent = $null
$junctionTargetRoot = $null

function Assert-Test {
    param([bool]$Condition, [string]$Message)
    if (-not $Condition) {
        throw $Message
    }
}

function New-TestOwnershipSnapshot {
    param(
        [AllowEmptyCollection()][string[]]$ThreadKeys = @(),
        [AllowEmptyCollection()][string[]]$HandleKeys = @(),
        [AllowEmptyCollection()][string[]]$TransientThreadKeys = @(),
        [AllowEmptyCollection()][string[]]$TransientHandleKeys = @(),
        [bool]$Complete = $true
    )
    return [pscustomobject]@{
        DiagnosticComplete = $Complete
        SampleCount = 3
        ThreadStableKeys = @($ThreadKeys)
        HandleStableKeys = @($HandleKeys)
        ThreadTransientKeys = @($TransientThreadKeys)
        HandleTransientKeys = @($TransientHandleKeys)
        SafeSummary = [ordered]@{
            status = if ($Complete) { 'measured' } else { 'incomplete:fixture' }
            sample_count = 3
        }
    }
}

function New-TestCredential {
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $bearerBytes = [byte[]]::new(32)
        $csrfBytes = [byte[]]::new(32)
        $rng.GetBytes($bearerBytes)
        $rng.GetBytes($csrfBytes)
    } finally {
        $rng.Dispose()
    }
    $bearer = [Convert]::ToHexString($bearerBytes).ToLowerInvariant()
    $csrf = [Convert]::ToHexString($csrfBytes).ToLowerInvariant()
    return [pscustomobject]@{
        BearerToken = $bearer
        CsrfToken = $csrf
        Json = (@{
            schema_version = 1
            bearer_token = $bearer
            csrf_token = $csrf
        } | ConvertTo-Json -Compress) + "`n"
    }
}

function Assert-NoCredentialInArguments {
    param([string[]]$Arguments)
    foreach ($argument in $Arguments) {
        foreach ($credential in $allCredentials) {
            Assert-Test (-not $argument.Contains(
                $credential, [StringComparison]::Ordinal
            )) 'credential was placed in a process argument'
        }
    }
}

function Start-RedirectedProcess {
    param(
        [Parameter(Mandatory)][string]$FileName,
        [Parameter(Mandatory)][string[]]$Arguments,
        [Parameter(Mandatory)][AllowEmptyString()][string]$StandardInput,
        [int]$TimeoutSeconds = 30,
        [hashtable]$Environment = @{}
    )
    Assert-NoCredentialInArguments -Arguments $Arguments
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $FileName
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($argument in $Arguments) {
        [void]$info.ArgumentList.Add($argument)
    }
    foreach ($entry in $Environment.GetEnumerator()) {
        $info.Environment[[string]$entry.Key] = [string]$entry.Value
    }
    $process = [Diagnostics.Process]::Start($info)
    $runningProcesses.Add($process)
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    try {
        $process.StandardInput.Write($StandardInput)
        $process.StandardInput.Close()
        if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
            if (-not $process.HasExited) {
                $process.Kill()
            }
            [void]$process.WaitForExit(5000)
            throw 'redirected test process exceeded its bounded timeout'
        }
        $outText = $stdout.GetAwaiter().GetResult()
        $errText = $stderr.GetAwaiter().GetResult()
        $capturedOutput.Add($outText)
        $capturedOutput.Add($errText)
        return [pscustomobject]@{
            ExitCode = $process.ExitCode
            Stdout = $outText
            Stderr = $errText
        }
    } finally {
        if (-not $process.HasExited) {
            try { $process.Kill() } catch {}
            [void]$process.WaitForExit(5000)
        }
    }
}

function Start-NoRuntimeUi {
    param(
        [Parameter(Mandatory)][string]$Executable,
        [Parameter(Mandatory)][string]$DataDirectory,
        [Parameter(Mandatory)][string]$ReadyFile,
        [Parameter(Mandatory)][string]$SessionJson,
        [int]$DurationSeconds = 300
    )
    $arguments = @(
        '--data-dir', $DataDirectory, 'ui', '--session-stdin', '--no-runtime',
        '--agent-id', 'module-lifecycle-selftest', '--bind', '127.0.0.1:0',
        '--ready-file', $ReadyFile, '--duration', [string]$DurationSeconds, '--json'
    )
    Assert-NoCredentialInArguments -Arguments $arguments
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $Executable
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($argument in $arguments) {
        [void]$info.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::Start($info)
    $runningProcesses.Add($process)
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    try {
        $process.StandardInput.Write($SessionJson)
        $process.StandardInput.Close()
        $deadline = [DateTime]::UtcNow.AddSeconds(20)
        while (-not (Test-Path -LiteralPath $ReadyFile -PathType Leaf)) {
            if ($process.HasExited) {
                throw 'isolated production UI exited before writing its readiness file'
            }
            if ([DateTime]::UtcNow -ge $deadline) {
                throw 'isolated production UI did not become ready'
            }
            Start-Sleep -Milliseconds 100
        }
        return [pscustomobject]@{
            Process = $process
            StdoutTask = $stdout
            StderrTask = $stderr
        }
    } catch {
        if (-not $process.HasExited) {
            try { $process.Kill() } catch {}
        }
        [void]$process.WaitForExit(5000)
        throw
    }
}

function Complete-NoRuntimeUiCapture {
    param([Parameter(Mandatory)][object]$Ui)
    if (-not $Ui.Process.HasExited) {
        $Ui.Process.Kill()
    }
    [void]$Ui.Process.WaitForExit(5000)
    $capturedOutput.Add($Ui.StdoutTask.GetAwaiter().GetResult())
    $capturedOutput.Add($Ui.StderrTask.GetAwaiter().GetResult())
}

function Invoke-Measurement {
    param(
        [Parameter(Mandatory)][string]$Executable,
        [Parameter(Mandatory)][string]$DataDirectory,
        [Parameter(Mandatory)][string]$OutputDirectory,
        [Parameter(Mandatory)][int]$ProcessId,
        [Parameter(Mandatory)][string]$ReadyFile,
        [Parameter(Mandatory)][string]$SessionJson,
        [switch]$OmitSessionSwitch,
        [int]$TimeoutSeconds = 30
    )
    $arguments = [Collections.Generic.List[string]]::new()
    foreach ($argument in @(
        '-NoProfile', '-NonInteractive', '-File', $measureScript,
        '-AuthorizedDedicatedEnvironment', '-OutputDirectory', $OutputDirectory,
        '-ThendockExe', $Executable, '-DataDir', $DataDirectory,
        '-ProcessId', [string]$ProcessId, '-ReadyFile', $ReadyFile
    )) {
        $arguments.Add($argument)
    }
    if (-not $OmitSessionSwitch) {
        $arguments.Add('-SessionStdin')
    }
    return Start-RedirectedProcess `
        -FileName $pwshPath `
        -Arguments @($arguments) `
        -StandardInput $SessionJson `
        -TimeoutSeconds $TimeoutSeconds
}

function Invoke-SessionProbe {
    param(
        [Parameter(Mandatory)][string]$Executable,
        [Parameter(Mandatory)][int]$ProcessId,
        [Parameter(Mandatory)][string]$ReadyFile,
        [Parameter(Mandatory)][string]$SessionJson
    )
    $probe = @'
$ErrorActionPreference = 'Stop'
. $env:THENDOCK_TEST_SESSION_HELPER
try {
    $endpoint = Get-ThendockReadyEndpoint `
        -ReadyFile $env:THENDOCK_TEST_READY_FILE `
        -RootProcessId ([int]$env:THENDOCK_TEST_PROCESS_ID) `
        -ExpectedExecutable $env:THENDOCK_TEST_EXE
    $session = Read-ThendockSessionFromPipe
    $client = New-ThendockRuntimeHttpClient `
        -Session $session -Origin $endpoint.Origin
    try {
        $health = Get-ThendockRuntimeHealth `
            -Client $client -Origin $endpoint.Origin
        $readback = ConvertTo-ThendockRuntimeReadback -Health $health
        [ordered]@{
            schema_version = 1
            runtime_status = $readback.RuntimeStatus
            capture_live = $readback.CaptureLive
            activity_live = $readback.ActivityLive
            buffered_frame_bytes = $readback.BufferedFrameBytes
            buffer_metric_status = $readback.BufferStatus
            effective_modules = @($readback.EffectiveModules)
        } | ConvertTo-Json -Compress -Depth 8
        exit 0
    } finally {
        $client.Dispose()
    }
} catch {
    $code = $_.Exception.Data['then_dock_session_code']
    if ($null -eq $code) { $code = 'unexpected_probe_failure' }
    [Console]::Error.WriteLine([string]$code)
    $explicitExit = $_.Exception.Data['exit_code']
    if ($null -ne $explicitExit -and [int]$explicitExit -eq 2) { exit 2 }
    exit 3
}
'@
    return Start-RedirectedProcess `
        -FileName $pwshPath `
        -Arguments @('-NoProfile', '-NonInteractive', '-Command', $probe) `
        -StandardInput $SessionJson `
        -TimeoutSeconds 20 `
        -Environment @{
            THENDOCK_TEST_SESSION_HELPER = $sessionHelper
            THENDOCK_TEST_READY_FILE = $ReadyFile
            THENDOCK_TEST_PROCESS_ID = [string]$ProcessId
            THENDOCK_TEST_EXE = $Executable
        }
}

function Get-ModuleStateText {
    param([string]$Executable, [string]$DataDirectory)
    $lines = & $Executable --data-dir $DataDirectory modules --json 2>$null
    if ($LASTEXITCODE -ne 0) {
        throw 'isolated module state readback failed'
    }
    return (($lines -join "`n").Trim())
}

function Initialize-IsolatedUiData {
    param([string]$Executable, [string]$DataDirectory)
    & $Executable --data-dir $DataDirectory consent --grant --json 2>$null |
        Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw 'failed to seed isolated synthetic consent'
    }
    & $Executable --data-dir $DataDirectory grant --bootstrap-admin `
        --agent-id module-lifecycle-selftest `
        --permission manage,search_metadata --json 2>$null | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw 'failed to seed isolated synthetic UI grant'
    }
}

[void][IO.Directory]::CreateDirectory($scratch)
try {
    foreach ($scriptPath in @(
        $measureScript, $sessionMeasureScript, $measureWindowsScript,
        $commonScript, $sessionHelper, $ownershipScript, $ownershipWorkerScript
    )) {
        $tokens = $null
        $parseErrors = $null
        [Management.Automation.Language.Parser]::ParseFile(
            $scriptPath, [ref]$tokens, [ref]$parseErrors
        ) | Out-Null
        Assert-Test ($parseErrors.Count -eq 0) `
            "$([IO.Path]::GetFileName($scriptPath)) has a PowerShell syntax error"
    }

    $measureSource = [IO.File]::ReadAllText($measureScript)
    $sessionMeasureSource = [IO.File]::ReadAllText($sessionMeasureScript)
    $helperSource = [IO.File]::ReadAllText($sessionHelper)
    $ownershipSource = [IO.File]::ReadAllText($ownershipScript)
    $ownershipWorkerSource = [IO.File]::ReadAllText($ownershipWorkerScript)
    foreach ($requiredSnippet in @(
        'Read-ThendockSessionFromPipe',
        'Get-ThendockRuntimeHealth',
        'Get-ThendockReadyEndpoint',
        'Resolve-ThendockIsolatedDataDirectory',
        'Resolve-ThendockOutputDirectoryWithoutCreation',
        'PooledConnectionLifetime',
        'return checks still apply zero tolerance',
        'Start-ModuleOwnershipDiagnosticWorker',
        'Start-ModuleOwnershipDiagnosticRequest',
        'Complete-ModuleOwnershipDiagnosticRequest',
        'Get-ModuleOwnershipDiagnostic',
        'Get-ModuleStrictAggregateGate',
        'New-ModuleLifecycleReport'
    )) {
        $combinedSource =
            "$measureSource`n$helperSource`n$ownershipSource`n$ownershipWorkerSource"
        Assert-Test $combinedSource.Contains($requiredSnippet, [StringComparison]::Ordinal) `
            "runtime session measurement lost required behavior: $requiredSnippet"
    }
    Assert-Test (-not $measureSource.Contains('GetStringAsync', [StringComparison]::Ordinal)) `
        'module lifecycle measurement still issues an unauthenticated health GET'
    Assert-Test (-not $measureSource.Contains("Connection = 'close'", [StringComparison]::Ordinal)) `
        'module lifecycle measurement still opens per-request health connections'
    Assert-Test (-not $measureSource.Contains('Invoke-RestMethod', [StringComparison]::Ordinal)) `
        'module lifecycle measurement contains an unauthenticated legacy HTTP probe'
    Assert-Test (-not $measureSource.Contains(
        'Resolve-SafeDirectoryPath', [StringComparison]::Ordinal
    )) 'module lifecycle measurement lost non-creating output validation'
    Assert-Test (-not $sessionMeasureSource.Contains(
        'Resolve-SafeDirectoryPath', [StringComparison]::Ordinal
    )) 'trusted session launcher still creates OutputDirectory before child validation'
    foreach ($header in @('Authorization', 'Origin', 'x-thendock-csrf')) {
        Assert-Test $helperSource.Contains($header, [StringComparison]::Ordinal) `
            "session HTTP client does not set the required $header header"
    }
    foreach ($requiredSnippet in @(
        "RedirectStandardInput = `$true",
        '.StandardInput.Write($SessionJson)',
        "'--session-stdin'",
        "windows-beta-common.ps1",
        'measure-module-lifecycle.ps1',
        'Resolve-ThendockIsolatedDataDirectory',
        'Resolve-ThendockOutputDirectoryWithoutCreation',
        '-OwnershipDiagnosticSamples',
        '-OwnershipDiagnosticIntervalMilliseconds'
    )) {
        Assert-Test $sessionMeasureSource.Contains(
            $requiredSnippet, [StringComparison]::Ordinal
        ) 'trusted session launcher lost controlled stdin credential handoff'
    }
    $parameterAst = [Management.Automation.Language.Parser]::ParseFile(
        $measureScript, [ref]$null, [ref]$null
    ).ParamBlock.Parameters
    foreach ($parameter in $parameterAst) {
        $name = $parameter.Name.VariablePath.UserPath
        Assert-Test ($name -notmatch '(?i)(bearer|csrf|secret|password|token)') `
            'credential-like value was added as a measurement parameter'
    }
    $sessionParameterAst = [Management.Automation.Language.Parser]::ParseFile(
        $sessionMeasureScript, [ref]$null, [ref]$null
    ).ParamBlock.Parameters
    foreach ($parameter in $sessionParameterAst) {
        $name = $parameter.Name.VariablePath.UserPath
        Assert-Test ($name -notmatch '(?i)(bearer|csrf|secret|password|token)') `
            'credential-like value was added as a trusted-launcher parameter'
    }
    $phaseStart = $measureSource.IndexOf(
        'function Measure-Phase', [StringComparison]::Ordinal
    )
    $phaseEnd = $measureSource.IndexOf(
        'function Get-ClosedReasons', $phaseStart, [StringComparison]::Ordinal
    )
    Assert-Test ($phaseStart -ge 0 -and $phaseEnd -gt $phaseStart) `
        'could not locate Measure-Phase for cadence regression'
    $phaseBody = $measureSource.Substring(
        $phaseStart, $phaseEnd - $phaseStart
    )
    $requestStart = $phaseBody.IndexOf(
        'Start-ModuleOwnershipDiagnosticRequest', [StringComparison]::Ordinal
    )
    $strictInvoke = $phaseBody.IndexOf(
        '$strictProcess = [Diagnostics.Process]::Start($strictInfo)',
        [StringComparison]::Ordinal
    )
    $responseRead = $phaseBody.IndexOf(
        'Complete-ModuleOwnershipDiagnosticRequest', [StringComparison]::Ordinal
    )
    Assert-Test ($requestStart -ge 0 -and
        $strictInvoke -gt $requestStart -and
        $responseRead -gt $strictInvoke) `
        'ownership diagnostic request is not overlapped with the strict phase measurement'
    Assert-Test ($phaseBody.Contains(
        'while (-not $strictProcess.HasExited)',
        [StringComparison]::Ordinal
    ) -and $phaseBody.Contains(
        '-NoWait', [StringComparison]::Ordinal
    )) 'ownership diagnostic completion can wait beyond the strict phase'
    foreach ($forbidden in @(
        'Start-Sleep', 'WaitMilliseconds',
        'ReadLineAsync().Wait'
    )) {
        Assert-Test (-not $phaseBody.Contains(
            $forbidden, [StringComparison]::Ordinal
        )) "ownership diagnostic introduced cadence delay: $forbidden"
    }

    if ([string]::IsNullOrWhiteSpace($ThendockExe)) {
        $ThendockExe = Join-Path $repoRoot 'target\debug\thendock.exe'
        if (-not (Test-Path -LiteralPath $ThendockExe -PathType Leaf)) {
            if ([string]::IsNullOrWhiteSpace($env:CARGO_BUILD_JOBS)) {
                $env:CARGO_BUILD_JOBS = '2'
            }
            & cargo build --locked -p thendock-app --bin thendock
            Assert-Test ($LASTEXITCODE -eq 0) 'failed to build the isolated production binary'
        }
    }
    $ThendockExe = [IO.Path]::GetFullPath($ThendockExe)
    Assert-Test (Test-Path -LiteralPath $ThendockExe -PathType Leaf) `
        'the production binary for isolated session tests is missing'
    Assert-Test ([IO.Path]::GetFileName($ThendockExe) -ieq 'thendock.exe') `
        'isolated session tests require thendock.exe'

    $unauthorizedOutput = Join-Path $scratch 'unauthorized-output'
    $unauthorized = Start-RedirectedProcess `
        -FileName $pwshPath `
        -Arguments @(
            '-NoProfile', '-NonInteractive', '-File', $measureScript,
            '-OutputDirectory', $unauthorizedOutput,
            '-ThendockExe', $ThendockExe, '-DataDir', (Join-Path $scratch 'data'),
            '-ProcessId', [string]$PID, '-ReadyFile', (Join-Path $scratch 'missing-ready.txt')
        ) `
        -StandardInput '' `
        -TimeoutSeconds 20
    Assert-Test ($unauthorized.ExitCode -eq 2) `
        'unauthorized module lifecycle measurement must exit 2'
    Assert-Test (-not (Test-Path -LiteralPath $unauthorizedOutput)) `
        'unauthorized module lifecycle measurement created output'
    $unauthorizedSessionOutput = Join-Path $scratch 'unauthorized-session-output'
    $unauthorizedSession = Start-RedirectedProcess `
        -FileName $pwshPath `
        -Arguments @(
            '-NoProfile', '-NonInteractive', '-File', $sessionMeasureScript,
            '-OutputDirectory', $unauthorizedSessionOutput,
            '-ThendockExe', $ThendockExe,
            '-DataDir', (Join-Path $scratch 'data')
        ) `
        -StandardInput '' `
        -TimeoutSeconds 20
    Assert-Test ($unauthorizedSession.ExitCode -eq 2) `
        'unauthorized trusted session launcher must exit 2'
    Assert-Test (-not (Test-Path -LiteralPath $unauthorizedSessionOutput)) `
        'unauthorized trusted session launcher created output'

    . $commonScript
    . $sessionHelper
    . $ownershipScript
    $prospectiveOutput = Join-Path $scratch 'validated-without-creation'
    $normalizedOutput = Resolve-ThendockOutputDirectoryWithoutCreation `
        -Path $prospectiveOutput
    Assert-Test ([StringComparer]::OrdinalIgnoreCase.Equals(
        $normalizedOutput, [IO.Path]::GetFullPath($prospectiveOutput)
    )) 'non-creating output validation changed the requested path'
    Assert-Test (-not (Test-Path -LiteralPath $prospectiveOutput)) `
        'non-creating output validation created the output directory'

    $syntheticProcesses = @(
        [pscustomobject]@{ Id = 10; ParentId = 1; Name = 'thendock.exe'; CreatedFileTime = 100L }
        [pscustomobject]@{ Id = 11; ParentId = 10; Name = 'conhost.exe'; CreatedFileTime = 110L }
        [pscustomobject]@{ Id = 12; ParentId = 10; Name = 'thendock.exe'; CreatedFileTime = 120L }
        [pscustomobject]@{ Id = 13; ParentId = 12; Name = 'OpenConsole.exe'; CreatedFileTime = 130L }
        [pscustomobject]@{ Id = 14; ParentId = 10; Name = 'stale.exe'; CreatedFileTime = 90L }
        [pscustomobject]@{ Id = 15; ParentId = 12; Name = 'helper.exe'; CreatedFileTime = 140L }
    )
    $attribution = Get-ProcessTreeAttribution -Processes $syntheticProcesses -RootIds @(10)
    Assert-Test ((@($attribution.IncludedIds) -join ',') -eq '10,12,15') `
        'product process attribution did not preserve the product child and exclude OS hosts'
    Assert-Test ((@($attribution.ExcludedHostIds | Sort-Object) -join ',') -eq '11,13') `
        'OS console host exclusions were not recorded'
    Assert-Test ((@($attribution.ExcludedHostNames) -join ',') -eq 'conhost.exe,OpenConsole.exe') `
        'OS console host exclusion names were not recorded'
    $explicitHostRoot = Get-ProcessTreeAttribution `
        -Processes $syntheticProcesses -RootIds @(11)
    Assert-Test ((@($explicitHostRoot.IncludedIds) -join ',') -eq '11') `
        'explicitly selected root must remain included'

    $syntheticHealth = [pscustomobject]@{
        status = 'ok'
        runtime = [pscustomobject]@{
            status = 'running'
            activity = [pscustomobject]@{ live = $true }
            capture = [pscustomobject]@{ live = $true }
            capture_status = [pscustomobject]@{ buffered_frame_bytes = 4096 }
            module_state = [pscustomobject]@{
                configured_modules = @('activity', 'screen_capture')
                effective_modules = @('activity', 'screen_capture')
            }
        }
    }
    $syntheticReadback = ConvertTo-ThendockRuntimeReadback -Health $syntheticHealth
    Assert-Test ($syntheticReadback.BufferedFrameBytes -eq 4096) `
        'authenticated capture buffer readback lost buffered_frame_bytes'
    Assert-Test ($syntheticReadback.BufferStatus -eq 'measured') `
        'authenticated capture buffer readback was not marked measured'
    Assert-Test ((@($syntheticReadback.ConfiguredModules) -join ',') -eq
        'activity,screen_capture') `
        'authenticated readback did not preserve configured module state separately'

    Assert-Test ((Get-ModuleLifecycleExpectedPhaseCount `
        -ModuleCount 6 -Cycles 2) -eq 48) `
        'default lifecycle contract no longer has six modules x two cycles = 48 phases'

    $baselineOwnership = New-TestOwnershipSnapshot `
        -ThreadKeys @('T|100|1|1000|10000') `
        -HandleKeys @('H|Event|21|100|1|aaaa|bbbb|1')
    $activeOwnership = New-TestOwnershipSnapshot `
        -ThreadKeys @('T|100|1|1000|10000', 'T|100|1|1001|10001') `
        -HandleKeys @(
            'H|Event|21|100|1|aaaa|bbbb|1',
            'H|File|42|100|1|cccc|dddd|1'
        )
    $persistentPhases = @(
        [pscustomobject]@{ Phase = 'closed_baseline'; Cycle = 0; Snapshot = $baselineOwnership }
        [pscustomobject]@{ Phase = 'enabled'; Cycle = 0; Snapshot = $activeOwnership }
        [pscustomobject]@{ Phase = 'stable'; Cycle = 0; Snapshot = $activeOwnership }
        [pscustomobject]@{ Phase = 'disabled'; Cycle = 0; Snapshot = $activeOwnership }
        [pscustomobject]@{ Phase = 'repeat_cycle_active'; Cycle = 1; Snapshot = $activeOwnership }
        [pscustomobject]@{ Phase = 'repeat_cycle_closed'; Cycle = 1; Snapshot = $activeOwnership }
        [pscustomobject]@{ Phase = 'repeat_cycle_active'; Cycle = 2; Snapshot = $activeOwnership }
        [pscustomobject]@{ Phase = 'repeat_cycle_closed'; Cycle = 2; Snapshot = $activeOwnership }
    )
    $persistentDiagnostic = Get-ModuleOwnershipDiagnostic `
        -PhaseSnapshots $persistentPhases
    Assert-Test ($persistentDiagnostic.conclusion -eq
        'persistent_new_identity_after_repeat_close') `
        'ownership diagnostic missed a stable new thread/handle after repeated close'
    Assert-Test ($persistentDiagnostic.stable_after_repeat_close.thread_identity_count -eq 1 -and
        $persistentDiagnostic.stable_after_repeat_close.handle_identity_count -eq 1) `
        'ownership diagnostic lost stable identity counts'
    $diagnosticJson = $persistentDiagnostic | ConvertTo-Json -Depth 10
    Assert-Test (-not $diagnosticJson.Contains('ObjectToken') -and
        -not $diagnosticJson.Contains('HandleToken') -and
        -not $diagnosticJson.Contains('T|') -and
        -not $diagnosticJson.Contains('H|')) `
        'serialized module ownership diagnostic exposed opaque identity material'

    $transientPhases = @(
        [pscustomobject]@{ Phase = 'closed_baseline'; Cycle = 0; Snapshot = $baselineOwnership }
        [pscustomobject]@{ Phase = 'enabled'; Cycle = 0; Snapshot = $activeOwnership }
        [pscustomobject]@{ Phase = 'stable'; Cycle = 0; Snapshot = $activeOwnership }
        [pscustomobject]@{
            Phase = 'disabled'; Cycle = 0
            Snapshot = New-TestOwnershipSnapshot `
                -ThreadKeys @('T|100|1|1000|10000') `
                -HandleKeys @('H|Event|21|100|1|aaaa|bbbb|1') `
                -TransientThreadKeys @('T|100|1|1001|10001') `
                -TransientHandleKeys @('H|File|42|100|1|cccc|dddd|1')
        }
        [pscustomobject]@{ Phase = 'repeat_cycle_active'; Cycle = 1; Snapshot = $activeOwnership }
        [pscustomobject]@{
            Phase = 'repeat_cycle_closed'; Cycle = 1
            Snapshot = New-TestOwnershipSnapshot `
                -ThreadKeys @('T|100|1|1000|10000') `
                -HandleKeys @('H|Event|21|100|1|aaaa|bbbb|1')
        }
        [pscustomobject]@{ Phase = 'repeat_cycle_active'; Cycle = 2; Snapshot = $activeOwnership }
        [pscustomobject]@{
            Phase = 'repeat_cycle_closed'; Cycle = 2
            Snapshot = New-TestOwnershipSnapshot `
                -ThreadKeys @('T|100|1|1000|10000') `
                -HandleKeys @('H|Event|21|100|1|aaaa|bbbb|1')
        }
    )
    $transientDiagnostic = Get-ModuleOwnershipDiagnostic `
        -PhaseSnapshots $transientPhases `
        -ClosedReasons @('threads_above_baseline', 'handles_above_baseline')
    Assert-Test ($transientDiagnostic.conclusion -eq
        'active_identity_released_without_persistent_residue' -and
        $transientDiagnostic.transient_identity_observations.thread -gt 0 -and
        $transientDiagnostic.transient_identity_observations.handle -gt 0) `
        'ownership diagnostic conflated transient identities with persistent residue'

    $incompleteBaseline = New-TestOwnershipSnapshot `
        -ThreadKeys @('T|100|1|1000|10000') `
        -HandleKeys @('H|Event|21|100|1|aaaa|bbbb|1') `
        -Complete $false
    $incompleteDiagnostic = Get-ModuleOwnershipDiagnostic `
        -PhaseSnapshots @(
            [pscustomobject]@{ Phase = 'closed_baseline'; Cycle = 0; Snapshot = $incompleteBaseline }
            [pscustomobject]@{ Phase = 'enabled'; Cycle = 0; Snapshot = $activeOwnership }
            [pscustomobject]@{ Phase = 'stable'; Cycle = 0; Snapshot = $activeOwnership }
            [pscustomobject]@{ Phase = 'disabled'; Cycle = 0; Snapshot = $baselineOwnership }
            [pscustomobject]@{ Phase = 'repeat_cycle_closed'; Cycle = 2; Snapshot = $baselineOwnership }
        )
    Assert-Test ($incompleteDiagnostic.status -eq
        'unavailable:incomplete_identity_snapshot' -and
        $incompleteDiagnostic.conclusion -eq 'ownership_diagnostic_incomplete') `
        'missing ownership samples were treated as a clean release diagnosis'

    $closedButDiagnosticClean = @(
        [ordered]@{
            module = 'activity'
            resources_returned = $false
            ownership_diagnostic = $transientDiagnostic
            observations = @(1, 2, 3, 4, 5, 6, 7, 8)
        }
    )
    $strictFailure = Get-ModuleStrictAggregateGate `
        -ModuleReports $closedButDiagnosticClean `
        -Failed $false `
        -ExpectedPhaseCount 8
    Assert-Test ($strictFailure.status -eq 'FAIL' -and
        $strictFailure.diagnostic_can_override -eq $false) `
        'component ownership diagnostics overrode a strict aggregate failure'

    $missingPhaseReports = @(
        [ordered]@{
            module = 'activity'
            resources_returned = $true
            observations = @(1, 2, 3, 4, 5, 7)
        }
    )
    $missingPhaseGate = Get-ModuleStrictAggregateGate `
        -ModuleReports $missingPhaseReports `
        -Failed $false `
        -ExpectedPhaseCount 8
    Assert-Test ($missingPhaseGate.status -eq 'FAIL') `
        'strict aggregate gate accepted a missing lifecycle observation'
    $redistributedPhaseGate = Get-ModuleStrictAggregateGate `
        -ModuleReports @(
            [ordered]@{
                module = 'activity'
                resources_returned = $true
                observations = @(1, 2, 3, 4, 5, 6, 7)
            },
            [ordered]@{
                module = 'mcp'
                resources_returned = $true
                observations = @(1, 2, 3, 4, 5, 6, 7, 8, 9)
            }
        ) `
        -Failed $false `
        -ExpectedPhaseCount 16
    Assert-Test ($redistributedPhaseGate.status -eq 'FAIL' -and
        @($redistributedPhaseGate.invalid_phase_modules).Count -eq 2) `
        'strict aggregate gate accepted phase redistribution between modules'

    Initialize-ModuleOwnershipNative
    $selfProcess = Get-Process -Id $PID
    $selfCim = Get-CimInstance Win32_Process -Property ProcessId, CreationDate `
        -Filter "ProcessId = $PID"
    $selfCreated = [DateTime]$selfCim.CreationDate
    if ($selfCreated.Kind -eq [DateTimeKind]::Local) {
        $selfCreated = $selfCreated.ToUniversalTime()
    } elseif ($selfCreated.Kind -eq [DateTimeKind]::Unspecified) {
        $selfCreated = [DateTime]::SpecifyKind(
            $selfCreated, [DateTimeKind]::Utc
        )
    }
    $selfOwnership = Get-ModuleOwnershipSnapshot `
        -Processes @([pscustomobject]@{
            Id = $selfProcess.Id
            CreatedFileTime = [long]$selfCreated.ToFileTimeUtc()
        }) `
        -Samples 1 `
        -SampleIntervalMilliseconds 0
    Assert-Test ($selfOwnership.DiagnosticComplete -eq $true -and
        @($selfOwnership.ThreadStableKeys).Count -gt 0 -and
        @($selfOwnership.HandleStableKeys).Count -gt 0) `
        'native thread/handle identity inventory failed on a live isolated process'
    $safeOwnershipJson = $selfOwnership.SafeSummary | ConvertTo-Json -Depth 8
    Assert-Test (-not $safeOwnershipJson.Contains('ObjectToken') -and
        -not $safeOwnershipJson.Contains('HandleToken') -and
        -not $safeOwnershipJson.Contains('T|') -and
        -not $safeOwnershipJson.Contains('H|')) `
        'safe ownership summary serialized opaque identity material'
    Assert-Test (
        [ThenDockModuleResourceOwnership.HandleInventory]::MaximumBufferBytes -le
            (64 * 1024 * 1024) -and
        [ThenDockModuleResourceOwnership.HandleInventory]::MaximumEntries -le
            1000000 -and
        [ThenDockModuleResourceOwnership.HandleInventory]::MaximumTypeProbesTotal -le
            64
    ) 'system-wide handle inventory limits were not hard-capped'

    $ownershipRoot = Start-Process -FilePath $pwshPath `
        -ArgumentList @('-NoProfile', '-Command', 'Start-Sleep -Seconds 60') `
        -PassThru -WindowStyle Hidden
    $runningProcesses.Add($ownershipRoot)
    $ownershipWorker = $null
    try {
        Start-Sleep -Milliseconds 300
        $ownershipWorker = Start-ModuleOwnershipDiagnosticWorker -WaitForReady
        $workerRequest = Start-ModuleOwnershipDiagnosticRequest `
            -Worker $ownershipWorker `
            -RootProcessId $ownershipRoot.Id `
            -ExpectedExecutable $pwshPath `
            -Samples 1 `
            -SampleIntervalMilliseconds 0
        Assert-Test ($workerRequest.ReadTask.Wait(8000)) `
            'persistent ownership worker did not answer a bounded request'
        $workerCompleted = Complete-ModuleOwnershipDiagnosticRequest `
            -Request $workerRequest
        Assert-Test ($workerCompleted.WorkerHealthy -eq $true -and
            $workerCompleted.Snapshot.SafeSummary.status -eq 'measured') `
            'persistent ownership worker response was not validated'
        Stop-ModuleOwnershipDiagnosticWorker -Worker $ownershipWorker
        $ownershipWorker = $null

        $ownershipWorker = Start-ModuleOwnershipDiagnosticWorker -WaitForReady
        $inFlight = Start-ModuleOwnershipDiagnosticRequest `
            -Worker $ownershipWorker `
            -RootProcessId $ownershipRoot.Id `
            -ExpectedExecutable $pwshPath `
            -Samples 5 `
            -SampleIntervalMilliseconds 500
        $nonBlocking = [Diagnostics.Stopwatch]::StartNew()
        $incompleteResponse = Complete-ModuleOwnershipDiagnosticRequest `
            -Request $inFlight
        $nonBlocking.Stop()
        Assert-Test ($incompleteResponse.WorkerHealthy -eq $false -and
            $incompleteResponse.Snapshot.SafeSummary.status -eq
                'unavailable:diagnostic_did_not_complete_inside_phase' -and
            $nonBlocking.ElapsedMilliseconds -lt 500) `
            'phase completion waited for or accepted an unfinished diagnostic'
        Stop-ModuleOwnershipDiagnosticWorker -Worker $ownershipWorker
        $ownershipWorker = $null
    } finally {
        Stop-ModuleOwnershipDiagnosticWorker -Worker $ownershipWorker
        if (-not $ownershipRoot.HasExited) {
            try { $ownershipRoot.Kill() } catch {}
            [void]$ownershipRoot.WaitForExit(5000)
        }
    }

    $reportModule = [ordered]@{
        module = 'activity'
        resources_returned = $false
        ownership_diagnostic = $transientDiagnostic
        observations = @(1, 2, 3, 4, 5, 6, 7, 8)
    }
    $fullReport = New-ModuleLifecycleReport `
        -ModuleReports @($reportModule) `
        -Failed $false `
        -ExpectedPhaseCount 8 `
        -OwnershipDiagnosticSamples 3 `
        -OwnershipDiagnosticIntervalMilliseconds 125
    $fullReportJson = $fullReport | ConvertTo-Json -Depth 16
    Assert-Test (-not $fullReportJson.Contains('"process_id"') -and
        -not $fullReportJson.Contains('ObjectToken') -and
        -not $fullReportJson.Contains('HandleToken') -and
        -not $fullReportJson.Contains('T|') -and
        -not $fullReportJson.Contains('H|')) `
        'full serialized lifecycle report contains raw process or handle identity'
    Assert-Test ($fullReport.ownership_diagnostics.capture_mode -eq
            'persistent_worker_concurrent_with_strict_phase' -and
        $fullReport.ownership_diagnostics.completion_waits_for_worker -eq $false -and
        $fullReport.ownership_diagnostics.object_reference_note.Contains(
            'DuplicateHandle', [StringComparison]::Ordinal
        ) -and
        $fullReport.ownership_diagnostics.object_reference_note.Contains(
            'closed', [StringComparison]::Ordinal
        )) `
        'report contract omitted concurrency or temporary-reference disclosure'

    $validA = New-TestCredential
    $allCredentials.Add($validA.BearerToken)
    $allCredentials.Add($validA.CsrfToken)
    $validB = New-TestCredential
    $allCredentials.Add($validB.BearerToken)
    $allCredentials.Add($validB.CsrfToken)
    $wrong = New-TestCredential
    $allCredentials.Add($wrong.BearerToken)
    $allCredentials.Add($wrong.CsrfToken)

    $dataA = Join-Path $scratch 'data-a'
    $dataB = Join-Path $scratch 'data-b'
    $dataExpired = Join-Path $scratch 'data-expired'
    [void][IO.Directory]::CreateDirectory($dataA)
    [void][IO.Directory]::CreateDirectory($dataB)
    [void][IO.Directory]::CreateDirectory($dataExpired)
    Initialize-IsolatedUiData -Executable $ThendockExe -DataDirectory $dataA
    Initialize-IsolatedUiData -Executable $ThendockExe -DataDirectory $dataB
    Initialize-IsolatedUiData -Executable $ThendockExe -DataDirectory $dataExpired

    $readyA = Join-Path $scratch 'ready-a.txt'
    $readyB = Join-Path $scratch 'ready-b.txt'
    $readyExpired = Join-Path $scratch 'ready-expired.txt'
    $uiA = Start-NoRuntimeUi `
        -Executable $ThendockExe -DataDirectory $dataA `
        -ReadyFile $readyA -SessionJson $validA.Json
    $uiB = Start-NoRuntimeUi `
        -Executable $ThendockExe -DataDirectory $dataB `
        -ReadyFile $readyB -SessionJson $validB.Json

    $originA = Get-ThendockLoopbackOrigin -Value ([IO.File]::ReadAllText($readyA))
    $rawHandler = [Net.Http.SocketsHttpHandler]::new()
    $rawHandler.UseCookies = $false
    $rawHandler.AllowAutoRedirect = $false
    $rawClient = [Net.Http.HttpClient]::new($rawHandler)
    try {
        $anonymous = $rawClient.GetAsync("$originA/healthz").GetAwaiter().GetResult()
        try {
            $anonymousBody =
                $anonymous.Content.ReadAsStringAsync().GetAwaiter().GetResult() |
                ConvertFrom-Json
            Assert-Test ([int]$anonymous.StatusCode -eq 401) `
                'anonymous production health request was not rejected with 401'
            Assert-Test ([string]$anonymousBody.error.code -eq 'session_required') `
                'anonymous production health rejection did not report session_required'
        } finally {
            $anonymous.Dispose()
        }
    } finally {
        $rawClient.Dispose()
    }

    $probeA = Invoke-SessionProbe `
        -Executable $ThendockExe -ProcessId $uiA.Process.Id `
        -ReadyFile $readyA -SessionJson $validA.Json
    Assert-Test ($probeA.ExitCode -eq 0) `
        'correct one-time session could not read its isolated production instance'
    $probeState = $probeA.Stdout | ConvertFrom-Json
    Assert-Test ($probeState.runtime_status -eq 'stopped') `
        'production no-runtime probe did not read the current instance state'
    Assert-Test ($probeState.capture_live -eq $false -and
        $probeState.activity_live -eq $false) `
        'production no-runtime probe reported an active task'
    Assert-Test ($probeState.buffer_metric_status -eq
        'unknown:capture_status_unavailable') `
        'no-runtime probe fabricated a capture buffer value'

    $moduleStateA = Get-ModuleStateText -Executable $ThendockExe -DataDirectory $dataA
    $moduleStateB = Get-ModuleStateText -Executable $ThendockExe -DataDirectory $dataB
    $wrongPidOutput = Join-Path $scratch 'wrong-pid-output'
    $wrongPidResult = Invoke-Measurement `
        -Executable $ThendockExe -DataDirectory $dataA `
        -OutputDirectory $wrongPidOutput `
        -ProcessId $PID -ReadyFile $readyA `
        -SessionJson $validA.Json
    Assert-Test ($wrongPidResult.ExitCode -eq 2) `
        'measurement accepted a root PID that is not the isolated ThenDock process'
    Assert-Test ($wrongPidResult.Stderr.Contains(
        'measurement_process_identity_invalid', [StringComparison]::Ordinal
    )) 'wrong root PID did not return a fixed rejection reason'
    Assert-Test (-not (Test-Path -LiteralPath $wrongPidOutput)) `
        'wrong root PID rejection created output'

    $wrongListenerOutput = Join-Path $scratch 'wrong-listener-output'
    $wrongListenerResult = Invoke-Measurement `
        -Executable $ThendockExe -DataDirectory $dataA `
        -OutputDirectory $wrongListenerOutput `
        -ProcessId $uiA.Process.Id -ReadyFile $readyB `
        -SessionJson $validA.Json
    Assert-Test ($wrongListenerResult.ExitCode -eq 2) `
        'measurement accepted a listener owned by another isolated UI'
    Assert-Test ($wrongListenerResult.Stderr.Contains(
        'ready_listener_not_owned', [StringComparison]::Ordinal
    )) 'wrong or unowned listener did not return a fixed rejection reason'
    Assert-Test (-not (Test-Path -LiteralPath $wrongListenerOutput)) `
        'wrong or unowned listener rejection created output'

    $invalidSessionSwitch = Invoke-Measurement `
        -Executable $ThendockExe -DataDirectory $dataB `
        -OutputDirectory (Join-Path $scratch 'invalid-switch-output') `
        -ProcessId $uiB.Process.Id -ReadyFile $readyB `
        -SessionJson $validB.Json -OmitSessionSwitch
    Assert-Test ($invalidSessionSwitch.ExitCode -eq 2) `
        'measurement accepted an invocation without -SessionStdin'
    Assert-Test (-not (Test-Path -LiteralPath (
        Join-Path $scratch 'invalid-switch-output'
    ))) 'invalid session invocation created output'

    $malformed = [pscustomobject]@{
        Json = (@{
            schema_version = 1
            bearer_token = 'a'
            csrf_token = 'b'
        } | ConvertTo-Json -Compress) + "`n"
    }
    $malformedResult = Invoke-Measurement `
        -Executable $ThendockExe -DataDirectory $dataB `
        -OutputDirectory (Join-Path $scratch 'malformed-output') `
        -ProcessId $uiB.Process.Id -ReadyFile $readyB `
        -SessionJson $malformed.Json
    Assert-Test ($malformedResult.ExitCode -eq 3) `
        "malformed one-time session was not rejected: exit=$($malformedResult.ExitCode) stderr=$($malformedResult.Stderr)"
    Assert-Test ($malformedResult.Stderr.Contains(
        'session_stdin_weak_credential', [StringComparison]::Ordinal
    )) 'malformed one-time session returned an unstable public reason'
    Assert-Test (-not (Test-Path -LiteralPath (
        Join-Path $scratch 'malformed-output'
    ))) 'malformed one-time session created output'

    $wrongResult = Invoke-Measurement `
        -Executable $ThendockExe -DataDirectory $dataB `
        -OutputDirectory (Join-Path $scratch 'wrong-output') `
        -ProcessId $uiB.Process.Id -ReadyFile $readyB `
        -SessionJson $wrong.Json
    Assert-Test ($wrongResult.ExitCode -eq 3) `
        'wrong one-time session was not rejected'
    Assert-Test ($wrongResult.Stderr.Contains(
        'runtime_readback_unauthorized', [StringComparison]::Ordinal
    )) 'wrong one-time session did not fail with the fixed unauthorized reason'
    Assert-Test (-not (Test-Path -LiteralPath (
        Join-Path $scratch 'wrong-output'
    ))) 'wrong one-time session created output'

    $crossResult = Invoke-Measurement `
        -Executable $ThendockExe -DataDirectory $dataB `
        -OutputDirectory (Join-Path $scratch 'cross-output') `
        -ProcessId $uiB.Process.Id -ReadyFile $readyB `
        -SessionJson $validA.Json
    Assert-Test ($crossResult.ExitCode -eq 3) `
        'a one-time session from another instance was not rejected'
    Assert-Test ($crossResult.Stderr.Contains(
        'runtime_readback_unauthorized', [StringComparison]::Ordinal
    )) 'cross-instance session returned an unstable rejection reason'
    Assert-Test (-not (Test-Path -LiteralPath (
        Join-Path $scratch 'cross-output'
    ))) 'cross-instance one-time session created output'

    $validResult = Invoke-Measurement `
        -Executable $ThendockExe -DataDirectory $dataB `
        -OutputDirectory (Join-Path $scratch 'valid-output') `
        -ProcessId $uiB.Process.Id -ReadyFile $readyB `
        -SessionJson $validB.Json
    Assert-Test ($validResult.ExitCode -eq 3) `
        "no-runtime measurement did not stop before module changes: exit=$($validResult.ExitCode) stderr=$($validResult.Stderr)"
    Assert-Test ($validResult.Stderr.Contains(
        'isolated ThenDock runtime must be running', [StringComparison]::Ordinal
    )) 'correct session did not reach authenticated runtime state readback'
    Assert-Test (-not (Test-Path -LiteralPath (
        Join-Path $scratch 'valid-output'
    ))) 'no-runtime rejection wrote a measurement report before validation'
    Assert-Test ((Get-ModuleStateText -Executable $ThendockExe `
        -DataDirectory $dataA) -eq $moduleStateA) `
        'rejected requests changed instance A module configuration'
    Assert-Test ((Get-ModuleStateText -Executable $ThendockExe `
        -DataDirectory $dataB) -eq $moduleStateB) `
        'rejected or no-runtime requests changed instance B module configuration'

    $uiExpired = Start-NoRuntimeUi `
        -Executable $ThendockExe -DataDirectory $dataExpired `
        -ReadyFile $readyExpired -SessionJson $validA.Json -DurationSeconds 2
    $expiredPid = $uiExpired.Process.Id
    Assert-Test ($uiExpired.Process.WaitForExit(15000)) `
        'bounded no-runtime instance did not expire'
    $capturedOutput.Add($uiExpired.StdoutTask.GetAwaiter().GetResult())
    $capturedOutput.Add($uiExpired.StderrTask.GetAwaiter().GetResult())
    $expiredProbe = Invoke-SessionProbe `
        -Executable $ThendockExe -ProcessId $expiredPid `
        -ReadyFile $readyExpired -SessionJson $validA.Json
    Assert-Test ($expiredProbe.ExitCode -eq 2) `
        'expired one-time session still bound to an owned listener'
    Assert-Test ($expiredProbe.Stderr.Contains(
        'measurement_process_unavailable', [StringComparison]::Ordinal
    )) 'expired one-time session did not report its fixed stale-instance reason'
    $expiredMeasureOutput = Join-Path $scratch 'expired-output'
    $expiredMeasure = Invoke-Measurement `
        -Executable $ThendockExe -DataDirectory $dataExpired `
        -OutputDirectory $expiredMeasureOutput `
        -ProcessId $expiredPid -ReadyFile $readyExpired `
        -SessionJson $validA.Json
    Assert-Test ($expiredMeasure.ExitCode -eq 2) `
        'expired UI instance was accepted by the measurement entry'
    Assert-Test ($expiredMeasure.Stderr.Contains(
        'measurement_process_unavailable', [StringComparison]::Ordinal
    )) 'expired measurement instance returned an unstable rejection reason'
    Assert-Test (-not (Test-Path -LiteralPath $expiredMeasureOutput)) `
        'expired UI rejection created output'

    $junctionTargetRoot = Join-Path $repoRoot "tmp\module-measure-junction-$token"
    $junctionData = Join-Path $junctionTargetRoot 'data'
    [void][IO.Directory]::CreateDirectory($junctionData)
    $outsideDataOutput = Join-Path $scratch 'outside-data-output'
    $outsideDataResult = Invoke-Measurement `
        -Executable $ThendockExe -DataDirectory $junctionData `
        -OutputDirectory $outsideDataOutput `
        -ProcessId $uiA.Process.Id -ReadyFile $readyA `
        -SessionJson $validA.Json
    Assert-Test ($outsideDataResult.ExitCode -eq 2) `
        'measurement accepted a DataDir outside the Windows temp root'
    Assert-Test ($outsideDataResult.Stderr.Contains(
        'isolated_data_directory_outside_temp', [StringComparison]::Ordinal
    )) 'outside DataDir did not return a fixed rejection reason'
    Assert-Test (-not (Test-Path -LiteralPath $outsideDataOutput)) `
        'outside DataDir rejection created output'

    $junctionParent = Join-Path $scratch 'redirected-parent'
    [void](New-Item -ItemType Junction -Path $junctionParent -Target $junctionTargetRoot)
    $reparseData = Join-Path $junctionParent 'data'
    $reparseOutput = Join-Path $scratch 'reparse-output'
    $reparseResult = Invoke-Measurement `
        -Executable $ThendockExe -DataDirectory $reparseData `
        -OutputDirectory $reparseOutput `
        -ProcessId $uiA.Process.Id -ReadyFile $readyA `
        -SessionJson $validA.Json
    Assert-Test ($reparseResult.ExitCode -eq 2) `
        'measurement followed a temp-parent junction outside the isolated root'
    Assert-Test ($reparseResult.Stderr.Contains(
        'isolated_data_directory', [StringComparison]::Ordinal
    )) 'reparse-point DataDir did not return a fixed rejection reason'
    Assert-Test (-not (Test-Path -LiteralPath $reparseOutput)) `
        'reparse-point DataDir rejection created output'

    $reparseWrapperOutput = Join-Path $scratch 'reparse-wrapper-output'
    $reparseWrapper = Start-RedirectedProcess `
        -FileName $pwshPath `
        -Arguments @(
            '-NoProfile', '-NonInteractive', '-File', $sessionMeasureScript,
            '-AuthorizedDedicatedEnvironment',
            '-OutputDirectory', $reparseWrapperOutput,
            '-ThendockExe', $ThendockExe,
            '-DataDir', $reparseData
        ) `
        -StandardInput '' `
        -TimeoutSeconds 20
    Assert-Test ($reparseWrapper.ExitCode -eq 2) `
        'trusted session launcher followed a temp-parent junction'
    Assert-Test ($reparseWrapper.Stderr.Contains(
        'isolated_data_directory', [StringComparison]::Ordinal
    )) 'trusted session launcher did not return a fixed reparse rejection'
    Assert-Test (-not (Test-Path -LiteralPath $reparseWrapperOutput)) `
        'trusted session launcher created output before child validation'

    Remove-Item -LiteralPath $junctionParent -Force
    Assert-Test (-not (Test-Path -LiteralPath $junctionParent)) `
        'synthetic junction cleanup failed'
    $junctionParent = $null
    $verifiedTargetParent = [IO.Path]::TrimEndingDirectorySeparator(
        [IO.Path]::GetFullPath((Join-Path $repoRoot 'tmp'))
    )
    $verifiedTarget = [IO.Path]::TrimEndingDirectorySeparator(
        [IO.Path]::GetFullPath($junctionTargetRoot)
    )
    if ([StringComparer]::OrdinalIgnoreCase.Equals(
            (Split-Path -Parent $verifiedTarget), $verifiedTargetParent) -and
        [IO.Path]::GetFileName($verifiedTarget) -eq "module-measure-junction-$token" -and
        (Test-Path -LiteralPath $verifiedTarget)) {
        Remove-Item -LiteralPath $verifiedTarget -Recurse -Force
    }
    $junctionTargetRoot = $null
    Assert-Test (-not (Test-Path -LiteralPath $verifiedTarget)) `
        'synthetic junction target cleanup failed'

    $closeClient = New-ThendockRuntimeHttpClient `
        -Session $validA -Origin $originA
    try {
        Invoke-ThendockSessionClose -Client $closeClient -Origin $originA
    } finally {
        $closeClient.Dispose()
    }
    Assert-Test ($uiA.Process.WaitForExit(10000)) `
        'authenticated one-time session close did not stop the owned UI'

    Complete-NoRuntimeUiCapture -Ui $uiA
    Complete-NoRuntimeUiCapture -Ui $uiB
    Assert-Test ($uiA.Process.HasExited -and $uiB.Process.HasExited) `
        'isolated production UI cleanup left an owned process running'

    $credentialSources = [Collections.Generic.List[string]]::new()
    foreach ($text in $capturedOutput) {
        $credentialSources.Add($text)
    }
    foreach ($readyPath in @($readyA, $readyB, $readyExpired)) {
        $credentialSources.Add([IO.File]::ReadAllText($readyPath))
    }
    foreach ($file in Get-ChildItem -LiteralPath $scratch -Recurse -File) {
        if ($file.Length -le 10MB) {
            try {
                $credentialSources.Add(
                    [Text.Encoding]::Latin1.GetString(
                        [IO.File]::ReadAllBytes($file.FullName)
                    )
                )
            } catch {}
        }
    }
    foreach ($credential in $allCredentials) {
        foreach ($source in $credentialSources) {
            Assert-Test (-not $source.Contains(
                $credential, [StringComparison]::OrdinalIgnoreCase
            )) 'credential material leaked into arguments, files, URLs or logs'
        }
    }

    [ordered]@{
        schema_version = 1
        kind = 'thendock.module_measurement_selftest'
        data_origin = 'synthetic_fixture'
        status = 'PASS'
        syntax_valid = $true
        anonymous_health_status = 401
        anonymous_reason = 'session_required'
        controlled_pipe_session_read = $true
        correct_session_instance_bound = $true
        malformed_session_exit = 3
        wrong_session_exit = 3
        cross_instance_exit = 3
        expired_instance_exit = 2
        wrong_root_pid_rejected = $true
        wrong_listener_rejected = $true
        data_directory_outside_temp_rejected = $true
        data_directory_reparse_rejected = $true
        launcher_prevalidation_output_created = $false
        module_configuration_side_effects = $false
        credential_leak_detected = $false
        os_host_attribution_excluded = @($attribution.ExcludedHostNames)
        os_host_attribution_preserved = @($attribution.IncludedIds)
        persistent_authenticated_health_connection = $true
        capture_buffer_readback_contract = $true
        strict_phase_contract_preserved = $true
        ownership_persistent_residue_detected = $true
        ownership_transient_identity_distinguished = $true
        ownership_missing_samples_degrade_diagnostic = $true
        component_diagnostic_cannot_override_strict_fail = $true
        missing_strict_phase_rejected = $true
        redistributed_phases_rejected = $true
        configured_state_preserved_separately = $true
        native_identity_inventory_available = $true
        sensitive_identity_material_not_serialized = $true
        concurrent_diagnostic_does_not_extend_phase = $true
        full_report_contains_no_raw_process_identity = $true
        handle_inventory_work_is_hard_capped = $true
        temporary_duplicate_reference_semantics_documented = $true
        isolated_module_topology = $true
        authenticated_session_close = $true
        unauthorized_side_effects = $false
    } | ConvertTo-Json -Depth 8
} finally {
    foreach ($process in $runningProcesses) {
        if (-not $process.HasExited) {
            try { $process.Kill() } catch {}
            [void]$process.WaitForExit(5000)
        }
    }
    if ($null -ne $junctionParent -and
        (Test-Path -LiteralPath $junctionParent)) {
        try {
            Remove-Item -LiteralPath $junctionParent -Force
        } catch {}
    }
    if ($null -ne $junctionTargetRoot) {
        $repoTempRoot = [IO.Path]::TrimEndingDirectorySeparator(
            [IO.Path]::GetFullPath((Join-Path $repoRoot 'tmp'))
        )
        $junctionTarget = [IO.Path]::TrimEndingDirectorySeparator(
            [IO.Path]::GetFullPath($junctionTargetRoot)
        )
        if ([StringComparer]::OrdinalIgnoreCase.Equals(
                (Split-Path -Parent $junctionTarget), $repoTempRoot) -and
            [IO.Path]::GetFileName($junctionTarget) -eq
                "module-measure-junction-$token" -and
            (Test-Path -LiteralPath $junctionTarget)) {
            $targetItem = Get-Item -LiteralPath $junctionTarget -Force
            if (($targetItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
                Remove-Item -LiteralPath $junctionTarget -Recurse -Force
            }
        }
    }
    $full = [IO.Path]::GetFullPath($scratch)
    $expectedLeaf = "then-dock-module-selftest-$token"
    if ($full.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase) -and
        [IO.Path]::GetFileName($full) -eq $expectedLeaf -and
        (Test-Path -LiteralPath $full)) {
        $item = Get-Item -LiteralPath $full -Force
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
            Remove-Item -LiteralPath $full -Recurse -Force
        }
    }
}
