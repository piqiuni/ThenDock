use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thendock_core::{
    Capabilities, CapabilitySupport, CoreError, CoreResult, Observation, RestoreAdapter,
    RestoreDisposition, RestoreItemResult, RestorePlanItem, RestoreStatus, RestoreTarget,
    SourceKind, WindowBounds,
};

use crate::display::{fit_bounds_to_displays, DisplayTopology};
use crate::installation::{AppKind, InstallationInfo, InstallationProbe, SystemInstallationProbe};
use crate::launcher::{CommandSpec, ProcessLauncher, SystemProcessLauncher};
use crate::native::{run_with_timeout, DEFAULT_INSPECTION_TIMEOUT};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum BrowserKind {
    Chrome,
    Edge,
    Doubao,
}

impl BrowserKind {
    pub fn app_kind(self) -> AppKind {
        match self {
            Self::Chrome => AppKind::Chrome,
            Self::Edge => AppKind::Edge,
            Self::Doubao => AppKind::DoubaoBrowser,
        }
    }

    pub fn adapter_id(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Edge => "edge",
            Self::Doubao => "doubao-browser",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Chrome => "Google Chrome",
            Self::Edge => "Microsoft Edge",
            Self::Doubao => "Doubao Browser",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserSessionQuery {
    pub browser: BrowserKind,
    pub profile: String,
    pub url: String,
    pub window_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserTabState {
    pub browser: BrowserKind,
    pub profile: String,
    pub window_id: String,
    pub tab_id: String,
    pub url: String,
    pub tab_group: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserWindowState {
    pub browser: BrowserKind,
    pub profile: String,
    pub window_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowserSessionState {
    pub tabs: Vec<BrowserTabState>,
    pub windows: Vec<BrowserWindowState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserOsTab {
    pub tab_id: String,
    pub url: Option<String>,
    pub tab_group: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserOsWindow {
    pub browser: Option<BrowserKind>,
    pub window_id: String,
    /// `Some` only when the OS backend observed a concrete profile identity.
    pub profile: Option<String>,
    /// `None` means UI Automation could not verify the tab list.
    pub tabs: Option<Vec<BrowserOsTab>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowserOsSnapshot {
    pub windows: Vec<BrowserOsWindow>,
}

/// Raw, read-only window facts supplied by a platform backend.
pub trait BrowserOsBackend: Send + Sync {
    fn inspect(&self, browser: BrowserKind) -> CoreResult<BrowserOsSnapshot>;

    /// Optional focus support. Implementations must revalidate the exact tab
    /// before any Win32/UI Automation action.
    fn focus_tab(&self, _tab: &BrowserTabState) -> CoreResult<()> {
        Err(CoreError::Unavailable(
            "focusing an existing browser tab is not supported".into(),
        ))
    }
}

/// Extension point for a CDP/UIA/browser-extension inspector. Every method
/// defaults to an explicit unavailable result rather than claiming support.
pub trait BrowserSessionInspector: Send + Sync {
    fn inspect(&self, query: &BrowserSessionQuery) -> CoreResult<BrowserSessionState>;

    fn supports_tab_groups(&self) -> bool {
        false
    }

    fn supports_window_tab_open(&self) -> bool {
        false
    }

    fn focus_tab(&self, _tab: &BrowserTabState) -> CoreResult<()> {
        Err(CoreError::Unavailable(
            "focusing an existing browser tab is not supported".into(),
        ))
    }

    fn open_tab_in_window(
        &self,
        _window: &BrowserWindowState,
        _url: &str,
        _tab_group: Option<&str>,
    ) -> CoreResult<Option<BrowserTabState>> {
        Err(CoreError::Unavailable(
            "opening a tab in a matched browser window is not supported".into(),
        ))
    }

    fn apply_tab_group(&self, _tab: &BrowserTabState, _group: &str) -> CoreResult<()> {
        Err(CoreError::Unavailable(
            "applying a browser tab group is not supported".into(),
        ))
    }
}

pub struct NativeBrowserInspector {
    backend: Arc<dyn BrowserOsBackend>,
    timeout: Duration,
}

impl NativeBrowserInspector {
    pub fn new(backend: Arc<dyn BrowserOsBackend>, timeout: Duration) -> Self {
        Self { backend, timeout }
    }

    pub fn with_default_timeout(backend: Arc<dyn BrowserOsBackend>) -> Self {
        Self::new(backend, DEFAULT_INSPECTION_TIMEOUT)
    }

    #[cfg(windows)]
    pub fn windows_system() -> Self {
        Self::with_default_timeout(Arc::new(crate::windows_native::WindowsNativeOsBackend))
    }

    #[cfg(not(windows))]
    pub fn windows_system() -> Self {
        Self::with_default_timeout(Arc::new(UnsupportedBrowserOsBackend))
    }

    fn inspect_native(&self, query: &BrowserSessionQuery) -> CoreResult<BrowserSessionState> {
        let backend = Arc::clone(&self.backend);
        let browser = query.browser;
        let snapshot = run_with_timeout(self.timeout, "browser inspection", move || {
            backend.inspect(browser)
        })?;
        map_browser_snapshot(query, snapshot)
    }
}

fn map_browser_snapshot(
    query: &BrowserSessionQuery,
    snapshot: BrowserOsSnapshot,
) -> CoreResult<BrowserSessionState> {
    let mut state = BrowserSessionState::default();
    let mut unknown_identity = false;
    let mut unknown_profile = false;
    let mut unknown_tabs = false;
    let mut unknown_tab_url = false;
    let mut exact_url_found = false;

    for window in snapshot.windows {
        let Some(browser) = window.browser else {
            unknown_identity = true;
            continue;
        };
        if browser != query.browser {
            continue;
        }
        let Some(profile) = window.profile.filter(|profile| !profile.trim().is_empty()) else {
            unknown_profile = true;
            continue;
        };
        if profile != query.profile {
            continue;
        }
        state.windows.push(BrowserWindowState {
            browser,
            profile: profile.clone(),
            window_id: window.window_id.clone(),
        });
        let Some(tabs) = window.tabs.filter(|tabs| !tabs.is_empty()) else {
            unknown_tabs = true;
            continue;
        };
        for tab in tabs {
            let Some(url) = tab.url.filter(|url| validate_url(url).is_ok()) else {
                unknown_tab_url = true;
                continue;
            };
            if urls_equal(&url, &query.url) {
                exact_url_found = true;
            }
            state.tabs.push(BrowserTabState {
                browser,
                profile: profile.clone(),
                window_id: window.window_id.clone(),
                tab_id: tab.tab_id,
                url,
                tab_group: tab.tab_group,
            });
        }
    }

    if exact_url_found {
        return Ok(state);
    }
    if unknown_identity || unknown_profile || unknown_tabs || unknown_tab_url {
        return Err(CoreError::Unavailable(
            format!(
                "Browser window, profile, or tab facts could not be verified; existing-tab reuse is unavailable (identity={unknown_identity}, profile={unknown_profile}, tabs={unknown_tabs}, url={unknown_tab_url})."
            ),
        ));
    }
    Ok(state)
}

impl BrowserSessionInspector for NativeBrowserInspector {
    fn inspect(&self, query: &BrowserSessionQuery) -> CoreResult<BrowserSessionState> {
        self.inspect_native(query)
    }

    fn focus_tab(&self, tab: &BrowserTabState) -> CoreResult<()> {
        let query = BrowserSessionQuery {
            browser: tab.browser,
            profile: tab.profile.clone(),
            url: tab.url.clone(),
            window_id: Some(tab.window_id.clone()),
        };
        // Unavailable is reserved for "focus unsupported"; failed revalidation
        // must stay non-successful so the engine verifies again.
        let refreshed = self.inspect_native(&query).map_err(|error| {
            CoreError::InvalidInput(format!(
                "existing tab revalidation failed before reuse: {error}"
            ))
        })?;
        if matching_tab(
            &refreshed,
            tab.browser,
            &tab.profile,
            &tab.url,
            Some(&tab.window_id),
        )
        .is_none()
        {
            return Err(CoreError::NotFound(
                "the matched browser tab disappeared before reuse".into(),
            ));
        }
        let backend = Arc::clone(&self.backend);
        let tab = tab.clone();
        run_with_timeout(self.timeout, "browser tab focus", move || {
            backend.focus_tab(&tab)
        })
    }

    fn supports_tab_groups(&self) -> bool {
        false
    }

    fn supports_window_tab_open(&self) -> bool {
        false
    }
}

#[cfg(not(windows))]
struct UnsupportedBrowserOsBackend;

#[cfg(not(windows))]
impl BrowserOsBackend for UnsupportedBrowserOsBackend {
    fn inspect(&self, _browser: BrowserKind) -> CoreResult<BrowserOsSnapshot> {
        Err(CoreError::Unavailable(
            "native browser window inspection is only implemented on Windows".into(),
        ))
    }
}

pub struct BrowserAdapter {
    kind: BrowserKind,
    launcher: Arc<dyn ProcessLauncher>,
    inspector: Arc<dyn BrowserSessionInspector>,
    installation: Arc<dyn InstallationProbe>,
    displays: Option<Arc<dyn DisplayTopology>>,
}

impl BrowserAdapter {
    pub fn system(kind: BrowserKind) -> Self {
        Self::new(
            kind,
            Arc::new(SystemProcessLauncher),
            Arc::new(NativeBrowserInspector::windows_system()),
            Arc::new(SystemInstallationProbe),
        )
    }

    pub fn chrome_system() -> Self {
        Self::system(BrowserKind::Chrome)
    }

    pub fn edge_system() -> Self {
        Self::system(BrowserKind::Edge)
    }

    pub fn doubao_system() -> Self {
        Self::system(BrowserKind::Doubao)
    }

    pub fn new(
        kind: BrowserKind,
        launcher: Arc<dyn ProcessLauncher>,
        inspector: Arc<dyn BrowserSessionInspector>,
        installation: Arc<dyn InstallationProbe>,
    ) -> Self {
        Self {
            kind,
            launcher,
            inspector,
            installation,
            displays: None,
        }
    }

    pub fn chrome(
        launcher: Arc<dyn ProcessLauncher>,
        inspector: Arc<dyn BrowserSessionInspector>,
        installation: Arc<dyn InstallationProbe>,
    ) -> Self {
        Self::new(BrowserKind::Chrome, launcher, inspector, installation)
    }

    pub fn edge(
        launcher: Arc<dyn ProcessLauncher>,
        inspector: Arc<dyn BrowserSessionInspector>,
        installation: Arc<dyn InstallationProbe>,
    ) -> Self {
        Self::new(BrowserKind::Edge, launcher, inspector, installation)
    }

    pub fn doubao(
        launcher: Arc<dyn ProcessLauncher>,
        inspector: Arc<dyn BrowserSessionInspector>,
        installation: Arc<dyn InstallationProbe>,
    ) -> Self {
        Self::new(BrowserKind::Doubao, launcher, inspector, installation)
    }

    pub fn with_display_topology(mut self, topology: Arc<dyn DisplayTopology>) -> Self {
        self.displays = Some(topology);
        self
    }
}

fn unavailable_item(
    observation: &Observation,
    kind: BrowserKind,
    reason: &str,
    _state: Option<BrowserExecutionState>,
) -> RestorePlanItem {
    RestorePlanItem {
        id: format!("browser-preview-{}", observation.id),
        observation_id: observation.id.clone(),
        adapter_id: kind.adapter_id().to_owned(),
        title: observation
            .title
            .clone()
            .unwrap_or_else(|| format!("{} tab", kind.display_name())),
        source_kind: observation.source.kind,
        disposition: RestoreDisposition::Unavailable,
        reason: Some(reason.to_owned()),
        proposed_action: "No action; captured evidence remains view-only.".into(),
        current_state: None,
        version_diff: None,
    }
}

fn extract_target(observation: &Observation) -> Option<RestoreTarget> {
    if let Some(mut target) = observation.restore.clone() {
        if target.value.trim().is_empty() {
            if let Some(uri) = observation.uri.clone() {
                target.value = uri;
            } else if looks_like_url(&observation.object_id) {
                target.value = observation.object_id.clone();
            }
        }
        if target.value.trim().is_empty() {
            return None;
        }
        if target.kind.trim().is_empty() {
            target.kind = "url".into();
        }
        return Some(target);
    }
    let value = observation.uri.clone().or_else(|| {
        looks_like_url(&observation.object_id).then(|| observation.object_id.clone())
    })?;
    Some(RestoreTarget {
        kind: "url".into(),
        value,
        app: observation.app.clone(),
        metadata: observation.payload.clone(),
        ..RestoreTarget::default()
    })
}

fn extract_profile(observation: &Observation, target: &RestoreTarget) -> Option<String> {
    target
        .profile
        .clone()
        .filter(|profile| !profile.trim().is_empty())
        .or_else(|| {
            string_field(
                &target.metadata,
                &["profile", "profile_directory", "browser_profile"],
            )
        })
        .or_else(|| {
            string_field(
                &observation.payload,
                &["profile", "profile_directory", "browser_profile"],
            )
        })
        .map(|profile| profile.trim().to_owned())
        .filter(|profile| !profile.is_empty())
}

fn extract_user_data_dir(observation: &Observation, target: &RestoreTarget) -> Option<String> {
    string_field(
        &target.metadata,
        &["user_data_dir", "browser_user_data_dir"],
    )
    .or_else(|| {
        string_field(
            &observation.payload,
            &["user_data_dir", "browser_user_data_dir"],
        )
    })
    .map(|path| path.trim().to_owned())
    .filter(|path| !path.is_empty())
}

fn extract_tab_group(observation: &Observation, target: &RestoreTarget) -> Option<String> {
    target
        .tab_group
        .clone()
        .filter(|group| !group.trim().is_empty())
        .or_else(|| string_field(&target.metadata, &["tab_group", "tab_group_hint"]))
        .or_else(|| string_field(&observation.payload, &["tab_group", "tab_group_hint"]))
        .map(|group| group.trim().to_owned())
        .filter(|group| !group.is_empty())
}

fn string_field(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(|candidate| candidate.as_str())
            .map(str::to_owned)
    })
}

pub(crate) fn looks_like_url(value: &str) -> bool {
    let lowered = value.trim().to_ascii_lowercase();
    lowered.starts_with("http://")
        || lowered.starts_with("https://")
        || lowered.starts_with("about:")
        || lowered.starts_with("chrome://")
        || lowered.starts_with("edge://")
        || lowered.starts_with("file://")
}

fn validate_url(url: &str) -> Result<(), String> {
    if url.is_empty() {
        return Err("The recorded address is empty.".into());
    }
    if url.chars().any(char::is_control) {
        return Err("The recorded address contains unsupported control characters.".into());
    }
    if !looks_like_url(url) {
        return Err(
            "The recorded address scheme is not supported for safe browser restore.".into(),
        );
    }
    Ok(())
}

fn validate_profile(profile: &str) -> Result<(), String> {
    if profile.is_empty() {
        return Err("Browser profile identity is empty.".into());
    }
    if profile.chars().any(char::is_control)
        || profile.contains('/')
        || profile.contains('\\')
        || profile == ".."
        || profile == "."
    {
        return Err(
            "Browser profile identity contains unsupported path or control characters.".into(),
        );
    }
    Ok(())
}

fn validate_user_data_dir(path: &str) -> Result<(), String> {
    if path.chars().any(char::is_control) {
        return Err("Browser user-data directory contains control characters.".into());
    }
    let parsed = Path::new(path);
    if !parsed.is_absolute()
        || parsed.components().any(|part| {
            matches!(
                part,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        })
    {
        return Err("Browser user-data directory must be an absolute normalized path.".into());
    }
    Ok(())
}

fn normalize_browser_token(value: &str) -> String {
    value
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|ch| if ch == '_' || ch == ' ' { '-' } else { ch })
        .collect()
}

fn parse_browser_token(value: &str) -> Option<BrowserKind> {
    match normalize_browser_token(value).as_str() {
        "chrome" | "google-chrome" | "chrome-exe" | "google-chrome-exe" => {
            Some(BrowserKind::Chrome)
        }
        "edge" | "msedge" | "microsoft-edge" | "edge-exe" | "msedge-exe" | "microsoft-edge-exe" => {
            Some(BrowserKind::Edge)
        }
        "doubao-browser"
        | "doubaobrowser"
        | "doubaobrowser-exe"
        | "doubao-browser-exe"
        | "\u{8c46}\u{5305}\u{6d4f}\u{89c8}\u{5668}" => Some(BrowserKind::Doubao),
        _ => None,
    }
}

fn browser_from_observation(observation: &Observation) -> Option<BrowserKind> {
    let adapter_raw = observation.source.adapter.trim();
    let adapter_kind = parse_browser_token(adapter_raw);
    let app_raw = observation
        .app
        .as_deref()
        .or_else(|| {
            observation
                .restore
                .as_ref()
                .and_then(|restore| restore.app.as_deref())
        })
        .unwrap_or_default();
    let app_kind = parse_browser_token(app_raw);
    match (adapter_kind, app_kind) {
        (Some(left), Some(right)) if left != right => None,
        (Some(kind), _) => Some(kind),
        (None, Some(kind)) => {
            let generic = matches!(
                normalize_browser_token(adapter_raw).as_str(),
                "" | "browser" | "web" | "web-browser"
            );
            let activity_url = observation.source.kind == SourceKind::Activity
                && observation
                    .restore
                    .as_ref()
                    .is_some_and(|restore| restore.kind.eq_ignore_ascii_case("url"));
            if generic || observation.source.kind == SourceKind::Browser || activity_url {
                Some(kind)
            } else {
                None
            }
        }
        (None, None) => None,
    }
}

fn urls_equal(left: &str, right: &str) -> bool {
    left.trim() == right.trim()
}

fn matching_tab<'a>(
    session: &'a BrowserSessionState,
    kind: BrowserKind,
    profile: &str,
    url: &str,
    window_id: Option<&str>,
) -> Option<&'a BrowserTabState> {
    let matches = || {
        session.tabs.iter().filter(move |tab| {
            tab.browser == kind && tab.profile == profile && urls_equal(&tab.url, url)
        })
    };
    if let Some(window_id) = window_id {
        if let Some(tab) = matches().find(|tab| tab.window_id == window_id) {
            return Some(tab);
        }
    }
    matches().next()
}

fn matching_window<'a>(
    session: &'a BrowserSessionState,
    kind: BrowserKind,
    profile: &str,
    window_id: Option<&str>,
) -> Option<&'a BrowserWindowState> {
    let matches = || {
        session
            .windows
            .iter()
            .filter(move |window| window.browser == kind && window.profile == profile)
    };
    if let Some(window_id) = window_id {
        if let Some(window) = matches().find(|window| window.window_id == window_id) {
            return Some(window);
        }
    }
    matches().next()
}

fn tab_group_mode(
    tab_group: Option<&str>,
    existing_tab: Option<&BrowserTabState>,
    supports_tab_groups: bool,
) -> String {
    if tab_group.is_none() {
        "none".into()
    } else if existing_tab.is_some_and(|tab| tab.tab_group.as_deref() == tab_group) {
        "preserve_existing".into()
    } else if !supports_tab_groups {
        "degraded".into()
    } else if existing_tab.is_some() {
        "apply_to_existing".into()
    } else {
        "apply_after_launch".into()
    }
}

fn launch_spec(
    kind: BrowserKind,
    installation: &InstallationInfo,
    profile: &str,
    user_data_dir: Option<&str>,
    url: &str,
    bounds: Option<WindowBounds>,
) -> CommandSpec {
    let program = installation.executable.clone().unwrap_or_else(|| {
        PathBuf::from(match kind {
            BrowserKind::Chrome => "chrome.exe",
            BrowserKind::Edge => "msedge.exe",
            BrowserKind::Doubao => "DoubaoBrowser.exe",
        })
    });
    let mut spec = CommandSpec::new(program);
    if let Some(user_data_dir) = user_data_dir {
        spec = spec.arg(format!("--user-data-dir={user_data_dir}"));
    }
    spec = spec
        .arg(format!("--profile-directory={profile}"))
        .arg("--new-tab")
        .arg(url);
    if let Some(bounds) = bounds {
        spec = spec
            .arg(format!("--window-position={},{}", bounds.x, bounds.y))
            .arg(format!("--window-size={},{}", bounds.width, bounds.height));
    }
    spec
}

fn parse_state(item: &RestorePlanItem) -> Option<BrowserExecutionState> {
    let state = item
        .current_state
        .as_deref()
        .and_then(|state| serde_json::from_str::<BrowserExecutionState>(state).ok())
        .filter(|state| state.schema <= 1)?;
    validate_url(&state.url).ok()?;
    validate_profile(&state.profile).ok()?;
    Some(state)
}

fn item_result(
    item: &RestorePlanItem,
    status: RestoreStatus,
    message: impl Into<String>,
    verified: bool,
) -> RestoreItemResult {
    RestoreItemResult {
        item_id: item.id.clone(),
        status,
        message: message.into(),
        verified,
    }
}

fn plan_title(observation: &Observation, target: &RestoreTarget, kind: BrowserKind) -> String {
    observation
        .title
        .clone()
        .or_else(|| string_field(&target.metadata, &["title"]))
        .unwrap_or_else(|| format!("{} tab", kind.display_name()))
}

fn observation_bounds(observation: &Observation) -> Option<WindowBounds> {
    let mut candidates = Vec::new();
    if let Some(restore) = &observation.restore {
        candidates.push(&restore.metadata);
    }
    candidates.push(&observation.payload);
    for value in candidates {
        for candidate in [
            value.get("bounds"),
            value.get("window_bounds"),
            value.pointer("/window/bounds"),
            value.pointer("/restore/bounds"),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(bounds) = serde_json::from_value(candidate.clone()) {
                return Some(bounds);
            }
        }
    }
    None
}

fn observation_displays(observation: &Observation) -> Vec<thendock_core::DisplayInfo> {
    let mut candidates = Vec::new();
    if let Some(restore) = &observation.restore {
        candidates.push(&restore.metadata);
    }
    candidates.push(&observation.payload);
    for value in candidates {
        for key in ["historical_displays", "displays"] {
            if let Some(candidate) = value.get(key) {
                if let Ok(displays) =
                    serde_json::from_value::<Vec<thendock_core::DisplayInfo>>(candidate.clone())
                {
                    if !displays.is_empty() {
                        return displays;
                    }
                }
            }
        }
    }
    Vec::new()
}

fn display_profile(profile: &str) -> String {
    if profile.chars().count() <= 64 {
        profile.to_owned()
    } else {
        let shortened: String = profile.chars().take(61).collect();
        format!("{shortened}...")
    }
}

fn capitalize_first(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

impl BrowserAdapter {
    fn execute_item(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        let Some(state) = parse_state(item) else {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                "Browser preview state is missing or invalid; preview again before restoring.",
                false,
            ));
        };
        let installation = match self.installation.probe(self.kind.app_kind()) {
            Ok(info) if info.installed => info,
            Ok(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Skipped,
                    format!(
                        "{} is no longer available; nothing was launched.",
                        self.kind.display_name()
                    ),
                    false,
                ))
            }
            Err(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    "Browser installation could not be verified before launch.",
                    false,
                ))
            }
        };
        let query = BrowserSessionQuery {
            browser: self.kind,
            profile: state.profile.clone(),
            url: state.url.clone(),
            window_id: state.window_id.clone(),
        };
        let session = self.inspector.inspect(&query).ok();
        if let Some(session) = &session {
            if let Some(tab) = matching_tab(
                session,
                self.kind,
                &state.profile,
                &state.url,
                state.window_id.as_deref(),
            ) {
                return Ok(self.reuse_existing_tab(item, &state, tab));
            }
            let window = matching_window(
                session,
                self.kind,
                &state.profile,
                state.window_id.as_deref(),
            );
            if let Some(window) = window {
                if self.inspector.supports_window_tab_open() {
                    match self.inspector.open_tab_in_window(
                        window,
                        &state.url,
                        state.tab_group.as_deref(),
                    ) {
                        Ok(Some(tab))
                            if tab.browser == self.kind
                                && tab.profile == state.profile
                                && urls_equal(&tab.url, &state.url) =>
                        {
                            return Ok(self.finish_reused_tab(item, &state, tab));
                        }
                        Ok(Some(_)) => {
                            return Ok(item_result(
                                item,
                                RestoreStatus::Unknown,
                                "The matched window inspector returned a tab with a different browser or profile; verify before retrying.",
                                false,
                            ))
                        }
                        Ok(None) | Err(CoreError::Unavailable(_)) => {}
                        Err(error) => {
                            return Ok(item_result(
                                item,
                                RestoreStatus::Failed,
                                format!(
                                    "Opening a tab in the matched browser window failed: {error}"
                                ),
                                false,
                            ))
                        }
                    }
                }
            }
        }

        let spec = launch_spec(
            self.kind,
            &installation,
            &state.profile,
            state.user_data_dir.as_deref(),
            &state.url,
            state.adapted_bounds,
        );
        let outcome = match self.launcher.launch(&spec) {
            Ok(outcome) => outcome,
            Err(error) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Failed,
                    format!("Browser launch failed: {error}"),
                    false,
                ))
            }
        };
        if !outcome.started {
            return Ok(item_result(
                item,
                RestoreStatus::Failed,
                outcome
                    .message
                    .unwrap_or_else(|| "Browser launch did not start.".into()),
                false,
            ));
        }

        let mut notes = Vec::new();
        let inspector_available = session.is_some();
        if !inspector_available {
            notes.push(
                "the launch command was accepted, but session inspection was unavailable so tab reuse could not be verified",
            );
        }
        if state.tab_group.is_some() && !state.supports_tab_groups {
            notes.push("the requested tab group was not applied");
        }
        if state.tab_group.is_some() && state.supports_tab_groups && inspector_available {
            let group = state.tab_group.as_deref().unwrap_or_default();
            let refreshed = self.inspector.inspect(&query).ok();
            let tab = refreshed.as_ref().and_then(|session| {
                matching_tab(
                    session,
                    self.kind,
                    &state.profile,
                    &state.url,
                    state.window_id.as_deref(),
                )
            });
            let Some(tab) = tab else {
                return Ok(item_result(
                    item,
                    RestoreStatus::Unknown,
                    "Launch was accepted, but the opened tab and tab group could not be confirmed; inspect the browser before retrying.",
                    false,
                ));
            };
            if tab.tab_group.as_deref() != Some(group) {
                match self.inspector.apply_tab_group(tab, group) {
                    Ok(()) => notes.push("tab group preserved"),
                    Err(CoreError::Unavailable(_)) => {
                        notes.push("tab group application degraded to outside the group")
                    }
                    Err(_) => {
                        return Ok(item_result(
                            item,
                            RestoreStatus::Unknown,
                            "The tab opened, but its requested group could not be applied; inspect the browser before retrying.",
                            false,
                        ))
                    }
                }
            } else {
                notes.push("tab group preserved");
            }
            return Ok(item_result(
                item,
                RestoreStatus::Succeeded,
                format!(
                    "Opened {} in profile '{}' and verified the tab ({}).",
                    state.url,
                    display_profile(&state.profile),
                    notes.join("; ")
                ),
                true,
            ));
        }

        let suffix = if notes.is_empty() {
            String::new()
        } else {
            format!(" {}", capitalize_first(&notes.join("; ")))
        };
        Ok(item_result(
            item,
            RestoreStatus::Succeeded,
            format!(
                "Launch command accepted for {} profile '{}'.{}",
                self.kind.display_name(),
                display_profile(&state.profile),
                suffix
            ),
            false,
        ))
    }

    fn verify_item(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        let Some(state) = parse_state(item) else {
            return Ok(item_result(
                item,
                RestoreStatus::Unknown,
                "Verification could not parse the preview state.",
                false,
            ));
        };
        let query = BrowserSessionQuery {
            browser: self.kind,
            profile: state.profile.clone(),
            url: state.url.clone(),
            window_id: state.window_id.clone(),
        };
        let session = match self.inspector.inspect(&query) {
            Ok(session) => session,
            Err(_) => {
                return Ok(item_result(
                    item,
                    RestoreStatus::Unknown,
                    "Session inspection is unavailable; browser state could not be verified. Check the browser before retrying.",
                    false,
                ))
            }
        };
        let Some(tab) = matching_tab(
            &session,
            self.kind,
            &state.profile,
            &state.url,
            state.window_id.as_deref(),
        ) else {
            return Ok(item_result(
                item,
                RestoreStatus::Unknown,
                format!(
                    "No matching {} tab was found in profile '{}'; check the browser before retrying.",
                    self.kind.display_name(),
                    display_profile(&state.profile)
                ),
                false,
            ));
        };
        if let Some(group) = state.tab_group.as_deref() {
            if state.supports_tab_groups
                && self.inspector.supports_tab_groups()
                && tab.tab_group.as_deref() != Some(group)
            {
                return Ok(item_result(
                    item,
                    RestoreStatus::Unknown,
                    "The matching tab is open, but its requested tab group was not confirmed.",
                    false,
                ));
            }
        }
        Ok(item_result(
            item,
            RestoreStatus::Succeeded,
            format!(
                "Verified the matching {} tab in profile '{}'.",
                self.kind.display_name(),
                display_profile(&state.profile)
            ),
            true,
        ))
    }

    fn reuse_existing_tab(
        &self,
        item: &RestorePlanItem,
        state: &BrowserExecutionState,
        tab: &BrowserTabState,
    ) -> RestoreItemResult {
        self.finish_reused_tab(item, state, tab.clone())
    }

    fn finish_reused_tab(
        &self,
        item: &RestorePlanItem,
        state: &BrowserExecutionState,
        mut tab: BrowserTabState,
    ) -> RestoreItemResult {
        let mut notes = Vec::new();
        let mut group_uncertain = false;
        if let Some(group) = state.tab_group.as_deref() {
            if tab.tab_group.as_deref() != Some(group) {
                if state.supports_tab_groups && self.inspector.supports_tab_groups() {
                    match self.inspector.apply_tab_group(&tab, group) {
                        Ok(()) => {
                            tab.tab_group = Some(group.to_owned());
                            notes.push("tab group applied");
                        }
                        Err(CoreError::Unavailable(_)) => {
                            notes.push("tab group application was unavailable")
                        }
                        Err(_) => group_uncertain = true,
                    }
                } else {
                    notes.push("tab group hint was not applied");
                }
            } else {
                notes.push("tab group preserved");
            }
        }
        if group_uncertain {
            return item_result(
                item,
                RestoreStatus::Unknown,
                "The existing tab was reused, but its requested group could not be applied; verify before retrying.",
                false,
            );
        }
        match self.inspector.focus_tab(&tab) {
            Ok(()) => notes.push("tab focused"),
            Err(CoreError::Unavailable(_)) => {
                notes.push("existing tab reused without focus support")
            }
            Err(CoreError::NotFound(_)) => {
                return item_result(
                    item,
                    RestoreStatus::Unknown,
                    "The existing tab disappeared or changed before reuse was completed; inspect the browser before retrying.",
                    false,
                );
            }
            Err(error) => {
                return item_result(
                    item,
                    RestoreStatus::Unknown,
                    format!(
                        "The existing tab could not be revalidated or focused before reuse completed: {error}. Inspect the browser before retrying."
                    ),
                    false,
                );
            }
        }
        item_result(
            item,
            RestoreStatus::Succeeded,
            format!(
                "Reused existing {} tab in profile '{}' without launching a duplicate ({}).",
                self.kind.display_name(),
                display_profile(&state.profile),
                notes.join("; ")
            ),
            true,
        )
    }
}

impl RestoreAdapter for BrowserAdapter {
    fn adapter_id(&self) -> &str {
        self.kind.adapter_id()
    }

    fn capabilities(&self) -> Capabilities {
        let (reopen, notes) = match self.installation.probe(self.kind.app_kind()) {
            Ok(info) if info.installed => (
                if info.executable.is_some() {
                    CapabilitySupport::Supported
                } else {
                    CapabilitySupport::Partial
                },
                format!(
                    "{} {} detected; existing-tab reuse and tab groups depend on the configured session inspector.",
                    self.kind.display_name(),
                    info.version.as_deref().unwrap_or("(version unknown)")
                ),
            ),
            Ok(_) => (
                CapabilitySupport::Unsupported,
                format!("{} installation was not detected.", self.kind.display_name()),
            ),
            Err(_) => (
                CapabilitySupport::Unknown,
                format!(
                    "{} installation status could not be verified.",
                    self.kind.display_name()
                ),
            ),
        };
        Capabilities {
            record: CapabilitySupport::Unsupported,
            search: CapabilitySupport::Unsupported,
            reopen,
            locate: CapabilitySupport::Partial,
            notes: Some(notes),
        }
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        browser_from_observation(observation) == Some(self.kind)
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.preview_observation(observation)
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.execute_item(item)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.verify_item(item)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BrowserExecutionState {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    action: String,
    url: String,
    profile: String,
    #[serde(default)]
    user_data_dir: Option<String>,
    #[serde(default)]
    window_id: Option<String>,
    #[serde(default)]
    tab_group: Option<String>,
    #[serde(default)]
    tab_group_mode: String,
    #[serde(default)]
    supports_tab_groups: bool,
    #[serde(default)]
    supports_window_tab_open: bool,
    #[serde(default)]
    inspector_degraded: bool,
    #[serde(default)]
    adapted_bounds: Option<WindowBounds>,
    #[serde(default)]
    summary: String,
}

impl BrowserAdapter {
    fn preview_observation(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        let Some(target) = extract_target(observation) else {
            return Ok(unavailable_item(
                observation,
                self.kind,
                "No browser URL or restore target was recorded.",
                None,
            ));
        };
        let url = target.value.trim().to_owned();
        if let Err(reason) = validate_url(&url) {
            return Ok(unavailable_item(observation, self.kind, &reason, None));
        }
        let Some(profile) = extract_profile(observation, &target) else {
            return Ok(unavailable_item(
                observation,
                self.kind,
                "Browser profile identity was not recorded; restore is disabled to avoid mixing profiles.",
                None,
            ));
        };
        if let Err(reason) = validate_profile(&profile) {
            return Ok(unavailable_item(observation, self.kind, &reason, None));
        }
        let user_data_dir = extract_user_data_dir(observation, &target);
        if let Some(path) = user_data_dir.as_deref() {
            if let Err(reason) = validate_user_data_dir(path) {
                return Ok(unavailable_item(observation, self.kind, &reason, None));
            }
        }

        let installation = match self.installation.probe(self.kind.app_kind()) {
            Ok(info) if info.installed => info,
            Ok(info) => {
                let reason = format!(
                    "{} installation was not found. {}",
                    self.kind.display_name(),
                    info.detail.unwrap_or_default()
                );
                return Ok(unavailable_item(
                    observation,
                    self.kind,
                    reason.trim(),
                    None,
                ));
            }
            Err(_) => {
                return Ok(unavailable_item(
                    observation,
                    self.kind,
                    "Browser installation could not be verified; restore is unavailable until the executable can be checked.",
                    None,
                ))
            }
        };

        let window_id = target
            .window_id
            .clone()
            .filter(|value| !value.trim().is_empty());
        let query = BrowserSessionQuery {
            browser: self.kind,
            profile: profile.clone(),
            url: url.clone(),
            window_id: window_id.clone(),
        };
        let (session, inspector_degraded) = match self.inspector.inspect(&query) {
            Ok(session) => (Some(session), false),
            Err(_) => (None, true),
        };
        let existing_tab = session.as_ref().and_then(|session| {
            matching_tab(session, self.kind, &profile, &url, window_id.as_deref()).cloned()
        });
        let existing_window = session.as_ref().and_then(|session| {
            matching_window(session, self.kind, &profile, window_id.as_deref()).cloned()
        });

        let tab_group = extract_tab_group(observation, &target);
        let supports_tab_groups = self.inspector.supports_tab_groups();
        let supports_window_tab_open = self.inspector.supports_window_tab_open();
        let tab_group_mode = tab_group_mode(
            tab_group.as_deref(),
            existing_tab.as_ref(),
            supports_tab_groups,
        );
        let action = if existing_tab.is_some() {
            "reuse_tab".to_owned()
        } else if existing_window.is_some() && supports_window_tab_open {
            "reuse_window".to_owned()
        } else {
            "launch".to_owned()
        };

        let mut warnings = Vec::new();
        let preserves_existing_group = tab_group.as_deref().is_some_and(|group| {
            existing_tab
                .as_ref()
                .is_some_and(|tab| tab.tab_group.as_deref() == Some(group))
        });
        if tab_group.is_some() && !supports_tab_groups && !preserves_existing_group {
            warnings.push(
                "Tab group hint recorded, but the available browser session inspector cannot apply tab groups; the tab will open outside the group.".to_owned(),
            );
        }
        if inspector_degraded {
            warnings.push(
                "Existing browser tabs could not be inspected; a duplicate tab may be opened and reuse cannot be verified.".to_owned(),
            );
        }
        if existing_tab.is_none() && existing_window.is_some() && !supports_window_tab_open {
            warnings.push(
                "A matching browser window was found, but direct window tab insertion is unavailable; the browser CLI will attempt to reuse the running profile instance.".to_owned(),
            );
        }

        let adapted_bounds = self.adapt_bounds(observation);
        let state = BrowserExecutionState {
            schema: 1,
            action: action.clone(),
            url: url.clone(),
            profile: profile.clone(),
            user_data_dir: user_data_dir.clone(),
            window_id,
            tab_group: tab_group.clone(),
            tab_group_mode: tab_group_mode.clone(),
            supports_tab_groups,
            supports_window_tab_open,
            inspector_degraded,
            adapted_bounds,
            summary: format!(
                "browser={}; profile={}; installed={}; action={}; tab_group={}",
                self.kind.adapter_id(),
                display_profile(&profile),
                installation.version.as_deref().unwrap_or("unknown"),
                action,
                tab_group_mode
            ),
        };
        let proposed_action = match action.as_str() {
            "reuse_tab" => format!(
                "Reuse the existing {} tab in profile '{}' and leave unrelated windows open.",
                self.kind.display_name(),
                display_profile(&profile)
            ),
            "reuse_window" => format!(
                "Open the address in the matched {} window in profile '{}'.",
                self.kind.display_name(),
                display_profile(&profile)
            ),
            _ => {
                let spec = launch_spec(
                    self.kind,
                    &installation,
                    &profile,
                    None,
                    &url,
                    adapted_bounds,
                );
                format!(
                    "Open a tab in {} profile '{}' using {}",
                    self.kind.display_name(),
                    display_profile(&profile),
                    spec.display_command()
                )
            }
        };

        Ok(RestorePlanItem {
            id: format!("browser-preview-{}", observation.id),
            observation_id: observation.id.clone(),
            adapter_id: self.kind.adapter_id().to_owned(),
            title: plan_title(observation, &target, self.kind),
            source_kind: observation.source.kind,
            disposition: RestoreDisposition::Reopenable,
            reason: (!warnings.is_empty()).then(|| warnings.join(" ")),
            proposed_action,
            current_state: Some(serde_json::to_string(&state)?),
            version_diff: None,
        })
    }

    fn adapt_bounds(&self, observation: &Observation) -> Option<WindowBounds> {
        let topology = self.displays.as_ref()?;
        let historical_bounds = observation_bounds(observation)?;
        let historical_displays = observation_displays(observation);
        let current_displays = topology.current_displays().ok()?;
        fit_bounds_to_displays(historical_bounds, &historical_displays, &current_displays)
    }
}

#[cfg(test)]
mod activity_restore_tests {
    use super::*;
    use chrono::Utc;
    use thendock_core::{Capabilities, RestoreTarget, SourceRef};

    #[test]
    fn activity_observations_with_restore_targets_match_browser_adapter() {
        let now = Utc::now();
        let obs = Observation {
            id: "act-browser-1".into(),
            device_id: "device-synthetic".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "window:exe:c:/edge/msedge.exe".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("Docs - Microsoft Edge".into()),
            app: Some("msedge".into()),
            project: None,
            uri: Some("https://docs.example.test/guide".into()),
            searchable_text: None,
            version: None,
            git: None,
            restore: Some(RestoreTarget {
                kind: "url".into(),
                value: "https://docs.example.test/guide".into(),
                app: Some("edge".into()),
                ..RestoreTarget::default()
            }),
            payload: serde_json::json!({}),
        };
        assert_eq!(browser_from_observation(&obs), Some(BrowserKind::Edge));
        let mut no_restore = obs.clone();
        no_restore.restore = None;
        assert_eq!(browser_from_observation(&no_restore), None);
    }

    #[test]
    fn doubao_browser_tokens_match_only_browser_not_desktop_app() {
        assert_eq!(
            parse_browser_token("DoubaoBrowser"),
            Some(BrowserKind::Doubao)
        );
        assert_eq!(
            parse_browser_token("doubao_browser"),
            Some(BrowserKind::Doubao)
        );
        assert_eq!(parse_browser_token("豆包浏览器"), Some(BrowserKind::Doubao));
        assert_eq!(parse_browser_token("doubao"), None);
        assert_eq!(parse_browser_token("豆包"), None);
        assert_eq!(
            BrowserAdapter::doubao_system().adapter_id(),
            "doubao-browser"
        );
        assert_eq!(BrowserKind::Doubao.app_kind(), AppKind::DoubaoBrowser);
    }
}
