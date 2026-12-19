use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{ResourceError, ResourceResult};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndexCandidate {
    pub id: String,
    #[serde(default)]
    pub source_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeletionLedger {
    tombstones: BTreeMap<String, DateTime<Utc>>,
}

impl DeletionLedger {
    pub fn record_deletion(
        &mut self,
        id: impl Into<String>,
        deleted_at: DateTime<Utc>,
    ) -> ResourceResult<()> {
        let id = id.into();
        if id.trim().is_empty() {
            return Err(ResourceError::InvalidInput(
                "deletion tombstone id cannot be empty".to_owned(),
            ));
        }
        self.tombstones.entry(id).or_insert(deleted_at);
        Ok(())
    }

    pub fn is_deleted(&self, id: &str) -> bool {
        self.tombstones.contains_key(id)
    }

    pub fn tombstones(&self) -> &BTreeMap<String, DateTime<Utc>> {
        &self.tombstones
    }

    /// Never derive an index row from a deleted source during a rebuild.
    pub fn plan_rebuild<'a, I>(&self, candidates: I) -> RebuildPlan
    where
        I: IntoIterator<Item = &'a IndexCandidate>,
    {
        let mut rebuild_ids = BTreeSet::new();
        let mut skipped_deleted_ids = BTreeSet::new();
        for candidate in candidates {
            let derived_from_deleted = candidate
                .source_ids
                .iter()
                .any(|source_id| self.is_deleted(source_id));
            if self.is_deleted(&candidate.id) || derived_from_deleted {
                skipped_deleted_ids.insert(candidate.id.clone());
            } else {
                rebuild_ids.insert(candidate.id.clone());
            }
        }
        RebuildPlan {
            rebuild_ids: rebuild_ids.into_iter().collect(),
            skipped_deleted_ids: skipped_deleted_ids.into_iter().collect(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RebuildPlan {
    pub rebuild_ids: Vec<String>,
    pub skipped_deleted_ids: Vec<String>,
}
