mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use chrono::Duration;
use common::{t0, window, ManualClock};
use thendock_activity::{
    decode_activity_segment, ActivityCollector, ActivityConfig, ActivityProvider, ActivityResult,
    CollectorConfig, LifecycleState, MemoryActivitySink, MemoryRunMarkerStore, ProviderEvent,
    ProviderEventSender, ProviderSample, WindowInfo, WorkspaceState,
};
use thendock_core::Timestamp;

#[derive(Default)]
struct ProviderState {
    starts: AtomicUsize,
    stops: AtomicUsize,
    listening: AtomicBool,
    sender: Mutex<Option<ProviderEventSender>>,
    foreground: Mutex<Option<WindowInfo>>,
}

struct SyntheticProvider {
    state: Arc<ProviderState>,
}

struct FirstPollSwitchProvider {
    clock: Arc<ManualClock>,
    switch_at: Timestamp,
    first: WindowInfo,
    second: WindowInfo,
    events: Option<ProviderEventSender>,
    first_poll_done: Mutex<Option<mpsc::Sender<()>>>,
    stopped: Arc<AtomicBool>,
}

impl ActivityProvider for SyntheticProvider {
    fn start(&mut self, events: ProviderEventSender) -> ActivityResult<()> {
        self.state.starts.fetch_add(1, Ordering::SeqCst);
        self.state.listening.store(true, Ordering::SeqCst);
        *self.state.sender.lock().unwrap() = Some(events);
        Ok(())
    }

    fn poll(&mut self, now: Timestamp) -> ActivityResult<ProviderSample> {
        let foreground = self
            .state
            .foreground
            .lock()
            .unwrap()
            .clone()
            .or_else(|| Some(window("alpha", "doc/alpha", 101)));
        Ok(ProviderSample {
            foreground,
            last_input_at: Some(now),
            locked: Some(false),
        })
    }

    fn capture_workspace(&mut self, _now: Timestamp) -> ActivityResult<Option<WorkspaceState>> {
        Ok(None)
    }

    fn stop(&mut self) -> ActivityResult<()> {
        self.state.stops.fetch_add(1, Ordering::SeqCst);
        self.state.listening.store(false, Ordering::SeqCst);
        *self.state.sender.lock().unwrap() = None;
        Ok(())
    }
}

impl ActivityProvider for FirstPollSwitchProvider {
    fn start(&mut self, events: ProviderEventSender) -> ActivityResult<()> {
        self.events = Some(events);
        Ok(())
    }

    fn poll(&mut self, now: Timestamp) -> ActivityResult<ProviderSample> {
        let signaller = self.first_poll_done.lock().unwrap().take();
        let foreground = if let Some(signaller) = signaller {
            self.clock.set(self.switch_at);
            if let Some(events) = self.events.as_ref() {
                let _ = events.send(ProviderEvent::ForegroundChanged(self.second.clone()));
            }
            let _ = signaller.send(());
            self.first.clone()
        } else {
            self.second.clone()
        };
        Ok(ProviderSample {
            foreground: Some(foreground),
            last_input_at: Some(now),
            locked: Some(false),
        })
    }

    fn capture_workspace(&mut self, _now: Timestamp) -> ActivityResult<Option<WorkspaceState>> {
        Ok(None)
    }

    fn stop(&mut self) -> ActivityResult<()> {
        self.stopped.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn stopping_collector_unregisters_listener_and_persists_clean_marker() {
    let state = Arc::new(ProviderState::default());
    let clock = ManualClock::new(t0());
    let sink = Arc::new(MemoryActivitySink::new());
    let markers = Arc::new(MemoryRunMarkerStore::new());
    let config = CollectorConfig {
        activity: ActivityConfig::default(),
        poll_interval_ms: 10,
    };
    let collector = ActivityCollector::start(
        config,
        "synthetic-device",
        clock,
        sink,
        markers.clone(),
        SyntheticProvider {
            state: state.clone(),
        },
    )
    .unwrap();

    assert_eq!(state.starts.load(Ordering::SeqCst), 1);
    assert!(state.listening.load(Ordering::SeqCst));
    let events = state
        .sender
        .lock()
        .unwrap()
        .as_ref()
        .cloned()
        .expect("provider received an event sender");
    collector.stop().unwrap();

    assert_eq!(state.stops.load(Ordering::SeqCst), 1);
    assert!(!state.listening.load(Ordering::SeqCst));
    assert!(!events.send(thendock_activity::ProviderEvent::ForegroundInvalidated));
    let marker = markers.marker().expect("clean shutdown marker");
    assert_eq!(marker.state, LifecycleState::Clean);
    assert_eq!(marker.stopped_at, Some(t0()));
}

#[test]
fn provider_foreground_event_records_one_contiguous_switch() {
    let start = t0();
    let switch_at = start + Duration::seconds(10);
    let stop_at = start + Duration::seconds(20);
    let clock = ManualClock::new(start);
    let (done_tx, done_rx) = mpsc::channel();
    let stopped = Arc::new(AtomicBool::new(false));
    let provider = FirstPollSwitchProvider {
        clock: clock.clone(),
        switch_at,
        first: window("alpha", "doc/alpha", 101),
        second: window("beta", "doc/beta", 202),
        events: None,
        first_poll_done: Mutex::new(Some(done_tx)),
        stopped: stopped.clone(),
    };
    let sink = Arc::new(MemoryActivitySink::new());
    let markers = Arc::new(MemoryRunMarkerStore::new());
    let collector = ActivityCollector::start(
        CollectorConfig {
            activity: ActivityConfig::default(),
            poll_interval_ms: 10,
        },
        "synthetic-device",
        clock.clone(),
        sink.clone(),
        markers,
        provider,
    )
    .unwrap();

    done_rx.recv().unwrap();
    collector.set_paused(false).unwrap();
    clock.set(stop_at);
    collector.stop().unwrap();
    assert!(stopped.load(Ordering::SeqCst));

    let segments: Vec<_> = sink
        .observations()
        .iter()
        .map(|item| decode_activity_segment(item).unwrap())
        .collect();
    assert_eq!(segments.len(), 2);
    assert_eq!(
        segments
            .iter()
            .map(|item| item.app.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha", "beta"]
    );
    assert_eq!((segments[0].start, segments[0].end), (start, switch_at));
    assert_eq!((segments[1].start, segments[1].end), (switch_at, stop_at));
    assert_eq!(
        segments.iter().map(|item| item.duration_ms).sum::<i64>(),
        20_000
    );
}
