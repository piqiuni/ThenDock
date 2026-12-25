#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ZipPath,
    [string]$ChecksumPath = '',
    [string]$ExpectedGitCommit = '',
    [string]$ExpectedPlatform = '',
    [string]$ExpectedConfiguration = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-beta-common.ps1')

$script:VerificationKind = 'thendock.windows_beta_package_verification'
$script:RequiredBinaries = @(
    'thendock.exe',
    'thendock-cli.exe',
    'thendock-mcp.exe',
    'thendock-resource-report.exe',
    'thendock-ui.exe'
)
$script:ExpectedRelativeFiles = @(
    'README.md',
    'LICENSE',
    'docs/BETA-README.md',
    'docs/capability-matrix.md',
    'templates/report-template.md',
    'templates/benchmark-dataset-template.json',
    'bin/thendock.exe',
    'bin/thendock-cli.exe',
    'bin/thendock-mcp.exe',
    'bin/thendock-resource-report.exe',
    'bin/thendock-ui.exe',
    'BUILD-INFO.json',
    'MANIFEST.sha256'
)

function Fail-Verification {
    param(
        [Parameter(Mandatory)][string]$Code,
        [Parameter(Mandatory)][string]$Message,
        [int]$ExitCode = 1
    )
    $exception = [InvalidOperationException]::new($Message)
    $exception.Data['VerificationCode'] = $Code
    $exception.Data['VerificationExitCode'] = $ExitCode
    throw $exception
}

function Resolve-SafeInputFile {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Label
    )
    if ([string]::IsNullOrWhiteSpace($Path) -or $Path -eq '-' -or
        $Path.IndexOfAny([IO.Path]::GetInvalidPathChars()) -ge 0 -or
        $Path.IndexOfAny([char[]]'*?<>|') -ge 0) {
        Fail-Verification 'invalid_path_argument' "$Label is not a valid file path." 2
    }
    $full = [IO.Path]::GetFullPath($Path)
    $root = [IO.Path]::GetPathRoot($full)
    if ([string]::IsNullOrEmpty($root) -or
        $full.TrimEnd('\', '/') -eq $root.TrimEnd('\', '/')) {
        Fail-Verification 'invalid_path_argument' "$Label must name a file." 2
    }
    if ($full.Substring($root.Length).Contains(':')) {
        Fail-Verification 'invalid_path_argument' "$Label cannot use an alternate data stream." 2
    }
    if ($full.EndsWith([IO.Path]::DirectorySeparatorChar) -or
        $full.EndsWith([IO.Path]::AltDirectorySeparatorChar)) {
        Fail-Verification 'invalid_path_argument' "$Label must name a file." 2
    }
    $leaf = [IO.Path]::GetFileName($full)
    if ([string]::IsNullOrWhiteSpace($leaf) -or
        $leaf.TrimEnd([char[]]@(' ', '.')) -ne $leaf -or
        $leaf -match '^(?i)(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(\..*)?$') {
        Fail-Verification 'invalid_path_argument' "$Label has an invalid file name." 2
    }
    $cursor = $full
    while (-not [string]::IsNullOrEmpty($cursor)) {
        if (Test-Path -LiteralPath $cursor) {
            $item = Get-Item -LiteralPath $cursor -Force -ErrorAction Stop
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                Fail-Verification 'invalid_path_argument' "$Label cannot traverse a reparse point." 2
            }
            if ($cursor -eq $full -and $item.PSIsContainer) {
                Fail-Verification 'invalid_path_argument' "$Label cannot be a directory." 2
            }
            if ($cursor -ne $full -and -not $item.PSIsContainer) {
                Fail-Verification 'invalid_path_argument' "$Label parent is not a directory." 2
            }
        }
        $parent = Split-Path -Parent $cursor
        if ([string]::IsNullOrEmpty($parent) -or $parent -eq $cursor) { break }
        $cursor = $parent
    }
    if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
        Fail-Verification 'input_file_not_found' "$Label does not exist." 2
    }
    return $full
}

function Assert-SafeRelativePath {
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string]$RelativePath,
        [Parameter(Mandatory)][string]$Code
    )
    if ([string]::IsNullOrEmpty($RelativePath) -or $RelativePath.Contains('\') -or
        $RelativePath.StartsWith('/') -or $RelativePath.EndsWith('/') -or
        $RelativePath.Contains(':') -or $RelativePath -match '[\x00-\x1f\x7f]') {
        Fail-Verification $Code 'Archive or manifest contains an unsafe relative path.'
    }
    foreach ($segment in $RelativePath.Split('/')) {
        if ([string]::IsNullOrEmpty($segment) -or $segment -eq '.' -or $segment -eq '..' -or
            $segment.TrimEnd([char[]]@(' ', '.')) -cne $segment -or
            $segment.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -ge 0 -or
            $segment.IndexOfAny([char[]]'*?<>|"') -ge 0 -or
            $segment -match '^(?i)(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(\..*)?$') {
            Fail-Verification $Code 'Archive or manifest contains an unsafe path segment.'
        }
    }
}

function Assert-ExactStringSet {
    param(
        [string[]]$Actual,
        [string[]]$Expected,
        [Parameter(Mandatory)][string]$Code,
        [Parameter(Mandatory)][string]$Message
    )
    $actualSet = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $expectedSet = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($value in $Actual) {
        if (-not $actualSet.Add($value)) { Fail-Verification $Code $Message }
    }
    foreach ($value in $Expected) { [void]$expectedSet.Add($value) }
    if ($actualSet.Count -ne $expectedSet.Count -or
        @($Expected | Where-Object { -not $actualSet.Contains($_) }).Count -gt 0) {
        Fail-Verification $Code $Message
    }
}

function Read-StrictUtf8Text {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Code
    )
    try {
        $encoding = [Text.UTF8Encoding]::new($false, $true)
        $text = [IO.File]::ReadAllText($Path, $encoding)
    } catch {
        Fail-Verification $Code 'Expected a readable UTF-8 package text file.'
    }
    if ($text.Length -gt 0 -and $text[0] -eq [char]0xFEFF) {
        return $text.Substring(1)
    }
    return $text
}

function Test-ArchiveChecksum {
    param(
        [Parameter(Mandatory)][string]$ArchivePath,
        [Parameter(Mandatory)][string]$ChecksumFile
    )
    $text = Read-StrictUtf8Text -Path $ChecksumFile -Code 'checksum_file_invalid'
    $body = [regex]::Replace($text, '(?:\r?\n)+$', '')
    if ([string]::IsNullOrWhiteSpace($body) -or $body -match '[\r\n]') {
        Fail-Verification 'checksum_file_invalid' 'Checksum file must contain exactly one SHA-256 record.'
    }
    $match = [regex]::Match(
        $body,
        '^([0-9A-Fa-f]{64})  ([^\\/:*?"<>|\r\n]+)$'
    )
    if (-not $match.Success) {
        Fail-Verification 'checksum_file_invalid' 'Checksum file format is invalid.'
    }
    $checksumName = $match.Groups[2].Value
    if ($checksumName -cne [IO.Path]::GetFileName($ArchivePath)) {
        Fail-Verification 'checksum_filename_mismatch' 'Checksum file names a different archive.'
    }
    $expected = $match.Groups[1].Value.ToLowerInvariant()
    $actual = (Get-FileHash -LiteralPath $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if (-not [StringComparer]::Ordinal.Equals($expected, $actual)) {
        Fail-Verification 'archive_sha256_mismatch' 'Archive SHA-256 does not match its checksum file.'
    }
    return $actual
}

function Open-AndValidateArchive {
    param(
        [Parameter(Mandatory)][string]$ArchivePath,
        [Parameter(Mandatory)][string]$PackageName,
        [string[]]$ExpectedRelativeFiles
    )
    try {
        Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop
        $archive = [IO.Compression.ZipFile]::OpenRead($ArchivePath)
    } catch {
        Fail-Verification 'invalid_zip' 'Archive could not be opened as a zip file.'
    }
    try {
        $prefix = "$PackageName/"
        $entries = [Collections.Generic.List[object]]::new()
        $names = [Collections.Generic.List[string]]::new()
        $seen = [Collections.Generic.HashSet[string]]::new(
            [StringComparer]::OrdinalIgnoreCase
        )
        [int64]$totalBytes = 0
        [int64]$maxEntryBytes = 512 * 1MB
        [int64]$maxArchiveBytes = 1024 * 1MB
        foreach ($entry in $archive.Entries) {
            $fullName = [string]$entry.FullName
            if ([string]::IsNullOrEmpty($fullName) -or $fullName.Contains('\') -or
                -not $fullName.StartsWith($prefix, [StringComparison]::Ordinal)) {
                Fail-Verification 'archive_entry_path_invalid' 'Archive contains an unsafe entry path.'
            }
            $relative = $fullName.Substring($prefix.Length)
            Assert-SafeRelativePath -RelativePath $relative -Code 'archive_entry_path_invalid'
            if (-not $seen.Add($relative)) {
                Fail-Verification 'archive_entry_path_invalid' 'Archive contains duplicate entry paths.'
            }
            $unixMode = ($entry.ExternalAttributes -shr 16) -band 0xF000
            if ($unixMode -eq 0xA000) {
                Fail-Verification 'archive_entry_path_invalid' 'Archive links are not allowed.'
            }
            $length = [int64]$entry.Length
            $totalBytes += $length
            if ($length -lt 0 -or $length -gt $maxEntryBytes -or
                $totalBytes -gt $maxArchiveBytes) {
                Fail-Verification 'archive_size_limit_exceeded' 'Archive exceeds package size limits.'
            }
            $names.Add($relative)
            $entries.Add([pscustomobject]@{ Entry = $entry; Relative = $relative; Length = $length })
        }
        Assert-ExactStringSet -Actual $names.ToArray() -Expected $ExpectedRelativeFiles `
            -Code 'archive_entry_set_mismatch' `
            -Message 'Archive does not contain exactly the 13 expected package files.'
        return [pscustomobject]@{ Archive = $archive; Entries = $entries }
    } catch {
        $archive.Dispose()
        throw
    }
}

function Expand-ValidatedArchive {
    param(
        [Parameter(Mandatory)][object]$ValidatedArchive,
        [Parameter(Mandatory)][string]$PackageName,
        [Parameter(Mandatory)][string]$TempRoot,
        [string[]]$ExpectedRelativeFiles
    )
    $archive = $ValidatedArchive.Archive
    try {
        $extractRoot = Join-Path $TempRoot 'extract'
        [void][IO.Directory]::CreateDirectory($extractRoot)
        $packageRoot = Join-Path $extractRoot $PackageName
        [void][IO.Directory]::CreateDirectory($packageRoot)
        $rootPrefix = [IO.Path]::TrimEndingDirectorySeparator($packageRoot) +
            [IO.Path]::DirectorySeparatorChar
        foreach ($item in $ValidatedArchive.Entries) {
            $destination = [IO.Path]::GetFullPath(
                (Join-Path $packageRoot $item.Relative.Replace('/', '\'))
            )
            if (-not $destination.StartsWith($rootPrefix, [StringComparison]::OrdinalIgnoreCase)) {
                Fail-Verification 'archive_entry_path_invalid' 'Archive entry escapes extraction root.'
            }
            $parent = Split-Path -Parent $destination
            [void][IO.Directory]::CreateDirectory($parent)
            $input = $item.Entry.Open()
            try {
                $output = [IO.File]::Open(
                    $destination,
                    [IO.FileMode]::CreateNew,
                    [IO.FileAccess]::Write,
                    [IO.FileShare]::None
                )
                try { $input.CopyTo($output) } finally { $output.Dispose() }
            } finally {
                $input.Dispose()
            }
            if ((Get-Item -LiteralPath $destination -Force).Length -ne $item.Length) {
                Fail-Verification 'archive_extraction_failed' 'Extracted file size mismatch.'
            }
        }
        $items = @(Get-ChildItem -LiteralPath $packageRoot -Recurse -Force)
        foreach ($item in $items) {
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                Fail-Verification 'archive_entry_path_invalid' 'Extracted content contains a reparse point.'
            }
        }
        $actualRelative = @(
            $items |
                Where-Object { -not $_.PSIsContainer } |
                ForEach-Object {
                    [IO.Path]::GetRelativePath($packageRoot, $_.FullName).Replace('\', '/')
                }
        )
        Assert-ExactStringSet -Actual $actualRelative -Expected $ExpectedRelativeFiles `
            -Code 'archive_entry_set_mismatch' `
            -Message 'Extracted package does not contain exactly the 13 expected files.'
        return $packageRoot
    } catch {
        if ($_.Exception.Data.Contains('VerificationCode')) { throw }
        Fail-Verification 'archive_extraction_failed' 'Archive could not be extracted safely.'
    } finally {
        $archive.Dispose()
    }
}

function Test-PackageManifest {
    param([Parameter(Mandatory)][string]$PackageRoot)
    $manifestPath = Join-Path $PackageRoot 'MANIFEST.sha256'
    $text = Read-StrictUtf8Text -Path $manifestPath -Code 'manifest_format_invalid'
    $text = $text.Replace("`r`n", "`n")
    if ($text.Contains("`r") -or -not $text.EndsWith("`n")) {
        Fail-Verification 'manifest_format_invalid' 'MANIFEST.sha256 line endings are invalid.'
    }
    $lines = @($text.Substring(0, $text.Length - 1) -split "`n")
    if ($lines.Count -eq 0 -or $lines.Count -gt 256) {
        Fail-Verification 'manifest_format_invalid' 'MANIFEST.sha256 has an invalid record count.'
    }
    $seen = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    $manifestNames = [Collections.Generic.List[string]]::new()
    foreach ($line in $lines) {
        $match = [regex]::Match($line, '^([0-9A-Fa-f]{64})  (.+)$')
        if (-not $match.Success) {
            Fail-Verification 'manifest_format_invalid' 'MANIFEST.sha256 contains an invalid line.'
        }
        $relative = $match.Groups[2].Value
        Assert-SafeRelativePath -RelativePath $relative -Code 'manifest_format_invalid'
        if ($relative -ceq 'MANIFEST.sha256' -or -not $seen.Add($relative)) {
            Fail-Verification 'manifest_format_invalid' 'MANIFEST.sha256 contains an invalid entry.'
        }
        $filePath = [IO.Path]::GetFullPath(
            (Join-Path $PackageRoot $relative.Replace('/', '\'))
        )
        $rootPrefix = [IO.Path]::TrimEndingDirectorySeparator($PackageRoot) +
            [IO.Path]::DirectorySeparatorChar
        if (-not $filePath.StartsWith($rootPrefix, [StringComparison]::OrdinalIgnoreCase) -or
            -not (Test-Path -LiteralPath $filePath -PathType Leaf)) {
            Fail-Verification 'manifest_missing_file' 'MANIFEST.sha256 names a missing package file.'
        }
        $actual = (Get-FileHash -LiteralPath $filePath -Algorithm SHA256).Hash.ToLowerInvariant()
        if (-not [StringComparer]::Ordinal.Equals($actual, $match.Groups[1].Value.ToLowerInvariant())) {
            Fail-Verification 'manifest_hash_mismatch' 'A package file does not match MANIFEST.sha256.'
        }
        $manifestNames.Add($relative)
    }
    $expected = @($script:ExpectedRelativeFiles | Where-Object { $_ -cne 'MANIFEST.sha256' })
    Assert-ExactStringSet -Actual $manifestNames.ToArray() -Expected $expected `
        -Code 'manifest_entry_set_mismatch' `
        -Message 'MANIFEST.sha256 does not cover exactly the expected package files.'
    return $manifestNames.Count
}

function Test-PackageExecutables {
    param([Parameter(Mandatory)][string]$PackageRoot)
    foreach ($binaryName in $script:RequiredBinaries) {
        $binaryPath = Join-Path (Join-Path $PackageRoot 'bin') $binaryName
        if (-not (Test-Path -LiteralPath $binaryPath -PathType Leaf)) {
            Fail-Verification 'expected_executable_missing' "Expected executable is missing: $binaryName"
        }
        $item = Get-Item -LiteralPath $binaryPath -Force -ErrorAction Stop
        if ($item.Length -lt 64) {
            Fail-Verification 'executable_invalid' "Expected executable is truncated: $binaryName"
        }
        $stream = [IO.File]::OpenRead($binaryPath)
        try {
            $header = [byte[]]::new(2)
            $read = $stream.Read($header, 0, 2)
        } finally {
            $stream.Dispose()
        }
        if ($read -ne 2 -or $header[0] -ne 0x4D -or $header[1] -ne 0x5A) {
            Fail-Verification 'executable_invalid' "Expected PE executable header is invalid: $binaryName"
        }
    }
    return $script:RequiredBinaries.Count
}

function Test-BuildInfo {
    param(
        [Parameter(Mandatory)][string]$PackageRoot,
        [Parameter(Mandatory)][string]$PackageName,
        [Parameter(Mandatory)][string]$ExpectedCommit,
        [string]$ExpectedPlatform,
        [string]$ExpectedConfiguration
    )
    $path = Join-Path $PackageRoot 'BUILD-INFO.json'
    $raw = Read-StrictUtf8Text -Path $path -Code 'build_info_invalid'
    try {
        $info = $raw | ConvertFrom-Json -Depth 16 -ErrorAction Stop
    } catch {
        Fail-Verification 'build_info_invalid' 'BUILD-INFO.json is not valid JSON.'
    }
    if ($null -eq $info -or $info -isnot [pscustomobject]) {
        Fail-Verification 'build_info_schema_invalid' 'BUILD-INFO.json must be a JSON object.'
    }
    $fields = @(
        'schema_version', 'package_name', 'version', 'target', 'configuration',
        'git_commit', 'source_date_epoch', 'rustc', 'cargo', 'build_script',
        'entrypoints', 'includes_demo_entrypoints', 'includes_encrypted_runtime'
    )
    Assert-ExactStringSet -Actual @($info.PSObject.Properties.Name) -Expected $fields `
        -Code 'build_info_schema_invalid' -Message 'BUILD-INFO.json fields do not match schema 1.'
    $schema = $info.schema_version
    if ((-not ($schema -is [int] -or $schema -is [long])) -or [long]$schema -ne 1) {
        Fail-Verification 'build_info_schema_invalid' 'BUILD-INFO.json schema_version must be 1.'
    }
    foreach ($field in @(
        'package_name', 'version', 'target', 'configuration', 'git_commit',
        'rustc', 'cargo', 'build_script'
    )) {
        $value = $info.PSObject.Properties[$field].Value
        if ($value -isnot [string] -or [string]::IsNullOrWhiteSpace($value)) {
            Fail-Verification 'build_info_schema_invalid' "BUILD-INFO.json field is empty: $field"
        }
    }
    if ($info.package_name -cne $PackageName -or
        $info.version -notmatch '^[0-9A-Za-z][0-9A-Za-z.+-]{0,63}$') {
        Fail-Verification 'build_info_identity_mismatch' 'BUILD-INFO.json package identity is invalid.'
    }
    $target = [string]$info.target
    $platform = if ($target -match '^x86_64-pc-windows-(?:msvc|gnu)$') {
        'windows-x64'
    } elseif ($target -match '^aarch64-pc-windows-(?:msvc|gnu)$') {
        'windows-arm64'
    } else {
        Fail-Verification 'build_info_platform_invalid' 'BUILD-INFO.json target is not a Windows target.'
    }
    if ($platform -notin @('windows-x64', 'windows-arm64') -or
        -not $PackageName.EndsWith("-$platform", [StringComparison]::Ordinal)) {
        Fail-Verification 'build_info_platform_mismatch' 'Package name does not match its platform.'
    }
    if (-not [string]::IsNullOrWhiteSpace($ExpectedPlatform) -and
        $ExpectedPlatform -cne $platform) {
        Fail-Verification 'build_info_platform_mismatch' 'BUILD-INFO.json platform is unexpected.'
    }
    return [pscustomobject]@{
        Version = [string]$info.version
        Target = $target
        Platform = $platform
        Configuration = [string]$info.configuration
        Commit = [string]$info.git_commit
        SourceDateEpoch = $info.source_date_epoch
        Rustc = [string]$info.rustc
        Cargo = [string]$info.cargo
        BuildScript = [string]$info.build_script
        Entrypoints = @($info.entrypoints)
        IncludesDemoEntrypoints = $info.includes_demo_entrypoints
        IncludesEncryptedRuntime = $info.includes_encrypted_runtime
    }
}

function Assert-BuildInfoContents {
    param(
        [Parameter(Mandatory)][object]$Info,
        [Parameter(Mandatory)][string]$ExpectedCommit,
        [string]$ExpectedConfiguration
    )
    if ($Info.Configuration -cnotin @('Release', 'Debug')) {
        Fail-Verification 'build_info_schema_invalid' 'BUILD-INFO.json configuration is invalid.'
    }
    if (-not [string]::IsNullOrWhiteSpace($ExpectedConfiguration) -and
        $Info.Configuration -cne $ExpectedConfiguration) {
        Fail-Verification 'build_info_configuration_mismatch' 'BUILD-INFO.json configuration is unexpected.'
    }
    if ($Info.Commit -cnotmatch '^[0-9a-f]{40}$') {
        Fail-Verification 'build_info_commit_invalid' 'BUILD-INFO.json git_commit is not a 40-hex commit.'
    }
    if (-not [StringComparer]::Ordinal.Equals($Info.Commit, $ExpectedCommit)) {
        Fail-Verification 'build_info_commit_mismatch' 'BUILD-INFO.json commit does not match the expected commit.'
    }
    $epoch = $Info.SourceDateEpoch
    if ((-not ($epoch -is [int] -or $epoch -is [long])) -or [long]$epoch -le 0) {
        Fail-Verification 'build_info_schema_invalid' 'BUILD-INFO.json source_date_epoch is invalid.'
    }
    if (-not $Info.Rustc.StartsWith('rustc ', [StringComparison]::Ordinal) -or
        -not $Info.Cargo.StartsWith('cargo ', [StringComparison]::Ordinal)) {
        Fail-Verification 'build_info_schema_invalid' 'BUILD-INFO.json toolchain fields are invalid.'
    }
    if ($Info.BuildScript -cne 'scripts/build-windows-beta.ps1') {
        Fail-Verification 'build_info_schema_invalid' 'BUILD-INFO.json build_script is unexpected.'
    }
    if ($Info.IncludesDemoEntrypoints -isnot [bool] -or $Info.IncludesDemoEntrypoints -ne $false -or
        $Info.IncludesEncryptedRuntime -isnot [bool] -or $Info.IncludesEncryptedRuntime -ne $true) {
        Fail-Verification 'build_info_schema_invalid' 'BUILD-INFO.json runtime flags are invalid.'
    }
    $expectedEntrypoints = @($script:RequiredBinaries | ForEach-Object { "bin/$_" })
    $actualEntrypoints = @($Info.Entrypoints)
    if ($actualEntrypoints.Count -ne $expectedEntrypoints.Count) {
        Fail-Verification 'build_info_schema_invalid' 'BUILD-INFO.json entrypoints are invalid.'
    }
    for ($index = 0; $index -lt $expectedEntrypoints.Count; $index++) {
        if ($actualEntrypoints[$index] -isnot [string] -or
            $actualEntrypoints[$index] -cne $expectedEntrypoints[$index]) {
            Fail-Verification 'build_info_schema_invalid' 'BUILD-INFO.json entrypoints are invalid.'
        }
    }
}

function Resolve-ExpectedCommit {
    param(
        [string]$Override,
        [Parameter(Mandatory)][string]$RepoRoot
    )
    if (-not [string]::IsNullOrWhiteSpace($Override)) {
        if ($Override -notmatch '^[0-9a-fA-F]{40}$') {
            Fail-Verification 'invalid_commit_argument' 'ExpectedGitCommit must be 40 hexadecimal characters.' 2
        }
        return $Override.ToLowerInvariant()
    }
    try {
        $output = @(& git -C $RepoRoot rev-parse --verify HEAD 2>$null)
        $exitCode = $LASTEXITCODE
    } catch {
        Fail-Verification 'expected_commit_unavailable' 'Git HEAD could not be resolved.' 2
    }
    if ($exitCode -ne 0 -or $output.Count -ne 1 -or
        ([string]$output[0]).Trim() -notmatch '^[0-9a-fA-F]{40}$') {
        Fail-Verification 'expected_commit_unavailable' 'Git HEAD could not be resolved.' 2
    }
    return ([string]$output[0]).Trim().ToLowerInvariant()
}

function Invoke-IsolatedDoctor {
    param(
        [Parameter(Mandatory)][string]$ExecutablePath,
        [Parameter(Mandatory)][string]$IsolatedDataDir
    )
    $variableNames = @(
        'THENDOCK_DATA_DIR', 'THENDOCK_KEY_PROVIDER', 'THENDOCK_PASSPHRASE',
        'THENDOCK_TEST_FAST_KDF', 'THENDOCK_UI_BIND', 'THENDOCK_UI_AGENT_ID',
        'THENDOCK_DEVICE_ID'
    )
    $previous = [Collections.Generic.Dictionary[string, string]]::new()
    foreach ($name in $variableNames) {
        $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
    }
    $passphrase = [guid]::NewGuid().ToString('N') + [guid]::NewGuid().ToString('N')
    $lines = @()
    $exitCode = $null
    $launchFailed = $false
    try {
        $values = @{
            THENDOCK_DATA_DIR = $IsolatedDataDir
            THENDOCK_KEY_PROVIDER = 'passphrase'
            THENDOCK_PASSPHRASE = $passphrase
            THENDOCK_TEST_FAST_KDF = '1'
            THENDOCK_UI_BIND = '127.0.0.1:0'
            THENDOCK_UI_AGENT_ID = 'local-user'
            THENDOCK_DEVICE_ID = 'local-device'
        }
        foreach ($entry in $values.GetEnumerator()) {
            [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value, 'Process')
        }
        $lines = @(& $ExecutablePath doctor --json 2>$null)
        $exitCode = $LASTEXITCODE
    } catch {
        $launchFailed = $true
    } finally {
        foreach ($name in $variableNames) {
            [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process')
        }
    }
    if ($launchFailed -or $exitCode -ne 0) {
        Fail-Verification 'doctor_command_failed' 'Packaged thendock.exe doctor command failed.'
    }
    return ($lines -join "`n")
}

function Test-DoctorReport {
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string]$Text,
        [Parameter(Mandatory)][string]$IsolatedDataDir
    )
    try {
        $report = $Text | ConvertFrom-Json -Depth 16 -ErrorAction Stop
    } catch {
        Fail-Verification 'doctor_report_invalid' 'Packaged doctor did not return valid JSON.'
    }
    if ($null -eq $report -or $report -isnot [pscustomobject]) {
        Fail-Verification 'doctor_report_invalid' 'Packaged doctor JSON must be an object.'
    }
    foreach ($field in @('status', 'data_dir', 'data_dir_writable', 'key_provider',
        'key_unlocked', 'metadata')) {
        if ($null -eq $report.PSObject.Properties[$field]) {
            Fail-Verification 'doctor_report_invalid' 'Packaged doctor report is missing a field.'
        }
    }
    if ($report.status -cne 'ok' -or
        $report.data_dir_writable -isnot [bool] -or -not $report.data_dir_writable -or
        $report.key_unlocked -isnot [bool] -or -not $report.key_unlocked -or
        $report.key_provider -cne 'passphrase-argon2id' -or
        $null -eq $report.metadata -or $report.metadata -isnot [pscustomobject] -or
        $null -eq $report.metadata.PSObject.Properties['schema_version'] -or
        (-not ($report.metadata.schema_version -is [int] -or
            $report.metadata.schema_version -is [long])) -or
        [long]$report.metadata.schema_version -ne 2) {
        Fail-Verification 'doctor_report_unhealthy' 'Packaged doctor report did not pass expected checks.'
    }
    $expectedDataDir = [IO.Path]::TrimEndingDirectorySeparator(
        [IO.Path]::GetFullPath($IsolatedDataDir)
    )
    $actualDataDir = [IO.Path]::TrimEndingDirectorySeparator(
        [IO.Path]::GetFullPath([string]$report.data_dir)
    )
    if (-not [StringComparer]::OrdinalIgnoreCase.Equals($expectedDataDir, $actualDataDir)) {
        Fail-Verification 'doctor_isolation_failed' 'Packaged doctor did not use the isolated data directory.'
    }
    return [ordered]@{
        status = 'ok'
        key_provider = 'passphrase-argon2id'
        key_unlocked = $true
        schema_version = 2
    }
}

function Remove-VerifierTempRoot {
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
            $leaf -notmatch '^\.thendock-package-verify-[0-9a-f]{32}$') {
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

$zipFull = $null
$tempBase = $null
$tempRoot = $null
$verification = $null
$exitCode = 0
$errorCode = $null
$errorMessage = $null
$cleanupCompleted = $true

try {
    if (-not $IsWindows -and $env:OS -ne 'Windows_NT') {
        Fail-Verification 'windows_only' 'Windows Beta package verification requires Windows.' 2
    }
    if (-not [string]::IsNullOrWhiteSpace($ExpectedConfiguration) -and
        $ExpectedConfiguration -cne 'Release' -and $ExpectedConfiguration -cne 'Debug') {
        Fail-Verification 'invalid_configuration_argument' 'ExpectedConfiguration must be Release or Debug.' 2
    }
    if (-not [string]::IsNullOrWhiteSpace($ExpectedPlatform) -and
        $ExpectedPlatform -cnotin @('windows-x64', 'windows-arm64')) {
        Fail-Verification 'invalid_platform_argument' 'ExpectedPlatform is invalid.' 2
    }
    $repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
    $zipFull = Resolve-SafeInputFile -Path $ZipPath -Label 'ZipPath'
    if ([IO.Path]::GetExtension($zipFull) -ine '.zip') {
        Fail-Verification 'invalid_path_argument' 'ZipPath must name a zip archive.' 2
    }
    $checksumFull = if ([string]::IsNullOrWhiteSpace($ChecksumPath)) {
        Resolve-SafeInputFile -Path ($zipFull + '.sha256') -Label 'ChecksumPath'
    } else {
        Resolve-SafeInputFile -Path $ChecksumPath -Label 'ChecksumPath'
    }
    $expectedCommit = Resolve-ExpectedCommit -Override $ExpectedGitCommit -RepoRoot $repoRoot
    $packageName = [IO.Path]::GetFileNameWithoutExtension($zipFull)
    if ($packageName -cnotmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$') {
        Fail-Verification 'archive_name_invalid' 'Archive base name is not a safe package name.'
    }
    $archiveDigest = Test-ArchiveChecksum -ArchivePath $zipFull -ChecksumFile $checksumFull
    $tempBase = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    if (-not (Test-Path -LiteralPath $tempBase -PathType Container)) {
        Fail-Verification 'temporary_directory_unavailable' 'System temporary directory is unavailable.'
    }
    $tempRoot = Join-Path $tempBase (
        '.thendock-package-verify-' + [guid]::NewGuid().ToString('N')
    )
    [void][IO.Directory]::CreateDirectory($tempRoot)
    $validatedArchive = Open-AndValidateArchive -ArchivePath $zipFull `
        -PackageName $packageName -ExpectedRelativeFiles $script:ExpectedRelativeFiles
    $packageRoot = Expand-ValidatedArchive -ValidatedArchive $validatedArchive `
        -PackageName $packageName -TempRoot $tempRoot `
        -ExpectedRelativeFiles $script:ExpectedRelativeFiles
    $manifestCount = Test-PackageManifest -PackageRoot $packageRoot
    $executableCount = Test-PackageExecutables -PackageRoot $packageRoot
    $buildInfo = Test-BuildInfo -PackageRoot $packageRoot -PackageName $packageName `
        -ExpectedCommit $expectedCommit -ExpectedPlatform $ExpectedPlatform `
        -ExpectedConfiguration $ExpectedConfiguration
    Assert-BuildInfoContents -Info $buildInfo -ExpectedCommit $expectedCommit `
        -ExpectedConfiguration $ExpectedConfiguration
    $doctorDataDir = Join-Path $tempRoot 'doctor-data'
    [void][IO.Directory]::CreateDirectory($doctorDataDir)
    $doctorText = Invoke-IsolatedDoctor -ExecutablePath (Join-Path $packageRoot 'bin\thendock.exe') `
        -IsolatedDataDir $doctorDataDir
    $doctorResult = Test-DoctorReport -Text $doctorText -IsolatedDataDir $doctorDataDir
    $verification = [ordered]@{
        schema_version = 1
        kind = $script:VerificationKind
        status = 'pass'
        package_name = $packageName
        version = $buildInfo.Version
        target = $buildInfo.Target
        platform = $buildInfo.Platform
        configuration = $buildInfo.Configuration
        git_commit = $buildInfo.Commit
        archive_sha256 = $archiveDigest
        checksum_file_verified = $true
        archive_entries_verified = $script:ExpectedRelativeFiles.Count
        expected_files_verified = $script:ExpectedRelativeFiles.Count
        executables_verified = $executableCount
        manifest_entries_verified = $manifestCount
        doctor = $doctorResult
    }
} catch {
    $exitCode = 1
    $errorCode = 'verification_failed'
    $errorMessage = 'Package verification failed while processing local inputs.'
    if ($_.Exception.Data.Contains('VerificationCode')) {
        $errorCode = [string]$_.Exception.Data['VerificationCode']
        $exitCode = [int]$_.Exception.Data['VerificationExitCode']
        $errorMessage = Get-SanitizedText -Value $_.Exception.Message `
            -Fallback 'Package verification failed.' -MaxLength 240
    }
} finally {
    if ($null -ne $tempRoot) {
        $cleanupCompleted = Remove-VerifierTempRoot -Path $tempRoot -TempBase $tempBase
    }
}

if ($exitCode -eq 0 -and -not $cleanupCompleted) {
    $exitCode = 1
    $errorCode = 'temporary_cleanup_failed'
    $errorMessage = 'Temporary verification workspace could not be removed.'
}
if ($exitCode -eq 0) {
    $verification['cleanup_completed'] = $true
    $verification['not_full_beta_acceptance'] = $true
    $verification['verification_scope'] = 'archive_integrity_manifest_and_isolated_doctor_only'
    $verification['limitations'] = @(
        'Does not exercise real display, capture, third-party application restore, or UI behavior.'
        'Does not replace clean Windows 11 install/uninstall, 8-hour endurance, or manual acceptance.'
    )
    $result = $verification
} else {
    $result = [ordered]@{
        schema_version = 1
        kind = $script:VerificationKind
        status = 'fail'
        error_code = $errorCode
        error = $errorMessage
        cleanup_completed = [bool]$cleanupCompleted
        not_full_beta_acceptance = $true
    }
}
$result | ConvertTo-Json -Depth 10
exit $exitCode
