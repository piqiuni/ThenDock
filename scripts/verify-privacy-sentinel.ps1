#Requires -Version 7.0
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$token = [guid]::NewGuid().ToString('N')
$scratch = Join-Path $repoRoot "tmp\privacy-sentinel-$token"
$data = Join-Path $scratch 'data'
$cargoError = Join-Path $scratch 'cargo.stderr.txt'
$cargoOutput = Join-Path $scratch 'cargo.stdout.txt'
$sentinelReport = $null
$scratchCleaned = $false
$env:CARGO_BUILD_JOBS = '2'

function Assert-SentinelPass {
    param([Parameter(Mandatory)] [object] $Report)

    if ($Report.schema_version -ne 1 -or
        $Report.kind -ne 'thendock.privacy_sentinel' -or
        $Report.data_origin -ne 'synthetic_fixture' -or
        $Report.status -ne 'SYNTHETIC_PASS' -or
        $Report.real_acceptance_claimed -ne $false) {
        throw 'privacy sentinel report identity or acceptance boundary is invalid'
    }
    foreach ($check in @(
        'all_black_negative_rejected',
        'independent_reopen_after_drop',
        'encrypted_at_rest',
        'ocr_received_only_masked_public_frame',
        'log_marker_detector_negative_rejected',
        'paused_lock_unlocked_paused_and_disabled_states_created_no_output',
        'rejected_and_uncertain_states_created_no_output'
    )) {
        if ($Report.$check -ne $true) {
            throw "privacy sentinel failed required check: $check"
        }
    }
    if ($Report.structured_metadata_contains_marker -ne $false -or
        $Report.encrypted_blob_files -ne 2 -or
        $Report.capture_calls -ne 1) {
        throw 'privacy sentinel found unexpected metadata, index, log, blob, or capture output'
    }
    if ($Report.sqlite_files_scanned -le 0 -or
        $Report.generated_log_files_scanned -lt 0) {
        throw 'privacy sentinel did not scan the persisted database and generated log outputs'
    }
    $sqlite = $Report.production_sqlite_context_search
    if ($sqlite.reopened_with_fresh_key_provider_and_store -ne $true -or
        $sqlite.in_memory_only_would_fail_persistence_checks -ne $true -or
        $sqlite.persisted_visual_rows -ne 1 -or
        $sqlite.ocr_index_eligible_rows -ne 1 -or
        $sqlite.public_observation_hits -ne 1 -or
        $sqlite.public_visual_hits -ne 1 -or
        $sqlite.private_observation_hits -ne 0 -or
        $sqlite.private_visual_hits -ne 0 -or
        $sqlite.context_observation_rows -ne 1 -or
        $sqlite.context_visual_rows -ne 1) {
        throw 'production SQLite/context/search verification is incomplete'
    }
    if ($Report.coverage.production_ocr_worker -ne 'BLOCKED' -or
        $Report.coverage.production_log_sink -ne 'BLOCKED') {
        throw 'synthetic sentinel must keep unauthorised production OCR/log sinks BLOCKED'
    }
    foreach ($view in @($Report.original, $Report.thumbnail)) {
        if ($view.sensitive_region_fully_masked -ne $true -or
            $view.public_region_preserved -ne $true -or
            $view.public_non_black_pixels -le 0 -or
            $view.sensitive_mask_pixels -le 0) {
            throw 'privacy sentinel did not verify both masked and public image regions'
        }
    }
}

function Invoke-CheckedCargo {
    param(
        [Parameter(Mandatory)] [string[]] $Arguments,
        [Parameter(Mandatory)] [string] $Label
    )

    & cargo @Arguments 1>$cargoOutput 2>$cargoError
    if ($LASTEXITCODE -ne 0) {
        throw "$Label failed with exit code $LASTEXITCODE"
    }
}

try {
    [void][IO.Directory]::CreateDirectory($scratch)

    $sentinelOutput = & cargo run --quiet --locked -p thendock-app `
        --example privacy-sentinel -- --data-dir $data 2>$cargoError
    if ($LASTEXITCODE -ne 0) {
        throw "privacy sentinel execution failed with exit code $LASTEXITCODE"
    }
    $sentinelReport = (($sentinelOutput -join "`n").Trim() | ConvertFrom-Json)
    Assert-SentinelPass -Report $sentinelReport

    Invoke-CheckedCargo -Label 'encrypted thumbnail regression' -Arguments @(
        'test', '--quiet', '--locked', '-p', 'thendock-capture',
        '--test', 'privacy_e2e',
        'independent_sentinel_reopens_encrypted_original_and_thumbnail_without_accepting_all_black',
        '--', '--exact'
    )
    Invoke-CheckedCargo -Label 'in-memory-only negative regression' -Arguments @(
        'test', '--quiet', '--locked', '-p', 'thendock-app',
        '--example', 'privacy-sentinel',
        'tests::in_memory_only_capture_fails_required_production_persistence_checks',
        '--', '--exact'
    )
    Invoke-CheckedCargo -Label 'paused lock/unlock regression' -Arguments @(
        'test', '--quiet', '--locked', '-p', 'thendock-app', '--lib',
        'runtime_support::tests::capture_context_fails_closed_and_preserves_privacy_windows_and_states',
        '--', '--exact'
    )
    Invoke-CheckedCargo -Label 'disabled module preservation regression' -Arguments @(
        'test', '--quiet', '--locked', '-p', 'thendock-app', '--lib',
        'runtime::tests::battery_and_load_recovery_do_not_override_user_disabled_modules',
        '--', '--exact'
    )
}
finally {
    $full = [IO.Path]::GetFullPath($scratch)
    $expectedParent = [IO.Path]::TrimEndingDirectorySeparator(
        [IO.Path]::GetFullPath((Join-Path $repoRoot 'tmp'))
    ) + [IO.Path]::DirectorySeparatorChar
    $expectedLeaf = "privacy-sentinel-$token"
    if ($full.StartsWith($expectedParent, [StringComparison]::OrdinalIgnoreCase) -and
        [IO.Path]::GetFileName($full) -eq $expectedLeaf -and
        (Test-Path -LiteralPath $full)) {
        $item = Get-Item -LiteralPath $full -Force
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
            Remove-Item -LiteralPath $full -Recurse -Force
        }
    }
    $scratchCleaned = -not (Test-Path -LiteralPath $full)
}

if ($null -eq $sentinelReport -or -not $scratchCleaned) {
    throw 'privacy sentinel did not complete with verified scratch cleanup'
}

[ordered]@{
    schema_version = 1
    kind = 'thendock.privacy_sentinel_suite'
    data_origin = 'synthetic_fixture'
    status = 'SYNTHETIC_PASS'
    real_acceptance_claimed = $false
    sentinel = $sentinelReport
    checks = [ordered]@{
        encrypted_original_and_thumbnail_reopened_independently = $true
        public_region_preserved_in_original_and_thumbnail = $true
        all_black_negative_rejected = $true
        production_sqlite_context_and_search_reopened = $true
        production_ocr_index_roundtrip = $true
        actual_sqlite_blob_and_log_artifacts_scanned = $true
        in_memory_only_negative_rejected = $true
        rejected_and_uncertain_states_wrote_nothing = $true
        manual_pause_survived_lock_and_unlock = $true
        user_disabled_modules_remained_disabled = $true
        production_ocr_worker = 'BLOCKED'
        production_log_sink = 'BLOCKED'
        scratch_cleaned = $scratchCleaned
    }
} | ConvertTo-Json -Depth 8
