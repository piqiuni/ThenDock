mod delete;
mod matchutil;
mod query;
mod search;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thendock_core::{
    BlobStore, ContextQuery, ContextResult, ContextStore, CoreError, CoreResult, DeleteFilter,
    DeleteReport, Gap, ImportReport, Observation, SearchQuery, SearchResult, SourceKind,
    StoreStats, SyntheticScene, TimeRange, Timestamp, VisualEvidence, WorkspaceSnapshot,
};
use thendock_mcp::{ContextCatalog, ServiceError, ServiceResult};
use thendock_privacy::{FieldCipher, KeyProvider};

const SCHEMA_VERSION: i64 = 2;
const LEGACY_SCHEMA_VERSION: i64 = 1;
const APPLICATION_ID: i64 = 0x5444_4B31;
const SUPPORTED_SCENE_SCHEMA_VERSION: u32 = 1;
const OBJECT_KEY_LEN: usize = 32;
const KIND_OBSERVATION: &str = "observation";
const KIND_SNAPSHOT: &str = "snapshot";
const KIND_VISUAL_EVIDENCE: &str = "visual_evidence";
const KIND_GAP: &str = "gap";
const KEY_DIGEST_DOMAIN: &[u8] = b"thendock:context:v2:record-key";
const KEY_CHECK_DOMAIN: &[u8] = b"thendock:context:v2:key-check";
const KEY_CHECK_NAME: &str = "key_check";
const RECORD_AAD_DOMAIN: &[u8] = b"thendock:context:v2";

const V2_RECORDS_SCHEMA: &str = r#"CREATE TABLE encrypted_context_records (
    kind TEXT NOT NULL
        CHECK(kind IN ('observation', 'snapshot', 'visual_evidence', 'gap')),
    object_key BLOB NOT NULL CHECK(length(object_key) = 32),
    envelope BLOB NOT NULL,
    PRIMARY KEY(kind, object_key)
) WITHOUT ROWID;"#;

const V2_META_SCHEMA: &str = r#"CREATE TABLE encrypted_context_meta (
    name TEXT PRIMARY KEY NOT NULL,
    value BLOB NOT NULL
) WITHOUT ROWID;"#;

const V2_KIND_INDEX_SCHEMA: &str =
    "CREATE INDEX encrypted_context_records_kind_idx ON encrypted_context_records(kind);";
const OCR_INDEX_SCHEMA: &str = r#"CREATE TABLE IF NOT EXISTS encrypted_ocr_index (
    object_key BLOB PRIMARY KEY NOT NULL CHECK(length(object_key) = 32),
    envelope BLOB NOT NULL
) WITHOUT ROWID;"#;
const OCR_INDEX_AAD_DOMAIN: &[u8] = b"thendock:ocr-index:v1:";
const SEARCH_INDEX_SCHEMA: &str = r#"CREATE TABLE IF NOT EXISTS encrypted_search_index (
    kind TEXT NOT NULL
        CHECK(kind IN ('observation', 'visual_evidence')),
    object_key BLOB NOT NULL CHECK(length(object_key) = 32),
    envelope BLOB NOT NULL,
    PRIMARY KEY(kind, object_key)
) WITHOUT ROWID;"#;
const SEARCH_INDEX_AAD_DOMAIN: &[u8] = b"thendock:search-index:v1:";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct OcrIndexRecord {
    pub(super) evidence_id: String,
    pub(super) content_hash: String,
    pub(super) original_ocr_text: Option<String>,
    pub(super) derived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct SearchIndexRecord {
    pub(super) kind: String,
    pub(super) id: String,
    pub(super) timestamp: Timestamp,
    pub(super) source_kind: Option<SourceKind>,
    pub(super) app_key: Option<String>,
    pub(super) project_key: Option<String>,
    pub(super) normalized_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchIndexStats {
    pub enabled: bool,
    pub indexed_records: usize,
    pub total_indexable_records: usize,
    pub pending_records: usize,
}

pub struct EncryptedSqliteContextStore {
    path: PathBuf,
    keys: Arc<dyn KeyProvider>,
    blobs: Option<Arc<dyn BlobStore>>,
    indexing_enabled: AtomicBool,
    search_index_dirty: AtomicBool,
    state: Mutex<StoreState>,
}

struct StoreState {
    connection: Connection,
}

impl EncryptedSqliteContextStore {
    pub fn open(
        path: impl AsRef<Path>,
        keys: Arc<dyn KeyProvider>,
        blobs: Option<Arc<dyn BlobStore>>,
    ) -> CoreResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent().filter(|value| !value.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let existing_bytes = std::fs::metadata(&path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        let mut connection = Connection::open(&path).map_err(db_error)?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(db_error)?;
        let cipher = cipher_for(keys.as_ref())?;
        initialize_schema(&mut connection, existing_bytes > 0, &cipher)?;
        verify_integrity(&connection)?;
        Ok(Self {
            path,
            keys,
            blobs,
            indexing_enabled: AtomicBool::new(true),
            search_index_dirty: AtomicBool::new(false),
            state: Mutex::new(StoreState { connection }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn schema_version(&self) -> i64 {
        SCHEMA_VERSION
    }

    /// Reads the raw on-disk encrypted SQLite database bytes while holding the
    /// store mutex so concurrent writes cannot tear the snapshot. Never writes
    /// plaintext or temporary files to disk.
    pub fn snapshot_encrypted_bytes(&self) -> CoreResult<Vec<u8>> {
        let _ = self.cipher()?;
        let _state = self.lock_state()?;
        std::fs::read(&self.path).map_err(CoreError::Io)
    }

    fn lock_state(&self) -> CoreResult<MutexGuard<'_, StoreState>> {
        self.state
            .lock()
            .map_err(|_| CoreError::Storage("encrypted store mutex is poisoned".into()))
    }

    fn cipher(&self) -> CoreResult<FieldCipher> {
        cipher_for(self.keys.as_ref())
    }
}

fn db_error(error: rusqlite::Error) -> CoreError {
    CoreError::Storage(format!("encrypted store error: {error}"))
}

fn initialize_schema(
    connection: &mut Connection,
    existing_bytes: bool,
    cipher: &FieldCipher,
) -> CoreResult<()> {
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(db_error)?;
    let application_id: i64 = connection
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .map_err(db_error)?;
    match version {
        0 => {
            if existing_bytes {
                return Err(CoreError::Storage(
                    "uninitialized or unsupported encrypted store schema version 0".into(),
                ));
            }
            let transaction = connection.transaction().map_err(db_error)?;
            transaction
                .execute_batch(&format!("{V2_RECORDS_SCHEMA}\n{V2_META_SCHEMA}"))
                .map_err(db_error)?;
            transaction
                .execute_batch(V2_KIND_INDEX_SCHEMA)
                .map_err(db_error)?;
            write_key_check(&transaction, cipher)?;
            transaction
                .pragma_update(None, "application_id", APPLICATION_ID)
                .map_err(db_error)?;
            transaction
                .pragma_update(None, "user_version", SCHEMA_VERSION)
                .map_err(db_error)?;
            transaction.commit().map_err(db_error)?;
        }
        LEGACY_SCHEMA_VERSION => {
            if application_id != APPLICATION_ID {
                return Err(CoreError::Storage(format!(
                    "unsupported encrypted store application_id {application_id}"
                )));
            }
            ensure_table_columns(
                connection,
                "encrypted_context_records",
                &["row_id", "kind", "envelope"],
            )?;
            migrate_v1_to_v2(connection, cipher)?;
        }
        SCHEMA_VERSION => {
            if application_id != APPLICATION_ID {
                return Err(CoreError::Storage(format!(
                    "unsupported encrypted store application_id {application_id}"
                )));
            }
        }
        other => {
            return Err(CoreError::Storage(format!(
                "unsupported encrypted store schema version {other}; expected {SCHEMA_VERSION}"
            )));
        }
    }
    let application_id: i64 = connection
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .map_err(db_error)?;
    if application_id != APPLICATION_ID {
        return Err(CoreError::Storage(format!(
            "unsupported encrypted store application_id {application_id}"
        )));
    }
    ensure_table_columns(
        connection,
        "encrypted_context_records",
        &["kind", "object_key", "envelope"],
    )?;
    ensure_table_columns(connection, "encrypted_context_meta", &["name", "value"])?;
    initialize_ocr_index_schema(connection)?;
    initialize_search_index_schema(connection)?;
    verify_key_check(connection, cipher)?;
    Ok(())
}

fn initialize_ocr_index_schema(connection: &Connection) -> CoreResult<()> {
    connection
        .execute_batch(OCR_INDEX_SCHEMA)
        .map_err(db_error)?;
    ensure_table_columns(
        connection,
        "encrypted_ocr_index",
        &["object_key", "envelope"],
    )
}

fn initialize_search_index_schema(connection: &Connection) -> CoreResult<()> {
    connection
        .execute_batch(SEARCH_INDEX_SCHEMA)
        .map_err(db_error)?;
    ensure_table_columns(
        connection,
        "encrypted_search_index",
        &["kind", "object_key", "envelope"],
    )
}

fn ensure_table_columns(connection: &Connection, table: &str, expected: &[&str]) -> CoreResult<()> {
    let exists: bool = connection
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM sqlite_master
                 WHERE type = 'table' AND name = ?1
             )",
            [table],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if !exists {
        return Err(CoreError::Storage(format!(
            "encrypted store schema is missing {table}"
        )));
    }
    let sql = format!("PRAGMA table_info({table})");
    let mut statement = connection.prepare(&sql).map_err(db_error)?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error)?;
    let expected = expected
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>();
    if columns != expected {
        return Err(CoreError::Storage(format!(
            "unsupported encrypted store table layout for {table}"
        )));
    }
    Ok(())
}

fn write_key_check(connection: &Connection, cipher: &FieldCipher) -> CoreResult<()> {
    let check = cipher.keyed_digest(KEY_CHECK_DOMAIN, &[])?;
    connection
        .execute(
            "INSERT INTO encrypted_context_meta (name, value) VALUES (?1, ?2)",
            params![KEY_CHECK_NAME, check.as_slice()],
        )
        .map_err(db_error)?;
    Ok(())
}

fn verify_key_check(connection: &Connection, cipher: &FieldCipher) -> CoreResult<()> {
    let stored: Option<Vec<u8>> = connection
        .query_row(
            "SELECT value FROM encrypted_context_meta WHERE name = ?1",
            [KEY_CHECK_NAME],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    let stored =
        stored.ok_or_else(|| CoreError::Storage("encrypted store key check is missing".into()))?;
    let expected = cipher.keyed_digest(KEY_CHECK_DOMAIN, &[])?;
    if stored.len() != expected.len() || !constant_time_eq(&stored, &expected) {
        return Err(CoreError::PermissionDenied(
            "invalid_key_for_encrypted_store".into(),
        ));
    }
    Ok(())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

fn migrate_v1_to_v2(connection: &mut Connection, cipher: &FieldCipher) -> CoreResult<()> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let v2_records = V2_RECORDS_SCHEMA.replacen(
        "encrypted_context_records",
        "encrypted_context_records_v2",
        1,
    );
    transaction
        .execute_batch(&format!("{v2_records}\n{V2_META_SCHEMA}"))
        .map_err(db_error)?;
    write_key_check(&transaction, cipher)?;
    {
        let mut select = transaction
            .prepare(
                "SELECT row_id, kind, envelope
                 FROM encrypted_context_records
                 ORDER BY row_id ASC",
            )
            .map_err(db_error)?;
        let mut insert = transaction
            .prepare(
                "INSERT INTO encrypted_context_records_v2 (kind, object_key, envelope)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(kind, object_key) DO NOTHING",
            )
            .map_err(db_error)?;
        let mut rows = select.query([]).map_err(db_error)?;
        while let Some(row) = rows.next().map_err(db_error)? {
            let row_id: i64 = row.get(0).map_err(db_error)?;
            let kind: String = row.get(1).map_err(db_error)?;
            let envelope: Vec<u8> = row.get(2).map_err(db_error)?;
            if !is_record_kind(&kind) {
                return Err(CoreError::Storage(format!(
                    "unknown encrypted record kind `{kind}`"
                )));
            }
            let plaintext = cipher
                .decrypt(&envelope, &legacy_record_aad(&kind))
                .map_err(|error| {
                    CoreError::Storage(format!(
                        "cannot decrypt {kind} legacy row {row_id}: {error}"
                    ))
                })?;
            let id = legacy_record_id(&kind, plaintext.as_slice())?;
            let object_key = record_object_key(cipher, &kind, &id)?;
            let envelope = cipher.encrypt(plaintext.as_slice(), &record_aad(&kind, &object_key))?;
            let inserted = insert
                .execute(params![kind, object_key.as_slice(), envelope])
                .map_err(db_error)?;
            if inserted == 0 {
                return Err(CoreError::Storage(format!(
                    "duplicate encrypted {kind} record id"
                )));
            }
        }
    }
    transaction
        .execute_batch(&format!(
            "DROP TABLE encrypted_context_records;
             ALTER TABLE encrypted_context_records_v2 RENAME TO encrypted_context_records;
             {V2_KIND_INDEX_SCHEMA}"
        ))
        .map_err(db_error)?;
    transaction
        .pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(db_error)?;
    transaction.commit().map_err(db_error)
}

fn cipher_for(keys: &dyn KeyProvider) -> CoreResult<FieldCipher> {
    let key = keys.current_key()?;
    Ok(FieldCipher::new(&key))
}

impl EncryptedSqliteContextStore {
    pub fn set_indexing_enabled(&self, enabled: bool) {
        let was_enabled = self.indexing_enabled.swap(enabled, Ordering::AcqRel);
        if enabled && !was_enabled {
            self.search_index_dirty.store(true, Ordering::Release);
        }
    }

    pub fn indexing_enabled(&self) -> bool {
        self.indexing_enabled.load(Ordering::Acquire)
    }

    pub fn search_index_dirty(&self) -> bool {
        self.search_index_dirty.load(Ordering::Acquire)
    }

    pub fn search_index_stats(&self) -> CoreResult<SearchIndexStats> {
        let _ = self.cipher()?;
        let state = self.lock_state()?;
        let total_indexable_records = count_records(&state.connection, KIND_OBSERVATION)?
            .saturating_add(count_records(&state.connection, KIND_VISUAL_EVIDENCE)?);
        let indexed_records =
            count_search_index_records(&state.connection, KIND_OBSERVATION)?.saturating_add(
                count_search_index_records(&state.connection, KIND_VISUAL_EVIDENCE)?,
            );
        Ok(SearchIndexStats {
            enabled: self.indexing_enabled(),
            indexed_records,
            total_indexable_records,
            pending_records: total_indexable_records.saturating_sub(indexed_records),
        })
    }

    /// Incrementally populates missing encrypted search-index entries when
    /// `ResourceModule::Indexing` is active. Returns immediately with `Ok(0)`
    /// when indexing is disabled.
    pub fn sync_search_index(&self, max_batch: usize) -> CoreResult<usize> {
        if !self.indexing_enabled() || max_batch == 0 {
            return Ok(0);
        }
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let transaction = state.connection.unchecked_transaction().map_err(db_error)?;
        let limit = i64::try_from(max_batch).unwrap_or(i64::MAX);
        let pending = {
            let mut statement = transaction
                .prepare(
                    "SELECT r.kind, r.object_key, r.envelope
                     FROM encrypted_context_records r
                     WHERE r.kind IN ('observation', 'visual_evidence')
                       AND NOT EXISTS (
                           SELECT 1 FROM encrypted_search_index i
                           WHERE i.kind = r.kind AND i.object_key = r.object_key
                       )
                     LIMIT ?1",
                )
                .map_err(db_error)?;
            let rows = statement
                .query_map([limit], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                })
                .map_err(db_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(db_error)?
        };
        let mut inserted = 0_usize;
        for (kind, object_key, envelope) in &pending {
            match kind.as_str() {
                KIND_OBSERVATION => {
                    let obs = decrypt_record::<Observation>(&cipher, object_key, envelope)?;
                    put_search_index_record(
                        &transaction,
                        &cipher,
                        &index_record_for_observation(&obs),
                    )?;
                    inserted += 1;
                }
                KIND_VISUAL_EVIDENCE => {
                    let ev = decrypt_record::<VisualEvidence>(&cipher, object_key, envelope)?;
                    put_search_index_record(&transaction, &cipher, &index_record_for_visual(&ev))?;
                    inserted += 1;
                }
                _ => {}
            }
        }
        transaction.commit().map_err(db_error)?;
        if pending.len() < max_batch {
            self.search_index_dirty.store(false, Ordering::Release);
        }
        Ok(inserted)
    }

    pub fn insert_captured_visual_evidence(&self, evidence: &VisualEvidence) -> CoreResult<bool> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let transaction = state.connection.unchecked_transaction().map_err(db_error)?;
        let inserted = insert_record::<VisualEvidence>(&transaction, &cipher, evidence)?;
        if inserted {
            if self.indexing_enabled() {
                put_search_index_record(&transaction, &cipher, &index_record_for_visual(evidence))?;
            } else {
                self.search_index_dirty.store(true, Ordering::Release);
            }
            if evidence.duplicate_of.is_none() {
                put_ocr_index_record(
                    &transaction,
                    &cipher,
                    &OcrIndexRecord {
                        evidence_id: evidence.id.clone(),
                        content_hash: evidence.content_hash.clone(),
                        original_ocr_text: evidence.ocr_text.clone(),
                        derived: false,
                    },
                )?;
            }
        }
        transaction.commit().map_err(db_error)?;
        Ok(inserted)
    }

    pub fn all_visual_evidence(&self) -> CoreResult<Vec<VisualEvidence>> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let mut evidence = Vec::new();
        scan_records::<VisualEvidence, _>(&state.connection, &cipher, |item| {
            evidence.push(item);
            Ok(true)
        })?;
        evidence.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(evidence)
    }

    pub fn ocr_eligible_evidence(&self) -> CoreResult<Vec<VisualEvidence>> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let index = load_ocr_index(&state.connection, &cipher)?;
        let mut evidence = Vec::new();
        scan_records::<VisualEvidence, _>(&state.connection, &cipher, |item| {
            if index
                .get(&item.id)
                .is_some_and(|record| record.content_hash == item.content_hash)
            {
                evidence.push(item);
            }
            Ok(true)
        })?;
        evidence.sort_by(|left, right| {
            right
                .captured_at
                .cmp(&left.captured_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(evidence)
    }

    pub fn ocr_derived_ids(&self) -> CoreResult<Vec<String>> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let index = load_ocr_index(&state.connection, &cipher)?;
        let mut derived = Vec::new();
        scan_records::<VisualEvidence, _>(&state.connection, &cipher, |item| {
            if index
                .get(&item.id)
                .is_some_and(|record| record.derived && record.content_hash == item.content_hash)
            {
                derived.push(item.id);
            }
            Ok(true)
        })?;
        derived.sort();
        Ok(derived)
    }

    pub fn ocr_eligible_evidence_by_id(
        &self,
        evidence_id: &str,
    ) -> CoreResult<Option<VisualEvidence>> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let Some(evidence) = get_record::<VisualEvidence>(&state.connection, &cipher, evidence_id)?
        else {
            return Ok(None);
        };
        let eligible = get_ocr_index_record(&state.connection, &cipher, evidence_id)?
            .is_some_and(|record| record.content_hash == evidence.content_hash);
        Ok(eligible.then_some(evidence))
    }

    pub fn ocr_read_image(&self, evidence_id: &str) -> CoreResult<Vec<u8>> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let evidence = get_record::<VisualEvidence>(&state.connection, &cipher, evidence_id)?
            .ok_or_else(|| CoreError::NotFound(format!("visual evidence `{evidence_id}`")))?;
        let record = get_ocr_index_record(&state.connection, &cipher, evidence_id)?
            .filter(|record| record.content_hash == evidence.content_hash)
            .ok_or_else(|| {
                CoreError::PermissionDenied(
                    "visual evidence is not eligible for local OCR".to_owned(),
                )
            })?;
        let _ = record;
        let blobs = self.blobs.clone().ok_or_else(|| {
            CoreError::Unavailable("encrypted blob store is not configured".into())
        })?;
        drop(state);
        blobs.get(&evidence.blob_id)
    }

    pub fn ocr_write_text(&self, evidence_id: &str, text: &str) -> CoreResult<bool> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let transaction = state.connection.unchecked_transaction().map_err(db_error)?;
        let Some(mut evidence) = get_record::<VisualEvidence>(&transaction, &cipher, evidence_id)?
        else {
            return Ok(false);
        };
        let Some(mut record) = get_ocr_index_record(&transaction, &cipher, evidence_id)? else {
            return Ok(false);
        };
        if record.content_hash != evidence.content_hash {
            return Ok(false);
        }
        if !record.derived {
            record.original_ocr_text = evidence.ocr_text.clone();
        }
        evidence.ocr_text = Some(text.to_owned());
        upsert_record(&transaction, &cipher, &evidence)?;
        if self.indexing_enabled() {
            put_search_index_record(&transaction, &cipher, &index_record_for_visual(&evidence))?;
        } else {
            self.search_index_dirty.store(true, Ordering::Release);
        }
        record.derived = true;
        put_ocr_index_record(&transaction, &cipher, &record)?;
        transaction.commit().map_err(db_error)?;
        Ok(true)
    }

    pub fn ocr_clear_derived_text(&self, evidence_id: &str) -> CoreResult<bool> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let transaction = state.connection.unchecked_transaction().map_err(db_error)?;
        let Some(mut record) = get_ocr_index_record(&transaction, &cipher, evidence_id)? else {
            return Ok(false);
        };
        let cleared = record.derived;
        if let Some(mut evidence) =
            get_record::<VisualEvidence>(&transaction, &cipher, evidence_id)?
        {
            if record.content_hash == evidence.content_hash && record.derived {
                evidence.ocr_text = record.original_ocr_text.clone();
                upsert_record(&transaction, &cipher, &evidence)?;
                if self.indexing_enabled() {
                    put_search_index_record(
                        &transaction,
                        &cipher,
                        &index_record_for_visual(&evidence),
                    )?;
                } else {
                    delete_search_index_record(
                        &transaction,
                        &cipher,
                        KIND_VISUAL_EVIDENCE,
                        evidence_id,
                    )?;
                    self.search_index_dirty.store(true, Ordering::Release);
                }
            }
            record.derived = false;
            put_ocr_index_record(&transaction, &cipher, &record)?;
        } else {
            delete_ocr_index_record(&transaction, &cipher, evidence_id)?;
            delete_search_index_record(&transaction, &cipher, KIND_VISUAL_EVIDENCE, evidence_id)?;
        }
        transaction.commit().map_err(db_error)?;
        Ok(cleared)
    }

    pub fn ocr_clear_all_derived_text(&self) -> CoreResult<usize> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let transaction = state.connection.unchecked_transaction().map_err(db_error)?;
        let index = load_ocr_index(&transaction, &cipher)?;
        let mut cleared = 0;
        for (evidence_id, mut record) in index {
            if !record.derived {
                continue;
            }
            if let Some(mut evidence) =
                get_record::<VisualEvidence>(&transaction, &cipher, &evidence_id)?
            {
                if record.content_hash == evidence.content_hash {
                    evidence.ocr_text = record.original_ocr_text.clone();
                    upsert_record(&transaction, &cipher, &evidence)?;
                    if self.indexing_enabled() {
                        put_search_index_record(
                            &transaction,
                            &cipher,
                            &index_record_for_visual(&evidence),
                        )?;
                    } else {
                        delete_search_index_record(
                            &transaction,
                            &cipher,
                            KIND_VISUAL_EVIDENCE,
                            &evidence_id,
                        )?;
                        self.search_index_dirty.store(true, Ordering::Release);
                    }
                }
                record.derived = false;
                put_ocr_index_record(&transaction, &cipher, &record)?;
            } else {
                delete_ocr_index_record(&transaction, &cipher, &evidence_id)?;
                delete_search_index_record(
                    &transaction,
                    &cipher,
                    KIND_VISUAL_EVIDENCE,
                    &evidence_id,
                )?;
            }
            cleared += 1;
        }
        transaction.commit().map_err(db_error)?;
        Ok(cleared)
    }

    pub fn ocr_matching_eligible_ids(&self, filter: &DeleteFilter) -> CoreResult<Vec<String>> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        delete::matching_eligible_ocr_ids(&state.connection, &cipher, filter)
    }

    #[cfg(test)]
    pub(crate) fn ocr_index_row_count(&self) -> CoreResult<usize> {
        let state = self.lock_state()?;
        let count: i64 = state
            .connection
            .query_row("SELECT COUNT(*) FROM encrypted_ocr_index", [], |row| {
                row.get(0)
            })
            .map_err(db_error)?;
        usize::try_from(count).map_err(|_| CoreError::Storage("invalid OCR index row count".into()))
    }

    #[cfg(test)]
    pub(crate) fn mark_ocr_eligible_for_test(&self, evidence_id: &str) -> CoreResult<()> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let transaction = state.connection.unchecked_transaction().map_err(db_error)?;
        let evidence = get_record::<VisualEvidence>(&transaction, &cipher, evidence_id)?
            .ok_or_else(|| CoreError::NotFound(format!("visual evidence `{evidence_id}`")))?;
        if get_ocr_index_record(&transaction, &cipher, evidence_id)?.is_none() {
            put_ocr_index_record(
                &transaction,
                &cipher,
                &OcrIndexRecord {
                    evidence_id: evidence_id.to_owned(),
                    content_hash: evidence.content_hash,
                    original_ocr_text: evidence.ocr_text,
                    derived: false,
                },
            )?;
        }
        transaction.commit().map_err(db_error)?;
        Ok(())
    }

    pub fn upsert_visual_evidence(&self, evidence: &VisualEvidence) -> CoreResult<()> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let transaction = state.connection.unchecked_transaction().map_err(db_error)?;
        upsert_record(&transaction, &cipher, evidence)?;
        if self.indexing_enabled() {
            put_search_index_record(&transaction, &cipher, &index_record_for_visual(evidence))?;
        } else {
            self.search_index_dirty.store(true, Ordering::Release);
        }
        transaction.commit().map_err(db_error)
    }

    pub fn delete_visual_evidence_by_id(&self, evidence_id: &str) -> CoreResult<bool> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let Some(evidence) = get_record::<VisualEvidence>(&state.connection, &cipher, evidence_id)?
        else {
            return Ok(false);
        };
        let transaction = state.connection.unchecked_transaction().map_err(db_error)?;
        if delete_record::<VisualEvidence>(&transaction, &cipher, evidence_id)? == 0 {
            return Ok(false);
        }
        delete_ocr_index_record(&transaction, &cipher, evidence_id)?;
        delete_search_index_record(&transaction, &cipher, KIND_VISUAL_EVIDENCE, evidence_id)?;
        transaction.commit().map_err(db_error)?;
        delete::cleanup_removed_blobs(
            &state.connection,
            &cipher,
            self.blobs.as_deref(),
            BTreeSet::from([evidence.blob_id]),
        )?;
        Ok(true)
    }

    pub fn upsert_gap(&self, gap: &Gap) -> CoreResult<()> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        upsert_record(&state.connection, &cipher, gap)
    }
}

fn ocr_object_key(cipher: &FieldCipher, evidence_id: &str) -> CoreResult<Vec<u8>> {
    Ok(record_object_key(cipher, "ocr_index", evidence_id)?.to_vec())
}

fn ocr_aad(object_key: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(OCR_INDEX_AAD_DOMAIN.len() + object_key.len());
    aad.extend_from_slice(OCR_INDEX_AAD_DOMAIN);
    aad.extend_from_slice(object_key);
    aad
}

fn get_ocr_index_record(
    connection: &Connection,
    cipher: &FieldCipher,
    evidence_id: &str,
) -> CoreResult<Option<OcrIndexRecord>> {
    let object_key = ocr_object_key(cipher, evidence_id)?;
    let envelope: Option<Vec<u8>> = connection
        .query_row(
            "SELECT envelope FROM encrypted_ocr_index WHERE object_key = ?1",
            [object_key.as_slice()],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    let Some(envelope) = envelope else {
        return Ok(None);
    };
    let record: OcrIndexRecord = cipher.decrypt_json(&envelope, &ocr_aad(&object_key))?;
    if record.evidence_id != evidence_id {
        return Err(CoreError::Storage(
            "OCR index record identity mismatch".into(),
        ));
    }
    Ok(Some(record))
}

fn put_ocr_index_record(
    connection: &Connection,
    cipher: &FieldCipher,
    record: &OcrIndexRecord,
) -> CoreResult<()> {
    let object_key = ocr_object_key(cipher, &record.evidence_id)?;
    let envelope = cipher.encrypt_json(record, &ocr_aad(&object_key))?;
    connection
        .execute(
            "INSERT INTO encrypted_ocr_index (object_key, envelope) VALUES (?1, ?2)
             ON CONFLICT(object_key) DO UPDATE SET envelope = excluded.envelope",
            params![object_key.as_slice(), envelope.as_slice()],
        )
        .map_err(db_error)?;
    Ok(())
}

fn delete_ocr_index_record(
    connection: &Connection,
    cipher: &FieldCipher,
    evidence_id: &str,
) -> CoreResult<usize> {
    let object_key = ocr_object_key(cipher, evidence_id)?;
    connection
        .execute(
            "DELETE FROM encrypted_ocr_index WHERE object_key = ?1",
            [object_key.as_slice()],
        )
        .map_err(db_error)
}

pub(super) fn ocr_index_is_eligible(
    connection: &Connection,
    cipher: &FieldCipher,
    evidence_id: &str,
) -> CoreResult<bool> {
    Ok(get_ocr_index_record(connection, cipher, evidence_id)?.is_some())
}

fn load_ocr_index(
    connection: &Connection,
    cipher: &FieldCipher,
) -> CoreResult<std::collections::BTreeMap<String, OcrIndexRecord>> {
    let mut statement = connection
        .prepare("SELECT object_key, envelope FROM encrypted_ocr_index")
        .map_err(db_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })
        .map_err(db_error)?;
    let mut index = std::collections::BTreeMap::new();
    for row in rows {
        let (object_key, envelope) = row.map_err(db_error)?;
        let record: OcrIndexRecord = cipher.decrypt_json(&envelope, &ocr_aad(&object_key))?;
        let expected = ocr_object_key(cipher, &record.evidence_id)?;
        if expected != object_key {
            return Err(CoreError::Storage("OCR index record key mismatch".into()));
        }
        index.insert(record.evidence_id.clone(), record);
    }
    Ok(index)
}

fn search_index_aad(kind: &str, object_key: &[u8]) -> Vec<u8> {
    let mut aad =
        Vec::with_capacity(SEARCH_INDEX_AAD_DOMAIN.len() + kind.len() + object_key.len() + 1);
    aad.extend_from_slice(SEARCH_INDEX_AAD_DOMAIN);
    aad.extend_from_slice(kind.as_bytes());
    aad.push(0);
    aad.extend_from_slice(object_key);
    aad
}

fn index_record_for_observation(observation: &Observation) -> SearchIndexRecord {
    SearchIndexRecord {
        kind: KIND_OBSERVATION.to_owned(),
        id: observation.id.clone(),
        timestamp: observation.observed_at,
        source_kind: Some(observation.source.kind),
        app_key: observation
            .app
            .as_deref()
            .and_then(matchutil::normalize_filter_key),
        project_key: observation
            .project
            .as_deref()
            .and_then(matchutil::normalize_filter_key),
        normalized_text: matchutil::observation_search_blob(observation),
    }
}

fn index_record_for_visual(evidence: &VisualEvidence) -> SearchIndexRecord {
    SearchIndexRecord {
        kind: KIND_VISUAL_EVIDENCE.to_owned(),
        id: evidence.id.clone(),
        timestamp: evidence.captured_at,
        source_kind: Some(SourceKind::Screen),
        app_key: None,
        project_key: None,
        normalized_text: evidence
            .ocr_text
            .as_deref()
            .map(matchutil::normalize_text)
            .unwrap_or_default(),
    }
}

fn put_search_index_record(
    connection: &Connection,
    cipher: &FieldCipher,
    record: &SearchIndexRecord,
) -> CoreResult<()> {
    let object_key = record_object_key(cipher, &record.kind, &record.id)?;
    let envelope = cipher.encrypt_json(record, &search_index_aad(&record.kind, &object_key))?;
    connection
        .execute(
            "INSERT INTO encrypted_search_index (kind, object_key, envelope)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(kind, object_key) DO UPDATE SET envelope = excluded.envelope",
            params![record.kind, object_key.as_slice(), envelope.as_slice()],
        )
        .map_err(db_error)?;
    Ok(())
}

pub(super) fn delete_search_index_record(
    connection: &Connection,
    cipher: &FieldCipher,
    kind: &str,
    id: &str,
) -> CoreResult<usize> {
    let object_key = record_object_key(cipher, kind, id)?;
    connection
        .execute(
            "DELETE FROM encrypted_search_index WHERE kind = ?1 AND object_key = ?2",
            params![kind, object_key.as_slice()],
        )
        .map_err(db_error)
}

pub(super) fn count_search_index_records(connection: &Connection, kind: &str) -> CoreResult<usize> {
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM encrypted_search_index WHERE kind = ?1",
            [kind],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    usize::try_from(count)
        .map_err(|_| CoreError::Storage(format!("invalid index count for {kind}")))
}

pub(super) fn search_index_covers_kind(connection: &Connection, kind: &str) -> CoreResult<bool> {
    let primary = count_records(connection, kind)?;
    let indexed = count_search_index_records(connection, kind)?;
    Ok(primary > 0 && indexed == primary)
}

pub(super) fn scan_search_index<F>(
    connection: &Connection,
    cipher: &FieldCipher,
    kind: &str,
    mut visit: F,
) -> CoreResult<()>
where
    F: FnMut(SearchIndexRecord) -> CoreResult<bool>,
{
    let mut statement = connection
        .prepare(
            "SELECT object_key, envelope FROM encrypted_search_index
             WHERE kind = ?1",
        )
        .map_err(db_error)?;
    let mut rows = statement.query([kind]).map_err(db_error)?;
    while let Some(row) = rows.next().map_err(db_error)? {
        let object_key: Vec<u8> = row.get(0).map_err(db_error)?;
        let envelope: Vec<u8> = row.get(1).map_err(db_error)?;
        if object_key.len() != OBJECT_KEY_LEN {
            return Err(CoreError::Storage("invalid search index object key".into()));
        }
        let record: SearchIndexRecord =
            cipher.decrypt_json(&envelope, &search_index_aad(kind, &object_key))?;
        let expected = record_object_key(cipher, &record.kind, &record.id)?;
        if record.kind != kind || !constant_time_eq(&expected, &object_key) {
            return Err(CoreError::Storage(
                "search index record identity mismatch".into(),
            ));
        }
        if !visit(record)? {
            break;
        }
    }
    Ok(())
}

fn is_record_kind(kind: &str) -> bool {
    matches!(
        kind,
        KIND_OBSERVATION | KIND_SNAPSHOT | KIND_VISUAL_EVIDENCE | KIND_GAP
    )
}

fn legacy_record_id(kind: &str, bytes: &[u8]) -> CoreResult<String> {
    let decode = |error: serde_json::Error| {
        CoreError::Storage(format!("cannot decode {kind} legacy record: {error}"))
    };
    match kind {
        KIND_OBSERVATION => {
            let value: Observation = serde_json::from_slice(bytes).map_err(decode)?;
            validate_observation(&value)?;
            Ok(value.id)
        }
        KIND_SNAPSHOT => {
            let value: WorkspaceSnapshot = serde_json::from_slice(bytes).map_err(decode)?;
            validate_snapshot(&value)?;
            Ok(value.id)
        }
        KIND_VISUAL_EVIDENCE => {
            let value: VisualEvidence = serde_json::from_slice(bytes).map_err(decode)?;
            validate_visual_evidence(&value)?;
            Ok(value.id)
        }
        KIND_GAP => {
            let value: Gap = serde_json::from_slice(bytes).map_err(decode)?;
            validate_gap(&value)?;
            Ok(value.id)
        }
        other => Err(CoreError::Storage(format!(
            "unknown encrypted record kind `{other}`"
        ))),
    }
}

fn verify_integrity(connection: &Connection) -> CoreResult<()> {
    let result: String = connection
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .map_err(db_error)?;
    if result.eq_ignore_ascii_case("ok") {
        Ok(())
    } else {
        Err(CoreError::Storage(format!(
            "encrypted store integrity check failed: {result}"
        )))
    }
}

fn record_object_key(
    cipher: &FieldCipher,
    kind: &str,
    id: &str,
) -> CoreResult<[u8; OBJECT_KEY_LEN]> {
    let mut input = Vec::with_capacity(4 + kind.len() + id.len());
    input.extend_from_slice(&(kind.len() as u32).to_le_bytes());
    input.extend_from_slice(kind.as_bytes());
    input.extend_from_slice(id.as_bytes());
    cipher.keyed_digest(KEY_DIGEST_DOMAIN, &input)
}

fn record_aad(kind: &str, object_key: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(RECORD_AAD_DOMAIN.len() + kind.len() + object_key.len() + 2);
    aad.extend_from_slice(RECORD_AAD_DOMAIN);
    aad.push(0);
    aad.extend_from_slice(kind.as_bytes());
    aad.push(0);
    aad.extend_from_slice(object_key);
    aad
}

fn legacy_record_aad(kind: &str) -> Vec<u8> {
    format!("thendock:context:v1:{kind}").into_bytes()
}

trait StoredRecord: Serialize + DeserializeOwned + Sized {
    const KIND: &'static str;

    fn id(&self) -> &str;
    fn validate(&self) -> CoreResult<()>;
}

impl StoredRecord for Observation {
    const KIND: &'static str = KIND_OBSERVATION;

    fn id(&self) -> &str {
        &self.id
    }

    fn validate(&self) -> CoreResult<()> {
        validate_observation(self)
    }
}

impl StoredRecord for WorkspaceSnapshot {
    const KIND: &'static str = KIND_SNAPSHOT;

    fn id(&self) -> &str {
        &self.id
    }

    fn validate(&self) -> CoreResult<()> {
        validate_snapshot(self)
    }
}

impl StoredRecord for VisualEvidence {
    const KIND: &'static str = KIND_VISUAL_EVIDENCE;

    fn id(&self) -> &str {
        &self.id
    }

    fn validate(&self) -> CoreResult<()> {
        validate_visual_evidence(self)
    }
}

impl StoredRecord for Gap {
    const KIND: &'static str = KIND_GAP;

    fn id(&self) -> &str {
        &self.id
    }

    fn validate(&self) -> CoreResult<()> {
        validate_gap(self)
    }
}

fn insert_record<R: StoredRecord>(
    connection: &Connection,
    cipher: &FieldCipher,
    value: &R,
) -> CoreResult<bool> {
    value.validate()?;
    let object_key = record_object_key(cipher, R::KIND, value.id())?;
    let exists: bool = connection
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM encrypted_context_records
                 WHERE kind = ?1 AND object_key = ?2
             )",
            params![R::KIND, object_key.as_slice()],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if exists {
        return Ok(false);
    }
    let envelope = cipher.encrypt_json(value, &record_aad(R::KIND, &object_key))?;
    let inserted = connection
        .execute(
            "INSERT INTO encrypted_context_records (kind, object_key, envelope)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(kind, object_key) DO NOTHING",
            params![R::KIND, object_key.as_slice(), envelope],
        )
        .map_err(db_error)?;
    Ok(inserted > 0)
}

fn upsert_record<R: StoredRecord>(
    connection: &Connection,
    cipher: &FieldCipher,
    value: &R,
) -> CoreResult<()> {
    value.validate()?;
    let object_key = record_object_key(cipher, R::KIND, value.id())?;
    let envelope = cipher.encrypt_json(value, &record_aad(R::KIND, &object_key))?;
    connection
        .execute(
            "INSERT INTO encrypted_context_records (kind, object_key, envelope)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(kind, object_key) DO UPDATE SET envelope = excluded.envelope",
            params![R::KIND, object_key.as_slice(), envelope],
        )
        .map_err(db_error)?;
    Ok(())
}

fn delete_record<R: StoredRecord>(
    connection: &Connection,
    cipher: &FieldCipher,
    id: &str,
) -> CoreResult<usize> {
    let object_key = record_object_key(cipher, R::KIND, id)?;
    connection
        .execute(
            "DELETE FROM encrypted_context_records
             WHERE kind = ?1 AND object_key = ?2",
            params![R::KIND, object_key.as_slice()],
        )
        .map_err(db_error)
}

fn get_record<R: StoredRecord>(
    connection: &Connection,
    cipher: &FieldCipher,
    id: &str,
) -> CoreResult<Option<R>> {
    let object_key = record_object_key(cipher, R::KIND, id)?;
    let envelope: Option<Vec<u8>> = connection
        .query_row(
            "SELECT envelope FROM encrypted_context_records
             WHERE kind = ?1 AND object_key = ?2",
            params![R::KIND, object_key.as_slice()],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    envelope
        .map(|envelope| decrypt_record(cipher, &object_key, &envelope))
        .transpose()
}

fn scan_records<R, F>(connection: &Connection, cipher: &FieldCipher, mut visit: F) -> CoreResult<()>
where
    R: StoredRecord,
    F: FnMut(R) -> CoreResult<bool>,
{
    let mut statement = connection
        .prepare(
            "SELECT object_key, envelope FROM encrypted_context_records
             WHERE kind = ?1",
        )
        .map_err(db_error)?;
    let mut rows = statement.query([R::KIND]).map_err(db_error)?;
    while let Some(row) = rows.next().map_err(db_error)? {
        let object_key: Vec<u8> = row.get(0).map_err(db_error)?;
        let envelope: Vec<u8> = row.get(1).map_err(db_error)?;
        let value = decrypt_record::<R>(cipher, &object_key, &envelope)?;
        if !visit(value)? {
            break;
        }
    }
    Ok(())
}

fn decrypt_record<R: StoredRecord>(
    cipher: &FieldCipher,
    object_key: &[u8],
    envelope: &[u8],
) -> CoreResult<R> {
    if object_key.len() != OBJECT_KEY_LEN {
        return Err(CoreError::Storage(
            "invalid encrypted record object key".into(),
        ));
    }
    let plaintext = cipher
        .decrypt(envelope, &record_aad(R::KIND, object_key))
        .map_err(|error| {
            CoreError::Storage(format!("cannot decrypt {} record: {error}", R::KIND))
        })?;
    let value: R = serde_json::from_slice(plaintext.as_slice()).map_err(|error| {
        CoreError::Storage(format!("cannot decode {} record: {error}", R::KIND))
    })?;
    value.validate()?;
    let expected = record_object_key(cipher, R::KIND, value.id())?;
    if !constant_time_eq(&expected, object_key) {
        return Err(CoreError::Storage(format!(
            "encrypted {} record object key mismatch",
            R::KIND
        )));
    }
    Ok(value)
}

fn require_identifier(label: &str, value: &str) -> CoreResult<()> {
    if value.trim().is_empty() {
        Err(CoreError::InvalidInput(format!(
            "{label} must not be empty"
        )))
    } else {
        Ok(())
    }
}

fn validate_observation(observation: &Observation) -> CoreResult<()> {
    require_identifier("observation id", &observation.id)?;
    require_identifier("observation device_id", &observation.device_id)?;
    require_identifier("observation source.adapter", &observation.source.adapter)?;
    require_identifier("observation object_id", &observation.object_id)
}

fn validate_snapshot(snapshot: &WorkspaceSnapshot) -> CoreResult<()> {
    require_identifier("snapshot id", &snapshot.id)?;
    require_identifier("snapshot device_id", &snapshot.device_id)
}

fn validate_visual_evidence(evidence: &VisualEvidence) -> CoreResult<()> {
    require_identifier("visual evidence id", &evidence.id)?;
    require_identifier("visual evidence device_id", &evidence.device_id)?;
    require_identifier("visual evidence display_id", &evidence.display_id)?;
    require_identifier("visual evidence blob_id", &evidence.blob_id)
}

fn validate_gap(gap: &Gap) -> CoreResult<()> {
    require_identifier("gap id", &gap.id)?;
    if gap.start > gap.end {
        return Err(CoreError::InvalidInput(format!(
            "gap {} starts after it ends",
            gap.id
        )));
    }
    Ok(())
}

impl ContextStore for EncryptedSqliteContextStore {
    fn insert_observation(&self, observation: &Observation) -> CoreResult<bool> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let transaction = state.connection.unchecked_transaction().map_err(db_error)?;
        let inserted = insert_record(&transaction, &cipher, observation)?;
        if inserted {
            if self.indexing_enabled() {
                put_search_index_record(
                    &transaction,
                    &cipher,
                    &index_record_for_observation(observation),
                )?;
            } else {
                self.search_index_dirty.store(true, Ordering::Release);
            }
        }
        transaction.commit().map_err(db_error)?;
        Ok(inserted)
    }

    fn insert_workspace_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        insert_record(&state.connection, &cipher, snapshot)
    }

    fn insert_visual_evidence(&self, evidence: &VisualEvidence) -> CoreResult<bool> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        let transaction = state.connection.unchecked_transaction().map_err(db_error)?;
        let inserted = insert_record(&transaction, &cipher, evidence)?;
        if inserted {
            if self.indexing_enabled() {
                put_search_index_record(&transaction, &cipher, &index_record_for_visual(evidence))?;
            } else {
                self.search_index_dirty.store(true, Ordering::Release);
            }
        }
        transaction.commit().map_err(db_error)?;
        Ok(inserted)
    }

    fn insert_gap(&self, gap: &Gap) -> CoreResult<bool> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        insert_record(&state.connection, &cipher, gap)
    }

    fn import_scene(&self, scene: &SyntheticScene) -> CoreResult<ImportReport> {
        let cipher = self.cipher()?;
        if scene.schema_version != SUPPORTED_SCENE_SCHEMA_VERSION {
            return Err(CoreError::InvalidInput(format!(
                "unsupported scene schema_version {}; expected {SUPPORTED_SCENE_SCHEMA_VERSION}",
                scene.schema_version
            )));
        }
        let state = self.lock_state()?;
        let transaction = state.connection.unchecked_transaction().map_err(db_error)?;
        let indexing_enabled = self.indexing_enabled();
        let mut report = ImportReport::default();
        for observation in &scene.observations {
            if insert_record(&transaction, &cipher, observation)? {
                if indexing_enabled {
                    put_search_index_record(
                        &transaction,
                        &cipher,
                        &index_record_for_observation(observation),
                    )?;
                } else {
                    self.search_index_dirty.store(true, Ordering::Release);
                }
                report.observations_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for snapshot in &scene.snapshots {
            if insert_record(&transaction, &cipher, snapshot)? {
                report.snapshots_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for evidence in &scene.visual_evidence {
            if insert_record(&transaction, &cipher, evidence)? {
                if indexing_enabled {
                    put_search_index_record(
                        &transaction,
                        &cipher,
                        &index_record_for_visual(evidence),
                    )?;
                } else {
                    self.search_index_dirty.store(true, Ordering::Release);
                }
                report.visual_evidence_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for gap in &scene.gaps {
            if insert_record(&transaction, &cipher, gap)? {
                report.gaps_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        transaction.commit().map_err(db_error)?;
        Ok(report)
    }

    fn query_context(&self, query: &ContextQuery) -> CoreResult<ContextResult> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        query::query_context(&state.connection, &cipher, query)
    }

    fn search(&self, query: &SearchQuery) -> CoreResult<SearchResult> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        search::search(&state.connection, &cipher, query)
    }

    fn list_gaps(&self, range: &TimeRange) -> CoreResult<Vec<Gap>> {
        let cipher = self.cipher()?;
        let state = self.lock_state()?;
        query::list_gaps(&state.connection, &cipher, range)
    }

    fn delete(&self, filter: &DeleteFilter) -> CoreResult<DeleteReport> {
        let cipher = self.cipher()?;
        let mut state = self.lock_state()?;
        delete::delete(
            &mut state.connection,
            &cipher,
            filter,
            self.blobs.as_deref(),
        )
    }

    fn stats(&self) -> CoreResult<StoreStats> {
        let _ = self.cipher()?;
        let state = self.lock_state()?;
        Ok(StoreStats {
            observations: count_records(&state.connection, KIND_OBSERVATION)?,
            snapshots: count_records(&state.connection, KIND_SNAPSHOT)?,
            visual_evidence: count_records(&state.connection, KIND_VISUAL_EVIDENCE)?,
            gaps: count_records(&state.connection, KIND_GAP)?,
        })
    }
}

fn count_records(connection: &Connection, kind: &str) -> CoreResult<usize> {
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM encrypted_context_records WHERE kind = ?1",
            [kind],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    usize::try_from(count).map_err(|_| CoreError::Storage(format!("invalid row count for {kind}")))
}

impl ContextCatalog for EncryptedSqliteContextStore {
    fn get_observation(&self, id: &str) -> ServiceResult<Option<Observation>> {
        let cipher = self.cipher().map_err(ServiceError::from)?;
        let state = self.lock_state().map_err(ServiceError::from)?;
        get_record(&state.connection, &cipher, id).map_err(ServiceError::from)
    }

    fn get_visual_evidence(&self, id: &str) -> ServiceResult<Option<VisualEvidence>> {
        let cipher = self.cipher().map_err(ServiceError::from)?;
        let state = self.lock_state().map_err(ServiceError::from)?;
        get_record(&state.connection, &cipher, id).map_err(ServiceError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use thendock_core::{Capabilities, SourceRef};
    use thendock_privacy::MasterKey;

    struct TestKey(MasterKey);
    impl KeyProvider for TestKey {
        fn is_unlocked(&self) -> bool {
            true
        }
        fn current_key(&self) -> CoreResult<MasterKey> {
            Ok(self.0.clone())
        }
        fn lock(&self) {}
    }

    #[test]
    fn indexing_toggle_pauses_index_writes_preserves_recall_deletes_safely_and_catches_up() {
        let temp = tempfile::tempdir().expect("temp dir");
        let db_path = temp.path().join("context.db");
        let keys: Arc<dyn KeyProvider> = Arc::new(TestKey(MasterKey::from_bytes([7; 32])));
        let store = EncryptedSqliteContextStore::open(&db_path, keys, None).expect("open store");
        let now = Utc.with_ymd_and_hms(2026, 12, 24, 10, 0, 0).unwrap();

        let obs1 = Observation {
            id: "obs-1".into(),
            device_id: "dev-1".into(),
            source: SourceRef::new(SourceKind::Activity, "win-activity"),
            object_id: "obj-1".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("AlphaSecretToken".into()),
            app: Some("DemoApp".into()),
            project: Some("ProjOne".into()),
            uri: None,
            searchable_text: Some("Synthetic body text".into()),
            version: None,
            git: None,
            restore: None,
            payload: serde_json::json!({}),
        };
        assert!(store.insert_observation(&obs1).unwrap());
        let stats_on = store.search_index_stats().unwrap();
        assert!(stats_on.enabled);
        assert_eq!(stats_on.indexed_records, 1);
        assert_eq!(stats_on.pending_records, 0);

        // Disable indexing: new records skip encrypted_search_index writes.
        store.set_indexing_enabled(false);
        assert!(!store.indexing_enabled());
        let obs2 = Observation {
            id: "obs-2".into(),
            title: Some("BetaPausedToken".into()),
            ..obs1.clone()
        };
        let ev1 = VisualEvidence {
            id: "ev-1".into(),
            device_id: "dev-1".into(),
            display_id: "d1".into(),
            captured_at: now,
            recorded_at: now,
            blob_id: "blob-1".into(),
            content_hash: "hash-1".into(),
            width: 100,
            height: 80,
            mime_type: "image/jpeg".into(),
            duplicate_of: None,
            ocr_text: Some("GammaVisualToken".into()),
            related_observation_ids: Vec::new(),
        };
        assert!(store.insert_observation(&obs2).unwrap());
        assert!(store.insert_visual_evidence(&ev1).unwrap());
        let stats_off = store.search_index_stats().unwrap();
        assert!(!stats_off.enabled);
        assert_eq!(stats_off.indexed_records, 1);
        assert_eq!(stats_off.total_indexable_records, 3);
        assert_eq!(stats_off.pending_records, 2);

        // Fallback search still returns unindexed records with full recall.
        let found = store
            .search(&SearchQuery {
                text: Some("BetaPausedToken".into()),
                ..SearchQuery::default()
            })
            .unwrap();
        assert_eq!(found.observations.len(), 1);
        assert_eq!(found.observations[0].observation.id, "obs-2");

        // Privacy delete while indexing is disabled still purges the existing index entry.
        store
            .delete(&DeleteFilter {
                app: Some("DemoApp".into()),
                from: Some(now - chrono::Duration::seconds(1)),
                to: Some(now + chrono::Duration::seconds(1)),
                ..DeleteFilter::default()
            })
            .unwrap();
        let after_delete = store.search_index_stats().unwrap();
        assert_eq!(after_delete.indexed_records, 0);
        assert_eq!(after_delete.total_indexable_records, 1); // ev-1 has no app link

        // Re-enable indexing and catch up remaining unindexed visual record.
        store.set_indexing_enabled(true);
        assert!(store.search_index_dirty());
        let synced = store.sync_search_index(64).unwrap();
        assert_eq!(synced, 1);
        assert!(!store.search_index_dirty());
        let stats_caught_up = store.search_index_stats().unwrap();
        assert_eq!(stats_caught_up.indexed_records, 1);
        assert_eq!(stats_caught_up.pending_records, 0);

        // Indexed search finds visual OCR record.
        let visual_hit = store
            .search(&SearchQuery {
                text: Some("GammaVisualToken".into()),
                ..SearchQuery::default()
            })
            .unwrap();
        assert_eq!(visual_hit.visual_evidence.len(), 1);
        assert_eq!(visual_hit.visual_evidence[0].evidence.id, "ev-1");

        // Zero plaintext tokens appear in raw SQLite bytes.
        let raw = std::fs::read(&db_path).expect("read sqlite bytes");
        for needle in ["AlphaSecretToken", "BetaPausedToken", "GammaVisualToken"] {
            assert!(
                !raw.windows(needle.len()).any(|w| w == needle.as_bytes()),
                "plaintext `{needle}` leaked in SQLite bytes"
            );
        }
    }
}
