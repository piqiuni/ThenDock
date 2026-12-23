#Requires -Version 7.0

Set-StrictMode -Version Latest

function Initialize-ModuleOwnershipNative {
    if ('ThenDockModuleResourceOwnership.HandleInventory' -as [type]) {
        return
    }

    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;

namespace ThenDockModuleResourceOwnership
{
    public sealed class HandleRow
    {
        public int TypeIndex;
        public string TypeName;
        public string ObjectToken;
        public string HandleToken;
        public uint GrantedAccess;
    }

    public sealed class ProcessRow
    {
        public int Id;
        public int ParentId;
        public string Name;
        public long CreatedFileTime;
    }

    public static class HandleInventory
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

        [StructLayout(LayoutKind.Sequential)]
        private struct HandleEntry
        {
            public IntPtr Object;
            public IntPtr ProcessId;
            public IntPtr Handle;
            public uint GrantedAccess;
            public ushort CreatorBackTraceIndex;
            public ushort ObjectTypeIndex;
            public uint HandleAttributes;
            public uint Reserved;
        }

        [DllImport("ntdll.dll")]
        private static extern int NtQuerySystemInformation(
            int systemInformationClass,
            IntPtr buffer,
            int bufferLength,
            out int returnLength);

        [DllImport("ntdll.dll")]
        private static extern int NtQueryObject(
            IntPtr handle,
            int objectInformationClass,
            IntPtr buffer,
            int bufferLength,
            out int returnLength);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern IntPtr OpenProcess(
            uint desiredAccess,
            bool inheritHandle,
            int processId);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool DuplicateHandle(
            IntPtr sourceProcess,
            IntPtr sourceHandle,
            IntPtr targetProcess,
            out IntPtr targetHandle,
            uint desiredAccess,
            bool inheritHandle,
            uint options);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool CloseHandle(IntPtr handle);

        [DllImport("kernel32.dll")]
        private static extern IntPtr GetCurrentProcess();

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern IntPtr CreateToolhelp32Snapshot(
            uint flags,
            uint processId);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool Process32FirstW(
            IntPtr snapshot,
            ref PROCESSENTRY32W entry);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool Process32NextW(
            IntPtr snapshot,
            ref PROCESSENTRY32W entry);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool GetProcessTimes(
            IntPtr process,
            out FILETIME creation,
            out FILETIME exit,
            out FILETIME kernel,
            out FILETIME user);

        private const uint ThreadSnapshotProcesses = 0x00000002;
        private const uint ProcessQueryLimitedInformation = 0x1000;
        private const uint ProcessDupHandle = 0x0040;
        private const uint DuplicateSameAccess = 0x00000002;
        private const int SystemExtendedHandleInformation = 64;
        private const int ObjectTypeInformation = 2;
        private const uint StatusInfoLengthMismatch = 0xC0000004;
        public const int InitialBufferBytes = 1024 * 1024;
        public const int MaximumBufferBytes = 64 * 1024 * 1024;
        public const int MaximumTypeBufferBytes = 1024 * 1024;
        public const long MaximumEntries = 1000000;
        public const int MaximumTypeProbesPerType = 2;
        public const int MaximumTypeProbesTotal = 64;
        private static readonly Dictionary<ushort, string> TypeNameCache =
            new Dictionary<ushort, string>();

        public static ProcessRow[] SnapshotProcesses()
        {
            IntPtr snapshot = CreateToolhelp32Snapshot(
                ThreadSnapshotProcesses,
                0);
            if (snapshot == IntPtr.Zero || snapshot == new IntPtr(-1))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }
            var rows = new List<ProcessRow>();
            try
            {
                PROCESSENTRY32W entry = new PROCESSENTRY32W();
                entry.dwSize = (uint)Marshal.SizeOf(typeof(PROCESSENTRY32W));
                if (!Process32FirstW(snapshot, ref entry))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error());
                }
                do
                {
                    long created = 0;
                    IntPtr process = OpenProcess(
                        ProcessQueryLimitedInformation,
                        false,
                        unchecked((int)entry.th32ProcessID));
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
                    rows.Add(new ProcessRow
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

        private static string NormalizeTypeName(string name)
        {
            if (string.IsNullOrWhiteSpace(name))
            {
                return "Other";
            }
            switch (name.Trim())
            {
                case "ALPC Port":
                case "Desktop":
                case "Directory":
                case "Event":
                case "File":
                case "IoCompletion":
                case "IRTimer":
                case "Job":
                case "Key":
                case "Mutant":
                case "Process":
                case "Section":
                case "Semaphore":
                case "SymbolicLink":
                case "Thread":
                case "Timer":
                case "Token":
                case "TpWorkerFactory":
                case "WaitCompletionPacket":
                case "WindowStation":
                    return name.Trim();
                default:
                    return "Other";
            }
        }

        private static bool TryReadTypeName(IntPtr process, long handleValue, out string typeName)
        {
            typeName = "Other";
            IntPtr duplicate = IntPtr.Zero;
            if (!DuplicateHandle(
                process,
                new IntPtr(handleValue),
                GetCurrentProcess(),
                out duplicate,
                0,
                false,
                DuplicateSameAccess))
            {
                return false;
            }

            try
            {
                int length = 4096;
                for (int attempt = 0; attempt < 4; attempt++)
                {
                    int returnLength = 0;
                    IntPtr buffer = Marshal.AllocHGlobal(length);
                    try
                    {
                        int status = NtQueryObject(
                            duplicate,
                            ObjectTypeInformation,
                            buffer,
                            length,
                            out returnLength);
                        if (unchecked((uint)status) == StatusInfoLengthMismatch)
                        {
                            long nextLength = Math.Max(
                                (long)length * 2,
                                (long)returnLength + 256);
                            if (nextLength > MaximumTypeBufferBytes)
                            {
                                return false;
                            }
                            length = (int)nextLength;
                            continue;
                        }
                        if (status != 0)
                        {
                            return false;
                        }

                        int byteLength = Marshal.ReadInt16(buffer);
                        IntPtr namePointer = Marshal.ReadIntPtr(buffer, IntPtr.Size);
                        string rawName = byteLength > 0 && namePointer != IntPtr.Zero
                            ? Marshal.PtrToStringUni(namePointer, byteLength / 2)
                            : null;
                        typeName = NormalizeTypeName(rawName);
                        return true;
                    }
                    finally
                    {
                        Marshal.FreeHGlobal(buffer);
                    }
                }
            }
            finally
            {
                CloseHandle(duplicate);
            }

            return false;
        }

        public static HandleRow[] Snapshot(int processId)
        {
            if (processId <= 0)
            {
                throw new ArgumentOutOfRangeException(nameof(processId));
            }

            int bufferLength = InitialBufferBytes;
            IntPtr buffer = IntPtr.Zero;
            int returnLength = 0;
            int status;
            while (true)
            {
                buffer = Marshal.AllocHGlobal(bufferLength);
                status = NtQuerySystemInformation(
                    SystemExtendedHandleInformation,
                    buffer,
                    bufferLength,
                    out returnLength);
                if (unchecked((uint)status) != StatusInfoLengthMismatch)
                {
                    break;
                }
                Marshal.FreeHGlobal(buffer);
                buffer = IntPtr.Zero;
                long nextLength = Math.Max(
                    (long)bufferLength * 2,
                    (long)returnLength + 256);
                if (nextLength > MaximumBufferBytes)
                {
                    throw new InvalidOperationException(
                        "handle_table_buffer_limit_exceeded");
                }
                bufferLength = (int)nextLength;
            }

            if (status != 0)
            {
                if (buffer != IntPtr.Zero)
                {
                    Marshal.FreeHGlobal(buffer);
                }
                throw new InvalidOperationException(
                    "NtQuerySystemInformation failed with status 0x" +
                    status.ToString("X8"));
            }

            try
            {
                long count = Marshal.ReadIntPtr(buffer).ToInt64();
                if (count < 0 || count > MaximumEntries)
                {
                    throw new InvalidOperationException(
                        "handle_table_entry_limit_exceeded");
                }
                int firstEntryOffset = IntPtr.Size * 2;
                int entrySize = Marshal.SizeOf(typeof(HandleEntry));
                var entries = new List<HandleEntry>();
                for (long index = 0; index < count; index++)
                {
                    IntPtr entryPointer = new IntPtr(
                        buffer.ToInt64() + firstEntryOffset + index * entrySize);
                    HandleEntry entry = (HandleEntry)Marshal.PtrToStructure(
                        entryPointer,
                        typeof(HandleEntry));
                    if (entry.ProcessId.ToInt64() == processId)
                    {
                        entries.Add(entry);
                    }
                }
                if (entries.Count == 0)
                {
                    throw new InvalidOperationException(
                        "The target process had no readable handle-table rows.");
                }

                IntPtr process = OpenProcess(ProcessDupHandle, false, processId);
                if (process == IntPtr.Zero)
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error());
                }

                try
                {
                    var normalizedTypes = new Dictionary<ushort, string>();
                    lock (TypeNameCache)
                    {
                        foreach (KeyValuePair<ushort, string> cached in TypeNameCache)
                        {
                            normalizedTypes[cached.Key] = cached.Value;
                        }
                    }
                    var attemptedHandles = new Dictionary<ushort, int>();
                    int totalTypeProbes = 0;
                    foreach (HandleEntry entry in entries)
                    {
                        if (normalizedTypes.ContainsKey(entry.ObjectTypeIndex) ||
                            attemptedHandles.TryGetValue(entry.ObjectTypeIndex, out int attempts) &&
                            attempts >= MaximumTypeProbesPerType ||
                            totalTypeProbes >= MaximumTypeProbesTotal)
                        {
                            continue;
                        }
                        attemptedHandles.TryGetValue(entry.ObjectTypeIndex, out attempts);
                        attemptedHandles[entry.ObjectTypeIndex] = attempts + 1;
                        totalTypeProbes++;
                        string typeName;
                        if (TryReadTypeName(process, entry.Handle.ToInt64(), out typeName))
                        {
                            normalizedTypes[entry.ObjectTypeIndex] = typeName;
                            lock (TypeNameCache)
                            {
                                TypeNameCache[entry.ObjectTypeIndex] = typeName;
                            }
                        }
                    }
                    foreach (ushort typeIndex in attemptedHandles.Keys)
                    {
                        if (!normalizedTypes.ContainsKey(typeIndex))
                        {
                            normalizedTypes[typeIndex] = "Other";
                            lock (TypeNameCache)
                            {
                                TypeNameCache[typeIndex] = "Other";
                            }
                        }
                    }

                    var rows = new HandleRow[entries.Count];
                    for (int index = 0; index < entries.Count; index++)
                    {
                        HandleEntry entry = entries[index];
                        string typeName;
                        if (!normalizedTypes.TryGetValue(entry.ObjectTypeIndex, out typeName))
                        {
                            typeName = "Other";
                        }
                        rows[index] = new HandleRow
                        {
                            TypeIndex = entry.ObjectTypeIndex,
                            TypeName = typeName,
                            ObjectToken = unchecked((ulong)entry.Object.ToInt64()).ToString("x16"),
                            HandleToken = unchecked((ulong)entry.Handle.ToInt64()).ToString("x16"),
                            GrantedAccess = entry.GrantedAccess
                        };
                    }
                    return rows;
                }
                finally
                {
                    CloseHandle(process);
                }
            }
            finally
            {
                Marshal.FreeHGlobal(buffer);
            }
        }
    }
}
'@
}

function New-UnavailableModuleOwnershipSnapshot {
    param(
        [ValidatePattern('^[a-z0-9_]+$')][string]$Reason = 'native_identity_query_failed'
    )
    return [pscustomobject]@{
        DiagnosticComplete = $false
        SampleCount = 0
        ThreadStableKeys = @()
        HandleStableKeys = @()
        ThreadTransientKeys = @()
        HandleTransientKeys = @()
        SafeSummary = [ordered]@{
            status = "unavailable:$Reason"
            sample_count = 0
            stable_thread_identity_count = 0
            transient_thread_identity_count = 0
            stable_handle_identity_count = 0
            transient_handle_identity_count = 0
            stable_handles_by_type = [ordered]@{}
        }
    }
}

function Get-ModuleOwnershipHandleTypeCounts {
    param(
        [AllowEmptyCollection()][string[]]$Keys = @(),
        [switch]$Handles
    )

    $counts = @{}
    foreach ($key in @($Keys)) {
        $parts = ([string]$key).Split('|')
        if ($parts.Count -lt 2) {
            continue
        }
        $typeName = if ($Handles -or $parts[0] -ceq 'H') {
            $parts[1]
        } else {
            'Thread'
        }
        if (-not $counts.ContainsKey($typeName)) {
            $counts[$typeName] = 0
        }
        $counts[$typeName] += 1
    }

    $ordered = [ordered]@{}
    foreach ($name in @($counts.Keys | Sort-Object)) {
        $ordered[[string]$name] = [int]$counts[$name]
    }
    return $ordered
}

function Get-ModuleProcessIdentitySample {
    param([AllowEmptyCollection()][object[]]$Processes = @())

    $threadKeys = [Collections.Generic.List[string]]::new()
    $handleKeys = [Collections.Generic.List[string]]::new()
    $complete = $true
    Initialize-ModuleOwnershipNative

    foreach ($row in @($Processes)) {
        $processId = [int]$row.Id
        $createdFileTime = [long]$row.CreatedFileTime
        if ($processId -le 0 -or $createdFileTime -le 0) {
            $complete = $false
            continue
        }
        $identityCreated = $createdFileTime - ($createdFileTime % 10000L)

        try {
            $process = Get-Process -Id $processId -ErrorAction Stop
            $liveCreated = [long](
                $process.StartTime.ToUniversalTime().ToFileTimeUtc()
            )
            # Win32_Process and Process.StartTime can differ by sub-millisecond
            # rounding for the same process creation instant.
            if ([Math]::Abs($liveCreated - $createdFileTime) -gt 10000) {
                $complete = $false
                continue
            }
            foreach ($thread in @($process.Threads)) {
                try {
                    $threadStarted = [long](
                        $thread.StartTime.ToUniversalTime().ToFileTimeUtc()
                    )
                    if ($threadStarted -le 0) {
                        $complete = $false
                        continue
                    }
                    $threadKeys.Add(
                        'T|{0}|{1}|{2}|{3}' -f @(
                            $processId,
                            $identityCreated,
                            [int]$thread.Id,
                            $threadStarted
                        )
                    )
                } catch {
                    $complete = $false
                }
            }
        } catch {
            $complete = $false
        }

        try {
            foreach ($handle in @(
                [ThenDockModuleResourceOwnership.HandleInventory]::Snapshot($processId)
            )) {
                $handleKeys.Add(
                    'H|{0}|{1}|{2}|{3}|{4}|{5}|{6}' -f @(
                        [string]$handle.TypeName,
                        [int]$handle.TypeIndex,
                        $processId,
                        $identityCreated,
                        [string]$handle.ObjectToken,
                        [string]$handle.HandleToken,
                        [uint32]$handle.GrantedAccess
                    )
                )
            }
        } catch {
            $complete = $false
        }
    }

    return [pscustomobject]@{
        Complete = $complete
        ThreadKeys = @($threadKeys)
        HandleKeys = @($handleKeys)
    }
}

function Get-ModuleOwnershipSnapshot {
    param(
        [AllowEmptyCollection()][object[]]$Processes = @(),
        [ValidateRange(1, 5)][int]$Samples = 3,
        [ValidateRange(0, 1000)][int]$SampleIntervalMilliseconds = 125
    )

    $observed = [Collections.Generic.List[object]]::new()
    for ($index = 0; $index -lt $Samples; $index++) {
        $observed.Add((Get-ModuleProcessIdentitySample -Processes $Processes))
        if ($index + 1 -lt $Samples -and $SampleIntervalMilliseconds -gt 0) {
            Start-Sleep -Milliseconds $SampleIntervalMilliseconds
        }
    }

    if ($observed.Count -eq 0) {
        return [pscustomobject]@{
            DiagnosticComplete = $false
            SampleCount = 0
            ThreadStableKeys = @()
            HandleStableKeys = @()
            ThreadTransientKeys = @()
            HandleTransientKeys = @()
            SafeSummary = [ordered]@{
                status = 'unavailable:no_ownership_samples'
                sample_count = 0
                stable_thread_identity_count = 0
                transient_thread_identity_count = 0
                stable_handle_identity_count = 0
                transient_handle_identity_count = 0
                stable_handles_by_type = [ordered]@{}
            }
        }
    }

    $threadStable = [Collections.Generic.HashSet[string]]::new(
        [string[]]@($observed[0].ThreadKeys),
        [StringComparer]::Ordinal
    )
    $handleStable = [Collections.Generic.HashSet[string]]::new(
        [string[]]@($observed[0].HandleKeys),
        [StringComparer]::Ordinal
    )
    $threadUnion = [Collections.Generic.HashSet[string]]::new(
        [string[]]@($observed[0].ThreadKeys),
        [StringComparer]::Ordinal
    )
    $handleUnion = [Collections.Generic.HashSet[string]]::new(
        [string[]]@($observed[0].HandleKeys),
        [StringComparer]::Ordinal
    )

    foreach ($sample in @($observed | Select-Object -Skip 1)) {
        $threadStable.IntersectWith([string[]]@($sample.ThreadKeys))
        $handleStable.IntersectWith([string[]]@($sample.HandleKeys))
        $threadUnion.UnionWith([string[]]@($sample.ThreadKeys))
        $handleUnion.UnionWith([string[]]@($sample.HandleKeys))
    }

    $threadTransient = [Collections.Generic.HashSet[string]]::new(
        [string[]]@($threadUnion),
        [StringComparer]::Ordinal
    )
    $threadTransient.ExceptWith([string[]]@($threadStable))
    $handleTransient = [Collections.Generic.HashSet[string]]::new(
        [string[]]@($handleUnion),
        [StringComparer]::Ordinal
    )
    $handleTransient.ExceptWith([string[]]@($handleStable))

    $complete = @($observed | Where-Object { -not $_.Complete }).Count -eq 0
    $stableHandlesByType = Get-ModuleOwnershipHandleTypeCounts `
        -Keys @($handleStable) -Handles
    $safeSummary = [ordered]@{
        status = if ($complete) {
            'measured'
        } else {
            'incomplete:identity_sample_unavailable'
        }
        sample_count = $observed.Count
        stable_thread_identity_count = $threadStable.Count
        transient_thread_identity_count = $threadTransient.Count
        stable_handle_identity_count = $handleStable.Count
        transient_handle_identity_count = $handleTransient.Count
        stable_handles_by_type = $stableHandlesByType
    }

    return [pscustomobject]@{
        DiagnosticComplete = $complete
        SampleCount = $observed.Count
        ThreadStableKeys = @($threadStable)
        HandleStableKeys = @($handleStable)
        ThreadTransientKeys = @($threadTransient)
        HandleTransientKeys = @($handleTransient)
        SafeSummary = $safeSummary
    }
}

function Get-ModuleOwnershipSetDifference {
    param(
        [AllowEmptyCollection()][string[]]$Left = @(),
        [AllowEmptyCollection()][string[]]$Right = @()
    )
    $result = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($value in @($Left)) {
        [void]$result.Add([string]$value)
    }
    foreach ($value in @($Right)) {
        [void]$result.Remove([string]$value)
    }
    return @($result)
}

function Get-ModuleOwnershipIntersection {
    param(
        [AllowEmptyCollection()][string[]]$Left = @(),
        [AllowEmptyCollection()][string[]]$Right = @()
    )
    $result = [Collections.Generic.HashSet[string]]::new(
        [string[]]@($Left),
        [StringComparer]::Ordinal
    )
    $result.IntersectWith([string[]]@($Right))
    return @($result)
}

function Get-ModuleOwnershipProcessTree {
    param(
        [Parameter(Mandatory)][int]$RootProcessId,
        [Parameter(Mandatory)][string]$ExpectedExecutable
    )

    $resolvedExecutable = [IO.Path]::GetFullPath($ExpectedExecutable)
    Initialize-ModuleOwnershipNative
    $root = Get-Process -Id $RootProcessId -ErrorAction Stop
    if ($null -eq $root.Path -or
        -not [StringComparer]::OrdinalIgnoreCase.Equals(
            [IO.Path]::GetFullPath($root.Path), $resolvedExecutable
        )) {
        throw 'ownership_diagnostic_root_identity_invalid'
    }

    $processes = foreach ($row in @(
        [ThenDockModuleResourceOwnership.HandleInventory]::SnapshotProcesses()
    )) {
        [pscustomobject]@{
            Id = [int]$row.Id
            ParentId = [int]$row.ParentId
            Name = [string]$row.Name
            CreatedFileTime = [long]$row.CreatedFileTime
        }
    }
    $attribution = Get-ProcessTreeAttribution `
        -Processes @($processes) `
        -RootIds @($RootProcessId)
    $included = [Collections.Generic.HashSet[int]]::new()
    foreach ($id in @($attribution.IncludedIds)) {
        [void]$included.Add([int]$id)
    }
    if (-not $included.Contains($RootProcessId)) {
        throw 'ownership_diagnostic_root_not_attributed'
    }
    return @(
        $processes | Where-Object { $included.Contains([int]$_.Id) }
    )
}

function Start-ModuleOwnershipDiagnosticWorker {
    param([switch]$WaitForReady)
    $script = Join-Path $PSScriptRoot 'measure-module-ownership-diagnostic.ps1'
    $pwsh = (Get-Process -Id $PID).Path
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $pwsh
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($argument in @('-NoProfile', '-NonInteractive', '-File', $script)) {
        [void]$info.ArgumentList.Add($argument)
    }
    if ($WaitForReady) {
        [void]$info.ArgumentList.Add('-ReadyHandshake')
    }
    $process = [Diagnostics.Process]::Start($info)
    $stderr = $process.StandardError.ReadToEndAsync()
    if ($WaitForReady) {
        $readyTask = $process.StandardOutput.ReadLineAsync()
        if (-not $readyTask.Wait(15000)) {
            try { $process.Kill() } catch {}
            try { $process.Dispose() } catch {}
            throw 'ownership_diagnostic_worker_start_timeout'
        }
        $ready = $readyTask.GetAwaiter().GetResult() | ConvertFrom-Json
        if ($ready.schema_version -ne 1 -or
            $ready.kind -ne 'thendock.module_ownership_worker_ready') {
            try { $process.Kill() } catch {}
            try { $process.Dispose() } catch {}
            throw 'ownership_diagnostic_worker_handshake_invalid'
        }
    }
    return [pscustomobject]@{
        Process = $process
        Stdout = $process.StandardOutput
        Stdin = $process.StandardInput
        Stderr = $stderr
    }
}

function Start-ModuleOwnershipDiagnosticRequest {
    param(
        [Parameter(Mandatory)][object]$Worker,
        [Parameter(Mandatory)][int]$RootProcessId,
        [Parameter(Mandatory)][string]$ExpectedExecutable,
        [ValidateRange(1, 5)][int]$Samples = 3,
        [ValidateRange(0, 1000)][int]$SampleIntervalMilliseconds = 125
    )

    $request = [ordered]@{
        schema_version = 1
        root_process_id = $RootProcessId
        expected_executable = [IO.Path]::GetFullPath($ExpectedExecutable)
        samples = $Samples
        sample_interval_milliseconds = $SampleIntervalMilliseconds
    } | ConvertTo-Json -Compress
    $Worker.Stdin.WriteLine($request)
    $Worker.Stdin.Flush()
    return [pscustomobject]@{
        Worker = $Worker
        ReadTask = $Worker.Stdout.ReadLineAsync()
        Started = [Diagnostics.Stopwatch]::StartNew()
    }
}

function Complete-ModuleOwnershipDiagnosticRequest {
    param([Parameter(Mandatory)][object]$Request)

    $Request.Started.Stop()
    if (-not $Request.ReadTask.IsCompleted) {
        return [pscustomobject]@{
            Snapshot = New-UnavailableModuleOwnershipSnapshot `
                -Reason 'diagnostic_did_not_complete_inside_phase'
            WorkerHealthy = $false
        }
    }
    try {
        $line = $Request.ReadTask.GetAwaiter().GetResult()
        if ([string]::IsNullOrWhiteSpace($line)) {
            throw 'empty response'
        }
        $raw = $line | ConvertFrom-Json
        if ($raw.schema_version -ne 1 -or
            $raw.kind -ne 'thendock.module_ownership_snapshot' -or
            $null -eq $raw.PSObject.Properties['diagnostic_complete'] -or
            $raw.diagnostic_complete -isnot [bool]) {
            throw 'invalid snapshot'
        }
        $snapshot = [pscustomobject]@{
            DiagnosticComplete = [bool]$raw.diagnostic_complete
            SampleCount = [int]$raw.sample_count
            ThreadStableKeys = @($raw.thread_stable_keys | ForEach-Object { [string]$_ })
            HandleStableKeys = @($raw.handle_stable_keys | ForEach-Object { [string]$_ })
            ThreadTransientKeys = @($raw.thread_transient_keys | ForEach-Object { [string]$_ })
            HandleTransientKeys = @($raw.handle_transient_keys | ForEach-Object { [string]$_ })
            SafeSummary = $raw.safe_summary
            CompletedInsidePhaseWindow = $true
        }
        return [pscustomobject]@{
            Snapshot = $snapshot
            WorkerHealthy = $true
        }
    } catch {
        return [pscustomobject]@{
            Snapshot = New-UnavailableModuleOwnershipSnapshot `
                -Reason 'diagnostic_output_invalid'
            WorkerHealthy = $false
        }
    }
}

function Stop-ModuleOwnershipDiagnosticWorker {
    param(
        [AllowNull()][object]$Worker,
        [switch]$NoWait
    )
    if ($null -eq $Worker) {
        return
    }
    try { $Worker.Stdin.Close() } catch {}
    if ($NoWait) {
        if (-not $Worker.Process.HasExited) {
            try { $Worker.Process.Kill() } catch {}
        }
    } elseif (-not $Worker.Process.WaitForExit(1000)) {
        try { $Worker.Process.Kill() } catch {}
    }
    try { $Worker.Process.Dispose() } catch {}
}

function Get-ModuleOwnershipDiagnostic {
    param(
        [Parameter(Mandatory)][object[]]$PhaseSnapshots,
        [AllowEmptyCollection()][string[]]$ClosedReasons = @()
    )

    $baseline = @(
        $PhaseSnapshots |
            Where-Object { $_.Phase -ceq 'closed_baseline' } |
            Select-Object -First 1
    )
    $active = @(
        $PhaseSnapshots |
            Where-Object {
                $_.Phase -in @('enabled', 'stable', 'repeat_cycle_active')
            }
    )
    $disabled = @(
        $PhaseSnapshots |
            Where-Object { $_.Phase -ceq 'disabled' } |
            Select-Object -First 1
    )
    $repeatClosed = @(
        $PhaseSnapshots |
            Where-Object { $_.Phase -ceq 'repeat_cycle_closed' } |
            Sort-Object Cycle
    )
    $finalClose = if ($repeatClosed.Count -gt 0) {
        $repeatClosed[-1]
    } elseif ($disabled.Count -gt 0) {
        $disabled[0]
    } else {
        $null
    }

    if ($baseline.Count -ne 1 -or
        $active.Count -eq 0 -or
        $disabled.Count -ne 1 -or
        $null -eq $finalClose) {
        return [ordered]@{
            schema_version = 1
            diagnostic_only = $true
            can_override_strict_aggregate = $false
            status = 'unavailable:required_phase_snapshot_missing'
            complete = $false
            conclusion = 'ownership_diagnostic_incomplete'
        }
    }

    $complete = @(
        $PhaseSnapshots |
            Where-Object {
                $null -eq $_.Snapshot -or
                -not [bool]$_.Snapshot.DiagnosticComplete
            }
    ).Count -eq 0
    if (-not $complete) {
        return [ordered]@{
            schema_version = 1
            diagnostic_only = $true
            can_override_strict_aggregate = $false
            status = 'unavailable:incomplete_identity_snapshot'
            complete = $false
            conclusion = 'ownership_diagnostic_incomplete'
            phase_sample_count = [int](
                @($PhaseSnapshots | ForEach-Object {
                    if ($null -eq $_.Snapshot) { 0 }
                    else { [int]$_.Snapshot.SampleCount }
                }) | Measure-Object -Sum
            ).Sum
        }
    }

    $baselineThread = [string[]]@($baseline[0].Snapshot.ThreadStableKeys)
    $baselineHandle = [string[]]@($baseline[0].Snapshot.HandleStableKeys)
    $activeThread = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $activeHandle = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($phase in $active) {
        $activeThread.UnionWith([string[]]@($phase.Snapshot.ThreadStableKeys))
        $activeHandle.UnionWith([string[]]@($phase.Snapshot.HandleStableKeys))
    }

    $newThread = @(Get-ModuleOwnershipSetDifference `
        -Left @($activeThread) -Right $baselineThread)
    $newHandle = @(Get-ModuleOwnershipSetDifference `
        -Left @($activeHandle) -Right $baselineHandle)
    $afterDisabledThread = @(Get-ModuleOwnershipIntersection `
        -Left $newThread `
        -Right @($disabled[0].Snapshot.ThreadStableKeys))
    $afterDisabledHandle = @(Get-ModuleOwnershipIntersection `
        -Left $newHandle `
        -Right @($disabled[0].Snapshot.HandleStableKeys))
    $afterRepeatThread = @(Get-ModuleOwnershipIntersection `
        -Left $newThread `
        -Right @($finalClose.Snapshot.ThreadStableKeys))
    $afterRepeatHandle = @(Get-ModuleOwnershipIntersection `
        -Left $newHandle `
        -Right @($finalClose.Snapshot.HandleStableKeys))

    $transientThreadCount = [int](
        @($PhaseSnapshots | ForEach-Object {
            if ($null -eq $_.Snapshot) { 0 }
            else { @($_.Snapshot.ThreadTransientKeys).Count }
        }) | Measure-Object -Sum
    ).Sum
    $transientHandleCount = [int](
        @($PhaseSnapshots | ForEach-Object {
            if ($null -eq $_.Snapshot) { 0 }
            else { @($_.Snapshot.HandleTransientKeys).Count }
        }) | Measure-Object -Sum
    ).Sum

    $persistentCount = $afterRepeatThread.Count + $afterRepeatHandle.Count
    $afterFirstCloseCount = $afterDisabledThread.Count + $afterDisabledHandle.Count
    $strictHasFailures = @(
        $ClosedReasons |
            Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) }
    ).Count -gt 0
    $conclusion = if ($persistentCount -gt 0) {
        'persistent_new_identity_after_repeat_close'
    } elseif ($afterFirstCloseCount -gt 0) {
        'new_identity_cleared_after_repeat_close'
    } elseif ($strictHasFailures -and
        ($newThread.Count + $newHandle.Count) -eq 0) {
        'aggregate_difference_without_stable_new_identity'
    } elseif ($strictHasFailures) {
        'active_identity_released_without_persistent_residue'
    } else {
        'no_new_persistent_identity_after_repeat_close'
    }

    return [ordered]@{
        schema_version = 1
        diagnostic_only = $true
        can_override_strict_aggregate = $false
        status = 'compared'
        complete = $true
        conclusion = $conclusion
        strict_closed_reasons = @($ClosedReasons | Sort-Object -Unique)
        stable_baseline = [ordered]@{
            thread_identity_count = $baselineThread.Count
            handle_identity_count = $baselineHandle.Count
            handles_by_type = Get-ModuleOwnershipHandleTypeCounts `
                -Keys $baselineHandle -Handles
        }
        stable_new_during_active = [ordered]@{
            thread_identity_count = $newThread.Count
            handle_identity_count = $newHandle.Count
            handles_by_type = Get-ModuleOwnershipHandleTypeCounts `
                -Keys $newHandle -Handles
        }
        stable_after_first_close = [ordered]@{
            thread_identity_count = $afterDisabledThread.Count
            handle_identity_count = $afterDisabledHandle.Count
            handles_by_type = Get-ModuleOwnershipHandleTypeCounts `
                -Keys $afterDisabledHandle -Handles
        }
        stable_after_repeat_close = [ordered]@{
            thread_identity_count = $afterRepeatThread.Count
            handle_identity_count = $afterRepeatHandle.Count
            handles_by_type = Get-ModuleOwnershipHandleTypeCounts `
                -Keys $afterRepeatHandle -Handles
        }
        transient_identity_observations = [ordered]@{
            thread = $transientThreadCount
            handle = $transientHandleCount
        }
    }
}

function Get-ModuleLifecycleExpectedPhaseCount {
    param(
        [ValidateRange(1, 32)][int]$ModuleCount,
        [ValidateRange(0, 20)][int]$Cycles
    )
    return $ModuleCount * (4 + 2 * $Cycles)
}

function Get-ModuleStrictAggregateGate {
    param(
        [AllowEmptyCollection()][object[]]$ModuleReports = @(),
        [Parameter(Mandatory)][bool]$Failed,
        [Parameter(Mandatory)][ValidateRange(1, 2048)][int]$ExpectedPhaseCount
    )

    $recordedPhaseCount = 0
    $unreturned = [Collections.Generic.List[string]]::new()
    $invalidPhaseModules = [Collections.Generic.List[string]]::new()
    $moduleCount = @($ModuleReports).Count
    $phasesPerModule = if ($moduleCount -gt 0 -and
        $ExpectedPhaseCount % $moduleCount -eq 0) {
        [int]($ExpectedPhaseCount / $moduleCount)
    } else {
        0
    }
    foreach ($report in @($ModuleReports)) {
        $recorded = @($report.observations).Count
        $recordedPhaseCount += $recorded
        if ($phasesPerModule -le 0 -or $recorded -ne $phasesPerModule) {
            $invalidPhaseModules.Add([string]$report.module)
        }
        if ($report.resources_returned -ne $true) {
            $unreturned.Add([string]$report.module)
        }
    }
    $passed = -not $Failed -and
        @($ModuleReports).Count -gt 0 -and
        $unreturned.Count -eq 0 -and
        $invalidPhaseModules.Count -eq 0 -and
        $recordedPhaseCount -eq $ExpectedPhaseCount
    return [ordered]@{
        status = if ($passed) { 'PASS' } else { 'FAIL' }
        authoritative = $true
        diagnostic_can_override = $false
        module_count = $moduleCount
        module_scope = if ($moduleCount -eq 6 -and
            $ExpectedPhaseCount -eq 48) { 'six_modules_two_cycles' } else {
            'configured_subset'
        }
        required_phase_count = $ExpectedPhaseCount
        required_phases_per_module = $phasesPerModule
        recorded_phase_count = $recordedPhaseCount
        invalid_phase_modules = @($invalidPhaseModules)
        unreturned_modules = @($unreturned)
    }
}

function New-ModuleLifecycleReport {
    param(
        [AllowEmptyCollection()][object[]]$ModuleReports = @(),
        [Parameter(Mandatory)][bool]$Failed,
        [Parameter(Mandatory)][ValidateRange(1, 2048)][int]$ExpectedPhaseCount,
        [Parameter(Mandatory)][ValidateRange(1, 5)][int]$OwnershipDiagnosticSamples,
        [Parameter(Mandatory)][ValidateRange(0, 1000)]
        [int]$OwnershipDiagnosticIntervalMilliseconds
    )

    $aggregateGate = Get-ModuleStrictAggregateGate `
        -ModuleReports @($ModuleReports) `
        -Failed $Failed `
        -ExpectedPhaseCount $ExpectedPhaseCount
    return [ordered]@{
        schema_version = 1
        kind = 'thendock.module_lifecycle_measurement'
        data_origin = 'automated_harness'
        authorized_dedicated_environment = $true
        status = $aggregateGate.status
        strict_aggregate_gate = $aggregateGate
        ownership_diagnostics = [ordered]@{
            schema_version = 1
            diagnostic_only = $true
            can_override_strict_aggregate = $false
            capture_mode = 'persistent_worker_concurrent_with_strict_phase'
            worker_startup_outside_lifecycle_phases = $true
            completion_waits_for_worker = $false
            identity_samples_per_phase = $OwnershipDiagnosticSamples
            identity_sample_interval_milliseconds =
                $OwnershipDiagnosticIntervalMilliseconds
            stable_identity_rule = 'present_in_every_diagnostic_sample_for_the_same_phase'
            object_reference_note = 'DuplicateHandle briefly increments kernel object references only to map generic handle types; every temporary handle is closed before a snapshot returns, and object names or paths are never resolved.'
            output_boundary = 'safe_generic_os_type_counts_only_no_pids_object_addresses_handle_values'
        }
        generated_at = [DateTimeOffset]::UtcNow.ToString('o')
        process_attribution = [ordered]@{
            included = 'product root process and descendant processes'
            excluded_os_hosts = @('conhost.exe', 'OpenConsole.exe')
            per_observation_field = 'excluded_os_host_processes'
        }
        modules = @($ModuleReports)
        limitations = @(
            'Each phase is measured by scripts/measure-windows-beta.ps1 and supplemented with thread, handle, listener and buffered-frame counters.'
            'Windows console hosts (conhost.exe and OpenConsole.exe) are excluded from product resource attribution and listed per observation; thresholds are unchanged.'
            'Unrelated modules are disabled while one module is measured; screen_capture retains only its required activity prerequisite.'
            'The isolated measurement client reuses one loopback HTTP connection so its own connection churn is not attributed to the product process; return checks still apply zero tolerance.'
            'Object-identity diagnostics run in a persistent sidecar process concurrently with each unchanged strict phase window and never wait for completion; missing diagnostics are unavailable and cannot override the strict aggregate gate.'
            'Handle type mapping briefly duplicates handles into the sidecar and closes every copy before returning; no object name or path is queried or serialized.'
            'A zero resident delta only describes the resident process; on-demand work must be exercised separately.'
            'This script never grants consent and must only run on a separately authorized isolated Windows desktop.'
        )
    }
}
