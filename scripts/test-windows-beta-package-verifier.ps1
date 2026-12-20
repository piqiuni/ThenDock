#Requires -Version 7.0
[CmdletBinding()]
param(
    [string]$PackageZipPath = '',
    [switch]$ParseOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')

$script:TestKind = 'thendock.windows_beta_package_verifier_smoke'
$verifyScript = Join-Path $PSScriptRoot 'verify-windows-beta-package.ps1'
$pwshPath = (Get-Process -Id $PID).Path

function Assert-Test {
    param(
        [Parameter(Mandatory)][bool]$Condition,
        [Parameter(Mandatory)][string]$Message
    )
    if (-not $Condition) { throw "package verifier test failed: $Message" }
}

function Test-AllPowerShellParsing {
    $scripts = @(
        Get-ChildItem -LiteralPath $PSScriptRoot -Filter '*.ps1' -File |
            Sort-Object Name
    )
    Assert-Test ($scripts.Count -ge 6) 'scripts directory was not enumerated'
    $failures = [Collections.Generic.List[string]]::new()
    foreach ($script in $scripts) {
        $tokens = $null
        $errors = $null
        [void][Management.Automation.Language.Parser]::ParseFile(
            $script.FullName,
            [ref]$tokens,
            [ref]$errors
        )
        foreach ($parseError in @($errors)) {
            $failures.Add(
                "$($script.Name):$($parseError.Extent.StartLineNumber): $($parseError.Message)"
            )
        }
    }
    if ($failures.Count -gt 0) {
        throw ("PowerShell parse failures:`n" + ($failures -join "`n"))
    }
    return $scripts.Count
}

function Remove-TestRoot {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$TempBase
    )
    try {
        $full = [IO.Path]::GetFullPath($Path)
        $basePrefix = [IO.Path]::TrimEndingDirectorySeparator(
            [IO.Path]::GetFullPath($TempBase)
        ) + [IO.Path]::DirectorySeparatorChar
        $leaf = [IO.Path]::GetFileName($full)
        if (-not $full.StartsWith($basePrefix, [StringComparison]::OrdinalIgnoreCase) -or
            $leaf -notmatch '^\.thendock-package-verifier-test-[0-9a-f]{32}$') {
            return $false
        }
        if (Test-Path -LiteralPath $full) {
            $item = Get-Item -LiteralPath $full -Force -ErrorAction Stop
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                return $false
            }
            Remove-Item -LiteralPath $full -Recurse -Force -ErrorAction Stop
        }
        return -not (Test-Path -LiteralPath $full)
    } catch {
        return $false
    }
}

$parsedScriptCount = Test-AllPowerShellParsing
if ($ParseOnly) {
    [ordered]@{
        schema_version = 1
        kind = $script:TestKind
        status = 'pass'
        mode = 'parse_only'
        parsed_script_count = $parsedScriptCount
        actual_package_verified = $false
        not_full_beta_acceptance = $true
    } | ConvertTo-Json
    exit 0
}

function Assert-RedactedOutput {
    param(
        [Parameter(Mandatory)][string]$Text,
        [Parameter(Mandatory)][string]$ZipPath,
        [Parameter(Mandatory)][string]$WorkRoot,
        [Parameter(Mandatory)][string]$TempBase
    )
    foreach ($sensitive in @(
        $env:USERNAME,
        $env:COMPUTERNAME,
        $ZipPath,
        [IO.Path]::GetDirectoryName($ZipPath),
        $WorkRoot,
        $TempBase,
        'THENDOCK_PASSPHRASE'
    )) {
        if (-not [string]::IsNullOrWhiteSpace($sensitive) -and $sensitive.Length -ge 4) {
            Assert-Test (
                $Text.IndexOf($sensitive, [StringComparison]::OrdinalIgnoreCase) -lt 0
            ) 'output leaked a local path, host value, or environment name'
        }
    }
}

function Invoke-PackageVerifier {
    param(
        [Parameter(Mandatory)][string]$Zip,
        [string[]]$AdditionalArguments = @()
    )
    $arguments = @(
        '-NoProfile', '-File', $verifyScript,
        '-ZipPath', $Zip, '-ExpectedConfiguration', 'Release'
    ) + $AdditionalArguments
    $lines = @(& $pwshPath @arguments 2>&1)
    $exitCode = $LASTEXITCODE
    return [pscustomobject]@{
        ExitCode = [int]$exitCode
        Text = ($lines -join "`n")
    }
}

function Convert-VerifierJson {
    param([Parameter(Mandatory)][object]$Run)
    try {
        return ($Run.Text | ConvertFrom-Json -Depth 16 -ErrorAction Stop)
    } catch {
        throw 'package verifier did not return parseable JSON'
    }
}

function New-FixtureCase {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$SourceZip,
        [Parameter(Mandatory)][string]$WorkRoot
    )
    $directory = Join-Path $WorkRoot $Name
    [void][IO.Directory]::CreateDirectory($directory)
    $zip = Join-Path $directory ([IO.Path]::GetFileName($SourceZip))
    $checksum = $zip + '.sha256'
    Copy-Item -LiteralPath $SourceZip -Destination $zip
    Copy-Item -LiteralPath ($SourceZip + '.sha256') -Destination $checksum
    return [pscustomobject]@{ Directory = $directory; Zip = $zip; Checksum = $checksum }
}

function Write-FixtureChecksum {
    param([Parameter(Mandatory)][string]$ZipPath)
    $digest = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $leaf = [IO.Path]::GetFileName($ZipPath)
    [IO.File]::WriteAllText(
        ($ZipPath + '.sha256'),
        "$digest  $leaf`n",
        [Text.UTF8Encoding]::new($false)
    )
}

function Add-ZipTextEntry {
    param(
        [Parameter(Mandatory)][object]$Archive,
        [Parameter(Mandatory)][string]$EntryName,
        [Parameter(Mandatory)][string]$Text
    )
    $entry = $Archive.CreateEntry($EntryName)
    $stream = $entry.Open()
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($Text)
        $stream.Write($bytes, 0, $bytes.Length)
    } finally {
        $stream.Dispose()
    }
}

function Update-ZipFixture {
    param(
        [Parameter(Mandatory)][string]$ZipPath,
        [Parameter(Mandatory)][scriptblock]$Mutate
    )
    Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop
    $archive = [IO.Compression.ZipFile]::Open(
        $ZipPath,
        [IO.Compression.ZipArchiveMode]::Update
    )
    try {
        & $Mutate $archive
    } finally {
        $archive.Dispose()
    }
}

if ([string]::IsNullOrWhiteSpace($PackageZipPath)) {
    throw 'PackageZipPath is required unless -ParseOnly is specified.'
}
try {
    $sourceItem = Get-Item -LiteralPath $PackageZipPath -Force -ErrorAction Stop
} catch {
    throw 'PackageZipPath could not be read.'
}
Assert-Test (-not $sourceItem.PSIsContainer) 'PackageZipPath must name a zip file'
Assert-Test (
    ($sourceItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0
) 'PackageZipPath cannot be a reparse point'
$sourceZip = $sourceItem.FullName
Assert-Test ([IO.Path]::GetExtension($sourceZip) -ieq '.zip') 'PackageZipPath must be a zip file'
Assert-Test (Test-Path -LiteralPath ($sourceZip + '.sha256') -PathType Leaf) `
    'Package checksum file is missing'
$packageName = [IO.Path]::GetFileNameWithoutExtension($sourceZip)
$tempBase = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
Assert-Test (Test-Path -LiteralPath $tempBase -PathType Container) `
    'system temporary directory is unavailable'
$beforeVerifierDirs = @(
    Get-ChildItem -LiteralPath $tempBase -Directory -Force |
        Where-Object { $_.Name -like '.thendock-package-verify-*' } |
        ForEach-Object { $_.Name }
)
$workRoot = Join-Path $tempBase (
    '.thendock-package-verifier-test-' + [guid]::NewGuid().ToString('N')
)
[void][IO.Directory]::CreateDirectory($workRoot)
$cleanupPassed = $false
$summary = $null
try {
    $positiveRun = Invoke-PackageVerifier -Zip $sourceZip
    Assert-Test ($positiveRun.ExitCode -eq 0) 'real package verification failed'
    Assert-RedactedOutput -Text $positiveRun.Text -ZipPath $sourceZip `
        -WorkRoot $workRoot -TempBase $tempBase
    $positive = Convert-VerifierJson -Run $positiveRun
    Assert-Test ($positive.status -ceq 'pass') 'real package result status'
    Assert-Test ($positive.cleanup_completed -eq $true) 'real package temp cleanup'
    Assert-Test ($positive.archive_entries_verified -eq 12) 'archive entry count'
    Assert-Test ($positive.expected_files_verified -eq 12) 'expected file count'
    Assert-Test ($positive.executables_verified -eq 4) 'executable count'
    Assert-Test ($positive.manifest_entries_verified -eq 11) 'manifest entry count'
    Assert-Test ($positive.checksum_file_verified -eq $true) 'checksum verification flag'
    Assert-Test ($positive.doctor.status -ceq 'ok') 'isolated doctor status'
    Assert-Test ($positive.doctor.schema_version -eq 1) 'isolated doctor schema'
    Assert-Test ($positive.not_full_beta_acceptance -eq $true) 'acceptance disclaimer'
    Assert-Test (@($positive.limitations).Count -ge 2) 'limitations missing'

    $badHash = New-FixtureCase -Name 'bad-hash' -SourceZip $sourceZip -WorkRoot $workRoot
    $checksumText = [IO.File]::ReadAllText($badHash.Checksum, [Text.Encoding]::UTF8)
    $replacement = if ($checksumText.StartsWith('0')) { '1' } else { '0' }
    [IO.File]::WriteAllText(
        $badHash.Checksum,
        $replacement + $checksumText.Substring(1),
        [Text.UTF8Encoding]::new($false)
    )
    $badHashRun = Invoke-PackageVerifier -Zip $badHash.Zip
    Assert-Test ($badHashRun.ExitCode -ne 0) 'bad archive hash must fail'
    Assert-RedactedOutput -Text $badHashRun.Text -ZipPath $badHash.Zip `
        -WorkRoot $workRoot -TempBase $tempBase
    $badHashDoc = Convert-VerifierJson -Run $badHashRun
    Assert-Test ($badHashDoc.error_code -ceq 'archive_sha256_mismatch') 'bad hash error code'
    Assert-Test ($badHashDoc.cleanup_completed -eq $true) 'bad hash cleanup'

    $missingCase = New-FixtureCase -Name 'missing-file' -SourceZip $sourceZip `
        -WorkRoot $workRoot
    $readmeEntry = "$packageName/README.md"
    Update-ZipFixture -ZipPath $missingCase.Zip -Mutate {
        param($archive)
        $entry = $archive.GetEntry($readmeEntry)
        Assert-Test ($null -ne $entry) 'fixture README entry is missing'
        $entry.Delete()
    }
    Write-FixtureChecksum -ZipPath $missingCase.Zip
    $missingRun = Invoke-PackageVerifier -Zip $missingCase.Zip
    Assert-Test ($missingRun.ExitCode -ne 0) 'missing package file must fail'
    Assert-RedactedOutput -Text $missingRun.Text -ZipPath $missingCase.Zip `
        -WorkRoot $workRoot -TempBase $tempBase
    $missingDoc = Convert-VerifierJson -Run $missingRun
    Assert-Test ($missingDoc.error_code -ceq 'archive_entry_set_mismatch') `
        'missing file error code'
    Assert-Test ($missingDoc.cleanup_completed -eq $true) 'missing file cleanup'

    $escapeMarker = 'escape-' + [guid]::NewGuid().ToString('N') + '.txt'
    $traversalCase = New-FixtureCase -Name 'path-traversal' -SourceZip $sourceZip `
        -WorkRoot $workRoot
    Update-ZipFixture -ZipPath $traversalCase.Zip -Mutate {
        param($archive)
        $entry = $archive.GetEntry($readmeEntry)
        Assert-Test ($null -ne $entry) 'fixture README entry is missing'
        $entry.Delete()
        Add-ZipTextEntry -Archive $archive -EntryName "$packageName/../$escapeMarker" `
            -Text 'synthetic escape marker'
    }
    Write-FixtureChecksum -ZipPath $traversalCase.Zip
    $traversalRun = Invoke-PackageVerifier -Zip $traversalCase.Zip
    Assert-Test ($traversalRun.ExitCode -ne 0) 'path traversal entry must fail'
    Assert-RedactedOutput -Text $traversalRun.Text -ZipPath $traversalCase.Zip `
        -WorkRoot $workRoot -TempBase $tempBase
    $traversalDoc = Convert-VerifierJson -Run $traversalRun
    Assert-Test ($traversalDoc.error_code -ceq 'archive_entry_path_invalid') `
        'path traversal error code'
    Assert-Test ($traversalDoc.cleanup_completed -eq $true) 'path traversal cleanup'
    $escapedFiles = @(
        Get-ChildItem -LiteralPath $workRoot -Recurse -Force -Filter $escapeMarker `
            -ErrorAction SilentlyContinue
    )
    Assert-Test ($escapedFiles.Count -eq 0) 'path traversal wrote an escape marker'
    Assert-Test (-not (Test-Path -LiteralPath (Join-Path $tempBase $escapeMarker))) `
        'path traversal wrote outside temporary workspace'

    $absoluteCase = New-FixtureCase -Name 'absolute-path' -SourceZip $sourceZip `
        -WorkRoot $workRoot
    Update-ZipFixture -ZipPath $absoluteCase.Zip -Mutate {
        param($archive)
        $entry = $archive.GetEntry($readmeEntry)
        Assert-Test ($null -ne $entry) 'fixture README entry is missing'
        $entry.Delete()
        Add-ZipTextEntry -Archive $archive -EntryName "C:/$escapeMarker" `
            -Text 'synthetic absolute path marker'
    }
    Write-FixtureChecksum -ZipPath $absoluteCase.Zip
    $absoluteRun = Invoke-PackageVerifier -Zip $absoluteCase.Zip
    Assert-Test ($absoluteRun.ExitCode -ne 0) 'absolute archive path must fail'
    Assert-RedactedOutput -Text $absoluteRun.Text -ZipPath $absoluteCase.Zip `
        -WorkRoot $workRoot -TempBase $tempBase
    $absoluteDoc = Convert-VerifierJson -Run $absoluteRun
    Assert-Test ($absoluteDoc.error_code -ceq 'archive_entry_path_invalid') `
        'absolute path error code'
    Assert-Test ($absoluteDoc.cleanup_completed -eq $true) 'absolute path cleanup'

    $wildcardPath = Join-Path $workRoot '*.zip'
    $wildcardRun = Invoke-PackageVerifier -Zip $wildcardPath
    Assert-Test ($wildcardRun.ExitCode -eq 2) 'wildcard input path must fail as invalid input'
    $wildcardDoc = Convert-VerifierJson -Run $wildcardRun
    Assert-Test ($wildcardDoc.error_code -ceq 'invalid_path_argument') `
        'wildcard input error code'
} finally {
    $cleanupPassed = Remove-TestRoot -Path $workRoot -TempBase $tempBase
}
Assert-Test $cleanupPassed 'temporary test workspace cleanup'
$afterVerifierDirs = @(
    Get-ChildItem -LiteralPath $tempBase -Directory -Force |
        Where-Object { $_.Name -like '.thendock-package-verify-*' } |
        ForEach-Object { $_.Name }
)
$newVerifierDirs = @(
    $afterVerifierDirs | Where-Object { $_ -notin $beforeVerifierDirs }
)
Assert-Test ($newVerifierDirs.Count -eq 0) 'verifier left temporary directories behind'

$summary = [ordered]@{
    schema_version = 1
    kind = $script:TestKind
    status = 'pass'
    parsed_script_count = $parsedScriptCount
    actual_package_verified = $true
    negative_fixtures_derived_from_real_package = $true
    package_name = $positive.package_name
    archive_sha256 = $positive.archive_sha256
    doctor_status = $positive.doctor.status
    tests = @(
        [ordered]@{ name = 'parse_all_powershell_scripts'; status = 'pass' }
        [ordered]@{ name = 'real_package_positive_verification'; status = 'pass' }
        [ordered]@{ name = 'bad_archive_hash_rejected'; status = 'pass' }
        [ordered]@{ name = 'missing_package_file_rejected'; status = 'pass' }
        [ordered]@{ name = 'path_traversal_entry_rejected'; status = 'pass' }
        [ordered]@{ name = 'absolute_archive_path_rejected'; status = 'pass' }
        [ordered]@{ name = 'wildcard_input_path_rejected'; status = 'pass' }
        [ordered]@{ name = 'redacted_output_and_temp_cleanup'; status = 'pass' }
    )
    not_full_beta_acceptance = $true
    limitations = @(
        'Tests run against a locally built package; GitHub-hosted execution still requires a workflow run.'
        'Does not replace real display, application, 8-hour, or clean Windows 11 acceptance.'
    )
}
$summary | ConvertTo-Json -Depth 8
