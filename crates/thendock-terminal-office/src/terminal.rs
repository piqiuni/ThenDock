use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use thendock_core::{
    Capabilities, CapabilitySupport, CoreResult, Observation, RestoreAdapter, RestoreDisposition,
    RestoreItemResult, RestorePlanItem, RestoreStatus, SourceKind,
};

use crate::app_probe::{executable_name, SystemAppProbe};
use crate::launcher::{LaunchRequest, ProcessLauncher, SystemProcessLauncher};
use crate::probe::{AppProbe, FileProbe};
use crate::safety::{classify_remote_target, RemoteTargetState};
use crate::system_probe::SystemFileProbe;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalApp {
    PowerShell,
    WindowsTerminal,
    Wsl,
    Tabby,
    Pebrel,
}

impl TerminalApp {
    pub const fn adapter_id(self) -> &'static str {
        match self {
            Self::PowerShell => "powershell",
            Self::WindowsTerminal => "windows-terminal",
            Self::Wsl => "wsl",
            Self::Tabby => "tabby",
            Self::Pebrel => "pebrel",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::PowerShell => "PowerShell",
            Self::WindowsTerminal => "Windows Terminal",
            Self::Wsl => "WSL",
            Self::Tabby => "Tabby",
            Self::Pebrel => "Pebrel",
        }
    }

    pub fn from_identifier(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "powershell" | "pwsh" | "pwsh.exe" | "powershell.exe" | "microsoft.powershell" => {
                Some(Self::PowerShell)
            }
            "windows-terminal" | "windows_terminal" | "windowsterminal" | "windows terminal"
            | "wt" | "wt.exe" => Some(Self::WindowsTerminal),
            "wsl" | "wsl.exe" | "wslhost" | "wslhost.exe" => Some(Self::Wsl),
            "tabby" | "tabby.exe" => Some(Self::Tabby),
            "pebrel" | "pebrel.exe" => Some(Self::Pebrel),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct PreparedTerminalAction {
    observation_id: String,
    executable: PathBuf,
    cwd: PathBuf,
    distro: Option<String>,
}

struct TerminalAdapter {
    app: TerminalApp,
    launcher: Arc<dyn ProcessLauncher>,
    files: Arc<dyn FileProbe>,
    apps: Arc<dyn AppProbe>,
    prepared: Mutex<HashMap<String, PreparedTerminalAction>>,
    outcomes: Mutex<HashMap<String, RestoreItemResult>>,
}

impl TerminalAdapter {
    fn new(
        app: TerminalApp,
        launcher: Arc<dyn ProcessLauncher>,
        files: Arc<dyn FileProbe>,
        apps: Arc<dyn AppProbe>,
    ) -> Self {
        Self {
            app,
            launcher,
            files,
            apps,
            prepared: Mutex::new(HashMap::new()),
            outcomes: Mutex::new(HashMap::new()),
        }
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        let app_id = self.app.adapter_id();
        if item.adapter_id != app_id {
            return Ok(skipped_result(
                &item.id,
                "Item belongs to a different adapter; nothing was launched.",
            ));
        }
        let Some(action) = self.take_prepared(&item.id, &item.observation_id) else {
            return Ok(skipped_result(
                &item.id,
                "A matching confirmed local preview is required; no process was launched.",
            ));
        };
        let is_safe_wsl_posix =
            self.app == TerminalApp::Wsl && is_safe_wsl_posix_path(&action.cwd.to_string_lossy());
        let cwd_ready = is_safe_wsl_posix
            || matches!(
                self.files.metadata(&action.cwd),
                Ok(metadata) if metadata.exists && metadata.is_dir
            );
        if !cwd_ready {
            let result = skipped_result(
                &item.id,
                "Working directory is no longer available or could not be verified; no process was launched.",
            );
            self.store_outcome(item.id.clone(), result.clone());
            return Ok(result);
        }
        let request = match self.app {
            TerminalApp::PowerShell => LaunchRequest::new(action.executable)
                .arg("-NoExit")
                .arg("-WorkingDirectory")
                .arg(action.cwd),
            TerminalApp::WindowsTerminal => LaunchRequest::new(action.executable)
                .arg("-d")
                .arg(action.cwd),
            TerminalApp::Wsl => {
                let mut req = LaunchRequest::new(action.executable);
                if let Some(distro) = action.distro {
                    req = req.arg("-d").arg(distro);
                }
                req.arg("--cd").arg(action.cwd)
            }
            TerminalApp::Tabby => LaunchRequest::new(action.executable)
                .arg("open")
                .arg(action.cwd),
            TerminalApp::Pebrel => LaunchRequest::new(action.executable)
                .arg("--cwd")
                .arg(action.cwd),
        };
        let result = match self.launcher.launch(&request) {
            Ok(outcome) if outcome.pid.is_some() => RestoreItemResult {
                item_id: item.id.clone(),
                status: RestoreStatus::Succeeded,
                message: format!(
                    "{} accepted the launch request (pid {}); window and working directory were not independently verified.",
                    self.app.display_name(),
                    outcome.pid.unwrap_or_default()
                ),
                verified: false,
            },
            Ok(_) => RestoreItemResult {
                item_id: item.id.clone(),
                status: RestoreStatus::Unknown,
                message: format!(
                    "{} accepted the launch request without a process id; outcome is unverified.",
                    self.app.display_name()
                ),
                verified: false,
            },
            Err(error) => RestoreItemResult {
                item_id: item.id.clone(),
                status: RestoreStatus::Failed,
                message: format!(
                    "Failed to open local working directory in {}: {}",
                    self.app.display_name(),
                    crate::safety::sanitize_error_detail(&error.to_string())
                ),
                verified: false,
            },
        };
        self.store_outcome(item.id.clone(), result.clone());
        Ok(result)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        let outcome = self
            .outcomes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&item.id)
            .cloned();
        Ok(outcome.unwrap_or_else(|| RestoreItemResult {
            item_id: item.id.clone(),
            status: RestoreStatus::Unknown,
            message: "No executed result is available to verify.".to_owned(),
            verified: false,
        }))
    }

    fn remove_prepared(&self, item_id: &str) -> Option<PreparedTerminalAction> {
        self.prepared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(item_id)
    }

    fn take_prepared(&self, item_id: &str, observation_id: &str) -> Option<PreparedTerminalAction> {
        let mut prepared = self
            .prepared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if prepared.contains_key(item_id) {
            return prepared.remove(item_id);
        }
        let key = prepared
            .iter()
            .find(|(_, action)| action.observation_id == observation_id)
            .map(|(key, _)| key.clone())?;
        prepared.remove(&key)
    }

    fn store_prepared(&self, item_id: &str, action: PreparedTerminalAction) {
        let mut prepared = self
            .prepared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if prepared.len() >= 512 && !prepared.contains_key(item_id) {
            if let Some(oldest) = prepared.keys().next().cloned() {
                prepared.remove(&oldest);
            }
        }
        prepared.insert(item_id.to_owned(), action);
    }

    fn store_outcome(&self, item_id: String, result: RestoreItemResult) {
        self.outcomes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(item_id, result);
    }

    fn capabilities(&self) -> Capabilities {
        let app_id = self.app.adapter_id();
        let notes = match self.apps.probe(app_id) {
            Ok(info) if info.installed => format!(
                "{} version: {} (source: {}); metadata search only; remote targets remain ViewOnly; credentials, commands and automatic reconnects are excluded",
                self.app.display_name(),
                info.version.as_deref().unwrap_or("unknown"),
                info.version_source.as_deref().unwrap_or("unknown"),
            ),
            Ok(_) => format!(
                "{} not detected; remote targets remain ViewOnly; credentials, commands and automatic reconnects are excluded",
                self.app.display_name()
            ),
            Err(_) => format!(
                "{} capability probe unavailable; remote targets remain ViewOnly; credentials, commands and automatic reconnects are excluded",
                self.app.display_name()
            ),
        };
        Capabilities {
            record: CapabilitySupport::Supported,
            search: CapabilitySupport::Supported,
            reopen: CapabilitySupport::Supported,
            locate: CapabilitySupport::Supported,
            notes: Some(notes),
        }
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        if !matches!(
            observation.source.kind,
            SourceKind::Terminal | SourceKind::Activity
        ) {
            return false;
        }
        let Some(restore) = &observation.restore else {
            return false;
        };
        if !matches!(
            restore.kind.as_str(),
            "directory" | "local_workspace" | "workspace"
        ) {
            return false;
        }
        if let Some(app) = TerminalApp::from_identifier(&observation.source.adapter) {
            return app == self.app;
        }
        if let Some(app) = restore
            .app
            .as_deref()
            .and_then(TerminalApp::from_identifier)
        {
            return app == self.app;
        }
        json_string(&restore.metadata, &["shell"])
            .or_else(|| json_string(&observation.payload, &["shell"]))
            .and_then(|shell| TerminalApp::from_identifier(&shell))
            .is_some_and(|app| app == self.app)
    }
}

fn unavailable_item(
    id: String,
    observation: &Observation,
    app: TerminalApp,
    title: String,
    reason: &str,
) -> RestorePlanItem {
    RestorePlanItem {
        id,
        observation_id: observation.id.clone(),
        adapter_id: app.adapter_id().to_owned(),
        title,
        source_kind: SourceKind::Terminal,
        disposition: RestoreDisposition::Unavailable,
        reason: Some(reason.to_owned()),
        proposed_action: "No action; no process will be launched.".to_owned(),
        current_state: None,
        version_diff: None,
    }
}

fn skipped_result(item_id: &str, message: &str) -> RestoreItemResult {
    RestoreItemResult {
        item_id: item_id.to_owned(),
        status: RestoreStatus::Skipped,
        message: message.to_owned(),
        verified: false,
    }
}

fn extract_cwd(
    observation: &Observation,
    restore: &thendock_core::RestoreTarget,
) -> Option<String> {
    if !restore.value.trim().is_empty() {
        return Some(restore.value.clone());
    }
    json_string(&restore.metadata, &["cwd", "working_directory"])
        .or_else(|| json_string(&observation.payload, &["cwd", "working_directory"]))
        .or_else(|| restore.workspace_root.clone())
}

fn extract_remote_target(
    restore: &thendock_core::RestoreTarget,
    payload: &Value,
) -> RemoteTargetState {
    let keys = ["remote_target", "remote", "ssh_target", "remote_host"];
    let mut raw_targets = Vec::new();
    if let Some(target) = &restore.remote_target {
        raw_targets.push(target.clone());
    }
    for source in [&restore.metadata, payload] {
        if let Some(object) = source.as_object() {
            for key in keys {
                let Some(value) = object.get(key) else {
                    continue;
                };
                if value.is_null() || value.as_bool() == Some(false) {
                    continue;
                }
                match value.as_str() {
                    Some(target) => raw_targets.push(target.to_owned()),
                    None => return RemoteTargetState::Invalid,
                }
            }
        }
    }
    let mut safe_targets = Vec::new();
    for target in raw_targets {
        match classify_remote_target(&target) {
            RemoteTargetState::Withheld => return RemoteTargetState::Withheld,
            RemoteTargetState::Invalid => return RemoteTargetState::Invalid,
            RemoteTargetState::Safe(target) if !safe_targets.contains(&target) => {
                safe_targets.push(target);
            }
            RemoteTargetState::Safe(_) | RemoteTargetState::None => {}
        }
    }
    if safe_targets.is_empty() {
        RemoteTargetState::None
    } else {
        RemoteTargetState::Safe(safe_targets.join(", "))
    }
}

pub struct PowerShellAdapter {
    inner: TerminalAdapter,
}

impl PowerShellAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemFileProbe),
            Arc::new(SystemAppProbe),
        )
    }

    pub fn new(
        launcher: Arc<dyn ProcessLauncher>,
        files: Arc<dyn FileProbe>,
        apps: Arc<dyn AppProbe>,
    ) -> Self {
        Self {
            inner: TerminalAdapter::new(TerminalApp::PowerShell, launcher, files, apps),
        }
    }
}

impl RestoreAdapter for PowerShellAdapter {
    fn adapter_id(&self) -> &str {
        self.inner.app.adapter_id()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        self.inner.can_handle(observation)
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.inner.preview(observation)
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.execute(item)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.verify(item)
    }
}

pub struct WindowsTerminalAdapter {
    inner: TerminalAdapter,
}

impl WindowsTerminalAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemFileProbe),
            Arc::new(SystemAppProbe),
        )
    }

    pub fn new(
        launcher: Arc<dyn ProcessLauncher>,
        files: Arc<dyn FileProbe>,
        apps: Arc<dyn AppProbe>,
    ) -> Self {
        Self {
            inner: TerminalAdapter::new(TerminalApp::WindowsTerminal, launcher, files, apps),
        }
    }
}

impl RestoreAdapter for WindowsTerminalAdapter {
    fn adapter_id(&self) -> &str {
        self.inner.app.adapter_id()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        self.inner.can_handle(observation)
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.inner.preview(observation)
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.execute(item)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.verify(item)
    }
}

pub struct WslAdapter {
    inner: TerminalAdapter,
}

impl WslAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemFileProbe),
            Arc::new(SystemAppProbe),
        )
    }

    pub fn new(
        launcher: Arc<dyn ProcessLauncher>,
        files: Arc<dyn FileProbe>,
        apps: Arc<dyn AppProbe>,
    ) -> Self {
        Self {
            inner: TerminalAdapter::new(TerminalApp::Wsl, launcher, files, apps),
        }
    }
}

impl RestoreAdapter for WslAdapter {
    fn adapter_id(&self) -> &str {
        self.inner.app.adapter_id()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        self.inner.can_handle(observation)
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.inner.preview(observation)
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.execute(item)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.verify(item)
    }
}

pub struct TabbyAdapter {
    inner: TerminalAdapter,
}

impl TabbyAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemFileProbe),
            Arc::new(SystemAppProbe),
        )
    }

    pub fn new(
        launcher: Arc<dyn ProcessLauncher>,
        files: Arc<dyn FileProbe>,
        apps: Arc<dyn AppProbe>,
    ) -> Self {
        Self {
            inner: TerminalAdapter::new(TerminalApp::Tabby, launcher, files, apps),
        }
    }
}

impl RestoreAdapter for TabbyAdapter {
    fn adapter_id(&self) -> &str {
        self.inner.app.adapter_id()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        self.inner.can_handle(observation)
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.inner.preview(observation)
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.execute(item)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.verify(item)
    }
}

pub struct PebrelAdapter {
    inner: TerminalAdapter,
}

impl PebrelAdapter {
    pub fn system() -> Self {
        Self::new(
            Arc::new(SystemProcessLauncher),
            Arc::new(SystemFileProbe),
            Arc::new(SystemAppProbe),
        )
    }

    pub fn new(
        launcher: Arc<dyn ProcessLauncher>,
        files: Arc<dyn FileProbe>,
        apps: Arc<dyn AppProbe>,
    ) -> Self {
        Self {
            inner: TerminalAdapter::new(TerminalApp::Pebrel, launcher, files, apps),
        }
    }
}

impl RestoreAdapter for PebrelAdapter {
    fn adapter_id(&self) -> &str {
        self.inner.app.adapter_id()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        self.inner.can_handle(observation)
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        self.inner.preview(observation)
    }

    fn execute(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.execute(item)
    }

    fn verify(&self, item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        self.inner.verify(item)
    }
}

fn is_valid_wsl_distro(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && !raw.starts_with('-')
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn is_safe_wsl_posix_path(raw: &str) -> bool {
    raw.starts_with('/')
        && raw.len() <= 512
        && !raw.chars().any(char::is_control)
        && !raw.split('/').any(|segment| segment == "..")
}

fn json_string(value: &Value, keys: &[&str]) -> Option<String> {
    let object = value.as_object()?;
    for key in keys {
        if let Some(text) = object.get(*key).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return Some(text.to_owned());
            }
        }
    }
    None
}

impl TerminalAdapter {
    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        let item_id = format!("{}:{}", self.app.adapter_id(), observation.id);
        let title = observation
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| format!("{} working directory", self.app.display_name()));
        if !self.can_handle(observation) {
            self.remove_prepared(&item_id);
            return Ok(unavailable_item(
                item_id,
                observation,
                self.app,
                title,
                "This observation is not a supported terminal working-directory target.",
            ));
        }
        let restore = observation
            .restore
            .as_ref()
            .expect("can_handle checked restore");
        let Some(cwd) = extract_cwd(observation, restore) else {
            self.remove_prepared(&item_id);
            return Ok(unavailable_item(
                item_id,
                observation,
                self.app,
                title,
                "No usable working directory was recorded.",
            ));
        };
        if cwd.chars().any(char::is_control) {
            self.remove_prepared(&item_id);
            return Ok(unavailable_item(
                item_id,
                observation,
                self.app,
                title,
                "The recorded working directory contains invalid control characters.",
            ));
        }
        let distro = if self.app == TerminalApp::Wsl {
            match json_string(&restore.metadata, &["distro", "distribution"])
                .or_else(|| json_string(&observation.payload, &["distro", "distribution"]))
            {
                Some(raw) if is_valid_wsl_distro(raw.trim()) => Some(raw.trim().to_owned()),
                Some(_) => {
                    self.remove_prepared(&item_id);
                    return Ok(unavailable_item(
                        item_id,
                        observation,
                        self.app,
                        title,
                        "The recorded WSL distribution name failed validation.",
                    ));
                }
                None => None,
            }
        } else {
            None
        };
        let (cwd_available, cwd_state) =
            if self.app == TerminalApp::Wsl && is_safe_wsl_posix_path(&cwd) {
                (true, "available (wsl path)")
            } else {
                match self.files.metadata(Path::new(&cwd)) {
                    Ok(metadata) if metadata.exists && metadata.is_dir => (true, "available"),
                    Ok(metadata) if !metadata.exists => (false, "missing"),
                    Ok(_) => (false, "not a directory"),
                    Err(_) => (false, "could not be verified"),
                }
            };
        let app_id = self.app.adapter_id();
        let app_probe = self.apps.probe(app_id);
        let (app_available, app_state, executable) = match &app_probe {
            Ok(info) if info.installed => {
                let executable = info
                    .executable
                    .clone()
                    .unwrap_or_else(|| PathBuf::from(executable_name(app_id)));
                (
                    true,
                    format!(
                        "{} {}",
                        self.app.display_name(),
                        info.version.as_deref().unwrap_or("(version unknown)")
                    ),
                    Some(executable),
                )
            }
            Ok(_) => (
                false,
                format!("{} (not installed)", self.app.display_name()),
                None,
            ),
            Err(_) => (
                false,
                format!("{} (availability probe failed)", self.app.display_name()),
                None,
            ),
        };
        let remote = extract_remote_target(restore, &observation.payload);
        if remote != RemoteTargetState::None {
            self.remove_prepared(&item_id);
            let (remote_text, reason) = match remote {
                RemoteTargetState::Safe(target) => (
                    target,
                    "Remote target is shown for reference only; ThenDock will not reconnect, launch a local shell for it, or replay commands.".to_owned(),
                ),
                RemoteTargetState::Withheld => (
                    "[withheld: credential-like metadata]".to_owned(),
                    "Remote target metadata contains credential-like content and was withheld. ThenDock will not reconnect or launch a process.".to_owned(),
                ),
                RemoteTargetState::Invalid => (
                    "[withheld: unsupported remote metadata]".to_owned(),
                    "Remote target metadata is present in an unsupported form and was withheld. ThenDock will not reconnect or launch a process.".to_owned(),
                ),
                RemoteTargetState::None => unreachable!(),
            };
            return Ok(RestorePlanItem {
                id: item_id,
                observation_id: observation.id.clone(),
                adapter_id: app_id.to_owned(),
                title,
                source_kind: SourceKind::Terminal,
                disposition: RestoreDisposition::ViewOnly,
                reason: Some(reason),
                proposed_action: "No automatic action; remote targets are view-only and never reconnect.".to_owned(),
                current_state: Some(format!(
                    "Working directory: {cwd} ({cwd_state}); Remote target: {remote_text}; Application: {app_state}"
                )),
                version_diff: None,
            });
        }
        if !cwd_available || !app_available {
            self.remove_prepared(&item_id);
            let mut reasons = Vec::new();
            if !cwd_available {
                reasons.push(format!("working directory is {cwd_state}"));
            }
            if !app_available {
                reasons.push(format!(
                    "{} availability is {app_state}",
                    self.app.display_name()
                ));
            }
            return Ok(RestorePlanItem {
                id: item_id,
                observation_id: observation.id.clone(),
                adapter_id: app_id.to_owned(),
                title,
                source_kind: SourceKind::Terminal,
                disposition: RestoreDisposition::Unavailable,
                reason: Some(format!("Unavailable: {}.", reasons.join("; "))),
                proposed_action: "No action; no process will be launched.".to_owned(),
                current_state: Some(format!(
                    "Working directory: {cwd} ({cwd_state}); Remote target: none; Application: {app_state}"
                )),
                version_diff: None,
            });
        }
        self.store_prepared(
            &item_id,
            PreparedTerminalAction {
                observation_id: observation.id.clone(),
                executable: executable.expect("available app has executable"),
                cwd: PathBuf::from(&cwd),
                distro,
            },
        );
        Ok(RestorePlanItem {
            id: item_id,
            observation_id: observation.id.clone(),
            adapter_id: app_id.to_owned(),
            title,
            source_kind: SourceKind::Terminal,
            disposition: RestoreDisposition::Reopenable,
            reason: None,
            proposed_action: format!(
                "After confirmation, open local working directory {cwd} in {}.",
                self.app.display_name()
            ),
            current_state: Some(format!(
                "Working directory: {cwd} (available); Remote target: none; Application: {app_state}"
            )),
            version_diff: None,
        })
    }
}

#[cfg(test)]
mod activity_restore_tests {
    use super::*;
    use chrono::Utc;
    use thendock_core::{Capabilities, RestoreTarget, SourceRef};

    #[test]
    fn terminal_adapter_accepts_activity_observations_with_directory_target() {
        let now = Utc::now();
        let obs = Observation {
            id: "act-term-1".into(),
            device_id: "device-synthetic".into(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: "window:exe:c:/wt/wt.exe".into(),
            observed_at: now,
            recorded_at: now,
            capabilities: Capabilities::view_only(),
            title: Some("Terminal".into()),
            app: Some("WindowsTerminal".into()),
            project: None,
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: Some(RestoreTarget {
                kind: "directory".into(),
                value: r"C:\work\proj".into(),
                app: Some("windows-terminal".into()),
                ..RestoreTarget::default()
            }),
            payload: serde_json::json!({}),
        };
        assert!(WindowsTerminalAdapter::system().can_handle(&obs));
        let mut no_restore = obs.clone();
        no_restore.restore = None;
        assert!(!WindowsTerminalAdapter::system().can_handle(&no_restore));
    }
}
