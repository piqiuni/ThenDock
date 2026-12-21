use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::report::DataOrigin;
use crate::ResourceModule;
use crate::{ResourceError, ResourceResult};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleOperation {
    Install,
    Update,
    Enable,
    Disable,
    Uninstall,
    RevokePermission,
}

impl LifecycleOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Uninstall => "uninstall",
            Self::RevokePermission => "revoke_permission",
        }
    }

    fn is_cleanup(self) -> bool {
        matches!(
            self,
            Self::Disable | Self::Uninstall | Self::RevokePermission
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModuleResources {
    pub listeners: usize,
    pub cache_bytes: u64,
    pub model_loaded: bool,
    pub running_jobs: usize,
    pub private_working_set_mb: f64,
    #[serde(default)]
    pub cpu_pct: f64,
    #[serde(default)]
    pub threads: usize,
    #[serde(default)]
    pub handles: usize,
    #[serde(default)]
    pub disk_write_bytes: u64,
    #[serde(default)]
    pub buffered_bytes: u64,
}

impl ModuleResources {
    pub fn is_released(&self) -> bool {
        self.listeners == 0
            && self.cache_bytes == 0
            && !self.model_loaded
            && self.running_jobs == 0
            && self.private_working_set_mb.is_finite()
            && self.private_working_set_mb >= 0.0
            && self.private_working_set_mb <= f64::EPSILON
            && self.cpu_pct.is_finite()
            && self.cpu_pct >= 0.0
            && self.cpu_pct <= f64::EPSILON
            && self.threads == 0
            && self.handles == 0
            && self.disk_write_bytes == 0
            && self.buffered_bytes == 0
    }

    fn add_assign(&mut self, other: &Self) {
        self.listeners = self.listeners.saturating_add(other.listeners);
        self.cache_bytes = self.cache_bytes.saturating_add(other.cache_bytes);
        self.model_loaded |= other.model_loaded;
        self.running_jobs = self.running_jobs.saturating_add(other.running_jobs);
        self.private_working_set_mb += other.private_working_set_mb;
        self.cpu_pct += other.cpu_pct;
        self.threads = self.threads.saturating_add(other.threads);
        self.handles = self.handles.saturating_add(other.handles);
        self.disk_write_bytes = self.disk_write_bytes.saturating_add(other.disk_write_bytes);
        self.buffered_bytes = self.buffered_bytes.saturating_add(other.buffered_bytes);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModuleSnapshot {
    pub id: String,
    pub version: String,
    pub installed: bool,
    pub enabled: bool,
    pub permission_granted: bool,
    pub resources: ModuleResources,
}

pub trait ManagedModule: Send {
    fn id(&self) -> &str;
    fn version(&self) -> &str;
    fn installed(&self) -> bool;
    fn enabled(&self) -> bool;
    fn permission_granted(&self) -> bool;
    fn resources(&self) -> ModuleResources;
    fn install(&mut self) -> ResourceResult<()>;
    fn update(&mut self, version: &str) -> ResourceResult<()>;
    fn enable(&mut self) -> ResourceResult<()>;
    fn disable(&mut self) -> ResourceResult<()>;
    fn uninstall(&mut self) -> ResourceResult<()>;
    fn revoke_permission(&mut self) -> ResourceResult<()>;
    /// Best-effort cleanup invoked by the manager after disable, uninstall or
    /// revocation. Implementations must stop all runtime activity.
    fn release_resources(&mut self);
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModuleActionOutcome {
    pub module_id: String,
    pub operation: LifecycleOperation,
    pub success: bool,
    pub cancelled_jobs: usize,
    pub listeners_stopped: usize,
    pub cache_bytes_released: u64,
    pub model_unloaded: bool,
    pub resources_after: ModuleResources,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Deterministic in-memory module used by tests and harnesses. It models the
/// observable resources that an adapter, model worker or OCR worker owns.
#[derive(Debug, Clone)]
pub struct FakeModule {
    id: String,
    version: String,
    installed: bool,
    enabled: bool,
    permission_granted: bool,
    enabled_resources: ModuleResources,
    resources: ModuleResources,
    failures: BTreeMap<LifecycleOperation, String>,
}

impl FakeModule {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            version: "0.1.0".to_owned(),
            installed: false,
            enabled: false,
            permission_granted: true,
            enabled_resources: ModuleResources {
                listeners: 1,
                cache_bytes: 8 * 1024 * 1024,
                model_loaded: true,
                running_jobs: 1,
                private_working_set_mb: 24.0,
                cpu_pct: 0.5,
                threads: 2,
                handles: 16,
                disk_write_bytes: 4096,
                buffered_bytes: 1024,
            },
            resources: ModuleResources::default(),
            failures: BTreeMap::new(),
        }
    }

    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }

    pub fn with_installed(mut self) -> Self {
        self.installed = true;
        self
    }

    pub fn with_enabled(mut self) -> Self {
        self.installed = true;
        self.enabled = true;
        self.resources = self.enabled_resources.clone();
        self
    }

    pub fn with_permission(mut self, granted: bool) -> Self {
        self.permission_granted = granted;
        self
    }

    pub fn with_resources(mut self, resources: ModuleResources) -> Self {
        self.enabled_resources = resources;
        self
    }

    pub fn with_failure(
        mut self,
        operation: LifecycleOperation,
        message: impl Into<String>,
    ) -> Self {
        self.failures.insert(operation, message.into());
        self
    }

    pub fn snapshot(&self) -> ModuleSnapshot {
        ModuleSnapshot {
            id: self.id.clone(),
            version: self.version.clone(),
            installed: self.installed,
            enabled: self.enabled,
            permission_granted: self.permission_granted,
            resources: self.resources.clone(),
        }
    }

    fn check_failure(&self, operation: LifecycleOperation) -> ResourceResult<()> {
        if let Some(message) = self.failures.get(&operation) {
            return Err(ResourceError::ModuleOperation {
                module: self.id.clone(),
                operation: operation.as_str().to_owned(),
                message: message.clone(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModuleLifecyclePhase {
    ClosedBaseline,
    Enabled,
    Stable,
    Disabled,
    RepeatCycle,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModuleResourceObservation {
    pub module: ResourceModule,
    pub phase: ModuleLifecyclePhase,
    pub data_origin: DataOrigin,
    pub private_working_set_mb: f64,
    pub cpu_pct: f64,
    pub threads: usize,
    pub handles: usize,
    pub listeners: usize,
    pub disk_write_bytes: u64,
    pub buffered_bytes: u64,
    pub resumed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreturned_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModuleLifecycleReport {
    pub schema_version: u32,
    pub module: ResourceModule,
    pub observations: Vec<ModuleResourceObservation>,
    pub passed: bool,
    pub limitations: Vec<String>,
}

impl ModuleLifecycleReport {
    pub fn evaluate(
        module: ResourceModule,
        origin: DataOrigin,
        observations: Vec<ModuleResourceObservation>,
    ) -> Self {
        let required = [
            ModuleLifecyclePhase::ClosedBaseline,
            ModuleLifecyclePhase::Enabled,
            ModuleLifecyclePhase::Stable,
            ModuleLifecyclePhase::Disabled,
            ModuleLifecyclePhase::RepeatCycle,
        ];
        let mut passed = required
            .iter()
            .all(|phase| observations.iter().any(|sample| sample.phase == *phase));
        for sample in &observations {
            let valid_numbers = sample.private_working_set_mb.is_finite()
                && sample.private_working_set_mb >= 0.0
                && sample.cpu_pct.is_finite()
                && sample.cpu_pct >= 0.0;
            let released = sample.private_working_set_mb <= f64::EPSILON
                && sample.cpu_pct <= f64::EPSILON
                && sample.threads == 0
                && sample.handles == 0
                && sample.listeners == 0
                && sample.disk_write_bytes == 0
                && sample.buffered_bytes == 0;
            if !valid_numbers {
                passed = false;
            }
            if matches!(
                sample.phase,
                ModuleLifecyclePhase::Enabled | ModuleLifecyclePhase::Stable
            ) && !sample.resumed
            {
                passed = false;
            }
            if matches!(
                sample.phase,
                ModuleLifecyclePhase::ClosedBaseline
                    | ModuleLifecyclePhase::Disabled
                    | ModuleLifecyclePhase::RepeatCycle
            ) && (!released || sample.resumed)
            {
                passed = false;
            }
        }
        let mut limitations = vec![
            "Process-tree samples use private working set, normalized CPU, thread/handle counts, listener ownership, write-I/O deltas and buffered bytes; short-lived work between samples can be missed."
                .to_owned(),
        ];
        if origin == DataOrigin::Synthetic {
            limitations.push(
                "Synthetic module observations validate the lifecycle/report contract and are not Windows resource measurements."
                    .to_owned(),
            );
        }
        Self {
            schema_version: 1,
            module,
            observations,
            passed,
            limitations,
        }
    }
}

impl ManagedModule for FakeModule {
    fn id(&self) -> &str {
        &self.id
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn installed(&self) -> bool {
        self.installed
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    fn permission_granted(&self) -> bool {
        self.permission_granted
    }

    fn resources(&self) -> ModuleResources {
        self.resources.clone()
    }

    fn install(&mut self) -> ResourceResult<()> {
        self.check_failure(LifecycleOperation::Install)?;
        self.installed = true;
        Ok(())
    }

    fn update(&mut self, version: &str) -> ResourceResult<()> {
        self.check_failure(LifecycleOperation::Update)?;
        if version.trim().is_empty() {
            return Err(ResourceError::InvalidInput(
                "module version cannot be empty".to_owned(),
            ));
        }
        if !self.installed {
            return Err(ResourceError::InvalidState(format!(
                "module `{}` must be installed before update",
                self.id
            )));
        }
        self.version = version.to_owned();
        Ok(())
    }

    fn enable(&mut self) -> ResourceResult<()> {
        self.check_failure(LifecycleOperation::Enable)?;
        if !self.installed {
            return Err(ResourceError::InvalidState(format!(
                "module `{}` is not installed",
                self.id
            )));
        }
        if !self.permission_granted {
            return Err(ResourceError::InvalidState(format!(
                "module `{}` permission has been revoked",
                self.id
            )));
        }
        self.enabled = true;
        self.resources = self.enabled_resources.clone();
        Ok(())
    }

    fn disable(&mut self) -> ResourceResult<()> {
        self.check_failure(LifecycleOperation::Disable)?;
        self.release_resources();
        Ok(())
    }

    fn uninstall(&mut self) -> ResourceResult<()> {
        self.check_failure(LifecycleOperation::Uninstall)?;
        self.installed = false;
        self.permission_granted = false;
        self.release_resources();
        Ok(())
    }

    fn revoke_permission(&mut self) -> ResourceResult<()> {
        self.check_failure(LifecycleOperation::RevokePermission)?;
        self.permission_granted = false;
        self.release_resources();
        Ok(())
    }

    fn release_resources(&mut self) {
        self.enabled = false;
        self.resources = ModuleResources::default();
    }
}

#[derive(Default)]
pub struct ModuleManager {
    modules: BTreeMap<String, Box<dyn ManagedModule>>,
    history: Vec<ModuleActionOutcome>,
}

impl ModuleManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<M>(&mut self, module: M) -> ResourceResult<()>
    where
        M: ManagedModule + 'static,
    {
        let id = module.id().trim().to_owned();
        if id.is_empty() {
            return Err(ResourceError::InvalidInput(
                "module id cannot be empty".to_owned(),
            ));
        }
        if id != module.id() {
            return Err(ResourceError::InvalidInput(
                "module id cannot have surrounding whitespace".to_owned(),
            ));
        }
        if self.modules.contains_key(&id) {
            return Err(ResourceError::InvalidInput(format!(
                "module `{id}` is already registered"
            )));
        }
        self.modules.insert(id, Box::new(module));
        Ok(())
    }

    pub fn module_ids(&self) -> Vec<String> {
        self.modules.keys().cloned().collect()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.modules.contains_key(id)
    }

    pub fn snapshot(&self, id: &str) -> Option<ModuleSnapshot> {
        self.modules
            .get(id)
            .map(|module| module_snapshot(module.as_ref()))
    }

    pub fn snapshots(&self) -> Vec<ModuleSnapshot> {
        self.modules
            .values()
            .map(|module| module_snapshot(module.as_ref()))
            .collect()
    }

    pub fn total_resources(&self) -> ModuleResources {
        let mut total = ModuleResources::default();
        for module in self.modules.values() {
            total.add_assign(&module.resources());
        }
        total
    }

    pub fn history(&self) -> &[ModuleActionOutcome] {
        &self.history
    }

    pub fn install(&mut self, id: &str) -> ResourceResult<ModuleActionOutcome> {
        self.perform(id, LifecycleOperation::Install, None)
    }

    pub fn update(&mut self, id: &str, version: &str) -> ResourceResult<ModuleActionOutcome> {
        self.perform(id, LifecycleOperation::Update, Some(version))
    }

    pub fn enable(&mut self, id: &str) -> ResourceResult<ModuleActionOutcome> {
        self.perform(id, LifecycleOperation::Enable, None)
    }

    pub fn disable(&mut self, id: &str) -> ResourceResult<ModuleActionOutcome> {
        self.perform(id, LifecycleOperation::Disable, None)
    }

    pub fn uninstall(&mut self, id: &str) -> ResourceResult<ModuleActionOutcome> {
        self.perform(id, LifecycleOperation::Uninstall, None)
    }

    pub fn revoke_permission(&mut self, id: &str) -> ResourceResult<ModuleActionOutcome> {
        self.perform(id, LifecycleOperation::RevokePermission, None)
    }

    pub fn install_all(&mut self) -> Vec<ModuleActionOutcome> {
        self.perform_all(LifecycleOperation::Install, None)
    }

    pub fn update_all(&mut self, version: &str) -> Vec<ModuleActionOutcome> {
        self.perform_all(LifecycleOperation::Update, Some(version))
    }

    pub fn enable_all(&mut self) -> Vec<ModuleActionOutcome> {
        self.perform_all(LifecycleOperation::Enable, None)
    }

    pub fn disable_all(&mut self) -> Vec<ModuleActionOutcome> {
        self.perform_all(LifecycleOperation::Disable, None)
    }

    pub fn uninstall_all(&mut self) -> Vec<ModuleActionOutcome> {
        self.perform_all(LifecycleOperation::Uninstall, None)
    }

    pub fn revoke_permissions_all(&mut self) -> Vec<ModuleActionOutcome> {
        self.perform_all(LifecycleOperation::RevokePermission, None)
    }

    fn perform_all(
        &mut self,
        operation: LifecycleOperation,
        version: Option<&str>,
    ) -> Vec<ModuleActionOutcome> {
        let ids: Vec<String> = self.modules.keys().cloned().collect();
        let mut outcomes = Vec::with_capacity(ids.len());
        for id in ids {
            if let Ok(outcome) = self.perform(&id, operation, version) {
                outcomes.push(outcome);
            }
        }
        outcomes
    }

    fn perform(
        &mut self,
        id: &str,
        operation: LifecycleOperation,
        version: Option<&str>,
    ) -> ResourceResult<ModuleActionOutcome> {
        let module = self
            .modules
            .get_mut(id)
            .ok_or_else(|| ResourceError::ModuleNotFound(id.to_owned()))?;
        let before = module.resources();
        let result = match operation {
            LifecycleOperation::Install => module.install(),
            LifecycleOperation::Update => module.update(version.unwrap_or_default()),
            LifecycleOperation::Enable => module.enable(),
            LifecycleOperation::Disable => module.disable(),
            LifecycleOperation::Uninstall => module.uninstall(),
            LifecycleOperation::RevokePermission => module.revoke_permission(),
        };
        if operation.is_cleanup() {
            module.release_resources();
        }
        let after = module.resources();
        let mut success = result.is_ok();
        let mut error = result.err().map(|error| error.to_string());
        if success && operation.is_cleanup() && !after.is_released() {
            success = false;
            error = Some("module reported success but retained runtime resources".to_owned());
        }
        if success {
            match operation {
                LifecycleOperation::Enable if !module.enabled() => {
                    success = false;
                    error = Some("module reported success but remained disabled".to_owned());
                }
                LifecycleOperation::Disable if module.enabled() => {
                    success = false;
                    error = Some("module reported success but remained enabled".to_owned());
                }
                LifecycleOperation::Uninstall if module.installed() => {
                    success = false;
                    error = Some("module reported success but remained installed".to_owned());
                }
                LifecycleOperation::RevokePermission if module.permission_granted() => {
                    success = false;
                    error =
                        Some("module reported success but permission stayed granted".to_owned());
                }
                _ => {}
            }
        }
        let outcome = ModuleActionOutcome {
            module_id: id.to_owned(),
            operation,
            success,
            cancelled_jobs: if operation.is_cleanup() {
                before.running_jobs
            } else {
                0
            },
            listeners_stopped: if operation.is_cleanup() {
                before.listeners
            } else {
                0
            },
            cache_bytes_released: if operation.is_cleanup() {
                before.cache_bytes
            } else {
                0
            },
            model_unloaded: before.model_loaded && !after.model_loaded,
            resources_after: after,
            error,
        };
        self.history.push(outcome.clone());
        Ok(outcome)
    }
}

fn module_snapshot(module: &dyn ManagedModule) -> ModuleSnapshot {
    ModuleSnapshot {
        id: module.id().to_owned(),
        version: module.version().to_owned(),
        installed: module.installed(),
        enabled: module.enabled(),
        permission_granted: module.permission_granted(),
        resources: module.resources(),
    }
}
