use std::{sync::Arc, time::Duration};

use chrono::{TimeZone, Utc};
use thendock_core::{
    AgentGrant, Clock, ContextStore, CoreError, DeleteFilter, PermissionScope, PermissionSet,
    SearchQuery, SourceKind, Timestamp,
};
use thendock_ui::{
    DisabledOcr, MemoryBlobStore, MemoryContextStore, OcrAction, OcrIndexStore, OcrPhase,
    OcrService, OcrStatusProvider, SyntheticOcrEngine, TrayRuntime, UiLifecycle, UiService,
};

struct FixedClock(Timestamp);

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        self.0
    }
}

fn at(hour: u32, minute: u32, second: u32) -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 18, hour, minute, second)
        .single()
        .expect("valid timestamp")
}

fn lifecycle() -> Arc<UiLifecycle> {
    Arc::new(UiLifecycle::new(Arc::new(TrayRuntime::new())))
}

fn grant(scopes: &[PermissionScope]) -> AgentGrant {
    let mut permissions = PermissionSet::new();
    permissions.extend(scopes.iter().copied());
    AgentGrant {
        principal_id: "test-principal".to_owned(),
        permissions,
        ..AgentGrant::default()
    }
}

#[test]
fn quick_search_cli_and_management_return_identical_authorized_results() {
    let store = Arc::new(MemoryContextStore::demo());
    store
        .write_ocr_text("shot-demo-1", "derived SENSITIVE_OCR token")
        .expect("seed synthetic OCR");
    let service = UiService::new(
        store.clone(),
        Arc::new(MemoryBlobStore::demo()),
        Arc::new(DisabledOcr),
        lifecycle(),
    )
    .with_clock(Arc::new(FixedClock(at(16, 0, 0))));
    let full = grant(&[
        PermissionScope::SearchMetadata,
        PermissionScope::ReadScreenshot,
    ]);
    let query = SearchQuery {
        text: Some("ERR_42: [连接] 超时!".to_owned()),
        limit: Some(20),
        ..SearchQuery::default()
    };
    let quick = service.quick_search(&query, &full).expect("quick search");
    let cli = service.cli_search(&query, &full).expect("cli search");
    let management = service
        .management_search(&query, &full)
        .expect("management");
    assert_eq!(quick, cli);
    assert_eq!(quick, management);
    assert_eq!(quick.observations[0].observation.id, "obs-editor-error");

    let ocr_query = SearchQuery {
        text: Some("SENSITIVE_OCR".to_owned()),
        ..SearchQuery::default()
    };
    let with_screen = service
        .quick_search(&ocr_query, &full)
        .expect("screen search");
    assert_eq!(with_screen.visual_evidence.len(), 1);
    let metadata_only = grant(&[PermissionScope::SearchMetadata]);
    let without_screen = service
        .quick_search(&ocr_query, &metadata_only)
        .expect("metadata search");
    assert_eq!(
        without_screen,
        service.cli_search(&ocr_query, &metadata_only).expect("cli")
    );
    assert!(without_screen.visual_evidence.is_empty());
}

#[test]
fn authorization_filters_revocation_and_expiry_apply_equally_to_quick_and_cli() {
    let store = Arc::new(MemoryContextStore::demo());
    let service = UiService::new(
        store,
        Arc::new(MemoryBlobStore::demo()),
        Arc::new(DisabledOcr),
        lifecycle(),
    )
    .with_clock(Arc::new(FixedClock(at(16, 0, 0))));
    let mut editor_grant = grant(&[PermissionScope::SearchMetadata]);
    editor_grant.source_filter = vec![SourceKind::Editor];
    let query = SearchQuery {
        text: Some("err_42".to_owned()),
        ..SearchQuery::default()
    };
    let quick = service.quick_search(&query, &editor_grant).expect("quick");
    assert_eq!(
        quick,
        service.cli_search(&query, &editor_grant).expect("cli")
    );
    assert_eq!(quick.observations.len(), 1);
    assert_eq!(
        quick.observations[0].observation.source.kind,
        SourceKind::Editor
    );
    let forbidden = SearchQuery {
        source: Some(SourceKind::Agent),
        ..SearchQuery::default()
    };
    assert!(matches!(
        service.quick_search(&forbidden, &editor_grant),
        Err(CoreError::PermissionDenied(_))
    ));
    assert!(matches!(
        service.cli_search(&forbidden, &editor_grant),
        Err(CoreError::PermissionDenied(_))
    ));

    let mut project_grant = grant(&[PermissionScope::SearchMetadata]);
    project_grant.project_filter = vec!["ThenDock".to_owned()];
    let scoped = service
        .quick_search(
            &SearchQuery {
                text: Some("时间轴".to_owned()),
                ..SearchQuery::default()
            },
            &project_grant,
        )
        .expect("project search");
    assert!(!scoped.observations.is_empty());
    assert!(scoped
        .observations
        .iter()
        .all(|hit| hit.observation.project.as_deref() == Some("ThenDock")));

    let mut revoked = grant(&[PermissionScope::SearchMetadata]);
    revoked.revoked = true;
    assert!(matches!(
        service.quick_search(&SearchQuery::default(), &revoked),
        Err(CoreError::PermissionDenied(_))
    ));
    let mut expired = grant(&[PermissionScope::SearchMetadata]);
    expired.expires_at = Some(at(16, 0, 0));
    assert!(matches!(
        service.cli_search(&SearchQuery::default(), &expired),
        Err(CoreError::PermissionDenied(_))
    ));
}

async fn wait_for(
    service: &OcrService,
    condition: impl Fn(&OcrService) -> bool,
) -> thendock_ui::OcrStatus {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let status = service.status();
        if condition(service) {
            return status;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "OCR state did not converge: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ocr_defaults_off_then_processes_when_idle_with_progress_and_releases_worker() {
    let store = Arc::new(MemoryContextStore::demo());
    let ocr = OcrService::new(
        store.clone(),
        Arc::new(SyntheticOcrEngine),
        Duration::from_millis(25),
    );
    let initial = ocr.status();
    assert!(!initial.enabled);
    assert_eq!(initial.phase, OcrPhase::Disabled);
    assert!(initial.progress.is_none());
    assert_eq!(initial.pending_items, 0);

    ocr.set_foreground_busy(true);
    let enabled = ocr.control(OcrAction::Enable).expect("enable OCR");
    assert!(enabled.enabled);
    assert_eq!(enabled.phase, OcrPhase::Idle);
    assert_eq!(enabled.pending_items, 1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(store.list_ocr_evidence().expect("evidence")[0]
        .ocr_text
        .is_none());

    ocr.set_foreground_busy(false);
    let mut saw_progress = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let status = ocr.status();
        if status.phase == OcrPhase::Indexing
            && status
                .progress
                .as_ref()
                .and_then(|progress| progress.current_item_id.as_ref())
                .is_some()
        {
            saw_progress = true;
        }
        if !ocr.worker_running() && status.indexed_items == 1 {
            assert_eq!(status.phase, OcrPhase::Idle);
            let progress = status.progress.expect("final progress");
            assert_eq!(progress.completed, 1);
            assert_eq!(progress.total, Some(1));
            assert_eq!(progress.pending_items, 0);
            assert_eq!(progress.percent, Some(100.0));
            assert!(progress.current_item_id.is_none());
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "OCR timed out: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(saw_progress, "indexing progress was never observable");
    let text = store.list_ocr_evidence().expect("evidence")[0]
        .ocr_text
        .clone()
        .expect("OCR text stored");
    assert!(text.contains("synthetic OCR"));
    let hit = store
        .search(&SearchQuery {
            text: Some("synthetic OCR".to_owned()),
            ..SearchQuery::default()
        })
        .expect("search OCR");
    assert_eq!(hit.visual_evidence.len(), 1);

    store.clear_all_ocr_text().expect("clear for second pass");
    let active = ocr.control(OcrAction::Enable).expect("re-enable");
    assert_eq!(active.pending_items, 1);
    let indexing = wait_for(&ocr, |provider| {
        provider.status().phase == OcrPhase::Indexing
    })
    .await;
    assert_eq!(indexing.pending_items, 0);
    let disabled = ocr.control(OcrAction::Disable).expect("disable");
    assert!(!disabled.enabled);
    assert_eq!(disabled.phase, OcrPhase::Disabled);
    assert!(disabled.progress.is_none());
    assert!(!ocr.worker_running());
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(store.list_ocr_evidence().expect("evidence")[0]
        .ocr_text
        .is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deleting_evidence_synchronously_clears_derived_text_and_pending_ocr() {
    let store = Arc::new(MemoryContextStore::demo());
    let mut second = store.list_ocr_evidence().expect("demo evidence")[0].clone();
    second.id = "shot-demo-2".to_owned();
    second.captured_at = at(15, 20, 0);
    second.recorded_at = at(15, 20, 0);
    second.related_observation_ids = vec!["obs-agent-fix".to_owned()];
    assert!(store
        .insert_visual_evidence(&second)
        .expect("insert evidence"));
    store
        .write_ocr_text("shot-demo-1", "derived text for first")
        .expect("seed derived text");
    let ocr = Arc::new(OcrService::new(
        store.clone(),
        Arc::new(SyntheticOcrEngine),
        Duration::from_millis(15),
    ));
    let service = UiService::new(
        store.clone(),
        Arc::new(MemoryBlobStore::demo()),
        ocr.clone(),
        lifecycle(),
    )
    .with_clock(Arc::new(FixedClock(at(16, 0, 0))));
    ocr.set_foreground_busy(true);
    let enabled = ocr.control(OcrAction::Enable).expect("enable");
    assert_eq!(enabled.indexed_items, 1);
    assert_eq!(enabled.pending_items, 1);
    let filter = DeleteFilter {
        from: Some(at(15, 27, 20)),
        to: Some(at(15, 27, 20)),
        ..DeleteFilter::default()
    };
    let report = service
        .delete(&filter, true, &grant(&[PermissionScope::Delete]))
        .expect("delete");
    assert_eq!(report.visual_evidence, 1);
    assert_eq!(report.derived_items, 1);
    assert_eq!(report.cancelled_tasks, 1);
    let remaining = store.list_ocr_evidence().expect("remaining evidence");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, "shot-demo-2");
    assert!(remaining[0].ocr_text.is_none());
    let after_delete = ocr.status();
    assert!(after_delete.enabled);
    assert_eq!(after_delete.pending_items, 1);
    assert_eq!(after_delete.indexed_items, 0);

    ocr.set_foreground_busy(false);
    let finished = wait_for(&ocr, |provider| {
        !provider.worker_running() && provider.status().indexed_items == 1
    })
    .await;
    assert_eq!(finished.phase, OcrPhase::Idle);
    assert_eq!(finished.pending_items, 0);
    let remaining = store.list_ocr_evidence().expect("remaining evidence");
    assert!(remaining[0]
        .ocr_text
        .as_deref()
        .is_some_and(|text| text.contains("synthetic OCR")));
    let cleared = ocr.control(OcrAction::ClearDerived).expect("clear derived");
    assert!(!cleared.enabled);
    assert_eq!(cleared.indexed_items, 0);
    assert!(store.list_ocr_evidence().expect("evidence")[0]
        .ocr_text
        .is_none());
}
