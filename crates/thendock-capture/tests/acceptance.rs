mod support;

use chrono::Duration;
use support::*;
use thendock_capture::{
    thumbnail_blob_id, CaptureContext, CaptureEvent, DisplayPrivacy, EvidenceRemovalReason,
};
use thendock_core::{BlobStore, GapReason, RecordingState, RetentionPolicy, WindowBounds};

#[test]
fn active_display_defaults_to_sixty_second_sampling() {
    let mut harness = Harness::new(vec![display("left", true, 0)], test_policy());

    let first = harness.tick_active("left");
    let owner_id = match record_for(&first, "left") {
        Some(CaptureEvent::Captured { evidence, .. }) => {
            assert_eq!(evidence.captured_at, timestamp_at(0));
            evidence.id.clone()
        }
        other => panic!("expected captured event, got {other:?}"),
    };

    harness.clock.advance_secs(59);
    let early = harness.tick_active("left");
    assert!(matches!(
        record_for(&early, "left"),
        Some(CaptureEvent::NotDue { .. })
    ));
    assert_eq!(harness.sink.evidence_for_display("left").len(), 1);

    harness.clock.advance_secs(1);
    let due = harness.tick_active("left");
    match record_for(&due, "left") {
        Some(CaptureEvent::Duplicate { evidence, .. }) => {
            assert_eq!(evidence.captured_at, timestamp_at(60));
            assert_eq!(evidence.duplicate_of.as_deref(), Some(owner_id.as_str()));
        }
        other => panic!("expected duplicate event, got {other:?}"),
    }
    let rows = harness.sink.evidence_for_display("left");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].captured_at, timestamp_at(60));
    assert_eq!(harness.blobs.len(), 2);
}

#[test]
fn per_display_switch_and_cadence_control_sampling_and_resources() {
    let mut harness = Harness::new(
        vec![display("left", true, 0), display("right", false, 128)],
        test_policy(),
    );
    let first = harness.tick_active("left");
    assert!(matches!(
        record_for(&first, "right"),
        Some(CaptureEvent::Captured { .. })
    ));
    assert_eq!(harness.source.capture_calls("right"), 1);
    assert_eq!(harness.source.open_count("right"), 1);
    assert_eq!(harness.engine.status().enabled_displays, 2);

    harness.engine.disable_display("right").expect("disable");
    assert!(!harness.engine.policy().display("right").enabled);
    assert_eq!(harness.source.drop_count(), 1);
    assert_eq!(harness.engine.status().open_sessions, 1);
    assert_eq!(harness.engine.status().enabled_displays, 1);

    harness.clock.advance_secs(1);
    let disabled = harness.tick_active("left");
    assert!(record_for(&disabled, "right").is_none());
    assert_eq!(harness.source.capture_calls("right"), 1);
    assert_eq!(harness.source.open_count("right"), 1);
    let disabled_gaps: Vec<_> = harness
        .sink
        .gaps()
        .into_iter()
        .filter(|gap| gap.reason == GapReason::Disabled)
        .collect();
    assert_eq!(disabled_gaps.len(), 1);
    assert_eq!(disabled_gaps[0].detail.as_deref(), Some("display_disabled"));
    assert_eq!(disabled_gaps[0].start, timestamp_at(0));
    assert_eq!(disabled_gaps[0].end, timestamp_at(1));

    harness
        .engine
        .set_display_interval("right", 7)
        .expect("valid cadence");
    harness.clock.advance_secs(1);
    harness.engine.enable_display("right").expect("enable");
    let disabled_gaps: Vec<_> = harness
        .sink
        .gaps()
        .into_iter()
        .filter(|gap| gap.reason == GapReason::Disabled)
        .collect();
    assert_eq!(disabled_gaps[0].end, timestamp_at(2));
    let resumed = harness.tick_active("left");
    assert!(matches!(
        record_for(&resumed, "right"),
        Some(CaptureEvent::Duplicate { .. })
    ));
    assert_eq!(harness.source.capture_calls("right"), 2);
    assert_eq!(harness.source.open_count("right"), 2);

    harness.clock.advance_secs(6);
    let not_due = harness.tick_active("left");
    assert!(matches!(
        record_for(&not_due, "right"),
        Some(CaptureEvent::NotDue { .. })
    ));
    harness.clock.advance_secs(1);
    let due = harness.tick_active("left");
    assert!(matches!(
        record_for(&due, "right"),
        Some(CaptureEvent::Duplicate { .. })
    ));
    assert_eq!(harness.source.capture_calls("right"), 3);

    assert!(harness.engine.set_active_interval(0).is_err());
    assert_eq!(harness.engine.policy().active_interval_secs, 60);
}

#[test]
fn disabling_primary_falls_back_to_an_enabled_active_display() {
    let mut harness = Harness::new(
        vec![display("left", true, 0), display("right", false, 128)],
        test_policy(),
    );
    harness.tick_active("left");
    harness
        .engine
        .disable_display("left")
        .expect("disable primary");
    assert!(harness.engine.active_display_id().is_none());

    harness.clock.advance_secs(1);
    harness.tick_active("left");
    assert_eq!(harness.engine.active_display_id(), Some("right"));
    assert_eq!(harness.source.capture_calls("right"), 2);

    harness.clock.advance_secs(4);
    let at_five = harness.tick_active("left");
    assert!(matches!(
        record_for(&at_five, "right"),
        Some(CaptureEvent::NotDue { .. })
    ));
    assert_eq!(harness.source.capture_calls("right"), 2);

    harness.clock.advance_secs(56);
    let at_sixty = harness.tick_active("left");
    assert!(matches!(
        record_for(&at_sixty, "right"),
        Some(CaptureEvent::Duplicate { .. })
    ));
    assert_eq!(harness.source.capture_calls("right"), 3);
}

#[test]
fn other_displays_only_store_changes_and_dedup_keeps_latest_observation() {
    let mut harness = Harness::new(
        vec![display("left", true, 0), display("right", false, 128)],
        test_policy(),
    );
    harness.tick_active("left");
    assert_eq!(harness.blobs.len(), 4);
    let owner = harness.sink.evidence_for_display("right").remove(0);

    harness.clock.advance_secs(5);
    let first_duplicate = harness.tick_active("left");
    match record_for(&first_duplicate, "right") {
        Some(CaptureEvent::Duplicate { evidence, .. }) => {
            assert_eq!(evidence.captured_at, timestamp_at(5));
            assert_eq!(evidence.recorded_at, timestamp_at(5));
            assert_eq!(evidence.blob_id, owner.blob_id);
            assert_eq!(evidence.duplicate_of.as_deref(), Some(owner.id.as_str()));
        }
        other => panic!("expected duplicate, got {other:?}"),
    }
    assert_eq!(harness.blobs.len(), 4);
    assert_eq!(harness.sink.evidence_for_display("right").len(), 2);

    harness.clock.advance_secs(5);
    let second_duplicate = harness.tick_active("left");
    match record_for(&second_duplicate, "right") {
        Some(CaptureEvent::Duplicate { evidence, .. }) => {
            assert_eq!(evidence.captured_at, timestamp_at(10));
            assert_eq!(evidence.duplicate_of.as_deref(), Some(owner.id.as_str()));
        }
        other => panic!("expected duplicate, got {other:?}"),
    }
    assert_eq!(harness.blobs.len(), 4);

    harness.source.set_frame("right", frame([11, 22, 33, 255]));
    harness.clock.advance_secs(5);
    let changed = harness.tick_active("left");
    match record_for(&changed, "right") {
        Some(CaptureEvent::Captured { evidence, .. }) => {
            assert_eq!(evidence.captured_at, timestamp_at(15));
            assert_eq!(evidence.duplicate_of, None);
            assert_ne!(evidence.blob_id, owner.blob_id);
        }
        other => panic!("expected changed capture, got {other:?}"),
    }
    assert_eq!(harness.blobs.len(), 6);
    assert_eq!(harness.sink.evidence_for_display("right").len(), 4);
}

#[test]
fn paused_locked_and_idle_states_stop_capture_and_release_sessions() {
    let cases = [
        (
            RecordingState::Paused,
            GapReason::Paused,
            "recording_paused",
        ),
        (RecordingState::Locked, GapReason::Locked, "session_locked"),
        (RecordingState::Idle, GapReason::Idle, "user_idle"),
    ];
    for (state, reason, detail) in cases {
        let mut harness = Harness::new(
            vec![display("left", true, 0), display("right", false, 128)],
            test_policy(),
        );
        harness.tick_active("left");
        assert_eq!(harness.engine.status().open_sessions, 2);
        assert_eq!(harness.source.capture_calls("left"), 1);
        assert_eq!(harness.source.capture_calls("right"), 1);

        harness.clock.advance_secs(1);
        let context = CaptureContext {
            recording_state: state,
            ..CaptureContext::default()
        };
        let blocked = harness.tick(&context);
        for display_id in ["left", "right"] {
            assert!(matches!(
                record_for(&blocked, display_id),
                Some(CaptureEvent::Skipped {
                    reason: event_reason,
                    ..
                }) if *event_reason == reason
            ));
            assert_eq!(harness.source.capture_calls(display_id), 1);
        }
        assert_eq!(harness.engine.status().open_sessions, 0);
        assert_eq!(harness.source.drop_count(), 2);
        assert_eq!(harness.sink.evidence_rows().len(), 2);
        assert_eq!(harness.blobs.len(), 4);
        let gaps = harness.sink.gaps();
        assert_eq!(gaps.len(), 2);
        assert!(gaps
            .iter()
            .all(|gap| gap.reason == reason && gap.detail.as_deref() == Some(detail)));
        assert!(gaps
            .iter()
            .all(|gap| gap.start == timestamp_at(0) && gap.end == timestamp_at(1)));

        harness.clock.advance_secs(1);
        let resumed = harness.tick(&CaptureContext::default());
        assert!(matches!(
            record_for(&resumed, "left"),
            Some(CaptureEvent::NotDue { .. })
        ));
        assert!(harness
            .sink
            .gaps()
            .iter()
            .all(|gap| gap.end == timestamp_at(2)));
    }
}

#[test]
fn capture_failure_releases_session_and_records_only_a_safe_reason() {
    let mut harness = Harness::new(vec![display("left", true, 0)], test_policy());
    harness.tick_active("left");
    harness.engine.set_active_interval(5).expect("five seconds");
    harness.source.fail_next_capture("left");

    harness.clock.advance_secs(5);
    let failed = harness.tick_active("left");
    assert!(matches!(
        record_for(&failed, "left"),
        Some(CaptureEvent::Failed { .. })
    ));
    assert_eq!(harness.source.capture_calls("left"), 2);
    assert_eq!(harness.source.drop_count(), 1);
    assert_eq!(harness.engine.status().open_sessions, 0);
    assert_eq!(harness.sink.evidence_rows().len(), 1);
    let gaps = harness.sink.gaps();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].reason, GapReason::CaptureError);
    assert_eq!(gaps[0].detail.as_deref(), Some("capture_failed"));
    assert_eq!(gaps[0].start, timestamp_at(0));
    assert_eq!(gaps[0].end, timestamp_at(5));

    harness.clock.advance_secs(5);
    let recovered = harness.tick_active("left");
    assert!(matches!(
        record_for(&recovered, "left"),
        Some(CaptureEvent::Duplicate { .. })
    ));
    assert_eq!(harness.source.capture_calls("left"), 3);
    assert_eq!(harness.sink.gaps()[0].end, timestamp_at(10));
}

#[test]
fn uncertain_secondary_or_partial_overlap_is_skipped_with_safe_gaps_only() {
    let mut harness = Harness::new(
        vec![display("left", true, 0), display("right", false, 128)],
        test_policy(),
    );
    harness.tick_active("left");
    assert_eq!(harness.engine.status().open_sessions, 2);
    assert_eq!(harness.blobs.len(), 4);

    let sensitive = window(
        "vault",
        "SecretPasswords /private/vault.kdbx",
        Some(WindowBounds {
            x: 100,
            y: 0,
            width: 60,
            height: 32,
        }),
    );
    let left_only = window(
        "editor",
        "Left only",
        Some(WindowBounds {
            x: 0,
            y: 0,
            width: 24,
            height: 24,
        }),
    );
    let mut hidden = sensitive.clone();
    hidden.visible = false;
    hidden.title = Some("Hidden sensitive".into());
    let mut minimized = sensitive.clone();
    minimized.minimized = true;
    minimized.title = Some("Minimized sensitive".into());
    let unknown_bounds = window("vault", "Unknown bounds", None);
    let context = CaptureContext {
        active_display_id: Some("left".into()),
        windows: vec![
            sensitive.clone(),
            left_only.clone(),
            hidden,
            minimized,
            unknown_bounds.clone(),
        ],
        ..CaptureContext::default()
    };

    harness.gate.set("right", DisplayPrivacy::Uncertain);
    harness.clock.advance_secs(1);
    let uncertain = harness.tick(&context);
    assert!(matches!(
        record_for(&uncertain, "right"),
        Some(CaptureEvent::Skipped {
            reason: GapReason::PrivacyUncertain,
            ..
        })
    ));
    assert_eq!(harness.source.capture_calls("right"), 1);
    assert_eq!(harness.source.drop_count(), 1);
    assert_eq!(harness.engine.status().open_sessions, 1);
    assert_eq!(harness.sink.evidence_for_display("right").len(), 1);
    assert_eq!(harness.blobs.len(), 4);

    let right_windows = harness.gate.last_windows("right");
    let titles: Vec<_> = right_windows
        .iter()
        .map(|item| item.title.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(
        titles,
        vec![
            "SecretPasswords /private/vault.kdbx",
            "Left only",
            "Unknown bounds"
        ]
    );
    let left_windows = harness.gate.last_windows("left");
    let left_titles: Vec<_> = left_windows
        .iter()
        .map(|item| item.title.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(left_titles, titles);

    harness.clock.advance_secs(1);
    harness.gate.set("right", DisplayPrivacy::Excluded);
    let excluded = harness.tick(&context);
    assert!(matches!(
        record_for(&excluded, "right"),
        Some(CaptureEvent::Skipped {
            reason: GapReason::PrivacyExcluded,
            ..
        })
    ));
    assert_eq!(harness.source.capture_calls("right"), 1);
    let safe_json = serde_json::to_string(&harness.sink.gaps()).expect("serialize gaps");
    assert!(!safe_json.contains("SecretPasswords"));
    assert!(!safe_json.contains("/private/vault.kdbx"));
    assert!(!safe_json.contains("Unknown bounds"));
    assert!(harness.sink.gaps().iter().all(|gap| gap.detail.as_deref()
        == Some("privacy_masking_uncertain")
        || gap.detail.as_deref() == Some("privacy_excluded")));
}

#[test]
fn image_and_thumbnail_are_separate_encrypted_blobs() {
    let mut harness = Harness::new(vec![display("left", true, 0)], test_policy());
    let outcome = harness.tick_active("left");
    let evidence = match record_for(&outcome, "left") {
        Some(CaptureEvent::Captured { evidence, .. }) => evidence,
        other => panic!("expected captured event, got {other:?}"),
    };
    let main_id = evidence.blob_id.clone();
    let thumb_id = thumbnail_blob_id(&main_id);
    assert_eq!(harness.blobs.len(), 2);
    assert!(harness.blobs.exists(&main_id).expect("main exists"));
    assert!(harness.blobs.exists(&thumb_id).expect("thumb exists"));

    let main_plain = harness.blobs.get(&main_id).expect("decrypt main");
    let thumb_plain = harness.blobs.get(&thumb_id).expect("decrypt thumb");
    assert!(main_plain.starts_with(PNG_SIGNATURE));
    assert!(thumb_plain.starts_with(PNG_SIGNATURE));
    assert_eq!(png_dimensions(&main_plain), (64, 32));
    assert_eq!(png_dimensions(&thumb_plain), (16, 8));

    for (id, plain) in [(&main_id, &main_plain), (&thumb_id, &thumb_plain)] {
        let cipher = harness.blobs.ciphertext(id).expect("stored ciphertext");
        assert_ne!(cipher, *plain);
        assert!(!cipher
            .windows(PNG_SIGNATURE.len())
            .any(|part| part == PNG_SIGNATURE));
    }
}

fn png_dimensions(bytes: &[u8]) -> (u32, u32) {
    assert!(bytes.starts_with(PNG_SIGNATURE));
    assert_eq!(&bytes[12..16], b"IHDR");
    (
        u32::from_be_bytes(bytes[16..20].try_into().expect("width")),
        u32::from_be_bytes(bytes[20..24].try_into().expect("height")),
    )
}

#[test]
fn retention_expiry_promotes_live_duplicate_then_deletes_records_and_both_blobs() {
    let mut harness = Harness::new(vec![display("left", true, 0)], test_policy());
    harness.tick_active("left");
    harness.clock.advance_secs(60);
    harness.tick_active("left");
    let initial: Vec<_> = harness.sink.evidence_rows();
    let owner = initial
        .iter()
        .find(|row| row.duplicate_of.is_none())
        .expect("owner row")
        .clone();
    let duplicate = initial
        .iter()
        .find(|row| row.duplicate_of.is_some())
        .expect("duplicate row")
        .clone();
    let main_id = owner.blob_id.clone();
    let thumb_id = thumbnail_blob_id(&main_id);

    let first_cutoff = base_time() + Duration::days(1) + Duration::seconds(30);
    let report = harness
        .engine
        .purge_expired(first_cutoff, RetentionPolicy { days: 1 })
        .expect("first purge");
    assert_eq!(report.removed_evidence_ids, vec![owner.id.clone()]);
    assert!(report.removed_blob_ids.is_empty());
    assert_eq!(report.promoted_evidence_ids, vec![duplicate.id.clone()]);
    let rows = harness.sink.evidence_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, duplicate.id);
    assert_eq!(rows[0].duplicate_of, None);
    assert_eq!(harness.blobs.len(), 2);
    assert_eq!(
        harness.sink.removed(),
        vec![(owner.id.clone(), EvidenceRemovalReason::Expired)]
    );

    harness
        .engine
        .set_active_interval(10)
        .expect("faster cadence");
    harness.clock.advance_secs(10);
    let promoted_duplicate = harness.tick_active("left");
    match record_for(&promoted_duplicate, "left") {
        Some(CaptureEvent::Duplicate { evidence, .. }) => {
            assert_eq!(
                evidence.duplicate_of.as_deref(),
                Some(duplicate.id.as_str())
            );
        }
        other => panic!("expected duplicate owned by promoted row, got {other:?}"),
    }

    let later_cutoff = base_time() + Duration::days(2) + Duration::seconds(30);
    let report = harness
        .engine
        .purge_expired(later_cutoff, RetentionPolicy { days: 1 })
        .expect("second purge");
    assert_eq!(report.removed_evidence_ids.len(), 2);
    assert!(report.promoted_evidence_ids.is_empty());
    let mut removed_blobs = report.removed_blob_ids.clone();
    removed_blobs.sort();
    let mut expected_blobs = vec![main_id.clone(), thumb_id.clone()];
    expected_blobs.sort();
    assert_eq!(removed_blobs, expected_blobs);
    assert!(harness.sink.evidence_rows().is_empty());
    assert_eq!(harness.blobs.len(), 0);
    assert_eq!(harness.sink.removed().len(), 3);
    assert!(harness
        .sink
        .removed()
        .iter()
        .all(|(_, reason)| *reason == EvidenceRemovalReason::Expired));

    harness.clock.advance_secs(10);
    let recaptured = harness.tick_active("left");
    match record_for(&recaptured, "left") {
        Some(CaptureEvent::Captured { evidence, .. }) => {
            assert_eq!(evidence.duplicate_of, None);
            assert_ne!(evidence.blob_id, main_id);
        }
        other => panic!("expected fresh owner after purge, got {other:?}"),
    }
    assert_eq!(harness.blobs.len(), 2);
}

#[test]
fn explicit_delete_cascades_shared_rows_only_when_last_reference_is_removed() {
    let mut policy = test_policy();
    policy.active_interval_secs = 5;
    let mut harness = Harness::new(vec![display("left", true, 0)], policy);
    harness.tick_active("left");
    harness.clock.advance_secs(5);
    harness.tick_active("left");
    let rows = harness.sink.evidence_rows();
    let owner = rows
        .iter()
        .find(|row| row.duplicate_of.is_none())
        .expect("owner")
        .clone();
    let duplicate = rows
        .iter()
        .find(|row| row.duplicate_of.is_some())
        .expect("duplicate")
        .clone();

    let duplicate_delete = harness
        .engine
        .delete_evidence(&duplicate.id)
        .expect("delete duplicate");
    assert_eq!(
        duplicate_delete.removed_evidence_ids,
        vec![duplicate.id.clone()]
    );
    assert!(duplicate_delete.removed_blob_ids.is_empty());
    assert_eq!(harness.blobs.len(), 2);
    assert_eq!(harness.sink.evidence_rows().len(), 1);

    let owner_delete = harness
        .engine
        .delete_evidence(&owner.id)
        .expect("delete owner");
    assert_eq!(owner_delete.removed_evidence_ids, vec![owner.id.clone()]);
    let mut deleted_blobs = owner_delete.removed_blob_ids;
    deleted_blobs.sort();
    let mut expected_blobs = vec![owner.blob_id.clone(), thumbnail_blob_id(&owner.blob_id)];
    expected_blobs.sort();
    assert_eq!(deleted_blobs, expected_blobs);
    assert_eq!(harness.blobs.len(), 0);
    assert!(harness.sink.evidence_rows().is_empty());
    assert_eq!(harness.sink.removed().len(), 2);
    assert!(harness
        .sink
        .removed()
        .iter()
        .all(|(_, reason)| *reason == EvidenceRemovalReason::UserDelete));
}

#[test]
fn synthetic_dual_display_scene_covers_dedup_change_and_safe_gaps() {
    let mut harness = Harness::new(
        vec![display("left", true, 0), display("right", false, 128)],
        test_policy(),
    );
    let first = harness.tick_active("left");
    let left_owner = match record_for(&first, "left") {
        Some(CaptureEvent::Captured { evidence, .. }) => evidence.id.clone(),
        other => panic!("expected left capture, got {other:?}"),
    };
    let right_owner = match record_for(&first, "right") {
        Some(CaptureEvent::Captured { evidence, .. }) => evidence.id.clone(),
        other => panic!("expected right capture, got {other:?}"),
    };
    assert_eq!(harness.engine.status().open_sessions, 2);
    assert_eq!(harness.blobs.len(), 4);

    harness.clock.advance_secs(5);
    let steady = harness.tick_active("left");
    assert!(matches!(
        record_for(&steady, "left"),
        Some(CaptureEvent::NotDue { .. })
    ));
    match record_for(&steady, "right") {
        Some(CaptureEvent::Duplicate { evidence, .. }) => {
            assert_eq!(evidence.captured_at, timestamp_at(5));
            assert_eq!(evidence.duplicate_of.as_deref(), Some(right_owner.as_str()));
        }
        other => panic!("expected unchanged duplicate, got {other:?}"),
    }
    assert_eq!(harness.source.capture_calls("right"), 2);

    let sensitive = window(
        "vault",
        "Sensitive overlay",
        Some(WindowBounds {
            x: 140,
            y: 0,
            width: 20,
            height: 20,
        }),
    );
    let mut context = CaptureContext::active("left");
    context.windows = vec![sensitive];
    harness.gate.set("right", DisplayPrivacy::Uncertain);
    harness.clock.advance_secs(5);
    let blocked = harness.tick(&context);
    assert!(matches!(
        record_for(&blocked, "left"),
        Some(CaptureEvent::NotDue { .. })
    ));
    assert!(matches!(
        record_for(&blocked, "right"),
        Some(CaptureEvent::Skipped {
            reason: GapReason::PrivacyUncertain,
            ..
        })
    ));
    assert_eq!(harness.source.capture_calls("right"), 2);
    assert_eq!(harness.source.drop_count(), 1);
    assert_eq!(harness.engine.status().open_sessions, 1);
    assert_eq!(harness.sink.evidence_for_display("right").len(), 2);

    harness.gate.set("right", DisplayPrivacy::Allowed);
    harness.source.set_frame("right", frame([90, 120, 33, 255]));
    harness.clock.advance_secs(5);
    let changed = harness.tick(&context);
    let right_changed_owner = match record_for(&changed, "right") {
        Some(CaptureEvent::Captured { evidence, .. }) => {
            assert_eq!(evidence.captured_at, timestamp_at(15));
            assert_eq!(evidence.duplicate_of, None);
            assert_ne!(
                evidence.blob_id,
                harness.sink.evidence_for_display("right")[0].blob_id
            );
            evidence.id.clone()
        }
        other => panic!("expected changed capture, got {other:?}"),
    };
    assert_eq!(harness.blobs.len(), 6);
    assert_eq!(harness.sink.evidence_for_display("right").len(), 3);

    harness.clock.advance_secs(45);
    let periodic = harness.tick(&context);
    match record_for(&periodic, "left") {
        Some(CaptureEvent::Duplicate { evidence, .. }) => {
            assert_eq!(evidence.captured_at, timestamp_at(60));
            assert_eq!(evidence.duplicate_of.as_deref(), Some(left_owner.as_str()));
        }
        other => panic!("expected left 60-second duplicate, got {other:?}"),
    }
    match record_for(&periodic, "right") {
        Some(CaptureEvent::Duplicate { evidence, .. }) => {
            assert_eq!(evidence.captured_at, timestamp_at(60));
            assert_eq!(
                evidence.duplicate_of.as_deref(),
                Some(right_changed_owner.as_str())
            );
        }
        other => panic!("expected right duplicate, got {other:?}"),
    }
    assert_eq!(harness.blobs.len(), 6);

    harness.gate.set("right", DisplayPrivacy::Excluded);
    harness.clock.advance_secs(10);
    let excluded = harness.tick(&context);
    assert!(matches!(
        record_for(&excluded, "right"),
        Some(CaptureEvent::Skipped {
            reason: GapReason::PrivacyExcluded,
            ..
        })
    ));
    assert_eq!(harness.source.drop_count(), 2);

    harness.gate.set("right", DisplayPrivacy::Allowed);
    harness.source.set_frame("right", frame([5, 15, 25, 255]));
    harness.clock.advance_secs(5);
    let resumed = harness.tick(&context);
    assert!(matches!(
        record_for(&resumed, "right"),
        Some(CaptureEvent::Captured { .. })
    ));
    assert_eq!(harness.blobs.len(), 8);
    assert_eq!(harness.sink.evidence_for_display("right").len(), 5);
    assert_eq!(harness.source.capture_calls("right"), 5);
    assert_eq!(harness.source.open_count("right"), 3);

    let gaps = harness.sink.gaps();
    assert_eq!(gaps.len(), 2);
    assert!(gaps.iter().all(|gap| {
        gap.reason == GapReason::PrivacyUncertain || gap.reason == GapReason::PrivacyExcluded
    }));
    let uncertain = gaps
        .iter()
        .find(|gap| gap.reason == GapReason::PrivacyUncertain)
        .expect("uncertain gap");
    assert_eq!(uncertain.start, timestamp_at(5));
    assert_eq!(uncertain.end, timestamp_at(15));
    assert_eq!(
        uncertain.detail.as_deref(),
        Some("privacy_masking_uncertain")
    );
    let excluded = gaps
        .iter()
        .find(|gap| gap.reason == GapReason::PrivacyExcluded)
        .expect("excluded gap");
    assert_eq!(excluded.start, timestamp_at(60));
    assert_eq!(excluded.end, timestamp_at(75));
    assert_eq!(excluded.detail.as_deref(), Some("privacy_excluded"));
}
