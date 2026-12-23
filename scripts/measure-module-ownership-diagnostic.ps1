#Requires -Version 7.0
[CmdletBinding()]
param([switch]$ReadyHandshake)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Write-OwnershipResponse {
    param([Parameter(Mandatory)][object]$Response)
    [Console]::Out.WriteLine(
        ($Response | ConvertTo-Json -Depth 8 -Compress)
    )
    [Console]::Out.Flush()
}

try {
    . (Join-Path $PSScriptRoot 'windows-beta-common.ps1')
    . (Join-Path $PSScriptRoot 'module-resource-ownership.ps1')
    Initialize-ModuleOwnershipNative
    if ($ReadyHandshake) {
        Write-OwnershipResponse -Response ([ordered]@{
            schema_version = 1
            kind = 'thendock.module_ownership_worker_ready'
        })
    }

    while ($null -ne ($line = [Console]::In.ReadLine())) {
        if ([string]::IsNullOrWhiteSpace($line)) {
            continue
        }
        try {
            $request = $line | ConvertFrom-Json
            $rootProcessId = [int]$request.root_process_id
            $expectedExecutable = [string]$request.expected_executable
            $samples = [int]$request.samples
            $interval = [int]$request.sample_interval_milliseconds
            if ($request.schema_version -ne 1 -or
                $rootProcessId -le 0 -or
                [string]::IsNullOrWhiteSpace($expectedExecutable) -or
                $samples -lt 1 -or $samples -gt 5 -or
                $interval -lt 0 -or $interval -gt 1000) {
                throw 'diagnostic_request_invalid'
            }

            $processes = @(Get-ModuleOwnershipProcessTree `
                -RootProcessId $rootProcessId `
                -ExpectedExecutable $expectedExecutable)
            $snapshot = Get-ModuleOwnershipSnapshot `
                -Processes $processes `
                -Samples $samples `
                -SampleIntervalMilliseconds $interval
            Write-OwnershipResponse -Response ([ordered]@{
                schema_version = 1
                kind = 'thendock.module_ownership_snapshot'
                diagnostic_complete = [bool]$snapshot.DiagnosticComplete
                sample_count = [int]$snapshot.SampleCount
                thread_stable_keys = @($snapshot.ThreadStableKeys)
                handle_stable_keys = @($snapshot.HandleStableKeys)
                thread_transient_keys = @($snapshot.ThreadTransientKeys)
                handle_transient_keys = @($snapshot.HandleTransientKeys)
                safe_summary = $snapshot.SafeSummary
            })
        } catch {
            $unavailable = New-UnavailableModuleOwnershipSnapshot `
                -Reason 'diagnostic_worker_request_failed'
            Write-OwnershipResponse -Response ([ordered]@{
                schema_version = 1
                kind = 'thendock.module_ownership_snapshot'
                diagnostic_complete = $false
                sample_count = 0
                thread_stable_keys = @()
                handle_stable_keys = @()
                thread_transient_keys = @()
                handle_transient_keys = @()
                safe_summary = $unavailable.SafeSummary
            })
        }
    }
} catch {
    [Console]::Error.WriteLine('ownership_diagnostic_worker_failed')
    exit 3
}
