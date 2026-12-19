mod common;

use std::sync::Arc;

use common::{document_path, ts, workspace_dir};
use thendock_core::{
    Capabilities, CapabilitySupport, CoreError, CoreResult, Observation, RestoreAdapter,
    RestoreConfirmation, RestoreDisposition, RestoreItemResult, RestorePlanItem, RestoreStatus,
};
use thendock_terminal_office::testing::{
    FakeAppProbe, FakeFileProbe, FakeOfficePositionRestorer, FakeProcessLauncher,
};
use thendock_terminal_office::{
    build_office_observation, build_terminal_observation, execute_confirmed, preview_plan,
    ExcelAdapter, FileMetadata, OfficeApp, OfficeObservationSpec, OfficePosition,
    PowerShellAdapter, TerminalApp, TerminalObservationSpec, WindowsTerminalAdapter, WordAdapter,
    WordReadingPosition,
};

struct ErrorAdapter;

impl RestoreAdapter for ErrorAdapter {
    fn adapter_id(&self) -> &str {
        "error-adapter"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::unknown()
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        observation.source.adapter == "error-adapter"
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        Ok(RestorePlanItem {
            id: format!("error-adapter:{}", observation.id),
            observation_id: observation.id.clone(),
            adapter_id: self.adapter_id().to_owned(),
            title: "Synthetic failing adapter".to_owned(),
            source_kind: observation.source.kind,
            disposition: RestoreDisposition::Reopenable,
            reason: None,
            proposed_action: "Simulated adapter error for isolation test.".to_owned(),
            current_state: None,
            version_diff: None,
        })
    }

    fn execute(&self, _item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        Err(CoreError::Unavailable("simulated adapter error".to_owned()))
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        Ok(RestoreItemResult {
            item_id: item.id.clone(),
            status: RestoreStatus::Unknown,
            message: "simulated".to_owned(),
            verified: false,
        })
    }
}

#[test]
fn mixed_preview_and_confirmed_execution_isolate_failures_and_cancellation() {
    let launcher = Arc::new(FakeProcessLauncher::new());
    let files = Arc::new(FakeFileProbe::new());
    let apps = Arc::new(FakeAppProbe::new());
    let restorer = Arc::new(FakeOfficePositionRestorer::new());
    launcher.fail_program(r"C:\Fake\Office\WINWORD.EXE", "simulated launch failure");
    restorer.set_support(OfficeApp::Excel, CapabilitySupport::Supported);
    restorer.set_success(OfficeApp::Excel, true);

    let word_missing_doc = document_path("missing.docx");
    let word_failing_doc = document_path("failing.docx");
    let excel_doc = document_path("changed.xlsx");
    let ppt_doc = document_path("no-app.pptx");
    let ps_cwd = workspace_dir("ps-iso");
    let wt_cwd = workspace_dir("wt-remote-iso");
    files.insert_file(word_failing_doc.clone(), 200, Some(20));
    files.insert(excel_doc.clone(), FileMetadata::file(300, Some(30)));
    files.insert_file(ppt_doc.clone(), 400, Some(40));
    files.insert_dir(ps_cwd.clone(), None);
    files.insert_dir(wt_cwd.clone(), None);
    apps.insert_installed("word", r"C:\Fake\Office\WINWORD.EXE", Some("16.0.1"));
    apps.insert_installed("excel", r"C:\Fake\Office\EXCEL.EXE", Some("16.0.2"));
    apps.insert_installed("powershell", r"C:\Fake\PowerShell\pwsh.exe", Some("7.4.6"));
    apps.insert_installed(
        "windows-terminal",
        r"C:\Fake\WindowsTerminal\wt.exe",
        Some("1.22.0"),
    );

    let mut error_observation = build_terminal_observation(TerminalObservationSpec::new(
        "error-item",
        "device-synthetic",
        TerminalApp::PowerShell,
        ps_cwd.clone(),
        ts(),
    ))
    .unwrap();
    error_observation.source.adapter = "error-adapter".to_owned();
    let word_missing = build_office_observation(
        OfficeObservationSpec::new(
            "word-missing",
            "device-synthetic",
            OfficeApp::Word,
            word_missing_doc,
            ts(),
        )
        .with_position(OfficePosition::Word(WordReadingPosition::page(1)))
        .with_file_metadata(FileMetadata::file(200, Some(10))),
    )
    .unwrap();
    let word_failing = build_office_observation(
        OfficeObservationSpec::new(
            "word-failing",
            "device-synthetic",
            OfficeApp::Word,
            word_failing_doc,
            ts(),
        )
        .with_position(OfficePosition::Word(WordReadingPosition::page(2)))
        .with_file_metadata(FileMetadata::file(200, Some(20))),
    )
    .unwrap();
    let excel = build_office_observation(
        OfficeObservationSpec::new(
            "excel-valid",
            "device-synthetic",
            OfficeApp::Excel,
            excel_doc,
            ts(),
        )
        .with_position(OfficePosition::Excel {
            sheet: "Budget".to_owned(),
            cell: "B7".to_owned(),
        })
        .with_file_metadata(FileMetadata::file(100, Some(10))),
    )
    .unwrap();
    let powerpoint_missing_app = build_office_observation(
        OfficeObservationSpec::new(
            "ppt-missing-app",
            "device-synthetic",
            OfficeApp::PowerPoint,
            ppt_doc,
            ts(),
        )
        .with_position(OfficePosition::PowerPoint { slide: 2 })
        .with_file_metadata(FileMetadata::file(400, Some(40))),
    )
    .unwrap();
    let powershell = build_terminal_observation(TerminalObservationSpec::new(
        "ps-local",
        "device-synthetic",
        TerminalApp::PowerShell,
        ps_cwd,
        ts(),
    ))
    .unwrap();
    let windows_terminal_remote = build_terminal_observation(
        TerminalObservationSpec::new(
            "wt-remote",
            "device-synthetic",
            TerminalApp::WindowsTerminal,
            wt_cwd,
            ts(),
        )
        .with_remote_target("ssh://deploy@example.test/srv/app"),
    )
    .unwrap();
    let observations = vec![
        error_observation,
        word_missing,
        word_failing,
        excel,
        powerpoint_missing_app,
        powershell,
        windows_terminal_remote,
    ];
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![
        Box::new(ErrorAdapter),
        Box::new(WordAdapter::new(
            launcher.clone(),
            files.clone(),
            apps.clone(),
            restorer.clone(),
        )),
        Box::new(ExcelAdapter::new(
            launcher.clone(),
            files.clone(),
            apps.clone(),
            restorer.clone(),
        )),
        Box::new(thendock_terminal_office::PowerPointAdapter::new(
            launcher.clone(),
            files.clone(),
            apps.clone(),
            restorer.clone(),
        )),
        Box::new(PowerShellAdapter::new(
            launcher.clone(),
            files.clone(),
            apps.clone(),
        )),
        Box::new(WindowsTerminalAdapter::new(
            launcher.clone(),
            files.clone(),
            apps.clone(),
        )),
    ];
    let preview = preview_plan("plan-isolation", ts(), &adapters, &observations);
    assert_eq!(preview.items.len(), 7);
    assert_eq!(launcher.call_count(), 0);
    let dispositions: Vec<_> = preview.items.iter().map(|item| item.disposition).collect();
    assert_eq!(
        dispositions,
        vec![
            RestoreDisposition::Reopenable,
            RestoreDisposition::Unavailable,
            RestoreDisposition::Reopenable,
            RestoreDisposition::Reopenable,
            RestoreDisposition::Unavailable,
            RestoreDisposition::Reopenable,
            RestoreDisposition::ViewOnly,
        ]
    );

    let approved_ids: Vec<String> = preview
        .items
        .iter()
        .take(6)
        .map(|item| item.id.clone())
        .collect();
    let confirmation = RestoreConfirmation {
        plan_id: "plan-isolation".to_owned(),
        approved_item_ids: approved_ids,
        confirmed_at: ts(),
        second_confirmation: false,
    };
    let results = execute_confirmed(&preview, &confirmation, &adapters);
    assert_eq!(results.len(), 7);
    assert_eq!(results[0].status, RestoreStatus::Failed);
    assert!(results[0]
        .message
        .contains("Adapter execution returned an error"));
    assert_eq!(results[1].status, RestoreStatus::Skipped);
    assert_eq!(results[2].status, RestoreStatus::Failed);
    assert!(results[2].message.contains("simulated launch failure"));
    assert_eq!(results[3].status, RestoreStatus::Succeeded);
    assert!(results[3].verified);
    assert_eq!(results[4].status, RestoreStatus::Skipped);
    assert_eq!(results[5].status, RestoreStatus::Succeeded);
    assert!(!results[5].verified);
    assert_eq!(results[6].status, RestoreStatus::Skipped);
    assert!(!results[6].message.is_empty());

    let requests = launcher.requests();
    assert_eq!(requests.len(), 3);
    let programs: Vec<String> = requests
        .iter()
        .map(|request| request.program.to_string_lossy().to_ascii_lowercase())
        .collect();
    assert!(programs[0].ends_with("winword.exe"));
    assert!(programs[1].ends_with("excel.exe"));
    assert!(programs[2].ends_with("pwsh.exe"));
    assert!(!programs.iter().any(|program| program.ends_with("wt.exe")));
    for request in &requests {
        let args: Vec<String> = request
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().to_ascii_lowercase())
            .collect();
        assert!(!args.iter().any(|arg| {
            arg.contains("overwrite") || arg.contains("restore") || arg.contains("rollback")
        }));
    }

    launcher.clear();
    let cancelled = RestoreConfirmation {
        plan_id: "plan-isolation".to_owned(),
        approved_item_ids: Vec::new(),
        confirmed_at: ts(),
        second_confirmation: false,
    };
    let cancelled_results = execute_confirmed(&preview, &cancelled, &adapters);
    assert_eq!(cancelled_results.len(), 7);
    assert!(cancelled_results
        .iter()
        .all(|result| result.status == RestoreStatus::Skipped));
    assert_eq!(launcher.call_count(), 0);

    let mismatched = RestoreConfirmation {
        plan_id: "different-plan".to_owned(),
        approved_item_ids: preview.items.iter().map(|item| item.id.clone()).collect(),
        confirmed_at: ts(),
        second_confirmation: false,
    };
    let mismatched_results = execute_confirmed(&preview, &mismatched, &adapters);
    assert_eq!(mismatched_results.len(), 7);
    assert!(mismatched_results
        .iter()
        .all(|result| result.status == RestoreStatus::Skipped));
    assert_eq!(launcher.call_count(), 0);
}
