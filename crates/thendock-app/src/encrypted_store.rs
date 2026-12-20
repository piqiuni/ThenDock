use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{params, Connection};
use thendock_core::{
    BlobStore, ContextQuery, ContextResult, ContextStore, CoreError, CoreResult, DeleteFilter,
    DeleteReport, Gap, ImportReport, Observation, SearchQuery, SearchResult, StoreStats,
    SyntheticScene, TimeRange, VisualEvidence, WorkspaceSnapshot,
};
use thendock_mcp::{ContextCatalog, ServiceError, ServiceResult};
use thendock_privacy::{FieldCipher, KeyProvider};
use thendock_store::{ContextRecords, SqliteContextStore};

const SCHEMA_VERSION: i64 = 1;
const APPLICATION_ID: i64 = 0x5444_4B31;

pub struct EncryptedSqliteContextStore {
    path: PathBuf,
    keys: Arc<dyn KeyProvider>,
    blobs: Option<Arc<dyn BlobStore>>,
    state: Mutex<StoreState>,
}

struct StoreState {
    connection: Connection,
    memory: SqliteContextStore,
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
        initialize_schema(&mut connection, existing_bytes > 0)?;
        verify_integrity(&connection)?;
        let memory = load_memory(&connection, keys.as_ref())?;
        Ok(Self {
            path,
            keys,
            blobs,
            state: Mutex::new(StoreState { connection, memory }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn schema_version(&self) -> i64 {
        SCHEMA_VERSION
    }

    fn lock_state(&self) -> CoreResult<MutexGuard<'_, StoreState>> {
        self.state
            .lock()
            .map_err(|_| CoreError::Storage("encrypted store mutex is poisoned".into()))
    }

    fn mutate<T>(
        &self,
        operation: impl FnOnce(&SqliteContextStore) -> CoreResult<(T, bool)>,
    ) -> CoreResult<T> {
        let mut state = self.lock_state()?;
        let key = self.keys.current_key()?;
        let before = state.memory.export_records()?;
        let candidate = SqliteContextStore::from_records(&before)?;
        let (result, changed) = operation(&candidate)?;
        if changed {
            let after = candidate.export_records()?;
            let cipher = FieldCipher::new(&key);
            persist_records(&mut state.connection, &cipher, &after)?;
            state.memory = candidate;
        }
        Ok(result)
    }

    pub fn all_visual_evidence(&self) -> CoreResult<Vec<VisualEvidence>> {
        let _ = self.keys.current_key()?;
        let state = self.lock_state()?;
        Ok(state.memory.export_records()?.visual_evidence)
    }

    pub fn upsert_visual_evidence(&self, evidence: &VisualEvidence) -> CoreResult<()> {
        let mut state = self.lock_state()?;
        let key = self.keys.current_key()?;
        let mut records = state.memory.export_records()?;
        records
            .visual_evidence
            .retain(|item| item.id != evidence.id);
        records.visual_evidence.push(evidence.clone());
        let candidate = SqliteContextStore::from_records(&records)?;
        let after = candidate.export_records()?;
        persist_records(&mut state.connection, &FieldCipher::new(&key), &after)?;
        state.memory = candidate;
        Ok(())
    }

    pub fn delete_visual_evidence_by_id(&self, evidence_id: &str) -> CoreResult<bool> {
        let mut state = self.lock_state()?;
        let key = self.keys.current_key()?;
        let before = state.memory.export_records()?;
        let mut records = before.clone();
        let original = records.visual_evidence.len();
        records
            .visual_evidence
            .retain(|item| item.id != evidence_id);
        if records.visual_evidence.len() == original {
            return Ok(false);
        }
        let candidate = SqliteContextStore::from_records(&records)?;
        let after = candidate.export_records()?;
        persist_records(&mut state.connection, &FieldCipher::new(&key), &after)?;
        state.memory = candidate;
        self.delete_unreferenced_blobs(&before, &after)?;
        Ok(true)
    }

    pub fn upsert_gap(&self, gap: &Gap) -> CoreResult<()> {
        let mut state = self.lock_state()?;
        let key = self.keys.current_key()?;
        let mut records = state.memory.export_records()?;
        records.gaps.retain(|item| item.id != gap.id);
        records.gaps.push(gap.clone());
        let candidate = SqliteContextStore::from_records(&records)?;
        let after = candidate.export_records()?;
        persist_records(&mut state.connection, &FieldCipher::new(&key), &after)?;
        state.memory = candidate;
        Ok(())
    }

    fn delete_unreferenced_blobs(
        &self,
        before: &ContextRecords,
        after: &ContextRecords,
    ) -> CoreResult<()> {
        let Some(blobs) = self.blobs.as_ref() else {
            return Ok(());
        };
        let remaining = visual_blob_ids(after);
        for blob_id in visual_blob_ids(before) {
            if !remaining.contains(&blob_id) {
                blobs.delete(&blob_id)?;
            }
        }
        Ok(())
    }
}

fn db_error(error: rusqlite::Error) -> CoreError {
    CoreError::Storage(format!("encrypted store error: {error}"))
}

fn initialize_schema(connection: &mut Connection, existing_bytes: bool) -> CoreResult<()> {
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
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
                .execute_batch(
                    "CREATE TABLE encrypted_context_records (
                         row_id INTEGER PRIMARY KEY AUTOINCREMENT,
                         kind TEXT NOT NULL,
                         envelope BLOB NOT NULL
                     );",
                )
                .map_err(db_error)?;
            transaction
                .pragma_update(None, "application_id", APPLICATION_ID)
                .map_err(db_error)?;
            transaction
                .pragma_update(None, "user_version", SCHEMA_VERSION)
                .map_err(db_error)?;
            transaction.commit().map_err(db_error)?;
        }
        SCHEMA_VERSION => {}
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
    let table_exists: bool = connection
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM sqlite_master
                 WHERE type = 'table' AND name = 'encrypted_context_records'
             )",
            [],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if !table_exists {
        return Err(CoreError::Storage(
            "encrypted store schema is missing encrypted_context_records".into(),
        ));
    }
    Ok(())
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

fn record_aad(kind: &str) -> Vec<u8> {
    format!("thendock:context:v1:{kind}").into_bytes()
}

fn load_memory(connection: &Connection, keys: &dyn KeyProvider) -> CoreResult<SqliteContextStore> {
    let key = keys.current_key()?;
    let cipher = FieldCipher::new(&key);
    let mut statement = connection
        .prepare(
            "SELECT row_id, kind, envelope
             FROM encrypted_context_records
             ORDER BY row_id ASC",
        )
        .map_err(db_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Vec<u8>>(2)?,
            ))
        })
        .map_err(db_error)?;
    let mut records = ContextRecords::default();
    for row in rows {
        let (row_id, kind, envelope) = row.map_err(db_error)?;
        let aad = record_aad(&kind);
        let context_error = |error: CoreError| {
            CoreError::Storage(format!("cannot decrypt {kind} row {row_id}: {error}"))
        };
        match kind.as_str() {
            "observation" => records.observations.push(
                cipher
                    .decrypt_json(&envelope, &aad)
                    .map_err(context_error)?,
            ),
            "snapshot" => records.snapshots.push(
                cipher
                    .decrypt_json(&envelope, &aad)
                    .map_err(context_error)?,
            ),
            "visual_evidence" => records.visual_evidence.push(
                cipher
                    .decrypt_json(&envelope, &aad)
                    .map_err(context_error)?,
            ),
            "gap" => records.gaps.push(
                cipher
                    .decrypt_json(&envelope, &aad)
                    .map_err(context_error)?,
            ),
            other => {
                return Err(CoreError::Storage(format!(
                    "unknown encrypted record kind `{other}`"
                )));
            }
        }
    }
    ensure_unique_ids(&records)?;
    SqliteContextStore::from_records(&records)
}

fn ensure_unique_ids(records: &ContextRecords) -> CoreResult<()> {
    fn check<'a>(ids: impl Iterator<Item = &'a str>, kind: &str) -> CoreResult<()> {
        let mut seen = BTreeSet::new();
        if ids.into_iter().any(|id| !seen.insert(id)) {
            return Err(CoreError::Storage(format!(
                "duplicate encrypted {kind} record id"
            )));
        }
        Ok(())
    }
    check(
        records.observations.iter().map(|item| item.id.as_str()),
        "observation",
    )?;
    check(
        records.snapshots.iter().map(|item| item.id.as_str()),
        "snapshot",
    )?;
    check(
        records.visual_evidence.iter().map(|item| item.id.as_str()),
        "visual_evidence",
    )?;
    check(records.gaps.iter().map(|item| item.id.as_str()), "gap")
}

fn persist_records(
    connection: &mut Connection,
    cipher: &FieldCipher,
    records: &ContextRecords,
) -> CoreResult<()> {
    let transaction = connection.transaction().map_err(db_error)?;
    transaction
        .execute("DELETE FROM encrypted_context_records", [])
        .map_err(db_error)?;
    for observation in &records.observations {
        insert_encrypted(&transaction, cipher, "observation", observation)?;
    }
    for snapshot in &records.snapshots {
        insert_encrypted(&transaction, cipher, "snapshot", snapshot)?;
    }
    for evidence in &records.visual_evidence {
        insert_encrypted(&transaction, cipher, "visual_evidence", evidence)?;
    }
    for gap in &records.gaps {
        insert_encrypted(&transaction, cipher, "gap", gap)?;
    }
    transaction.commit().map_err(db_error)
}

fn insert_encrypted<T: serde::Serialize>(
    connection: &Connection,
    cipher: &FieldCipher,
    kind: &str,
    value: &T,
) -> CoreResult<()> {
    let envelope = cipher.encrypt_json(value, &record_aad(kind))?;
    connection
        .execute(
            "INSERT INTO encrypted_context_records (kind, envelope) VALUES (?1, ?2)",
            params![kind, envelope],
        )
        .map_err(db_error)?;
    Ok(())
}

fn visual_blob_ids(records: &ContextRecords) -> BTreeSet<String> {
    records
        .visual_evidence
        .iter()
        .map(|evidence| evidence.blob_id.clone())
        .collect()
}

impl ContextStore for EncryptedSqliteContextStore {
    fn insert_observation(&self, observation: &Observation) -> CoreResult<bool> {
        self.mutate(|candidate| {
            let inserted = candidate.insert_observation(observation)?;
            Ok((inserted, inserted))
        })
    }

    fn insert_workspace_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool> {
        self.mutate(|candidate| {
            let inserted = candidate.insert_workspace_snapshot(snapshot)?;
            Ok((inserted, inserted))
        })
    }

    fn insert_visual_evidence(&self, evidence: &VisualEvidence) -> CoreResult<bool> {
        self.mutate(|candidate| {
            let inserted = candidate.insert_visual_evidence(evidence)?;
            Ok((inserted, inserted))
        })
    }

    fn insert_gap(&self, gap: &Gap) -> CoreResult<bool> {
        self.mutate(|candidate| {
            let inserted = candidate.insert_gap(gap)?;
            Ok((inserted, inserted))
        })
    }

    fn import_scene(&self, scene: &SyntheticScene) -> CoreResult<ImportReport> {
        self.mutate(|candidate| {
            let report = candidate.import_scene(scene)?;
            let changed = report.observations_inserted > 0
                || report.snapshots_inserted > 0
                || report.visual_evidence_inserted > 0
                || report.gaps_inserted > 0;
            Ok((report, changed))
        })
    }

    fn query_context(&self, query: &ContextQuery) -> CoreResult<ContextResult> {
        let _ = self.keys.current_key()?;
        self.lock_state()?.memory.query_context(query)
    }

    fn search(&self, query: &SearchQuery) -> CoreResult<SearchResult> {
        let _ = self.keys.current_key()?;
        self.lock_state()?.memory.search(query)
    }

    fn list_gaps(&self, range: &TimeRange) -> CoreResult<Vec<Gap>> {
        let _ = self.keys.current_key()?;
        self.lock_state()?.memory.list_gaps(range)
    }

    fn delete(&self, filter: &DeleteFilter) -> CoreResult<DeleteReport> {
        let mut state = self.lock_state()?;
        let key = self.keys.current_key()?;
        let before = state.memory.export_records()?;
        let candidate = SqliteContextStore::from_records(&before)?;
        let report = candidate.delete(filter)?;
        let changed = report.observations > 0
            || report.snapshots > 0
            || report.visual_evidence > 0
            || report.gaps > 0;
        if changed {
            let after = candidate.export_records()?;
            persist_records(&mut state.connection, &FieldCipher::new(&key), &after)?;
            state.memory = candidate;
            self.delete_unreferenced_blobs(&before, &after)?;
        }
        Ok(report)
    }

    fn stats(&self) -> CoreResult<StoreStats> {
        let _ = self.keys.current_key()?;
        self.lock_state()?.memory.stats()
    }
}

impl ContextCatalog for EncryptedSqliteContextStore {
    fn get_observation(&self, id: &str) -> ServiceResult<Option<Observation>> {
        let _ = self.keys.current_key().map_err(ServiceError::from)?;
        let state = self.lock_state().map_err(ServiceError::from)?;
        let records = state.memory.export_records().map_err(ServiceError::from)?;
        Ok(records
            .observations
            .into_iter()
            .find(|observation| observation.id == id))
    }

    fn get_visual_evidence(&self, id: &str) -> ServiceResult<Option<VisualEvidence>> {
        let _ = self.keys.current_key().map_err(ServiceError::from)?;
        let state = self.lock_state().map_err(ServiceError::from)?;
        let records = state.memory.export_records().map_err(ServiceError::from)?;
        Ok(records
            .visual_evidence
            .into_iter()
            .find(|evidence| evidence.id == id))
    }
}
