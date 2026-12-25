use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use chrono::{TimeZone, Utc};
use thendock_core::{AgentGrant, CoreError, CoreResult, RecordingState, StoreStats};
use thendock_resource::{DegradationTrigger, ModuleStateSnapshot, ResourceModule};
use thendock_ui::{
    UiModulePanel, UiModuleProvider, UiResourceStats, UiRuntimeResourceStats, UiServer,
    UiServerConfig, UiServerOptions, UiService,
};

#[derive(Debug, Clone)]
struct ProviderState {
    configured: BTreeSet<ResourceModule>,
    triggers: Vec<DegradationTrigger>,
    fail_closed: bool,
    generation: u64,
}

impl ProviderState {
    fn configured(modules: &[ResourceModule], triggers: Vec<DegradationTrigger>) -> Self {
        Self {
            configured: modules.iter().copied().collect(),
            triggers,
            fail_closed: false,
            generation: 10,
        }
    }

    fn fail_closed() -> Self {
        Self {
            configured: BTreeSet::new(),
            triggers: Vec::new(),
            fail_closed: true,
            generation: 20,
        }
    }

    fn snapshot(&self) -> ModuleStateSnapshot {
        let (effective_modules, dependency_blocked_modules) = if self.fail_closed {
            (BTreeSet::new(), BTreeMap::new())
        } else {
            let mut requested = self.configured.clone();
            if !self.triggers.is_empty() {
                requested.remove(&ResourceModule::Ocr);
                requested.remove(&ResourceModule::Indexing);
                requested.remove(&ResourceModule::Compression);
            }
            ResourceModule::effective_with_dependencies(&requested)
        };
        ModuleStateSnapshot {
            generation: self.generation,
            config_revision: if self.fail_closed {
                "unavailable-v1".to_owned()
            } else {
                format!("revision-{}", self.generation)
            },
            configured_modules: if self.fail_closed {
                BTreeSet::new()
            } else {
                self.configured.clone()
            },
            effective_modules,
            dependency_blocked_modules,
            triggers: self.triggers.clone(),
            fail_closed: self.fail_closed,
            capture_interval_scale_millis: 0,
        }
    }
}

struct MemoryModuleProvider {
    state: Mutex<ProviderState>,
    mutations: AtomicUsize,
}

impl MemoryModuleProvider {
    fn new(state: ProviderState) -> Self {
        Self {
            state: Mutex::new(state),
            mutations: AtomicUsize::new(0),
        }
    }
}

impl UiModuleProvider for MemoryModuleProvider {
    fn module_state(&self) -> CoreResult<ModuleStateSnapshot> {
        Ok(self.state.lock().expect("module state lock").snapshot())
    }

    fn set_module_enabled(
        &self,
        module: ResourceModule,
        enabled: bool,
    ) -> CoreResult<ModuleStateSnapshot> {
        let mut state = self.state.lock().expect("module state lock");
        if state.fail_closed {
            return Err(CoreError::Storage(
                "invalid_runtime_module_configuration".to_owned(),
            ));
        }
        if enabled {
            state.configured.insert(module);
        } else {
            state.configured.remove(&module);
        }
        state.generation += 1;
        self.mutations.fetch_add(1, Ordering::SeqCst);
        Ok(state.snapshot())
    }

    fn reset_modules(&self) -> CoreResult<ModuleStateSnapshot> {
        let mut state = self.state.lock().expect("module state lock");
        *state = ProviderState::configured(
            &ResourceModule::default_user_enabled()
                .into_iter()
                .collect::<Vec<_>>(),
            Vec::new(),
        );
        state.generation += 1;
        self.mutations.fetch_add(1, Ordering::SeqCst);
        Ok(state.snapshot())
    }

    fn resource_stats(&self) -> CoreResult<UiResourceStats> {
        Ok(UiResourceStats {
            observed_at: Utc
                .with_ymd_and_hms(2026, 12, 18, 14, 30, 0)
                .single()
                .expect("valid synthetic timestamp"),
            store: StoreStats {
                observations: 7,
                snapshots: 2,
                visual_evidence: 3,
                gaps: 1,
            },
            modules: self.module_state()?,
            runtime: UiRuntimeResourceStats {
                scheduler_running: true,
                scheduler_paused: false,
                recording_state: RecordingState::Active,
                activity_live: true,
                activity_runs: 11,
                activity_failures: 0,
                capture_live: false,
                capture_runs: 9,
                capture_failures: 2,
                retention_live: true,
                retention_runs: 1,
                retention_failures: 0,
                capture_running: false,
                known_displays: 2,
                enabled_displays: 1,
                open_sessions: 0,
                buffered_frame_bytes: 0,
                agent_sync_live: false,
                agent_sync_runs: 0,
                agent_sync_configured_sources: 0,
                agent_sync_observations_inserted: 0,
                agent_sync_last_at: None,
            },
        })
    }
}

fn launch_parts(server: &UiServer) -> (String, String, String) {
    let launch = server.session_launch().expect("session launch");
    let endpoint = launch.endpoint().to_owned();
    let mut bytes = Vec::new();
    launch.write_stdin(&mut bytes).expect("serialize session");
    let wire: serde_json::Value = serde_json::from_slice(&bytes).expect("session JSON");
    (
        endpoint,
        wire["bearer_token"].as_str().expect("bearer").to_owned(),
        wire["csrf_token"].as_str().expect("csrf").to_owned(),
    )
}

fn authenticated_client(endpoint: &str, bearer: &str, csrf: &str) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        format!("Bearer {bearer}").parse().expect("bearer header"),
    );
    headers.insert("x-thendock-csrf", csrf.parse().expect("csrf header"));
    headers.insert(
        reqwest::header::ORIGIN,
        endpoint.parse().expect("origin header"),
    );
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .default_headers(headers)
        .build()
        .expect("authenticated synthetic client")
}

async fn start_server(
    service: UiService,
) -> (String, reqwest::Client, tokio::task::JoinHandle<()>) {
    let server = UiServer::bind(service, UiServerConfig::default())
        .await
        .expect("bind synthetic server");
    let (endpoint, bearer, csrf) = launch_parts(&server);
    let client = authenticated_client(&endpoint, &bearer, &csrf);
    let join = tokio::spawn(async move {
        let _ = server.run().await;
    });
    (endpoint, client, join)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .build()
        .expect("synthetic client")
}

async fn panel(response: reqwest::Response) -> UiModulePanel {
    response
        .error_for_status()
        .expect("module response status")
        .json()
        .await
        .expect("module response JSON")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controlled_module_api_reports_dependencies_deferral_controls_and_resource_counts() {
    let provider = Arc::new(MemoryModuleProvider::new(ProviderState::configured(
        &[
            ResourceModule::ScreenCapture,
            ResourceModule::Ocr,
            ResourceModule::Mcp,
        ],
        vec![DegradationTrigger::Battery],
    )));
    let service = UiService::demo().with_module_provider(provider.clone());
    let (base, client, join) = start_server(service).await;

    let initial: UiModulePanel = panel(
        client
            .get(format!("{base}/api/modules"))
            .send()
            .await
            .expect("initial modules response"),
    )
    .await;
    assert_eq!(initial.modules.len(), 8);
    assert!(!initial.state.fail_closed);
    let screen_capture = initial
        .modules
        .iter()
        .find(|availability| availability.module == ResourceModule::ScreenCapture)
        .expect("screen_capture availability");
    assert!(!screen_capture.allowed);
    assert!(screen_capture.reasons.iter().any(|reason| {
        matches!(
            reason,
            thendock_resource::ModuleBlockReason::DependencyDisabled { dependencies }
                if dependencies == &vec![ResourceModule::Activity]
        )
    }));
    let ocr = initial
        .modules
        .iter()
        .find(|availability| availability.module == ResourceModule::Ocr)
        .expect("ocr availability");
    assert!(!ocr.allowed);
    assert!(ocr.reasons.iter().any(|reason| {
        matches!(
            reason,
            thendock_resource::ModuleBlockReason::PolicyDeferred { triggers }
                if triggers == &vec![DegradationTrigger::Battery]
        )
    }));

    let enabled: UiModulePanel = panel(
        client
            .post(format!("{base}/api/modules/toggle"))
            .json(&serde_json::json!({"module": "activity", "enabled": true}))
            .send()
            .await
            .expect("enable activity response"),
    )
    .await;
    assert!(enabled
        .state
        .configured_modules
        .contains(&ResourceModule::Activity));
    assert!(enabled
        .state
        .effective_modules
        .contains(&ResourceModule::Activity));
    assert!(
        enabled
            .modules
            .iter()
            .find(|availability| availability.module == ResourceModule::ScreenCapture)
            .expect("screen capture after enable")
            .allowed
    );
    assert_eq!(provider.mutations.load(Ordering::SeqCst), 1);

    let disabled: UiModulePanel = panel(
        client
            .post(format!("{base}/api/modules/toggle"))
            .json(&serde_json::json!({"module": "activity", "enabled": false}))
            .send()
            .await
            .expect("disable activity response"),
    )
    .await;
    assert!(!disabled
        .state
        .configured_modules
        .contains(&ResourceModule::Activity));
    assert!(disabled
        .state
        .dependency_blocked_modules
        .contains_key(&ResourceModule::ScreenCapture));

    let stats: UiResourceStats = client
        .get(format!("{base}/api/resources"))
        .send()
        .await
        .expect("resources response")
        .error_for_status()
        .expect("resources status")
        .json()
        .await
        .expect("resources JSON");
    assert_eq!(stats.store.observations, 7);
    assert_eq!(stats.store.visual_evidence, 3);
    assert_eq!(stats.store.gaps, 1);
    assert!(stats
        .modules
        .effective_modules
        .contains(&ResourceModule::Mcp));
    assert_eq!(stats.runtime.known_displays, 2);
    assert_eq!(stats.runtime.buffered_frame_bytes, 0);

    let reset: UiModulePanel = panel(
        client
            .post(format!("{base}/api/modules/reset"))
            .json(&serde_json::json!({}))
            .send()
            .await
            .expect("reset response"),
    )
    .await;
    assert!(!reset.state.fail_closed);
    assert!(!reset
        .state
        .configured_modules
        .contains(&ResourceModule::Ocr));
    assert!(reset
        .state
        .configured_modules
        .contains(&ResourceModule::Mcp));
    assert!(reset
        .state
        .configured_modules
        .contains(&ResourceModule::ScreenCapture));
    assert!(reset
        .state
        .effective_modules
        .contains(&ResourceModule::ScreenCapture));
    join.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn module_and_resource_endpoints_require_manage_and_leave_state_unchanged() {
    let provider = Arc::new(MemoryModuleProvider::new(ProviderState::configured(
        &ResourceModule::default_user_enabled()
            .into_iter()
            .collect::<Vec<_>>(),
        Vec::new(),
    )));
    let service = UiService::demo()
        .with_module_provider(provider.clone())
        .with_options(UiServerOptions {
            max_limit: 200,
            access: AgentGrant::read_only_metadata("metadata-reader"),
        });
    let (base, client, join) = start_server(service).await;

    assert_eq!(
        client
            .get(format!("{base}/api/modules"))
            .send()
            .await
            .expect("denied modules response")
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .get(format!("{base}/api/resources"))
            .send()
            .await
            .expect("denied resources response")
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .post(format!("{base}/api/modules/toggle"))
            .json(&serde_json::json!({"module": "ocr", "enabled": true}))
            .send()
            .await
            .expect("denied toggle response")
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );
    assert_eq!(provider.mutations.load(Ordering::SeqCst), 0);
    join.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fail_closed_is_explicitly_reported_and_only_default_reset_recovers() {
    let provider = Arc::new(MemoryModuleProvider::new(ProviderState::fail_closed()));
    let service = UiService::demo().with_module_provider(provider.clone());
    let (base, client, join) = start_server(service).await;

    let corrupted: UiModulePanel = panel(
        client
            .get(format!("{base}/api/modules"))
            .send()
            .await
            .expect("fail-closed modules response"),
    )
    .await;
    assert!(corrupted.state.fail_closed);
    assert!(corrupted
        .modules
        .iter()
        .all(|availability| !availability.allowed));
    assert!(corrupted.modules.iter().all(|availability| {
        availability.reasons.iter().any(|reason| {
            matches!(
                reason,
                thendock_resource::ModuleBlockReason::ConfigurationUnavailable
            )
        })
    }));

    let denied = client
        .post(format!("{base}/api/modules/toggle"))
        .json(&serde_json::json!({"module": "activity", "enabled": true}))
        .send()
        .await
        .expect("toggle while fail-closed");
    assert_eq!(denied.status(), reqwest::StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(provider.mutations.load(Ordering::SeqCst), 0);

    let reset: UiModulePanel = panel(
        client
            .post(format!("{base}/api/modules/reset"))
            .json(&serde_json::json!({}))
            .send()
            .await
            .expect("explicit reset response"),
    )
    .await;
    assert!(!reset.state.fail_closed);
    assert!(reset
        .state
        .effective_modules
        .contains(&ResourceModule::Activity));
    assert!(reset.state.effective_modules.contains(&ResourceModule::Mcp));
    assert!(!reset
        .state
        .configured_modules
        .contains(&ResourceModule::Ocr));
    join.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo_session_without_runtime_provider_fails_closed_without_fake_module_state() {
    let (base, client, join) = start_server(UiService::demo()).await;
    let response = client
        .get(format!("{base}/api/modules"))
        .send()
        .await
        .expect("missing provider response");
    assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let body: serde_json::Value = response.json().await.expect("error JSON");
    assert_eq!(body["error"]["code"], "unavailable");
    join.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn module_and_resource_routes_inherit_session_host_origin_csrf_and_csp() {
    let provider = Arc::new(MemoryModuleProvider::new(ProviderState::configured(
        &ResourceModule::default_user_enabled()
            .into_iter()
            .collect::<Vec<_>>(),
        Vec::new(),
    )));
    let server = UiServer::bind(
        UiService::demo().with_module_provider(provider.clone()),
        UiServerConfig::default(),
    )
    .await
    .expect("bind session-protected server");
    let (endpoint, bearer, csrf) = launch_parts(&server);
    let join = tokio::spawn(async move {
        let _ = server.run().await;
    });
    let raw = client();

    for path in ["/api/modules", "/api/resources"] {
        let denied = raw
            .get(format!("{endpoint}{path}"))
            .send()
            .await
            .expect("unauthenticated module request");
        assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED, "{path}");
        let body = denied.text().await.expect("authentication denial JSON");
        assert!(body.contains("session_required"));
    }
    let unauthenticated_toggle = raw
        .post(format!("{endpoint}/api/modules/toggle"))
        .json(&serde_json::json!({"module": "ocr", "enabled": true}))
        .send()
        .await
        .expect("unauthenticated toggle");
    assert_eq!(
        unauthenticated_toggle.status(),
        reqwest::StatusCode::UNAUTHORIZED
    );

    let wrong_host = raw
        .get(format!("{endpoint}/api/modules"))
        .header(reqwest::header::HOST, "attacker.example")
        .bearer_auth(&bearer)
        .send()
        .await
        .expect("wrong host module request");
    assert_eq!(wrong_host.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(wrong_host
        .text()
        .await
        .expect("host denial")
        .contains("host_rejected"));

    let cross_origin = raw
        .post(format!("{endpoint}/api/modules/toggle"))
        .bearer_auth(&bearer)
        .header(reqwest::header::ORIGIN, "https://attacker.example")
        .header("x-thendock-csrf", &csrf)
        .json(&serde_json::json!({"module": "ocr", "enabled": true}))
        .send()
        .await
        .expect("cross-origin toggle");
    assert_eq!(cross_origin.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(cross_origin
        .text()
        .await
        .expect("origin denial")
        .contains("origin_rejected"));

    let missing_csrf = raw
        .post(format!("{endpoint}/api/modules/toggle"))
        .bearer_auth(&bearer)
        .header(reqwest::header::ORIGIN, &endpoint)
        .json(&serde_json::json!({"module": "ocr", "enabled": true}))
        .send()
        .await
        .expect("missing csrf toggle");
    assert_eq!(missing_csrf.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(missing_csrf
        .text()
        .await
        .expect("csrf denial")
        .contains("csrf_rejected"));
    assert_eq!(provider.mutations.load(Ordering::SeqCst), 0);

    let authorized = authenticated_client(&endpoint, &bearer, &csrf)
        .get(format!("{endpoint}/api/modules"))
        .send()
        .await
        .expect("authorized module request");
    assert_eq!(authorized.status(), reqwest::StatusCode::OK);
    let csp = authorized
        .headers()
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .expect("CSP on module response");
    assert!(csp.contains("default-src 'self'"));
    assert!(csp.contains("frame-ancestors 'none'"));
    assert!(csp.contains("object-src 'none'"));
    join.abort();
}
