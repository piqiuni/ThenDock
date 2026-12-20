#![allow(dead_code)]

use chrono::{TimeZone, Utc};
use thendock_core::{
    Capabilities, Gap, GapReason, Observation, SourceKind, SourceRef, Timestamp, VisualEvidence,
    WindowSnapshot, WorkspaceSnapshot,
};

pub fn ts(hour: u32, minute: u32, second: u32) -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 18, hour, minute, second)
        .single()
        .expect("valid synthetic timestamp")
}

pub fn observation(
    id: &str,
    kind: SourceKind,
    adapter: &str,
    observed_at: Timestamp,
) -> Observation {
    Observation {
        id: id.into(),
        device_id: "device-synthetic-1".into(),
        source: SourceRef::new(kind, adapter).with_version("synthetic-1.0"),
        object_id: format!("object-{id}"),
        observed_at,
        recorded_at: observed_at,
        capabilities: Capabilities::all_supported(),
        title: None,
        app: None,
        project: None,
        uri: None,
        searchable_text: None,
        version: None,
        git: None,
        restore: None,
        payload: serde_json::json!({"synthetic": true}),
    }
}

pub fn snapshot(id: &str, device: &str, observed_at: Timestamp) -> WorkspaceSnapshot {
    WorkspaceSnapshot {
        id: id.into(),
        device_id: device.into(),
        observed_at,
        recorded_at: observed_at,
        windows: vec![WindowSnapshot {
            app: "SyntheticApp".into(),
            title: Some("synthetic window".into()),
            stable_id: Some(format!("stable-{id}")),
            pid: Some(42),
            focused: true,
            minimized: false,
            visible: true,
            bounds: None,
            virtual_desktop: Some("desktop-synthetic".into()),
            restore: None,
        }],
        virtual_desktop: Some("desktop-synthetic".into()),
        displays: Vec::new(),
    }
}

pub fn visual(id: &str, device: &str, display: &str, captured_at: Timestamp) -> VisualEvidence {
    VisualEvidence {
        id: id.into(),
        device_id: device.into(),
        display_id: display.into(),
        captured_at,
        recorded_at: captured_at,
        blob_id: format!("blob-{id}"),
        content_hash: format!("sha256-synthetic-{id}"),
        width: 1280,
        height: 720,
        mime_type: "image/png".into(),
        duplicate_of: None,
        ocr_text: None,
        related_observation_ids: Vec::new(),
    }
}

pub fn gap(id: &str, device: Option<&str>, start: Timestamp, end: Timestamp) -> Gap {
    Gap {
        id: id.into(),
        device_id: device.map(str::to_owned),
        start,
        end,
        reason: GapReason::Locked,
        detail: Some("synthetic gap".into()),
    }
}
