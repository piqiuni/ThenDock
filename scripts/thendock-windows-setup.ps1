#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Inspect', 'Install', 'Upgrade', 'Uninstall')]
    [string]$Mode,
    [Parameter(Mandatory)][string]$InstallDirectory,
    [string]$DataDirectory = '',
    [switch]$Apply,
    [switch]$RemoveUserData,
    [string]$ConfirmDataDeletion = '',
    [switch]$SyntheticFixture,
    [string]$SyntheticRoot = '',
    [ValidateSet(
        'None', 'AfterStage', 'BeforeStateCommit',
        'BeforeStateCommitAndRollbackFailure'
    )]
    [string]$SyntheticFailurePoint = 'None',
    [string]$OutputPath = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

. (Join-Path $PSScriptRoot 'thendock-windows-installer-common.ps1')

$script:MetadataName = 'INSTALLER-METADATA.json'
$script:ManifestName = 'MANIFEST.sha256'
$script:StateName = '.thendock-install.json'
$script:TransactionName = '.thendock-install-transaction.json'
$script:DataMarkerName = '.thendock-installation-data.json'
$script:LauncherName = 'launch.ps1'
$script:CommandName = 'ThenDock.cmd'
$script:ResultKind = 'thendock.windows_installer_result'
$script:RemovalToken = 'REMOVE-THENDOCK-DATA'

function Get-ObjectProperty {
    param(
        [AllowNull()][object]$Object,
        [Parameter(Mandatory)][string]$Name
    )
    if ($null -eq $Object) { return $null }
    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property) { return $null }
    return $property.Value
}

function Assert-MetadataSchema {
    param([Parameter(Mandatory)][object]$Metadata)
    Assert-InstallerObjectFields -Value $Metadata -Code 'installer_metadata_invalid' -Expected @(
        'schema_version', 'kind', 'installer_format_version', 'installer_name',
        'package_name', 'package_version', 'target', 'platform', 'configuration',
        'package_sha256', 'package_checksum_sha256', 'package_verification_sha256',
        'git_commit', 'source_date_epoch', 'webview2_requirement',
        'recording_policy', 'user_data_policy'
    )
    if (($Metadata.schema_version -isnot [int] -and
            $Metadata.schema_version -isnot [long]) -or
        [long]$Metadata.schema_version -ne 1 -or
        $Metadata.kind -cne 'thendock.windows_installer_metadata' -or
        ($Metadata.installer_format_version -isnot [int] -and
            $Metadata.installer_format_version -isnot [long]) -or
        [long]$Metadata.installer_format_version -ne 1) {
        Stop-Installer 'installer_metadata_invalid' 'Installer metadata schema is unsupported.' 2
    }
    foreach ($name in @(
        'installer_name', 'package_name', 'package_version', 'target',
        'configuration'
    )) {
        $value = [string]$Metadata.$name
        if ([string]::IsNullOrWhiteSpace($value)) {
            Stop-Installer 'installer_metadata_invalid' 'Installer metadata contains an empty field.' 2
        }
    }
    if ($Metadata.installer_name -cnotmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$' -or
        $Metadata.package_name -cnotmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$' -or
        $Metadata.package_version -cnotmatch '^[0-9A-Za-z][0-9A-Za-z.+-]{0,63}$' -or
        $Metadata.configuration -cne 'Release' -or
        $Metadata.platform -cnotin @('windows-x64', 'windows-arm64') -or
        $Metadata.target -cnotin @(
            'x86_64-pc-windows-msvc', 'x86_64-pc-windows-gnu',
            'aarch64-pc-windows-msvc', 'aarch64-pc-windows-gnu'
        )) {
        Stop-Installer 'installer_metadata_invalid' 'Installer package identity is invalid.' 2
    }
    foreach ($name in @(
        'package_sha256', 'package_checksum_sha256',
        'package_verification_sha256'
    )) {
        if ([string]$Metadata.$name -cnotmatch '^[0-9a-f]{64}$') {
            Stop-Installer 'installer_metadata_invalid' 'Installer metadata contains an invalid SHA-256.' 2
        }
    }
    if ([string]$Metadata.git_commit -cnotmatch '^[0-9a-f]{40}$' -or
        ($Metadata.source_date_epoch -isnot [int] -and
            $Metadata.source_date_epoch -isnot [long]) -or
        [long]$Metadata.source_date_epoch -le 0) {
        Stop-Installer 'installer_metadata_invalid' 'Installer source identity is invalid.' 2
    }

    $webview = $Metadata.webview2_requirement
    Assert-InstallerObjectFields -Value $webview -Code 'installer_metadata_invalid' -Expected @(
        'required', 'distribution', 'minimum_version_policy',
        'missing_guidance', 'architecture'
    )
    if ($webview.required -isnot [bool] -or $webview.required -ne $true -or
        $webview.distribution -cne 'Microsoft Edge WebView2 Evergreen Runtime' -or
        $webview.minimum_version_policy -cne 'installed_nonzero_version' -or
        [string]::IsNullOrWhiteSpace([string]$webview.missing_guidance) -or
        $webview.architecture -cne $Metadata.platform) {
        Stop-Installer 'installer_metadata_invalid' 'Installer WebView2 prerequisite metadata is invalid.' 2
    }

    $recording = $Metadata.recording_policy
    Assert-InstallerObjectFields -Value $recording -Code 'installer_metadata_invalid' -Expected @(
        'installer_changes_consent', 'first_run_authorization_required'
    )
    if ($recording.installer_changes_consent -isnot [bool] -or
        $recording.installer_changes_consent -ne $false -or
        $recording.first_run_authorization_required -isnot [bool] -or
        $recording.first_run_authorization_required -ne $true) {
        Stop-Installer 'installer_metadata_invalid' 'Installer recording policy is invalid.' 2
    }

    $userData = $Metadata.user_data_policy
    Assert-InstallerObjectFields -Value $userData -Code 'installer_metadata_invalid' -Expected @(
        'default_uninstall_policy', 'explicit_removal_confirmation'
    )
    if ($userData.default_uninstall_policy -cne 'preserve' -or
        $userData.explicit_removal_confirmation -cne $script:RemovalToken) {
        Stop-Installer 'installer_metadata_invalid' 'Installer user-data policy is invalid.' 2
    }
}

function Get-BundleFileNames {
    param([Parameter(Mandatory)][object]$Metadata)
    return @(
        'ThenDock-Setup.ps1',
        'thendock-windows-installer-common.ps1',
        'verify-windows-beta-package.ps1',
        'windows-beta-common.ps1',
        'INSTALLER-METADATA.json',
        'package-verification.json',
        "package/$($Metadata.package_name).zip",
        "package/$($Metadata.package_name).zip.sha256",
        'MANIFEST.sha256'
    )
}

function Read-AndValidateBundle {
    param([Parameter(Mandatory)][string]$Root)
    $metadataPath = Join-Path $Root $script:MetadataName
    if (-not (Test-Path -LiteralPath $metadataPath -PathType Leaf)) {
        Stop-Installer 'installer_metadata_missing' 'Installer metadata is missing.' 2
    }
    $metadata = Read-InstallerJsonFile -Path $metadataPath -Code 'installer_metadata_invalid'
    Assert-MetadataSchema -Metadata $metadata
    $expected = @(Get-BundleFileNames -Metadata $metadata)
    [void](Assert-SafeHashManifest -Root $Root `
        -ManifestPath (Join-Path $Root $script:ManifestName) `
        -ExpectedRelativeFiles $expected -Code 'installer_manifest_invalid')
    $packagePath = Join-Path $Root "package/$($metadata.package_name).zip"
    $actualPackageHash = (Get-FileHash -LiteralPath $packagePath -Algorithm SHA256).
        Hash.ToLowerInvariant()
    if (-not [StringComparer]::Ordinal.Equals(
        $actualPackageHash,
        [string]$metadata.package_sha256
    )) {
        Stop-Installer 'installer_package_hash_mismatch' 'Bundled package SHA-256 does not match installer metadata.' 2
    }
    $verificationPath = Join-Path $Root 'package-verification.json'
    $verificationHash = (Get-FileHash -LiteralPath $verificationPath -Algorithm SHA256).
        Hash.ToLowerInvariant()
    if (-not [StringComparer]::Ordinal.Equals(
        $verificationHash,
        [string]$metadata.package_verification_sha256
    )) {
        Stop-Installer 'installer_verification_hash_mismatch' 'Bundled verification SHA-256 does not match installer metadata.' 2
    }
    $checksumPath = Join-Path $Root "package/$($metadata.package_name).zip.sha256"
    $checksumHash = (Get-FileHash -LiteralPath $checksumPath -Algorithm SHA256).
        Hash.ToLowerInvariant()
    if (-not [StringComparer]::Ordinal.Equals(
        $checksumHash,
        [string]$metadata.package_checksum_sha256
    )) {
        Stop-Installer 'installer_checksum_hash_mismatch' 'Bundled checksum SHA-256 does not match installer metadata.' 2
    }
    return [pscustomobject]@{
        Metadata = $metadata
        PackagePath = $packagePath
        ChecksumPath = $checksumPath
        VerificationPath = $verificationPath
    }
}

function Invoke-ProcessJson {
    param(
        [Parameter(Mandatory)][string]$ScriptPath,
        [Parameter(Mandatory)][string[]]$Arguments
    )
    $pwsh = Join-Path $PSHOME 'pwsh.exe'
    if (-not (Test-Path -LiteralPath $pwsh -PathType Leaf)) {
        $pwsh = Join-Path $PSHOME 'pwsh'
    }
    if (-not (Test-Path -LiteralPath $pwsh -PathType Leaf)) {
        Stop-Installer 'powershell_host_missing' 'PowerShell 7 could not be located for package verification.' 2
    }
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $pwsh
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.ArgumentList.Add('-NoProfile')
    $start.ArgumentList.Add('-File')
    $start.ArgumentList.Add($ScriptPath)
    foreach ($argument in $Arguments) {
        $start.ArgumentList.Add($argument)
    }
    try {
        $process = [Diagnostics.Process]::Start($start)
    } catch {
        Stop-Installer 'package_verifier_start_failed' 'Bundled package verifier could not be started.' 3
    }
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    $process.WaitForExit()
    $stdout = $stdoutTask.GetAwaiter().GetResult()
    [void]$stderrTask.GetAwaiter().GetResult()
    if ($process.ExitCode -ne 0) {
        Stop-Installer 'package_verification_failed' 'Bundled package verifier rejected the package.' 3
    }
    try {
        $report = $stdout | ConvertFrom-Json -Depth 32 -ErrorAction Stop
    } catch {
        Stop-Installer 'package_verification_invalid' 'Bundled package verifier did not return valid JSON.' 3
    }
    if ($null -eq $report -or $report -isnot [pscustomobject]) {
        Stop-Installer 'package_verification_invalid' 'Bundled package verification must be a JSON object.' 3
    }
    return $report
}

function Assert-VerificationReport {
    param(
        [Parameter(Mandatory)][object]$Report,
        [Parameter(Mandatory)][object]$Metadata,
        [string]$Source = 'bundled'
    )
    if ([string](Get-ObjectProperty $Report 'kind') -cne
            'thendock.windows_beta_package_verification' -or
        [string](Get-ObjectProperty $Report 'status') -ceq '' -or
        [string](Get-ObjectProperty $Report 'status') -cne 'pass' -or
        [string](Get-ObjectProperty $Report 'package_name') -cne
            [string]$Metadata.package_name -or
        [string](Get-ObjectProperty $Report 'version') -cne
            [string]$Metadata.package_version -or
        [string](Get-ObjectProperty $Report 'target') -cne [string]$Metadata.target -or
        [string](Get-ObjectProperty $Report 'platform') -cne
            [string]$Metadata.platform -or
        [string](Get-ObjectProperty $Report 'configuration') -cne
            [string]$Metadata.configuration -or
        [string](Get-ObjectProperty $Report 'git_commit') -cne
            [string]$Metadata.git_commit -or
        [string](Get-ObjectProperty $Report 'archive_sha256') -cne
            [string]$Metadata.package_sha256) {
        Stop-Installer 'package_verification_identity_mismatch' "$Source package verification does not match installer metadata." 3
    }
    $doctor = Get-ObjectProperty $Report 'doctor'
    if ($null -eq $doctor -or [string](Get-ObjectProperty $doctor 'status') -cne 'ok' -or
        [string](Get-ObjectProperty $doctor 'key_provider') -cne
            'passphrase-argon2id' -or
        [string](Get-ObjectProperty $doctor 'key_unlocked') -cne 'True' -or
        [string](Get-ObjectProperty $doctor 'schema_version') -cne '2') {
        Stop-Installer 'package_verification_identity_mismatch' "$Source package verification did not pass an isolated doctor check." 3
    }
}

function Verify-BundlePackage {
    param([Parameter(Mandatory)][object]$Bundle)
    $bundledReport = Read-InstallerJsonFile `
        -Path $Bundle.VerificationPath -Code 'package_verification_invalid'
    Assert-VerificationReport -Report $bundledReport -Metadata $Bundle.Metadata `
        -Source 'Bundled'
    $fresh = Invoke-ProcessJson -ScriptPath (Join-Path $PSScriptRoot 'verify-windows-beta-package.ps1') `
        -Arguments @(
            '-ZipPath', $Bundle.PackagePath,
            '-ChecksumPath', $Bundle.ChecksumPath,
            '-ExpectedGitCommit', [string]$Bundle.Metadata.git_commit,
            '-ExpectedPlatform', [string]$Bundle.Metadata.platform,
            '-ExpectedConfiguration', 'Release'
        )
    Assert-VerificationReport -Report $fresh -Metadata $Bundle.Metadata `
        -Source 'Fresh'
    return $fresh
}

function Get-WebView2Prerequisite {
    param([Parameter(Mandatory)][object]$Metadata)
    $hostPlatform = Get-HostInstallerPlatform
    if ($hostPlatform -cne [string]$Metadata.platform) {
        Stop-Installer 'blocked_incompatible_architecture' `
            "This installer requires $($Metadata.platform), but the host is $hostPlatform." 4
    }
    $osBuild = [Environment]::OSVersion.Version.Build
    if ($osBuild -lt 22000) {
        Stop-Installer 'blocked_windows_11_required' 'ThenDock requires Windows 11.' 4
    }
    $version = Get-InstalledWebView2RuntimeVersion
    return New-InstallerWebView2Prerequisite `
        -RuntimeVersion ([string]$version) `
        -Architecture ([string]$Metadata.platform) `
        -Guidance ([string]$Metadata.webview2_requirement.missing_guidance)
}

function Assert-ReleaseId {
    param([Parameter(Mandatory)][string]$Value)
    if ($Value -cnotmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$' -or
        $Value.Contains('..')) {
        Stop-Installer 'installation_state_invalid' 'Installation state contains an invalid release identifier.' 3
    }
}

function Get-ReleaseDirectory {
    param(
        [Parameter(Mandatory)][string]$InstallRoot,
        [Parameter(Mandatory)][string]$ReleaseId
    )
    Assert-ReleaseId -Value $ReleaseId
    $releases = Join-Path $InstallRoot 'releases'
    $path = [IO.Path]::GetFullPath((Join-Path $releases $ReleaseId))
    if (-not (Test-InstallerPathWithin -Child $path -Parent $releases)) {
        Stop-Installer 'installation_state_invalid' 'Installation state release path escapes the install root.' 3
    }
    return $path
}

function Read-InstallationState {
    param([Parameter(Mandatory)][string]$InstallRoot)
    $path = Join-Path $InstallRoot $script:StateName
    if (-not (Test-Path -LiteralPath $path)) { return $null }
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        Stop-Installer 'installation_state_invalid' 'Installation state is not a file.' 3
    }
    $state = Read-InstallerJsonFile -Path $path -Code 'installation_state_invalid'
    Assert-InstallerObjectFields -Value $state -Code 'installation_state_invalid' -Expected @(
        'schema_version', 'kind', 'product', 'installation_id', 'platform',
        'active_release', 'previous_release', 'releases', 'data_directory'
    )
    if (($state.schema_version -isnot [int] -and $state.schema_version -isnot [long]) -or
        [long]$state.schema_version -ne 1 -or
        $state.kind -cne 'thendock.windows_installation' -or
        $state.product -cne 'ThenDock' -or
        [string]$state.installation_id -cnotmatch '^[0-9a-f]{32}$' -or
        [string]$state.platform -cnotin @('windows-x64', 'windows-arm64')) {
        Stop-Installer 'installation_state_invalid' 'Installation state identity is invalid.' 3
    }
    Assert-ReleaseId -Value ([string]$state.active_release)
    if ($null -ne $state.previous_release -and
        -not [string]::IsNullOrWhiteSpace([string]$state.previous_release)) {
        Assert-ReleaseId -Value ([string]$state.previous_release)
    }
    $dataPath = [string]$state.data_directory
    if ([string]::IsNullOrWhiteSpace($dataPath) -or
        -not [IO.Path]::IsPathRooted($dataPath)) {
        Stop-Installer 'installation_state_invalid' 'Installation state data directory is invalid.' 3
    }
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $activeFound = $false
    foreach ($release in @($state.releases)) {
        if ($null -eq $release -or $release -isnot [pscustomobject]) {
            Stop-Installer 'installation_state_invalid' 'Installation state releases are invalid.' 3
        }
        Assert-InstallerObjectFields -Value $release -Code 'installation_state_invalid' -Expected @(
            'id', 'version', 'package_sha256', 'git_commit'
        )
        Assert-ReleaseId -Value ([string]$release.id)
        if (-not $seen.Add([string]$release.id) -or
            [string]$release.version -cnotmatch '^[0-9A-Za-z][0-9A-Za-z.+-]{0,63}$' -or
            [string]$release.package_sha256 -cnotmatch '^[0-9a-f]{64}$' -or
            [string]$release.git_commit -cnotmatch '^[0-9a-f]{40}$') {
            Stop-Installer 'installation_state_invalid' 'Installation state release metadata is invalid.' 3
        }
        if ([string]$release.id -ceq [string]$state.active_release) {
            $activeFound = $true
        }
    }
    if (-not $activeFound) {
        Stop-Installer 'installation_state_invalid' 'Installation state does not contain its active release.' 3
    }
    return $state
}

function New-StateReleaseEntry {
    param(
        [Parameter(Mandatory)][string]$Id,
        [Parameter(Mandatory)][object]$Metadata
    )
    return [ordered]@{
        id = $Id
        version = [string]$Metadata.package_version
        package_sha256 = [string]$Metadata.package_sha256
        git_commit = [string]$Metadata.git_commit
    }
}

function Assert-ReleaseIntegrity {
    param(
        [Parameter(Mandatory)][string]$InstallRoot,
        [Parameter(Mandatory)][string]$ReleaseId
    )
    $path = Get-ReleaseDirectory -InstallRoot $InstallRoot -ReleaseId $ReleaseId
    if (-not (Test-Path -LiteralPath $path -PathType Container)) {
        Stop-Installer 'install_release_missing' 'The active installed release is missing.' 3
    }
    $expected = @(Get-PackageExpectedFiles)
    [void](Assert-SafeHashManifest -Root $path `
        -ManifestPath (Join-Path $path 'MANIFEST.sha256') `
        -ExpectedRelativeFiles $expected -Code 'installed_release_integrity_failed')
}

function Assert-RecordedReleaseIntegrity {
    param(
        [Parameter(Mandatory)][string]$InstallRoot,
        [Parameter(Mandatory)][object]$State,
        [Parameter(Mandatory)][object]$Release
    )
    $expectedId = "$($Release.version)-$($Release.package_sha256.Substring(0, 12))"
    if ([string]$Release.id -cne $expectedId) {
        Stop-Installer 'recorded_release_untrusted' `
            'Recorded release identifier does not match its trusted package hash.' 3
    }
    Assert-ReleaseIntegrity -InstallRoot $InstallRoot -ReleaseId $expectedId
    $releasePath = Get-ReleaseDirectory -InstallRoot $InstallRoot -ReleaseId $expectedId
    $buildInfo = Read-InstallerJsonFile `
        -Path (Join-Path $releasePath 'BUILD-INFO.json') `
        -Code 'recorded_release_untrusted'
    $targetPlatform = if ([string]$buildInfo.target -like 'x86_64-pc-windows-*') {
        'windows-x64'
    } elseif ([string]$buildInfo.target -like 'aarch64-pc-windows-*') {
        'windows-arm64'
    } else {
        ''
    }
    if ([string]$buildInfo.version -cne [string]$Release.version -or
        [string]$buildInfo.git_commit -cne [string]$Release.git_commit -or
        $targetPlatform -cne [string]$State.platform) {
        Stop-Installer 'recorded_release_untrusted' `
            'Recorded release contents do not match trusted installation state.' 3
    }
}

function Get-DataMarkerPath {
    param([Parameter(Mandatory)][string]$DataRoot)
    return Join-Path $DataRoot $script:DataMarkerName
}

function Read-DataMarker {
    param([Parameter(Mandatory)][string]$DataRoot)
    $path = Get-DataMarkerPath -DataRoot $DataRoot
    if (-not (Test-Path -LiteralPath $path)) { return $null }
    $item = Get-Item -LiteralPath $path -Force -ErrorAction Stop
    if (-not $item.PSIsContainer -and
        (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
        Stop-Installer 'data_marker_invalid' 'Data directory marker cannot be a reparse point.' 3
    }
    if ($item.PSIsContainer) {
        Stop-Installer 'data_marker_invalid' 'Data directory marker is not a file.' 3
    }
    $marker = Read-InstallerJsonFile -Path $path -Code 'data_marker_invalid'
    Assert-InstallerObjectFields -Value $marker -Code 'data_marker_invalid' -Expected @(
        'schema_version', 'kind', 'product', 'installation_id'
    )
    if (($marker.schema_version -isnot [int] -and
            $marker.schema_version -isnot [long]) -or
        [long]$marker.schema_version -ne 1 -or
        $marker.kind -cne 'thendock.data_root_marker' -or
        $marker.product -cne 'ThenDock' -or
        [string]$marker.installation_id -cnotmatch '^[0-9a-f]{32}$') {
        Stop-Installer 'data_marker_invalid' 'Data directory marker is invalid.' 3
    }
    return $marker
}

function New-DataMarkerValue {
    param([Parameter(Mandatory)][string]$InstallationId)
    return [ordered]@{
        schema_version = 1
        kind = 'thendock.data_root_marker'
        product = 'ThenDock'
        installation_id = $InstallationId
    }
}

function Assert-UpgradeDataReady {
    param(
        [Parameter(Mandatory)][object]$State,
        [Parameter(Mandatory)][string]$DataRoot
    )
    if (-not (Test-Path -LiteralPath $DataRoot -PathType Container)) {
        Stop-Installer 'upgrade_data_directory_missing' `
            'Upgrade requires the existing bound data directory and will not create it.' 3
    }
    Assert-InstallerPathHasNoReparsePoint -Path $DataRoot -Code 'upgrade_data_reparse_point'
    $marker = Read-DataMarker -DataRoot $DataRoot
    if ($null -eq $marker) {
        Stop-Installer 'upgrade_data_marker_missing' `
            'Upgrade requires the trusted matching data ownership marker.' 3
    }
    if ([string]$marker.installation_id -cne [string]$State.installation_id) {
        Stop-Installer 'data_marker_installation_mismatch' `
            'Data directory belongs to another ThenDock installation.' 3
    }
    $historyPath = Join-Path $DataRoot 'context.sqlite3'
    if (-not (Test-Path -LiteralPath $historyPath -PathType Leaf)) {
        Stop-Installer 'upgrade_history_missing' `
            'Upgrade requires existing encrypted history at context.sqlite3.' 3
    }
    $historyItem = Get-Item -LiteralPath $historyPath -Force -ErrorAction Stop
    if (($historyItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or
        $historyItem.Length -le 0) {
        Stop-Installer 'upgrade_history_missing' `
            'Upgrade requires a non-empty regular encrypted history file.' 3
    }
    $configurationFound = $false
    foreach ($relativeConfig in @(
        'policy/72756e74696d652d6d6f64756c65732d7631.tdj',
        'policy/7265636f7264696e672d636f6e73656e742d7631.tdj',
        'policy/6578636c7573696f6e2d706f6c6963792d7631.tdj',
        'preferences/75692d707265666572656e6365732d7631.tdj'
    )) {
        $configurationPath = Join-Path $DataRoot $relativeConfig.Replace('/', '\')
        if (-not (Test-Path -LiteralPath $configurationPath -PathType Leaf)) { continue }
        $configurationItem = Get-Item -LiteralPath $configurationPath -Force -ErrorAction Stop
        Assert-InstallerPathHasNoReparsePoint -Path $configurationPath `
            -Code 'upgrade_config_reparse_point'
        if ($configurationItem.Length -gt 0 -and
            (($configurationItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0)) {
            $configurationFound = $true
            break
        }
    }
    if (-not $configurationFound) {
        Stop-Installer 'upgrade_configuration_missing' `
            'Upgrade requires an existing known encrypted configuration record.' 3
    }
}

function Get-LauncherScriptText {
    return @'
#Requires -Version 7.0
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath($PSScriptRoot)
$statePath = Join-Path $root '.thendock-install.json'
if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
    [Console]::Error.WriteLine('ThenDock installation state is missing.')
    exit 3
}
try {
    $state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json -ErrorAction Stop
    $id = [string]$state.active_release
    if ($id -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$' -or $id.Contains('..')) {
        throw 'invalid release id'
    }
    $releases = Join-Path $root 'releases'
    $path = [IO.Path]::GetFullPath((Join-Path $releases $id))
    $prefix = [IO.Path]::TrimEndingDirectorySeparator($releases) + [IO.Path]::DirectorySeparatorChar
    if (-not $path.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'release path escape'
    }
    $exe = Join-Path $path 'bin\thendock.exe'
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'missing executable' }
    & $exe @args
    exit $LASTEXITCODE
} catch {
    [Console]::Error.WriteLine('ThenDock installation is damaged or incomplete.')
    exit 3
}
'@
}

function Get-CommandLauncherText {
    return "@pwsh.exe -NoProfile -ExecutionPolicy Bypass -File `"%~dp0launch.ps1`" %*`r`n"
}

function Test-InstallDirectoryEmpty {
    param([Parameter(Mandatory)][string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) { return $true }
    $item = Get-Item -LiteralPath $Path -Force
    if (-not $item.PSIsContainer) { return $false }
    return @(Get-ChildItem -LiteralPath $Path -Force).Count -eq 0
}

function Initialize-InstallPlan {
    param(
        [Parameter(Mandatory)][string]$ModeName,
        [Parameter(Mandatory)][string]$InstallRoot,
        [Parameter(Mandatory)][AllowEmptyString()][string]$DataRoot
    )
    $state = Read-InstallationState -InstallRoot $InstallRoot
    if ($ModeName -ceq 'Install') {
        if ($null -ne $state) {
            Stop-Installer 'installation_already_exists' 'An existing ThenDock installation must be upgraded, not installed over.' 3
        }
        if (-not (Test-InstallDirectoryEmpty -Path $InstallRoot)) {
            Stop-Installer 'unrelated_install_directory' 'InstallDirectory is not empty and is not a ThenDock installation.' 3
        }
        if (Test-Path -LiteralPath $DataRoot) {
            $item = Get-Item -LiteralPath $DataRoot -Force
            if (-not $item.PSIsContainer -or
                @(Get-ChildItem -LiteralPath $DataRoot -Force).Count -ne 0) {
                Stop-Installer 'data_directory_not_empty' 'A fresh installation requires an absent or empty DataDirectory.' 3
            }
        }
        return
    }
    if ($ModeName -ceq 'Inspect' -and $null -eq $state) {
        return
    }
    if ($null -eq $state) {
        Stop-Installer 'installation_missing' 'No ThenDock installation state exists in InstallDirectory.' 3
    }
    if (-not [string]::IsNullOrWhiteSpace($DataRoot)) {
        if (-not [StringComparer]::OrdinalIgnoreCase.Equals(
            [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath($DataRoot)),
            [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath([string]$state.data_directory))
        )) {
            Stop-Installer 'data_directory_mismatch' 'DataDirectory does not match the directory bound to this installation.' 3
        }
    }
    if ($ModeName -ceq 'Upgrade') {
        Assert-ReleaseIntegrity -InstallRoot $InstallRoot -ReleaseId ([string]$state.active_release)
        Assert-UpgradeDataReady -State $state -DataRoot $DataRoot
    }
}

function Set-ManagedHeaderFiles {
    param([Parameter(Mandatory)][string]$InstallRoot)
    $utf8 = [Text.UTF8Encoding]::new($false)
    $launcherPath = Join-Path $InstallRoot $script:LauncherName
    $commandPath = Join-Path $InstallRoot $script:CommandName
    $created = [Collections.Generic.List[string]]::new()
    $launcherText = (Get-LauncherScriptText) + "`n"
    $commandText = Get-CommandLauncherText
    foreach ($entry in @(
        @($launcherPath, $launcherText),
        @($commandPath, $commandText)
    )) {
        $existing = $null
        $existed = Test-Path -LiteralPath $entry[0]
        if (Test-Path -LiteralPath $entry[0]) {
            $existing = Read-StrictUtf8File -Path $entry[0] -Code 'launcher_invalid'
        }
        if ($null -eq $existing -or -not [StringComparer]::Ordinal.Equals($existing, $entry[1])) {
            [IO.File]::WriteAllText($entry[0], $entry[1], $utf8)
            if (-not $existed) { $created.Add([string]$entry[0]) }
        }
    }
    return $created.ToArray()
}

function Complete-InstallTransaction {
    param(
        [Parameter(Mandatory)][string]$InstallRoot,
        [Parameter(Mandatory)][object]$Metadata,
        [AllowNull()][object]$PreviousState,
        [Parameter(Mandatory)][string]$DataRoot,
        [Parameter(Mandatory)][string]$PackagePath,
        [Parameter(Mandatory)][string]$FailurePoint
    )
    $transactionId = [guid]::NewGuid().ToString('N')
    $releaseId = "$($Metadata.package_version)-$($Metadata.package_sha256.Substring(0, 12))"
    Assert-ReleaseId -Value $releaseId
    $releasesRoot = Join-Path $InstallRoot 'releases'
    $staging = Join-Path $InstallRoot ".staging-$transactionId"
    $releasePath = Get-ReleaseDirectory -InstallRoot $InstallRoot -ReleaseId $releaseId
    $transactionPath = Join-Path $InstallRoot $script:TransactionName
    $createdInstallDirectory = -not (Test-Path -LiteralPath $InstallRoot)
    $createdReleasesDirectory = -not (Test-Path -LiteralPath $releasesRoot)
    $createdDataDirectory = $false
    $createdRelease = $false
    $wroteDataMarker = $false
    $createdHeaderFiles = @()
    $stateCommitted = $false
    $installationId = if ($null -eq $PreviousState) {
        [guid]::NewGuid().ToString('N')
    } else {
        [string]$PreviousState.installation_id
    }

    if ($null -ne $PreviousState) {
        Assert-UpgradeDataReady -State $PreviousState -DataRoot $DataRoot
    }
    [void][IO.Directory]::CreateDirectory($InstallRoot)
    Assert-ProtectedInstallerPath -Path $InstallRoot -Label 'InstallDirectory'
    Assert-InstallerPathHasNoReparsePoint -Path $InstallRoot -Code 'install_directory_reparse_point'
    $transaction = [ordered]@{
        schema_version = 1
        kind = 'thendock.windows_install_transaction'
        transaction_id = $transactionId
        installation_id = $installationId
        release_id = $releaseId
        previous_active_release = if ($null -eq $PreviousState) {
            $null
        } else {
            [string]$PreviousState.active_release
        }
    }
    try {
        Write-InstallerAtomicJson -Path $transactionPath -Value $transaction
        [void][IO.Directory]::CreateDirectory($releasesRoot)
        [void](Expand-VerifiedPackageArchive -ZipPath $PackagePath `
            -PackageName ([string]$Metadata.package_name) -DestinationRoot $staging)
        if ($FailurePoint -ceq 'AfterStage') {
            Stop-Installer 'synthetic_failure_after_stage' 'Synthetic failure was requested after staging.' 3
        }
        if (Test-Path -LiteralPath $releasePath) {
            Assert-ReleaseIntegrity -InstallRoot $InstallRoot -ReleaseId $releaseId
            Remove-InstallerOwnedTree -Root $staging -Code 'staging_cleanup_failed' | Out-Null
        } else {
            [IO.Directory]::Move($staging, $releasePath)
            $createdRelease = $true
        }
        if ($null -eq $PreviousState) {
            if (-not (Test-Path -LiteralPath $DataRoot)) {
                [void][IO.Directory]::CreateDirectory($DataRoot)
                $createdDataDirectory = $true
            }
            $dataMarker = Read-DataMarker -DataRoot $DataRoot
            if ($null -eq $dataMarker) {
                if (-not (Test-InstallDirectoryEmpty -Path $DataRoot)) {
                    Stop-Installer 'data_directory_unowned' 'Existing data directory has no trusted install marker.' 3
                }
                Write-InstallerAtomicJson -Path (Get-DataMarkerPath -DataRoot $DataRoot) `
                    -Value (New-DataMarkerValue -InstallationId $installationId)
                $wroteDataMarker = $true
            } elseif ([string]$dataMarker.installation_id -cne $installationId) {
                Stop-Installer 'data_marker_installation_mismatch' 'Data directory belongs to another ThenDock installation.' 3
            }
        }

        $createdHeaderFiles = @(Set-ManagedHeaderFiles -InstallRoot $InstallRoot)
        $newEntry = New-StateReleaseEntry -Id $releaseId -Metadata $Metadata
        $releases = [Collections.Generic.List[object]]::new()
        $releases.Add($newEntry)
        $previousRelease = $null
        if ($null -ne $PreviousState) {
            $previousRelease = [string]$PreviousState.active_release
            if ($previousRelease -cne $releaseId) {
                $oldEntry = @($PreviousState.releases) |
                    Where-Object { [string]$_.id -ceq $previousRelease } |
                    Select-Object -First 1
                if ($null -eq $oldEntry) {
                    Stop-Installer 'installation_state_invalid' 'Previous active release is absent from state.' 3
                }
                $releases.Add($oldEntry)
            } else {
                $previousRelease = $PreviousState.previous_release
                if ($null -ne $previousRelease -and
                    -not [string]::IsNullOrWhiteSpace([string]$previousRelease)) {
                    $oldPrevious = @($PreviousState.releases) |
                        Where-Object { [string]$_.id -ceq [string]$previousRelease } |
                        Select-Object -First 1
                    if ($null -eq $oldPrevious) {
                        Stop-Installer 'installation_state_invalid' `
                            'Previous release is absent from state.' 3
                    }
                    $releases.Add($oldPrevious)
                }
            }
        }
        $newState = [ordered]@{
            schema_version = 1
            kind = 'thendock.windows_installation'
            product = 'ThenDock'
            installation_id = $installationId
            platform = [string]$Metadata.platform
            active_release = $releaseId
            previous_release = $previousRelease
            releases = $releases.ToArray()
            data_directory = [IO.Path]::TrimEndingDirectorySeparator(
                [IO.Path]::GetFullPath($DataRoot)
            )
        }
        if ($FailurePoint -cin @(
            'BeforeStateCommit', 'BeforeStateCommitAndRollbackFailure'
        )) {
            Stop-Installer 'synthetic_failure_before_state_commit' 'Synthetic failure was requested before the state commit.' 3
        }
        Write-InstallerAtomicJson -Path (Join-Path $InstallRoot $script:StateName) `
            -Value $newState
        $stateCommitted = $true
    } catch {
        $caughtError = $_
        $rollbackFailures = [Collections.Generic.List[string]]::new()
        if (-not $stateCommitted) {
            if ($createdRelease -and (Test-Path -LiteralPath $releasePath)) {
                if ($FailurePoint -ceq 'BeforeStateCommitAndRollbackFailure') {
                    [void]$rollbackFailures.Add('synthetic_rollback_failure')
                } else {
                    try {
                        Remove-InstallerOwnedTree -Root $releasePath -Code 'rollback_failed' |
                            Out-Null
                    } catch {
                        [void]$rollbackFailures.Add('release_rollback_failed')
                    }
                }
            }
            if (Test-Path -LiteralPath $staging) {
                try {
                    Remove-InstallerOwnedTree -Root $staging -Code 'rollback_failed' | Out-Null
                } catch {
                    [void]$rollbackFailures.Add('staging_rollback_failed')
                }
            }
            foreach ($createdHeader in @($createdHeaderFiles)) {
                if (Test-Path -LiteralPath $createdHeader -PathType Leaf) {
                    try {
                        $item = Get-Item -LiteralPath $createdHeader -Force
                        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
                            Remove-Item -LiteralPath $createdHeader -Force -ErrorAction Stop
                        }
                    } catch {
                        [void]$rollbackFailures.Add('launcher_rollback_failed')
                    }
                }
            }
            if ($wroteDataMarker -and (Test-Path -LiteralPath $DataRoot)) {
                $marker = Get-DataMarkerPath -DataRoot $DataRoot
                if (Test-Path -LiteralPath $marker) {
                    try {
                        Remove-Item -LiteralPath $marker -Force -ErrorAction Stop
                    } catch {
                        [void]$rollbackFailures.Add('data_marker_rollback_failed')
                    }
                }
            }
            if ($createdDataDirectory -and (Test-Path -LiteralPath $DataRoot)) {
                try {
                    if (Test-InstallDirectoryEmpty -Path $DataRoot) {
                        [IO.Directory]::Delete($DataRoot, $false)
                    }
                } catch {
                    [void]$rollbackFailures.Add('data_directory_rollback_failed')
                }
            }
            if ($rollbackFailures.Count -eq 0 -and
                (Test-Path -LiteralPath $transactionPath)) {
                try {
                    Remove-Item -LiteralPath $transactionPath -Force -ErrorAction Stop
                } catch {
                    [void]$rollbackFailures.Add('transaction_rollback_failed')
                }
            }
            if ($rollbackFailures.Count -eq 0 -and $createdReleasesDirectory -and
                (Test-Path -LiteralPath $releasesRoot)) {
                try {
                    if (@(Get-ChildItem -LiteralPath $releasesRoot -Force).Count -eq 0) {
                        Remove-Item -LiteralPath $releasesRoot -Force -ErrorAction Stop
                    }
                } catch {
                    [void]$rollbackFailures.Add('release_parent_rollback_failed')
                }
            }
            if ($rollbackFailures.Count -eq 0 -and $createdInstallDirectory -and
                (Test-Path -LiteralPath $InstallRoot)) {
                try {
                    if (@(Get-ChildItem -LiteralPath $InstallRoot -Force).Count -eq 0) {
                        Remove-Item -LiteralPath $InstallRoot -Force -ErrorAction Stop
                    }
                } catch {
                    [void]$rollbackFailures.Add('install_parent_rollback_failed')
                }
            }
        }
        if ($rollbackFailures.Count -gt 0) {
            $causeCode = if (
                $caughtError.Exception.Data.Contains('InstallerCode')
            ) {
                [string]$caughtError.Exception.Data['InstallerCode']
            } else {
                'unexpected_installer_failure'
            }
            $rollbackError = [InvalidOperationException]::new(
                'Installation rollback did not complete; residue remains and requires explicit recovery.'
            )
            $rollbackError.Data['InstallerCode'] = 'rollback_incomplete'
            $rollbackError.Data['InstallerExitCode'] = 3
            $rollbackError.Data['InstallerRollbackFailures'] =
                $rollbackFailures.ToArray()
            $rollbackError.Data['InstallerCauseCode'] = $causeCode
            throw $rollbackError
        }
        throw
    }

    if (Test-Path -LiteralPath $transactionPath) {
        Remove-Item -LiteralPath $transactionPath -Force -ErrorAction Stop
    }
    $keep = @([string]$newState.active_release)
    if (-not [string]::IsNullOrWhiteSpace([string]$newState.previous_release)) {
        $keep += [string]$newState.previous_release
    }
    $trustedOldReleases = [Collections.Generic.List[object]]::new()
    if ($null -ne $PreviousState) {
        foreach ($oldRelease in @($PreviousState.releases)) {
            if ([string]$oldRelease.id -notin $keep) {
                $trustedOldReleases.Add($oldRelease)
            }
        }
    }
    $releaseCleanup = [ordered]@{
        removed_recorded_releases = 0
        preserved_unverified_releases = 0
        preserved_untracked_entries = 0
        issues = @()
    }
    $cleanupIssues = [Collections.Generic.List[string]]::new()
    foreach ($child in @(Get-ChildItem -LiteralPath $releasesRoot -Force)) {
        if ($child.Name -in $keep) { continue }
        $trusted = @($trustedOldReleases | Where-Object {
            [string]$_.id -ceq $child.Name
        }) | Select-Object -First 1
        if ($null -eq $trusted) {
            $releaseCleanup.preserved_untracked_entries++
            continue
        }
        try {
            if (-not $child.PSIsContainer) {
                Stop-Installer 'recorded_release_untrusted' `
                    'A recorded release path is no longer a directory.' 3
            }
            Assert-RecordedReleaseIntegrity -InstallRoot $InstallRoot `
                -State $PreviousState -Release $trusted
            Remove-InstallerOwnedTree -Root $child.FullName `
                -Code 'recorded_release_cleanup_failed' | Out-Null
            $releaseCleanup.removed_recorded_releases++
        } catch {
            $releaseCleanup.preserved_unverified_releases++
            if ('recorded_release_untrusted' -notin $cleanupIssues) {
                $cleanupIssues.Add('recorded_release_untrusted')
            }
        }
    }
    $releaseCleanup.issues = $cleanupIssues.ToArray()
    return [pscustomobject]@{
        State = $newState
        ReleaseId = $releaseId
        PreviousRelease = $previousRelease
        ReleaseCleanup = $releaseCleanup
    }
}

function Assert-RemovalAuthorized {
    param(
        [Parameter(Mandatory)][object]$State,
        [Parameter(Mandatory)][string]$DataRoot
    )
    if ($ConfirmDataDeletion -cne $script:RemovalToken) {
        Stop-Installer 'user_data_removal_not_confirmed' `
            'Removing user data requires the exact explicit confirmation token.' 2
    }
    $marker = Read-DataMarker -DataRoot $DataRoot
    if ($null -eq $marker -or
        [string]$marker.installation_id -cne [string]$State.installation_id) {
        Stop-Installer 'user_data_not_owned' `
            'Refusing to remove a data directory without a matching ThenDock ownership marker.' 3
    }
    Assert-ProtectedInstallerPath -Path $DataRoot -Label 'DataDirectory'
    Assert-DisjointInstallerPaths -First $InstallDirectory -Second $DataRoot
    if (Test-Path -LiteralPath $DataRoot) {
        Assert-InstallerNoReparseTree -Root $DataRoot -Code 'user_data_reparse_point'
    }
}

function Invoke-UninstallApplied {
    param(
        [Parameter(Mandatory)][object]$State,
        [Parameter(Mandatory)][string]$InstallRoot,
        [Parameter(Mandatory)][string]$DataRoot,
        [Parameter(Mandatory)][bool]$PurgeData
    )
    $releasesRoot = Join-Path $InstallRoot 'releases'
    foreach ($release in @($State.releases)) {
        $path = Get-ReleaseDirectory -InstallRoot $InstallRoot `
            -ReleaseId ([string]$release.id)
        if (Test-Path -LiteralPath $path) {
            Remove-InstallerOwnedTree -Root $path -Code 'uninstall_release_cleanup_failed' |
                Out-Null
        }
    }
    if (Test-Path -LiteralPath $releasesRoot) {
        if (@(Get-ChildItem -LiteralPath $releasesRoot -Force).Count -eq 0) {
            Remove-Item -LiteralPath $releasesRoot -Force -ErrorAction Stop
        }
    }
    foreach ($leaf in @($script:LauncherName, $script:CommandName, $script:TransactionName)) {
        $path = Join-Path $InstallRoot $leaf
        if (Test-Path -LiteralPath $path) {
            $item = Get-Item -LiteralPath $path -Force
            if ($item.PSIsContainer -or
                (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
                Stop-Installer 'uninstall_unrelated_entry' 'A managed launcher path is not a regular file.' 3
            }
            Remove-Item -LiteralPath $path -Force -ErrorAction Stop
        }
    }
    $dataRemoved = $false
    if ($PurgeData -and (Test-Path -LiteralPath $DataRoot)) {
        $dataRemoved = Remove-InstallerOwnedTree -Root $DataRoot -Code 'user_data_cleanup_failed'
    }
    $statePath = Join-Path $InstallRoot $script:StateName
    if (Test-Path -LiteralPath $statePath) {
        Remove-Item -LiteralPath $statePath -Force -ErrorAction Stop
    }
    if ((Test-InstallDirectoryEmpty -Path $InstallRoot)) {
        [IO.Directory]::Delete($InstallRoot, $false)
    }
    return [pscustomobject]@{
        ReleasesRemoved = @($State.releases).Count
        UserDataRemoved = $dataRemoved
    }
}

function New-BaseResult {
    param(
        [Parameter(Mandatory)][string]$Status,
        [AllowNull()][object]$Metadata
    )
    $result = [ordered]@{
        schema_version = 1
        kind = $script:ResultKind
        status = $Status
        mode = $Mode
        apply_requested = [bool]$Apply
        applied = $false
        installer_name = if ($null -eq $Metadata) { $null } else {
            [string]$Metadata.installer_name
        }
        package = if ($null -eq $Metadata) { $null } else {
            [ordered]@{
                name = [string]$Metadata.package_name
                version = [string]$Metadata.package_version
                platform = [string]$Metadata.platform
                sha256 = [string]$Metadata.package_sha256
                git_commit = [string]$Metadata.git_commit
            }
        }
        recording_authorization_changed = $false
        first_run_authorization_required = $true
        real_clean_machine_acceptance_claimed = $false
        limitations = @(
            'Installer execution and synthetic fixtures do not establish clean Windows 11 acceptance.'
            'The installer never grants recording consent.'
        )
    }
    return $result
}

function Invoke-Setup {
    if ($SyntheticFailurePoint -cne 'None' -and -not $SyntheticFixture) {
        Stop-Installer 'invalid_synthetic_option' `
            'Synthetic failure injection is only permitted with SyntheticFixture.' 2
    }
    if (-not $SyntheticFixture -and
        -not [string]::IsNullOrWhiteSpace($SyntheticRoot)) {
        Stop-Installer 'invalid_synthetic_option' `
            'SyntheticRoot is only permitted with SyntheticFixture.' 2
    }
    $resolvedSyntheticRoot = $null
    if ($SyntheticFixture) {
        if ([string]::IsNullOrWhiteSpace($SyntheticRoot)) {
            Stop-Installer 'synthetic_root_required' `
                'SyntheticFixture requires an existing unique SyntheticRoot under the system temporary directory.' 2
        }
        $resolvedSyntheticRoot = Assert-InstallerSyntheticRoot -Root $SyntheticRoot
        if (-not [string]::IsNullOrWhiteSpace($OutputPath)) {
            $candidateOutput = [IO.Path]::GetFullPath($OutputPath)
            Assert-InstallerPathWithinSyntheticRoot -Path $candidateOutput `
                -SyntheticRoot $resolvedSyntheticRoot -Label 'OutputPath'
        }
    }
    $installRoot = Resolve-InstallerAbsolutePath -Path $InstallDirectory `
        -Label 'InstallDirectory'
    Assert-ProtectedInstallerPath -Path $installRoot -Label 'InstallDirectory'
    if ($SyntheticFixture) {
        Assert-InstallerPathWithinSyntheticRoot -Path $installRoot `
            -SyntheticRoot $resolvedSyntheticRoot -Label 'InstallDirectory'
    }
    if ($Mode -in @('Install', 'Upgrade', 'Uninstall') -and
        [string]::IsNullOrWhiteSpace($DataDirectory)) {
        Stop-Installer 'data_directory_required' `
            'DataDirectory is required for install, upgrade and uninstall.' 2
    }
    $dataRoot = if ([string]::IsNullOrWhiteSpace($DataDirectory)) {
        ''
    } else {
        Resolve-InstallerAbsolutePath -Path $DataDirectory -Label 'DataDirectory'
    }
    if (-not [string]::IsNullOrWhiteSpace($dataRoot)) {
        Assert-ProtectedInstallerPath -Path $dataRoot -Label 'DataDirectory'
        Assert-DisjointInstallerPaths -First $installRoot -Second $dataRoot
        if ($SyntheticFixture) {
            Assert-InstallerPathWithinSyntheticRoot -Path $dataRoot `
                -SyntheticRoot $resolvedSyntheticRoot -Label 'DataDirectory'
        }
    }

    if ($Mode -ceq 'Uninstall') {
        $state = Read-InstallationState -InstallRoot $installRoot
        if ($null -eq $state) {
            Stop-Installer 'installation_missing' `
                'No ThenDock installation state exists in InstallDirectory.' 3
        }
        if ($RemoveUserData) {
            Assert-RemovalAuthorized -State $state -DataRoot $dataRoot
        }
        $result = New-BaseResult -Status 'planned' -Metadata $null
        $result['user_data_policy'] = if ($RemoveUserData) {
            'explicit_remove_after_confirmation'
        } else {
            'preserve'
        }
        $result['user_data_removed'] = $false
        if (-not $Apply) {
            $result['would_apply'] = $true
            return [pscustomobject]@{ Result = $result; ExitCode = 0 }
        }
        $uninstall = Invoke-UninstallApplied -State $state -InstallRoot $installRoot `
            -DataRoot $dataRoot -PurgeData ([bool]$RemoveUserData)
        $result.status = 'applied'
        $result.applied = $true
        $result.user_data_removed = [bool]$uninstall.UserDataRemoved
        $result.would_apply = $null
        return [pscustomobject]@{ Result = $result; ExitCode = 0 }
    }

    $bundle = Read-AndValidateBundle -Root $PSScriptRoot
    $metadata = $bundle.Metadata
    [void](Verify-BundlePackage -Bundle $bundle)
    $webview = Get-WebView2Prerequisite -Metadata $metadata
    Initialize-InstallPlan -ModeName $Mode -InstallRoot $installRoot -DataRoot $dataRoot
    $result = New-BaseResult -Status 'inspected' -Metadata $metadata
    $result['webview2_prerequisite'] = $webview
    $result['user_data_policy'] = if ($Mode -ceq 'Install') {
        'fresh_empty_directory_required'
    } else {
        'preserve_on_upgrade'
    }
    $result['user_data_preserved'] = $true
    $result['user_data_removed'] = $false
    $result['would_apply'] = $false
    if ($webview.status -ne 'present') {
        Stop-Installer 'blocked_webview2_runtime_missing' `
            "$([string]$webview.guidance)" 4
    }
    if ($Mode -ceq 'Inspect' -or -not $Apply) {
        if ($Mode -ceq 'Install' -or $Mode -ceq 'Upgrade') {
            $result.status = 'planned'
            $result.would_apply = $true
        }
        return [pscustomobject]@{ Result = $result; ExitCode = 0 }
    }

    $previous = Read-InstallationState -InstallRoot $installRoot
    $transaction = Complete-InstallTransaction -InstallRoot $installRoot `
        -Metadata $metadata -PreviousState $previous -DataRoot $dataRoot `
        -PackagePath $bundle.PackagePath -FailurePoint $SyntheticFailurePoint
    $result.status = 'applied'
    $result.applied = $true
    $result.would_apply = $null
    $result['active_release'] = [string]$transaction.ReleaseId
    $result['previous_release'] = if ($null -eq $transaction.PreviousRelease) {
        $null
    } else {
        [string]$transaction.PreviousRelease
    }
    $result['release_cleanup'] = $transaction.ReleaseCleanup
    return [pscustomobject]@{ Result = $result; ExitCode = 0 }
}

$exitCode = 1
$result = $null
try {
    if (-not $IsWindows -and $env:OS -ne 'Windows_NT') {
        Stop-Installer 'windows_only' 'ThenDock Windows installer requires Windows.' 2
    }
    $invocation = Invoke-Setup
    $result = $invocation.Result
    $exitCode = [int]$invocation.ExitCode
} catch {
    $code = 'installer_failed'
    $message = 'Installer failed while processing local inputs.'
    $exitCode = 1
    if ($_.Exception.Data.Contains('InstallerCode')) {
        $code = [string]$_.Exception.Data['InstallerCode']
        $exitCode = [int]$_.Exception.Data['InstallerExitCode']
        $message = [string]$_.Exception.Message
    }
    $status = if ($exitCode -eq 4) { 'blocked' } else { 'fail' }
    $result = [ordered]@{
        schema_version = 1
        kind = $script:ResultKind
        status = $status
        mode = $Mode
        apply_requested = [bool]$Apply
        applied = $false
        error_code = $code
        error = $message
        recording_authorization_changed = $false
        first_run_authorization_required = $true
        real_clean_machine_acceptance_claimed = $false
        limitations = @(
            'Installer execution and synthetic fixtures do not establish clean Windows 11 acceptance.'
            'The installer never grants recording consent.'
        )
    }
    if ($_.Exception.Data.Contains('InstallerRollbackFailures')) {
        $result['rollback_failures'] = @(
            $_.Exception.Data['InstallerRollbackFailures']
        )
    }
    if ($_.Exception.Data.Contains('InstallerCauseCode')) {
        $result['rollback_cause_code'] =
            [string]$_.Exception.Data['InstallerCauseCode']
    }
}

if (-not [string]::IsNullOrWhiteSpace($OutputPath)) {
    try {
        $outputPath = [IO.Path]::GetFullPath($OutputPath)
        $parent = Split-Path -Parent $outputPath
        if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
            [void][IO.Directory]::CreateDirectory($parent)
        }
        Assert-InstallerPathHasNoReparsePoint -Path $parent -Code 'output_reparse_point'
        [IO.File]::WriteAllText(
            $outputPath,
            (($result | ConvertTo-Json -Depth 16) + "`n"),
            [Text.UTF8Encoding]::new($false)
        )
    } catch {
        $exitCode = 2
    }
}
$result | ConvertTo-Json -Depth 16
exit $exitCode
