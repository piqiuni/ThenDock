#Requires -Version 7.0

Set-StrictMode -Version Latest

function Stop-ThendockRuntimeSession {
    param(
        [Parameter(Mandatory)][string]$Code,
        [int]$ExitCode = 3
    )
    $exception = [InvalidOperationException]::new($Code)
    $exception.Data['then_dock_session_code'] = $Code
    $exception.Data['exit_code'] = $ExitCode
    throw $exception
}

function Test-ThendockStandardInputPipe {
    if (-not $IsWindows -or -not [Console]::IsInputRedirected) {
        return $false
    }
    if (-not ('ThenDock.RuntimeSession.PipeHandle' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

namespace ThenDock.RuntimeSession
{
    public static class PipeHandle
    {
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern IntPtr GetStdHandle(int standardHandle);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern uint GetFileType(IntPtr handle);

        public static uint StandardInputFileType()
        {
            return GetFileType(GetStdHandle(-10));
        }
    }
}
'@
    }
    # Windows FILE_TYPE_PIPE. A redirected disk file or console is not accepted.
    return [ThenDock.RuntimeSession.PipeHandle]::StandardInputFileType() -eq 3
}

function Read-ThendockSessionFromPipe {
    param([ValidateRange(256, 16384)][int]$MaximumBytes = 16384)

    if (-not (Test-ThendockStandardInputPipe)) {
        Stop-ThendockRuntimeSession 'session_stdin_pipe_required' 2
    }

    $memory = [IO.MemoryStream]::new()
    $stream = [Console]::OpenStandardInput()
    try {
        $buffer = [byte[]]::new(4096)
        $total = 0
        while (($read = $stream.Read($buffer, 0, $buffer.Length)) -gt 0) {
            $total += $read
            if ($total -gt $MaximumBytes) {
                Stop-ThendockRuntimeSession 'session_stdin_too_large' 3
            }
            $memory.Write($buffer, 0, $read)
        }
        if ($total -eq 0) {
            Stop-ThendockRuntimeSession 'session_stdin_missing' 3
        }
        try {
            $text = [Text.UTF8Encoding]::new($false, $true).GetString($memory.ToArray())
        } catch {
            Stop-ThendockRuntimeSession 'session_stdin_invalid_encoding' 3
        }
    } finally {
        $stream.Dispose()
        $memory.Dispose()
    }

    $document = $null
    try {
        $document = [Text.Json.JsonDocument]::Parse($text)
        $root = $document.RootElement
        if ($root.ValueKind -ne [Text.Json.JsonValueKind]::Object) {
            Stop-ThendockRuntimeSession 'session_stdin_invalid_json' 3
        }

        $allowed = [Collections.Generic.HashSet[string]]::new(
            [StringComparer]::Ordinal
        )
        foreach ($name in @('schema_version', 'bearer_token', 'csrf_token')) {
            [void]$allowed.Add($name)
        }
        $seen = [Collections.Generic.HashSet[string]]::new(
            [StringComparer]::Ordinal
        )
        $schemaElement = $null
        $bearerElement = $null
        $csrfElement = $null
        foreach ($property in $root.EnumerateObject()) {
            if (-not $allowed.Contains($property.Name) -or
                -not $seen.Add($property.Name)) {
                Stop-ThendockRuntimeSession 'session_stdin_invalid_shape' 3
            }
            switch -CaseSensitive ($property.Name) {
                'schema_version' { $schemaElement = $property.Value }
                'bearer_token' { $bearerElement = $property.Value }
                'csrf_token' { $csrfElement = $property.Value }
            }
        }
        if ($seen.Count -ne $allowed.Count -or
            $null -eq $schemaElement -or
            $null -eq $bearerElement -or
            $null -eq $csrfElement) {
            Stop-ThendockRuntimeSession 'session_stdin_invalid_shape' 3
        }
        $schema = 0
        if ($schemaElement.ValueKind -ne [Text.Json.JsonValueKind]::Number -or
            -not $schemaElement.TryGetInt32([ref]$schema) -or $schema -ne 1) {
            Stop-ThendockRuntimeSession 'session_stdin_schema_unsupported' 3
        }
        if ($bearerElement.ValueKind -ne [Text.Json.JsonValueKind]::String -or
            $csrfElement.ValueKind -ne [Text.Json.JsonValueKind]::String) {
            Stop-ThendockRuntimeSession 'session_stdin_invalid_shape' 3
        }
        $bearer = $bearerElement.GetString()
        $csrf = $csrfElement.GetString()
    } catch {
        if ($null -ne $_.Exception.Data['then_dock_session_code']) {
            throw
        }
        Stop-ThendockRuntimeSession 'session_stdin_invalid_json' 3
    } finally {
        if ($null -ne $document) {
            $document.Dispose()
        }
    }

    $hex = [regex]'\A[0-9a-fA-F]{64}\z'
    if ($null -eq $bearer -or $null -eq $csrf -or
        -not $hex.IsMatch($bearer) -or
        -not $hex.IsMatch($csrf)) {
        Stop-ThendockRuntimeSession 'session_stdin_weak_credential' 3
    }
    $bearer = $bearer.ToLowerInvariant()
    $csrf = $csrf.ToLowerInvariant()
    if ([StringComparer]::Ordinal.Equals($bearer, $csrf)) {
        Stop-ThendockRuntimeSession 'session_stdin_reused_credential' 3
    }
    return [pscustomobject]@{
        BearerToken = $bearer
        CsrfToken = $csrf
    }
}

function Get-ThendockLoopbackOrigin {
    param([Parameter(Mandatory)][string]$Value)
    $trimmed = $Value.Trim()
    if ($trimmed -notmatch '\Ahttp://127\.0\.0\.1:(?<port>[1-9][0-9]{0,4})\z') {
        Stop-ThendockRuntimeSession 'loopback_origin_invalid' 2
    }
    $port = [int]$Matches.port
    if ($port -lt 1 -or $port -gt 65535) {
        Stop-ThendockRuntimeSession 'loopback_origin_invalid' 2
    }
    return $trimmed
}

function Test-ThendockStrictChildPath {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Root
    )
    try {
        $rootFull = [IO.Path]::TrimEndingDirectorySeparator(
            [IO.Path]::GetFullPath($Root)
        )
        $pathFull = [IO.Path]::TrimEndingDirectorySeparator(
            [IO.Path]::GetFullPath($Path)
        )
        $relative = [IO.Path]::GetRelativePath($rootFull, $pathFull)
    } catch {
        return $false
    }
    if ([string]::IsNullOrEmpty($relative) -or
        $relative -eq '.' -or
        [IO.Path]::IsPathRooted($relative)) {
        return $false
    }
    return @($relative -split '[\\/]')[0] -ne '..'
}

function Resolve-ThendockOutputDirectoryWithoutCreation {
    param([Parameter(Mandatory)][string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path)) {
        Stop-ThendockRuntimeSession 'output_directory_invalid' 2
    }
    try {
        $directory = [IO.Path]::GetFullPath($Path)
        $probePath = Join-Path $directory '.then-dock-path-probe.json'
        $resolvedProbe = Resolve-SafeOutputPath -Path $probePath
        $resolvedDirectory = Split-Path -Parent $resolvedProbe
    } catch {
        Stop-ThendockRuntimeSession 'output_directory_invalid' 2
    }
    if ([string]::IsNullOrWhiteSpace($resolvedDirectory) -or
        -not [StringComparer]::OrdinalIgnoreCase.Equals(
            $resolvedDirectory, $directory
        )) {
        Stop-ThendockRuntimeSession 'output_directory_invalid' 2
    }
    return $resolvedDirectory
}

function Resolve-ThendockIsolatedDataDirectory {
    param([Parameter(Mandatory)][string]$Path)

    try {
        $resolved = Resolve-ThendockOutputDirectoryWithoutCreation -Path $Path
        $tempRoot = [IO.Path]::TrimEndingDirectorySeparator(
            [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
        )
    } catch {
        Stop-ThendockRuntimeSession 'isolated_data_directory_invalid' 2
    }
    if (-not (Test-ThendockStrictChildPath -Path $resolved -Root $tempRoot)) {
        Stop-ThendockRuntimeSession 'isolated_data_directory_outside_temp' 2
    }
    if (-not (Test-Path -LiteralPath $resolved -PathType Container)) {
        Stop-ThendockRuntimeSession 'isolated_data_directory_missing' 2
    }

    # Walk through the dedicated temp root inclusive. Reparse points below or
    # at that boundary could redirect reads and writes outside the fixture.
    $cursor = $resolved
    while ($true) {
        try {
            $item = Get-Item -LiteralPath $cursor -Force -ErrorAction Stop
        } catch {
            Stop-ThendockRuntimeSession 'isolated_data_directory_invalid' 2
        }
        if (-not $item.PSIsContainer -or
            ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            Stop-ThendockRuntimeSession 'isolated_data_directory_reparse_point' 2
        }
        if ([StringComparer]::OrdinalIgnoreCase.Equals($cursor, $tempRoot)) {
            break
        }
        $parent = Split-Path -Parent $cursor
        if ([string]::IsNullOrEmpty($parent) -or
            [StringComparer]::OrdinalIgnoreCase.Equals($parent, $cursor) -or
            (-not [StringComparer]::OrdinalIgnoreCase.Equals($parent, $tempRoot) -and
                -not (Test-ThendockStrictChildPath -Path $parent -Root $tempRoot))) {
            Stop-ThendockRuntimeSession 'isolated_data_directory_invalid' 2
        }
        $cursor = $parent
    }
    return $resolved
}

function Get-ThendockReadyEndpoint {
    param(
        [Parameter(Mandatory)][string]$ReadyFile,
        [Parameter(Mandatory)][int]$RootProcessId,
        [Parameter(Mandatory)][string]$ExpectedExecutable
    )

    try {
        $readyText = [IO.File]::ReadAllText($ReadyFile).Trim()
    } catch {
        Stop-ThendockRuntimeSession 'ready_file_invalid' 2
    }
    $origin = Get-ThendockLoopbackOrigin -Value $readyText
    $uri = [Uri]$origin

    try {
        $target = Get-Process -Id $RootProcessId -ErrorAction Stop
        $actualPath = [IO.Path]::GetFullPath($target.Path)
        $expectedPath = [IO.Path]::GetFullPath($ExpectedExecutable)
    } catch {
        Stop-ThendockRuntimeSession 'measurement_process_unavailable' 2
    }
    if (-not [StringComparer]::OrdinalIgnoreCase.Equals($actualPath, $expectedPath)) {
        Stop-ThendockRuntimeSession 'measurement_process_identity_invalid' 2
    }

    $listenerRows = @(& netstat.exe -ano -p tcp 2>$null)
    $ownedListener = $false
    foreach ($line in $listenerRows) {
        $fields = ([string]$line).Trim() -split '\s+'
        if ($fields.Count -ge 5 -and
            [StringComparer]::OrdinalIgnoreCase.Equals(
                $fields[1], $uri.Authority
            ) -and
            $fields[3].ToUpperInvariant() -eq 'LISTENING' -and
            $fields[-1] -eq [string]$RootProcessId) {
            $ownedListener = $true
            break
        }
    }
    if (-not $ownedListener) {
        Stop-ThendockRuntimeSession 'ready_listener_not_owned' 2
    }
    return [pscustomobject]@{
        Uri = $uri
        Origin = $origin
        Authority = $uri.Authority
    }
}

function New-ThendockRuntimeHttpClient {
    param(
        [Parameter(Mandatory)][object]$Session,
        [Parameter(Mandatory)][string]$Origin,
        [ValidateRange(1, 120)][int]$TimeoutSeconds = 10
    )
    $validatedOrigin = Get-ThendockLoopbackOrigin -Value $Origin
    $handler = [Net.Http.SocketsHttpHandler]::new()
    $handler.AllowAutoRedirect = $false
    $handler.UseCookies = $false
    $handler.MaxConnectionsPerServer = 1
    $handler.PooledConnectionLifetime = [TimeSpan]::FromMinutes(10)
    $client = [Net.Http.HttpClient]::new($handler)
    try {
        $client.Timeout = [TimeSpan]::FromSeconds($TimeoutSeconds)
        $client.DefaultRequestHeaders.Authorization =
            [Net.Http.Headers.AuthenticationHeaderValue]::new(
                'Bearer', [string]$Session.BearerToken
            )
        if (-not $client.DefaultRequestHeaders.TryAddWithoutValidation(
                'Origin', $validatedOrigin)) {
            Stop-ThendockRuntimeSession 'runtime_http_header_invalid' 3
        }
        if (-not $client.DefaultRequestHeaders.TryAddWithoutValidation(
                'x-thendock-csrf', [string]$Session.CsrfToken)) {
            Stop-ThendockRuntimeSession 'runtime_http_header_invalid' 3
        }
    } catch {
        $client.Dispose()
        throw
    }
    return $client
}

function Get-ThendockRuntimeHealth {
    param(
        [Parameter(Mandatory)][Net.Http.HttpClient]$Client,
        [Parameter(Mandatory)][string]$Origin
    )
    $validatedOrigin = Get-ThendockLoopbackOrigin -Value $Origin
    $request = [Net.Http.HttpRequestMessage]::new(
        [Net.Http.HttpMethod]::Get,
        "$validatedOrigin/healthz"
    )
    $response = $null
    try {
        try {
            $response = $Client.SendAsync($request).GetAwaiter().GetResult()
        } catch {
            Stop-ThendockRuntimeSession 'runtime_readback_transport_failed' 3
        }
        $status = [int]$response.StatusCode
        if ($status -eq 401) {
            Stop-ThendockRuntimeSession 'runtime_readback_unauthorized' 3
        }
        if ($status -eq 403) {
            Stop-ThendockRuntimeSession 'runtime_readback_forbidden' 3
        }
        if ($status -eq 503) {
            Stop-ThendockRuntimeSession 'runtime_readback_unavailable' 3
        }
        if (-not $response.IsSuccessStatusCode) {
            Stop-ThendockRuntimeSession 'runtime_readback_rejected' 3
        }
        $body = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
        try {
            $health = $body | ConvertFrom-Json -Depth 32
        } catch {
            Stop-ThendockRuntimeSession 'runtime_readback_invalid_json' 3
        }
        if ($null -eq $health -or
            $null -eq $health.PSObject.Properties['status'] -or
            [string]$health.status -ne 'ok' -or
            $null -eq $health.PSObject.Properties['runtime']) {
            Stop-ThendockRuntimeSession 'runtime_readback_invalid_shape' 3
        }
        return $health
    } finally {
        if ($null -ne $response) {
            $response.Dispose()
        }
        $request.Dispose()
    }
}

function ConvertTo-ThendockRuntimeReadback {
    param([Parameter(Mandatory)][object]$Health)

    $runtimeProperty = $Health.PSObject.Properties['runtime']
    if ($null -eq $runtimeProperty -or $null -eq $runtimeProperty.Value) {
        Stop-ThendockRuntimeSession 'runtime_readback_invalid_shape' 3
    }
    $runtime = $runtimeProperty.Value
    $statusProperty = $runtime.PSObject.Properties['status']
    $captureProperty = $runtime.PSObject.Properties['capture']
    $activityProperty = $runtime.PSObject.Properties['activity']
    if ($null -eq $statusProperty -or
        $statusProperty.Value -isnot [string] -or
        $null -eq $captureProperty -or
        $null -eq $captureProperty.Value -or
        $null -eq $activityProperty -or
        $null -eq $activityProperty.Value) {
        Stop-ThendockRuntimeSession 'runtime_readback_invalid_shape' 3
    }
    $captureLive = $captureProperty.Value.PSObject.Properties['live']
    $activityLive = $activityProperty.Value.PSObject.Properties['live']
    if ($null -eq $captureLive -or $captureLive.Value -isnot [bool] -or
        $null -eq $activityLive -or $activityLive.Value -isnot [bool]) {
        Stop-ThendockRuntimeSession 'runtime_readback_invalid_shape' 3
    }

    $configuredModules = @()
    $effectiveModules = @()
    $moduleProperty = $runtime.PSObject.Properties['module_state']
    if ($null -ne $moduleProperty -and $null -ne $moduleProperty.Value) {
        $configuredProperty =
            $moduleProperty.Value.PSObject.Properties['configured_modules']
        if ($null -ne $configuredProperty -and
            $null -ne $configuredProperty.Value) {
            $configuredModules = @(
                $configuredProperty.Value | ForEach-Object { [string]$_ }
            )
        }
        $modulesProperty = $moduleProperty.Value.PSObject.Properties['effective_modules']
        if ($null -ne $modulesProperty -and $null -ne $modulesProperty.Value) {
            $effectiveModules = @($modulesProperty.Value | ForEach-Object { [string]$_ })
        }
    }

    $buffer = $null
    $bufferStatus = 'unknown:capture_status_unavailable'
    $captureStatusProperty = $runtime.PSObject.Properties['capture_status']
    if ($null -ne $captureStatusProperty -and
        $null -ne $captureStatusProperty.Value) {
        $bufferProperty =
            $captureStatusProperty.Value.PSObject.Properties['buffered_frame_bytes']
        if ($null -ne $bufferProperty -and $null -ne $bufferProperty.Value) {
            try {
                $candidate = [uint64]$bufferProperty.Value
                $buffer = $candidate
                $bufferStatus = 'measured'
            } catch {
                $buffer = $null
                $bufferStatus = 'unknown:capture_buffer_invalid'
            }
        }
    }
    return [pscustomobject]@{
        RuntimeStatus = [string]$statusProperty.Value
        CaptureLive = [bool]$captureLive.Value
        ActivityLive = [bool]$activityLive.Value
        ConfiguredModules = @($configuredModules)
        EffectiveModules = @($effectiveModules)
        BufferedFrameBytes = $buffer
        BufferStatus = $bufferStatus
    }
}

function Invoke-ThendockSessionClose {
    param(
        [Parameter(Mandatory)][Net.Http.HttpClient]$Client,
        [Parameter(Mandatory)][string]$Origin
    )
    $validatedOrigin = Get-ThendockLoopbackOrigin -Value $Origin
    $request = [Net.Http.HttpRequestMessage]::new(
        [Net.Http.HttpMethod]::Post,
        "$validatedOrigin/api/window/close"
    )
    $response = $null
    try {
        $response = $Client.SendAsync($request).GetAwaiter().GetResult()
        if (-not $response.IsSuccessStatusCode) {
            Stop-ThendockRuntimeSession 'runtime_close_rejected' 3
        }
    } catch {
        if ($null -ne $_.Exception.Data['then_dock_session_code']) {
            throw
        }
        Stop-ThendockRuntimeSession 'runtime_close_transport_failed' 3
    } finally {
        if ($null -ne $response) {
            $response.Dispose()
        }
        $request.Dispose()
    }
}
