mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use chrono::Duration;
use common::{engine_with, t0, window, ManualClock};
use thendock_activity::{
    decode_activity_segment, ActivityConfig, ActivityEvent, FileRunMarkerStore, LifecycleState,
    MemoryActivitySink, RunMarkerStore, WindowInfo,
};
use thendock_core::{GapReason, Timestamp};

static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(0);

struct TempMarker {
    path: PathBuf,
}

impl TempMarker {
    fn new(label: &str) -> Self {
        let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "thendock-activity-{label}-{}-{id}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        Self { path }
    }
}

impl Drop for TempMarker {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn foreground(engine: &mut thendock_activity::ActivityEngine, at: Timestamp, window: WindowInfo) {
    engine
        .handle_event(at, ActivityEvent::ForegroundChanged(Some(window)))
        .unwrap();
}

#[test]
fn abnormal_exit_is_recovered_as_saved_work_and_crash_gap() {
    let temp = TempMarker::new("activity");
    let config = ActivityConfig {
        heartbeat_interval_secs: 30,
        ..ActivityConfig::default()
    };
    let sink = Arc::new(MemoryActivitySink::new());
    let first_start = t0();
    let checkpoint = first_start + Duration::seconds(45);
    let restart = first_start + Duration::seconds(300);
    let clock = ManualClock::new(checkpoint);
    let first_markers = Arc::new(FileRunMarkerStore::new(temp.path.clone()));
    let mut first = engine_with(config.clone(), clock.clone(), sink.clone(), first_markers);
    first.start(first_start).unwrap();
    foreground(&mut first, first_start, window("alpha", "doc/alpha", 101));
    first.observe_tick(checkpoint, None).unwrap();
    let marker = FileRunMarkerStore::new(temp.path.clone())
        .read_marker()
        .unwrap()
        .unwrap();
    assert_eq!(marker.state, LifecycleState::Running);
    drop(first);

    clock.set(restart);
    let markers = Arc::new(FileRunMarkerStore::new(temp.path.clone()));
    let mut second = engine_with(config, clock, sink.clone(), markers);
    second.start(restart).unwrap();

    let segments: Vec<_> = sink
        .observations()
        .iter()
        .map(|item| decode_activity_segment(item).unwrap())
        .collect();
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].app, "alpha");
    assert_eq!(segments[0].start, first_start);
    assert_eq!(segments[0].end, checkpoint);
    assert_eq!(segments[0].duration_ms, 45_000);
    let gaps = sink.gaps();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].reason, GapReason::Crash);
    assert_eq!((gaps[0].start, gaps[0].end), (checkpoint, restart));

    foreground(&mut second, restart, window("beta", "doc/beta", 202));
    let final_stop = restart + Duration::seconds(60);
    second.stop(final_stop).unwrap();
    let segments: Vec<_> = sink
        .observations()
        .iter()
        .map(|item| decode_activity_segment(item).unwrap())
        .collect();
    assert_eq!(segments.len(), 2);
    assert_eq!((segments[1].start, segments[1].end), (restart, final_stop));
    assert_eq!(sink.gaps().len(), 1);
    let clean = FileRunMarkerStore::new(temp.path.clone())
        .read_marker()
        .unwrap()
        .unwrap();
    assert_eq!(clean.state, LifecycleState::Clean);
    assert_eq!(clean.stopped_at, Some(final_stop));
}

#[test]
fn crash_while_locked_recovers_locked_and_crash_gaps_without_work() {
    let temp = TempMarker::new("locked");
    let config = ActivityConfig {
        heartbeat_interval_secs: 30,
        ..ActivityConfig::default()
    };
    let sink = Arc::new(MemoryActivitySink::new());
    let start = t0();
    let locked_at = start + Duration::seconds(10);
    let checkpoint = start + Duration::seconds(45);
    let restart = start + Duration::seconds(300);
    let clock = ManualClock::new(checkpoint);
    let markers = Arc::new(FileRunMarkerStore::new(temp.path.clone()));
    let mut first = engine_with(config.clone(), clock.clone(), sink.clone(), markers);
    first.start(start).unwrap();
    foreground(&mut first, start, window("alpha", "doc/alpha", 101));
    first
        .handle_event(
            start,
            ActivityEvent::InputActivity {
                last_input_at: start,
            },
        )
        .unwrap();
    first
        .handle_event(locked_at, ActivityEvent::LockChanged(true))
        .unwrap();
    first.observe_tick(checkpoint, None).unwrap();
    drop(first);

    clock.set(restart);
    let markers = Arc::new(FileRunMarkerStore::new(temp.path.clone()));
    let mut second = engine_with(config, clock, sink.clone(), markers);
    second.start(restart).unwrap();

    let segments: Vec<_> = sink
        .observations()
        .iter()
        .map(|item| decode_activity_segment(item).unwrap())
        .collect();
    assert_eq!(segments.len(), 1);
    assert_eq!((segments[0].start, segments[0].end), (start, locked_at));
    let gaps = sink.gaps();
    assert_eq!(gaps.len(), 2);
    assert_eq!(gaps[0].reason, GapReason::Locked);
    assert_eq!((gaps[0].start, gaps[0].end), (locked_at, checkpoint));
    assert_eq!(gaps[1].reason, GapReason::Crash);
    assert_eq!((gaps[1].start, gaps[1].end), (checkpoint, restart));
    assert!(gaps
        .iter()
        .all(|gap| !gap.detail.as_deref().unwrap_or("").contains("doc/alpha")));

    foreground(&mut second, restart, window("beta", "doc/beta", 202));
    second.stop(restart + Duration::seconds(10)).unwrap();
    assert_eq!(sink.gaps().len(), 2);
}

#[test]
fn clean_shutdown_does_not_create_a_crash_gap_on_restart() {
    let temp = TempMarker::new("clean");
    let sink = Arc::new(MemoryActivitySink::new());
    let start = t0();
    let first_stop = start + Duration::seconds(10);
    let restart = start + Duration::seconds(100);
    let clock = ManualClock::new(start);
    let markers = Arc::new(FileRunMarkerStore::new(temp.path.clone()));
    let mut first = engine_with(
        ActivityConfig::default(),
        clock.clone(),
        sink.clone(),
        markers,
    );
    first.start(start).unwrap();
    foreground(&mut first, start, window("alpha", "doc/alpha", 101));
    first.stop(first_stop).unwrap();

    clock.set(restart);
    let markers = Arc::new(FileRunMarkerStore::new(temp.path.clone()));
    let mut second = engine_with(ActivityConfig::default(), clock, sink.clone(), markers);
    second.start(restart).unwrap();
    assert!(sink.gaps().is_empty());
    assert_eq!(sink.observations().len(), 1);
    foreground(&mut second, restart, window("beta", "doc/beta", 202));
    second.stop(restart + Duration::seconds(10)).unwrap();
    assert!(sink.gaps().is_empty());
    assert_eq!(sink.observations().len(), 2);
}
