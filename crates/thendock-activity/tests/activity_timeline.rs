mod common;

use std::sync::Arc;

use chrono::Duration;
use common::{engine_with, t0, test_engine, utc, window, ManualClock};
use thendock_activity::{
    decode_activity_segment, ActivityConfig, ActivityEvent, ActivitySegment, MemoryActivitySink,
    MemoryRunMarkerStore, WindowInfo,
};
use thendock_core::{GapReason, RecordingState, SourceKind, Timestamp};

fn decode_all(sink: &MemoryActivitySink) -> Vec<ActivitySegment> {
    sink.observations()
        .iter()
        .map(|observation| decode_activity_segment(observation).unwrap())
        .collect()
}

fn foreground(
    engine: &mut thendock_activity::ActivityEngine,
    at: Timestamp,
    window: Option<WindowInfo>,
) {
    engine
        .handle_event(at, ActivityEvent::ForegroundChanged(window))
        .unwrap();
}

fn input(engine: &mut thendock_activity::ActivityEngine, at: Timestamp, last_input_at: Timestamp) {
    engine
        .handle_event(at, ActivityEvent::InputActivity { last_input_at })
        .unwrap();
}

#[test]
fn rapid_switches_are_contiguous_and_never_double_count() {
    let (mut engine, _clock, sink, _markers) = test_engine(ActivityConfig::default());
    let start = t0();
    let switch = start + Duration::milliseconds(1500);
    let switch_back = start + Duration::milliseconds(3000);
    let stop = start + Duration::milliseconds(4000);

    engine.start(start).unwrap();
    foreground(&mut engine, start, Some(window("alpha", "doc/alpha", 101)));
    foreground(&mut engine, switch, Some(window("beta", "doc/beta", 202)));
    foreground(&mut engine, switch, Some(window("gamma", "doc/gamma", 303)));
    foreground(
        &mut engine,
        switch_back,
        Some(window("alpha", "doc/alpha", 101)),
    );
    engine.stop(stop).unwrap();

    let observations = sink.observations();
    assert_eq!(observations.len(), 3);
    assert!(observations
        .iter()
        .all(|item| item.source.kind == SourceKind::Activity
            && item.source.adapter == "windows-activity"));
    let segments = decode_all(&sink);
    assert_eq!(
        segments
            .iter()
            .map(|item| item.app.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha", "gamma", "alpha"]
    );
    assert_eq!(segments[0].start, start);
    assert_eq!(segments[0].end, switch);
    assert_eq!(segments[1].start, switch);
    assert_eq!(segments[1].end, switch_back);
    assert_eq!(segments[2].start, switch_back);
    assert_eq!(segments[2].end, stop);
    for pair in segments.windows(2) {
        assert_eq!(pair[0].end, pair[1].start);
    }
    assert_eq!(
        segments.iter().map(|item| item.duration_ms).sum::<i64>(),
        4000
    );
}

#[test]
fn cross_midnight_splits_activity_at_utc_and_configured_local_day() {
    let start = utc(2026, 1, 15, 23, 55, 0);
    let end = utc(2026, 1, 16, 0, 5, 0);
    let clock = ManualClock::new(start);
    let sink = Arc::new(MemoryActivitySink::new());
    let markers = Arc::new(MemoryRunMarkerStore::new());
    let mut engine = engine_with(ActivityConfig::default(), clock, sink.clone(), markers);
    engine.start(start).unwrap();
    foreground(&mut engine, start, Some(window("alpha", "doc/alpha", 101)));
    engine.stop(end).unwrap();

    let segments = decode_all(&sink);
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].day_key, "2026-01-15");
    assert_eq!(segments[0].start, start);
    assert_eq!(segments[0].end, utc(2026, 1, 16, 0, 0, 0));
    assert_eq!(segments[1].day_key, "2026-01-16");
    assert_eq!(segments[1].start, utc(2026, 1, 16, 0, 0, 0));
    assert_eq!(segments[1].end, end);
    assert_eq!(segments[0].observed_at, segments[0].start);
    assert_eq!(segments[1].observed_at, segments[1].start);
    assert_eq!(
        segments.iter().map(|item| item.duration_ms).sum::<i64>(),
        600_000
    );
}

#[test]
fn configured_day_offset_splits_at_utc_plus_eight_midnight() {
    let start = utc(2026, 1, 15, 15, 55, 0);
    let end = utc(2026, 1, 15, 16, 5, 0);
    let clock = ManualClock::new(start);
    let sink = Arc::new(MemoryActivitySink::new());
    let markers = Arc::new(MemoryRunMarkerStore::new());
    let config = ActivityConfig {
        day_boundary_offset_secs: 8 * 3600,
        ..ActivityConfig::default()
    };
    let mut engine = engine_with(config, clock, sink.clone(), markers);
    engine.start(start).unwrap();
    foreground(&mut engine, start, Some(window("alpha", "doc/alpha", 101)));
    engine.stop(end).unwrap();

    let segments = decode_all(&sink);
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].day_key, "2026-01-15");
    assert_eq!(segments[0].end, utc(2026, 1, 15, 16, 0, 0));
    assert_eq!(segments[1].day_key, "2026-01-16");
    assert_eq!(segments[1].start, utc(2026, 1, 15, 16, 0, 0));
}

#[test]
fn idle_lock_and_pause_exclude_non_work_time_without_overlap() {
    let (mut engine, clock, sink, _markers) = test_engine(ActivityConfig {
        heartbeat_interval_secs: 30,
        ..ActivityConfig::default()
    });
    let base = t0();
    let at = |seconds: i64| base + Duration::seconds(seconds);
    engine.start(base).unwrap();
    clock.set(base);
    foreground(&mut engine, at(0), Some(window("alpha", "doc/a", 101)));
    input(&mut engine, at(0), at(0));
    foreground(&mut engine, at(120), Some(window("beta", "doc/b", 202)));
    input(&mut engine, at(150), at(150));

    engine.observe_tick(at(600), None).unwrap();
    assert_eq!(engine.state(), RecordingState::Idle);
    input(&mut engine, at(600), at(600));
    assert_eq!(engine.state(), RecordingState::Active);

    engine
        .handle_event(at(720), ActivityEvent::LockChanged(true))
        .unwrap();
    assert_eq!(engine.state(), RecordingState::Locked);
    engine
        .handle_event(at(900), ActivityEvent::LockChanged(false))
        .unwrap();
    assert_eq!(engine.state(), RecordingState::Idle);
    input(&mut engine, at(905), at(905));

    engine.set_paused(at(960), true).unwrap();
    assert_eq!(engine.state(), RecordingState::Paused);
    input(&mut engine, at(1020), at(1020));
    engine.set_paused(at(1050), false).unwrap();
    assert_eq!(engine.state(), RecordingState::Active);
    engine.stop(at(1110)).unwrap();

    let segments = decode_all(&sink);
    let durations = segments
        .iter()
        .map(|segment| segment.duration_ms)
        .collect::<Vec<_>>();
    assert_eq!(durations, vec![120_000, 30_000, 120_000, 55_000, 60_000]);
    assert_eq!(durations.iter().sum::<i64>(), 385_000);

    let gaps = sink.gaps();
    assert_eq!(gaps.len(), 4);
    assert_eq!(gaps[0].reason, GapReason::Idle);
    assert_eq!((gaps[0].start, gaps[0].end), (at(150), at(600)));
    assert_eq!(gaps[1].reason, GapReason::Locked);
    assert_eq!((gaps[1].start, gaps[1].end), (at(720), at(900)));
    assert_eq!(gaps[2].reason, GapReason::Idle);
    assert_eq!((gaps[2].start, gaps[2].end), (at(900), at(905)));
    assert_eq!(gaps[3].reason, GapReason::Paused);
    assert_eq!((gaps[3].start, gaps[3].end), (at(960), at(1050)));
    assert_eq!(
        gaps.iter()
            .map(|gap| (gap.end - gap.start).num_milliseconds())
            .sum::<i64>(),
        725_000
    );

    let mut timeline: Vec<(Timestamp, Timestamp)> = segments
        .iter()
        .map(|segment| (segment.start, segment.end))
        .chain(gaps.iter().map(|gap| (gap.start, gap.end)))
        .collect();
    timeline.sort();
    for pair in timeline.windows(2) {
        assert_eq!(pair[0].1, pair[1].0, "timeline must be contiguous");
    }
    assert_eq!(timeline.first().unwrap().0, base);
    assert_eq!(timeline.last().unwrap().1, at(1110));
}

#[test]
fn reused_handle_with_changed_stable_identity_splits_segments() {
    let (mut engine, _clock, sink, _markers) = test_engine(ActivityConfig::default());
    let start = t0();
    let switch = start + Duration::seconds(10);
    let stop = start + Duration::seconds(20);
    engine.start(start).unwrap();
    foreground(&mut engine, start, Some(window("alpha", "doc/alpha", 101)));
    foreground(&mut engine, switch, Some(window("alpha", "doc/beta", 101)));
    engine.stop(stop).unwrap();

    let segments = decode_all(&sink);
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].object_id, "window:doc/alpha");
    assert_eq!(segments[0].stable_id.as_deref(), Some("doc/alpha"));
    assert_eq!(segments[0].duration_ms, 10_000);
    assert_eq!(segments[1].object_id, "window:doc/beta");
    assert_eq!(segments[1].stable_id.as_deref(), Some("doc/beta"));
    assert_eq!(segments[1].duration_ms, 10_000);
    assert_eq!(segments[0].end, segments[1].start);
}

#[test]
fn elapsed_idle_is_applied_before_late_foreground_events() {
    let (mut engine, _clock, sink, _markers) = test_engine(ActivityConfig::default());
    let start = t0();
    engine.start(start).unwrap();
    foreground(&mut engine, start, Some(window("alpha", "doc/a", 101)));
    input(&mut engine, start, start);

    let late_switch = start + Duration::seconds(400);
    foreground(&mut engine, late_switch, Some(window("beta", "doc/b", 202)));
    assert_eq!(engine.state(), RecordingState::Idle);
    engine.stop(start + Duration::seconds(500)).unwrap();

    assert!(decode_all(&sink).is_empty());
    let gaps = sink.gaps();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].reason, GapReason::Idle);
    assert_eq!(gaps[0].start, start);
    assert_eq!(gaps[0].end, start + Duration::seconds(500));
}

#[test]
fn stable_object_identity_survives_restart_with_a_new_window_handle() {
    let first_start = t0();
    let first_stop = first_start + Duration::seconds(10);
    let restart = t0() + Duration::seconds(100);
    let final_stop = restart + Duration::seconds(10);
    let sink = Arc::new(MemoryActivitySink::new());
    let markers = Arc::new(MemoryRunMarkerStore::new());
    let clock = ManualClock::new(first_start);

    let mut first = engine_with(
        ActivityConfig::default(),
        clock.clone(),
        sink.clone(),
        markers.clone(),
    );
    first.start(first_start).unwrap();
    foreground(
        &mut first,
        first_start,
        Some(window("alpha", "workspace://synthetic/shared", 101)),
    );
    first.stop(first_stop).unwrap();

    clock.set(restart);
    let mut second = engine_with(ActivityConfig::default(), clock, sink.clone(), markers);
    second.start(restart).unwrap();
    foreground(
        &mut second,
        restart,
        Some(window("alpha", "workspace://synthetic/shared", 999)),
    );
    second.stop(final_stop).unwrap();

    let segments = decode_all(&sink);
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].object_id, segments[1].object_id);
    assert_eq!(
        segments[0].stable_id.as_deref(),
        Some("workspace://synthetic/shared")
    );
    assert_eq!(segments[0].matching_hints.hwnd, Some(101));
    assert_eq!(segments[1].matching_hints.hwnd, Some(999));
    assert!(segments[0].end <= segments[1].start);
}

#[test]
fn raw_handle_cannot_become_a_stable_window_identity() {
    let (mut engine, _clock, sink, _markers) = test_engine(ActivityConfig::default());
    let start = t0();
    let handle = 987_654_321;
    engine.start(start).unwrap();
    foreground(
        &mut engine,
        start,
        Some(window("alpha", &handle.to_string(), handle)),
    );
    engine.stop(start + Duration::seconds(5)).unwrap();

    let segments = decode_all(&sink);
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].object_id, "app:alpha");
    assert_eq!(segments[0].stable_id, None);
    assert_eq!(segments[0].matching_hints.hwnd, Some(handle));
}

#[test]
fn emits_project_version_git_and_local_uri_from_enriched_window() {
    let (mut engine, _clock, sink, _markers) = test_engine(ActivityConfig::default());
    let start = t0();
    let git = thendock_core::GitEvidence {
        repository: Some(r"C:\Synthetic\repo".into()),
        branch: Some("feat/demo".into()),
        worktree: Some(r"C:\Synthetic\wt-demo".into()),
        commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
    };
    let version = thendock_core::VersionEvidence {
        kind: "content_hash".into(),
        value: "sha256:deadbeef".into(),
        detail: Some("size=12;mtime_ms=1000".into()),
        observed_at: Some(start),
    };
    let restore = thendock_core::RestoreTarget {
        kind: "file".into(),
        value: r"C:\Synthetic\wt-demo\src\lib.rs".into(),
        app: Some("vscode".into()),
        workspace_root: Some(r"C:\Synthetic\wt-demo".into()),
        ..thendock_core::RestoreTarget::default()
    };
    let win = window("code", "exe:c:/vscode/code.exe", 55)
        .with_project("wt-demo")
        .with_git(git.clone())
        .with_version(version.clone())
        .with_restore(restore);

    engine.start(start).unwrap();
    foreground(&mut engine, start, Some(win));
    engine.stop(start + Duration::seconds(10)).unwrap();

    let obs = sink.observations();
    assert_eq!(obs.len(), 1);
    assert_eq!(obs[0].project.as_deref(), Some("wt-demo"));
    assert_eq!(obs[0].git.as_ref(), Some(&git));
    assert_eq!(obs[0].version.as_ref(), Some(&version));
    assert_eq!(
        obs[0].uri.as_deref(),
        Some(r"C:\Synthetic\wt-demo\src\lib.rs")
    );
}
