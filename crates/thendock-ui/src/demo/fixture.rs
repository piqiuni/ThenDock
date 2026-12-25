use chrono::{TimeZone, Utc};
use serde_json::json;
use thendock_core::{
    Capabilities, Gap, GapReason, Observation, RestoreTarget, SourceKind, SourceRef,
    SyntheticScene, Timestamp, VersionEvidence, VisualEvidence, WindowSnapshot, WorkspaceSnapshot,
};

pub(super) fn demo_blob_bytes() -> Vec<u8> {
    r##"<svg viewBox="0 0 960 540" role="img" aria-label="Synthetic desktop evidence">
<rect width="960" height="540" fill="#17231d"/>
<rect x="28" y="28" width="904" height="48" rx="6" fill="#26362e"/>
<circle cx="58" cy="52" r="9" fill="#ff6b5f"/><circle cx="86" cy="52" r="9" fill="#f2bd4c"/>
<circle cx="114" cy="52" r="9" fill="#55c88f"/>
<rect x="28" y="96" width="594" height="416" rx="6" fill="#f6faf8"/>
<rect x="58" y="128" width="310" height="22" rx="4" fill="#123e31"/>
<rect x="58" y="174" width="504" height="14" rx="4" fill="#bfd0c7"/>
<rect x="58" y="208" width="432" height="14" rx="4" fill="#bfd0c7"/>
<rect x="58" y="242" width="478" height="14" rx="4" fill="#d9e5df"/>
<rect x="58" y="296" width="504" height="172" rx="6" fill="#e4efe9"/>
<text x="78" y="330" font-family="Segoe UI, sans-serif" font-size="22" fill="#0b6b52">ERR_42: [连接] 超时!</text>
<rect x="642" y="96" width="290" height="416" rx="6" fill="#22312a"/>
<rect x="668" y="126" width="238" height="16" rx="4" fill="#7ed5b5"/>
<rect x="668" y="162" width="190" height="12" rx="4" fill="#587166"/>
<rect x="668" y="196" width="222" height="12" rx="4" fill="#587166"/>
<rect x="668" y="250" width="238" height="112" rx="6" fill="#30453b"/>
<text x="686" y="292" font-family="Segoe UI, sans-serif" font-size="18" fill="#eaf4ef">SYNTHETIC EVIDENCE</text>
<text x="686" y="326" font-family="Consolas, monospace" font-size="15" fill="#9bb5a8">screen/system</text>
    </svg>"##
        .as_bytes()
        .to_vec()
}

fn at(hour: u32, minute: u32, second: u32) -> Timestamp {
    Utc.with_ymd_and_hms(2026, 12, 18, hour, minute, second)
        .single()
        .expect("valid synthetic timestamp")
}

fn restore(kind: &str, value: &str, app: &str) -> RestoreTarget {
    RestoreTarget {
        kind: kind.to_owned(),
        value: value.to_owned(),
        app: Some(app.to_owned()),
        ..RestoreTarget::default()
    }
}

pub(super) fn demo_scene() -> SyntheticScene {
    let browser_at = at(15, 30, 0);
    let editor_at = at(15, 28, 0);
    let agent_at = at(15, 26, 0);
    let snap_at = at(15, 29, 30);
    let shot_at = at(15, 27, 20);

    let browser = Observation {
        id: "obs-browser-review".to_owned(),
        device_id: "device-demo".to_owned(),
        source: SourceRef::new(SourceKind::Browser, "chrome").with_version("demo-1"),
        object_id: "https://demo.invalid/docs/timeline?tab=review&lang=zh".to_owned(),
        observed_at: browser_at,
        recorded_at: browser_at,
        capabilities: Capabilities::all_supported(),
        title: Some("ThenDock 时间轴评审 · 演示文档".to_owned()),
        app: Some("Chrome".to_owned()),
        project: Some("ThenDock".to_owned()),
        uri: Some("https://demo.invalid/docs/timeline?tab=review&lang=zh".to_owned()),
        searchable_text: Some("时间轴 证据检索 评审记录 中文短词 实验".to_owned()),
        version: None,
        git: None,
        restore: Some(restore(
            "url",
            "https://demo.invalid/docs/timeline?tab=review&lang=zh",
            "Chrome",
        )),
        payload: json!({"tab_group": "review"}),
    };

    let mut observations = vec![browser];
    observations.push(editor_observation(editor_at));
    observations.push(agent_observation(agent_at));
    observations.push(Observation {
        id: "obs-future".to_owned(),
        observed_at: at(15, 40, 0),
        recorded_at: at(15, 40, 0),
        ..observations[0].clone()
    });

    SyntheticScene {
        observations,
        snapshots: vec![workspace_snapshot(snap_at)],
        visual_evidence: vec![visual_evidence(shot_at)],
        gaps: vec![locked_gap()],
        ..SyntheticScene::default()
    }
}

fn editor_observation(observed_at: Timestamp) -> Observation {
    Observation {
        id: "obs-editor-error".to_owned(),
        device_id: "device-demo".to_owned(),
        source: SourceRef::new(SourceKind::Editor, "vscode"),
        object_id: "/work/demo/results-2026.csv".to_owned(),
        observed_at,
        recorded_at: observed_at,
        capabilities: Capabilities::all_supported(),
        title: Some("results-2026.csv — 实验数据".to_owned()),
        app: Some("VS Code".to_owned()),
        project: Some("实验项目".to_owned()),
        uri: Some("file:///work/demo/results-2026.csv".to_owned()),
        searchable_text: Some("ERR_42: [连接] 超时! 检查 results-2026.csv".to_owned()),
        version: Some(VersionEvidence {
            kind: "content_hash".to_owned(),
            value: "sha256:synthetic-demo".to_owned(),
            detail: Some("Synthetic fixture version".to_owned()),
            observed_at: Some(observed_at),
        }),
        git: None,
        restore: Some(restore("file", "/work/demo/results-2026.csv", "VS Code")),
        payload: json!({"line": 42, "column": 8}),
    }
}

fn agent_observation(observed_at: Timestamp) -> Observation {
    Observation {
        id: "obs-agent-fix".to_owned(),
        device_id: "device-demo".to_owned(),
        source: SourceRef::new(SourceKind::Agent, "codex"),
        object_id: "session-demo-06".to_owned(),
        observed_at,
        recorded_at: observed_at,
        capabilities: Capabilities::view_only(),
        title: Some("修复时间轴检索".to_owned()),
        app: Some("Codex".to_owned()),
        project: Some("ThenDock".to_owned()),
        uri: None,
        searchable_text: Some("中文短词 实验 证据 对比".to_owned()),
        version: None,
        git: None,
        restore: None,
        payload: json!({"messages": 12}),
    }
}

fn workspace_snapshot(observed_at: Timestamp) -> WorkspaceSnapshot {
    WorkspaceSnapshot {
        id: "snap-demo-1530".to_owned(),
        device_id: "device-demo".to_owned(),
        observed_at,
        recorded_at: observed_at,
        windows: vec![
            WindowSnapshot {
                app: "chrome.exe".to_owned(),
                title: Some("ThenDock 时间轴评审 · 演示文档".to_owned()),
                stable_id: Some("window-demo-browser".to_owned()),
                pid: Some(4201),
                focused: true,
                minimized: false,
                visible: true,
                bounds: None,
                virtual_desktop: Some("desktop-1".to_owned()),
                restore: Some(restore(
                    "url",
                    "https://demo.invalid/docs/timeline?tab=review&lang=zh",
                    "Chrome",
                )),
            },
            WindowSnapshot {
                app: "Code.exe".to_owned(),
                title: Some("results-2026.csv".to_owned()),
                stable_id: Some("window-demo-editor".to_owned()),
                pid: Some(4202),
                focused: false,
                minimized: true,
                visible: false,
                bounds: None,
                virtual_desktop: Some("desktop-1".to_owned()),
                restore: None,
            },
        ],
        virtual_desktop: Some("desktop-1".to_owned()),
        displays: vec![],
    }
}

fn visual_evidence(captured_at: Timestamp) -> VisualEvidence {
    VisualEvidence {
        id: "shot-demo-1".to_owned(),
        device_id: "device-demo".to_owned(),
        display_id: "display-demo-1".to_owned(),
        captured_at,
        recorded_at: captured_at,
        blob_id: "demo-shot-1".to_owned(),
        content_hash: "phash:demo-0001".to_owned(),
        width: 960,
        height: 540,
        mime_type: "image/svg+xml".to_owned(),
        duplicate_of: None,
        ocr_text: None,
        related_observation_ids: vec!["obs-editor-error".to_owned()],
    }
}

fn locked_gap() -> Gap {
    Gap {
        id: "gap-demo-locked".to_owned(),
        device_id: Some("device-demo".to_owned()),
        start: at(15, 31, 0),
        end: at(15, 33, 0),
        reason: GapReason::Locked,
        detail: Some("workstation locked".to_owned()),
    }
}
