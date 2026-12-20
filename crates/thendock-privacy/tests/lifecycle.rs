use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chrono::{Duration, TimeZone, Utc};
use thendock_core::{
    Capabilities, Clock, ContextQuery, ContextResult, ContextStore, CoreError, CoreResult,
    DeleteFilter, DeleteReport, Gap, ImportReport, Observation, RetentionPolicy, SearchQuery,
    SearchResult, SourceKind, SourceRef, StoreStats, SyntheticScene, Timestamp, VisualEvidence,
    WorkspaceSnapshot,
};
use thendock_privacy::{LifecycleService, PendingTasks};

struct FakeClock {
    now: Mutex<Timestamp>,
}

impl FakeClock {
    fn new(now: Timestamp) -> Self {
        Self {
            now: Mutex::new(now),
        }
    }

    fn advance(&self, duration: Duration) {
        *self.now.lock().unwrap() += duration;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        *self.now.lock().unwrap()
    }
}

#[derive(Default)]
struct FakePending {
    filters: Mutex<Vec<DeleteFilter>>,
}

impl FakePending {
    fn enqueue(&self, filter: DeleteFilter) {
        self.filters.lock().unwrap().push(filter);
    }

    fn remaining(&self) -> usize {
        self.filters.lock().unwrap().len()
    }
}

impl PendingTasks for FakePending {
    fn cancel_for_principal(&self, _principal_id: &str) -> usize {
        0
    }

    fn cancel_matching(&self, filter: &DeleteFilter) -> usize {
        let mut filters = self.filters.lock().unwrap();
        let before = filters.len();
        filters.retain(|queued| queued != filter);
        before - filters.len()
    }
}

#[derive(Default)]
struct SyntheticStore {
    observations: Mutex<Vec<Observation>>,
    snapshots: Mutex<Vec<WorkspaceSnapshot>>,
    visual_evidence: Mutex<Vec<VisualEvidence>>,
    gaps: Mutex<Vec<Gap>>,
    derived_index: Mutex<BTreeMap<String, String>>,
}

impl SyntheticStore {
    fn rebuild_index(&self) {
        let mut index = self.derived_index.lock().unwrap();
        index.clear();
        for observation in self.observations.lock().unwrap().iter() {
            index.insert(observation.id.clone(), indexable_text(observation));
        }
    }

    fn restart_from_base(&self) -> Self {
        let restarted = Self {
            observations: Mutex::new(self.observations.lock().unwrap().clone()),
            snapshots: Mutex::new(self.snapshots.lock().unwrap().clone()),
            visual_evidence: Mutex::new(self.visual_evidence.lock().unwrap().clone()),
            gaps: Mutex::new(self.gaps.lock().unwrap().clone()),
            derived_index: Mutex::new(BTreeMap::new()),
        };
        restarted.rebuild_index();
        restarted
    }

    fn derived_contains(&self, secret: &str) -> bool {
        self.derived_index
            .lock()
            .unwrap()
            .values()
            .any(|value| value.contains(secret))
    }

    fn contains_observation(&self, id: &str) -> bool {
        self.observations
            .lock()
            .unwrap()
            .iter()
            .any(|observation| observation.id == id)
    }
}

fn indexable_text(observation: &Observation) -> String {
    [
        observation.title.as_deref(),
        observation.uri.as_deref(),
        observation.searchable_text.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n")
}

impl ContextStore for SyntheticStore {
    fn insert_observation(&self, observation: &Observation) -> CoreResult<bool> {
        let mut observations = self.observations.lock().unwrap();
        if observations.iter().any(|item| item.id == observation.id) {
            return Ok(false);
        }
        self.derived_index
            .lock()
            .unwrap()
            .insert(observation.id.clone(), indexable_text(observation));
        observations.push(observation.clone());
        Ok(true)
    }

    fn insert_workspace_snapshot(&self, snapshot: &WorkspaceSnapshot) -> CoreResult<bool> {
        let mut snapshots = self.snapshots.lock().unwrap();
        if snapshots.iter().any(|item| item.id == snapshot.id) {
            return Ok(false);
        }
        snapshots.push(snapshot.clone());
        Ok(true)
    }

    fn insert_visual_evidence(&self, evidence: &VisualEvidence) -> CoreResult<bool> {
        let mut visual = self.visual_evidence.lock().unwrap();
        if visual.iter().any(|item| item.id == evidence.id) {
            return Ok(false);
        }
        visual.push(evidence.clone());
        Ok(true)
    }

    fn insert_gap(&self, gap: &Gap) -> CoreResult<bool> {
        let mut gaps = self.gaps.lock().unwrap();
        if gaps.iter().any(|item| item.id == gap.id) {
            return Ok(false);
        }
        gaps.push(gap.clone());
        Ok(true)
    }

    fn import_scene(&self, scene: &SyntheticScene) -> CoreResult<ImportReport> {
        let mut report = ImportReport::default();
        for observation in &scene.observations {
            if self.insert_observation(observation)? {
                report.observations_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for snapshot in &scene.snapshots {
            if self.insert_workspace_snapshot(snapshot)? {
                report.snapshots_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for evidence in &scene.visual_evidence {
            if self.insert_visual_evidence(evidence)? {
                report.visual_evidence_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        for gap in &scene.gaps {
            if self.insert_gap(gap)? {
                report.gaps_inserted += 1;
            } else {
                report.duplicates_skipped += 1;
            }
        }
        Ok(report)
    }

    fn query_context(&self, query: &ContextQuery) -> CoreResult<ContextResult> {
        Ok(ContextResult {
            query_at: query.at,
            observations: Vec::new(),
            snapshots: Vec::new(),
            visual_evidence: Vec::new(),
            gaps: Vec::new(),
            missing_sources: Vec::new(),
        })
    }

    fn search(&self, query: &SearchQuery) -> CoreResult<SearchResult> {
        Ok(SearchResult {
            query: query.clone(),
            observations: Vec::new(),
            visual_evidence: Vec::new(),
        })
    }

    fn list_gaps(&self, _range: &thendock_core::TimeRange) -> CoreResult<Vec<Gap>> {
        Ok(Vec::new())
    }

    fn delete(&self, filter: &DeleteFilter) -> CoreResult<DeleteReport> {
        let mut report = DeleteReport::default();
        let mut removed_ids = Vec::new();
        {
            let mut observations = self.observations.lock().unwrap();
            let before = observations.len();
            observations.retain(|observation| {
                let keep = !observation_matches(observation, filter);
                if !keep {
                    removed_ids.push(observation.id.clone());
                }
                keep
            });
            report.observations = before - observations.len();
        }
        let mut index = self.derived_index.lock().unwrap();
        for id in removed_ids {
            if index.remove(&id).is_some() {
                report.derived_items += 1;
            }
        }
        report.snapshots = remove_matching(&mut self.snapshots.lock().unwrap(), filter, |s| {
            timestamp_matches(s.recorded_at, filter) && device_matches(&s.device_id, filter)
        });
        report.visual_evidence =
            remove_matching(&mut self.visual_evidence.lock().unwrap(), filter, |e| {
                timestamp_matches(e.recorded_at, filter) && device_matches(&e.device_id, filter)
            });
        report.gaps = remove_matching(&mut self.gaps.lock().unwrap(), filter, |gap| {
            let in_range = filter.from.map_or(true, |from| gap.end >= from)
                && filter.to.map_or(true, |to| gap.start <= to);
            in_range
                && gap
                    .device_id
                    .as_deref()
                    .map_or(true, |id| device_matches(id, filter))
        });
        Ok(report)
    }

    fn stats(&self) -> CoreResult<StoreStats> {
        Ok(StoreStats {
            observations: self.observations.lock().unwrap().len(),
            snapshots: self.snapshots.lock().unwrap().len(),
            visual_evidence: self.visual_evidence.lock().unwrap().len(),
            gaps: self.gaps.lock().unwrap().len(),
        })
    }
}

fn timestamp_matches(timestamp: Timestamp, filter: &DeleteFilter) -> bool {
    filter.from.map_or(true, |from| timestamp >= from)
        && filter.to.map_or(true, |to| timestamp <= to)
}

fn device_matches(device_id: &str, filter: &DeleteFilter) -> bool {
    filter
        .device_id
        .as_deref()
        .map_or(true, |expected| expected == device_id)
}

fn observation_matches(observation: &Observation, filter: &DeleteFilter) -> bool {
    let app_matches = filter.app.as_deref().map_or(true, |expected| {
        observation
            .app
            .as_deref()
            .is_some_and(|app| app.eq_ignore_ascii_case(expected))
    });
    let website_matches = filter.website.as_deref().map_or(true, |expected| {
        observation.uri.as_deref().is_some_and(|uri| {
            uri.to_lowercase().contains(&expected.to_lowercase())
                || observation
                    .title
                    .as_deref()
                    .is_some_and(|title| title.to_lowercase().contains(&expected.to_lowercase()))
        })
    });
    timestamp_matches(observation.recorded_at, filter)
        && device_matches(&observation.device_id, filter)
        && app_matches
        && website_matches
}

fn remove_matching<T>(
    items: &mut Vec<T>,
    filter: &DeleteFilter,
    matches: impl Fn(&T) -> bool,
) -> usize {
    if filter.app.is_some() || filter.website.is_some() {
        return 0;
    }
    let before = items.len();
    items.retain(|item| !matches(item));
    before - items.len()
}

fn synthetic_observation(
    id: &str,
    app: &str,
    uri: &str,
    at: Timestamp,
    secret: &str,
) -> Observation {
    Observation {
        id: id.into(),
        device_id: "device-synthetic".into(),
        source: SourceRef::new(SourceKind::Browser, "synthetic-browser"),
        object_id: format!("object-{id}"),
        observed_at: at,
        recorded_at: at,
        capabilities: Capabilities::all_supported(),
        title: Some(secret.into()),
        app: Some(app.into()),
        project: None,
        uri: Some(uri.into()),
        searchable_text: Some(secret.into()),
        version: None,
        git: None,
        restore: None,
        payload: serde_json::Value::Null,
    }
}

#[test]
fn retention_defaults_to_thirty_days_and_is_adjustable() {
    let store = Arc::new(SyntheticStore::default());
    let service = LifecycleService::with_system_clock(store, Arc::new(FakePending::default()));
    assert_eq!(
        service.retention_policy().unwrap(),
        RetentionPolicy { days: 30 }
    );
    assert_eq!(service.set_retention_days(14).unwrap().days, 14);
    assert_eq!(service.retention_policy().unwrap().days, 14);
    assert!(matches!(
        service.set_retention_days(0),
        Err(CoreError::InvalidInput(_))
    ));
    assert!(matches!(
        service.set_retention_days(3651),
        Err(CoreError::InvalidInput(_))
    ));
    let configured = LifecycleService::with_system_clock(
        Arc::new(SyntheticStore::default()),
        Arc::new(FakePending::default()),
    )
    .with_retention(RetentionPolicy { days: 7 })
    .unwrap();
    assert_eq!(configured.retention_policy().unwrap().days, 7);
}

#[test]
fn confirmed_deletes_cover_time_app_website_and_clear_derived_data() {
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap();
    let clock = Arc::new(FakeClock::new(now));
    let store = Arc::new(SyntheticStore::default());
    let pending = Arc::new(FakePending::default());
    let service = LifecycleService::new(
        store.clone(),
        pending.clone(),
        Arc::clone(&clock) as Arc<dyn Clock>,
    );
    let app_record = synthetic_observation(
        "obs-app-secret",
        "SyntheticVault",
        "https://docs.example.test/app",
        now - Duration::days(1),
        "APP-SECRET-11",
    );
    let site_record = synthetic_observation(
        "obs-site-secret",
        "browser",
        "https://bank.example.test/account/payment",
        now - Duration::days(2),
        "SITE-SECRET-22",
    );
    let time_record = synthetic_observation(
        "obs-time-secret",
        "notes",
        "https://notes.example.test/a",
        now - Duration::days(3),
        "TIME-SECRET-33",
    );
    let kept = synthetic_observation(
        "obs-keep",
        "editor",
        "https://docs.example.test/keep",
        now - Duration::hours(1),
        "BENIGN-44",
    );
    for record in [&app_record, &site_record, &time_record, &kept] {
        assert!(store.insert_observation(record).unwrap());
    }
    assert!(store.derived_contains("APP-SECRET-11"));

    let app_filter = DeleteFilter {
        app: Some("SyntheticVault".into()),
        ..DeleteFilter::default()
    };
    pending.enqueue(app_filter.clone());
    let token = service.prepare_delete(&app_filter).unwrap();
    assert!(matches!(
        service.delete(&app_filter, "wrong-token", true),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(matches!(
        service.delete(&app_filter, &token.token, false),
        Err(CoreError::PermissionDenied(_))
    ));
    let report = service.delete(&app_filter, &token.token, true).unwrap();
    assert_eq!(report.observations, 1);
    assert_eq!(report.derived_items, 1);
    assert_eq!(report.cancelled_tasks, 1);
    assert_eq!(pending.remaining(), 0);
    assert!(!store.contains_observation("obs-app-secret"));
    assert!(!store.derived_contains("APP-SECRET-11"));
    assert!(store.derived_contains("SITE-SECRET-22"));

    let site_filter = DeleteFilter {
        website: Some("bank.example.test".into()),
        ..DeleteFilter::default()
    };
    pending.enqueue(site_filter.clone());
    let site_token = service.prepare_delete(&site_filter).unwrap();
    let time_filter = DeleteFilter {
        from: Some(time_record.recorded_at),
        to: Some(time_record.recorded_at),
        ..DeleteFilter::default()
    };
    assert!(matches!(
        service.delete(&time_filter, &site_token.token, true),
        Err(CoreError::PermissionDenied(_))
    ));
    let site_report = service
        .delete(&site_filter, &site_token.token, true)
        .unwrap();
    assert_eq!(site_report.observations, 1);
    assert_eq!(site_report.derived_items, 1);
    assert!(!store.derived_contains("SITE-SECRET-22"));

    pending.enqueue(time_filter.clone());
    let time_token = service.prepare_delete(&time_filter).unwrap();
    let time_report = service
        .delete(&time_filter, &time_token.token, true)
        .unwrap();
    assert_eq!(time_report.observations, 1);
    assert_eq!(time_report.derived_items, 1);
    assert!(!store.derived_contains("TIME-SECRET-33"));
    assert!(store.contains_observation("obs-keep"));
    assert_eq!(store.stats().unwrap().observations, 1);

    let audit = serde_json::to_string(&service.audit().events().unwrap()).unwrap();
    for secret in ["APP-SECRET-11", "SITE-SECRET-22", "TIME-SECRET-33"] {
        assert!(!audit.contains(secret));
    }
    assert!(audit.contains("deletion_confirmed"));
    assert!(audit.contains("second_confirmation_required"));
}

#[test]
fn delete_confirmations_expire_and_are_single_use() {
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap();
    let clock = Arc::new(FakeClock::new(now));
    let store = Arc::new(SyntheticStore::default());
    let pending = Arc::new(FakePending::default());
    let service = LifecycleService::new(
        store.clone(),
        pending.clone(),
        Arc::clone(&clock) as Arc<dyn Clock>,
    );
    store
        .insert_observation(&synthetic_observation(
            "obs-expiring",
            "notes",
            "https://notes.example.test/one",
            now,
            "CONFIRM-SECRET-55",
        ))
        .unwrap();
    let filter = DeleteFilter {
        app: Some("notes".into()),
        ..DeleteFilter::default()
    };
    pending.enqueue(filter.clone());
    let expired = service.prepare_delete(&filter).unwrap();
    clock.advance(Duration::minutes(11));
    assert!(matches!(
        service.delete(&filter, &expired.token, true),
        Err(CoreError::PermissionDenied(_))
    ));
    assert_eq!(pending.remaining(), 1);
    assert!(store.derived_contains("CONFIRM-SECRET-55"));

    let fresh = service.prepare_delete(&filter).unwrap();
    let report = service.delete(&filter, &fresh.token, true).unwrap();
    assert_eq!(report.observations, 1);
    assert_eq!(report.cancelled_tasks, 1);
    assert!(matches!(
        service.delete(&filter, &fresh.token, true),
        Err(CoreError::PermissionDenied(_))
    ));
}

#[test]
fn retention_purge_clears_derived_data_and_survives_restart_reindex() {
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap();
    let clock = Arc::new(FakeClock::new(now));
    let store = Arc::new(SyntheticStore::default());
    let pending = Arc::new(FakePending::default());
    let service = LifecycleService::new(
        store.clone(),
        pending.clone(),
        Arc::clone(&clock) as Arc<dyn Clock>,
    )
    .with_retention(RetentionPolicy { days: 30 })
    .unwrap();
    let old = synthetic_observation(
        "obs-old-secret",
        "browser",
        "https://old.example.test",
        now - Duration::days(31),
        "OLD-RETENTION-SECRET-71",
    );
    let fresh = synthetic_observation(
        "obs-fresh",
        "editor",
        "https://fresh.example.test",
        now - Duration::days(29),
        "FRESH-RETENTION-SECRET-72",
    );
    store.insert_observation(&old).unwrap();
    store.insert_observation(&fresh).unwrap();
    let cutoff_filter = DeleteFilter {
        to: Some(now - Duration::days(30)),
        ..DeleteFilter::default()
    };
    pending.enqueue(cutoff_filter);
    let report = service.purge_expired(now).unwrap();
    assert_eq!(report.observations, 1);
    assert_eq!(report.derived_items, 1);
    assert_eq!(report.cancelled_tasks, 1);
    assert!(!store.contains_observation("obs-old-secret"));
    assert!(!store.derived_contains("OLD-RETENTION-SECRET-71"));

    let restarted = store.restart_from_base();
    assert!(!restarted.contains_observation("obs-old-secret"));
    assert!(!restarted.derived_contains("OLD-RETENTION-SECRET-71"));
    assert!(restarted.derived_contains("FRESH-RETENTION-SECRET-72"));
    assert_eq!(restarted.stats().unwrap().observations, 1);
    let base = restarted.observations.lock().unwrap();
    let serialized = serde_json::to_string(&*base).unwrap();
    assert!(!serialized.contains("OLD-RETENTION-SECRET-71"));
    let audit = serde_json::to_string(&service.audit().events().unwrap()).unwrap();
    assert!(audit.contains("retention_purged"));
    assert!(!audit.contains("OLD-RETENTION-SECRET-71"));
}
