use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use thendock_core::{
    Capabilities, Clock, CoreError, CoreResult, Observation, PermissionScope, RestoreAdapter,
    RestoreConfirmation, RestoreDisposition, RestoreItemResult, RestorePlan, RestorePlanItem,
    RestoreStatus, SourceKind, SourceRef, Timestamp, VersionDiff,
};
use thendock_restore::{CancelToken, RestoreEngine, RestoreEngineConfig, RestoreReportCounts};

fn at(hour: u32) -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 20, hour, 0, 0).unwrap()
}

#[derive(Clone)]
struct FixedClock(Arc<Mutex<Timestamp>>);

impl FixedClock {
    fn new(time: Timestamp) -> Self {
        Self(Arc::new(Mutex::new(time)))
    }

    fn set(&self, time: Timestamp) {
        *self.0.lock().unwrap() = time;
    }
}

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

fn observation(id: &str, adapter: &str) -> Observation {
    Observation {
        id: id.into(),
        device_id: "device-synthetic".into(),
        source: SourceRef::new(SourceKind::Browser, adapter),
        object_id: format!("object-{id}"),
        observed_at: at(10),
        recorded_at: at(10),
        capabilities: Capabilities::unknown(),
        title: Some(format!("synthetic {id}")),
        app: None,
        project: None,
        uri: None,
        searchable_text: None,
        version: None,
        git: None,
        restore: None,
        payload: serde_json::json!({}),
    }
}

#[derive(Clone)]
enum PreviewMode {
    Reopenable,
    ViewOnly,
    Unavailable,
    NeedsConfirmation,
}

#[derive(Clone)]
enum ExecuteMode {
    Succeed,
    Error,
    Panic,
    Unknown,
    Sleep(Duration),
}

#[derive(Clone, Copy)]
enum VerifyMode {
    Confirm,
    Unknown,
    Failed,
    Panic,
}

struct FakeAdapter {
    id: String,
    preview: Mutex<PreviewMode>,
    execute: Mutex<ExecuteMode>,
    verify: Mutex<VerifyMode>,
    preview_calls: AtomicUsize,
    execute_calls: AtomicUsize,
    verify_calls: AtomicUsize,
    cancel_on_execute: Option<CancelToken>,
    preview_state: Mutex<String>,
    preview_version_diff: Mutex<Option<VersionDiff>>,
}

impl FakeAdapter {
    fn new(id: &str) -> Self {
        Self {
            id: id.into(),
            preview: Mutex::new(PreviewMode::Reopenable),
            execute: Mutex::new(ExecuteMode::Succeed),
            verify: Mutex::new(VerifyMode::Confirm),
            preview_calls: AtomicUsize::new(0),
            execute_calls: AtomicUsize::new(0),
            verify_calls: AtomicUsize::new(0),
            cancel_on_execute: None,
            preview_state: Mutex::new(serde_json::json!({"fake": true}).to_string()),
            preview_version_diff: Mutex::new(None),
        }
    }

    fn set_preview(&self, mode: PreviewMode) {
        *self.preview.lock().unwrap() = mode;
    }

    fn set_execute(&self, mode: ExecuteMode) {
        *self.execute.lock().unwrap() = mode;
    }

    fn set_verify(&self, mode: VerifyMode) {
        *self.verify.lock().unwrap() = mode;
    }

    fn set_preview_state(&self, state: &str) {
        *self.preview_state.lock().unwrap() = state.into();
    }

    fn set_preview_version_diff(&self, diff: Option<VersionDiff>) {
        *self.preview_version_diff.lock().unwrap() = diff;
    }

    fn execute_count(&self) -> usize {
        self.execute_calls.load(Ordering::SeqCst)
    }

    fn verify_count(&self) -> usize {
        self.verify_calls.load(Ordering::SeqCst)
    }
}

impl RestoreAdapter for FakeAdapter {
    fn adapter_id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::all_supported()
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        observation.source.adapter == self.id
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.preview_calls.fetch_add(1, Ordering::SeqCst);
        let disposition = match &*self.preview.lock().unwrap() {
            PreviewMode::Reopenable => RestoreDisposition::Reopenable,
            PreviewMode::ViewOnly => RestoreDisposition::ViewOnly,
            PreviewMode::Unavailable => RestoreDisposition::Unavailable,
            PreviewMode::NeedsConfirmation => RestoreDisposition::NeedsConfirmation,
        };
        Ok(RestorePlanItem {
            id: String::new(),
            observation_id: observation.id.clone(),
            adapter_id: self.id.clone(),
            title: format!("preview {}", observation.id),
            source_kind: observation.source.kind,
            disposition,
            reason: Some(format!("mode {}", disposition_test_name(disposition))),
            proposed_action: "perform synthetic restore".into(),
            current_state: Some(self.preview_state.lock().unwrap().clone()),
            version_diff: self.preview_version_diff.lock().unwrap().clone(),
        })
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.execute_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(token) = &self.cancel_on_execute {
            token.cancel();
        }
        let mode = self.execute.lock().unwrap().clone();
        match mode {
            ExecuteMode::Succeed => Ok(completion(item, RestoreStatus::Succeeded, true)),
            ExecuteMode::Error => Err(CoreError::Unavailable("synthetic adapter error".into())),
            ExecuteMode::Panic => panic!("synthetic adapter panic"),
            ExecuteMode::Unknown => Ok(completion(item, RestoreStatus::Unknown, false)),
            ExecuteMode::Sleep(duration) => {
                thread::sleep(duration);
                Ok(completion(item, RestoreStatus::Succeeded, true))
            }
        }
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.verify_calls.fetch_add(1, Ordering::SeqCst);
        match *self.verify.lock().unwrap() {
            VerifyMode::Confirm => Ok(completion(item, RestoreStatus::Succeeded, true)),
            VerifyMode::Unknown => Ok(completion(item, RestoreStatus::Unknown, false)),
            VerifyMode::Failed => Ok(completion(item, RestoreStatus::Failed, false)),
            VerifyMode::Panic => panic!("synthetic verify panic"),
        }
    }
}

fn disposition_test_name(disposition: RestoreDisposition) -> &'static str {
    match disposition {
        RestoreDisposition::Reopenable => "reopenable",
        RestoreDisposition::ViewOnly => "view_only",
        RestoreDisposition::NeedsConfirmation => "needs_confirmation",
        RestoreDisposition::Unavailable => "unavailable",
    }
}

fn completion(item: &RestorePlanItem, status: RestoreStatus, verified: bool) -> RestoreItemResult {
    RestoreItemResult {
        item_id: item.id.clone(),
        status,
        message: "synthetic completion".into(),
        verified,
    }
}

fn confirmation(plan: &RestorePlan, ids: &[&str], _confirmed_at: Timestamp) -> RestoreConfirmation {
    RestoreConfirmation {
        plan_id: plan.id.clone(),
        approved_item_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
        confirmed_at: plan.created_at,
        second_confirmation: false,
    }
}

#[test]
fn preview_and_cancel_have_no_side_effects() {
    let adapter = Arc::new(FakeAdapter::new("fake"));
    let engine = RestoreEngine::new(vec![adapter.clone() as Arc<dyn RestoreAdapter>]);
    let plan = engine.build_plan(&[observation("a", "fake"), observation("b", "fake")]);

    assert_eq!(plan.items.len(), 2);
    assert_eq!(plan.items[0].observation_id, "a");
    assert_eq!(plan.items[1].observation_id, "b");
    assert_eq!(plan.items[0].id, format!("{}-item-0001", plan.id));
    assert_eq!(plan.items[1].id, format!("{}-item-0002", plan.id));
    assert!(plan.warnings.is_empty());
    assert_eq!(adapter.execute_count(), 0);

    engine.cancel_plan(&plan).unwrap();
    assert_eq!(adapter.execute_count(), 0);
    let error = engine
        .confirm(
            &plan,
            confirmation(&plan, &[&plan.items[0].id, &plan.items[1].id], at(10)),
        )
        .unwrap_err();
    assert!(matches!(error, CoreError::InvalidInput(_)));
    assert_eq!(adapter.execute_count(), 0);

    let unconfirmed = engine.build_plan(&[observation("c", "fake")]);
    drop(unconfirmed);
    assert_eq!(adapter.execute_count(), 0);
}

#[test]
fn confirmation_rejects_changed_preview_identity_without_execute() {
    let adapter = Arc::new(FakeAdapter::new("fake"));
    let engine = RestoreEngine::new(vec![adapter.clone() as Arc<dyn RestoreAdapter>]);
    let plan = engine.build_plan(&[observation("changed-identity", "fake")]);
    adapter.set_preview_state(r#"{"fake":false,"identity":"changed"}"#);

    let report = engine
        .confirm(&plan, confirmation(&plan, &[&plan.items[0].id], at(10)))
        .unwrap();

    assert_eq!(report.results[0].status, RestoreStatus::Failed);
    assert!(!report.results[0].verified);
    assert!(report.results[0]
        .message
        .contains("between preview and confirmation"));
    assert!(report.results[0]
        .message
        .contains("Preview the current target again"));
    assert_eq!(adapter.execute_count(), 0);
}

#[test]
fn confirmation_rejects_changed_preview_version_diff_without_execute() {
    let adapter = Arc::new(FakeAdapter::new("fake"));
    let engine = RestoreEngine::new(vec![adapter.clone() as Arc<dyn RestoreAdapter>]);
    let plan = engine.build_plan(&[observation("changed-version", "fake")]);
    adapter.set_preview_version_diff(Some(VersionDiff {
        changed: true,
        previous: None,
        current: None,
        summary: "synthetic version changed after preview".into(),
    }));

    let report = engine
        .confirm(&plan, confirmation(&plan, &[&plan.items[0].id], at(10)))
        .unwrap();

    assert_eq!(report.results[0].status, RestoreStatus::Failed);
    assert!(report.results[0]
        .message
        .contains("identity or version changed"));
    assert_eq!(adapter.execute_count(), 0);
}

#[test]
fn cancellation_wins_before_changed_target_revalidation_and_execute() {
    let adapter = Arc::new(FakeAdapter::new("fake"));
    let engine = RestoreEngine::new(vec![adapter.clone() as Arc<dyn RestoreAdapter>]);
    let plan = engine.build_plan(&[observation("cancelled-change", "fake")]);
    adapter.set_preview_state(r#"{"fake":false}"#);
    let cancel = CancelToken::new();
    cancel.cancel();

    let report = engine
        .confirm_cancellable(
            &plan,
            confirmation(&plan, &[&plan.items[0].id], at(10)),
            &cancel,
        )
        .unwrap();

    assert_eq!(report.results[0].status, RestoreStatus::Skipped);
    assert!(report.results[0].message.contains("cancelled"));
    assert_eq!(adapter.execute_count(), 0);
    assert_eq!(adapter.preview_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn missing_adapter_preserves_order_and_adds_warning() {
    let adapter = Arc::new(FakeAdapter::new("fake"));
    let engine = RestoreEngine::new(vec![adapter as Arc<dyn RestoreAdapter>]);
    let plan = engine.build_plan(&[
        observation("missing", "not-registered"),
        observation("present", "fake"),
    ]);

    assert_eq!(plan.items[0].observation_id, "missing");
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Unavailable);
    assert!(plan.items[0]
        .reason
        .as_deref()
        .unwrap()
        .contains("No restore adapter"));
    assert_eq!(plan.items[1].observation_id, "present");
    assert_eq!(plan.items[1].disposition, RestoreDisposition::Reopenable);
    assert!(plan
        .warnings
        .iter()
        .any(|warning| warning.contains("missing") && warning.contains("not-registered")));
}

#[test]
fn confirm_executes_only_approved_items_and_rechecks_targets() {
    let adapter = Arc::new(FakeAdapter::new("fake"));
    let engine = RestoreEngine::new(vec![adapter.clone() as Arc<dyn RestoreAdapter>]);
    let plan = engine.build_plan(&[observation("a", "fake"), observation("b", "fake")]);
    let report = engine
        .confirm(&plan, confirmation(&plan, &[&plan.items[0].id], at(10)))
        .unwrap();

    assert_eq!(report.results.len(), 2);
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert_eq!(report.results[1].status, RestoreStatus::Skipped);
    assert_eq!(
        report.counts(),
        RestoreReportCounts {
            succeeded: 1,
            skipped: 1,
            failed: 0,
            unknown: 0,
        }
    );
    assert_eq!(adapter.execute_count(), 1);

    let stale_target_adapter = Arc::new(FakeAdapter::new("fake"));
    let engine = RestoreEngine::new(vec![stale_target_adapter.clone() as Arc<dyn RestoreAdapter>]);
    let plan = engine.build_plan(&[observation("gone", "fake")]);
    stale_target_adapter.set_preview(PreviewMode::Unavailable);
    let report = engine
        .confirm(&plan, confirmation(&plan, &[&plan.items[0].id], at(10)))
        .unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Skipped);
    assert!(report.results[0].message.contains("unavailable"));
    assert_eq!(stale_target_adapter.execute_count(), 0);
}

#[test]
fn confirm_rechecks_restore_permission() {
    let adapter = Arc::new(FakeAdapter::new("fake"));
    let scopes = Arc::new(Mutex::new(Vec::new()));
    let allow = Arc::new(Mutex::new(false));
    let allow_for_callback = Arc::clone(&allow);
    let scopes_for_callback = Arc::clone(&scopes);
    let engine = RestoreEngine::new(vec![adapter.clone() as Arc<dyn RestoreAdapter>])
        .with_authorizer(move |scope, _plan, _item, _confirmation| {
            scopes_for_callback.lock().unwrap().push(scope);
            Ok(*allow_for_callback.lock().unwrap())
        });

    let plan = engine.build_plan(&[observation("a", "fake")]);
    let report = engine
        .confirm(&plan, confirmation(&plan, &[&plan.items[0].id], at(10)))
        .unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Failed);
    assert!(report.results[0].message.contains("permission"));
    assert_eq!(adapter.execute_count(), 0);

    *allow.lock().unwrap() = true;
    let plan = engine.build_plan(&[observation("b", "fake")]);
    let report = engine
        .confirm(&plan, confirmation(&plan, &[&plan.items[0].id], at(10)))
        .unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert_eq!(adapter.execute_count(), 1);
    assert_eq!(
        *scopes.lock().unwrap(),
        vec![PermissionScope::Restore, PermissionScope::Restore]
    );
}

#[test]
fn mismatched_stale_and_reused_confirmations_are_rejected() {
    let clock = FixedClock::new(at(10));
    let adapter = Arc::new(FakeAdapter::new("fake"));
    let engine = RestoreEngine::new(vec![adapter.clone() as Arc<dyn RestoreAdapter>])
        .with_clock(Arc::new(clock.clone()));
    let plan = engine.build_plan(&[observation("a", "fake")]);

    let mut wrong_plan = confirmation(&plan, &[&plan.items[0].id], at(10));
    wrong_plan.plan_id = "other-plan".into();
    assert!(matches!(
        engine.confirm(&plan, wrong_plan).unwrap_err(),
        CoreError::InvalidInput(_)
    ));

    let unknown_item = confirmation(&plan, &["not-a-real-item"], at(10));
    assert!(matches!(
        engine.confirm(&plan, unknown_item).unwrap_err(),
        CoreError::InvalidInput(_)
    ));

    let duplicate = confirmation(&plan, &[&plan.items[0].id, &plan.items[0].id], at(10));
    assert!(matches!(
        engine.confirm(&plan, duplicate).unwrap_err(),
        CoreError::InvalidInput(_)
    ));

    let mut future = confirmation(&plan, &[&plan.items[0].id], at(10));
    future.confirmed_at = plan.created_at + chrono::Duration::hours(1);
    assert!(matches!(
        engine.confirm(&plan, future).unwrap_err(),
        CoreError::InvalidInput(_)
    ));
    assert_eq!(adapter.execute_count(), 0);

    let valid = confirmation(&plan, &[&plan.items[0].id], at(10));
    assert_eq!(
        engine.confirm(&plan, valid.clone()).unwrap().results[0].status,
        RestoreStatus::Succeeded
    );
    let reused = engine.confirm(&plan, valid).unwrap_err();
    assert!(matches!(reused, CoreError::InvalidInput(_)));
    assert_eq!(adapter.execute_count(), 1);

    let stale_plan = engine.build_plan(&[observation("stale", "fake")]);
    clock.set(at(16));
    let stale = confirmation(&stale_plan, &[&stale_plan.items[0].id], at(10));
    let error = engine.confirm(&stale_plan, stale).unwrap_err();
    assert!(error.to_string().contains("stale"));
    assert_eq!(adapter.execute_count(), 1);
}

#[test]
fn overwrite_requires_second_confirmation_and_overwrite_scope() {
    let adapter = Arc::new(FakeAdapter::new("fake"));
    adapter.set_preview(PreviewMode::NeedsConfirmation);
    let scopes = Arc::new(Mutex::new(Vec::new()));
    let overwrite_allowed = Arc::new(Mutex::new(true));
    let scopes_callback = Arc::clone(&scopes);
    let allow_callback = Arc::clone(&overwrite_allowed);
    let engine = RestoreEngine::new(vec![adapter.clone() as Arc<dyn RestoreAdapter>])
        .with_authorizer(move |scope, _plan, _item, _confirmation| {
            scopes_callback.lock().unwrap().push(scope);
            Ok(scope != PermissionScope::Overwrite || *allow_callback.lock().unwrap())
        });

    let plan = engine.build_plan(&[observation("a", "fake")]);
    let mut confirm_one = confirmation(&plan, &[&plan.items[0].id], at(10));
    confirm_one.second_confirmation = false;
    let report = engine.confirm(&plan, confirm_one).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Failed);
    assert!(report.results[0].message.contains("second_confirmation"));
    assert_eq!(adapter.execute_count(), 0);

    let plan = engine.build_plan(&[observation("b", "fake")]);
    let mut confirm_two = confirmation(&plan, &[&plan.items[0].id], at(10));
    confirm_two.second_confirmation = true;
    let report = engine.confirm(&plan, confirm_two).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert_eq!(adapter.execute_count(), 1);
    let observed = scopes.lock().unwrap().clone();
    assert_eq!(
        observed[observed.len() - 2..],
        [PermissionScope::Restore, PermissionScope::Overwrite]
    );

    *overwrite_allowed.lock().unwrap() = false;
    let plan = engine.build_plan(&[observation("c", "fake")]);
    let mut confirm_three = confirmation(&plan, &[&plan.items[0].id], at(10));
    confirm_three.second_confirmation = true;
    let report = engine.confirm(&plan, confirm_three).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Failed);
    assert!(report.results[0].message.contains("Overwrite permission"));
    assert_eq!(adapter.execute_count(), 1);
}

#[test]
fn error_or_panic_in_one_item_does_not_abort_others() {
    let failing = Arc::new(FakeAdapter::new("failing"));
    failing.set_execute(ExecuteMode::Error);
    let panicking = Arc::new(FakeAdapter::new("panicking"));
    panicking.set_execute(ExecuteMode::Panic);
    panicking.set_verify(VerifyMode::Panic);
    let working = Arc::new(FakeAdapter::new("working"));
    let engine = RestoreEngine::new(vec![
        failing.clone() as Arc<dyn RestoreAdapter>,
        panicking.clone() as Arc<dyn RestoreAdapter>,
        working.clone() as Arc<dyn RestoreAdapter>,
    ]);
    let plan = engine.build_plan(&[
        observation("a", "failing"),
        observation("b", "panicking"),
        observation("c", "working"),
    ]);
    let ids: Vec<&str> = plan.items.iter().map(|item| item.id.as_str()).collect();
    let report = engine
        .confirm(&plan, confirmation(&plan, &ids, at(10)))
        .unwrap();

    assert_eq!(report.results[0].status, RestoreStatus::Failed);
    assert_eq!(report.results[1].status, RestoreStatus::Unknown);
    assert!(report.results[1].message.contains("panicked"));
    assert_eq!(report.results[2].status, RestoreStatus::Succeeded);
    assert_eq!(failing.execute_count(), 1);
    assert_eq!(panicking.execute_count(), 1);
    assert_eq!(panicking.verify_count(), 1);
    assert_eq!(working.execute_count(), 1);
}

#[test]
fn timeout_calls_verify_once_and_never_blindly_retries() {
    let config = RestoreEngineConfig {
        item_timeout: Duration::from_millis(40),
        ..RestoreEngineConfig::default()
    };
    let adapter = Arc::new(FakeAdapter::new("slow"));
    adapter.set_execute(ExecuteMode::Sleep(Duration::from_millis(200)));
    adapter.set_verify(VerifyMode::Unknown);
    let engine = RestoreEngine::new(vec![adapter.clone() as Arc<dyn RestoreAdapter>])
        .with_config(config.clone());
    let plan = engine.build_plan(&[observation("a", "slow")]);
    let report = engine
        .confirm(&plan, confirmation(&plan, &[&plan.items[0].id], at(10)))
        .unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Unknown);
    assert!(!report.results[0].verified);
    assert!(report.results[0].message.contains("inspect"));
    assert_eq!(adapter.execute_count(), 1);
    assert_eq!(adapter.verify_count(), 1);

    let confirmed = Arc::new(FakeAdapter::new("slow-ok"));
    confirmed.set_execute(ExecuteMode::Sleep(Duration::from_millis(200)));
    confirmed.set_verify(VerifyMode::Confirm);
    let engine = RestoreEngine::new(vec![confirmed.clone() as Arc<dyn RestoreAdapter>])
        .with_config(config.clone());
    let plan = engine.build_plan(&[observation("b", "slow-ok")]);
    let report = engine
        .confirm(&plan, confirmation(&plan, &[&plan.items[0].id], at(10)))
        .unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert!(report.results[0]
        .message
        .to_ascii_lowercase()
        .contains("verification confirmed"));
    assert_eq!(confirmed.execute_count(), 1);
    assert_eq!(confirmed.verify_count(), 1);
}

#[test]
fn explicit_unknown_outcome_is_verified_before_becoming_success_or_unknown() {
    let adapter = Arc::new(FakeAdapter::new("unknown"));
    adapter.set_execute(ExecuteMode::Unknown);
    adapter.set_verify(VerifyMode::Confirm);
    let engine = RestoreEngine::new(vec![adapter.clone() as Arc<dyn RestoreAdapter>]);
    let plan = engine.build_plan(&[observation("a", "unknown")]);
    let report = engine
        .confirm(&plan, confirmation(&plan, &[&plan.items[0].id], at(10)))
        .unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(report.results[0].verified);
    assert_eq!(adapter.verify_count(), 1);

    let unresolved = Arc::new(FakeAdapter::new("unresolved"));
    unresolved.set_execute(ExecuteMode::Unknown);
    unresolved.set_verify(VerifyMode::Failed);
    let engine = RestoreEngine::new(vec![unresolved.clone() as Arc<dyn RestoreAdapter>]);
    let plan = engine.build_plan(&[observation("b", "unresolved")]);
    let report = engine
        .confirm(&plan, confirmation(&plan, &[&plan.items[0].id], at(10)))
        .unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Unknown);
    assert!(!report.results[0].verified);
    assert_eq!(unresolved.execute_count(), 1);
    assert_eq!(unresolved.verify_count(), 1);
}

#[test]
fn cancel_token_stops_between_items() {
    let token = CancelToken::new();
    let first = Arc::new(FakeAdapter {
        id: "first".into(),
        preview: Mutex::new(PreviewMode::Reopenable),
        execute: Mutex::new(ExecuteMode::Succeed),
        verify: Mutex::new(VerifyMode::Confirm),
        preview_calls: AtomicUsize::new(0),
        execute_calls: AtomicUsize::new(0),
        verify_calls: AtomicUsize::new(0),
        cancel_on_execute: Some(token.clone()),
        preview_state: Mutex::new(serde_json::json!({"fake": true}).to_string()),
        preview_version_diff: Mutex::new(None),
    });
    let second = Arc::new(FakeAdapter::new("second"));
    let engine = RestoreEngine::new(vec![
        first.clone() as Arc<dyn RestoreAdapter>,
        second.clone() as Arc<dyn RestoreAdapter>,
    ]);
    let plan = engine.build_plan(&[observation("a", "first"), observation("b", "second")]);
    let ids: Vec<&str> = plan.items.iter().map(|item| item.id.as_str()).collect();
    let report = engine
        .confirm_cancellable(&plan, confirmation(&plan, &ids, at(10)), &token)
        .unwrap();
    assert!(report.cancelled);
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert_eq!(report.results[1].status, RestoreStatus::Skipped);
    assert!(report.results[1].message.contains("cancelled"));
    assert_eq!(first.execute_count(), 1);
    assert_eq!(second.execute_count(), 0);
}

#[test]
fn view_only_and_unavailable_items_are_skipped_without_execution() {
    let adapter = Arc::new(FakeAdapter::new("fake"));
    adapter.set_preview(PreviewMode::ViewOnly);
    let engine = RestoreEngine::new(vec![adapter.clone() as Arc<dyn RestoreAdapter>]);
    let plan = engine.build_plan(&[observation("a", "fake")]);
    let report = engine
        .confirm(&plan, confirmation(&plan, &[&plan.items[0].id], at(10)))
        .unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Skipped);
    assert_eq!(adapter.execute_count(), 0);
}
