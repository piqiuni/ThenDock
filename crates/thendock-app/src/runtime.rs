use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context as _, Result};
use serde_json::json;
use thendock_agent_adapters::{AgentSource, CapabilityMatrixEntry, RefreshReport};
use thendock_capture::{CaptureStatus, DisplayCadence, DisplayPolicy};
use thendock_core::{
    BlobStore, Clock, ContextStore, CoreError, CoreResult, ImportReport, PermissionScope,
    Principal, PrincipalKind, RetentionPolicy, StoreStats, SyntheticScene, SystemClock,
};
use thendock_mcp::{
    ApplicationService, AuditLog as McpAuditLog, GrantStore, JsonlAuditLog, McpRuntimeGate,
    McpServer, McpServerConfig,
};
use thendock_privacy::{
    recommended_privacy_templates, EncryptedBlobStore, EncryptedJsonStore,
    EncryptedRecordingConsentStore, EncryptedTempStore, ExclusionPolicy, KeyProvider,
    LifecycleService, NoopPendingTasks, RecordingConsentState, RecordingController,
};
use thendock_resource::{
    ModuleAvailability, ModuleStateSnapshot, ModuleStateSource, ResourceModule, ResourcePolicy,
};
use thendock_terminal_office::OfficeSuiteSelection;
use thendock_ui::{
    GlobalHotkey, OcrStatusProvider, PrivacyRuleMutation, QuickSearchController, ThemePreference,
    TrayControl, UiAgentSourceSetting, UiAgentSourceUpdate, UiAiProviderSetting,
    UiAiProviderUpdate, UiBackupCreateRequest, UiBackupCreateResponse, UiBackupRestoreRequest,
    UiBackupRestoreResponse, UiBackupVerifyRequest, UiBackupVerifyResponse,
    UiDisplayCaptureSetting, UiDisplayPolicyUpdate, UiExportRequest, UiExportResponse,
    UiHealthProvider, UiLifecycle, UiManagementProvider, UiModuleProvider, UiPrivacyTemplate,
    UiResourceStats, UiRuntimeResourceStats, UiServer, UiServerConfig, UiServerOptions, UiService,
    UiSessionSecret, UiSettingsSnapshot, UiSettingsStore, UiShellCommand, UiShellHost,
    UiStorageUsage, UiUserPreferences, WindowClosePolicy, KNOWN_AGENT_SOURCES,
};

use crate::adapters::{self, AdapterAssembly};
use crate::autostart::{default_autostart_controller, AutostartController};
use crate::capture;
use crate::config::{ensure_directory, AiProviderConfig, AppConfig};
use crate::diagnostic_browser::{DiagnosticBrowser, DiagnosticBrowserLauncher};
use crate::doctor::{
    AgentSourceReport, AuditReport, BackendReport, DoctorReport, GrantReport, MetadataReport,
    PrivacyReport, RestoreReport,
};
use crate::encrypted_store::EncryptedSqliteContextStore;
use crate::grants::{EncryptedRunMarkerStore, PersistentGrantStore};
use crate::keyring;
use crate::modules::ModuleController;
use crate::ocr::{production_ocr_engine, ProductionOcrService};
use crate::quick_search::ManagedQuickSearchHotkey;
use crate::runtime_support::{
    build_production_scheduler, purge_expired_and_reconcile_blobs, ProductionRuntimeDependencies,
};
use crate::scheduler::{RuntimeScheduler, RuntimeSchedulerError, RuntimeSchedulerStatus};
use crate::storage_budget::StorageBudgetMonitor;
use crate::tray::{
    NativeTrayController, NativeTrayDriver, RecordingTrayControl, TrayDriver, TrayInstanceGuard,
    TrayUiEntry, DEFAULT_TIMED_PAUSE,
};
use crate::ui_host::{
    OnDemandUiHost, UiChildLauncher, UiProcessChildLauncher, UiServiceFactory,
    UnavailableUiChildLauncher,
};
use crate::ui_preferences::{
    EncryptedUiSettings, StoredAgentSourceSetting, StoredAiProviderSetting,
};

pub struct AppRuntime {
    config: AppConfig,
    key_provider: Arc<dyn KeyProvider>,
    key_provider_name: String,
    key_path: PathBuf,
    clock: Arc<dyn Clock>,
    store: Arc<EncryptedSqliteContextStore>,
    blobs: Arc<EncryptedBlobStore>,
    temp_store: EncryptedTempStore,
    grants: Arc<PersistentGrantStore>,
    audit: Arc<JsonlAuditLog>,
    application: Arc<ApplicationService>,
    recording: Arc<RecordingController>,
    consent_store: Arc<EncryptedRecordingConsentStore>,
    modules: Arc<ModuleController>,
    ocr: Arc<ProductionOcrService>,
    policy: Arc<RwLock<ExclusionPolicy>>,
    lifecycle: Arc<LifecycleService>,
    adapters: Arc<AdapterAssembly>,
    runtime_scheduler: Arc<RuntimeScheduler>,
    ui_preferences: Arc<EncryptedUiSettings>,
    storage_budget: Arc<StorageBudgetMonitor>,
    autostart: Arc<dyn AutostartController>,
    office_suite_preference: Arc<RwLock<OfficeSuiteSelection>>,
    display_policies: Arc<capture::DisplayPolicyStore>,
    hotkey_manager: Arc<Mutex<Option<Arc<ManagedQuickSearchHotkey>>>>,
    ai_configured_via_settings: RwLock<bool>,
}

impl AppRuntime {
    pub fn open(config: AppConfig) -> Result<Self> {
        Self::open_inner(
            config,
            #[cfg(test)]
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn open_with_signal_probe_for_test(
        config: AppConfig,
        signal_probe: Arc<dyn crate::system_signals::ResourceSignalProbe>,
    ) -> Result<Self> {
        Self::open_inner(config, Some(signal_probe))
    }

    fn open_inner(
        config: AppConfig,
        #[cfg(test)] signal_probe: Option<Arc<dyn crate::system_signals::ResourceSignalProbe>>,
    ) -> Result<Self> {
        ensure_directory(&config.data_dir).map_err(anyhow::Error::msg)?;
        let loaded_key = keyring::load_or_create_key(
            &config.database_path(),
            &config.keys_dir(),
            &config.key_source,
        )
        .with_context(|| {
            format!(
                "failed to unlock ThenDock data in {}",
                config.data_dir.display()
            )
        })?;
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let ui_preferences = Arc::new(EncryptedUiSettings::new(
            config.preferences_dir(),
            loaded_key.provider.clone(),
        ));
        let blobs = Arc::new(EncryptedBlobStore::new(
            config.blobs_dir(),
            loaded_key.provider.clone(),
        ));
        let blob_trait: Arc<dyn BlobStore> = blobs.clone();
        let temp_store = EncryptedTempStore::new(config.temp_dir(), loaded_key.provider.clone());
        let store = Arc::new(
            EncryptedSqliteContextStore::open(
                config.database_path(),
                loaded_key.provider.clone(),
                Some(blob_trait.clone()),
            )
            .with_context(|| {
                format!(
                    "failed to open encrypted metadata store {}",
                    config.database_path().display()
                )
            })?,
        );
        let grants = Arc::new(PersistentGrantStore::new(
            config.grants_dir(),
            loaded_key.provider.clone(),
        ));
        let audit = Arc::new(JsonlAuditLog::open(config.audit_path()).with_context(|| {
            format!("failed to open audit log {}", config.audit_path().display())
        })?);
        let policy_store =
            EncryptedJsonStore::new(config.policy_dir(), loaded_key.provider.clone());
        let policy = match policy_store.get::<ExclusionPolicy>("exclusion-policy-v1") {
            Ok(policy) => policy,
            Err(CoreError::NotFound(_)) => ExclusionPolicy::with_defaults(),
            Err(error) => return Err(error).context("failed to load encrypted exclusion policy"),
        };
        policy.validate().context("invalid exclusion policy")?;
        let policy = Arc::new(RwLock::new(policy));
        let consent_store = Arc::new(EncryptedRecordingConsentStore::new(
            config.policy_dir(),
            loaded_key.provider.clone(),
        ));
        let consent = consent_store.status();
        let recording = Arc::new(RecordingController::with_clock_and_capture_consent(
            clock.clone(),
            consent.allows_capture(),
        ));
        let modules = Arc::new(ModuleController::new(
            config.policy_dir(),
            loaded_key.provider.clone(),
            clock.clone(),
            ResourcePolicy::balanced(),
        ));
        store.set_indexing_enabled(modules.availability(ResourceModule::Indexing).allowed);
        let ocr = Arc::new(ProductionOcrService::new(
            store.clone(),
            modules.clone(),
            production_ocr_engine(&config),
            Duration::from_millis(5),
        ));
        let store_trait: Arc<dyn ContextStore> = store.clone();
        let initial_prefs = ui_preferences
            .load_preferences()
            .context("failed to load encrypted UI preferences")?;
        let initial_office_suite =
            OfficeSuiteSelection::parse(Some(&initial_prefs.office_suite_preference))
                .unwrap_or(OfficeSuiteSelection::Auto);
        let office_suite_preference = Arc::new(RwLock::new(initial_office_suite));
        let initial_display_policies = ui_preferences
            .load_display_policies()
            .context("failed to load encrypted per-display capture policies")?;
        let display_policies = Arc::new(capture::DisplayPolicyStore::new(initial_display_policies));
        let mut initial_budgets = ResourcePolicy::balanced().budgets;
        initial_budgets.monthly_storage_bytes = initial_prefs
            .monthly_storage_budget_mb
            .saturating_mul(1_000_000);
        let storage_budget = Arc::new(StorageBudgetMonitor::new(
            &config.data_dir,
            &initial_budgets,
        ));
        let autostart = default_autostart_controller(config.isolated);
        let lifecycle = Arc::new(
            LifecycleService::new(
                store_trait.clone(),
                Arc::new(NoopPendingTasks),
                clock.clone(),
            )
            .with_retention(RetentionPolicy {
                days: initial_prefs.retention_days,
            })
            .context("invalid retention policy")?,
        );
        let adapters = Arc::new(adapters::assemble_with_office_preference(
            modules.clone(),
            office_suite_preference.clone(),
        ));
        let stored_agent_sources = ui_preferences
            .load_agent_sources()
            .context("failed to load encrypted agent source settings")?;
        for (name, stored) in stored_agent_sources {
            if adapters.is_agent_managed_by_env(&name) {
                continue;
            }
            if let Some(source) = AgentSource::from_adapter_id(&name) {
                adapters
                    .configure_agent_source(
                        source,
                        stored.path.as_deref().map(Path::new),
                        stored.enabled,
                    )
                    .with_context(|| format!("failed to apply stored agent source `{name}`"))?;
            }
        }
        let mut app_builder = ApplicationService::builder(store_trait.clone())
            .catalog(store.clone())
            .blob_store(blob_trait.clone())
            .grant_store(grants.clone())
            .audit_log(audit.clone() as Arc<dyn McpAuditLog>)
            .clock(clock.clone())
            .restore_backend(adapters.restore.clone());
        let mut ai_configured_via_settings = false;
        if let AiProviderConfig::Command { program, args } = &config.ai_provider {
            app_builder = app_builder.ai_provider(Arc::new(thendock_mcp::CommandAiProvider::new(
                program.clone(),
                args.clone(),
            )));
        } else if let Some(stored_ai) = ui_preferences
            .load_ai_provider()
            .context("failed to load encrypted AI provider settings")?
        {
            if stored_ai.enabled && !stored_ai.program.trim().is_empty() {
                app_builder =
                    app_builder.ai_provider(Arc::new(thendock_mcp::CommandAiProvider::new(
                        PathBuf::from(stored_ai.program.trim()),
                        stored_ai.args,
                    )));
                ai_configured_via_settings = true;
            }
        }
        let application = Arc::new(app_builder.build());
        let markers = Arc::new(EncryptedRunMarkerStore::new(
            config.markers_dir(),
            loaded_key.provider.clone(),
        ));
        let runtime_scheduler = build_production_scheduler(
            &config,
            ProductionRuntimeDependencies {
                clock: clock.clone(),
                store: store.clone(),
                blobs: blobs.clone(),
                recording: recording.clone(),
                consent_store: consent_store.clone(),
                modules: modules.clone(),
                ocr: ocr.clone(),
                policy: policy.clone(),
                lifecycle: lifecycle.clone(),
                markers: markers.clone(),
                adapters: adapters.clone(),
                storage_budget: storage_budget.clone(),
                display_policies: display_policies.clone(),
                #[cfg(test)]
                signal_probe,
            },
        )
        .map_err(|error| anyhow::anyhow!("failed to assemble runtime scheduler: {error}"))?;
        Ok(Self {
            config,
            key_provider: loaded_key.provider,
            key_provider_name: loaded_key.kind.to_owned(),
            key_path: loaded_key.path,
            clock,
            store,
            blobs,
            temp_store,
            grants,
            audit,
            application,
            recording,
            consent_store,
            modules,
            ocr,
            policy,
            lifecycle,
            adapters,
            runtime_scheduler: Arc::new(runtime_scheduler),
            ui_preferences,
            storage_budget,
            autostart,
            office_suite_preference,
            display_policies,
            hotkey_manager: Arc::new(Mutex::new(None)),
            ai_configured_via_settings: RwLock::new(ai_configured_via_settings),
        })
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn key_provider(&self) -> Arc<dyn KeyProvider> {
        self.key_provider.clone()
    }

    pub fn key_file(&self) -> &Path {
        &self.key_path
    }

    pub fn key_provider_kind(&self) -> &str {
        &self.key_provider_name
    }

    pub fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    pub fn current_policy_snapshot(&self) -> ExclusionPolicy {
        self.policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn store(&self) -> Arc<EncryptedSqliteContextStore> {
        self.store.clone()
    }

    pub fn blobs(&self) -> Arc<dyn BlobStore> {
        self.blobs.clone()
    }

    #[cfg(test)]
    pub(crate) fn encrypted_blobs(&self) -> Arc<EncryptedBlobStore> {
        self.blobs.clone()
    }

    pub fn grants(&self) -> Arc<PersistentGrantStore> {
        self.grants.clone()
    }

    pub fn application(&self) -> Arc<ApplicationService> {
        self.application.clone()
    }

    pub fn install_ai_provider(
        &self,
        provider: Arc<dyn thendock_mcp::CloudAiProvider>,
    ) -> CoreResult<()> {
        self.application
            .enable_ai(provider)
            .map_err(|error| CoreError::Unavailable(error.to_string()))
    }

    pub fn disable_ai_provider(&self) -> bool {
        self.application.disable_ai()
    }

    pub fn audit(&self) -> Arc<JsonlAuditLog> {
        self.audit.clone()
    }

    pub fn lifecycle(&self) -> Arc<LifecycleService> {
        self.lifecycle.clone()
    }

    pub fn recording(&self) -> Arc<RecordingController> {
        self.recording.clone()
    }

    pub fn recording_consent(&self) -> RecordingConsentState {
        self.consent_store.status()
    }

    pub fn modules(&self) -> Arc<ModuleController> {
        self.modules.clone()
    }

    pub fn ocr(&self) -> Arc<dyn OcrStatusProvider> {
        self.ocr_service()
    }

    pub(crate) fn ocr_service(&self) -> Arc<ProductionOcrService> {
        self.ocr.clone()
    }

    pub fn module_state(&self) -> ModuleStateSnapshot {
        self.modules.snapshot()
    }

    pub fn module_availability(&self, module: ResourceModule) -> ModuleAvailability {
        self.modules.availability(module)
    }

    pub fn resource_source(&self) -> Arc<dyn ModuleStateSource> {
        self.modules.clone()
    }

    pub fn grant_recording_consent(&self) -> Result<RecordingConsentState> {
        self.consent_store
            .save(RecordingConsentState::Granted)
            .context("failed to persist recording consent")?;
        self.recording
            .grant_capture_consent()
            .context("failed to enable recording after consent")?;
        Ok(self.recording_consent())
    }

    pub fn decline_recording_consent(&self) -> Result<RecordingConsentState> {
        self.recording
            .revoke_capture_consent()
            .context("failed to pause recording before declining consent")?;
        self.consent_store
            .save(RecordingConsentState::Denied)
            .context("failed to persist declined recording consent")?;
        Ok(self.recording_consent())
    }

    pub fn temp_store(&self) -> EncryptedTempStore {
        self.temp_store.clone()
    }

    pub fn restore_adapter_ids(&self) -> &[String] {
        &self.adapters.restore_adapter_ids
    }

    pub fn refresh_agent_sources(&self) -> CoreResult<RefreshReport> {
        let mut registry = self
            .adapters
            .agent_registry()
            .map_err(|error| CoreError::Unavailable(error.to_string()))?;
        Ok(registry.refresh())
    }

    pub fn agent_capability_matrix(&self) -> CoreResult<Vec<CapabilityMatrixEntry>> {
        let registry = self
            .adapters
            .agent_registry()
            .map_err(|error| CoreError::Unavailable(error.to_string()))?;
        Ok(registry.capability_matrix())
    }

    pub fn sync_agent_observations(
        &self,
        device_id: &str,
    ) -> CoreResult<(RefreshReport, ImportReport)> {
        let (refresh, observations) = {
            let mut registry = self
                .adapters
                .agent_registry()
                .map_err(|error| CoreError::Unavailable(error.to_string()))?;
            let refresh = registry.refresh();
            let observations = registry.observations(device_id, self.clock.now());
            (refresh, observations)
        };
        let report = self.store.import_scene(&SyntheticScene {
            schema_version: 1,
            observations,
            snapshots: Vec::new(),
            visual_evidence: Vec::new(),
            gaps: Vec::new(),
        })?;
        Ok((refresh, report))
    }

    pub fn disable_agent_source(&self, source: AgentSource) -> CoreResult<()> {
        self.adapters
            .agent_registry()
            .map_err(|error| CoreError::Unavailable(error.to_string()))?
            .disable_source(source)?;
        self.adapters.agent_restore.invalidate_source(source);
        Ok(())
    }

    pub fn enable_agent_source(&self, source: AgentSource) -> CoreResult<()> {
        self.adapters
            .agent_registry()
            .map_err(|error| CoreError::Unavailable(error.to_string()))?
            .enable_source(source)
    }

    pub fn revoke_agent_source(&self, source: AgentSource) -> CoreResult<()> {
        self.adapters
            .agent_registry()
            .map_err(|error| CoreError::Unavailable(error.to_string()))?
            .revoke_source(source)?;
        self.adapters.agent_restore.invalidate_source(source);
        Ok(())
    }

    pub fn clear_agent_source_revocation(&self, source: AgentSource) -> CoreResult<()> {
        self.adapters
            .agent_registry()
            .map_err(|error| CoreError::Unavailable(error.to_string()))?
            .clear_revocation(source)
    }

    pub fn capture_assembled(&self) -> bool {
        cfg!(windows)
    }

    pub fn capture_status(&self) -> Option<CaptureStatus> {
        self.runtime_scheduler
            .status()
            .capture_status
            .map(|summary| CaptureStatus {
                running: summary.running,
                known_displays: summary.known_displays,
                enabled_displays: summary.enabled_displays,
                open_sessions: summary.open_sessions,
                buffered_frame_bytes: summary.buffered_frame_bytes,
            })
    }

    pub fn scheduler(&self) -> Arc<RuntimeScheduler> {
        self.runtime_scheduler.clone()
    }

    pub fn start_runtime(&self) -> Result<RuntimeSchedulerStatus, RuntimeSchedulerError> {
        self.runtime_scheduler.start()
    }

    pub fn stop_runtime(&self) -> Result<RuntimeSchedulerStatus, RuntimeSchedulerError> {
        self.runtime_scheduler.stop()
    }

    pub fn pause_runtime(&self) -> Result<RuntimeSchedulerStatus, RuntimeSchedulerError> {
        self.runtime_scheduler.pause()
    }

    pub fn resume_runtime(&self) -> Result<RuntimeSchedulerStatus, RuntimeSchedulerError> {
        self.runtime_scheduler.resume()
    }

    pub fn runtime_status(&self) -> RuntimeSchedulerStatus {
        self.runtime_scheduler.status()
    }

    pub fn ensure_grant(&self, principal_id: &str) -> Result<thendock_core::AgentGrant> {
        let grant = self
            .grants
            .get(principal_id)
            .context("failed to read encrypted grants")?
            .with_context(|| format!("no grant exists for principal `{principal_id}`"))?;
        if grant.revoked {
            bail!("grant for `{principal_id}` is revoked");
        }
        if grant
            .expires_at
            .is_some_and(|expiry| expiry <= self.clock.now())
        {
            bail!("grant for `{principal_id}` is expired");
        }
        if !grant.allows(PermissionScope::SearchMetadata, self.clock.now()) {
            bail!("grant for `{principal_id}` lacks search_metadata permission");
        }
        Ok(grant)
    }

    pub fn purge_expired(&self) -> Result<thendock_core::DeleteReport> {
        purge_expired_and_reconcile_blobs(
            &self.store,
            &self.blobs,
            &self.lifecycle,
            self.clock.now(),
        )
        .context("retention purge failed")
    }

    pub fn doctor(&self) -> Result<DoctorReport> {
        let key_unlocked = self.key_provider.is_unlocked();
        if !key_unlocked {
            return Err(anyhow::anyhow!("key provider is locked"));
        }
        let stats: StoreStats = self
            .store
            .stats()
            .context("failed to read encrypted metadata store stats")?;
        let grants = self
            .grants
            .list()
            .context("failed to read encrypted grant store")?;
        let ui_grant_ready = grants.iter().any(|grant| {
            grant.principal_id == self.config.ui_agent_id
                && grant.allows(PermissionScope::SearchMetadata, self.clock.now())
        });
        let recording_state = format!(
            "{:?}",
            self.recording
                .state()
                .context("failed to read recording controller")?
        )
        .to_ascii_lowercase();
        let retention = self
            .lifecycle
            .retention_policy()
            .context("failed to read retention policy")?;
        let policy_rules = self
            .policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .rules
            .len();
        let data_dir_writable = probe_writable(&self.config.data_dir);
        let platform_available = cfg!(windows);
        let runtime_status = self.runtime_scheduler.status();
        let module_state = self.module_state();
        let activity_allowed = module_state.availability(ResourceModule::Activity).allowed;
        let capture_allowed = module_state
            .availability(ResourceModule::ScreenCapture)
            .allowed;
        let adapters_allowed = module_state
            .availability(ResourceModule::RestoreAdapters)
            .allowed;
        let agent_adapters_allowed = module_state
            .availability(ResourceModule::AgentAdapters)
            .allowed;
        let task_state = |live: bool, failed: bool, allowed: bool| {
            if !allowed {
                "disabled_by_module"
            } else if !platform_available {
                "unavailable_on_platform"
            } else if runtime_status.running && live {
                "running"
            } else if failed {
                "error"
            } else {
                "configured"
            }
        };
        let capture_status = task_state(
            runtime_status.capture.live,
            runtime_status.capture.last_error.is_some(),
            capture_allowed,
        );
        let activity_status = task_state(
            runtime_status.activity.live,
            runtime_status.activity.last_error.is_some(),
            activity_allowed,
        );
        let runtime_state = if runtime_status.running {
            if runtime_status.paused {
                "paused"
            } else {
                "running"
            }
        } else {
            "stopped"
        };
        let agent_config = self.adapters.agent_configuration_snapshot();
        let agent_sources = self
            .adapters
            .agent_sources
            .iter()
            .map(|name| AgentSourceReport {
                name: name.clone(),
                configured_via_env: self.adapters.is_agent_managed_by_env(name),
                status: if !agent_adapters_allowed {
                    "disabled_by_module".to_owned()
                } else if agent_config.get(name).copied().unwrap_or(false) {
                    "configured_read_only".to_owned()
                } else {
                    "not_configured".to_owned()
                },
            })
            .collect();
        let ai_configured = (matches!(&self.config.ai_provider, AiProviderConfig::Command { .. })
            || *self
                .ai_configured_via_settings
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()))
            && !self.application.ai_disabled();
        Ok(DoctorReport {
            status: "ok".to_owned(),
            data_dir: self.config.data_dir.display().to_string(),
            data_dir_writable,
            key_provider: self.key_provider_name.clone(),
            key_unlocked,
            metadata: MetadataReport {
                backend: "sqlite+xchacha20poly1305".to_owned(),
                schema_version: self.store.schema_version(),
                path: self.store.path().display().to_string(),
                records: stats,
            },
            blob: BackendReport {
                backend: "encrypted-file-blob-store".to_owned(),
                status: "ready".to_owned(),
                detail: Some("XChaCha20-Poly1305 authenticated blobs".to_owned()),
            },
            privacy: PrivacyReport {
                recording_state: recording_state.clone(),
                retention_days: retention.days,
                policy_rules,
                lifecycle_backend: "lifecycle-service+encrypted-policy+scheduled-purge"
                    .to_owned(),
            },
            grants: GrantReport {
                backend: "encrypted-json-per-document+atomic-lock".to_owned(),
                count: grants.len(),
                ui_principal: self.config.ui_agent_id.clone(),
                ui_principal_ready: ui_grant_ready,
            },
            audit: AuditReport {
                backend: "jsonl-metadata-only".to_owned(),
                path: self.config.audit_path().display().to_string(),
            },
            runtime: crate::doctor::RuntimeReport {
                backend: "single-supervisor-scheduler".to_owned(),
                status: runtime_state.to_owned(),
                recording_state: recording_state.clone(),
                capture_tick_interval_secs: self.config.capture_tick_interval_secs,
                retention_purge_interval_secs: self.config.retention_purge_interval_secs,
                activity: runtime_status.activity.clone(),
                capture: runtime_status.capture.clone(),
                retention: runtime_status.retention.clone(),
                agent_sync: Some(runtime_status.agent_sync.clone()),
                last_agent_sync: runtime_status.last_agent_sync.clone(),
                capture_status: runtime_status.capture_status,
                module_state: Some(module_state),
                last_error: runtime_status.last_error.clone(),
            },
            capture: BackendReport {
                backend: capture::capture_backend_name().to_owned(),
                status: capture_status.to_owned(),
                detail: Some(
                    "Windows GDI capture is selected by the production scheduler; real desktop behavior remains unverified"
                        .to_owned(),
                ),
            },
            activity: BackendReport {
                backend: if platform_available {
                    "windows-win32-activity".to_owned()
                } else {
                    "unavailable".to_owned()
                },
                status: activity_status.to_owned(),
                detail: Some(
                    "Windows Win32 activity provider is selected by the production scheduler; real desktop behavior remains unverified"
                        .to_owned(),
                ),
            },
            restore: RestoreReport {
                backend: "preview-first-restore-engine".to_owned(),
                adapters: self.adapters.restore_adapter_ids.clone(),
                invocation: "preview_then_explicit_confirmed_execute".to_owned(),
                enabled: adapters_allowed,
            },
            agent_sources,
            ai: if ai_configured {
                BackendReport {
                    backend: "command-explicit".to_owned(),
                    status: "configured_on_demand".to_owned(),
                    detail: Some(
                        "Explicit opt-in AI provider; called only on explicit ask_ai request"
                            .to_owned(),
                    ),
                }
            } else {
                BackendReport {
                    backend: "none".to_owned(),
                    status: "not_configured".to_owned(),
                    detail: Some("AI is never called implicitly".to_owned()),
                }
            },
            unknown_capabilities: self.unknown_capabilities(),
        })
    }

    pub async fn serve_ui(
        self: Arc<Self>,
        bind: SocketAddr,
        ui_agent_id: String,
        theme: ThemePreference,
        ready_file: Option<PathBuf>,
    ) -> Result<()> {
        self.serve_ui_with_options(
            bind,
            ui_agent_id,
            theme,
            ready_file,
            UiRunOptions::default(),
        )
        .await
        .map(|_| ())
    }

    pub async fn serve_ui_with_options(
        self: Arc<Self>,
        bind: SocketAddr,
        ui_agent_id: String,
        theme: ThemePreference,
        ready_file: Option<PathBuf>,
        options: UiRunOptions,
    ) -> Result<RuntimeSchedulerStatus> {
        self.serve_ui_with_optional_theme(bind, ui_agent_id, Some(theme), ready_file, options)
            .await
    }

    pub async fn serve_ui_with_optional_theme(
        self: Arc<Self>,
        bind: SocketAddr,
        ui_agent_id: String,
        requested_theme: Option<ThemePreference>,
        ready_file: Option<PathBuf>,
        options: UiRunOptions,
    ) -> Result<RuntimeSchedulerStatus> {
        let session =
            UiSessionSecret::generate().context("failed to generate UI session credentials")?;
        self.serve_ui_with_optional_theme_and_session(
            bind,
            ui_agent_id,
            requested_theme,
            ready_file,
            options,
            session,
        )
        .await
    }

    pub async fn serve_ui_with_optional_theme_and_session(
        self: Arc<Self>,
        bind: SocketAddr,
        ui_agent_id: String,
        requested_theme: Option<ThemePreference>,
        ready_file: Option<PathBuf>,
        options: UiRunOptions,
        session: UiSessionSecret,
    ) -> Result<RuntimeSchedulerStatus> {
        let request = UiRunRequest {
            bind,
            ui_agent_id,
            requested_theme,
            ready_file,
            options,
        };
        self.serve_ui_with_shutdown(request, session, async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
    }

    async fn serve_ui_with_shutdown<F>(
        self: Arc<Self>,
        request: UiRunRequest,
        session: UiSessionSecret,
        external_shutdown: F,
    ) -> Result<RuntimeSchedulerStatus>
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let UiRunRequest {
            bind,
            ui_agent_id,
            requested_theme,
            ready_file,
            options,
        } = request;
        let (server, _) = self
            .prepare_ui_server(
                bind,
                ui_agent_id,
                requested_theme,
                WindowClosePolicy::StopServer,
                session,
            )
            .await?;
        let diagnostic_browser = if options.diagnostic_browser {
            let launch = server
                .session_launch()
                .context("failed to describe the diagnostic UI session")?;
            Some(Arc::new(tokio::sync::Mutex::new(
                DiagnosticBrowser::launch(&launch, false)
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?,
            )))
        } else {
            None
        };
        let mut guard = options
            .runtime_enabled
            .then(|| SchedulerGuard::new(self.runtime_scheduler.as_ref()));
        let start_status = if options.runtime_enabled {
            let status = self
                .runtime_scheduler
                .start()
                .map_err(|error| anyhow::anyhow!("failed to start runtime: {error}"))?;
            print_runtime_event("started", &status, options.json_status)?;
            status
        } else {
            self.runtime_scheduler.status()
        };
        let address = server
            .local_addr()
            .context("failed to read UI server address")?;
        let url = format!("http://{address}");
        println!("ThenDock UI: {url}");
        if !options.runtime_enabled {
            print_runtime_event("disabled", &start_status, options.json_status)?;
        }
        if let Some(path) = ready_file {
            write_ready_file(&path, &url)
                .with_context(|| format!("failed to write UI readiness file {}", path.display()))?;
        }
        let duration = options.duration;
        let browser_shutdown = diagnostic_browser.clone();
        let shutdown = async move {
            tokio::select! {
                _ = external_shutdown => {}
                _ = wait_for_duration(duration) => {}
                _ = wait_for_diagnostic_browser(browser_shutdown) => {}
            }
        };
        let server_result = server.run_with_shutdown(shutdown).await;
        if let Some(browser) = diagnostic_browser.as_ref() {
            browser.lock().await.terminate();
        }
        let final_status = if let Some(guard) = guard.as_mut() {
            let status = self
                .runtime_scheduler
                .stop()
                .map_err(|error| anyhow::anyhow!("failed to stop runtime: {error}"))?;
            guard.disarm();
            status
        } else {
            self.runtime_scheduler.status()
        };
        let _ = self.application.shutdown();
        server_result.context("UI server failed")?;
        if options.runtime_enabled {
            print_runtime_event("stopped", &final_status, options.json_status)?;
        }
        Ok(final_status)
    }

    pub async fn serve_native_tray_with_optional_theme(
        self: Arc<Self>,
        bind: SocketAddr,
        ui_agent_id: String,
        requested_theme: Option<ThemePreference>,
        ready_file: Option<PathBuf>,
        options: UiRunOptions,
    ) -> Result<()> {
        let launcher: Arc<dyn UiChildLauncher> = if options.diagnostic_browser {
            Arc::new(DiagnosticBrowserLauncher)
        } else {
            UiProcessChildLauncher::system()
                .map(|launcher| {
                    Arc::new(launcher.with_state_dir(self.config.data_dir.clone()))
                        as Arc<dyn UiChildLauncher>
                })
                .unwrap_or_else(|| Arc::new(UnavailableUiChildLauncher))
        };
        let request = UiRunRequest {
            bind,
            ui_agent_id,
            requested_theme,
            ready_file,
            options,
        };
        self.serve_native_tray_with_driver(request, &NativeTrayDriver, launcher)
            .await
    }

    async fn serve_native_tray_with_driver<D: TrayDriver + ?Sized>(
        self: Arc<Self>,
        request: UiRunRequest,
        driver: &D,
        launcher: Arc<dyn UiChildLauncher>,
    ) -> Result<()> {
        let UiRunRequest {
            bind,
            ui_agent_id,
            requested_theme,
            ready_file,
            options,
        } = request;
        if !options.runtime_enabled {
            bail!("native tray requires the production runtime");
        }
        if ready_file.is_some() {
            bail!("native tray does not expose a resident UI URL, so --ready-file is unsupported");
        }
        let _instance_guard = TrayInstanceGuard::acquire(&self.config.data_dir)
            .context("a native tray is already running for this data directory")?;
        crate::ui_host::reclaim_stale_ui_session_profile(&self.config.data_dir);
        let tray_control = Arc::new(RecordingTrayControl::new(
            self.recording.clone(),
            self.consent_store.clone(),
        ));
        let factory = Arc::new(RuntimeUiServiceFactory {
            runtime: self.clone(),
            ui_agent_id,
            requested_theme,
        });
        let session_host = Arc::new(OnDemandUiHost::new(bind, factory, launcher));

        let mut guard = SchedulerGuard::new(self.runtime_scheduler.as_ref());
        let start_status = self
            .runtime_scheduler
            .start()
            .map_err(|error| anyhow::anyhow!("failed to start runtime: {error}"))?;
        if let Err(error) = print_runtime_event("started", &start_status, options.json_status) {
            let _ = self.runtime_scheduler.stop();
            guard.disarm();
            let _ = self.application.shutdown();
            return Err(error);
        }

        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let ui_entry = Arc::new(ScheduledUiEntry {
            host: session_host.clone(),
            handle: tokio::runtime::Handle::current(),
        });
        let host = driver.make_host(
            ui_entry.clone() as Arc<dyn TrayUiEntry>,
            shutdown_tx.clone(),
        );
        let controller = Arc::new(NativeTrayController::new(
            tray_control,
            host,
            DEFAULT_TIMED_PAUSE,
        ));
        let quick_search = Arc::new(QuickSearchController::new(
            ui_entry.clone() as Arc<dyn UiShellHost>
        ));
        let initial_hotkey = self
            .ui_preferences
            .load_preferences()
            .ok()
            .and_then(|prefs| GlobalHotkey::parse(&prefs.quick_search_hotkey).ok())
            .unwrap_or_else(GlobalHotkey::quick_search);
        let _hotkey_registration = match driver.hotkey_registrar() {
            Some(registrar) => {
                match ManagedQuickSearchHotkey::new(registrar, quick_search, initial_hotkey) {
                    Ok(manager) => {
                        let manager = Arc::new(manager);
                        *self
                            .hotkey_manager
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                            Some(manager.clone());
                        Some(ActiveHotkeyGuard {
                            slot: self.hotkey_manager.clone(),
                            manager,
                        })
                    }
                    Err(error) => {
                        let _ = self.runtime_scheduler.stop();
                        guard.disarm();
                        let _ = self.application.shutdown();
                        bail!("failed to register quick-search hotkey: {error}");
                    }
                }
            }
            None => None,
        };
        let tray_session = match driver.spawn(controller, shutdown_tx.clone()) {
            Ok(session) => session,
            Err(error) => {
                let _ = self.runtime_scheduler.stop();
                guard.disarm();
                let _ = self.application.shutdown();
                bail!("failed to start native Windows tray: {error}");
            }
        };
        let monitor = tokio::spawn(session_host.clone().monitor(shutdown_rx.clone()));

        let duration = options.duration;
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = wait_for_duration(duration) => {}
            _ = shutdown_rx.wait_for(|shutdown| *shutdown) => {}
        }
        tray_session.request_exit();
        let tray_result = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(move || tray_session.join()),
        )
        .await;
        let stop_result = self
            .runtime_scheduler
            .stop()
            .map_err(|error| anyhow::anyhow!("failed to stop runtime: {error}"));
        if stop_result.is_ok() {
            guard.disarm();
        }
        let _ = self.application.shutdown();
        let _ = shutdown_tx.send_replace(true);
        let _ = monitor.await;
        session_host.shutdown().await;
        match tray_result {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => bail!("native Windows tray stopped with an error: {error}"),
            Ok(Err(_)) => bail!("native Windows tray join task failed"),
            Err(_) => bail!("native Windows tray did not exit within five seconds"),
        }
        let final_status = stop_result?;
        if options.json_status {
            let _ = print_runtime_event("stopped", &final_status, true);
        }
        Ok(())
    }

    async fn prepare_ui_server(
        self: &Arc<Self>,
        bind: SocketAddr,
        ui_agent_id: String,
        requested_theme: Option<ThemePreference>,
        window_close_policy: WindowClosePolicy,
        session: UiSessionSecret,
    ) -> Result<(UiServer, Arc<RecordingTrayControl>)> {
        if !bind.ip().is_loopback() {
            bail!("local UI must bind to a loopback address, got {bind}");
        }
        let (service, tray_control) =
            self.build_ui_service(ui_agent_id, requested_theme, window_close_policy)?;
        let theme = service.theme();
        let server = UiServer::bind_with_session(service, UiServerConfig { bind, theme }, session)
            .await
            .context("failed to bind ThenDock UI server")?;
        Ok((server, tray_control))
    }

    fn build_ui_service(
        self: &Arc<Self>,
        ui_agent_id: String,
        requested_theme: Option<ThemePreference>,
        window_close_policy: WindowClosePolicy,
    ) -> Result<(UiService, Arc<RecordingTrayControl>)> {
        let grant = self.ensure_grant(&ui_agent_id)?;
        let principal = Principal {
            id: ui_agent_id,
            kind: PrincipalKind::User,
            display_name: None,
        };
        let theme = self.resolve_ui_theme(requested_theme)?;
        let tray_control = Arc::new(RecordingTrayControl::new(
            self.recording.clone(),
            self.consent_store.clone(),
        ));
        let lifecycle_control: Arc<dyn TrayControl> = tray_control.clone();
        let ui_lifecycle = Arc::new(UiLifecycle::with_control_and_window_close_policy(
            lifecycle_control,
            window_close_policy,
        ));
        let service = UiService::new(
            self.store.clone(),
            self.blob_store(),
            self.ocr.clone(),
            ui_lifecycle,
        )
        .with_options(UiServerOptions {
            max_limit: 200,
            access: grant,
        })
        .with_theme(theme)
        .with_settings_store(self.ui_preferences.clone())
        .with_application(self.application.clone(), principal)
        .with_health_provider(self.clone() as Arc<dyn UiHealthProvider>)
        .with_module_provider(self.clone() as Arc<dyn UiModuleProvider>)
        .with_management_provider(self.clone() as Arc<dyn UiManagementProvider>);
        Ok((service, tray_control))
    }

    pub fn serve_mcp(
        &self,
        config: McpServerConfig,
        reader: impl std::io::BufRead + Send + 'static,
        writer: impl std::io::Write,
    ) -> Result<()> {
        if !self.module_availability(ResourceModule::Mcp).allowed {
            bail!("runtime module `mcp` is disabled or configuration is unavailable");
        }
        let gate: Arc<dyn McpRuntimeGate> = Arc::new(RuntimeMcpGate {
            modules: self.modules.clone(),
        });
        McpServer::new(self.application.as_ref().clone(), config)
            .with_runtime_gate(gate)
            .serve_interruptible(reader, writer)
            .map_err(|error| anyhow::anyhow!(error))
    }

    fn blob_store(&self) -> Arc<dyn BlobStore> {
        self.blobs.clone()
    }

    fn resolve_ui_theme(&self, requested: Option<ThemePreference>) -> Result<ThemePreference> {
        if let Some(theme) = requested {
            self.ui_preferences
                .save_theme(theme)
                .context("failed to persist UI theme preference")?;
            return Ok(theme);
        }
        self.ui_preferences
            .load_theme()
            .context("failed to load UI theme preference")
            .map(|theme| theme.unwrap_or_default())
    }
}

struct RuntimeUiServiceFactory {
    runtime: Arc<AppRuntime>,
    ui_agent_id: String,
    requested_theme: Option<ThemePreference>,
}

impl UiServiceFactory for RuntimeUiServiceFactory {
    fn create(&self) -> CoreResult<UiService> {
        let (service, _) = self
            .runtime
            .build_ui_service(
                self.ui_agent_id.clone(),
                self.requested_theme,
                WindowClosePolicy::StopServer,
            )
            .map_err(|_| CoreError::Unavailable("ui_service_unavailable".into()))?;
        Ok(service)
    }
}

struct ScheduledUiEntry {
    host: Arc<OnDemandUiHost>,
    handle: tokio::runtime::Handle,
}

impl TrayUiEntry for ScheduledUiEntry {
    fn open(&self) -> CoreResult<()> {
        let (reply, response) = std::sync::mpsc::sync_channel(1);
        let host = self.host.clone();
        self.handle.spawn(async move {
            let _ = reply.send(host.open().await.map(|_| ()));
        });
        response
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| CoreError::Unavailable("ui_session_open_timed_out".into()))?
    }
}

impl UiShellHost for ScheduledUiEntry {
    fn dispatch(&self, command: UiShellCommand) -> CoreResult<()> {
        let (reply, response) = std::sync::mpsc::sync_channel(1);
        let host = self.host.clone();
        self.handle.spawn(async move {
            let _ = reply.send(host.dispatch(command).await);
        });
        response
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| CoreError::Unavailable("ui_shell_command_timeout".into()))?
    }
}

struct RuntimeMcpGate {
    modules: Arc<ModuleController>,
}

impl McpRuntimeGate for RuntimeMcpGate {
    fn available(&self) -> bool {
        self.modules.availability(ResourceModule::Mcp).allowed
    }
}

#[derive(Debug, Clone)]
pub struct UiRunOptions {
    pub duration: Option<Duration>,
    pub runtime_enabled: bool,
    pub json_status: bool,
    pub diagnostic_browser: bool,
}

struct UiRunRequest {
    bind: SocketAddr,
    ui_agent_id: String,
    requested_theme: Option<ThemePreference>,
    ready_file: Option<PathBuf>,
    options: UiRunOptions,
}

impl Default for UiRunOptions {
    fn default() -> Self {
        Self {
            duration: None,
            runtime_enabled: true,
            json_status: false,
            diagnostic_browser: false,
        }
    }
}

impl Drop for AppRuntime {
    fn drop(&mut self) {
        let _ = self.runtime_scheduler.stop();
        self.ocr.shutdown();
    }
}

struct SchedulerGuard<'a> {
    scheduler: &'a RuntimeScheduler,
    armed: bool,
}

impl<'a> SchedulerGuard<'a> {
    fn new(scheduler: &'a RuntimeScheduler) -> Self {
        Self {
            scheduler,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SchedulerGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.scheduler.stop();
        }
    }
}

async fn wait_for_duration(duration: Option<Duration>) {
    match duration {
        Some(duration) => tokio::time::sleep(duration).await,
        None => std::future::pending::<()>().await,
    }
}

async fn wait_for_diagnostic_browser(browser: Option<Arc<tokio::sync::Mutex<DiagnosticBrowser>>>) {
    match browser {
        Some(browser) => browser.lock().await.wait_for_exit().await,
        None => std::future::pending::<()>().await,
    }
}

fn print_runtime_event(
    event: &str,
    status: &RuntimeSchedulerStatus,
    json_status: bool,
) -> Result<()> {
    if json_status {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "event": event,
                "runtime": status,
            }))?
        );
    } else {
        println!("ThenDock runtime {event}: {}", status.summary());
    }
    Ok(())
}

impl UiHealthProvider for AppRuntime {
    fn snapshot(&self) -> serde_json::Value {
        match self.doctor() {
            Ok(report) => serde_json::to_value(report).unwrap_or_else(|error| {
                json!({"status": "error", "error": format!("serialization failed: {error}")})
            }),
            Err(error) => json!({"status": "error", "error": error.to_string()}),
        }
    }
}

impl UiModuleProvider for AppRuntime {
    fn module_state(&self) -> CoreResult<ModuleStateSnapshot> {
        Ok(AppRuntime::module_state(self))
    }

    fn set_module_enabled(
        &self,
        module: ResourceModule,
        enabled: bool,
    ) -> CoreResult<ModuleStateSnapshot> {
        self.modules.set_enabled(module, enabled)
    }

    fn reset_modules(&self) -> CoreResult<ModuleStateSnapshot> {
        self.modules.reset_defaults()
    }

    fn resource_stats(&self) -> CoreResult<UiResourceStats> {
        let store = self.store.stats()?;
        let modules = self.modules.snapshot();
        let status = self.runtime_scheduler.status();
        let capture = status.capture_status;
        Ok(UiResourceStats {
            observed_at: self.clock.now(),
            store,
            modules,
            runtime: UiRuntimeResourceStats {
                scheduler_running: status.running,
                scheduler_paused: status.paused,
                recording_state: status.recording_state,
                activity_live: status.activity.live,
                activity_runs: status.activity.runs,
                activity_failures: status.activity.failures,
                capture_live: status.capture.live,
                capture_runs: status.capture.runs,
                capture_failures: status.capture.failures,
                retention_live: status.retention.live,
                retention_runs: status.retention.runs,
                retention_failures: status.retention.failures,
                capture_running: capture.map(|value| value.running).unwrap_or(false),
                known_displays: capture.map(|value| value.known_displays).unwrap_or(0),
                enabled_displays: capture.map(|value| value.enabled_displays).unwrap_or(0),
                open_sessions: capture.map(|value| value.open_sessions).unwrap_or(0),
                buffered_frame_bytes: capture.map(|value| value.buffered_frame_bytes).unwrap_or(0),
                agent_sync_live: status.agent_sync.live,
                agent_sync_runs: status.agent_sync.runs,
                agent_sync_configured_sources: status
                    .last_agent_sync
                    .as_ref()
                    .map(|summary| summary.configured_sources)
                    .unwrap_or(0),
                agent_sync_observations_inserted: status
                    .last_agent_sync
                    .as_ref()
                    .map(|summary| summary.observations_inserted)
                    .unwrap_or(0),
                agent_sync_last_at: status
                    .last_agent_sync
                    .as_ref()
                    .and_then(|summary| summary.synced_at),
            },
        })
    }
}

impl AppRuntime {
    fn storage_usage(&self) -> UiStorageUsage {
        let sample = self.storage_budget.sample(self.clock.now());
        UiStorageUsage {
            used_bytes: sample.used_bytes,
            disk_free_bytes: sample.disk_free_bytes,
            monthly_budget_bytes: sample.monthly_budget_bytes,
            disk_reserve_bytes: sample.disk_reserve_bytes,
            monthly_budget_exceeded: sample.monthly_budget_exceeded,
            low_disk: sample.low_disk,
        }
    }

    fn display_capture_settings(&self) -> Vec<UiDisplayCaptureSetting> {
        let overrides = self.display_policies.snapshot();
        let mut live: BTreeMap<String, thendock_core::DisplayInfo> = BTreeMap::new();
        #[cfg(windows)]
        if !self.config.isolated {
            use thendock_capture::ScreenSource;
            if let Ok(displays) = thendock_capture::WindowsScreenSource::new().enumerate_displays()
            {
                for display in displays {
                    live.insert(display.id.clone(), display);
                }
            }
        }
        let mut ids: std::collections::BTreeSet<String> = live.keys().cloned().collect();
        ids.extend(overrides.keys().cloned());
        ids.into_iter()
            .map(|display_id| {
                let info = live.get(&display_id);
                let policy = overrides.get(&display_id).copied().unwrap_or_default();
                let (cadence, interval_secs) = match policy.cadence {
                    DisplayCadence::Auto => ("auto".to_owned(), None),
                    DisplayCadence::OnChange => ("on_change".to_owned(), None),
                    DisplayCadence::Interval { seconds } => ("interval".to_owned(), Some(seconds)),
                };
                UiDisplayCaptureSetting {
                    display_id,
                    primary: info.is_some_and(|d| d.primary),
                    width: info.and_then(|d| d.bounds.map(|b| b.width)),
                    height: info.and_then(|d| d.bounds.map(|b| b.height)),
                    scale_factor_pct: info
                        .and_then(|d| d.scale_factor)
                        .map(|scale| (scale * 100.0).round() as u32),
                    enabled: policy.enabled,
                    cadence,
                    interval_secs,
                }
            })
            .collect()
    }

    fn agent_source_settings(&self) -> CoreResult<Vec<UiAgentSourceSetting>> {
        let stored = self.ui_preferences.load_agent_sources()?;
        let live_config = self.adapters.agent_configuration_snapshot();
        Ok(KNOWN_AGENT_SOURCES
            .iter()
            .map(|&source| {
                let managed_by_env = self.adapters.is_agent_managed_by_env(source);
                let configured = live_config.get(source).copied().unwrap_or(false);
                let entry = stored.get(source);
                let enabled = if managed_by_env {
                    true
                } else {
                    entry.is_some_and(|item| item.enabled)
                };
                let path_name = if managed_by_env {
                    None
                } else {
                    entry
                        .and_then(|item| item.path.as_deref())
                        .and_then(path_basename)
                };
                UiAgentSourceSetting {
                    source: source.to_owned(),
                    enabled,
                    configured,
                    managed_by_env,
                    path_name,
                }
            })
            .collect())
    }

    fn ai_provider_setting(&self) -> CoreResult<UiAiProviderSetting> {
        let managed_by_env = matches!(&self.config.ai_provider, AiProviderConfig::Command { .. });
        if managed_by_env {
            let (program_name, arg_count) = match &self.config.ai_provider {
                AiProviderConfig::Command { program, args } => (
                    program
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned),
                    args.len(),
                ),
                AiProviderConfig::Disabled => (None, 0),
            };
            return Ok(UiAiProviderSetting {
                enabled: !self.application.ai_disabled(),
                source: "env".to_owned(),
                managed_by_env: true,
                program_name,
                arg_count,
            });
        }
        let stored = self.ui_preferences.load_ai_provider()?;
        if let Some(entry) = stored.filter(|item| item.enabled && !item.program.trim().is_empty()) {
            Ok(UiAiProviderSetting {
                enabled: !self.application.ai_disabled(),
                source: "settings".to_owned(),
                managed_by_env: false,
                program_name: path_basename(&entry.program),
                arg_count: entry.args.len(),
            })
        } else {
            Ok(UiAiProviderSetting {
                enabled: false,
                source: "none".to_owned(),
                managed_by_env: false,
                program_name: None,
                arg_count: 0,
            })
        }
    }

    fn unknown_capabilities(&self) -> Vec<String> {
        let module_state = self.module_state();
        let ocr_enabled = module_state.availability(ResourceModule::Ocr).allowed;
        let configured_agents = self
            .adapters
            .agent_configuration_snapshot()
            .values()
            .filter(|&&configured| configured)
            .count();
        let ai_configured = (matches!(&self.config.ai_provider, AiProviderConfig::Command { .. })
            || *self
                .ai_configured_via_settings
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()))
            && !self.application.ai_disabled();
        vec![
            "screen capture and executable privacy masking are connected, but real multi-display behavior and 8-hour stability remain unverified"
                .to_owned(),
            "real Windows foreground activity, idle and lock-state acceptance (#25) remains unverified"
                .to_owned(),
            "Chrome/Edge native inspection is connected conservatively, but real profile, UIA and tab reuse (#33) remain unverified"
                .to_owned(),
            "VS Code native inspection is connected conservatively, but real window, workspace and position reuse (#33) remain unverified"
                .to_owned(),
            if configured_agents > 0 {
                format!("{configured_agents} agent source(s) configured read-only with preview-first session reopen wired; real third-party session reopen remains unverified")
            } else {
                format!(
                    "no agent history directories are configured (0/{} sources authorized); preview-first reopen is wired but unverified on live sessions",
                    AgentSource::ALL.len()
                )
            },
            if ocr_enabled {
                "Windows.Media.Ocr worker is enabled via module settings; real production OCR worker acceptance remains unverified".to_owned()
            } else {
                "Windows.Media.Ocr worker is wired but currently disabled by module settings (default off)".to_owned()
            },
            "the native Windows tray host is connected, but Explorer restart recovery (#114) and IME confirmation (#57) remain unverified"
                .to_owned(),
            if ai_configured {
                "explicit opt-in command AI provider is configured for on-demand ask_ai requests only"
                    .to_owned()
            } else {
                "no AI provider is configured and AI is never called implicitly".to_owned()
            },
            "clean-machine Windows 11 install/upgrade/uninstall and 5x8h resource gates (#35) remain unverified"
                .to_owned(),
        ]
    }
}

impl UiManagementProvider for AppRuntime {
    fn settings_snapshot(&self) -> CoreResult<UiSettingsSnapshot> {
        let preferences = self.ui_preferences.load_preferences()?;
        let privacy_rules = self
            .policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .rules
            .clone();
        let grants = self
            .grants
            .list()
            .map_err(|error| CoreError::Storage(error.to_string()))?;
        let recent_audit = self.recent_audit(50)?;
        let displays = self.display_capture_settings();
        let privacy_templates = recommended_privacy_templates()
            .into_iter()
            .map(|tpl| UiPrivacyTemplate {
                id: tpl.id,
                name: tpl.name,
                description: tpl.description,
                rule_count: tpl.rules.len(),
            })
            .collect();
        let agent_sources = self.agent_source_settings()?;
        let ai_provider = Some(self.ai_provider_setting()?);
        Ok(UiSettingsSnapshot {
            preferences,
            privacy_rules,
            storage: self.storage_usage(),
            grants,
            recent_audit,
            displays,
            privacy_templates,
            agent_sources,
            ai_provider,
        })
    }

    fn update_preferences(&self, prefs: UiUserPreferences) -> CoreResult<UiUserPreferences> {
        prefs.validate()?;
        let previous = self.ui_preferences.load_preferences()?;
        let next_suite = OfficeSuiteSelection::parse(Some(&prefs.office_suite_preference))
            .map_err(|error| CoreError::InvalidInput(error.to_string()))?;
        let next_hotkey =
            GlobalHotkey::parse(&prefs.quick_search_hotkey).map_err(CoreError::InvalidInput)?;
        if prefs.quick_search_hotkey.trim() != previous.quick_search_hotkey.trim() {
            let manager = self
                .hotkey_manager
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(manager) = manager {
                manager.rebind(next_hotkey)?;
            }
        }
        if prefs.autostart_enabled != previous.autostart_enabled {
            self.autostart.set_enabled(prefs.autostart_enabled)?;
        }
        self.ui_preferences.save_preferences(&prefs)?;
        *self
            .office_suite_preference
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = next_suite;
        self.lifecycle.set_retention_days(prefs.retention_days)?;
        self.storage_budget
            .set_monthly_budget_bytes(prefs.monthly_storage_budget_mb.saturating_mul(1_000_000));
        Ok(prefs)
    }

    fn update_display_policy(
        &self,
        update: UiDisplayPolicyUpdate,
    ) -> CoreResult<Vec<UiDisplayCaptureSetting>> {
        update.validate()?;
        let display_id = update.display_id.trim();
        let cadence = match update.cadence.as_str() {
            "auto" => DisplayCadence::Auto,
            "on_change" => DisplayCadence::OnChange,
            "interval" => DisplayCadence::Interval {
                seconds: update.interval_secs.ok_or_else(|| {
                    CoreError::InvalidInput("interval_secs is required for interval cadence".into())
                })?,
            },
            _ => {
                return Err(CoreError::InvalidInput(
                    "cadence must be auto, on_change, or interval".to_owned(),
                ))
            }
        };
        let policy = DisplayPolicy {
            enabled: update.enabled,
            cadence,
        };
        self.ui_preferences
            .save_display_policy(display_id, policy)?;
        self.display_policies.set(display_id.to_owned(), policy);
        Ok(self.display_capture_settings())
    }

    fn mutate_privacy_rule(
        &self,
        mutation: PrivacyRuleMutation,
    ) -> CoreResult<Vec<thendock_core::ExclusionRule>> {
        let mut next = self
            .policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        match mutation {
            PrivacyRuleMutation::Add { rule } => next.add_rule(rule)?,
            PrivacyRuleMutation::Update { rule } => next.update_rule(rule)?,
            PrivacyRuleMutation::Toggle { id, enabled } => next.set_enabled(&id, enabled)?,
            PrivacyRuleMutation::Remove { id } => {
                next.remove_rule(&id)?;
            }
            PrivacyRuleMutation::ResetDefaults => next.reset_defaults(),
            PrivacyRuleMutation::ApplyTemplate { template_id } => {
                next.apply_template(&template_id)?;
            }
        }
        next.validate()?;
        let policy_store =
            EncryptedJsonStore::new(self.config.policy_dir(), self.key_provider.clone());
        policy_store.put("exclusion-policy-v1", &next)?;
        let rules = next.rules.clone();
        *self
            .policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
        Ok(rules)
    }

    fn update_agent_source(
        &self,
        update: UiAgentSourceUpdate,
    ) -> CoreResult<Vec<UiAgentSourceSetting>> {
        update.validate()?;
        if self.adapters.is_agent_managed_by_env(&update.source) {
            return Err(CoreError::InvalidInput(
                "agent source is managed by environment variables".to_owned(),
            ));
        }
        let source = AgentSource::from_adapter_id(&update.source)
            .ok_or_else(|| CoreError::NotFound("unknown agent source".to_owned()))?;
        let cleaned_path = update
            .path
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        self.ui_preferences.save_agent_source(
            &update.source,
            StoredAgentSourceSetting {
                enabled: update.enabled,
                path: update.enabled.then_some(cleaned_path.clone()).flatten(),
            },
        )?;
        self.adapters.configure_agent_source(
            source,
            cleaned_path.as_deref().map(Path::new),
            update.enabled,
        )?;
        self.agent_source_settings()
    }

    fn update_ai_provider(&self, update: UiAiProviderUpdate) -> CoreResult<UiAiProviderSetting> {
        update.validate()?;
        if matches!(&self.config.ai_provider, AiProviderConfig::Command { .. }) {
            return Err(CoreError::InvalidInput(
                "AI provider is managed by environment variables".to_owned(),
            ));
        }
        if update.enabled {
            let program = update
                .program
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            self.ui_preferences
                .save_ai_provider(Some(StoredAiProviderSetting {
                    enabled: true,
                    program: program.clone(),
                    args: update.args.clone(),
                }))?;
            self.install_ai_provider(Arc::new(thendock_mcp::CommandAiProvider::new(
                PathBuf::from(program),
                update.args,
            )))?;
            *self
                .ai_configured_via_settings
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        } else {
            self.ui_preferences.save_ai_provider(None)?;
            self.disable_ai_provider();
            *self
                .ai_configured_via_settings
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = false;
        }
        self.ai_provider_setting()
    }

    fn purge_storage(&self) -> CoreResult<(thendock_core::DeleteReport, UiStorageUsage)> {
        let report = purge_expired_and_reconcile_blobs(
            &self.store,
            &self.blobs,
            &self.lifecycle,
            self.clock.now(),
        )?;
        self.storage_budget.invalidate();
        Ok((report, self.storage_usage()))
    }

    fn revoke_grant(&self, principal_id: &str) -> CoreResult<Vec<thendock_core::AgentGrant>> {
        let mut grant = self
            .grants
            .get(principal_id)
            .map_err(|error| CoreError::Storage(error.to_string()))?
            .ok_or_else(|| CoreError::NotFound(format!("grant `{principal_id}` not found")))?;
        grant.revoked = true;
        self.grants
            .put(grant)
            .map_err(|error| CoreError::Storage(error.to_string()))?;
        self.grants
            .list()
            .map_err(|error| CoreError::Storage(error.to_string()))
    }

    fn recent_audit(&self, limit: usize) -> CoreResult<Vec<thendock_core::AuditEvent>> {
        let mut events = self
            .audit
            .list()
            .map_err(|error| CoreError::Storage(error.to_string()))?;
        events.reverse();
        events.truncate(limit);
        Ok(events)
    }

    fn export_history(
        &self,
        principal: &Principal,
        request: UiExportRequest,
    ) -> CoreResult<UiExportResponse> {
        let format = crate::export::ExportFormat::parse(&request.format)?;
        let parse_ts =
            |raw: Option<&str>, field: &str| -> CoreResult<Option<chrono::DateTime<chrono::Utc>>> {
                match raw.map(str::trim).filter(|v| !v.is_empty()) {
                    None => Ok(None),
                    Some(text) => chrono::DateTime::parse_from_rfc3339(text)
                        .map(|dt| Some(dt.with_timezone(&chrono::Utc)))
                        .map_err(|_| {
                            CoreError::InvalidInput(format!("invalid `{field}` RFC3339 timestamp"))
                        }),
                }
            };
        let options = crate::export::ExportOptions {
            format,
            from: parse_ts(request.from.as_deref(), "from")?,
            to: parse_ts(request.to.as_deref(), "to")?,
            project: request.project.filter(|s| !s.trim().is_empty()),
            app: request.app.filter(|s| !s.trim().is_empty()),
            source: None,
            include_content: request.include_content,
            limit: request.limit.unwrap_or(crate::export::DEFAULT_EXPORT_LIMIT),
        };
        let bundle = AppRuntime::export_history(self, principal, &options)?;
        Ok(UiExportResponse {
            format: match bundle.format {
                crate::export::ExportFormat::Markdown => "markdown".to_owned(),
                crate::export::ExportFormat::Json => "json".to_owned(),
            },
            filename: bundle.filename,
            mime_type: bundle.mime_type,
            content: bundle.content,
            observation_count: bundle.observation_count,
            visual_evidence_count: bundle.visual_evidence_count,
            gap_count: bundle.gap_count,
            excluded_filtered: bundle.excluded_filtered,
            redacted: bundle.redacted,
        })
    }

    fn create_backup(&self, request: UiBackupCreateRequest) -> CoreResult<UiBackupCreateResponse> {
        request.validate()?;
        let fast_kdf = self.config.isolated
            || matches!(
                self.config.key_source,
                crate::config::KeySource::Passphrase { fast_kdf: true, .. }
            );
        let (archive, summary) = self
            .create_backup_bytes(&request.passphrase, fast_kdf)
            .map_err(|error| CoreError::Unavailable(error.to_string()))?;
        if archive.len() > crate::backup::MAX_UI_BACKUP_BYTES {
            return Err(CoreError::InvalidInput(
                "backup archive exceeds maximum UI download size; use the CLI".to_owned(),
            ));
        }
        let stamp = summary.created_at.format("%Y%m%dT%H%M%SZ");
        Ok(UiBackupCreateResponse {
            schema_version: summary.schema_version,
            entry_count: summary.entry_count,
            archive_bytes: summary.archive_bytes,
            archive_sha256: summary.archive_sha256,
            archive_base64: thendock_mcp::base64_encode(&archive),
            filename: format!("thendock-backup-{stamp}.tdb"),
        })
    }

    fn verify_backup(&self, request: UiBackupVerifyRequest) -> CoreResult<UiBackupVerifyResponse> {
        request.validate()?;
        let bytes = thendock_mcp::base64_decode(request.archive_base64.trim())
            .map_err(|_| CoreError::InvalidInput("invalid base64 backup archive".to_owned()))?;
        if bytes.len() > crate::backup::MAX_UI_BACKUP_BYTES {
            return Err(CoreError::InvalidInput(
                "backup archive exceeds maximum UI upload size".to_owned(),
            ));
        }
        let verification = crate::backup::verify_backup_bytes(&bytes, &request.passphrase)
            .map_err(|error| CoreError::PermissionDenied(error.to_string()))?;
        Ok(UiBackupVerifyResponse {
            valid: verification.valid,
            schema_version: verification.schema_version,
            source_key_kind: verification.source_key_kind,
            entry_count: verification.entry_count,
            total_entry_bytes: verification.total_entry_bytes,
            archive_sha256: verification.archive_sha256,
        })
    }

    fn restore_backup(
        &self,
        request: UiBackupRestoreRequest,
    ) -> CoreResult<UiBackupRestoreResponse> {
        request.validate()?;
        let target_dir = PathBuf::from(request.target_dir.trim());
        crate::backup::validate_target_dir(&target_dir)
            .map_err(|error| CoreError::InvalidInput(error.to_string()))?;
        if paths_overlap_active_data_dir(&self.config.data_dir, &target_dir) {
            return Err(CoreError::InvalidInput(
                "cannot restore backup directly over the active data directory".to_owned(),
            ));
        }
        let bytes = thendock_mcp::base64_decode(request.archive_base64.trim())
            .map_err(|_| CoreError::InvalidInput("invalid base64 backup archive".to_owned()))?;
        if bytes.len() > crate::backup::MAX_UI_BACKUP_BYTES {
            return Err(CoreError::InvalidInput(
                "backup archive exceeds maximum UI upload size".to_owned(),
            ));
        }
        let fast_kdf = self.config.isolated
            || matches!(
                self.config.key_source,
                crate::config::KeySource::Passphrase { fast_kdf: true, .. }
            );
        let report = crate::backup::restore_backup_bytes(
            &bytes,
            &request.passphrase,
            &request.passphrase,
            &target_dir,
            crate::backup::RestoreKeyMode::Passphrase,
            request.overwrite_existing,
            fast_kdf,
        )
        .map_err(|error| CoreError::InvalidInput(error.to_string()))?;
        Ok(UiBackupRestoreResponse {
            target_dir: report.target_dir,
            key_provider: report.key_provider,
            entry_count: report.entry_count,
            observations: report.observations,
            snapshots: report.snapshots,
            visual_evidence: report.visual_evidence,
            gaps: report.gaps,
            archive_sha256: report.archive_sha256,
        })
    }
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(exact) = fs::canonicalize(path) {
        return exact;
    }
    let mut missing = Vec::new();
    let mut cursor = path;
    while !cursor.exists() {
        if let Some(name) = cursor.file_name() {
            missing.push(name.to_owned());
        }
        match cursor.parent() {
            Some(parent) if parent != cursor => cursor = parent,
            _ => return path.to_path_buf(),
        }
    }
    let mut base = fs::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf());
    for part in missing.into_iter().rev() {
        base.push(part);
    }
    base
}

fn paths_overlap_active_data_dir(active: &Path, target: &Path) -> bool {
    let active_norm = canonicalize_best_effort(active);
    let target_norm = canonicalize_best_effort(target);
    target_norm == active_norm
        || target_norm.starts_with(&active_norm)
        || active_norm.starts_with(&target_norm)
}

fn path_basename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

fn probe_writable(data_dir: &Path) -> bool {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let path = data_dir.join(format!(".doctor-write-{}-{nonce}", std::process::id()));
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .is_ok();
    if created {
        let _ = fs::remove_file(&path);
    }
    created
}

fn write_ready_file(path: &Path, url: &str) -> Result<()> {
    if let Some(parent) = path.parent().filter(|value| !value.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temp, format!("{url}\n"))?;
    fs::rename(&temp, path)?;
    Ok(())
}

struct ActiveHotkeyGuard {
    slot: Arc<Mutex<Option<Arc<ManagedQuickSearchHotkey>>>>,
    manager: Arc<ManagedQuickSearchHotkey>,
}

impl Drop for ActiveHotkeyGuard {
    fn drop(&mut self) {
        self.manager.unregister();
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &self.manager))
        {
            *guard = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    use chrono::{TimeZone, Utc};
    use thendock_capture::{CaptureContext, CaptureOutcome, CaptureStatus};
    use thendock_core::{
        AgentGrant, CoreResult, DeleteReport, PermissionSet, RecordingState, Timestamp,
    };
    use thendock_mcp::GrantStore;
    use thendock_resource::ResourceSignals;
    use thendock_ui::{
        GlobalHotkey, GlobalHotkeyRegistrar, HotkeyCallback, HotkeyError, HotkeyRegistration,
    };

    use crate::scheduler::{
        ActivityFactory, CaptureContextProvider, CaptureFactory, RuntimeSchedulerConfig,
        RuntimeSchedulerHooks, SchedulerActivity, SchedulerCapture, SchedulerRetention,
    };
    use crate::tray::{NativeTrayCommand, TrayDriver, TrayHostActions, TraySession};
    use crate::ui_host::{UiChildHandle, UiChildLauncher};

    #[derive(Default)]
    struct Counts {
        activity_creates: AtomicUsize,
        activity_stops: AtomicUsize,
        capture_creates: AtomicUsize,
        capture_ticks: AtomicUsize,
        capture_stops: AtomicUsize,
    }

    struct TestActivity {
        counts: Arc<Counts>,
    }

    impl SchedulerActivity for TestActivity {
        fn set_paused(&mut self, _paused: bool) -> Result<(), String> {
            Ok(())
        }

        fn stop(&mut self) -> Result<(), String> {
            self.counts.activity_stops.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct TestCapture {
        counts: Arc<Counts>,
    }

    impl SchedulerCapture for TestCapture {
        fn start(&mut self) -> Result<(), String> {
            Ok(())
        }

        fn tick(&mut self, _context: &CaptureContext) -> Result<CaptureOutcome, String> {
            self.counts.capture_ticks.fetch_add(1, Ordering::SeqCst);
            Ok(CaptureOutcome {
                sampled_at: Utc.timestamp_opt(0, 0).single().expect("epoch"),
                events: Vec::new(),
                gap_ids_touched: Vec::new(),
            })
        }

        fn status(&self) -> Option<CaptureStatus> {
            Some(CaptureStatus {
                running: true,
                known_displays: 1,
                enabled_displays: 1,
                open_sessions: 0,
                buffered_frame_bytes: 0,
            })
        }

        fn stop(&mut self) -> Result<(), String> {
            self.counts.capture_stops.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct TestRetention;

    impl SchedulerRetention for TestRetention {
        fn purge(&self, _now: Timestamp) -> Result<DeleteReport, String> {
            Ok(DeleteReport::default())
        }
    }

    struct TestContext;

    impl CaptureContextProvider for TestContext {
        fn context(&self, recording_state: RecordingState) -> Result<CaptureContext, String> {
            Ok(CaptureContext {
                recording_state,
                ..CaptureContext::default()
            })
        }
    }

    fn install_test_scheduler(
        runtime: &mut AppRuntime,
        capture_tick_interval: Duration,
    ) -> Arc<Counts> {
        install_test_scheduler_with_poll(runtime, capture_tick_interval, Duration::from_millis(5))
    }

    fn install_test_scheduler_with_poll(
        runtime: &mut AppRuntime,
        capture_tick_interval: Duration,
        supervisor_poll_interval: Duration,
    ) -> Arc<Counts> {
        let counts = Arc::new(Counts::default());
        let activity_state = counts.clone();
        let activity_factory: ActivityFactory = Arc::new(move || {
            activity_state
                .activity_creates
                .fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(TestActivity {
                counts: activity_state.clone(),
            }) as Box<dyn SchedulerActivity>)
        });
        let capture_state = counts.clone();
        let capture_factory: CaptureFactory = Arc::new(move || {
            capture_state.capture_creates.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(TestCapture {
                counts: capture_state.clone(),
            }) as Box<dyn SchedulerCapture>)
        });
        let scheduler = RuntimeScheduler::new(
            RuntimeSchedulerConfig {
                capture_tick_interval,
                retention_purge_interval: Duration::from_secs(3600),
                activity_retry_interval: Duration::from_secs(60),
                supervisor_poll_interval,
                resource_signal_poll_interval: Duration::from_secs(60),
                agent_sync_interval: Duration::from_secs(300),
            },
            runtime.clock.clone(),
            runtime.recording.clone(),
            RuntimeSchedulerHooks::new(
                activity_factory,
                capture_factory,
                Arc::new(TestRetention),
                Arc::new(TestContext),
            )
            .with_consent_source(runtime.consent_store.clone())
            .with_module_source(runtime.modules.clone()),
        )
        .expect("test scheduler");
        runtime.runtime_scheduler = Arc::new(scheduler);
        counts
    }

    fn test_runtime(temp: &tempfile::TempDir) -> (AppRuntime, Arc<Counts>) {
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-runtime-passphrase", true);
        let mut runtime = AppRuntime::open(config).expect("open runtime");
        let counts = install_test_scheduler(&mut runtime, Duration::from_secs(60));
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
        runtime
            .grants()
            .put(AgentGrant {
                principal_id: "local-user".to_owned(),
                permissions,
                ..AgentGrant::default()
            })
            .expect("test grant");
        runtime
            .grant_recording_consent()
            .expect("explicit synthetic recording consent");
        (runtime, counts)
    }

    #[derive(Default)]
    struct ScriptedTrayHost {
        opens: AtomicUsize,
        exits: AtomicUsize,
        ui_entry: Mutex<Option<Arc<dyn TrayUiEntry>>>,
        shutdown: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
    }

    impl TrayHostActions for ScriptedTrayHost {
        fn open_ui(&self) -> CoreResult<()> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            self.ui_entry
                .lock()
                .expect("entry lock")
                .clone()
                .ok_or_else(|| CoreError::Unavailable("scripted_ui_entry_unavailable".into()))?
                .open()
        }

        fn request_exit(&self) -> CoreResult<()> {
            self.exits.fetch_add(1, Ordering::SeqCst);
            if let Some(shutdown) = self.shutdown.lock().expect("shutdown lock").as_ref() {
                shutdown.send_replace(true);
            }
            Ok(())
        }
    }

    struct ScriptedTrayDriver {
        host: Arc<ScriptedTrayHost>,
        commands: Vec<NativeTrayCommand>,
        registrar: Option<Arc<RecordingHotkeyRegistrar>>,
    }

    impl TrayDriver for ScriptedTrayDriver {
        fn make_host(
            &self,
            ui_entry: Arc<dyn TrayUiEntry>,
            shutdown: tokio::sync::watch::Sender<bool>,
        ) -> Arc<dyn TrayHostActions> {
            *self.host.ui_entry.lock().expect("entry lock") = Some(ui_entry);
            *self.host.shutdown.lock().expect("shutdown lock") = Some(shutdown);
            self.host.clone()
        }

        fn spawn(
            &self,
            controller: Arc<NativeTrayController>,
            _shutdown: tokio::sync::watch::Sender<bool>,
        ) -> std::result::Result<Box<dyn TraySession>, String> {
            let commands = self.commands.clone();
            let last_index = commands.len().saturating_sub(1);
            let join = std::thread::spawn(move || {
                for (index, command) in commands.into_iter().enumerate() {
                    let delay = if index == last_index {
                        Duration::from_millis(150)
                    } else {
                        Duration::from_millis(20)
                    };
                    std::thread::sleep(delay);
                    controller
                        .execute(command)
                        .map_err(|error| error.to_string())?;
                }
                Ok(())
            });
            Ok(Box::new(ScriptedTraySession { join }))
        }

        fn hotkey_registrar(&self) -> Option<Arc<dyn GlobalHotkeyRegistrar>> {
            self.registrar
                .clone()
                .map(|registrar| registrar as Arc<dyn GlobalHotkeyRegistrar>)
        }
    }

    #[derive(Default)]
    struct RecordingHotkeyRegistrar {
        registered: Mutex<Vec<GlobalHotkey>>,
        callback: Mutex<Option<HotkeyCallback>>,
        unregistered: Arc<AtomicUsize>,
    }

    struct RecordingHotkeyRegistration {
        unregistered: Arc<AtomicUsize>,
        active: AtomicBool,
    }

    impl HotkeyRegistration for RecordingHotkeyRegistration {
        fn unregister(&self) -> Result<(), HotkeyError> {
            if self.active.swap(false, Ordering::SeqCst) {
                self.unregistered.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }

        fn is_active(&self) -> bool {
            self.active.load(Ordering::SeqCst)
        }
    }

    impl Drop for RecordingHotkeyRegistration {
        fn drop(&mut self) {
            let _ = self.unregister();
        }
    }

    impl GlobalHotkeyRegistrar for RecordingHotkeyRegistrar {
        fn register(
            &self,
            hotkey: GlobalHotkey,
            callback: HotkeyCallback,
        ) -> Result<Box<dyn HotkeyRegistration>, HotkeyError> {
            self.registered
                .lock()
                .expect("registered lock")
                .push(hotkey);
            *self.callback.lock().expect("callback lock") = Some(callback);
            Ok(Box::new(RecordingHotkeyRegistration {
                unregistered: Arc::clone(&self.unregistered),
                active: AtomicBool::new(true),
            }))
        }
    }

    struct ScriptedTraySession {
        join: std::thread::JoinHandle<Result<(), String>>,
    }

    impl TraySession for ScriptedTraySession {
        fn request_exit(&self) {}

        fn join(self: Box<Self>) -> Result<(), String> {
            self.join
                .join()
                .map_err(|_| "scripted tray thread panicked".to_owned())?
        }
    }

    #[derive(Default)]
    struct ScriptedUiState {
        launches: AtomicUsize,
        focuses: AtomicUsize,
        running: AtomicBool,
        endpoints: Mutex<Vec<String>>,
    }

    struct ScriptedUiLauncher {
        state: Arc<ScriptedUiState>,
    }

    struct ScriptedUiChild {
        state: Arc<ScriptedUiState>,
    }

    impl UiChildHandle for ScriptedUiChild {
        fn is_running(&mut self) -> bool {
            self.state.running.load(Ordering::SeqCst)
        }

        fn focus(&mut self) -> CoreResult<()> {
            self.state.focuses.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn terminate(&mut self) {
            self.state.running.store(false, Ordering::SeqCst);
        }
    }

    impl UiChildLauncher for ScriptedUiLauncher {
        fn launch(
            &self,
            session: &thendock_ui::UiSessionLaunch,
        ) -> CoreResult<Box<dyn UiChildHandle>> {
            let mut wire = Vec::new();
            session
                .write_stdin(&mut wire)
                .map_err(|error| CoreError::Unavailable(error.to_string()))?;
            let json: serde_json::Value = serde_json::from_slice(&wire)
                .map_err(|error| CoreError::Unavailable(error.to_string()))?;
            assert!(json["bearer_token"]
                .as_str()
                .is_some_and(|token| token.len() == 64));
            self.state
                .endpoints
                .lock()
                .expect("endpoint lock")
                .push(json["endpoint"].as_str().expect("endpoint").to_owned());
            self.state.launches.fetch_add(1, Ordering::SeqCst);
            self.state.running.store(true, Ordering::SeqCst);
            Ok(Box::new(ScriptedUiChild {
                state: self.state.clone(),
            }))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_tray_host_starts_one_scheduler_reuses_open_and_releases_listener() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let (runtime, counts) = test_runtime(&temp);
        let host = Arc::new(ScriptedTrayHost::default());
        let ui_state = Arc::new(ScriptedUiState::default());
        let driver = ScriptedTrayDriver {
            host: host.clone(),
            commands: vec![
                NativeTrayCommand::Open,
                NativeTrayCommand::Open,
                NativeTrayCommand::Exit,
            ],
            registrar: None,
        };
        Arc::new(runtime)
            .serve_native_tray_with_driver(
                UiRunRequest {
                    bind: "127.0.0.1:0".parse().expect("loopback"),
                    ui_agent_id: "local-user".to_owned(),
                    requested_theme: None,
                    ready_file: None,
                    options: UiRunOptions {
                        duration: None,
                        runtime_enabled: true,
                        json_status: false,
                        diagnostic_browser: false,
                    },
                },
                &driver,
                Arc::new(ScriptedUiLauncher {
                    state: ui_state.clone(),
                }),
            )
            .await
            .expect("scripted native tray host");

        assert_eq!(host.opens.load(Ordering::SeqCst), 2);
        assert_eq!(host.exits.load(Ordering::SeqCst), 1);
        assert_eq!(counts.activity_creates.load(Ordering::SeqCst), 1);
        assert_eq!(counts.capture_creates.load(Ordering::SeqCst), 1);
        assert_eq!(counts.activity_stops.load(Ordering::SeqCst), 1);
        assert_eq!(counts.capture_stops.load(Ordering::SeqCst), 1);
        assert_eq!(ui_state.launches.load(Ordering::SeqCst), 1);
        assert_eq!(ui_state.focuses.load(Ordering::SeqCst), 1);
        let endpoint = ui_state
            .endpoints
            .lock()
            .expect("endpoint lock")
            .first()
            .expect("captured UI endpoint")
            .clone();
        let address = endpoint
            .strip_prefix("http://")
            .expect("loopback URL")
            .parse::<SocketAddr>()
            .expect("socket address");
        assert!(
            std::net::TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_err(),
            "native tray exit must release the UI listener"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_tray_registers_and_unregisters_the_global_quick_search_hotkey() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let (runtime, _) = test_runtime(&temp);
        let host = Arc::new(ScriptedTrayHost::default());
        let ui_state = Arc::new(ScriptedUiState::default());
        let registrar = Arc::new(RecordingHotkeyRegistrar::default());
        let driver = ScriptedTrayDriver {
            host: host.clone(),
            commands: vec![NativeTrayCommand::Exit],
            registrar: Some(registrar.clone()),
        };
        Arc::new(runtime)
            .serve_native_tray_with_driver(
                UiRunRequest {
                    bind: "127.0.0.1:0".parse().expect("loopback"),
                    ui_agent_id: "local-user".to_owned(),
                    requested_theme: None,
                    ready_file: None,
                    options: UiRunOptions {
                        duration: None,
                        runtime_enabled: true,
                        json_status: false,
                        diagnostic_browser: false,
                    },
                },
                &driver,
                Arc::new(ScriptedUiLauncher { state: ui_state }),
            )
            .await
            .expect("scripted native tray with quick-search hotkey");

        assert_eq!(
            *registrar.registered.lock().expect("registered lock"),
            vec![GlobalHotkey::quick_search()]
        );
        assert!(registrar.callback.lock().expect("callback lock").is_some());
        assert_eq!(registrar.unregistered.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn recording_tray_control_uses_shared_recording_controller() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let (runtime, _) = test_runtime(&temp);
        let recording = runtime.recording();
        let control = RecordingTrayControl::new(recording.clone(), runtime.consent_store.clone());
        assert!(!control.paused().expect("initial state"));
        control.set_paused(true).expect("pause");
        assert_eq!(recording.state().expect("state"), RecordingState::Paused);
        assert!(control.paused().expect("paused state"));
        control.set_paused(true).expect("idempotent pause");
        assert_eq!(recording.state().expect("state"), RecordingState::Paused);
        control.set_paused(false).expect("resume");
        assert_eq!(recording.state().expect("state"), RecordingState::Active);
        assert!(!control.paused().expect("active state"));
        control
            .set_paused(true)
            .expect("pause before external denial");
        runtime
            .consent_store
            .save(RecordingConsentState::Denied)
            .expect("simulate another process denial");
        assert!(control.set_paused(false).is_err());
        assert_eq!(recording.state().expect("state"), RecordingState::Paused);
        assert!(!recording.capture_consent_granted().unwrap());
    }

    fn wait_for_condition(label: &str, condition: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if condition() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for {label}");
    }

    #[test]
    fn persisted_consent_changes_reconcile_with_live_scheduler_and_never_override_pause() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-cross-process-passphrase", true);
        let mut primary = AppRuntime::open(config.clone()).expect("open primary runtime");
        let counts = install_test_scheduler(&mut primary, Duration::from_millis(10));
        let external = AppRuntime::open(config.clone()).expect("open external runtime");

        assert_eq!(
            primary.recording_consent(),
            RecordingConsentState::Undecided
        );
        assert_eq!(
            external.recording_consent(),
            RecordingConsentState::Undecided
        );
        assert!(!primary.recording().capture_consent_granted().unwrap());
        assert!(!external.recording().capture_consent_granted().unwrap());

        external
            .grant_recording_consent()
            .expect("external explicit grant");
        let scheduler = primary.scheduler();
        scheduler.start().expect("start primary scheduler");
        wait_for_condition("tasks start after external grant", || {
            let status = scheduler.status();
            status.activity.live
                && status.capture.live
                && counts.capture_ticks.load(Ordering::SeqCst) >= 1
        });
        assert!(primary.recording().capture_consent_granted().unwrap());
        assert_eq!(counts.activity_creates.load(Ordering::SeqCst), 1);
        assert_eq!(counts.capture_creates.load(Ordering::SeqCst), 1);

        let declined_at = std::time::Instant::now();
        external
            .decline_recording_consent()
            .expect("external decline");
        wait_for_condition("running tasks stop after external decline", || {
            let status = scheduler.status();
            !status.activity.live && !status.capture.live
        });
        assert!(
            declined_at.elapsed() < Duration::from_secs(1),
            "external decline must stop tasks within bounded scheduler polling"
        );
        assert!(!primary.recording().capture_consent_granted().unwrap());
        let stopped_ticks = counts.capture_ticks.load(Ordering::SeqCst);
        let stopped_runs = scheduler.status().capture.runs;
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(counts.capture_ticks.load(Ordering::SeqCst), stopped_ticks);
        assert_eq!(scheduler.status().capture.runs, stopped_runs);
        assert_eq!(counts.capture_stops.load(Ordering::SeqCst), 1);
        assert_eq!(counts.activity_stops.load(Ordering::SeqCst), 1);

        external
            .grant_recording_consent()
            .expect("external grant after decline");
        wait_for_condition("tasks restart after a new external grant", || {
            let status = scheduler.status();
            status.activity.live
                && status.capture.live
                && !status.paused
                && counts.capture_ticks.load(Ordering::SeqCst) > stopped_ticks
        });

        let undecided_at = std::time::Instant::now();
        external
            .consent_store
            .save(RecordingConsentState::Undecided)
            .expect("external undecided state");
        wait_for_condition("tasks stop after external undecided state", || {
            let status = scheduler.status();
            !status.activity.live && !status.capture.live
        });
        assert!(
            undecided_at.elapsed() < Duration::from_secs(1),
            "external undecided state must stop tasks within bounded scheduler polling"
        );
        let undecided_ticks = counts.capture_ticks.load(Ordering::SeqCst);
        let undecided_runs = scheduler.status().capture.runs;
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(counts.capture_ticks.load(Ordering::SeqCst), undecided_ticks);
        assert_eq!(scheduler.status().capture.runs, undecided_runs);

        external
            .grant_recording_consent()
            .expect("external grant after undecided");
        wait_for_condition("tasks restart after undecided grant", || {
            let status = scheduler.status();
            status.activity.live
                && status.capture.live
                && counts.capture_ticks.load(Ordering::SeqCst) > undecided_ticks
        });

        let paused = scheduler.pause().expect("manual pause");
        assert!(paused.paused);
        wait_for_condition("manual pause observed", || {
            scheduler.status().recording_state == RecordingState::Paused
        });
        let paused_ticks = counts.capture_ticks.load(Ordering::SeqCst);
        let paused_runs = scheduler.status().capture.runs;
        external
            .grant_recording_consent()
            .expect("repeat persistent grant with fresh transition");
        std::thread::sleep(Duration::from_millis(80));
        let after_repeat = scheduler.status();
        assert!(after_repeat.paused);
        assert_eq!(after_repeat.recording_state, RecordingState::Paused);
        assert_eq!(counts.capture_ticks.load(Ordering::SeqCst), paused_ticks);
        assert_eq!(after_repeat.capture.runs, paused_runs);

        let consent_file = fs::read_dir(temp.path().join("data").join("policy"))
            .expect("policy directory")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .find(|path| path.extension().and_then(|value| value.to_str()) == Some("tdj"))
            .expect("persisted consent record");
        let original_consent = fs::read(&consent_file).expect("read encrypted consent");
        let mut corrupted = original_consent.clone();
        *corrupted.last_mut().expect("consent ciphertext") ^= 0x01;
        let unknown_at = std::time::Instant::now();
        fs::write(&consent_file, corrupted).expect("corrupt consent record");
        wait_for_condition("tasks stop after external unknown state", || {
            let status = scheduler.status();
            !status.activity.live && !status.capture.live
        });
        assert!(
            unknown_at.elapsed() < Duration::from_secs(1),
            "external unknown state must stop tasks within bounded scheduler polling"
        );
        assert!(!primary.recording().capture_consent_granted().unwrap());
        let unknown_ticks = counts.capture_ticks.load(Ordering::SeqCst);
        let unknown_runs = scheduler.status().capture.runs;
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(counts.capture_ticks.load(Ordering::SeqCst), unknown_ticks);
        assert_eq!(scheduler.status().capture.runs, unknown_runs);

        fs::write(&consent_file, &original_consent).expect("restore original consent bytes");
        std::thread::sleep(Duration::from_millis(80));
        let still_stopped = scheduler.status();
        assert!(!still_stopped.activity.live);
        assert!(!still_stopped.capture.live);
        assert_eq!(counts.capture_ticks.load(Ordering::SeqCst), unknown_ticks);

        external
            .grant_recording_consent()
            .expect("fresh grant transition after unknown");
        wait_for_condition("tasks start only after fresh grant transition", || {
            let status = scheduler.status();
            status.activity.live
                && status.capture.live
                && counts.capture_ticks.load(Ordering::SeqCst) > unknown_ticks
        });

        external
            .decline_recording_consent()
            .expect("external decline after manual pause");
        wait_for_condition("tasks remain stopped after second decline", || {
            let status = scheduler.status();
            !status.activity.live && !status.capture.live
        });
        let final_ticks = counts.capture_ticks.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(counts.capture_ticks.load(Ordering::SeqCst), final_ticks);
        scheduler.stop().expect("stop primary scheduler");
        drop(primary);
        drop(external);

        let mut restarted = AppRuntime::open(config).expect("reopen after persisted decline");
        assert_eq!(restarted.recording_consent(), RecordingConsentState::Denied);
        assert_eq!(
            restarted.recording().state().unwrap(),
            RecordingState::Paused
        );
        assert!(!restarted.recording().capture_consent_granted().unwrap());
        let restarted_counts = install_test_scheduler(&mut restarted, Duration::from_millis(10));
        restarted
            .start_runtime()
            .expect("start restarted scheduler");
        std::thread::sleep(Duration::from_millis(80));
        let status = restarted.runtime_status();
        assert!(!status.activity.live);
        assert!(!status.capture.live);
        assert_eq!(restarted_counts.activity_creates.load(Ordering::SeqCst), 0);
        assert_eq!(restarted_counts.capture_creates.load(Ordering::SeqCst), 0);
        assert_eq!(restarted_counts.capture_ticks.load(Ordering::SeqCst), 0);
        restarted.stop_runtime().expect("stop restarted scheduler");
    }

    #[test]
    fn production_module_switches_stop_tasks_and_preserve_dependencies_across_restart() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-module-lifecycle-passphrase", true);
        let mut runtime = AppRuntime::open(config.clone()).expect("open runtime");
        let external = AppRuntime::open(config.clone()).expect("open external module writer");
        let counts = install_test_scheduler(&mut runtime, Duration::from_millis(10));
        runtime
            .grant_recording_consent()
            .expect("explicit synthetic consent");
        let scheduler = runtime.scheduler();
        scheduler.start().expect("start scheduler");
        wait_for_condition("default modules start", || {
            let status = scheduler.status();
            status.activity.live
                && status.capture.live
                && counts.capture_ticks.load(Ordering::SeqCst) >= 1
        });

        external
            .modules()
            .set_enabled(ResourceModule::ScreenCapture, false)
            .expect("disable capture");
        wait_for_condition("capture disabled", || {
            let status = scheduler.status();
            status.activity.live && !status.capture.live
        });
        let stopped_ticks = counts.capture_ticks.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(counts.capture_ticks.load(Ordering::SeqCst), stopped_ticks);
        assert_eq!(counts.activity_stops.load(Ordering::SeqCst), 0);

        external
            .modules()
            .set_enabled(ResourceModule::ScreenCapture, true)
            .expect("enable capture");
        wait_for_condition("capture restarted", || {
            scheduler.status().capture.live
                && counts.capture_ticks.load(Ordering::SeqCst) > stopped_ticks
        });

        external
            .modules()
            .set_enabled(ResourceModule::Activity, false)
            .expect("disable activity");
        wait_for_condition("activity and dependent capture stopped", || {
            let status = scheduler.status();
            !status.activity.live && !status.capture.live
        });
        let state = runtime.module_state();
        assert_eq!(
            state
                .dependency_blocked_modules
                .get(&ResourceModule::ScreenCapture),
            Some(&vec![ResourceModule::Activity])
        );
        assert!(state
            .configured_modules
            .contains(&ResourceModule::ScreenCapture));
        let capture = runtime.module_availability(ResourceModule::ScreenCapture);
        assert!(!capture.allowed);
        assert!(capture.reasons.iter().any(|reason| matches!(
            reason,
            thendock_resource::ModuleBlockReason::DependencyDisabled { dependencies }
                if dependencies == &vec![ResourceModule::Activity]
        )));

        external
            .modules()
            .set_enabled(ResourceModule::Activity, true)
            .expect("enable activity");
        wait_for_condition("dependency clears and tasks restart", || {
            let status = scheduler.status();
            status.activity.live && status.capture.live
        });
        external
            .modules()
            .set_enabled(ResourceModule::Mcp, false)
            .expect("disable MCP");
        external
            .modules()
            .set_enabled(ResourceModule::RestoreAdapters, false)
            .expect("disable restore adapters");
        external
            .modules()
            .set_enabled(ResourceModule::AgentAdapters, false)
            .expect("disable agent adapters");

        scheduler.stop().expect("stop scheduler");
        drop(external);
        drop(runtime);
        let restarted = AppRuntime::open(config).expect("restart runtime");
        let state = restarted.module_state();
        assert!(!state.configured_modules.contains(&ResourceModule::Mcp));
        assert!(!state
            .configured_modules
            .contains(&ResourceModule::RestoreAdapters));
        assert!(!state
            .configured_modules
            .contains(&ResourceModule::AgentAdapters));
        assert!(state.configured_modules.contains(&ResourceModule::Activity));
        assert!(state
            .configured_modules
            .contains(&ResourceModule::ScreenCapture));
        assert!(state.config_revision != "default-v1");
    }

    #[test]
    fn battery_and_load_recovery_do_not_override_user_disabled_modules() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let runtime = AppRuntime::open(
            AppConfig::isolated(temp.path().join("data"))
                .with_passphrase("synthetic-resource-policy-passphrase", true),
        )
        .expect("open runtime");
        let modules = runtime.modules();
        modules
            .set_enabled(ResourceModule::Ocr, true)
            .expect("enable OCR for policy test");
        modules
            .set_enabled(ResourceModule::Indexing, false)
            .expect("user disables indexing");

        let start = runtime.clock.now();
        let mut battery = ResourceSignals::healthy(start, u64::MAX);
        battery.on_battery = true;
        let degraded = modules.evaluate_resource_signals(&battery);
        let ocr = degraded.availability(ResourceModule::Ocr);
        assert!(!ocr.allowed);
        assert!(ocr.reasons.iter().any(|reason| matches!(
            reason,
            thendock_resource::ModuleBlockReason::PolicyDeferred { .. }
        )));
        assert!(!degraded
            .effective_modules
            .contains(&ResourceModule::Indexing));

        let mut recovering =
            ResourceSignals::healthy(start + chrono::Duration::seconds(1), u64::MAX);
        recovering.on_battery = false;
        assert!(
            !modules
                .evaluate_resource_signals(&recovering)
                .availability(ResourceModule::Ocr)
                .allowed
        );

        let mut recovered =
            ResourceSignals::healthy(start + chrono::Duration::seconds(61), u64::MAX);
        recovered.on_battery = false;
        let healthy = modules.evaluate_resource_signals(&recovered);
        assert!(healthy.availability(ResourceModule::Ocr).allowed);
        assert!(!healthy
            .configured_modules
            .contains(&ResourceModule::Indexing));
        assert!(!healthy
            .effective_modules
            .contains(&ResourceModule::Indexing));
        assert!(!healthy.availability(ResourceModule::Indexing).allowed);
    }

    #[test]
    fn concurrent_consent_reads_and_many_transitions_never_fail_or_corrupt() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-consent-contention-passphrase", true);
        let mut primary = AppRuntime::open(config.clone()).expect("open primary runtime");
        let counts = install_test_scheduler_with_poll(
            &mut primary,
            Duration::from_millis(5),
            Duration::from_millis(1),
        );
        let external = AppRuntime::open(config.clone()).expect("open external runtime");
        let scheduler = primary.scheduler();
        external
            .grant_recording_consent()
            .expect("seed consented state before contention");
        let mut saved_states = vec![external.consent_store.snapshot()];
        scheduler
            .start()
            .expect("start consent reconcile scheduler");

        let stop = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..2 {
            let store = primary.consent_store.clone();
            let stop = stop.clone();
            readers.push(std::thread::spawn(move || {
                let mut reads = 0_usize;
                let mut snapshots = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let snapshot = store.snapshot();
                    reads += 1;
                    snapshots.push(snapshot);
                    std::thread::yield_now();
                }
                (reads, snapshots)
            }));
        }

        let mut write_error = None;
        for transition in 0..64_u32 {
            let expected = if transition % 2 == 0 {
                RecordingConsentState::Denied
            } else {
                RecordingConsentState::Granted
            };
            let result = if expected == RecordingConsentState::Denied {
                external.decline_recording_consent()
            } else {
                external.grant_recording_consent()
            }
            .map(|_| ());
            if let Err(error) = result {
                write_error = Some(format!("transition {transition}: {error:#}"));
                break;
            }
            let saved = external.consent_store.snapshot();
            if saved.state != expected
                || saved.transition_id == saved_states.last().unwrap().transition_id
            {
                write_error = Some(format!(
                    "transition {transition} was not durably visible: {saved:?}"
                ));
                break;
            }
            saved_states.push(saved);
        }
        if write_error.is_none() {
            if let Err(error) = external.decline_recording_consent() {
                write_error = Some(format!("final decline: {error:#}"));
            } else {
                let saved = external.consent_store.snapshot();
                if saved.state != RecordingConsentState::Denied
                    || saved.transition_id == saved_states.last().unwrap().transition_id
                {
                    write_error = Some(format!("final decline was not visible: {saved:?}"));
                } else {
                    saved_states.push(saved);
                }
            }
        }
        stop.store(true, Ordering::SeqCst);
        let mut total_reads = 0_usize;
        let mut reader_histories = Vec::new();
        for reader in readers {
            let (reads, snapshots) = reader.join().expect("consent reader thread");
            total_reads += reads;
            reader_histories.push(snapshots);
        }

        assert!(
            write_error.is_none(),
            "consent write failed: {write_error:?}"
        );
        let state_indices: std::collections::HashMap<&str, usize> = saved_states
            .iter()
            .enumerate()
            .map(|(index, snapshot)| (snapshot.transition_id.as_str(), index))
            .collect();
        for snapshots in reader_histories {
            let mut last_seen = 0_usize;
            for snapshot in snapshots {
                assert_ne!(
                    snapshot.state,
                    RecordingConsentState::Unknown,
                    "reader observed an unreadable or corrupt consent record"
                );
                let index = *state_indices
                    .get(snapshot.transition_id.as_str())
                    .unwrap_or_else(|| {
                        panic!("reader observed a transition that was never saved: {snapshot:?}")
                    });
                assert_eq!(snapshot.state, saved_states[index].state);
                assert!(
                    index >= last_seen,
                    "reader state regressed from transition {last_seen} to {index}"
                );
                last_seen = index;
            }
        }
        assert!(
            total_reads >= 100,
            "stress test did not produce enough concurrent reads"
        );

        wait_for_condition("stress final consent stops tasks", || {
            let status = scheduler.status();
            !status.activity.live && !status.capture.live
        });
        let final_ticks = counts.capture_ticks.load(Ordering::SeqCst);
        let final_runs = scheduler.status().capture.runs;
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(counts.capture_ticks.load(Ordering::SeqCst), final_ticks);
        assert_eq!(scheduler.status().capture.runs, final_runs);

        let external_final = external.consent_store.snapshot();
        let primary_final = primary.consent_store.snapshot();
        assert_eq!(external_final.state, RecordingConsentState::Denied);
        assert_eq!(primary_final, external_final);
        let restarted = AppRuntime::open(config).expect("reopen after contention");
        assert_eq!(restarted.recording_consent(), RecordingConsentState::Denied);
        assert_eq!(
            restarted.recording().state().unwrap(),
            RecordingState::Paused
        );
        scheduler.stop().expect("stop stress scheduler");
    }

    #[test]
    fn explicit_theme_is_persisted_and_missing_theme_reloads_it() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-theme-runtime-passphrase", true);
        let runtime = AppRuntime::open(config.clone()).expect("open runtime");
        assert_eq!(
            runtime
                .resolve_ui_theme(Some(ThemePreference::Dark))
                .expect("persist explicit theme"),
            ThemePreference::Dark
        );
        assert_eq!(
            runtime.resolve_ui_theme(None).expect("load stored theme"),
            ThemePreference::Dark
        );
        runtime
            .resolve_ui_theme(Some(ThemePreference::System))
            .expect("replace stored theme");
        drop(runtime);

        let reopened = AppRuntime::open(config).expect("reopen runtime");
        assert_eq!(
            reopened
                .resolve_ui_theme(None)
                .expect("reload stored theme"),
            ThemePreference::System
        );
    }

    async fn wait_for_ready(runtime: &AppRuntime, ready_path: &Path) -> String {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(contents) = fs::read_to_string(ready_path) {
                let value = contents.trim().to_owned();
                let status = runtime.runtime_status();
                if !value.is_empty()
                    && status.running
                    && status.activity.live
                    && status.capture.live
                {
                    return value;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "UI runtime did not become ready"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn session_client(session: &UiSessionSecret, origin: &str) -> reqwest::Client {
        let mut wire = Vec::new();
        session.write_stdin(&mut wire).expect("session JSON");
        let value: serde_json::Value = serde_json::from_slice(&wire).expect("session value");
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", value["bearer_token"].as_str().expect("bearer"))
                .parse()
                .expect("authorization header"),
        );
        headers.insert(
            "x-thendock-csrf",
            value["csrf_token"]
                .as_str()
                .expect("csrf")
                .parse()
                .expect("csrf header"),
        );
        headers.insert(
            reqwest::header::ORIGIN,
            origin.parse().expect("origin header"),
        );
        reqwest::Client::builder()
            .no_proxy()
            .default_headers(headers)
            .build()
            .expect("authenticated test client")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ui_close_request_stops_runtime_listener_and_capture() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let (runtime, counts) = test_runtime(&temp);
        let runtime = Arc::new(runtime);
        let ready_path = temp.path().join("ui-ready.txt");
        let session = UiSessionSecret::generate().expect("session");
        let child_session = session.clone();
        let task_runtime = runtime.clone();
        let ready_clone = ready_path.clone();
        let join = tokio::spawn(async move {
            task_runtime
                .serve_ui_with_optional_theme_and_session(
                    "127.0.0.1:0".parse().expect("loopback"),
                    "local-user".to_owned(),
                    Some(ThemePreference::System),
                    Some(ready_clone),
                    UiRunOptions::default(),
                    child_session,
                )
                .await
        });
        let base = wait_for_ready(&runtime, &ready_path).await;
        let client = session_client(&session, &base);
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
        let status = tokio::time::timeout(Duration::from_secs(5), join)
            .await
            .expect("UI close timeout")
            .expect("UI task")
            .expect("UI serve");
        assert!(!status.running);
        assert_eq!(counts.activity_stops.load(Ordering::SeqCst), 1);
        assert_eq!(counts.capture_stops.load(Ordering::SeqCst), 1);
        assert!(!runtime.runtime_status().running);
        assert!(!runtime.runtime_status().activity.live);
        assert!(!runtime.runtime_status().capture.live);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn duration_and_external_shutdown_stop_runtime_resources() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let (runtime, counts) = test_runtime(&temp);
        let runtime = Arc::new(runtime);

        let ready_path = temp.path().join("duration-ready.txt");
        let duration_session = UiSessionSecret::generate().expect("duration session");
        let task_runtime = runtime.clone();
        let ready_clone = ready_path.clone();
        let join = tokio::spawn(async move {
            task_runtime
                .serve_ui_with_optional_theme_and_session(
                    "127.0.0.1:0".parse().expect("loopback"),
                    "local-user".to_owned(),
                    Some(ThemePreference::System),
                    Some(ready_clone),
                    UiRunOptions {
                        duration: Some(Duration::from_millis(120)),
                        runtime_enabled: true,
                        json_status: false,
                        diagnostic_browser: false,
                    },
                    duration_session,
                )
                .await
        });
        let _base = wait_for_ready(&runtime, &ready_path).await;
        let status = tokio::time::timeout(Duration::from_secs(5), join)
            .await
            .expect("duration timeout")
            .expect("duration task")
            .expect("duration serve");
        assert!(!status.running);
        assert_eq!(counts.activity_stops.load(Ordering::SeqCst), 1);
        assert_eq!(counts.capture_stops.load(Ordering::SeqCst), 1);

        let ready_path = temp.path().join("shutdown-ready.txt");
        let shutdown_session = UiSessionSecret::generate().expect("shutdown session");
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let task_runtime = runtime.clone();
        let ready_clone = ready_path.clone();
        let join = tokio::spawn(async move {
            task_runtime
                .serve_ui_with_shutdown(
                    UiRunRequest {
                        bind: "127.0.0.1:0".parse().expect("loopback"),
                        ui_agent_id: "local-user".to_owned(),
                        requested_theme: Some(ThemePreference::System),
                        ready_file: Some(ready_clone),
                        options: UiRunOptions::default(),
                    },
                    shutdown_session,
                    async move {
                        let _ = shutdown_rx.await;
                    },
                )
                .await
        });
        let _base = wait_for_ready(&runtime, &ready_path).await;
        shutdown_tx.send(()).expect("send shutdown");
        let status = tokio::time::timeout(Duration::from_secs(5), join)
            .await
            .expect("shutdown timeout")
            .expect("shutdown task")
            .expect("shutdown serve");
        assert!(!status.running);
        assert_eq!(counts.activity_stops.load(Ordering::SeqCst), 2);
        assert_eq!(counts.capture_stops.load(Ordering::SeqCst), 2);
        assert!(!runtime.runtime_status().running);
        assert!(!runtime.runtime_status().activity.live);
        assert!(!runtime.runtime_status().capture.live);
    }

    #[test]
    fn ai_provider_defaults_off_supports_explicit_opt_in_and_disables_cleanly() {
        use thendock_core::{Capabilities, Observation, PermissionSet, SourceKind, SourceRef};
        use thendock_mcp::{
            AiProviderCitation, AiProviderError, AiProviderResponse, AiRequest, AskRequest,
            AskStatus, CloudAiProvider, GrantStore,
        };

        struct StubAiProvider;
        impl CloudAiProvider for StubAiProvider {
            fn query(&self, _request: AiRequest) -> Result<AiProviderResponse, AiProviderError> {
                Ok(AiProviderResponse {
                    answer: "Synthetic grounded answer".to_owned(),
                    citations: vec![
                        AiProviderCitation {
                            evidence_id: "obs-ai-1".to_owned(),
                        },
                        AiProviderCitation {
                            evidence_id: "obs-hallucinated".to_owned(),
                        },
                    ],
                })
            }
        }

        let temp = tempfile::TempDir::new().expect("temp dir");
        let runtime = AppRuntime::open(
            AppConfig::isolated(temp.path().join("data"))
                .with_passphrase("synthetic-ai-optin-passphrase", true),
        )
        .expect("open default runtime");
        assert_eq!(runtime.doctor().unwrap().ai.status, "not_configured");
        assert_eq!(runtime.doctor().unwrap().ai.backend, "none");

        let mut permissions = PermissionSet::new();
        permissions.insert(PermissionScope::SearchMetadata);
        permissions.insert(PermissionScope::ReadFileContent);
        runtime
            .grants()
            .put(thendock_core::AgentGrant {
                principal_id: "local-user".to_owned(),
                permissions,
                ..thendock_core::AgentGrant::default()
            })
            .expect("seed grant");
        let now = runtime.clock.now();
        runtime
            .store()
            .insert_observation(&Observation {
                id: "obs-ai-1".to_owned(),
                device_id: "dev-1".to_owned(),
                source: SourceRef::new(SourceKind::Editor, "synthetic-editor"),
                object_id: "obj-1".to_owned(),
                observed_at: now,
                recorded_at: now,
                capabilities: Capabilities::view_only(),
                title: Some("AlphaBuildNote".to_owned()),
                app: Some("SyntheticCode".to_owned()),
                project: Some("proj".to_owned()),
                uri: None,
                searchable_text: Some("ERROR_AI_TEST_42".to_owned()),
                version: None,
                git: None,
                restore: None,
                payload: serde_json::json!({}),
            })
            .expect("insert obs");

        let principal = Principal {
            id: "local-user".to_owned(),
            kind: PrincipalKind::User,
            display_name: None,
        };
        let req = AskRequest {
            question: "ERROR_AI_TEST_42".to_owned(),
            max_snippets: Some(3),
            include_screenshots: false,
            search: thendock_core::SearchQuery::default(),
        };
        let offline = runtime
            .application()
            .ask_ai(&principal, req.clone())
            .expect("offline fallback");
        assert_eq!(offline.status, AskStatus::Offline);
        assert_eq!(offline.local_results.len(), 1);

        // Explicit opt-in provider answers with verified citations and drops hallucinated ones.
        runtime
            .install_ai_provider(Arc::new(StubAiProvider))
            .expect("install stub provider");
        let answered = runtime
            .application()
            .ask_ai(&principal, req.clone())
            .expect("answered");
        assert_eq!(answered.status, AskStatus::Answered);
        assert_eq!(
            answered.answer.as_deref(),
            Some("Synthetic grounded answer")
        );
        assert_eq!(answered.citations.len(), 1);
        assert_eq!(answered.citations[0].evidence_id, "obs-ai-1");
        assert_eq!(answered.unresolved_citations, 1);

        // Disabling reverts cleanly to offline fallback.
        assert!(runtime.disable_ai_provider());
        let after_disable = runtime
            .application()
            .ask_ai(&principal, req)
            .expect("offline after disable");
        assert_eq!(after_disable.status, AskStatus::Offline);
        assert_eq!(after_disable.error_code.as_deref(), Some("ai_disabled"));

        // Audit trail records explicit ai_query entries.
        let audit_text = std::fs::read_to_string(runtime.config().audit_path()).expect("audit log");
        assert!(audit_text.contains("ai_query"));

        // Config opt-in reports configured_on_demand without leaking binary path.
        let opt_in = AppRuntime::open(
            AppConfig::isolated(temp.path().join("data-optin"))
                .with_passphrase("synthetic-ai-optin-passphrase-2", true)
                .with_ai_command(r"C:\secret\local\ai-helper.exe", Vec::new()),
        )
        .expect("open opt-in runtime");
        let ai_report = opt_in.doctor().unwrap().ai;
        assert_eq!(ai_report.backend, "command-explicit");
        assert_eq!(ai_report.status, "configured_on_demand");
        assert!(!ai_report
            .detail
            .unwrap_or_default()
            .contains("ai-helper.exe"));
    }

    #[test]
    fn settings_management_persists_encrypted_rules_and_hot_reloads_limits() {
        use thendock_core::{ExclusionKind, ExclusionRule, PermissionSet};
        use thendock_mcp::GrantStore;

        let temp = tempfile::TempDir::new().expect("temp dir");
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-settings-passphrase", true);
        let runtime = AppRuntime::open(config.clone()).expect("open runtime");

        // Add custom privacy rule -> encrypted on disk & hot-reloaded in live policy.
        let rules = runtime
            .mutate_privacy_rule(PrivacyRuleMutation::Add {
                rule: ExclusionRule {
                    id: "custom-secret".to_owned(),
                    kind: ExclusionKind::Website,
                    pattern: "*vault-secret.example.test*".to_owned(),
                    enabled: true,
                    builtin: false,
                },
            })
            .expect("add privacy rule");
        assert!(rules.iter().any(|r| r.id == "custom-secret"));
        let policy_live = runtime.policy.read().unwrap().clone();
        assert!(
            !policy_live
                .evaluate_window(&thendock_privacy::WindowContext {
                    process: Some("msedge".to_owned()),
                    title: Some("Benign".to_owned()),
                    website: Some("https://vault-secret.example.test/home".to_owned()),
                })
                .allowed
        );
        // Zero plaintext rule pattern in encrypted policy directory.
        for entry in std::fs::read_dir(config.policy_dir()).expect("policy dir") {
            let bytes = std::fs::read(entry.expect("entry").path()).expect("bytes");
            assert!(
                !bytes
                    .windows(b"vault-secret.example.test".len())
                    .any(|w| w == b"vault-secret.example.test"),
                "plaintext exclusion pattern leaked on disk"
            );
        }

        // Toggle rule off -> live policy allows immediately.
        runtime
            .mutate_privacy_rule(PrivacyRuleMutation::Toggle {
                id: "custom-secret".to_owned(),
                enabled: false,
            })
            .expect("toggle rule");
        assert!(
            runtime
                .policy
                .read()
                .unwrap()
                .evaluate_window(&thendock_privacy::WindowContext {
                    process: Some("msedge".to_owned()),
                    title: Some("Benign".to_owned()),
                    website: Some("https://vault-secret.example.test/home".to_owned()),
                })
                .allowed
        );

        // Update retention days & quota MB -> hot-updates lifecycle & storage monitor.
        let prefs = UiUserPreferences {
            retention_days: 14,
            monthly_storage_budget_mb: 2500,
            autostart_enabled: true,
            quick_search_hotkey: "Ctrl+Shift+K".to_owned(),
            office_suite_preference: "wps".to_owned(),
        };
        let saved = runtime
            .update_preferences(prefs.clone())
            .expect("update preferences");
        assert_eq!(saved, prefs);
        assert_eq!(runtime.lifecycle.retention_policy().unwrap().days, 14);
        assert_eq!(runtime.storage_usage().monthly_budget_bytes, 2_500_000_000);
        assert_eq!(
            *runtime.office_suite_preference.read().unwrap(),
            OfficeSuiteSelection::Wps
        );

        // Update per-display capture policy and verify persistence across reopen.
        let displays = runtime
            .update_display_policy(UiDisplayPolicyUpdate {
                display_id: "DISPLAY-TEST-2".to_owned(),
                enabled: false,
                cadence: "interval".to_owned(),
                interval_secs: Some(120),
            })
            .expect("update display policy");
        let updated = displays
            .iter()
            .find(|d| d.display_id == "DISPLAY-TEST-2")
            .expect("display entry present");
        assert!(!updated.enabled);
        assert_eq!(updated.cadence, "interval");
        assert_eq!(updated.interval_secs, Some(120));
        assert_eq!(
            runtime.display_policies.snapshot()["DISPLAY-TEST-2"],
            DisplayPolicy {
                enabled: false,
                cadence: DisplayCadence::Interval { seconds: 120 },
            }
        );

        // Verify doctor unknown_capabilities no longer emits stale OCR/Agent claims.
        let caps = runtime.doctor().expect("doctor").unknown_capabilities;
        assert!(caps
            .iter()
            .all(|line| !line.contains("no OCR worker is connected")));
        assert!(caps
            .iter()
            .all(|line| !line.contains("agent session reopening is not connected")));

        // Verify active hotkey manager rebinds on preference update.
        let hotkey_registrar = Arc::new(RecordingHotkeyRegistrar::default());
        let controller = Arc::new(QuickSearchController::new(Arc::new(NoopShellHost)));
        let manager = Arc::new(
            ManagedQuickSearchHotkey::new(
                hotkey_registrar.clone(),
                controller,
                GlobalHotkey::quick_search(),
            )
            .expect("initial hotkey"),
        );
        *runtime.hotkey_manager.lock().unwrap() = Some(manager.clone());
        let next_prefs = UiUserPreferences {
            quick_search_hotkey: "Alt+F9".to_owned(),
            ..prefs.clone()
        };
        runtime
            .update_preferences(next_prefs.clone())
            .expect("rebind hotkey via preferences");
        assert_eq!(
            manager.current().expect("current hotkey").to_chord_string(),
            "Alt+F9"
        );
        *runtime.hotkey_manager.lock().unwrap() = None;
        manager.unregister();

        // Revoke grant.
        let mut perms = PermissionSet::new();
        perms.insert(PermissionScope::SearchMetadata);
        runtime
            .grants()
            .put(thendock_core::AgentGrant {
                principal_id: "demo-agent".to_owned(),
                permissions: perms,
                ..thendock_core::AgentGrant::default()
            })
            .expect("seed demo agent");
        let grants = runtime.revoke_grant("demo-agent").expect("revoke grant");
        assert!(
            grants
                .iter()
                .find(|g| g.principal_id == "demo-agent")
                .unwrap()
                .revoked
        );

        // Purge & audit succeed cleanly.
        let (_deleted, usage) = runtime.purge_storage().expect("purge storage");
        assert_eq!(usage.monthly_budget_bytes, 2_500_000_000);
        let _audit = runtime.recent_audit(10).expect("recent audit");

        // Reopen runtime -> rule, preferences, office suite, and display policies persist.
        drop(runtime);
        let reopened = AppRuntime::open(config).expect("reopen runtime");
        let snap = reopened.settings_snapshot().expect("snapshot after reopen");
        assert_eq!(snap.preferences, next_prefs);
        assert_eq!(reopened.lifecycle.retention_policy().unwrap().days, 14);
        assert_eq!(
            *reopened.office_suite_preference.read().unwrap(),
            OfficeSuiteSelection::Wps
        );
        assert!(snap
            .displays
            .iter()
            .any(|d| d.display_id == "DISPLAY-TEST-2"
                && !d.enabled
                && d.cadence == "interval"
                && d.interval_secs == Some(120)));
        assert!(snap
            .privacy_rules
            .iter()
            .any(|r| r.id == "custom-secret" && !r.enabled));
    }

    #[test]
    fn settings_templates_agent_sources_and_ai_provider_persist_encrypted_without_leaks() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-a4-passphrase", true);
        let runtime = AppRuntime::open(config.clone()).expect("open runtime");

        // Apply privacy template twice -> idempotent, adds rules once.
        let before = runtime.settings_snapshot().unwrap().privacy_rules.len();
        let after_first = runtime
            .mutate_privacy_rule(PrivacyRuleMutation::ApplyTemplate {
                template_id: "personal_im".to_owned(),
            })
            .expect("apply template");
        assert!(after_first.len() > before);
        assert!(after_first.iter().any(|r| r.id == "tpl-im-wechat"));
        let after_second = runtime
            .mutate_privacy_rule(PrivacyRuleMutation::ApplyTemplate {
                template_id: "personal_im".to_owned(),
            })
            .expect("apply template idempotent");
        assert_eq!(after_first.len(), after_second.len());
        assert!(runtime
            .mutate_privacy_rule(PrivacyRuleMutation::ApplyTemplate {
                template_id: "nonexistent".to_owned(),
            })
            .is_err());

        // Enable Codex agent source with synthetic path -> encrypted on disk, basename only in UI.
        let agent_dir = temp.path().join("synthetic-codex-secret-dir");
        std::fs::create_dir_all(&agent_dir).unwrap();
        let sources = runtime
            .update_agent_source(UiAgentSourceUpdate {
                source: "codex".to_owned(),
                enabled: true,
                path: Some(agent_dir.display().to_string()),
            })
            .expect("enable codex source");
        let codex = sources.iter().find(|s| s.source == "codex").unwrap();
        assert!(codex.enabled);
        assert!(codex.configured);
        assert_eq!(
            codex.path_name.as_deref(),
            Some("synthetic-codex-secret-dir")
        );
        assert!(!serde_json::to_string(&sources)
            .unwrap()
            .contains(&temp.path().display().to_string()));
        let doc = runtime.doctor().expect("doctor");
        assert_eq!(
            doc.agent_sources
                .iter()
                .find(|s| s.name == "codex")
                .unwrap()
                .status,
            "configured_read_only"
        );

        // Enable on-demand AI provider -> doctor & snapshot omit full path and secret args.
        let ai_bin = temp.path().join("secret-ai-bin.exe");
        let ai_setting = runtime
            .update_ai_provider(UiAiProviderUpdate {
                enabled: true,
                program: Some(ai_bin.display().to_string()),
                args: vec!["--token-flag".to_owned(), "synthetic-arg-secret".to_owned()],
            })
            .expect("enable ai provider");
        assert!(ai_setting.enabled);
        assert_eq!(ai_setting.source, "settings");
        assert_eq!(
            ai_setting.program_name.as_deref(),
            Some("secret-ai-bin.exe")
        );
        assert_eq!(ai_setting.arg_count, 2);
        let ai_json = serde_json::to_string(&ai_setting).unwrap();
        assert!(!ai_json.contains("synthetic-arg-secret"));
        assert!(!ai_json.contains(&temp.path().display().to_string()));
        let doc = runtime.doctor().expect("doctor after ai");
        assert_eq!(doc.ai.status, "configured_on_demand");
        let doc_json = serde_json::to_string(&doc).unwrap();
        assert!(!doc_json.contains("secret-ai-bin.exe"));
        assert!(!doc_json.contains("synthetic-arg-secret"));

        // Verify zero plaintext secret path or arg in preferences dir.
        for entry in std::fs::read_dir(config.preferences_dir()).expect("prefs dir") {
            let bytes = std::fs::read(entry.expect("entry").path()).expect("bytes");
            assert!(!bytes
                .windows(b"synthetic-arg-secret".len())
                .any(|w| w == b"synthetic-arg-secret"));
            assert!(!bytes
                .windows(b"synthetic-codex-secret-dir".len())
                .any(|w| w == b"synthetic-codex-secret-dir"));
        }

        // Reopen runtime -> persisted settings reload cleanly.
        drop(runtime);
        let reopened = AppRuntime::open(config).expect("reopen runtime");
        let doc2 = reopened.doctor().expect("doctor reopened");
        assert_eq!(
            doc2.agent_sources
                .iter()
                .find(|s| s.name == "codex")
                .unwrap()
                .status,
            "configured_read_only"
        );
        assert_eq!(doc2.ai.status, "configured_on_demand");

        // Disable both cleanly.
        let disabled_sources = reopened
            .update_agent_source(UiAgentSourceUpdate {
                source: "codex".to_owned(),
                enabled: false,
                path: None,
            })
            .expect("disable codex");
        assert!(
            !disabled_sources
                .iter()
                .find(|s| s.source == "codex")
                .unwrap()
                .configured
        );
        let disabled_ai = reopened
            .update_ai_provider(UiAiProviderUpdate {
                enabled: false,
                program: None,
                args: Vec::new(),
            })
            .expect("disable ai");
        assert!(!disabled_ai.enabled);
        assert_eq!(reopened.doctor().unwrap().ai.status, "not_configured");
    }

    #[test]
    fn doctor_includes_zed_and_doubao_browser_restore_adapters() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-b1-passphrase", true);
        let runtime = AppRuntime::open(config).expect("open runtime");
        let adapters = runtime.doctor().expect("doctor").restore.adapters;
        assert!(
            adapters.iter().any(|id| id == "zed"),
            "missing zed adapter: {adapters:?}"
        );
        assert!(
            adapters.iter().any(|id| id == "doubao-browser"),
            "missing doubao-browser adapter: {adapters:?}"
        );
        assert!(
            adapters.iter().any(|id| id == "obsidian"),
            "missing obsidian adapter: {adapters:?}"
        );
        assert!(
            adapters.iter().any(|id| id == "zotero"),
            "missing zotero adapter: {adapters:?}"
        );
        for id in [
            "wsl",
            "tabby",
            "pebrel",
            "file-explorer",
            "creative-project",
        ] {
            assert!(
                adapters.iter().any(|entry| entry == id),
                "missing {id} adapter: {adapters:?}"
            );
        }
    }

    #[test]
    fn antigravity_and_opencode_sources_persist_via_settings() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let config = AppConfig::isolated(temp.path().join("data"))
            .with_passphrase("synthetic-b2-passphrase", true);
        let runtime = AppRuntime::open(config.clone()).expect("open runtime");
        let snap = runtime.settings_snapshot().expect("snapshot");
        assert!(snap.agent_sources.iter().any(|s| s.source == "antigravity"));
        assert!(snap.agent_sources.iter().any(|s| s.source == "opencode"));
        assert!(snap
            .agent_sources
            .iter()
            .any(|s| s.source == "cherry_studio"));

        let agy_dir = temp.path().join("agy-synthetic");
        let oc_dir = temp.path().join("opencode-synthetic");
        let cs_dir = temp.path().join("cherry-synthetic");
        std::fs::create_dir_all(&agy_dir).unwrap();
        std::fs::create_dir_all(&oc_dir).unwrap();
        std::fs::create_dir_all(&cs_dir).unwrap();
        for (source, path) in [
            ("antigravity", agy_dir),
            ("opencode", oc_dir),
            ("cherry_studio", cs_dir),
        ] {
            runtime
                .update_agent_source(UiAgentSourceUpdate {
                    source: source.to_owned(),
                    enabled: true,
                    path: Some(path.display().to_string()),
                })
                .expect("enable source");
        }
        let doc = runtime.doctor().expect("doctor");
        for name in ["antigravity", "opencode", "cherry_studio"] {
            assert_eq!(
                doc.agent_sources
                    .iter()
                    .find(|s| s.name == name)
                    .unwrap()
                    .status,
                "configured_read_only"
            );
        }
        drop(runtime);
        let reopened = AppRuntime::open(config).expect("reopen runtime");
        let doc2 = reopened.doctor().expect("doctor reopened");
        for name in ["antigravity", "opencode", "cherry_studio"] {
            assert_eq!(
                doc2.agent_sources
                    .iter()
                    .find(|s| s.name == name)
                    .unwrap()
                    .status,
                "configured_read_only"
            );
        }
        for name in ["antigravity", "opencode", "cherry_studio"] {
            reopened
                .update_agent_source(UiAgentSourceUpdate {
                    source: name.to_owned(),
                    enabled: false,
                    path: None,
                })
                .expect("disable source");
        }
        let doc3 = reopened.doctor().expect("doctor disabled");
        for name in ["antigravity", "opencode", "cherry_studio"] {
            assert_eq!(
                doc3.agent_sources
                    .iter()
                    .find(|s| s.name == name)
                    .unwrap()
                    .status,
                "not_configured"
            );
        }
    }

    struct NoopShellHost;
    impl UiShellHost for NoopShellHost {
        fn dispatch(&self, _command: UiShellCommand) -> CoreResult<()> {
            Ok(())
        }
    }
}
