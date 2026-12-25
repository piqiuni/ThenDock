#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use chrono::{TimeZone, Utc};
use thendock_activity::{
    ActivityConfig, ActivityEngine, ActivitySink, MemoryActivitySink, MemoryRunMarkerStore,
    RunMarkerStore, WindowInfo,
};
use thendock_core::{Clock, Timestamp, WindowBounds};

pub struct ManualClock {
    now: Mutex<Timestamp>,
}

impl ManualClock {
    pub fn new(now: Timestamp) -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(now),
        })
    }

    pub fn set(&self, now: Timestamp) {
        *self.now.lock().unwrap() = now;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Timestamp {
        *self.now.lock().unwrap()
    }
}

pub fn utc(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Timestamp {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, second)
        .single()
        .expect("valid synthetic timestamp")
}

pub fn t0() -> Timestamp {
    utc(2026, 1, 15, 9, 0, 0)
}

pub fn window(app: &str, stable_id: &str, hwnd: u64) -> WindowInfo {
    WindowInfo::new(app, Some(stable_id.to_owned()))
        .with_title(format!("Synthetic {app} document"))
        .with_hints(Some(hwnd), Some(hwnd as u32 + 100))
        .with_bounds(WindowBounds {
            x: 10,
            y: 20,
            width: 800,
            height: 600,
        })
        .with_virtual_desktop("desktop-synthetic-a")
}

pub fn engine_with(
    config: ActivityConfig,
    clock: Arc<ManualClock>,
    sink: Arc<dyn ActivitySink>,
    markers: Arc<dyn RunMarkerStore>,
) -> ActivityEngine {
    ActivityEngine::new(config, "synthetic-device", clock, sink, markers)
        .expect("engine configuration")
}

pub fn test_engine(
    config: ActivityConfig,
) -> (
    ActivityEngine,
    Arc<ManualClock>,
    Arc<MemoryActivitySink>,
    Arc<MemoryRunMarkerStore>,
) {
    let clock = ManualClock::new(t0());
    let sink = Arc::new(MemoryActivitySink::new());
    let markers = Arc::new(MemoryRunMarkerStore::new());
    let engine = engine_with(config, clock.clone(), sink.clone(), markers.clone());
    (engine, clock, sink, markers)
}
