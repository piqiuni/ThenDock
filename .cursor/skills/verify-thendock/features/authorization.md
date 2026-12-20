# Authorization and audit

Verify the shared grant, confirmation and metadata-only audit boundary across the
production CLI, MCP server and local UI. Every journey uses a fresh temporary
data directory, synthetic observations, synthetic image bytes and `--no-runtime`.

## Sub-features

- `multi-principal`: same-scope principals receive identical result IDs; a
  different project scope cannot read the other project's metadata, file body,
  OCR text or image bytes.
- `content-scopes`: `search_metadata`, `read_file_content` and
  `read_screenshot` remain independent. Metadata-only responses containing a
  matching title carry no body, payload, snippet or OCR text.
- `ui-evidence`: production `/api/evidence/{id}` and `/content` reads use the
  shared authorization and audit path. Detail reads keep point-in-time delta,
  related observations and validity semantics without decoding image bytes;
  content reads return the original MIME type and bytes, with expected
  `200`, `403`, `404` and `503` boundaries.
- `revocation`: revoking a grant after preview prevents confirmation in the live
  MCP session and reports the pending restore as cancelled.
- `confirmation`: overwrite restore and history deletion reject missing
  confirmations without changing record counts.
- `audit`: searches, CLI/MCP and UI evidence reads, confirmation failures,
  revocation, explicit AI fallback and deletion remain traceable without query
  text, titles, paths, historical content, image bytes, credentials or prompt
  text.
- `prompt-safety`: instructions embedded in synthetic history are returned as
  data only. Production AI has no configured provider, legacy command providers
  are rejected, and the isolated fake provider is called only by an explicit
  `ask` operation.

## Production coverage

Run from the checkout root with PowerShell 7:

```powershell
$env:CARGO_BUILD_JOBS = "2"
cargo test --locked -p thendock-app --test beta_app -- --nocapture
cargo test --locked -p thendock-mcp -- --nocapture
cargo test --locked -p thendock-ui --test server_ui browser_delete_requires_two_confirmations_before_posting -- --exact
```

Key production cases:

- `production_binaries_share_encrypted_state_and_authorization`: shared encrypted
  state and a live grant downgrade across CLI, MCP and UI.
- `production_entries_isolate_principals_and_scope_sensitive_content`: multiple
  principals, same-scope readback, independent body/screenshot/file scopes and
  audit leakage checks. It also verifies UI detail/content success, permission
  denial, project-scope hiding, future-time rejection, stale validity,
  invalidated content, MIME/raw bytes and exact audit increments.
- `production_entries_enforce_confirmation_revocation_and_prompt_safety`:
  overwrite confirmation, cross-process revocation, prompt injection, disabled
  command provider, delete confirmations, UI deletion and audit readback.
- `grant_store_revocation_cancels_pending_restore_without_local_notification`:
  service-level regression for a grant revoked outside the pending registry.
- `explicit_ask_is_only_outbound_and_omits_unauthorized_content` and
  `historical_instructions_stay_data_and_audit_has_no_content`: isolated fake
  provider boundary with no implicit calls and no historical action execution.
- `ui_evidence_access_is_audited_once_without_eager_byte_payloads`: service
  regression proves detail access returns no bytes, content access returns raw
  bytes once, out-of-scope evidence stays not-found, missing blobs stay
  unavailable and audit entries never contain image bytes or their base64.

The user-facing delete control must ask twice before posting. Any cancellation
returns before `/api/delete`; only two accepted confirmations send both
`confirm: true` and `second_confirmation: true`.

## Recorded results

On 2026-12-21, from base `9650ffcdbae5dc5acca94d84cbb710f7681cbd7d`:

- `PASS`: production `beta_app` suite, 8 tests.
- `PASS`: all 27 `thendock-mcp` unit, integration and binary tests, including
  the fake-provider outbound boundary and shared UI evidence access.
- `PASS`: all 15 `thendock-ui` tests, including the browser delete
  source-order guard for two confirmations.
- `SKIPPED`: real external applications, a real cloud provider and authorized
  Windows desktop capture; these are outside this synthetic authorization
  journey and no such operation was attempted.

The separate Edge search smoke reported `FAIL` twice on the baseline checkout
because the default date is derived in UTC while the timeline query uses the
local calendar day. Both runs cleaned their scratch data and retained only
sanitized `report.json` evidence. That date-boundary defect is tracked outside
this authorization feature and is not counted as a PASS here.
