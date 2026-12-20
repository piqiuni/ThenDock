mod common;

use std::sync::Arc;

use chrono::Duration;
use common::{engine_with, t0, window, ManualClock};
use thendock_activity::{
    ActivityConfig, ActivityEvent, MemoryActivitySink, MemoryRunMarkerStore, WindowInfo,
    WorkspaceState,
};
use thendock_core::{DisplayInfo, WindowBounds};

#[test]
fn default_snapshot_cadence_is_five_minutes_and_inventory_is_complete() {
    let config = ActivityConfig::default();
    assert_eq!(config.snapshot_interval_secs, 300);
    let start = t0();
    let clock = ManualClock::new(start);
    let sink = Arc::new(MemoryActivitySink::new());
    let markers = Arc::new(MemoryRunMarkerStore::new());
    let mut engine = engine_with(config, clock.clone(), sink.clone(), markers);
    engine.start(start).unwrap();

    let foreground = WindowInfo::new(
        "synthetic-editor",
        Some("workspace://synthetic/project-alpha".to_owned()),
    )
    .with_title("Synthetic Alpha")
    .with_hints(Some(987_654_321), Some(4321))
    .with_virtual_desktop("desktop-a")
    .with_bounds(WindowBounds {
        x: 0,
        y: 0,
        width: 1200,
        height: 800,
    });
    engine
        .handle_event(
            start,
            ActivityEvent::ForegroundChanged(Some(foreground.clone())),
        )
        .unwrap();

    let background = window("synthetic-browser", "workspace://browser/main", 202)
        .with_minimized(false)
        .with_virtual_desktop("desktop-a");
    let minimized = window("synthetic-notes", "workspace://notes/inbox", 303)
        .with_minimized(true)
        .with_virtual_desktop("desktop-b");
    let displays = vec![
        DisplayInfo {
            id: "synthetic-display-1".to_owned(),
            bounds: Some(WindowBounds {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }),
            scale_factor: None,
            primary: true,
        },
        DisplayInfo {
            id: "synthetic-display-2".to_owned(),
            bounds: Some(WindowBounds {
                x: 1920,
                y: 0,
                width: 2560,
                height: 1440,
            }),
            scale_factor: None,
            primary: false,
        },
    ];
    let workspace = WorkspaceState {
        foreground: Some(foreground),
        windows: vec![background, minimized],
        displays,
        virtual_desktop: Some("desktop-a".to_owned()),
    };

    engine
        .observe_tick(start + Duration::seconds(299), Some(workspace.clone()))
        .unwrap();
    assert!(sink.snapshots().is_empty());

    clock.set(start + Duration::seconds(300));
    engine
        .observe_tick(start + Duration::seconds(300), Some(workspace))
        .unwrap();
    let snapshots = sink.snapshots();
    assert_eq!(snapshots.len(), 1);
    let snapshot = &snapshots[0];
    assert_eq!(snapshot.observed_at, start + Duration::seconds(300));
    assert_eq!(snapshot.recorded_at, start + Duration::seconds(300));
    assert_eq!(snapshot.virtual_desktop.as_deref(), Some("desktop-a"));
    assert_eq!(snapshot.displays.len(), 2);
    assert!(snapshot.displays[0].primary);
    assert!(!snapshot.displays[1].primary);
    assert_eq!(snapshot.windows.len(), 3);

    let focused: Vec<_> = snapshot
        .windows
        .iter()
        .filter(|item| item.focused)
        .collect();
    assert_eq!(focused.len(), 1);
    assert_eq!(
        focused[0].stable_id.as_deref(),
        Some("workspace://synthetic/project-alpha")
    );
    assert!(snapshot.windows.iter().any(|item| item.minimized
        && item.stable_id.as_deref() == Some("workspace://notes/inbox")
        && item.virtual_desktop.as_deref() == Some("desktop-b")
        && item.bounds.is_some()));
    assert!(
        snapshot
            .windows
            .iter()
            .any(|item| !item.focused
                && item.stable_id.as_deref() == Some("workspace://browser/main"))
    );
    assert_eq!(focused[0].pid, Some(4321));

    let encoded = serde_json::to_string(snapshot).unwrap();
    assert!(!encoded.contains("987654321"));
    assert!(!encoded.contains("hwnd"));
}

#[test]
fn configured_snapshot_cadence_is_honored_without_persisting_handle_fields() {
    let config = ActivityConfig {
        snapshot_interval_secs: 60,
        ..ActivityConfig::default()
    };
    let start = t0();
    let clock = ManualClock::new(start);
    let sink = Arc::new(MemoryActivitySink::new());
    let markers = Arc::new(MemoryRunMarkerStore::new());
    let mut engine = engine_with(config, clock, sink.clone(), markers);
    engine.start(start).unwrap();

    let foreground = window("synthetic-editor", "workspace://project", 555_555_555);
    engine
        .handle_event(
            start,
            ActivityEvent::ForegroundChanged(Some(foreground.clone())),
        )
        .unwrap();
    let background =
        window("synthetic-browser", "workspace://browser", 666_666_666).with_minimized(true);
    let workspace = WorkspaceState {
        foreground: Some(foreground),
        windows: vec![background],
        displays: Vec::new(),
        virtual_desktop: Some("desktop-synthetic-a".to_owned()),
    };

    assert!(!engine.snapshot_due(start + Duration::seconds(59)));
    engine
        .observe_tick(start + Duration::seconds(59), None)
        .unwrap();
    assert!(sink.snapshots().is_empty());
    assert!(engine.snapshot_due(start + Duration::seconds(60)));
    engine
        .observe_tick(start + Duration::seconds(60), Some(workspace))
        .unwrap();

    let snapshots = sink.snapshots();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].observed_at, start + Duration::seconds(60));
    assert_eq!(snapshots[0].windows.len(), 2);
    assert!(snapshots[0].windows.iter().any(|item| item.minimized));
    let encoded = serde_json::to_string(&snapshots[0]).unwrap();
    assert!(!encoded.contains("555555555"));
    assert!(!encoded.contains("666666666"));
    assert!(!encoded.contains("hwnd"));
}
