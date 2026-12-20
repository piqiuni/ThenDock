#Requires -Version 7.0
[CmdletBinding()]
param(
    [string]$Mode = 'Quick',
    [string[]]$Feature = @(),
    [string]$RunId = '',
    [switch]$SimulateStartupFailure,
    [string]$ManifestPath = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$startedAt = [DateTimeOffset]::UtcNow.ToString('o')
if ([string]::IsNullOrWhiteSpace($RunId)) {
    $RunId = [guid]::NewGuid().ToString('N')
}
if ($RunId -notmatch '^[0-9a-fA-F]{32}$') {
    throw 'RunId must contain exactly 32 hexadecimal characters.'
}
$RunId = $RunId.ToLowerInvariant()
$proofRoot = Join-Path $repoRoot "artifacts\verification\$RunId"
$tempRoot = Join-Path $repoRoot 'tmp'
if (Test-Path -LiteralPath $proofRoot) {
    throw 'The requested verification RunId already exists.'
}
[void][IO.Directory]::CreateDirectory($proofRoot)
[void][IO.Directory]::CreateDirectory($tempRoot)

$steps = [Collections.Generic.List[object]]::new()
$missingRequired = [Collections.Generic.List[string]]::new()
$selectedFeatures = [Collections.Generic.List[string]]::new()
$featureReports = [ordered]@{}
$revision = ''
$featureNamePattern = '^[a-z0-9][a-z0-9-]*$'
$expectedPlaywrightVersion = '1.56.1'
$script:ScratchResidue = $false
$script:CanRunFeatures = $false

function Add-VerifyStep {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$Status,
        [hashtable]$Details = @{}
    )
    if ($Status -notin @('PASS', 'FAIL', 'BLOCKED', 'SKIPPED', 'NOT_IMPLEMENTED')) {
        throw 'Invalid verification step status.'
    }
    $row = [ordered]@{ name = $Name; status = $Status }
    foreach ($key in $Details.Keys | Sort-Object) {
        $row[$key] = $Details[$key]
    }
    $steps.Add($row)
}

function Add-MissingRequired {
    param([Parameter(Mandatory)][string]$Name)
    if (-not $missingRequired.Contains($Name)) {
        $missingRequired.Add($Name)
    }
}

function Get-OptionalSetting {
    param(
        [Parameter(Mandatory)][Collections.IDictionary]$Table,
        [Parameter(Mandatory)][string]$Key,
        [object]$Default = $null
    )
    if ($Table.Contains($Key)) {
        return $Table[$Key]
    }
    return $Default
}

function Get-StringList {
    param([object]$Value)
    $result = [Collections.Generic.List[string]]::new()
    foreach ($item in @($Value)) {
        if ($null -ne $item) {
            $text = [string]$item
            if (-not [string]::IsNullOrWhiteSpace($text) -and -not $result.Contains($text)) {
                $result.Add($text)
            }
        }
    }
    return @($result)
}

function Test-PinnedPlaywright {
    param(
        [Parameter(Mandatory)][string]$NodeModulesRoot,
        [Parameter(Mandatory)][string]$ExpectedVersion
    )
    $packageJson = Join-Path $NodeModulesRoot 'playwright-core\package.json'
    if (-not (Test-Path -LiteralPath $packageJson -PathType Leaf)) {
        return $false
    }
    try {
        $package = Get-Content -LiteralPath $packageJson -Raw | ConvertFrom-Json
        return $package.version -eq $ExpectedVersion
    } catch {
        return $false
    }
}

function Ensure-PinnedPlaywright {
    param(
        [Parameter(Mandatory)][string]$NpmPath,
        [Parameter(Mandatory)][string]$ToolingRoot,
        [Parameter(Mandatory)][string]$ExpectedVersion
    )
    if (Test-PinnedPlaywright -NodeModulesRoot (Join-Path $ToolingRoot 'node_modules') `
        -ExpectedVersion $ExpectedVersion) {
        return $true
    }

    $lockPath = Join-Path $tempRoot 'verify-dependencies.lock'
    $lock = $null
    $deadline = [DateTime]::UtcNow.AddMinutes(3)
    while ($null -eq $lock) {
        try {
            $lock = [IO.FileStream]::new(
                $lockPath,
                [IO.FileMode]::OpenOrCreate,
                [IO.FileAccess]::ReadWrite,
                [IO.FileShare]::None
            )
        } catch [IO.IOException] {
            if ([DateTime]::UtcNow -ge $deadline) {
                return $false
            }
            Start-Sleep -Milliseconds 200
        }
    }
    try {
        if (Test-PinnedPlaywright -NodeModulesRoot (Join-Path $ToolingRoot 'node_modules') `
            -ExpectedVersion $ExpectedVersion) {
            return $true
        }
        $npmArguments = @(
            'ci',
            '--prefix', $ToolingRoot,
            '--ignore-scripts',
            '--no-audit',
            '--no-fund'
        )
        & $NpmPath @npmArguments 2>$null | Out-Null
        if ($LASTEXITCODE -ne 0) {
            return $false
        }
        return Test-PinnedPlaywright -NodeModulesRoot (Join-Path $ToolingRoot 'node_modules') `
            -ExpectedVersion $ExpectedVersion
    } finally {
        $lock.Dispose()
    }
}

function Convert-StepDetails {
    param([Parameter(Mandatory)][Collections.IDictionary]$Step)
    $parts = [Collections.Generic.List[string]]::new()
    foreach ($key in $Step.Keys | Sort-Object) {
        if ($key -in @('name', 'status')) { continue }
        $value = $Step[$key]
        if ($value -is [bool]) {
            $text = $value.ToString().ToLowerInvariant()
        } elseif ($value -is [Collections.IEnumerable] -and $value -isnot [string]) {
            $text = (@($value) | ForEach-Object { [string]$_ }) -join ','
        } else {
            $text = [string]$value
        }
        if (-not [string]::IsNullOrWhiteSpace($text)) {
            $parts.Add("$key=$text")
        }
    }
    return ($parts -join '; ')
}

Push-Location $repoRoot
try {
    $gitCommand = Get-Command git -ErrorAction SilentlyContinue
    if ($null -eq $gitCommand) {
        Add-VerifyStep -Name 'environment' -Status 'BLOCKED' -Details @{ reason = 'git_unavailable' }
    } elseif ($null -eq (Get-Command node -ErrorAction SilentlyContinue) -or
        $null -eq (Get-Command npm -ErrorAction SilentlyContinue)) {
        Add-VerifyStep -Name 'environment' -Status 'BLOCKED' -Details @{ reason = 'node_tooling_unavailable' }
    } else {
        $nodeCommand = Get-Command node
        $npmCommand = Get-Command npm
        $revision = ([string](& $gitCommand.Source rev-parse HEAD 2>$null)).Trim()
        $nodeVersion = ([string](& $nodeCommand.Source --version 2>$null)).Trim()
        $npmVersion = ([string](& $npmCommand.Source --version 2>$null)).Trim()
        $nodeMajor = 0
        if ($nodeVersion -match '^v(\d+)\.' ) {
            $nodeMajor = [int]$Matches[1]
        }
        if ($LASTEXITCODE -ne 0 -or $revision -notmatch '^[0-9a-f]{40}$') {
            Add-VerifyStep -Name 'environment' -Status 'BLOCKED' -Details @{ reason = 'revision_unavailable' }
        } elseif ($nodeMajor -lt 22) {
            Add-VerifyStep -Name 'environment' -Status 'BLOCKED' -Details @{
                reason = 'node_version_too_old'
                node = $nodeVersion
            }
        } else {
            Add-VerifyStep -Name 'environment' -Status 'PASS' -Details @{
                pwsh = $PSVersionTable.PSVersion.ToString()
                node = $nodeVersion
                npm = $npmVersion
                revision = $revision
            }

            $manifestFile = if ([string]::IsNullOrWhiteSpace($ManifestPath)) {
                Join-Path $repoRoot 'tests\e2e\manifest.json'
            } else {
                [IO.Path]::GetFullPath($ManifestPath, $repoRoot)
            }
            if (-not (Test-Path -LiteralPath $manifestFile -PathType Leaf)) {
                Add-VerifyStep -Name 'manifest' -Status 'FAIL' -Details @{ reason = 'manifest_missing' }
            } else {
                try {
                    $manifest = Get-Content -LiteralPath $manifestFile -Raw |
                        ConvertFrom-Json -AsHashtable -Depth 32
                    if ($manifest -isnot [Collections.IDictionary] -or
                        [int](Get-OptionalSetting $manifest 'schema_version' 0) -ne 1) {
                        throw 'unsupported manifest'
                    }
                    $profiles = Get-OptionalSetting $manifest 'profiles' @{}
                    $features = Get-OptionalSetting $manifest 'features' @{}
                    if ($profiles -isnot [Collections.IDictionary] -or
                        $features -isnot [Collections.IDictionary]) {
                        throw 'manifest collections are invalid'
                    }

                    $normalizedMode = $Mode.ToLowerInvariant()
                    $requested = @()
                    if ($normalizedMode -in @('quick', 'ci')) {
                        if (-not $profiles.ContainsKey($normalizedMode)) {
                            throw 'profile is missing'
                        }
                        $requested = @(Get-StringList $profiles[$normalizedMode])
                    } elseif ($normalizedMode -eq 'feature') {
                        $requested = @(Get-StringList $Feature)
                        if ($requested.Count -eq 0) {
                            throw 'no feature selected'
                        }
                    } else {
                        throw 'unknown mode'
                    }
                    foreach ($name in $requested) {
                        if ($name -notmatch $featureNamePattern) {
                            throw 'invalid feature name'
                        }
                        if (-not $selectedFeatures.Contains($name)) {
                            $selectedFeatures.Add($name)
                        }
                    }
                    if ($SimulateStartupFailure -and $selectedFeatures.Count -ne 1) {
                        throw 'startup failure simulation requires one feature'
                    }

                    Add-VerifyStep -Name 'manifest' -Status 'PASS' -Details @{
                        schema_version = 1
                        mode = $normalizedMode
                        selected = @($selectedFeatures)
                    }

                    $required = @(Get-StringList (Get-OptionalSetting $manifest 'required_features' @()))
                    $ciFeatures = if ($profiles.ContainsKey('ci')) {
                        @(Get-StringList $profiles['ci'])
                    } else {
                        @()
                    }
                    $coverageMissing = [Collections.Generic.List[string]]::new()
                    foreach ($name in $required) {
                        if ($name -notin $ciFeatures -or
                            -not $features.ContainsKey($name) -or
                            [string]::IsNullOrWhiteSpace([string](
                                (Get-OptionalSetting $features[$name] 'runner' '')
                            ))) {
                            $coverageMissing.Add($name)
                            Add-MissingRequired $name
                        }
                    }
                    if ($coverageMissing.Count -eq 0) {
                        Add-VerifyStep -Name 'manifest.coverage' -Status 'PASS' -Details @{
                            required_features = $required.Count
                        }
                    } else {
                        Add-VerifyStep -Name 'manifest.coverage' -Status 'FAIL' -Details @{
                            required_features = $required.Count
                            missing = @($coverageMissing)
                        }
                    }

                    $toolingRoot = Join-Path $repoRoot 'tests\e2e'
                    if (-not (Test-Path -LiteralPath (Join-Path $toolingRoot 'package-lock.json') -PathType Leaf)) {
                        Add-VerifyStep -Name 'dependencies' -Status 'FAIL' -Details @{
                            reason = 'lockfile_missing'
                        }
                    } elseif (Ensure-PinnedPlaywright -NpmPath $npmCommand.Source `
                        -ToolingRoot $toolingRoot -ExpectedVersion $expectedPlaywrightVersion) {
                        Add-VerifyStep -Name 'dependencies' -Status 'PASS' -Details @{
                            package = 'playwright-core'
                            version = $expectedPlaywrightVersion
                            lockfile = $true
                            release_payload = $false
                        }
                    } else {
                        Add-VerifyStep -Name 'dependencies' -Status 'BLOCKED' -Details @{
                            reason = 'pinned_dependency_install_failed'
                        }
                    }

                    $dependenciesReady = @($steps | Where-Object { $_.name -eq 'dependencies' -and $_.status -eq 'PASS' }).Count -eq 1
                    if ($dependenciesReady) {
                        foreach ($name in $selectedFeatures) {
                            $reportRelative = "artifacts/verification/$RunId/$name/report.json"
                            $reportPath = Join-Path $proofRoot "$name\report.json"
                            if (-not $features.ContainsKey($name)) {
                                Add-MissingRequired $name
                                Add-VerifyStep -Name "feature.$name" -Status 'NOT_IMPLEMENTED' -Details @{
                                    reason = 'feature_not_in_manifest'
                                }
                                continue
                            }
                            $definition = $features[$name]
                            if ($definition -isnot [Collections.IDictionary]) {
                                Add-MissingRequired $name
                                Add-VerifyStep -Name "feature.$name" -Status 'NOT_IMPLEMENTED' -Details @{
                                    reason = 'feature_definition_invalid'
                                }
                                continue
                            }
                            $runnerRelative = [string](Get-OptionalSetting $definition 'runner' '')
                            $runnerPath = [IO.Path]::GetFullPath((Join-Path $toolingRoot $runnerRelative))
                            $toolingPrefix = [IO.Path]::TrimEndingDirectorySeparator($toolingRoot) +
                                [IO.Path]::DirectorySeparatorChar
                            if ([string]::IsNullOrWhiteSpace($runnerRelative) -or
                                -not $runnerPath.StartsWith($toolingPrefix, [StringComparison]::OrdinalIgnoreCase) -or
                                -not (Test-Path -LiteralPath $runnerPath -PathType Leaf)) {
                                Add-MissingRequired $name
                                Add-VerifyStep -Name "feature.$name" -Status 'NOT_IMPLEMENTED' -Details @{
                                    reason = 'runner_missing'
                                }
                                continue
                            }

                            $runnerArguments = @(
                                $runnerPath,
                                '--run-id', $RunId,
                                '--namespace', $name
                            )
                            if ($SimulateStartupFailure) {
                                $runnerArguments += '--simulate-startup-failure'
                            }
                            & $nodeCommand.Source @runnerArguments 2>$null | Out-Null
                            $runnerExit = $LASTEXITCODE

                            $scratchLeaf = "verify-$RunId-$name"
                            $scratchPath = Join-Path $tempRoot $scratchLeaf
                            $scratchRemoved = -not (Test-Path -LiteralPath $scratchPath)
                            if (-not $scratchRemoved) {
                                $script:ScratchResidue = $true
                            }
                            if (-not (Test-Path -LiteralPath $reportPath -PathType Leaf)) {
                                Add-VerifyStep -Name "feature.$name" -Status 'FAIL' -Details @{
                                    exit_code = $runnerExit
                                    report_retained = $false
                                    scratch_removed = $scratchRemoved
                                }
                                continue
                            }
                            try {
                                $featureReport = Get-Content -LiteralPath $reportPath -Raw |
                                    ConvertFrom-Json -AsHashtable -Depth 32
                                $featureStatus = [string]$featureReport['status']
                                if ([int](Get-OptionalSetting $featureReport 'schema_version' 0) -ne 1 -or
                                    [string](Get-OptionalSetting $featureReport 'kind' '') -ne
                                        'thendock.verification_feature' -or
                                    [string](Get-OptionalSetting $featureReport 'feature' '') -ne $name) {
                                    $featureStatus = 'FAIL'
                                }
                                if ($featureStatus -notin @(
                                    'PASS', 'FAIL', 'BLOCKED', 'SKIPPED', 'NOT_IMPLEMENTED'
                                )) {
                                    $featureStatus = 'FAIL'
                                }
                                if (($runnerExit -eq 0) -ne ($featureStatus -eq 'PASS')) {
                                    $featureStatus = 'FAIL'
                                }
                                $cleanup = Get-OptionalSetting $featureReport 'cleanup' @{}
                                $reportedScratchRemoved = [bool](
                                    Get-OptionalSetting $cleanup 'scratch_removed' $false
                                )
                                if (-not $scratchRemoved -or -not $reportedScratchRemoved) {
                                    $featureStatus = 'FAIL'
                                    $script:ScratchResidue = $true
                                }
                                $featureReports[$name] = $reportRelative
                                Add-VerifyStep -Name "feature.$name" -Status $featureStatus -Details @{
                                    exit_code = $runnerExit
                                    report = $reportRelative
                                    report_retained = $true
                                    scratch_removed = $scratchRemoved
                                    synthetic = $true
                                }
                            } catch {
                                Add-VerifyStep -Name "feature.$name" -Status 'FAIL' -Details @{
                                    exit_code = $runnerExit
                                    report_retained = $true
                                    reason = 'feature_report_invalid'
                                    scratch_removed = $scratchRemoved
                                }
                            }
                        }
                    } else {
                        foreach ($name in $selectedFeatures) {
                            Add-VerifyStep -Name "feature.$name" -Status 'BLOCKED' -Details @{
                                reason = 'dependencies_unavailable'
                            }
                        }
                    }
                } catch {
                    Add-VerifyStep -Name 'manifest' -Status 'FAIL' -Details @{
                        reason = 'manifest_invalid'
                    }
                }
            }
        }
    }
} catch {
    Add-VerifyStep -Name 'internal' -Status 'FAIL' -Details @{ reason = 'unexpected_verifier_error' }
} finally {
    Pop-Location
}

$evidenceRetained = Test-Path -LiteralPath $proofRoot -PathType Container
$cleanupPassed = -not $script:ScratchResidue -and $evidenceRetained
$cleanupReport = [ordered]@{
    status = if ($cleanupPassed) { 'PASS' } else { 'FAIL' }
    scratch_removed = -not $script:ScratchResidue
    evidence_retained = $evidenceRetained
}
Add-VerifyStep -Name 'cleanup' -Status $cleanupReport.status -Details @{
    scratch_removed = $cleanupReport.scratch_removed
    evidence_retained = $cleanupReport.evidence_retained
}

$finalStatus = 'PASS'
if (@($steps | Where-Object { $_.status -in @('FAIL', 'NOT_IMPLEMENTED') }).Count -gt 0 -or
    $missingRequired.Count -gt 0 -or -not $cleanupPassed) {
    $finalStatus = 'FAIL'
} elseif (@($steps | Where-Object { $_.status -eq 'BLOCKED' }).Count -gt 0) {
    $finalStatus = 'BLOCKED'
} elseif ($selectedFeatures.Count -eq 0 -or
    @($steps | Where-Object { $_.name -like 'feature.*' -and $_.status -eq 'PASS' }).Count -ne
    $selectedFeatures.Count) {
    $finalStatus = 'FAIL'
}

$completedAt = [DateTimeOffset]::UtcNow.ToString('o')
$report = [ordered]@{
    schema_version = 1
    kind = 'thendock.verification_suite'
    run_id = $RunId
    revision = $revision
    mode = $Mode.ToLowerInvariant()
    synthetic = $true
    isolation = [ordered]@{
        per_run_data = $true
        ephemeral_passphrase = $true
        dynamic_loopback_port = $true
        isolated_browser_profile = $true
        no_runtime = $true
    }
    started_at = $startedAt
    completed_at = $completedAt
    status = $finalStatus
    selected_features = @($selectedFeatures)
    missing_required_features = @($missingRequired)
    steps = @($steps)
    cleanup = $cleanupReport
    feature_reports = $featureReports
}

$utf8 = [Text.UTF8Encoding]::new($false)
$jsonPath = Join-Path $proofRoot 'report.json'
$markdownPath = Join-Path $proofRoot 'report.md'
[IO.File]::WriteAllText($jsonPath, (($report | ConvertTo-Json -Depth 16) + "`n"), $utf8)

$markdown = [Collections.Generic.List[string]]::new()
$markdown.Add('# ThenDock Verification Report')
$markdown.Add('')
$markdown.Add("- Run: ``$RunId``")
$markdown.Add("- Revision: ``$revision``")
$markdown.Add("- Mode: ``$($report.mode)``")
$markdown.Add("- Result: **$finalStatus**")
$markdown.Add('- Data: synthetic only')
$markdown.Add('')
$markdown.Add('| Step | Result | Evidence |')
$markdown.Add('|---|---|---|')
foreach ($step in $steps) {
    $details = (Convert-StepDetails $step).Replace('|', '\|')
    $markdown.Add("| ``$($step.name)`` | $($step.status) | $details |")
}
$markdown.Add('')
$markdown.Add("Cleanup: **$($cleanupReport.status)**; scratch removed: " +
    "$($cleanupReport.scratch_removed.ToString().ToLowerInvariant()); evidence retained: " +
    "$($cleanupReport.evidence_retained.ToString().ToLowerInvariant()).")
$markdown.Add('')
$markdown.Add('This is synthetic verification evidence, not native Windows or resource acceptance.')
[IO.File]::WriteAllText($markdownPath, (($markdown -join "`n") + "`n"), $utf8)

Write-Output $finalStatus
Write-Output "report=artifacts/verification/$RunId/report.json"
Write-Output "markdown=artifacts/verification/$RunId/report.md"
if ($finalStatus -ne 'PASS') {
    exit 1
}
