use std::collections::BTreeMap;
use std::env;
use std::sync::{Arc, Mutex};

use thendock_agent_adapters::{
    AgentSessionOpener, AgentSessionRestoreAdapter, AgentSourceRegistry, ChatGptWebAdapter,
    ClaudeCodeAdapter, CodexAdapter, CursorAdapter, SessionOpenRequest, SessionOpenResult,
    AGENT_EXPORT_ENV, CLAUDE_PROJECTS_ENV, CODEX_SESSIONS_ENV, CURSOR_STORAGE_ENV,
};
use thendock_core::{AgentGrant, Observation, RestoreConfirmation, RestoreItemResult, RestorePlan};
use thendock_mcp::{RestoreBackend, ServiceError, ServiceResult};
use thendock_resource::{ModuleStateSource, ResourceModule};
use thendock_restore::{BrowserAdapter, RestoreEngine, VSCodeAdapter};
use thendock_terminal_office::{
    ExcelAdapter, PowerPointAdapter, PowerShellAdapter, WindowsTerminalAdapter, WordAdapter,
};

pub struct AdapterAssembly {
    pub restore: Arc<RuntimeRestoreBackend>,
    pub restore_adapter_ids: Vec<String>,
    agent_registry: Mutex<AgentSourceRegistry>,
    pub agent_sources: Vec<String>,
    pub agent_configuration: BTreeMap<String, bool>,
    module_source: Arc<dyn ModuleStateSource>,
}

pub struct RuntimeRestoreBackend {
    engine: RestoreEngine,
    module_source: Arc<dyn ModuleStateSource>,
}

impl RuntimeRestoreBackend {
    fn new(
        adapters: Vec<Arc<dyn thendock_core::RestoreAdapter>>,
        module_source: Arc<dyn ModuleStateSource>,
    ) -> Self {
        let engine = RestoreEngine::new(adapters).with_authorizer(|_, _, _, _| Ok(true));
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
}

pub fn assemble(module_source: Arc<dyn ModuleStateSource>) -> AdapterAssembly {
    let adapters: Vec<Arc<dyn thendock_core::RestoreAdapter>> = vec![
        Arc::new(BrowserAdapter::chrome_system()),
        Arc::new(BrowserAdapter::edge_system()),
        Arc::new(VSCodeAdapter::system()),
        Arc::new(PowerShellAdapter::system()),
        Arc::new(WindowsTerminalAdapter::system()),
        Arc::new(WordAdapter::system()),
        Arc::new(ExcelAdapter::system()),
        Arc::new(PowerPointAdapter::system()),
        Arc::new(AgentSessionRestoreAdapter::new(Arc::new(
            UnavailableAgentSessionOpener,
        ))),
    ];
    let restore_adapter_ids = adapters
        .iter()
        .map(|adapter| adapter.adapter_id().to_owned())
        .collect::<Vec<_>>();
    let restore = Arc::new(RuntimeRestoreBackend::new(adapters, module_source.clone()));
    let registry = AgentSourceRegistry::new()
        .with_adapter(ChatGptWebAdapter::from_env())
        .with_adapter(ClaudeCodeAdapter::from_env())
        .with_adapter(CursorAdapter::from_env())
        .with_adapter(CodexAdapter::from_env());
    let agent_sources = registry
        .sources()
        .into_iter()
        .map(|source| {
            serde_json::to_value(source)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_else(|| "unknown".to_owned())
        })
        .collect();
    let agent_configuration = [
        ("chatgpt_web", AGENT_EXPORT_ENV),
        ("claude_code", CLAUDE_PROJECTS_ENV),
        ("cursor", CURSOR_STORAGE_ENV),
        ("codex", CODEX_SESSIONS_ENV),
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
        agent_registry: Mutex::new(registry),
        agent_sources,
        agent_configuration,
        module_source,
    }
}

#[derive(Debug, Default)]
struct UnavailableAgentSessionOpener;

impl AgentSessionOpener for UnavailableAgentSessionOpener {
    fn supports(
        &self,
        _source: thendock_agent_adapters::AgentSource,
        _session: &thendock_agent_adapters::AgentSession,
    ) -> bool {
        false
    }

    fn open(&self, _request: &SessionOpenRequest) -> SessionOpenResult {
        SessionOpenResult::Unsupported
    }
}
