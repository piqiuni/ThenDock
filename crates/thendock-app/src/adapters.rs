use std::collections::BTreeMap;
use std::env;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use thendock_agent_adapters::{
    AgentSessionOpener, AgentSessionRestoreAdapter, AgentSource, AgentSourceRegistry,
    AntigravityAdapter, ChatGptWebAdapter, CherryStudioAdapter, ClaudeCodeAdapter, CodexAdapter,
    CursorAdapter, OpenCodeAdapter, SessionOpenGate, SupportedAgentSessionOpener, AGENT_EXPORT_ENV,
    ANTIGRAVITY_DIR_ENV, CHERRY_STUDIO_DIR_ENV, CLAUDE_PROJECTS_ENV, CODEX_SESSIONS_ENV,
    CURSOR_STORAGE_ENV, OPENCODE_DIR_ENV,
};
use thendock_core::{
    AgentGrant, CoreError, CoreResult, Observation, RestoreConfirmation, RestoreItemResult,
    RestorePlan,
};
use thendock_mcp::{RestoreBackend, ServiceError, ServiceResult};
use thendock_resource::{ModuleStateSource, ResourceModule};
use thendock_restore::{
    BrowserAdapter, CreativeProjectAdapter, DisplayTopology, FileExplorerAdapter, ObsidianAdapter,
    RestoreEngine, VSCodeAdapter, ZedAdapter, ZoteroAdapter,
};
use thendock_terminal_office::{
    ExcelAdapter, OfficeSuiteSelection, PebrelAdapter, PowerPointAdapter, PowerShellAdapter,
    TabbyAdapter, WindowsTerminalAdapter, WordAdapter, WslAdapter,
};

#[cfg(test)]
struct TestModuleSource;

#[cfg(test)]
impl ModuleStateSource for TestModuleSource {
    fn snapshot(&self) -> thendock_resource::ModuleStateSnapshot {
        thendock_resource::ModuleStateSnapshot {
            configured_modules: ResourceModule::default_user_enabled(),
            effective_modules: ResourceModule::default_user_enabled(),
            ..thendock_resource::ModuleStateSnapshot::default()
        }
    }
}

pub struct AdapterAssembly {
    pub restore: Arc<RuntimeRestoreBackend>,
    pub restore_adapter_ids: Vec<String>,
    agent_registry: Arc<Mutex<AgentSourceRegistry>>,
    pub agent_restore: Arc<AgentSessionRestoreAdapter>,
    pub agent_sources: Vec<String>,
    agent_configuration: RwLock<BTreeMap<String, bool>>,
    env_agent_configuration: BTreeMap<String, bool>,
    module_source: Arc<dyn ModuleStateSource>,
}

struct WindowsDisplayTopology;

impl DisplayTopology for WindowsDisplayTopology {
    fn current_displays(&self) -> thendock_core::CoreResult<Vec<thendock_core::DisplayInfo>> {
        #[cfg(windows)]
        {
            use thendock_capture::ScreenSource;
            thendock_capture::WindowsScreenSource::new().enumerate_displays()
        }
        #[cfg(not(windows))]
        {
            Ok(Vec::new())
        }
    }
}

pub struct RuntimeRestoreBackend {
    engine: RestoreEngine,
    module_source: Arc<dyn ModuleStateSource>,
}

impl RuntimeRestoreBackend {
    fn new(
        adapters: Vec<Arc<dyn thendock_core::RestoreAdapter>>,
        module_source: Arc<dyn ModuleStateSource>,
        display_topology: Option<Arc<dyn DisplayTopology>>,
    ) -> Self {
        let mut engine = RestoreEngine::new(adapters).with_authorizer(|_, _, _, _| Ok(true));
        if let Some(topology) = display_topology {
            engine = engine.with_display_topology(topology);
        }
        Self {
            engine,
            module_source,
        }
    }

    fn ensure_module_enabled(&self, module: ResourceModule) -> ServiceResult<()> {
        let availability = self.module_source.availability(module);
        if availability.allowed {
            Ok(())
        } else {
            Err(ServiceError::Unavailable(format!(
                "runtime module `{}` is disabled or deferred",
                module.as_str()
            )))
        }
    }
}

impl RestoreBackend for RuntimeRestoreBackend {
    fn preview(
        &self,
        _store: &dyn thendock_core::ContextStore,
        _grant: &AgentGrant,
        observations: &[Observation],
        _overwrite: bool,
    ) -> ServiceResult<RestorePlan> {
        self.ensure_module_enabled(ResourceModule::RestoreAdapters)?;
        let mut plan = self.engine.build_plan(observations);
        if !self
            .module_source
            .availability(ResourceModule::AgentAdapters)
            .allowed
        {
            for item in &mut plan.items {
                if item.source_kind == thendock_core::SourceKind::Agent {
                    item.disposition = thendock_core::RestoreDisposition::Unavailable;
                    item.reason = Some("runtime module `agent_adapters` is disabled".to_owned());
                    item.proposed_action = "Enable agent adapters before restoring".to_owned();
                }
            }
        }
        Ok(plan)
    }

    fn execute(
        &self,
        _store: &dyn thendock_core::ContextStore,
        plan: &RestorePlan,
        confirmation: &RestoreConfirmation,
        _overwrite: bool,
    ) -> ServiceResult<Vec<RestoreItemResult>> {
        self.ensure_module_enabled(ResourceModule::RestoreAdapters)?;
        if !self
            .module_source
            .availability(ResourceModule::AgentAdapters)
            .allowed
            && confirmation.approved_item_ids.iter().any(|approved| {
                plan.items.iter().any(|item| {
                    item.id == *approved && item.source_kind == thendock_core::SourceKind::Agent
                })
            })
        {
            return Err(ServiceError::Unavailable(
                "runtime module `agent_adapters` is disabled or deferred".to_owned(),
            ));
        }
        let report = self
            .engine
            .confirm(plan, confirmation.clone())
            .map_err(ServiceError::from)?;
        Ok(report.results)
    }
}

impl AdapterAssembly {
    pub fn agent_registry(&self) -> ServiceResult<std::sync::MutexGuard<'_, AgentSourceRegistry>> {
        let availability = self
            .module_source
            .availability(ResourceModule::AgentAdapters);
        if !availability.allowed {
            return Err(ServiceError::Unavailable(
                "runtime module `agent_adapters` is disabled or deferred".to_owned(),
            ));
        }
        self.agent_registry.lock().map_err(|_| {
            ServiceError::Unavailable("agent adapter registry lock is poisoned".to_owned())
        })
    }

    pub fn agent_configuration_snapshot(&self) -> BTreeMap<String, bool> {
        self.agent_configuration
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn is_agent_managed_by_env(&self, source: &str) -> bool {
        self.env_agent_configuration
            .get(source)
            .copied()
            .unwrap_or(false)
    }

    pub fn configure_agent_source(
        &self,
        source: AgentSource,
        path: Option<&Path>,
        enabled: bool,
    ) -> CoreResult<()> {
        let active_path = path.filter(|_| enabled);
        {
            let mut registry = self.agent_registry.lock().map_err(|_| {
                CoreError::Unavailable("agent adapter registry lock is poisoned".to_owned())
            })?;
            match source {
                AgentSource::ChatGptWeb => match active_path {
                    Some(path) => registry.register(ChatGptWebAdapter::new(path)),
                    None => registry.register(ChatGptWebAdapter::unconfigured()),
                },
                AgentSource::ClaudeCode => match active_path {
                    Some(path) => registry.register(ClaudeCodeAdapter::new(path)),
                    None => registry.register(ClaudeCodeAdapter::unconfigured()),
                },
                AgentSource::Codex => match active_path {
                    Some(path) => registry.register(CodexAdapter::new(path)),
                    None => registry.register(CodexAdapter::unconfigured()),
                },
                AgentSource::Cursor => match active_path {
                    Some(path) => registry.register(CursorAdapter::new(path)),
                    None => registry.register(CursorAdapter::unconfigured()),
                },
                AgentSource::Antigravity => match active_path {
                    Some(path) => registry.register(AntigravityAdapter::new(path)),
                    None => registry.register(AntigravityAdapter::unconfigured()),
                },
                AgentSource::OpenCode => match active_path {
                    Some(path) => registry.register(OpenCodeAdapter::new(path)),
                    None => registry.register(OpenCodeAdapter::unconfigured()),
                },
                AgentSource::CherryStudio => match active_path {
                    Some(path) => registry.register(CherryStudioAdapter::new(path)),
                    None => registry.register(CherryStudioAdapter::unconfigured()),
                },
            }
            registry.set_enabled(source, enabled)?;
        }
        if !enabled {
            self.agent_restore.invalidate_source(source);
        }
        self.agent_configuration
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(source.adapter_id().to_owned(), active_path.is_some());
        Ok(())
    }
}

pub fn assemble(module_source: Arc<dyn ModuleStateSource>) -> AdapterAssembly {
    assemble_with_office_preference(
        module_source,
        Arc::new(RwLock::new(OfficeSuiteSelection::Auto)),
    )
}

pub fn assemble_with_office_preference(
    module_source: Arc<dyn ModuleStateSource>,
    office_suite_preference: Arc<RwLock<OfficeSuiteSelection>>,
) -> AdapterAssembly {
    assemble_with_agent_opener_and_modules(
        module_source,
        Arc::new(SupportedAgentSessionOpener::from_env()),
        office_suite_preference,
    )
}

fn assemble_with_agent_opener_and_modules(
    module_source: Arc<dyn ModuleStateSource>,
    opener: Arc<dyn AgentSessionOpener>,
    office_suite_preference: Arc<RwLock<OfficeSuiteSelection>>,
) -> AdapterAssembly {
    let registry = Arc::new(Mutex::new(
        AgentSourceRegistry::new()
            .with_adapter(AntigravityAdapter::from_env())
            .with_adapter(ChatGptWebAdapter::from_env())
            .with_adapter(CherryStudioAdapter::from_env())
            .with_adapter(ClaudeCodeAdapter::from_env())
            .with_adapter(CursorAdapter::from_env())
            .with_adapter(CodexAdapter::from_env())
            .with_adapter(OpenCodeAdapter::from_env()),
    ));
    assemble_with_agent_components_and_modules(
        opener,
        registry,
        module_source,
        office_suite_preference,
    )
}

#[cfg(test)]
fn assemble_with_agent_components(
    opener: Arc<dyn AgentSessionOpener>,
    registry: Arc<Mutex<AgentSourceRegistry>>,
) -> AdapterAssembly {
    assemble_with_agent_components_and_modules(
        opener,
        registry,
        Arc::new(TestModuleSource),
        Arc::new(RwLock::new(OfficeSuiteSelection::Auto)),
    )
}

fn assemble_with_agent_components_and_modules(
    opener: Arc<dyn AgentSessionOpener>,
    registry: Arc<Mutex<AgentSourceRegistry>>,
    module_source: Arc<dyn ModuleStateSource>,
    office_suite_preference: Arc<RwLock<OfficeSuiteSelection>>,
) -> AdapterAssembly {
    let gate = SessionOpenGate::with_status_source(opener, registry.clone());
    let agent_restore = Arc::new(AgentSessionRestoreAdapter::for_restore_engine_with_gate(
        gate,
    ));
    let display_topology: Arc<dyn DisplayTopology> = Arc::new(WindowsDisplayTopology);
    let suite_provider: Arc<dyn Fn() -> OfficeSuiteSelection + Send + Sync> = {
        let pref = office_suite_preference;
        Arc::new(move || *pref.read().unwrap_or_else(|poisoned| poisoned.into_inner()))
    };
    let adapters: Vec<Arc<dyn thendock_core::RestoreAdapter>> = vec![
        Arc::new(BrowserAdapter::chrome_system().with_display_topology(display_topology.clone())),
        Arc::new(BrowserAdapter::edge_system().with_display_topology(display_topology.clone())),
        Arc::new(BrowserAdapter::doubao_system().with_display_topology(display_topology.clone())),
        Arc::new(VSCodeAdapter::system()),
        Arc::new(ZedAdapter::system()),
        Arc::new(ObsidianAdapter::system()),
        Arc::new(ZoteroAdapter::system()),
        Arc::new(PowerShellAdapter::system()),
        Arc::new(WindowsTerminalAdapter::system()),
        Arc::new(WslAdapter::system()),
        Arc::new(TabbyAdapter::system()),
        Arc::new(PebrelAdapter::system()),
        Arc::new(FileExplorerAdapter::system()),
        Arc::new(CreativeProjectAdapter::system()),
        Arc::new(WordAdapter::system_with_suite_preference(
            suite_provider.clone(),
        )),
        Arc::new(ExcelAdapter::system_with_suite_preference(
            suite_provider.clone(),
        )),
        Arc::new(PowerPointAdapter::system_with_suite_preference(
            suite_provider,
        )),
        agent_restore.clone(),
    ];
    let restore_adapter_ids = adapters
        .iter()
        .map(|adapter| adapter.adapter_id().to_owned())
        .collect::<Vec<_>>();
    let restore = Arc::new(RuntimeRestoreBackend::new(
        adapters,
        module_source.clone(),
        Some(display_topology),
    ));
    let agent_sources = registry
        .lock()
        .expect("agent registry lock poisoned")
        .sources()
        .into_iter()
        .map(|source| {
            serde_json::to_value(source)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_else(|| "unknown".to_owned())
        })
        .collect();
    let env_agent_configuration: BTreeMap<String, bool> = [
        ("antigravity", ANTIGRAVITY_DIR_ENV),
        ("chatgpt_web", AGENT_EXPORT_ENV),
        ("cherry_studio", CHERRY_STUDIO_DIR_ENV),
        ("claude_code", CLAUDE_PROJECTS_ENV),
        ("cursor", CURSOR_STORAGE_ENV),
        ("codex", CODEX_SESSIONS_ENV),
        ("opencode", OPENCODE_DIR_ENV),
    ]
    .into_iter()
    .map(|(name, variable)| {
        (
            name.to_owned(),
            env::var_os(variable).is_some_and(|value| !value.is_empty()),
        )
    })
    .collect();
    AdapterAssembly {
        restore,
        restore_adapter_ids,
        agent_registry: registry,
        agent_restore,
        agent_sources,
        agent_configuration: RwLock::new(env_agent_configuration.clone()),
        env_agent_configuration,
        module_source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use tempfile::tempdir;
    use thendock_agent_adapters::{
        session_observation, AdapterLoad, AgentSession, AgentSessionCommandLauncher,
        AgentSessionLaunchCommand, AgentSource, AgentSourceAdapter, AgentSourceStatus,
        AuthorizationState, AvailabilityState, SessionEntryState,
    };
    use thendock_core::{
        Capabilities, CoreResult, RestoreConfirmation, RestoreDisposition, RestoreStatus,
        VersionEvidence,
    };
    use thendock_mcp::MemoryContextStore;

    struct SyntheticAgentAdapter {
        status: AgentSourceStatus,
        sessions: Vec<AgentSession>,
    }

    impl AgentSourceAdapter for SyntheticAgentAdapter {
        fn source(&self) -> thendock_agent_adapters::AgentSource {
            self.status.source
        }

        fn describe(&self) -> AgentSourceStatus {
            self.status.clone()
        }

        fn load(&self) -> AdapterLoad {
            AdapterLoad {
                status: self.status.clone(),
                sessions: self.sessions.clone(),
                warnings: Vec::new(),
            }
        }
    }

    #[derive(Default)]
    struct RecordingLauncher {
        commands: Mutex<Vec<AgentSessionLaunchCommand>>,
    }

    impl AgentSessionCommandLauncher for RecordingLauncher {
        fn launch(&self, command: &AgentSessionLaunchCommand) -> CoreResult<()> {
            self.commands.lock().unwrap().push(command.clone());
            Ok(())
        }
    }

    fn synthetic_session(source: thendock_agent_adapters::AgentSource) -> AgentSession {
        AgentSession {
            id: format!("{}-synthetic-1", source.adapter_id()),
            source,
            title: Some("Synthetic session".into()),
            project: Some("synthetic-project".into()),
            cwd: None,
            uri: None,
            started_at: Some(Utc::now()),
            updated_at: Some(Utc::now()),
            app_version: Some("synthetic-app-1".into()),
            messages: Vec::new(),
            tool_events: Vec::new(),
            task_progress: Vec::new(),
            files: Vec::new(),
            git_evidence: Vec::new(),
        }
    }

    fn synthetic_status(
        source: thendock_agent_adapters::AgentSource,
        entry: SessionEntryState,
    ) -> AgentSourceStatus {
        AgentSourceStatus {
            source,
            authorization: AuthorizationState::Authorized,
            availability: AvailabilityState::Available,
            capabilities: Capabilities::all_supported(),
            session_entry: entry,
            version: thendock_agent_adapters::AdapterVersion {
                adapter: VersionEvidence {
                    kind: "adapter_version".into(),
                    value: "test".into(),
                    detail: None,
                    observed_at: None,
                },
                application: Some(VersionEvidence {
                    kind: "app_version".into(),
                    value: "synthetic-app-1".into(),
                    detail: Some("synthetic metadata".into()),
                    observed_at: None,
                }),
            },
            access_override: None,
            reason: None,
        }
    }

    #[test]
    fn restore_engine_reopen_uses_one_confirmation_and_official_resume_argv() {
        let temp = tempdir().unwrap();
        let executable = temp.path().join("codex.exe");
        std::fs::write(&executable, b"synthetic executable placeholder").unwrap();
        let session = synthetic_session(thendock_agent_adapters::AgentSource::Codex);
        let status = synthetic_status(
            thendock_agent_adapters::AgentSource::Codex,
            SessionEntryState::Supported,
        );
        let observation =
            session_observation(&session, &status, "device-synthetic", Utc::now()).unwrap();
        let registry = Arc::new(Mutex::new(AgentSourceRegistry::new().with_adapter(
            SyntheticAgentAdapter {
                status: status.clone(),
                sessions: vec![session.clone()],
            },
        )));
        registry.lock().unwrap().refresh();
        let launcher = Arc::new(RecordingLauncher::default());
        let opener = SupportedAgentSessionOpener::new(launcher.clone())
            .with_program(AgentSource::Codex, Some(&executable));
        let assembly = assemble_with_agent_components(Arc::new(opener), registry);
        let store = MemoryContextStore::new();
        let grant = AgentGrant::default();
        let plan = assembly
            .restore
            .preview(&store, &grant, std::slice::from_ref(&observation), false)
            .unwrap();
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].disposition, RestoreDisposition::Reopenable);
        assert!(launcher.commands.lock().unwrap().is_empty());

        let confirmation = RestoreConfirmation {
            plan_id: plan.id.clone(),
            approved_item_ids: vec![plan.items[0].id.clone()],
            confirmed_at: Utc::now(),
            second_confirmation: false,
        };
        let results = assembly
            .restore
            .execute(&store, &plan, &confirmation, false)
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, RestoreStatus::Succeeded, "{results:?}");
        let commands = launcher.commands.lock().unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].program(), executable);
        assert_eq!(commands[0].args(), ["resume".to_owned(), session.id]);
    }

    #[test]
    fn production_registry_disable_invalidates_pending_agent_restore() {
        let temp = tempdir().unwrap();
        let executable = temp.path().join("codex.exe");
        std::fs::write(&executable, b"synthetic executable placeholder").unwrap();
        let session = synthetic_session(thendock_agent_adapters::AgentSource::Codex);
        let status = synthetic_status(
            thendock_agent_adapters::AgentSource::Codex,
            SessionEntryState::Supported,
        );
        let observation =
            session_observation(&session, &status, "device-synthetic", Utc::now()).unwrap();
        let registry = Arc::new(Mutex::new(AgentSourceRegistry::new().with_adapter(
            SyntheticAgentAdapter {
                status,
                sessions: vec![session],
            },
        )));
        registry.lock().unwrap().refresh();
        let launcher = Arc::new(RecordingLauncher::default());
        let opener = SupportedAgentSessionOpener::new(launcher.clone())
            .with_program(AgentSource::Codex, Some(&executable));
        let assembly = assemble_with_agent_components(Arc::new(opener), registry.clone());
        let store = MemoryContextStore::new();
        let grant = AgentGrant::default();
        let plan = assembly
            .restore
            .preview(&store, &grant, std::slice::from_ref(&observation), false)
            .unwrap();
        registry
            .lock()
            .unwrap()
            .disable_source(AgentSource::Codex)
            .unwrap();
        assembly.agent_restore.invalidate_source(AgentSource::Codex);
        let confirmation = RestoreConfirmation {
            plan_id: plan.id.clone(),
            approved_item_ids: vec![plan.items[0].id.clone()],
            confirmed_at: Utc::now(),
            second_confirmation: false,
        };
        let results = assembly
            .restore
            .execute(&store, &plan, &confirmation, false)
            .unwrap();
        assert_eq!(results[0].status, RestoreStatus::Failed);
        assert!(launcher.commands.lock().unwrap().is_empty());
    }

    #[test]
    fn mixed_dpi_three_display_topology_fits_migrated_and_unplugged_windows() {
        use thendock_core::{DisplayInfo, WindowBounds};
        use thendock_restore::{bounds_visible_on_any_display, fit_bounds_to_displays};

        let displays = vec![
            DisplayInfo {
                id: "primary-175".into(),
                bounds: Some(WindowBounds {
                    x: 0,
                    y: 0,
                    width: 3840,
                    height: 2160,
                }),
                scale_factor: Some(1.75),
                primary: true,
            },
            DisplayInfo {
                id: "portrait-100".into(),
                bounds: Some(WindowBounds {
                    x: 3840,
                    y: 603,
                    width: 1080,
                    height: 1920,
                }),
                scale_factor: Some(1.0),
                primary: false,
            },
            DisplayInfo {
                id: "bottom-200".into(),
                bounds: Some(WindowBounds {
                    x: 749,
                    y: 2160,
                    width: 3072,
                    height: 1920,
                }),
                scale_factor: Some(2.0),
                primary: false,
            },
        ];
        let on_portrait = WindowBounds {
            x: 3900,
            y: 700,
            width: 900,
            height: 1200,
        };
        let preserved =
            fit_bounds_to_displays(on_portrait, &displays, &displays).expect("preserved");
        assert_eq!(preserved, on_portrait);
        assert!(bounds_visible_on_any_display(preserved, &displays));

        let remaining = vec![displays[0].clone()];
        let fallback =
            fit_bounds_to_displays(on_portrait, &displays, &remaining).expect("unplug fallback");
        assert!(bounds_visible_on_any_display(fallback, &remaining));
        assert!(fallback.x >= 0 && fallback.y >= 0);
        assert!(fallback.x + fallback.width as i32 <= 3840);
        assert!(fallback.y + fallback.height as i32 <= 2160);
    }
}
