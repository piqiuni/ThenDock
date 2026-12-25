use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Serialize;
use thendock_core::{BlobStore, CoreError, CoreResult};

use crate::crypto::{FieldCipher, KeyProvider};
use crate::fsutil::{atomic_write, random_id, read_file};

pub struct EncryptedBlobStore {
    root: PathBuf,
    keys: Arc<dyn KeyProvider>,
}

impl EncryptedBlobStore {
    pub fn new(root: impl Into<PathBuf>, keys: Arc<dyn KeyProvider>) -> Self {
        Self {
            root: root.into(),
            keys,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path_for(&self, id: &str) -> CoreResult<PathBuf> {
        validate_id(id, "blob_id")?;
        Ok(self
            .root
            .join(format!("{}.tdf", hex::encode(id.as_bytes()))))
    }

    fn aad(id: &str) -> Vec<u8> {
        format!("thendock:blob:v1:{id}").into_bytes()
    }
}

impl BlobStore for EncryptedBlobStore {
    fn put(&self, id: &str, plaintext: &[u8]) -> CoreResult<()> {
        let path = self.path_for(id)?;
        let key = self.keys.current_key()?;
        let envelope = FieldCipher::new(&key).encrypt(plaintext, &Self::aad(id))?;
        atomic_write(&path, &envelope)
    }

    fn get(&self, id: &str) -> CoreResult<Vec<u8>> {
        let path = self.path_for(id)?;
        let key = self.keys.current_key()?;
        let envelope = fs::read(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                CoreError::NotFound("encrypted_blob_not_found".into())
            } else {
                CoreError::Io(error)
            }
        })?;
        let plaintext = FieldCipher::new(&key).decrypt(&envelope, &Self::aad(id))?;
        Ok(plaintext.as_slice().to_vec())
    }

    fn delete(&self, id: &str) -> CoreResult<()> {
        let path = self.path_for(id)?;
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(CoreError::Io(error)),
        }
    }

    fn exists(&self, id: &str) -> CoreResult<bool> {
        Ok(self.path_for(id)?.is_file())
    }
}

impl EncryptedBlobStore {
    /// Lists top-level encrypted blob identifiers without reading or decrypting
    /// file contents. Invalid names and non-regular entries are ignored.
    pub fn list_ids(&self) -> CoreResult<Vec<String>> {
        self.keys.current_key()?;
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(CoreError::Io(error)),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_file()
                || path.extension().and_then(|value| value.to_str()) != Some("tdf")
            {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            let Ok(bytes) = hex::decode(stem) else {
                continue;
            };
            let Ok(id) = String::from_utf8(bytes) else {
                continue;
            };
            if validate_id(&id, "blob_id").is_ok() {
                ids.push(id);
            }
        }
        ids.sort();
        Ok(ids)
    }
}

pub(crate) fn validate_id(id: &str, field: &str) -> CoreResult<()> {
    let valid = !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(CoreError::InvalidInput(format!("invalid_{field}")))
    }
}

#[derive(Clone)]
pub struct EncryptedTempStore {
    root: PathBuf,
    keys: Arc<dyn KeyProvider>,
}

pub struct TempArtifact {
    store: EncryptedTempStore,
    id: String,
    path: PathBuf,
}

impl EncryptedTempStore {
    pub fn new(root: impl Into<PathBuf>, keys: Arc<dyn KeyProvider>) -> Self {
        Self {
            root: root.into(),
            keys,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn aad(id: &str) -> Vec<u8> {
        format!("thendock:temp:v1:{id}").into_bytes()
    }

    pub fn create_temp(&self, plaintext: &[u8]) -> CoreResult<TempArtifact> {
        let key = self.keys.current_key()?;
        let id = random_id(16)?;
        let path = self.root.join(format!("{id}.tdf"));
        let envelope = FieldCipher::new(&key).encrypt(plaintext, &Self::aad(&id))?;
        atomic_write(&path, &envelope)?;
        Ok(TempArtifact {
            store: self.clone(),
            id,
            path,
        })
    }

    pub fn read(&self, id: &str) -> CoreResult<Vec<u8>> {
        validate_id(id, "temp_id")?;
        let key = self.keys.current_key()?;
        let path = self.root.join(format!("{id}.tdf"));
        let envelope = fs::read(path)?;
        let plaintext = FieldCipher::new(&key).decrypt(&envelope, &Self::aad(id))?;
        Ok(plaintext.as_slice().to_vec())
    }

    pub fn remove(&self, id: &str) -> CoreResult<()> {
        validate_id(id, "temp_id")?;
        let path = self.root.join(format!("{id}.tdf"));
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(CoreError::Io(error)),
        }
    }

    pub fn purge_all(&self) -> CoreResult<usize> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(CoreError::Io(error)),
        };
        let mut removed = 0;
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && entry.path().extension().and_then(|value| value.to_str()) == Some("tdf")
            {
                fs::remove_file(entry.path())?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

impl TempArtifact {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read(&self) -> CoreResult<Vec<u8>> {
        self.store.read(&self.id)
    }
}

impl Drop for TempArtifact {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Encrypted JSON documents for local records and derived indexes.
#[derive(Clone)]
pub struct EncryptedJsonStore {
    root: PathBuf,
    keys: Arc<dyn KeyProvider>,
}

impl EncryptedJsonStore {
    pub fn new(root: impl Into<PathBuf>, keys: Arc<dyn KeyProvider>) -> Self {
        Self {
            root: root.into(),
            keys,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path_for(&self, id: &str) -> CoreResult<PathBuf> {
        validate_id(id, "record_id")?;
        Ok(self
            .root
            .join(format!("{}.tdj", hex::encode(id.as_bytes()))))
    }

    fn aad(id: &str) -> Vec<u8> {
        format!("thendock:json:v1:{id}").into_bytes()
    }

    pub fn put<T: Serialize>(&self, id: &str, value: &T) -> CoreResult<()> {
        let path = self.path_for(id)?;
        let key = self.keys.current_key()?;
        let envelope = FieldCipher::new(&key).encrypt_json(value, &Self::aad(id))?;
        atomic_write(&path, &envelope)
    }

    pub fn get<T: DeserializeOwned>(&self, id: &str) -> CoreResult<T> {
        let path = self.path_for(id)?;
        let key = self.keys.current_key()?;
        let envelope = read_file(&path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                CoreError::NotFound("encrypted_record_not_found".into())
            } else {
                CoreError::Io(error)
            }
        })?;
        FieldCipher::new(&key).decrypt_json(&envelope, &Self::aad(id))
    }

    pub fn delete(&self, id: &str) -> CoreResult<()> {
        let path = self.path_for(id)?;
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(CoreError::Io(error)),
        }
    }

    pub fn exists(&self, id: &str) -> CoreResult<bool> {
        Ok(self.path_for(id)?.is_file())
    }

    pub fn list_ids(&self) -> CoreResult<Vec<String>> {
        self.keys.current_key()?;
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(CoreError::Io(error)),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_file()
                || path.extension().and_then(|value| value.to_str()) != Some("tdj")
            {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            let Ok(bytes) = hex::decode(stem) else {
                continue;
            };
            let Ok(id) = String::from_utf8(bytes) else {
                continue;
            };
            if validate_id(&id, "record_id").is_ok() {
                ids.push(id);
            }
        }
        ids.sort();
        Ok(ids)
    }
}
