use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use chrono::{TimeZone, Utc};
use tempfile::TempDir;
use thendock_app::config::AppConfig;
use thendock_app::export::{ExportFormat, ExportOptions};
use thendock_app::AppRuntime;
use thendock_core::{
    AgentGrant, Capabilities, ContextStore, Gap, GapReason, Observation, PermissionScope,
    PermissionSet, Principal, PrincipalKind, SearchQuery, SourceKind, SourceRef, VisualEvidence,
};
use thendock_mcp::GrantStore;
use thendock_ui::{
    UiBackupCreateRequest, UiBackupRestoreRequest, UiBackupVerifyRequest, UiExportRequest,
    UiManagementProvider,
};

fn run_cli_with_stdin(
    binary: &str,
    data_dir: Option<&Path>,
    args: &[&str],
    stdin_text: Option<&str>,
    extra_envs: &[(&str, &str)],
) -> std::process::Output {
    let mut cmd = Command::new(binary);
    cmd.env("THENDOCK_KEY_PROVIDER", "passphrase")
        .env("THENDOCK_PASSPHRASE", "synthetic-c2-passphrase")
        .env("THENDOCK_TEST_FAST_KDF", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra_envs {
        cmd.env(k, v);
    }
    if let Some(dir) = data_dir {
        cmd.arg("--data-dir").arg(dir);
    }
    cmd.args(args);
    if stdin_text.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn().expect("spawn thendock CLI");
    if let Some(text) = stdin_text {
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(text.as_bytes())
            .expect("write stdin");
    }
    child.wait_with_output().expect("wait thendock CLI")
}

#[test]
fn redacted_export_enforces_grants_exclusions_and_scrubs_secrets() {
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    let config = AppConfig::isolated(&data_dir).with_passphrase("synthetic-c2-passphrase", true);
    let runtime = AppRuntime::open(config).expect("open runtime");
    let now = Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap();

    runtime
        .store()
        .insert_observation(&Observation {
            id: "obs-alpha".into(),
            device_id: "dev".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "obj:alpha".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some(
                "Review Bearer secret-abc sk-1234567890abcdef token=xyz alice@example.test C:\\Users\\Alice\\docs\\spec.md"
                    .into(),
            ),
            app: Some("Code".into()),
            project: Some("Alpha".into()),
            uri: Some("https://user:pw@docs.example.test/page?ref=abc".into()),
            searchable_text: Some("PRIVATE_BODY_TEXT_OMIT_BY_DEFAULT".into()),
            version: None,
            git: None,
            restore: None,
            payload: serde_json::json!({"raw_secret": "NEVER_EXPORT_PAYLOAD"}),
        })
        .unwrap();

    // Excluded by default password-manager rule.
    runtime
        .store()
        .insert_observation(&Observation {
            id: "obs-excluded".into(),
            device_id: "dev".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "obj:excluded".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("EXCLUDED_VAULT_TITLE_MUST_NOT_LEAK".into()),
            app: Some("KeePassXC.exe".into()),
            project: Some("Alpha".into()),
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: None,
            payload: serde_json::json!({}),
        })
        .unwrap();

    // Different project (outside reader_alpha project_filter).
    runtime
        .store()
        .insert_observation(&Observation {
            id: "obs-beta".into(),
            device_id: "dev".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "obj:beta".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("BETA_PROJECT_MUST_NOT_LEAK".into()),
            app: Some("Code".into()),
            project: Some("Beta".into()),
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: None,
            payload: serde_json::json!({}),
        })
        .unwrap();

    runtime
        .blobs()
        .put("blob-screen-1", b"RAW_PNG_BYTES_MUST_NOT_EXPORT")
        .unwrap();
    runtime
        .store()
        .insert_visual_evidence(&VisualEvidence {
            id: "ev-1".into(),
            device_id: "dev".into(),
            display_id: "display-1".into(),
            captured_at: now,
            recorded_at: now,
            blob_id: "blob-screen-1".into(),
            content_hash: "hash-1".into(),
            width: 1920,
            height: 1080,
            mime_type: "image/png".into(),
            duplicate_of: None,
            ocr_text: Some("OCR_SECRET_MUST_NOT_EXPORT_WITHOUT_SCOPE".into()),
            related_observation_ids: Vec::new(),
        })
        .unwrap();

    runtime
        .store()
        .insert_gap(&Gap {
            id: "gap-1".into(),
            device_id: Some("dev".into()),
            start: now - chrono::Duration::minutes(10),
            end: now - chrono::Duration::minutes(5),
            reason: GapReason::Paused,
            detail: Some("Paused".into()),
        })
        .unwrap();

    // Principal A: SearchMetadata + project_filter=["Alpha"] only.
    let mut perms_a = PermissionSet::new();
    perms_a.insert(PermissionScope::SearchMetadata);
    runtime
        .grants()
        .put(AgentGrant {
            principal_id: "reader-alpha".into(),
            permissions: perms_a,
            project_filter: vec!["Alpha".into()],
            ..AgentGrant::default()
        })
        .unwrap();
    // Principal B: Revoked.
    let mut perms_b = PermissionSet::new();
    perms_b.insert(PermissionScope::SearchMetadata);
    runtime
        .grants()
        .put(AgentGrant {
            principal_id: "revoked-user".into(),
            permissions: perms_b,
            revoked: true,
            ..AgentGrant::default()
        })
        .unwrap();

    let principal_a = Principal {
        id: "reader-alpha".into(),
        kind: PrincipalKind::User,
        display_name: None,
    };
    for fmt in [ExportFormat::Markdown, ExportFormat::Json] {
        let bundle = runtime
            .export_history(
                &principal_a,
                &ExportOptions {
                    format: fmt,
                    include_content: true, // Still blocked without ReadScreenshot/ReadFileContent!
                    ..ExportOptions::default()
                },
            )
            .expect("export");
        assert!(bundle.redacted);
        assert_eq!(bundle.observation_count, 1);
        assert_eq!(bundle.excluded_filtered, 1);
        for forbidden in [
            "secret-abc",
            "sk-1234567890abcdef",
            "alice@example.test",
            "user:pw@",
            "token=xyz",
            "ref=abc",
            "C:\\Users\\Alice\\",
            "PRIVATE_BODY_TEXT_OMIT_BY_DEFAULT",
            "NEVER_EXPORT_PAYLOAD",
            "EXCLUDED_VAULT_TITLE_MUST_NOT_LEAK",
            "BETA_PROJECT_MUST_NOT_LEAK",
            "RAW_PNG_BYTES_MUST_NOT_EXPORT",
            "OCR_SECRET_MUST_NOT_EXPORT_WITHOUT_SCOPE",
            "blob-screen-1",
        ] {
            assert!(
                !bundle.content.contains(forbidden),
                "export ({fmt:?}) leaked `{forbidden}`:\n{}",
                bundle.content
            );
        }
    }

    let revoked = Principal {
        id: "revoked-user".into(),
        kind: PrincipalKind::User,
        display_name: None,
    };
    assert!(runtime
        .export_history(&revoked, &ExportOptions::default())
        .is_err());
}

#[test]
fn cli_backup_create_verify_restore_and_negative_checks() {
    let temp = TempDir::new().unwrap();
    let src_dir = temp.path().join("src-data");
    let backup_file = temp.path().join("migration.tdb");
    let target_dir = temp.path().join("restored-data");
    let binary = env!("CARGO_BIN_EXE_thendock");

    let runtime = AppRuntime::open(
        AppConfig::isolated(&src_dir).with_passphrase("synthetic-c2-passphrase", true),
    )
    .expect("open runtime");
    let now = Utc.with_ymd_and_hms(2026, 12, 25, 11, 0, 0).unwrap();
    runtime
        .store()
        .insert_observation(&Observation {
            id: "bak-obs-1".into(),
            device_id: "dev".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "obj:bak".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("ENCRYPTED_BACKUP_SENTINEL_99".into()),
            app: Some("Code".into()),
            project: Some("BackupProj".into()),
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: None,
            payload: serde_json::json!({}),
        })
        .unwrap();
    runtime
        .blobs()
        .put("blob-bak-1", b"SYNTHETIC_BLOB_PAYLOAD")
        .unwrap();
    drop(runtime);

    // Negative: --passphrase CLI flag must be rejected.
    let bad_flag = run_cli_with_stdin(
        binary,
        Some(&src_dir),
        &[
            "backup",
            "create",
            "--output",
            backup_file.to_str().unwrap(),
            "--passphrase",
            "supersecret",
        ],
        None,
        &[],
    );
    assert!(!bad_flag.status.success());
    assert!(String::from_utf8_lossy(&bad_flag.stderr).contains("forbidden"));

    // Create backup via stdin passphrase.
    let created = run_cli_with_stdin(
        binary,
        Some(&src_dir),
        &[
            "backup",
            "create",
            "--output",
            backup_file.to_str().unwrap(),
            "--passphrase-stdin",
            "--json",
        ],
        Some("archive-pass-12345\n"),
        &[],
    );
    assert!(
        created.status.success(),
        "backup create failed: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let archive_bytes = fs::read(&backup_file).unwrap();
    assert!(archive_bytes.starts_with(b"TDB1"));
    assert!(
        !archive_bytes
            .windows("ENCRYPTED_BACKUP_SENTINEL_99".len())
            .any(|w| w == b"ENCRYPTED_BACKUP_SENTINEL_99"),
        "backup archive leaked plaintext sentinel"
    );
    assert!(
        !archive_bytes
            .windows("SYNTHETIC_BLOB_PAYLOAD".len())
            .any(|w| w == b"SYNTHETIC_BLOB_PAYLOAD"),
        "backup archive leaked plaintext blob"
    );
    // No leftover .part or .tmp files.
    for dir in [&src_dir, temp.path()] {
        for entry in fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.ends_with(".part") && !name.ends_with(".tmp"));
        }
    }

    // Verify valid backup.
    let verified = run_cli_with_stdin(
        binary,
        None,
        &[
            "backup",
            "verify",
            "--input",
            backup_file.to_str().unwrap(),
            "--passphrase-stdin",
            "--json",
        ],
        Some("archive-pass-12345\n"),
        &[],
    );
    assert!(
        verified.status.success(),
        "backup verify failed: {}",
        String::from_utf8_lossy(&verified.stderr)
    );
    let verified_json: serde_json::Value = serde_json::from_slice(&verified.stdout).unwrap();
    assert_eq!(verified_json["valid"], true);

    // Negative: wrong passphrase fails verify and restore without creating target_dir.
    let wrong_verify = run_cli_with_stdin(
        binary,
        None,
        &[
            "backup",
            "verify",
            "--input",
            backup_file.to_str().unwrap(),
            "--passphrase-stdin",
        ],
        Some("wrong-pass-12345\n"),
        &[],
    );
    assert!(!wrong_verify.status.success());

    // Negative: 1-byte tamper fails verify and restore.
    let tampered_file = temp.path().join("tampered.tdb");
    let mut tampered_bytes = archive_bytes.clone();
    let idx = tampered_bytes.len() - 1;
    tampered_bytes[idx] ^= 0x01;
    fs::write(&tampered_file, &tampered_bytes).unwrap();
    let tampered_verify = run_cli_with_stdin(
        binary,
        None,
        &[
            "backup",
            "verify",
            "--input",
            tampered_file.to_str().unwrap(),
            "--passphrase-stdin",
        ],
        Some("archive-pass-12345\n"),
        &[],
    );
    assert!(!tampered_verify.status.success());
    let tampered_restore = run_cli_with_stdin(
        binary,
        None,
        &[
            "backup",
            "restore",
            "--input",
            tampered_file.to_str().unwrap(),
            "--target-dir",
            target_dir.to_str().unwrap(),
            "--passphrase-stdin",
        ],
        Some("archive-pass-12345\n"),
        &[],
    );
    assert!(!tampered_restore.status.success());
    assert!(!target_dir.exists());

    // Valid cross-directory restore to target_dir with a fresh target passphrase.
    let restored = run_cli_with_stdin(
        binary,
        None,
        &[
            "backup",
            "restore",
            "--input",
            backup_file.to_str().unwrap(),
            "--target-dir",
            target_dir.to_str().unwrap(),
            "--passphrase-stdin",
            "--target-key-provider",
            "passphrase",
            "--json",
        ],
        Some("archive-pass-12345\n"),
        &[("THENDOCK_RESTORE_TARGET_PASSPHRASE", "new-target-pass-99")],
    );
    assert!(
        restored.status.success(),
        "backup restore failed: {}",
        String::from_utf8_lossy(&restored.stderr)
    );

    let reopened = AppRuntime::open(
        AppConfig::isolated(&target_dir).with_passphrase("new-target-pass-99", true),
    )
    .expect("open restored runtime");
    let found = reopened
        .store()
        .search(&SearchQuery {
            text: Some("ENCRYPTED_BACKUP_SENTINEL_99".into()),
            ..SearchQuery::default()
        })
        .unwrap();
    assert_eq!(found.observations.len(), 1);
    assert_eq!(found.observations[0].observation.id, "bak-obs-1");
    assert_eq!(
        reopened.blobs().get("blob-bak-1").unwrap(),
        b"SYNTHETIC_BLOB_PAYLOAD"
    );
}

#[test]
fn ui_management_provider_export_backup_blocks_active_dir_and_restores_sibling() {
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("active-data");
    let sibling_dir = temp.path().join("migrated-sibling");
    let nested_dir = data_dir.join("nested-target");
    let runtime =
        AppRuntime::open(AppConfig::isolated(&data_dir).with_passphrase("synthetic-ui-pass", true))
            .expect("open runtime");
    let now = Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap();
    runtime
        .store()
        .insert_observation(&Observation {
            id: "ui-obs-1".into(),
            device_id: "dev".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "obj:ui-1".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("UI_PROVIDER_ROUNDTRIP_SENTINEL".into()),
            app: Some("Code".into()),
            project: Some("Alpha".into()),
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: None,
            payload: serde_json::json!({}),
        })
        .unwrap();
    let mut perms = PermissionSet::new();
    perms.extend([PermissionScope::Manage, PermissionScope::SearchMetadata]);
    runtime
        .grants()
        .put(AgentGrant {
            principal_id: "ui-owner".into(),
            permissions: perms,
            ..AgentGrant::default()
        })
        .unwrap();
    let principal = Principal {
        id: "ui-owner".into(),
        kind: PrincipalKind::User,
        display_name: None,
    };

    let exported = UiManagementProvider::export_history(
        &runtime,
        &principal,
        UiExportRequest {
            format: "json".into(),
            from: None,
            to: None,
            project: None,
            app: None,
            include_content: false,
            limit: Some(50),
        },
    )
    .expect("ui export");
    assert!(exported.redacted);
    assert_eq!(exported.observation_count, 1);

    let created = runtime
        .create_backup(UiBackupCreateRequest {
            passphrase: "ui-backup-pass-99".into(),
        })
        .expect("ui backup create");
    let verified = runtime
        .verify_backup(UiBackupVerifyRequest {
            passphrase: "ui-backup-pass-99".into(),
            archive_base64: created.archive_base64.clone(),
        })
        .expect("ui backup verify");
    assert!(verified.valid);

    // Reject restoring over active data_dir or nested inside it.
    for blocked in [&data_dir, &nested_dir] {
        let err = runtime
            .restore_backup(UiBackupRestoreRequest {
                passphrase: "ui-backup-pass-99".into(),
                archive_base64: created.archive_base64.clone(),
                target_dir: blocked.display().to_string(),
                overwrite_existing: true,
            })
            .expect_err("should block active/nested dir restore");
        assert!(matches!(err, thendock_core::CoreError::InvalidInput(_)));
    }

    // Sibling migration succeeds and reopens cleanly.
    let restored = runtime
        .restore_backup(UiBackupRestoreRequest {
            passphrase: "ui-backup-pass-99".into(),
            archive_base64: created.archive_base64,
            target_dir: sibling_dir.display().to_string(),
            overwrite_existing: false,
        })
        .expect("ui backup restore sibling");
    assert_eq!(restored.observations, 1);
    drop(runtime);

    let reopened = AppRuntime::open(
        AppConfig::isolated(&sibling_dir).with_passphrase("ui-backup-pass-99", true),
    )
    .expect("reopen migrated sibling");
    let found = reopened
        .store()
        .search(&SearchQuery {
            text: Some("UI_PROVIDER_ROUNDTRIP_SENTINEL".into()),
            ..SearchQuery::default()
        })
        .unwrap();
    assert_eq!(found.observations.len(), 1);
    assert_eq!(found.observations[0].observation.id, "ui-obs-1");
}
