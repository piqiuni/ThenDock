#Requires -Version 7.0
[CmdletBinding()]
param(
    [string]$BaselinePath = '',
    [Parameter(Mandatory)][ValidateNotNullOrEmpty()][string[]]$RunPath,
    [Parameter(Mandatory)][string]$OutputPath,
    [string]$ReportTitle = '',
    [ValidateRange(0.01, 24)][double]$OfficeHoursPerDay = 8.0,
    [ValidateRange(1, 31)][double]$WorkdaysPerMonth = 22.0
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')

function Stop-Conversion {
    param([string]$Message, [int]$ExitCode = 2)
    $exception = [InvalidOperationException]::new($Message)
    $exception.Data['exit_code'] = $ExitCode
    throw $exception
}

function Resolve-InputPath {
    param([string]$Path, [string]$Name)
    if ([string]::IsNullOrWhiteSpace($Path)) { Stop-Conversion "$Name is required." 2 }
    $full = [IO.Path]::GetFullPath($Path)
    if ([StringComparer]::OrdinalIgnoreCase.Equals($full, $resolvedOutput)) {
        Stop-Conversion 'OutputPath must differ from every input path.'
    }
    if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
        Stop-Conversion "$Name does not name an existing file."
    }
    $item = Get-Item -LiteralPath $full -Force -ErrorAction Stop
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        Stop-Conversion "$Name cannot be a reparse point."
    }
    return $full
}

function Read-MeasurementFile {
    param([string]$Path, [string]$ExpectedStage)
    try {
        $doc = ConvertFrom-JsonPreservingDates -Text (
            [IO.File]::ReadAllText($Path, [Text.Encoding]::UTF8)
        )
    } catch {
        Stop-Conversion 'Measurement input is not valid JSON.' 2
    }
    if ($doc.schema_version -ne 1 -or
        $doc.kind -ne 'thendock.windows_beta_measurement' -or
        $doc.data_origin -ne 'automated_harness' -or
        $doc.stage -ne $ExpectedStage) {
        Stop-Conversion 'Measurement input has an unsupported kind, origin, or stage.'
    }
    if ($doc.collection_complete -ne $true -or $doc.dataset_ready -ne $true) {
        Stop-Conversion 'Measurement input is incomplete or contains required unknown metrics.' 3
    }
    return $doc
}

function Get-PropValue {
    param([AllowNull()][object]$Object, [string]$Name)
    if ($null -eq $Object) { return $null }
    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property) { return $null }
    return $property.Value
}

function Get-RequiredString {
    param([object]$Object, [string]$Name, [string]$Label)
    $value = Get-PropValue $Object $Name
    if ($null -eq $value -or [string]::IsNullOrWhiteSpace([string]$value)) {
        Stop-Conversion "$Label is missing required field $Name." 2
    }
    return ([string]$value).Trim()
}

function Get-RequiredNumber {
    param(
        [object]$Object,
        [string]$Name,
        [string]$Label,
        [double]$Max = [double]::MaxValue
    )
    $value = Get-PropValue $Object $Name
    if ($null -eq $value) {
        Stop-Conversion "$Label has required metric $Name marked Unknown." 3
    }
    $number = 0.0
    try {
        if ($value -is [string]) {
            if (-not [double]::TryParse(
                    $value,
                    [Globalization.NumberStyles]::Float,
                    [Globalization.CultureInfo]::InvariantCulture,
                    [ref]$number
                )) {
                Stop-Conversion "$Label has invalid numeric field $Name." 2
            }
        } else {
            $number = [Convert]::ToDouble($value, [Globalization.CultureInfo]::InvariantCulture)
        }
    } catch {
        Stop-Conversion "$Label has invalid numeric field $Name." 2
    }
    if (-not [double]::IsFinite($number) -or $number -lt 0.0 -or $number -gt $Max) {
        Stop-Conversion "$Label has invalid numeric field $Name." 2
    }
    return $number
}

function Convert-ToUtcTimestamp {
    param([AllowNull()][object]$Value, [string]$Label)
    if ($null -eq $Value -or [string]::IsNullOrWhiteSpace([string]$Value)) {
        Stop-Conversion "$Label sample timestamp is missing." 2
    }
    try {
        $parsed = [DateTimeOffset]::Parse(
            [string]$Value,
            [Globalization.CultureInfo]::InvariantCulture,
            [Globalization.DateTimeStyles]::RoundtripKind
        )
        return $parsed.UtcDateTime
    } catch {
        Stop-Conversion "$Label sample timestamp is invalid." 2
    }
}

function Convert-MeasurementSample {
    param([object]$Sample, [string]$Label)
    $timestamp = Convert-ToUtcTimestamp (Get-PropValue $Sample 'timestamp') $Label
    $ws = Get-RequiredNumber $Sample 'private_working_set_mb' $Label
    $cpu = Get-RequiredNumber $Sample 'cpu_pct' $Label 100.0
    $commit = Get-RequiredNumber $Sample 'commit_mb' $Label
    $disk = Get-RequiredNumber $Sample 'disk_write_bytes_delta' $Label ([double]::MaxValue)
    if ([Math]::Abs($disk - [Math]::Round($disk)) -gt 0.000001 -or
        $disk -gt 9007199254740991.0) {
        Stop-Conversion "$Label sample has invalid disk_write_bytes_delta." 2
    }
    $mapped = [ordered]@{
        timestamp = $timestamp.ToString('o')
        private_working_set_mb = [Math]::Round($ws, 6)
        cpu_pct = [Math]::Round($cpu, 6)
        commit_mb = [Math]::Round($commit, 6)
        disk_write_bytes = [long][Math]::Round($disk)
    }
    $gpu = Get-PropValue $Sample 'gpu_pct'
    if ($null -ne $gpu) {
        $gpuValue = Get-RequiredNumber $Sample 'gpu_pct' $Label 100.0
        $mapped.gpu_pct = [Math]::Round($gpuValue, 6)
    }
    $jank = Get-PropValue $Sample 'ui_unresponsive_pct'
    if ($null -ne $jank) {
        $jankValue = Get-RequiredNumber $Sample 'ui_unresponsive_pct' $Label 100.0
        $mapped.frame_jank_pct = [Math]::Round($jankValue, 6)
    }
    $onDemand = Get-PropValue $Sample 'on_demand_working_set_mb'
    if ($null -ne $onDemand) {
        $onDemandValue = Get-RequiredNumber $Sample 'on_demand_working_set_mb' $Label
        $mapped.on_demand_working_set_mb = [Math]::Round($onDemandValue, 6)
    }
    return [pscustomobject]@{ Mapped = $mapped; TimestampUtc = $timestamp }
}

function Convert-SampleSet {
    param([object]$Document, [string]$Label)
    $rawSamples = @($Document.samples)
    if ($rawSamples.Count -lt 2) {
        Stop-Conversion "$Label must contain at least two samples." 3
    }
    $mapped = [Collections.Generic.List[object]]::new()
    $previous = $null
    $first = $null
    $last = $null
    for ($index = 0; $index -lt $rawSamples.Count; $index++) {
        $sample = $rawSamples[$index]
        $converted = Convert-MeasurementSample $sample "$Label sample $index"
        if ($null -ne $previous -and $converted.TimestampUtc -le $previous) {
            Stop-Conversion "$Label timestamps must be strictly increasing." 2
        }
        if ($null -eq $first) { $first = $converted.TimestampUtc }
        $last = $converted.TimestampUtc
        $previous = $converted.TimestampUtc
        $mapped.Add($converted.Mapped)
    }
    return [pscustomobject]@{
        Samples = @($mapped)
        SpanSeconds = ($last - $first).TotalSeconds
    }
}

function Get-MeasurementMetadata {
    param([object]$Document, [string]$Label)
    $environment = Get-PropValue $Document 'environment'
    $target = Get-PropValue $Document 'target'
    if ($null -eq $environment -or $null -eq $target) {
        Stop-Conversion "$Label metadata is incomplete." 2
    }
    $memoryValue = Get-RequiredNumber $environment 'memory_gb' "$Label environment" 4096.0
    if ($memoryValue -lt 1.0 -or
        [Math]::Abs($memoryValue - [Math]::Round($memoryValue)) -gt 0.0001) {
        Stop-Conversion "$Label environment memory_gb is invalid." 3
    }
    $intervalValue = Get-RequiredNumber $Document 'sample_interval_seconds' $Label 3600.0
    if ($intervalValue -lt 1.0 -or
        [Math]::Abs($intervalValue - [Math]::Round($intervalValue)) -gt 0.0001) {
        Stop-Conversion "$Label sample_interval_seconds is invalid." 2
    }
    $policy = Get-RequiredString $Document 'policy' $Label
    if ($policy -notin @('power_saver', 'balanced', 'full', 'custom')) {
        Stop-Conversion "$Label environment policy is unsupported." 2
    }
    $processGroup = @(
        @(Get-PropValue $target 'process_names') |
            Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) } |
            ForEach-Object { Get-SafeProcessName -Value ([string]$_) -StripExe -Name 'process_names' } |
            Sort-Object -Unique
    )
    $metadata = [ordered]@{
        report_title = 'ThenDock Windows Beta measurement'
        data_origin = 'automated_harness'
        windows_version = Get-RequiredString $environment 'windows_version' "$Label environment"
        hardware_profile = Get-RequiredString $environment 'hardware_profile' "$Label environment"
        memory_gb = [int][Math]::Round($memoryValue)
        gpu_profile = Get-RequiredString $environment 'gpu_profile' "$Label environment"
        policy = $policy
        display_config = Get-RequiredString $environment 'display_config' "$Label environment"
        sample_interval_secs = [int][Math]::Round($intervalValue)
        measurement_method = Get-RequiredString $environment 'measurement_method' "$Label environment"
        office_hours_per_day = $OfficeHoursPerDay
        workdays_per_month = $WorkdaysPerMonth
        process_group = @($processGroup)
        notes = 'Converted from real automated harness JSON; see packaging/windows-beta/acceptance-harness.md.'
    }
    return [pscustomobject]@{
        Dataset = $metadata
        LogicalProcessors = Get-PropValue $environment 'logical_processors'
        ProcessGroupKey = ($processGroup -join '|')
        Policy = $policy
    }
}

function Assert-MetadataCompatible {
    param([object]$Reference, [object]$Candidate, [string]$Label)
    foreach ($key in @(
        'windows_version', 'hardware_profile', 'memory_gb', 'gpu_profile',
        'display_config', 'policy', 'sample_interval_secs'
    )) {
        if ([string]$Reference.Dataset[$key] -cne [string]$Candidate.Dataset[$key]) {
            Stop-Conversion "$Label metadata differs from the baseline measurement." 2
        }
    }
    if ([string]$Reference.LogicalProcessors -cne [string]$Candidate.LogicalProcessors -or
        $Reference.ProcessGroupKey -cne $Candidate.ProcessGroupKey) {
        Stop-Conversion "$Label environment or process group differs from the baseline." 2
    }
}

try {
    $resolvedOutput = Resolve-SafeOutputPath -Path $OutputPath
} catch {
    [Console]::Error.WriteLine('error: OutputPath failed validation before conversion.')
    exit 2
}

try {
    $baselineFull = $null
    if (-not [string]::IsNullOrWhiteSpace($BaselinePath)) {
        $baselineFull = Resolve-InputPath -Path $BaselinePath -Name 'BaselinePath'
    }
    $runFullPaths = @(
        foreach ($path in $RunPath) {
            Resolve-InputPath -Path $path -Name 'RunPath'
        }
    )
    if ($runFullPaths.Count -eq 0) {
        Stop-Conversion 'RunPath must contain at least one measurement file.' 2
    }
    $baselineDocument = if ($null -ne $baselineFull) {
        Read-MeasurementFile -Path $baselineFull -ExpectedStage 'Baseline'
    } else {
        $null
    }
    $runDocuments = @(
        foreach ($path in $runFullPaths) {
            Read-MeasurementFile -Path $path -ExpectedStage 'Collection'
        }
    )
    $referenceMetadata = $null
    $baselineSamples = @()
    if ($null -ne $baselineDocument) {
        $referenceMetadata = Get-MeasurementMetadata -Document $baselineDocument -Label 'baseline'
        $convertedBaseline = Convert-SampleSet -Document $baselineDocument -Label 'baseline'
        $baselineSamples = @($convertedBaseline.Samples)
    }
    $allowedKinds = @(
        'idle', 'single_screen', 'dual_screen', 'rapid_window_switch',
        'office', 'eight_hour_office', 'on_demand', 'custom'
    )
    $runNames = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $mappedRuns = [Collections.Generic.List[object]]::new()
    for ($index = 0; $index -lt $runDocuments.Count; $index++) {
        $doc = $runDocuments[$index]
        $meta = Get-MeasurementMetadata -Document $doc -Label "run[$index]"
        if ($null -eq $referenceMetadata) {
            $referenceMetadata = $meta
        } else {
            Assert-MetadataCompatible -Reference $referenceMetadata -Candidate $meta -Label "run[$index]"
        }
        $scenario = Get-PropValue $doc 'scenario'
        if ($null -eq $scenario) { Stop-Conversion "run[$index] scenario metadata is missing." 2 }
        $scenarioName = Get-RequiredString $scenario 'name' "run[$index] scenario"
        try {
            $scenarioName = Assert-SafeLabel -Value $scenarioName -Name 'scenario.name'
        } catch {
            Stop-Conversion "run[$index] scenario name is invalid." 2
        }
        if (-not $runNames.Add($scenarioName)) {
            Stop-Conversion "Duplicate scenario name in runs: $scenarioName." 2
        }
        $scenarioKind = Get-RequiredString $scenario 'kind' "run[$index] scenario"
        if ($scenarioKind -notin $allowedKinds) {
            Stop-Conversion "run[$index] uses an unsupported scenario kind." 2
        }
        $converted = Convert-SampleSet -Document $doc -Label "run[$scenarioName]"
        $requestedDuration = Get-RequiredNumber $doc 'requested_duration_seconds' `
            "run[$scenarioName]" 864000.0
        if ($scenarioKind -eq 'eight_hour_office') {
            $timingComplete = Get-PropValue $doc 'timing_complete'
            if ($requestedDuration -lt 28800.0 -or
                $converted.SpanSeconds -lt 28800.0 -or
                $timingComplete -ne $true) {
                Stop-Conversion 'eight_hour_office requires at least 28800 seconds of measured span and timing_complete=true.' 3
            }
        }
        $runNote = "Real automated harness Collection measurement; span " +
            "$([Math]::Round($converted.SpanSeconds, 3)) s; requested " +
            "$([Math]::Round($requestedDuration, 3)) s."
        $mappedRuns.Add([ordered]@{
            name = $scenarioName
            kind = $scenarioKind
            samples = @($converted.Samples)
            notes = $runNote
        })
    }
    $title = if ([string]::IsNullOrWhiteSpace($ReportTitle)) {
        "ThenDock Windows Beta measurement: $($mappedRuns[0].name)"
    } else {
        try {
            Assert-SafeLabel -Value $ReportTitle -Name 'ReportTitle' -MaxLength 120
        } catch {
            Stop-Conversion 'ReportTitle must be a safe ASCII label.' 2
        }
    }
    $metadata = $referenceMetadata.Dataset
    $metadata.report_title = Get-SanitizedText -Value $title `
        -Fallback 'ThenDock Windows Beta measurement' -MaxLength 160
    $dataset = [ordered]@{
        schema_version = 1
        metadata = $metadata
        baseline = @($baselineSamples)
        runs = @($mappedRuns)
    }
    Write-SafeJson -ResolvedPath $resolvedOutput -Value $dataset
    exit 0
} catch {
    $exitCode = 2
    $message = 'conversion failed; measurement input is invalid or incomplete.'
    $explicitCode = $_.Exception.Data['exit_code']
    if ($null -ne $explicitCode) {
        $exitCode = [int]$explicitCode
        $message = $_.Exception.Message
    }
    [Console]::Error.WriteLine("error: $message")
    exit $exitCode
}
