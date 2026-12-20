# AI agent sessions

Verify authorized Codex, Claude Code, Cursor and ChatGPT session metadata,
source-scoped access, and the preview-first reopen boundary using only synthetic
fixtures in fresh temporary directories. Never attach to a real agent store,
personal export, existing browser profile, or real application process.

## Sub-features

- `identity`: all four sources load stable IDs, source identity, project and an
  explicit application-version association. Missing version evidence disables
  reopen while retaining metadata viewing.
- `scope`: `search_metadata` and `read_conversation_content` remain separate
  permissions. Disabling, revoking or deleting one source clears that source
  without changing the other three.
- `reopen`: only Codex and Claude Code have a supported entry. The production
  adapter constructs `resume <session-id>` and `--resume <session-id>` with
  direct argv for an explicitly configured native executable. Preview starts
  nothing; confirmation is one-shot; revocation or disable between preview and
  confirmation is rejected before launch.
- `view-only`: Cursor and ChatGPT exports remain searchable/read-only with no
  guessed live-session entry.
- `metadata-only`: `agents sync` refreshes only explicitly configured paths and
  imports encrypted metadata observations without prompts, replies, tool input
  or tool output. Existing audited `search` finds those records and existing
  `preview-restore` returns the side-effect-free plan.

## Commands

```powershell
$env:CARGO_BUILD_JOBS = "2"
cargo test --locked -p thendock-agent-adapters -- --test-threads=1
cargo test --locked -p thendock-app --lib adapters::tests -- --test-threads=1
cargo test --locked -p thendock-app --test agent_sessions -- --test-threads=1
cargo clippy --locked -p thendock-agent-adapters -p thendock-app --all-targets -- -D warnings
```

The production CLI entry points are:

```powershell
thendock --data-dir <fresh-temp-dir> agents status --json
thendock --data-dir <fresh-temp-dir> agents sync --device-id <synthetic-id> --json
```

Set only synthetic, run-owned directories in `THENDOCK_CODEX_SESSIONS_DIR`,
`THENDOCK_CLAUDE_PROJECTS_DIR`, `THENDOCK_CURSOR_STORAGE_PATH` and
`THENDOCK_CHATGPT_EXPORT_PATH`. Optional reopen executables must be explicit
absolute native files in `THENDOCK_CODEX_EXECUTABLE` and
`THENDOCK_CLAUDE_EXECUTABLE`. Automated tests inject a recording launcher and
never execute a real agent command.

## Source matrix

| Source | Synthetic format tested | Search/locate | Reopen | Test version basis |
|---|---|---|---|---|
| Codex | JSONL `session_meta` + `response_item` | metadata + independently authorized content | `resume <session-id>` | adapter 0.1.0; synthetic schema; CLI syntax checked against `codex-cli 0.172.0 --help` |
| Claude Code | JSONL user/assistant transcript | metadata + independently authorized content | `--resume <session-id>` | adapter 0.1.0; synthetic schema; CLI syntax checked against Claude Code 2.1.138 `--help` |
| Cursor | `thendock.cursor.sessions.v1`, `schema_version=1` | metadata + independently authorized content | ViewOnly, never launched | adapter 0.1.0; synthetic schema |
| ChatGPT | synthetic export `mapping/create_time` | metadata + independently authorized content | ViewOnly, never launched | adapter 0.1.0; synthetic schema |

The help checks are entry-syntax evidence only. No real session was resumed,
and no real agent history, export, cookie, credential or account data was read.

## Recorded results

Pending final verification on this branch.

## Remaining real-environment checks

Real installed-application identity, terminal presentation, version
compatibility, localization and per-source locate behavior require a separately
authorized dedicated Windows profile. Until those checks are recorded, the
real-application result is `BLOCKED` and synthetic PASS is not a Beta release
claim.
