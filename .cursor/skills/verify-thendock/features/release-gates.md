# Alpha release gates

Validate whether a Windows Beta candidate has enough evidence to enter release
review. These gates never collect a desktop, run an installer, uninstall a
product or delete user data.

## Sub-features

- `candidate-binding`, `five-eight-hour-scenarios`, `environment-identity`,
  `memory-budget`, `cpu-budget`, `gpu-budget`, `monthly-storage-projection`.
- `installer-required`, `clean-windows11-stage-evidence`,
  `manual-attestation`, `user-data-disposition`.
- `authorization-gate`, `synthetic-fixture-isolation`, `sanitized-report`.

## Resource gate

`scripts/check-windows-beta-release.ps1` requires one baseline and all four
collection kinds: `single_screen`, `dual_screen`, `rapid_window_switch`,
`eight_hour_office`. Every scenario must span at least 28800 measured seconds.
The candidate ZIP hash, Git revision, campaign id, safe device alias and module
configuration SHA-256 must match in every measurement.

The gate reads raw samples and independently computes:

- peak process-tree private working set <=200 MB;
- normalized baseline CPU mean <=0.1% and collection CPU mean <=1%;
- matching GPU Engine utilization-sum proxy mean <=1% with complete coverage;
- classified monthly projection from the measured office span <=5,000,000,000
  bytes, with image, index, metadata, backup and other categories.

An authorized real run requires `-AuthorizedDedicatedEnvironment`. Without it,
the script writes `BLOCKED` and exits 4. Missing/short/mismatched evidence or a
budget failure writes `FAIL` and exits 3. Synthetic fixture tests can produce
only `SYNTHETIC_PASS` with `real_acceptance_claimed=false`.

## Clean Windows 11 gate

`scripts/check-windows11-clean-release.ps1` requires a real installer hash and
five passive stage documents plus a complete manual attestation for pristine
image, installation, first launch, upgrade/migration, selective restore,
graceful exit, uninstall, user-data disposition and residue checks.

Installer delivery tooling is buildable through
`scripts/build-windows-installer.ps1`. `scripts/thendock-windows-setup.ps1`
defaults to a read-only plan and requires `-Apply` for install, upgrade or
uninstall. Its isolated synthetic suite covers manifest/path rejection,
WebView2 prerequisite behavior, upgrade data ownership/history/configuration
invariants, rollback-failure reporting, recorded-only release cleanup, data
preservation and explicit deletion. Synthetic runs also enforce the Windows 11
and WebView2 checks and a unique run-owned temporary root. The real clean-machine result is still `BLOCKED` until an authorized
dedicated run executes the installer, captures all stage evidence and
completes the manual attestation. The installer artifact or synthetic suite is
not a clean-machine PASS.

## Synthetic tests

```powershell
pwsh -NoProfile -File scripts/test-windows-beta-release-gates.ps1
pwsh -NoProfile -File scripts/test-windows-installer.ps1
```

All fixtures are written under a private temporary directory and carry
`data_origin=synthetic_fixture`. The suite covers a positive contract case and
negative cases for short/missing scenarios, candidate/device/module mismatch,
memory and storage budget failures, unauthorized measurements, partial
measurement context, missing installer, bad installer hash, clean-stage
identity mismatch and invalid manual evidence.

## Status

| Path | Status | Scope |
|---|---|---|
| Five-scenario candidate-bound resource gate | `SYNTHETIC_PASS` | Temporary synthetic fixtures only; real 8-hour evidence absent |
| 200 MB / CPU / GPU / classified monthly storage gate | `SYNTHETIC_PASS` | Raw-sample computation and negative fixtures; no hardware claim |
| Clean Windows 11 aggregate gate | `SYNTHETIC_PASS` | Synthetic contract fixtures only; real clean-machine gate `BLOCKED` |
| Installer delivery and plan-first install/upgrade/uninstall tool | `SYNTHETIC_PASS` | Deterministic bundle, independent manifest, WebView2 prerequisite, rollback, data preservation and explicit purge fixtures; no host install |
| Real installer execution on pristine Windows 11 | `BLOCKED` | Requires separately authorized dedicated environment and manual evidence |
| Real five-scenario campaign and clean Windows 11 run | `BLOCKED` | Requires explicit dedicated-environment authorization; not run by this task |

Do not publish the temporary fixture reports as hardware or clean-machine
evidence. A final report must contain only safe labels, hashes, aggregate
metrics and explicitly preserved limitations.
