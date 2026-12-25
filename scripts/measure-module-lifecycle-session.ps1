#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDirectory,
    [Parameter(Mandatory)][string]$ThendockExe,
    [Parameter(Mandatory)][string]$DataDir,
    [string]$AgentId = 'module-measurement',
    [ValidateRange(2, 3600)][int]$BaselineSeconds = 4,
    [ValidateRange(2, 3600)][int]$ActiveSeconds = 4,
    [ValidateRange(0, 600)][int]$SettleSeconds = 2,
    [ValidateRange(0, 20)][int]$Cycles = 2,
    [ValidateRange(1, 60)][int]$SampleIntervalSeconds = 1,
    [ValidateRange(0, 256)][double]$MemoryReturnToleranceMb = 4.0,
    [ValidateRange(0, 16)][int]$ThreadHandleTolerance = 0,
    [ValidateRange(1, 5)][int]$OwnershipDiagnosticSamples = 3,
    [ValidateRange(0, 1000)][int]$OwnershipDiagnosticIntervalMilliseconds = 125,
    [ValidateRange(5, 300)][int]$StartupTimeoutSeconds = 30,
    [ValidateRange(5, 86400)][int]$MaximumRunSeconds = 7200,
    [switch]$AuthorizedDedicatedEnvironment
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')
. (Join-Path $PSScriptRoot 'thendock-runtime-session.ps1')

if (-not $AuthorizedDedicatedEnvironment) {
    [Console]::Error.WriteLine(
        'error: module lifecycle session measurement requires -AuthorizedDedicatedEnvironment on a dedicated isolated Windows desktop.'
    )
    exit 2
}
if (-not $IsWindows) {
    [Console]::Error.WriteLine('error: module lifecycle session measurement requires Windows.')
    exit 2
}
if ([string]::IsNullOrWhiteSpace($AgentId) -or
    $AgentId -notmatch '\A[A-Za-z0-9._-]{1,80}\z') {
    [Console]::Error.WriteLine('error: AgentId must be a safe synthetic principal label.')
    exit 2
}

function Stop-IsolatedSession {
    param([string]$Code, [int]$ExitCode = 3)
    $exception = [InvalidOperationException]::new($Code)
    $exception.Data['exit_code'] = $ExitCode
    throw $exception
}

function New-UiSessionCredential {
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

function Start-ControlledUi {
    param(
        [string]$Executable,
        [string]$DataDirectory,
        [string]$ReadyFile,
        [string]$SessionJson,
        [int]$TimeoutSeconds
    )
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $Executable
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($argument in @(
        '--data-dir', $DataDirectory, 'ui', '--session-stdin',
        '--agent-id', $AgentId, '--bind', '127.0.0.1:0',
        '--ready-file', $ReadyFile, '--json'
    )) {
        [void]$info.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::Start($info)
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    try {
        $process.StandardInput.Write($SessionJson)
        $process.StandardInput.Close()
        $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
        while (-not (Test-Path -LiteralPath $ReadyFile -PathType Leaf)) {
            if ($process.HasExited) {
                Stop-IsolatedSession 'isolated_ui_exited_before_readiness'
            }
            if ([DateTime]::UtcNow -ge $deadline) {
                Stop-IsolatedSession 'isolated_ui_readiness_timeout'
            }
            Start-Sleep -Milliseconds 100
        }
        return [pscustomobject]@{
            Process = $process
            Stdout = $stdout
            Stderr = $stderr
        }
    } catch {
        if (-not $process.HasExited) {
            try { $process.Kill($true) } catch {}
        }
        [void]$process.WaitForExit(5000)
        throw
    }
}

function Start-MeasurementChild {
    param(
        [string]$MeasureScript,
        [string]$Executable,
        [string]$DataDirectory,
        [string]$Destination,
        [int]$RootProcessId,
        [string]$ReadyFile,
        [string]$SessionJson,
        [int]$TimeoutSeconds
    )
    $pwshPath = (Get-Process -Id $PID).Path
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $pwshPath
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($argument in @(
        '-NoProfile', '-NonInteractive', '-File', $MeasureScript,
        '-SessionStdin', '-AuthorizedDedicatedEnvironment',
        '-OutputDirectory', $Destination,
        '-ThendockExe', $Executable, '-DataDir', $DataDirectory,
        '-ProcessId', [string]$RootProcessId, '-ReadyFile', $ReadyFile,
        '-BaselineSeconds', [string]$BaselineSeconds,
        '-ActiveSeconds', [string]$ActiveSeconds,
        '-SettleSeconds', [string]$SettleSeconds,
        '-Cycles', [string]$Cycles,
        '-SampleIntervalSeconds', [string]$SampleIntervalSeconds,
        '-MemoryReturnToleranceMb',
        $MemoryReturnToleranceMb.ToString([Globalization.CultureInfo]::InvariantCulture),
        '-ThreadHandleTolerance', [string]$ThreadHandleTolerance,
        '-OwnershipDiagnosticSamples', [string]$OwnershipDiagnosticSamples,
        '-OwnershipDiagnosticIntervalMilliseconds',
        [string]$OwnershipDiagnosticIntervalMilliseconds
    )) {
        if ($argument.Contains($SessionJson, [StringComparison]::Ordinal)) {
            Stop-IsolatedSession 'credential_argument_rejected' 2
        }
        [void]$info.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::Start($info)
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    try {
        $process.StandardInput.Write($SessionJson)
        $process.StandardInput.Close()
        if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
            if (-not $process.HasExited) {
                $process.Kill($true)
            }
            [void]$process.WaitForExit(5000)
            Stop-IsolatedSession 'measurement_child_timeout'
        }
        return [pscustomobject]@{
            Process = $process
            Stdout = $stdout
            Stderr = $stderr
        }
    } finally {
        if (-not $process.HasExited) {
            try { $process.Kill($true) } catch {}
            [void]$process.WaitForExit(5000)
        }
    }
}

$resolvedExe = $null
$resolvedData = $null
$output = $null
$scratch = $null
$ui = $null
$healthClient = $null
$credential = $null
$tempRoot = $null
$cleanupMode = 'not_started'
$measurementExit = 3
$token = [guid]::NewGuid().ToString('N')
try {
    $resolvedExe = [IO.Path]::GetFullPath($ThendockExe)
    $tempRoot = [IO.Path]::TrimEndingDirectorySeparator(
        [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    ) + [IO.Path]::DirectorySeparatorChar
    if (-not (Test-Path -LiteralPath $resolvedExe -PathType Leaf) -or
        [IO.Path]::GetFileName($resolvedExe) -ine 'thendock.exe') {
        Stop-IsolatedSession 'measurement_executable_invalid' 2
    }
    $resolvedData = Resolve-ThendockIsolatedDataDirectory -Path $DataDir
    $output = Resolve-ThendockOutputDirectoryWithoutCreation -Path $OutputDirectory
    $scratch = Join-Path ([IO.Path]::GetTempPath()) (
        "then-dock-measurement-session-$token"
    )
    [void][IO.Directory]::CreateDirectory($scratch)
    $ready = Join-Path $scratch 'ready.txt'
    $credential = New-UiSessionCredential
    $ui = Start-ControlledUi `
        -Executable $resolvedExe `
        -DataDirectory $resolvedData `
        -ReadyFile $ready `
        -SessionJson $credential.Json `
        -TimeoutSeconds $StartupTimeoutSeconds
    $endpoint = Get-ThendockReadyEndpoint `
        -ReadyFile $ready `
        -RootProcessId $ui.Process.Id `
        -ExpectedExecutable $resolvedExe
    $healthClient = New-ThendockRuntimeHttpClient `
        -Session $credential `
        -Origin $endpoint.Origin
    $measureScript = Join-Path $PSScriptRoot 'measure-module-lifecycle.ps1'
    $child = Start-MeasurementChild `
        -MeasureScript $measureScript `
        -Executable $resolvedExe `
        -DataDirectory $resolvedData `
        -Destination $output `
        -RootProcessId $ui.Process.Id `
        -ReadyFile $ready `
        -SessionJson $credential.Json `
        -TimeoutSeconds $MaximumRunSeconds
    $measurementExit = $child.Process.ExitCode
} catch {
    $explicitCode = $_.Exception.Data['exit_code']
    $reason = if ($null -ne $explicitCode) {
        $_.Exception.Message
    } else {
        'isolated module session measurement failed before producing a report'
    }
    [Console]::Error.WriteLine("error: $reason")
    $measurementExit = if ($null -ne $explicitCode -and
        [int]$explicitCode -eq 2) { 2 } else { 3 }
} finally {
    if ($null -ne $healthClient) {
        if ($null -ne $ui -and -not $ui.Process.HasExited) {
            try {
                Invoke-ThendockSessionClose `
                    -Client $healthClient -Origin $endpoint.Origin
                if ($ui.Process.WaitForExit(5000)) {
                    $cleanupMode = 'graceful_session_close'
                }
            } catch {}
        }
        $healthClient.Dispose()
        $healthClient = $null
    }
    $credential = $null
    if ($null -ne $ui) {
        if (-not $ui.Process.HasExited) {
            try { $ui.Process.Kill($true) } catch {}
            [void]$ui.Process.WaitForExit(5000)
            $cleanupMode = 'run_owned_process_termination'
        } elseif ($cleanupMode -eq 'not_started') {
            $cleanupMode = 'already_exited'
        }
    }
    if ($null -ne $ui) {
        $ui.Process.Dispose()
    }
    if ($null -ne $scratch -and $null -ne $tempRoot) {
        $fullScratch = [IO.Path]::GetFullPath($scratch)
        $expectedLeaf = "then-dock-measurement-session-$token"
        if ($fullScratch.StartsWith(
                $tempRoot, [StringComparison]::OrdinalIgnoreCase) -and
            [IO.Path]::GetFileName($fullScratch) -eq $expectedLeaf -and
            (Test-Path -LiteralPath $fullScratch)) {
            $item = Get-Item -LiteralPath $fullScratch -Force
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
                Remove-Item -LiteralPath $fullScratch -Recurse -Force
            }
        }
    }
}

$reportPath = if ($null -ne $output) {
    Join-Path $output 'module-lifecycle-report.json'
} else {
    $null
}
if ($null -ne $reportPath -and (Test-Path -LiteralPath $reportPath -PathType Leaf)) {
    try {
        $report = Get-Content -LiteralPath $reportPath -Raw |
            ConvertFrom-Json -Depth 32
        if ($report.status -in @('PASS', 'FAIL')) {
            Write-Output $report.status
        }
    } catch {}
    Write-Output 'report=module-lifecycle-report.json'
}
Write-Output "measurement_exit=$measurementExit"
Write-Output "session_cleanup=$cleanupMode"
if ($measurementExit -ne 0) {
    exit $measurementExit
}
