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
use thendock_restore::{BrowserAdapter, RestoreEngine, VSCodeAdapter};
use thendock_terminal_office::{
    ExcelAdapter, PowerPointAdapter, PowerShellAdapter, WindowsTerminalAdapter, WordAdapter,
};

pub struct AdapterAssembly {
    pub restore: Arc<RuntimeRestoreBackend>,
    pub restore_adapter_ids: Vec<String>,
    pub agent_registry: Mutex<AgentSourceRegistry>,
    pub agent_sources: Vec<String>,
    pub agent_configuration: BTreeMap<String, bool>,
}

pub struct RuntimeRestoreBackend {
    engine: RestoreEngine,
}

impl RuntimeRestoreBackend {
    fn new(adapters: Vec<Arc<dyn thendock_core::RestoreAdapter>>) -> Self {
        let engine = RestoreEngine::new(adapters).with_authorizer(|_, _, _, _| Ok(true));
        Self { engine }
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
        Ok(self.engine.build_plan(observations))
    }

    fn execute(
        &self,
        _store: &dyn thendock_core::ContextStore,
        plan: &RestorePlan,
        confirmation: &RestoreConfirmation,
        _overwrite: bool,
    ) -> ServiceResult<Vec<RestoreItemResult>> {
        let report = self
            .engine
            .confirm(plan, confirmation.clone())
            .map_err(ServiceError::from)?;
        Ok(report.results)
    }
}

pub fn assemble() -> AdapterAssembly {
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
    let restore = Arc::new(RuntimeRestoreBackend::new(adapters));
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
