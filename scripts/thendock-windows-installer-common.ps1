#Requires -Version 7.0
Set-StrictMode -Version Latest

function Stop-Installer {
    param(
        [Parameter(Mandatory)][string]$Code,
        [Parameter(Mandatory)][string]$Message,
        [int]$ExitCode = 3
    )
    $exception = [InvalidOperationException]::new($Message)
    $exception.Data['InstallerCode'] = $Code
    $exception.Data['InstallerExitCode'] = $ExitCode
    throw $exception
}

function Get-PackageExpectedFiles {
    return @(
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
}

function Read-StrictUtf8File {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Code
    )
    try {
        $encoding = [Text.UTF8Encoding]::new($false, $true)
        $text = [IO.File]::ReadAllText($Path, $encoding)
    } catch {
        Stop-Installer $Code 'Expected a readable UTF-8 file.' 2
    }
    if ($text.Length -gt 0 -and $text[0] -eq [char]0xFEFF) {
        return $text.Substring(1)
    }
    return $text
}

function Read-InstallerJsonFile {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Code
    )
    $text = Read-StrictUtf8File -Path $Path -Code $Code
    try {
        $value = $text | ConvertFrom-Json -Depth 32 -ErrorAction Stop
    } catch {
        Stop-Installer $Code 'JSON content is invalid.' 2
    }
    if ($null -eq $value -or $value -isnot [pscustomobject]) {
        Stop-Installer $Code 'JSON content must be an object.' 2
    }
    return $value
}

function Assert-InstallerObjectFields {
    param(
        [Parameter(Mandatory)][object]$Value,
        [Parameter(Mandatory)][string[]]$Expected,
        [Parameter(Mandatory)][string]$Code
    )
    $actual = @($Value.PSObject.Properties.Name)
    if ($actual.Count -ne $Expected.Count) {
        Stop-Installer $Code 'JSON object fields do not match the expected schema.' 2
    }
    foreach ($name in $Expected) {
        if ($null -eq $Value.PSObject.Properties[$name]) {
            Stop-Installer $Code 'JSON object is missing an expected field.' 2
        }
    }
}

function Test-InstallerPathIsRoot {
    param([Parameter(Mandatory)][string]$Path)
    $full = [IO.Path]::GetFullPath($Path)
    $root = [IO.Path]::GetPathRoot($full)
    return [StringComparer]::OrdinalIgnoreCase.Equals(
        $full.TrimEnd([char[]]@('\', '/')),
        $root.TrimEnd([char[]]@('\', '/'))
    )
}

function Test-InstallerPathWithin {
    param(
        [Parameter(Mandatory)][string]$Child,
        [Parameter(Mandatory)][string]$Parent
    )
    $childFull = [IO.Path]::GetFullPath($Child)
    $parentFull = [IO.Path]::GetFullPath($Parent)
    $prefix = [IO.Path]::TrimEndingDirectorySeparator($parentFull) +
        [IO.Path]::DirectorySeparatorChar
    return $childFull.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)
}

function Assert-InstallerPathHasNoReparsePoint {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Code
    )
    $cursor = [IO.Path]::GetFullPath($Path)
    while (-not [string]::IsNullOrEmpty($cursor)) {
        if (Test-Path -LiteralPath $cursor) {
            $item = Get-Item -LiteralPath $cursor -Force -ErrorAction Stop
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                Stop-Installer $Code 'A path component is a reparse point.' 2
            }
        }
        $parent = Split-Path -Parent $cursor
        if ([string]::IsNullOrEmpty($parent) -or $parent -eq $cursor) { break }
        $cursor = $parent
    }
}

function Resolve-InstallerAbsolutePath {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Label,
        [switch]$AllowExistingFile,
        [switch]$MustExist
    )
    if ([string]::IsNullOrWhiteSpace($Path) -or $Path -eq '-' -or
        $Path.IndexOfAny([IO.Path]::GetInvalidPathChars()) -ge 0 -or
        $Path.IndexOfAny([char[]]'*?<>|') -ge 0) {
        Stop-Installer 'invalid_path_argument' "$Label is not a valid path." 2
    }
    $full = [IO.Path]::GetFullPath($Path)
    $root = [IO.Path]::GetPathRoot($full)
    if ([string]::IsNullOrEmpty($root) -or
        $full.TrimEnd([char[]]@('\', '/')) -eq
            $root.TrimEnd([char[]]@('\', '/')) -or
        $full.Substring($root.Length).Contains(':')) {
        Stop-Installer 'invalid_path_argument' "$Label cannot be a filesystem root or contain an alternate data stream." 2
    }
    if (-not $full.EndsWith([IO.Path]::DirectorySeparatorChar) -and
        -not $full.EndsWith([IO.Path]::AltDirectorySeparatorChar)) {
        $leaf = [IO.Path]::GetFileName($full)
        if ([string]::IsNullOrWhiteSpace($leaf) -or
            $leaf.TrimEnd([char[]]@(' ', '.')) -ne $leaf -or
            $leaf -match '^(?i)(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(\..*)?$') {
            Stop-Installer 'invalid_path_argument' "$Label has an invalid leaf name." 2
        }
    }
    Assert-InstallerPathHasNoReparsePoint -Path $full -Code 'invalid_path_argument'
    if (Test-Path -LiteralPath $full) {
        $item = Get-Item -LiteralPath $full -Force -ErrorAction Stop
        if ($item.PSIsContainer) {
            return [IO.Path]::TrimEndingDirectorySeparator($full)
        }
        if (-not $AllowExistingFile) {
            Stop-Installer 'invalid_path_argument' "$Label must name a directory." 2
        }
        return $full
    }
    if ($MustExist) {
        Stop-Installer 'input_path_missing' "$Label does not exist." 2
    }
    return [IO.Path]::TrimEndingDirectorySeparator($full)
}

function Assert-ProtectedInstallerPath {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Label
    )
    $full = [IO.Path]::GetFullPath($Path)
    if (Test-InstallerPathIsRoot -Path $full) {
        Stop-Installer 'protected_path' "$Label cannot be a filesystem root." 2
    }
    $protected = @(
        $env:USERPROFILE,
        $env:LOCALAPPDATA,
        $env:APPDATA,
        $env:ProgramFiles,
        ${env:ProgramFiles(x86)},
        $env:ProgramData,
        $env:SystemRoot,
        $PSHOME
    ) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    foreach ($candidate in $protected) {
        $candidateFull = [IO.Path]::TrimEndingDirectorySeparator(
            [IO.Path]::GetFullPath($candidate)
        )
        if ([StringComparer]::OrdinalIgnoreCase.Equals($full, $candidateFull)) {
            Stop-Installer 'protected_path' "$Label cannot equal a protected system or user directory." 2
        }
    }
}

function Assert-DisjointInstallerPaths {
    param(
        [Parameter(Mandatory)][string]$First,
        [Parameter(Mandatory)][string]$Second
    )
    if ([StringComparer]::OrdinalIgnoreCase.Equals($First, $Second) -or
        (Test-InstallerPathWithin -Child $First -Parent $Second) -or
        (Test-InstallerPathWithin -Child $Second -Parent $First)) {
        Stop-Installer 'overlapping_install_and_data_paths' 'InstallDirectory and DataDirectory must be separate and non-nested.' 2
    }
}

function Assert-InstallerSyntheticRoot {
    param([Parameter(Mandatory)][string]$Root)
    $full = Resolve-InstallerAbsolutePath -Path $Root -Label 'SyntheticRoot' -MustExist
    if (-not (Test-Path -LiteralPath $full -PathType Container)) {
        Stop-Installer 'invalid_synthetic_root' 'SyntheticRoot must name a directory.' 2
    }
    $tempBase = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    if (-not (Test-InstallerPathWithin -Child $full -Parent $tempBase)) {
        Stop-Installer 'invalid_synthetic_root' 'SyntheticRoot must be below the system temporary directory.' 2
    }
    $leaf = [IO.Path]::GetFileName($full)
    if ($leaf -cnotmatch '^ThenDock-synthetic-[0-9a-f]{32}$') {
        Stop-Installer 'invalid_synthetic_root' `
            'SyntheticRoot must use a unique ThenDock-synthetic-<32-hex> directory name.' 2
    }
    Assert-InstallerPathHasNoReparsePoint -Path $full -Code 'invalid_synthetic_root'
    return $full
}

function Assert-InstallerPathWithinSyntheticRoot {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$SyntheticRoot,
        [Parameter(Mandatory)][string]$Label
    )
    $full = [IO.Path]::GetFullPath($Path)
    if (-not (Test-InstallerPathWithin -Child $full -Parent $SyntheticRoot)) {
        Stop-Installer 'synthetic_path_outside_root' `
            "$Label must be strictly inside SyntheticRoot." 2
    }
}

function New-InstallerWebView2Prerequisite {
    param(
        [AllowEmptyString()][string]$RuntimeVersion,
        [Parameter(Mandatory)][string]$Architecture,
        [AllowEmptyString()][string]$Guidance
    )
    if ($Architecture -cnotin @('windows-x64', 'windows-arm64')) {
        Stop-Installer 'invalid_architecture' 'Architecture must identify a supported Windows platform.' 2
    }
    if (-not [string]::IsNullOrWhiteSpace($RuntimeVersion)) {
        $parsed = $null
        if (-not [version]::TryParse($RuntimeVersion, [ref]$parsed) -or
            ($parsed.Major -le 0 -and $parsed.Minor -le 0 -and
                $parsed.Build -le 0 -and $parsed.Revision -le 0)) {
            Stop-Installer 'webview2_version_invalid' `
                'Detected WebView2 runtime version is invalid.' 2
        }
        $RuntimeVersion = $parsed.ToString()
    }
    return [ordered]@{
        status = if ([string]::IsNullOrWhiteSpace($RuntimeVersion)) {
            'missing'
        } else {
            'present'
        }
        runtime = 'Microsoft Edge WebView2 Evergreen Runtime'
        detected_version = if ([string]::IsNullOrWhiteSpace($RuntimeVersion)) {
            $null
        } else {
            $RuntimeVersion
        }
        required_architecture = $Architecture
        guidance = if ([string]::IsNullOrWhiteSpace($RuntimeVersion)) {
            $Guidance
        } else {
            ''
        }
        installer_installs_prerequisite = $false
    }
}

function Assert-SafeRelativePackagePath {
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string]$RelativePath,
        [Parameter(Mandatory)][string]$Code
    )
    if ([string]::IsNullOrEmpty($RelativePath) -or $RelativePath.Contains('\') -or
        $RelativePath.StartsWith('/') -or $RelativePath.EndsWith('/') -or
        $RelativePath.Contains(':') -or $RelativePath -match '[\x00-\x1f\x7f]') {
        Stop-Installer $Code 'A packaged path is unsafe.' 2
    }
    foreach ($segment in $RelativePath.Split('/')) {
        if ([string]::IsNullOrEmpty($segment) -or $segment -eq '.' -or $segment -eq '..' -or
            $segment.TrimEnd([char[]]@(' ', '.')) -cne $segment -or
            $segment.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -ge 0 -or
            $segment.IndexOfAny([char[]]'*?<>|"') -ge 0 -or
            $segment -match '^(?i)(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(\..*)?$') {
            Stop-Installer $Code 'A packaged path contains an unsafe segment.' 2
        }
    }
}

function Assert-InstallerExactFileSet {
    param(
        [Parameter(Mandatory)][string]$Root,
        [Parameter(Mandatory)][string[]]$Expected,
        [Parameter(Mandatory)][string]$Code
    )
    $actual = @(
        Get-ChildItem -LiteralPath $Root -Recurse -Force |
            Where-Object { -not $_.PSIsContainer } |
            ForEach-Object {
                [IO.Path]::GetRelativePath($Root, $_.FullName).Replace('\', '/')
            }
    )
    $actualSet = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($name in $actual) {
        if (-not $actualSet.Add($name)) {
            Stop-Installer $Code 'A packaged file path is duplicated.' 2
        }
    }
    if ($actualSet.Count -ne $Expected.Count) {
        Stop-Installer $Code 'Packaged file set does not match the expected manifest.' 2
    }
    foreach ($name in $Expected) {
        if (-not $actualSet.Contains($name)) {
            Stop-Installer $Code 'Packaged file set does not match the expected manifest.' 2
        }
    }
}

function Assert-InstallerNoReparseTree {
    param(
        [Parameter(Mandatory)][string]$Root,
        [Parameter(Mandatory)][string]$Code
    )
    $rootItem = Get-Item -LiteralPath $Root -Force -ErrorAction Stop
    if (($rootItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        Stop-Installer $Code 'Managed content contains a reparse point.' 2
    }
    $pending = [Collections.Generic.Stack[string]]::new()
    $pending.Push($rootItem.FullName)
    while ($pending.Count -gt 0) {
        $directory = $pending.Pop()
        foreach ($entry in [IO.Directory]::EnumerateFileSystemEntries($directory)) {
            $item = Get-Item -LiteralPath $entry -Force -ErrorAction Stop
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                Stop-Installer $Code 'Managed content contains a reparse point.' 2
            }
            if ($item.PSIsContainer) {
                $pending.Push($item.FullName)
            }
        }
    }
}

function Assert-SafeHashManifest {
    param(
        [Parameter(Mandatory)][string]$Root,
        [Parameter(Mandatory)][string]$ManifestPath,
        [Parameter(Mandatory)][string[]]$ExpectedRelativeFiles,
        [Parameter(Mandatory)][string]$Code
    )
    Assert-InstallerNoReparseTree -Root $Root -Code $Code
    $manifestName = [IO.Path]::GetFileName($ManifestPath)
    $text = Read-StrictUtf8File -Path $ManifestPath -Code $Code
    $text = $text.Replace("`r`n", "`n")
    if ($text.Contains("`r") -or -not $text.EndsWith("`n")) {
        Stop-Installer $Code 'Manifest line endings are invalid.' 2
    }
    $lines = @($text.Substring(0, $text.Length - 1) -split "`n")
    if ($lines.Count -eq 0 -or $lines.Count -gt 512) {
        Stop-Installer $Code 'Manifest record count is invalid.' 2
    }
    $seen = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    foreach ($line in $lines) {
        $match = [regex]::Match($line, '^([0-9A-Fa-f]{64})  (.+)$')
        if (-not $match.Success) {
            Stop-Installer $Code 'Manifest contains an invalid record.' 2
        }
        $relative = $match.Groups[2].Value
        Assert-SafeRelativePackagePath -RelativePath $relative -Code $Code
        if ($relative -ceq $manifestName -or -not $seen.Add($relative)) {
            Stop-Installer $Code 'Manifest contains an invalid or duplicate entry.' 2
        }
        $filePath = [IO.Path]::GetFullPath(
            (Join-Path $Root ($relative.Replace('/', '\')))
        )
        if (-not (Test-InstallerPathWithin -Child $filePath -Parent $Root) -or
            -not (Test-Path -LiteralPath $filePath -PathType Leaf)) {
            Stop-Installer $Code 'Manifest names a missing or escaping file.' 2
        }
        $actual = (Get-FileHash -LiteralPath $filePath -Algorithm SHA256).Hash.ToLowerInvariant()
        if (-not [StringComparer]::Ordinal.Equals(
            $actual,
            $match.Groups[1].Value.ToLowerInvariant()
        )) {
            Stop-Installer $Code 'A manifest file hash does not match.' 2
        }
    }
    $expected = @($ExpectedRelativeFiles | Where-Object { $_ -cne $manifestName })
    if ($seen.Count -ne $expected.Count) {
        Stop-Installer $Code 'Manifest does not cover the exact expected files.' 2
    }
    foreach ($name in $expected) {
        if (-not $seen.Contains($name)) {
            Stop-Installer $Code 'Manifest does not cover the exact expected files.' 2
        }
    }
    Assert-InstallerExactFileSet -Root $Root -Expected $ExpectedRelativeFiles -Code $Code
    return $seen.Count
}

function Expand-VerifiedPackageArchive {
    param(
        [Parameter(Mandatory)][string]$ZipPath,
        [Parameter(Mandatory)][string]$PackageName,
        [Parameter(Mandatory)][string]$DestinationRoot
    )
    $expected = @(Get-PackageExpectedFiles)
    Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop
    $archive = [IO.Compression.ZipFile]::OpenRead($ZipPath)
    try {
        $prefix = "$PackageName/"
        $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        $entries = [Collections.Generic.List[object]]::new()
        [int64]$total = 0
        foreach ($entry in $archive.Entries) {
            $fullName = [string]$entry.FullName
            if ($fullName.EndsWith('/')) {
                Stop-Installer 'package_entry_path_invalid' 'Package directory entries are not accepted.' 2
            }
            if (-not $fullName.StartsWith($prefix, [StringComparison]::Ordinal)) {
                Stop-Installer 'package_entry_path_invalid' 'Package entry is outside its package root.' 2
            }
            $relative = $fullName.Substring($prefix.Length)
            Assert-SafeRelativePackagePath -RelativePath $relative -Code 'package_entry_path_invalid'
            if (-not $seen.Add($relative)) {
                Stop-Installer 'package_entry_path_invalid' 'Package contains duplicate file paths.' 2
            }
            $length = [int64]$entry.Length
            $total += $length
            if ($length -lt 0 -or $length -gt 512MB -or $total -gt 1GB) {
                Stop-Installer 'package_size_limit_exceeded' 'Package exceeds extraction size limits.' 2
            }
            $entries.Add([pscustomobject]@{
                Entry = $entry
                Relative = $relative
                Length = $length
            })
        }
        if ($seen.Count -ne $expected.Count) {
            Stop-Installer 'package_entry_set_mismatch' 'Package file set does not match schema 1.' 2
        }
        foreach ($name in $expected) {
            if (-not $seen.Contains($name)) {
                Stop-Installer 'package_entry_set_mismatch' 'Package file set does not match schema 1.' 2
            }
        }
        if (Test-Path -LiteralPath $DestinationRoot) {
            $existing = Get-Item -LiteralPath $DestinationRoot -Force
            if (-not $existing.PSIsContainer -or
                @(Get-ChildItem -LiteralPath $DestinationRoot -Force).Count -ne 0) {
                Stop-Installer 'staging_destination_not_empty' 'Staging destination must be absent or empty.' 3
            }
        }
        [void][IO.Directory]::CreateDirectory($DestinationRoot)
        Assert-InstallerPathHasNoReparsePoint -Path $DestinationRoot -Code 'staging_reparse_point'
        foreach ($item in $entries) {
            $destination = [IO.Path]::GetFullPath(
                (Join-Path $DestinationRoot $item.Relative.Replace('/', '\'))
            )
            if (-not (Test-InstallerPathWithin -Child $destination -Parent $DestinationRoot)) {
                Stop-Installer 'package_entry_path_invalid' 'Package entry escapes extraction root.' 2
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
                try {
                    $input.CopyTo($output)
                    $output.Flush($true)
                } finally {
                    $output.Dispose()
                }
            } finally {
                $input.Dispose()
            }
            if ((Get-Item -LiteralPath $destination -Force).Length -ne $item.Length) {
                Stop-Installer 'package_extraction_failed' 'Extracted file length does not match its archive entry.' 2
            }
        }
    } finally {
        $archive.Dispose()
    }
    [void](Assert-SafeHashManifest -Root $DestinationRoot `
        -ManifestPath (Join-Path $DestinationRoot 'MANIFEST.sha256') `
        -ExpectedRelativeFiles $expected -Code 'installed_package_integrity_failed')
    return $DestinationRoot
}

function Write-InstallerAtomicJson {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][object]$Value
    )
    $full = [IO.Path]::GetFullPath($Path)
    $parent = Split-Path -Parent $full
    if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
        Stop-Installer 'state_parent_missing' 'State parent directory is missing.' 3
    }
    Assert-InstallerPathHasNoReparsePoint -Path $parent -Code 'state_reparse_point'
    $temp = Join-Path $parent ('.' + [IO.Path]::GetFileName($full) + '.' +
        [guid]::NewGuid().ToString('N') + '.tmp')
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes(
        (($Value | ConvertTo-Json -Depth 32) + "`n")
    )
    try {
        $stream = [IO.FileStream]::new(
            $temp,
            [IO.FileMode]::CreateNew,
            [IO.FileAccess]::Write,
            [IO.FileShare]::None,
            4096,
            [IO.FileOptions]::WriteThrough
        )
        try {
            $stream.Write($bytes, 0, $bytes.Length)
            $stream.Flush($true)
        } finally {
            $stream.Dispose()
        }
        [IO.File]::Move($temp, $full, $true)
    } finally {
        if (Test-Path -LiteralPath $temp) {
            Remove-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue
        }
    }
}

function Remove-InstallerOwnedTree {
    param(
        [Parameter(Mandatory)][string]$Root,
        [Parameter(Mandatory)][string]$Code
    )
    $full = Resolve-InstallerAbsolutePath -Path $Root -Label 'managed directory'
    if (-not (Test-Path -LiteralPath $full)) {
        return $false
    }
    $item = Get-Item -LiteralPath $full -Force -ErrorAction Stop
    if (-not $item.PSIsContainer) {
        Stop-Installer $Code 'Expected a managed directory.' 3
    }
    Assert-ProtectedInstallerPath -Path $full -Label 'managed directory'
    Assert-InstallerNoReparseTree -Root $full -Code $Code
    [IO.Directory]::Delete($full, $true)
    return $true
}

function Get-InstalledWebView2RuntimeVersion {
    $client = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    $paths = @(
        "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$client",
        "SOFTWARE\Microsoft\EdgeUpdate\Clients\$client"
    )
    $versions = [Collections.Generic.List[version]]::new()
    foreach ($hive in @(
        [Microsoft.Win32.Registry]::LocalMachine,
        [Microsoft.Win32.Registry]::CurrentUser
    )) {
        foreach ($relative in $paths) {
            $key = $null
            try {
                $key = $hive.OpenSubKey($relative, $false)
                if ($null -eq $key) { continue }
                $text = [string]$key.GetValue('pv', '')
                $parsed = $null
                if ([version]::TryParse($text, [ref]$parsed) -and
                    ($parsed.Major -gt 0 -or $parsed.Minor -gt 0 -or
                        $parsed.Build -gt 0 -or $parsed.Revision -gt 0)) {
                    $versions.Add($parsed)
                }
            } catch {
                continue
            } finally {
                if ($null -ne $key) { $key.Dispose() }
            }
        }
    }
    if ($versions.Count -eq 0) { return $null }
    return ($versions | Sort-Object -Descending | Select-Object -First 1).ToString()
}

function Get-HostInstallerPlatform {
    $architecture = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    if ($architecture -eq 'X64') { return 'windows-x64' }
    if ($architecture -eq 'Arm64') { return 'windows-arm64' }
    return 'unsupported'
}
