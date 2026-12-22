#Requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('Baseline', 'Collection')][string]$Stage = 'Collection',
    [int[]]$ProcessId = @(),
    [string[]]$ProcessName = @(),
    [Parameter(Mandatory)][ValidateRange(1, 864000)][int]$DurationSeconds,
    [Parameter(Mandatory)][ValidateRange(1, 3600)][int]$SampleIntervalSeconds,
    [ValidateSet(
        'idle', 'single_screen', 'dual_screen', 'rapid_window_switch',
        'office', 'eight_hour_office', 'on_demand', 'custom'
    )][string]$ScenarioKind = 'custom',
    [string]$ScenarioName = 'windows_beta_collection',
    [ValidateSet('power_saver', 'balanced', 'full', 'custom')][string]$Policy = 'balanced',
    [Parameter(Mandatory)][string]$OutputPath,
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
    [Console]::Error.WriteLine('error: OutputPath failed validation before ANY collection.')
    exit 2
}

if (-not $IsWindows) {
    [Console]::Error.WriteLine('error: Windows Beta measurements require Windows.')
    exit 2
}
if (-not ('ThenDockNativeProcessEnumerator' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;

public sealed class ThenDockNativeProcessRow
{
    public int Id;
    public int ParentId;
    public string Name;
    public long CreatedFileTime;
}

public static class ThenDockNativeProcessEnumerator
{
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct PROCESSENTRY32W
    {
        public uint dwSize;
        public uint cntUsage;
        public uint th32ProcessID;
        public IntPtr th32DefaultHeapID;
        public uint th32ModuleID;
        public uint cntThreads;
        public uint th32ParentProcessID;
        public int pcPriClassBase;
        public uint dwFlags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)]
        public string szExeFile;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct FILETIME
    {
        public uint Low;
        public uint High;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr CreateToolhelp32Snapshot(uint flags, uint processId);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool Process32FirstW(IntPtr snapshot, ref PROCESSENTRY32W entry);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool Process32NextW(IntPtr snapshot, ref PROCESSENTRY32W entry);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr OpenProcess(uint access, bool inheritHandle, uint processId);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetProcessTimes(
        IntPtr process,
        out FILETIME creation,
        out FILETIME exit,
        out FILETIME kernel,
        out FILETIME user);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr handle);

    private const uint TH32CS_SNAPPROCESS = 0x00000002;
    private const uint PROCESS_QUERY_LIMITED_INFORMATION = 0x1000;
    private static readonly IntPtr InvalidHandle = new IntPtr(-1);

    public static ThenDockNativeProcessRow[] Snapshot()
    {
        IntPtr snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if (snapshot == IntPtr.Zero || snapshot == InvalidHandle)
        {
            throw new Win32Exception(
                Marshal.GetLastWin32Error(),
                "CreateToolhelp32Snapshot failed");
        }
        var rows = new List<ThenDockNativeProcessRow>();
        try
        {
            PROCESSENTRY32W entry = new PROCESSENTRY32W();
            entry.dwSize = (uint)Marshal.SizeOf(typeof(PROCESSENTRY32W));
            if (!Process32FirstW(snapshot, ref entry))
            {
                throw new Win32Exception(
                    Marshal.GetLastWin32Error(),
                    "Process32FirstW failed");
            }
            do
            {
                long created = 0;
                IntPtr process = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION,
                    false,
                    entry.th32ProcessID);
                if (process != IntPtr.Zero)
                {
                    try
                    {
                        FILETIME creation;
                        FILETIME exit;
                        FILETIME kernel;
                        FILETIME user;
                        if (GetProcessTimes(
                            process,
                            out creation,
                            out exit,
                            out kernel,
                            out user))
                        {
                            created = ((long)creation.High << 32) |
                                (long)creation.Low;
                        }
                    }
                    finally
                    {
                        CloseHandle(process);
                    }
                }
                rows.Add(new ThenDockNativeProcessRow
                {
                    Id = unchecked((int)entry.th32ProcessID),
                    ParentId = unchecked((int)entry.th32ParentProcessID),
                    Name = entry.szExeFile,
                    CreatedFileTime = created
                });
            }
            while (Process32NextW(snapshot, ref entry));
        }
        finally
        {
            CloseHandle(snapshot);
        }
        return rows.ToArray();
    }
}
'@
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
try {
    $safeScenarioName = Assert-SafeLabel -Value $ScenarioName -Name 'ScenarioName'
    $safeProcessNames = @(
        $ProcessName |
            ForEach-Object { Get-SafeProcessName -Value $_ -StripExe -Name 'ProcessName' } |
            Sort-Object -Unique
    )
    $safeProcessIds = @($ProcessId | Where-Object { $_ -gt 0 } | Sort-Object -Unique)
} catch {
    [Console]::Error.WriteLine('error: invalid measurement target or scenario label.')
    exit 2
}
if ($safeProcessIds.Count -eq 0 -and $safeProcessNames.Count -eq 0) {
    [Console]::Error.WriteLine('error: supply -ProcessId and/or -ProcessName.')
    exit 2
}
if ($DurationSeconds -lt $SampleIntervalSeconds) {
    [Console]::Error.WriteLine('error: DurationSeconds must be at least SampleIntervalSeconds.')
    exit 2
}
if ($ScenarioKind -eq 'eight_hour_office' -and $DurationSeconds -lt 28800) {
    [Console]::Error.WriteLine('error: eight_hour_office requires DurationSeconds >= 28800.')
    exit 2
}

function Get-EnvironmentFacts {
    $facts = [ordered]@{
        windows_version       = 'Windows version unavailable (unmeasured)'
        windows_build         = $null
        is_windows_11         = $null
        hardware_profile      = 'Hardware profile unavailable (unmeasured)'
        memory_gb             = $null
        gpu_profile           = 'GPU profile unavailable (unmeasured)'
        display_config        = 'Display configuration unavailable (unmeasured)'
        logical_processors    = [Environment]::ProcessorCount
        gpu_hardware_detected = $false
        measurement_method    = (
            'Process-tree snapshots; raw Windows process counters for private working set, ' +
            'commit, normalized CPU and write-I/O deltas; GPU Engine utilization sum proxy ' +
            '(capped at 100%); UI unresponsive-sample proxy. Unknown values stay null.'
        )
        environment_unknowns  = @()
    }
    if ($facts.logical_processors -le 0) { $facts.logical_processors = $null }
    try {
        $os = Get-CimInstance Win32_OperatingSystem -Property BuildNumber, OSArchitecture -ErrorAction Stop
        $build = [int]$os.BuildNumber
        $facts.windows_build = $build
        $facts.is_windows_11 = $build -ge 22000
        $label = if ($facts.is_windows_11) { 'Windows 11' } else { 'Windows' }
        $facts.windows_version = "$label build $build ($($os.OSArchitecture))"
    } catch {
        $facts.environment_unknowns += "windows_version:$(Get-UnknownReason $_)"
    }
    $cpuName = 'CPU name unavailable'
    try {
        $names = @(
            Get-CimInstance Win32_Processor -Property Name -ErrorAction Stop |
                ForEach-Object { Get-SafeSystemText $_.Name 'CPU name unavailable' 120 } |
                Sort-Object -Unique
        )
        if ($names.Count -gt 0) { $cpuName = $names -join '; ' }
    } catch {
        $facts.environment_unknowns += "cpu_name:$(Get-UnknownReason $_)"
    }
    $memoryGb = $null
    try {
        $computer = Get-CimInstance Win32_ComputerSystem -Property TotalPhysicalMemory -ErrorAction Stop
        $bytes = [double]$computer.TotalPhysicalMemory
        if ($bytes -gt 0) { $memoryGb = [int][Math]::Ceiling($bytes / 1GB) }
    } catch {
        $facts.environment_unknowns += "memory:$(Get-UnknownReason $_)"
    }
    $facts.memory_gb = $memoryGb
    $logical = if ($null -eq $facts.logical_processors) { 'unknown' } else { "$($facts.logical_processors)" }
    $ram = if ($null -eq $memoryGb) { 'RAM unknown' } else { "$memoryGb GB RAM" }
    $facts.hardware_profile = "$cpuName; $logical logical processors; $ram"
    try {
        $controllers = @(Get-CimInstance Win32_VideoController -Property Name, CurrentHorizontalResolution, CurrentVerticalResolution -ErrorAction Stop)
        $gpuNames = @($controllers | ForEach-Object { Get-SafeSystemText $_.Name 'GPU unavailable' 100 } | Sort-Object -Unique)
        if ($gpuNames.Count -gt 0) {
            $facts.gpu_profile = $gpuNames -join '; '
            $facts.gpu_hardware_detected = $true
        }
        $modes = @(
            $controllers |
                Where-Object { $_.CurrentHorizontalResolution -gt 0 -and $_.CurrentVerticalResolution -gt 0 } |
                ForEach-Object { "$($_.CurrentHorizontalResolution)x$($_.CurrentVerticalResolution)" } |
                Sort-Object -Unique
        )
        if ($modes.Count -gt 0) {
            $facts.display_config = "$($modes.Count) display mode(s): $($modes -join ', ')"
        }
    } catch {
        $facts.environment_unknowns += "gpu_profile:$(Get-UnknownReason $_)"
    }
    return $facts
}

function Get-PerfMap {
    param([int[]]$ProcessIds = @())
    $map = @{}
    $reference = $null
    $reason = $null
    $uniqueIds = @(
        $ProcessIds |
            Where-Object { $_ -gt 0 } |
            Sort-Object -Unique
    )
    $filter = if ($uniqueIds.Count -gt 0 -and $uniqueIds.Count -le 128) {
        ($uniqueIds | ForEach-Object { "IDProcess = $_" }) -join ' OR '
    } else {
        $null
    }
    try {
        $properties = @(
            'IDProcess',
            'WorkingSetPrivate',
            'PrivateBytes',
            'PercentProcessorTime',
            'IOWriteBytesPersec',
            'Timestamp_Sys100NS',
            'ElapsedTime'
        )
        $rows = if ($null -ne $filter) {
            @(
                Get-CimInstance -ClassName Win32_PerfRawData_PerfProc_Process `
                    -Property $properties -Filter $filter -ErrorAction Stop
            )
        } else {
            @(
                Get-CimInstance -ClassName Win32_PerfRawData_PerfProc_Process `
                    -Property $properties -ErrorAction Stop
            )
        }
        foreach ($row in $rows) {
            $id = [int]$row.IDProcess
            if ($id -le 0) { continue }
            if ($map.ContainsKey($id)) {
                $reason = 'duplicate_pid_rows'
                continue
            }
            $timestamp = [double]$row.Timestamp_Sys100NS
            if ($null -eq $reference -and $timestamp -gt 0) { $reference = $timestamp }
            $map[$id] = [pscustomobject]@{
                PrivateWorkingSetBytes = [double]$row.WorkingSetPrivate
                PrivateBytes           = [double]$row.PrivateBytes
                CpuTime100ns           = [double]$row.PercentProcessorTime
                WriteBytes             = [double]$row.IOWriteBytesPersec
                PerfTimestamp100ns     = $timestamp
                CreationFileTime       = [double]$row.ElapsedTime
            }
        }
    } catch {
        $reason = Get-UnknownReason $_
    }
    return [pscustomobject]@{
        Rows = $map
        ReferenceTimestamp100ns = $reference
        ErrorReason = $reason
    }
}

function Get-GpuMap {
    param([bool]$GpuHardwareDetected)
    $map = @{}
    if (-not $GpuHardwareDetected) {
        return [pscustomobject]@{ Rows = $map; ErrorReason = 'gpu_hardware_unavailable' }
    }
    $reason = $null
    try {
        $rows = @(
            Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine `
                -Property Name, UtilizationPercentage -ErrorAction Stop
        )
        foreach ($row in $rows) {
            $match = [regex]::Match([string]$row.Name, '^pid_(\d+)_')
            if (-not $match.Success) { continue }
            $id = [int]$match.Groups[1].Value
            $value = [double]$row.UtilizationPercentage
            if ([double]::IsFinite($value) -and $value -ge 0) {
                if (-not $map.ContainsKey($id)) { $map[$id] = 0.0 }
                $map[$id] += $value
            }
        }
    } catch {
        $reason = Get-UnknownReason $_
    }
    return [pscustomobject]@{ Rows = $map; ErrorReason = $reason }
}

function Get-ProcessSnapshot {
    param(
        [double]$CaptureElapsedSeconds,
        [bool]$GpuHardwareDetected,
        [int[]]$CounterProcessIds = @(),
        [string[]]$CounterProcessNames = @()
    )
    $snapshot = [ordered]@{
        capture_elapsed_seconds     = $CaptureElapsedSeconds
        capture_start_utc           = [DateTime]::UtcNow
        processes                   = @()
        process_by_id               = @{}
        process_error_reason        = $null
        perf_by_pid                 = @{}
        perf_error_reason           = $null
        reference_perf_timestamp_100ns = $null
        gpu_by_pid                  = @{}
        gpu_error_reason            = $null
    }
    try {
        $rows = @([ThenDockNativeProcessEnumerator]::Snapshot())
        $processes = foreach ($row in $rows) {
            [pscustomobject]@{
                Id = [int]$row.Id
                ParentId = [int]$row.ParentId
                Name = [string]$row.Name
                CreatedFileTime = [long]$row.CreatedFileTime
            }
        }
        $snapshot.processes = @($processes)
        foreach ($process in $snapshot.processes) { $snapshot.process_by_id[$process.Id] = $process }
    } catch {
        $snapshot.process_error_reason = Get-UnknownReason $_
    }
    $perfProcessIds = @()
    if ($CounterProcessIds.Count -gt 0) {
        $knownIds = [Collections.Generic.HashSet[int]]::new()
        foreach ($id in $CounterProcessIds) {
            if ($id -gt 0) { [void]$knownIds.Add([int]$id) }
        }
        $knownNames = [Collections.Generic.HashSet[string]]::new(
            [StringComparer]::OrdinalIgnoreCase
        )
        foreach ($name in $CounterProcessNames) {
            $baseName = [IO.Path]::GetFileNameWithoutExtension([string]$name)
            if (-not [string]::IsNullOrWhiteSpace($baseName)) {
                [void]$knownNames.Add($baseName)
            }
        }
        foreach ($process in $snapshot.processes) {
            $baseName = [IO.Path]::GetFileNameWithoutExtension([string]$process.Name)
            if ($knownNames.Contains($baseName)) {
                [void]$knownIds.Add([int]$process.Id)
            }
        }
        $expanded = $true
        while ($expanded) {
            $expanded = $false
            foreach ($process in $snapshot.processes) {
                if ($knownIds.Contains([int]$process.ParentId) -and
                    $knownIds.Add([int]$process.Id)) {
                    $expanded = $true
                }
            }
        }
        $perfProcessIds = @($knownIds | Sort-Object)
    }
    $perf = Get-PerfMap -ProcessIds $perfProcessIds
    $snapshot.perf_by_pid = $perf.Rows
    $snapshot.perf_error_reason = $perf.ErrorReason
    $snapshot.reference_perf_timestamp_100ns = $perf.ReferenceTimestamp100ns
    $gpu = Get-GpuMap -GpuHardwareDetected $GpuHardwareDetected
    $snapshot.gpu_by_pid = $gpu.Rows
    $snapshot.gpu_error_reason = $gpu.ErrorReason
    return $snapshot
}

function Get-InitialTarget {
    param(
        [Parameter(Mandatory)][object]$Snapshot,
        [int[]]$RequestedProcessIds,
        [string[]]$RequestedProcessNames
    )
    if ($null -ne $Snapshot.process_error_reason) {
        return [pscustomobject]@{
            ErrorReason = $Snapshot.process_error_reason
            PidRootIdentities = @{}
            NameRootLookup = @{}
            ProcessNames = @()
        }
    }
    $pidIdentities = @{}
    $names = [Collections.Generic.List[string]]::new()
    foreach ($requestedId in $RequestedProcessIds) {
        if (-not $Snapshot.process_by_id.ContainsKey($requestedId)) {
            return [pscustomobject]@{
                ErrorReason = 'target_not_found'
                PidRootIdentities = @{}
                NameRootLookup = @{}
                ProcessNames = @()
            }
        }
        $process = $Snapshot.process_by_id[$requestedId]
        $created = [long]$process.CreatedFileTime
        if ($created -eq 0 -and $Snapshot.perf_by_pid.ContainsKey($requestedId)) {
            $created = [long]$Snapshot.perf_by_pid[$requestedId].CreationFileTime
        }
        $pidIdentities[$requestedId] = $created
        try {
            $safeName = Get-SafeProcessName -Value $process.Name -StripExe -Name 'ProcessName'
        } catch {
            $safeName = 'unknown_process'
        }
        $names.Add($safeName)
    }
    $nameLookup = @{}
    foreach ($requestedName in $RequestedProcessNames) {
        $key = $requestedName.ToLowerInvariant()
        $nameLookup[$key] = $true
        $matches = @(
            $Snapshot.processes |
                Where-Object {
                    [IO.Path]::GetFileNameWithoutExtension($_.Name).Equals(
                        $requestedName, [StringComparison]::OrdinalIgnoreCase
                    )
                }
        )
        if ($matches.Count -eq 0) {
            return [pscustomobject]@{
                ErrorReason = 'target_not_found'
                PidRootIdentities = @{}
                NameRootLookup = @{}
                ProcessNames = @()
            }
        }
        $names.Add($requestedName)
    }
    return [pscustomobject]@{
        ErrorReason = $null
        PidRootIdentities = $pidIdentities
        NameRootLookup = $nameLookup
        ProcessNames = @($names | Sort-Object -Unique)
    }
}

function Get-TargetTree {
    param(
        [Parameter(Mandatory)][object]$Snapshot,
        [hashtable]$PidRootIdentities,
        [hashtable]$NameRootLookup
    )
    if ($null -ne $Snapshot.process_error_reason) {
        return [pscustomobject]@{
            ErrorReason = $Snapshot.process_error_reason
            ActiveRootIds = @()
            TreeIds = @()
            ExcludedHostIds = @()
            ExcludedHostNames = @()
        }
    }
    $activeRoots = [Collections.Generic.HashSet[int]]::new()
    foreach ($entry in $PidRootIdentities.GetEnumerator()) {
        $process = $Snapshot.process_by_id[$entry.Key]
        if ($null -ne $process -and
            ([long]$entry.Value -eq 0 -or [long]$process.CreatedFileTime -eq [long]$entry.Value)) {
            [void]$activeRoots.Add($process.Id)
        }
    }
    foreach ($process in $Snapshot.processes) {
        $baseName = [IO.Path]::GetFileNameWithoutExtension($process.Name)
        if ($NameRootLookup.ContainsKey($baseName.ToLowerInvariant())) {
            [void]$activeRoots.Add($process.Id)
        }
    }
    if ($activeRoots.Count -eq 0) {
        return [pscustomobject]@{
            ErrorReason = 'target_missing'
            ActiveRootIds = @()
            TreeIds = @()
            ExcludedHostIds = @()
            ExcludedHostNames = @()
        }
    }
    $rootIds = @($activeRoots | Sort-Object)
    $attribution = Get-ProcessTreeAttribution `
        -Processes @($Snapshot.processes) `
        -RootIds $rootIds
    return [pscustomobject]@{
        ErrorReason = $null
        ActiveRootIds = @($rootIds)
        TreeIds = @($attribution.IncludedIds)
        ExcludedHostIds = @($attribution.ExcludedHostIds)
        ExcludedHostNames = @($attribution.ExcludedHostNames)
    }
}

function Get-UiResponsivenessProxy {
    param([int[]]$TreeIds)
    $interactive = 0
    $unresponsive = 0
    foreach ($id in $TreeIds) {
        try {
            $process = Get-Process -Id $id -ErrorAction Stop
            if ($process.MainWindowHandle -ne [IntPtr]::Zero) {
                $interactive++
                if (-not $process.Responding) { $unresponsive++ }
            }
        } catch {
            return [pscustomobject]@{
                Value = $null
                Status = 'unknown:process_query_failed'
            }
        }
    }
    if ($interactive -eq 0) {
        return [pscustomobject]@{
            Value = $null
            Status = 'unknown:no_interactive_window'
        }
    }
    return [pscustomobject]@{
        Value = [Math]::Round(100.0 * $unresponsive / $interactive, 6)
        Status = 'measured'
    }
}

function Get-CpuDiskMetrics {
    param(
        [object]$PrevSnapshot,
        [int[]]$PrevTreeIds,
        [object]$CurrentSnapshot,
        [int[]]$CurrentTreeIds,
        [AllowNull()][object]$LogicalProcessors
    )
    $result = [ordered]@{
        CpuPct = $null
        DiskWriteBytesDelta = $null
        CpuStatus = 'unknown'
        DiskStatus = 'unknown'
    }
    if ($null -ne $CurrentSnapshot.perf_error_reason) {
        $result.CpuStatus = "unknown:$($CurrentSnapshot.perf_error_reason)"
        $result.DiskStatus = $result.CpuStatus
        return [pscustomobject]$result
    }
    if ($null -ne $PrevSnapshot.perf_error_reason) {
        $result.CpuStatus = "unknown:$($PrevSnapshot.perf_error_reason)"
        $result.DiskStatus = $result.CpuStatus
        return [pscustomobject]$result
    }
    if ($null -eq $LogicalProcessors -or [int]$LogicalProcessors -le 0) {
        $result.CpuStatus = 'unknown:logical_processor_count_unavailable'
    }
    $wallGap = [double]$CurrentSnapshot.capture_elapsed_seconds -
        [double]$PrevSnapshot.capture_elapsed_seconds
    if ($wallGap -le 0) {
        $result.CpuStatus = 'unknown:invalid_sample_gap'
        $result.DiskStatus = 'unknown:invalid_sample_gap'
        return [pscustomobject]$result
    }
    $prevSet = [Collections.Generic.HashSet[int]]::new()
    foreach ($id in $PrevTreeIds) { [void]$prevSet.Add($id) }
    $currentSet = [Collections.Generic.HashSet[int]]::new()
    foreach ($id in $CurrentTreeIds) { [void]$currentSet.Add($id) }
    foreach ($id in $prevSet) {
        if (-not $currentSet.Contains($id)) {
            $result.CpuStatus = 'unknown:process_exit_between_samples'
            $result.DiskStatus = 'unknown:process_exit_between_samples'
            return [pscustomobject]$result
        }
        if ($PrevSnapshot.perf_by_pid.ContainsKey($id) -and
            $CurrentSnapshot.perf_by_pid.ContainsKey($id) -and
            [double]$PrevSnapshot.perf_by_pid[$id].CreationFileTime -ne
                [double]$CurrentSnapshot.perf_by_pid[$id].CreationFileTime) {
            $result.CpuStatus = 'unknown:process_identity_changed'
            $result.DiskStatus = 'unknown:process_identity_changed'
            return [pscustomobject]$result
        }
    }
    $previousReference = $PrevSnapshot.reference_perf_timestamp_100ns
    if ($null -eq $previousReference) {
        $previousReference = $PrevSnapshot.capture_start_utc.ToFileTimeUtc()
    }
    $cpuTicks = 0.0
    $writeBytes = 0.0
    $cpuGapReason = $null
    $diskGapReason = $null
    foreach ($id in $CurrentTreeIds) {
        if (-not $CurrentSnapshot.perf_by_pid.ContainsKey($id)) {
            $cpuGapReason = 'counter_instance_missing'
            $diskGapReason = 'counter_instance_missing'
            continue
        }
        $current = $CurrentSnapshot.perf_by_pid[$id]
        $hasPrevious = $PrevSnapshot.perf_by_pid.ContainsKey($id)
        $previous = if ($hasPrevious) { $PrevSnapshot.perf_by_pid[$id] } else { $null }
        $sameProcess = $hasPrevious -and
            [double]$current.CreationFileTime -eq [double]$previous.CreationFileTime
        if ($sameProcess) {
            if ([double]$current.CpuTime100ns -lt [double]$previous.CpuTime100ns) {
                $cpuGapReason = 'counter_regression'
            } else {
                $cpuTicks += [double]$current.CpuTime100ns - [double]$previous.CpuTime100ns
            }
            if ([double]$current.WriteBytes -lt [double]$previous.WriteBytes) {
                $diskGapReason = 'counter_regression'
            } else {
                $writeBytes += [double]$current.WriteBytes - [double]$previous.WriteBytes
            }
            continue
        }
        if ([double]$current.CreationFileTime -ge [double]$previousReference -and
            [double]$current.CreationFileTime -le [double]$current.PerfTimestamp100ns) {
            $cpuTicks += [double]$current.CpuTime100ns
            $writeBytes += [double]$current.WriteBytes
        } else {
            $cpuGapReason = 'new_process_observation_gap'
            $diskGapReason = 'new_process_observation_gap'
        }
    }
    if ($null -eq $cpuGapReason -and $null -eq $result.CpuStatus -or
        $result.CpuStatus -eq 'unknown') {
        if ($null -eq $cpuGapReason -and $null -ne $LogicalProcessors) {
            $cpuValue = $cpuTicks / 1e7 / $wallGap / [double]$LogicalProcessors * 100.0
            $result.CpuPct = [Math]::Round([Math]::Max(0.0, [Math]::Min(100.0, $cpuValue)), 6)
            $result.CpuStatus = 'measured'
        } elseif ($null -ne $cpuGapReason) {
            $result.CpuStatus = "unknown:$cpuGapReason"
        }
    }
    if ($null -eq $diskGapReason) {
        $result.DiskWriteBytesDelta = [long][Math]::Round($writeBytes)
        $result.DiskStatus = 'measured'
    } else {
        $result.DiskStatus = "unknown:$diskGapReason"
    }
    return [pscustomobject]$result
}

function Get-SampleMetrics {
    param(
        [object]$PrevSnapshot,
        [int[]]$PrevTreeIds,
        [object]$CurrentSnapshot,
        [object]$CurrentTree,
        [AllowNull()][object]$LogicalProcessors
    )
    $status = [ordered]@{
        private_working_set_mb  = 'measured'
        commit_mb               = 'measured'
        cpu_pct                 = 'measured'
        gpu_pct                 = 'measured'
        disk_write_bytes_delta  = 'measured'
        ui_unresponsive_pct     = 'measured'
    }
    $wsMb = $null
    $commitMb = $null
    if ($null -ne $CurrentTree.ErrorReason) {
        $unknown = "unknown:$($CurrentTree.ErrorReason)"
        foreach ($key in @($status.Keys)) { $status[$key] = $unknown }
        return [pscustomobject]@{
            PrivateWorkingSetMb = $null; CommitMb = $null; CpuPct = $null
            GpuPct = $null; GpuRawPct = $null; DiskWriteBytesDelta = $null
            UiUnresponsivePct = $null; MetricStatus = $status
        }
    }
    $treeIds = @($CurrentTree.TreeIds)
    if ($null -ne $CurrentSnapshot.perf_error_reason) {
        $status.private_working_set_mb = "unknown:$($CurrentSnapshot.perf_error_reason)"
        $status.commit_mb = $status.private_working_set_mb
    } else {
        $wsBytes = 0.0
        $privateBytes = 0.0
        $missing = $false
        foreach ($id in $treeIds) {
            if (-not $CurrentSnapshot.perf_by_pid.ContainsKey($id)) { $missing = $true; continue }
            $row = $CurrentSnapshot.perf_by_pid[$id]
            $wsBytes += [double]$row.PrivateWorkingSetBytes
            $privateBytes += [double]$row.PrivateBytes
        }
        if ($missing) {
            $status.private_working_set_mb = 'unknown:counter_instance_missing'
            $status.commit_mb = 'unknown:counter_instance_missing'
        } else {
            $wsMb = [Math]::Round($wsBytes / 1MB, 6)
            $commitMb = [Math]::Round($privateBytes / 1MB, 6)
        }
    }
    $cpuDisk = Get-CpuDiskMetrics -PrevSnapshot $PrevSnapshot -PrevTreeIds $PrevTreeIds `
        -CurrentSnapshot $CurrentSnapshot -CurrentTreeIds $treeIds `
        -LogicalProcessors $LogicalProcessors
    $status.cpu_pct = $cpuDisk.CpuStatus
    $status.disk_write_bytes_delta = $cpuDisk.DiskStatus
    $gpuPct = $null
    $gpuRaw = $null
    if ($null -ne $CurrentSnapshot.gpu_error_reason) {
        $status.gpu_pct = "unknown:$($CurrentSnapshot.gpu_error_reason)"
    } else {
        $sum = 0.0
        foreach ($id in $treeIds) {
            if ($CurrentSnapshot.gpu_by_pid.ContainsKey($id)) {
                $sum += [double]$CurrentSnapshot.gpu_by_pid[$id]
            }
        }
        $gpuRaw = [Math]::Round($sum, 6)
        $gpuPct = [Math]::Round([Math]::Min(100.0, [Math]::Max(0.0, $sum)), 6)
    }
    $ui = Get-UiResponsivenessProxy -TreeIds $treeIds
    $status.ui_unresponsive_pct = $ui.Status
    return [pscustomobject]@{
        PrivateWorkingSetMb = $wsMb
        CommitMb = $commitMb
        CpuPct = $cpuDisk.CpuPct
        GpuPct = $gpuPct
        GpuRawPct = $gpuRaw
        DiskWriteBytesDelta = $cpuDisk.DiskWriteBytesDelta
        UiUnresponsivePct = $ui.Value
        MetricStatus = $status
    }
}

function Get-MetricAggregate {
    param(
        [object[]]$Samples,
        [Parameter(Mandatory)][string]$Name,
        [switch]$RequireFullForTotal
    )
    $known = [Collections.Generic.List[double]]::new()
    $reasons = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($sample in $Samples) {
        $value = $sample.$Name
        if ($null -ne $value) {
            $known.Add([double]$value)
        } else {
            $status = [string]$sample.metric_status.$Name
            if ($status.StartsWith('unknown:')) {
                [void]$reasons.Add($status.Substring(8))
            } elseif (-not [string]::IsNullOrWhiteSpace($status)) {
                [void]$reasons.Add($status)
            } else {
                [void]$reasons.Add('unavailable')
            }
        }
    }
    $count = $Samples.Count
    $coverage = if ($count -eq 0) { 0.0 } else { [Math]::Round(100.0 * $known.Count / $count, 3) }
    $mean = $null
    $peak = $null
    $first = $null
    $last = $null
    $net = $null
    $total = $null
    if ($known.Count -gt 0) {
        $mean = [Math]::Round(($known | Measure-Object -Average).Average, 6)
        $peak = [Math]::Round(($known | Measure-Object -Maximum).Maximum, 6)
        $first = [Math]::Round($known[0], 6)
        $last = [Math]::Round($known[$known.Count - 1], 6)
        $net = [Math]::Round($known[$known.Count - 1] - $known[0], 6)
        if (-not $RequireFullForTotal -or $known.Count -eq $count) {
            $total = [Math]::Round(($known | Measure-Object -Sum).Sum, 6)
        }
    }
    return [ordered]@{
        known_samples = $known.Count
        total_samples = $count
        coverage_pct = $coverage
        mean = $mean
        peak = $peak
        first = $first
        last = $last
        net_change = $net
        total = $total
        unknown_reasons = @($reasons | Sort-Object)
    }
}

function Get-MeasurementSummary {
    param([object[]]$Samples)
    $metrics = @(
        'private_working_set_mb', 'commit_mb', 'cpu_pct', 'gpu_pct',
        'disk_write_bytes_delta', 'ui_unresponsive_pct'
    )
    $aggregates = [ordered]@{}
    $availability = [ordered]@{}
    foreach ($metric in $metrics) {
        $aggregate = if ($metric -eq 'disk_write_bytes_delta') {
            Get-MetricAggregate -Samples $Samples -Name $metric -RequireFullForTotal
        } else {
            Get-MetricAggregate -Samples $Samples -Name $metric
        }
        $aggregates[$metric] = $aggregate
        $availability[$metric] = if ($aggregate.total_samples -gt 0 -and
            $aggregate.known_samples -eq $aggregate.total_samples) {
            'measured'
        } elseif ($aggregate.known_samples -gt 0) {
            'partial'
        } else {
            'unknown'
        }
    }
    $requiredMetrics = @(
        'private_working_set_mb', 'commit_mb', 'cpu_pct', 'disk_write_bytes_delta'
    )
    $issues = [Collections.Generic.List[string]]::new()
    if ($Samples.Count -lt 2) { $issues.Add('fewer_than_two_samples') }
    foreach ($metric in $requiredMetrics) {
        $aggregate = $aggregates[$metric]
        if ($aggregate.known_samples -ne $aggregate.total_samples -or
            $aggregate.total_samples -lt 2) {
            $issues.Add("required_metric_unknown:$metric")
        }
    }
    return [pscustomobject]@{
        SampleCount = $Samples.Count
        PrivateWorkingSetMb = $aggregates.private_working_set_mb
        CommitMb = $aggregates.commit_mb
        CpuPct = $aggregates.cpu_pct
        GpuPct = $aggregates.gpu_pct
        DiskWriteBytesDelta = $aggregates.disk_write_bytes_delta
        UiUnresponsivePct = $aggregates.ui_unresponsive_pct
        Availability = $availability
        RequiredMetricIssues = @($issues)
    }
}

function New-MeasurementDocument {
    param(
        [string]$Status,
        [AllowNull()][string]$ErrorReason,
        [AllowNull()][string]$TerminationReason,
        [object[]]$Samples,
        [object]$Environment,
        [object]$Target,
        [object]$Summary,
        [AllowNull()][object]$CampaignContext,
        [double]$WallDurationSeconds,
        [double]$MeasuredSpanSeconds,
        [bool]$TimingComplete,
        [double]$TimingGapLimitSeconds,
        [double]$MaxSampleGapSeconds,
        [double]$MaxSampleJitterMs,
        [bool]$CollectionComplete,
        [bool]$DatasetReady,
        [string[]]$CompletionIssues
    )
    $doc = [ordered]@{
        schema_version = 1
        kind = 'thendock.windows_beta_measurement'
        data_origin = 'automated_harness'
        authorized_dedicated_environment = [bool]$AuthorizedDedicatedEnvironment
        campaign = $CampaignContext
        stage = $Stage
        scenario = [ordered]@{ name = $safeScenarioName; kind = $ScenarioKind }
        policy = $Policy
        status = $Status
        error_reason = if ([string]::IsNullOrWhiteSpace($ErrorReason)) { $null } else { $ErrorReason }
        termination_reason = if ([string]::IsNullOrWhiteSpace($TerminationReason)) { $null } else { $TerminationReason }
        collection_complete = $CollectionComplete
        dataset_ready = $DatasetReady
        requested_duration_seconds = $DurationSeconds
        sample_interval_seconds = $SampleIntervalSeconds
        wall_duration_seconds = [Math]::Round($WallDurationSeconds, 3)
        measured_span_seconds = [Math]::Round($MeasuredSpanSeconds, 3)
        timing_complete = $TimingComplete
        timing_gap_limit_seconds = [Math]::Round($TimingGapLimitSeconds, 3)
        max_sample_gap_seconds = [Math]::Round($MaxSampleGapSeconds, 3)
        max_sample_jitter_ms = [Math]::Round($MaxSampleJitterMs, 3)
        completion_issues = @($CompletionIssues)
        target = $Target
        environment = $Environment
        summary = [ordered]@{
            sample_count = $Summary.SampleCount
            metrics = [ordered]@{
                private_working_set_mb = $Summary.PrivateWorkingSetMb
                commit_mb = $Summary.CommitMb
                cpu_pct = $Summary.CpuPct
                gpu_pct = $Summary.GpuPct
                disk_write_bytes_delta = $Summary.DiskWriteBytesDelta
                ui_unresponsive_pct = $Summary.UiUnresponsivePct
            }
            availability = $Summary.Availability
        }
        samples = @($Samples)
        limitations = @(
            'GPU utilization is the matching GPU Engine utilization sum capped at 100%, not a dedicated adapter counter.'
            'UI jank is an unresponsive-sample proxy, not frame pacing or vsync jank.'
            'Disk writes are observed process-tree I/O deltas; short-lived processes between samples are excluded.'
            'Windows console hosts (conhost.exe and OpenConsole.exe) are excluded from product attribution and named in target.excluded_os_host_process_names.'
            'Unknown metrics remain null with reason codes and are never replaced by zero.'
            'This harness does not certify clean Windows 11 installation or real ThenDock acceptance.'
        )
    }
    return $doc
}

function Write-FailedMeasurement {
    param(
        [Parameter(Mandatory)][string]$Reason,
        [Parameter(Mandatory)][object]$Environment,
        [Parameter(Mandatory)][object]$Target
    )
    $samples = @()
    $summary = Get-MeasurementSummary -Samples $samples
    $issues = @($summary.RequiredMetricIssues) + @($Reason)
    $doc = New-MeasurementDocument -Status 'failed' -ErrorReason $Reason `
        -TerminationReason $Reason -Samples $samples -Environment $Environment `
        -Target $Target -Summary $summary -CampaignContext $campaignContext `
        -WallDurationSeconds 0.0 `
        -MeasuredSpanSeconds 0.0 -TimingComplete $false `
        -TimingGapLimitSeconds ([Math]::Max(5.0, $SampleIntervalSeconds * 1.25 + 2.0)) `
        -MaxSampleGapSeconds 0.0 -MaxSampleJitterMs 0.0 `
        -CollectionComplete $false -DatasetReady $false `
        -CompletionIssues @($issues | Sort-Object -Unique)
    Write-SafeJson -ResolvedPath $resolvedOutput -Value $doc
    exit 3
}

$environment = Get-EnvironmentFacts
$logicalProcessors = $environment.logical_processors
$gpuHardwareDetected = [bool]$environment.gpu_hardware_detected
$selectorTypes = @()
if ($safeProcessIds.Count -gt 0) { $selectorTypes += 'process_id' }
if ($safeProcessNames.Count -gt 0) { $selectorTypes += 'process_name' }
$fallbackTarget = [ordered]@{
    selector_types = @($selectorTypes)
    process_names = @($safeProcessNames)
    initial_root_process_count = 0
    observed_process_count_start = 0
}

$stopwatch = [Diagnostics.Stopwatch]::StartNew()
$startUtc = [DateTime]::UtcNow
$initialSnapshot = Get-ProcessSnapshot -CaptureElapsedSeconds 0.0 `
    -GpuHardwareDetected $gpuHardwareDetected
$initialTarget = Get-InitialTarget -Snapshot $initialSnapshot `
    -RequestedProcessIds $safeProcessIds -RequestedProcessNames $safeProcessNames
if ($null -ne $initialTarget.ErrorReason) {
    Write-FailedMeasurement -Reason $initialTarget.ErrorReason `
        -Environment $environment -Target $fallbackTarget
}
$initialTree = Get-TargetTree -Snapshot $initialSnapshot `
    -PidRootIdentities $initialTarget.PidRootIdentities `
    -NameRootLookup $initialTarget.NameRootLookup
if ($null -ne $initialTree.ErrorReason) {
    Write-FailedMeasurement -Reason $initialTree.ErrorReason `
        -Environment $environment -Target $fallbackTarget
}
$targetInfo = [ordered]@{
    selector_types = @($selectorTypes)
    process_names = @($initialTarget.ProcessNames)
    initial_root_process_count = $initialTree.ActiveRootIds.Count
    observed_process_count_start = $initialTree.TreeIds.Count
    excluded_os_host_process_count_start = $initialTree.ExcludedHostIds.Count
    excluded_os_host_process_names = @($initialTree.ExcludedHostNames)
}

$samples = [Collections.Generic.List[object]]::new()
$previousSnapshot = $initialSnapshot
$previousTree = $initialTree
$nextTargetSeconds = [double]$SampleIntervalSeconds
$firstSampleElapsed = $null
$maxSampleJitterMs = 0.0
$timingGapLimitSeconds = [Math]::Max(5.0, $SampleIntervalSeconds * 1.25 + 2.0)
$targetMissing = $false
$processQueryFailure = $false

while ($true) {
    while (($remaining = $nextTargetSeconds - $stopwatch.Elapsed.TotalSeconds) -gt 0) {
        if ($remaining -gt 0.05) {
            $sleepMs = [int][Math]::Min(500, [Math]::Max(10, [Math]::Ceiling($remaining * 1000)))
            Start-Sleep -Milliseconds $sleepMs
        } else {
            Start-Sleep -Milliseconds 2
        }
    }
    $tickStartSeconds = $stopwatch.Elapsed.TotalSeconds
    $jitterMs = [Math]::Max(0.0, ($tickStartSeconds - $nextTargetSeconds) * 1000.0)
    if ($jitterMs -gt $maxSampleJitterMs) { $maxSampleJitterMs = $jitterMs }
    $sampleTimestampUtc = $startUtc.AddSeconds($tickStartSeconds)
    $currentSnapshot = Get-ProcessSnapshot -CaptureElapsedSeconds $tickStartSeconds `
        -GpuHardwareDetected $gpuHardwareDetected `
        -CounterProcessIds $previousTree.TreeIds `
        -CounterProcessNames $initialTarget.ProcessNames
    $currentTree = Get-TargetTree -Snapshot $currentSnapshot `
        -PidRootIdentities $initialTarget.PidRootIdentities `
        -NameRootLookup $initialTarget.NameRootLookup
    if ($currentTree.ErrorReason -eq 'target_missing') {
        $targetMissing = $true
    } elseif ($null -ne $currentTree.ErrorReason) {
        $processQueryFailure = $true
    }
    $metrics = Get-SampleMetrics -PrevSnapshot $previousSnapshot `
        -PrevTreeIds $previousTree.TreeIds -CurrentSnapshot $currentSnapshot `
        -CurrentTree $currentTree -LogicalProcessors $logicalProcessors
    $sample = [pscustomobject][ordered]@{
        timestamp = $sampleTimestampUtc.ToString('o')
        elapsed_seconds = [Math]::Round($tickStartSeconds, 6)
        private_working_set_mb = $metrics.PrivateWorkingSetMb
        commit_mb = $metrics.CommitMb
        cpu_pct = $metrics.CpuPct
        gpu_pct = $metrics.GpuPct
        gpu_engine_utilization_sum_pct = $metrics.GpuRawPct
        disk_write_bytes_delta = $metrics.DiskWriteBytesDelta
        ui_unresponsive_pct = $metrics.UiUnresponsivePct
        sample_jitter_ms = [Math]::Round($jitterMs, 3)
        target_process_count = $currentTree.TreeIds.Count
        metric_status = $metrics.MetricStatus
    }
    $samples.Add($sample)
    if ($null -eq $firstSampleElapsed) { $firstSampleElapsed = $tickStartSeconds }
    if ($targetMissing) { break }
    if (($tickStartSeconds - $firstSampleElapsed) -ge $DurationSeconds) { break }
    $nextTargetSeconds = $tickStartSeconds + $SampleIntervalSeconds
    if ($null -eq $currentTree.ErrorReason -and
        $null -eq $currentSnapshot.process_error_reason -and
        $null -eq $currentSnapshot.perf_error_reason) {
        $previousSnapshot = $currentSnapshot
        $previousTree = $currentTree
    }
}
$stopwatch.Stop()

$wallDurationSeconds = $stopwatch.Elapsed.TotalSeconds
$measuredSpanSeconds = if ($samples.Count -ge 2) {
    [double]$samples[$samples.Count - 1].elapsed_seconds - [double]$samples[0].elapsed_seconds
} else {
    0.0
}
$maxSampleGapSeconds = 0.0
for ($index = 1; $index -lt $samples.Count; $index++) {
    $gap = [double]$samples[$index].elapsed_seconds -
        [double]$samples[$index - 1].elapsed_seconds
    if ($gap -gt $maxSampleGapSeconds) { $maxSampleGapSeconds = $gap }
}
$timingComplete = $samples.Count -ge 2 -and
    $measuredSpanSeconds -ge $DurationSeconds -and
    $maxSampleGapSeconds -le $timingGapLimitSeconds
$summary = Get-MeasurementSummary -Samples @($samples)
$issues = [Collections.Generic.List[string]]::new()
if ($targetMissing) { $issues.Add('target_missing') }
if ($processQueryFailure) { $issues.Add('process_query_failed_during_sampling') }
if ($measuredSpanSeconds -lt $DurationSeconds) { $issues.Add('requested_duration_not_reached') }
if ($samples.Count -ge 2 -and $maxSampleGapSeconds -gt $timingGapLimitSeconds) {
    $issues.Add('sampling_gap_exceeded')
}
foreach ($issue in $summary.RequiredMetricIssues) { $issues.Add($issue) }
$completionIssues = @($issues | Sort-Object -Unique)
$collectionComplete = $completionIssues.Count -eq 0
$datasetReady = $collectionComplete
$optionalUnknown = $summary.Availability.gpu_pct -ne 'measured' -or
    $summary.Availability.ui_unresponsive_pct -ne 'measured'
$status = if ($targetMissing) {
    'failed'
} elseif (-not $collectionComplete) {
    'incomplete'
} elseif ($optionalUnknown) {
    'completed_with_unknowns'
} else {
    'completed'
}
$terminationReason = if ($targetMissing) {
    'target_missing'
} elseif (-not $timingComplete) {
    'timing_incomplete'
} else {
    $null
}
$errorReason = if ($targetMissing) { 'target_missing' } else { $null }

$document = New-MeasurementDocument -Status $status -ErrorReason $errorReason `
    -TerminationReason $terminationReason -Samples @($samples) `
    -Environment $environment -Target $targetInfo -Summary $summary `
    -CampaignContext $campaignContext `
    -WallDurationSeconds $wallDurationSeconds -MeasuredSpanSeconds $measuredSpanSeconds `
    -TimingComplete $timingComplete -TimingGapLimitSeconds $timingGapLimitSeconds `
    -MaxSampleGapSeconds $maxSampleGapSeconds -MaxSampleJitterMs $maxSampleJitterMs `
    -CollectionComplete $collectionComplete -DatasetReady $datasetReady `
    -CompletionIssues $completionIssues
Write-SafeJson -ResolvedPath $resolvedOutput -Value $document
if ($collectionComplete) {
    exit 0
}
exit 3
