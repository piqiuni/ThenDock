#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageZipPath,
    [string]$PackageChecksumPath = '',
    [Parameter(Mandatory)][string]$ExpectedGitCommit,
    [ValidateSet('', 'windows-x64', 'windows-arm64')]
    [string]$ExpectedPlatform = '',
    [Parameter(Mandatory)][string]$OutputDirectory,
    [switch]$SyntheticFixture,
    [string]$SyntheticRoot = '',
    [string]$VerifierPath = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

. (Join-Path $PSScriptRoot 'thendock-windows-installer-common.ps1')

function Invoke-VerifierJson {
    param(
        [Parameter(Mandatory)][string]$ScriptPath,
        [Parameter(Mandatory)][string[]]$Arguments
    )
    $pwsh = Join-Path $PSHOME 'pwsh.exe'
    if (-not (Test-Path -LiteralPath $pwsh -PathType Leaf)) {
        $pwsh = Join-Path $PSHOME 'pwsh'
    }
    if (-not (Test-Path -LiteralPath $pwsh -PathType Leaf)) {
        Stop-Installer 'powershell_host_missing' 'PowerShell 7 could not be located.' 2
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
    foreach ($argument in $Arguments) { $start.ArgumentList.Add($argument) }
    $process = [Diagnostics.Process]::Start($start)
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    $process.WaitForExit()
    $stdout = $stdoutTask.GetAwaiter().GetResult()
    [void]$stderrTask.GetAwaiter().GetResult()
    if ($process.ExitCode -ne 0) {
        Stop-Installer 'package_verification_failed' `
            'Package verifier rejected the candidate archive.' 3
    }
    try {
        $report = $stdout | ConvertFrom-Json -Depth 32 -ErrorAction Stop
    } catch {
        Stop-Installer 'package_verification_invalid' `
            'Package verifier did not return valid JSON.' 3
    }
    if ($null -eq $report -or $report -isnot [pscustomobject]) {
        Stop-Installer 'package_verification_invalid' `
            'Package verifier output must be a JSON object.' 3
    }
    return [pscustomobject]@{
        Report = $report
        Text = $stdout.TrimEnd("`r", "`n") + "`n"
    }
}

function Assert-VerifierReport {
    param(
        [Parameter(Mandatory)][object]$Report,
        [Parameter(Mandatory)][string]$PackageName,
        [Parameter(Mandatory)][string]$ArchiveSha256,
        [Parameter(Mandatory)][string]$ExpectedCommit
    )
    if ($Report.kind -cne 'thendock.windows_beta_package_verification' -or
        $Report.status -cne 'pass' -or
        [string]$Report.package_name -cne $PackageName -or
        [string]$Report.archive_sha256 -cne $ArchiveSha256 -or
        [string]$Report.git_commit -cne $ExpectedCommit -or
        [string]$Report.configuration -cne 'Release' -or
        [string]$Report.platform -cnotin @('windows-x64', 'windows-arm64') -or
        [long]$Report.archive_entries_verified -ne 13 -or
        [long]$Report.expected_files_verified -ne 13 -or
        [long]$Report.executables_verified -ne 5 -or
        [long]$Report.manifest_entries_verified -ne 12 -or
        $Report.doctor.status -cne 'ok' -or
        [long]$Report.doctor.schema_version -ne 2 -or
        $Report.not_full_beta_acceptance -isnot [bool] -or
        $Report.not_full_beta_acceptance -ne $true) {
        Stop-Installer 'package_verification_contract_mismatch' `
            'Package verification report does not satisfy the installer input contract.' 3
    }
    if ($ExpectedPlatform -cne '' -and
        [string]$Report.platform -cne $ExpectedPlatform) {
        Stop-Installer 'package_verification_platform_mismatch' `
            'Package platform does not match ExpectedPlatform.' 3
    }
}

function Assert-ChecksumSidecar {
    param(
        [Parameter(Mandatory)][string]$ArchivePath,
        [Parameter(Mandatory)][string]$ChecksumPath,
        [Parameter(Mandatory)][string]$ExpectedSha256
    )
    $text = Read-StrictUtf8File -Path $ChecksumPath -Code 'checksum_file_invalid'
    $body = [regex]::Replace($text, '(?:\r?\n)+$', '')
    if ([string]::IsNullOrWhiteSpace($body) -or $body -match '[\r\n]') {
        Stop-Installer 'checksum_file_invalid' `
            'Checksum sidecar must contain exactly one record.' 2
    }
    $match = [regex]::Match(
        $body,
        '^([0-9A-Fa-f]{64})  ([^\\/:*?"<>|\r\n]+)$'
    )
    if (-not $match.Success -or
        $match.Groups[2].Value -cne [IO.Path]::GetFileName($ArchivePath) -or
        -not [StringComparer]::Ordinal.Equals(
            $match.Groups[1].Value.ToLowerInvariant(),
            $ExpectedSha256
        )) {
        Stop-Installer 'checksum_file_invalid' `
            'Checksum sidecar does not bind the candidate archive.' 2
    }
}

function Read-BuildInfoFromPackage {
    param(
        [Parameter(Mandatory)][string]$ArchivePath,
        [Parameter(Mandatory)][string]$PackageName
    )
    Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop
    $archive = [IO.Compression.ZipFile]::OpenRead($ArchivePath)
    try {
        $entryName = "$PackageName/BUILD-INFO.json"
        $matches = @($archive.Entries | Where-Object { $_.FullName -ceq $entryName })
        if ($matches.Count -ne 1 -or [string]::IsNullOrEmpty($matches[0].FullName)) {
            Stop-Installer 'build_info_missing' `
                'Candidate archive does not contain exactly one BUILD-INFO.json.' 2
        }
        $reader = [IO.StreamReader]::new(
            $matches[0].Open(),
            [Text.UTF8Encoding]::new($false, $true)
        )
        try {
            $text = $reader.ReadToEnd()
        } finally {
            $reader.Dispose()
        }
        $info = $text | ConvertFrom-Json -Depth 16 -ErrorAction Stop
    } catch {
        Stop-Installer 'build_info_invalid' 'BUILD-INFO.json is invalid.' 2
    } finally {
        $archive.Dispose()
    }
    if ($info.schema_version -ne 1 -or
        [string]$info.package_name -cne $PackageName -or
        [string]$info.git_commit -cnotmatch '^[0-9a-f]{40}$' -or
        ($info.source_date_epoch -isnot [int] -and
            $info.source_date_epoch -isnot [long]) -or
        [long]$info.source_date_epoch -le 0 -or
        $info.includes_demo_entrypoints -ne $false -or
        $info.includes_encrypted_runtime -ne $true) {
        Stop-Installer 'build_info_invalid' `
            'BUILD-INFO.json does not satisfy the installer identity contract.' 2
    }
    return $info
}

function Write-Utf8File {
    param([Parameter(Mandatory)][string]$Path, [Parameter(Mandatory)][string]$Text)
    [IO.File]::WriteAllText($Path, $Text, [Text.UTF8Encoding]::new($false))
}

function New-DeterministicArchive {
    param(
        [Parameter(Mandatory)][string]$PackageRoot,
        [Parameter(Mandatory)][string]$RootName,
        [Parameter(Mandatory)][string]$ArchivePath,
        [Parameter(Mandatory)][DateTimeOffset]$Timestamp
    )
    $stream = [IO.File]::Open(
        $ArchivePath,
        [IO.FileMode]::CreateNew,
        [IO.FileAccess]::ReadWrite,
        [IO.FileShare]::None
    )
    try {
        $zip = [IO.Compression.ZipArchive]::new(
            $stream,
            [IO.Compression.ZipArchiveMode]::Create,
            $false,
            [Text.Encoding]::UTF8
        )
        try {
            $files = @(Get-ChildItem -LiteralPath $PackageRoot -Recurse -File -Force |
                Sort-Object { [IO.Path]::GetRelativePath($PackageRoot, $_.FullName) })
            foreach ($file in $files) {
                $relative = [IO.Path]::GetRelativePath($PackageRoot, $file.FullName).
                    Replace('\', '/')
                $entry = $zip.CreateEntry(
                    "$RootName/$relative",
                    [IO.Compression.CompressionLevel]::Optimal
                )
                $entry.LastWriteTime = $Timestamp
                $input = [IO.File]::OpenRead($file.FullName)
                try {
                    $output = $entry.Open()
                    try { $input.CopyTo($output) } finally { $output.Dispose() }
                } finally {
                    $input.Dispose()
                }
            }
        } finally {
            $zip.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
}

$staging = $null
$archiveTemp = $null
$exitCode = 1
$result = $null
try {
    if (-not $IsWindows -and $env:OS -ne 'Windows_NT') {
        Stop-Installer 'windows_only' 'Windows installer bundle creation requires Windows.' 2
    }
    if ($ExpectedGitCommit -cnotmatch '^[0-9a-fA-F]{40}$') {
        Stop-Installer 'invalid_commit_argument' `
            'ExpectedGitCommit must contain 40 hexadecimal characters.' 2
    }
    $expectedCommit = $ExpectedGitCommit.ToLowerInvariant()
    if (-not $SyntheticFixture -and
        -not [string]::IsNullOrWhiteSpace($VerifierPath)) {
        Stop-Installer 'invalid_synthetic_option' `
            'VerifierPath override is only allowed with SyntheticFixture.' 2
    }
    if (-not $SyntheticFixture -and
        -not [string]::IsNullOrWhiteSpace($SyntheticRoot)) {
        Stop-Installer 'invalid_synthetic_option' `
            'SyntheticRoot is only allowed with SyntheticFixture.' 2
    }
    $resolvedSyntheticRoot = $null
    if ($SyntheticFixture) {
        if ([string]::IsNullOrWhiteSpace($SyntheticRoot)) {
            Stop-Installer 'synthetic_root_required' `
                'SyntheticFixture requires a unique run-owned SyntheticRoot.' 2
        }
        $resolvedSyntheticRoot = Assert-InstallerSyntheticRoot -Root $SyntheticRoot
    }
    $zipPath = Resolve-InstallerAbsolutePath -Path $PackageZipPath `
        -Label 'PackageZipPath' -AllowExistingFile -MustExist
    if ([IO.Path]::GetExtension($zipPath) -ine '.zip') {
        Stop-Installer 'invalid_path_argument' 'PackageZipPath must name a zip archive.' 2
    }
    $checksumPath = if ([string]::IsNullOrWhiteSpace($PackageChecksumPath)) {
        Resolve-InstallerAbsolutePath -Path ($zipPath + '.sha256') `
            -Label 'PackageChecksumPath' -AllowExistingFile -MustExist
    } else {
        Resolve-InstallerAbsolutePath -Path $PackageChecksumPath `
            -Label 'PackageChecksumPath' -AllowExistingFile -MustExist
    }
    $outputRoot = Resolve-InstallerAbsolutePath -Path $OutputDirectory `
        -Label 'OutputDirectory'
    if ($SyntheticFixture) {
        foreach ($syntheticPath in @(
            @($zipPath, 'PackageZipPath'),
            @($checksumPath, 'PackageChecksumPath'),
            @($outputRoot, 'OutputDirectory')
        )) {
            Assert-InstallerPathWithinSyntheticRoot -Path $syntheticPath[0] `
                -SyntheticRoot $resolvedSyntheticRoot -Label $syntheticPath[1]
        }
    }
    $packageName = [IO.Path]::GetFileNameWithoutExtension($zipPath)
    if ($packageName -cnotmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$') {
        Stop-Installer 'archive_name_invalid' 'Candidate package name is unsafe.' 2
    }
    $archiveHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).
        Hash.ToLowerInvariant()
    Assert-ChecksumSidecar -ArchivePath $zipPath -ChecksumPath $checksumPath `
        -ExpectedSha256 $archiveHash

    $verifier = if ($SyntheticFixture -and
        -not [string]::IsNullOrWhiteSpace($VerifierPath)) {
        Resolve-InstallerAbsolutePath -Path $VerifierPath `
            -Label 'VerifierPath' -AllowExistingFile -MustExist
    } else {
        Join-Path $PSScriptRoot 'verify-windows-beta-package.ps1'
    }
    if ($SyntheticFixture) {
        Assert-InstallerPathWithinSyntheticRoot -Path $verifier `
            -SyntheticRoot $resolvedSyntheticRoot -Label 'VerifierPath'
    }
    $verifierArguments = @(
        '-ZipPath', $zipPath,
        '-ChecksumPath', $checksumPath,
        '-ExpectedGitCommit', $expectedCommit,
        '-ExpectedConfiguration', 'Release'
    )
    if (-not [string]::IsNullOrWhiteSpace($ExpectedPlatform)) {
        $verifierArguments += @('-ExpectedPlatform', $ExpectedPlatform)
    }
    $verification = Invoke-VerifierJson -ScriptPath $verifier `
        -Arguments $verifierArguments
    Assert-VerifierReport -Report $verification.Report -PackageName $packageName `
        -ArchiveSha256 $archiveHash -ExpectedCommit $expectedCommit
    $buildInfo = Read-BuildInfoFromPackage -ArchivePath $zipPath `
        -PackageName $packageName
    if ([string]$verification.Report.version -cne [string]$buildInfo.version -or
        [string]$verification.Report.target -cne [string]$buildInfo.target) {
        Stop-Installer 'package_verification_identity_mismatch' `
            'Verifier output and BUILD-INFO.json disagree.' 3
    }
    $platform = [string]$verification.Report.platform
    $installerName = "ThenDock-Installer-$($buildInfo.version)-$platform"

    if (-not (Test-Path -LiteralPath $outputRoot)) {
        [void][IO.Directory]::CreateDirectory($outputRoot)
    }
    Assert-InstallerPathHasNoReparsePoint -Path $outputRoot -Code 'output_reparse_point'
    $staging = Join-Path $outputRoot (
        '.installer-build-' + [guid]::NewGuid().ToString('N')
    )
    $bundleRoot = Join-Path $staging $installerName
    $packageRoot = Join-Path $bundleRoot 'package'
    [void][IO.Directory]::CreateDirectory($packageRoot)
    $packageCheckRoot = Join-Path $staging 'package-check'
    [void](Expand-VerifiedPackageArchive -ZipPath $zipPath `
        -PackageName $packageName -DestinationRoot $packageCheckRoot)

    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'thendock-windows-setup.ps1') `
        -Destination (Join-Path $bundleRoot 'ThenDock-Setup.ps1')
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'thendock-windows-installer-common.ps1') `
        -Destination (Join-Path $bundleRoot 'thendock-windows-installer-common.ps1')
    Copy-Item -LiteralPath $verifier `
        -Destination (Join-Path $bundleRoot 'verify-windows-beta-package.ps1')
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'windows-beta-common.ps1') `
        -Destination (Join-Path $bundleRoot 'windows-beta-common.ps1')
    Copy-Item -LiteralPath $zipPath `
        -Destination (Join-Path $packageRoot "$packageName.zip")
    Copy-Item -LiteralPath $checksumPath `
        -Destination (Join-Path $packageRoot "$packageName.zip.sha256")
    Write-Utf8File -Path (Join-Path $bundleRoot 'package-verification.json') `
        -Text $verification.Text
    $verificationHash = (Get-FileHash -LiteralPath `
        (Join-Path $bundleRoot 'package-verification.json') -Algorithm SHA256).
        Hash.ToLowerInvariant()
    $checksumHash = (Get-FileHash -LiteralPath `
        (Join-Path $packageRoot "$packageName.zip.sha256") -Algorithm SHA256).
        Hash.ToLowerInvariant()
    $metadata = [ordered]@{
        schema_version = 1
        kind = 'thendock.windows_installer_metadata'
        installer_format_version = 1
        installer_name = $installerName
        package_name = $packageName
        package_version = [string]$buildInfo.version
        target = [string]$buildInfo.target
        platform = $platform
        configuration = 'Release'
        package_sha256 = $archiveHash
        package_checksum_sha256 = $checksumHash
        package_verification_sha256 = $verificationHash
        git_commit = [string]$buildInfo.git_commit
        source_date_epoch = [long]$buildInfo.source_date_epoch
        webview2_requirement = [ordered]@{
            required = $true
            distribution = 'Microsoft Edge WebView2 Evergreen Runtime'
            minimum_version_policy = 'installed_nonzero_version'
            missing_guidance = "Install the Microsoft Edge WebView2 Evergreen Runtime for $platform, then rerun the installer. The installer does not continue without it."
            architecture = $platform
        }
        recording_policy = [ordered]@{
            installer_changes_consent = $false
            first_run_authorization_required = $true
        }
        user_data_policy = [ordered]@{
            default_uninstall_policy = 'preserve'
            explicit_removal_confirmation = 'REMOVE-THENDOCK-DATA'
        }
    }
    Write-Utf8File -Path (Join-Path $bundleRoot 'INSTALLER-METADATA.json') `
        -Text ((($metadata | ConvertTo-Json -Depth 16) + "`n"))

    $bundleFiles = @(Get-ChildItem -LiteralPath $bundleRoot -Recurse -File -Force |
        Sort-Object { [IO.Path]::GetRelativePath($bundleRoot, $_.FullName) })
    $manifestLines = foreach ($file in $bundleFiles) {
        $relative = [IO.Path]::GetRelativePath($bundleRoot, $file.FullName).
            Replace('\', '/')
        $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).
            Hash.ToLowerInvariant()
        "$hash  $relative"
    }
    Write-Utf8File -Path (Join-Path $bundleRoot 'MANIFEST.sha256') `
        -Text (($manifestLines -join "`n") + "`n")

    $finalArchive = Join-Path $outputRoot "$installerName.zip"
    $archiveTemp = Join-Path $outputRoot (
        '.installer-archive-' + [guid]::NewGuid().ToString('N') + '.tmp'
    )
    $timestamp = [DateTimeOffset]::FromUnixTimeSeconds(
        [long]$buildInfo.source_date_epoch
    )
    New-DeterministicArchive -PackageRoot $bundleRoot -RootName $installerName `
        -ArchivePath $archiveTemp -Timestamp $timestamp
    $archiveDigest = (Get-FileHash -LiteralPath $archiveTemp -Algorithm SHA256).
        Hash.ToLowerInvariant()
    [IO.File]::Move($archiveTemp, $finalArchive, $true)
    $archiveTemp = $null
    $checksumText = "$archiveDigest  $([IO.Path]::GetFileName($finalArchive))`n"
    Write-Utf8File -Path "$finalArchive.sha256" -Text $checksumText

    $result = [ordered]@{
        schema_version = 1
        kind = 'thendock.windows_installer_build'
        status = 'pass'
        installer_name = $installerName
        archive = $finalArchive
        archive_sha256 = $archiveDigest
        checksum_file = "$finalArchive.sha256"
        package_name = $packageName
        package_sha256 = $archiveHash
        package_version = [string]$buildInfo.version
        target = [string]$buildInfo.target
        platform = $platform
        git_commit = [string]$buildInfo.git_commit
        manifest_entries = $bundleFiles.Count
        recording_authorization_changed = $false
        real_clean_machine_acceptance_claimed = $false
        not_clean_machine_acceptance = $true
    }
    $exitCode = 0
} catch {
    $result = [ordered]@{
        schema_version = 1
        kind = 'thendock.windows_installer_build'
        status = 'fail'
        error_code = if ($_.Exception.Data.Contains('InstallerCode')) {
            [string]$_.Exception.Data['InstallerCode']
        } else {
            'installer_build_failed'
        }
        error = if ($_.Exception.Data.Contains('InstallerCode')) {
            [string]$_.Exception.Message
        } else {
            'Installer bundle could not be built.'
        }
        recording_authorization_changed = $false
        real_clean_machine_acceptance_claimed = $false
    }
    $exitCode = if ($_.Exception.Data.Contains('InstallerExitCode')) {
        [int]$_.Exception.Data['InstallerExitCode']
    } else {
        1
    }
} finally {
    if ($null -ne $archiveTemp -and (Test-Path -LiteralPath $archiveTemp)) {
        Remove-Item -LiteralPath $archiveTemp -Force -ErrorAction SilentlyContinue
    }
    if ($null -ne $staging -and (Test-Path -LiteralPath $staging)) {
        try {
            Remove-InstallerOwnedTree -Root $staging -Code 'build_cleanup_failed' |
                Out-Null
        } catch { }
    }
}
$result | ConvertTo-Json -Depth 16
exit $exitCode
