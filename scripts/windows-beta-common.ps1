#Requires -Version 7.0
Set-StrictMode -Version Latest

function Resolve-SafeOutputPath {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$Path)

    if ([string]::IsNullOrWhiteSpace($Path) -or $Path -eq '-') {
        throw 'OutputPath must name a file.'
    }
    if ($Path.IndexOfAny([IO.Path]::GetInvalidPathChars()) -ge 0 -or
        $Path.IndexOfAny([char[]]'*?<>|') -ge 0) {
        throw 'OutputPath contains invalid characters.'
    }
    $full = [IO.Path]::GetFullPath($Path)
    $root = [IO.Path]::GetPathRoot($full)
    if ([string]::IsNullOrEmpty($root) -or
        $full.TrimEnd('\', '/') -eq $root.TrimEnd('\', '/')) {
        throw 'OutputPath must name a file.'
    }
    if ($full.Substring($root.Length).Contains(':')) {
        throw 'OutputPath cannot contain alternate data streams.'
    }
    if ($full.EndsWith([IO.Path]::DirectorySeparatorChar) -or
        $full.EndsWith([IO.Path]::AltDirectorySeparatorChar)) {
        throw 'OutputPath must name a file.'
    }
    $leaf = [IO.Path]::GetFileName($full)
    if ([string]::IsNullOrWhiteSpace($leaf) -or
        $leaf.TrimEnd([char[]]@(' ', '.')) -ne $leaf -or
        $leaf -match '^(?i)(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(\..*)?$') {
        throw 'OutputPath leaf is invalid.'
    }
    $cursor = $full
    while (-not [string]::IsNullOrEmpty($cursor)) {
        if (Test-Path -LiteralPath $cursor) {
            $item = Get-Item -LiteralPath $cursor -Force -ErrorAction Stop
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw 'OutputPath cannot traverse a reparse point.'
            }
            if ($cursor -eq $full -and $item.PSIsContainer) {
                throw 'OutputPath cannot be a directory.'
            }
            if ($cursor -ne $full -and -not $item.PSIsContainer) {
                throw 'OutputPath parent is not a directory.'
            }
        }
        $parent = Split-Path -Parent $cursor
        if ([string]::IsNullOrEmpty($parent) -or $parent -eq $cursor) { break }
        $cursor = $parent
    }
    return $full
}

function Write-SafeJson {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$ResolvedPath,
        [Parameter(Mandatory)][AllowNull()][object]$Value
    )
    $parent = Split-Path -Parent $ResolvedPath
    if (-not (Test-Path -LiteralPath $parent)) {
        [void][IO.Directory]::CreateDirectory($parent)
    }
    $checked = Resolve-SafeOutputPath -Path $ResolvedPath
    $json = ($Value | ConvertTo-Json -Depth 32) + "`n"
    [IO.File]::WriteAllText($checked, $json, [Text.UTF8Encoding]::new($false))
}

function Resolve-SafeDirectoryPath {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$Path)

    $probe = Join-Path $Path '.probe.json'
    $resolvedProbe = Resolve-SafeOutputPath -Path $probe
    $directory = Split-Path -Parent $resolvedProbe
    if (-not (Test-Path -LiteralPath $directory)) {
        [void][IO.Directory]::CreateDirectory($directory)
    }
    return $directory
}

function Get-UnknownReason {
    param([AllowNull()][object]$ErrorRecord)
    if ($null -eq $ErrorRecord) { return 'unknown_error' }
    $exception = if ($ErrorRecord -is [Management.Automation.ErrorRecord]) {
        $ErrorRecord.Exception
    } else {
        $ErrorRecord
    }
    $category = if ($ErrorRecord -is [Management.Automation.ErrorRecord]) {
        [string]$ErrorRecord.CategoryInfo.Category
    } else {
        ''
    }
    if ($exception -is [UnauthorizedAccessException] -or
        $category -eq 'PermissionDenied' -or
        $exception.HResult -in @(-2147024891, -2147217403)) {
        return 'access_denied'
    }
    if ($exception -is [Management.Automation.CommandNotFoundException] -or
        $category -eq 'ObjectNotFound' -or
        $exception.HResult -in @(-2147217406, -2147217404)) {
        return 'provider_unavailable'
    }
    return 'provider_error'
}

function Assert-SafeLabel {
    param(
        [Parameter(Mandatory)][string]$Value,
        [Parameter(Mandatory)][string]$Name,
        [int]$MaxLength = 80
    )
    if ([string]::IsNullOrWhiteSpace($Value) -or
        $Value.Length -gt $MaxLength -or
        $Value -notmatch '^[A-Za-z0-9][A-Za-z0-9 ._-]*$') {
        throw "$Name must use only ASCII letters, digits, spaces, dot, underscore, or hyphen."
    }
    return $Value.Trim()
}

function Get-SafeProcessName {
    param(
        [Parameter(Mandatory)][string]$Value,
        [switch]$StripExe,
        [Parameter(Mandatory)][string]$Name = 'ProcessName'
    )
    if ([string]::IsNullOrWhiteSpace($Value)) {
        throw "$Name cannot be empty."
    }
    $base = [IO.Path]::GetFileName($Value.Replace('/', '\')).Trim()
    if ($StripExe -and $base.EndsWith('.exe', [StringComparison]::OrdinalIgnoreCase)) {
        $base = $base.Substring(0, $base.Length - 4)
    }
    if ($base -notmatch '^[A-Za-z0-9][A-Za-z0-9 ._-]{0,63}$') {
        throw "$Name is invalid after removing any directory prefix."
    }
    return $base
}

function Get-OsHostExclusionName {
    param([AllowNull()][string]$ProcessName)
    if ([string]::IsNullOrWhiteSpace($ProcessName)) { return $null }
    $base = [IO.Path]::GetFileName($ProcessName.Replace('/', '\')).Trim()
    if ($base.EndsWith('.exe', [StringComparison]::OrdinalIgnoreCase)) {
        $base = $base.Substring(0, $base.Length - 4)
    }
    if ($base.Equals('conhost', [StringComparison]::OrdinalIgnoreCase)) {
        return 'conhost.exe'
    }
    if ($base.Equals('OpenConsole', [StringComparison]::OrdinalIgnoreCase)) {
        return 'OpenConsole.exe'
    }
    return $null
}

function Get-ProcessTreeAttribution {
    param(
        [Parameter(Mandatory)][AllowEmptyCollection()][object[]]$Processes,
        [Parameter(Mandatory)][AllowEmptyCollection()][int[]]$RootIds
    )
    $byId = @{}
    $childrenByParent = @{}
    foreach ($process in $Processes) {
        $id = [int]$process.Id
        $byId[$id] = $process
        $parentId = [int]$process.ParentId
        if (-not $childrenByParent.ContainsKey($parentId)) {
            $childrenByParent[$parentId] = [Collections.Generic.List[int]]::new()
        }
        $childrenByParent[$parentId].Add($id)
    }
    $visited = [Collections.Generic.HashSet[int]]::new()
    $queue = [Collections.Generic.Queue[int]]::new()
    $includedIds = [Collections.Generic.List[int]]::new()
    foreach ($rootId in $RootIds) {
        if ($visited.Add([int]$rootId)) { $queue.Enqueue([int]$rootId) }
    }
    $excludedIds = [Collections.Generic.HashSet[int]]::new()
    $excludedNames = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    while ($queue.Count -gt 0) {
        $id = $queue.Dequeue()
        $includedIds.Add($id)
        if (-not $childrenByParent.ContainsKey($id)) { continue }
        $parent = if ($byId.ContainsKey($id)) { $byId[$id] } else { $null }
        $parentCreated = 0L
        if ($null -ne $parent) {
            $parentProperty = $parent.PSObject.Properties['CreatedFileTime']
            if ($null -ne $parentProperty -and $null -ne $parentProperty.Value) {
                $parentCreated = [long]$parentProperty.Value
            }
        }
        foreach ($childId in $childrenByParent[$id]) {
            $child = if ($byId.ContainsKey($childId)) { $byId[$childId] } else { $null }
            if ($null -ne $parent -and $null -ne $child) {
                $childProperty = $child.PSObject.Properties['CreatedFileTime']
                $childCreated = 0L
                if ($null -ne $childProperty -and $null -ne $childProperty.Value) {
                    $childCreated = [long]$childProperty.Value
                }
                if ($parentCreated -gt 0 -and $childCreated -gt 0 -and
                    $childCreated -lt $parentCreated) {
                    continue
                }
            }
            $childName = ''
            if ($null -ne $child) {
                $nameProperty = $child.PSObject.Properties['Name']
                if ($null -ne $nameProperty -and $null -ne $nameProperty.Value) {
                    $childName = [string]$nameProperty.Value
                }
            }
            $hostExclusion = Get-OsHostExclusionName -ProcessName $childName
            if (-not [string]::IsNullOrEmpty($hostExclusion)) {
                [void]$excludedIds.Add($childId)
                [void]$excludedNames.Add($hostExclusion)
                continue
            }
            if ($visited.Add($childId)) { $queue.Enqueue($childId) }
        }
    }
    return [pscustomobject]@{
        IncludedIds = @($includedIds | Sort-Object)
        ExcludedHostIds = @($excludedIds | Sort-Object)
        ExcludedHostNames = @($excludedNames | Sort-Object)
    }
}

function Get-SafeSystemText {
    param(
        [AllowNull()][object]$Value,
        [Parameter(Mandatory)][string]$Fallback,
        [int]$MaxLength = 160
    )
    if ($null -eq $Value) { return $Fallback }
    $text = ([string]$Value) -replace '[\x00-\x1f\x7f]+', ' ' -replace '\s+', ' '
    $text = $text.Trim()
    if ([string]::IsNullOrWhiteSpace($text)) { return $Fallback }
    if ($text.Length -gt $MaxLength) { $text = $text.Substring(0, $MaxLength) }
    return $text
}

function Get-SanitizedText {
    param(
        [AllowNull()][object]$Value,
        [Parameter(Mandatory)][string]$Fallback,
        [int]$MaxLength = 240
    )
    if ($null -eq $Value) { return $Fallback }
    $text = [string]$Value
    $text = [regex]::Replace(
        $text,
        '(?i)(?:[a-z]:[\\/][^\r\n,;|]+|\\\\[^\s,;|]+|/(?:users|home)/[^\s,;|]+)',
        '[redacted-path]'
    )
    $text = [regex]::Replace(
        $text,
        '(?i)\b[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}\b',
        '[redacted-email]'
    )
    $text = [regex]::Replace(
        $text,
        '(?i)\b(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}\b|\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\b|\b[0-9a-f]{24,}\b',
        '[redacted-id]'
    )
    $text = [regex]::Replace(
        $text,
        '(?i)\b(?:[a-z0-9-]+\.)+(?:local|lan|corp|internal|home\.arpa)\b',
        '[redacted-host]'
    )
    $text = ($text -replace '[\x00-\x1f\x7f]+', ' ' -replace '\s+', ' ').Trim()
    if ([string]::IsNullOrWhiteSpace($text)) { return $Fallback }
    if ($text.Length -gt $MaxLength) { $text = $text.Substring(0, $MaxLength) }
    return $text
}

function ConvertFrom-JsonPreservingDates {
    param([Parameter(Mandatory)][string]$Text)
    $command = Get-Command ConvertFrom-Json
    if ($command.Parameters.ContainsKey('DateKind')) {
        return ($Text | ConvertFrom-Json -Depth 64 -DateKind String)
    }
    return ($Text | ConvertFrom-Json -Depth 64)
}

function New-WindowsBetaCampaignContext {
    [CmdletBinding()]
    param(
        [string]$CampaignId = '',
        [string]$CandidateSha256 = '',
        [string]$CandidateRevision = '',
        [string]$DeviceAlias = '',
        [string]$ModuleConfigurationSha256 = '',
        [switch]$Required,
        [switch]$AuthorizedDedicatedEnvironment
    )

    $values = @(
        $CampaignId, $CandidateSha256, $CandidateRevision, $DeviceAlias,
        $ModuleConfigurationSha256
    )
    $provided = @($values | Where-Object {
        -not [string]::IsNullOrWhiteSpace([string]$_)
    }).Count
    if ($provided -eq 0 -and -not $Required) {
        return $null
    }
    if ($provided -ne $values.Count) {
        throw 'campaign context requires CampaignId, CandidateSha256, CandidateRevision, DeviceAlias, and ModuleConfigurationSha256 together.'
    }
    if (-not $AuthorizedDedicatedEnvironment) {
        throw 'campaign context requires explicit AuthorizedDedicatedEnvironment.'
    }
    if ($CandidateSha256 -notmatch '^[0-9A-Fa-f]{64}$') {
        throw 'CandidateSha256 must be 64 hexadecimal characters.'
    }
    if ($CandidateRevision -notmatch '^[0-9A-Fa-f]{40}$') {
        throw 'CandidateRevision must be 40 hexadecimal characters.'
    }
    if ($ModuleConfigurationSha256 -notmatch '^[0-9A-Fa-f]{64}$') {
        throw 'ModuleConfigurationSha256 must be 64 hexadecimal characters.'
    }
    $safeCampaign = Assert-SafeLabel -Value $CampaignId -Name 'CampaignId'
    $safeDevice = Assert-SafeLabel -Value $DeviceAlias -Name 'DeviceAlias'
    return [ordered]@{
        authorization_campaign_id = $safeCampaign
        candidate_sha256 = $CandidateSha256.ToLowerInvariant()
        candidate_revision = $CandidateRevision.ToLowerInvariant()
        device_alias = $safeDevice
        module_configuration_sha256 = $ModuleConfigurationSha256.ToLowerInvariant()
    }
}
