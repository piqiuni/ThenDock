//! SQLite implementation of `thendock_core::ContextStore`.

mod context;
mod delete;
mod records;
mod schema;
mod search;
mod textmatch;
mod util;

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration as StdDuration;

use rusqlite::Connection;
use thendock_core::{
    ContextQuery, ContextResult, CoreError, CoreResult, DeleteFilter, DeleteReport, Gap,
    ImportReport, Observation, SearchQuery, SearchResult, StoreStats, SyntheticScene, TimeRange,
    VisualEvidence, WorkspaceSnapshot,
};

use crate::schema::{SCHEMA_SQL, SCHEMA_VERSION, SUPPORTED_SCENE_SCHEMA_VERSION};
use crate::util::{db_error, validate_time_range};

/// Local SQLite-backed context store. A single connection is guarded by a
/// mutex so `ContextStore` methods keep their shared-reference API.
pub struct SqliteContextStore {
    connection: Mutex<Connection>,
}

impl SqliteContextStore {
    /// Opens or creates a database at `path`, creating parent directories.
    pub fn open(path: impl AsRef<Path>) -> CoreResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let connection = Connection::open(path).map_err(db_error)?;
        Self::from_connection(connection)
    }

    /// Opens an ephemeral in-memory store with the same schema as a file store.
    pub fn open_in_memory() -> CoreResult<Self> {
        let connection = Connection::open_in_memory().map_err(db_error)?;
        Self::from_connection(connection)
    }

    fn from_connection(mut connection: Connection) -> CoreResult<Self> {
        connection
            .busy_timeout(StdDuration::from_secs(5))
            .map_err(db_error)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(db_error)?;
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(db_error)?;
        match version {
            0 => {
                let transaction = connection.transaction().map_err(db_error)?;
                transaction.execute_batch(SCHEMA_SQL).map_err(db_error)?;
                transaction
                    .pragma_update(None, "user_version", SCHEMA_VERSION)
                    .map_err(db_error)?;
                transaction.commit().map_err(db_error)?;
            }
            SCHEMA_VERSION => {}
            other => {
                return Err(CoreError::Storage(format!(
                    "unsupported store schema version {other}; expected {SCHEMA_VERSION}"
                )));
            }
        }
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    fn lock_connection(&self) -> CoreResult<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| CoreError::Storage("store connection mutex is poisoned".into()))
    }
}

impl thendock_core::ContextStore for SqliteContextStore {
    fn insert_observation(&self, observation: &Observation) -> CoreResult<bool> {
        records::validate_observation(observation)?;
        let mut connection = self.lock_connection()?;
        let transaction = connection.transaction().map_err(db_error)?;
        let inserted = records::insert_observation_in(&transaction, observation)?;
        transaction.commit().map_err(db_error)?;
        Ok(inserted)
    }

    fn insert_workspace_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool> {
        records::validate_snapshot(snapshot)?;
        let mut connection = self.lock_connection()?;
        let transaction = connection.transaction().map_err(db_error)?;
        let inserted = records::insert_snapshot_in(&transaction, snapshot)?;
        transaction.commit().map_err(db_error)?;
        Ok(inserted)
    }

    fn insert_visual_evidence(&self, evidence: &VisualEvidence) -> CoreResult<bool> {
        records::validate_visual(evidence)?;
        let mut connection = self.lock_connection()?;
        let transaction = connection.transaction().map_err(db_error)?;
        let inserted = records::insert_visual_in(&transaction, evidence)?;
        transaction.commit().map_err(db_error)?;
        Ok(inserted)
    }

    fn insert_gap(&self, gap: &Gap) -> CoreResult<bool> {
        records::validate_gap(gap)?;
        let mut connection = self.lock_connection()?;
        let transaction = connection.transaction().map_err(db_error)?;
        let inserted = records::insert_gap_in(&transaction, gap)?;
        transaction.commit().map_err(db_error)?;
        Ok(inserted)
    }

    fn import_scene(&self, scene: &SyntheticScene) -> CoreResult<ImportReport> {
        if scene.schema_version != SUPPORTED_SCENE_SCHEMA_VERSION {
            return Err(CoreError::InvalidInput(format!(
                "unsupported scene schema_version {}; expected {SUPPORTED_SCENE_SCHEMA_VERSION}",
                scene.schema_version
            )));
        }
        let mut connection = self.lock_connection()?;
        let transaction = connection.transaction().map_err(db_error)?;
        let mut report = ImportReport::default();
        for observation in &scene.observations {
            records::validate_observation(observation)?;
            if records::insert_observation_in(&transaction, observation)? {
                report.observations_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for snapshot in &scene.snapshots {
            records::validate_snapshot(snapshot)?;
            if records::insert_snapshot_in(&transaction, snapshot)? {
                report.snapshots_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for evidence in &scene.visual_evidence {
            records::validate_visual(evidence)?;
            if records::insert_visual_in(&transaction, evidence)? {
                report.visual_evidence_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for gap in &scene.gaps {
            records::validate_gap(gap)?;
            if records::insert_gap_in(&transaction, gap)? {
                report.gaps_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        transaction.commit().map_err(db_error)?;
        Ok(report)
    }

    fn query_context(&self, query: &ContextQuery) -> CoreResult<ContextResult> {
        let connection = self.lock_connection()?;
        context::query_context(&connection, query)
    }

    fn search(&self, query: &SearchQuery) -> CoreResult<SearchResult> {
        let connection = self.lock_connection()?;
        search::search(&connection, query)
    }

    fn list_gaps(&self, range: &TimeRange) -> CoreResult<Vec<Gap>> {
        validate_time_range(Some(range.from), Some(range.to))?;
        let connection = self.lock_connection()?;
        context::query_gaps_overlapping(&connection, Some(range.from), Some(range.to), None, false)
    }

    fn delete(&self, filter: &DeleteFilter) -> CoreResult<DeleteReport> {
        let mut connection = self.lock_connection()?;
        delete::delete(&mut connection, filter)
    }

    fn stats(&self) -> CoreResult<StoreStats> {
        let connection = self.lock_connection()?;
        Ok(StoreStats {
            observations: table_count(&connection, "observations")?,
            snapshots: table_count(&connection, "workspace_snapshots")?,
            visual_evidence: table_count(&connection, "visual_evidence")?,
            gaps: table_count(&connection, "gaps")?,
        })
    }
}

fn table_count(connection: &Connection, table: &str) -> CoreResult<usize> {
    // Only static names from this module are passed here.
    let count: i64 = connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .map_err(db_error)?;
    usize::try_from(count).map_err(|_| CoreError::Storage(format!("invalid row count for {table}")))
}
