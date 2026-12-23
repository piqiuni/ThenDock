#Requires -Version 7.0
[CmdletBinding()]
param(
    [string]$PackageZipPath = '',
    [string]$ExpectedGitCommit = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

. (Join-Path $PSScriptRoot 'thendock-windows-installer-common.ps1')

$repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$builderScript = Join-Path $PSScriptRoot 'build-windows-installer.ps1'
$tempBase = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$tempRoot = Join-Path $tempBase (
    'ThenDock-synthetic-' + [guid]::NewGuid().ToString('N')
)
$testsRun = 0

function Assert-Test {
    param([bool]$Condition, [string]$Message)
    if (-not $Condition) { throw "test assertion failed: $Message" }
}

function Invoke-ProcessResult {
    param(
        [Parameter(Mandatory)][string]$ScriptPath,
        [Parameter(Mandatory)][string[]]$Arguments
    )
    $pwsh = Join-Path $PSHOME 'pwsh.exe'
    if (-not (Test-Path -LiteralPath $pwsh -PathType Leaf)) {
        $pwsh = Join-Path $PSHOME 'pwsh'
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
    $stderr = $stderrTask.GetAwaiter().GetResult()
    $json = $null
    try {
        $json = $stdout | ConvertFrom-Json -Depth 32 -ErrorAction Stop
    } catch { }
    return [pscustomobject]@{
        ExitCode = $process.ExitCode
        Json = $json
        Stdout = $stdout
        Stderr = $stderr
    }
}

function Write-FixtureText {
    param([string]$Root, [string]$Relative, [string]$Text)
    $path = Join-Path $Root $Relative.Replace('/', '\')
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $path))
    [IO.File]::WriteAllText($path, $Text, [Text.UTF8Encoding]::new($false))
}

function Write-FixtureBinary {
    param([string]$Root, [string]$Relative)
    $path = Join-Path $Root $Relative.Replace('/', '\')
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $path))
    $bytes = [byte[]]::new(128)
    $bytes[0] = 0x4D
    $bytes[1] = 0x5A
    [IO.File]::WriteAllBytes($path, $bytes)
}

function New-DeterministicZip {
    param(
        [string]$SourceRoot,
        [string]$RootName,
        [string]$ArchivePath,
        [long]$Epoch
    )
    $stream = [IO.File]::Open(
        $ArchivePath,
        [IO.FileMode]::Create,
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
            $files = @(Get-ChildItem -LiteralPath $SourceRoot -Recurse -File |
                Sort-Object { [IO.Path]::GetRelativePath($SourceRoot, $_.FullName) })
            $timestamp = [DateTimeOffset]::FromUnixTimeSeconds($Epoch)
            foreach ($file in $files) {
                $relative = [IO.Path]::GetRelativePath($SourceRoot, $file.FullName).
                    Replace('\', '/')
                $entry = $zip.CreateEntry(
                    "$RootName/$relative",
                    [IO.Compression.CompressionLevel]::Optimal
                )
                $entry.LastWriteTime = $timestamp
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

function New-FixtureCandidate {
    param(
        [string]$Version,
        [string]$Commit,
        [string]$Label
    )
    $epoch = 1792800000
    $name = "ThenDock-Beta-$Version-windows-x64"
    $candidateRoot = Join-Path $tempRoot "candidates/$Label"
    $packageRoot = Join-Path $candidateRoot $name
    $files = @(
        'README.md', 'LICENSE', 'docs/BETA-README.md',
        'docs/capability-matrix.md', 'templates/report-template.md',
        'templates/benchmark-dataset-template.json',
        'bin/thendock.exe', 'bin/thendock-cli.exe', 'bin/thendock-mcp.exe',
        'bin/thendock-resource-report.exe', 'bin/thendock-ui.exe'
    )
    foreach ($relative in $files) {
        if ($relative.StartsWith('bin/')) {
            Write-FixtureBinary -Root $packageRoot -Relative $relative
        } else {
            Write-FixtureText -Root $packageRoot -Relative $relative `
                -Text "synthetic installer fixture: $relative`n"
        }
    }
    $buildInfo = [ordered]@{
        schema_version = 1
        package_name = $name
        version = $Version
        target = 'x86_64-pc-windows-msvc'
        configuration = 'Release'
        git_commit = $Commit
        source_date_epoch = $epoch
        rustc = 'rustc synthetic'
        cargo = 'cargo synthetic'
        build_script = 'scripts/build-windows-beta.ps1'
        entrypoints = @('bin/thendock.exe', 'bin/thendock-cli.exe',
            'bin/thendock-mcp.exe', 'bin/thendock-resource-report.exe',
            'bin/thendock-ui.exe')
        includes_demo_entrypoints = $false
        includes_encrypted_runtime = $true
    }
    Write-FixtureText -Root $packageRoot -Relative 'BUILD-INFO.json' `
        -Text ((($buildInfo | ConvertTo-Json -Depth 8) + "`n"))
    $manifestFiles = @(Get-ChildItem -LiteralPath $packageRoot -Recurse -File |
        Sort-Object { [IO.Path]::GetRelativePath($packageRoot, $_.FullName) })
    $manifest = foreach ($file in $manifestFiles) {
        $relative = [IO.Path]::GetRelativePath($packageRoot, $file.FullName).
            Replace('\', '/')
        $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).
            Hash.ToLowerInvariant()
        "$hash  $relative"
    }
    Write-FixtureText -Root $packageRoot -Relative 'MANIFEST.sha256' `
        -Text (($manifest -join "`n") + "`n")
    $output = Join-Path $candidateRoot 'output'
    [void][IO.Directory]::CreateDirectory($output)
    $archive = Join-Path $output "$name.zip"
    New-DeterministicZip -SourceRoot $packageRoot -RootName $name `
        -ArchivePath $archive -Epoch $epoch
    $hash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).
        Hash.ToLowerInvariant()
    [IO.File]::WriteAllText(
        "$archive.sha256",
        "$hash  $name.zip`n",
        [Text.UTF8Encoding]::new($false)
    )
    return [pscustomobject]@{
        Name = $name
        Version = $Version
        Commit = $Commit
        Archive = $archive
        Checksum = "$archive.sha256"
    }
}

function New-SyntheticVerifier {
    $path = Join-Path $tempRoot 'synthetic-verifier.ps1'
    $text = @'
#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$ZipPath,
    [string]$ChecksumPath = '',
    [Parameter(Mandatory)][string]$ExpectedGitCommit,
    [string]$ExpectedPlatform = '',
    [string]$ExpectedConfiguration = ''
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$zip = (Resolve-Path -LiteralPath $ZipPath).Path
if (-not (Test-Path -LiteralPath $ChecksumPath -PathType Leaf)) { exit 2 }
$lines = @(Get-Content -LiteralPath $ChecksumPath)
if ($lines.Count -ne 1) { exit 2 }
$first = [string]$lines[0]
$match = [regex]::Match($first, '^([0-9a-f]{64})  (.+)$')
if (-not $match.Success) { exit 2 }
$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
if ($match.Groups[1].Value -cne $hash -or
    $match.Groups[2].Value -cne [IO.Path]::GetFileName($zip)) { exit 2 }
Add-Type -AssemblyName System.IO.Compression.FileSystem
$packageName = [IO.Path]::GetFileNameWithoutExtension($zip)
$archive = [IO.Compression.ZipFile]::OpenRead($zip)
try {
    $entry = @($archive.Entries | Where-Object {
        $_.FullName -ceq "$packageName/BUILD-INFO.json"
    }) | Select-Object -First 1
    if ($null -eq $entry) { exit 2 }
    $reader = [IO.StreamReader]::new($entry.Open())
    try { $info = $reader.ReadToEnd() | ConvertFrom-Json } finally { $reader.Dispose() }
} finally {
    $archive.Dispose()
}
$platform = if ($info.target -like 'x86_64-*') { 'windows-x64' } else { 'windows-arm64' }
if ($info.git_commit -cne $ExpectedGitCommit -or
    ($ExpectedPlatform -ne '' -and $platform -cne $ExpectedPlatform) -or
    ($ExpectedConfiguration -ne '' -and $info.configuration -cne $ExpectedConfiguration)) {
    exit 2
}
[ordered]@{
    schema_version = 1
    kind = 'thendock.windows_beta_package_verification'
    status = 'pass'
    package_name = $packageName
    version = [string]$info.version
    target = [string]$info.target
    platform = $platform
    configuration = 'Release'
    git_commit = [string]$info.git_commit
    archive_sha256 = $hash
    checksum_file_verified = $true
    archive_entries_verified = 13
    expected_files_verified = 13
    executables_verified = 5
    manifest_entries_verified = 12
    doctor = [ordered]@{
        status = 'ok'
        key_provider = 'passphrase-argon2id'
        key_unlocked = $true
        schema_version = 2
    }
    cleanup_completed = $true
    not_full_beta_acceptance = $true
} | ConvertTo-Json -Depth 12
'@
    [IO.File]::WriteAllText($path, $text, [Text.UTF8Encoding]::new($false))
    return $path
}

function Invoke-Builder {
    param(
        [object]$Candidate,
        [string]$Output,
        [string]$Verifier
    )
    return Invoke-ProcessResult -ScriptPath $builderScript -Arguments @(
        '-PackageZipPath', $Candidate.Archive,
        '-PackageChecksumPath', $Candidate.Checksum,
        '-ExpectedGitCommit', $Candidate.Commit,
        '-ExpectedPlatform', 'windows-x64',
        '-OutputDirectory', $Output,
        '-SyntheticFixture',
        '-SyntheticRoot', $tempRoot,
        '-VerifierPath', $Verifier
    )
}

function Expand-InstallerBundle {
    param([string]$Archive, [string]$InstallerName, [string]$Destination)
    [void][IO.Directory]::CreateDirectory($Destination)
    Expand-Archive -LiteralPath $Archive -DestinationPath $Destination -Force
    return Join-Path $Destination $InstallerName
}

function Invoke-Setup {
    param([string]$BundleRoot, [string[]]$Arguments)
    $effective = @($Arguments)
    if ($effective -contains '-SyntheticFixture' -and
        $effective -notcontains '-SyntheticRoot') {
        $effective += @('-SyntheticRoot', $tempRoot)
    }
    return Invoke-ProcessResult `
        -ScriptPath (Join-Path $BundleRoot 'ThenDock-Setup.ps1') `
        -Arguments $effective
}

function Get-FileDigest {
    param([string]$Path)
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Remove-TestRoot {
    if ($null -eq $tempRoot -or -not (Test-Path -LiteralPath $tempRoot)) { return }
    $full = [IO.Path]::GetFullPath($tempRoot)
    $prefix = [IO.Path]::TrimEndingDirectorySeparator($tempBase) +
        [IO.Path]::DirectorySeparatorChar
    $leaf = [IO.Path]::GetFileName($full)
    if (-not $full.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -or
        $leaf -notmatch '^ThenDock-synthetic-[0-9a-f]{32}$') {
        return
    }
    $item = Get-Item -LiteralPath $full -Force
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { return }
    Remove-Item -LiteralPath $full -Recurse -Force
}

try {
    [void][IO.Directory]::CreateDirectory($tempRoot)
    $commitA = '1111111111111111111111111111111111111111'
    $commitB = '2222222222222222222222222222222222222222'
    $commitC = '3333333333333333333333333333333333333333'
    $candidateA = New-FixtureCandidate -Version '0.1.0' -Commit $commitA -Label 'a'
    $candidateB = New-FixtureCandidate -Version '0.2.0' -Commit $commitB -Label 'b'
    $candidateC = New-FixtureCandidate -Version '0.3.0' -Commit $commitC -Label 'c'
    $verifier = New-SyntheticVerifier

    $build1 = Invoke-Builder -Candidate $candidateA `
        -Output (Join-Path $tempRoot 'bundle-a-1') -Verifier $verifier
    Assert-Test ($build1.ExitCode -eq 0 -and
        $build1.Json.kind -ceq 'thendock.windows_installer_build' -and
        $build1.Json.status -ceq 'pass') 'synthetic installer bundle builds'
    Assert-Test ($build1.Json.real_clean_machine_acceptance_claimed -eq $false) `
        'bundle build does not claim clean-machine acceptance'
    $testsRun++

    $build2 = Invoke-Builder -Candidate $candidateA `
        -Output (Join-Path $tempRoot 'bundle-a-2') -Verifier $verifier
    Assert-Test ($build2.ExitCode -eq 0 -and
        $build2.Json.archive_sha256 -ceq $build1.Json.archive_sha256) `
        'installer bundle is deterministic'
    $testsRun++

    $outsideBuilderOutput = Join-Path $tempBase (
        'ThenDock-installer-outside-' + [guid]::NewGuid().ToString('N')
    )
    $outsideBuild = Invoke-Builder -Candidate $candidateA `
        -Output $outsideBuilderOutput -Verifier $verifier
    Assert-Test ($outsideBuild.ExitCode -eq 2 -and
        $outsideBuild.Json.error_code -ceq 'synthetic_path_outside_root' -and
        -not (Test-Path -LiteralPath $outsideBuilderOutput)) `
        'synthetic builder rejects output outside its run-owned root'
    $testsRun++

    $bundleA = Expand-InstallerBundle -Archive $build1.Json.archive `
        -InstallerName $build1.Json.installer_name `
        -Destination (Join-Path $tempRoot 'extract-a')
    Assert-Test (Test-Path -LiteralPath (Join-Path $bundleA 'INSTALLER-METADATA.json')) `
        'installer bundle extracts its metadata'
    Assert-Test (Test-Path -LiteralPath `
        (Join-Path $bundleA "package/$($candidateA.Name).zip")) `
        'installer bundle keeps the verified portable package unchanged'
    $setupSource = [IO.File]::ReadAllText((Join-Path $bundleA 'ThenDock-Setup.ps1'))
    Assert-Test (-not $setupSource.Contains('WebView2VersionOverride') -and
        $setupSource.Contains('osBuild -lt 22000') -and
        $setupSource.Contains('Get-InstalledWebView2RuntimeVersion')) `
        'synthetic fixtures cannot override Windows 11 or WebView2 prerequisite checks'
    $testsRun++

    $buildB = Invoke-Builder -Candidate $candidateB `
        -Output (Join-Path $tempRoot 'bundle-b') -Verifier $verifier
    Assert-Test ($buildB.ExitCode -eq 0) 'second candidate bundle builds'
    $bundleB = Expand-InstallerBundle -Archive $buildB.Json.archive `
        -InstallerName $buildB.Json.installer_name `
        -Destination (Join-Path $tempRoot 'extract-b')

    $installRoot = Join-Path $tempRoot 'synthetic-install-user-data'
    $dataRoot = Join-Path $tempRoot 'synthetic-encrypted-data'
    $baseArgs = @(
        '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot,
        '-SyntheticFixture'
    )

    $missingWebView = New-InstallerWebView2Prerequisite `
        -RuntimeVersion '' -Architecture 'windows-x64' `
        -Guidance 'Install Microsoft Edge WebView2 Evergreen Runtime, then rerun.'
    Assert-Test ($missingWebView.status -ceq 'missing' -and
        $missingWebView.guidance -like '*WebView2*' -and
        $missingWebView.installer_installs_prerequisite -eq $false) `
        'missing WebView2 has an explicit prerequisite result'
    $testsRun++

    $missingRoot = Invoke-ProcessResult `
        -ScriptPath (Join-Path $bundleA 'ThenDock-Setup.ps1') `
        -Arguments @(
            '-Mode', 'Install', '-InstallDirectory',
            (Join-Path $tempRoot 'missing-root-app'),
            '-DataDirectory', (Join-Path $tempRoot 'missing-root-data'),
            '-SyntheticFixture'
        )
    Assert-Test ($missingRoot.ExitCode -eq 2 -and
        $missingRoot.Json.error_code -ceq 'synthetic_root_required') `
        'synthetic fixture requires an explicit run-owned root'
    $testsRun++

    $outsideSyntheticBase = Join-Path $tempBase (
        'ThenDock-synthetic-' + [guid]::NewGuid().ToString('N')
    )
    $outsideSynthetic = Join-Path $outsideSyntheticBase 'app'
    $outsideResult = Invoke-Setup -BundleRoot $bundleA -Arguments @(
        '-Mode', 'Install', '-InstallDirectory', $outsideSynthetic,
        '-DataDirectory', (Join-Path $outsideSyntheticBase 'data'),
        '-SyntheticFixture',
        '-SyntheticRoot', $tempRoot
    )
    Assert-Test ($outsideResult.ExitCode -eq 2 -and
        $outsideResult.Json.error_code -ceq 'synthetic_path_outside_root') `
        'synthetic fixture rejects paths outside its run-owned root'
    Assert-Test (-not (Test-Path -LiteralPath $outsideSynthetic)) `
        'rejected synthetic root creates no target path'
    $testsRun++

    $plan = Invoke-Setup -BundleRoot $bundleA -Arguments (
        @('-Mode', 'Install') + $baseArgs
    )
    Assert-Test ($plan.ExitCode -eq 0 -and $plan.Json.status -ceq 'planned' -and
        $plan.Json.applied -eq $false -and
        $plan.Json.recording_authorization_changed -eq $false) `
        'install defaults to a side-effect-free plan'
    Assert-Test (-not (Test-Path -LiteralPath $installRoot) -and
        -not (Test-Path -LiteralPath $dataRoot)) `
        'install plan creates no directories'
    Assert-Test (-not $plan.Stdout.Contains($tempRoot) -and
        -not $plan.Stdout.Contains($env:USERNAME)) `
        'installer output does not disclose local paths or accounts'
    $testsRun++

    $inspectOnly = Invoke-Setup -BundleRoot $bundleA -Arguments @(
        '-Mode', 'Inspect',
        '-InstallDirectory', (Join-Path $tempRoot 'inspect-without-data'),
        '-SyntheticFixture'
    )
    Assert-Test ($inspectOnly.ExitCode -eq 0 -and
        $inspectOnly.Json.status -ceq 'inspected' -and
        $inspectOnly.Json.applied -eq $false) `
        'read-only inspection does not require a data directory'
    $testsRun++

    $failedFreshInstall = Join-Path $tempRoot 'failed-fresh-install'
    $failedFreshData = Join-Path $tempRoot 'failed-fresh-data'
    $freshFailure = Invoke-Setup -BundleRoot $bundleA -Arguments @(
        '-Mode', 'Install', '-InstallDirectory', $failedFreshInstall,
        '-DataDirectory', $failedFreshData, '-Apply', '-SyntheticFixture',
        '-SyntheticFailurePoint', 'BeforeStateCommit'
    )
    Assert-Test ($freshFailure.ExitCode -eq 3 -and
        $freshFailure.Json.applied -eq $false) 'fresh install failure is reported'
    Assert-Test (-not (Test-Path -LiteralPath $failedFreshInstall) -and
        -not (Test-Path -LiteralPath $failedFreshData)) `
        'failed fresh install removes all staged and ownership artifacts'
    $testsRun++

    $unrelatedRoot = Join-Path $tempRoot 'unrelated-directory'
    [void][IO.Directory]::CreateDirectory($unrelatedRoot)
    Write-FixtureText -Root $unrelatedRoot -Relative 'personal.txt' -Text 'not then dock'
    $relatedBlocked = Invoke-Setup -BundleRoot $bundleA -Arguments @(
        '-Mode', 'Install', '-InstallDirectory', $unrelatedRoot,
        '-DataDirectory', (Join-Path $tempRoot 'unrelated-data'),
        '-Apply', '-SyntheticFixture'
    )
    Assert-Test ($relatedBlocked.ExitCode -eq 3 -and
        $relatedBlocked.Json.error_code -ceq 'unrelated_install_directory' -and
        (Get-Content -LiteralPath (Join-Path $unrelatedRoot 'personal.txt') -Raw) -eq
            'not then dock') `
        'non-empty unrelated install directory is preserved and rejected'
    $testsRun++

    $install = Invoke-Setup -BundleRoot $bundleA -Arguments (
        @('-Mode', 'Install', '-Apply') + $baseArgs
    )
    Assert-Test ($install.ExitCode -eq 0 -and $install.Json.status -ceq 'applied' -and
        $install.Json.applied -eq $true -and
        $install.Json.user_data_preserved -eq $true) `
        'isolated synthetic install applies without recording consent'
    $statePath = Join-Path $installRoot '.thendock-install.json'
    Assert-Test (Test-Path -LiteralPath $statePath) 'install state is created'
    $state1 = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
    Assert-Test ($state1.active_release -eq $install.Json.active_release) `
        'install report is independently readable from state'
    $release1 = Join-Path $installRoot "releases/$($state1.active_release)"
    Assert-Test (Test-Path -LiteralPath (Join-Path $release1 'bin/thendock.exe')) `
        'active release contains the packaged executable'
    $testsRun++

    $markerPath = Join-Path $dataRoot '.thendock-installation-data.json'
    $markerBefore = Get-FileDigest -Path $markerPath
    $stateBeforeInvariant = Get-FileDigest -Path $statePath
    $releaseBId = "$($candidateB.Version)-$($buildB.Json.package_sha256.Substring(0, 12))"
    $releaseBPath = Join-Path $installRoot "releases/$releaseBId"

    $missingHistory = Invoke-Setup -BundleRoot $bundleB -Arguments @(
        '-Mode', 'Upgrade', '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot, '-Apply', '-SyntheticFixture'
    )
    Assert-Test ($missingHistory.ExitCode -eq 3 -and
        $missingHistory.Json.error_code -ceq 'upgrade_history_missing' -and
        (Get-FileDigest -Path $statePath) -ceq $stateBeforeInvariant -and
        (Get-FileDigest -Path $markerPath) -ceq $markerBefore -and
        -not (Test-Path -LiteralPath $releaseBPath)) `
        'upgrade fails without mutation when encrypted history is missing'
    $testsRun++

    Write-FixtureText -Root $dataRoot -Relative 'context.sqlite3' `
        -Text 'encrypted synthetic history'
    $missingConfiguration = Invoke-Setup -BundleRoot $bundleB -Arguments @(
        '-Mode', 'Upgrade', '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot, '-Apply', '-SyntheticFixture'
    )
    Assert-Test ($missingConfiguration.ExitCode -eq 3 -and
        $missingConfiguration.Json.error_code -ceq 'upgrade_configuration_missing' -and
        (Get-FileDigest -Path $statePath) -ceq $stateBeforeInvariant -and
        -not (Test-Path -LiteralPath $releaseBPath)) `
        'upgrade fails without mutation when encrypted configuration is missing'
    $testsRun++

    $configRelative = 'policy/73656e7369746976652d6d6f64756c652d636f6e666967.tdj'
    Write-FixtureText -Root $dataRoot -Relative $configRelative `
        -Text 'encrypted synthetic configuration'
    $historyHash = Get-FileDigest -Path (Join-Path $dataRoot 'context.sqlite3')
    $configHash = Get-FileDigest -Path (Join-Path $dataRoot $configRelative)

    $markerBytes = [IO.File]::ReadAllBytes($markerPath)
    Remove-Item -LiteralPath $markerPath -Force
    $missingMarker = Invoke-Setup -BundleRoot $bundleB -Arguments @(
        '-Mode', 'Upgrade', '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot, '-Apply', '-SyntheticFixture'
    )
    Assert-Test ($missingMarker.ExitCode -eq 3 -and
        $missingMarker.Json.error_code -ceq 'upgrade_data_marker_missing' -and
        -not (Test-Path -LiteralPath $markerPath)) `
        'upgrade refuses a missing ownership marker without recreating it'
    [IO.File]::WriteAllBytes($markerPath, $markerBytes)
    $testsRun++

    $markerObject = (
        [IO.File]::ReadAllText($markerPath) | ConvertFrom-Json
    )
    $markerObject.installation_id = '00000000000000000000000000000000'
    [IO.File]::WriteAllText(
        $markerPath,
        (($markerObject | ConvertTo-Json -Depth 8) + "`n"),
        [Text.UTF8Encoding]::new($false)
    )
    $mismatchedMarker = Invoke-Setup -BundleRoot $bundleB -Arguments @(
        '-Mode', 'Upgrade', '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot, '-Apply', '-SyntheticFixture'
    )
    Assert-Test ($mismatchedMarker.ExitCode -eq 3 -and
        $mismatchedMarker.Json.error_code -ceq 'data_marker_installation_mismatch' -and
        (Get-FileDigest -Path $statePath) -ceq $stateBeforeInvariant -and
        -not (Test-Path -LiteralPath $releaseBPath)) `
        'upgrade refuses a marker owned by another installation'
    [IO.File]::WriteAllBytes($markerPath, $markerBytes)
    $testsRun++

    $wrongData = Join-Path $tempRoot 'wrong-upgrade-data'
    $wrongUpgrade = Invoke-Setup -BundleRoot $bundleB -Arguments @(
        '-Mode', 'Upgrade', '-InstallDirectory', $installRoot,
        '-DataDirectory', $wrongData, '-Apply', '-SyntheticFixture'
    )
    Assert-Test ($wrongUpgrade.ExitCode -eq 3 -and
        $wrongUpgrade.Json.error_code -ceq 'data_directory_mismatch') `
        'upgrade rejects a different data directory'
    $testsRun++

    $untrackedRelease = Join-Path $installRoot 'releases/0.0.0-aaaaaaaaaaaa'
    Write-FixtureText -Root $untrackedRelease -Relative 'unrelated.txt' `
        -Text 'must remain outside installer ownership'
    $stateBeforeFailure = Get-FileDigest -Path $statePath
    $failedUpgrade = Invoke-Setup -BundleRoot $bundleB -Arguments @(
        '-Mode', 'Upgrade', '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot, '-Apply', '-SyntheticFixture',
        '-SyntheticFailurePoint', 'BeforeStateCommit'
    )
    Assert-Test ($failedUpgrade.ExitCode -eq 3 -and
        $failedUpgrade.Json.error_code -ceq 'synthetic_failure_before_state_commit') `
        'upgrade failure is reported'
    Assert-Test ((Get-FileDigest -Path $statePath) -ceq $stateBeforeFailure) `
        'failed upgrade leaves installation state byte-identical'
    Assert-Test ((Get-FileDigest -Path (Join-Path $dataRoot 'context.sqlite3')) -ceq
        $historyHash -and (Get-FileDigest -Path (Join-Path $dataRoot $configRelative)) -ceq
        $configHash) 'failed upgrade never changes encrypted synthetic data or config'
    Assert-Test (-not (Test-Path -LiteralPath $releaseBPath)) `
        'failed upgrade rolls back its staged release'
    $testsRun++

    $upgrade = Invoke-Setup -BundleRoot $bundleB -Arguments @(
        '-Mode', 'Upgrade', '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot, '-Apply', '-SyntheticFixture'
    )
    Assert-Test ($upgrade.ExitCode -eq 0 -and $upgrade.Json.status -ceq 'applied' -and
        $upgrade.Json.previous_release -eq $state1.active_release) `
        'upgrade activates the new release and records the rollback release'
    Assert-Test ((Get-FileDigest -Path (Join-Path $dataRoot 'context.sqlite3')) -ceq
        $historyHash -and (Get-FileDigest -Path (Join-Path $dataRoot $configRelative)) -ceq
        $configHash) 'successful upgrade preserves encrypted history and configuration'
    Assert-Test (Test-Path -LiteralPath (Join-Path $installRoot (
        "releases/$($state1.active_release)"
    ))) 'successful upgrade retains the previous active release for recovery'
    Assert-Test ((Get-Content -LiteralPath (Join-Path $untrackedRelease 'unrelated.txt') -Raw) -eq
        'must remain outside installer ownership' -and
        $upgrade.Json.release_cleanup.preserved_untracked_entries -ge 1) `
        'upgrade preserves untracked release-like directories'
    $testsRun++

    $buildC = Invoke-Builder -Candidate $candidateC `
        -Output (Join-Path $tempRoot 'bundle-c') -Verifier $verifier
    Assert-Test ($buildC.ExitCode -eq 0) 'third candidate bundle builds'
    $bundleC = Expand-InstallerBundle -Archive $buildC.Json.archive `
        -InstallerName $buildC.Json.installer_name `
        -Destination (Join-Path $tempRoot 'extract-c')
    $releaseCId = "$($candidateC.Version)-$($buildC.Json.package_sha256.Substring(0, 12))"
    $releaseCPath = Join-Path $installRoot "releases/$releaseCId"
    $stateBeforeRollbackFailure = Get-FileDigest -Path $statePath

    $rollbackFailure = Invoke-Setup -BundleRoot $bundleC -Arguments @(
        '-Mode', 'Upgrade', '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot, '-Apply', '-SyntheticFixture',
        '-SyntheticFailurePoint', 'BeforeStateCommitAndRollbackFailure'
    )
    Assert-Test ($rollbackFailure.ExitCode -eq 3 -and
        $rollbackFailure.Json.error_code -ceq 'rollback_incomplete' -and
        $rollbackFailure.Json.rollback_cause_code -ceq
            'synthetic_failure_before_state_commit' -and
        'synthetic_rollback_failure' -in @($rollbackFailure.Json.rollback_failures)) `
        'rollback cleanup failure is reported as explicit non-success'
    Assert-Test ((Get-FileDigest -Path $statePath) -ceq
        $stateBeforeRollbackFailure -and (Test-Path -LiteralPath $releaseCPath) -and
        (Test-Path -LiteralPath (Join-Path $installRoot '.thendock-install-transaction.json'))) `
        'incomplete rollback leaves recoverable residue without switching state'
    $testsRun++

    $upgradeC = Invoke-Setup -BundleRoot $bundleC -Arguments @(
        '-Mode', 'Upgrade', '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot, '-Apply', '-SyntheticFixture'
    )
    Assert-Test ($upgradeC.ExitCode -eq 0 -and
        $upgradeC.Json.previous_release -ceq $releaseBId -and
        $upgradeC.Json.release_cleanup.removed_recorded_releases -eq 1 -and
        $upgradeC.Json.release_cleanup.preserved_untracked_entries -ge 1) `
        'upgrade resumes after rollback residue and cleans only recorded old releases'
    Assert-Test (-not (Test-Path -LiteralPath $release1) -and
        (Test-Path -LiteralPath $releaseBPath) -and
        (Test-Path -LiteralPath $releaseCPath) -and
        (Test-Path -LiteralPath (Join-Path $untrackedRelease 'unrelated.txt'))) `
        'release cleanup removes trusted old release but preserves previous and untracked entries'
    $testsRun++

    $corruptBundle = Join-Path $tempRoot 'corrupt-bundle'
    Copy-Item -LiteralPath $bundleA -Destination $corruptBundle -Recurse
    [IO.File]::AppendAllText(
        (Join-Path $corruptBundle 'package-verification.json'),
        "`n",
        [Text.UTF8Encoding]::new($false)
    )
    $manifestFailure = Invoke-Setup -BundleRoot $corruptBundle -Arguments (
        @('-Mode', 'Install') + $baseArgs
    )
    Assert-Test ($manifestFailure.ExitCode -eq 2 -and
        $manifestFailure.Json.error_code -ceq 'installer_manifest_invalid') `
        'installer manifest rejects a modified bundled artifact'
    $testsRun++

    $unsafeBundle = Join-Path $tempRoot 'unsafe-manifest-bundle'
    Copy-Item -LiteralPath $bundleA -Destination $unsafeBundle -Recurse
    $manifestPath = Join-Path $unsafeBundle 'MANIFEST.sha256'
    $manifestText = [IO.File]::ReadAllText($manifestPath)
    $manifestText = ([regex]::new('  ([^\r\n]+)')).Replace(
        $manifestText,
        '  ../escaped-path',
        1
    )
    [IO.File]::WriteAllText(
        $manifestPath,
        $manifestText,
        [Text.UTF8Encoding]::new($false)
    )
    $unsafeFailure = Invoke-Setup -BundleRoot $unsafeBundle -Arguments (
        @('-Mode', 'Install') + $baseArgs
    )
    Assert-Test ($unsafeFailure.ExitCode -eq 2 -and
        $unsafeFailure.Json.error_code -ceq 'installer_manifest_invalid') `
        'installer manifest rejects path traversal'
    $testsRun++

    $maliciousSource = Join-Path $tempRoot 'malicious-package-source'
    $maliciousName = 'ThenDock-Beta-9.9.9-windows-x64'
    $maliciousBuild = Join-Path $maliciousSource $maliciousName
    Write-FixtureText -Root $maliciousBuild -Relative 'BUILD-INFO.json' `
        -Text ((@{
            schema_version = 1
            package_name = $maliciousName
            version = '9.9.9'
            target = 'x86_64-pc-windows-msvc'
            configuration = 'Release'
            git_commit = $commitC
            source_date_epoch = 1792800000
            includes_demo_entrypoints = $false
            includes_encrypted_runtime = $true
        } | ConvertTo-Json) + "`n")
    $maliciousOutput = Join-Path $tempRoot 'malicious-output'
    [void][IO.Directory]::CreateDirectory($maliciousOutput)
    $maliciousZip = Join-Path $maliciousOutput "$maliciousName.zip"
    $stream = [IO.File]::Open(
        $maliciousZip,
        [IO.FileMode]::Create,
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
            $entry = $zip.CreateEntry("$maliciousName/../escaped.txt")
            $writer = [IO.StreamWriter]::new($entry.Open())
            try { $writer.Write('escape') } finally { $writer.Dispose() }
            $entry = $zip.CreateEntry("$maliciousName/BUILD-INFO.json")
            $writer = [IO.StreamWriter]::new($entry.Open())
            try {
                $writer.Write(([IO.File]::ReadAllText(
                    (Join-Path $maliciousBuild 'BUILD-INFO.json')
                )))
            } finally { $writer.Dispose() }
        } finally {
            $zip.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
    $maliciousHash = Get-FileDigest -Path $maliciousZip
    [IO.File]::WriteAllText(
        "$maliciousZip.sha256",
        "$maliciousHash  $maliciousName.zip`n",
        [Text.UTF8Encoding]::new($false)
    )
    $maliciousCandidate = [pscustomobject]@{
        Name = $maliciousName
        Version = '9.9.9'
        Commit = $commitC
        Archive = $maliciousZip
        Checksum = "$maliciousZip.sha256"
    }
    $maliciousBuildResult = Invoke-Builder -Candidate $maliciousCandidate `
        -Output (Join-Path $tempRoot 'malicious-bundle-output') -Verifier $verifier
    Assert-Test ($maliciousBuildResult.ExitCode -eq 2 -and
        $maliciousBuildResult.Json.error_code -ceq 'package_entry_path_invalid') `
        'installer builder rejects a package with path traversal'
    $testsRun++

    Write-FixtureText -Root $installRoot -Relative 'unrelated.txt' -Text 'preserve me'
    $uninstallPlan = Invoke-Setup -BundleRoot $bundleB -Arguments @(
        '-Mode', 'Uninstall', '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot, '-SyntheticFixture'
    )
    Assert-Test ($uninstallPlan.ExitCode -eq 0 -and
        $uninstallPlan.Json.status -ceq 'planned' -and
        $uninstallPlan.Json.user_data_policy -ceq 'preserve') `
        'uninstall defaults to preserve data and is a plan without Apply'
    Assert-Test (Test-Path -LiteralPath $statePath) 'uninstall plan keeps the installation'
    $testsRun++

    $badRemoval = Invoke-Setup -BundleRoot $bundleB -Arguments @(
        '-Mode', 'Uninstall', '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot, '-Apply', '-RemoveUserData',
        '-ConfirmDataDeletion', 'wrong-token', '-SyntheticFixture'
    )
    Assert-Test ($badRemoval.ExitCode -eq 2 -and
        $badRemoval.Json.error_code -ceq 'user_data_removal_not_confirmed') `
        'explicit data removal requires the exact confirmation token'
    Assert-Test ((Test-Path -LiteralPath $statePath -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $dataRoot 'context.sqlite3'))) `
        'unconfirmed removal changes neither app nor data'
    $testsRun++

    $uninstall = Invoke-Setup -BundleRoot $bundleB -Arguments @(
        '-Mode', 'Uninstall', '-InstallDirectory', $installRoot,
        '-DataDirectory', $dataRoot, '-Apply', '-SyntheticFixture'
    )
    Assert-Test ($uninstall.ExitCode -eq 0 -and $uninstall.Json.applied -eq $true -and
        $uninstall.Json.user_data_removed -eq $false) `
        'default uninstall removes managed app files and preserves data'
    Assert-Test (-not (Test-Path -LiteralPath $statePath) -and
        (Get-FileDigest -Path (Join-Path $dataRoot 'context.sqlite3')) -ceq
            $historyHash) 'default uninstall preserves encrypted data'
    Assert-Test ((Get-Content -LiteralPath (Join-Path $installRoot 'unrelated.txt') -Raw) -eq
        'preserve me') 'uninstall preserves unrelated files in the install parent'
    $testsRun++

    $purgeInstall = Join-Path $tempRoot 'purge-install'
    $purgeData = Join-Path $tempRoot 'purge-data'
    $purgeInstallResult = Invoke-Setup -BundleRoot $bundleA -Arguments @(
        '-Mode', 'Install', '-InstallDirectory', $purgeInstall,
        '-DataDirectory', $purgeData, '-Apply', '-SyntheticFixture'
    )
    Assert-Test ($purgeInstallResult.ExitCode -eq 0) 'separate install for purge test'
    Write-FixtureText -Root $purgeData -Relative 'synthetic-secret.bin' -Text 'synthetic only'
    Write-FixtureText -Root $purgeInstall -Relative 'unrelated.txt' -Text 'keep unrelated'
    $wrongPurgeData = Join-Path $tempRoot 'wrong-purge-data'
    [void][IO.Directory]::CreateDirectory($wrongPurgeData)
    $wrongPurge = Invoke-Setup -BundleRoot $bundleA -Arguments @(
        '-Mode', 'Uninstall', '-InstallDirectory', $purgeInstall,
        '-DataDirectory', $wrongPurgeData, '-Apply', '-RemoveUserData',
        '-ConfirmDataDeletion', 'REMOVE-THENDOCK-DATA', '-SyntheticFixture'
    )
    Assert-Test ($wrongPurge.ExitCode -eq 3 -and
        $wrongPurge.Json.error_code -in @(
            'data_directory_mismatch', 'user_data_not_owned'
        )) 'data purge refuses a directory not bound to the installation'
    Assert-Test ((Test-Path -LiteralPath (Join-Path $purgeData 'synthetic-secret.bin')) -and
        (Test-Path -LiteralPath (Join-Path $purgeInstall '.thendock-install.json'))) `
        'wrong-directory purge changes nothing'
    $purge = Invoke-Setup -BundleRoot $bundleA -Arguments @(
        '-Mode', 'Uninstall', '-InstallDirectory', $purgeInstall,
        '-DataDirectory', $purgeData, '-Apply', '-RemoveUserData',
        '-ConfirmDataDeletion', 'REMOVE-THENDOCK-DATA', '-SyntheticFixture'
    )
    Assert-Test ($purge.ExitCode -eq 0 -and
        $purge.Json.user_data_policy -ceq
            'explicit_remove_after_confirmation' -and
        $purge.Json.user_data_removed -eq $true) `
        'explicitly confirmed uninstall removes only the owned data directory'
    Assert-Test (-not (Test-Path -LiteralPath $purgeData) -and
        (Get-Content -LiteralPath (Join-Path $purgeInstall 'unrelated.txt') -Raw) -eq
            'keep unrelated') 'explicit purge protects unrelated directories'
    $testsRun++

    if (-not [string]::IsNullOrWhiteSpace($PackageZipPath)) {
        Assert-Test (-not [string]::IsNullOrWhiteSpace($ExpectedGitCommit)) `
            'real package verification requires ExpectedGitCommit'
        $realBuild = Invoke-ProcessResult -ScriptPath $builderScript -Arguments @(
            '-PackageZipPath', $PackageZipPath,
            '-ExpectedGitCommit', $ExpectedGitCommit,
            '-ExpectedPlatform', 'windows-x64',
            '-OutputDirectory', (Join-Path $tempRoot 'real-package-bundle')
        )
        Assert-Test ($realBuild.ExitCode -eq 0 -and
            $realBuild.Json.status -ceq 'pass' -and
            $realBuild.Json.real_clean_machine_acceptance_claimed -eq $false) `
            'real candidate package builds an installer bundle through the real verifier'
        $realBundle = Expand-InstallerBundle -Archive $realBuild.Json.archive `
            -InstallerName $realBuild.Json.installer_name `
            -Destination (Join-Path $tempRoot 'extract-real-package')
        $realInstall = Join-Path $tempRoot 'real-package-plan-install'
        $realInspect = Invoke-Setup -BundleRoot $realBundle -Arguments @(
            '-Mode', 'Inspect', '-InstallDirectory', $realInstall,
            '-SyntheticFixture'
        )
        Assert-Test ($realInspect.ExitCode -eq 0 -and
            $realInspect.Json.status -ceq 'inspected' -and
            $realInspect.Json.applied -eq $false -and
            $realInspect.Json.recording_authorization_changed -eq $false) `
            'extracted installer bundle re-verifies the real candidate without installation'
        Assert-Test (-not (Test-Path -LiteralPath $realInstall)) `
            'real candidate inspection has no installation side effects'
        $testsRun++
    }

    Write-Output "PASS: $testsRun synthetic Windows installer delivery checks"
    exit 0
} catch {
    Write-Output 'FAIL: synthetic Windows installer delivery checks'
    Write-Output ("error: " + $_.Exception.Message)
    Write-Output ("line: " + $_.InvocationInfo.ScriptLineNumber)
    exit 1
} finally {
    try { Remove-TestRoot } catch { }
}
