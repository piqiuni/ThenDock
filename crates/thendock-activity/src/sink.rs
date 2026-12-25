use std::sync::{Arc, Mutex};

use thendock_core::{ContextStore, CoreError, CoreResult, Gap, Observation, WorkspaceSnapshot};

/// Narrow write surface consumed by the activity engine.
pub trait ActivitySink: Send + Sync {
    fn record_observation(&self, observation: &Observation) -> CoreResult<bool>;
    fn record_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool>;
    fn record_gap(&self, gap: &Gap) -> CoreResult<bool>;
}

/// Adapter from the shared `ContextStore` contract to `ActivitySink`.
#[derive(Clone)]
pub struct ContextStoreSink {
    store: Arc<dyn ContextStore>,
}

impl ContextStoreSink {
    pub fn new(store: Arc<dyn ContextStore>) -> Self {
        Self { store }
    }

    pub fn into_arc(self) -> Arc<dyn ActivitySink> {
        Arc::new(self)
    }
}

impl ActivitySink for ContextStoreSink {
    fn record_observation(&self, observation: &Observation) -> CoreResult<bool> {
        self.store.insert_observation(observation)
    }

    fn record_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool> {
        self.store.insert_workspace_snapshot(snapshot)
    }

    fn record_gap(&self, gap: &Gap) -> CoreResult<bool> {
        self.store.insert_gap(gap)
    }
}

impl ActivitySink for Arc<dyn ContextStore> {
    fn record_observation(&self, observation: &Observation) -> CoreResult<bool> {
        self.insert_observation(observation)
    }

    fn record_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool> {
        self.insert_workspace_snapshot(snapshot)
    }

    fn record_gap(&self, gap: &Gap) -> CoreResult<bool> {
        self.insert_gap(gap)
    }
}

/// Deterministic in-memory sink used by tests and synthetic verification.
#[derive(Debug, Default)]
pub struct MemoryActivitySink {
    observations: Mutex<Vec<Observation>>,
    snapshots: Mutex<Vec<WorkspaceSnapshot>>,
    gaps: Mutex<Vec<Gap>>,
}

impl MemoryActivitySink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observations(&self) -> Vec<Observation> {
        self.observations
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn snapshots(&self) -> Vec<WorkspaceSnapshot> {
        self.snapshots
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn gaps(&self) -> Vec<Gap> {
        self.gaps
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

impl ActivitySink for MemoryActivitySink {
    fn record_observation(&self, observation: &Observation) -> CoreResult<bool> {
        let mut records = self
            .observations
            .lock()
            .map_err(|_| CoreError::Storage("observation sink lock poisoned".to_owned()))?;
        if records.iter().any(|item| item.id == observation.id) {
            return Ok(false);
        }
        records.push(observation.clone());
        Ok(true)
    }

    fn record_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool> {
        let mut records = self
            .snapshots
            .lock()
            .map_err(|_| CoreError::Storage("snapshot sink lock poisoned".to_owned()))?;
        if records.iter().any(|item| item.id == snapshot.id) {
            return Ok(false);
        }
        records.push(snapshot.clone());
        Ok(true)
    }

    fn record_gap(&self, gap: &Gap) -> CoreResult<bool> {
        let mut records = self
            .gaps
            .lock()
            .map_err(|_| CoreError::Storage("gap sink lock poisoned".to_owned()))?;
        if records.iter().any(|item| item.id == gap.id) {
            return Ok(false);
        }
        records.push(gap.clone());
        Ok(true)
    }
}
