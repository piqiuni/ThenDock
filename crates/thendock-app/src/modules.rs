use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thendock_core::{Clock, CoreError, CoreResult};
use thendock_privacy::{EncryptedJsonStore, KeyProvider};
use thendock_resource::{
    ModuleAvailability, ModuleStateSnapshot, ModuleStateSource, ResourceGovernor, ResourceModule,
    ResourcePolicy, ResourceSignals,
};

const RECORD_ID: &str = "runtime-modules-v1";
const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModuleConfigRecord {
    schema_version: u32,
    transition_id: String,
    configured_modules: BTreeSet<ResourceModule>,
}

struct ModuleState {
    governor: ResourceGovernor,
    signals: ResourceSignals,
    snapshot: ModuleStateSnapshot,
    initialized: bool,
    failed_closed: bool,
    last_generation: u64,
}

/// Encrypted, cross-process module configuration plus the effective policy
/// decision used by the runtime scheduler, adapters, MCP and on-demand work.
pub struct ModuleController {
    store: EncryptedJsonStore,
    state: RwLock<ModuleState>,
    next_transition: AtomicU64,
}

impl ModuleController {
    pub fn new(
        root: impl Into<std::path::PathBuf>,
        keys: Arc<dyn KeyProvider>,
        clock: Arc<dyn Clock>,
        policy: ResourcePolicy,
    ) -> Self {
        let signals = ResourceSignals::healthy(clock.now(), u64::MAX);
        let controller = Self {
            store: EncryptedJsonStore::new(root, keys),
            state: RwLock::new(ModuleState {
                governor: ResourceGovernor::new(policy),
                signals,
                snapshot: ModuleStateSnapshot {
                    fail_closed: true,
                    ..ModuleStateSnapshot::default()
                },
                initialized: false,
                failed_closed: true,
                last_generation: 0,
            }),
            next_transition: AtomicU64::new(1),
        };
        controller.refresh();
        controller
    }

    pub fn set_enabled(
        &self,
        module: ResourceModule,
        enabled: bool,
    ) -> CoreResult<ModuleStateSnapshot> {
        let mut record = self
            .read_record()
            .map_err(|_| CoreError::Storage("invalid_runtime_module_configuration".to_owned()))?;
        if enabled {
            record.configured_modules.insert(module);
        } else {
            record.configured_modules.remove(&module);
        }
        self.save(record.configured_modules)
    }

    pub fn set_configured(
        &self,
        configured_modules: BTreeSet<ResourceModule>,
    ) -> CoreResult<ModuleStateSnapshot> {
        self.save(configured_modules)
    }

    pub fn reset_defaults(&self) -> CoreResult<ModuleStateSnapshot> {
        self.save(ResourceModule::default_user_enabled())
    }

    /// Feed a more recent resource signal sample from a power or load
    /// observer. No such observer is required for module switching itself;
    /// callers and tests use this boundary for battery/high-load governance.
    pub fn evaluate_resource_signals(&self, signals: &ResourceSignals) -> ModuleStateSnapshot {
        self.refresh();
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.signals = signals.clone();
        let decision = state.governor.evaluate(signals);
        let generation = state.last_generation.saturating_add(1);
        state.snapshot.generation = generation;
        state.snapshot.effective_modules = decision.effective_modules;
        state.snapshot.dependency_blocked_modules = decision.dependency_blocked_modules;
        state.snapshot.triggers = decision.triggers;
        state.snapshot.capture_interval_scale_millis =
            scale_millis(decision.capture_interval_multiplier);
        state.last_generation = generation;
        state.snapshot.clone()
    }

    fn save(
        &self,
        configured_modules: BTreeSet<ResourceModule>,
    ) -> CoreResult<ModuleStateSnapshot> {
        let record = ModuleConfigRecord {
            schema_version: SCHEMA_VERSION,
            transition_id: new_transition_id(&self.next_transition),
            configured_modules,
        };
        self.put_record(&record)?;
        self.refresh();
        Ok(self.snapshot())
    }

    fn read_record(&self) -> Result<ModuleConfigRecord, ()> {
        match self.get_record() {
            Ok(record) if validate_record(&record).is_ok() => Ok(record),
            Err(CoreError::NotFound(_)) => Ok(ModuleConfigRecord {
                schema_version: SCHEMA_VERSION,
                transition_id: "default-v1".to_owned(),
                configured_modules: ResourceModule::default_user_enabled(),
            }),
            Ok(_) | Err(_) => Err(()),
        }
    }

    fn get_record(&self) -> CoreResult<ModuleConfigRecord> {
        for attempt in 0..12 {
            match self.store.get::<ModuleConfigRecord>(RECORD_ID) {
                Ok(record) => return Ok(record),
                Err(error) if retryable_replace_race(&error) && attempt < 11 => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("retry loop returns on its final attempt")
    }

    fn put_record(&self, record: &ModuleConfigRecord) -> CoreResult<()> {
        for attempt in 0..12 {
            match self.store.put(RECORD_ID, record) {
                Ok(()) => return Ok(()),
                Err(error) if retryable_replace_race(&error) && attempt < 11 => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("retry loop returns on its final attempt")
    }

    fn refresh(&self) {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let loaded = self.read_record();
        let fail_closed = loaded.is_err();
        let (revision, configured) = match &loaded {
            Ok(record) => (
                record.transition_id.clone(),
                record.configured_modules.clone(),
            ),
            Err(()) => ("unavailable-v1".to_owned(), BTreeSet::new()),
        };
        if state.initialized
            && state.failed_closed == fail_closed
            && state.snapshot.config_revision == revision
        {
            return;
        }
        state.failed_closed = fail_closed;
        state
            .governor
            .set_user_enabled_modules(configured.iter().copied());
        let signals = state.signals.clone();
        let decision = state.governor.evaluate(&signals);
        let generation = state.last_generation.saturating_add(1);
        state.snapshot = ModuleStateSnapshot {
            generation,
            config_revision: revision,
            configured_modules: configured,
            effective_modules: decision.effective_modules,
            dependency_blocked_modules: decision.dependency_blocked_modules,
            triggers: decision.triggers,
            fail_closed,
            capture_interval_scale_millis: scale_millis(decision.capture_interval_multiplier),
        };
        state.last_generation = generation;
        state.initialized = true;
    }
}

fn retryable_replace_race(error: &CoreError) -> bool {
    let CoreError::Io(error) = error else {
        return false;
    };
    error.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(error.raw_os_error(), Some(32 | 33))
}

impl ModuleStateSource for ModuleController {
    fn snapshot(&self) -> ModuleStateSnapshot {
        self.refresh();
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot
            .clone()
    }
}

impl ModuleController {
    pub fn availability(&self, module: ResourceModule) -> ModuleAvailability {
        self.snapshot().availability(module)
    }
}

fn scale_millis(multiplier: f64) -> u32 {
    if !multiplier.is_finite() {
        return 1000;
    }
    (multiplier * 1000.0).round().clamp(100.0, u32::MAX as f64) as u32
}

fn validate_record(record: &ModuleConfigRecord) -> CoreResult<()> {
    if record.schema_version != SCHEMA_VERSION
        || record.transition_id.trim().is_empty()
        || record.transition_id.len() > 128
    {
        return Err(CoreError::Storage(
            "invalid_runtime_module_configuration".to_owned(),
        ));
    }
    Ok(())
}

fn new_transition_id(sequence: &AtomicU64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sequence = sequence.fetch_add(1, Ordering::Relaxed);
    format!("{now:x}-{:x}-{sequence:x}", std::process::id())
}
