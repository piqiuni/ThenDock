use std::fs::{self, OpenOptions};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thendock_activity::{ActivityError, ActivityResult, RunMarker, RunMarkerStore};
use thendock_core::{AgentGrant, CoreError};
use thendock_mcp::{GrantStore, ServiceError, ServiceResult};
use thendock_privacy::{EncryptedJsonStore, KeyProvider};

const GRANT_DOCUMENT_ID: &str = "grants-v1";
const GRANT_SCHEMA_VERSION: u32 = 1;
const MARKER_DOCUMENT_ID: &str = "activity-marker-v1";

#[derive(Clone, Serialize, Deserialize)]
struct GrantDocument {
    schema_version: u32,
    grants: Vec<AgentGrant>,
}

impl Default for GrantDocument {
    fn default() -> Self {
        Self {
            schema_version: GRANT_SCHEMA_VERSION,
            grants: Vec::new(),
        }
    }
}

pub struct PersistentGrantStore {
    encrypted: EncryptedJsonStore,
    lock_path: PathBuf,
}

impl PersistentGrantStore {
    pub fn new(root: impl Into<PathBuf>, keys: Arc<dyn KeyProvider>) -> Self {
        let encrypted = EncryptedJsonStore::new(root, keys);
        let lock_path = encrypted.root().join(".grants.lock");
        Self {
            encrypted,
            lock_path,
        }
    }

    fn load_document(&self) -> ServiceResult<GrantDocument> {
        let document = match self.encrypted.get::<GrantDocument>(GRANT_DOCUMENT_ID) {
            Ok(document) => document,
            Err(CoreError::NotFound(_)) => return Ok(GrantDocument::default()),
            Err(error) => return Err(ServiceError::from(error)),
        };
        if document.schema_version != GRANT_SCHEMA_VERSION {
            return Err(ServiceError::InvalidInput(format!(
                "unsupported encrypted grant schema version {}",
                document.schema_version
            )));
        }
        Ok(document)
    }

    fn save_document(&self, document: &GrantDocument) -> ServiceResult<()> {
        self.encrypted
            .put(GRANT_DOCUMENT_ID, document)
            .map_err(ServiceError::from)
    }

    fn acquire_lock(&self) -> ServiceResult<GrantLock> {
        let parent = self
            .lock_path
            .parent()
            .ok_or_else(|| ServiceError::Storage("grant lock path has no parent".into()))?;
        fs::create_dir_all(parent)?;
        for _ in 0..200 {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&self.lock_path)
            {
                Ok(_) => return Ok(GrantLock::new(self.lock_path.clone())),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = fs::metadata(&self.lock_path)
                        .and_then(|metadata| metadata.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(30));
                    if stale {
                        let _ = fs::remove_file(&self.lock_path);
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(ServiceError::Unavailable(
            "timed out waiting for the encrypted grant store lock".into(),
        ))
    }
}

struct GrantLock {
    path: PathBuf,
}

impl GrantLock {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for GrantLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl GrantStore for PersistentGrantStore {
    fn get(&self, principal_id: &str) -> ServiceResult<Option<AgentGrant>> {
        let document = self.load_document()?;
        Ok(document
            .grants
            .into_iter()
            .find(|grant| grant.principal_id == principal_id))
    }

    fn list(&self) -> ServiceResult<Vec<AgentGrant>> {
        Ok(self.load_document()?.grants)
    }

    fn put(&self, grant: AgentGrant) -> ServiceResult<()> {
        validate_grant(&grant)?;
        let _lock = self.acquire_lock()?;
        let mut document = self.load_document()?;
        document
            .grants
            .retain(|existing| existing.principal_id != grant.principal_id);
        document.grants.push(grant);
        document
            .grants
            .sort_by(|left, right| left.principal_id.cmp(&right.principal_id));
        self.save_document(&document)
    }

    fn revoke(&self, principal_id: &str) -> ServiceResult<bool> {
        let _lock = self.acquire_lock()?;
        let mut document = self.load_document()?;
        let Some(grant) = document
            .grants
            .iter_mut()
            .find(|grant| grant.principal_id == principal_id)
        else {
            return Ok(false);
        };
        grant.revoked = true;
        self.save_document(&document)?;
        Ok(true)
    }
}

fn validate_grant(grant: &AgentGrant) -> ServiceResult<()> {
    if grant.principal_id.trim().is_empty() {
        return Err(ServiceError::InvalidInput(
            "grant principal_id cannot be empty".into(),
        ));
    }
    if grant
        .principal_id
        .bytes()
        .any(|byte| byte.is_ascii_control())
    {
        return Err(ServiceError::InvalidInput(
            "grant principal_id contains control characters".into(),
        ));
    }
    Ok(())
}

pub struct EncryptedRunMarkerStore {
    encrypted: EncryptedJsonStore,
}

impl EncryptedRunMarkerStore {
    pub fn new(root: impl Into<PathBuf>, keys: Arc<dyn KeyProvider>) -> Self {
        Self {
            encrypted: EncryptedJsonStore::new(root, keys),
        }
    }
}

impl RunMarkerStore for EncryptedRunMarkerStore {
    fn read_marker(&self) -> ActivityResult<Option<RunMarker>> {
        match self.encrypted.get::<RunMarker>(MARKER_DOCUMENT_ID) {
            Ok(marker) => Ok(Some(marker)),
            Err(CoreError::NotFound(_)) => Ok(None),
            Err(error) => Err(ActivityError::from(error)),
        }
    }

    fn write_marker(&self, marker: &RunMarker) -> ActivityResult<()> {
        self.encrypted
            .put(MARKER_DOCUMENT_ID, marker)
            .map_err(ActivityError::from)
    }

    fn clear_marker(&self) -> ActivityResult<()> {
        self.encrypted
            .delete(MARKER_DOCUMENT_ID)
            .map_err(ActivityError::from)
    }
}
