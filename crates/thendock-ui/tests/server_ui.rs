use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use thendock_core::{AgentGrant, CoreResult};
use thendock_ui::{
    canonical_evidence_path, DisabledOcr, EvidenceDetail, MemoryBlobStore, MemoryContextStore,
    ResolvedTheme, SessionSnapshot, ThemePreference, TimelineResult, TrayControl, UiLifecycle,
    UiServer, UiServerConfig, UiServerOptions, UiService, UiSettingsStore, WindowClosePolicy,
    APP_JS, INDEX_HTML, RESTORE_PANEL_JS, STYLES_CSS,
};

fn authenticated_client(server: &UiServer) -> reqwest::Client {
    let launch = server.session_launch().expect("session launch");
    let mut bytes = Vec::new();
    launch.write_stdin(&mut bytes).expect("serialize session");
    let wire: serde_json::Value = serde_json::from_slice(&bytes).expect("session JSON");
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        format!("Bearer {}", wire["bearer_token"].as_str().expect("bearer"))
            .parse()
            .expect("bearer header"),
    );
    headers.insert(
        "x-thendock-csrf",
        wire["csrf_token"]
            .as_str()
            .expect("csrf")
            .parse()
            .expect("csrf header"),
    );
    headers.insert(
        reqwest::header::ORIGIN,
        launch.endpoint().parse().expect("origin header"),
    );
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .default_headers(headers)
        .build()
        .expect("authenticated http client")
}

#[derive(Default)]
struct MemorySettingsStore {
    theme: Mutex<Option<ThemePreference>>,
    saves: AtomicUsize,
}

impl UiSettingsStore for MemorySettingsStore {
    fn load_theme(&self) -> CoreResult<Option<ThemePreference>> {
        Ok(*self.theme.lock().expect("theme lock"))
    }

    fn save_theme(&self, theme: ThemePreference) -> CoreResult<()> {
        self.saves.fetch_add(1, Ordering::SeqCst);
        *self.theme.lock().expect("theme lock") = Some(theme);
        Ok(())
    }
}

fn at(hour: u32, minute: u32, second: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 18, hour, minute, second)
        .single()
        .expect("valid timestamp")
}

#[test]
fn theme_preference_supports_light_dark_and_system_resolution() {
    assert_eq!(ThemePreference::Light.resolve(true), ResolvedTheme::Light);
    assert_eq!(ThemePreference::Dark.resolve(false), ResolvedTheme::Dark);
    assert_eq!(ThemePreference::System.resolve(false), ResolvedTheme::Light);
    assert_eq!(ThemePreference::System.resolve(true), ResolvedTheme::Dark);
}

#[test]
fn static_assets_expose_theme_filters_ocr_and_lifecycle_controls() {
    assert!(INDEX_HTML.contains("data-theme-choice=\"system\""));
    assert!(INDEX_HTML.contains("data-granularity=\"hour\""));
    assert!(INDEX_HTML.contains("id=\"ocr-toggle\""));
    assert!(INDEX_HTML.contains("id=\"close-window\""));
    assert!(INDEX_HTML.contains("id=\"window-closed\""));
    assert!(INDEX_HTML.contains("id=\"reopen-window\""));
    assert!(INDEX_HTML.contains("id=\"open-restore-panel\""));
    assert!(INDEX_HTML.contains("/restore-panel.js"));
    assert!(RESTORE_PANEL_JS.contains("/api/restore/preview"));
    assert!(RESTORE_PANEL_JS.contains("/api/restore/confirm"));
    assert!(RESTORE_PANEL_JS.contains("/api/restore/cancel"));
    assert!(STYLES_CSS.contains("prefers-color-scheme: dark"));
    assert!(STYLES_CSS.contains(":root[data-theme=\"dark\"]"));
    assert!(STYLES_CSS.contains(":root[data-theme=\"light\"]"));
    assert!(APP_JS.contains("/api/quick-search"));
    assert!(APP_JS.contains("/api/timeline"));
    assert!(APP_JS.contains("/api/ocr"));
    assert!(APP_JS.contains("/api/theme"));
    assert!(APP_JS.contains("/api/window/close"));
    assert!(APP_JS.contains("window-closed"));
    assert!(APP_JS.contains("reopen-window"));
}

#[test]
fn evidence_inspector_exposes_controlled_zoom_and_media_cleanup_hooks() {
    assert!(INDEX_HTML.contains("id=\"evidence-zoom-out\""));
    assert!(INDEX_HTML.contains("id=\"evidence-zoom-level\""));
    assert!(INDEX_HTML.contains("id=\"evidence-zoom-in\""));
    assert!(INDEX_HTML.contains("id=\"evidence-zoom-reset\""));
    assert!(INDEX_HTML.contains("id=\"i-zoom-in\""));
    assert!(INDEX_HTML.contains("id=\"i-zoom-out\""));
    assert!(STYLES_CSS.contains(".visual-zoom"));
    assert!(STYLES_CSS.contains("overflow: auto"));
    assert!(APP_JS.contains("const EVIDENCE_ZOOM_STEPS = [100, 150, 200]"));
    assert!(APP_JS.contains("state.evidenceRequest !== controller"));
    assert!(APP_JS.contains("URL.revokeObjectURL(state.evidenceObjectUrl)"));
    assert!(APP_JS.contains("resetEvidenceZoom()"));
}

#[test]
fn browser_delete_requires_two_confirmations_before_posting() {
    let start = APP_JS
        .find("async function deleteSelected()")
        .expect("delete handler");
    let body = &APP_JS[start..];
    let end = body
        .find("async function closeWindow")
        .expect("next handler");
    let handler = &body[..end];
    let first_confirm = handler.find("window.confirm(").expect("first confirmation");
    let second_confirm = handler[first_confirm + 1..]
        .find("window.confirm(")
        .map(|offset| first_confirm + 1 + offset)
        .expect("second confirmation");
    let request = handler.find("api(\"/api/delete\"").expect("delete request");
    assert_eq!(handler.matches("if (!window.confirm(").count(), 2);
    assert!(first_confirm < second_confirm);
    assert!(second_confirm < request);
    assert!(handler.contains("confirm: true"));
    assert!(handler.contains("second_confirmation: true"));
}

#[test]
fn canonical_evidence_path_encodes_path_segments() {
    assert_eq!(
        canonical_evidence_path("shot/demo 1?"),
        "/api/evidence/shot%2Fdemo%201%3F/content"
    );
    assert_eq!(
        canonical_evidence_path("shot-demo_1.svg"),
        "/api/evidence/shot-demo_1.svg/content"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_window_exits_ui_server_while_tray_runtime_continues() {
    let service = UiService::demo();
    let lifecycle = service.lifecycle();
    let tray = lifecycle.tray();
    let server = UiServer::bind(
        service,
        UiServerConfig {
            theme: ThemePreference::Dark,
            ..UiServerConfig::default()
        },
    )
    .await
    .expect("bind server");
    let client = authenticated_client(&server);
    let base = format!("http://{}", server.local_addr().expect("local address"));
    let join = tokio::spawn(server.run());
    let session: SessionSnapshot = client
        .get(format!("{base}/api/session"))
        .send()
        .await
        .expect("session response")
        .error_for_status()
        .expect("session status")
        .json()
        .await
        .expect("session json");
    assert_eq!(session.theme, ThemePreference::Dark);
    assert!(session.tray.running);
    assert!(!session.ocr.enabled);

    let closing: serde_json::Value = client
        .post(format!("{base}/api/window/close"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("close response")
        .error_for_status()
        .expect("close status")
        .json()
        .await
        .expect("close json");
    assert_eq!(closing["closing"], true);
    assert_eq!(closing["window_closed"], true);
    assert_eq!(closing["server_stopping"], true);
    assert_eq!(closing["background_running"], false);
    assert_eq!(closing["tray"]["running"], true);
    let server_result = tokio::time::timeout(Duration::from_secs(4), join)
        .await
        .expect("UI process should exit after close")
        .expect("server task");
    assert!(server_result.is_ok());
    assert!(lifecycle.is_closed());
    assert!(tray.status().running);
    assert!(!tray.status().paused);
    tray.set_paused(true);
    assert!(
        tray.status().paused,
        "tray must keep operating after UI exits"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn detached_window_close_keeps_background_server_and_controller_alive() {
    let control = Arc::new(SharedTrayControl {
        paused: AtomicBool::new(false),
        updates: AtomicUsize::new(0),
    });
    let lifecycle = Arc::new(UiLifecycle::with_control_and_window_close_policy(
        control.clone(),
        WindowClosePolicy::KeepServerRunning,
    ));
    let service = UiService::new(
        Arc::new(MemoryContextStore::demo()),
        Arc::new(MemoryBlobStore::demo()),
        Arc::new(DisabledOcr),
        lifecycle.clone(),
    );
    let server = UiServer::bind(service, UiServerConfig::default())
        .await
        .expect("bind detached server");
    let client = authenticated_client(&server);
    let base = format!("http://{}", server.local_addr().expect("local address"));
    let join = tokio::spawn(server.run());

    let closing: serde_json::Value = client
        .post(format!("{base}/api/window/close"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("close response")
        .error_for_status()
        .expect("close status")
        .json()
        .await
        .expect("close json");
    assert_eq!(closing["window_closed"], true);
    assert_eq!(closing["server_stopping"], false);
    assert_eq!(closing["background_running"], true);
    assert_eq!(closing["tray"]["running"], true);
    assert!(!join.is_finished());
    assert!(!lifecycle.is_closed());

    let health = client
        .get(format!("{base}/healthz"))
        .send()
        .await
        .expect("health after detached close")
        .error_for_status()
        .expect("health status");
    assert_eq!(health.status(), reqwest::StatusCode::OK);
    let paused: serde_json::Value = client
        .post(format!("{base}/api/tray"))
        .json(&serde_json::json!({"paused": true}))
        .send()
        .await
        .expect("tray pause")
        .error_for_status()
        .expect("tray pause status")
        .json()
        .await
        .expect("tray pause json");
    assert_eq!(paused["paused"], true);
    assert!(control.paused.load(Ordering::SeqCst));
    assert_eq!(control.updates.load(Ordering::SeqCst), 1);

    lifecycle.request_close();
    let result = tokio::time::timeout(Duration::from_secs(4), join)
        .await
        .expect("detached server should exit on host shutdown")
        .expect("server task");
    assert!(result.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn theme_api_requires_manage_and_persists_through_the_settings_store() {
    let denied_store = Arc::new(MemorySettingsStore::default());
    let denied_service = UiService::demo()
        .with_options(UiServerOptions {
            max_limit: 200,
            access: AgentGrant::read_only_metadata("metadata-reader"),
        })
        .with_settings_store(denied_store.clone());
    let denied_lifecycle = denied_service.lifecycle();
    let denied_server = UiServer::bind(
        denied_service,
        UiServerConfig {
            theme: ThemePreference::Light,
            ..UiServerConfig::default()
        },
    )
    .await
    .expect("bind denied theme server");
    let client = authenticated_client(&denied_server);
    let denied_base = format!(
        "http://{}",
        denied_server.local_addr().expect("denied local address")
    );
    let denied_join = tokio::spawn(denied_server.run());
    let denied = client
        .post(format!("{denied_base}/api/theme"))
        .json(&serde_json::json!({"theme": "dark"}))
        .send()
        .await
        .expect("denied theme response");
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);
    let denied_body: serde_json::Value = denied.json().await.expect("denied theme JSON");
    assert_eq!(denied_body["error"]["code"], "permission_denied");
    assert_eq!(denied_store.saves.load(Ordering::SeqCst), 0);
    assert_eq!(denied_store.load_theme().expect("load denied store"), None);
    let denied_session: SessionSnapshot = client
        .get(format!("{denied_base}/api/session"))
        .send()
        .await
        .expect("denied session response")
        .error_for_status()
        .expect("denied session status")
        .json()
        .await
        .expect("denied session JSON");
    assert_eq!(denied_session.theme, ThemePreference::Light);
    denied_lifecycle.request_close();
    tokio::time::timeout(Duration::from_secs(4), denied_join)
        .await
        .expect("denied server exit timed out")
        .expect("denied server task")
        .expect("denied server result");

    let store = Arc::new(MemorySettingsStore::default());
    let service = UiService::demo().with_settings_store(store.clone());
    let lifecycle = service.lifecycle();
    let server = UiServer::bind(service, UiServerConfig::default())
        .await
        .expect("bind theme server");
    let client = authenticated_client(&server);
    let base = format!("http://{}", server.local_addr().expect("local address"));
    let join = tokio::spawn(server.run());
    let updated: serde_json::Value = client
        .post(format!("{base}/api/theme"))
        .json(&serde_json::json!({"theme": "dark"}))
        .send()
        .await
        .expect("theme response")
        .error_for_status()
        .expect("theme status")
        .json()
        .await
        .expect("theme JSON");
    assert_eq!(updated["theme"], "dark");
    assert_eq!(
        store.load_theme().expect("load theme"),
        Some(ThemePreference::Dark)
    );
    assert_eq!(store.saves.load(Ordering::SeqCst), 1);
    let session: SessionSnapshot = client
        .get(format!("{base}/api/session"))
        .send()
        .await
        .expect("updated session response")
        .error_for_status()
        .expect("updated session status")
        .json()
        .await
        .expect("updated session JSON");
    assert_eq!(session.theme, ThemePreference::Dark);
    lifecycle.request_close();
    tokio::time::timeout(Duration::from_secs(4), join)
        .await
        .expect("theme server exit timed out")
        .expect("theme server task")
        .expect("theme server result");

    let stored_theme = store
        .load_theme()
        .expect("reload theme")
        .expect("stored theme");
    let restarted = UiService::demo()
        .with_theme(stored_theme)
        .with_settings_store(store.clone());
    let restarted_lifecycle = restarted.lifecycle();
    let restarted_server = UiServer::bind(
        restarted,
        UiServerConfig {
            theme: stored_theme,
            ..UiServerConfig::default()
        },
    )
    .await
    .expect("bind restarted theme server");
    let restarted_client = authenticated_client(&restarted_server);
    let restarted_base = format!(
        "http://{}",
        restarted_server
            .local_addr()
            .expect("restarted local address")
    );
    let restarted_join = tokio::spawn(restarted_server.run());
    let restarted_session: SessionSnapshot = restarted_client
        .get(format!("{restarted_base}/api/session"))
        .send()
        .await
        .expect("restarted session response")
        .error_for_status()
        .expect("restarted session status")
        .json()
        .await
        .expect("restarted session JSON");
    assert_eq!(restarted_session.theme, ThemePreference::Dark);
    restarted_lifecycle.request_close();
    tokio::time::timeout(Duration::from_secs(4), restarted_join)
        .await
        .expect("restarted server exit timed out")
        .expect("restarted server task")
        .expect("restarted server result");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_ui_serves_assets_filters_search_evidence_ocr_and_tray() {
    let service = UiService::demo();
    let lifecycle = service.lifecycle();
    let server = UiServer::bind(service, UiServerConfig::default())
        .await
        .expect("bind server");
    let client = authenticated_client(&server);
    let base = format!("http://{}", server.local_addr().expect("local address"));
    let join = tokio::spawn(server.run());

    let html = client
        .get(format!("{base}/"))
        .send()
        .await
        .expect("index response")
        .error_for_status()
        .expect("index status")
        .text()
        .await
        .expect("index body");
    assert!(
        html.contains("ThenDock")
            && html.contains("id=\"ocr-toggle\"")
            && html.contains("id=\"open-modules\"")
            && html.contains("/modules-panel.js")
            && html.contains("/shell-bridge.js")
    );
    assert!(html.contains("id=\"restore-panel\""));
    let css = client
        .get(format!("{base}/styles.css"))
        .send()
        .await
        .expect("css response")
        .error_for_status()
        .expect("css status")
        .text()
        .await
        .expect("css body");
    assert!(css.contains("prefers-color-scheme: dark"));
    let modules_js = client
        .get(format!("{base}/modules-panel.js"))
        .send()
        .await
        .expect("modules panel response")
        .error_for_status()
        .expect("modules panel status")
        .text()
        .await
        .expect("modules panel body");
    assert!(modules_js.contains("/api/modules/toggle") && modules_js.contains("fail_closed"));
    let quick_html = client
        .get(format!("{base}/quick-search.html"))
        .send()
        .await
        .expect("quick search response")
        .error_for_status()
        .expect("quick search status")
        .text()
        .await
        .expect("quick search body");
    assert!(quick_html.contains("id=\"quick-input\"") && quick_html.contains("/quick-search.js"));
    let quick_js = client
        .get(format!("{base}/quick-search.js"))
        .send()
        .await
        .expect("quick search script response")
        .error_for_status()
        .expect("quick search script status")
        .text()
        .await
        .expect("quick search script body");
    assert!(quick_js.contains("/api/quick-search") && quick_js.contains("close-quick-search"));
    let restore_panel = client
        .get(format!("{base}/restore-panel.js"))
        .send()
        .await
        .expect("restore panel response")
        .error_for_status()
        .expect("restore panel status")
        .text()
        .await
        .expect("restore panel body");
    assert!(restore_panel.contains("/api/restore/preview"));

    let query = [
        ("from", at(15, 0, 0).to_rfc3339()),
        ("to", at(16, 0, 0).to_rfc3339()),
        ("at", at(15, 32, 0).to_rfc3339()),
        ("granularity", "fifteen_minutes".to_owned()),
        ("timezone_offset_minutes", "0".to_owned()),
    ];
    let timeline: TimelineResult = client
        .get(format!("{base}/api/timeline"))
        .query(&query)
        .send()
        .await
        .expect("timeline response")
        .error_for_status()
        .expect("timeline status")
        .json()
        .await
        .expect("timeline json");
    assert_eq!(timeline.buckets.len(), 4);
    assert_eq!(timeline.query_at, at(15, 32, 0));
    assert_eq!(timeline.gaps.len(), 1);
    let browser = timeline
        .lanes
        .iter()
        .find(|lane| lane.source.adapter == "chrome")
        .expect("browser lane");
    assert_eq!(browser.observed_at, Some(at(15, 30, 0)));
    assert_eq!(browser.delta_seconds, Some(120));
    assert!(timeline
        .lanes
        .iter()
        .flat_map(|lane| &lane.items)
        .all(|item| item.id != "obs-future"));

    let local_day_query = [
        ("date", "2026-12-18".to_owned()),
        ("granularity", "hour".to_owned()),
        ("timezone_offset_minutes", "480".to_owned()),
    ];
    let local_day: TimelineResult = client
        .get(format!("{base}/api/timeline"))
        .query(&local_day_query)
        .send()
        .await
        .expect("local day response")
        .error_for_status()
        .expect("local day status")
        .json()
        .await
        .expect("local day json");
    let local_day_start = Utc
        .with_ymd_and_hms(2026, 12, 17, 16, 0, 0)
        .single()
        .expect("valid local day start");
    assert_eq!(local_day.timezone_offset_minutes, 480);
    assert_eq!(local_day.from, local_day_start);
    assert_eq!(local_day.to, at(16, 0, 0));
    assert_eq!(local_day.query_at, local_day.to);
    assert!(local_day
        .lanes
        .iter()
        .flat_map(|lane| &lane.items)
        .any(|item| item.id == "obs-browser-review"));

    let search_query = [
        ("q", "ERR_42: [连接] 超时!".to_owned()),
        ("limit", "10".to_owned()),
    ];
    let quick: serde_json::Value = client
        .get(format!("{base}/api/quick-search"))
        .query(&search_query)
        .send()
        .await
        .expect("quick response")
        .error_for_status()
        .expect("quick status")
        .json()
        .await
        .expect("quick json");
    let management: serde_json::Value = client
        .get(format!("{base}/api/search"))
        .query(&search_query)
        .send()
        .await
        .expect("search response")
        .error_for_status()
        .expect("search status")
        .json()
        .await
        .expect("search json");
    assert_eq!(quick, management);
    assert_eq!(
        quick["observations"][0]["observation"]["id"],
        "obs-editor-error"
    );

    let at_query = [("at", at(15, 32, 0).to_rfc3339())];
    let detail: EvidenceDetail = client
        .get(format!("{base}/api/evidence/shot-demo-1"))
        .query(&at_query)
        .send()
        .await
        .expect("detail response")
        .error_for_status()
        .expect("detail status")
        .json()
        .await
        .expect("detail json");
    assert_eq!(detail.delta_seconds, 280);
    assert_eq!(detail.related_observations[0].id, "obs-editor-error");
    assert_eq!(detail.content_path, canonical_evidence_path("shot-demo-1"));
    let content = client
        .get(format!("{base}{}", detail.content_path))
        .query(&at_query)
        .send()
        .await
        .expect("content response");
    assert_eq!(content.status(), reqwest::StatusCode::OK);
    assert!(content
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("image/svg+xml")));
    assert!(content
        .text()
        .await
        .expect("content body")
        .contains("SYNTHETIC EVIDENCE"));

    let ocr_started: serde_json::Value = client
        .post(format!("{base}/api/ocr"))
        .json(&serde_json::json!({"action": "enable"}))
        .send()
        .await
        .expect("ocr enable response")
        .error_for_status()
        .expect("ocr enable status")
        .json()
        .await
        .expect("ocr enable json");
    assert_eq!(ocr_started["enabled"], true);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let completed: thendock_ui::OcrStatus = loop {
        let status: thendock_ui::OcrStatus = client
            .get(format!("{base}/api/ocr"))
            .send()
            .await
            .expect("ocr status response")
            .error_for_status()
            .expect("ocr status")
            .json()
            .await
            .expect("ocr status json");
        if status.indexed_items == 1 && status.phase == thendock_ui::OcrPhase::Idle {
            break status;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "OCR did not complete: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(completed.pending_items, 0);
    assert_eq!(
        completed
            .progress
            .as_ref()
            .and_then(|progress| progress.total),
        Some(1)
    );
    let ocr_search: serde_json::Value = client
        .get(format!("{base}/api/quick-search"))
        .query(&[("q", "synthetic OCR")])
        .send()
        .await
        .expect("ocr search response")
        .error_for_status()
        .expect("ocr search status")
        .json()
        .await
        .expect("ocr search json");
    assert_eq!(
        ocr_search["visual_evidence"].as_array().map(Vec::len),
        Some(1)
    );

    let paused: serde_json::Value = client
        .post(format!("{base}/api/tray"))
        .json(&serde_json::json!({"paused": true}))
        .send()
        .await
        .expect("tray response")
        .error_for_status()
        .expect("tray status")
        .json()
        .await
        .expect("tray json");
    assert_eq!(paused["running"], true);
    assert_eq!(paused["paused"], true);

    lifecycle.request_close();
    let server_result = tokio::time::timeout(Duration::from_secs(4), join)
        .await
        .expect("server should exit")
        .expect("server task");
    assert!(server_result.is_ok());
}

struct SharedTrayControl {
    paused: AtomicBool,
    updates: AtomicUsize,
}

impl TrayControl for SharedTrayControl {
    fn paused(&self) -> CoreResult<bool> {
        Ok(self.paused.load(Ordering::SeqCst))
    }

    fn set_paused(&self, paused: bool) -> CoreResult<()> {
        self.paused.store(paused, Ordering::SeqCst);
        self.updates.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tray_control_reads_and_updates_shared_recording_state() {
    let control = Arc::new(SharedTrayControl {
        paused: AtomicBool::new(false),
        updates: AtomicUsize::new(0),
    });
    let lifecycle = Arc::new(UiLifecycle::with_control(control.clone()));
    let service = UiService::new(
        Arc::new(MemoryContextStore::demo()),
        Arc::new(MemoryBlobStore::demo()),
        Arc::new(DisabledOcr),
        lifecycle.clone(),
    );
    let server = UiServer::bind(service, UiServerConfig::default())
        .await
        .expect("bind server");
    let client = authenticated_client(&server);
    let base = format!("http://{}", server.local_addr().expect("local address"));
    let join = tokio::spawn(server.run());

    let paused: serde_json::Value = client
        .post(format!("{base}/api/tray"))
        .json(&serde_json::json!({"paused": true}))
        .send()
        .await
        .expect("tray response")
        .error_for_status()
        .expect("tray status")
        .json()
        .await
        .expect("tray json");
    assert_eq!(paused["paused"], true);
    assert!(control.paused.load(Ordering::SeqCst));
    assert_eq!(control.updates.load(Ordering::SeqCst), 1);

    control.paused.store(false, Ordering::SeqCst);
    let current: serde_json::Value = client
        .get(format!("{base}/api/tray"))
        .send()
        .await
        .expect("tray get")
        .error_for_status()
        .expect("tray get status")
        .json()
        .await
        .expect("tray get json");
    assert_eq!(current["paused"], false);
    lifecycle.request_close();
    let result = tokio::time::timeout(Duration::from_secs(4), join)
        .await
        .expect("server should exit")
        .expect("server task");
    assert!(result.is_ok());
}
