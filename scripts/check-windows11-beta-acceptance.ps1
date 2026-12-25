#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet(
        'Preflight', 'InstallerIntegrity', 'ProcessRunning', 'ProcessStopped', 'PostUninstall'
    )][string]$Stage,
    [Parameter(Mandatory)][string]$OutputPath,
    [string]$InstallerPath = '',
    [string]$ExpectedInstallerSha256 = '',
    [string]$ProcessName = '',
    [string]$ExecutablePath = '',
    [string]$InstallDirectory = '',
    [string]$ProductDisplayName = '',
    [switch]$AuthorizedDedicatedEnvironment,
    [string]$CampaignId = '',
    [string]$CandidateSha256 = '',
    [string]$CandidateRevision = '',
    [string]$DeviceAlias = '',
    [string]$ModuleConfigurationSha256 = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')

try {
    $resolvedOutput = Resolve-SafeOutputPath -Path $OutputPath
} catch {
    [Console]::Error.WriteLine('error: OutputPath failed validation before checks.')
    exit 2
}
if (-not $IsWindows) {
    [Console]::Error.WriteLine('error: Windows 11 acceptance checks require Windows.')
    exit 2
}
try {
    $campaignContext = New-WindowsBetaCampaignContext `
        -CampaignId $CampaignId `
        -CandidateSha256 $CandidateSha256 `
        -CandidateRevision $CandidateRevision `
        -DeviceAlias $DeviceAlias `
        -ModuleConfigurationSha256 $ModuleConfigurationSha256 `
        -AuthorizedDedicatedEnvironment:$AuthorizedDedicatedEnvironment
} catch {
    [Console]::Error.WriteLine("error: invalid campaign context: $($_.Exception.Message)")
    exit 2
}

function New-Check {
    param(
        [string]$Name,
        [string]$Status,
        [AllowNull()][object]$Observed,
        [AllowNull()][object]$Expected,
        [string]$Requirement = 'required',
        [AllowNull()][string]$ReasonCode = $null
    )
    return [ordered]@{
        name = $Name
        status = $Status
        requirement = $Requirement
        observed = $Observed
        expected = $Expected
        reason_code = if ([string]::IsNullOrWhiteSpace($ReasonCode)) { $null } else { $ReasonCode }
    }
}

function Get-OverallCheckStatus {
    param([object[]]$Checks)
    if (@($Checks | Where-Object { $_.status -eq 'fail' }).Count -gt 0) { return 'fail' }
    if (@($Checks | Where-Object { $_.status -eq 'unknown' }).Count -gt 0) { return 'unknown' }
    if (@($Checks | Where-Object { $_.status -eq 'pass' }).Count -gt 0) { return 'pass' }
    return 'unmeasured'
}

function Get-OsCheck {
    try {
        $os = Get-CimInstance Win32_OperatingSystem -Property BuildNumber, OSArchitecture -ErrorAction Stop
        $build = [int]$os.BuildNumber
        $status = if ($build -ge 22000) { 'pass' } else { 'fail' }
        return New-Check -Name 'windows_11_build' -Status $status -Observed $build `
            -Expected '>=22000' -ReasonCode $null
    } catch {
        return New-Check -Name 'windows_11_build' -Status 'unknown' -Observed $null `
            -Expected '>=22000' -ReasonCode (Get-UnknownReason $_)
    }
}

function Get-PendingRebootCheck {
    try {
        $pending = (Test-Path -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending') -or
            (Test-Path -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired')
        $sessionKey = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey(
            'SYSTEM\CurrentControlSet\Control\Session Manager'
        )
        if ($null -eq $sessionKey) { throw 'session manager key unavailable' }
        try {
            $pendingValues = $sessionKey.GetValue(
                'PendingFileRenameOperations',
                $null,
                [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames
            )
            if ($null -ne $pendingValues -and @($pendingValues).Count -gt 0) {
                $pending = $true
            }
        } finally {
            $sessionKey.Dispose()
        }
        return New-Check -Name 'pending_reboot_clear' -Status $(if ($pending) { 'fail' } else { 'pass' }) `
            -Observed ([bool]$pending) -Expected $false
    } catch {
        return New-Check -Name 'pending_reboot_clear' -Status 'unknown' -Observed $null `
            -Expected $false -ReasonCode (Get-UnknownReason $_)
    }
}

function Get-PreflightChecks {
    $checks = [Collections.Generic.List[object]]::new()
    $checks.Add((Get-OsCheck))
    $interactive = [Environment]::UserInteractive
    $checks.Add((New-Check -Name 'interactive_session' `
        -Status $(if ($interactive) { 'pass' } else { 'fail' }) `
        -Observed $interactive -Expected $true))
    $checks.Add((Get-PendingRebootCheck))
    try {
        $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
        $principal = [Security.Principal.WindowsPrincipal]::new($identity)
        $elevated = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        $checks.Add((New-Check -Name 'elevated_session' -Status 'observed' `
            -Observed ([bool]$elevated) -Expected $null -Requirement 'informational'))
    } catch {
        $checks.Add((New-Check -Name 'elevated_session' -Status 'unknown' `
            -Observed $null -Expected $null -Requirement 'informational' `
            -ReasonCode (Get-UnknownReason $_)))
    }
    try {
        $computer = Get-CimInstance Win32_ComputerSystem `
            -Property HypervisorPresent, PartOfDomain -ErrorAction Stop
        $checks.Add((New-Check -Name 'hypervisor_present' -Status 'observed' `
            -Observed ([bool]$computer.HypervisorPresent) -Expected $null -Requirement 'informational'))
        $checks.Add((New-Check -Name 'domain_joined' -Status 'observed' `
            -Observed ([bool]$computer.PartOfDomain) -Expected $null -Requirement 'informational'))
    } catch {
        $checks.Add((New-Check -Name 'host_environment' -Status 'unknown' `
            -Observed $null -Expected $null -Requirement 'informational' `
            -ReasonCode (Get-UnknownReason $_)))
    }
    $checks.Add((New-Check -Name 'pristine_snapshot_attestation' -Status 'unmeasured' `
        -Observed $null -Expected $null -Requirement 'manual' `
        -ReasonCode 'manual_evidence_required'))
    return @($checks)
}

function Get-ProcessMatchResult {
    param([string]$WantedName, [string]$WantedPath)
    $selectorName = $WantedName
    if ([string]::IsNullOrWhiteSpace($selectorName) -and
        -not [string]::IsNullOrWhiteSpace($WantedPath)) {
        try {
            $selectorName = [IO.Path]::GetFileName($WantedPath.Replace('/', '\'))
        } catch {
            $selectorName = ''
        }
    }
    if ([string]::IsNullOrWhiteSpace($selectorName)) {
        return [pscustomobject]@{
            Status = 'unmeasured'
            Count = 0
            ReasonCode = 'process_selector_missing'
            SelectorName = $null
        }
    }
    try {
        $safeName = Get-SafeProcessName -Value $selectorName -StripExe -Name 'ProcessName'
    } catch {
        return [pscustomobject]@{
            Status = 'unknown'
            Count = 0
            ReasonCode = 'invalid_process_selector'
            SelectorName = $null
        }
    }
    $processes = @()
    try {
        $processes = @([Diagnostics.Process]::GetProcessesByName($safeName))
        $count = $processes.Count
        if (-not [string]::IsNullOrWhiteSpace($WantedPath)) {
            $wantedFull = [IO.Path]::GetFullPath($WantedPath)
            $matched = 0
            foreach ($process in $processes) {
                try {
                    $actual = $process.Path
                    if ([StringComparer]::OrdinalIgnoreCase.Equals($actual, $wantedFull)) {
                        $matched++
                    }
                } catch {
                    return [pscustomobject]@{
                        Status = 'unknown'
                        Count = $count
                        ReasonCode = Get-UnknownReason $_
                        SelectorName = $safeName
                    }
                }
            }
            $count = $matched
        }
        return [pscustomobject]@{
            Status = 'measured'
            Count = $count
            ReasonCode = $null
            SelectorName = $safeName
        }
    } catch {
        return [pscustomobject]@{
            Status = 'unknown'
            Count = 0
            ReasonCode = Get-UnknownReason $_
            SelectorName = $safeName
        }
    } finally {
        foreach ($process in $processes) {
            if ($null -ne $process) { $process.Dispose() }
        }
    }
}

function Get-InstallerIntegrityChecks {
    $checks = [Collections.Generic.List[object]]::new()
    if ([string]::IsNullOrWhiteSpace($InstallerPath) -or
        [string]::IsNullOrWhiteSpace($ExpectedInstallerSha256)) {
        $checks.Add((New-Check -Name 'installer_artifact_integrity' -Status 'unmeasured' `
            -Observed $null -Expected $true -Requirement 'manual' `
            -ReasonCode 'installer_path_or_hash_not_supplied'))
    } else {
        try {
            $full = [IO.Path]::GetFullPath($InstallerPath)
            if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
                $checks.Add((New-Check -Name 'installer_artifact_integrity' -Status 'fail' `
                    -Observed $false -Expected $true -ReasonCode 'installer_not_found'))
            } else {
                $item = Get-Item -LiteralPath $full -Force -ErrorAction Stop
                if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                    $checks.Add((New-Check -Name 'installer_artifact_integrity' -Status 'fail' `
                        -Observed $false -Expected $true -ReasonCode 'reparse_point_not_allowed'))
                } elseif ($ExpectedInstallerSha256 -notmatch '^[0-9A-Fa-f]{64}$') {
                    $checks.Add((New-Check -Name 'installer_artifact_integrity' -Status 'fail' `
                        -Observed $false -Expected $true -ReasonCode 'invalid_expected_sha256'))
                } else {
                    $actual = (Get-FileHash -LiteralPath $full -Algorithm SHA256 -ErrorAction Stop).Hash
                    $matchesExpected = [StringComparer]::OrdinalIgnoreCase.Equals(
                        $actual, $ExpectedInstallerSha256
                    )
                    $checks.Add((New-Check -Name 'installer_artifact_integrity' `
                        -Status $(if ($matchesExpected) { 'pass' } else { 'fail' }) `
                        -Observed $matchesExpected -Expected $true `
                        -ReasonCode $(if ($matchesExpected) { $null } else { 'sha256_mismatch' })))
                }
            }
        } catch {
            $checks.Add((New-Check -Name 'installer_artifact_integrity' -Status 'unknown' `
                -Observed $null -Expected $true -ReasonCode (Get-UnknownReason $_)))
        }
    }
    $checks.Add((New-Check -Name 'installer_execution' -Status 'unmeasured' `
        -Observed $null -Expected $null -Requirement 'manual' `
        -ReasonCode 'manual_install_execution_required'))
    return @($checks)
}

function Get-ProcessStateChecks {
    param([bool]$ExpectedRunning)
    $matchResult = Get-ProcessMatchResult -WantedName $ProcessName -WantedPath $ExecutablePath
    $checks = [Collections.Generic.List[object]]::new()
    $checkName = if ($ExpectedRunning) { 'process_running' } else { 'process_stopped' }
    $status = if ($matchResult.Status -eq 'unmeasured') {
        'unmeasured'
    } elseif ($matchResult.Status -ne 'measured') {
        'unknown'
    } elseif ($ExpectedRunning) {
        if ($matchResult.Count -gt 0) { 'pass' } else { 'fail' }
    } else {
        if ($matchResult.Count -eq 0) { 'pass' } else { 'fail' }
    }
    $observed = if ($matchResult.Status -eq 'measured') { $matchResult.Count } else { $null }
    $checks.Add((New-Check -Name $checkName -Status $status `
        -Observed $observed -Expected $(if ($ExpectedRunning) { '>=1' } else { '0' }) `
        -ReasonCode $matchResult.ReasonCode))
    $checks.Add((New-Check -Name $(if ($ExpectedRunning) { 'launch_timing' } else { 'graceful_exit' }) `
        -Status 'unmeasured' -Observed $null -Expected $null -Requirement 'manual' `
        -ReasonCode 'observational_check_does_not_launch_or_signal_process'))
    return @($checks)
}

function Get-PostUninstallChecks {
    $checks = [Collections.Generic.List[object]]::new()
    if ([string]::IsNullOrWhiteSpace($InstallDirectory)) {
        $checks.Add((New-Check -Name 'install_directory_absent' -Status 'unmeasured' `
            -Observed $null -Expected $false -Requirement 'manual' `
            -ReasonCode 'install_directory_not_supplied'))
    } else {
        try {
            $full = [IO.Path]::GetFullPath($InstallDirectory)
            $exists = Test-Path -LiteralPath $full
            $checks.Add((New-Check -Name 'install_directory_absent' `
                -Status $(if ($exists) { 'fail' } else { 'pass' }) `
                -Observed ([bool]$exists) -Expected $false))
        } catch {
            $checks.Add((New-Check -Name 'install_directory_absent' -Status 'unknown' `
                -Observed $null -Expected $false -ReasonCode (Get-UnknownReason $_)))
        }
    }
    if ([string]::IsNullOrWhiteSpace($ProductDisplayName)) {
        $checks.Add((New-Check -Name 'uninstall_registry_entry_absent' -Status 'unmeasured' `
            -Observed $null -Expected 0 -Requirement 'manual' `
            -ReasonCode 'product_display_name_not_supplied'))
    } else {
        try {
            $roots = @(
                'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall',
                'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall',
                'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall'
            )
            $matches = 0
            foreach ($root in $roots) {
                if (-not (Test-Path -LiteralPath $root)) { continue }
                foreach ($entry in @(Get-ChildItem -LiteralPath $root -ErrorAction Stop)) {
                    $properties = Get-ItemProperty -LiteralPath $entry.PSPath -ErrorAction Stop
                    $display = $properties.PSObject.Properties['DisplayName']
                    if ($null -ne $display -and
                        [StringComparer]::OrdinalIgnoreCase.Equals(
                            [string]$display.Value, $ProductDisplayName
                        )) {
                        $matches++
                    }
                }
            }
            $checks.Add((New-Check -Name 'uninstall_registry_entry_absent' `
                -Status $(if ($matches -eq 0) { 'pass' } else { 'fail' }) `
                -Observed $matches -Expected 0))
        } catch {
            $checks.Add((New-Check -Name 'uninstall_registry_entry_absent' -Status 'unknown' `
                -Observed $null -Expected 0 -ReasonCode (Get-UnknownReason $_)))
        }
    }
    $matchResult = Get-ProcessMatchResult -WantedName $ProcessName -WantedPath $ExecutablePath
    $processStatus = if ($matchResult.Status -eq 'unmeasured') {
        'unmeasured'
    } elseif ($matchResult.Status -ne 'measured') {
        'unknown'
    } elseif ($matchResult.Count -eq 0) {
        'pass'
    } else {
        'fail'
    }
    $observedProcesses = if ($matchResult.Status -eq 'measured') { $matchResult.Count } else { $null }
    $checks.Add((New-Check -Name 'product_process_absent' -Status $processStatus `
        -Observed $observedProcesses -Expected 0 -ReasonCode $matchResult.ReasonCode))
    $checks.Add((New-Check -Name 'uninstaller_execution' -Status 'unmeasured' `
        -Observed $null -Expected $null -Requirement 'manual' `
        -ReasonCode 'manual_uninstall_execution_required'))
    return @($checks)
}

$checks = switch ($Stage) {
    'Preflight' { Get-PreflightChecks }
    'InstallerIntegrity' { Get-InstallerIntegrityChecks }
    'ProcessRunning' { Get-ProcessStateChecks -ExpectedRunning $true }
    'ProcessStopped' { Get-ProcessStateChecks -ExpectedRunning $false }
    'PostUninstall' { Get-PostUninstallChecks }
}
$overallStatus = Get-OverallCheckStatus -Checks @($checks)
$manualSteps = @(
    'pristine_windows11_vm_snapshot'
    'installer_source_and_hash_recorded'
    'install_and_first_launch'
    'grant_required_permissions'
    'selective_restore_real_applications'
    'exit_via_ui_and_verify_no_process'
    'uninstall_via_windows'
    'post_uninstall_no_residue'
) | ForEach-Object {
    [ordered]@{ step = $_; status = 'unmeasured' }
}
$document = [ordered]@{
    schema_version = 1
    kind = 'thendock.windows11_clean_acceptance_check'
    data_origin = 'automated_harness'
    authorized_dedicated_environment = [bool]$AuthorizedDedicatedEnvironment
    campaign = $campaignContext
    stage = $Stage
    status = $overallStatus
    observed_at_utc = [DateTime]::UtcNow.ToString('o')
    clean_windows11_acceptance_claimed = $false
    manual_attestation_required = $true
    checks = @($checks)
    manual_steps = @($manualSteps)
    limitations = @(
        'This script performs passive checks and never certifies that the host is a pristine Windows 11 image.'
        'Installer execution, first launch, permissions, selective restore, graceful exit, and uninstall remain manual.'
        'A pass means only the listed automated checks passed for this invocation.'
    )
}
Write-SafeJson -ResolvedPath $resolvedOutput -Value $document
switch ($overallStatus) {
    'pass' { exit 0 }
    'fail' { exit 3 }
    default { exit 4 }
}
