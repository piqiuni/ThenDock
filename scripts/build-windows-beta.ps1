#Requires -Version 7.0
[CmdletBinding()]
param(
    [string]$OutputDirectory = '',
    [ValidateSet('Release', 'Debug')]
    [string]$Configuration = 'Release',
    [switch]$SkipTests,
    [switch]$AllowDirty,
    [string]$PackageName = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    $OutputDirectory = Join-Path $repoRoot 'dist'
}
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
if (-not $IsWindows -and $env:OS -ne 'Windows_NT') {
    throw 'Windows Beta packaging must run on Windows.'
}

function Invoke-Checked {
    param([string]$Command, [string[]]$Arguments)
    & $Command @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Command $($Arguments -join ' ') failed with exit code $LASTEXITCODE"
    }
}

$oldRustFlags = $env:RUSTFLAGS
$oldSourceDateEpoch = $env:SOURCE_DATE_EPOCH
$oldDoctorDataDir = $env:THENDOCK_DATA_DIR
$oldDoctorPassphrase = $env:THENDOCK_PASSPHRASE
$oldDoctorKeyProvider = $env:THENDOCK_KEY_PROVIDER
$oldDoctorFastKdf = $env:THENDOCK_TEST_FAST_KDF
$stagingPath = $null
$doctorSmokePath = $null
Push-Location $repoRoot
try {
    $statusText = (& git status --porcelain --untracked-files=all) -join "`n"
    if ($LASTEXITCODE -ne 0) { throw 'git status failed' }
    if (-not $AllowDirty -and -not [string]::IsNullOrWhiteSpace($statusText)) {
        throw 'Working tree is dirty. Commit changes or pass -AllowDirty for a non-release build.'
    }
    $commit = (& git rev-parse HEAD).Trim()
    $commitEpochText = (& git show -s --format=%ct HEAD).Trim()
    $commitEpoch = [long]::Parse($commitEpochText)
    $rustHost = ((& rustc -vV | Select-String '^host: ').ToString().Substring(6)).Trim()
    if ($rustHost -like 'x86_64-pc-windows-*') {
        $platform = 'windows-x64'
    } elseif ($rustHost -like 'aarch64-pc-windows-*') {
        $platform = 'windows-arm64'
    } else {
        throw "Unsupported Windows host target: $rustHost"
    }

    $metadataText = (& cargo metadata --no-deps --format-version 1 --locked) -join "`n"
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
    $metadata = $metadataText | ConvertFrom-Json
    $appPackage = $metadata.packages | Where-Object { $_.name -eq 'thendock-app' }
    if ($null -eq $appPackage) { throw 'thendock-app production package not found' }
    $resourcePackage = $metadata.packages | Where-Object { $_.name -eq 'thendock-resource' }
    if ($null -eq $resourcePackage) { throw 'thendock-resource package not found' }
    $uiPackage = $metadata.packages | Where-Object { $_.name -eq 'thendock-ui-webview' }
    if ($null -eq $uiPackage) { throw 'thendock-ui-webview package not found' }
    $version = [string]$appPackage.version
    if ([string]::IsNullOrWhiteSpace($PackageName)) {
        $PackageName = "ThenDock-Beta-$version-$platform"
    }

    $remapFrom = $repoRoot.Replace('\', '/')
    $remapFlag = "--remap-path-prefix=$remapFrom=/then-dock"
    if ([string]::IsNullOrWhiteSpace($oldRustFlags)) {
        $env:RUSTFLAGS = $remapFlag
    } else {
        $env:RUSTFLAGS = "$oldRustFlags $remapFlag"
    }
    $env:SOURCE_DATE_EPOCH = [string]$commitEpoch

    Invoke-Checked 'cargo' @('fmt', '--all', '--', '--check')
    if (-not $SkipTests) {
        Invoke-Checked 'cargo' @('test', '--workspace', '--locked')
    }
    $buildArgs = @(
        'build',
        '--locked',
        '-p', 'thendock-app',
        '-p', 'thendock-resource',
        '-p', 'thendock-ui-webview'
    )
    if ($Configuration -eq 'Release') { $buildArgs += '--release' }
    Invoke-Checked 'cargo' $buildArgs

    $profileDirectory = if ($Configuration -eq 'Release') { 'release' } else { 'debug' }
    $requiredBinaries = @(
        'thendock.exe',
        'thendock-cli.exe',
        'thendock-mcp.exe',
        'thendock-resource-report.exe',
        'thendock-ui.exe'
    )
    $binaryPaths = @{}
    foreach ($binaryName in $requiredBinaries) {
        $binaryPath = Join-Path $repoRoot "target\$profileDirectory\$binaryName"
        if (-not (Test-Path -LiteralPath $binaryPath -PathType Leaf)) {
            throw "Expected production binary not found: $binaryPath"
        }
        $binaryPaths[$binaryName] = $binaryPath
    }
    if (-not (Test-Path -LiteralPath $OutputDirectory)) {
        New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
    }
    $outputRoot = (Resolve-Path -LiteralPath $OutputDirectory).Path
    $stagingPath = Join-Path $outputRoot ('.staging-' + [guid]::NewGuid().ToString('N'))
    $packageRoot = Join-Path $stagingPath $PackageName
    New-Item -ItemType Directory -Path (Join-Path $packageRoot 'bin') -Force | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $packageRoot 'docs') -Force | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $packageRoot 'templates') -Force | Out-Null

    foreach ($binaryName in $requiredBinaries) {
        Copy-Item -LiteralPath $binaryPaths[$binaryName] -Destination (Join-Path $packageRoot "bin\$binaryName")
    }
    Copy-Item -LiteralPath (Join-Path $repoRoot 'README.md') -Destination (Join-Path $packageRoot 'README.md')
    Copy-Item -LiteralPath (Join-Path $repoRoot 'LICENSE') -Destination (Join-Path $packageRoot 'LICENSE')
    Copy-Item -LiteralPath (Join-Path $repoRoot 'packaging\windows-beta\README.md') -Destination (Join-Path $packageRoot 'docs\BETA-README.md')
    Copy-Item -LiteralPath (Join-Path $repoRoot 'packaging\windows-beta\capability-matrix.md') -Destination (Join-Path $packageRoot 'docs\capability-matrix.md')
    Copy-Item -LiteralPath (Join-Path $repoRoot 'packaging\windows-beta\report-template.md') -Destination (Join-Path $packageRoot 'templates\report-template.md')
    Copy-Item -LiteralPath (Join-Path $repoRoot 'packaging\windows-beta\benchmark-dataset-template.json') -Destination (Join-Path $packageRoot 'templates\benchmark-dataset-template.json')

    $doctorSmokePath = Join-Path ([IO.Path]::GetTempPath()) ('.thendock-package-smoke-' + [guid]::NewGuid().ToString('N'))
    try {
        $env:THENDOCK_DATA_DIR = $doctorSmokePath
        $env:THENDOCK_KEY_PROVIDER = 'passphrase'
        $env:THENDOCK_PASSPHRASE = 'synthetic-package-doctor-passphrase'
        $env:THENDOCK_TEST_FAST_KDF = '1'
        $doctorLines = & $binaryPaths['thendock.exe'] doctor --json
        if ($LASTEXITCODE -ne 0) {
            throw "Packaged thendock.exe doctor failed with exit code $LASTEXITCODE"
        }
        $doctor = ($doctorLines -join "`n") | ConvertFrom-Json
        if ($doctor.status -ne 'ok' -or $doctor.metadata.schema_version -ne 2) {
            throw 'Packaged thendock.exe doctor returned an unhealthy report.'
        }
    }
    finally {
        if (Test-Path -LiteralPath $doctorSmokePath) {
            Remove-Item -LiteralPath $doctorSmokePath -Recurse -Force
        }
    }

    $utf8NoBom = [Text.UTF8Encoding]::new($false)
    $buildInfo = [ordered]@{
        schema_version   = 1
        package_name     = $PackageName
        version          = $version
        target           = $rustHost
        configuration    = $Configuration
        git_commit       = $commit
        source_date_epoch = $commitEpoch
        rustc            = ((& rustc --version) -join "`n").Trim()
        cargo            = ((& cargo --version) -join "`n").Trim()
        build_script     = 'scripts/build-windows-beta.ps1'
        entrypoints      = $requiredBinaries | ForEach-Object { "bin/$_" }
        includes_demo_entrypoints = $false
        includes_encrypted_runtime = $true
    }
    $buildInfoJson = ($buildInfo | ConvertTo-Json -Depth 4) + "`n"
    [IO.File]::WriteAllText((Join-Path $packageRoot 'BUILD-INFO.json'), $buildInfoJson, $utf8NoBom)

    $files = Get-ChildItem -LiteralPath $packageRoot -Recurse -File | Sort-Object FullName
    $manifestLines = foreach ($file in $files) {
        $relative = [IO.Path]::GetRelativePath($packageRoot, $file.FullName).Replace('\', '/')
        $digest = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        "$digest  $relative"
    }
    $manifestText = ($manifestLines -join "`n") + "`n"
    [IO.File]::WriteAllText((Join-Path $packageRoot 'MANIFEST.sha256'), $manifestText, $utf8NoBom)

    $files = Get-ChildItem -LiteralPath $packageRoot -Recurse -File |
        Sort-Object { [IO.Path]::GetRelativePath($packageRoot, $_.FullName) }
    $archivePath = Join-Path $outputRoot "$PackageName.zip"
    $hashPath = Join-Path $outputRoot "$PackageName.zip.sha256"
    if (Test-Path -LiteralPath $archivePath) {
        Remove-Item -LiteralPath $archivePath -Force
    }
    if (Test-Path -LiteralPath $hashPath) {
        Remove-Item -LiteralPath $hashPath -Force
    }

    $fixedTimestamp = [DateTimeOffset]::FromUnixTimeSeconds($commitEpoch)
    $zipStream = [IO.File]::Open(
        $archivePath,
        [IO.FileMode]::CreateNew,
        [IO.FileAccess]::Write,
        [IO.FileShare]::None
    )
    try {
        $zip = [IO.Compression.ZipArchive]::new(
            $zipStream,
            [IO.Compression.ZipArchiveMode]::Create,
            $false,
            [Text.Encoding]::UTF8
        )
        try {
            foreach ($file in $files) {
                $relative = [IO.Path]::GetRelativePath($packageRoot, $file.FullName).Replace('\', '/')
                $entry = $zip.CreateEntry(
                    "$PackageName/$relative",
                    [IO.Compression.CompressionLevel]::Optimal
                )
                $entry.LastWriteTime = $fixedTimestamp
                $input = [IO.File]::OpenRead($file.FullName)
                try {
                    $output = $entry.Open()
                    try {
                        $input.CopyTo($output)
                    }
                    finally {
                        $output.Dispose()
                    }
                }
                finally {
                    $input.Dispose()
                }
            }
        }
        finally {
            $zip.Dispose()
        }
    }
    finally {
        $zipStream.Dispose()
    }

    $archiveDigest = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText(
        $hashPath,
        "$archiveDigest  $([IO.Path]::GetFileName($archivePath))`n",
        $utf8NoBom
    )
    [pscustomobject]@{
        archive = $archivePath
        sha256 = $archiveDigest
        checksum_file = $hashPath
        git_commit = $commit
        target = $rustHost
        file_count = $files.Count
    } | ConvertTo-Json
}
finally {
    if ($null -ne $stagingPath -and (Test-Path -LiteralPath $stagingPath)) {
        Remove-Item -LiteralPath $stagingPath -Recurse -Force
    }
    if ($null -eq $oldRustFlags) {
        Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    }
    else {
        $env:RUSTFLAGS = $oldRustFlags
    }
    if ($null -eq $oldSourceDateEpoch) {
        Remove-Item Env:SOURCE_DATE_EPOCH -ErrorAction SilentlyContinue
    }
    else {
        $env:SOURCE_DATE_EPOCH = $oldSourceDateEpoch
    }
    foreach ($entry in @(
        @('THENDOCK_DATA_DIR', $oldDoctorDataDir),
        @('THENDOCK_PASSPHRASE', $oldDoctorPassphrase),
        @('THENDOCK_KEY_PROVIDER', $oldDoctorKeyProvider),
        @('THENDOCK_TEST_FAST_KDF', $oldDoctorFastKdf)
    )) {
        if ($null -eq $entry[1]) {
            Remove-Item "Env:$($entry[0])" -ErrorAction SilentlyContinue
        }
        else {
            Set-Item -Path "Env:$($entry[0])" -Value $entry[1]
        }
    }
    Pop-Location
}
