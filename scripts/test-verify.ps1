#Requires -Version 7.0
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$verifyScript = Join-Path $PSScriptRoot 'verify.ps1'
$pwshPath = (Get-Process -Id $PID).Path
$head = ([string](& git rev-parse HEAD)).Trim()
if ([string]::IsNullOrWhiteSpace($env:CARGO_BUILD_JOBS)) {
    $env:CARGO_BUILD_JOBS = '2'
}

function Assert-VerifyTest {
    param(
        [Parameter(Mandatory)][bool]$Condition,
        [Parameter(Mandatory)][string]$Message
    )
    if (-not $Condition) {
        throw "verification harness test failed: $Message"
    }
}

function Start-VerifyProcess {
    param(
        [Parameter(Mandatory)][string]$RunId,
        [Parameter(Mandatory)][string]$Mode,
        [switch]$SimulateStartupFailure,
        [string]$ManifestPath = ''
    )
    $startInfo = [Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $pwshPath
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    foreach ($argument in @(
        '-NoProfile',
        '-File', $verifyScript,
        '-RunId', $RunId,
        '-Mode', $Mode
    )) {
        $startInfo.ArgumentList.Add($argument)
    }
    if ($SimulateStartupFailure) {
        $startInfo.ArgumentList.Add('-SimulateStartupFailure')
    }
    if (-not [string]::IsNullOrWhiteSpace($ManifestPath)) {
        $startInfo.ArgumentList.Add('-ManifestPath')
        $startInfo.ArgumentList.Add($ManifestPath)
    }
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $startInfo
    Assert-VerifyTest ($process.Start()) 'verification process did not start'
    return [pscustomobject]@{
        Process = $process
        StandardOutput = $process.StandardOutput.ReadToEndAsync()
        StandardError = $process.StandardError.ReadToEndAsync()
    }
}

function Complete-VerifyProcess {
    param([Parameter(Mandatory)][object]$Run)
    if (-not $Run.Process.WaitForExit(240000)) {
        $Run.Process.Kill($true)
        throw 'verification process exceeded the bounded wait'
    }
    return [pscustomobject]@{
        ExitCode = $Run.Process.ExitCode
        Output = $Run.StandardOutput.GetAwaiter().GetResult()
        Error = $Run.StandardError.GetAwaiter().GetResult()
    }
}

function Read-JsonReport {
    param([Parameter(Mandatory)][string]$Path)
    Assert-VerifyTest (Test-Path -LiteralPath $Path -PathType Leaf) 'verification report is missing'
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -AsHashtable -Depth 32
}

function Assert-SanitizedReport {
    param([Parameter(Mandatory)][string]$Text)
    foreach ($sensitive in @(
        $repoRoot,
        $repoRoot.Replace('\', '/'),
        $env:USERNAME,
        $env:COMPUTERNAME,
        'THENDOCK_PASSPHRASE'
    )) {
        if (-not [string]::IsNullOrWhiteSpace($sensitive) -and $sensitive.Length -ge 4) {
            Assert-VerifyTest (
                $Text.IndexOf($sensitive, [StringComparison]::OrdinalIgnoreCase) -lt 0
            ) 'public verification output leaked a local value'
        }
    }
    Assert-VerifyTest ($Text -notmatch '[A-Za-z]:[\\/]') 'public verification output contains a local path'
}

function Remove-TestScratch {
    param([Parameter(Mandatory)][string]$Path)
    $full = [IO.Path]::GetFullPath($Path)
    $tempPrefix = [IO.Path]::TrimEndingDirectorySeparator(
        [IO.Path]::GetFullPath((Join-Path $repoRoot 'tmp'))
    ) + [IO.Path]::DirectorySeparatorChar
    $leaf = [IO.Path]::GetFileName($full)
    if (-not $full.StartsWith($tempPrefix, [StringComparison]::OrdinalIgnoreCase) -or
        $leaf -notmatch '^verify-selftest-[0-9a-f]{32}$') {
        throw 'verification test scratch path is unsafe'
    }
    if (Test-Path -LiteralPath $full) {
        $item = Get-Item -LiteralPath $full -Force
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw 'verification test scratch path is a reparse point'
        }
        Remove-Item -LiteralPath $full -Recurse -Force
    }
}

$normalId = [guid]::NewGuid().ToString('N')
$normalSecondId = [guid]::NewGuid().ToString('N')
$failureId = [guid]::NewGuid().ToString('N')
$missingId = [guid]::NewGuid().ToString('N')
$normalRoot = Join-Path $repoRoot "artifacts\verification\$normalId"
$normalSecondRoot = Join-Path $repoRoot "artifacts\verification\$normalSecondId"
$failureRoot = Join-Path $repoRoot "artifacts\verification\$failureId"
$missingRoot = Join-Path $repoRoot "artifacts\verification\$missingId"
$testScratch = Join-Path $repoRoot "tmp\verify-selftest-$([guid]::NewGuid().ToString('N'))"
[void][IO.Directory]::CreateDirectory($testScratch)

$testPassed = $false
try {
    $normal = Start-VerifyProcess -RunId $normalId -Mode 'Quick'
    $normalSecond = Start-VerifyProcess -RunId $normalSecondId -Mode 'Quick'
    $failure = Start-VerifyProcess -RunId $failureId -Mode 'Quick' -SimulateStartupFailure
    $normalResult = Complete-VerifyProcess $normal
    $normalSecondResult = Complete-VerifyProcess $normalSecond
    $failureResult = Complete-VerifyProcess $failure

    Assert-VerifyTest ($normalResult.ExitCode -eq 0) 'concurrent normal run did not pass'
    Assert-VerifyTest ($normalSecondResult.ExitCode -eq 0) `
        'second concurrent normal run did not pass'
    Assert-VerifyTest ($failureResult.ExitCode -ne 0) 'simulated startup failure returned success'

    $normalReport = Read-JsonReport (Join-Path $normalRoot 'report.json')
    $normalSecondReport = Read-JsonReport (Join-Path $normalSecondRoot 'report.json')
    $failureReport = Read-JsonReport (Join-Path $failureRoot 'report.json')
    $normalFeature = Read-JsonReport (Join-Path $normalRoot 'search\report.json')
    $normalSecondFeature = Read-JsonReport (Join-Path $normalSecondRoot 'search\report.json')
    $failureFeature = Read-JsonReport (Join-Path $failureRoot 'search\report.json')

    Assert-VerifyTest ($normalReport['schema_version'] -eq 1) 'suite schema version changed'
    Assert-VerifyTest ($normalReport['kind'] -eq 'thendock.verification_suite') 'suite kind changed'
    Assert-VerifyTest ($normalReport['revision'] -eq $head) 'suite revision does not match HEAD'
    Assert-VerifyTest ($normalReport['status'] -eq 'PASS') 'normal suite report is not PASS'
    Assert-VerifyTest ($normalReport['cleanup']['status'] -eq 'PASS') 'normal cleanup did not pass'
    Assert-VerifyTest ($normalReport['cleanup']['scratch_removed'] -eq $true) 'normal scratch was retained'
    Assert-VerifyTest ($normalReport['cleanup']['evidence_retained'] -eq $true) 'normal evidence was lost'
    foreach ($isolationKey in @(
        'per_run_data',
        'ephemeral_passphrase',
        'dynamic_loopback_port',
        'isolated_browser_profile',
        'no_runtime'
    )) {
        Assert-VerifyTest ($normalReport['isolation'][$isolationKey] -eq $true) `
            "normal isolation field is not true: $isolationKey"
        Assert-VerifyTest ($normalSecondReport['isolation'][$isolationKey] -eq $true) `
            "second normal isolation field is not true: $isolationKey"
    }
    Assert-VerifyTest ($normalSecondReport['status'] -eq 'PASS') `
        'second concurrent suite report is not PASS'
    Assert-VerifyTest ($normalSecondReport['cleanup']['status'] -eq 'PASS') `
        'second concurrent cleanup did not pass'
    Assert-VerifyTest ($normalSecondReport['cleanup']['scratch_removed'] -eq $true) `
        'second concurrent scratch was retained'
    Assert-VerifyTest ($normalSecondReport['cleanup']['evidence_retained'] -eq $true) `
        'second concurrent evidence was lost'
    Assert-VerifyTest ($failureReport['status'] -eq 'FAIL') 'simulated failure report is not FAIL'
    Assert-VerifyTest ($failureReport['cleanup']['status'] -eq 'PASS') 'failure cleanup did not pass'
    Assert-VerifyTest ($failureReport['cleanup']['scratch_removed'] -eq $true) 'failure scratch was retained'
    Assert-VerifyTest ($failureReport['cleanup']['evidence_retained'] -eq $true) 'failure evidence was lost'
    Assert-VerifyTest ($normalFeature['status'] -eq 'PASS') 'normal feature report is not PASS'
    Assert-VerifyTest ($normalFeature['kind'] -eq 'thendock.verification_feature') `
        'feature report kind changed'
    Assert-VerifyTest ($normalFeature['synthetic'] -eq $true) 'normal feature is not marked synthetic'
    Assert-VerifyTest (@($normalFeature['steps'] |
        Where-Object { $_.name -eq 'ui.restart' -and $_.status -eq 'PASS' -and
            $_.new_port -eq $true }).Count -eq 1) 'isolated UI restart was not retained in evidence'
    Assert-VerifyTest ($normalSecondFeature['status'] -eq 'PASS') `
        'second concurrent feature report is not PASS'
    Assert-VerifyTest ($failureFeature['status'] -eq 'FAIL') 'failure feature report is not FAIL'
    Assert-VerifyTest ($failureFeature['failure']['code'] -eq 'STARTUP_FAILED') `
        'failure was not classified as a startup failure'

    $rootRuns = @(
        @($normalRoot, $normalId),
        @($normalSecondRoot, $normalSecondId),
        @($failureRoot, $failureId)
    )
    foreach ($rootRun in $rootRuns) {
        $root = $rootRun[0]
        $suffix = $rootRun[1]
        Assert-VerifyTest (-not (Test-Path -LiteralPath (Join-Path $repoRoot "tmp\verify-$suffix-search"))) `
            'verification scratch directory remains after cleanup'
        Assert-VerifyTest (Test-Path -LiteralPath (Join-Path $root 'report.md') -PathType Leaf) `
            'markdown report was not retained'
    }
    foreach ($normalEvidenceRoot in @($normalRoot, $normalSecondRoot)) {
        foreach ($name in @('Quartz.png', 'Quartz.txt', 'MissingXYZ.png', 'MissingXYZ.txt')) {
            $path = Join-Path $normalEvidenceRoot "search\$name"
            Assert-VerifyTest ((Test-Path -LiteralPath $path -PathType Leaf) -and
                (Get-Item -LiteralPath $path).Length -gt 0) `
                'normal run did not retain all synthetic UI evidence'
        }
    }

    $publicText = @(
        $normalResult.Output,
        $normalResult.Error,
        $normalSecondResult.Output,
        $normalSecondResult.Error,
        $failureResult.Output,
        $failureResult.Error,
        (Get-Content -LiteralPath (Join-Path $normalRoot 'report.json') -Raw),
        (Get-Content -LiteralPath (Join-Path $normalRoot 'report.md') -Raw),
        (Get-Content -LiteralPath (Join-Path $normalSecondRoot 'report.json') -Raw),
        (Get-Content -LiteralPath (Join-Path $normalSecondRoot 'report.md') -Raw),
        (Get-Content -LiteralPath (Join-Path $failureRoot 'report.json') -Raw),
        (Get-Content -LiteralPath (Join-Path $failureRoot 'report.md') -Raw)
    ) -join "`n"
    Assert-SanitizedReport $publicText

    $baseManifest = Get-Content -LiteralPath (Join-Path $repoRoot 'tests\e2e\manifest.json') `
        -Raw | ConvertFrom-Json -AsHashtable -Depth 32
    $baseManifest['profiles']['ci'] = @()
    $missingManifest = Join-Path $testScratch 'manifest-missing-required.json'
    [IO.File]::WriteAllText(
        $missingManifest,
        ($baseManifest | ConvertTo-Json -Depth 16) + "`n",
        [Text.UTF8Encoding]::new($false)
    )
    $missing = Complete-VerifyProcess (
        Start-VerifyProcess -RunId $missingId -Mode 'CI' -ManifestPath $missingManifest
    )
    Assert-VerifyTest ($missing.ExitCode -ne 0) 'missing required feature returned success'
    $missingReport = Read-JsonReport (Join-Path $missingRoot 'report.json')
    Assert-VerifyTest ($missingReport['status'] -eq 'FAIL') 'missing required profile did not fail'
    Assert-VerifyTest ('search' -in @($missingReport['missing_required_features'])) `
        'missing required feature was not enumerated'
    Assert-VerifyTest ('local-date' -in @($missingReport['missing_required_features'])) `
        'missing required local-date feature was not enumerated'
    Assert-VerifyTest ($missingReport['cleanup']['status'] -eq 'PASS') `
        'missing-manifest cleanup did not pass'
    Assert-SanitizedReport ((Get-Content -LiteralPath (Join-Path $missingRoot 'report.md') -Raw))

    [ordered]@{
        schema_version = 1
        kind = 'thendock.verify_harness_test'
        status = 'PASS'
        synthetic = $true
        concurrent_normal_runs = 2
        simultaneous_startup_failure = $true
        simulated_startup_failure = 'STARTUP_FAILED'
        normal_evidence_retained = $true
        second_normal_evidence_retained = $true
        failure_evidence_retained = $true
        scratch_removed = $true
        missing_required_rejected = $true
        revision = $head
    } | ConvertTo-Json
    $testPassed = $true
} catch {
    $message = [string]$_.Exception.Message
    foreach ($sensitive in @($repoRoot, $repoRoot.Replace('\', '/'), $env:USERNAME, $env:COMPUTERNAME)) {
        if (-not [string]::IsNullOrWhiteSpace($sensitive) -and $sensitive.Length -ge 4) {
            $message = $message.Replace($sensitive, '[redacted]',
                [StringComparison]::OrdinalIgnoreCase)
        }
    }
    [ordered]@{
        schema_version = 1
        kind = 'thendock.verify_harness_test'
        status = 'FAIL'
        synthetic = $true
        failure_code = 'HARNESS_TEST_FAILED'
        message = $message
    } | ConvertTo-Json
} finally {
    Remove-TestScratch $testScratch
}
if (-not $testPassed) {
    exit 1
}
