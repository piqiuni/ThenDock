use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, bail, Context as _, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use thendock_core::{ContextStore, Timestamp};
use thendock_mcp::{base64_decode, base64_encode};
use thendock_privacy::{
    decrypt_with_passphrase, encrypt_with_passphrase, sha256_hex, KeyProvider, MasterKey,
    PassphraseConfig, PassphraseKeyProvider, SecretBytes, MASTER_KEY_LEN,
};

use crate::encrypted_store::EncryptedSqliteContextStore;
use crate::runtime::AppRuntime;

pub const BACKUP_MAGIC: &[u8; 4] = b"TDB1";
pub const BACKUP_SCHEMA_VERSION: u32 = 1;
const BACKUP_AAD: &[u8] = b"thendock:backup:v1";
const ALLOWED_SUBDIRS: &[&str] = &["blobs", "grants", "policy", "preferences", "activity"];
const MAX_BACKUP_FILES: usize = 50_000;
pub const MAX_CLI_BACKUP_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_UI_BACKUP_BYTES: usize = 12 * 1024 * 1024;
const SQLITE_HEADER: &[u8] = b"SQLite format 3\0";

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RestoreKeyMode {
    Passphrase,
    Dpapi,
}

impl RestoreKeyMode {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "passphrase" => Ok(Self::Passphrase),
            "dpapi" => Ok(Self::Dpapi),
            other => bail!("unsupported target key provider `{other}`; use passphrase or dpapi"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupSummary {
    pub schema_version: u32,
    pub created_at: Timestamp,
    pub entry_count: usize,
    pub archive_bytes: usize,
    pub archive_sha256: String,
    pub plaintext_temp_files_written: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupVerification {
    pub valid: bool,
    pub schema_version: u32,
    pub created_at: Timestamp,
    pub source_key_kind: String,
    pub entry_count: usize,
    pub total_entry_bytes: u64,
    pub archive_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupRestoreReport {
    pub target_dir: String,
    pub key_provider: String,
    pub entry_count: usize,
    pub observations: usize,
    pub snapshots: usize,
    pub visual_evidence: usize,
    pub gaps: usize,
    pub archive_sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct BackupArchivePayload {
    schema_version: u32,
    created_at: Timestamp,
    source_key_kind: String,
    master_key_b64: String,
    entries: Vec<BackupFileEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct BackupFileEntry {
    rel_path: String,
    size: u64,
    sha256: String,
    bytes_base64: String,
}

#[cfg(test)]
pub(crate) enum RestoreFaultPoint {
    AfterStageVerify,
    BeforeFinalRename,
}

impl AppRuntime {
    /// Creates an AEAD-encrypted `TDB1` backup archive strictly in memory.
    /// Never writes plaintext or temporary files to disk.
    pub fn create_backup_bytes(
        &self,
        passphrase: &str,
        fast_kdf: bool,
    ) -> Result<(Vec<u8>, BackupSummary)> {
        if passphrase.len() < 8 {
            bail!("backup passphrase must contain at least 8 characters");
        }
        let master_key = self
            .key_provider()
            .current_key()
            .context("master key is locked")?;
        let key_secret = master_key.to_secret_bytes();
        let db_bytes = self
            .store()
            .snapshot_encrypted_bytes()
            .context("failed to snapshot encrypted SQLite store")?;
        let mut entries = Vec::new();
        entries.push(make_entry("context.sqlite3".to_owned(), db_bytes));

        let audit_path = self.config().audit_path();
        if audit_path.is_file()
            && !fs::symlink_metadata(&audit_path)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(true)
        {
            let bytes = fs::read(&audit_path).context("failed to read audit.jsonl")?;
            entries.push(make_entry("audit.jsonl".to_owned(), bytes));
        }

        let data_dir = self.config().data_dir.clone();
        for subdir in ALLOWED_SUBDIRS {
            let dir = data_dir.join(subdir);
            if !dir.is_dir() {
                continue;
            }
            let mut files = fs::read_dir(&dir)
                .with_context(|| format!("failed to list {}", dir.display()))?
                .filter_map(Result::ok)
                .collect::<Vec<_>>();
            files.sort_by_key(|entry| entry.file_name());
            for entry in files {
                let file_type = match entry.file_type() {
                    Ok(ft) => ft,
                    Err(_) => continue,
                };
                if file_type.is_symlink() || !file_type.is_file() {
                    continue;
                }
                let file_name = entry.file_name().to_string_lossy().into_owned();
                let rel_path = format!("{subdir}/{file_name}");
                if !validate_backup_rel_path(&rel_path) {
                    continue;
                }
                if entries.len() >= MAX_BACKUP_FILES {
                    bail!("backup entry count exceeds maximum of {MAX_BACKUP_FILES}");
                }
                let bytes = fs::read(entry.path())
                    .with_context(|| format!("failed to read backup file {rel_path}"))?;
                entries.push(make_entry(rel_path, bytes));
            }
        }

        let created_at = Utc::now();
        let entry_count = entries.len();
        let payload = BackupArchivePayload {
            schema_version: BACKUP_SCHEMA_VERSION,
            created_at,
            source_key_kind: self.key_provider_kind().to_owned(),
            master_key_b64: base64_encode(key_secret.as_slice()),
            entries,
        };
        let payload_bytes = SecretBytes::new(
            serde_json::to_vec(&payload).context("failed to serialize backup payload")?,
        );
        let config = if fast_kdf {
            PassphraseConfig::fast_for_tests()
        } else {
            PassphraseConfig::default()
        };
        let envelope =
            encrypt_with_passphrase(payload_bytes.as_slice(), passphrase, BACKUP_AAD, config)
                .map_err(|error| anyhow!("failed to encrypt backup archive: {error}"))?;
        let mut archive = Vec::with_capacity(BACKUP_MAGIC.len() + envelope.len());
        archive.extend_from_slice(BACKUP_MAGIC);
        archive.extend_from_slice(&envelope);
        let archive_sha256 = sha256_hex(&archive);
        let summary = BackupSummary {
            schema_version: BACKUP_SCHEMA_VERSION,
            created_at,
            entry_count,
            archive_bytes: archive.len(),
            archive_sha256,
            plaintext_temp_files_written: false,
        };
        Ok((archive, summary))
    }
}

fn make_entry(rel_path: String, bytes: Vec<u8>) -> BackupFileEntry {
    let size = bytes.len() as u64;
    let sha256 = sha256_hex(&bytes);
    let bytes_base64 = base64_encode(&bytes);
    BackupFileEntry {
        rel_path,
        size,
        sha256,
        bytes_base64,
    }
}

pub fn write_backup_file(path: &Path, archive_bytes: &[u8], force: bool) -> Result<()> {
    if path.exists() && !force {
        bail!(
            "refusing to overwrite existing file {} without --force",
            path.display()
        );
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let part = parent.join(format!(
        ".thendock-backup-{}-{seq}.tdb.part",
        std::process::id()
    ));
    let write_res = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)?;
        file.write_all(archive_bytes)?;
        file.sync_all()?;
        drop(file);
        if path.exists() && force {
            fs::remove_file(path)?;
        }
        fs::rename(&part, path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&part);
    }
    write_res
}

pub fn validate_backup_rel_path(rel_path: &str) -> bool {
    if rel_path.is_empty()
        || rel_path.len() > 300
        || rel_path.chars().any(char::is_control)
        || rel_path.contains('\\')
        || rel_path.contains("..")
        || rel_path.starts_with('/')
    {
        return false;
    }
    if matches!(rel_path, "context.sqlite3" | "audit.jsonl") {
        return true;
    }
    let mut parts = rel_path.split('/');
    let (Some(dir), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    ALLOWED_SUBDIRS.contains(&dir)
        && !file.is_empty()
        && file != "."
        && file != ".."
        && file.len() <= 255
}

pub fn validate_target_dir(target_dir: &Path) -> Result<()> {
    let raw = target_dir.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || trimmed.starts_with("\\\\")
        || trimmed.starts_with("//")
    {
        bail!("invalid target directory path");
    }
    let bytes = trimmed.as_bytes();
    let is_windows_abs = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if !is_windows_abs && !target_dir.is_absolute() {
        bail!("target directory must be an absolute local path");
    }
    if target_dir
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        bail!("target directory must not contain parent traversal segments (`..`)");
    }
    if target_dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .is_none()
    {
        bail!("target directory must have a valid parent directory");
    }
    Ok(())
}

struct VerifiedArchive {
    verification: BackupVerification,
    master_key: MasterKey,
    decoded_entries: Vec<(String, Vec<u8>, String)>,
}

fn decrypt_and_verify_archive(archive_bytes: &[u8], passphrase: &str) -> Result<VerifiedArchive> {
    if archive_bytes.len() > MAX_CLI_BACKUP_BYTES {
        bail!("backup archive exceeds maximum allowed size");
    }
    if archive_bytes.len() < BACKUP_MAGIC.len() || &archive_bytes[..4] != BACKUP_MAGIC {
        bail!("invalid backup archive magic header");
    }
    let archive_sha256 = sha256_hex(archive_bytes);
    let plaintext = decrypt_with_passphrase(&archive_bytes[4..], passphrase, BACKUP_AAD)
        .map_err(|_| anyhow!("invalid backup passphrase or corrupted archive"))?;
    let payload: BackupArchivePayload = serde_json::from_slice(plaintext.as_slice())
        .context("failed to parse decrypted backup payload")?;
    if payload.schema_version != BACKUP_SCHEMA_VERSION {
        bail!(
            "unsupported backup schema version {}; expected {}",
            payload.schema_version,
            BACKUP_SCHEMA_VERSION
        );
    }
    let key_raw = SecretBytes::new(
        base64_decode(&payload.master_key_b64)
            .map_err(|_| anyhow!("backup master key encoding is invalid"))?,
    );
    let key_array: [u8; MASTER_KEY_LEN] = key_raw
        .as_slice()
        .try_into()
        .map_err(|_| anyhow!("backup master key length is invalid"))?;
    let master_key = MasterKey::from_bytes(key_array);

    if payload.entries.is_empty() || payload.entries.len() > MAX_BACKUP_FILES {
        bail!("backup entry count is out of bounds");
    }
    let mut seen = BTreeSet::new();
    let mut decoded_entries = Vec::with_capacity(payload.entries.len());
    let mut total_bytes = 0_u64;
    let mut has_sqlite = false;
    for entry in payload.entries {
        if !validate_backup_rel_path(&entry.rel_path) {
            bail!("backup contains forbidden path `{}`", entry.rel_path);
        }
        if !seen.insert(entry.rel_path.clone()) {
            bail!("backup contains duplicate path `{}`", entry.rel_path);
        }
        let bytes = base64_decode(&entry.bytes_base64)
            .map_err(|_| anyhow!("invalid base64 payload for `{}`", entry.rel_path))?;
        if bytes.len() as u64 != entry.size {
            bail!("size mismatch for backup entry `{}`", entry.rel_path);
        }
        let actual_sha = sha256_hex(&bytes);
        if actual_sha != entry.sha256 {
            bail!("SHA-256 mismatch for backup entry `{}`", entry.rel_path);
        }
        if entry.rel_path == "context.sqlite3" {
            if bytes.len() < SQLITE_HEADER.len() || &bytes[..SQLITE_HEADER.len()] != SQLITE_HEADER {
                bail!("backup context.sqlite3 does not have a valid SQLite header");
            }
            has_sqlite = true;
        }
        total_bytes = total_bytes.saturating_add(entry.size);
        decoded_entries.push((entry.rel_path, bytes, actual_sha));
    }
    if !has_sqlite {
        bail!("backup archive is missing context.sqlite3");
    }

    let verification = BackupVerification {
        valid: true,
        schema_version: payload.schema_version,
        created_at: payload.created_at,
        source_key_kind: payload.source_key_kind,
        entry_count: decoded_entries.len(),
        total_entry_bytes: total_bytes,
        archive_sha256,
    };
    Ok(VerifiedArchive {
        verification,
        master_key,
        decoded_entries,
    })
}

pub fn verify_backup_bytes(archive_bytes: &[u8], passphrase: &str) -> Result<BackupVerification> {
    Ok(decrypt_and_verify_archive(archive_bytes, passphrase)?.verification)
}

pub fn restore_backup_bytes(
    archive_bytes: &[u8],
    backup_passphrase: &str,
    target_passphrase: &str,
    target_dir: &Path,
    target_key_mode: RestoreKeyMode,
    overwrite_existing: bool,
    fast_kdf: bool,
) -> Result<BackupRestoreReport> {
    restore_backup_bytes_inner(
        archive_bytes,
        backup_passphrase,
        target_passphrase,
        target_dir,
        target_key_mode,
        overwrite_existing,
        fast_kdf,
        #[cfg(test)]
        None,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn restore_backup_bytes_with_hook(
    archive_bytes: &[u8],
    backup_passphrase: &str,
    target_passphrase: &str,
    target_dir: &Path,
    target_key_mode: RestoreKeyMode,
    overwrite_existing: bool,
    fast_kdf: bool,
    fault: RestoreFaultPoint,
) -> Result<BackupRestoreReport> {
    restore_backup_bytes_inner(
        archive_bytes,
        backup_passphrase,
        target_passphrase,
        target_dir,
        target_key_mode,
        overwrite_existing,
        fast_kdf,
        Some(fault),
    )
}

#[allow(clippy::too_many_arguments)]
fn restore_backup_bytes_inner(
    archive_bytes: &[u8],
    backup_passphrase: &str,
    target_passphrase: &str,
    target_dir: &Path,
    target_key_mode: RestoreKeyMode,
    overwrite_existing: bool,
    fast_kdf: bool,
    #[cfg(test)] fault: Option<RestoreFaultPoint>,
) -> Result<BackupRestoreReport> {
    let verified = decrypt_and_verify_archive(archive_bytes, backup_passphrase)?;
    validate_target_dir(target_dir)?;

    let target_exists = target_dir.exists();
    if target_exists {
        if !target_dir.is_dir() {
            bail!("target path exists and is not a directory");
        }
        let non_empty = fs::read_dir(target_dir)?.next().is_some();
        if non_empty && !overwrite_existing {
            bail!(
                "target directory {} is not empty; pass --force to overwrite with rollback safety",
                target_dir.display()
            );
        }
    }

    let parent = target_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow!("target directory must have a parent directory"))?;
    fs::create_dir_all(parent)?;

    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stage_dir = parent.join(format!(".thendock-restore-stage-{pid}-{seq}"));
    let rollback_dir = parent.join(format!(".thendock-restore-rollback-{pid}-{seq}"));
    fs::create_dir_all(&stage_dir)?;

    let stage_result = (|| -> Result<(String, thendock_core::StoreStats)> {
        let keys_dir = stage_dir.join("keys");
        fs::create_dir_all(&keys_dir)?;
        let (key_provider, key_label): (std::sync::Arc<dyn KeyProvider>, String) =
            match target_key_mode {
                RestoreKeyMode::Passphrase => {
                    let config = if fast_kdf {
                        PassphraseConfig::fast_for_tests()
                    } else {
                        PassphraseConfig::default()
                    };
                    let provider = PassphraseKeyProvider::create_from_master_key(
                        &verified.master_key,
                        target_passphrase,
                        config,
                    )
                    .map_err(|error| anyhow!("failed to wrap restored master key: {error}"))?;
                    provider
                        .save_wrapped(&keys_dir.join("master.tdk"))
                        .context("failed to write restored master.tdk")?;
                    provider
                        .unlock(target_passphrase)
                        .context("failed to verify restored master.tdk")?;
                    (
                        std::sync::Arc::new(provider),
                        "passphrase-argon2id".to_owned(),
                    )
                }
                RestoreKeyMode::Dpapi => write_dpapi_key(&keys_dir, &verified.master_key)?,
            };

        for (rel_path, bytes, expected_sha) in &verified.decoded_entries {
            let dest = stage_dir.join(rel_path);
            if let Some(dest_parent) = dest.parent() {
                fs::create_dir_all(dest_parent)?;
            }
            fs::write(&dest, bytes)
                .with_context(|| format!("failed to write staged entry `{rel_path}`"))?;
            let written_sha = sha256_hex(&fs::read(&dest)?);
            if &written_sha != expected_sha {
                bail!("staged integrity mismatch for `{rel_path}`");
            }
        }

        // Pre-commit validation: reopen encrypted SQLite DB with restored key and drop handles cleanly.
        let stats = {
            let store = EncryptedSqliteContextStore::open(
                stage_dir.join("context.sqlite3"),
                key_provider,
                None,
            )
            .context("failed to validate restored encrypted SQLite store")?;
            store.stats()?
        };

        #[cfg(test)]
        if matches!(fault, Some(RestoreFaultPoint::AfterStageVerify)) {
            bail!("injected test fault after stage verification");
        }

        Ok((key_label, stats))
    })();

    let (key_label, stats) = match stage_result {
        Ok(value) => value,
        Err(error) => {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(error);
        }
    };

    let swap_result = (|| -> Result<()> {
        if target_exists {
            let non_empty = fs::read_dir(target_dir)?.next().is_some();
            if non_empty {
                fs::rename(target_dir, &rollback_dir)
                    .context("failed to move existing target aside for rollback")?;
                #[cfg(test)]
                if matches!(fault, Some(RestoreFaultPoint::BeforeFinalRename)) {
                    let _ = fs::rename(&rollback_dir, target_dir);
                    bail!("injected test fault before final rename");
                }
                if let Err(rename_err) = fs::rename(&stage_dir, target_dir) {
                    let _ = fs::rename(&rollback_dir, target_dir);
                    return Err(rename_err).context(
                        "failed to swap restored directory into place; original directory restored",
                    );
                }
                let _ = fs::remove_dir_all(&rollback_dir);
            } else {
                fs::remove_dir(target_dir)?;
                fs::rename(&stage_dir, target_dir)?;
            }
        } else {
            fs::rename(&stage_dir, target_dir)?;
        }
        Ok(())
    })();

    if let Err(error) = swap_result {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(error);
    }

    Ok(BackupRestoreReport {
        target_dir: target_dir.display().to_string(),
        key_provider: key_label,
        entry_count: verified.verification.entry_count,
        observations: stats.observations,
        snapshots: stats.snapshots,
        visual_evidence: stats.visual_evidence,
        gaps: stats.gaps,
        archive_sha256: verified.verification.archive_sha256,
    })
}

#[cfg(windows)]
fn write_dpapi_key(
    keys_dir: &Path,
    master_key: &MasterKey,
) -> Result<(std::sync::Arc<dyn KeyProvider>, String)> {
    use thendock_privacy::{DpapiKeyProtector, KeyProtector, ProtectedKeyProvider};

    let protector: std::sync::Arc<dyn KeyProtector> = std::sync::Arc::new(DpapiKeyProtector::new());
    let provider = ProtectedKeyProvider::from_master_key(protector, master_key)
        .context("failed to protect restored master key with DPAPI")?;
    fs::write(
        keys_dir.join("master.dpapi"),
        provider.protected_key_bytes(),
    )
    .context("failed to write restored master.dpapi")?;
    provider
        .unlock()
        .context("failed to verify restored master.dpapi")?;
    Ok((std::sync::Arc::new(provider), "windows-dpapi".to_owned()))
}

#[cfg(not(windows))]
fn write_dpapi_key(
    _keys_dir: &Path,
    _master_key: &MasterKey,
) -> Result<(std::sync::Arc<dyn KeyProvider>, String)> {
    bail!("Windows DPAPI is unavailable on this platform; use --target-key-provider passphrase")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use chrono::{TimeZone, Utc};
    use tempfile::TempDir;
    use thendock_core::{Capabilities, ContextStore, Observation, SourceKind, SourceRef};

    fn seed_runtime(dir: &Path, id: &str, title: &str) -> AppRuntime {
        let config = AppConfig::isolated(dir).with_passphrase("synthetic-c2-pass", true);
        let runtime = AppRuntime::open(config).expect("open runtime");
        let now = Utc.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap();
        runtime
            .store()
            .insert_observation(&Observation {
                id: id.to_owned(),
                device_id: "dev-syn".to_owned(),
                source: SourceRef::new(SourceKind::Activity, "windows-activity"),
                object_id: format!("obj:{id}"),
                observed_at: now,
                recorded_at: now,
                capabilities: Capabilities::view_only(),
                title: Some(title.to_owned()),
                app: Some("Code".to_owned()),
                project: Some("Alpha".to_owned()),
                uri: None,
                searchable_text: None,
                version: None,
                git: None,
                restore: None,
                payload: serde_json::json!({}),
            })
            .unwrap();
        runtime
    }

    #[test]
    fn fault_injected_restore_rolls_back_existing_dir_without_residue() {
        let temp = TempDir::new().unwrap();
        let src_dir = temp.path().join("src-data");
        let existing_dir = temp.path().join("existing-data");

        let src = seed_runtime(&src_dir, "src-obs-1", "MigratedTitle");
        let (archive, _) = src.create_backup_bytes("backup-pass-123", true).unwrap();
        drop(src);

        let existing = seed_runtime(&existing_dir, "old-obs-1", "OriginalSentinelTitle");
        drop(existing);

        for fault in [
            RestoreFaultPoint::AfterStageVerify,
            RestoreFaultPoint::BeforeFinalRename,
        ] {
            let err = restore_backup_bytes_with_hook(
                &archive,
                "backup-pass-123",
                "backup-pass-123",
                &existing_dir,
                RestoreKeyMode::Passphrase,
                true,
                true,
                fault,
            );
            assert!(err.is_err(), "injected fault must fail restore");

            // No sibling stage/rollback directories left behind.
            let siblings: Vec<String> = fs::read_dir(temp.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                siblings
                    .iter()
                    .all(|name| !name.starts_with(".thendock-restore-")),
                "unexpected leftover staging/rollback dir: {siblings:?}"
            );

            // Original sentinel data must be completely intact.
            let reopened = AppRuntime::open(
                AppConfig::isolated(&existing_dir).with_passphrase("synthetic-c2-pass", true),
            )
            .expect("reopen untouched original");
            let found = reopened
                .store()
                .search(&thendock_core::SearchQuery {
                    text: Some("OriginalSentinelTitle".into()),
                    ..thendock_core::SearchQuery::default()
                })
                .unwrap();
            assert_eq!(found.observations.len(), 1);
            assert_eq!(found.observations[0].observation.id, "old-obs-1");
        }
    }
}
