use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thendock_core::GapReason;

use crate::{ResourceError, ResourceResult};

pub const DEFAULT_MONTHLY_STORAGE_BYTES: u64 = 5_000_000_000;
pub const DEFAULT_DISK_RESERVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const DEFAULT_DISK_RECOVERY_MARGIN_BYTES: u64 = 1024 * 1024 * 1024;

pub type Timestamp = DateTime<Utc>;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ResourcePreset {
    PowerSaver,
    #[default]
    Balanced,
    Full,
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResourceBudgets {
    pub memory_mb: u32,
    pub cpu_idle_pct: f64,
    pub cpu_office_pct: f64,
    /// Operational definition of near-zero GPU residency: mean GPU utilization.
    pub gpu_pct: f64,
    pub monthly_storage_bytes: u64,
    pub disk_reserve_bytes: u64,
    pub disk_recovery_margin_bytes: u64,
    pub high_load_cpu_pct: f64,
    pub high_load_memory_pct: f64,
    pub recovery_cpu_pct: f64,
    pub recovery_memory_pct: f64,
    pub recovery_hold_secs: u64,
    pub battery_capture_multiplier: f64,
    pub gaming_capture_multiplier: f64,
    pub high_load_capture_multiplier: f64,
    pub budget_capture_multiplier: f64,
}

impl ResourceBudgets {
    pub fn balanced() -> Self {
        Self {
            memory_mb: 200,
            cpu_idle_pct: 0.1,
            cpu_office_pct: 1.0,
            gpu_pct: 1.0,
            monthly_storage_bytes: DEFAULT_MONTHLY_STORAGE_BYTES,
            disk_reserve_bytes: DEFAULT_DISK_RESERVE_BYTES,
            disk_recovery_margin_bytes: DEFAULT_DISK_RECOVERY_MARGIN_BYTES,
            high_load_cpu_pct: 70.0,
            high_load_memory_pct: 80.0,
            recovery_cpu_pct: 45.0,
            recovery_memory_pct: 65.0,
            recovery_hold_secs: 60,
            battery_capture_multiplier: 2.0,
            gaming_capture_multiplier: 4.0,
            high_load_capture_multiplier: 3.0,
            budget_capture_multiplier: 4.0,
        }
    }

    pub fn power_saver() -> Self {
        Self {
            memory_mb: 150,
            cpu_idle_pct: 0.05,
            cpu_office_pct: 0.5,
            gpu_pct: 0.5,
            high_load_cpu_pct: 50.0,
            high_load_memory_pct: 70.0,
            recovery_cpu_pct: 35.0,
            recovery_memory_pct: 55.0,
            battery_capture_multiplier: 3.0,
            gaming_capture_multiplier: 6.0,
            high_load_capture_multiplier: 4.0,
            budget_capture_multiplier: 6.0,
            ..Self::balanced()
        }
    }

    pub fn full() -> Self {
        Self {
            memory_mb: 512,
            cpu_idle_pct: 0.5,
            cpu_office_pct: 2.0,
            gpu_pct: 5.0,
            high_load_cpu_pct: 90.0,
            high_load_memory_pct: 92.0,
            recovery_cpu_pct: 75.0,
            recovery_memory_pct: 80.0,
            battery_capture_multiplier: 1.5,
            gaming_capture_multiplier: 2.0,
            high_load_capture_multiplier: 1.5,
            budget_capture_multiplier: 2.0,
            ..Self::balanced()
        }
    }

    pub fn validate(&self) -> ResourceResult<()> {
        let finite_non_negative = [
            ("cpu_idle_pct", self.cpu_idle_pct),
            ("cpu_office_pct", self.cpu_office_pct),
            ("gpu_pct", self.gpu_pct),
            ("high_load_cpu_pct", self.high_load_cpu_pct),
            ("high_load_memory_pct", self.high_load_memory_pct),
            ("recovery_cpu_pct", self.recovery_cpu_pct),
            ("recovery_memory_pct", self.recovery_memory_pct),
        ];
        for (name, value) in finite_non_negative {
            if !value.is_finite() || value < 0.0 {
                return Err(ResourceError::InvalidInput(format!(
                    "{name} must be finite and non-negative"
                )));
            }
        }
        let bounded_percentages = [
            ("cpu_idle_pct", self.cpu_idle_pct),
            ("cpu_office_pct", self.cpu_office_pct),
            ("gpu_pct", self.gpu_pct),
            ("high_load_cpu_pct", self.high_load_cpu_pct),
            ("high_load_memory_pct", self.high_load_memory_pct),
            ("recovery_cpu_pct", self.recovery_cpu_pct),
            ("recovery_memory_pct", self.recovery_memory_pct),
        ];
        for (name, value) in bounded_percentages {
            if value > 100.0 {
                return Err(ResourceError::InvalidInput(format!(
                    "{name} must not exceed 100"
                )));
            }
        }
        let multipliers = [
            (
                "battery_capture_multiplier",
                self.battery_capture_multiplier,
            ),
            ("gaming_capture_multiplier", self.gaming_capture_multiplier),
            (
                "high_load_capture_multiplier",
                self.high_load_capture_multiplier,
            ),
            ("budget_capture_multiplier", self.budget_capture_multiplier),
        ];
        for (name, value) in multipliers {
            if !value.is_finite() || value < 0.1 {
                return Err(ResourceError::InvalidInput(format!(
                    "{name} must be finite and at least 0.1"
                )));
            }
        }
        if self.memory_mb == 0 || self.monthly_storage_bytes == 0 || self.disk_reserve_bytes == 0 {
            return Err(ResourceError::InvalidInput(
                "memory, storage and disk-reserve budgets must be positive".to_owned(),
            ));
        }
        if self.high_load_cpu_pct <= self.recovery_cpu_pct
            || self.high_load_memory_pct <= self.recovery_memory_pct
        {
            return Err(ResourceError::InvalidInput(
                "entry thresholds must be strictly higher than recovery thresholds".to_owned(),
            ));
        }
        if self.recovery_hold_secs > (i64::MAX as u64 / 1000) {
            return Err(ResourceError::InvalidInput(
                "recovery_hold_secs is too large".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResourcePolicy {
    pub preset: ResourcePreset,
    pub base_capture_interval_multiplier: f64,
    pub budgets: ResourceBudgets,
}

impl Default for ResourcePolicy {
    fn default() -> Self {
        Self::balanced()
    }
}

impl ResourcePolicy {
    pub fn power_saver() -> Self {
        Self {
            preset: ResourcePreset::PowerSaver,
            base_capture_interval_multiplier: 2.0,
            budgets: ResourceBudgets::power_saver(),
        }
    }

    pub fn balanced() -> Self {
        Self {
            preset: ResourcePreset::Balanced,
            base_capture_interval_multiplier: 1.0,
            budgets: ResourceBudgets::balanced(),
        }
    }

    pub fn full() -> Self {
        Self {
            preset: ResourcePreset::Full,
            base_capture_interval_multiplier: 0.5,
            budgets: ResourceBudgets::full(),
        }
    }

    pub fn custom(budgets: ResourceBudgets) -> Self {
        Self {
            preset: ResourcePreset::Custom,
            base_capture_interval_multiplier: 1.0,
            budgets,
        }
    }

    pub fn validate(&self) -> ResourceResult<()> {
        if !self.base_capture_interval_multiplier.is_finite()
            || self.base_capture_interval_multiplier < 0.1
        {
            return Err(ResourceError::InvalidInput(
                "base_capture_interval_multiplier must be finite and at least 0.1".to_owned(),
            ));
        }
        self.budgets.validate()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ResourceModule {
    Activity,
    ScreenCapture,
    Ocr,
    Indexing,
    Compression,
    AgentAdapters,
    RestoreAdapters,
    Mcp,
}

impl ResourceModule {
    pub const ALL: [Self; 8] = [
        Self::Activity,
        Self::ScreenCapture,
        Self::Ocr,
        Self::Indexing,
        Self::Compression,
        Self::AgentAdapters,
        Self::RestoreAdapters,
        Self::Mcp,
    ];

    pub fn parse(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "activity" => Some(Self::Activity),
            "screen_capture" | "capture" | "screen" => Some(Self::ScreenCapture),
            "ocr" => Some(Self::Ocr),
            "indexing" => Some(Self::Indexing),
            "compression" => Some(Self::Compression),
            "agent_adapters" | "agents" => Some(Self::AgentAdapters),
            "restore_adapters" | "restore" => Some(Self::RestoreAdapters),
            "mcp" => Some(Self::Mcp),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Activity => "activity",
            Self::ScreenCapture => "screen_capture",
            Self::Ocr => "ocr",
            Self::Indexing => "indexing",
            Self::Compression => "compression",
            Self::AgentAdapters => "agent_adapters",
            Self::RestoreAdapters => "restore_adapters",
            Self::Mcp => "mcp",
        }
    }

    pub const fn dependencies(self) -> &'static [Self] {
        match self {
            // Capture needs a live, privacy-aware activity inventory. Keeping
            // this dependency explicit prevents a capture-only configuration
            // from bypassing window, lock and exclusion checks.
            Self::ScreenCapture => &[Self::Activity],
            _ => &[],
        }
    }

    /// OCR is off by default, as required by the product contract.
    pub fn default_user_enabled() -> BTreeSet<Self> {
        [
            Self::Activity,
            Self::ScreenCapture,
            Self::Indexing,
            Self::Compression,
            Self::AgentAdapters,
            Self::RestoreAdapters,
            Self::Mcp,
        ]
        .into_iter()
        .collect()
    }

    pub fn effective_with_dependencies(
        requested: &BTreeSet<Self>,
    ) -> (BTreeSet<Self>, BTreeMap<Self, Vec<Self>>) {
        let mut effective = requested.clone();
        let mut blocked = BTreeMap::new();
        loop {
            let mut changed = false;
            for module in requested {
                if !effective.contains(module) {
                    continue;
                }
                let missing: Vec<Self> = module
                    .dependencies()
                    .iter()
                    .copied()
                    .filter(|dependency| !effective.contains(dependency))
                    .collect();
                if !missing.is_empty() {
                    effective.remove(module);
                    blocked.insert(*module, missing);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        (effective, blocked)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResourceSignals {
    pub at: Timestamp,
    pub on_battery: bool,
    pub cpu_load_pct: f64,
    pub memory_pressure_pct: f64,
    pub gaming: bool,
    pub presentation: bool,
    pub disk_free_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected_monthly_storage_bytes: Option<u64>,
}

impl ResourceSignals {
    pub fn healthy(at: Timestamp, disk_free_bytes: u64) -> Self {
        Self {
            at,
            on_battery: false,
            cpu_load_pct: 10.0,
            memory_pressure_pct: 35.0,
            gaming: false,
            presentation: false,
            disk_free_bytes,
            projected_monthly_storage_bytes: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum DegradationTrigger {
    Battery,
    HighLoad,
    Gaming,
    Presentation,
    LowDisk,
    MonthlyStorageBudget,
}

impl DegradationTrigger {
    pub const ALL: [Self; 6] = [
        Self::Battery,
        Self::HighLoad,
        Self::Gaming,
        Self::Presentation,
        Self::LowDisk,
        Self::MonthlyStorageBudget,
    ];

    pub fn gap_reason(self) -> GapReason {
        match self {
            Self::Battery => GapReason::Battery,
            Self::HighLoad => GapReason::HighLoad,
            Self::Gaming => GapReason::Gaming,
            Self::Presentation => GapReason::Presentation,
            Self::LowDisk | Self::MonthlyStorageBudget => GapReason::Budget,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GovernanceDecision {
    pub evaluated_at: Timestamp,
    pub policy_preset: ResourcePreset,
    pub capture_allowed: bool,
    pub capture_reduced: bool,
    pub capture_interval_multiplier: f64,
    pub defer_ocr: bool,
    pub defer_indexing: bool,
    pub defer_compression: bool,
    pub user_enabled_modules: BTreeSet<ResourceModule>,
    pub effective_modules: BTreeSet<ResourceModule>,
    #[serde(default)]
    pub dependency_blocked_modules: BTreeMap<ResourceModule, Vec<ResourceModule>>,
    pub degraded: bool,
    pub triggers: Vec<DegradationTrigger>,
    pub reasons: Vec<GapReason>,
    pub low_disk: bool,
    pub monthly_budget_exceeded: bool,
    pub recovery_pending: bool,
    pub recovery_hold_remaining_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModuleBlockReason {
    UserDisabled,
    DependencyDisabled { dependencies: Vec<ResourceModule> },
    PolicyDeferred { triggers: Vec<DegradationTrigger> },
    ConfigurationUnavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModuleAvailability {
    pub module: ResourceModule,
    pub allowed: bool,
    #[serde(default)]
    pub reasons: Vec<ModuleBlockReason>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModuleStateSnapshot {
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub config_revision: String,
    #[serde(default)]
    pub configured_modules: BTreeSet<ResourceModule>,
    #[serde(default)]
    pub effective_modules: BTreeSet<ResourceModule>,
    #[serde(default)]
    pub dependency_blocked_modules: BTreeMap<ResourceModule, Vec<ResourceModule>>,
    #[serde(default)]
    pub triggers: Vec<DegradationTrigger>,
    #[serde(default)]
    pub fail_closed: bool,
    #[serde(default)]
    pub capture_interval_scale_millis: u32,
}

impl ModuleStateSnapshot {
    pub fn capture_interval_multiplier(&self) -> f64 {
        if self.capture_interval_scale_millis == 0 {
            1.0
        } else {
            f64::from(self.capture_interval_scale_millis) / 1000.0
        }
    }

    pub fn availability(&self, module: ResourceModule) -> ModuleAvailability {
        let mut reasons = Vec::new();
        if self.fail_closed {
            reasons.push(ModuleBlockReason::ConfigurationUnavailable);
        }
        if !self.configured_modules.contains(&module) {
            reasons.push(ModuleBlockReason::UserDisabled);
        }
        if let Some(dependencies) = self.dependency_blocked_modules.get(&module) {
            reasons.push(ModuleBlockReason::DependencyDisabled {
                dependencies: dependencies.clone(),
            });
        } else if !self.effective_modules.contains(&module)
            && !self.triggers.is_empty()
            && self.configured_modules.contains(&module)
        {
            reasons.push(ModuleBlockReason::PolicyDeferred {
                triggers: self.triggers.clone(),
            });
        }
        ModuleAvailability {
            module,
            allowed: reasons.is_empty() && self.effective_modules.contains(&module),
            reasons,
        }
    }
}

/// Shared, thread-safe resource interface consumed by the runtime scheduler
/// and on-demand workers such as OCR. An implementation must fail closed if
/// persistent module configuration cannot be read.
pub trait ModuleStateSource: Send + Sync {
    fn snapshot(&self) -> ModuleStateSnapshot;

    fn availability(&self, module: ResourceModule) -> ModuleAvailability {
        self.snapshot().availability(module)
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveTriggerState {
    #[allow(dead_code)]
    since: Timestamp,
    recovery_since: Option<Timestamp>,
}

#[derive(Debug, Clone)]
pub struct ResourceGovernor {
    policy: ResourcePolicy,
    user_enabled_modules: BTreeSet<ResourceModule>,
    active: BTreeMap<DegradationTrigger, ActiveTriggerState>,
    last_evaluated_at: Option<Timestamp>,
    last_decision: Option<GovernanceDecision>,
}

impl ResourceGovernor {
    pub fn new(policy: ResourcePolicy) -> Self {
        debug_assert!(policy.validate().is_ok());
        Self {
            policy,
            user_enabled_modules: ResourceModule::default_user_enabled(),
            active: BTreeMap::new(),
            last_evaluated_at: None,
            last_decision: None,
        }
    }

    pub fn try_new(policy: ResourcePolicy) -> ResourceResult<Self> {
        policy.validate()?;
        Ok(Self::new(policy))
    }

    pub fn policy(&self) -> &ResourcePolicy {
        &self.policy
    }

    pub fn set_policy(&mut self, policy: ResourcePolicy) -> ResourceResult<()> {
        policy.validate()?;
        self.policy = policy;
        Ok(())
    }

    pub fn user_enabled_modules(&self) -> &BTreeSet<ResourceModule> {
        &self.user_enabled_modules
    }

    pub fn set_user_enabled_modules<I>(&mut self, modules: I)
    where
        I: IntoIterator<Item = ResourceModule>,
    {
        self.user_enabled_modules = modules.into_iter().collect();
    }

    pub fn set_module_enabled(&mut self, module: ResourceModule, enabled: bool) {
        if enabled {
            self.user_enabled_modules.insert(module);
        } else {
            self.user_enabled_modules.remove(&module);
        }
    }

    pub fn is_user_module_enabled(&self, module: ResourceModule) -> bool {
        self.user_enabled_modules.contains(&module)
    }

    pub fn last_decision(&self) -> Option<&GovernanceDecision> {
        self.last_decision.as_ref()
    }

    pub fn evaluate(&mut self, signals: &ResourceSignals) -> GovernanceDecision {
        let budgets = self.policy.budgets.clone();
        let base_multiplier = self.policy.base_capture_interval_multiplier;
        let preset = self.policy.preset;
        // A backwards clock cannot advance a recovery timer.
        let at = match self.last_evaluated_at {
            Some(last) if signals.at < last => last,
            _ => signals.at,
        };
        let cpu = normalized_load(signals.cpu_load_pct);
        let memory = normalized_load(signals.memory_pressure_pct);
        let disk_recovery_at = budgets
            .disk_reserve_bytes
            .saturating_add(budgets.disk_recovery_margin_bytes);
        let entry = |trigger| match trigger {
            DegradationTrigger::Battery => signals.on_battery,
            DegradationTrigger::HighLoad => {
                cpu >= budgets.high_load_cpu_pct || memory >= budgets.high_load_memory_pct
            }
            DegradationTrigger::Gaming => signals.gaming,
            DegradationTrigger::Presentation => signals.presentation,
            DegradationTrigger::LowDisk => signals.disk_free_bytes < budgets.disk_reserve_bytes,
            DegradationTrigger::MonthlyStorageBudget => signals
                .projected_monthly_storage_bytes
                .is_some_and(|bytes| bytes > budgets.monthly_storage_bytes),
        };
        let recovery = |trigger| match trigger {
            DegradationTrigger::Battery => !signals.on_battery,
            DegradationTrigger::HighLoad => {
                cpu <= budgets.recovery_cpu_pct && memory <= budgets.recovery_memory_pct
            }
            DegradationTrigger::Gaming => !signals.gaming,
            DegradationTrigger::Presentation => !signals.presentation,
            DegradationTrigger::LowDisk => signals.disk_free_bytes >= disk_recovery_at,
            DegradationTrigger::MonthlyStorageBudget => signals
                .projected_monthly_storage_bytes
                .map_or(true, |bytes| bytes <= budgets.monthly_storage_bytes),
        };
        let mut to_remove = Vec::new();
        let hold_ms = budgets.recovery_hold_secs.saturating_mul(1000) as i64;
        for trigger in DegradationTrigger::ALL {
            if entry(trigger) {
                let state = self.active.entry(trigger).or_insert(ActiveTriggerState {
                    since: at,
                    recovery_since: None,
                });
                state.recovery_since = None;
            } else if let Some(state) = self.active.get_mut(&trigger) {
                if recovery(trigger) {
                    let since = *state.recovery_since.get_or_insert(at);
                    let elapsed_ms = at.signed_duration_since(since).num_milliseconds();
                    if elapsed_ms >= hold_ms {
                        to_remove.push(trigger);
                    }
                } else {
                    state.recovery_since = None;
                }
            }
        }
        for trigger in to_remove {
            self.active.remove(&trigger);
        }
        let mut recovery_pending = false;
        let mut remaining_secs: Option<u64> = None;
        for state in self.active.values() {
            if let Some(since) = state.recovery_since {
                recovery_pending = true;
                let elapsed_ms = at.signed_duration_since(since).num_milliseconds().max(0);
                let remaining_ms = (hold_ms - elapsed_ms).max(0);
                let secs = ((remaining_ms + 999) / 1000) as u64;
                remaining_secs = Some(remaining_secs.map_or(secs, |current| current.min(secs)));
            }
        }
        let triggers: Vec<_> = self.active.keys().copied().collect();
        let low_disk = self.active.contains_key(&DegradationTrigger::LowDisk);
        let monthly_budget_exceeded = self
            .active
            .contains_key(&DegradationTrigger::MonthlyStorageBudget);
        let capture_allowed =
            !low_disk && !self.active.contains_key(&DegradationTrigger::Presentation);
        let mut multiplier = base_multiplier;
        for trigger in &triggers {
            let candidate = match trigger {
                DegradationTrigger::Battery => budgets.battery_capture_multiplier,
                DegradationTrigger::HighLoad => budgets.high_load_capture_multiplier,
                DegradationTrigger::Gaming => budgets.gaming_capture_multiplier,
                DegradationTrigger::MonthlyStorageBudget => budgets.budget_capture_multiplier,
                DegradationTrigger::Presentation | DegradationTrigger::LowDisk => multiplier,
            };
            multiplier = multiplier.max(candidate);
        }
        let capture_reduced = capture_allowed && multiplier > base_multiplier + 1e-9;
        let degraded = !triggers.is_empty();
        let mut effective_modules = self.user_enabled_modules.clone();
        if degraded {
            effective_modules.remove(&ResourceModule::Ocr);
            effective_modules.remove(&ResourceModule::Indexing);
            effective_modules.remove(&ResourceModule::Compression);
        }
        if !capture_allowed {
            effective_modules.remove(&ResourceModule::ScreenCapture);
        }
        let (dependency_safe, dependency_blocked_modules) =
            ResourceModule::effective_with_dependencies(&effective_modules);
        effective_modules = dependency_safe;
        let mut reasons = Vec::new();
        for trigger in &triggers {
            let reason = trigger.gap_reason();
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        }
        let decision = GovernanceDecision {
            evaluated_at: at,
            policy_preset: preset,
            capture_allowed,
            capture_reduced,
            capture_interval_multiplier: multiplier,
            defer_ocr: degraded,
            defer_indexing: degraded,
            defer_compression: degraded,
            user_enabled_modules: self.user_enabled_modules.clone(),
            effective_modules,
            dependency_blocked_modules,
            degraded,
            triggers,
            reasons,
            low_disk,
            monthly_budget_exceeded,
            recovery_pending,
            recovery_hold_remaining_secs: remaining_secs.map(|secs| secs.max(1)),
        };
        self.last_evaluated_at = Some(at);
        self.last_decision = Some(decision.clone());
        decision
    }
}

fn normalized_load(value: f64) -> f64 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        100.0
    }
}
