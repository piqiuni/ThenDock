#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ThendockExe,
    [Parameter(Mandatory)][string]$DataDir,
    [Parameter(Mandatory)][string]$OutputPath,
    [string]$AgentId = 'local-acceptance',
    [ValidateRange(5, 120)][int]$StartupTimeoutSeconds = 30,
    [ValidateRange(1, 86400)][int]$DurationSeconds = 300,
    [switch]$NoRuntime,
    [switch]$DriveSyntheticProcedure,
    [switch]$AuthorizedDedicatedEnvironment,
    [switch]$VerifyStartupOnly,
    [string]$CampaignId = '',
    [string]$CandidateSha256 = '',
    [string]$CandidateRevision = '',
    [string]$DeviceAlias = '',
    [string]$ModuleConfigurationSha256 = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')
. (Join-Path $PSScriptRoot 'thendock-runtime-session.ps1')

function Stop-PrivacySession {
    param(
        [Parameter(Mandatory)][string]$Code,
        [int]$ExitCode = 3
    )
    $exception = [InvalidOperationException]::new($Code)
    $exception.Data['then_dock_session_code'] = $Code
    $exception.Data['exit_code'] = $ExitCode
    throw $exception
}

function Assert-PrivacyStep {
    param(
        [Parameter(Mandatory)][bool]$Condition,
        [Parameter(Mandatory)][string]$Code,
        [int]$ExitCode = 3
    )
    if (-not $Condition) {
        Stop-PrivacySession -Code $Code -ExitCode $ExitCode
    }
}

function New-PrivacySessionCredential {
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $bearerBytes = [byte[]]::new(32)
        $csrfBytes = [byte[]]::new(32)
        do {
            $rng.GetBytes($bearerBytes)
            $rng.GetBytes($csrfBytes)
            $bearer = [Convert]::ToHexString($bearerBytes).ToLowerInvariant()
            $csrf = [Convert]::ToHexString($csrfBytes).ToLowerInvariant()
        } while ([StringComparer]::Ordinal.Equals($bearer, $csrf))
    } finally {
        $rng.Dispose()
    }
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

function Test-TcpAuthorityListening {
    param([Parameter(Mandatory)][string]$Authority)
    $rows = @(& netstat.exe -ano -p tcp 2>$null)
    foreach ($line in $rows) {
        $fields = ([string]$line).Trim() -split '\s+'
        if ($fields.Count -ge 5 -and
            [StringComparer]::OrdinalIgnoreCase.Equals($fields[1], $Authority) -and
            $fields[3].ToUpperInvariant() -eq 'LISTENING') {
            return $true
        }
    }
    return $false
}

function Wait-TcpAuthorityReleased {
    param(
        [Parameter(Mandatory)][string]$Authority,
        [int]$TimeoutMilliseconds = 5000
    )
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMilliseconds)
    while ([DateTime]::UtcNow -lt $deadline) {
        if (-not (Test-TcpAuthorityListening -Authority $Authority)) {
            return $true
        }
        Start-Sleep -Milliseconds 100
    }
    return (-not (Test-TcpAuthorityListening -Authority $Authority))
}

function Invoke-AnonymousHealthProbe {
    param([Parameter(Mandatory)][string]$Origin)
    $validatedOrigin = Get-ThendockLoopbackOrigin -Value $Origin
    $handler = [Net.Http.SocketsHttpHandler]::new()
    $handler.AllowAutoRedirect = $false
    $handler.UseCookies = $false
    $client = [Net.Http.HttpClient]::new($handler)
    $request = [Net.Http.HttpRequestMessage]::new(
        [Net.Http.HttpMethod]::Get,
        "$validatedOrigin/healthz"
    )
    $response = $null
    try {
        $client.Timeout = [TimeSpan]::FromSeconds(10)
        [void]$request.Headers.TryAddWithoutValidation('Origin', $validatedOrigin)
        try {
            $response = $client.SendAsync($request).GetAwaiter().GetResult()
        } catch {
            Stop-PrivacySession 'anonymous_health_transport_failed' 3
        }
        $statusCode = [int]$response.StatusCode
        $body = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
        $errorCode = ''
        try {
            $parsed = ConvertFrom-JsonPreservingDates -Text $body
            $errorProp = $parsed.PSObject.Properties['error']
            if ($null -ne $errorProp -and $null -ne $errorProp.Value) {
                $codeProp = $errorProp.Value.PSObject.Properties['code']
                if ($null -ne $codeProp -and $null -ne $codeProp.Value) {
                    $errorCode = [string]$codeProp.Value
                }
            }
        } catch {
            $errorCode = ''
        }
        return [pscustomobject]@{
            StatusCode = $statusCode
            ErrorCode = $errorCode
        }
    } finally {
        if ($null -ne $response) { $response.Dispose() }
        $request.Dispose()
        $client.Dispose()
    }
}

function Invoke-PrivacyJsonRequest {
    param(
        [Parameter(Mandatory)][Net.Http.HttpClient]$Client,
        [Parameter(Mandatory)][string]$Origin,
        [Parameter(Mandatory)][string]$Method,
        [Parameter(Mandatory)][string]$PathAndQuery,
        [AllowNull()][object]$Body = $null
    )
    $validatedOrigin = Get-ThendockLoopbackOrigin -Value $Origin
    $httpMethod = [Net.Http.HttpMethod]::new($Method.ToUpperInvariant())
    $request = [Net.Http.HttpRequestMessage]::new(
        $httpMethod,
        "$validatedOrigin$PathAndQuery"
    )
    $response = $null
    try {
        if ($null -ne $Body) {
            $payload = $Body | ConvertTo-Json -Compress -Depth 12
            $request.Content = [Net.Http.StringContent]::new(
                $payload,
                [Text.UTF8Encoding]::new($false),
                'application/json'
            )
        }
        try {
            $response = $Client.SendAsync($request).GetAwaiter().GetResult()
        } catch {
            Stop-PrivacySession 'session_http_transport_failed' 3
        }
        $statusCode = [int]$response.StatusCode
        $text = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
        $parsed = $null
        if (-not [string]::IsNullOrWhiteSpace($text)) {
            try {
                $parsed = ConvertFrom-JsonPreservingDates -Text $text
            } catch {
                $parsed = $null
            }
        }
        return [pscustomobject]@{
            StatusCode = $statusCode
            Json = $parsed
        }
    } finally {
        if ($null -ne $response) { $response.Dispose() }
        $request.Dispose()
    }
}

function Invoke-PrivacyBinaryRequest {
    param(
        [Parameter(Mandatory)][Net.Http.HttpClient]$Client,
        [Parameter(Mandatory)][string]$Origin,
        [Parameter(Mandatory)][string]$PathAndQuery
    )
    $validatedOrigin = Get-ThendockLoopbackOrigin -Value $Origin
    $request = [Net.Http.HttpRequestMessage]::new(
        [Net.Http.HttpMethod]::Get,
        "$validatedOrigin$PathAndQuery"
    )
    $response = $null
    try {
        try {
            $response = $Client.SendAsync($request).GetAwaiter().GetResult()
        } catch {
            Stop-PrivacySession 'session_http_transport_failed' 3
        }
        $statusCode = [int]$response.StatusCode
        $bytes = if ($response.IsSuccessStatusCode) {
            $response.Content.ReadAsByteArrayAsync().GetAwaiter().GetResult()
        } else {
            [byte[]]@()
        }
        return [pscustomobject]@{
            StatusCode = $statusCode
            Bytes = $bytes
        }
    } finally {
        if ($null -ne $response) { $response.Dispose() }
        $request.Dispose()
    }
}

function ConvertTo-PrivacySearchSummary {
    param([AllowNull()][object]$Response)
    $obsList = @()
    $visList = @()
    if ($null -ne $Response -and $null -ne $Response.Json) {
        $obsProp = $Response.Json.PSObject.Properties['observations']
        if ($null -ne $obsProp -and $null -ne $obsProp.Value) {
            $obsList = @($obsProp.Value)
        }
        $visProp = $Response.Json.PSObject.Properties['visual_evidence']
        if ($null -ne $visProp -and $null -ne $visProp.Value) {
            $visList = @($visProp.Value)
        }
    }
    $visIds = [Collections.Generic.List[string]]::new()
    foreach ($item in $visList) {
        if ($null -eq $item) { continue }
        $evProp = $item.PSObject.Properties['evidence']
        if ($null -eq $evProp -or $null -eq $evProp.Value) { continue }
        $idProp = $evProp.Value.PSObject.Properties['id']
        if ($null -ne $idProp -and $null -ne $idProp.Value) {
            $visIds.Add([string]$idProp.Value)
        }
    }
    $statusCode = if ($null -ne $Response) { [int]$Response.StatusCode } else { 0 }
    return [ordered]@{
        event = 'action'
        action = 'search'
        ok = ($statusCode -eq 200)
        http_status = $statusCode
        observation_count = $obsList.Count
        visual_evidence_count = $visList.Count
        visual_evidence_ids = @($visIds.ToArray())
    }
}

function Invoke-ThendockCliJson {
    param(
        [Parameter(Mandatory)][string]$Executable,
        [Parameter(Mandatory)][string]$DataDirectory,
        [Parameter(Mandatory)][string[]]$CommandArgs
    )
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $Executable
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    [void]$info.ArgumentList.Add('--data-dir')
    [void]$info.ArgumentList.Add($DataDirectory)
    foreach ($argument in $CommandArgs) {
        [void]$info.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::Start($info)
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    try {
        if (-not $process.WaitForExit(30000)) {
            if (-not $process.HasExited) {
                try { $process.Kill($true) } catch {}
                [void]$process.WaitForExit(5000)
            }
            Stop-PrivacySession 'cli_command_timeout' 3
        }
        $stdout = $stdoutTask.GetAwaiter().GetResult()
        $null = $stderrTask.GetAwaiter().GetResult()
        if ($process.ExitCode -ne 0) {
            return [pscustomobject]@{
                Ok = $false
                ExitCode = $process.ExitCode
                Json = $null
            }
        }
        $parsed = $null
        if (-not [string]::IsNullOrWhiteSpace($stdout)) {
            try {
                $parsed = ConvertFrom-JsonPreservingDates -Text $stdout
            } catch {
                Stop-PrivacySession 'cli_invalid_json' 3
            }
        }
        return [pscustomobject]@{
            Ok = $true
            ExitCode = 0
            Json = $parsed
        }
    } finally {
        $process.Dispose()
    }
}

function Start-ControlledPrivacyProcess {
    param(
        [Parameter(Mandatory)][string]$Executable,
        [Parameter(Mandatory)][string]$DataDirectory,
        [Parameter(Mandatory)][string]$ReadyFile,
        [Parameter(Mandatory)][string]$SessionJson,
        [Parameter(Mandatory)][string]$PrincipalId,
        [Parameter(Mandatory)][int]$RunDurationSeconds,
        [Parameter(Mandatory)][int]$TimeoutSeconds,
        [switch]$SyntheticNoRuntime
    )
    if (Test-Path -LiteralPath $ReadyFile) {
        Remove-Item -LiteralPath $ReadyFile -Force
    }
    $subcommand = if ($SyntheticNoRuntime) { 'ui' } else { 'run' }
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $Executable
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $arguments = [Collections.Generic.List[string]]::new()
    foreach ($arg in @(
        '--data-dir', $DataDirectory,
        $subcommand,
        '--session-stdin'
    )) {
        $arguments.Add($arg)
    }
    if ($SyntheticNoRuntime) {
        $arguments.Add('--no-runtime')
    }
    foreach ($arg in @(
        '--agent-id', $PrincipalId,
        '--bind', '127.0.0.1:0',
        '--ready-file', $ReadyFile,
        '--duration', [string]$RunDurationSeconds,
        '--json'
    )) {
        $arguments.Add($arg)
    }
    foreach ($arg in $arguments) {
        if ($arg.Contains($SessionJson.Trim(), [StringComparison]::Ordinal)) {
            Stop-PrivacySession 'credential_argument_rejected' 2
        }
        [void]$info.ArgumentList.Add($arg)
    }
    $process = [Diagnostics.Process]::Start($info)
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    try {
        $process.StandardInput.Write($SessionJson)
        $process.StandardInput.Close()
        $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
        while (-not (Test-Path -LiteralPath $ReadyFile -PathType Leaf) -or
            (Get-Item -LiteralPath $ReadyFile).Length -eq 0) {
            if ($process.HasExited) {
                Stop-PrivacySession 'privacy_session_exited_before_readiness' 3
            }
            if ([DateTime]::UtcNow -ge $deadline) {
                Stop-PrivacySession 'privacy_session_readiness_timeout' 3
            }
            Start-Sleep -Milliseconds 100
        }
        return [pscustomobject]@{
            Process = $process
            StdoutTask = $stdoutTask
            StderrTask = $stderrTask
        }
    } catch {
        if (-not $process.HasExited) {
            try { $process.Kill($true) } catch {}
            [void]$process.WaitForExit(5000)
        }
        $process.Dispose()
        throw
    }
}

function Stop-OwnedPrivacyProcess {
    param(
        [AllowNull()][object]$Server,
        [AllowNull()][Net.Http.HttpClient]$Client,
        [AllowNull()][string]$Origin,
        [AllowNull()][string]$Authority
    )
    $cleanupMode = 'not_started'
    $listenerReleased = $true
    if ($null -eq $Server) {
        return [pscustomobject]@{
            CleanupMode = $cleanupMode
            ListenerReleased = $listenerReleased
        }
    }
    try {
        if ($Server.Process.HasExited) {
            $cleanupMode = 'already_exited'
        } elseif ($null -ne $Client -and -not [string]::IsNullOrWhiteSpace($Origin)) {
            try {
                Invoke-ThendockSessionClose -Client $Client -Origin $Origin
                if ($Server.Process.WaitForExit(10000)) {
                    $cleanupMode = 'graceful_window_close'
                }
            } catch {
                $cleanupMode = 'close_request_failed'
            }
        }
        if (-not $Server.Process.HasExited) {
            try { $Server.Process.Kill($true) } catch {}
            [void]$Server.Process.WaitForExit(5000)
            $cleanupMode = 'run_owned_process_termination'
        }
        try { $null = $Server.StdoutTask.GetAwaiter().GetResult() } catch {}
        try { $null = $Server.StderrTask.GetAwaiter().GetResult() } catch {}
        if (-not [string]::IsNullOrWhiteSpace($Authority)) {
            $listenerReleased = Wait-TcpAuthorityReleased -Authority $Authority -TimeoutMilliseconds 5000
        }
    } finally {
        $Server.Process.Dispose()
    }
    return [pscustomobject]@{
        CleanupMode = $cleanupMode
        ListenerReleased = $listenerReleased
    }
}

function Get-SanitizedSessionSummary {
    param(
        [Parameter(Mandatory)][Net.Http.HttpClient]$Client,
        [Parameter(Mandatory)][string]$Origin
    )
    $healthRes = Invoke-PrivacyJsonRequest -Client $Client -Origin $Origin -Method 'GET' -PathAndQuery '/healthz'
    Assert-PrivacyStep ($healthRes.StatusCode -eq 200 -and $null -ne $healthRes.Json) 'authenticated_health_failed' 3
    $healthReadback = ConvertTo-ThendockRuntimeReadback -Health $healthRes.Json

    $sessionRes = Invoke-PrivacyJsonRequest -Client $Client -Origin $Origin -Method 'GET' -PathAndQuery '/api/session'
    Assert-PrivacyStep ($sessionRes.StatusCode -eq 200 -and $null -ne $sessionRes.Json) 'authenticated_session_failed' 3
    $tray = $sessionRes.Json.tray
    $stats = $sessionRes.Json.stats
    return [ordered]@{
        health_status = 200
        runtime_status = $healthReadback.RuntimeStatus
        activity_live = $healthReadback.ActivityLive
        capture_live = $healthReadback.CaptureLive
        effective_modules = @($healthReadback.EffectiveModules)
        consent = [string]$tray.consent
        paused = [bool]$tray.paused
        observations = [int]$stats.observations
        snapshots = [int]$stats.snapshots
        visual_evidence = [int]$stats.visual_evidence
        gaps = [int]$stats.gaps
    }
}

function Test-SameStats {
    param(
        [Parameter(Mandatory)][object]$Left,
        [Parameter(Mandatory)][object]$Right
    )
    return ([int]$Left.observations -eq [int]$Right.observations -and
        [int]$Left.snapshots -eq [int]$Right.snapshots -and
        [int]$Left.visual_evidence -eq [int]$Right.visual_evidence -and
        [int]$Left.gaps -eq [int]$Right.gaps)
}

function Initialize-SyntheticFixture {
    param(
        [Parameter(Mandatory)][string]$Executable,
        [Parameter(Mandatory)][string]$DataDirectory,
        [Parameter(Mandatory)][string]$ScratchDirectory,
        [Parameter(Mandatory)][string]$PrincipalId
    )
    $grants = Invoke-ThendockCliJson -Executable $Executable -DataDirectory $DataDirectory -CommandArgs @(
        'list-grants', '--caller-id', $PrincipalId, '--json'
    )
    $hasGrant = $false
    if ($grants.Ok -and $null -ne $grants.Json) {
        foreach ($grant in @($grants.Json)) {
            if ([string]$grant.principal_id -eq $PrincipalId -and -not [bool]$grant.revoked) {
                $hasGrant = $true
                break
            }
        }
    }
    if (-not $hasGrant) {
        $boot = Invoke-ThendockCliJson -Executable $Executable -DataDirectory $DataDirectory -CommandArgs @(
            'grant', '--bootstrap-admin', '--agent-id', $PrincipalId,
            '--permission', 'manage,search_metadata,read_screenshot', '--json'
        )
        Assert-PrivacyStep $boot.Ok 'synthetic_bootstrap_grant_failed' 3
    }

    $statsBefore = Invoke-ThendockCliJson -Executable $Executable -DataDirectory $DataDirectory -CommandArgs @(
        'stats', '--json'
    )
    Assert-PrivacyStep ($statsBefore.Ok -and $null -ne $statsBefore.Json) 'synthetic_stats_failed' 3
    $seeded = $false
    if ([int]$statsBefore.Json.observations -eq 0) {
        $scenePath = Join-Path $ScratchDirectory 'synthetic-privacy-scene.json'
        $timestamp = [DateTime]::UtcNow.AddSeconds(-60).ToString('o')
        $scene = [ordered]@{
            schema_version = 1
            observations = @(
                [ordered]@{
                    id = 'obs-privacy-acceptance-fixture'
                    device_id = 'synthetic'
                    source = [ordered]@{
                        kind = 'editor'
                        adapter = 'fixture'
                    }
                    object_id = 'fixture-privacy-acceptance'
                    observed_at = $timestamp
                    recorded_at = $timestamp
                    title = 'Quartz privacy acceptance fixture'
                    app = 'Editor0'
                    project = 'sample'
                    payload = @{}
                    capabilities = [ordered]@{
                        record = 'supported'
                        search = 'supported'
                        reopen = 'unsupported'
                        locate = 'unsupported'
                    }
                }
            )
            snapshots = @()
            visual_evidence = @()
            gaps = @()
        }
        Write-SafeJson -ResolvedPath $scenePath -Value $scene
        $imported = Invoke-ThendockCliJson -Executable $Executable -DataDirectory $DataDirectory -CommandArgs @(
            'import', $scenePath, '--json'
        )
        Assert-PrivacyStep ($imported.Ok -and [int]$imported.Json.observations_inserted -eq 1) 'synthetic_scene_import_failed' 3
        $seeded = $true
    }
    $statsAfter = Invoke-ThendockCliJson -Executable $Executable -DataDirectory $DataDirectory -CommandArgs @(
        'stats', '--json'
    )
    Assert-PrivacyStep ($statsAfter.Ok -and $null -ne $statsAfter.Json) 'synthetic_stats_failed' 3
    return [pscustomobject]@{
        Seeded = $seeded
        Stats = $statsAfter.Json
    }
}

$resolvedOutput = $null
try {
    $resolvedOutput = Resolve-SafeOutputPath -Path $OutputPath
} catch {
    [Console]::Error.WriteLine('error: output_path_invalid')
    exit 2
}

if (-not $IsWindows) {
    [Console]::Error.WriteLine('error: windows_required')
    exit 2
}
if ([string]::IsNullOrWhiteSpace($AgentId) -or
    $AgentId -notmatch '\A[A-Za-z0-9._-]{1,80}\z') {
    [Console]::Error.WriteLine('error: agent_id_invalid')
    exit 2
}
if ($DriveSyntheticProcedure -and -not $NoRuntime) {
    [Console]::Error.WriteLine('error: drive_synthetic_procedure_requires_no_runtime')
    exit 2
}

if (-not $NoRuntime -and -not $AuthorizedDedicatedEnvironment) {
    $blockedReport = [ordered]@{
        schema_version = 1
        kind = 'thendock.privacy_acceptance_session'
        mode = 'live_runtime'
        data_origin = 'none'
        status = 'BLOCKED'
        authorization_reason = 'explicit_dedicated_environment_authorization_required'
        real_acceptance_claimed = $false
        real_lock_screen = 'BLOCKED'
    }
    Write-SafeJson -ResolvedPath $resolvedOutput -Value $blockedReport
    Write-Output ($blockedReport | ConvertTo-Json -Compress -Depth 8)
    exit 4
}

$resolvedExe = $null
$resolvedData = $null
$campaignContext = $null
$scratch = $null
$tempRoot = $null
$token = [guid]::NewGuid().ToString('N')
$server = $null
$client = $null
$credential = $null
$endpoint = $null

try {
    $resolvedExe = [IO.Path]::GetFullPath($ThendockExe)
    Assert-PrivacyStep (
        (Test-Path -LiteralPath $resolvedExe -PathType Leaf) -and
        ([IO.Path]::GetFileName($resolvedExe) -ieq 'thendock.exe')
    ) 'executable_invalid' 2

    $resolvedData = Resolve-ThendockIsolatedDataDirectory -Path $DataDir
    $campaignProvided = @($CampaignId, $CandidateSha256, $CandidateRevision, $DeviceAlias, $ModuleConfigurationSha256 |
        Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) }).Count
    if (-not $NoRuntime) {
        try {
            $campaignContext = New-WindowsBetaCampaignContext `
                -CampaignId $CampaignId `
                -CandidateSha256 $CandidateSha256 `
                -CandidateRevision $CandidateRevision `
                -DeviceAlias $DeviceAlias `
                -ModuleConfigurationSha256 $ModuleConfigurationSha256 `
                -Required `
                -AuthorizedDedicatedEnvironment:$AuthorizedDedicatedEnvironment
        } catch {
            Stop-PrivacySession 'campaign_context_invalid' 2
        }
    } elseif ($campaignProvided -gt 0) {
        Stop-PrivacySession 'campaign_context_not_allowed_in_no_runtime' 2
    }

    $tempRoot = [IO.Path]::TrimEndingDirectorySeparator(
        [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    ) + [IO.Path]::DirectorySeparatorChar
    $scratch = Join-Path ([IO.Path]::GetTempPath()) "then-dock-privacy-session-$token"
    [void][IO.Directory]::CreateDirectory($scratch)
    $readyFile = Join-Path $scratch 'ready.txt'

    if ($NoRuntime) {
        $fixture = Initialize-SyntheticFixture `
            -Executable $resolvedExe `
            -DataDirectory $resolvedData `
            -ScratchDirectory $scratch `
            -PrincipalId $AgentId
        $initialStats = $fixture.Stats
        $initialConsent = Invoke-ThendockCliJson -Executable $resolvedExe -DataDirectory $resolvedData -CommandArgs @(
            'consent', '--json'
        )
        Assert-PrivacyStep ($initialConsent.Ok -and $null -ne $initialConsent.Json) 'initial_consent_read_failed' 3
        if ($DriveSyntheticProcedure) {
            Assert-PrivacyStep ([string]$initialConsent.Json.consent -eq 'undecided') 'synthetic_fixture_requires_undecided_consent' 2
        }

        $credential = New-PrivacySessionCredential
        $server = Start-ControlledPrivacyProcess `
            -Executable $resolvedExe `
            -DataDirectory $resolvedData `
            -ReadyFile $readyFile `
            -SessionJson $credential.Json `
            -PrincipalId $AgentId `
            -RunDurationSeconds $DurationSeconds `
            -TimeoutSeconds $StartupTimeoutSeconds `
            -SyntheticNoRuntime
        $endpoint = Get-ThendockReadyEndpoint `
            -ReadyFile $readyFile `
            -RootProcessId $server.Process.Id `
            -ExpectedExecutable $resolvedExe
        $firstPort = $endpoint.Uri.Port

        $anonymous = Invoke-AnonymousHealthProbe -Origin $endpoint.Origin
        Assert-PrivacyStep ($anonymous.StatusCode -eq 401 -and $anonymous.ErrorCode -eq 'session_required') 'anonymous_health_not_rejected' 3

        $client = New-ThendockRuntimeHttpClient -Session $credential -Origin $endpoint.Origin
        $startupSummary = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
        Assert-PrivacyStep ($startupSummary.runtime_status -eq 'stopped' -and
            $startupSummary.activity_live -eq $false -and
            $startupSummary.capture_live -eq $false) 'no_runtime_unexpected_active_task' 3

        if (-not $DriveSyntheticProcedure) {
            $closeInfo = Stop-OwnedPrivacyProcess -Server $server -Client $client -Origin $endpoint.Origin -Authority $endpoint.Authority
            $server = $null
            $client.Dispose()
            $client = $null
            $credential = $null
            Assert-PrivacyStep $closeInfo.ListenerReleased 'listener_not_released_after_close' 3
            $report = [ordered]@{
                schema_version = 1
                kind = 'thendock.privacy_acceptance_session'
                mode = 'synthetic_no_runtime'
                data_origin = 'synthetic_fixture'
                status = 'SYNTHETIC_PASS'
                real_acceptance_claimed = $false
                real_lock_screen = 'BLOCKED'
                launch = [ordered]@{
                    session_transport = 'stdin_pipe'
                    owned_loopback_ready = $true
                    anonymous_health_status = $anonymous.StatusCode
                    anonymous_error_code = $anonymous.ErrorCode
                    startup_state = $startupSummary
                }
                cleanup = [ordered]@{
                    mode = $closeInfo.CleanupMode
                    listener_released = $closeInfo.ListenerReleased
                    scratch_removed = $true
                }
            }
            Write-SafeJson -ResolvedPath $resolvedOutput -Value $report
            Write-Output ($report | ConvertTo-Json -Compress -Depth 12)
            exit 0
        }

        Assert-PrivacyStep (
            $startupSummary.consent -eq 'undecided' -and
            $startupSummary.paused -eq $true
        ) 'startup_consent_not_undecided_paused' 3

        $preConsentResume = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'POST' -PathAndQuery '/api/tray' -Body @{ paused = $false }
        Assert-PrivacyStep ($preConsentResume.StatusCode -eq 403) 'pre_consent_resume_not_forbidden' 3

        $declineRes = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'POST' -PathAndQuery '/api/consent' -Body @{ decision = 'decline' }
        Assert-PrivacyStep ($declineRes.StatusCode -eq 200 -and
            [string]$declineRes.Json.consent -eq 'denied' -and
            [bool]$declineRes.Json.paused -eq $true) 'ui_decline_failed' 3

        $historyWhileDenied = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'GET' -PathAndQuery '/api/quick-search?q=Quartz&limit=20'
        Assert-PrivacyStep ($historyWhileDenied.StatusCode -eq 200 -and
            @($historyWhileDenied.Json.observations).Count -ge 1 -and
            @($historyWhileDenied.Json.visual_evidence).Count -eq 0) 'denied_history_search_failed' 3

        $statsAfterDecline = Invoke-ThendockCliJson -Executable $resolvedExe -DataDirectory $resolvedData -CommandArgs @('stats', '--json')
        Assert-PrivacyStep ($statsAfterDecline.Ok -and (Test-SameStats -Left $initialStats -Right $statsAfterDecline.Json)) 'decline_mutated_stats' 3

        $grantRes = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'POST' -PathAndQuery '/api/consent' -Body @{ decision = 'grant' }
        Assert-PrivacyStep ($grantRes.StatusCode -eq 200 -and
            [string]$grantRes.Json.consent -eq 'granted' -and
            [bool]$grantRes.Json.paused -eq $false) 'ui_grant_failed' 3
        $afterGrantSummary = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
        Assert-PrivacyStep ($afterGrantSummary.runtime_status -eq 'stopped' -and
            $afterGrantSummary.activity_live -eq $false -and
            $afterGrantSummary.capture_live -eq $false) 'no_runtime_grant_started_capture' 3

        $pauseRes = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'POST' -PathAndQuery '/api/tray' -Body @{ paused = $true }
        Assert-PrivacyStep ($pauseRes.StatusCode -eq 200 -and [bool]$pauseRes.Json.paused -eq $true) 'ui_pause_failed' 3
        $resumeRes = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'POST' -PathAndQuery '/api/tray' -Body @{ paused = $false }
        Assert-PrivacyStep ($resumeRes.StatusCode -eq 200 -and [bool]$resumeRes.Json.paused -eq $false) 'ui_resume_failed' 3

        $disableOcr = Invoke-ThendockCliJson -Executable $resolvedExe -DataDirectory $resolvedData -CommandArgs @(
            'modules', '--disable', 'ocr', '--json'
        )
        Assert-PrivacyStep ($disableOcr.Ok -and @($disableOcr.Json.configured_modules) -notcontains 'ocr') 'module_disable_before_restart_failed' 3

        $crossDecline = Invoke-ThendockCliJson -Executable $resolvedExe -DataDirectory $resolvedData -CommandArgs @(
            'consent', '--decline', '--json'
        )
        Assert-PrivacyStep ($crossDecline.Ok -and
            [string]$crossDecline.Json.consent -eq 'denied' -and
            [bool]$crossDecline.Json.capture_consent_granted -eq $false) 'cross_process_decline_failed' 3
        $afterCrossDecline = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
        Assert-PrivacyStep ($afterCrossDecline.consent -eq 'denied') 'ui_did_not_observe_cross_process_decline' 3
        # In --no-runtime mode the scheduler supervisor does not run; pause first so
        # tray_control enforces the disk consent_store guard before restart.
        $pauseBeforeDeniedResume = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'POST' -PathAndQuery '/api/tray' -Body @{ paused = $true }
        Assert-PrivacyStep ($pauseBeforeDeniedResume.StatusCode -eq 200 -and
            [bool]$pauseBeforeDeniedResume.Json.paused -eq $true) 'pause_after_cross_process_decline_failed' 3
        $deniedResumeAttempt = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'POST' -PathAndQuery '/api/tray' -Body @{ paused = $false }
        Assert-PrivacyStep ($deniedResumeAttempt.StatusCode -eq 403) 'cross_process_decline_allowed_resume' 3
        $afterDeniedResume = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
        Assert-PrivacyStep ($afterDeniedResume.consent -eq 'denied' -and $afterDeniedResume.paused -eq $true) 'cross_process_decline_fail_closed_state_invalid' 3

        $firstClose = Stop-OwnedPrivacyProcess -Server $server -Client $client -Origin $endpoint.Origin -Authority $endpoint.Authority
        $server = $null
        $client.Dispose()
        $client = $null
        $credential = $null
        Assert-PrivacyStep $firstClose.ListenerReleased 'first_listener_not_released' 3

        # Restart with a fresh per-launch session credential on the same data directory.
        $credential = New-PrivacySessionCredential
        $server = Start-ControlledPrivacyProcess `
            -Executable $resolvedExe `
            -DataDirectory $resolvedData `
            -ReadyFile $readyFile `
            -SessionJson $credential.Json `
            -PrincipalId $AgentId `
            -RunDurationSeconds $DurationSeconds `
            -TimeoutSeconds $StartupTimeoutSeconds `
            -SyntheticNoRuntime
        $endpoint = Get-ThendockReadyEndpoint `
            -ReadyFile $readyFile `
            -RootProcessId $server.Process.Id `
            -ExpectedExecutable $resolvedExe
        $secondPort = $endpoint.Uri.Port

        $anonymousRestart = Invoke-AnonymousHealthProbe -Origin $endpoint.Origin
        Assert-PrivacyStep ($anonymousRestart.StatusCode -eq 401 -and $anonymousRestart.ErrorCode -eq 'session_required') 'restart_anonymous_health_not_rejected' 3

        $client = New-ThendockRuntimeHttpClient -Session $credential -Origin $endpoint.Origin
        $restartSummary = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
        Assert-PrivacyStep (
            $restartSummary.consent -eq 'denied' -and
            $restartSummary.paused -eq $true -and
            $restartSummary.runtime_status -eq 'stopped'
        ) 'restart_did_not_preserve_denied_paused' 3

        $historyAfterRestart = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'GET' -PathAndQuery '/api/quick-search?q=Quartz&limit=20'
        Assert-PrivacyStep ($historyAfterRestart.StatusCode -eq 200 -and
            @($historyAfterRestart.Json.observations).Count -ge 1) 'restart_history_search_failed' 3

        $modulesAfterRestart = Invoke-ThendockCliJson -Executable $resolvedExe -DataDirectory $resolvedData -CommandArgs @(
            'modules', '--json'
        )
        Assert-PrivacyStep ($modulesAfterRestart.Ok -and @($modulesAfterRestart.Json.configured_modules) -notcontains 'ocr') 'restart_reenabled_disabled_module' 3

        $crossGrant = Invoke-ThendockCliJson -Executable $resolvedExe -DataDirectory $resolvedData -CommandArgs @(
            'consent', '--grant', '--json'
        )
        Assert-PrivacyStep ($crossGrant.Ok -and
            [string]$crossGrant.Json.consent -eq 'granted' -and
            [bool]$crossGrant.Json.capture_consent_granted -eq $true) 'cross_process_grant_failed' 3
        $afterCrossGrant = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
        Assert-PrivacyStep ($afterCrossGrant.consent -eq 'granted') 'restart_did_not_observe_cross_process_grant' 3

        $reEnableRes = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'POST' -PathAndQuery '/api/consent' -Body @{ decision = 'grant' }
        Assert-PrivacyStep ($reEnableRes.StatusCode -eq 200 -and
            [string]$reEnableRes.Json.consent -eq 'granted' -and
            [bool]$reEnableRes.Json.paused -eq $false) 'restart_grant_activation_failed' 3

        $manualPause = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'POST' -PathAndQuery '/api/tray' -Body @{ paused = $true }
        Assert-PrivacyStep ($manualPause.StatusCode -eq 200 -and [bool]$manualPause.Json.paused -eq $true) 'manual_pause_guard_setup_failed' 3

        $repeatUiGrant = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin `
            -Method 'POST' -PathAndQuery '/api/consent' -Body @{ decision = 'grant' }
        Assert-PrivacyStep ($repeatUiGrant.StatusCode -eq 200 -and
            [string]$repeatUiGrant.Json.consent -eq 'granted' -and
            [bool]$repeatUiGrant.Json.paused -eq $true) 'repeat_ui_grant_overrode_manual_pause' 3

        $repeatCrossGrant = Invoke-ThendockCliJson -Executable $resolvedExe -DataDirectory $resolvedData -CommandArgs @(
            'consent', '--grant', '--json'
        )
        Assert-PrivacyStep ($repeatCrossGrant.Ok -and [string]$repeatCrossGrant.Json.consent -eq 'granted') 'repeat_cross_grant_failed' 3
        $afterRepeatCrossGrant = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
        Assert-PrivacyStep ($afterRepeatCrossGrant.consent -eq 'granted' -and $afterRepeatCrossGrant.paused -eq $true) 'repeat_cross_grant_overrode_manual_pause' 3

        $finalStats = Invoke-ThendockCliJson -Executable $resolvedExe -DataDirectory $resolvedData -CommandArgs @('stats', '--json')
        $finalConsent = Invoke-ThendockCliJson -Executable $resolvedExe -DataDirectory $resolvedData -CommandArgs @('consent', '--json')
        $finalSearch = Invoke-ThendockCliJson -Executable $resolvedExe -DataDirectory $resolvedData -CommandArgs @(
            'search', '--agent-id', $AgentId, '--query', 'Quartz', '--json'
        )
        Assert-PrivacyStep ($finalStats.Ok -and (Test-SameStats -Left $initialStats -Right $finalStats.Json)) 'final_stats_mutated' 3
        Assert-PrivacyStep ($finalConsent.Ok -and [string]$finalConsent.Json.consent -eq 'granted') 'final_consent_mismatch' 3
        Assert-PrivacyStep ($finalSearch.Ok -and @($finalSearch.Json.observations).Count -ge 1) 'final_cli_search_failed' 3

        $secondClose = Stop-OwnedPrivacyProcess -Server $server -Client $client -Origin $endpoint.Origin -Authority $endpoint.Authority
        $server = $null
        $client.Dispose()
        $client = $null
        $credential = $null
        Assert-PrivacyStep $secondClose.ListenerReleased 'second_listener_not_released' 3

        $report = [ordered]@{
            schema_version = 1
            kind = 'thendock.privacy_acceptance_session'
            mode = 'synthetic_no_runtime'
            data_origin = 'synthetic_fixture'
            status = 'SYNTHETIC_PASS'
            real_acceptance_claimed = $false
            real_lock_screen = 'BLOCKED'
            cross_process_scheduler_reconcile = 'skipped_no_runtime'
            launch = [ordered]@{
                session_transport = 'stdin_pipe'
                owned_loopback_ready = $true
                anonymous_health_status = $anonymous.StatusCode
                anonymous_error_code = $anonymous.ErrorCode
                initial_consent = $startupSummary.consent
                initial_paused = $startupSummary.paused
                initial_runtime_status = $startupSummary.runtime_status
            }
            steps = [ordered]@{
                pre_consent_resume_http_status = $preConsentResume.StatusCode
                decline_kept_history_searchable = $true
                decline_new_evidence = 0
                grant_no_runtime_kept_stopped = $true
                pause_resume_toggled = $true
                disabled_module_preserved_across_restart = $true
                cross_process_decline_observed = $true
                cross_process_decline_blocked_resume_http_status = $deniedResumeAttempt.StatusCode
                first_close_listener_released = $firstClose.ListenerReleased
                restart_anonymous_health_status = $anonymousRestart.StatusCode
                restart_preserved_denied_paused = $true
                restart_history_searchable = $true
                restart_port_changed = ($secondPort -ne $firstPort)
                cross_process_grant_observed = $true
                manual_pause_preserved_after_repeat_grant = $true
                cli_readback_observations = [int]$finalStats.Json.observations
                cli_readback_visual_evidence = [int]$finalStats.Json.visual_evidence
                cli_readback_consent = [string]$finalConsent.Json.consent
                cli_search_observation_hits = @($finalSearch.Json.observations).Count
                second_close_listener_released = $secondClose.ListenerReleased
            }
            cleanup = [ordered]@{
                first_cleanup_mode = $firstClose.CleanupMode
                second_cleanup_mode = $secondClose.CleanupMode
                scratch_removed = $true
            }
        }
        Write-SafeJson -ResolvedPath $resolvedOutput -Value $report
        Write-Output ($report | ConvertTo-Json -Compress -Depth 12)
        exit 0
    }

    # Authorized dedicated live runtime mode (run --session-stdin without --no-runtime).
    $credential = New-PrivacySessionCredential
    $server = Start-ControlledPrivacyProcess `
        -Executable $resolvedExe `
        -DataDirectory $resolvedData `
        -ReadyFile $readyFile `
        -SessionJson $credential.Json `
        -PrincipalId $AgentId `
        -RunDurationSeconds $DurationSeconds `
        -TimeoutSeconds $StartupTimeoutSeconds
    $endpoint = Get-ThendockReadyEndpoint `
        -ReadyFile $readyFile `
        -RootProcessId $server.Process.Id `
        -ExpectedExecutable $resolvedExe

    $anonymous = Invoke-AnonymousHealthProbe -Origin $endpoint.Origin
    Assert-PrivacyStep ($anonymous.StatusCode -eq 401 -and $anonymous.ErrorCode -eq 'session_required') 'anonymous_health_not_rejected' 3

    $client = New-ThendockRuntimeHttpClient -Session $credential -Origin $endpoint.Origin
    $startupSummary = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin

    $readyLine = [ordered]@{
        event = 'ready'
        schema_version = 1
        mode = 'live_runtime'
        session_transport = 'stdin_pipe'
        loopback_ready = $true
        anonymous_health_status = $anonymous.StatusCode
        anonymous_error_code = $anonymous.ErrorCode
        runtime_status = $startupSummary.runtime_status
        activity_live = $startupSummary.activity_live
        capture_live = $startupSummary.capture_live
        consent = $startupSummary.consent
        paused = $startupSummary.paused
        observations = $startupSummary.observations
        snapshots = $startupSummary.snapshots
        visual_evidence = $startupSummary.visual_evidence
        gaps = $startupSummary.gaps
    }
    Write-Output ($readyLine | ConvertTo-Json -Compress -Depth 8)

    $actionsExecuted = [Collections.Generic.List[string]]::new()
    if (-not $VerifyStartupOnly) {
        while ($true) {
            if ($server.Process.HasExited) {
                break
            }
            $line = [Console]::In.ReadLine()
            if ($null -eq $line) {
                break
            }
            if ([string]::IsNullOrWhiteSpace($line)) {
                continue
            }
            $command = $null
            try {
                $command = ConvertFrom-JsonPreservingDates -Text $line
            } catch {
                Write-Output (@{ event = 'action'; ok = $false; error = 'invalid_control_command' } | ConvertTo-Json -Compress)
                continue
            }
            $actionProp = $command.PSObject.Properties['action']
            $action = if ($null -ne $actionProp -and $actionProp.Value -is [string]) {
                $actionProp.Value.Trim().ToLowerInvariant()
            } else {
                ''
            }
            try {
                switch ($action) {
                    'status' {
                        $snap = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
                        $actionsExecuted.Add('status')
                        Write-Output (@{ event = 'action'; action = 'status'; ok = $true; state = $snap } | ConvertTo-Json -Compress -Depth 8)
                    }
                    'grant' {
                        $res = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin -Method 'POST' -PathAndQuery '/api/consent' -Body @{ decision = 'grant' }
                        $snap = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
                        $actionsExecuted.Add('grant')
                        Write-Output (@{ event = 'action'; action = 'grant'; ok = ($res.StatusCode -eq 200); http_status = $res.StatusCode; state = $snap } | ConvertTo-Json -Compress -Depth 8)
                    }
                    'decline' {
                        $res = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin -Method 'POST' -PathAndQuery '/api/consent' -Body @{ decision = 'decline' }
                        $snap = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
                        $actionsExecuted.Add('decline')
                        Write-Output (@{ event = 'action'; action = 'decline'; ok = ($res.StatusCode -eq 200); http_status = $res.StatusCode; state = $snap } | ConvertTo-Json -Compress -Depth 8)
                    }
                    'pause' {
                        $res = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin -Method 'POST' -PathAndQuery '/api/tray' -Body @{ paused = $true }
                        $snap = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
                        $actionsExecuted.Add('pause')
                        Write-Output (@{ event = 'action'; action = 'pause'; ok = ($res.StatusCode -eq 200); http_status = $res.StatusCode; state = $snap } | ConvertTo-Json -Compress -Depth 8)
                    }
                    'resume' {
                        $res = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin -Method 'POST' -PathAndQuery '/api/tray' -Body @{ paused = $false }
                        $snap = Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin
                        $actionsExecuted.Add('resume')
                        Write-Output (@{ event = 'action'; action = 'resume'; ok = ($res.StatusCode -eq 200); http_status = $res.StatusCode; state = $snap } | ConvertTo-Json -Compress -Depth 8)
                    }
                    'search' {
                        $queryProp = $command.PSObject.Properties['query']
                        $limitProp = $command.PSObject.Properties['limit']
                        $queryText = if ($null -ne $queryProp -and $null -ne $queryProp.Value) { [string]$queryProp.Value } else { '' }
                        $limit = if ($null -ne $limitProp -and $null -ne $limitProp.Value) { [Math]::Clamp([int]$limitProp.Value, 1, 200) } else { 20 }
                        $encoded = [Uri]::EscapeDataString($queryText)
                        $res = Invoke-PrivacyJsonRequest -Client $client -Origin $endpoint.Origin -Method 'GET' -PathAndQuery "/api/quick-search?q=$encoded&limit=$limit"
                        $actionsExecuted.Add('search')
                        Write-Output ((ConvertTo-PrivacySearchSummary -Response $res) | ConvertTo-Json -Compress -Depth 8)
                    }
                    'evidence_image' {
                        $idProp = $command.PSObject.Properties['evidence_id']
                        $outProp = $command.PSObject.Properties['output_path']
                        $evidenceId = if ($null -ne $idProp -and $idProp.Value -is [string]) { $idProp.Value.Trim() } else { '' }
                        $destRaw = if ($null -ne $outProp -and $outProp.Value -is [string]) { $outProp.Value } else { '' }
                        if ($evidenceId -notmatch '\A[A-Za-z0-9._-]{1,128}\z' -or [string]::IsNullOrWhiteSpace($destRaw)) {
                            Write-Output (@{ event = 'action'; action = 'evidence_image'; ok = $false; error = 'invalid_evidence_request' } | ConvertTo-Json -Compress)
                            continue
                        }
                        try {
                            $dest = Resolve-SafeOutputPath -Path $destRaw
                        } catch {
                            Write-Output (@{ event = 'action'; action = 'evidence_image'; ok = $false; error = 'invalid_output_path' } | ConvertTo-Json -Compress)
                            continue
                        }
                        if (Test-Path -LiteralPath $dest) {
                            Write-Output (@{ event = 'action'; action = 'evidence_image'; ok = $false; error = 'output_already_exists' } | ConvertTo-Json -Compress)
                            continue
                        }
                        $encodedId = [Uri]::EscapeDataString($evidenceId)
                        $bin = Invoke-PrivacyBinaryRequest -Client $client -Origin $endpoint.Origin -PathAndQuery "/api/evidence/$encodedId/content"
                        if ($bin.StatusCode -ne 200) {
                            Write-Output (@{ event = 'action'; action = 'evidence_image'; ok = $false; http_status = $bin.StatusCode } | ConvertTo-Json -Compress)
                            continue
                        }
                        $destParent = Split-Path -Parent $dest
                        if (-not (Test-Path -LiteralPath $destParent)) {
                            [void][IO.Directory]::CreateDirectory($destParent)
                        }
                        [IO.File]::WriteAllBytes($dest, $bin.Bytes)
                        $sha = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bin.Bytes)).ToLowerInvariant()
                        $actionsExecuted.Add('evidence_image')
                        Write-Output (@{
                            event = 'action'
                            action = 'evidence_image'
                            ok = $true
                            http_status = 200
                            byte_count = $bin.Bytes.Length
                            sha256 = $sha
                        } | ConvertTo-Json -Compress)
                    }
                    { $_ -in @('close', 'quit') } {
                        $actionsExecuted.Add('close')
                        break
                    }
                    default {
                        Write-Output (@{ event = 'action'; ok = $false; error = 'invalid_control_command' } | ConvertTo-Json -Compress)
                    }
                }
            } catch {
                Write-Output (@{ event = 'action'; action = $action; ok = $false; error = 'action_execution_failed' } | ConvertTo-Json -Compress)
            }
            if ($action -in @('close', 'quit')) {
                break
            }
        }
    }

    $finalSummary = if (-not $server.Process.HasExited) {
        try { Get-SanitizedSessionSummary -Client $client -Origin $endpoint.Origin } catch { $null }
    } else {
        $null
    }
    $closeInfo = Stop-OwnedPrivacyProcess -Server $server -Client $client -Origin $endpoint.Origin -Authority $endpoint.Authority
    $server = $null
    $client.Dispose()
    $client = $null
    $credential = $null

    $liveReport = [ordered]@{
        schema_version = 1
        kind = 'thendock.privacy_acceptance_session'
        mode = 'live_runtime'
        data_origin = 'authorized_dedicated_runtime'
        status = if ($closeInfo.ListenerReleased) { 'SESSION_COMPLETED' } else { 'FAIL' }
        real_acceptance_claimed = $false
        real_lock_screen = 'BLOCKED'
        campaign = $campaignContext
        launch = [ordered]@{
            session_transport = 'stdin_pipe'
            owned_loopback_ready = $true
            anonymous_health_status = $anonymous.StatusCode
            anonymous_error_code = $anonymous.ErrorCode
            startup_state = $startupSummary
            final_state = $finalSummary
        }
        actions = @($actionsExecuted)
        cleanup = [ordered]@{
            mode = $closeInfo.CleanupMode
            listener_released = $closeInfo.ListenerReleased
            scratch_removed = $true
        }
    }
    Write-SafeJson -ResolvedPath $resolvedOutput -Value $liveReport
    Write-Output ($liveReport | ConvertTo-Json -Compress -Depth 12)
    if (-not $closeInfo.ListenerReleased) {
        exit 3
    }
    exit 0
} catch {
    $code = $_.Exception.Data['then_dock_session_code']
    if ($null -eq $code) { $code = 'privacy_session_failed' }
    $exitCode = $_.Exception.Data['exit_code']
    if ($null -eq $exitCode) { $exitCode = 3 }
    [Console]::Error.WriteLine("error: $code")
    exit ([int]$exitCode)
} finally {
    if ($null -ne $server) {
        $originValue = if ($null -ne $endpoint) { $endpoint.Origin } else { $null }
        $authorityValue = if ($null -ne $endpoint) { $endpoint.Authority } else { $null }
        [void](Stop-OwnedPrivacyProcess -Server $server -Client $client -Origin $originValue -Authority $authorityValue)
        $server = $null
    }
    if ($null -ne $client) {
        $client.Dispose()
        $client = $null
    }
    $credential = $null
    if ($null -ne $scratch -and $null -ne $tempRoot) {
        $fullScratch = [IO.Path]::GetFullPath($scratch)
        $expectedLeaf = "then-dock-privacy-session-$token"
        if ($fullScratch.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase) -and
            [IO.Path]::GetFileName($fullScratch) -eq $expectedLeaf -and
            (Test-Path -LiteralPath $fullScratch)) {
            $item = Get-Item -LiteralPath $fullScratch -Force
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
                Remove-Item -LiteralPath $fullScratch -Recurse -Force
            }
        }
    }
}
