#Requires -Version 7.0
[CmdletBinding()]
param(
    [string]$WorkRoot = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')

$gate = Join-Path $PSScriptRoot 'check-windows-beta-release.ps1'
$cleanGate = Join-Path $PSScriptRoot 'check-windows11-clean-release.ps1'
$measure = Join-Path $PSScriptRoot 'measure-windows-beta.ps1'
$pwshPath = (Get-Process -Id $PID).Path
$ownedRoot = $false
if ([string]::IsNullOrWhiteSpace($WorkRoot)) {
    $WorkRoot = Join-Path ([IO.Path]::GetTempPath()) (
        'thendock-release-gate-tests-' + [guid]::NewGuid().ToString('N')
    )
    $ownedRoot = $true
} else {
    $WorkRoot = [IO.Path]::GetFullPath($WorkRoot)
}
[void][IO.Directory]::CreateDirectory($WorkRoot)

function Assert-GateTest {
    param([bool]$Condition, [string]$Message)
    if (-not $Condition) { throw "release gate test failed: $Message" }
}

function Write-JsonFile {
    param([string]$Path, [object]$Value)
    $parent = Split-Path -Parent $Path
    if (-not (Test-Path -LiteralPath $parent)) {
        [void][IO.Directory]::CreateDirectory($parent)
    }
    [IO.File]::WriteAllText(
        $Path,
        (($Value | ConvertTo-Json -Depth 32) + "`n"),
        [Text.UTF8Encoding]::new($false)
    )
    return $Path
}

function Convert-ToCommandLiteral {
    param([string]$Value)
    return "'" + $Value.Replace("'", "''") + "'"
}

function Invoke-ChildScript {
    param([string]$ScriptPath, [Collections.IDictionary]$Values)
    $parts = [Collections.Generic.List[string]]::new()
    $parts.Add('& ' + (Convert-ToCommandLiteral $ScriptPath))
    foreach ($key in $Values.Keys) {
        $value = $Values[$key]
        if ($value -is [bool]) {
            if ($value) { $parts.Add("-$key") }
        } elseif ($value -is [Collections.IEnumerable] -and $value -isnot [string]) {
            $items = @($value | ForEach-Object { Convert-ToCommandLiteral ([string]$_) })
            $parts.Add("-$key @($($items -join ','))")
        } else {
            $parts.Add("-$key " + (Convert-ToCommandLiteral ([string]$value)))
        }
    }
    $command = ($parts -join ' ') + '; exit $LASTEXITCODE'
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    & $pwshPath -NoProfile -EncodedCommand $encoded *> $null
    return $LASTEXITCODE
}

function Get-Report {
    param([string]$Path)
    Assert-GateTest (Test-Path -LiteralPath $Path -PathType Leaf) "report missing: $Path"
    return ConvertFrom-JsonPreservingDates -Text (
        [IO.File]::ReadAllText($Path, [Text.Encoding]::UTF8)
    )
}

function New-CandidateFixture {
    param([string]$Root, [string]$Name)
    $directory = Join-Path $Root $Name
    [void][IO.Directory]::CreateDirectory($directory)
    $zip = Join-Path $directory "$Name.zip"
    [IO.File]::WriteAllBytes($zip, [Text.Encoding]::UTF8.GetBytes("synthetic candidate $Name"))
    $sha = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText(
        ($zip + '.sha256'),
        "$sha  $([IO.Path]::GetFileName($zip))`n",
        [Text.UTF8Encoding]::new($false)
    )
    $revision = ('a' * 40)
    $verification = [ordered]@{
        schema_version = 1
        kind = 'thendock.windows_beta_package_verification'
        status = 'pass'
        package_name = $Name
        version = '0.1.0'
        target = 'x86_64-pc-windows-msvc'
        platform = 'windows-x64'
        configuration = 'Release'
        git_commit = $revision
        archive_sha256 = $sha
        checksum_file_verified = $true
        archive_entries_verified = 12
        expected_files_verified = 12
        executables_verified = 4
        manifest_entries_verified = 11
        doctor = [ordered]@{ status = 'ok'; metadata_schema_version = 2 }
        data_origin = 'synthetic_fixture'
    }
    $verificationPath = Write-JsonFile `
        -Path (Join-Path $directory 'verification.json') -Value $verification
    return [pscustomobject]@{
        Zip = $zip
        Sha256 = $sha
        Revision = $revision
        Verification = $verificationPath
        Campaign = [ordered]@{
            authorization_campaign_id = 'synthetic-alpha-a12'
            candidate_sha256 = $sha
            candidate_revision = $revision
            device_alias = 'approved-lab-device-01'
            module_configuration_sha256 = ('b' * 64)
        }
    }
}

function New-MeasurementDocument {
    param(
        [object]$Candidate,
        [string]$Stage,
        [string]$Kind,
        [string]$Name,
        [string]$StartUtc,
        [int]$SpanHours = 8,
        [double]$WorkingSet = 150.0,
        [double]$Cpu = 0.5,
        [double]$Gpu = 0.1,
        [string]$Hardware = 'Synthetic Lab CPU; 8 logical processors; 32 GB RAM',
        [bool]$Authorized = $true,
        [string]$ModuleSha = ''
    )
    $start = [DateTimeOffset]::Parse($StartUtc).UtcDateTime
    $samples = [Collections.Generic.List[object]]::new()
    for ($index = 0; $index -le $SpanHours; $index++) {
        $samples.Add([ordered]@{
            timestamp = $start.AddHours($index + 1).ToString('o')
            elapsed_seconds = ($index + 1) * 3600
            private_working_set_mb = $WorkingSet + ([Math]::Min($index, 2) * 0.5)
            commit_mb = 100.0 + $index
            cpu_pct = $Cpu
            gpu_pct = $Gpu
            gpu_engine_utilization_sum_pct = $Gpu
            disk_write_bytes_delta = 1048576
            ui_unresponsive_pct = 0.0
            sample_jitter_ms = 0.0
            target_process_count = 2
            metric_status = [ordered]@{
                private_working_set_mb = 'measured'
                commit_mb = 'measured'
                cpu_pct = 'measured'
                gpu_pct = 'measured'
                disk_write_bytes_delta = 'measured'
                ui_unresponsive_pct = 'measured'
            }
        })
    }
    $count = $samples.Count
    $campaign = [ordered]@{
        authorization_campaign_id = $Candidate.Campaign.authorization_campaign_id
        candidate_sha256 = $Candidate.Campaign.candidate_sha256
        candidate_revision = $Candidate.Campaign.candidate_revision
        device_alias = $Candidate.Campaign.device_alias
        module_configuration_sha256 = if ([string]::IsNullOrWhiteSpace($ModuleSha)) {
            $Candidate.Campaign.module_configuration_sha256
        } else {
            $ModuleSha
        }
    }
    $peakWs = $WorkingSet + 1.0
    $display = if ($Kind -eq 'dual_screen') {
        '2 display mode(s): 1920x1080, 2560x1440'
    } else {
        '1 display mode(s): 1920x1080'
    }
    return [ordered]@{
        schema_version = 1
        kind = 'thendock.windows_beta_measurement'
        data_origin = 'synthetic_fixture'
        authorized_dedicated_environment = $Authorized
        campaign = $campaign
        stage = $Stage
        scenario = [ordered]@{ name = $Name; kind = $Kind }
        policy = 'balanced'
        status = 'completed'
        error_reason = $null
        termination_reason = $null
        collection_complete = $true
        dataset_ready = $true
        requested_duration_seconds = $SpanHours * 3600
        sample_interval_seconds = 3600
        wall_duration_seconds = ($SpanHours + 1) * 3600
        measured_span_seconds = $SpanHours * 3600
        timing_complete = $true
        timing_gap_limit_seconds = 4502
        max_sample_gap_seconds = 3600
        max_sample_jitter_ms = 0
        completion_issues = @()
        target = [ordered]@{
            selector_types = @('process_name')
            process_names = @('thendock', 'thendock-cli')
            initial_root_process_count = 2
            observed_process_count_start = 2
        }
        environment = [ordered]@{
            windows_version = 'Windows 11 build 26100 (64-bit)'
            windows_build = 26100
            is_windows_11 = $true
            hardware_profile = $Hardware
            memory_gb = 32
            gpu_profile = 'Synthetic Lab GPU'
            display_config = $display
            logical_processors = 8
            gpu_hardware_detected = $true
            measurement_method = 'Synthetic fixture for release-gate contract validation.'
            environment_unknowns = @()
        }
        summary = [ordered]@{
            sample_count = $count
            metrics = [ordered]@{
                private_working_set_mb = [ordered]@{
                    known_samples = $count; total_samples = $count; coverage_pct = 100
                    mean = $peakWs - 0.5; peak = $peakWs; first = $WorkingSet; last = $peakWs
                    net_change = 1.0; total = $null; unknown_reasons = @()
                }
                commit_mb = [ordered]@{
                    known_samples = $count; total_samples = $count; coverage_pct = 100
                    mean = 100.0 + ($SpanHours / 2.0); peak = 100.0 + $SpanHours
                    first = 100.0; last = 100.0 + $SpanHours; net_change = $SpanHours
                    total = $null; unknown_reasons = @()
                }
                cpu_pct = [ordered]@{
                    known_samples = $count; total_samples = $count; coverage_pct = 100
                    mean = $Cpu; peak = $Cpu; first = $Cpu; last = $Cpu
                    net_change = 0; total = $null; unknown_reasons = @()
                }
                gpu_pct = [ordered]@{
                    known_samples = $count; total_samples = $count; coverage_pct = 100
                    mean = $Gpu; peak = $Gpu; first = $Gpu; last = $Gpu
                    net_change = 0; total = $null; unknown_reasons = @()
                }
                disk_write_bytes_delta = [ordered]@{
                    known_samples = $count; total_samples = $count; coverage_pct = 100
                    mean = 1048576; peak = 1048576; first = 1048576; last = 1048576
                    net_change = 0; total = $count * 1048576.0; unknown_reasons = @()
                }
                ui_unresponsive_pct = [ordered]@{
                    known_samples = $count; total_samples = $count; coverage_pct = 100
                    mean = 0; peak = 0; first = 0; last = 0; net_change = 0
                    total = $null; unknown_reasons = @()
                }
            }
            availability = [ordered]@{
                private_working_set_mb = 'measured'
                commit_mb = 'measured'
                cpu_pct = 'measured'
                gpu_pct = 'measured'
                disk_write_bytes_delta = 'measured'
                ui_unresponsive_pct = 'measured'
            }
        }
        samples = @($samples)
        limitations = @('Synthetic fixture only; not real measurement evidence.')
    }
}

function New-StorageAccounting {
    param(
        [object]$Candidate,
        [object]$OfficeDocument,
        [long]$Images = 1000000,
        [long]$Index = 200000,
        [long]$Metadata = 100000,
        [long]$Backup = 0,
        [long]$Other = 0
    )
    $samples = @($OfficeDocument.samples)
    return [ordered]@{
        schema_version = 1
        kind = 'thendock.windows_beta_storage_accounting'
        data_origin = 'synthetic_fixture'
        authorized_dedicated_environment = $true
        campaign = [ordered]@{
            authorization_campaign_id = $Candidate.Campaign.authorization_campaign_id
            candidate_sha256 = $Candidate.Campaign.candidate_sha256
            candidate_revision = $Candidate.Campaign.candidate_revision
            device_alias = $Candidate.Campaign.device_alias
            module_configuration_sha256 = $Candidate.Campaign.module_configuration_sha256
        }
        office_scenario_name = $OfficeDocument.scenario.name
        measurement_start_utc = $samples[0].timestamp
        measurement_end_utc = $samples[$samples.Count - 1].timestamp
        measured_seconds = 28800
        categories = [ordered]@{
            images_bytes = $Images
            index_bytes = $Index
            metadata_bytes = $Metadata
            backup_bytes = $Backup
            other_bytes = $Other
        }
        extrapolation = [ordered]@{
            office_hours_per_day = 8.0
            workdays_per_month = 22.0
            method = 'linear_projection_from_measured_office_span'
        }
    }
}

function New-CleanStage {
    param([object]$Candidate, [string]$Stage)
    return [ordered]@{
        schema_version = 1
        kind = 'thendock.windows11_clean_acceptance_check'
        data_origin = 'synthetic_fixture'
        authorized_dedicated_environment = $true
        campaign = $Candidate.Campaign
        stage = $Stage
        status = 'pass'
        checks = @()
    }
}

function New-ManualAttestation {
    param([object]$Candidate, [string]$InstallerSha)
    return [ordered]@{
        schema_version = 1
        kind = 'thendock.windows11_manual_acceptance_attestation'
        data_origin = 'synthetic_fixture'
        campaign = $Candidate.Campaign
        installer_sha256 = $InstallerSha
        pristine_windows11_image = $true
        installer_execution = 'PASS'
        first_launch = 'PASS'
        upgrade_migration = 'PASS'
        selective_restore = 'PASS'
        graceful_exit = 'PASS'
        uninstall = 'PASS'
        post_uninstall_residue = 'PASS'
        user_data_disposition = [ordered]@{
            mode = 'removed'
            status = 'PASS'
            verified = $true
        }
        evidence_complete = $true
    }
}

$passed = $false
try {
    $candidate = New-CandidateFixture -Root $WorkRoot -Name 'ThenDock-Beta-0.1.0-windows-x64'
    $baseStart = '2027-01-10T00:00:00Z'
    $baselineDoc = New-MeasurementDocument -Candidate $candidate -Stage 'Baseline' `
        -Kind 'idle' -Name 'baseline_no_collection' -StartUtc $baseStart `
        -WorkingSet 110 -Cpu 0.05 -Gpu 0.02
    $singleDoc = New-MeasurementDocument -Candidate $candidate -Stage 'Collection' `
        -Kind 'single_screen' -Name 'single_screen_8h' -StartUtc '2027-01-11T00:00:00Z'
    $dualDoc = New-MeasurementDocument -Candidate $candidate -Stage 'Collection' `
        -Kind 'dual_screen' -Name 'dual_screen_8h' -StartUtc '2027-01-12T00:00:00Z'
    $rapidDoc = New-MeasurementDocument -Candidate $candidate -Stage 'Collection' `
        -Kind 'rapid_window_switch' -Name 'rapid_switch_8h' -StartUtc '2027-01-13T00:00:00Z'
    $officeDoc = New-MeasurementDocument -Candidate $candidate -Stage 'Collection' `
        -Kind 'eight_hour_office' -Name 'office_8h_continuous' -StartUtc '2027-01-14T00:00:00Z'
    $baselinePath = Write-JsonFile (Join-Path $WorkRoot 'baseline.json') $baselineDoc
    $singlePath = Write-JsonFile (Join-Path $WorkRoot 'single.json') $singleDoc
    $dualPath = Write-JsonFile (Join-Path $WorkRoot 'dual.json') $dualDoc
    $rapidPath = Write-JsonFile (Join-Path $WorkRoot 'rapid.json') $rapidDoc
    $officePath = Write-JsonFile (Join-Path $WorkRoot 'office.json') $officeDoc
    $storagePath = Write-JsonFile (Join-Path $WorkRoot 'storage.json') `
        (New-StorageAccounting -Candidate $candidate -OfficeDocument $officeDoc)

    $common = @{
        CandidateZipPath = $candidate.Zip
        CandidateVerificationPath = $candidate.Verification
        BaselinePath = $baselinePath
        RunPath = @($singlePath, $dualPath, $rapidPath, $officePath)
        StorageAccountingPath = $storagePath
        SyntheticFixtureValidation = $true
    }
    $positiveReportPath = Join-Path $WorkRoot 'positive-gate.json'
    $positiveMarkdownPath = Join-Path $WorkRoot 'positive-gate.md'
    $args = $common.Clone()
    $args.RunPath = "$singlePath,$dualPath,$rapidPath,$officePath"
    $args.OutputPath = $positiveReportPath
    $args.MarkdownPath = $positiveMarkdownPath
    $exit = Invoke-ChildScript -ScriptPath $gate -Values $args
    Assert-GateTest ($exit -eq 0) "synthetic positive gate exit $exit"
    $positive = Get-Report $positiveReportPath
    Assert-GateTest ($positive.status -eq 'SYNTHETIC_PASS') 'positive gate status'
    Assert-GateTest ($positive.real_acceptance_claimed -eq $false) `
        'synthetic positive must not claim real acceptance'
    Assert-GateTest (@($positive.scenarios).Count -eq 5) 'positive scenario count'
    Assert-GateTest ($positive.storage.within_budget -eq $true) 'storage projection'
    $positiveText = [IO.File]::ReadAllText($positiveReportPath, [Text.Encoding]::UTF8)
    Assert-GateTest ($positiveText.IndexOf($WorkRoot, [StringComparison]::OrdinalIgnoreCase) -lt 0) `
        'gate report leaked the work path'
    Assert-GateTest (Test-Path -LiteralPath $positiveMarkdownPath -PathType Leaf) `
        'gate Markdown missing'

    $blockedPath = Join-Path $WorkRoot 'blocked-gate.json'
    $blockedArgs = $common.Clone()
    $blockedArgs.Remove('SyntheticFixtureValidation')
    $blockedArgs.OutputPath = $blockedPath
    $blockedArgs.MarkdownPath = Join-Path $WorkRoot 'blocked-gate.md'
    $blockedExit = Invoke-ChildScript -ScriptPath $gate -Values $blockedArgs
    Assert-GateTest ($blockedExit -eq 4) "unauthorized real gate exit $blockedExit"
    $blocked = Get-Report $blockedPath
    Assert-GateTest ($blocked.status -eq 'BLOCKED') 'unauthorized gate status'
    Assert-GateTest ($blocked.real_acceptance_claimed -eq $false) `
        'blocked gate must not claim acceptance'
    Assert-GateTest (Test-Path -LiteralPath $blockedArgs.MarkdownPath -PathType Leaf) `
        'blocked gate Markdown missing'

    $shortDoc = New-MeasurementDocument -Candidate $candidate -Stage 'Collection' `
        -Kind 'eight_hour_office' -Name 'office_7h_short' -StartUtc '2027-01-15T00:00:00Z' `
        -SpanHours 7
    $shortPath = Write-JsonFile (Join-Path $WorkRoot 'office-short.json') $shortDoc
    $shortArgs = $common.Clone()
    $shortArgs.RunPath = @($singlePath, $dualPath, $rapidPath, $shortPath)
    $shortArgs.StorageAccountingPath = $storagePath
    $shortArgs.OutputPath = Join-Path $WorkRoot 'short-gate.json'
    $shortExit = Invoke-ChildScript -ScriptPath $gate -Values $shortArgs
    Assert-GateTest ($shortExit -eq 3) "short scenario gate exit $shortExit"

    $missingArgs = $common.Clone()
    $missingArgs.RunPath = @($singlePath, $dualPath, $rapidPath)
    $missingArgs.OutputPath = Join-Path $WorkRoot 'missing-gate.json'
    $missingExit = Invoke-ChildScript -ScriptPath $gate -Values $missingArgs
    Assert-GateTest ($missingExit -eq 3) "missing scenario gate exit $missingExit"

    $mismatchDoc = ConvertFrom-JsonPreservingDates -Text (
        [IO.File]::ReadAllText($singlePath, [Text.Encoding]::UTF8)
    )
    $mismatchDoc.campaign.candidate_sha256 = ('c' * 64)
    $mismatchPath = Write-JsonFile (Join-Path $WorkRoot 'candidate-mismatch.json') $mismatchDoc
    $mismatchArgs = $common.Clone()
    $mismatchArgs.RunPath = @($mismatchPath, $dualPath, $rapidPath, $officePath)
    $mismatchArgs.OutputPath = Join-Path $WorkRoot 'candidate-mismatch-gate.json'
    $mismatchExit = Invoke-ChildScript -ScriptPath $gate -Values $mismatchArgs
    Assert-GateTest ($mismatchExit -eq 3) "candidate mismatch gate exit $mismatchExit"

    $overDoc = New-MeasurementDocument -Candidate $candidate -Stage 'Collection' `
        -Kind 'single_screen' -Name 'single_over_budget' -StartUtc '2027-01-16T00:00:00Z' `
        -WorkingSet 201 -Cpu 0.4 -Gpu 0.1
    $overPath = Write-JsonFile (Join-Path $WorkRoot 'memory-over.json') $overDoc
    $overArgs = $common.Clone()
    $overArgs.RunPath = @($overPath, $dualPath, $rapidPath, $officePath)
    $overArgs.OutputPath = Join-Path $WorkRoot 'memory-over-gate.json'
    $overExit = Invoke-ChildScript -ScriptPath $gate -Values $overArgs
    Assert-GateTest ($overExit -eq 3) "memory budget gate exit $overExit"

    $cpuDoc = New-MeasurementDocument -Candidate $candidate -Stage 'Collection' `
        -Kind 'single_screen' -Name 'single_cpu_over_budget' -StartUtc '2027-01-16T00:00:00Z' `
        -WorkingSet 150 -Cpu 1.2 -Gpu 0.1
    $cpuPath = Write-JsonFile (Join-Path $WorkRoot 'cpu-over.json') $cpuDoc
    $cpuArgs = $common.Clone()
    $cpuArgs.RunPath = @($cpuPath, $dualPath, $rapidPath, $officePath)
    $cpuArgs.OutputPath = Join-Path $WorkRoot 'cpu-over-gate.json'
    $cpuExit = Invoke-ChildScript -ScriptPath $gate -Values $cpuArgs
    Assert-GateTest ($cpuExit -eq 3) "CPU budget gate exit $cpuExit"

    $gpuDoc = New-MeasurementDocument -Candidate $candidate -Stage 'Collection' `
        -Kind 'single_screen' -Name 'single_gpu_over_budget' -StartUtc '2027-01-16T00:00:00Z' `
        -WorkingSet 150 -Cpu 0.5 -Gpu 1.5
    $gpuPath = Write-JsonFile (Join-Path $WorkRoot 'gpu-over.json') $gpuDoc
    $gpuArgs = $common.Clone()
    $gpuArgs.RunPath = @($gpuPath, $dualPath, $rapidPath, $officePath)
    $gpuArgs.OutputPath = Join-Path $WorkRoot 'gpu-over-gate.json'
    $gpuExit = Invoke-ChildScript -ScriptPath $gate -Values $gpuArgs
    Assert-GateTest ($gpuExit -eq 3) "GPU budget gate exit $gpuExit"

    $deviceDoc = ConvertFrom-JsonPreservingDates -Text (
        [IO.File]::ReadAllText($dualPath, [Text.Encoding]::UTF8)
    )
    $deviceDoc.environment.hardware_profile = 'Different synthetic device'
    $devicePath = Write-JsonFile (Join-Path $WorkRoot 'device-mismatch.json') $deviceDoc
    $deviceArgs = $common.Clone()
    $deviceArgs.RunPath = @($singlePath, $devicePath, $rapidPath, $officePath)
    $deviceArgs.OutputPath = Join-Path $WorkRoot 'device-mismatch-gate.json'
    $deviceExit = Invoke-ChildScript -ScriptPath $gate -Values $deviceArgs
    Assert-GateTest ($deviceExit -eq 3) "device mismatch gate exit $deviceExit"

    $moduleDoc = ConvertFrom-JsonPreservingDates -Text (
        [IO.File]::ReadAllText($rapidPath, [Text.Encoding]::UTF8)
    )
    $moduleDoc.campaign.module_configuration_sha256 = ('d' * 64)
    $modulePath = Write-JsonFile (Join-Path $WorkRoot 'module-mismatch.json') $moduleDoc
    $moduleArgs = $common.Clone()
    $moduleArgs.RunPath = @($singlePath, $dualPath, $modulePath, $officePath)
    $moduleArgs.OutputPath = Join-Path $WorkRoot 'module-mismatch-gate.json'
    $moduleExit = Invoke-ChildScript -ScriptPath $gate -Values $moduleArgs
    Assert-GateTest ($moduleExit -eq 3) "module mismatch gate exit $moduleExit"

    $storageOverPath = Write-JsonFile (Join-Path $WorkRoot 'storage-over.json') `
        (New-StorageAccounting -Candidate $candidate -OfficeDocument $officeDoc `
            -Images 250000000)
    $storageOverArgs = $common.Clone()
    $storageOverArgs.StorageAccountingPath = $storageOverPath
    $storageOverArgs.OutputPath = Join-Path $WorkRoot 'storage-over-gate.json'
    $storageOverExit = Invoke-ChildScript -ScriptPath $gate -Values $storageOverArgs
    Assert-GateTest ($storageOverExit -eq 3) "storage budget gate exit $storageOverExit"

    $unauthorizedDoc = ConvertFrom-JsonPreservingDates -Text (
        [IO.File]::ReadAllText($baselinePath, [Text.Encoding]::UTF8)
    )
    $unauthorizedDoc.authorized_dedicated_environment = $false
    $unauthorizedPath = Write-JsonFile `
        (Join-Path $WorkRoot 'unauthorized-measurement.json') $unauthorizedDoc
    $unauthorizedArgs = $common.Clone()
    $unauthorizedArgs.BaselinePath = $unauthorizedPath
    $unauthorizedArgs.OutputPath = Join-Path $WorkRoot 'unauthorized-measurement-gate.json'
    $unauthorizedExit = Invoke-ChildScript -ScriptPath $gate -Values $unauthorizedArgs
    Assert-GateTest ($unauthorizedExit -eq 3) `
        "unauthorized measurement gate exit $unauthorizedExit"

    $partialContextExit = Invoke-ChildScript -ScriptPath $measure -Values @{
        Stage = 'Baseline'
        ProcessId = @($PID)
        DurationSeconds = '1'
        SampleIntervalSeconds = '1'
        ScenarioName = 'partial_campaign_context'
        OutputPath = (Join-Path $WorkRoot 'partial-context-must-not-exist.json')
        CandidateSha256 = ('e' * 64)
    }
    Assert-GateTest ($partialContextExit -eq 2) `
        "partial campaign measurement context exit $partialContextExit"
    Assert-GateTest (-not (Test-Path -LiteralPath (Join-Path $WorkRoot 'partial-context-must-not-exist.json'))) `
        'partial campaign context wrote measurement output'

    $contextMeasurementPath = Join-Path $WorkRoot 'campaign-context-measurement.json'
    $contextExit = Invoke-ChildScript -ScriptPath $measure -Values @{
        Stage = 'Baseline'
        ProcessId = @($PID)
        DurationSeconds = '1'
        SampleIntervalSeconds = '1'
        ScenarioKind = 'idle'
        ScenarioName = 'synthetic_campaign_context_measure'
        OutputPath = $contextMeasurementPath
        AuthorizedDedicatedEnvironment = $true
        CampaignId = $candidate.Campaign.authorization_campaign_id
        CandidateSha256 = $candidate.Campaign.candidate_sha256
        CandidateRevision = $candidate.Campaign.candidate_revision
        DeviceAlias = $candidate.Campaign.device_alias
        ModuleConfigurationSha256 = $candidate.Campaign.module_configuration_sha256
    }
    Assert-GateTest ($contextExit -eq 0) "campaign context measurement exit $contextExit"
    $contextMeasurement = Get-Report $contextMeasurementPath
    Assert-GateTest ($contextMeasurement.authorized_dedicated_environment -eq $true) `
        'measurement authorized flag missing'
    Assert-GateTest ($contextMeasurement.campaign.candidate_sha256 -eq
        $candidate.Campaign.candidate_sha256) 'measurement campaign candidate binding missing'
    Assert-GateTest ($contextMeasurement.campaign.module_configuration_sha256 -eq
        $candidate.Campaign.module_configuration_sha256) 'measurement campaign module binding missing'

    $cleanRoot = Join-Path $WorkRoot 'clean-evidence'
    [void][IO.Directory]::CreateDirectory($cleanRoot)
    foreach ($pair in @(
        @('Preflight', 'preflight.json'),
        @('InstallerIntegrity', 'installer-integrity.json'),
        @('ProcessRunning', 'process-running.json'),
        @('ProcessStopped', 'process-stopped.json'),
        @('PostUninstall', 'post-uninstall.json')
    )) {
        [void](Write-JsonFile (Join-Path $cleanRoot $pair[1]) `
            (New-CleanStage -Candidate $candidate -Stage $pair[0]))
    }
    $installer = Join-Path $WorkRoot 'ThenDock-Setup-synthetic.exe'
    [IO.File]::WriteAllBytes($installer, [Text.Encoding]::UTF8.GetBytes('synthetic installer'))
    $installerSha = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
    $manualPath = Write-JsonFile (Join-Path $cleanRoot 'manual-attestation.json') `
        (New-ManualAttestation -Candidate $candidate -InstallerSha $installerSha)

    $cleanArgs = @{
        CandidateZipPath = $candidate.Zip
        CandidateVerificationPath = $candidate.Verification
        EvidenceDirectory = $cleanRoot
        InstallerPath = $installer
        ExpectedInstallerSha256 = $installerSha
        ManualAttestationPath = $manualPath
        OutputPath = (Join-Path $WorkRoot 'clean-positive.json')
        SyntheticFixtureValidation = $true
    }
    $cleanExit = Invoke-ChildScript -ScriptPath $cleanGate -Values $cleanArgs
    Assert-GateTest ($cleanExit -eq 0) "clean synthetic positive exit $cleanExit"
    $cleanPositive = Get-Report (Join-Path $WorkRoot 'clean-positive.json')
    Assert-GateTest ($cleanPositive.status -eq 'SYNTHETIC_PASS') `
        'clean synthetic positive status'
    Assert-GateTest ($cleanPositive.clean_windows11_acceptance_claimed -eq $false) `
        'clean synthetic positive must not claim clean-machine acceptance'

    $cleanBlockedArgs = $cleanArgs.Clone()
    $cleanBlockedArgs.Remove('SyntheticFixtureValidation')
    $cleanBlockedArgs.OutputPath = Join-Path $WorkRoot 'clean-blocked.json'
    $cleanBlockedExit = Invoke-ChildScript -ScriptPath $cleanGate -Values $cleanBlockedArgs
    Assert-GateTest ($cleanBlockedExit -eq 4) "clean unauthorized exit $cleanBlockedExit"
    $cleanBlocked = Get-Report (Join-Path $WorkRoot 'clean-blocked.json')
    Assert-GateTest ($cleanBlocked.status -eq 'BLOCKED') 'clean unauthorized status'

    $noInstallerArgs = @{
        CandidateZipPath = $candidate.Zip
        CandidateVerificationPath = $candidate.Verification
        EvidenceDirectory = $cleanRoot
        OutputPath = (Join-Path $WorkRoot 'clean-no-installer.json')
        AuthorizedDedicatedEnvironment = $true
    }
    $noInstallerExit = Invoke-ChildScript -ScriptPath $cleanGate -Values $noInstallerArgs
    Assert-GateTest ($noInstallerExit -eq 4) "clean missing installer exit $noInstallerExit"
    $noInstaller = Get-Report (Join-Path $WorkRoot 'clean-no-installer.json')
    Assert-GateTest ($noInstaller.status -eq 'BLOCKED' -and $noInstaller.reason_code -eq 'installer_missing') `
        'clean missing installer blocked reason'

    $badInstallerArgs = $cleanArgs.Clone()
    $badInstallerArgs.ExpectedInstallerSha256 = ('0' * 64)
    $badInstallerArgs.OutputPath = Join-Path $WorkRoot 'clean-bad-installer.json'
    $badInstallerExit = Invoke-ChildScript -ScriptPath $cleanGate -Values $badInstallerArgs
    Assert-GateTest ($badInstallerExit -eq 3) "clean bad installer exit $badInstallerExit"

    $cleanMismatchDoc = New-CleanStage -Candidate $candidate -Stage 'ProcessRunning'
    $cleanMismatchDoc.campaign.device_alias = 'different-device'
    [void](Write-JsonFile (Join-Path $cleanRoot 'process-running.json') $cleanMismatchDoc)
    $cleanMismatchArgs = $cleanArgs.Clone()
    $cleanMismatchArgs.OutputPath = Join-Path $WorkRoot 'clean-campaign-mismatch.json'
    $cleanMismatchExit = Invoke-ChildScript -ScriptPath $cleanGate -Values $cleanMismatchArgs
    Assert-GateTest ($cleanMismatchExit -eq 3) `
        "clean evidence mismatch exit $cleanMismatchExit"
    [void](Write-JsonFile (Join-Path $cleanRoot 'process-running.json') `
        (New-CleanStage -Candidate $candidate -Stage 'ProcessRunning'))

    $badManual = New-ManualAttestation -Candidate $candidate -InstallerSha $installerSha
    $badManual.user_data_disposition.verified = $false
    [void](Write-JsonFile $manualPath $badManual)
    $badManualArgs = $cleanArgs.Clone()
    $badManualArgs.OutputPath = Join-Path $WorkRoot 'clean-bad-manual.json'
    $badManualExit = Invoke-ChildScript -ScriptPath $cleanGate -Values $badManualArgs
    Assert-GateTest ($badManualExit -eq 3) "clean bad manual evidence exit $badManualExit"

    $passed = $true
} finally {
    if ($ownedRoot -and (Test-Path -LiteralPath $WorkRoot)) {
        $resolved = (Resolve-Path -LiteralPath $WorkRoot).Path
        $tempRoot = [IO.Path]::TrimEndingDirectorySeparator(
            [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
        ) + [IO.Path]::DirectorySeparatorChar
        if ($resolved.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase) -and
            [IO.Path]::GetFileName($resolved).StartsWith(
                'thendock-release-gate-tests-',
                [StringComparison]::Ordinal
            )) {
            Remove-Item -LiteralPath $resolved -Recurse -Force
        }
    }
}
if (-not $passed) { exit 1 }
Write-Output 'RELEASE_GATE_SYNTHETIC_TESTS_PASS'
exit 0
