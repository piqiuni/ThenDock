use std::{collections::BTreeMap, sync::Mutex};

use thendock_core::{BlobStore, CoreError, CoreResult};

use super::fixture::demo_blob_bytes;

#[derive(Default)]
pub struct MemoryBlobStore {
    entries: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryBlobStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn demo() -> Self {
        let store = Self::new();
        let _ = store.put("demo-shot-1", &demo_blob_bytes());
        store
    }
}

impl BlobStore for MemoryBlobStore {
    fn put(&self, id: &str, plaintext: &[u8]) -> CoreResult<()> {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id.to_owned(), plaintext.to_vec());
        Ok(())
    }

    fn get(&self, id: &str) -> CoreResult<Vec<u8>> {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(id.to_owned()))
    }

    fn delete(&self, id: &str) -> CoreResult<()> {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(id);
        Ok(())
    }

    fn exists(&self, id: &str) -> CoreResult<bool> {
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(id))
    }
}
