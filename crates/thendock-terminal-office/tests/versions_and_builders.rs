mod common;

use std::fs;

use common::{document_path, ts, workspace_dir};
use serde_json::json;
use tempfile::tempdir;
use thendock_core::{CapabilitySupport, SourceKind, VersionEvidence};
use thendock_terminal_office::{
    build_office_observation, build_terminal_observation, compare_file_version,
    file_metadata_version_evidence, parse_office_position, FileMetadata, FileProbe, OfficeApp,
    OfficeObservationSpec, OfficePosition, SystemFileProbe, TerminalApp, TerminalObservationSpec,
    WordReadingPosition,
};

#[test]
fn office_positions_accept_canonical_and_reasonable_alias_forms() {
    let word = parse_office_position(
        OfficeApp::Word,
        &json!({
            "reading_position": {
                "pageNumber": "2",
                "characterOffset": 14,
                "scrollPercent": 37.5
            }
        }),
    )
    .unwrap();
    assert_eq!(
        word,
        OfficePosition::Word(WordReadingPosition {
            page: Some(2),
            paragraph: None,
            offset: Some(14),
            scroll_percent: Some(37.5),
        })
    );
    let canonical_word = OfficePosition::Word(WordReadingPosition {
        page: Some(3),
        paragraph: Some(12),
        offset: Some(4),
        scroll_percent: Some(55.5),
    });
    assert_eq!(
        parse_office_position(OfficeApp::Word, &canonical_word.to_json()).unwrap(),
        canonical_word
    );

    let excel = parse_office_position(
        OfficeApp::Excel,
        &json!({"worksheet": "Summary", "activeCell": "$B$7"}),
    )
    .unwrap();
    assert_eq!(
        excel,
        OfficePosition::Excel {
            sheet: "Summary".to_owned(),
            cell: "$B$7".to_owned(),
        }
    );
    assert!(parse_office_position(
        OfficeApp::Excel,
        &json!({"sheet": "Summary", "cell": "XFE1"})
    )
    .is_err());
    assert!(
        parse_office_position(OfficeApp::Excel, &json!({"sheet": "Summary", "cell": "A0"}))
            .is_err()
    );
    assert!(parse_office_position(
        OfficeApp::Excel,
        &json!({"sheet": "Summary", "cell": "A1:B2"})
    )
    .is_err());
    assert!(parse_office_position(
        OfficeApp::Excel,
        &json!({"sheet": "Bad/Name", "cell": "A1"})
    )
    .is_err());

    assert_eq!(
        parse_office_position(OfficeApp::PowerPoint, &json!(4)).unwrap(),
        OfficePosition::PowerPoint { slide: 4 }
    );
    assert_eq!(
        parse_office_position(OfficeApp::PowerPoint, &json!({"slide": {"number": 3}})).unwrap(),
        OfficePosition::PowerPoint { slide: 3 }
    );
    assert!(parse_office_position(OfficeApp::PowerPoint, &json!({"slide": 0})).is_err());
    assert_eq!(
        parse_office_position(
            OfficeApp::PowerPoint,
            &json!({"sheet": "wrong", "cell": "A1"})
        )
        .unwrap_err()
        .to_string(),
        "position is missing slide"
    );
}

#[test]
fn version_diff_handles_unchanged_changed_hash_unknown_and_file_version() {
    let historical = FileMetadata::file(100, Some(50));
    let previous = file_metadata_version_evidence(&historical, Some(ts()));
    let same = compare_file_version(Some(&previous), &historical, None);
    assert!(!same.changed);
    assert!(same.summary.contains("matches"));

    let changed = FileMetadata::file(101, Some(50));
    let diff = compare_file_version(Some(&previous), &changed, None);
    assert!(diff.changed);
    assert!(diff
        .summary
        .contains("current version will be opened without modification"));

    let current_with_hash = FileMetadata::file(100, Some(50)).with_hash("sha256:new");
    let metadata_only_diff = compare_file_version(Some(&previous), &current_with_hash, None);
    assert!(!metadata_only_diff.changed);

    let hash_previous = VersionEvidence {
        kind: "content_hash".to_owned(),
        value: "sha256:abc".to_owned(),
        detail: None,
        observed_at: Some(ts()),
    };
    assert!(
        !compare_file_version(
            Some(&hash_previous),
            &FileMetadata::file(100, Some(50)).with_hash("sha256:abc"),
            None
        )
        .changed
    );
    let hash_diff = compare_file_version(
        Some(&hash_previous),
        &FileMetadata::file(100, Some(50)).with_hash("sha256:xyz"),
        None,
    );
    assert!(hash_diff.changed);
    assert!(hash_diff.summary.contains("content hash differs"));
    assert!(
        compare_file_version(
            Some(&hash_previous),
            &FileMetadata::file(100, Some(50)),
            None
        )
        .changed
    );

    let no_history = compare_file_version(None, &historical, None);
    assert!(no_history.changed);
    assert!(no_history.previous.is_none());
    assert!(no_history
        .summary
        .contains("No historical version evidence"));

    let file_version_previous = VersionEvidence {
        kind: "file_version".to_owned(),
        value: "16.0.1".to_owned(),
        detail: None,
        observed_at: Some(ts()),
    };
    assert!(
        !compare_file_version(Some(&file_version_previous), &historical, Some("16.0.1")).changed
    );
    assert!(
        compare_file_version(Some(&file_version_previous), &historical, Some("16.0.2")).changed
    );

    let json_previous = VersionEvidence {
        kind: "file_metadata".to_owned(),
        value: r#"{"size":100,"mtime_ms":50}"#.to_owned(),
        detail: None,
        observed_at: None,
    };
    assert!(!compare_file_version(Some(&json_previous), &historical, None).changed);
    assert!(
        compare_file_version(
            Some(&json_previous),
            &FileMetadata::file(100, Some(51)),
            None
        )
        .changed
    );
}

#[test]
fn builders_create_core_observations_and_reject_unsafe_terminal_inputs() {
    let cwd = workspace_dir("builder-project");
    let remote = "ssh://deploy@example.test:2222/srv/app";
    let terminal = build_terminal_observation(
        TerminalObservationSpec::new(
            "terminal-builder-1",
            "device-synthetic",
            TerminalApp::PowerShell,
            cwd.clone(),
            ts(),
        )
        .with_shell("pwsh")
        .with_remote_target(remote)
        .with_title("Synthetic remote workspace")
        .with_app_version("7.4.6"),
    )
    .unwrap();
    assert_eq!(terminal.source.kind, SourceKind::Terminal);
    assert_eq!(terminal.source.adapter, "powershell");
    assert_eq!(terminal.source.version.as_deref(), Some("7.4.6"));
    assert_eq!(terminal.capabilities.reopen, CapabilitySupport::ViewOnly);
    assert_eq!(terminal.capabilities.locate, CapabilitySupport::ViewOnly);
    let restore = terminal.restore.as_ref().unwrap();
    assert_eq!(restore.kind, "directory");
    assert_eq!(restore.value, cwd.to_string_lossy());
    assert_eq!(restore.remote_target.as_deref(), Some(remote));
    assert_eq!(restore.metadata["cwd"], cwd.to_string_lossy().as_ref());
    assert_eq!(restore.metadata["shell"], "pwsh");
    assert_eq!(restore.metadata["remote_target"], remote);
    assert_eq!(terminal.payload["cwd"], cwd.to_string_lossy().as_ref());
    assert_eq!(terminal.payload["shell"], "pwsh");
    assert_eq!(terminal.payload["remote_target"], remote);
    assert_eq!(terminal.version.as_ref().unwrap().kind, "app_version");
    for key in ["command", "commands", "password", "token", "credentials"] {
        assert!(!terminal.payload.as_object().unwrap().contains_key(key));
        assert!(!restore.metadata.as_object().unwrap().contains_key(key));
    }

    let unsafe_remote = build_terminal_observation(
        TerminalObservationSpec::new(
            "unsafe-remote",
            "device-synthetic",
            TerminalApp::PowerShell,
            cwd.clone(),
            ts(),
        )
        .with_remote_target("ssh://deploy:TOPSECRET@example.test/app"),
    )
    .unwrap_err();
    assert!(!unsafe_remote.to_string().contains("TOPSECRET"));
    assert!(build_terminal_observation(
        TerminalObservationSpec::new(
            "unsafe-shell",
            "device-synthetic",
            TerminalApp::PowerShell,
            cwd,
            ts(),
        )
        .with_shell("pwsh -Command calc")
    )
    .is_err());
}

#[test]
fn office_builder_creates_document_target_position_and_version_evidence() {
    let document = document_path("model.xlsx");
    let metadata = FileMetadata::file(2_048, Some(1_700_000_000_000)).with_hash("sha256:builder");
    let observation = build_office_observation(
        OfficeObservationSpec::new(
            "office-builder-1",
            "device-synthetic",
            OfficeApp::Excel,
            document.clone(),
            ts(),
        )
        .with_position(OfficePosition::Excel {
            sheet: "Summary".to_owned(),
            cell: "C12".to_owned(),
        })
        .with_file_metadata(metadata)
        .with_app_version("16.0.9"),
    )
    .unwrap();
    assert_eq!(observation.source.kind, SourceKind::Office);
    assert_eq!(observation.source.adapter, "excel");
    assert_eq!(observation.source.version.as_deref(), Some("16.0.9"));
    assert_eq!(observation.title.as_deref(), Some("model.xlsx"));
    assert_eq!(observation.capabilities.search, CapabilitySupport::Partial);
    assert_eq!(observation.capabilities.locate, CapabilitySupport::Unknown);
    let restore = observation.restore.as_ref().unwrap();
    assert_eq!(restore.kind, "office_document");
    assert_eq!(restore.value, document.to_string_lossy());
    assert_eq!(
        restore.position,
        Some(json!({"sheet": "Summary", "cell": "C12"}))
    );
    let version = observation.version.as_ref().unwrap();
    assert_eq!(version.kind, "file_metadata");
    assert!(version.value.contains("size=2048"));
    assert!(version.value.contains("hash=sha256:builder"));

    let mismatch = build_office_observation(
        OfficeObservationSpec::new(
            "office-mismatch",
            "device-synthetic",
            OfficeApp::Word,
            document,
            ts(),
        )
        .with_position(OfficePosition::Excel {
            sheet: "Summary".to_owned(),
            cell: "C12".to_owned(),
        }),
    )
    .unwrap_err();
    assert!(mismatch.to_string().contains("position type"));
}

#[test]
fn system_file_probe_inspects_only_synthetic_temp_files() {
    let temp = tempdir().unwrap();
    let file = temp.path().join("synthetic.txt");
    fs::write(&file, b"synthetic-test-bytes").unwrap();
    let probe = SystemFileProbe;
    let directory_metadata = probe.metadata(temp.path()).unwrap();
    assert!(directory_metadata.exists);
    assert!(directory_metadata.is_dir);
    assert!(!directory_metadata.is_file);
    let file_metadata = probe.metadata(&file).unwrap();
    assert!(file_metadata.exists);
    assert!(file_metadata.is_file);
    assert_eq!(file_metadata.size, 20);
    assert!(file_metadata.modified_ms.is_some());
    let missing = probe
        .metadata(&temp.path().join("not-present.bin"))
        .unwrap();
    assert!(!missing.exists);
    assert!(probe.file_version(&file).unwrap().is_none());
}
