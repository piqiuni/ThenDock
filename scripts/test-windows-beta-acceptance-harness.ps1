#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDirectory,
    [ValidateRange(1, 30)][int]$DurationSeconds = 1,
    [ValidateRange(1, 10)][int]$SampleIntervalSeconds = 1
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')

function Assert-True {
    param([bool]$Condition, [string]$Message)
    if (-not $Condition) { throw "smoke assertion failed: $Message" }
}

function Assert-NoSensitiveText {
    param([string]$Text, [string]$Label)
    foreach ($key in @(
        'command_line', 'window_title', 'user_name', 'username',
        'host_name', 'hostname', 'executable_path', 'output_path'
    )) {
        Assert-True ($Text -notmatch ('"' + [regex]::Escape($key) + '"')) `
            "$Label contains forbidden field $key"
    }
    foreach ($value in @($env:USERNAME, $env:COMPUTERNAME, $OutputDirectory)) {
        if (-not [string]::IsNullOrWhiteSpace($value) -and $value.Length -ge 4) {
            Assert-True ($Text.IndexOf($value, [StringComparison]::OrdinalIgnoreCase) -lt 0) `
                "$Label contains a host, user, or output path value"
        }
    }
}

function Invoke-PwshFile {
    param([string]$ScriptPath, [string[]]$Arguments, [switch]$Quiet)
    $pwshPath = (Get-Process -Id $PID).Path
    if ($Quiet) {
        & $pwshPath -NoProfile -File $ScriptPath @Arguments 2>$null
    } else {
        & $pwshPath -NoProfile -File $ScriptPath @Arguments
    }
    return $LASTEXITCODE
}

$resolvedOutputDirectory = Resolve-SafeDirectoryPath -Path $OutputDirectory
$measureScript = Join-Path $PSScriptRoot 'measure-windows-beta.ps1'
$convertScript = Join-Path $PSScriptRoot 'convert-windows-beta-measurement.ps1'
$cleanScript = Join-Path $PSScriptRoot 'check-windows11-beta-acceptance.ps1'

$baselinePath = Join-Path $resolvedOutputDirectory 'baseline.json'
$collectionPath = Join-Path $resolvedOutputDirectory 'collection.json'
$datasetPath = Join-Path $resolvedOutputDirectory 'dataset.json'
$reportJsonPath = Join-Path $resolvedOutputDirectory 'report.json'
$reportMarkdownPath = Join-Path $resolvedOutputDirectory 'report.md'
$failedPath = Join-Path $resolvedOutputDirectory 'failed-measurement.json'
$rejectedDatasetPath = Join-Path $resolvedOutputDirectory 'rejected-dataset.json'
$cleanPreflightPath = Join-Path $resolvedOutputDirectory 'clean-preflight.json'
$syntheticInstallerPath = Join-Path $resolvedOutputDirectory 'synthetic-installer.bin'
$installerCheckPath = Join-Path $resolvedOutputDirectory 'installer-integrity.json'
$summaryPath = Join-Path $resolvedOutputDirectory 'smoke-summary.json'
$shortEightOutput = Join-Path $resolvedOutputDirectory 'short-eight-must-not-exist.json'
$shortEightRawPath = Join-Path $resolvedOutputDirectory 'short-eight-raw.json'
$shortEightDatasetPath = Join-Path $resolvedOutputDirectory 'short-eight-dataset.json'
$nameSelectionPath = Join-Path $resolvedOutputDirectory 'name-selection.json'

foreach ($artifact in @(
    $baselinePath, $collectionPath, $datasetPath, $reportJsonPath,
    $reportMarkdownPath, $failedPath, $rejectedDatasetPath,
    $cleanPreflightPath, $syntheticInstallerPath, $installerCheckPath, $summaryPath,
    $shortEightOutput, $shortEightRawPath, $shortEightDatasetPath, $nameSelectionPath
)) {
    if (Test-Path -LiteralPath $artifact) {
        Remove-Item -LiteralPath $artifact -Force
    }
}

$pwshPath = (Get-Process -Id $PID).Path
$childCommand = '$deadline = [DateTime]::UtcNow.AddSeconds(90); while ([DateTime]::UtcNow -lt $deadline) { ' +
    '$n = 1; for ($i = 0; $i -lt 50000; $i++) { $n = ($n * 1664525 + 1013904223) % 4294967296 } }'
$encodedCommand = [Convert]::ToBase64String(
    [Text.Encoding]::Unicode.GetBytes($childCommand)
)
$child = Start-Process -FilePath $pwshPath `
    -ArgumentList '-NoProfile', '-EncodedCommand', $encodedCommand `
    -PassThru -WindowStyle Hidden
$testPassed = $false
try {
    Start-Sleep -Milliseconds 500
    Assert-True (-not $child.HasExited) 'synthetic process did not stay alive'
    $baselineExit = Invoke-PwshFile -ScriptPath $measureScript -Arguments @(
        '-Stage', 'Baseline',
        '-ProcessId', [string]$child.Id,
        '-DurationSeconds', [string]$DurationSeconds,
        '-SampleIntervalSeconds', [string]$SampleIntervalSeconds,
        '-ScenarioName', 'synthetic_process_smoke',
        '-OutputPath', $baselinePath
    )
    Assert-True ($baselineExit -eq 0) "baseline measurement failed with exit $baselineExit"
    $collectionExit = Invoke-PwshFile -ScriptPath $measureScript -Arguments @(
        '-Stage', 'Collection',
        '-ProcessId', [string]$child.Id,
        '-DurationSeconds', [string]$DurationSeconds,
        '-SampleIntervalSeconds', [string]$SampleIntervalSeconds,
        '-ScenarioKind', 'custom',
        '-ScenarioName', 'synthetic_process_smoke_run',
        '-OutputPath', $collectionPath
    )
    Assert-True ($collectionExit -eq 0) "collection measurement failed with exit $collectionExit"
    $nameSelectionExit = Invoke-PwshFile -ScriptPath $measureScript -Arguments @(
        '-Stage', 'Baseline',
        '-ProcessName', 'pwsh',
        '-DurationSeconds', [string]$DurationSeconds,
        '-SampleIntervalSeconds', [string]$SampleIntervalSeconds,
        '-ScenarioName', 'synthetic_process_name_smoke',
        '-OutputPath', $nameSelectionPath
    )
    Assert-True ($nameSelectionExit -in @(0, 3)) `
        "name-selection measurement exit $nameSelectionExit"
    $nameSelectionText = [IO.File]::ReadAllText($nameSelectionPath, [Text.Encoding]::UTF8)
    Assert-NoSensitiveText $nameSelectionText 'process-name selection JSON'
    $nameSelection = ConvertFrom-JsonPreservingDates -Text $nameSelectionText
    Assert-True ('process_name' -in @($nameSelection.target.selector_types)) `
        'process-name selector missing'
    Assert-True ('pwsh' -in @($nameSelection.target.process_names)) `
        'process-name target not resolved'
    Assert-True ($nameSelection.target.initial_root_process_count -ge 1) `
        'process-name roots missing'
    Assert-True ($null -ne $nameSelection.target.PSObject.Properties['excluded_os_host_process_names']) `
        'process-name measurement missing console host attribution'
    Assert-True (@($nameSelection.samples).Count -ge 2) `
        'process-name measurement did not sample'
    if ($nameSelectionExit -eq 3) {
        Assert-True ($nameSelection.collection_complete -eq $false) `
            'incomplete name-selection must not claim completion'
        Assert-True (@($nameSelection.completion_issues).Count -gt 0) `
            'incomplete name-selection missing issues'
    }
    $baselineText = [IO.File]::ReadAllText($baselinePath, [Text.Encoding]::UTF8)
    $collectionText = [IO.File]::ReadAllText($collectionPath, [Text.Encoding]::UTF8)
    Assert-NoSensitiveText $baselineText 'baseline JSON'
    Assert-NoSensitiveText $collectionText 'collection JSON'
    $baselineDocument = ConvertFrom-JsonPreservingDates -Text $baselineText
    $collectionDocument = ConvertFrom-JsonPreservingDates -Text $collectionText
    foreach ($item in @(
        @{ Label = 'baseline'; Doc = $baselineDocument },
        @{ Label = 'collection'; Doc = $collectionDocument }
    )) {
        $doc = $item.Doc
        Assert-True ($doc.schema_version -eq 1) "$($item.Label) schema_version"
        Assert-True ($doc.kind -eq 'thendock.windows_beta_measurement') "$($item.Label) kind"
        Assert-True ($doc.data_origin -eq 'automated_harness') "$($item.Label) data origin"
        Assert-True ($doc.collection_complete -eq $true) "$($item.Label) collection_complete"
        Assert-True ($doc.dataset_ready -eq $true) "$($item.Label) dataset_ready"
        Assert-True ($doc.measured_span_seconds -ge $DurationSeconds) `
            "$($item.Label) did not reach requested span"
        Assert-True ($null -eq $doc.error_reason) "$($item.Label) error_reason"
        Assert-True ($null -ne $doc.target.PSObject.Properties['excluded_os_host_process_names']) `
            "$($item.Label) console host attribution names missing"
        Assert-True ($null -ne $doc.target.PSObject.Properties['excluded_os_host_process_count_start']) `
            "$($item.Label) console host attribution count missing"
        $rawSamples = @($doc.samples)
        Assert-True ($rawSamples.Count -ge 2) "$($item.Label) sample count"
        $previousTimestamp = $null
        foreach ($sample in $rawSamples) {
            $timestamp = [DateTimeOffset]::Parse(
                [string]$sample.timestamp,
                [Globalization.CultureInfo]::InvariantCulture,
                [Globalization.DateTimeStyles]::RoundtripKind
            ).UtcDateTime
            if ($null -ne $previousTimestamp) {
                Assert-True ($timestamp -gt $previousTimestamp) "$($item.Label) timestamps"
            }
            $previousTimestamp = $timestamp
            foreach ($metric in @(
                'private_working_set_mb', 'commit_mb', 'cpu_pct',
                'gpu_pct', 'disk_write_bytes_delta', 'ui_unresponsive_pct'
            )) {
                $status = [string]$sample.metric_status.$metric
                if ($status.StartsWith('unknown:')) {
                    Assert-True ($null -eq $sample.$metric) `
                        "$($item.Label) $metric unknown must stay null"
                }
            }
        }
        foreach ($metric in @(
            'private_working_set_mb', 'commit_mb', 'cpu_pct', 'gpu_pct',
            'disk_write_bytes_delta', 'ui_unresponsive_pct'
        )) {
            if ($doc.summary.availability.$metric -eq 'unknown') {
                Assert-True ($null -eq $doc.summary.metrics.$metric.mean) `
                    "$($item.Label) $metric unknown mean must stay null"
            }
        }
        Assert-True ($doc.summary.metrics.private_working_set_mb.mean -gt 0) `
            "$($item.Label) did not record private working set"
        Assert-True ($doc.summary.metrics.cpu_pct.peak -gt 0) `
            "$($item.Label) did not record synthetic process CPU"
    }
    $convertExit = Invoke-PwshFile -ScriptPath $convertScript -Arguments @(
        '-BaselinePath', $baselinePath,
        '-RunPath', $collectionPath,
        '-OutputPath', $datasetPath
    )
    Assert-True ($convertExit -eq 0) "conversion failed with exit $convertExit"
    $datasetText = [IO.File]::ReadAllText($datasetPath, [Text.Encoding]::UTF8)
    Assert-NoSensitiveText $datasetText 'dataset JSON'
    $dataset = ConvertFrom-JsonPreservingDates -Text $datasetText
    Assert-True ($dataset.schema_version -eq 1) 'dataset schema_version'
    Assert-True ($dataset.metadata.data_origin -eq 'automated_harness') 'dataset data_origin'
    Assert-True (@($dataset.baseline).Count -ge 2) 'dataset baseline samples'
    Assert-True (@($dataset.runs).Count -eq 1) 'dataset run count'
    Assert-True ($dataset.runs[0].kind -eq 'custom') 'dataset scenario kind'
    Assert-True (@($dataset.runs[0].samples).Count -ge 2) 'dataset run samples'
    Assert-True ($dataset.runs[0].name -eq 'synthetic_process_smoke_run') 'dataset run name'
    $firstSample = $dataset.baseline[0]
    foreach ($field in @(
        'timestamp', 'private_working_set_mb', 'cpu_pct',
        'commit_mb', 'disk_write_bytes'
    )) {
        Assert-True ($null -ne $firstSample.PSObject.Properties[$field]) `
            "dataset sample missing $field"
    }
    $repoRoot = Split-Path -Parent $PSScriptRoot
    Push-Location -LiteralPath $repoRoot
    try {
        $cargoOutput = & cargo run --locked -p thendock-resource `
            --bin thendock-resource-report -- `
            --input $datasetPath --preset balanced `
            --output $reportJsonPath --markdown $reportMarkdownPath 2>&1
        $reportExit = $LASTEXITCODE
    } finally {
        Pop-Location
    }
    Assert-True ($reportExit -eq 0) "report CLI failed with exit $reportExit"
    Assert-True (Test-Path -LiteralPath $reportJsonPath -PathType Leaf) 'report JSON missing'
    Assert-True (Test-Path -LiteralPath $reportMarkdownPath -PathType Leaf) 'report Markdown missing'
    $reportJsonText = [IO.File]::ReadAllText($reportJsonPath, [Text.Encoding]::UTF8)
    $reportMarkdownText = [IO.File]::ReadAllText($reportMarkdownPath, [Text.Encoding]::UTF8)
    Assert-NoSensitiveText $reportJsonText 'report JSON'
    Assert-NoSensitiveText $reportMarkdownText 'report Markdown'
    $report = ConvertFrom-JsonPreservingDates -Text $reportJsonText
    Assert-True ($report.metadata.data_origin -eq 'automated_harness') 'report data_origin'
    Assert-True ($report.scenarios[0].stats.sample_count -ge 2) 'report sample count'
    Assert-True (@($report.checks).Count -gt 0) 'report budget checks missing'
    $missingPid = 2147483000
    while (@(Get-Process -Id $missingPid -ErrorAction SilentlyContinue).Count -gt 0) {
        $missingPid--
    }
    $failedExit = Invoke-PwshFile -ScriptPath $measureScript -Arguments @(
        '-Stage', 'Collection',
        '-ProcessId', [string]$missingPid,
        '-DurationSeconds', [string]$DurationSeconds,
        '-SampleIntervalSeconds', [string]$SampleIntervalSeconds,
        '-ScenarioName', 'synthetic_missing_target',
        '-OutputPath', $failedPath
    )
    Assert-True ($failedExit -eq 3) "missing-target measurement exit $failedExit"
    $failedText = [IO.File]::ReadAllText($failedPath, [Text.Encoding]::UTF8)
    Assert-NoSensitiveText $failedText 'failed measurement JSON'
    $failedDoc = ConvertFrom-JsonPreservingDates -Text $failedText
    Assert-True ($failedDoc.status -eq 'failed') 'failed measurement status'
    Assert-True ($failedDoc.error_reason -eq 'target_not_found') 'failed measurement reason'
    Assert-True ($failedDoc.collection_complete -eq $false) 'failed collection_complete'
    Assert-True (@($failedDoc.samples).Count -eq 0) 'failed measurement samples'
    Assert-True ($null -eq $failedDoc.summary.metrics.private_working_set_mb.mean) `
        'failed measurement must not substitute zero'
    $rejectedExit = Invoke-PwshFile -ScriptPath $convertScript -Arguments @(
        '-RunPath', $failedPath,
        '-OutputPath', $rejectedDatasetPath
    ) -Quiet
    Assert-True ($rejectedExit -eq 3) "failed dataset conversion exit $rejectedExit"
    Assert-True (-not (Test-Path -LiteralPath $rejectedDatasetPath)) `
        'converter wrote output for failed measurement'
    $badPathExit = Invoke-PwshFile -ScriptPath $measureScript -Arguments @(
        '-Stage', 'Collection',
        '-ProcessId', [string]$missingPid,
        '-DurationSeconds', [string]$DurationSeconds,
        '-SampleIntervalSeconds', [string]$SampleIntervalSeconds,
        '-ScenarioName', 'synthetic_invalid_output',
        '-OutputPath', $resolvedOutputDirectory
    ) -Quiet
    Assert-True ($badPathExit -eq 2) "directory OutputPath was not rejected: $badPathExit"

    $shortEightExit = Invoke-PwshFile -ScriptPath $measureScript -Arguments @(
        '-Stage', 'Collection',
        '-ProcessId', [string]$child.Id,
        '-DurationSeconds', '1',
        '-SampleIntervalSeconds', '1',
        '-ScenarioKind', 'eight_hour_office',
        '-ScenarioName', 'synthetic_short_eight_hour',
        '-OutputPath', $shortEightOutput
    ) -Quiet
    Assert-True ($shortEightExit -eq 2) "short eight-hour request must be rejected: $shortEightExit"
    Assert-True (-not (Test-Path -LiteralPath $shortEightOutput)) `
        'short eight-hour request wrote output'

    $shortEightRaw = ConvertFrom-JsonPreservingDates -Text $collectionText
    $shortEightRaw.scenario.kind = 'eight_hour_office'
    $shortEightRaw.scenario.name = 'synthetic_short_eight_hour_conversion'
    $shortEightRaw.requested_duration_seconds = 28800
    Write-SafeJson -ResolvedPath $shortEightRawPath -Value $shortEightRaw
    $shortEightConvertExit = Invoke-PwshFile -ScriptPath $convertScript -Arguments @(
        '-RunPath', $shortEightRawPath,
        '-OutputPath', $shortEightDatasetPath
    ) -Quiet
    Assert-True ($shortEightConvertExit -eq 3) `
        "converter did not reject short eight-hour span: $shortEightConvertExit"
    Assert-True (-not (Test-Path -LiteralPath $shortEightDatasetPath)) `
        'converter wrote dataset for short eight-hour span'

    $cleanPreflightExit = Invoke-PwshFile -ScriptPath $cleanScript -Arguments @(
        '-Stage', 'Preflight',
        '-OutputPath', $cleanPreflightPath
    )
    Assert-True ($cleanPreflightExit -in @(0, 3, 4)) `
        "clean preflight returned unexpected exit $cleanPreflightExit"
    Assert-True (Test-Path -LiteralPath $cleanPreflightPath -PathType Leaf) `
        'clean preflight output missing'
    $cleanPreflightText = [IO.File]::ReadAllText($cleanPreflightPath, [Text.Encoding]::UTF8)
    Assert-NoSensitiveText $cleanPreflightText 'clean preflight JSON'
    $cleanPreflight = ConvertFrom-JsonPreservingDates -Text $cleanPreflightText
    Assert-True ($cleanPreflight.clean_windows11_acceptance_claimed -eq $false) `
        'clean preflight overclaimed clean environment'
    Assert-True ($cleanPreflight.manual_attestation_required -eq $true) `
        'clean preflight did not retain manual attestation'
    Assert-True (@($cleanPreflight.manual_steps | Where-Object {
        $_.status -ne 'unmeasured'
    }).Count -eq 0) 'clean preflight manual steps must stay unmeasured'

    [IO.File]::WriteAllBytes(
        $syntheticInstallerPath,
        [Text.Encoding]::UTF8.GetBytes('synthetic installer artifact for harness smoke only')
    )
    $syntheticHash = (Get-FileHash -LiteralPath $syntheticInstallerPath -Algorithm SHA256).Hash
    $installerExit = Invoke-PwshFile -ScriptPath $cleanScript -Arguments @(
        '-Stage', 'InstallerIntegrity',
        '-InstallerPath', $syntheticInstallerPath,
        '-ExpectedInstallerSha256', $syntheticHash,
        '-OutputPath', $installerCheckPath
    )
    Assert-True ($installerExit -eq 0) "installer integrity check exit $installerExit"
    $installerText = [IO.File]::ReadAllText($installerCheckPath, [Text.Encoding]::UTF8)
    Assert-NoSensitiveText $installerText 'installer integrity JSON'
    Assert-True ($installerText -notmatch 'synthetic-installer\.bin') `
        'installer integrity JSON leaked an input path'
    $installerCheck = ConvertFrom-JsonPreservingDates -Text $installerText
    Assert-True ($installerCheck.status -eq 'pass') 'installer integrity status'
    Assert-True (@($installerCheck.checks | Where-Object {
        $_.name -eq 'installer_execution' -and $_.status -eq 'unmeasured'
    }).Count -eq 1) 'installer execution must remain unmeasured'
    $processRunningPath = Join-Path $resolvedOutputDirectory 'process-running.json'
    $processRunningExit = Invoke-PwshFile -ScriptPath $cleanScript -Arguments @(
        '-Stage', 'ProcessRunning',
        '-ProcessName', 'pwsh',
        '-ExecutablePath', $pwshPath,
        '-OutputPath', $processRunningPath
    )
    Assert-True ($processRunningExit -eq 0) "process running check exit $processRunningExit"
    $processRunningText = [IO.File]::ReadAllText($processRunningPath, [Text.Encoding]::UTF8)
    Assert-NoSensitiveText $processRunningText 'process running JSON'
    Assert-True ($processRunningText.IndexOf($pwshPath, [StringComparison]::OrdinalIgnoreCase) -lt 0) `
        'process running JSON leaked executable path'
    $processRunning = ConvertFrom-JsonPreservingDates -Text $processRunningText
    Assert-True (@($processRunning.checks | Where-Object {
        $_.name -eq 'process_running' -and $_.status -eq 'pass'
    }).Count -eq 1) 'process running check did not pass'
    $processStoppedPath = Join-Path $resolvedOutputDirectory 'process-stopped.json'
    $absentName = 'thendock_smoke_absent_process_74291'
    $processStoppedExit = Invoke-PwshFile -ScriptPath $cleanScript -Arguments @(
        '-Stage', 'ProcessStopped',
        '-ProcessName', $absentName,
        '-OutputPath', $processStoppedPath
    )
    Assert-True ($processStoppedExit -eq 0) "process stopped check exit $processStoppedExit"
    $processStoppedText = [IO.File]::ReadAllText($processStoppedPath, [Text.Encoding]::UTF8)
    Assert-NoSensitiveText $processStoppedText 'process stopped JSON'
    $processStopped = ConvertFrom-JsonPreservingDates -Text $processStoppedText
    Assert-True (@($processStopped.checks | Where-Object {
        $_.name -eq 'process_stopped' -and $_.status -eq 'pass'
    }).Count -eq 1) 'process stopped check did not pass'
    $postUninstallPath = Join-Path $resolvedOutputDirectory 'post-uninstall.json'
    $postUninstallExit = Invoke-PwshFile -ScriptPath $cleanScript -Arguments @(
        '-Stage', 'PostUninstall',
        '-InstallDirectory', (Join-Path $resolvedOutputDirectory 'absent-install-dir'),
        '-ProcessName', $absentName,
        '-ProductDisplayName', 'ThenDock Synthetic Smoke No Such Product 74291',
        '-OutputPath', $postUninstallPath
    )
    Assert-True ($postUninstallExit -eq 0) "post-uninstall check exit $postUninstallExit"
    $postUninstallText = [IO.File]::ReadAllText($postUninstallPath, [Text.Encoding]::UTF8)
    Assert-NoSensitiveText $postUninstallText 'post-uninstall JSON'
    $postUninstall = ConvertFrom-JsonPreservingDates -Text $postUninstallText
    Assert-True (@($postUninstall.checks | Where-Object {
        $_.name -eq 'uninstaller_execution' -and $_.status -eq 'unmeasured'
    }).Count -eq 1) 'post-uninstall must keep manual execution unmeasured'
    $testPassed = $true
} finally {
    if ($null -ne $child -and -not $child.HasExited) {
        Stop-Process -Id $child.Id -Force -ErrorAction SilentlyContinue
    }
}

if (-not $testPassed) { exit 1 }
$summary = [ordered]@{
    schema_version = 1
    kind = 'thendock.windows_beta_acceptance_harness_smoke'
    data_origin = 'synthetic_process_smoke'
    passed = $true
    not_acceptance_evidence = $true
    requested_duration_seconds = $DurationSeconds
    sample_interval_seconds = $SampleIntervalSeconds
    checks = @(
        [ordered]@{ name = 'short_measurement_baseline_and_collection'; status = 'pass' }
        [ordered]@{ name = 'privacy_redaction_checks'; status = 'pass' }
        [ordered]@{ name = 'benchmark_dataset_conversion'; status = 'pass' }
        [ordered]@{ name = 'existing_report_cli'; status = 'pass' }
        [ordered]@{ name = 'unknown_and_failure_semantics'; status = 'pass' }
        [ordered]@{ name = 'eight_hour_short_run_gate'; status = 'pass' }
        [ordered]@{ name = 'output_path_validation'; status = 'pass' }
        [ordered]@{ name = 'clean_windows11_passive_checks_no_overclaim'; status = 'pass' }
    )
}
Write-SafeJson -ResolvedPath $summaryPath -Value $summary
exit 0
