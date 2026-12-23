#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$CandidateZipPath,
    [Parameter(Mandatory)][string]$CandidateVerificationPath,
    [Parameter(Mandatory)][string]$EvidenceDirectory,
    [Parameter(Mandatory)][string]$OutputPath,
    [string]$MarkdownPath = '',
    [string]$InstallerPath = '',
    [string]$ExpectedInstallerSha256 = '',
    [string]$ManualAttestationPath = '',
    [switch]$AuthorizedDedicatedEnvironment,
    [switch]$SyntheticFixtureValidation
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')

function Stop-CleanGate {
    param([string]$Code, [int]$ExitCode = 3)
    $errorRecord = [InvalidOperationException]::new($Code)
    $errorRecord.Data['gate_code'] = $Code
    throw $errorRecord
}

function Add-CleanCheck {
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

function Resolve-InputFile {
    param([string]$Path, [string]$Label)
    if ([string]::IsNullOrWhiteSpace($Path) -or $Path -eq '-' -or
        $Path.IndexOfAny([IO.Path]::GetInvalidPathChars()) -ge 0 -or
        $Path.IndexOfAny([char[]]'*?<>|') -ge 0) {
        Stop-CleanGate 'invalid_input_path' 2
    }
    $full = [IO.Path]::GetFullPath($Path)
    $root = [IO.Path]::GetPathRoot($full)
    if ([string]::IsNullOrEmpty($root) -or
        $full.TrimEnd([char[]]@('\', '/')) -eq
            $root.TrimEnd([char[]]@('\', '/')) -or
        $full.Substring($root.Length).Contains(':')) {
        Stop-CleanGate 'invalid_input_path' 2
    }
    if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
        Stop-CleanGate 'input_file_missing' 3
    }
    $item = Get-Item -LiteralPath $full -Force -ErrorAction Stop
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        Stop-CleanGate 'input_reparse_point_not_allowed' 2
    }
    return $full
}

function Resolve-InputDirectory {
    param([string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path) -or $Path -eq '-') {
        Stop-CleanGate 'invalid_input_directory' 2
    }
    $full = [IO.Path]::GetFullPath($Path)
    if (-not (Test-Path -LiteralPath $full -PathType Container)) {
        Stop-CleanGate 'evidence_directory_missing' 3
    }
    $item = Get-Item -LiteralPath $full -Force -ErrorAction Stop
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        Stop-CleanGate 'input_reparse_point_not_allowed' 2
    }
    return $full
}

function Read-Json {
    param([string]$Path)
    try {
        return ConvertFrom-JsonPreservingDates -Text (
            [IO.File]::ReadAllText($Path, [Text.Encoding]::UTF8)
        )
    } catch {
        Stop-CleanGate 'input_json_invalid' 2
    }
}

function Get-Value {
    param([AllowNull()][object]$Object, [string]$Name)
    if ($null -eq $Object) { return $null }
    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property) { return $null }
    return $property.Value
}

function Read-Campaign {
    param([object]$Object)
    $campaign = Get-Value $Object 'campaign'
    if ($null -eq $campaign) { Stop-CleanGate 'campaign_context_missing' 3 }
    $values = [ordered]@{}
    foreach ($name in @(
        'authorization_campaign_id', 'candidate_sha256', 'candidate_revision',
        'device_alias', 'module_configuration_sha256'
    )) {
        $value = Get-Value $campaign $name
        if ($null -eq $value -or [string]::IsNullOrWhiteSpace([string]$value)) {
            Stop-CleanGate 'campaign_context_invalid' 3
        }
        $values[$name] = ([string]$value).Trim()
    }
    if ($values.candidate_sha256 -notmatch '^[0-9a-fA-F]{64}$' -or
        $values.candidate_revision -notmatch '^[0-9a-fA-F]{40}$' -or
        $values.module_configuration_sha256 -notmatch '^[0-9a-fA-F]{64}$') {
        Stop-CleanGate 'campaign_context_invalid' 3
    }
    $values.candidate_sha256 = $values.candidate_sha256.ToLowerInvariant()
    $values.candidate_revision = $values.candidate_revision.ToLowerInvariant()
    $values.module_configuration_sha256 = $values.module_configuration_sha256.ToLowerInvariant()
    try {
        $values.authorization_campaign_id = Assert-SafeLabel `
            -Value $values.authorization_campaign_id -Name 'CampaignId'
        $values.device_alias = Assert-SafeLabel `
            -Value $values.device_alias -Name 'DeviceAlias'
    } catch {
        Stop-CleanGate 'campaign_context_invalid' 3
    }
    return $values
}

function Assert-SameCampaign {
    param([object]$Expected, [object]$Actual)
    foreach ($name in @(
        'authorization_campaign_id', 'candidate_sha256', 'candidate_revision',
        'device_alias', 'module_configuration_sha256'
    )) {
        if ([string]$Expected[$name] -cne [string]$Actual[$name]) {
            Stop-CleanGate 'clean_evidence_campaign_mismatch' 3
        }
    }
}

function Get-Markdown {
    param([object]$Report)
    $lines = [Collections.Generic.List[string]]::new()
    $lines.Add('# ThenDock Clean Windows 11 Acceptance Gate')
    $lines.Add('')
    $lines.Add("- Status: **$($Report.status)**")
    $lines.Add("- Real clean-machine acceptance claimed: ``$($Report.clean_windows11_acceptance_claimed.ToString().ToLowerInvariant())``")
    $lines.Add("- Candidate SHA-256: ``$($Report.candidate.sha256)``")
    $lines.Add("- Candidate revision: ``$($Report.candidate.revision)``")
    $lines.Add("- Installer SHA-256: ``$($Report.installer.sha256)``")
    $lines.Add("- Campaign: ``$($Report.campaign.authorization_campaign_id)``")
    $lines.Add("- Device alias: ``$($Report.campaign.device_alias)``")
    $lines.Add('')
    $lines.Add('| Check | Result | Observed | Expected |')
    $lines.Add('|---|---|---:|---:|')
    foreach ($check in @($Report.checks)) {
        $observed = if ($null -eq $check.observed) { 'n/a' } else { [string]$check.observed }
        $expected = if ($null -eq $check.expected) { 'n/a' } else { [string]$check.expected }
        $lines.Add("| ``$($check.name)`` | $($check.status) | $observed | $expected |")
    }
    $lines.Add('')
    $lines.Add('Only an authorized dedicated pristine Windows 11 run with a real installer, all automated stage evidence and complete manual evidence can pass. Synthetic fixture validation never constitutes clean-machine acceptance.')
    return (($lines -join "`n") + "`n")
}

function Write-CleanReport {
    param(
        [string]$Status,
        [string]$ReasonCode,
        [Collections.Generic.List[object]]$Checks,
        [object]$Candidate,
        [object]$Installer,
        [object]$Campaign,
        [bool]$Synthetic,
        [string]$ResolvedOutput,
        [string]$ResolvedMarkdown
    )
    $report = [ordered]@{
        schema_version = 1
        kind = 'thendock.windows11_clean_release_gate'
        data_origin = if ($Synthetic) { 'synthetic_fixture' } else { 'automated_harness' }
        synthetic_fixture_validation = $Synthetic
        clean_windows11_acceptance_claimed = ($Status -eq 'PASS' -and -not $Synthetic)
        status = $Status
        generated_at_utc = [DateTimeOffset]::UtcNow.ToString('o')
        reason_code = if ([string]::IsNullOrWhiteSpace($ReasonCode)) { $null } else { $ReasonCode }
        candidate = $Candidate
        installer = $Installer
        campaign = $Campaign
        checks = @($Checks)
        required_manual_steps = @(
            'pristine_windows11_image_snapshot',
            'installer_execution',
            'first_launch_and_permissions',
            'upgrade_or_data_migration',
            'selective_restore',
            'graceful_exit',
            'uninstall',
            'user_data_disposition',
            'post_uninstall_residue_check'
        )
        limitations = @(
            'This gate validates recorded evidence and does not execute an installer, uninstaller or destructive user-data action.'
            'No raw host name, username, machine identifier, filesystem path, credential or private record is copied into this report.'
            'A portable ZIP without an installer is BLOCKED for the clean Windows 11 install/upgrade/uninstall gate.'
            'Synthetic fixture validation exercises the gate contract only and can never certify a clean machine.'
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
            (Get-Markdown -Report $report),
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
            Stop-CleanGate 'output_paths_must_differ' 2
        }
    }
} catch {
    [Console]::Error.WriteLine('error: OutputPath or MarkdownPath failed validation.')
    exit 2
}

$synthetic = [bool]$SyntheticFixtureValidation
$checks = [Collections.Generic.List[object]]::new()
$candidateInfo = [ordered]@{ sha256 = $null; revision = $null; package_name = $null }
$installerInfo = [ordered]@{ sha256 = $null; present = $false }
$campaignInfo = [ordered]@{
    authorization_campaign_id = $null
    candidate_sha256 = $null
    candidate_revision = $null
    device_alias = $null
    module_configuration_sha256 = $null
}

if (-not $AuthorizedDedicatedEnvironment -and -not $synthetic) {
    Add-CleanCheck $checks 'authorized_dedicated_environment' 'blocked' $false $true `
        'Explicit authorization for a dedicated clean Windows 11 environment is required.'
    Write-CleanReport -Status 'BLOCKED' -ReasonCode 'authorized_dedicated_environment_required' `
        -Checks $checks -Candidate $candidateInfo -Installer $installerInfo `
        -Campaign $campaignInfo -Synthetic $false `
        -ResolvedOutput $resolvedOutput -ResolvedMarkdown $resolvedMarkdown
    exit 4
}

try {
    $zip = Resolve-InputFile -Path $CandidateZipPath -Label 'CandidateZipPath'
    $verificationPath = Resolve-InputFile `
        -Path $CandidateVerificationPath -Label 'CandidateVerificationPath'
    $actualSha = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    $sidecarPath = $zip + '.sha256'
    if (-not (Test-Path -LiteralPath $sidecarPath -PathType Leaf)) {
        Stop-CleanGate 'candidate_checksum_file_missing' 3
    }
    $sidecarText = ([IO.File]::ReadAllText($sidecarPath, [Text.Encoding]::UTF8)).Trim()
    if ($sidecarText -notmatch '^([0-9A-Fa-f]{64})\s+\*?(.+)$' -or
        $Matches[1].ToLowerInvariant() -cne $actualSha -or
        [IO.Path]::GetFileName($Matches[2]) -cne [IO.Path]::GetFileName($zip)) {
        Stop-CleanGate 'candidate_archive_sha256_mismatch' 3
    }
    $verification = Read-Json $verificationPath
    $doctor = Get-Value $verification 'doctor'
    if ([int](Get-Value $verification 'schema_version') -ne 1 -or
        [string](Get-Value $verification 'kind') -cne
            'thendock.windows_beta_package_verification' -or
        [string](Get-Value $verification 'status') -cne 'pass' -or
        [string](Get-Value $verification 'archive_sha256') -cne $actualSha -or
        (Get-Value $verification 'checksum_file_verified') -ne $true -or
        (Get-Value $verification 'expected_files_verified') -ne 13 -or
        [string](Get-Value $doctor 'status') -cne 'ok') {
        Stop-CleanGate 'candidate_package_verification_invalid' 3
    }
    if ($synthetic -and [string](Get-Value $verification 'data_origin') -cne 'synthetic_fixture') {
        Stop-CleanGate 'synthetic_fixture_origin_required' 3
    }
    $revision = [string](Get-Value $verification 'git_commit')
    $packageName = [string](Get-Value $verification 'package_name')
    if ($revision -notmatch '^[0-9A-Fa-f]{40}$' -or
        $packageName -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$') {
        Stop-CleanGate 'candidate_identity_invalid' 3
    }
    $candidateInfo = [ordered]@{
        sha256 = $actualSha
        revision = $revision.ToLowerInvariant()
        package_name = $packageName
    }
    Add-CleanCheck $checks 'candidate_package_verified' 'pass' $packageName `
        'package verification pass with matching hash and revision.'

    if ([string]::IsNullOrWhiteSpace($InstallerPath) -or
        [string]::IsNullOrWhiteSpace($ExpectedInstallerSha256)) {
        Add-CleanCheck $checks 'installer_required' 'blocked' $false $true `
            'The Beta ZIP is portable and is not an installer; installer execution and uninstall cannot be accepted.'
        Write-CleanReport -Status 'BLOCKED' -ReasonCode 'installer_missing' `
            -Checks $checks -Candidate $candidateInfo -Installer $installerInfo `
            -Campaign $campaignInfo -Synthetic $synthetic `
            -ResolvedOutput $resolvedOutput -ResolvedMarkdown $resolvedMarkdown
        exit 4
    }
    if ($ExpectedInstallerSha256 -notmatch '^[0-9A-Fa-f]{64}$') {
        Stop-CleanGate 'expected_installer_sha256_invalid' 2
    }
    $installer = Resolve-InputFile -Path $InstallerPath -Label 'InstallerPath'
    $actualInstallerSha = (
        Get-FileHash -LiteralPath $installer -Algorithm SHA256
    ).Hash.ToLowerInvariant()
    if ($actualInstallerSha -cne $ExpectedInstallerSha256.ToLowerInvariant()) {
        Stop-CleanGate 'installer_sha256_mismatch' 3
    }
    $installerInfo = [ordered]@{
        sha256 = $actualInstallerSha
        present = $true
    }
    Add-CleanCheck $checks 'installer_sha256' 'pass' $actualInstallerSha `
        $ExpectedInstallerSha256.ToLowerInvariant() 'Installer archive hash matched the approved value.'

    $evidenceRoot = Resolve-InputDirectory -Path $EvidenceDirectory
    $attestationPath = if ([string]::IsNullOrWhiteSpace($ManualAttestationPath)) {
        Join-Path $evidenceRoot 'manual-attestation.json'
    } else {
        $ManualAttestationPath
    }
    $attestationPath = Resolve-InputFile -Path $attestationPath -Label 'ManualAttestationPath'
    $stageFiles = [ordered]@{
        Preflight = 'preflight.json'
        InstallerIntegrity = 'installer-integrity.json'
        ProcessRunning = 'process-running.json'
        ProcessStopped = 'process-stopped.json'
        PostUninstall = 'post-uninstall.json'
    }
    $expectedOrigin = if ($synthetic) { 'synthetic_fixture' } else { 'automated_harness' }
    $campaignSet = $false
    foreach ($stage in $stageFiles.Keys) {
        $stagePath = Resolve-InputFile `
            -Path (Join-Path $evidenceRoot $stageFiles[$stage]) -Label "$stage evidence"
        $stageDoc = Read-Json $stagePath
        if ([int](Get-Value $stageDoc 'schema_version') -ne 1 -or
            [string](Get-Value $stageDoc 'kind') -cne
                'thendock.windows11_clean_acceptance_check' -or
            [string](Get-Value $stageDoc 'data_origin') -cne $expectedOrigin -or
            [string](Get-Value $stageDoc 'stage') -cne $stage -or
            [string](Get-Value $stageDoc 'status') -cne 'pass' -or
            (Get-Value $stageDoc 'authorized_dedicated_environment') -ne $true) {
            Stop-CleanGate "clean_stage_invalid:$stage" 3
        }
        $stageCampaign = Read-Campaign $stageDoc
        if (-not $campaignSet) {
            $campaignInfo = $stageCampaign
            if ($campaignInfo.candidate_sha256 -cne $actualSha -or
                $campaignInfo.candidate_revision -cne $candidateInfo.revision) {
                Stop-CleanGate 'clean_evidence_candidate_mismatch' 3
            }
            $campaignSet = $true
        } else {
            Assert-SameCampaign $campaignInfo $stageCampaign
        }
        Add-CleanCheck $checks "stage:$stage" 'pass' 'pass' 'pass' `
            'Matched campaign, stage, origin and pass status.'
    }

    $manual = Read-Json $attestationPath
    $manualExpectedOrigin = if ($synthetic) { 'synthetic_fixture' } else { 'manual_collected' }
    if ([int](Get-Value $manual 'schema_version') -ne 1 -or
        [string](Get-Value $manual 'kind') -cne
            'thendock.windows11_manual_acceptance_attestation' -or
        [string](Get-Value $manual 'data_origin') -cne $manualExpectedOrigin) {
        Stop-CleanGate 'manual_attestation_invalid' 3
    }
    $manualCampaign = Read-Campaign $manual
    if (-not $campaignSet) { Stop-CleanGate 'clean_campaign_missing' 3 }
    Assert-SameCampaign $campaignInfo $manualCampaign
    $attestedInstaller = [string](Get-Value $manual 'installer_sha256')
    if ($attestedInstaller -notmatch '^[0-9A-Fa-f]{64}$' -or
        $attestedInstaller.ToLowerInvariant() -cne $actualInstallerSha -or
        (Get-Value $manual 'pristine_windows11_image') -ne $true -or
        (Get-Value $manual 'evidence_complete') -ne $true) {
        Stop-CleanGate 'manual_acceptance_core_invalid' 3
    }
    foreach ($step in @(
        'installer_execution', 'first_launch', 'upgrade_migration',
        'selective_restore', 'graceful_exit', 'uninstall', 'post_uninstall_residue'
    )) {
        if ([string](Get-Value $manual $step) -cne 'PASS') {
            Stop-CleanGate "manual_step_not_pass:$step" 3
        }
        Add-CleanCheck $checks "manual:$step" 'pass' 'PASS' 'PASS'
    }
    $disposition = Get-Value $manual 'user_data_disposition'
    $dispositionMode = [string](Get-Value $disposition 'mode')
    if ([string](Get-Value $disposition 'status') -cne 'PASS' -or
        (Get-Value $disposition 'verified') -ne $true -or
        $dispositionMode -notin @('removed', 'retained_by_user')) {
        Stop-CleanGate 'manual_user_data_disposition_invalid' 3
    }
    Add-CleanCheck $checks 'manual:user_data_disposition' 'pass' `
        $dispositionMode 'removed|retained_by_user'

    $finalStatus = if ($synthetic) { 'SYNTHETIC_PASS' } else { 'PASS' }
    Write-CleanReport -Status $finalStatus -ReasonCode '' `
        -Checks $checks -Candidate $candidateInfo -Installer $installerInfo `
        -Campaign $campaignInfo -Synthetic $synthetic `
        -ResolvedOutput $resolvedOutput -ResolvedMarkdown $resolvedMarkdown
    Write-Output $finalStatus
    exit 0
} catch {
    $code = if ($_.Exception.Data.Contains('gate_code')) {
        [string]$_.Exception.Data['gate_code']
    } else {
        'clean_release_gate_failed'
    }
    Add-CleanCheck $checks 'clean_release_gate' 'fail' $code 'pass' `
        'Gate processing failed without accepting incomplete evidence.'
    Write-CleanReport -Status 'FAIL' -ReasonCode $code `
        -Checks $checks -Candidate $candidateInfo -Installer $installerInfo `
        -Campaign $campaignInfo -Synthetic $synthetic `
        -ResolvedOutput $resolvedOutput -ResolvedMarkdown $resolvedMarkdown
    Write-Output 'FAIL'
    exit 3
}
