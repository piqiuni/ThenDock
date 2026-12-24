#Requires -Version 7.0
Set-StrictMode -Version Latest

$script:DesktopMemoryLimitMb = 200.0
$script:DesktopDedicatedVramNearZeroMb = 1.0
$script:DesktopVramResidualToleranceMb = 1.0

function Initialize-ThenDockDesktopLifecycleNative {
    if ('ThenDockDesktopLifecycleNative' -as [type]) { return }

    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;

public sealed class ThenDockDesktopLifecycleProcessRow
{
    public int Id;
    public int ParentId;
    public string Name;
    public long CreatedFileTime;
}

public sealed class ThenDockDesktopLifecycleWindowRow
{
    public long Handle;
    public int ProcessId;
    public bool Visible;
    public bool HasOwner;
    public bool IsToolWindow;
    public string ClassName;
    public string Title;
}

public sealed class ThenDockDesktopLifecycleTermination
{
    public bool Terminated;
    public string Outcome;
}

public static class ThenDockDesktopLifecycleNative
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

    private delegate bool EnumWindowsProc(IntPtr hwnd, IntPtr parameter);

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

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool TerminateProcess(IntPtr process, uint exitCode);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);

    [DllImport("user32.dll")]
    private static extern bool EnumWindows(EnumWindowsProc callback, IntPtr parameter);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint processId);

    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr hwnd);

    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")]
    private static extern IntPtr GetWindowLongPtr(IntPtr hwnd, int index);

    [DllImport("user32.dll")]
    private static extern IntPtr GetWindow(IntPtr hwnd, uint command);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetClassNameW(IntPtr hwnd, char[] className, int maxCount);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetWindowTextW(IntPtr hwnd, char[] title, int maxCount);

    [DllImport("user32.dll")]
    private static extern int GetWindowTextLengthW(IntPtr hwnd);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool PostMessageW(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern IntPtr GetForegroundWindow();

    [DllImport("user32.dll")]
    private static extern bool SetForegroundWindow(IntPtr hwnd);

    [DllImport("user32.dll")]
    private static extern void keybd_event(byte virtualKey, byte scanCode, uint flags, UIntPtr extraInfo);

    private const uint TH32CS_SNAPPROCESS = 0x00000002;
    private const uint PROCESS_QUERY_LIMITED_INFORMATION = 0x1000;
    private const uint PROCESS_TERMINATE = 0x0001;
    private const uint SYNCHRONIZE = 0x00100000;
    private const uint WAIT_OBJECT_0 = 0x00000000;
    private const int GWL_EXSTYLE = -20;
    private const uint GW_OWNER = 4;
    private const long WS_EX_TOOLWINDOW = 0x00000080;
    private const uint WM_CLOSE = 0x0010;
    private const uint WM_LBUTTONDBLCLK = 0x0203;
    private const uint TRAY_CALLBACK_MESSAGE = 0x8001;
    private const uint KEYEVENTF_KEYUP = 0x0002;
    private const byte VK_CONTROL = 0x11;
    private const byte VK_MENU = 0x12;
    private const byte VK_K = 0x4B;
    private static readonly IntPtr InvalidHandle = new IntPtr(-1);

    public static ThenDockDesktopLifecycleProcessRow[] SnapshotProcesses()
    {
        IntPtr snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if (snapshot == IntPtr.Zero || snapshot == InvalidHandle)
        {
            throw new Win32Exception(
                Marshal.GetLastWin32Error(),
                "CreateToolhelp32Snapshot failed");
        }
        var rows = new List<ThenDockDesktopLifecycleProcessRow>();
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
                rows.Add(new ThenDockDesktopLifecycleProcessRow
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

    public static ThenDockDesktopLifecycleTermination TerminateProcessByIdentity(
        int processId,
        long expectedCreationFileTime)
    {
        if (processId <= 0 || expectedCreationFileTime <= 0)
        {
            return new ThenDockDesktopLifecycleTermination
            {
                Terminated = false,
                Outcome = "invalid_identity"
            };
        }
        IntPtr process = OpenProcess(
            PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
            false,
            unchecked((uint)processId));
        if (process == IntPtr.Zero)
        {
            int error = Marshal.GetLastWin32Error();
            if (error == 5)
            {
                IntPtr probe = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
                    false,
                    unchecked((uint)processId));
                if (probe != IntPtr.Zero)
                {
                    try
                    {
                        FILETIME creation;
                        FILETIME exit;
                        FILETIME kernel;
                        FILETIME user;
                        if (GetProcessTimes(probe, out creation, out exit, out kernel, out user))
                        {
                            long actualCreation =
                                ((long)creation.High << 32) | (long)creation.Low;
                            if (actualCreation != expectedCreationFileTime)
                            {
                                return new ThenDockDesktopLifecycleTermination
                                {
                                    Terminated = false,
                                    Outcome = "identity_mismatch"
                                };
                            }
                            if (WaitForSingleObject(probe, 250) == WAIT_OBJECT_0)
                            {
                                return new ThenDockDesktopLifecycleTermination
                                {
                                    Terminated = false,
                                    Outcome = "already_exited"
                                };
                            }
                        }
                    }
                    finally
                    {
                        CloseHandle(probe);
                    }
                }
                else if (Marshal.GetLastWin32Error() == 87)
                {
                    return new ThenDockDesktopLifecycleTermination
                    {
                        Terminated = false,
                        Outcome = "process_not_found"
                    };
                }
                return new ThenDockDesktopLifecycleTermination
                {
                    Terminated = false,
                    Outcome = "access_denied"
                };
            }
            string outcome = error == 87 ? "process_not_found" : "open_failed";
            return new ThenDockDesktopLifecycleTermination
            {
                Terminated = false,
                Outcome = outcome
            };
        }
        try
        {
            FILETIME creation;
            FILETIME exit;
            FILETIME kernel;
            FILETIME user;
            if (!GetProcessTimes(process, out creation, out exit, out kernel, out user))
            {
                return new ThenDockDesktopLifecycleTermination
                {
                    Terminated = false,
                    Outcome = "identity_unavailable"
                };
            }
            long actualCreation =
                ((long)creation.High << 32) | (long)creation.Low;
            if (actualCreation != expectedCreationFileTime)
            {
                return new ThenDockDesktopLifecycleTermination
                {
                    Terminated = false,
                    Outcome = "identity_mismatch"
                };
            }
            if (WaitForSingleObject(process, 0) == WAIT_OBJECT_0)
            {
                return new ThenDockDesktopLifecycleTermination
                {
                    Terminated = false,
                    Outcome = "already_exited"
                };
            }
            if (!TerminateProcess(process, 1))
            {
                if (WaitForSingleObject(process, 250) == WAIT_OBJECT_0)
                {
                    return new ThenDockDesktopLifecycleTermination
                    {
                        Terminated = false,
                        Outcome = "already_exited"
                    };
                }
                return new ThenDockDesktopLifecycleTermination
                {
                    Terminated = false,
                    Outcome = "terminate_failed"
                };
            }
            return new ThenDockDesktopLifecycleTermination
            {
                Terminated = true,
                Outcome = "terminated"
            };
        }
        finally
        {
            CloseHandle(process);
        }
    }

    private static string WindowClassName(IntPtr hwnd)
    {
        char[] buffer = new char[256];
        int length = GetClassNameW(hwnd, buffer, buffer.Length);
        return length > 0 ? new string(buffer, 0, length) : string.Empty;
    }

    private static string WindowTitle(IntPtr hwnd)
    {
        int length = GetWindowTextLengthW(hwnd);
        if (length <= 0) { return string.Empty; }
        char[] buffer = new char[Math.Min(length + 1, 2048)];
        int copied = GetWindowTextW(hwnd, buffer, buffer.Length);
        return copied > 0 ? new string(buffer, 0, copied) : string.Empty;
    }

    public static ThenDockDesktopLifecycleWindowRow[] SnapshotWindows(int[] processIds)
    {
        HashSet<int> allowed = new HashSet<int>(processIds ?? Array.Empty<int>());
        var rows = new List<ThenDockDesktopLifecycleWindowRow>();
        EnumWindows(delegate(IntPtr hwnd, IntPtr parameter)
        {
            uint processId;
            GetWindowThreadProcessId(hwnd, out processId);
            if (!allowed.Contains(unchecked((int)processId)))
            {
                return true;
            }
            rows.Add(new ThenDockDesktopLifecycleWindowRow
            {
                Handle = hwnd.ToInt64(),
                ProcessId = unchecked((int)processId),
                Visible = IsWindowVisible(hwnd),
                HasOwner = GetWindow(hwnd, GW_OWNER) != IntPtr.Zero,
                IsToolWindow =
                    (GetWindowLongPtr(hwnd, GWL_EXSTYLE).ToInt64() & WS_EX_TOOLWINDOW) != 0,
                ClassName = WindowClassName(hwnd),
                Title = WindowTitle(hwnd)
            });
            return true;
        }, IntPtr.Zero);
        return rows.ToArray();
    }

    public static long FindTrayWindow(int processId)
    {
        long found = 0;
        EnumWindows(delegate(IntPtr hwnd, IntPtr parameter)
        {
            uint owner;
            GetWindowThreadProcessId(hwnd, out owner);
            if (unchecked((int)owner) != processId)
            {
                return true;
            }
            if (WindowClassName(hwnd) == "ThenDockNativeTrayHost" &&
                WindowTitle(hwnd) == "ThenDock")
            {
                found = hwnd.ToInt64();
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    public static bool PostTrayOpen(long handle)
    {
        return PostMessageW(
            new IntPtr(handle),
            TRAY_CALLBACK_MESSAGE,
            IntPtr.Zero,
            new IntPtr(unchecked((int)WM_LBUTTONDBLCLK)));
    }

    public static bool PostClose(long handle)
    {
        return PostMessageW(new IntPtr(handle), WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
    }

    public static void SendQuickSearchHotkey()
    {
        keybd_event(VK_CONTROL, 0, 0, UIntPtr.Zero);
        keybd_event(VK_MENU, 0, 0, UIntPtr.Zero);
        keybd_event(VK_K, 0, 0, UIntPtr.Zero);
        keybd_event(VK_K, 0, KEYEVENTF_KEYUP, UIntPtr.Zero);
        keybd_event(VK_MENU, 0, KEYEVENTF_KEYUP, UIntPtr.Zero);
        keybd_event(VK_CONTROL, 0, KEYEVENTF_KEYUP, UIntPtr.Zero);
    }

    public static int GetForegroundProcessId()
    {
        IntPtr foreground = GetForegroundWindow();
        if (foreground == IntPtr.Zero) { return 0; }
        uint processId;
        GetWindowThreadProcessId(foreground, out processId);
        return unchecked((int)processId);
    }

    public static long GetForegroundWindowHandle()
    {
        return GetForegroundWindow().ToInt64();
    }

    public static bool RestoreForegroundWindow(long handle)
    {
        if (handle == 0) { return false; }
        return SetForegroundWindow(new IntPtr(handle));
    }
}
'@
}

function Get-DesktopProcessIdentity {
    param(
        [Parameter(Mandatory)][int]$Id,
        [Parameter(Mandatory)][long]$CreatedFileTime
    )
    return "$Id`:$CreatedFileTime"
}

function Get-DesktopRootIdentity {
    param([Parameter(Mandatory)][int]$ProcessId)
    Initialize-ThenDockDesktopLifecycleNative
    $row = [ThenDockDesktopLifecycleNative]::SnapshotProcesses() |
        Where-Object { $_.Id -eq $ProcessId } |
        Select-Object -First 1
    if ($null -eq $row -or $row.CreatedFileTime -le 0) { return $null }
    return Get-DesktopProcessIdentity -Id $row.Id -CreatedFileTime $row.CreatedFileTime
}

function Get-DesktopOwnedProcessSet {
    param(
        [Parameter(Mandatory)][int]$RootProcessId,
        [string]$RootIdentity = '',
        [AllowEmptyCollection()][string[]]$KnownOwnedIdentities = @()
    )

    Initialize-ThenDockDesktopLifecycleNative
    $rows = @([ThenDockDesktopLifecycleNative]::SnapshotProcesses())
    $currentIdentity = @{}
    foreach ($row in $rows) {
        if ($row.CreatedFileTime -gt 0) {
            $currentIdentity[(Get-DesktopProcessIdentity -Id $row.Id -CreatedFileTime $row.CreatedFileTime)] = $row
        }
    }

    $effectiveRoots = [Collections.Generic.List[int]]::new()
    $rootAlive = $false
    $rootRow = @($rows | Where-Object { $_.Id -eq $RootProcessId }) | Select-Object -First 1
    if ($null -ne $rootRow) {
        $rootCandidate = Get-DesktopProcessIdentity -Id $rootRow.Id -CreatedFileTime $rootRow.CreatedFileTime
        if ([string]::IsNullOrEmpty($RootIdentity) -or
            $rootCandidate -ceq $RootIdentity) {
            $rootAlive = $true
            $effectiveRoots.Add($RootProcessId)
        }
    }

    $knownSet = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($identity in $KnownOwnedIdentities) {
        if ($knownSet.Add($identity) -and $currentIdentity.ContainsKey($identity)) {
            $effectiveRoots.Add([int]$currentIdentity[$identity].Id)
        }
    }

    $attribution = Get-ProcessTreeAttribution -Processes $rows -RootIds @($effectiveRoots)
    $includedRows = @(
        foreach ($id in @($attribution.IncludedIds)) {
            $row = @($rows | Where-Object { $_.Id -eq [int]$id }) | Select-Object -First 1
            if ($null -ne $row) { $row }
        }
    )
    $identities = @(
        $includedRows |
            Where-Object { $_.CreatedFileTime -gt 0 } |
            ForEach-Object {
                Get-DesktopProcessIdentity -Id $_.Id -CreatedFileTime $_.CreatedFileTime
            } |
            Sort-Object
    )

    return [pscustomobject]@{
        RootAlive = $rootAlive
        Rows = $includedRows
        IdentityComplete = @(
            $includedRows | Where-Object { $_.CreatedFileTime -le 0 }
        ).Count -eq 0
        ProcessIds = @($includedRows | ForEach-Object { [int]$_.Id } | Sort-Object -Unique)
        Identities = $identities
        UiIdentities = @(
            $includedRows |
                Where-Object { $_.Name -ieq 'thendock-ui.exe' -or $_.Name -ieq 'thendock-ui' } |
                ForEach-Object {
                    Get-DesktopProcessIdentity -Id $_.Id -CreatedFileTime $_.CreatedFileTime
                } |
                Sort-Object
        )
        ExcludedHostNames = @($attribution.ExcludedHostNames | Sort-Object -Unique)
    }
}

function Get-DesktopTemporaryProfileNameSet {
    param([string]$TempRoot = [IO.Path]::GetTempPath())
    $names = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($directory in [IO.Directory]::EnumerateDirectories(
        $TempRoot,
        'thendock-ui-session-*',
        [IO.SearchOption]::TopDirectoryOnly
    )) {
        [void]$names.Add([IO.Path]::GetFileName($directory))
    }
    return @($names | Sort-Object)
}

function Get-DesktopVerifiedProfileClaims {
    param(
        [AllowEmptyCollection()][string[]]$ProfileNames = @(),
        [AllowEmptyCollection()][object[]]$UiProcessRows = @()
    )
    $claims = [Collections.Generic.List[object]]::new()
    foreach ($name in @($ProfileNames)) {
        if ([string]$name -notmatch
            '^thendock-ui-session-([1-9][0-9]*)-[0-9a-f]{32}$') {
            continue
        }
        $ownerId = [int]$Matches[1]
        $owner = @(
            $UiProcessRows |
                Where-Object {
                    [int]$_.Id -eq $ownerId -and $_.CreatedFileTime -gt 0
                }
        ) | Select-Object -First 1
        if ($null -eq $owner) { continue }
        $claims.Add([pscustomobject]@{
            Name = [string]$name
            UiIdentity = Get-DesktopProcessIdentity `
                -Id ([int]$owner.Id) `
                -CreatedFileTime ([long]$owner.CreatedFileTime)
        })
    }
    return @($claims)
}

function Get-DesktopGpuMemoryFromDataset {
    param(
        [AllowEmptyCollection()][object[]]$Rows = @(),
        [AllowEmptyCollection()][int[]]$ProcessIds = @(),
        [switch]$DatasetAvailable
    )

    if ($ProcessIds.Count -eq 0) {
        return [ordered]@{
            dedicated_vram_mb = 0.0
            shared_gpu_memory_mb = 0.0
            status = 'not_applicable:no_owned_processes'
        }
    }
    if (-not $DatasetAvailable) {
        return [ordered]@{
            dedicated_vram_mb = $null
            shared_gpu_memory_mb = $null
            status = 'unknown:gpu_process_memory_unavailable'
        }
    }
    if (@($Rows).Count -eq 0) {
        return [ordered]@{
            dedicated_vram_mb = $null
            shared_gpu_memory_mb = $null
            status = 'unknown:gpu_process_memory_dataset_empty'
        }
    }

    $wanted = [Collections.Generic.HashSet[int]]::new([int[]]$ProcessIds)
    $dedicated = 0.0
    $shared = 0.0
    foreach ($row in @($Rows)) {
        if ([string]$row.Name -notmatch '^pid_(\d+)_') { continue }
        $id = [int]$Matches[1]
        if (-not $wanted.Contains($id)) { continue }
        $dedicated += [double]$row.DedicatedUsage
        $shared += [double]$row.SharedUsage
    }
    return [ordered]@{
        dedicated_vram_mb = [Math]::Round($dedicated / 1MB, 3)
        shared_gpu_memory_mb = [Math]::Round($shared / 1MB, 3)
        status = 'measured'
    }
}

function Get-DesktopResourceMetrics {
    param([AllowEmptyCollection()][int[]]$ProcessIds = @())

    $result = [ordered]@{
        handle_count = 0
        private_working_set_mb = 0.0
        dedicated_vram_mb = 0.0
        shared_gpu_memory_mb = 0.0
        process_handle_status = 'measured'
        private_working_set_status = 'measured'
        dedicated_vram_status = 'not_applicable:no_owned_processes'
    }
    if ($ProcessIds.Count -eq 0) { return $result }

    try {
        $handles = 0
        foreach ($id in $ProcessIds) {
            $process = Get-Process -Id $id -ErrorAction Stop
            $handles += [int]$process.HandleCount
        }
        $result.handle_count = $handles
    } catch {
        $result.handle_count = $null
        $result.process_handle_status = 'unknown:process_exited_or_unreadable'
    }

    try {
        $wanted = [Collections.Generic.HashSet[int]]::new([int[]]$ProcessIds)
        $rows = @(
            Get-CimInstance Win32_PerfRawData_PerfProc_Process -ErrorAction Stop |
                Where-Object { $wanted.Contains([int]$_.IDProcess) }
        )
        $found = [Collections.Generic.HashSet[int]]::new()
        $workingSet = 0.0
        foreach ($row in $rows) {
            $id = [int]$row.IDProcess
            [void]$found.Add($id)
            $workingSet += [double]$row.WorkingSetPrivate
        }
        if ($found.Count -ne $wanted.Count) {
            throw 'process_performance_row_missing'
        }
        $result.private_working_set_mb = [Math]::Round($workingSet / 1MB, 3)
    } catch {
        $result.private_working_set_mb = $null
        $result.private_working_set_status = 'unknown:private_working_set_unavailable'
    }

    try {
        $rows = @(
            Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory `
                -ErrorAction Stop
        )
        $gpu = Get-DesktopGpuMemoryFromDataset `
            -Rows $rows -ProcessIds $ProcessIds -DatasetAvailable
    } catch {
        $gpu = Get-DesktopGpuMemoryFromDataset -Rows @() -ProcessIds $ProcessIds
    }
    $result.dedicated_vram_mb = $gpu.dedicated_vram_mb
    $result.shared_gpu_memory_mb = $gpu.shared_gpu_memory_mb
    $result.dedicated_vram_status = $gpu.status
    return $result
}

function Get-DesktopListenerSnapshot {
    param([AllowEmptyCollection()][int[]]$ProcessIds = @())

    if ($ProcessIds.Count -eq 0) {
        return [pscustomobject]@{
            Status = 'measured'
            Count = 0
            Ports = @()
            AllLoopback = $true
        }
    }
    try {
        $wanted = [Collections.Generic.HashSet[int]]::new([int[]]$ProcessIds)
        $owned = @(
            Get-NetTCPConnection -State Listen -ErrorAction Stop |
                Where-Object { $wanted.Contains([int]$_.OwningProcess) }
        )
        $ports = @($owned | ForEach-Object { [int]$_.LocalPort } | Sort-Object -Unique)
        $allLoopback = @(
            $owned |
                Where-Object {
                    -not (
                        $_.LocalAddress -eq '127.0.0.1' -or
                        $_.LocalAddress -eq '::1'
                    )
                }
        ).Count -eq 0
        return [pscustomobject]@{
            Status = 'measured'
            Count = $owned.Count
            Ports = $ports
            AllLoopback = $allLoopback
        }
    } catch {
        return [pscustomobject]@{
            Status = 'unknown:listener_query_unavailable'
            Count = $null
            Ports = @()
            AllLoopback = $null
        }
    }
}

function Get-DesktopSessionObservation {
    param(
        [Parameter(Mandatory)][int]$RootProcessId,
        [string]$RootIdentity = '',
        [AllowEmptyCollection()][string[]]$KnownOwnedIdentities = @(),
        [AllowEmptyCollection()][string[]]$InitialProfileNames = @()
    )

    $maxAttempts = 3
    for ($attempt = 1; $attempt -le $maxAttempts; $attempt++) {
        $owned = Get-DesktopOwnedProcessSet `
            -RootProcessId $RootProcessId `
            -RootIdentity $RootIdentity `
            -KnownOwnedIdentities $KnownOwnedIdentities
        $windows = @(
            [ThenDockDesktopLifecycleNative]::SnapshotWindows([int[]]$owned.ProcessIds)
        )
        $visibleTopLevel = @(
            $windows |
                Where-Object {
                    $_.Visible -and -not $_.HasOwner -and -not $_.IsToolWindow
                }
        )
        $processRows = @($owned.Rows)
        $uiRows = @(
            $processRows |
                Where-Object { $_.Name -ieq 'thendock-ui.exe' -or $_.Name -ieq 'thendock-ui' }
        )
        $uiPidSet = [Collections.Generic.HashSet[int]]::new()
        $uiIdentityByPid = @{}
        foreach ($uiRow in $uiRows) {
            $uiPid = [int]$uiRow.Id
            [void]$uiPidSet.Add($uiPid)
            if ($uiRow.CreatedFileTime -gt 0) {
                $uiIdentityByPid[$uiPid] = Get-DesktopProcessIdentity `
                    -Id $uiPid `
                    -CreatedFileTime ([long]$uiRow.CreatedFileTime)
            }
        }
        $mainWindows = @(
            $visibleTopLevel |
                Where-Object {
                    $uiPidSet.Contains([int]$_.ProcessId) -and
                    $_.Title -ceq 'ThenDock · 时光坞'
                }
        )
        $quickWindows = @(
            $visibleTopLevel |
                Where-Object {
                    $uiPidSet.Contains([int]$_.ProcessId) -and
                    $_.Title -ceq 'ThenDock 快捷搜索'
                }
        )
        $otherWindows = @(
            $visibleTopLevel |
                Where-Object {
                    -not $uiPidSet.Contains([int]$_.ProcessId) -or
                    (
                        $_.Title -cne 'ThenDock · 时光坞' -and
                        $_.Title -cne 'ThenDock 快捷搜索'
                    )
                }
        )

        $webviewRows = @($processRows | Where-Object { $_.Name -ieq 'msedgewebview2.exe' })
        $trayRows = @(
            $processRows |
                Where-Object { $_.Name -ieq 'thendock.exe' -or $_.Name -ieq 'thendock' }
        )
        $recognizedIds = [Collections.Generic.HashSet[int]]::new()
        foreach ($row in @($uiRows + $webviewRows + $trayRows)) {
            [void]$recognizedIds.Add([int]$row.Id)
        }
        $otherProcessCount = @(
            $processRows | Where-Object { -not $recognizedIds.Contains([int]$_.Id) }
        ).Count

        $listeners = Get-DesktopListenerSnapshot -ProcessIds $owned.ProcessIds
        $resources = Get-DesktopResourceMetrics -ProcessIds $owned.ProcessIds
        $transientExitRace = (
            $resources.process_handle_status -eq 'unknown:process_exited_or_unreadable' -or
            $resources.private_working_set_status -eq 'unknown:private_working_set_unavailable'
        )
        if ($transientExitRace -and $attempt -lt $maxAttempts) {
            Start-Sleep -Milliseconds 150
            continue
        }
        break
    }

    $profileStatus = 'measured'
    $profileClaims = @()
    try {
        $currentProfiles = @(Get-DesktopTemporaryProfileNameSet)
        $initialSet = [Collections.Generic.HashSet[string]]::new(
            [StringComparer]::OrdinalIgnoreCase
        )
        foreach ($name in $InitialProfileNames) { [void]$initialSet.Add([string]$name) }
        $newProfiles = @(
            $currentProfiles |
                Where-Object { -not $initialSet.Contains([string]$_) } |
                Sort-Object
        )
        $profileClaims = @(
            Get-DesktopVerifiedProfileClaims `
                -ProfileNames $newProfiles `
                -UiProcessRows $uiRows
        )
        $temporaryProfileDelta = $newProfiles.Count
    } catch {
        $profileStatus = 'unknown:temporary_profile_enumeration_failed'
        $temporaryProfileDelta = $null
        $newProfiles = @()
    }

    $report = [ordered]@{
        timestamp_utc = [DateTimeOffset]::UtcNow.ToString('o')
        tray_root_alive = [bool]$owned.RootAlive
        owned_process_count = $processRows.Count
        owned_process_identity_complete = [bool]$owned.IdentityComplete
        excluded_os_host_process_count = @($owned.ExcludedHostNames).Count
        excluded_os_host_process_names = @($owned.ExcludedHostNames)
        ui_root_process_count = $uiRows.Count
        webview_process_count = $webviewRows.Count
        other_owned_process_count = $otherProcessCount
        visible_window_counts = [ordered]@{
            main = $mainWindows.Count
            quick_search = $quickWindows.Count
            other = $otherWindows.Count
        }
        managed_listener_count = $listeners.Count
        managed_listener_ports = @($listeners.Ports)
        all_managed_listeners_loopback = $listeners.AllLoopback
        new_temporary_profile_directory_count = $temporaryProfileDelta
        verified_temporary_profile_claim_count = $profileClaims.Count
        handle_count = $resources.handle_count
        private_working_set_mb = $resources.private_working_set_mb
        dedicated_vram_mb = $resources.dedicated_vram_mb
        shared_gpu_memory_mb = $resources.shared_gpu_memory_mb
        metric_status = [ordered]@{
            listeners = $listeners.Status
            temporary_profiles = $profileStatus
            handles = $resources.process_handle_status
            private_working_set = $resources.private_working_set_status
            dedicated_vram = $resources.dedicated_vram_status
            process_identities = if ($owned.IdentityComplete) {
                'measured'
            } else {
                'unknown:process_creation_time_unavailable'
            }
        }
    }
    return [pscustomobject]@{
        Report = $report
        RootAlive = [bool]$owned.RootAlive
        ProcessIds = @($owned.ProcessIds)
        Identities = @($owned.Identities)
        UiIdentities = @($owned.UiIdentities)
        MainHandles = @($mainWindows | ForEach-Object { [long]$_.Handle })
        QuickHandles = @($quickWindows | ForEach-Object { [long]$_.Handle })
        MainWindowBindings = @(
            $mainWindows |
                ForEach-Object {
                    [pscustomobject]@{
                        Handle = [long]$_.Handle
                        ProcessId = [int]$_.ProcessId
                        ProcessIdentity = [string]$uiIdentityByPid[[int]$_.ProcessId]
                    }
                }
        )
        QuickWindowBindings = @(
            $quickWindows |
                ForEach-Object {
                    [pscustomobject]@{
                        Handle = [long]$_.Handle
                        ProcessId = [int]$_.ProcessId
                        ProcessIdentity = [string]$uiIdentityByPid[[int]$_.ProcessId]
                    }
                }
        )
        NewTemporaryProfileNames = @($newProfiles)
        ProfileClaims = @($profileClaims)
    }
}

function Get-DesktopMetricFailures {
    param([Parameter(Mandatory)]$Observation)
    $reasons = [Collections.Generic.List[string]]::new()
    foreach ($name in @(
        'listeners', 'temporary_profiles', 'handles',
        'private_working_set', 'dedicated_vram', 'process_identities'
    )) {
        $status = [string]$Observation.Report.metric_status.$name
        $noProcessGpu = (
            $name -eq 'dedicated_vram' -and
            [int]$Observation.Report.owned_process_count -eq 0 -and
            $status -eq 'not_applicable:no_owned_processes'
        )
        if ($status -ne 'measured' -and -not $noProcessGpu) {
            $reasons.Add("missing_metric:$name")
        }
    }
    if ($null -eq $Observation.Report.handle_count) {
        $reasons.Add('missing_sample:handles')
    }
    if ($null -eq $Observation.Report.private_working_set_mb) {
        $reasons.Add('missing_sample:private_working_set')
    }
    if ($null -eq $Observation.Report.dedicated_vram_mb) {
        $reasons.Add('missing_sample:dedicated_vram')
    }
    return @($reasons)
}

function Get-DesktopClosedFailures {
    param(
        [Parameter(Mandatory)]$Observation,
        [Parameter(Mandatory)][bool]$ExpectTrayRoot,
        [AllowNull()][object]$ColdBaseline = $null,
        [switch]$AllowDeferredProfileReclamation
    )
    $reasons = [Collections.Generic.List[string]]::new()
    foreach ($reason in @(Get-DesktopMetricFailures -Observation $Observation)) {
        $reasons.Add([string]$reason)
    }
    if ([bool]$Observation.Report.tray_root_alive -ne $ExpectTrayRoot) {
        $reasons.Add('tray_root_alive_mismatch')
    }
    if ($Observation.Report.ui_root_process_count -ne 0) {
        $reasons.Add('ui_process_residue')
    }
    if ($Observation.Report.webview_process_count -ne 0) {
        $reasons.Add('webview_process_residue')
    }
    if ($ExpectTrayRoot -and $Observation.Report.other_owned_process_count -ne 0) {
        $reasons.Add('unexpected_owned_process_residue')
    }
    if (-not $ExpectTrayRoot -and $Observation.Report.owned_process_count -ne 0) {
        $reasons.Add('owned_process_residue')
    }
    $windowTotal = [int]$Observation.Report.visible_window_counts.main +
        [int]$Observation.Report.visible_window_counts.quick_search +
        [int]$Observation.Report.visible_window_counts.other
    if ($windowTotal -ne 0) { $reasons.Add('visible_window_residue') }
    if ($null -eq $Observation.Report.managed_listener_count -or
        $Observation.Report.managed_listener_count -ne 0) {
        $reasons.Add('listener_residue')
    }
    if ($null -eq $Observation.Report.new_temporary_profile_directory_count) {
        $reasons.Add('temporary_profile_residue')
    } elseif ($AllowDeferredProfileReclamation) {
        if ($Observation.Report.new_temporary_profile_directory_count -gt 1) {
            $reasons.Add('temporary_profile_residue')
        }
    } elseif ($Observation.Report.new_temporary_profile_directory_count -ne 0) {
        $reasons.Add('temporary_profile_residue')
    }
    if ($null -ne $Observation.Report.private_working_set_mb -and
        $Observation.Report.private_working_set_mb -gt $script:DesktopMemoryLimitMb) {
        $reasons.Add('memory_budget_exceeded')
    }
    if ($null -ne $Observation.Report.dedicated_vram_mb) {
        $closedVram = [double]$Observation.Report.dedicated_vram_mb
        if ($closedVram -gt $script:DesktopDedicatedVramNearZeroMb) {
            $reasons.Add('dedicated_vram_not_near_zero')
        }
        if ($null -ne $ColdBaseline) {
            $baselineReport = if ($ColdBaseline -is [Collections.IDictionary]) {
                $ColdBaseline
            } else {
                $ColdBaseline.Report
            }
            if ($null -ne $baselineReport.dedicated_vram_mb -and
                $closedVram -gt (
                    [double]$baselineReport.dedicated_vram_mb +
                    $script:DesktopVramResidualToleranceMb
                )) {
                $reasons.Add('dedicated_vram_not_returned_to_baseline')
            }
        }
    }
    return @($reasons | Sort-Object -Unique)
}

function Get-DesktopOpenFailures {
    param(
        [Parameter(Mandatory)]$Observation,
        [Parameter(Mandatory)][int]$ExpectedMainWindows,
        [Parameter(Mandatory)][int]$ExpectedQuickSearchWindows,
        [switch]$RequireWebView2
    )
    $reasons = [Collections.Generic.List[string]]::new()
    foreach ($reason in @(Get-DesktopMetricFailures -Observation $Observation)) {
        $reasons.Add([string]$reason)
    }
    if (-not $Observation.Report.tray_root_alive) {
        $reasons.Add('tray_root_not_alive')
    }
    if ($Observation.Report.ui_root_process_count -ne 1) {
        $reasons.Add('ui_process_count_not_one')
    }
    if ($RequireWebView2 -and $Observation.Report.webview_process_count -lt 1) {
        $reasons.Add('webview_process_missing')
    }
    if ($Observation.Report.other_owned_process_count -ne 0) {
        $reasons.Add('unexpected_owned_process')
    }
    if ($Observation.Report.visible_window_counts.main -ne $ExpectedMainWindows) {
        $reasons.Add('main_window_count_mismatch')
    }
    if ($Observation.Report.visible_window_counts.quick_search -ne
        $ExpectedQuickSearchWindows) {
        $reasons.Add('quick_search_window_count_mismatch')
    }
    if ($Observation.Report.visible_window_counts.other -ne 0) {
        $reasons.Add('unexpected_visible_window')
    }
    if ($Observation.Report.managed_listener_count -ne 1) {
        $reasons.Add('managed_listener_count_not_one')
    }
    if (-not $Observation.Report.all_managed_listeners_loopback) {
        $reasons.Add('non_loopback_managed_listener')
    }
    if ($Observation.Report.new_temporary_profile_directory_count -ne 1) {
        $reasons.Add('temporary_profile_count_not_one')
    }
    if ($Observation.Report.verified_temporary_profile_claim_count -ne 1) {
        $reasons.Add('verified_temporary_profile_claim_count_not_one')
    }
    if ($null -ne $Observation.Report.private_working_set_mb -and
        $Observation.Report.private_working_set_mb -gt $script:DesktopMemoryLimitMb) {
        $reasons.Add('memory_budget_exceeded')
    }
    return @($reasons | Sort-Object -Unique)
}

function Test-DesktopReuseObservation {
    param(
        [Parameter(Mandatory)]$First,
        [Parameter(Mandatory)]$Reused,
        [ValidateSet('main', 'quick_search')][string[]]$Roles = @('main')
    )
    $reasons = [Collections.Generic.List[string]]::new()
    $firstUi = @($First.UiIdentities | Sort-Object)
    $reusedUi = @($Reused.UiIdentities | Sort-Object)
    if (($firstUi -join '|') -cne ($reusedUi -join '|')) {
        $reasons.Add('ui_process_changed_on_reuse')
    }
    $firstPorts = @($First.Report.managed_listener_ports | Sort-Object)
    $reusedPorts = @($Reused.Report.managed_listener_ports | Sort-Object)
    if (($firstPorts -join '|') -cne ($reusedPorts -join '|')) {
        $reasons.Add('listener_changed_on_reuse')
    }
    foreach ($role in @($Roles)) {
        $property = if ($role -eq 'main') {
            'MainWindowBindings'
        } else {
            'QuickWindowBindings'
        }
        $firstBindings = @($First.$property)
        $reusedBindings = @($Reused.$property)
        $firstValue = @(
            $firstBindings |
                ForEach-Object {
                    "$([long]$_.Handle):$([int]$_.ProcessId):$([string]$_.ProcessIdentity)"
                } |
                Sort-Object
        ) -join '|'
        $reusedValue = @(
            $reusedBindings |
                ForEach-Object {
                    "$([long]$_.Handle):$([int]$_.ProcessId):$([string]$_.ProcessIdentity)"
                } |
                Sort-Object
        ) -join '|'
        if ($firstBindings.Count -eq 0 -or $reusedBindings.Count -eq 0) {
            $reasons.Add("$role`_window_identity_missing")
        } elseif ($firstValue -cne $reusedValue) {
            $reasons.Add("$role`_window_identity_changed_on_reuse")
        }
    }
    return @($reasons)
}

function Get-DesktopCycleSeriesFailures {
    param(
        [Parameter(Mandatory)][AllowEmptyCollection()][object[]]$Cycles,
        [Parameter(Mandatory)]$ColdBaseline
    )
    $reasons = [Collections.Generic.List[string]]::new()
    if ($Cycles.Count -lt 20) { $reasons.Add('fewer_than_20_cycles') }
    for ($index = 0; $index -lt $Cycles.Count; $index++) {
        $cycle = $Cycles[$index]
        if ([int]$cycle.round -ne ($index + 1)) {
            $reasons.Add("cycle_number_mismatch:$($index + 1)")
        }
        if ([string]$cycle.status -ne 'PASS') {
            $reasons.Add("cycle_failed:$($index + 1)")
        }
    }
    return @($reasons | Sort-Object -Unique)
}

function Assert-DesktopExpectedExitCode {
    param(
        [AllowNull()][object]$Actual,
        [int]$Expected = 0,
        [Parameter(Mandatory)][string]$Label
    )
    if ($null -eq $Actual -or [int]$Actual -ne $Expected) {
        throw "$Label exited with $Actual instead of $Expected"
    }
}

function Resolve-DesktopLifecycleOutcome {
    param(
        [Parameter(Mandatory)][int]$FailureCount,
        [Parameter(Mandatory)][int]$CompletedCycles,
        [Parameter(Mandatory)][int]$PassedCycles
    )
    if ($FailureCount -eq 0 -and
        $CompletedCycles -ge 20 -and
        $PassedCycles -eq $CompletedCycles) {
        return [pscustomobject]@{
            Status = 'PASS'
            ExitCode = 0
            AutomatedDesktopLifecycleClaimed = $true
        }
    }
    return [pscustomobject]@{
        Status = 'FAIL'
        ExitCode = 3
        AutomatedDesktopLifecycleClaimed = $false
    }
}

function Stop-DesktopOwnedIdentity {
    param(
        [Parameter(Mandatory)][int]$ProcessId,
        [Parameter(Mandatory)][long]$CreatedFileTime
    )
    Initialize-ThenDockDesktopLifecycleNative
    $result = [ThenDockDesktopLifecycleNative]::TerminateProcessByIdentity(
        $ProcessId,
        $CreatedFileTime
    )
    if ($result.Outcome -in @(
        'terminated', 'already_exited', 'process_not_found', 'identity_mismatch'
    )) {
        return $result
    }
    throw "identity_bound_process_stop_failed:$($result.Outcome)"
}

function Stop-DesktopOwnedIdentities {
    param(
        [AllowEmptyCollection()][string[]]$Identities = @(),
        [switch]$Force
    )
    if (-not $Force) {
        throw 'bounded_cleanup_requires_explicit_force'
    }
    $summary = [ordered]@{
        stopped = 0
        already_gone = 0
        identity_mismatches_rejected = 0
    }
    foreach ($identity in @($Identities | Sort-Object -Unique)) {
        $match = [regex]::Match([string]$identity, '^([1-9][0-9]*):([1-9][0-9]*)$')
        if (-not $match.Success) {
            throw 'invalid_run_owned_process_identity'
        }
        $result = Stop-DesktopOwnedIdentity `
            -ProcessId ([int]$match.Groups[1].Value) `
            -CreatedFileTime ([long]$match.Groups[2].Value)
        switch ($result.Outcome) {
            'terminated' { $summary.stopped++ }
            'already_exited' { $summary.already_gone++ }
            'process_not_found' { $summary.already_gone++ }
            'identity_mismatch' { $summary.identity_mismatches_rejected++ }
            default { throw 'unexpected_identity_bound_process_stop_outcome' }
        }
    }
    return [pscustomobject]$summary
}

function Remove-DesktopObservedProfileDirectories {
    param(
        [AllowEmptyCollection()][object[]]$Claims = @(),
        [string]$TempRoot = [IO.Path]::GetTempPath()
    )

    Initialize-ThenDockDesktopLifecycleNative
    if (-not (Test-Path -LiteralPath $TempRoot -PathType Container)) {
        throw 'temporary_profile_root_unavailable'
    }
    $root = [IO.Path]::GetFullPath($TempRoot)
    [void](Resolve-SafeOutputPath -Path (Join-Path $root '.profile-cleanup-guard'))
    $rootItem = Get-Item -LiteralPath $root -Force
    if (-not $rootItem.PSIsContainer -or
        ($rootItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw 'unsafe_temporary_profile_root'
    }
    $rootTrimmed = $root.TrimEnd([char[]]@('\', '/'))

    $summary = [ordered]@{
        removed = 0
        already_absent = 0
        blocked_owner_live = 0
        blocked_pid_reuse = 0
        invalid_claim = 0
        skipped_reparse = 0
    }
    $processed = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    foreach ($claim in @($Claims)) {
        $name = [string]$claim.Name
        if ([string]::IsNullOrWhiteSpace($name) -or -not $processed.Add($name)) {
            continue
        }
        if ($name -notmatch
            '^thendock-ui-session-([1-9][0-9]*)-[0-9a-f]{32}$') {
            $summary.invalid_claim++
            continue
        }
        $profilePid = [int]$Matches[1]
        $identity = [string]$claim.UiIdentity
        if ($identity -notmatch '^([1-9][0-9]*):([1-9][0-9]*)$') {
            $summary.invalid_claim++
            continue
        }
        $identityPid = [int]$Matches[1]
        if ($identityPid -ne $profilePid) {
            $summary.invalid_claim++
            continue
        }

        $path = [IO.Path]::GetFullPath((Join-Path $root $name))
        if ([IO.Path]::GetDirectoryName($path) -ine $rootTrimmed) {
            $summary.invalid_claim++
            continue
        }
        if (-not (Test-Path -LiteralPath $path -PathType Container)) {
            $summary.already_absent++
            continue
        }
        $item = Get-Item -LiteralPath $path -Force
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            $summary.skipped_reparse++
            continue
        }
        $containsReparse = @(
            Get-ChildItem -LiteralPath $path -Recurse -Force |
                Where-Object {
                    ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0
                }
        ).Count -gt 0
        if ($containsReparse) {
            $summary.skipped_reparse++
            continue
        }
        $currentOwner = @(
            [ThenDockDesktopLifecycleNative]::SnapshotProcesses() |
                Where-Object { [int]$_.Id -eq $profilePid }
        ) | Select-Object -First 1
        if ($null -ne $currentOwner) {
            $currentIdentity = if ($currentOwner.CreatedFileTime -gt 0) {
                Get-DesktopProcessIdentity `
                    -Id ([int]$currentOwner.Id) `
                    -CreatedFileTime ([long]$currentOwner.CreatedFileTime)
            } else {
                ''
            }
            if ($currentIdentity -ceq $identity) {
                $summary.blocked_owner_live++
            } else {
                $summary.blocked_pid_reuse++
            }
            continue
        }
        $finalItem = Get-Item -LiteralPath $path -Force
        if (($finalItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            $summary.skipped_reparse++
            continue
        }
        Remove-Item -LiteralPath $path -Recurse -Force
        $summary.removed++
    }
    return [pscustomobject]$summary
}

function Wait-DesktopObservation {
    param(
        [Parameter(Mandatory)][scriptblock]$Predicate,
        [Parameter(Mandatory)][int]$TimeoutSeconds,
        [Parameter(Mandatory)][int]$RootProcessId,
        [Parameter(Mandatory)][string]$RootIdentity,
        [AllowEmptyCollection()][string[]]$KnownOwnedIdentities = @(),
        [AllowEmptyCollection()][string[]]$InitialProfileNames = @()
    )
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    $known = @($KnownOwnedIdentities)
    $claimedProfiles = [ordered]@{}
    $last = $null
    do {
        try {
            $last = Get-DesktopSessionObservation `
                -RootProcessId $RootProcessId `
                -RootIdentity $RootIdentity `
                -KnownOwnedIdentities $known `
                -InitialProfileNames $InitialProfileNames
            $known = @($last.Identities)
            foreach ($claim in @($last.ProfileClaims)) {
                $claimedProfiles[[string]$claim.Name] = $claim
            }
            $last.ProfileClaims = @($claimedProfiles.Values)
            if (& $Predicate $last) { return $last }
        } catch {
            $last = $null
        }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    return $last
}
