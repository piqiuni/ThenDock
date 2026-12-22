#Requires -Version 7.0
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$measureScript = Join-Path $PSScriptRoot 'measure-module-lifecycle.ps1'
$measureWindowsScript = Join-Path $PSScriptRoot 'measure-windows-beta.ps1'
$commonScript = Join-Path $PSScriptRoot 'windows-beta-common.ps1'
$pwshPath = (Get-Process -Id $PID).Path
$token = [guid]::NewGuid().ToString('N')
$scratch = Join-Path $repoRoot "tmp\module-measure-selftest-$token"
$output = Join-Path $scratch 'output'
$ready = Join-Path $scratch 'ready.txt'
$data = Join-Path $scratch 'data'
[void][IO.Directory]::CreateDirectory($scratch)

try {
    foreach ($scriptPath in @($measureScript, $measureWindowsScript, $commonScript)) {
        $tokens = $null
        $parseErrors = $null
        [System.Management.Automation.Language.Parser]::ParseFile(
            $scriptPath,
            [ref]$tokens,
            [ref]$parseErrors
        ) | Out-Null
        if ($parseErrors.Count -ne 0) {
            throw "$([IO.Path]::GetFileName($scriptPath)) has a PowerShell syntax error"
        }
    }
    $measureSource = [IO.File]::ReadAllText($measureScript)
    foreach ($requiredSnippet in @(
        'Set-IsolatedModuleTopology',
        'SocketsHttpHandler',
        'PooledConnectionLifetime',
        'return checks still apply zero tolerance'
    )) {
        if (-not $measureSource.Contains($requiredSnippet, [StringComparison]::Ordinal)) {
            throw "module lifecycle measurement lost required harness behavior: $requiredSnippet"
        }
    }
    if ($measureSource.Contains("Connection = 'close'", [StringComparison]::Ordinal)) {
        throw 'module lifecycle measurement still opens per-request health connections'
    }

    . $commonScript
    $syntheticProcesses = @(
        [pscustomobject]@{ Id = 10; ParentId = 1; Name = 'thendock.exe'; CreatedFileTime = 100L }
        [pscustomobject]@{ Id = 11; ParentId = 10; Name = 'conhost.exe'; CreatedFileTime = 110L }
        [pscustomobject]@{ Id = 12; ParentId = 10; Name = 'thendock.exe'; CreatedFileTime = 120L }
        [pscustomobject]@{ Id = 13; ParentId = 12; Name = 'OpenConsole.exe'; CreatedFileTime = 130L }
        [pscustomobject]@{ Id = 14; ParentId = 10; Name = 'stale.exe'; CreatedFileTime = 90L }
        [pscustomobject]@{ Id = 15; ParentId = 12; Name = 'helper.exe'; CreatedFileTime = 140L }
    )
    $attribution = Get-ProcessTreeAttribution -Processes $syntheticProcesses -RootIds @(10)
    if ((@($attribution.IncludedIds) -join ',') -ne '10,12,15') {
        throw 'product process attribution did not preserve the product child and exclude OS hosts'
    }
    if ((@($attribution.ExcludedHostIds | Sort-Object) -join ',') -ne '11,13') {
        throw 'OS console host exclusions were not recorded'
    }
    if ((@($attribution.ExcludedHostNames) -join ',') -ne 'conhost.exe,OpenConsole.exe') {
        throw 'OS console host exclusion names were not recorded'
    }
    $explicitHostRoot = Get-ProcessTreeAttribution `
        -Processes $syntheticProcesses -RootIds @(11)
    if ((@($explicitHostRoot.IncludedIds) -join ',') -ne '11') {
        throw 'explicitly selected root must remain included'
    }

    & $pwshPath -NoProfile -File $measureScript `
        -OutputDirectory $output `
        -ThendockExe $pwshPath `
        -DataDir $data `
        -ProcessId $PID `
        -ReadyFile (Join-Path $scratch 'missing-ready.txt') 2>$null
    if ($LASTEXITCODE -ne 2) {
        throw 'unauthorized measurement must exit 2'
    }
    if (Test-Path -LiteralPath $output) {
        throw 'unauthorized invocation created output'
    }

    [IO.File]::WriteAllText($ready, "http://127.0.0.1:1/`n")
    & $pwshPath -NoProfile -File $measureScript `
        -AuthorizedDedicatedEnvironment `
        -OutputDirectory $output `
        -ThendockExe $pwshPath `
        -DataDir $data `
        -ProcessId $PID `
        -ReadyFile $ready 2>$null
    if ($LASTEXITCODE -ne 2) {
        throw 'invalid target executable must exit 2'
    }
    if (Test-Path -LiteralPath $output) {
        throw 'validation failure created output'
    }

    [ordered]@{
        schema_version = 1
        kind = 'thendock.module_measurement_selftest'
        status = 'PASS'
        syntax_valid = $true
        unauthorized_exit = 2
        unauthorized_side_effects = $false
        invalid_target_exit = 2
        invalid_target_side_effects = $false
        os_host_attribution_excluded = @($attribution.ExcludedHostNames)
        os_host_attribution_preserved = @($attribution.IncludedIds)
        persistent_health_connection = $true
        isolated_module_topology = $true
    } | ConvertTo-Json
} finally {
    $full = [IO.Path]::GetFullPath($scratch)
    $expectedParent = [IO.Path]::TrimEndingDirectorySeparator(
        [IO.Path]::GetFullPath((Join-Path $repoRoot 'tmp'))
    ) + [IO.Path]::DirectorySeparatorChar
    if ($full.StartsWith($expectedParent, [StringComparison]::OrdinalIgnoreCase) -and
        [IO.Path]::GetFileName($full) -eq "module-measure-selftest-$token" -and
        (Test-Path -LiteralPath $full)) {
        $item = Get-Item -LiteralPath $full -Force
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
            Remove-Item -LiteralPath $full -Recurse -Force
        }
    }
}
