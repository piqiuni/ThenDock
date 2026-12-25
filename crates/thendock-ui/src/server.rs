use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    sync::{Arc, RwLock},
    time::Duration,
};

use axum::{
    body::Body,
    extract::{Extension, Path, Query, Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thendock_core::{
    AgentGrant, BlobStore, Clock, ContextQuery, ContextResult, ContextStore, CoreError, CoreResult,
    DeleteFilter, DeleteReport, PermissionScope, PermissionSet, Principal, SearchQuery,
    SearchResult, SourceKind, StoreStats, SystemClock, Timestamp, VisualEvidence,
};
use thendock_mcp::{
    evidence_deep_link, observation_deep_link, ApplicationService, AskRequest, AskResult,
    AskStatus, DeleteHistoryRequest, EvidenceAccess, EvidenceKind, LocalEvidence, ServiceError,
    DEFAULT_MAX_AI_SNIPPETS, MAX_AI_SNIPPETS, MAX_SNIPPET_CHARS,
};
use thiserror::Error;

use crate::{
    assets::{
        APP_JS, ASK_PANEL_JS, INDEX_HTML, MODULES_PANEL_JS, QUICK_SEARCH_CSS, QUICK_SEARCH_HTML,
        QUICK_SEARCH_JS, RESTORE_PANEL_JS, SETTINGS_PANEL_JS, SHELL_BRIDGE_JS, STYLES_CSS,
        SUMMARY_PANEL_JS,
    },
    demo::{MemoryBlobStore, MemoryContextStore},
    lifecycle::{ThemePreference, TrayStatus, UiLifecycle},
    ocr::{OcrAction, OcrService, OcrStatus, OcrStatusProvider, SyntheticOcrEngine},
    session::{constant_time_eq, UiSessionLaunch, UiSessionSecret},
    settings::UiSettingsStore,
    timeline::{
        build_timeline, EvidenceValidity, TimelineItemKind, TimelineRequest, TimelineResult,
    },
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiServerConfig {
    pub bind: SocketAddr,
    pub theme: ThemePreference,
}

impl Default for UiServerConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:0".parse().expect("valid loopback address"),
            theme: ThemePreference::System,
        }
    }
}

#[derive(Debug, Clone)]
pub struct UiServerOptions {
    pub max_limit: usize,
    pub access: AgentGrant,
}

impl Default for UiServerOptions {
    fn default() -> Self {
        let mut permissions = PermissionSet::new();
        permissions.extend([
            PermissionScope::SearchMetadata,
            PermissionScope::ReadScreenshot,
            PermissionScope::ReadConversationContent,
            PermissionScope::ReadFileContent,
            PermissionScope::Restore,
            PermissionScope::Delete,
            PermissionScope::Overwrite,
            PermissionScope::Manage,
        ]);
        Self {
            max_limit: 200,
            access: AgentGrant {
                principal_id: "local-user".to_owned(),
                permissions,
                ..AgentGrant::default()
            },
        }
    }
}

#[derive(Debug, Error)]
pub enum UiServerError {
    #[error("server I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("core error: {0}")]
    Core(#[from] CoreError),
}

#[derive(Clone)]
pub struct UiService {
    store: Arc<dyn ContextStore>,
    blobs: Arc<dyn BlobStore>,
    ocr: Arc<dyn OcrStatusProvider>,
    clock: Arc<dyn Clock>,
    lifecycle: Arc<UiLifecycle>,
    options: UiServerOptions,
    theme: Arc<RwLock<ThemePreference>>,
    settings_store: Option<Arc<dyn UiSettingsStore>>,
    application: Option<Arc<ApplicationService>>,
    principal: Option<Principal>,
    health: Option<Arc<dyn UiHealthProvider>>,
    pub(crate) modules: Option<Arc<dyn crate::modules::UiModuleProvider>>,
    pub(crate) management: Option<Arc<dyn crate::management::UiManagementProvider>>,
}

pub trait UiHealthProvider: Send + Sync {
    fn snapshot(&self) -> serde_json::Value;
}

impl UiService {
    pub fn new(
        store: Arc<dyn ContextStore>,
        blobs: Arc<dyn BlobStore>,
        ocr: Arc<dyn OcrStatusProvider>,
        lifecycle: Arc<UiLifecycle>,
    ) -> Self {
        Self {
            store,
            blobs,
            ocr,
            clock: Arc::new(SystemClock),
            lifecycle,
            options: UiServerOptions::default(),
            theme: Arc::new(RwLock::new(ThemePreference::System)),
            settings_store: None,
            application: None,
            principal: None,
            health: None,
            modules: None,
            management: None,
        }
    }

    pub fn demo() -> Self {
        let store = Arc::new(MemoryContextStore::demo());
        let blobs = Arc::new(MemoryBlobStore::demo());
        let ocr = Arc::new(OcrService::new(
            store.clone(),
            Arc::new(SyntheticOcrEngine),
            Duration::from_millis(120),
        ));
        let tray = Arc::new(crate::lifecycle::TrayRuntime::new());
        Self::new(store, blobs, ocr, Arc::new(UiLifecycle::new(tray)))
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_options(mut self, options: UiServerOptions) -> Self {
        self.options = options;
        self
    }

    pub fn with_theme(self, theme: ThemePreference) -> Self {
        self.replace_theme(theme);
        self
    }

    pub fn with_settings_store(mut self, store: Arc<dyn UiSettingsStore>) -> Self {
        self.settings_store = Some(store);
        self
    }

    pub fn theme(&self) -> ThemePreference {
        *self
            .theme
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_theme_for_current(&self, theme: ThemePreference) -> CoreResult<ThemePreference> {
        let grant = self.current_grant()?;
        if !grant.allows(PermissionScope::Manage, self.clock.now()) {
            return Err(CoreError::PermissionDenied(
                "manage permission is required to change theme".to_owned(),
            ));
        }
        let mut current = self
            .theme
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(store) = self.settings_store.as_ref() {
            store.save_theme(theme)?;
        }
        *current = theme;
        Ok(theme)
    }

    fn replace_theme(&self, theme: ThemePreference) {
        *self
            .theme
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = theme;
    }

    pub fn with_application(
        mut self,
        application: Arc<ApplicationService>,
        principal: Principal,
    ) -> Self {
        self.application = Some(application);
        self.principal = Some(principal);
        self
    }

    pub fn with_health_provider(mut self, provider: Arc<dyn UiHealthProvider>) -> Self {
        self.health = Some(provider);
        self
    }

    pub fn with_module_provider(
        mut self,
        provider: Arc<dyn crate::modules::UiModuleProvider>,
    ) -> Self {
        self.modules = Some(provider);
        self
    }

    pub fn with_management_provider(
        mut self,
        provider: Arc<dyn crate::management::UiManagementProvider>,
    ) -> Self {
        self.management = Some(provider);
        self
    }

    pub fn health_json(&self) -> serde_json::Value {
        match &self.health {
            Some(provider) => provider.snapshot(),
            None => json!({"status": "ok"}),
        }
    }

    pub fn current_grant(&self) -> CoreResult<AgentGrant> {
        if let (Some(application), Some(principal)) =
            (self.application.as_ref(), self.principal.as_ref())
        {
            let grant = application
                .access()
                .store()
                .get(&principal.id)
                .map_err(service_to_core)?
                .ok_or_else(|| {
                    CoreError::PermissionDenied(format!(
                        "no grant exists for principal `{}`",
                        principal.id
                    ))
                })?;
            if grant.revoked {
                return Err(CoreError::PermissionDenied(format!(
                    "grant for `{}` is revoked",
                    principal.id
                )));
            }
            if grant
                .expires_at
                .is_some_and(|expiry| expiry <= self.clock.now())
            {
                return Err(CoreError::PermissionDenied(format!(
                    "grant for `{}` is expired",
                    principal.id
                )));
            }
            Ok(grant)
        } else {
            Ok(self.options.access.clone())
        }
    }

    pub(crate) fn application_context(&self) -> CoreResult<(Arc<ApplicationService>, Principal)> {
        let (Some(application), Some(principal)) =
            (self.application.as_ref(), self.principal.as_ref())
        else {
            return Err(CoreError::Unavailable(
                "application service is not configured for this UI session".to_owned(),
            ));
        };
        Ok((Arc::clone(application), principal.clone()))
    }

    pub(crate) fn current_principal(&self) -> CoreResult<Principal> {
        if let Some(principal) = self.principal.as_ref() {
            return Ok(principal.clone());
        }
        let grant = self.current_grant()?;
        Ok(Principal {
            id: grant.principal_id,
            kind: thendock_core::PrincipalKind::User,
            display_name: None,
        })
    }

    pub fn lifecycle(&self) -> Arc<UiLifecycle> {
        Arc::clone(&self.lifecycle)
    }

    pub(crate) fn now(&self) -> Timestamp {
        self.clock.now()
    }

    pub fn store(&self) -> Arc<dyn ContextStore> {
        Arc::clone(&self.store)
    }

    pub fn blobs(&self) -> Arc<dyn BlobStore> {
        Arc::clone(&self.blobs)
    }

    pub fn ocr(&self) -> Arc<dyn OcrStatusProvider> {
        Arc::clone(&self.ocr)
    }

    pub fn quick_search(
        &self,
        query: &SearchQuery,
        grant: &AgentGrant,
    ) -> CoreResult<SearchResult> {
        self.authorized_search(query, grant)
    }

    pub fn cli_search(&self, query: &SearchQuery, grant: &AgentGrant) -> CoreResult<SearchResult> {
        self.authorized_search(query, grant)
    }

    pub fn management_search(
        &self,
        query: &SearchQuery,
        grant: &AgentGrant,
    ) -> CoreResult<SearchResult> {
        self.authorized_search(query, grant)
    }

    pub fn search_for_current(&self, query: &SearchQuery) -> CoreResult<SearchResult> {
        if let (Some(application), Some(principal)) =
            (self.application.as_ref(), self.principal.as_ref())
        {
            return application
                .search(principal, query.clone())
                .map_err(service_to_core);
        }
        let grant = self.current_grant()?;
        self.authorized_search(query, &grant)
    }

    pub fn context_for_current(&self, query: &ContextQuery) -> CoreResult<ContextResult> {
        if let (Some(application), Some(principal)) =
            (self.application.as_ref(), self.principal.as_ref())
        {
            return application
                .context_at(principal, query.clone())
                .map_err(service_to_core);
        }
        let grant = self.current_grant()?;
        self.context_with_grant(query, &grant)
    }

    pub fn ask_ai_for_current(&self, request: AskRequest) -> CoreResult<AskResult> {
        if let (Some(application), Some(principal)) =
            (self.application.as_ref(), self.principal.as_ref())
        {
            return application
                .ask_ai(principal, request)
                .map_err(service_to_core);
        }
        let grant = self.current_grant()?;
        let now = self.clock.now();
        if !grant.allows(PermissionScope::SearchMetadata, now) {
            return Err(CoreError::PermissionDenied(
                "search metadata permission is required".to_owned(),
            ));
        }
        let question = request.question.trim();
        if question.is_empty() {
            return Err(CoreError::InvalidInput(
                "question cannot be empty".to_owned(),
            ));
        }
        let max_snippets = request.max_snippets.unwrap_or(DEFAULT_MAX_AI_SNIPPETS);
        if !(1..=MAX_AI_SNIPPETS).contains(&max_snippets) {
            return Err(CoreError::InvalidInput(format!(
                "max_snippets must be between 1 and {MAX_AI_SNIPPETS}"
            )));
        }
        let mut query = request.search;
        query.text = Some(question.to_owned());
        query.limit = Some(query.limit.unwrap_or(max_snippets).min(max_snippets));
        let found = self.search_for_current(&query)?;
        let mut local_results = Vec::new();
        for hit in found.observations {
            if local_results.len() >= max_snippets {
                break;
            }
            let obs = hit.observation;
            let raw = hit
                .snippet
                .or(obs.searchable_text)
                .or_else(|| obs.title.clone())
                .unwrap_or_else(|| obs.id.clone());
            let text: String = raw.chars().take(MAX_SNIPPET_CHARS).collect();
            let deep_link = observation_deep_link(&obs.id);
            local_results.push(LocalEvidence {
                evidence_id: obs.id,
                evidence_kind: EvidenceKind::Observation,
                source: obs.source,
                observed_at: obs.observed_at,
                title: obs.title,
                uri: obs.uri,
                text,
                deep_link,
            });
        }
        for hit in found.visual_evidence {
            if local_results.len() >= max_snippets {
                break;
            }
            let ev = hit.evidence;
            let raw = hit
                .snippet
                .or(ev.ocr_text)
                .unwrap_or_else(|| format!("visual evidence {}", ev.id));
            let text: String = raw.chars().take(MAX_SNIPPET_CHARS).collect();
            let deep_link = evidence_deep_link(&ev.id);
            local_results.push(LocalEvidence {
                evidence_id: ev.id,
                evidence_kind: EvidenceKind::VisualEvidence,
                source: thendock_core::SourceRef::new(SourceKind::Screen, "screen"),
                observed_at: ev.captured_at,
                title: None,
                uri: None,
                text,
                deep_link,
            });
        }
        if local_results.is_empty() {
            Ok(AskResult {
                status: AskStatus::NoLocalEvidence,
                answer: None,
                citations: Vec::new(),
                unresolved_citations: 0,
                local_results,
                error_code: Some("no_authorized_evidence".to_owned()),
            })
        } else {
            Ok(AskResult {
                status: AskStatus::Offline,
                answer: None,
                citations: Vec::new(),
                unresolved_citations: 0,
                local_results,
                error_code: Some("provider_offline".to_owned()),
            })
        }
    }

    pub fn delete_for_current(
        &self,
        filter: &DeleteFilter,
        confirm: bool,
        second_confirmation: bool,
    ) -> CoreResult<DeleteReport> {
        if let (Some(application), Some(principal)) =
            (self.application.as_ref(), self.principal.as_ref())
        {
            return application
                .delete_history(
                    principal,
                    DeleteHistoryRequest {
                        filter: filter.clone(),
                        confirm,
                        second_confirmation,
                    },
                )
                .map_err(service_to_core);
        }
        let grant = self.current_grant()?;
        self.delete(filter, confirm, &grant)
    }

    pub fn authorized_search(
        &self,
        query: &SearchQuery,
        grant: &AgentGrant,
    ) -> CoreResult<SearchResult> {
        let now = self.clock.now();
        if !grant.allows(PermissionScope::SearchMetadata, now) {
            return Err(CoreError::PermissionDenied(
                "search metadata permission is required".to_owned(),
            ));
        }
        if !grant.source_filter.is_empty()
            && query
                .source
                .is_some_and(|source| !grant.source_filter.contains(&source))
        {
            return Err(CoreError::PermissionDenied(
                "requested source is outside the grant".to_owned(),
            ));
        }
        if !grant.project_filter.is_empty()
            && query.project.as_deref().is_some_and(|project| {
                !grant
                    .project_filter
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(project.trim()))
            })
        {
            return Err(CoreError::PermissionDenied(
                "requested project is outside the grant".to_owned(),
            ));
        }
        let sources: Vec<Option<SourceKind>> = match query.source {
            Some(source) => vec![Some(source)],
            None if !grant.source_filter.is_empty() => {
                grant.source_filter.iter().copied().map(Some).collect()
            }
            None => vec![None],
        };
        let projects: Vec<Option<String>> = match query.project.as_deref() {
            Some(project) => vec![Some(project.to_owned())],
            None if !grant.project_filter.is_empty() => {
                grant.project_filter.iter().cloned().map(Some).collect()
            }
            None => vec![None],
        };
        let mut observations = std::collections::BTreeMap::new();
        let mut visual_evidence = std::collections::BTreeMap::new();
        for source in &sources {
            for project in &projects {
                let mut subquery = query.clone();
                subquery.source = *source;
                subquery.project = project.clone();
                subquery.limit = None;
                let result = self.store.search(&subquery)?;
                for hit in result.observations {
                    observations
                        .entry(hit.observation.id.clone())
                        .or_insert(hit);
                }
                for hit in result.visual_evidence {
                    visual_evidence
                        .entry(hit.evidence.id.clone())
                        .or_insert(hit);
                }
            }
        }
        let mut observations: Vec<_> = observations.into_values().collect();
        observations.sort_by(|left, right| {
            right
                .observation
                .observed_at
                .cmp(&left.observation.observed_at)
                .then_with(|| left.observation.id.cmp(&right.observation.id))
        });
        let mut visual_evidence: Vec<_> = if grant.allows(PermissionScope::ReadScreenshot, now) {
            visual_evidence.into_values().collect()
        } else {
            Vec::new()
        };
        visual_evidence.sort_by(|left, right| {
            right
                .evidence
                .captured_at
                .cmp(&left.evidence.captured_at)
                .then_with(|| left.evidence.id.cmp(&right.evidence.id))
        });
        let limit = query.limit.unwrap_or(usize::MAX);
        observations.truncate(limit);
        let remaining = limit.saturating_sub(observations.len());
        visual_evidence.truncate(remaining);
        Ok(SearchResult {
            query: query.clone(),
            observations,
            visual_evidence,
        })
    }
}

const ALL_SOURCE_KINDS: [SourceKind; 10] = [
    SourceKind::Activity,
    SourceKind::Workspace,
    SourceKind::Screen,
    SourceKind::Browser,
    SourceKind::Editor,
    SourceKind::Terminal,
    SourceKind::Office,
    SourceKind::Agent,
    SourceKind::File,
    SourceKind::Other,
];

fn project_allowed(project: Option<&str>, grant: &AgentGrant) -> bool {
    if grant.project_filter.is_empty() {
        return true;
    }
    project.is_some_and(|project| {
        grant
            .project_filter
            .iter()
            .any(|allowed| allowed.trim().eq_ignore_ascii_case(project.trim()))
    })
}

fn item_project_allowed(
    item: &crate::timeline::TimelineItem,
    grant: &AgentGrant,
    project_by_observation: &BTreeMap<String, String>,
) -> bool {
    if grant.project_filter.is_empty() || project_allowed(item.project.as_deref(), grant) {
        return true;
    }
    item.related_observation_ids.iter().any(|id| {
        project_by_observation
            .get(id)
            .is_some_and(|project| project_allowed(Some(project), grant))
    })
}

fn filter_timeline_for_grant(
    mut result: TimelineResult,
    request: &TimelineRequest,
    grant: &AgentGrant,
    now: Timestamp,
    project_by_observation: &BTreeMap<String, String>,
) -> TimelineResult {
    let can_read_screenshots = grant.allows(PermissionScope::ReadScreenshot, now);
    for lane in &mut result.lanes {
        if request.source.is_none()
            && !grant.source_filter.is_empty()
            && !grant.source_filter.contains(&lane.source_kind)
        {
            lane.items.clear();
        }
        lane.items.retain(|item| {
            (can_read_screenshots || item.kind != TimelineItemKind::VisualEvidence)
                && item_project_allowed(item, grant, project_by_observation)
        });
    }
    result.lanes.retain(|lane| !lane.items.is_empty());
    for lane in &mut result.lanes {
        lane.items.sort_by(|left, right| {
            right
                .observed_at
                .cmp(&left.observed_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        if let Some(latest) = lane.items.first() {
            lane.observed_at = Some(latest.observed_at);
            lane.delta_seconds = Some(latest.delta_seconds);
            lane.state_reason = latest.validity_reason.clone();
            lane.state = match latest.validity {
                EvidenceValidity::Valid => crate::timeline::SourceState::Current,
                EvidenceValidity::Stale => crate::timeline::SourceState::Stale,
                EvidenceValidity::Invalidated => crate::timeline::SourceState::Invalidated,
            };
        }
    }
    let present: Vec<SourceKind> = result.lanes.iter().map(|lane| lane.source_kind).collect();
    result.missing_sources = ALL_SOURCE_KINDS
        .iter()
        .copied()
        .filter(|kind| request.source.map_or(true, |wanted| wanted == *kind))
        .filter(|kind| !present.contains(kind))
        .collect();
    result.total_items = result.lanes.iter().map(|lane| lane.items.len()).sum();
    result.invalidated_items = result
        .lanes
        .iter()
        .flat_map(|lane| lane.items.iter())
        .filter(|item| item.validity == EvidenceValidity::Invalidated)
        .count();
    result
}

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) service: UiService,
}

struct ApiError(CoreError);
type ApiResult<T> = Result<T, ApiError>;

impl From<CoreError> for ApiError {
    fn from(error: CoreError) -> Self {
        Self(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            CoreError::PermissionDenied(_) => (StatusCode::FORBIDDEN, "permission_denied"),
            CoreError::InvalidInput(_) => (StatusCode::BAD_REQUEST, "invalid_input"),
            CoreError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            CoreError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            CoreError::Storage(_) | CoreError::Io(_) | CoreError::Serialization(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
        };
        (
            status,
            Json(json!({"error": {"code": code, "message": self.0.to_string()}})),
        )
            .into_response()
    }
}

#[derive(Debug, Default, Deserialize)]
struct SearchParams {
    q: Option<String>,
    text: Option<String>,
    from: Option<Timestamp>,
    to: Option<Timestamp>,
    source: Option<SourceKind>,
    app: Option<String>,
    project: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct EvidenceParams {
    at: Option<Timestamp>,
}

#[derive(Debug, Deserialize)]
struct OcrControlRequest {
    action: OcrAction,
}

#[derive(Debug, Deserialize)]
struct DeleteRequest {
    filter: DeleteFilter,
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    second_confirmation: bool,
}

#[derive(Debug, Deserialize)]
struct TrayRequest {
    paused: bool,
}

#[derive(Debug, Deserialize)]
struct ThemeRequest {
    theme: ThemePreference,
}

#[derive(Debug, Serialize)]
struct ThemeResponse {
    theme: ThemePreference,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ConsentDecision {
    Grant,
    Decline,
}

#[derive(Debug, Deserialize)]
struct ConsentRequest {
    decision: ConsentDecision,
}

#[derive(Debug, Deserialize)]
struct UiAskRequest {
    question: String,
    #[serde(default)]
    max_snippets: Option<usize>,
    #[serde(default)]
    include_screenshots: bool,
    #[serde(default)]
    from: Option<Timestamp>,
    #[serde(default)]
    to: Option<Timestamp>,
    #[serde(default)]
    source: Option<SourceKind>,
    #[serde(default)]
    app: Option<String>,
    #[serde(default)]
    project: Option<String>,
}

impl UiAskRequest {
    fn into_ask_request(self) -> AskRequest {
        AskRequest {
            question: self.question,
            max_snippets: self.max_snippets,
            include_screenshots: self.include_screenshots,
            search: SearchQuery {
                text: None,
                from: self.from,
                to: self.to,
                source: self.source,
                app: self.app,
                project: self.project,
                limit: None,
            },
        }
    }
}

impl SearchParams {
    fn into_query(self, max_limit: usize) -> SearchQuery {
        SearchQuery {
            text: self.q.or(self.text),
            from: self.from,
            to: self.to,
            source: self.source,
            app: self.app,
            project: self.project,
            limit: Some(self.limit.unwrap_or(max_limit).min(max_limit)),
        }
    }
}

async fn index() -> Response {
    asset_response(INDEX_HTML, "text/html; charset=utf-8")
}

async fn app_js() -> Response {
    asset_response(APP_JS, "text/javascript; charset=utf-8")
}

async fn ask_panel_js() -> Response {
    asset_response(ASK_PANEL_JS, "text/javascript; charset=utf-8")
}

async fn restore_panel_js() -> Response {
    asset_response(RESTORE_PANEL_JS, "text/javascript; charset=utf-8")
}

async fn settings_panel_js() -> Response {
    asset_response(SETTINGS_PANEL_JS, "text/javascript; charset=utf-8")
}

async fn summary_panel_js() -> Response {
    asset_response(SUMMARY_PANEL_JS, "text/javascript; charset=utf-8")
}

async fn styles_css() -> Response {
    asset_response(STYLES_CSS, "text/css; charset=utf-8")
}

async fn modules_panel_js() -> Response {
    asset_response(MODULES_PANEL_JS, "text/javascript; charset=utf-8")
}

async fn shell_bridge_js() -> Response {
    asset_response(SHELL_BRIDGE_JS, "text/javascript; charset=utf-8")
}

async fn quick_search_html() -> Response {
    asset_response(QUICK_SEARCH_HTML, "text/html; charset=utf-8")
}

async fn quick_search_js() -> Response {
    asset_response(QUICK_SEARCH_JS, "text/javascript; charset=utf-8")
}

async fn quick_search_css() -> Response {
    asset_response(QUICK_SEARCH_CSS, "text/css; charset=utf-8")
}

fn asset_response(body: &'static str, content_type: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .header(
            "content-security-policy",
            "default-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src 'self'",
        )
        .body(Body::from(body))
        .expect("valid static response")
}

async fn health(State(state): State<AppState>) -> Response {
    let body = state.service.health_json();
    let status = if body.get("status").and_then(serde_json::Value::as_str) == Some("ok") {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(body)).into_response()
}

async fn session(State(state): State<AppState>) -> ApiResult<Json<SessionSnapshot>> {
    Ok(Json(state.service.session_snapshot()?))
}

async fn update_theme(
    State(state): State<AppState>,
    Json(request): Json<ThemeRequest>,
) -> ApiResult<Json<ThemeResponse>> {
    Ok(Json(ThemeResponse {
        theme: state.service.set_theme_for_current(request.theme)?,
    }))
}

async fn quick_search(
    State(state): State<AppState>,
    Query(params): Query<SearchParams>,
) -> ApiResult<Json<SearchResult>> {
    let query = params.into_query(state.service.options.max_limit);
    Ok(Json(state.service.search_for_current(&query)?))
}

async fn management_search(
    State(state): State<AppState>,
    Query(params): Query<SearchParams>,
) -> ApiResult<Json<SearchResult>> {
    let query = params.into_query(state.service.options.max_limit);
    Ok(Json(state.service.search_for_current(&query)?))
}

async fn timeline(
    State(state): State<AppState>,
    Query(request): Query<TimelineRequest>,
) -> ApiResult<Json<TimelineResult>> {
    Ok(Json(state.service.timeline(&request)?))
}

async fn context(
    State(state): State<AppState>,
    Query(query): Query<ContextQuery>,
) -> ApiResult<Json<ContextResult>> {
    Ok(Json(state.service.context_for_current(&query)?))
}

async fn evidence(
    State(state): State<AppState>,
    Path(evidence_id): Path<String>,
    Query(params): Query<EvidenceParams>,
) -> ApiResult<Json<EvidenceDetail>> {
    Ok(Json(
        state
            .service
            .evidence_detail_for_current(&evidence_id, params.at)?,
    ))
}

async fn evidence_content(
    State(state): State<AppState>,
    Path(evidence_id): Path<String>,
    Query(params): Query<EvidenceParams>,
) -> ApiResult<Response> {
    let (mime_type, bytes) = state
        .service
        .evidence_content_for_current(&evidence_id, params.at)?;
    Ok(image_response(mime_type, bytes)?)
}

async fn evidence_thumbnail(
    State(state): State<AppState>,
    Path(evidence_id): Path<String>,
    Query(params): Query<EvidenceParams>,
) -> ApiResult<Response> {
    let (mime_type, bytes) = state
        .service
        .evidence_thumbnail_for_current(&evidence_id, params.at)?;
    Ok(image_response(mime_type, bytes)?)
}

fn image_response(mime_type: String, bytes: Vec<u8>) -> CoreResult<Response> {
    let content_type = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png".to_owned()
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg".to_owned()
    } else if mime_type.starts_with("image/")
        && !mime_type.contains('\r')
        && !mime_type.contains('\n')
    {
        mime_type
    } else {
        "application/octet-stream".to_owned()
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Body::from(bytes))
        .map_err(|error| CoreError::Unavailable(error.to_string()))
}

async fn ocr_status(State(state): State<AppState>) -> Json<OcrStatus> {
    Json(state.service.ocr.status())
}

async fn ocr_control(
    State(state): State<AppState>,
    Json(request): Json<OcrControlRequest>,
) -> ApiResult<Json<OcrStatus>> {
    let grant = state.service.current_grant()?;
    Ok(Json(state.service.ocr_control(request.action, &grant)?))
}

async fn delete(
    State(state): State<AppState>,
    Json(request): Json<DeleteRequest>,
) -> ApiResult<Json<DeleteReport>> {
    Ok(Json(state.service.delete_for_current(
        &request.filter,
        request.confirm,
        request.second_confirmation,
    )?))
}

async fn tray(State(state): State<AppState>) -> Json<TrayStatus> {
    Json(state.service.lifecycle.tray().status())
}

async fn tray_control(
    State(state): State<AppState>,
    Json(request): Json<TrayRequest>,
) -> ApiResult<Json<TrayStatus>> {
    let grant = state.service.current_grant()?;
    if !grant.allows(PermissionScope::Manage, state.service.clock.now()) {
        return Err(
            CoreError::PermissionDenied("tray control permission is required".to_owned()).into(),
        );
    }
    let tray = state.service.lifecycle.tray();
    tray.try_set_paused(request.paused)?;
    Ok(Json(tray.status()))
}

async fn consent_control(
    State(state): State<AppState>,
    Json(request): Json<ConsentRequest>,
) -> ApiResult<Json<TrayStatus>> {
    let grant = state.service.current_grant()?;
    if !grant.allows(PermissionScope::Manage, state.service.clock.now()) {
        return Err(CoreError::PermissionDenied(
            "consent control permission is required".to_owned(),
        )
        .into());
    }
    let tray = state.service.lifecycle.tray();
    match request.decision {
        ConsentDecision::Grant => tray.try_grant_consent()?,
        ConsentDecision::Decline => tray.try_decline_consent()?,
    }
    Ok(Json(tray.status()))
}

async fn ask_ai(
    State(state): State<AppState>,
    Json(request): Json<UiAskRequest>,
) -> ApiResult<Json<AskResult>> {
    Ok(Json(
        state
            .service
            .ask_ai_for_current(request.into_ask_request())?,
    ))
}

async fn close_window(State(state): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let grant = state.service.current_grant()?;
    if !grant.allows(PermissionScope::Manage, state.service.clock.now()) {
        return Err(CoreError::PermissionDenied(
            "manage permission is required to close the UI".to_owned(),
        )
        .into());
    }
    let tray_status = state.service.lifecycle.tray().status();
    let lifecycle = state.service.lifecycle();
    let server_stopping = lifecycle.window_close_stops_server();
    if server_stopping {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            lifecycle.request_close();
        });
    }
    Ok(Json(json!({
        "closing": true,
        "window_closed": true,
        "server_stopping": server_stopping,
        "background_running": !server_stopping,
        "tray": tray_status
    })))
}

pub struct UiServer {
    listener: tokio::net::TcpListener,
    service: UiService,
    session: UiSessionSecret,
}

impl UiServer {
    pub async fn bind(service: UiService, config: UiServerConfig) -> Result<Self, UiServerError> {
        let session = UiSessionSecret::generate()?;
        Self::bind_with_session(service, config, session).await
    }

    pub async fn bind_with_session(
        service: UiService,
        config: UiServerConfig,
        session: UiSessionSecret,
    ) -> Result<Self, UiServerError> {
        service.replace_theme(config.theme);
        let listener = tokio::net::TcpListener::bind(config.bind).await?;
        Ok(Self {
            listener,
            service,
            session,
        })
    }

    pub async fn new(service: UiService, config: UiServerConfig) -> Result<Self, UiServerError> {
        Self::bind(service, config).await
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    pub fn router(&self) -> Router {
        build_router(
            self.service.clone(),
            self.session.clone(),
            self.listener
                .local_addr()
                .expect("bound UI listener has a local address"),
        )
    }

    pub fn session_launch(&self) -> Result<UiSessionLaunch, UiServerError> {
        let address = self.listener.local_addr()?;
        Ok(UiSessionLaunch::new(
            format!("http://{address}"),
            self.session.clone(),
        ))
    }

    pub async fn run(self) -> Result<(), UiServerError> {
        self.run_with_shutdown(std::future::pending::<()>()).await
    }

    pub async fn run_with_shutdown<F>(self, extra_shutdown: F) -> Result<(), UiServerError>
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let lifecycle = self.service.lifecycle();
        let shutdown = async move {
            tokio::select! {
                _ = lifecycle.shutdown_signal() => {}
                _ = extra_shutdown => lifecycle.request_close(),
            }
        };
        let address = self
            .listener
            .local_addr()
            .expect("bound UI listener has a local address");
        let router = build_router(self.service, self.session, address);
        axum::serve(self.listener, router)
            .with_graceful_shutdown(shutdown)
            .await?;
        Ok(())
    }
}

#[derive(Clone)]
struct SessionGate {
    session: Arc<UiSessionSecret>,
    authority: String,
    origin: String,
}

impl SessionGate {
    fn new(session: UiSessionSecret, address: SocketAddr) -> Self {
        let authority = address.to_string();
        Self {
            session: Arc::new(session),
            origin: format!("http://{authority}"),
            authority,
        }
    }
}

async fn require_ui_session(
    Extension(gate): Extension<Arc<SessionGate>>,
    request: Request,
    next: Next,
) -> Response {
    let host_matches = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == gate.authority);
    if !host_matches {
        return session_rejection(StatusCode::FORBIDDEN, "host_rejected");
    }

    let bearer_matches = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|token| {
            constant_time_eq(token.as_bytes(), gate.session.bearer_token().as_bytes())
        });
    if !bearer_matches {
        return session_rejection(StatusCode::UNAUTHORIZED, "session_required");
    }

    let origin_matches = match request.headers().get(header::ORIGIN) {
        Some(value) => value
            .to_str()
            .ok()
            .is_some_and(|value| value == gate.origin),
        None => request.method() == Method::GET || request.method() == Method::HEAD,
    };
    if !origin_matches {
        return session_rejection(StatusCode::FORBIDDEN, "origin_rejected");
    }

    if !matches!(request.method(), &Method::GET | &Method::HEAD) {
        let csrf_matches = request
            .headers()
            .get("x-thendock-csrf")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|token| {
                constant_time_eq(token.as_bytes(), gate.session.csrf_token().as_bytes())
            });
        if !csrf_matches {
            return session_rejection(StatusCode::FORBIDDEN, "csrf_rejected");
        }
    }
    next.run(request).await
}

fn session_rejection(status: StatusCode, code: &'static str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": "UI session request was rejected"}})),
    )
        .into_response()
}

async fn apply_security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'",
        ),
    );
    response
}

fn build_router(
    service: UiService,
    session_secret: UiSessionSecret,
    address: SocketAddr,
) -> Router {
    let public = Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/ask-panel.js", get(ask_panel_js))
        .route("/modules-panel.js", get(modules_panel_js))
        .route("/shell-bridge.js", get(shell_bridge_js))
        .route("/quick-search.html", get(quick_search_html))
        .route("/quick-search.js", get(quick_search_js))
        .route("/quick-search.css", get(quick_search_css))
        .route("/restore-panel.js", get(restore_panel_js))
        .route("/settings-panel.js", get(settings_panel_js))
        .route("/summary-panel.js", get(summary_panel_js))
        .route("/styles.css", get(styles_css));
    let protected = Router::new()
        .route("/healthz", get(health))
        .route("/api/session", get(session))
        .route("/api/theme", post(update_theme))
        .route("/api/search", get(management_search))
        .route("/api/quick-search", get(quick_search))
        .route("/api/ask", post(ask_ai))
        .route("/api/timeline", get(timeline))
        .route("/api/context", get(context))
        .route("/api/evidence/{id}", get(evidence))
        .route("/api/evidence/{id}/content", get(evidence_content))
        .route("/api/evidence/{id}/thumbnail", get(evidence_thumbnail))
        .route("/api/ocr", get(ocr_status).post(ocr_control))
        .route("/api/delete", post(delete))
        .route("/api/tray", get(tray).post(tray_control))
        .route("/api/consent", post(consent_control))
        .route("/api/window/close", post(close_window))
        .merge(crate::restore::router())
        .merge(crate::modules::router())
        .merge(crate::management::router())
        .merge(crate::activity_summary::router())
        .route_layer(middleware::from_fn(require_ui_session))
        .layer(Extension(Arc::new(SessionGate::new(
            session_secret,
            address,
        ))));
    public
        .merge(protected)
        .layer(middleware::from_fn(apply_security_headers))
        .with_state(AppState { service })
}

pub fn canonical_evidence_path(evidence_id: &str) -> String {
    format!("/api/evidence/{}/content", encode_path_segment(evidence_id))
}

pub fn canonical_thumbnail_path(evidence_id: &str) -> String {
    format!(
        "/api/evidence/{}/thumbnail",
        encode_path_segment(evidence_id)
    )
}

fn encode_path_segment(evidence_id: &str) -> String {
    let mut encoded = String::new();
    for byte in evidence_id.as_bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if safe {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EvidenceDetail {
    pub evidence: VisualEvidence,
    #[serde(default)]
    pub related_observations: Vec<thendock_core::Observation>,
    pub observed_at: Timestamp,
    pub query_at: Timestamp,
    pub delta_seconds: i64,
    pub validity: EvidenceValidity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validity_reason: Option<String>,
    pub content_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionSnapshot {
    pub theme: ThemePreference,
    pub stats: StoreStats,
    pub ocr: OcrStatus,
    pub tray: TrayStatus,
    pub sources: Vec<SourceKind>,
    pub apps: Vec<String>,
    pub projects: Vec<String>,
    pub dates: Vec<String>,
    pub default_date: String,
    pub reference_at: Timestamp,
    pub max_limit: usize,
}

impl UiService {
    pub fn timeline(&self, request: &TimelineRequest) -> CoreResult<TimelineResult> {
        let grant = self.current_grant()?;
        self.timeline_with_grant(request, &grant)
    }

    pub fn timeline_with_grant(
        &self,
        request: &TimelineRequest,
        grant: &AgentGrant,
    ) -> CoreResult<TimelineResult> {
        let now = self.clock.now();
        if !grant.allows(PermissionScope::SearchMetadata, now) {
            return Err(CoreError::PermissionDenied(
                "search metadata permission is required".to_owned(),
            ));
        }
        if !grant.source_filter.is_empty()
            && request
                .source
                .is_some_and(|source| !grant.source_filter.contains(&source))
        {
            return Err(CoreError::PermissionDenied(
                "requested source is outside the grant".to_owned(),
            ));
        }
        if !grant.project_filter.is_empty()
            && request.project.as_deref().is_some_and(|project| {
                !grant
                    .project_filter
                    .iter()
                    .any(|allowed| allowed.trim().eq_ignore_ascii_case(project.trim()))
            })
        {
            return Err(CoreError::PermissionDenied(
                "requested project is outside the grant".to_owned(),
            ));
        }
        let result = build_timeline(self.store.as_ref(), self.blobs.as_ref(), request, now)?;
        let project_by_observation: BTreeMap<String, String> = if grant.project_filter.is_empty() {
            BTreeMap::new()
        } else {
            self.store
                .query_context(&ContextQuery {
                    at: result.query_at,
                    device_id: request.device_id.clone(),
                    source: None,
                })?
                .observations
                .into_iter()
                .filter_map(|hit| {
                    hit.observation
                        .project
                        .map(|project| (hit.observation.id, project))
                })
                .collect()
        };
        Ok(filter_timeline_for_grant(
            result,
            request,
            grant,
            now,
            &project_by_observation,
        ))
    }

    pub fn context_with_grant(
        &self,
        query: &ContextQuery,
        grant: &AgentGrant,
    ) -> CoreResult<ContextResult> {
        let now = self.clock.now();
        if !grant.allows(PermissionScope::SearchMetadata, now) {
            return Err(CoreError::PermissionDenied(
                "search metadata permission is required".to_owned(),
            ));
        }
        if !grant.source_filter.is_empty()
            && query
                .source
                .is_some_and(|source| !grant.source_filter.contains(&source))
        {
            return Err(CoreError::PermissionDenied(
                "requested source is outside the grant".to_owned(),
            ));
        }
        let mut result = self.store.query_context(query)?;
        if !grant.source_filter.is_empty() && query.source.is_none() {
            result
                .observations
                .retain(|hit| grant.source_filter.contains(&hit.observation.source.kind));
            if !grant.source_filter.contains(&SourceKind::Workspace) {
                result.snapshots.clear();
            }
            if !grant.source_filter.contains(&SourceKind::Screen) {
                result.visual_evidence.clear();
            }
        }
        if !grant.allows(PermissionScope::ReadScreenshot, now) {
            result.visual_evidence.clear();
        }
        if !grant.project_filter.is_empty() {
            result.observations.retain(|hit| {
                hit.observation.project.as_deref().is_some_and(|project| {
                    grant
                        .project_filter
                        .iter()
                        .any(|allowed| allowed.trim().eq_ignore_ascii_case(project.trim()))
                })
            });
            let allowed_ids: BTreeSet<String> = result
                .observations
                .iter()
                .map(|hit| hit.observation.id.clone())
                .collect();
            result.visual_evidence.retain(|hit| {
                hit.evidence
                    .related_observation_ids
                    .iter()
                    .any(|id| allowed_ids.contains(id))
            });
            result.snapshots.clear();
        }
        let mut present = BTreeSet::new();
        for hit in &result.observations {
            present.insert(hit.observation.source.kind);
        }
        if !result.snapshots.is_empty() {
            present.insert(SourceKind::Workspace);
        }
        if !result.visual_evidence.is_empty() {
            present.insert(SourceKind::Screen);
        }
        let allowed_kinds: Vec<SourceKind> = match query.source {
            Some(source) => vec![source],
            None if !grant.source_filter.is_empty() => grant.source_filter.clone(),
            None => ALL_SOURCE_KINDS.to_vec(),
        };
        result.missing_sources = allowed_kinds
            .into_iter()
            .filter(|kind| !present.contains(kind))
            .collect();
        Ok(result)
    }

    pub fn evidence_detail_for_current(
        &self,
        evidence_id: &str,
        at: Option<Timestamp>,
    ) -> CoreResult<EvidenceDetail> {
        let query_at = at.unwrap_or_else(|| self.clock.now());
        if let (Some(application), Some(principal)) =
            (self.application.as_ref(), self.principal.as_ref())
        {
            let access = application
                .read_evidence_detail_at(principal, evidence_id, query_at)
                .map_err(service_to_core)?;
            return self.evidence_detail_from_access(access, query_at);
        }
        let grant = self.current_grant()?;
        self.evidence_detail(evidence_id, at, &grant)
    }

    pub fn evidence_detail(
        &self,
        evidence_id: &str,
        at: Option<Timestamp>,
        grant: &AgentGrant,
    ) -> CoreResult<EvidenceDetail> {
        let now = self.clock.now();
        if !grant.allows(PermissionScope::ReadScreenshot, now) {
            return Err(CoreError::PermissionDenied(
                "screenshot permission is required".to_owned(),
            ));
        }
        let query = SearchQuery {
            source: Some(SourceKind::Screen),
            limit: None,
            ..SearchQuery::default()
        };
        let result = self.authorized_search(&query, grant)?;
        let evidence = result
            .visual_evidence
            .into_iter()
            .find(|hit| hit.evidence.id == evidence_id)
            .map(|hit| hit.evidence)
            .ok_or_else(|| CoreError::NotFound(evidence_id.to_owned()))?;
        let related_observations = self
            .authorized_search(
                &SearchQuery {
                    limit: None,
                    ..SearchQuery::default()
                },
                grant,
            )?
            .observations
            .into_iter()
            .filter(|hit| {
                evidence
                    .related_observation_ids
                    .contains(&hit.observation.id)
            })
            .map(|hit| hit.observation)
            .collect();
        let query_at = at.unwrap_or(now);
        self.evidence_detail_from_access(
            EvidenceAccess {
                evidence,
                bytes: None,
                related_observations,
            },
            query_at,
        )
    }

    fn evidence_detail_from_access(
        &self,
        access: EvidenceAccess,
        query_at: Timestamp,
    ) -> CoreResult<EvidenceDetail> {
        let evidence = access.evidence;
        if evidence.captured_at > query_at {
            return Err(CoreError::NotFound(
                "evidence is later than query_at".to_owned(),
            ));
        }
        let delta_seconds = (query_at - evidence.captured_at).num_seconds().max(0);
        let available = self.blobs.exists(&evidence.blob_id).unwrap_or(false);
        let thumb_id = format!("{}-thumb", evidence.blob_id);
        let has_thumbnail = available && self.blobs.exists(&thumb_id).unwrap_or(false);
        let (validity, validity_reason) = if !available {
            (
                EvidenceValidity::Invalidated,
                Some("证据内容不可用".to_owned()),
            )
        } else if delta_seconds > 86_400 {
            (
                EvidenceValidity::Stale,
                Some(format!("观测距今 {delta_seconds} 秒，超过新鲜度阈值")),
            )
        } else {
            (EvidenceValidity::Valid, None)
        };
        Ok(EvidenceDetail {
            content_path: canonical_evidence_path(&evidence.id),
            thumbnail_path: has_thumbnail.then(|| canonical_thumbnail_path(&evidence.id)),
            related_observations: access.related_observations,
            evidence,
            observed_at: query_at - chrono::Duration::seconds(delta_seconds),
            query_at,
            delta_seconds,
            validity,
            validity_reason,
        })
    }

    pub fn evidence_content_for_current(
        &self,
        evidence_id: &str,
        at: Option<Timestamp>,
    ) -> CoreResult<(String, Vec<u8>)> {
        let query_at = at.unwrap_or_else(|| self.clock.now());
        if let (Some(application), Some(principal)) =
            (self.application.as_ref(), self.principal.as_ref())
        {
            let access = application
                .read_evidence_content_at(principal, evidence_id, query_at)
                .map_err(service_to_core)?;
            let bytes = access
                .bytes
                .ok_or_else(|| CoreError::Unavailable("evidence content unavailable".to_owned()))?;
            return Ok((access.evidence.mime_type, bytes));
        }
        let grant = self.current_grant()?;
        self.evidence_content(evidence_id, at, &grant)
    }

    pub fn evidence_content(
        &self,
        evidence_id: &str,
        at: Option<Timestamp>,
        grant: &AgentGrant,
    ) -> CoreResult<(String, Vec<u8>)> {
        let detail = self.evidence_detail(evidence_id, at, grant)?;
        if detail.validity == EvidenceValidity::Invalidated {
            return Err(CoreError::Unavailable(
                "evidence content unavailable".to_owned(),
            ));
        }
        let bytes = self.blobs.get(&detail.evidence.blob_id)?;
        Ok((detail.evidence.mime_type, bytes))
    }

    pub fn evidence_thumbnail_for_current(
        &self,
        evidence_id: &str,
        at: Option<Timestamp>,
    ) -> CoreResult<(String, Vec<u8>)> {
        let query_at = at.unwrap_or_else(|| self.clock.now());
        if let (Some(application), Some(principal)) =
            (self.application.as_ref(), self.principal.as_ref())
        {
            let access = application
                .read_evidence_thumbnail_at(principal, evidence_id, query_at)
                .map_err(service_to_core)?;
            let bytes = access
                .bytes
                .ok_or_else(|| CoreError::Unavailable("evidence content unavailable".to_owned()))?;
            return Ok((access.evidence.mime_type, bytes));
        }
        let grant = self.current_grant()?;
        let detail = self.evidence_detail(evidence_id, at, &grant)?;
        if detail.validity == EvidenceValidity::Invalidated {
            return Err(CoreError::Unavailable(
                "evidence content unavailable".to_owned(),
            ));
        }
        let thumb_id = format!("{}-thumb", detail.evidence.blob_id);
        let bytes = if self.blobs.exists(&thumb_id).unwrap_or(false) {
            self.blobs.get(&thumb_id)?
        } else {
            self.blobs.get(&detail.evidence.blob_id)?
        };
        Ok((detail.evidence.mime_type, bytes))
    }

    pub fn delete(
        &self,
        filter: &DeleteFilter,
        confirm: bool,
        grant: &AgentGrant,
    ) -> CoreResult<DeleteReport> {
        if !confirm {
            return Err(CoreError::InvalidInput(
                "explicit delete confirmation is required".to_owned(),
            ));
        }
        if !grant.allows(PermissionScope::Delete, self.clock.now()) {
            return Err(CoreError::PermissionDenied(
                "delete permission is required".to_owned(),
            ));
        }
        let pending = self.ocr.pause_for_delete(filter)?;
        let result = self.store.delete(filter);
        let resume = self.ocr.resume_after_delete();
        let mut report = result?;
        let _ = resume?;
        report.cancelled_tasks += pending.len();
        Ok(report)
    }

    pub fn ocr_control(&self, action: OcrAction, grant: &AgentGrant) -> CoreResult<OcrStatus> {
        let scope = if action == OcrAction::ClearDerived {
            PermissionScope::Delete
        } else {
            PermissionScope::Manage
        };
        if !grant.allows(scope, self.clock.now()) {
            return Err(CoreError::PermissionDenied(
                "OCR control permission is required".to_owned(),
            ));
        }
        self.ocr.control(action)
    }

    pub fn session_snapshot(&self) -> CoreResult<SessionSnapshot> {
        let now = self.clock.now();
        let result = self.search_for_current(&SearchQuery {
            limit: None,
            ..SearchQuery::default()
        })?;
        let stats = self.store.stats()?;
        let mut sources = BTreeSet::new();
        let mut apps = BTreeSet::new();
        let mut projects = BTreeSet::new();
        let mut dates = BTreeSet::new();
        let mut latest: Option<Timestamp> = None;
        for hit in &result.observations {
            sources.insert(hit.observation.source.kind);
            if let Some(app) = &hit.observation.app {
                apps.insert(app.clone());
            }
            if let Some(project) = &hit.observation.project {
                projects.insert(project.clone());
            }
            dates.insert(hit.observation.observed_at.format("%Y-%m-%d").to_string());
            latest = Some(latest.map_or(hit.observation.observed_at, |at| {
                at.max(hit.observation.observed_at)
            }));
        }
        if stats.snapshots > 0 {
            sources.insert(SourceKind::Workspace);
        }
        if !result.visual_evidence.is_empty() {
            sources.insert(SourceKind::Screen);
        }
        for hit in &result.visual_evidence {
            dates.insert(hit.evidence.captured_at.format("%Y-%m-%d").to_string());
            latest = Some(latest.map_or(hit.evidence.captured_at, |at| {
                at.max(hit.evidence.captured_at)
            }));
        }
        let reference_at = latest.unwrap_or(now);
        let default_date = reference_at.format("%Y-%m-%d").to_string();
        Ok(SessionSnapshot {
            theme: self.theme(),
            stats,
            ocr: self.ocr.status(),
            tray: self.lifecycle.tray().status(),
            sources: sources.into_iter().collect(),
            apps: apps.into_iter().collect(),
            projects: projects.into_iter().collect(),
            dates: dates.into_iter().rev().collect(),
            default_date,
            reference_at,
            max_limit: self.options.max_limit,
        })
    }
}

pub(crate) fn service_to_core(error: ServiceError) -> CoreError {
    match error {
        ServiceError::PermissionDenied(message) => CoreError::PermissionDenied(message),
        ServiceError::InvalidInput(message) | ServiceError::SecondConfirmationRequired(message) => {
            CoreError::InvalidInput(message)
        }
        ServiceError::NotFound(message) => CoreError::NotFound(message),
        ServiceError::Cancelled(message) | ServiceError::Unavailable(message) => {
            CoreError::Unavailable(message)
        }
        ServiceError::Storage(message) => CoreError::Storage(message),
        ServiceError::Io(error) => CoreError::Io(error),
        ServiceError::Serialization(message) => CoreError::Serialization(message),
    }
}
