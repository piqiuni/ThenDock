use std::fs::{self, OpenOptions};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context as _, Result};
use serde_json::json;
use thendock_activity::{ActivityCollector, CollectorConfig, ContextStoreSink};
use thendock_capture::{CaptureContext, CaptureEngine, CaptureOutcome, CaptureStatus};
use thendock_core::{
    BlobStore, Clock, ContextStore, CoreError, CoreResult, PermissionScope, Principal,
    PrincipalKind, RetentionPolicy, StoreStats, SystemClock,
};
use thendock_mcp::{
    ApplicationService, AuditLog as McpAuditLog, GrantStore, JsonlAuditLog, McpServer,
    McpServerConfig,
};
use thendock_privacy::{
    EncryptedBlobStore, EncryptedJsonStore, EncryptedTempStore, ExclusionPolicy, KeyProvider,
    LifecycleService, NoopPendingTasks, RecordingController,
};
use thendock_ui::{
    DisabledOcr, ThemePreference, TrayRuntime, UiHealthProvider, UiLifecycle, UiServer,
    UiServerConfig, UiServerOptions, UiService,
};

use crate::adapters::{self, AdapterAssembly};
use crate::capture;
use crate::config::{ensure_directory, AppConfig};
use crate::doctor::{
    AgentSourceReport, AuditReport, BackendReport, DoctorReport, GrantReport, MetadataReport,
    PrivacyReport, RestoreReport,
};
use crate::encrypted_store::EncryptedSqliteContextStore;
use crate::grants::{EncryptedRunMarkerStore, PersistentGrantStore};
use crate::keyring;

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
    policy: Arc<RwLock<ExclusionPolicy>>,
    lifecycle: Arc<LifecycleService>,
    adapters: AdapterAssembly,
    capture_engine: Mutex<Option<CaptureEngine>>,
    markers: Arc<EncryptedRunMarkerStore>,
}

impl AppRuntime {
    pub fn open(config: AppConfig) -> Result<Self> {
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
        let recording = Arc::new(RecordingController::with_clock(clock.clone()));
        let store_trait: Arc<dyn ContextStore> = store.clone();
        let lifecycle = Arc::new(
            LifecycleService::new(
                store_trait.clone(),
                Arc::new(NoopPendingTasks),
                clock.clone(),
            )
            .with_retention(RetentionPolicy::default())
            .context("invalid retention policy")?,
        );
        let adapters = adapters::assemble();
        let application = Arc::new(
            ApplicationService::builder(store_trait.clone())
                .catalog(store.clone())
                .blob_store(blob_trait.clone())
                .grant_store(grants.clone())
                .audit_log(audit.clone() as Arc<dyn McpAuditLog>)
                .clock(clock.clone())
                .restore_backend(adapters.restore.clone())
                .build(),
        );
        let capture_engine = capture::build_capture_engine(
            config.device_id.clone(),
            clock.clone(),
            store.clone(),
            blob_trait,
            recording.clone(),
            policy.clone(),
        )
        .context("failed to assemble capture engine")?;
        let markers = Arc::new(EncryptedRunMarkerStore::new(
            config.markers_dir(),
            loaded_key.provider.clone(),
        ));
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
            policy,
            lifecycle,
            adapters,
            capture_engine,
            markers,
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

    pub fn store(&self) -> Arc<EncryptedSqliteContextStore> {
        self.store.clone()
    }

    pub fn blobs(&self) -> Arc<dyn BlobStore> {
        self.blobs.clone()
    }

    pub fn grants(&self) -> Arc<PersistentGrantStore> {
        self.grants.clone()
    }

    pub fn application(&self) -> Arc<ApplicationService> {
        self.application.clone()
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

    pub fn temp_store(&self) -> EncryptedTempStore {
        self.temp_store.clone()
    }

    pub fn restore_adapter_ids(&self) -> &[String] {
        &self.adapters.restore_adapter_ids
    }

    pub fn capture_assembled(&self) -> bool {
        self.capture_engine
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false)
    }

    pub fn capture_status(&self) -> Option<CaptureStatus> {
        self.capture_engine
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(CaptureEngine::status))
    }

    pub fn start_capture(&self) -> CoreResult<bool> {
        let mut guard = self
            .capture_engine
            .lock()
            .map_err(|_| CoreError::Unavailable("capture engine mutex is poisoned".into()))?;
        if let Some(engine) = guard.as_mut() {
            engine.start();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn stop_capture(&self) -> CoreResult<bool> {
        let mut guard = self
            .capture_engine
            .lock()
            .map_err(|_| CoreError::Unavailable("capture engine mutex is poisoned".into()))?;
        if let Some(engine) = guard.as_mut() {
            engine.stop()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn tick_capture(&self, context: &CaptureContext) -> CoreResult<Option<CaptureOutcome>> {
        let mut guard = self
            .capture_engine
            .lock()
            .map_err(|_| CoreError::Unavailable("capture engine mutex is poisoned".into()))?;
        guard
            .as_mut()
            .map(|engine| engine.tick(context))
            .transpose()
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
        self.lifecycle
            .purge_expired(self.clock.now())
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
        let capture_status = if self.capture_assembled() {
            "assembled_on_demand"
        } else if platform_available {
            "not_assembled"
        } else {
            "unavailable_on_platform"
        };
        let activity_status = if platform_available {
            "assembled_on_demand"
        } else {
            "unavailable_on_platform"
        };
        let agent_sources = self
            .adapters
            .agent_sources
            .iter()
            .map(|name| AgentSourceReport {
                name: name.clone(),
                configured_via_env: self
                    .adapters
                    .agent_configuration
                    .get(name)
                    .copied()
                    .unwrap_or(false),
                status: if self
                    .adapters
                    .agent_configuration
                    .get(name)
                    .copied()
                    .unwrap_or(false)
                {
                    "configured_read_only".to_owned()
                } else {
                    "not_configured".to_owned()
                },
            })
            .collect();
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
                recording_state,
                retention_days: retention.days,
                policy_rules,
                lifecycle_backend: "lifecycle-service+encrypted-policy".to_owned(),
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
            capture: BackendReport {
                backend: capture::capture_backend_name().to_owned(),
                status: capture_status.to_owned(),
                detail: Some("synthetic tests never start real capture".to_owned()),
            },
            activity: BackendReport {
                backend: if platform_available {
                    "windows-win32-activity".to_owned()
                } else {
                    "unavailable".to_owned()
                },
                status: activity_status.to_owned(),
                detail: Some("collector starts only by explicit runtime call".to_owned()),
            },
            restore: RestoreReport {
                backend: "preview-first-restore-engine".to_owned(),
                adapters: self.adapters.restore_adapter_ids.clone(),
                invocation: "preview_then_explicit_confirmed_execute".to_owned(),
            },
            agent_sources,
            ai: BackendReport {
                backend: "none".to_owned(),
                status: "not_configured".to_owned(),
                detail: Some("AI is never called implicitly".to_owned()),
            },
            unknown_capabilities: unknown_capabilities(),
        })
    }

    #[cfg(windows)]
    pub fn start_activity_collector(&self) -> Result<ActivityCollector> {
        let sink = ContextStoreSink::new(self.store.clone() as Arc<dyn ContextStore>).into_arc();
        ActivityCollector::start(
            CollectorConfig::default(),
            self.config.device_id.clone(),
            self.clock.clone(),
            sink,
            self.markers.clone(),
            thendock_activity::windows::WindowsActivityProvider::new(),
        )
        .context("failed to start Windows activity collector")
    }

    #[cfg(not(windows))]
    pub fn start_activity_collector(&self) -> Result<ActivityCollector> {
        bail!("Windows activity collector is unavailable on this platform")
    }

    pub async fn serve_ui(
        self: Arc<Self>,
        bind: SocketAddr,
        ui_agent_id: String,
        theme: ThemePreference,
        ready_file: Option<PathBuf>,
    ) -> Result<()> {
        if !bind.ip().is_loopback() {
            bail!("local UI must bind to a loopback address, got {bind}");
        }
        let grant = self.ensure_grant(&ui_agent_id)?;
        let principal = Principal {
            id: ui_agent_id,
            kind: PrincipalKind::User,
            display_name: None,
        };
        let ui_lifecycle = Arc::new(UiLifecycle::new(Arc::new(TrayRuntime::new())));
        let service = UiService::new(
            self.store.clone(),
            self.blob_store(),
            Arc::new(DisabledOcr),
            ui_lifecycle,
        )
        .with_options(UiServerOptions {
            max_limit: 200,
            access: grant,
        })
        .with_theme(theme)
        .with_application(self.application.clone(), principal)
        .with_health_provider(self.clone() as Arc<dyn UiHealthProvider>);
        let server = UiServer::bind(service, UiServerConfig { bind, theme })
            .await
            .context("failed to bind ThenDock UI server")?;
        let address = server
            .local_addr()
            .context("failed to read UI server address")?;
        let url = format!("http://{address}");
        println!("ThenDock UI: {url}");
        if let Some(path) = ready_file {
            write_ready_file(&path, &url)
                .with_context(|| format!("failed to write UI readiness file {}", path.display()))?;
        }
        server
            .run_with_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await
            .context("UI server failed")?;
        let _ = self.application.shutdown();
        Ok(())
    }

    pub fn serve_mcp(
        &self,
        config: McpServerConfig,
        reader: impl std::io::BufRead,
        writer: impl std::io::Write,
    ) -> Result<()> {
        McpServer::new(self.application.as_ref().clone(), config)
            .serve(reader, writer)
            .map_err(|error| anyhow::anyhow!(error))
    }

    fn blob_store(&self) -> Arc<dyn BlobStore> {
        self.blobs.clone()
    }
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

fn unknown_capabilities() -> Vec<String> {
    vec![
        "screen capture and executable privacy masking are connected, but real multi-display behavior is unverified"
            .to_owned(),
        "real Windows foreground activity, idle and lock-state capture have not been validated"
            .to_owned(),
        "Chrome/Edge native inspection is connected conservatively, but real profile, UIA and tab reuse remain unverified"
            .to_owned(),
        "VS Code native inspection is connected conservatively, but real window, workspace and position reuse remain unverified"
            .to_owned(),
        "agent session reopening is not connected and reports unsupported".to_owned(),
        "OCR indexing is disabled in the production UI and no OCR worker is connected".to_owned(),
        "the system tray runtime is local and not yet wired to a native Windows tray icon".to_owned(),
        "no cloud AI provider is configured and AI is never called implicitly".to_owned(),
        "real third-party applications, clean-machine install and 8-hour acceptance are unverified"
            .to_owned(),
    ]
}
