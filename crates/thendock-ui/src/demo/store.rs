use std::sync::{Mutex, MutexGuard};

use thendock_core::{
    ContextQuery, ContextResult, ContextStore, CoreResult, DeleteFilter, DeleteReport, Gap,
    ImportReport, Observation, SearchQuery, SearchResult, StoreStats, SyntheticScene, TimeRange,
    VisualEvidence, WorkspaceSnapshot,
};

use super::{fixture::demo_scene, ops};

#[derive(Default)]
pub(super) struct MemoryData {
    pub(super) observations: Vec<Observation>,
    pub(super) snapshots: Vec<WorkspaceSnapshot>,
    pub(super) visual_evidence: Vec<VisualEvidence>,
    pub(super) gaps: Vec<Gap>,
}

#[derive(Default)]
pub struct MemoryContextStore {
    pub(super) data: Mutex<MemoryData>,
}

impl MemoryContextStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn demo() -> Self {
        Self::from_scene(demo_scene())
    }

    pub fn from_scene(scene: SyntheticScene) -> Self {
        let store = Self::new();
        let _ = store.import_scene(&scene);
        store
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, MemoryData> {
        self.data.lock().unwrap_or_else(|error| error.into_inner())
    }
}

impl ContextStore for MemoryContextStore {
    fn insert_observation(&self, observation: &Observation) -> CoreResult<bool> {
        let mut data = self.lock();
        if data
            .observations
            .iter()
            .any(|item| item.id == observation.id)
        {
            return Ok(false);
        }
        data.observations.push(observation.clone());
        Ok(true)
    }

    fn insert_workspace_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool> {
        let mut data = self.lock();
        if data.snapshots.iter().any(|item| item.id == snapshot.id) {
            return Ok(false);
        }
        data.snapshots.push(snapshot.clone());
        Ok(true)
    }

    fn insert_visual_evidence(&self, evidence: &VisualEvidence) -> CoreResult<bool> {
        let mut data = self.lock();
        if data
            .visual_evidence
            .iter()
            .any(|item| item.id == evidence.id)
        {
            return Ok(false);
        }
        data.visual_evidence.push(evidence.clone());
        Ok(true)
    }

    fn insert_gap(&self, gap: &Gap) -> CoreResult<bool> {
        let mut data = self.lock();
        if data.gaps.iter().any(|item| item.id == gap.id) {
            return Ok(false);
        }
        data.gaps.push(gap.clone());
        Ok(true)
    }

    fn import_scene(&self, scene: &SyntheticScene) -> CoreResult<ImportReport> {
        self.import_scene_inner(scene)
    }

    fn query_context(&self, query: &ContextQuery) -> CoreResult<ContextResult> {
        Ok(ops::context_result(&self.lock(), query))
    }

    fn search(&self, query: &SearchQuery) -> CoreResult<SearchResult> {
        Ok(ops::search_result(&self.lock(), query))
    }

    fn list_gaps(&self, range: &TimeRange) -> CoreResult<Vec<Gap>> {
        Ok(ops::gaps_in_range(&self.lock(), range))
    }

    fn delete(&self, filter: &DeleteFilter) -> CoreResult<DeleteReport> {
        Ok(ops::delete_filtered(&mut self.lock(), filter))
    }

    fn stats(&self) -> CoreResult<StoreStats> {
        let data = self.lock();
        Ok(StoreStats {
            observations: data.observations.len(),
            snapshots: data.snapshots.len(),
            visual_evidence: data.visual_evidence.len(),
            gaps: data.gaps.len(),
        })
    }
}

impl MemoryContextStore {
    fn import_scene_inner(&self, scene: &SyntheticScene) -> CoreResult<ImportReport> {
        let mut report = ImportReport::default();
        for item in &scene.observations {
            if self.insert_observation(item)? {
                report.observations_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for item in &scene.snapshots {
            if self.insert_workspace_snapshot(item)? {
                report.snapshots_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for item in &scene.visual_evidence {
            if self.insert_visual_evidence(item)? {
                report.visual_evidence_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for item in &scene.gaps {
            if self.insert_gap(item)? {
                report.gaps_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        Ok(report)
    }
}
