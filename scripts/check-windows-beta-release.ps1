#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$CandidateZipPath,
    [Parameter(Mandatory)][string]$CandidateVerificationPath,
    [Parameter(Mandatory)][string]$BaselinePath,
    [Parameter(Mandatory)][string[]]$RunPath,
    [Parameter(Mandatory)][string]$StorageAccountingPath,
    [Parameter(Mandatory)][string]$OutputPath,
    [string]$MarkdownPath = '',
    [switch]$AuthorizedDedicatedEnvironment,
    [switch]$SyntheticFixtureValidation
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')

$script:MinimumSeconds = 28800.0
$script:MemoryLimitMb = 200.0
$script:CpuIdleLimitPct = 0.1
$script:CpuOfficeLimitPct = 1.0
$script:GpuLimitPct = 1.0
$script:MonthlyStorageLimitBytes = 5000000000.0
$script:RequiredRunKinds = @(
    'single_screen', 'dual_screen', 'rapid_window_switch', 'eight_hour_office'
)

function Stop-Gate {
    param([string]$Code, [int]$ExitCode = 3)
    $errorRecord = [InvalidOperationException]::new($Code)
    $errorRecord.Data['gate_code'] = $Code
    $errorRecord.Data['exit_code'] = $ExitCode
    throw $errorRecord
}

function Add-GateCheck {
    param(
        [Collections.Generic.List[object]]$Checks,
        [string]$Name,
        [string]$Status,
        [AllowNull()][object]$Observed,
        [AllowNull()][object]$Expected,
        [string]$Detail = ''
    )
    $Checks.Add([ordered]@{
        name = $Name
        status = $Status
        observed = $Observed
        expected = $Expected
        detail = $Detail
    })
}

function Resolve-GateInputFile {
    param([string]$Path, [string]$Label)
    if ([string]::IsNullOrWhiteSpace($Path) -or $Path -eq '-' -or
        $Path.IndexOfAny([IO.Path]::GetInvalidPathChars()) -ge 0 -or
        $Path.IndexOfAny([char[]]'*?<>|') -ge 0) {
        Stop-Gate 'invalid_input_path' 2
    }
    $full = [IO.Path]::GetFullPath($Path)
    $root = [IO.Path]::GetPathRoot($full)
    if ([string]::IsNullOrEmpty($root) -or
        $full.TrimEnd([char[]]@('\', '/')) -eq
            $root.TrimEnd([char[]]@('\', '/'))) {
        Stop-Gate 'invalid_input_path' 2
    }
    if ($full.Substring($root.Length).Contains(':')) {
        Stop-Gate 'invalid_input_path' 2
    }
    if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
        Stop-Gate 'input_file_missing' 3
    }
    $item = Get-Item -LiteralPath $full -Force -ErrorAction Stop
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        Stop-Gate 'input_reparse_point_not_allowed' 2
    }
    return $full
}

function Read-SafeJson {
    param([string]$Path)
    try {
        return ConvertFrom-JsonPreservingDates -Text (
            [IO.File]::ReadAllText($Path, [Text.Encoding]::UTF8)
        )
    } catch {
        Stop-Gate 'input_json_invalid' 2
    }
}

function Get-PropValue {
    param([AllowNull()][object]$Object, [string]$Name)
    if ($null -eq $Object) { return $null }
    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property) { return $null }
    return $property.Value
}

function Require-Object {
    param([AllowNull()][object]$Value, [string]$Code)
    if ($null -eq $Value) { Stop-Gate $Code 3 }
    return $Value
}

function Require-String {
    param([AllowNull()][object]$Object, [string]$Name, [string]$Code)
    $value = Get-PropValue $Object $Name
    if ($null -eq $value -or [string]::IsNullOrWhiteSpace([string]$value)) {
        Stop-Gate $Code 3
    }
    return ([string]$value).Trim()
}

function Require-Number {
    param(
        [AllowNull()][object]$Value,
        [string]$Code,
        [double]$Minimum = 0.0,
        [double]$Maximum = [double]::MaxValue
    )
    if ($null -eq $Value) { Stop-Gate $Code 3 }
    $number = 0.0
    try {
        $number = [Convert]::ToDouble(
            $Value,
            [Globalization.CultureInfo]::InvariantCulture
        )
    } catch {
        Stop-Gate $Code 3
    }
    if (-not [double]::IsFinite($number) -or $number -lt $Minimum -or $number -gt $Maximum) {
        Stop-Gate $Code 3
    }
    return $number
}

function Convert-UtcTimestamp {
    param([AllowNull()][object]$Value, [string]$Code)
    if ($null -eq $Value -or [string]::IsNullOrWhiteSpace([string]$Value)) {
        Stop-Gate $Code 3
    }
    try {
        return [DateTimeOffset]::Parse(
            [string]$Value,
            [Globalization.CultureInfo]::InvariantCulture,
            [Globalization.DateTimeStyles]::RoundtripKind
        ).UtcDateTime
    } catch {
        Stop-Gate $Code 3
    }
}

function Read-CampaignContext {
    param([object]$Object, [string]$ExpectedOrigin)
    $campaign = Require-Object (Get-PropValue $Object 'campaign') 'campaign_context_missing'
    $campaignId = Require-String $campaign 'authorization_campaign_id' 'campaign_context_invalid'
    $candidateSha = Require-String $campaign 'candidate_sha256' 'campaign_context_invalid'
    $revision = Require-String $campaign 'candidate_revision' 'campaign_context_invalid'
    $deviceAlias = Require-String $campaign 'device_alias' 'campaign_context_invalid'
    $moduleSha = Require-String $campaign 'module_configuration_sha256' 'campaign_context_invalid'
    if ($candidateSha -notmatch '^[0-9a-fA-F]{64}$' -or
        $revision -notmatch '^[0-9a-fA-F]{40}$' -or
        $moduleSha -notmatch '^[0-9a-fA-F]{64}$') {
        Stop-Gate 'campaign_context_invalid' 3
    }
    try {
        $campaignId = Assert-SafeLabel -Value $campaignId -Name 'CampaignId'
        $deviceAlias = Assert-SafeLabel -Value $deviceAlias -Name 'DeviceAlias'
    } catch {
        Stop-Gate 'campaign_context_invalid' 3
    }
    return [ordered]@{
        authorization_campaign_id = $campaignId
        candidate_sha256 = $candidateSha.ToLowerInvariant()
        candidate_revision = $revision.ToLowerInvariant()
        device_alias = $deviceAlias
        module_configuration_sha256 = $moduleSha.ToLowerInvariant()
    }
}

function Assert-CampaignEqual {
    param([object]$Reference, [object]$Candidate, [string]$Code)
    foreach ($name in @(
        'authorization_campaign_id', 'candidate_sha256', 'candidate_revision',
        'device_alias', 'module_configuration_sha256'
    )) {
        if ([string]$Reference[$name] -cne [string]$Candidate[$name]) {
            Stop-Gate $Code 3
        }
    }
}

function Get-DisplayScenarioLabel {
    param([string]$Kind)
    switch ($Kind) {
        'baseline' { return 'no_collection_baseline' }
        'single_screen' { return 'single_screen' }
        'dual_screen' { return 'dual_screen' }
        'rapid_window_switch' { return 'rapid_window_switch' }
        'eight_hour_office' { return 'continuous_office_8h' }
        default { return $Kind }
    }
}

function Get-SampleStats {
    param([object[]]$Samples, [string]$Metric)
    $values = [Collections.Generic.List[double]]::new()
    foreach ($sample in $Samples) {
        $values.Add((Require-Number (Get-PropValue $sample $Metric) "sample_metric_invalid:$Metric"))
    }
    if ($values.Count -eq 0) { Stop-Gate "sample_metric_missing:$Metric" 3 }
    $mean = ($values | Measure-Object -Average).Average
    $peak = ($values | Measure-Object -Maximum).Maximum
    return [pscustomobject]@{
        Mean = [double]$mean
        Peak = [double]$peak
        First = $values[0]
        Last = $values[$values.Count - 1]
        Total = ($values | Measure-Object -Sum).Sum
        Count = $values.Count
    }
}

function Read-MeasurementDocument {
    param(
        [string]$Path,
        [string]$ExpectedStage,
        [string]$ExpectedOrigin
    )
    $doc = Read-SafeJson $Path
    if ([int](Get-PropValue $doc 'schema_version') -ne 1 -or
        [string](Get-PropValue $doc 'kind') -cne 'thendock.windows_beta_measurement' -or
        [string](Get-PropValue $doc 'data_origin') -cne $ExpectedOrigin -or
        [string](Get-PropValue $doc 'stage') -cne $ExpectedStage) {
        Stop-Gate 'measurement_identity_invalid' 3
    }
    if ((Get-PropValue $doc 'authorized_dedicated_environment') -ne $true -or
        (Get-PropValue $doc 'collection_complete') -ne $true -or
        (Get-PropValue $doc 'dataset_ready') -ne $true -or
        (Get-PropValue $doc 'timing_complete') -ne $true -or
        $null -ne (Get-PropValue $doc 'error_reason')) {
        Stop-Gate 'measurement_incomplete_or_unauthorized' 3
    }
    $status = [string](Get-PropValue $doc 'status')
    if ($status -notin @('completed', 'completed_with_unknowns')) {
        Stop-Gate 'measurement_not_completed' 3
    }
    $policy = Require-String $doc 'policy' 'measurement_policy_missing'
    if ($policy -cne 'balanced') {
        Stop-Gate 'measurement_policy_not_balanced' 3
    }
    $interval = Require-Number (Get-PropValue $doc 'sample_interval_seconds') `
        'measurement_interval_invalid' 1.0 3600.0
    if ([Math]::Abs($interval - [Math]::Round($interval)) -gt 0.000001) {
        Stop-Gate 'measurement_interval_invalid' 3
    }
    $requested = Require-Number (Get-PropValue $doc 'requested_duration_seconds') `
        'measurement_requested_duration_invalid'
    if ($requested -lt $script:MinimumSeconds) {
        Stop-Gate 'measurement_short_requested_duration' 3
    }
    $scenario = Require-Object (Get-PropValue $doc 'scenario') 'measurement_scenario_missing'
    $scenarioName = Require-String $scenario 'name' 'measurement_scenario_invalid'
    $scenarioKind = Require-String $scenario 'kind' 'measurement_scenario_invalid'
    try {
        $scenarioName = Assert-SafeLabel -Value $scenarioName -Name 'ScenarioName'
    } catch {
        Stop-Gate 'measurement_scenario_invalid' 3
    }
    if ($ExpectedStage -eq 'Baseline' -and $scenarioKind -notin @('idle', 'custom')) {
        Stop-Gate 'baseline_scenario_kind_invalid' 3
    }
    if ($ExpectedStage -eq 'Collection' -and $scenarioKind -notin $script:RequiredRunKinds) {
        Stop-Gate 'collection_scenario_kind_invalid' 3
    }
    $samples = @(Get-PropValue $doc 'samples')
    $minimumSamples = [int][Math]::Floor($script:MinimumSeconds / $interval) + 1
    if ($samples.Count -lt $minimumSamples) {
        Stop-Gate 'measurement_insufficient_samples' 3
    }
    $first = $null
    $last = $null
    $previous = $null
    $maximumGap = 0.0
    foreach ($sample in $samples) {
        $timestamp = Convert-UtcTimestamp (Get-PropValue $sample 'timestamp') `
            'measurement_timestamp_invalid'
        if ($null -ne $previous) {
            $gap = ($timestamp - $previous).TotalSeconds
            if ($gap -le 0) { Stop-Gate 'measurement_timestamps_not_increasing' 3 }
            if ($gap -gt $maximumGap) { $maximumGap = [double]$gap }
        } else {
            $first = $timestamp
        }
        $last = $timestamp
        $previous = $timestamp
        foreach ($metric in @(
            'private_working_set_mb', 'commit_mb', 'cpu_pct', 'gpu_pct',
            'disk_write_bytes_delta'
        )) {
            $maximum = if ($metric -in @('cpu_pct', 'gpu_pct')) { 100.0 } else {
                [double]::MaxValue
            }
            [void](Require-Number (Get-PropValue $sample $metric) `
                "measurement_metric_invalid:$metric" 0.0 $maximum)
            $statusMap = Require-Object (Get-PropValue $sample 'metric_status') `
                'measurement_metric_status_missing'
            if ([string](Get-PropValue $statusMap $metric) -cne 'measured') {
                Stop-Gate "measurement_metric_not_measured:$metric" 3
            }
        }
    }
    $span = ($last - $first).TotalSeconds
    if ($span -lt $script:MinimumSeconds) {
        Stop-Gate 'measurement_span_under_eight_hours' 3
    }
    $gapLimit = [Math]::Max(5.0, 1.25 * $interval + 2.0)
    if ($maximumGap -gt $gapLimit) {
        Stop-Gate 'measurement_sampling_gap_exceeded' 3
    }
    $reportedSpan = Require-Number (Get-PropValue $doc 'measured_span_seconds') `
        'measurement_span_missing'
    if ([Math]::Abs($reportedSpan - $span) -gt 0.5) {
        Stop-Gate 'measurement_span_mismatch' 3
    }
    $summary = Require-Object (Get-PropValue $doc 'summary') 'measurement_summary_missing'
    if ([int](Require-Number (Get-PropValue $summary 'sample_count') `
            'measurement_summary_invalid') -ne $samples.Count) {
        Stop-Gate 'measurement_sample_count_mismatch' 3
    }
    $environment = Require-Object (Get-PropValue $doc 'environment') `
        'measurement_environment_missing'
    $target = Require-Object (Get-PropValue $doc 'target') 'measurement_target_missing'
    $processNames = @(
        @(Get-PropValue $target 'process_names') |
            Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) } |
            ForEach-Object { Get-SafeProcessName -Value ([string]$_) -StripExe -Name 'process_names' } |
            Sort-Object -Unique
    )
    if ($processNames.Count -eq 0) { Stop-Gate 'measurement_target_empty' 3 }
    $windowsBuild = [int](Require-Number (Get-PropValue $environment 'windows_build') `
        'measurement_environment_invalid' 22000.0 99999.0)
    if ((Get-PropValue $environment 'is_windows_11') -ne $true -or
        (Get-PropValue $environment 'gpu_hardware_detected') -ne $true) {
        Stop-Gate 'measurement_environment_invalid' 3
    }
    $environmentKey = [ordered]@{
        windows_version = Require-String $environment 'windows_version' 'measurement_environment_invalid'
        windows_build = $windowsBuild
        hardware_profile = Require-String $environment 'hardware_profile' 'measurement_environment_invalid'
        memory_gb = [int](Require-Number (Get-PropValue $environment 'memory_gb') `
            'measurement_environment_invalid' 1.0 4096.0)
        gpu_profile = Require-String $environment 'gpu_profile' 'measurement_environment_invalid'
        logical_processors = [int](Require-Number (Get-PropValue $environment 'logical_processors') `
            'measurement_environment_invalid' 1.0 1024.0)
        display_config = Require-String $environment 'display_config' 'measurement_environment_invalid'
        policy = $policy
        sample_interval_seconds = [int][Math]::Round($interval)
        process_group = @($processNames)
    }
    $campaign = Read-CampaignContext $doc $ExpectedOrigin
    $ws = Get-SampleStats $samples 'private_working_set_mb'
    $commit = Get-SampleStats $samples 'commit_mb'
    $cpu = Get-SampleStats $samples 'cpu_pct'
    $gpu = Get-SampleStats $samples 'gpu_pct'
    $disk = Get-SampleStats $samples 'disk_write_bytes_delta'
    $uiValues = [Collections.Generic.List[double]]::new()
    foreach ($sample in $samples) {
        $ui = Get-PropValue $sample 'ui_unresponsive_pct'
        if ($null -ne $ui) {
            $uiValues.Add((Require-Number $ui 'measurement_ui_metric_invalid' 0.0 100.0))
        }
    }
    $uiMean = if ($uiValues.Count -eq $samples.Count) {
        [double](($uiValues | Measure-Object -Average).Average)
    } else {
        $null
    }
    return [pscustomobject]@{
        Document = $doc
        Stage = $ExpectedStage
        ScenarioName = $scenarioName
        ScenarioKind = $scenarioKind
        Samples = $samples
        SampleCount = $samples.Count
        Interval = [int][Math]::Round($interval)
        FirstTimestamp = $first
        LastTimestamp = $last
        MeasuredSeconds = $span
        MaximumGapSeconds = $maximumGap
        Campaign = $campaign
        Environment = $environmentKey
        PrivateWorkingSet = $ws
        Commit = $commit
        Cpu = $cpu
        Gpu = $gpu
        Disk = $disk
        UiUnresponsiveMeanPct = $uiMean
    }
}

function Get-EnvironmentIdentityKey {
    param([object]$Environment)
    return @(
        [string]$Environment.windows_version,
        [string]$Environment.windows_build,
        [string]$Environment.hardware_profile,
        [string]$Environment.memory_gb,
        [string]$Environment.gpu_profile,
        [string]$Environment.logical_processors,
        [string]$Environment.policy,
        [string]$Environment.sample_interval_seconds,
        (@($Environment.process_group) -join '|')
    ) -join "`n"
}

function Get-MarkdownReport {
    param([object]$Report)
    $lines = [Collections.Generic.List[string]]::new()
    $lines.Add('# ThenDock Windows Beta Release Gate')
    $lines.Add('')
    $lines.Add("- Status: **$($Report.status)**")
    $lines.Add("- Synthetic fixture validation: ``$($Report.synthetic_fixture_validation.ToString().ToLowerInvariant())``")
    $lines.Add("- Real acceptance claimed: ``$($Report.real_acceptance_claimed.ToString().ToLowerInvariant())``")
    $lines.Add("- Candidate SHA-256: ``$($Report.candidate.sha256)``")
    $lines.Add("- Candidate revision: ``$($Report.candidate.revision)``")
    $lines.Add("- Campaign: ``$($Report.campaign.authorization_campaign_id)``")
    $lines.Add("- Device alias: ``$($Report.campaign.device_alias)``")
    $lines.Add("- Module configuration SHA-256: ``$($Report.campaign.module_configuration_sha256)``")
    $lines.Add('')
    $lines.Add('## Gate Checks')
    $lines.Add('')
    $lines.Add('| Check | Result | Observed | Expected |')
    $lines.Add('|---|---|---:|---:|')
    foreach ($check in @($Report.checks)) {
        $observed = if ($null -eq $check.observed) { 'n/a' } else { [string]$check.observed }
        $expected = if ($null -eq $check.expected) { 'n/a' } else { [string]$check.expected }
        $lines.Add("| ``$($check.name)`` | $($check.status) | $observed | $expected |")
    }
    $lines.Add('')
    $lines.Add('## Scenarios')
    $lines.Add('')
    $lines.Add('| Scenario | Kind | Span (s) | Samples | Peak WS MB | Mean CPU % | Mean GPU % | Commit net MB | Disk write bytes |')
    $lines.Add('|---|---|---:|---:|---:|---:|---:|---:|---:|')
    foreach ($scenario in @($Report.scenarios)) {
        $lines.Add(
            "| $($scenario.label) | ``$($scenario.kind)`` | " +
            "$([Math]::Round([double]$scenario.measured_seconds, 3)) | $($scenario.sample_count) | " +
            "$([Math]::Round([double]$scenario.private_working_set_peak_mb, 3)) | " +
            "$([Math]::Round([double]$scenario.cpu_mean_pct, 6)) | " +
            "$([Math]::Round([double]$scenario.gpu_mean_pct, 6)) | " +
            "$([Math]::Round([double]$scenario.commit_net_change_mb, 3)) | " +
            "$([Math]::Round([double]$scenario.disk_write_bytes_total, 0)) |"
        )
    }
    $lines.Add('')
    $lines.Add('## Monthly Storage Projection')
    $lines.Add('')
    if ($null -eq $Report.storage) {
        $lines.Add('Not measured; classified storage evidence was not accepted.')
    } else {
        $lines.Add("- Basis: linear projection from the measured office span; office hours/day ``$($Report.storage.office_hours_per_day)``; workdays/month ``$($Report.storage.workdays_per_month)``.")
        $lines.Add("- Measured office span: ``$([Math]::Round([double]$Report.storage.measured_seconds, 3))`` seconds.")
        $lines.Add("- Measured bytes: images ``$($Report.storage.measured_categories.images_bytes)``; index ``$($Report.storage.measured_categories.index_bytes)``; metadata ``$($Report.storage.measured_categories.metadata_bytes)``; backup ``$($Report.storage.measured_categories.backup_bytes)``; other ``$($Report.storage.measured_categories.other_bytes)``.")
        $lines.Add("- Monthly projected bytes: images ``$($Report.storage.monthly_categories.images_bytes)``; index ``$($Report.storage.monthly_categories.index_bytes)``; metadata ``$($Report.storage.monthly_categories.metadata_bytes)``; backup ``$($Report.storage.monthly_categories.backup_bytes)``; other ``$($Report.storage.monthly_categories.other_bytes)``; total ``$($Report.storage.monthly_total_bytes)``; limit ``$($Report.storage.limit_bytes)``.")
    }
    $lines.Add('')
    $lines.Add('Synthetic fixture validation never constitutes release acceptance. Real 8-hour and clean Windows 11 evidence must be collected only on an explicitly authorized dedicated environment.')
    return (($lines -join "`n") + "`n")
}

function Write-GateReport {
    param(
        [string]$Status,
        [string[]]$ReasonCodes,
        [string]$ResolvedOutput,
        [string]$ResolvedMarkdown,
        [Collections.Generic.List[object]]$Checks,
        [object]$Candidate,
        [object]$Campaign,
        [object[]]$Scenarios,
        [object]$Storage,
        [bool]$Synthetic
    )
    $report = [ordered]@{
        schema_version = 1
        kind = 'thendock.windows_beta_release_gate'
        data_origin = if ($Synthetic) { 'synthetic_fixture' } else { 'automated_harness' }
        synthetic_fixture_validation = $Synthetic
        real_acceptance_claimed = ($Status -eq 'PASS' -and -not $Synthetic)
        status = $Status
        generated_at_utc = [DateTimeOffset]::UtcNow.ToString('o')
        reason_codes = @($ReasonCodes | Sort-Object -Unique)
        candidate = $Candidate
        campaign = $Campaign
        budgets = [ordered]@{
            minimum_scenario_seconds = $script:MinimumSeconds
            private_working_set_peak_mb = $script:MemoryLimitMb
            idle_cpu_mean_pct = $script:CpuIdleLimitPct
            office_cpu_mean_pct = $script:CpuOfficeLimitPct
            gpu_mean_pct = $script:GpuLimitPct
            monthly_storage_bytes = $script:MonthlyStorageLimitBytes
        }
        scenarios = @($Scenarios)
        storage = $Storage
        checks = @($Checks)
        limitations = @(
            'All five scenarios must use at least 28800 seconds of measured span and the same candidate, campaign device alias, module configuration hash, environment identity, policy, interval and process group.'
            'GPU utilization is a matching GPU Engine utilization-sum proxy, not dedicated VRAM.'
            'Monthly storage is extrapolated linearly from measured office growth and the supplied office-hours/workdays basis.'
            'This gate does not certify clean Windows 11 installation, uninstallation, third-party applications or user-data disposition.'
            'Synthetic fixture validation exercises the gate contract only and can never claim release acceptance.'
        )
    }
    Write-SafeJson -ResolvedPath $ResolvedOutput -Value $report
    if (-not [string]::IsNullOrWhiteSpace($ResolvedMarkdown)) {
        $parent = Split-Path -Parent $ResolvedMarkdown
        if (-not (Test-Path -LiteralPath $parent)) {
            [void][IO.Directory]::CreateDirectory($parent)
        }
        [IO.File]::WriteAllText(
            $ResolvedMarkdown,
            (Get-MarkdownReport -Report $report),
            [Text.UTF8Encoding]::new($false)
        )
    }
}

try {
    $resolvedOutput = Resolve-SafeOutputPath -Path $OutputPath
    $resolvedMarkdown = ''
    if (-not [string]::IsNullOrWhiteSpace($MarkdownPath)) {
        $resolvedMarkdown = Resolve-SafeOutputPath -Path $MarkdownPath
        if ([StringComparer]::OrdinalIgnoreCase.Equals($resolvedOutput, $resolvedMarkdown)) {
            Stop-Gate 'output_paths_must_differ' 2
        }
    }
} catch {
    [Console]::Error.WriteLine('error: OutputPath or MarkdownPath failed validation.')
    exit 2
}

if (-not $AuthorizedDedicatedEnvironment -and -not $SyntheticFixtureValidation) {
    $checks = [Collections.Generic.List[object]]::new()
    Add-GateCheck $checks 'authorized_dedicated_environment' 'blocked' $false $true `
        'Explicit authorization for a dedicated Windows environment is required.'
    $blockedCandidate = [ordered]@{ sha256 = $null; revision = $null; package_name = $null }
    $blockedCampaign = [ordered]@{
        authorization_campaign_id = $null
        candidate_sha256 = $null
        candidate_revision = $null
        device_alias = $null
        module_configuration_sha256 = $null
    }
    Write-GateReport -Status 'BLOCKED' `
        -ReasonCodes @('authorized_dedicated_environment_required') `
        -ResolvedOutput $resolvedOutput -ResolvedMarkdown $resolvedMarkdown `
        -Checks $checks -Candidate $blockedCandidate -Campaign $blockedCampaign `
        -Scenarios @() -Storage $null -Synthetic $false
    exit 4
}

$checks = [Collections.Generic.List[object]]::new()
$scenarioReports = [Collections.Generic.List[object]]::new()
$candidateInfo = [ordered]@{ sha256 = $null; revision = $null; package_name = $null }
$campaignInfo = [ordered]@{
    authorization_campaign_id = $null
    candidate_sha256 = $null
    candidate_revision = $null
    device_alias = $null
    module_configuration_sha256 = $null
}
$storageReport = $null
$synthetic = [bool]$SyntheticFixtureValidation
$expectedOrigin = if ($synthetic) { 'synthetic_fixture' } else { 'automated_harness' }

try {
    $zip = Resolve-GateInputFile -Path $CandidateZipPath -Label 'CandidateZipPath'
    $verificationPath = Resolve-GateInputFile `
        -Path $CandidateVerificationPath -Label 'CandidateVerificationPath'
    $baseline = Resolve-GateInputFile -Path $BaselinePath -Label 'BaselinePath'
    $RunPath = @(
        $RunPath |
            ForEach-Object { ([string]$_) -split ',' } |
            ForEach-Object { $_.Trim() } |
            Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    )
    if ($RunPath.Count -ne $script:RequiredRunKinds.Count) {
        Stop-Gate 'exactly_four_required_collection_scenarios_required' 3
    }
    $runFiles = @(
        foreach ($path in $RunPath) {
            Resolve-GateInputFile -Path $path -Label 'RunPath'
        }
    )
    $storagePath = Resolve-GateInputFile `
        -Path $StorageAccountingPath -Label 'StorageAccountingPath'

    $actualSha = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    $sidecarPath = $zip + '.sha256'
    if (-not (Test-Path -LiteralPath $sidecarPath -PathType Leaf)) {
        Stop-Gate 'candidate_checksum_file_missing' 3
    }
    $sidecarText = ([IO.File]::ReadAllText($sidecarPath, [Text.Encoding]::UTF8)).Trim()
    if ($sidecarText -notmatch '^([0-9A-Fa-f]{64})\s+\*?(.+)$' -or
        [IO.Path]::GetFileName($Matches[2]) -cne [IO.Path]::GetFileName($zip)) {
        Stop-Gate 'candidate_checksum_file_invalid' 3
    }
    if ($Matches[1].ToLowerInvariant() -cne $actualSha) {
        Stop-Gate 'candidate_archive_sha256_mismatch' 3
    }
    Add-GateCheck $checks 'candidate_archive_sha256' 'pass' $actualSha $actualSha `
        'Computed from the candidate archive and matched its checksum sidecar.'

    $verification = Read-SafeJson $verificationPath
    $verificationDoctor = Get-PropValue $verification 'doctor'
    if ([int](Get-PropValue $verification 'schema_version') -ne 1 -or
        [string](Get-PropValue $verification 'kind') -cne
            'thendock.windows_beta_package_verification' -or
        [string](Get-PropValue $verification 'status') -cne 'pass' -or
        [string](Get-PropValue $verification 'archive_sha256') -cne $actualSha -or
        (Get-PropValue $verification 'checksum_file_verified') -ne $true -or
        (Get-PropValue $verification 'expected_files_verified') -ne 13 -or
        (Get-PropValue $verificationDoctor 'status') -cne 'ok') {
        Stop-Gate 'candidate_package_verification_invalid' 3
    }
    $revision = Require-String $verification 'git_commit' 'candidate_revision_invalid'
    if ($revision -notmatch '^[0-9A-Fa-f]{40}$') {
        Stop-Gate 'candidate_revision_invalid' 3
    }
    $packageName = Require-String $verification 'package_name' 'candidate_package_name_invalid'
    try {
        $packageName = Assert-SafeLabel -Value $packageName -Name 'package_name' -MaxLength 128
    } catch {
        Stop-Gate 'candidate_package_name_invalid' 3
    }
    if ($synthetic -and
        [string](Get-PropValue $verification 'data_origin') -cne 'synthetic_fixture') {
        Stop-Gate 'synthetic_fixture_origin_required' 3
    }
    $candidateInfo = [ordered]@{
        sha256 = $actualSha
        revision = $revision.ToLowerInvariant()
        package_name = $packageName
    }
    Add-GateCheck $checks 'candidate_package_identity' 'pass' $packageName `
        'verified package with matching archive SHA and revision.'

    $baselineDocument = Read-MeasurementDocument `
        -Path $baseline -ExpectedStage 'Baseline' -ExpectedOrigin $expectedOrigin
    $runDocuments = @(
        foreach ($file in $runFiles) {
            Read-MeasurementDocument -Path $file -ExpectedStage 'Collection' `
                -ExpectedOrigin $expectedOrigin
        }
    )
    if ($runDocuments.Count -ne $script:RequiredRunKinds.Count) {
        Stop-Gate 'missing_collection_scenarios' 3
    }
    $runKinds = @($runDocuments | ForEach-Object { $_.ScenarioKind } | Sort-Object)
    $requiredKindsSorted = @($script:RequiredRunKinds | Sort-Object)
    if (($runKinds -join '|') -cne ($requiredKindsSorted -join '|')) {
        Stop-Gate 'required_collection_scenario_set_mismatch' 3
    }
    $scenarioNames = @($baselineDocument.ScenarioName) +
        @($runDocuments | ForEach-Object { $_.ScenarioName })
    if (@($scenarioNames | Sort-Object -Unique).Count -ne $scenarioNames.Count) {
        Stop-Gate 'duplicate_scenario_names' 3
    }
    Add-GateCheck $checks 'required_five_scenarios' 'pass' $scenarioNames.Count 5 `
        'No-collection baseline plus single-screen, dual-screen, rapid switch and continuous office.'

    $campaignInfo = $baselineDocument.Campaign
    Assert-CampaignEqual $campaignInfo $campaignInfo 'campaign_invalid'
    if ($campaignInfo.candidate_sha256 -cne $actualSha -or
        $campaignInfo.candidate_revision -cne $candidateInfo.revision) {
        Stop-Gate 'measurement_candidate_mismatch' 3
    }
    foreach ($run in $runDocuments) {
        Assert-CampaignEqual $campaignInfo $run.Campaign 'measurement_campaign_mismatch'
    }
    Add-GateCheck $checks 'candidate_and_module_binding' 'pass' `
        $campaignInfo.module_configuration_sha256 `
        $campaignInfo.module_configuration_sha256 `
        'All measurements share the candidate archive, revision, campaign and module configuration hash.'

    $referenceEnvironment = Get-EnvironmentIdentityKey $baselineDocument.Environment
    foreach ($run in $runDocuments) {
        if ((Get-EnvironmentIdentityKey $run.Environment) -cne $referenceEnvironment) {
            Stop-Gate 'measurement_device_or_configuration_mismatch' 3
        }
    }
    Add-GateCheck $checks 'same_device_policy_interval_process_group' 'pass' `
        $campaignInfo.device_alias $campaignInfo.device_alias `
        'Hardware, Windows build, policy, sample interval and process group match the baseline.'

    $allDocuments = @($baselineDocument) + @($runDocuments)
    foreach ($measurement in $allDocuments) {
        $label = Get-DisplayScenarioLabel $(if ($measurement.Stage -eq 'Baseline') {
            'baseline'
        } else {
            $measurement.ScenarioKind
        })
        $memoryPass = $measurement.PrivateWorkingSet.Peak -le $script:MemoryLimitMb
        Add-GateCheck $checks "memory_peak:$label" $(if ($memoryPass) { 'pass' } else { 'fail' }) `
            $measurement.PrivateWorkingSet.Peak $script:MemoryLimitMb `
            'Process-tree private working-set peak in MB.'
        if (-not $memoryPass) { Stop-Gate "memory_budget_exceeded:$label" 3 }

        $cpuLimit = if ($measurement.Stage -eq 'Baseline') {
            $script:CpuIdleLimitPct
        } else {
            $script:CpuOfficeLimitPct
        }
        $cpuPass = $measurement.Cpu.Mean -le $cpuLimit
        Add-GateCheck $checks "cpu_mean:$label" $(if ($cpuPass) { 'pass' } else { 'fail' }) `
            $measurement.Cpu.Mean $cpuLimit 'Normalized process-tree CPU mean in percent.'
        if (-not $cpuPass) { Stop-Gate "cpu_budget_exceeded:$label" 3 }

        $gpuPass = $measurement.Gpu.Mean -le $script:GpuLimitPct
        Add-GateCheck $checks "gpu_mean:$label" $(if ($gpuPass) { 'pass' } else { 'fail' }) `
            $measurement.Gpu.Mean $script:GpuLimitPct `
            'Matching GPU Engine utilization-sum proxy mean in percent.'
        if (-not $gpuPass) { Stop-Gate "gpu_budget_exceeded:$label" 3 }

        $scenarioReports.Add([ordered]@{
            label = $label
            kind = if ($measurement.Stage -eq 'Baseline') { 'baseline_no_collection' } else {
                $measurement.ScenarioKind
            }
            scenario_name = $measurement.ScenarioName
            stage = $measurement.Stage
            measured_seconds = [Math]::Round($measurement.MeasuredSeconds, 3)
            sample_count = $measurement.SampleCount
            sample_interval_seconds = $measurement.Interval
            display_config = $measurement.Environment.display_config
            private_working_set_mean_mb = [Math]::Round($measurement.PrivateWorkingSet.Mean, 6)
            private_working_set_peak_mb = [Math]::Round($measurement.PrivateWorkingSet.Peak, 6)
            cpu_mean_pct = [Math]::Round($measurement.Cpu.Mean, 6)
            cpu_peak_pct = [Math]::Round($measurement.Cpu.Peak, 6)
            gpu_mean_pct = [Math]::Round($measurement.Gpu.Mean, 6)
            gpu_peak_pct = [Math]::Round($measurement.Gpu.Peak, 6)
            commit_mean_mb = [Math]::Round($measurement.Commit.Mean, 6)
            commit_net_change_mb = [Math]::Round(
                $measurement.Commit.Last - $measurement.Commit.First,
                6
            )
            disk_write_bytes_total = [Math]::Round($measurement.Disk.Total, 0)
            ui_unresponsive_mean_pct = if ($null -eq $measurement.UiUnresponsiveMeanPct) {
                $null
            } else {
                [Math]::Round($measurement.UiUnresponsiveMeanPct, 6)
            }
        })
    }

    $officeRun = $runDocuments |
        Where-Object { $_.ScenarioKind -eq 'eight_hour_office' } |
        Select-Object -First 1
    if ($null -eq $officeRun) { Stop-Gate 'eight_hour_office_scenario_missing' 3 }

    $storageDoc = Read-SafeJson $storagePath
    if ([int](Get-PropValue $storageDoc 'schema_version') -ne 1 -or
        [string](Get-PropValue $storageDoc 'kind') -cne
            'thendock.windows_beta_storage_accounting' -or
        [string](Get-PropValue $storageDoc 'data_origin') -cne $expectedOrigin -or
        (Get-PropValue $storageDoc 'authorized_dedicated_environment') -ne $true) {
        Stop-Gate 'storage_accounting_identity_invalid' 3
    }
    $storageCampaign = Read-CampaignContext $storageDoc $expectedOrigin
    Assert-CampaignEqual $campaignInfo $storageCampaign 'storage_campaign_mismatch'
    $storageScenario = Require-String $storageDoc 'office_scenario_name' `
        'storage_accounting_scenario_missing'
    if ($storageScenario -cne $officeRun.ScenarioName) {
        Stop-Gate 'storage_accounting_scenario_mismatch' 3
    }
    $storageStart = Convert-UtcTimestamp (Get-PropValue $storageDoc 'measurement_start_utc') `
        'storage_accounting_window_invalid'
    $storageEnd = Convert-UtcTimestamp (Get-PropValue $storageDoc 'measurement_end_utc') `
        'storage_accounting_window_invalid'
    if ($storageStart -ne $officeRun.FirstTimestamp -or $storageEnd -ne $officeRun.LastTimestamp) {
        Stop-Gate 'storage_accounting_window_mismatch' 3
    }
    $storageSeconds = Require-Number (Get-PropValue $storageDoc 'measured_seconds') `
        'storage_accounting_span_invalid' $script:MinimumSeconds
    if ([Math]::Abs($storageSeconds - $officeRun.MeasuredSeconds) -gt 0.5) {
        Stop-Gate 'storage_accounting_span_mismatch' 3
    }
    $categories = Require-Object (Get-PropValue $storageDoc 'categories') `
        'storage_accounting_categories_missing'
    $measuredCategories = [ordered]@{}
    foreach ($name in @(
        'images_bytes', 'index_bytes', 'metadata_bytes', 'backup_bytes', 'other_bytes'
    )) {
        $value = Require-Number (Get-PropValue $categories $name) `
            "storage_category_invalid:$name"
        if ([Math]::Abs($value - [Math]::Round($value)) -gt 0.000001) {
            Stop-Gate "storage_category_invalid:$name" 3
        }
        $measuredCategories[$name] = [long][Math]::Round($value)
    }
    $extrapolation = Require-Object (Get-PropValue $storageDoc 'extrapolation') `
        'storage_extrapolation_basis_missing'
    $hoursPerDay = Require-Number (Get-PropValue $extrapolation 'office_hours_per_day') `
        'storage_extrapolation_basis_invalid' 0.01 24.0
    $workdays = Require-Number (Get-PropValue $extrapolation 'workdays_per_month') `
        'storage_extrapolation_basis_invalid' 1.0 31.0
    $method = Require-String $extrapolation 'method' 'storage_extrapolation_basis_invalid'
    if ($method -cne 'linear_projection_from_measured_office_span') {
        Stop-Gate 'storage_extrapolation_basis_invalid' 3
    }
    $factor = [decimal]$workdays * [decimal]$hoursPerDay * [decimal]3600.0 /
        [decimal]$storageSeconds
    $monthlyCategories = [ordered]@{}
    [decimal]$monthlyTotal = 0
    foreach ($name in $measuredCategories.Keys) {
        [decimal]$projected = [Math]::Ceiling(
            [decimal]$measuredCategories[$name] * $factor
        )
        $monthlyCategories[$name] = [long]$projected
        $monthlyTotal += $projected
    }
    $storagePass = [double]$monthlyTotal -le $script:MonthlyStorageLimitBytes
    Add-GateCheck $checks 'monthly_storage_projection' `
        $(if ($storagePass) { 'pass' } else { 'fail' }) `
        [long]$monthlyTotal $script:MonthlyStorageLimitBytes `
        'Linear projection from measured isolated office growth with image/index/metadata/backup/other split.'
    if (-not $storagePass) { Stop-Gate 'monthly_storage_budget_exceeded' 3 }
    $storageReport = [ordered]@{
        office_scenario_name = $officeRun.ScenarioName
        measured_seconds = [Math]::Round($storageSeconds, 3)
        office_hours_per_day = $hoursPerDay
        workdays_per_month = $workdays
        method = $method
        measured_categories = $measuredCategories
        monthly_categories = $monthlyCategories
        monthly_total_bytes = [long]$monthlyTotal
        limit_bytes = [long]$script:MonthlyStorageLimitBytes
        within_budget = $storagePass
    }

    $finalStatus = if ($synthetic) { 'SYNTHETIC_PASS' } else { 'PASS' }
    Write-GateReport -Status $finalStatus -ReasonCodes @() `
        -ResolvedOutput $resolvedOutput -ResolvedMarkdown $resolvedMarkdown `
        -Checks $checks -Candidate $candidateInfo -Campaign $campaignInfo `
        -Scenarios @($scenarioReports) -Storage $storageReport -Synthetic $synthetic
    Write-Output $finalStatus
    exit 0
} catch {
    if ($env:THENDOCK_GATE_DEBUG -eq '1') {
        [Console]::Error.WriteLine($_.Exception.Message)
    }
    $code = if ($_.Exception.Data.Contains('gate_code')) {
        [string]$_.Exception.Data['gate_code']
    } else {
        'release_gate_failed'
    }
    Add-GateCheck $checks 'release_gate' 'fail' $code 'pass' `
        'Gate processing failed without accepting unverified evidence.'
    Write-GateReport -Status 'FAIL' -ReasonCodes @($code) `
        -ResolvedOutput $resolvedOutput -ResolvedMarkdown $resolvedMarkdown `
        -Checks $checks -Candidate $candidateInfo -Campaign $campaignInfo `
        -Scenarios @($scenarioReports) -Storage $storageReport -Synthetic $synthetic
    Write-Output 'FAIL'
    exit 3
}
