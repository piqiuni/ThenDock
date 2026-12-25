use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use thendock_core::Timestamp;

use crate::{ServiceError, ServiceResult};

const PENDING: u8 = 0;
const EXECUTING: u8 = 1;
const CANCELLED: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingKind {
    Restore,
    Delete,
}

#[derive(Debug)]
struct PendingEntry<T> {
    principal_id: String,
    kind: PendingKind,
    created_at: Timestamp,
    value: T,
    state: AtomicU8,
}

/// A thread-safe task registry used to invalidate pending operations when an
/// agent grant is revoked or the application shuts down.
#[derive(Debug)]
pub struct PendingRegistry<T> {
    entries: Arc<Mutex<HashMap<String, Arc<PendingEntry<T>>>>>,
}

impl<T> Clone for PendingRegistry<T> {
    fn clone(&self) -> Self {
        Self {
            entries: Arc::clone(&self.entries),
        }
    }
}

impl<T> Default for PendingRegistry<T> {
    fn default() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

#[derive(Clone)]
pub struct PendingHandle<T> {
    id: String,
    entry: Arc<PendingEntry<T>>,
}

impl<T> PendingHandle<T> {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn principal_id(&self) -> &str {
        &self.entry.principal_id
    }

    pub fn kind(&self) -> PendingKind {
        self.entry.kind
    }

    pub fn created_at(&self) -> Timestamp {
        self.entry.created_at
    }

    pub fn is_cancelled(&self) -> bool {
        self.entry.state.load(Ordering::SeqCst) == CANCELLED
    }

    pub(crate) fn try_claim(&self) -> bool {
        self.entry
            .state
            .compare_exchange(PENDING, EXECUTING, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub(crate) fn cancel(&self) -> bool {
        self.entry
            .state
            .compare_exchange(PENDING, CANCELLED, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn value(&self) -> &T {
        &self.entry.value
    }
}

impl<T> PendingRegistry<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(
        &self,
        id: impl Into<String>,
        principal_id: impl Into<String>,
        kind: PendingKind,
        created_at: Timestamp,
        value: T,
    ) -> ServiceResult<()> {
        let id = id.into();
        if id.trim().is_empty() {
            return Err(ServiceError::InvalidInput(
                "pending operation id cannot be empty".to_owned(),
            ));
        }
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| ServiceError::Storage("pending registry lock poisoned".to_owned()))?;
        if entries.contains_key(&id) {
            return Err(ServiceError::InvalidInput(format!(
                "pending operation `{id}` already exists"
            )));
        }
        entries.insert(
            id.clone(),
            Arc::new(PendingEntry {
                principal_id: principal_id.into(),
                kind,
                created_at,
                value,
                state: AtomicU8::new(PENDING),
            }),
        );
        Ok(())
    }

    pub fn get(&self, id: &str) -> ServiceResult<Option<PendingHandle<T>>> {
        let entries = self
            .entries
            .lock()
            .map_err(|_| ServiceError::Storage("pending registry lock poisoned".to_owned()))?;
        Ok(entries.get(id).map(|entry| PendingHandle {
            id: id.to_owned(),
            entry: Arc::clone(entry),
        }))
    }

    pub fn remove(&self, id: &str) -> ServiceResult<Option<PendingHandle<T>>> {
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| ServiceError::Storage("pending registry lock poisoned".to_owned()))?;
        Ok(entries.remove(id).map(|entry| PendingHandle {
            id: id.to_owned(),
            entry,
        }))
    }

    /// Marks all pending operations for one principal cancelled and returns
    /// how many active operations were affected. Tombstones remain so a later
    /// confirmation observes `Cancelled` instead of treating it as unknown.
    pub fn cancel_for_principal(&self, principal_id: &str) -> ServiceResult<usize> {
        let entries = self
            .entries
            .lock()
            .map_err(|_| ServiceError::Storage("pending registry lock poisoned".to_owned()))?;
        let mut cancelled = 0;
        for entry in entries.values() {
            if entry.principal_id == principal_id
                && entry
                    .state
                    .compare_exchange(PENDING, CANCELLED, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                cancelled += 1;
            }
        }
        Ok(cancelled)
    }

    /// Cancels and clears all pending work during shutdown.
    pub fn cancel_and_clear_all(&self) -> ServiceResult<usize> {
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| ServiceError::Storage("pending registry lock poisoned".to_owned()))?;
        let mut cancelled = 0;
        for entry in entries.values() {
            if entry
                .state
                .compare_exchange(PENDING, CANCELLED, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                cancelled += 1;
            }
        }
        entries.clear();
        Ok(cancelled)
    }

    /// Includes cancellation tombstones retained for clear error reporting.
    pub fn len(&self) -> ServiceResult<usize> {
        let entries = self
            .entries
            .lock()
            .map_err(|_| ServiceError::Storage("pending registry lock poisoned".to_owned()))?;
        Ok(entries.len())
    }

    /// Counts work that is still eligible to execute. Cancelled tombstones are
    /// kept for clear cancellation errors but are not pending work.
    pub fn active_len(&self) -> ServiceResult<usize> {
        let entries = self
            .entries
            .lock()
            .map_err(|_| ServiceError::Storage("pending registry lock poisoned".to_owned()))?;
        Ok(entries
            .values()
            .filter(|entry| entry.state.load(Ordering::SeqCst) == PENDING)
            .count())
    }

    pub fn is_empty(&self) -> ServiceResult<bool> {
        Ok(self.active_len()? == 0)
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::{PendingKind, PendingRegistry};

    #[test]
    fn claim_and_cancel_are_mutually_exclusive() {
        let registry = PendingRegistry::new();
        registry
            .insert("op-1", "agent-a", PendingKind::Restore, Utc::now(), ())
            .unwrap();
        let handle = registry.get("op-1").unwrap().unwrap();
        assert!(handle.try_claim());
        assert_eq!(registry.cancel_for_principal("agent-a").unwrap(), 0);
        assert!(!handle.is_cancelled());

        registry
            .insert("op-2", "agent-a", PendingKind::Restore, Utc::now(), ())
            .unwrap();
        let handle = registry.get("op-2").unwrap().unwrap();
        assert_eq!(registry.cancel_for_principal("agent-a").unwrap(), 1);
        assert!(handle.is_cancelled());
        assert!(!handle.try_claim());
        assert_eq!(registry.active_len().unwrap(), 0);
    }
}
