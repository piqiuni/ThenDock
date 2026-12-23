mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::{document_path, ts};
use thendock_core::{
    CapabilitySupport, Observation, RestoreAdapter, RestoreConfirmation, RestoreDisposition,
    RestorePlan, RestorePlanItem, RestoreStatus,
};
use thendock_restore::RestoreEngine;
use thendock_terminal_office::testing::{
    FakeAppProbe, FakeFileProbe, FakeOfficePositionRestorer, FakeProcessLauncher,
};
use thendock_terminal_office::{
    build_office_observation, execute_confirmed, AppInfo, ExcelAdapter, FileMetadata,
    LaunchRequest, OfficeApp, OfficeDocumentOpenBaseline, OfficeObservationSpec, OfficePosition,
    OfficeSuite, PowerPointAdapter, WordAdapter, WordReadingPosition,
};

struct Fixture {
    launcher: Arc<FakeProcessLauncher>,
    files: Arc<FakeFileProbe>,
    apps: Arc<FakeAppProbe>,
    restorer: Arc<FakeOfficePositionRestorer>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            launcher: Arc::new(FakeProcessLauncher::new()),
            files: Arc::new(FakeFileProbe::new()),
            apps: Arc::new(FakeAppProbe::new()),
            restorer: Arc::new(FakeOfficePositionRestorer::new()),
        }
    }

    fn word(&self) -> WordAdapter {
        WordAdapter::new(
            self.launcher.clone(),
            self.files.clone(),
            self.apps.clone(),
            self.restorer.clone(),
        )
    }

    fn excel(&self) -> ExcelAdapter {
        ExcelAdapter::new(
            self.launcher.clone(),
            self.files.clone(),
            self.apps.clone(),
            self.restorer.clone(),
        )
    }

    fn powerpoint(&self) -> PowerPointAdapter {
        PowerPointAdapter::new(
            self.launcher.clone(),
            self.files.clone(),
            self.apps.clone(),
            self.restorer.clone(),
        )
    }
}

fn args(request: &LaunchRequest) -> Vec<String> {
    request
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn plan(items: Vec<RestorePlanItem>) -> RestorePlan {
    RestorePlan {
        id: "plan-office".to_owned(),
        created_at: ts(),
        items,
        warnings: Vec::new(),
    }
}

fn confirmation(approved: Vec<String>) -> RestoreConfirmation {
    RestoreConfirmation {
        plan_id: "plan-office".to_owned(),
        approved_item_ids: approved,
        confirmed_at: ts(),
        second_confirmation: false,
    }
}

fn run_engine_roundtrip(
    fixture: &Fixture,
    adapter: Arc<dyn RestoreAdapter>,
    observation: Observation,
    expected_app: OfficeApp,
    expected_position: OfficePosition,
    expected_suite: OfficeSuite,
    expected_executable: PathBuf,
) {
    let engine = RestoreEngine::new(vec![adapter]);
    let plan = engine.build_plan(std::slice::from_ref(&observation));
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    assert!(plan.items[0].id.starts_with("restore-plan-"));
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .is_some_and(|state| state.contains(expected_suite.display_name())));
    assert!(plan.items[0]
        .proposed_action
        .contains(expected_suite.display_name()));
    assert_eq!(
        fixture.launcher.call_count(),
        0,
        "preview launched a process"
    );
    assert!(
        fixture.restorer.requests().is_empty(),
        "preview restored a position"
    );

    let report = engine
        .confirm(&plan, engine_confirmation(&plan))
        .expect("confirmed engine restore");
    assert_eq!(
        report.results[0].status,
        RestoreStatus::Succeeded,
        "{report:?}"
    );
    assert_eq!(fixture.launcher.call_count(), 1);
    let launches = fixture.launcher.requests();
    assert_eq!(launches[0].program, expected_executable);
    assert_eq!(
        args(&launches[0]),
        vec![expected_executable_document(&observation)]
    );
    let requests = fixture.restorer.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].app, expected_app);
    assert_eq!(requests[0].suite, expected_suite);
    assert_eq!(requests[0].executable, expected_executable);
    assert_eq!(requests[0].position, expected_position);

    assert!(
        engine.confirm(&plan, engine_confirmation(&plan)).is_err(),
        "a confirmed plan must remain single-use"
    );
    assert_eq!(fixture.launcher.call_count(), 1);
    assert_eq!(fixture.restorer.requests().len(), 1);
}

fn expected_executable_document(observation: &Observation) -> String {
    observation
        .restore
        .as_ref()
        .expect("Office observation has restore target")
        .value
        .clone()
}

fn engine_confirmation(plan: &RestorePlan) -> RestoreConfirmation {
    RestoreConfirmation {
        plan_id: plan.id.clone(),
        approved_item_ids: plan
            .items
            .iter()
            .filter(|item| item.disposition == RestoreDisposition::Reopenable)
            .map(|item| item.id.clone())
            .collect(),
        confirmed_at: chrono::Utc::now(),
        second_confirmation: false,
    }
}

#[test]
fn word_preview_compares_version_and_restores_reading_position() {
    let fixture = Fixture::new();
    let document = document_path("review.docx");
    let exe = PathBuf::from(r"C:\Fake\Office\WINWORD.EXE");
    let metadata = FileMetadata::file(1_024, Some(1_700_000_000_000)).with_hash("sha256:word-aaa");
    fixture.files.insert(document.clone(), metadata.clone());
    fixture
        .apps
        .insert_installed("word", exe.clone(), Some("16.0.12345"));
    fixture
        .restorer
        .set_support(OfficeApp::Word, CapabilitySupport::Supported);
    fixture.restorer.set_success(OfficeApp::Word, true);
    let position = WordReadingPosition {
        page: Some(3),
        paragraph: Some(12),
        offset: Some(4),
        scroll_percent: Some(55.5),
    };
    let observation = build_office_observation(
        OfficeObservationSpec::new(
            "office-word-1",
            "device-synthetic",
            OfficeApp::Word,
            document.clone(),
            ts(),
        )
        .with_position(OfficePosition::Word(position.clone()))
        .with_file_metadata(metadata)
        .with_app_version("16.0.12345"),
    )
    .unwrap();
    let adapter = fixture.word();
    assert!(adapter.can_handle(&observation));
    let capabilities = adapter.capabilities();
    assert_eq!(capabilities.record, CapabilitySupport::Supported);
    assert_eq!(capabilities.search, CapabilitySupport::Partial);
    assert_eq!(capabilities.reopen, CapabilitySupport::Supported);
    assert_eq!(capabilities.locate, CapabilitySupport::Supported);
    let notes = capabilities.notes.as_deref().unwrap();
    assert!(notes.contains("16.0.12345"));
    assert!(notes.contains("supported"));

    let item = adapter.preview(&observation).unwrap();
    assert_eq!(item.adapter_id, "word");
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    assert!(item.reason.is_none());
    let diff = item.version_diff.as_ref().unwrap();
    assert!(!diff.changed);
    assert!(diff.previous.is_some());
    assert!(diff.current.is_some());
    let state = item.current_state.as_deref().unwrap();
    assert!(state.contains(document.to_str().unwrap()));
    assert!(state.contains("Word reading position"));
    assert!(state.contains("Locate: Supported"));
    assert_eq!(fixture.launcher.call_count(), 0);

    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation(vec![item.id.clone()]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Succeeded);
    assert!(results[0].verified);
    assert!(results[0].message.contains("location verified"));
    let request = &fixture.launcher.requests()[0];
    assert_eq!(request.program, exe);
    assert_eq!(args(request), vec![document.to_string_lossy().into_owned()]);
    let restore_requests = fixture.restorer.requests();
    assert_eq!(restore_requests.len(), 1);
    assert_eq!(restore_requests[0].app, OfficeApp::Word);
    assert_eq!(restore_requests[0].document, document);
    assert_eq!(restore_requests[0].position, OfficePosition::Word(position));
    assert!(restore_requests[0].process_id.is_some());
    let verified = adapters[0].verify(&item).unwrap();
    assert!(verified.verified);
}

#[test]
fn excel_changed_workbook_reopens_current_version_and_restores_sheet_cell() {
    let fixture = Fixture::new();
    let document = document_path("budget.xlsx");
    let exe = PathBuf::from(r"C:\Fake\Office\EXCEL.EXE");
    let historical = FileMetadata::file(500, Some(1_000));
    let current = FileMetadata::file(700, Some(2_000)).with_hash("sha256:excel-new");
    fixture.files.insert(document.clone(), current);
    fixture
        .apps
        .insert_installed("excel", exe.clone(), Some("16.0.20000"));
    fixture
        .restorer
        .set_support(OfficeApp::Excel, CapabilitySupport::Partial);
    fixture.restorer.set_success(OfficeApp::Excel, true);
    let observation = build_office_observation(
        OfficeObservationSpec::new(
            "office-excel-changed",
            "device-synthetic",
            OfficeApp::Excel,
            document.clone(),
            ts(),
        )
        .with_position(OfficePosition::Excel {
            sheet: "Budget".to_owned(),
            cell: "B7".to_owned(),
        })
        .with_file_metadata(historical)
        .with_app_version("16.0.20000"),
    )
    .unwrap();
    let adapter = fixture.excel();
    let item = adapter.preview(&observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    let diff = item.version_diff.as_ref().unwrap();
    assert!(diff.changed);
    assert!(diff.previous.as_ref().unwrap().value.contains("size=500"));
    assert!(diff.current.as_ref().unwrap().value.contains("size=700"));
    assert!(diff
        .summary
        .contains("current version will be opened without modification"));
    assert!(item.proposed_action.contains("current version"));
    assert!(!item
        .proposed_action
        .to_ascii_lowercase()
        .contains("rollback"));
    assert_eq!(fixture.launcher.call_count(), 0);

    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation(vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Succeeded);
    assert!(results[0].verified);
    let requests = fixture.launcher.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].program, exe);
    assert_eq!(
        args(&requests[0]),
        vec![document.to_string_lossy().into_owned()]
    );
    assert!(!args(&requests[0])
        .iter()
        .any(|arg| arg.contains("restore") || arg.contains("overwrite")));
    let restore_requests = fixture.restorer.requests();
    assert_eq!(restore_requests.len(), 1);
    assert_eq!(
        restore_requests[0].position,
        OfficePosition::Excel {
            sheet: "Budget".to_owned(),
            cell: "B7".to_owned(),
        }
    );
}

#[test]
fn powerpoint_supported_slide_restore_is_verified() {
    let fixture = Fixture::new();
    let document = document_path("roadmap.pptx");
    fixture.files.insert_file(document.clone(), 900, Some(42));
    fixture.apps.insert_installed(
        "powerpoint",
        r"C:\Fake\Office\POWERPNT.EXE",
        Some("16.0.30000"),
    );
    fixture
        .restorer
        .set_support(OfficeApp::PowerPoint, CapabilitySupport::Supported);
    fixture.restorer.set_success(OfficeApp::PowerPoint, true);
    let observation = build_office_observation(
        OfficeObservationSpec::new(
            "office-ppt-1",
            "device-synthetic",
            OfficeApp::PowerPoint,
            document.clone(),
            ts(),
        )
        .with_position(OfficePosition::PowerPoint { slide: 5 })
        .with_file_metadata(FileMetadata::file(900, Some(42)))
        .with_app_version("16.0.30000"),
    )
    .unwrap();
    let adapter = fixture.powerpoint();
    let item = adapter.preview(&observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    assert!(!item.version_diff.as_ref().unwrap().changed);
    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation(vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Succeeded);
    assert!(results[0].verified);
    let restore_requests = fixture.restorer.requests();
    assert_eq!(
        restore_requests[0].position,
        OfficePosition::PowerPoint { slide: 5 }
    );
}

#[test]
fn powerpoint_without_locator_reopens_degraded_without_claiming_location() {
    let fixture = Fixture::new();
    let document = document_path("degraded.pptx");
    fixture.files.insert_file(document.clone(), 800, Some(100));
    fixture.apps.insert_installed(
        "powerpoint",
        r"C:\Fake\Office\POWERPNT.EXE",
        Some("16.0.30001"),
    );
    let observation = build_office_observation(
        OfficeObservationSpec::new(
            "office-ppt-degraded",
            "device-synthetic",
            OfficeApp::PowerPoint,
            document.clone(),
            ts(),
        )
        .with_position(OfficePosition::PowerPoint { slide: 8 })
        .with_file_metadata(FileMetadata::file(800, Some(100))),
    )
    .unwrap();
    let adapter = fixture.powerpoint();
    assert_eq!(
        adapter.capabilities().locate,
        CapabilitySupport::Unsupported
    );
    let item = adapter.preview(&observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    let reason = item.reason.as_deref().unwrap();
    assert!(reason.contains("Degraded"));
    assert!(reason.contains("Unsupported"));
    assert!(reason.contains("will not be restored"));
    let state = item.current_state.as_deref().unwrap();
    assert!(state.contains("Locate: Unsupported"));
    assert!(state.contains("PowerPoint slide 8"));
    assert_eq!(fixture.launcher.call_count(), 0);

    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation(vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Succeeded);
    assert!(!results[0].verified);
    assert!(results[0].message.contains("position was not restored"));
    assert!(results[0].message.contains("degraded"));
    assert!(results[0].message.contains("location not verified"));
    assert_eq!(fixture.launcher.call_count(), 1);
    assert_eq!(fixture.restorer.requests().len(), 0);
}

#[test]
fn missing_uninstalled_and_cancel_scenarios_never_launch() {
    let document = document_path("missing.docx");
    let missing_fixture = Fixture::new();
    missing_fixture
        .apps
        .insert_installed("word", r"C:\Fake\Office\WINWORD.EXE", Some("16.0.1"));
    let missing_observation = build_office_observation(
        OfficeObservationSpec::new(
            "office-missing",
            "device-synthetic",
            OfficeApp::Word,
            document.clone(),
            ts(),
        )
        .with_position(OfficePosition::Word(WordReadingPosition::page(2)))
        .with_file_metadata(FileMetadata::file(321, Some(999))),
    )
    .unwrap();
    let adapter = missing_fixture.word();
    let item = adapter.preview(&missing_observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Unavailable);
    assert!(item.reason.as_deref().unwrap().contains("missing"));
    let diff = item.version_diff.as_ref().unwrap();
    assert!(diff.changed);
    assert!(diff.current.is_none());
    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation(vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Skipped);
    assert_eq!(missing_fixture.launcher.call_count(), 0);

    let uninstalled_fixture = Fixture::new();
    let uninstalled_document = document_path("uninstalled.xlsx");
    uninstalled_fixture
        .files
        .insert_file(uninstalled_document.clone(), 444, Some(555));
    let uninstalled = build_office_observation(
        OfficeObservationSpec::new(
            "office-uninstalled",
            "device-synthetic",
            OfficeApp::Excel,
            uninstalled_document,
            ts(),
        )
        .with_position(OfficePosition::Excel {
            sheet: "Sheet1".to_owned(),
            cell: "A1".to_owned(),
        })
        .with_file_metadata(FileMetadata::file(444, Some(555))),
    )
    .unwrap();
    let adapter = uninstalled_fixture.excel();
    let item = adapter.preview(&uninstalled).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Unavailable);
    assert!(item.reason.as_deref().unwrap().contains("not installed"));
    assert!(item.version_diff.is_some());
    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation(vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(uninstalled_fixture.launcher.call_count(), 0);

    let cancel_fixture = Fixture::new();
    let cancel_document = document_path("cancel.pptx");
    cancel_fixture
        .files
        .insert_file(cancel_document.clone(), 600, Some(777));
    cancel_fixture.apps.insert_installed(
        "powerpoint",
        r"C:\Fake\Office\POWERPNT.EXE",
        Some("16.0.3"),
    );
    let cancel_observation = build_office_observation(
        OfficeObservationSpec::new(
            "office-cancel",
            "device-synthetic",
            OfficeApp::PowerPoint,
            cancel_document,
            ts(),
        )
        .with_position(OfficePosition::PowerPoint { slide: 2 })
        .with_file_metadata(FileMetadata::file(600, Some(777))),
    )
    .unwrap();
    let adapter = cancel_fixture.powerpoint();
    let item = adapter.preview(&cancel_observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    let preview_plan = plan(vec![item.clone()]);
    let cancelled = confirmation(Vec::new());
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &cancelled, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Skipped);
    assert_eq!(cancel_fixture.launcher.call_count(), 0);
    assert!(cancel_fixture.launcher.requests().is_empty());
}

#[test]
fn position_restore_failure_is_reported_as_partial_and_unverified() {
    let fixture = Fixture::new();
    let document = document_path("partial.docx");
    fixture.files.insert_file(document.clone(), 250, Some(10));
    fixture
        .apps
        .insert_installed("word", r"C:\Fake\Office\WINWORD.EXE", Some("16.0.1"));
    fixture
        .restorer
        .set_support(OfficeApp::Word, CapabilitySupport::Supported);
    fixture
        .restorer
        .set_failure(OfficeApp::Word, "simulated locator failure");
    let observation = build_office_observation(
        OfficeObservationSpec::new(
            "office-partial",
            "device-synthetic",
            OfficeApp::Word,
            document.clone(),
            ts(),
        )
        .with_position(OfficePosition::Word(WordReadingPosition::page(4)))
        .with_file_metadata(FileMetadata::file(250, Some(10))),
    )
    .unwrap();
    let adapter = fixture.word();
    let item = adapter.preview(&observation).unwrap();
    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation(vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Failed);
    assert!(!results[0].verified);
    assert!(results[0].message.contains("Partial restore"));
    assert!(results[0].message.contains("location was not verified"));
    assert_eq!(fixture.launcher.call_count(), 1);
    assert_eq!(
        args(&fixture.launcher.requests()[0]),
        vec![document.to_string_lossy().into_owned()]
    );
    assert_eq!(fixture.restorer.requests().len(), 1);
}

#[test]
fn unverified_position_outcome_never_claims_location_verification() {
    let fixture = Fixture::new();
    let document = document_path("unverified.pptx");
    fixture.files.insert_file(document.clone(), 350, Some(20));
    fixture
        .apps
        .insert_installed("powerpoint", r"C:\Fake\Office\POWERPNT.EXE", Some("16.0.2"));
    fixture
        .restorer
        .set_support(OfficeApp::PowerPoint, CapabilitySupport::Supported);
    fixture.restorer.set_outcome(
        OfficeApp::PowerPoint,
        false,
        Some("powerpoint_slide_out_of_range"),
    );
    let observation = build_office_observation(
        OfficeObservationSpec::new(
            "office-unverified",
            "device-synthetic",
            OfficeApp::PowerPoint,
            document,
            ts(),
        )
        .with_position(OfficePosition::PowerPoint { slide: 9 })
        .with_file_metadata(FileMetadata::file(350, Some(20))),
    )
    .unwrap();
    let adapter = fixture.powerpoint();
    let item = adapter.preview(&observation).unwrap();
    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation(vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Succeeded);
    assert!(!results[0].verified);
    assert!(results[0].message.contains("not independently verified"));
    assert!(results[0]
        .message
        .contains("readback status: powerpoint_slide_out_of_range"));
    assert_eq!(fixture.launcher.call_count(), 1);
    assert_eq!(fixture.restorer.requests().len(), 1);
}

#[test]
fn invalid_position_and_wrong_document_type_are_degraded_or_unavailable() {
    let fixture = Fixture::new();
    let document = document_path("invalid-position.xlsx");
    fixture.files.insert_file(document.clone(), 400, Some(30));
    fixture
        .apps
        .insert_installed("excel", r"C:\Fake\Office\EXCEL.EXE", Some("16.0.2"));
    fixture
        .restorer
        .set_support(OfficeApp::Excel, CapabilitySupport::Supported);
    let mut observation = build_office_observation(
        OfficeObservationSpec::new(
            "office-invalid-pos",
            "device-synthetic",
            OfficeApp::Excel,
            document.clone(),
            ts(),
        )
        .with_position(OfficePosition::Excel {
            sheet: "Budget".to_owned(),
            cell: "B7".to_owned(),
        })
        .with_file_metadata(FileMetadata::file(400, Some(30))),
    )
    .unwrap();
    observation.restore.as_mut().unwrap().position =
        Some(serde_json::json!({"sheet": "Budget", "cell": "NOT_A_CELL"}));
    let adapter = fixture.excel();
    let item = adapter.preview(&observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    let reason = item.reason.as_deref().unwrap();
    assert!(reason.contains("Degraded"));
    assert!(reason.contains("invalid"));
    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation(vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    let results = execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(results[0].status, RestoreStatus::Succeeded);
    assert!(!results[0].verified);
    assert_eq!(fixture.launcher.call_count(), 1);
    assert_eq!(fixture.restorer.requests().len(), 0);

    let mismatch_fixture = Fixture::new();
    let mismatch_document = document_path("actually-excel.xlsx");
    mismatch_fixture
        .files
        .insert_file(mismatch_document.clone(), 100, Some(1));
    mismatch_fixture
        .apps
        .insert_installed("word", r"C:\Fake\Office\WINWORD.EXE", Some("16.0.2"));
    let mismatch = build_office_observation(
        OfficeObservationSpec::new(
            "office-wrong-type",
            "device-synthetic",
            OfficeApp::Word,
            mismatch_document,
            ts(),
        )
        .with_file_metadata(FileMetadata::file(100, Some(1))),
    )
    .unwrap();
    let adapter = mismatch_fixture.word();
    let item = adapter.preview(&mismatch).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Unavailable);
    assert!(item
        .reason
        .as_deref()
        .unwrap()
        .contains("does not match Word"));
    let preview_plan = plan(vec![item.clone()]);
    let approved = confirmation(vec![item.id]);
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![Box::new(adapter)];
    execute_confirmed(&preview_plan, &approved, &adapters);
    assert_eq!(mismatch_fixture.launcher.call_count(), 0);
}

#[test]
fn restore_engine_confirms_word_excel_and_powerpoint_once_with_normalized_item_ids() {
    let word = Fixture::new();
    let word_document = document_path("engine-review.docx");
    let word_metadata =
        FileMetadata::file(2_048, Some(1_700_000_000_000)).with_hash("sha256:word-engine");
    word.files
        .insert(word_document.clone(), word_metadata.clone());
    word.apps
        .insert_installed("word", r"C:\Fake\Office\WINWORD.EXE", Some("16.0.1"));
    word.restorer
        .set_support(OfficeApp::Word, CapabilitySupport::Supported);
    word.restorer.set_success(OfficeApp::Word, true);
    let word_position = OfficePosition::Word(WordReadingPosition::page(4));
    let word_observation = build_office_observation(
        OfficeObservationSpec::new(
            "engine-word",
            "device-synthetic",
            OfficeApp::Word,
            word_document,
            ts(),
        )
        .with_position(word_position.clone())
        .with_file_metadata(word_metadata)
        .with_app_version("16.0.1"),
    )
    .unwrap();
    run_engine_roundtrip(
        &word,
        Arc::new(word.word()),
        word_observation,
        OfficeApp::Word,
        word_position,
        OfficeSuite::Microsoft,
        PathBuf::from(r"C:\Fake\Office\WINWORD.EXE"),
    );

    let excel = Fixture::new();
    let excel_document = document_path("engine-budget.xlsx");
    let excel_metadata =
        FileMetadata::file(3_096, Some(1_700_000_001_000)).with_hash("sha256:excel-engine");
    excel
        .files
        .insert(excel_document.clone(), excel_metadata.clone());
    excel
        .apps
        .insert_installed("excel", r"C:\Fake\Office\EXCEL.EXE", Some("16.0.2"));
    excel
        .restorer
        .set_support(OfficeApp::Excel, CapabilitySupport::Supported);
    excel.restorer.set_success(OfficeApp::Excel, true);
    let excel_position = OfficePosition::Excel {
        sheet: "Plan".to_owned(),
        cell: "C12".to_owned(),
    };
    let excel_observation = build_office_observation(
        OfficeObservationSpec::new(
            "engine-excel",
            "device-synthetic",
            OfficeApp::Excel,
            excel_document,
            ts(),
        )
        .with_position(excel_position.clone())
        .with_file_metadata(excel_metadata)
        .with_app_version("16.0.2"),
    )
    .unwrap();
    run_engine_roundtrip(
        &excel,
        Arc::new(excel.excel()),
        excel_observation,
        OfficeApp::Excel,
        excel_position,
        OfficeSuite::Microsoft,
        PathBuf::from(r"C:\Fake\Office\EXCEL.EXE"),
    );

    let powerpoint = Fixture::new();
    let powerpoint_document = document_path("engine-story.pptx");
    let powerpoint_metadata =
        FileMetadata::file(4_096, Some(1_700_000_002_000)).with_hash("sha256:ppt-engine");
    powerpoint
        .files
        .insert(powerpoint_document.clone(), powerpoint_metadata.clone());
    powerpoint
        .apps
        .insert_installed("powerpoint", r"C:\Fake\Office\POWERPNT.EXE", Some("16.0.3"));
    powerpoint
        .restorer
        .set_support(OfficeApp::PowerPoint, CapabilitySupport::Supported);
    powerpoint.restorer.set_success(OfficeApp::PowerPoint, true);
    let powerpoint_position = OfficePosition::PowerPoint { slide: 7 };
    let powerpoint_observation = build_office_observation(
        OfficeObservationSpec::new(
            "engine-powerpoint",
            "device-synthetic",
            OfficeApp::PowerPoint,
            powerpoint_document,
            ts(),
        )
        .with_position(powerpoint_position.clone())
        .with_file_metadata(powerpoint_metadata)
        .with_app_version("16.0.3"),
    )
    .unwrap();
    run_engine_roundtrip(
        &powerpoint,
        Arc::new(powerpoint.powerpoint()),
        powerpoint_observation,
        OfficeApp::PowerPoint,
        powerpoint_position,
        OfficeSuite::Microsoft,
        PathBuf::from(r"C:\Fake\Office\POWERPNT.EXE"),
    );
}

#[test]
fn engine_cancel_and_changed_target_never_launch_after_preview() {
    let cancelled = Fixture::new();
    let cancelled_document = document_path("cancelled.docx");
    let cancelled_metadata = FileMetadata::file(512, Some(1_700_000_010_000));
    cancelled
        .files
        .insert(cancelled_document.clone(), cancelled_metadata.clone());
    cancelled
        .apps
        .insert_installed("word", r"C:\Fake\Office\WINWORD.EXE", Some("16.0.1"));
    cancelled
        .restorer
        .set_support(OfficeApp::Word, CapabilitySupport::Supported);
    let cancelled_observation = build_office_observation(
        OfficeObservationSpec::new(
            "cancel-word",
            "device-synthetic",
            OfficeApp::Word,
            cancelled_document,
            ts(),
        )
        .with_position(OfficePosition::Word(WordReadingPosition::page(2)))
        .with_file_metadata(cancelled_metadata)
        .with_app_version("16.0.1"),
    )
    .unwrap();
    let engine = RestoreEngine::new(vec![Arc::new(cancelled.word())]);
    let plan = engine.build_plan(&[cancelled_observation]);
    engine.cancel_plan(&plan).unwrap();
    assert!(engine.confirm(&plan, engine_confirmation(&plan)).is_err());
    assert_eq!(cancelled.launcher.call_count(), 0);
    assert!(cancelled.restorer.requests().is_empty());

    let changed = Fixture::new();
    let changed_document = document_path("changed.xlsx");
    let changed_metadata = FileMetadata::file(1_024, Some(1_700_000_020_000));
    changed
        .files
        .insert(changed_document.clone(), changed_metadata.clone());
    changed
        .apps
        .insert_installed("excel", r"C:\Fake\Office\EXCEL.EXE", Some("16.0.2"));
    changed
        .restorer
        .set_support(OfficeApp::Excel, CapabilitySupport::Supported);
    let changed_observation = build_office_observation(
        OfficeObservationSpec::new(
            "changed-excel",
            "device-synthetic",
            OfficeApp::Excel,
            changed_document.clone(),
            ts(),
        )
        .with_position(OfficePosition::Excel {
            sheet: "Budget".to_owned(),
            cell: "D9".to_owned(),
        })
        .with_file_metadata(changed_metadata)
        .with_app_version("16.0.2"),
    )
    .unwrap();
    let engine = RestoreEngine::new(vec![Arc::new(changed.excel())]);
    let plan = engine.build_plan(&[changed_observation]);
    assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
    changed
        .files
        .insert(changed_document, FileMetadata::missing());
    let report = engine
        .confirm(&plan, engine_confirmation(&plan))
        .expect("missing target should be reported, not panic");
    assert_eq!(report.results[0].status, RestoreStatus::Skipped);
    assert_eq!(changed.launcher.call_count(), 0);
    assert!(changed.restorer.requests().is_empty());
}

#[test]
fn wps_word_excel_and_powerpoint_launch_exact_executables_and_confirm_once() {
    let word = Fixture::new();
    let word_document = document_path("wps-report.docx");
    let word_metadata = FileMetadata::file(1_024, Some(1_700_000_100_000));
    let word_executable = PathBuf::from(r"C:\Synthetic\WPS Office\12.1.0.30323\office6\wps.exe");
    word.files
        .insert(word_document.clone(), word_metadata.clone());
    word.apps.insert_installed_in_suite(
        "word",
        word_executable.clone(),
        Some("12.1.0.30323"),
        OfficeSuite::Wps,
    );
    word.restorer
        .set_support(OfficeApp::Word, CapabilitySupport::Supported);
    word.restorer.set_success(OfficeApp::Word, true);
    let word_position = OfficePosition::Word(WordReadingPosition::page(5));
    let word_observation = build_office_observation(
        OfficeObservationSpec::new(
            "wps-word",
            "device-synthetic",
            OfficeApp::Word,
            word_document,
            ts(),
        )
        .with_position(word_position.clone())
        .with_file_metadata(word_metadata)
        .with_app_version("12.1.0.30323"),
    )
    .unwrap();
    run_engine_roundtrip(
        &word,
        Arc::new(word.word()),
        word_observation,
        OfficeApp::Word,
        word_position,
        OfficeSuite::Wps,
        word_executable,
    );

    let excel = Fixture::new();
    let excel_document = document_path("wps-budget.xlsx");
    let excel_metadata = FileMetadata::file(2_048, Some(1_700_000_101_000));
    let excel_executable = PathBuf::from(r"C:\Synthetic\WPS Office\12.1.0.30323\office6\et.exe");
    excel
        .files
        .insert(excel_document.clone(), excel_metadata.clone());
    excel.apps.insert_installed_in_suite(
        "excel",
        excel_executable.clone(),
        Some("12.1.0.30323"),
        OfficeSuite::Wps,
    );
    excel
        .restorer
        .set_support(OfficeApp::Excel, CapabilitySupport::Supported);
    excel.restorer.set_success(OfficeApp::Excel, true);
    let excel_position = OfficePosition::Excel {
        sheet: "Plan".to_owned(),
        cell: "D11".to_owned(),
    };
    let excel_observation = build_office_observation(
        OfficeObservationSpec::new(
            "wps-excel",
            "device-synthetic",
            OfficeApp::Excel,
            excel_document,
            ts(),
        )
        .with_position(excel_position.clone())
        .with_file_metadata(excel_metadata)
        .with_app_version("12.1.0.30323"),
    )
    .unwrap();
    run_engine_roundtrip(
        &excel,
        Arc::new(excel.excel()),
        excel_observation,
        OfficeApp::Excel,
        excel_position,
        OfficeSuite::Wps,
        excel_executable,
    );

    let powerpoint = Fixture::new();
    let powerpoint_document = document_path("wps-deck.pptx");
    let powerpoint_metadata = FileMetadata::file(3_072, Some(1_700_000_102_000));
    let powerpoint_executable =
        PathBuf::from(r"C:\Synthetic\WPS Office\12.1.0.30323\office6\wpp.exe");
    powerpoint
        .files
        .insert(powerpoint_document.clone(), powerpoint_metadata.clone());
    powerpoint.apps.insert_installed_in_suite(
        "powerpoint",
        powerpoint_executable.clone(),
        Some("12.1.0.30323"),
        OfficeSuite::Wps,
    );
    powerpoint
        .restorer
        .set_support(OfficeApp::PowerPoint, CapabilitySupport::Supported);
    powerpoint.restorer.set_success(OfficeApp::PowerPoint, true);
    let powerpoint_position = OfficePosition::PowerPoint { slide: 9 };
    let powerpoint_observation = build_office_observation(
        OfficeObservationSpec::new(
            "wps-powerpoint",
            "device-synthetic",
            OfficeApp::PowerPoint,
            powerpoint_document,
            ts(),
        )
        .with_position(powerpoint_position.clone())
        .with_file_metadata(powerpoint_metadata)
        .with_app_version("12.1.0.30323"),
    )
    .unwrap();
    run_engine_roundtrip(
        &powerpoint,
        Arc::new(powerpoint.powerpoint()),
        powerpoint_observation,
        OfficeApp::PowerPoint,
        powerpoint_position,
        OfficeSuite::Wps,
        powerpoint_executable,
    );
}

#[test]
fn wps_position_readback_is_required_before_claiming_location_success() {
    let fixture = Fixture::new();
    let document = document_path("wps-unverified.xlsx");
    let metadata = FileMetadata::file(1_536, Some(1_700_000_110_000));
    let executable = PathBuf::from(r"C:\Synthetic\WPS Office\12.1.0.30323\office6\et.exe");
    fixture.files.insert(document.clone(), metadata.clone());
    fixture.apps.insert_installed_in_suite(
        "excel",
        executable.clone(),
        Some("12.1.0.30323"),
        OfficeSuite::Wps,
    );
    fixture
        .restorer
        .set_support(OfficeApp::Excel, CapabilitySupport::Partial);
    fixture.restorer.set_success(OfficeApp::Excel, false);
    fixture
        .restorer
        .set_document_open_baseline(OfficeDocumentOpenBaseline::KnownClosed);
    let position = OfficePosition::Excel {
        sheet: "MissingSheet".to_owned(),
        cell: "Z99".to_owned(),
    };
    let observation = build_office_observation(
        OfficeObservationSpec::new(
            "wps-unverified",
            "device-synthetic",
            OfficeApp::Excel,
            document,
            ts(),
        )
        .with_position(position.clone())
        .with_file_metadata(metadata)
        .with_app_version("12.1.0.30323"),
    )
    .unwrap();
    let engine = RestoreEngine::new(vec![Arc::new(fixture.excel())]);
    let plan = engine.build_plan(&[observation]);
    assert!(plan.items[0]
        .current_state
        .as_deref()
        .unwrap()
        .contains("Locate: Partial"));
    let report = engine.confirm(&plan, engine_confirmation(&plan)).unwrap();
    assert_eq!(report.results[0].status, RestoreStatus::Succeeded);
    assert!(!report.results[0].verified);
    assert!(report.results[0]
        .message
        .contains("location was not independently verified"));
    assert!(report.results[0].message.contains("version 12.1.0.30323"));
    assert_eq!(fixture.launcher.requests()[0].program, executable);
    let requests = fixture.restorer.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].suite, OfficeSuite::Wps);
    assert_eq!(requests[0].position, position);
    assert_eq!(
        requests[0].application_version.as_deref(),
        Some("12.1.0.30323")
    );
    assert!(requests[0].process_id.is_some());
    assert!(requests[0].process_creation_time_100ns.is_some());
    assert!(requests[0].handoff_allowed);
}

#[test]
fn office_suite_identity_mismatch_and_post_preview_switch_never_launch() {
    let mismatched = Fixture::new();
    let document = document_path("suite-mismatch.docx");
    let metadata = FileMetadata::file(512, Some(1_700_000_120_000));
    mismatched.files.insert(document.clone(), metadata.clone());
    mismatched.apps.insert_installed_in_suite(
        "word",
        r"C:\Fake\Office\WINWORD.EXE",
        Some("16.0.1"),
        OfficeSuite::Wps,
    );
    let observation = build_office_observation(
        OfficeObservationSpec::new(
            "suite-mismatch",
            "device-synthetic",
            OfficeApp::Word,
            document.clone(),
            ts(),
        )
        .with_file_metadata(metadata.clone())
        .with_app_version("16.0.1"),
    )
    .unwrap();
    let item = mismatched.word().preview(&observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Unavailable);
    assert!(item
        .reason
        .as_deref()
        .unwrap()
        .contains("does not match the declared Office suite"));
    assert_eq!(mismatched.launcher.call_count(), 0);

    let unknown = Fixture::new();
    unknown.files.insert(document.clone(), metadata.clone());
    unknown.apps.insert(
        "word",
        AppInfo::installed(
            r"C:\Fake\Office\WINWORD.EXE",
            Some("16.0.1".to_owned()),
            Some("fake_probe".to_owned()),
        ),
    );
    let item = unknown.word().preview(&observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Unavailable);
    assert!(item
        .reason
        .as_deref()
        .unwrap()
        .contains("suite identity is unknown"));
    assert_eq!(unknown.launcher.call_count(), 0);

    let invalid_environment = Fixture::new();
    invalid_environment
        .files
        .insert(document.clone(), metadata.clone());
    invalid_environment.apps.fail(
        "word",
        "invalid THENDOCK_OFFICE_SUITE; expected auto, microsoft or wps",
    );
    let item = invalid_environment.word().preview(&observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Unavailable);
    assert!(item
        .reason
        .as_deref()
        .unwrap()
        .contains("THENDOCK_OFFICE_SUITE"));
    assert_eq!(invalid_environment.launcher.call_count(), 0);

    let switched = Fixture::new();
    switched.files.insert(document.clone(), metadata.clone());
    switched
        .apps
        .insert_installed("word", r"C:\Fake\Office\WINWORD.EXE", Some("16.0.1"));
    let adapter = switched.word();
    let first = adapter.preview(&observation).unwrap();
    assert_eq!(first.disposition, RestoreDisposition::Reopenable);
    switched.apps.insert_installed_in_suite(
        "word",
        r"C:\Synthetic\WPS Office\12.1.0.30323\office6\wps.exe",
        Some("12.1.0.30323"),
        OfficeSuite::Wps,
    );
    let second = adapter.preview(&observation).unwrap();
    assert_eq!(second.disposition, RestoreDisposition::Unavailable);
    assert!(second
        .reason
        .as_deref()
        .unwrap()
        .contains("suite changed after preview"));
    let result = adapter.execute(&first).unwrap();
    assert_eq!(result.status, RestoreStatus::Skipped);
    assert_eq!(switched.launcher.call_count(), 0);
    assert!(switched.restorer.requests().is_empty());

    let execute_switch = Fixture::new();
    execute_switch
        .files
        .insert(document.clone(), metadata.clone());
    execute_switch
        .apps
        .insert_installed("word", r"C:\Fake\Office\WINWORD.EXE", Some("16.0.1"));
    let adapter = execute_switch.word();
    let item = adapter.preview(&observation).unwrap();
    assert_eq!(item.disposition, RestoreDisposition::Reopenable);
    execute_switch.apps.insert_installed_in_suite(
        "word",
        r"C:\Synthetic\WPS Office\12.1.0.30323\office6\wps.exe",
        Some("12.1.0.30323"),
        OfficeSuite::Wps,
    );
    let result = adapter.execute(&item).unwrap();
    assert_eq!(result.status, RestoreStatus::Skipped);
    assert!(result
        .message
        .contains("identity changed or became unknown"));
    assert_eq!(execute_switch.launcher.call_count(), 0);
    assert!(execute_switch.restorer.requests().is_empty());

    let version_changed = Fixture::new();
    version_changed
        .files
        .insert(document.clone(), metadata.clone());
    version_changed
        .apps
        .insert_installed("word", r"C:\Fake\Office\WINWORD.EXE", Some("16.0.1"));
    let adapter = version_changed.word();
    let first = adapter.preview(&observation).unwrap();
    assert_eq!(first.disposition, RestoreDisposition::Reopenable);
    version_changed
        .apps
        .insert_installed("word", r"C:\Fake\Office\WINWORD.EXE", Some("16.0.2"));
    let second = adapter.preview(&observation).unwrap();
    assert_eq!(second.disposition, RestoreDisposition::Unavailable);
    assert!(second
        .reason
        .as_deref()
        .unwrap()
        .contains("executable or version changed after preview"));
    let result = adapter.execute(&first).unwrap();
    assert_eq!(result.status, RestoreStatus::Skipped);
    assert_eq!(version_changed.launcher.call_count(), 0);
    assert!(version_changed.restorer.requests().is_empty());
}
