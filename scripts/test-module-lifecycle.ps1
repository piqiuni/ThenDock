#Requires -Version 7.0
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$measureScript = Join-Path $PSScriptRoot 'measure-module-lifecycle.ps1'
$pwshPath = (Get-Process -Id $PID).Path
$token = [guid]::NewGuid().ToString('N')
$scratch = Join-Path $repoRoot "tmp\module-measure-selftest-$token"
$output = Join-Path $scratch 'output'
$ready = Join-Path $scratch 'ready.txt'
$data = Join-Path $scratch 'data'
[void][IO.Directory]::CreateDirectory($scratch)

try {
    $tokens = $null
    $parseErrors = $null
    [System.Management.Automation.Language.Parser]::ParseFile(
        $measureScript,
        [ref]$tokens,
        [ref]$parseErrors
    ) | Out-Null
    if ($parseErrors.Count -ne 0) {
        throw 'measure-module-lifecycle.ps1 has a PowerShell syntax error'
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
