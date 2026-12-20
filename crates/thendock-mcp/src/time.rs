use std::sync::RwLock;

use thendock_core::{Clock, Timestamp};

use crate::{ServiceError, ServiceResult};

/// Deterministic clock for tests and synthetic CLI runs.
#[derive(Debug)]
pub struct FixedClock {
    now: RwLock<Timestamp>,
}

impl FixedClock {
    pub fn new(now: Timestamp) -> Self {
        Self {
            now: RwLock::new(now),
        }
    }

    pub fn set(&self, now: Timestamp) -> ServiceResult<()> {
        let mut guard = self
            .now
            .write()
            .map_err(|_| ServiceError::Storage("clock lock poisoned".to_owned()))?;
        *guard = now;
        Ok(())
    }
}

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        *self.now.read().expect("fixed clock lock poisoned")
    }
}
