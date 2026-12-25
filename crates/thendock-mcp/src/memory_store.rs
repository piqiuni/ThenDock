use std::collections::BTreeMap;
use std::sync::RwLock;

use thendock_core::{
    ContextQuery, ContextResult, ContextStore, CoreError, CoreResult, DeleteFilter, DeleteReport,
    Gap, ImportReport, Observation, ObservationHit, SearchHit, SearchQuery, SearchResult,
    SnapshotHit, SourceKind, StoreStats, SyntheticScene, TimeRange, VisualEvidence,
    VisualEvidenceHit, VisualSearchHit, WorkspaceSnapshot,
};

use crate::{ContextCatalog, ServiceResult};

/// In-memory reference store used by the standalone CLI, synthetic examples and
/// unit tests. Production integrations can replace it with any `ContextStore`.
#[derive(Debug, Default)]
pub struct MemoryContextStore {
    inner: RwLock<MemoryState>,
}

#[derive(Debug, Default)]
struct MemoryState {
    observations: Vec<Observation>,
    snapshots: Vec<WorkspaceSnapshot>,
    visual_evidence: Vec<VisualEvidence>,
    gaps: Vec<Gap>,
}

impl MemoryContextStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_scene(scene: SyntheticScene) -> Self {
        let store = Self::new();
        let _ = store.import_scene(&scene);
        store
    }

    pub fn from_scene_file(path: impl AsRef<std::path::Path>) -> ServiceResult<Self> {
        let contents = std::fs::read_to_string(path)?;
        let scene: SyntheticScene = serde_json::from_str(&contents)?;
        Ok(Self::from_scene(scene))
    }

    pub fn snapshot_stats(&self) -> CoreResult<StoreStats> {
        self.stats()
    }
}

fn lock_read<T>(lock: &RwLock<T>) -> CoreResult<std::sync::RwLockReadGuard<'_, T>> {
    lock.read()
        .map_err(|_| CoreError::Storage("memory store lock poisoned".to_owned()))
}

fn lock_write<T>(lock: &RwLock<T>) -> CoreResult<std::sync::RwLockWriteGuard<'_, T>> {
    lock.write()
        .map_err(|_| CoreError::Storage("memory store lock poisoned".to_owned()))
}

impl thendock_core::ContextStore for MemoryContextStore {
    fn insert_observation(&self, observation: &Observation) -> CoreResult<bool> {
        let mut state = lock_write(&self.inner)?;
        if state
            .observations
            .iter()
            .any(|existing| existing.id == observation.id)
        {
            return Ok(false);
        }
        state.observations.push(observation.clone());
        Ok(true)
    }

    fn insert_workspace_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool> {
        let mut state = lock_write(&self.inner)?;
        if state
            .snapshots
            .iter()
            .any(|existing| existing.id == snapshot.id)
        {
            return Ok(false);
        }
        state.snapshots.push(snapshot.clone());
        Ok(true)
    }

    fn insert_visual_evidence(&self, evidence: &VisualEvidence) -> CoreResult<bool> {
        let mut state = lock_write(&self.inner)?;
        if state
            .visual_evidence
            .iter()
            .any(|existing| existing.id == evidence.id)
        {
            return Ok(false);
        }
        state.visual_evidence.push(evidence.clone());
        Ok(true)
    }

    fn insert_gap(&self, gap: &Gap) -> CoreResult<bool> {
        let mut state = lock_write(&self.inner)?;
        if state.gaps.iter().any(|existing| existing.id == gap.id) {
            return Ok(false);
        }
        state.gaps.push(gap.clone());
        Ok(true)
    }

    fn import_scene(&self, scene: &SyntheticScene) -> CoreResult<ImportReport> {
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

    fn query_context(&self, query: &ContextQuery) -> CoreResult<ContextResult> {
        let state = lock_read(&self.inner)?;
        let mut observations = Vec::new();
        let mut latest_observations: BTreeMap<SourceKind, &Observation> = BTreeMap::new();
        for observation in state.observations.iter().filter(|observation| {
            observation.observed_at <= query.at
                && query
                    .device_id
                    .as_ref()
                    .map_or(true, |device| &observation.device_id == device)
                && query
                    .source
                    .map_or(true, |source| observation.source.kind == source)
        }) {
            let replace =
                latest_observations
                    .get(&observation.source.kind)
                    .map_or(true, |current| {
                        (observation.observed_at, &observation.id)
                            > (current.observed_at, &current.id)
                    });
            if replace {
                latest_observations.insert(observation.source.kind, observation);
            }
        }
        for observation in latest_observations.values() {
            observations.push(ObservationHit {
                observation: (*observation).clone(),
                delta_seconds: (query.at - observation.observed_at).num_seconds().max(0),
            });
        }
        observations.sort_by(|left, right| {
            left.observation
                .source
                .kind
                .cmp(&right.observation.source.kind)
        });

        let mut snapshots = Vec::new();
        if query
            .source
            .map_or(true, |source| source == SourceKind::Workspace)
        {
            let mut latest_by_device: BTreeMap<&str, &WorkspaceSnapshot> = BTreeMap::new();
            for snapshot in state.snapshots.iter().filter(|snapshot| {
                snapshot.observed_at <= query.at
                    && query
                        .device_id
                        .as_ref()
                        .map_or(true, |device| &snapshot.device_id == device)
            }) {
                let replace =
                    latest_by_device
                        .get(snapshot.device_id.as_str())
                        .map_or(true, |current| {
                            (snapshot.observed_at, &snapshot.id)
                                > (current.observed_at, &current.id)
                        });
                if replace {
                    latest_by_device.insert(snapshot.device_id.as_str(), snapshot);
                }
            }
            for snapshot in latest_by_device.values() {
                snapshots.push(SnapshotHit {
                    snapshot: (*snapshot).clone(),
                    delta_seconds: (query.at - snapshot.observed_at).num_seconds().max(0),
                });
            }
        }

        let mut visual_evidence = Vec::new();
        if query
            .source
            .map_or(true, |source| source == SourceKind::Screen)
        {
            let mut latest_by_display: BTreeMap<(&str, &str), &VisualEvidence> = BTreeMap::new();
            for evidence in state.visual_evidence.iter().filter(|evidence| {
                evidence.captured_at <= query.at
                    && query
                        .device_id
                        .as_ref()
                        .map_or(true, |device| &evidence.device_id == device)
            }) {
                let key = (evidence.device_id.as_str(), evidence.display_id.as_str());
                let replace = latest_by_display.get(&key).map_or(true, |current| {
                    (evidence.captured_at, &evidence.id) > (current.captured_at, &current.id)
                });
                if replace {
                    latest_by_display.insert(key, evidence);
                }
            }
            for evidence in latest_by_display.values() {
                visual_evidence.push(VisualEvidenceHit {
                    evidence: (*evidence).clone(),
                    delta_seconds: (query.at - evidence.captured_at).num_seconds().max(0),
                });
            }
        }

        let gaps = state
            .gaps
            .iter()
            .filter(|gap| {
                gap.start <= query.at
                    && query.at <= gap.end
                    && query
                        .device_id
                        .as_ref()
                        .map_or(true, |device| gap.device_id.as_ref() == Some(device))
            })
            .cloned()
            .collect::<Vec<_>>();

        let mut missing_sources = Vec::new();
        if let Some(source) = query.source {
            let present = observations
                .iter()
                .any(|hit| hit.observation.source.kind == source)
                || (source == SourceKind::Workspace && !snapshots.is_empty())
                || (source == SourceKind::Screen && !visual_evidence.is_empty());
            if !present {
                missing_sources.push(source);
            }
        }

        Ok(ContextResult {
            query_at: query.at,
            observations,
            snapshots,
            visual_evidence,
            gaps,
            missing_sources,
        })
    }

    fn search(&self, query: &SearchQuery) -> CoreResult<SearchResult> {
        let state = lock_read(&self.inner)?;
        let needle = query
            .text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_lowercase);
        let limit = query.limit.unwrap_or(usize::MAX);

        let mut observations = state
            .observations
            .iter()
            .filter(|observation| {
                query
                    .from
                    .map_or(true, |from| observation.observed_at >= from)
                    && query.to.map_or(true, |to| observation.observed_at <= to)
                    && query
                        .source
                        .map_or(true, |source| observation.source.kind == source)
                    && query.app.as_ref().map_or(true, |app| {
                        observation
                            .app
                            .as_deref()
                            .is_some_and(|v| v.eq_ignore_ascii_case(app))
                    })
                    && query.project.as_ref().map_or(true, |project| {
                        observation
                            .project
                            .as_deref()
                            .is_some_and(|value| value.eq_ignore_ascii_case(project))
                    })
            })
            .filter_map(|observation| {
                let matched_fields = matched_fields(observation, needle.as_deref());
                if needle.is_some() && matched_fields.is_empty() {
                    return None;
                }
                let snippet = needle.as_deref().and_then(|needle| {
                    observation
                        .searchable_text
                        .as_deref()
                        .or(observation.title.as_deref())
                        .and_then(|text| excerpt(text, needle))
                });
                Some(SearchHit {
                    observation: observation.clone(),
                    matched_fields,
                    snippet,
                })
            })
            .collect::<Vec<_>>();
        observations.sort_by(|left, right| {
            right
                .observation
                .observed_at
                .cmp(&left.observation.observed_at)
                .then_with(|| left.observation.id.cmp(&right.observation.id))
        });
        observations.truncate(limit);

        let remaining = limit.saturating_sub(observations.len());
        let mut visual_evidence = state
            .visual_evidence
            .iter()
            .filter(|evidence| {
                query.from.map_or(true, |from| evidence.captured_at >= from)
                    && query.to.map_or(true, |to| evidence.captured_at <= to)
                    && (query.source.is_none() || query.source == Some(SourceKind::Screen))
                    && query.app.is_none()
                    && query.project.is_none()
            })
            .filter_map(|evidence| {
                let ocr = evidence.ocr_text.as_deref();
                let matched = match needle.as_deref() {
                    Some(needle) => ocr.is_some_and(|text| text.to_lowercase().contains(needle)),
                    None => true,
                };
                if !matched {
                    return None;
                }
                Some(VisualSearchHit {
                    evidence: evidence.clone(),
                    matched_field: if needle.is_some() {
                        "ocr_text".to_owned()
                    } else {
                        String::new()
                    },
                    snippet: needle
                        .as_deref()
                        .and_then(|needle| ocr.and_then(|text| excerpt(text, needle))),
                })
            })
            .collect::<Vec<_>>();
        visual_evidence.sort_by(|left, right| {
            right
                .evidence
                .captured_at
                .cmp(&left.evidence.captured_at)
                .then_with(|| left.evidence.id.cmp(&right.evidence.id))
        });
        visual_evidence.truncate(remaining);

        Ok(SearchResult {
            query: query.clone(),
            observations,
            visual_evidence,
        })
    }

    fn list_gaps(&self, range: &TimeRange) -> CoreResult<Vec<Gap>> {
        let state = lock_read(&self.inner)?;
        let mut gaps = state
            .gaps
            .iter()
            .filter(|gap| gap.start <= range.to && gap.end >= range.from)
            .cloned()
            .collect::<Vec<_>>();
        gaps.sort_by(|left, right| {
            left.start
                .cmp(&right.start)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(gaps)
    }

    fn delete(&self, filter: &DeleteFilter) -> CoreResult<DeleteReport> {
        let mut state = lock_write(&self.inner)?;
        let mut report = DeleteReport::default();

        let observation_matches = |observation: &Observation| {
            filter
                .from
                .map_or(true, |from| observation.observed_at >= from)
                && filter.to.map_or(true, |to| observation.observed_at <= to)
                && filter.app.as_ref().map_or(true, |app| {
                    observation
                        .app
                        .as_deref()
                        .is_some_and(|value| value.eq_ignore_ascii_case(app))
                })
                && filter.website.as_ref().map_or(true, |website| {
                    let needle = website.to_lowercase();
                    observation
                        .uri
                        .as_deref()
                        .is_some_and(|uri| uri.to_lowercase().contains(&needle))
                        || observation
                            .title
                            .as_deref()
                            .is_some_and(|title| title.to_lowercase().contains(&needle))
                })
                && filter
                    .device_id
                    .as_ref()
                    .map_or(true, |device| &observation.device_id == device)
        };
        let deleted_observation_ids = state
            .observations
            .iter()
            .filter(|observation| observation_matches(observation))
            .map(|observation| observation.id.clone())
            .collect::<std::collections::BTreeSet<_>>();
        let before = state.observations.len();
        state
            .observations
            .retain(|observation| !observation_matches(observation));
        report.observations = before - state.observations.len();

        let snapshot_matches = |snapshot: &WorkspaceSnapshot| {
            filter
                .from
                .map_or(true, |from| snapshot.observed_at >= from)
                && filter.to.map_or(true, |to| snapshot.observed_at <= to)
                && filter
                    .device_id
                    .as_ref()
                    .map_or(true, |device| &snapshot.device_id == device)
                && filter.app.as_ref().map_or(true, |app| {
                    snapshot
                        .windows
                        .iter()
                        .any(|window| window.app.eq_ignore_ascii_case(app))
                })
                && filter.website.as_ref().map_or(true, |website| {
                    let needle = website.to_lowercase();
                    snapshot.windows.iter().any(|window| {
                        window
                            .title
                            .as_deref()
                            .is_some_and(|title| title.to_lowercase().contains(&needle))
                    })
                })
        };
        let before = state.snapshots.len();
        state
            .snapshots
            .retain(|snapshot| !snapshot_matches(snapshot));
        report.snapshots = before - state.snapshots.len();

        let evidence_matches = |evidence: &VisualEvidence| {
            filter
                .from
                .map_or(true, |from| evidence.captured_at >= from)
                && filter.to.map_or(true, |to| evidence.captured_at <= to)
                && filter
                    .device_id
                    .as_ref()
                    .map_or(true, |device| &evidence.device_id == device)
                && (filter.app.is_none() && filter.website.is_none()
                    || evidence
                        .related_observation_ids
                        .iter()
                        .any(|id| deleted_observation_ids.contains(id)))
        };
        let before = state.visual_evidence.len();
        state
            .visual_evidence
            .retain(|evidence| !evidence_matches(evidence));
        report.visual_evidence = before - state.visual_evidence.len();

        let gap_matches = |gap: &Gap| {
            filter.to.map_or(true, |to| gap.start <= to)
                && filter.from.map_or(true, |from| gap.end >= from)
                && filter
                    .device_id
                    .as_ref()
                    .map_or(true, |device| gap.device_id.as_ref() == Some(device))
        };
        let before = state.gaps.len();
        state.gaps.retain(|gap| !gap_matches(gap));
        report.gaps = before - state.gaps.len();

        Ok(report)
    }

    fn stats(&self) -> CoreResult<StoreStats> {
        let state = lock_read(&self.inner)?;
        Ok(StoreStats {
            observations: state.observations.len(),
            snapshots: state.snapshots.len(),
            visual_evidence: state.visual_evidence.len(),
            gaps: state.gaps.len(),
        })
    }
}

impl ContextCatalog for MemoryContextStore {
    fn get_observation(&self, id: &str) -> ServiceResult<Option<Observation>> {
        let state = lock_read(&self.inner)?;
        Ok(state
            .observations
            .iter()
            .find(|observation| observation.id == id)
            .cloned())
    }

    fn get_visual_evidence(&self, id: &str) -> ServiceResult<Option<VisualEvidence>> {
        let state = lock_read(&self.inner)?;
        Ok(state
            .visual_evidence
            .iter()
            .find(|evidence| evidence.id == id)
            .cloned())
    }
}

/// A tiny in-memory blob store for synthetic tests. Production integrations
/// should supply the encrypted `BlobStore` from the privacy/capture crates.
#[derive(Debug, Default)]
pub struct MemoryBlobStore {
    blobs: RwLock<BTreeMap<String, Vec<u8>>>,
}

impl MemoryBlobStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl thendock_core::BlobStore for MemoryBlobStore {
    fn put(&self, id: &str, plaintext: &[u8]) -> CoreResult<()> {
        let mut blobs = lock_write(&self.blobs)?;
        blobs.insert(id.to_owned(), plaintext.to_vec());
        Ok(())
    }

    fn get(&self, id: &str) -> CoreResult<Vec<u8>> {
        let blobs = lock_read(&self.blobs)?;
        blobs
            .get(id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(format!("blob `{id}`")))
    }

    fn delete(&self, id: &str) -> CoreResult<()> {
        let mut blobs = lock_write(&self.blobs)?;
        blobs.remove(id);
        Ok(())
    }

    fn exists(&self, id: &str) -> CoreResult<bool> {
        let blobs = lock_read(&self.blobs)?;
        Ok(blobs.contains_key(id))
    }
}

fn matched_fields(observation: &Observation, needle: Option<&str>) -> Vec<String> {
    let Some(needle) = needle else {
        return Vec::new();
    };
    let candidates = [
        ("title", observation.title.as_deref()),
        ("app", observation.app.as_deref()),
        ("project", observation.project.as_deref()),
        ("uri", observation.uri.as_deref()),
        ("object_id", Some(observation.object_id.as_str())),
        ("searchable_text", observation.searchable_text.as_deref()),
    ];
    candidates
        .into_iter()
        .filter_map(|(field, value)| {
            let text = value?;
            if text.to_lowercase().contains(needle) {
                Some(field.to_owned())
            } else {
                None
            }
        })
        .collect()
}

fn excerpt(text: &str, needle: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let byte_index = lower.find(needle)?;
    let prefix_chars = lower[..byte_index].chars().count();
    let text_chars = text.chars().collect::<Vec<_>>();
    let needle_chars = needle.chars().count().max(1);
    let start = prefix_chars.saturating_sub(60);
    let end = (prefix_chars + needle_chars + 90).min(text_chars.len());
    let mut result = String::new();
    if start > 0 {
        result.push_str("...");
    }
    result.extend(text_chars[start..end].iter());
    if end < text_chars.len() {
        result.push_str("...");
    }
    Some(result)
}
