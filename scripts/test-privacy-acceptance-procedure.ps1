#Requires -Version 7.0
[CmdletBinding()]
param([string]$ThendockExe)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$launcherScript = Join-Path $PSScriptRoot 'start-privacy-acceptance-session.ps1'
$selfScript = Join-Path $PSScriptRoot 'test-privacy-acceptance-procedure.ps1'
$commonScript = Join-Path $PSScriptRoot 'windows-beta-common.ps1'
$sessionHelper = Join-Path $PSScriptRoot 'thendock-runtime-session.ps1'
$acceptanceDoc = Join-Path $repoRoot 'docs\PRIVACY_WINDOWS_ACCEPTANCE.md'
$pwshPath = (Get-Process -Id $PID).Path
$token = [guid]::NewGuid().ToString('N')
$tempRoot = [IO.Path]::TrimEndingDirectorySeparator(
    [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
) + [IO.Path]::DirectorySeparatorChar
$scratch = Join-Path ([IO.Path]::GetTempPath()) "then-dock-privacy-proc-test-$token"
$siblingTempDir = Join-Path ([IO.Path]::GetTempPath()) "then-dock-privacy-unrelated-$token"
$unrelatedProcess = $null
$runningProcesses = [Collections.Generic.List[Diagnostics.Process]]::new()
$allCredentials = [Collections.Generic.List[string]]::new()
$capturedTexts = [Collections.Generic.List[string]]::new()
$dummyListener = $null

function Assert-Test {
    param([bool]$Condition, [string]$Message)
    if (-not $Condition) {
        throw $Message
    }
}

function New-TestCredential {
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
    $allCredentials.Add($bearer)
    $allCredentials.Add($csrf)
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

function Start-BoundedProcess {
    param(
        [Parameter(Mandatory)][string]$FileName,
        [string[]]$Arguments = @(),
        [string]$RawArguments = '',
        [AllowEmptyString()][string]$StandardInput = '',
        [switch]$NoRedirectStdin,
        [hashtable]$Environment = @{},
        [int]$TimeoutSeconds = 45,
        [string]$WorkingDirectory = $repoRoot
    )
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $FileName
    $info.WorkingDirectory = $WorkingDirectory
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = (-not $NoRedirectStdin)
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    if (-not [string]::IsNullOrEmpty($RawArguments)) {
        foreach ($credential in $allCredentials) {
            Assert-Test (-not $RawArguments.Contains($credential, [StringComparison]::OrdinalIgnoreCase)) `
                'credential leaked into process arguments'
        }
        $info.Arguments = $RawArguments
    } else {
        foreach ($arg in $Arguments) {
            foreach ($credential in $allCredentials) {
                Assert-Test (-not $arg.Contains($credential, [StringComparison]::OrdinalIgnoreCase)) `
                    'credential leaked into process arguments'
            }
            [void]$info.ArgumentList.Add($arg)
        }
    }
    foreach ($entry in $Environment.GetEnumerator()) {
        $info.Environment[[string]$entry.Key] = [string]$entry.Value
    }
    $process = [Diagnostics.Process]::Start($info)
    $runningProcesses.Add($process)
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    try {
        if (-not $NoRedirectStdin) {
            if (-not [string]::IsNullOrEmpty($StandardInput)) {
                $process.StandardInput.Write($StandardInput)
            }
            $process.StandardInput.Close()
        }
        if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
            if (-not $process.HasExited) {
                try { $process.Kill($true) } catch {}
                [void]$process.WaitForExit(5000)
            }
            throw "bounded process timed out: $([IO.Path]::GetFileName($FileName))"
        }
        $stdout = $stdoutTask.GetAwaiter().GetResult()
        $stderr = $stderrTask.GetAwaiter().GetResult()
        $capturedTexts.Add($stdout)
        $capturedTexts.Add($stderr)
        return [pscustomobject]@{
            ExitCode = $process.ExitCode
            Stdout = $stdout
            Stderr = $stderr
        }
    } finally {
        if (-not $process.HasExited) {
            try { $process.Kill($true) } catch {}
            [void]$process.WaitForExit(5000)
        }
        $process.Dispose()
    }
}

function Invoke-RawHttp {
    param(
        [Parameter(Mandatory)][string]$Method,
        [Parameter(Mandatory)][string]$Url,
        [hashtable]$Headers = @{},
        [string]$JsonBody = ''
    )
    $handler = [Net.Http.SocketsHttpHandler]::new()
    $handler.AllowAutoRedirect = $false
    $handler.UseCookies = $false
    $client = [Net.Http.HttpClient]::new($handler)
    $request = [Net.Http.HttpRequestMessage]::new([Net.Http.HttpMethod]::new($Method), $Url)
    $response = $null
    try {
        $client.Timeout = [TimeSpan]::FromSeconds(10)
        foreach ($entry in $Headers.GetEnumerator()) {
            [void]$request.Headers.TryAddWithoutValidation([string]$entry.Key, [string]$entry.Value)
        }
        if (-not [string]::IsNullOrEmpty($JsonBody)) {
            $request.Content = [Net.Http.StringContent]::new(
                $JsonBody,
                [Text.UTF8Encoding]::new($false),
                'application/json'
            )
        }
        $response = $client.SendAsync($request).GetAwaiter().GetResult()
        $body = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
        $parsed = $null
        try { $parsed = $body | ConvertFrom-Json -Depth 16 } catch {}
        return [pscustomobject]@{
            StatusCode = [int]$response.StatusCode
            Body = $body
            Json = $parsed
        }
    } finally {
        if ($null -ne $response) { $response.Dispose() }
        $request.Dispose()
        $client.Dispose()
    }
}

function Wait-ForReadyFile {
    param(
        [Parameter(Mandatory)][Diagnostics.Process]$Process,
        [Parameter(Mandatory)][string]$ReadyFile,
        [int]$TimeoutSeconds = 20
    )
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    while (-not (Test-Path -LiteralPath $ReadyFile -PathType Leaf) -or
        (Get-Item -LiteralPath $ReadyFile).Length -eq 0) {
        if ($Process.HasExited) {
            throw 'isolated UI exited before readiness'
        }
        if ([DateTime]::UtcNow -ge $deadline) {
            throw 'isolated UI readiness timeout'
        }
        Start-Sleep -Milliseconds 100
    }
}

function Remove-VerifiedTempDir {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$ExpectedLeaf
    )
    $full = [IO.Path]::GetFullPath($Path)
    if ($full.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase) -and
        [IO.Path]::GetFileName($full) -eq $ExpectedLeaf -and
        (Test-Path -LiteralPath $full)) {
        $item = Get-Item -LiteralPath $full -Force
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
            Remove-Item -LiteralPath $full -Recurse -Force
        }
    }
}

if (-not $IsWindows) {
    throw 'privacy acceptance procedure tests require Windows'
}

[void][IO.Directory]::CreateDirectory($scratch)
[void][IO.Directory]::CreateDirectory($siblingTempDir)
try {
    # 1. PowerShell syntax check
    foreach ($scriptPath in @($launcherScript, $selfScript, $commonScript, $sessionHelper)) {
        $parseErrors = $null
        [Management.Automation.Language.Parser]::ParseFile(
            $scriptPath, [ref]$null, [ref]$parseErrors
        ) | Out-Null
        Assert-Test ($parseErrors.Count -eq 0) "syntax error in $([IO.Path]::GetFileName($scriptPath))"
    }

    # 2. AST check: no credential-like parameter names in launcher
    $launcherAst = [Management.Automation.Language.Parser]::ParseFile(
        $launcherScript, [ref]$null, [ref]$null
    )
    foreach ($parameter in $launcherAst.ParamBlock.Parameters) {
        $name = $parameter.Name.VariablePath.UserPath
        Assert-Test ($name -notmatch '(?i)(bearer|csrf|secret|password|token)') `
            "credential-like parameter found in launcher: $name"
    }

    # 3. Documentation integrity check
    $docText = [IO.File]::ReadAllText($acceptanceDoc)
    foreach ($required in @(
        'start-privacy-acceptance-session.ps1',
        'tray',
        '--session-stdin',
        '401',
        'session_required',
        'BLOCKED',
        'Win+L'
    )) {
        Assert-Test $docText.Contains($required, [StringComparison]::Ordinal) `
            "acceptance doc missing required term: $required"
    }
    $barePattern = '(?im)\bthendock(?:\.exe)?\s+(?:run|ui)\b(?!.*--session-stdin)'
    Assert-Test (-not [regex]::IsMatch($docText, $barePattern)) `
        'acceptance doc still contains a bare run/ui invocation without --session-stdin'
    Assert-Test (-not $docText.Contains('run --bind 127.0.0.1:0 --ready-file', [StringComparison]::Ordinal)) `
        'acceptance doc still contains legacy unauthenticated run command'

    # Locate or build production debug binary
    if ([string]::IsNullOrWhiteSpace($ThendockExe)) {
        $ThendockExe = Join-Path $repoRoot 'target\debug\thendock.exe'
        if (-not (Test-Path -LiteralPath $ThendockExe -PathType Leaf)) {
            if ([string]::IsNullOrWhiteSpace($env:CARGO_BUILD_JOBS)) {
                $env:CARGO_BUILD_JOBS = '2'
            }
            & cargo build --locked -p thendock-app --bin thendock
            Assert-Test ($LASTEXITCODE -eq 0) 'failed to build debug thendock.exe'
        }
    }
    $ThendockExe = [IO.Path]::GetFullPath($ThendockExe)
    Assert-Test (Test-Path -LiteralPath $ThendockExe -PathType Leaf) 'thendock.exe is missing'
    Assert-Test ([IO.Path]::GetFileName($ThendockExe) -ieq 'thendock.exe') 'expected thendock.exe'

    $unrelatedProcess = Start-Process -FilePath $pwshPath `
        -ArgumentList @('-NoProfile', '-NonInteractive', '-Command', 'Start-Sleep -Seconds 120') `
        -PassThru -WindowStyle Hidden

    $scratchBefore = @(
        Get-ChildItem -LiteralPath ([IO.Path]::GetTempPath()) -Directory -Filter 'then-dock-privacy-session-*' -ErrorAction SilentlyContinue |
            ForEach-Object { $_.Name }
    )

    # 4. Exact documented invocation check (extract from docs/PRIVACY_WINDOWS_ACCEPTANCE.md)
    $codeBlocks = [regex]::Matches($docText, '(?s)```powershell\r?\n(.*?)\r?\n```')
    $syntheticBlock = $null
    foreach ($match in $codeBlocks) {
        $candidate = $match.Groups[1].Value
        if ($candidate.Contains('start-privacy-acceptance-session.ps1', [StringComparison]::Ordinal) -and
            $candidate.Contains('-DriveSyntheticProcedure', [StringComparison]::Ordinal)) {
            $syntheticBlock = $candidate
            break
        }
    }
    Assert-Test ($null -ne $syntheticBlock) 'could not extract synthetic controlled-session command block from acceptance doc'

    $docDataDir = Join-Path $scratch 'doc-data'
    $docReportPath = Join-Path $scratch 'doc-report.json'
    [void][IO.Directory]::CreateDirectory($docDataDir)
    $ephemeralPassphrase = "synth-$token"
    $allCredentials.Add($ephemeralPassphrase)
    $substitutedCommand = $syntheticBlock.
        Replace('<EPHEMERAL-SYNTHETIC-PASSPHRASE>', $ephemeralPassphrase).
        Replace('<PATH-TO-THENDOCK-EXE>', $ThendockExe).
        Replace('<ISOLATED-TEMP-DATA-DIR>', $docDataDir).
        Replace('<SAFE-REPORT-JSON>', $docReportPath)
    Assert-Test (-not [regex]::IsMatch($substitutedCommand, '<[A-Z0-9_-]+>')) `
        'unsubstituted placeholder remained in extracted documented command'
    $stdinCommand = "$substitutedCommand`n`nif (`$LASTEXITCODE -ne 0) { exit `$LASTEXITCODE }`n"

    $docRun = Start-BoundedProcess `
        -FileName $pwshPath `
        -Arguments @('-NoProfile', '-NonInteractive', '-Command', '-') `
        -StandardInput $stdinCommand `
        -TimeoutSeconds 60 `
        -WorkingDirectory $repoRoot
    Assert-Test ($docRun.ExitCode -eq 0) `
        "exact documented invocation failed: exit=$($docRun.ExitCode) stderr=$($docRun.Stderr)"
    Assert-Test (Test-Path -LiteralPath $docReportPath -PathType Leaf) 'documented invocation did not write report JSON'
    $docReportText = [IO.File]::ReadAllText($docReportPath)
    $capturedTexts.Add($docReportText)
    $docReport = $docReportText | ConvertFrom-Json -Depth 16
    Assert-Test ($docReport.status -eq 'SYNTHETIC_PASS') 'documented invocation status != SYNTHETIC_PASS'
    Assert-Test ($docReport.data_origin -eq 'synthetic_fixture') 'documented invocation data_origin invalid'
    Assert-Test ($docReport.real_acceptance_claimed -eq $false) 'documented invocation must not claim real acceptance'
    Assert-Test ($docReport.real_lock_screen -eq 'BLOCKED') 'documented invocation must keep real_lock_screen BLOCKED'
    Assert-Test ($docReport.launch.anonymous_health_status -eq 401 -and
        $docReport.launch.anonymous_error_code -eq 'session_required') 'anonymous /healthz gate invalid'
    Assert-Test ($docReport.steps.pre_consent_resume_http_status -eq 403) 'pre-consent resume was not 403'
    Assert-Test ($docReport.steps.decline_kept_history_searchable -eq $true -and
        $docReport.steps.decline_new_evidence -eq 0) 'decline step failed'
    Assert-Test ($docReport.steps.grant_no_runtime_kept_stopped -eq $true -and
        $docReport.steps.pause_resume_toggled -eq $true) 'grant/pause/resume step failed'
    Assert-Test ($docReport.steps.disabled_module_preserved_across_restart -eq $true) 'disabled module was re-enabled'
    Assert-Test ($docReport.steps.cross_process_decline_observed -eq $true -and
        $docReport.steps.cross_process_decline_blocked_resume_http_status -eq 403) 'cross-process decline step failed'
    Assert-Test ($docReport.steps.first_close_listener_released -eq $true -and
        $docReport.steps.second_close_listener_released -eq $true) 'listener release check failed'
    Assert-Test ($docReport.steps.restart_anonymous_health_status -eq 401 -and
        $docReport.steps.restart_preserved_denied_paused -eq $true -and
        $docReport.steps.restart_history_searchable -eq $true -and
        $docReport.steps.restart_port_changed -eq $true) 'restart persistence checks failed'
    Assert-Test ($docReport.steps.cross_process_grant_observed -eq $true -and
        $docReport.steps.manual_pause_preserved_after_repeat_grant -eq $true) 'manual pause guard failed'
    Assert-Test ($docReport.steps.cli_readback_consent -eq 'granted' -and
        $docReport.steps.cli_search_observation_hits -ge 1) 'independent CLI readback failed'
    Assert-Test (-not $docReportText.Contains($docDataDir, [StringComparison]::OrdinalIgnoreCase) -and
        -not $docReportText.Contains($docReportPath, [StringComparison]::OrdinalIgnoreCase) -and
        -not $docReportText.Contains($env:USERNAME, [StringComparison]::OrdinalIgnoreCase)) `
        'report JSON leaked local paths or username'

    # 5. Negative tests
    $negEnv = @{
        THENDOCK_KEY_PROVIDER = 'passphrase'
        THENDOCK_PASSPHRASE = "neg-$token"
        THENDOCK_TEST_FAST_KDF = '1'
    }
    $allCredentials.Add($negEnv.THENDOCK_PASSPHRASE)

    # 5a. Bare run without --session-stdin
    $bareData = Join-Path $scratch 'neg-bare'
    $bareReady = Join-Path $scratch 'neg-bare-ready.txt'
    [void][IO.Directory]::CreateDirectory($bareData)
    $bareRun = Start-BoundedProcess -FileName $ThendockExe -Environment $negEnv -TimeoutSeconds 15 -Arguments @(
        '--data-dir', $bareData, 'run', '--bind', '127.0.0.1:0', '--ready-file', $bareReady, '--json'
    )
    Assert-Test ($bareRun.ExitCode -ne 0) 'bare thendock.exe run unexpectedly succeeded'
    Assert-Test (-not (Test-Path -LiteralPath $bareReady)) 'bare thendock.exe run wrote a ready file'

    # 5b. ui --session-stdin with empty, malformed, weak, reused, and unsupported schema stdin
    $badInputs = [ordered]@{
        empty = ''
        malformed = '{not-json'
        weak = '{"schema_version":1,"bearer_token":"abcd","csrf_token":"ef01"}'
        reused = (@{ schema_version = 1; bearer_token = ('a' * 64); csrf_token = ('a' * 64) } | ConvertTo-Json -Compress) + "`n"
        bad_schema = (@{ schema_version = 2; bearer_token = ('a' * 64); csrf_token = ('b' * 64) } | ConvertTo-Json -Compress) + "`n"
    }
    foreach ($entry in $badInputs.GetEnumerator()) {
        $badData = Join-Path $scratch "neg-$($entry.Key)"
        $badReady = Join-Path $scratch "neg-$($entry.Key)-ready.txt"
        [void][IO.Directory]::CreateDirectory($badData)
        $badRun = Start-BoundedProcess -FileName $ThendockExe -Environment $negEnv -TimeoutSeconds 15 -StandardInput $entry.Value -Arguments @(
            '--data-dir', $badData, 'ui', '--session-stdin', '--no-runtime', '--bind', '127.0.0.1:0', '--ready-file', $badReady, '--json'
        )
        Assert-Test ($badRun.ExitCode -ne 0) "ui --session-stdin accepted invalid input: $($entry.Key)"
        Assert-Test (-not (Test-Path -LiteralPath $badReady)) "ui --session-stdin opened listener for invalid input: $($entry.Key)"
    }

    # 5c. Disk-file redirected stdin (non-pipe) rejected by Read-ThendockSessionFromPipe
    $diskSessionCred = New-TestCredential
    $diskSessionFile = Join-Path $scratch 'session-on-disk.json'
    [IO.File]::WriteAllText($diskSessionFile, $diskSessionCred.Json, [Text.UTF8Encoding]::new($false))
    $pipeCheckScript = Join-Path $scratch 'check-pipe.ps1'
    @'
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. $env:THENDOCK_TEST_SESSION_HELPER
try {
    $null = Read-ThendockSessionFromPipe
    exit 0
} catch {
    $code = $_.Exception.Data['then_dock_session_code']
    if ($null -eq $code) { $code = 'unexpected' }
    [Console]::Error.WriteLine([string]$code)
    $exitCode = $_.Exception.Data['exit_code']
    if ($null -ne $exitCode) { exit ([int]$exitCode) }
    exit 3
}
'@ | Set-Content -LiteralPath $pipeCheckScript -Encoding UTF8
    $diskPipeRun = Start-BoundedProcess -FileName 'cmd.exe' -TimeoutSeconds 15 -NoRedirectStdin -Environment @{
        THENDOCK_TEST_SESSION_HELPER = $sessionHelper
    } -RawArguments "/d /s /c `"`"$pwshPath`" -NoProfile -NonInteractive -File `"$pipeCheckScript`" < `"$diskSessionFile`"`""
    Assert-Test ($diskPipeRun.ExitCode -eq 2 -and $diskPipeRun.Stderr.Contains('session_stdin_pipe_required', [StringComparison]::Ordinal)) `
        "disk-file stdin was not rejected as non-pipe: exit=$($diskPipeRun.ExitCode) stderr=$($diskPipeRun.Stderr)"

    # 5d. Wrong Bearer, wrong CSRF, wrong Origin against live isolated --no-runtime UI
    $authData = Join-Path $scratch 'neg-auth'
    $authReady = Join-Path $scratch 'neg-auth-ready.txt'
    [void][IO.Directory]::CreateDirectory($authData)
    $grantRun = Start-BoundedProcess -FileName $ThendockExe -Environment $negEnv -TimeoutSeconds 15 -Arguments @(
        '--data-dir', $authData, 'grant', '--bootstrap-admin', '--agent-id', 'neg-auth',
        '--permission', 'manage,search_metadata', '--json'
    )
    Assert-Test ($grantRun.ExitCode -eq 0) 'failed to seed negative auth test grant'
    $authCred = New-TestCredential
    $wrongCred = New-TestCredential
    $uiInfo = [Diagnostics.ProcessStartInfo]::new()
    $uiInfo.FileName = $ThendockExe
    $uiInfo.UseShellExecute = $false
    $uiInfo.CreateNoWindow = $true
    $uiInfo.RedirectStandardInput = $true
    $uiInfo.RedirectStandardOutput = $true
    $uiInfo.RedirectStandardError = $true
    foreach ($entry in $negEnv.GetEnumerator()) {
        $uiInfo.Environment[[string]$entry.Key] = [string]$entry.Value
    }
    foreach ($arg in @(
        '--data-dir', $authData, 'ui', '--session-stdin', '--no-runtime',
        '--agent-id', 'neg-auth', '--bind', '127.0.0.1:0', '--ready-file', $authReady, '--duration', '60', '--json'
    )) {
        [void]$uiInfo.ArgumentList.Add($arg)
    }
    $authUi = [Diagnostics.Process]::Start($uiInfo)
    $runningProcesses.Add($authUi)
    $authStdout = $authUi.StandardOutput.ReadToEndAsync()
    $authStderr = $authUi.StandardError.ReadToEndAsync()
    try {
        $authUi.StandardInput.Write($authCred.Json)
        $authUi.StandardInput.Close()
        Wait-ForReadyFile -Process $authUi -ReadyFile $authReady -TimeoutSeconds 20
        . $commonScript
        . $sessionHelper
        $authEndpoint = Get-ThendockReadyEndpoint -ReadyFile $authReady -RootProcessId $authUi.Id -ExpectedExecutable $ThendockExe
        $wrongBearer = Invoke-RawHttp -Method 'GET' -Url "$($authEndpoint.Origin)/healthz" -Headers @{
            Authorization = "Bearer $($wrongCred.BearerToken)"
            Origin = $authEndpoint.Origin
        }
        Assert-Test ($wrongBearer.StatusCode -eq 401 -and $wrongBearer.Json.error.code -eq 'session_required') 'wrong bearer not rejected with 401'

        $wrongCsrf = Invoke-RawHttp -Method 'POST' -Url "$($authEndpoint.Origin)/api/consent" -JsonBody '{"decision":"grant"}' -Headers @{
            Authorization = "Bearer $($authCred.BearerToken)"
            Origin = $authEndpoint.Origin
            'x-thendock-csrf' = $wrongCred.CsrfToken
        }
        Assert-Test ($wrongCsrf.StatusCode -eq 403 -and $wrongCsrf.Json.error.code -eq 'csrf_rejected') 'wrong CSRF not rejected with 403'

        $wrongOrigin = Invoke-RawHttp -Method 'POST' -Url "$($authEndpoint.Origin)/api/consent" -JsonBody '{"decision":"grant"}' -Headers @{
            Authorization = "Bearer $($authCred.BearerToken)"
            Origin = 'http://127.0.0.1:1'
            'x-thendock-csrf' = $authCred.CsrfToken
        }
        Assert-Test ($wrongOrigin.StatusCode -eq 403 -and $wrongOrigin.Json.error.code -eq 'origin_rejected') 'wrong Origin not rejected with 403'

        $consentUnchanged = Start-BoundedProcess -FileName $ThendockExe -Environment $negEnv -TimeoutSeconds 15 -Arguments @(
            '--data-dir', $authData, 'consent', '--json'
        )
        Assert-Test ($consentUnchanged.ExitCode -eq 0 -and ($consentUnchanged.Stdout | ConvertFrom-Json).consent -eq 'undecided') `
            'rejected auth requests mutated consent state'

        # 5e. Unrelated loopback TCP listener in fake ready file rejected
        $dummyListener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
        $dummyListener.Start()
        $dummyPort = ([Net.IPEndPoint]$dummyListener.LocalEndpoint).Port
        $fakeReady = Join-Path $scratch 'fake-ready.txt'
        [IO.File]::WriteAllText($fakeReady, "http://127.0.0.1:$dummyPort`n")
        $rejectedCode = ''
        try {
            $null = Get-ThendockReadyEndpoint -ReadyFile $fakeReady -RootProcessId $authUi.Id -ExpectedExecutable $ThendockExe
        } catch {
            $rejectedCode = [string]$_.Exception.Data['then_dock_session_code']
        }
        Assert-Test ($rejectedCode -eq 'ready_listener_not_owned') "unrelated listener was not rejected: $rejectedCode"

        $closeClient = New-ThendockRuntimeHttpClient -Session $authCred -Origin $authEndpoint.Origin
        try { Invoke-ThendockSessionClose -Client $closeClient -Origin $authEndpoint.Origin } finally { $closeClient.Dispose() }
        Assert-Test ($authUi.WaitForExit(10000)) 'auth negative test UI failed to close gracefully'
        $capturedTexts.Add($authStdout.GetAwaiter().GetResult())
        $capturedTexts.Add($authStderr.GetAwaiter().GetResult())
    } finally {
        if (-not $authUi.HasExited) {
            try { $authUi.Kill($true) } catch {}
            [void]$authUi.WaitForExit(5000)
        }
        $authUi.Dispose()
    }

    # 5f. -DriveSyntheticProcedure without -NoRuntime exits 2 with zero side effects
    $refusedData = Join-Path $scratch 'neg-refused-data'
    $refusedReport = Join-Path $scratch 'neg-refused-report.json'
    [void][IO.Directory]::CreateDirectory($refusedData)
    $refusedRun = Start-BoundedProcess -FileName $pwshPath -TimeoutSeconds 15 -Arguments @(
        '-NoProfile', '-NonInteractive', '-File', $launcherScript,
        '-ThendockExe', $ThendockExe,
        '-DataDir', $refusedData,
        '-OutputPath', $refusedReport,
        '-DriveSyntheticProcedure'
    )
    Assert-Test ($refusedRun.ExitCode -eq 2) "DriveSyntheticProcedure without NoRuntime exited $($refusedRun.ExitCode), expected 2"
    Assert-Test (-not (Test-Path -LiteralPath $refusedReport)) 'refused synthetic invocation wrote report'
    Assert-Test (@(Get-ChildItem -LiteralPath $refusedData -Force).Count -eq 0) 'refused synthetic invocation touched DataDir'

    # 5g. Live mode without -AuthorizedDedicatedEnvironment exits 4 with BLOCKED report and zero side effects
    $blockedData = Join-Path $scratch 'neg-blocked-data'
    $blockedReportPath = Join-Path $scratch 'neg-blocked-report.json'
    [void][IO.Directory]::CreateDirectory($blockedData)
    $blockedRun = Start-BoundedProcess -FileName $pwshPath -TimeoutSeconds 15 -Arguments @(
        '-NoProfile', '-NonInteractive', '-File', $launcherScript,
        '-ThendockExe', $ThendockExe,
        '-DataDir', $blockedData,
        '-OutputPath', $blockedReportPath
    )
    Assert-Test ($blockedRun.ExitCode -eq 4) "unauthorized live invocation exited $($blockedRun.ExitCode), expected 4"
    Assert-Test (Test-Path -LiteralPath $blockedReportPath -PathType Leaf) 'unauthorized live invocation did not write BLOCKED report'
    $blockedReport = [IO.File]::ReadAllText($blockedReportPath) | ConvertFrom-Json -Depth 8
    Assert-Test ($blockedReport.status -eq 'BLOCKED' -and
        $blockedReport.authorization_reason -eq 'explicit_dedicated_environment_authorization_required' -and
        $blockedReport.real_acceptance_claimed -eq $false) 'BLOCKED report fields invalid'
    Assert-Test (@(Get-ChildItem -LiteralPath $blockedData -Force).Count -eq 0) 'unauthorized live invocation touched DataDir'

    # 5h. Strict-mode live search summary parsing handles 0, 1, and 2 hits
    $searchHelperAst = $launcherAst.Find({
        param($node)
        $node -is [Management.Automation.Language.FunctionDefinitionAst] -and
            $node.Name -eq 'ConvertTo-PrivacySearchSummary'
    }, $true)
    Assert-Test ($null -ne $searchHelperAst) 'ConvertTo-PrivacySearchSummary helper missing from launcher'
    Invoke-Expression $searchHelperAst.Extent.Text
    $s0 = ConvertTo-PrivacySearchSummary -Response ([pscustomobject]@{
        StatusCode = 200
        Json = ('{"observations":[],"visual_evidence":[]}' | ConvertFrom-Json -Depth 8)
    })
    Assert-Test ($s0.ok -eq $true -and $s0.observation_count -eq 0 -and $s0.visual_evidence_count -eq 0 -and @($s0.visual_evidence_ids).Count -eq 0) `
        'search summary failed for 0 hits'
    $s1 = ConvertTo-PrivacySearchSummary -Response ([pscustomobject]@{
        StatusCode = 200
        Json = ('{"observations":[{"observation":{"id":"o1"}}],"visual_evidence":[{"evidence":{"id":"v1"}}]}' | ConvertFrom-Json -Depth 8)
    })
    Assert-Test ($s1.ok -eq $true -and $s1.observation_count -eq 1 -and $s1.visual_evidence_count -eq 1 -and @($s1.visual_evidence_ids)[0] -eq 'v1') `
        'search summary failed for 1 hit'
    $s2 = ConvertTo-PrivacySearchSummary -Response ([pscustomobject]@{
        StatusCode = 200
        Json = ('{"observations":[{"observation":{"id":"o1"}},{"observation":{"id":"o2"}}],"visual_evidence":[{"evidence":{"id":"v1"}},{"evidence":{"id":"v2"}}]}' | ConvertFrom-Json -Depth 8)
    })
    Assert-Test ($s2.ok -eq $true -and $s2.observation_count -eq 2 -and $s2.visual_evidence_count -eq 2 -and (@($s2.visual_evidence_ids) -join ',') -eq 'v1,v2') `
        'search summary failed for 2 hits'

    # 6. Cleanup safety check: unrelated sibling temp dir and process intact; no launcher scratch dir left behind
    Assert-Test (Test-Path -LiteralPath $siblingTempDir -PathType Container) 'unrelated sibling temp dir was removed'
    Assert-Test (-not $unrelatedProcess.HasExited) 'unrelated process was terminated'
    $scratchAfter = @(
        Get-ChildItem -LiteralPath ([IO.Path]::GetTempPath()) -Directory -Filter 'then-dock-privacy-session-*' -ErrorAction SilentlyContinue |
            ForEach-Object { $_.Name }
    )
    $leakedScratch = @($scratchAfter | Where-Object { $_ -notin $scratchBefore })
    Assert-Test ($leakedScratch.Count -eq 0) 'launcher left scratch directory behind'

    # 7. Token leak scan across captured outputs and all files in scratch
    foreach ($file in Get-ChildItem -LiteralPath $scratch -Recurse -File) {
        if ($file.Length -le 10MB -and $file.FullName -ne $diskSessionFile) {
            try {
                $capturedTexts.Add([Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($file.FullName)))
            } catch {}
        }
    }
    foreach ($credential in $allCredentials) {
        foreach ($text in $capturedTexts) {
            Assert-Test (-not $text.Contains($credential, [StringComparison]::OrdinalIgnoreCase)) `
                'credential material leaked into outputs, logs, ready files, or data directory'
        }
    }

    [ordered]@{
        schema_version = 1
        kind = 'thendock.privacy_acceptance_procedure_test'
        data_origin = 'synthetic_fixture'
        status = 'SYNTHETIC_PASS'
        real_acceptance_claimed = $false
        real_lock_screen = 'BLOCKED'
        syntax_valid = $true
        credential_parameters_absent = $true
        doc_integrity_valid = $true
        exact_documented_invocation_passed = $true
        negative_bare_run_rejected = $true
        negative_invalid_stdin_rejected = $true
        negative_disk_file_stdin_rejected = $true
        negative_auth_header_checks_passed = $true
        negative_unowned_listener_rejected = $true
        negative_synthetic_without_no_runtime_exit = 2
        negative_unauthorized_live_exit = 4
        unrelated_temp_and_process_intact = $true
        launcher_scratch_cleaned = $true
        credential_leak_detected = $false
    } | ConvertTo-Json -Depth 8
} finally {
    if ($null -ne $dummyListener) {
        try { $dummyListener.Stop() } catch {}
    }
    foreach ($process in $runningProcesses) {
        try {
            if (-not $process.HasExited) {
                $process.Kill($true)
                [void]$process.WaitForExit(5000)
            }
        } catch {}
    }
    if ($null -ne $unrelatedProcess) {
        try {
            if (-not $unrelatedProcess.HasExited) {
                $unrelatedProcess.Kill($true)
                [void]$unrelatedProcess.WaitForExit(5000)
            }
        } catch {}
        $unrelatedProcess.Dispose()
    }
    Remove-VerifiedTempDir -Path $siblingTempDir -ExpectedLeaf "then-dock-privacy-unrelated-$token"
    Remove-VerifiedTempDir -Path $scratch -ExpectedLeaf "then-dock-privacy-proc-test-$token"
}
