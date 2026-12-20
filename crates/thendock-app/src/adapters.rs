use std::collections::BTreeMap;
use std::env;
use std::sync::{Arc, Mutex};

use thendock_agent_adapters::{
    AgentSessionOpener, AgentSessionRestoreAdapter, AgentSourceRegistry, ChatGptWebAdapter,
    ClaudeCodeAdapter, CodexAdapter, CursorAdapter, SessionOpenGate, SupportedAgentSessionOpener,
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
    pub agent_registry: Arc<Mutex<AgentSourceRegistry>>,
    pub agent_restore: Arc<AgentSessionRestoreAdapter>,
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
    assemble_with_agent_opener(Arc::new(SupportedAgentSessionOpener::from_env()))
}

fn assemble_with_agent_opener(opener: Arc<dyn AgentSessionOpener>) -> AdapterAssembly {
    let registry = Arc::new(Mutex::new(
        AgentSourceRegistry::new()
            .with_adapter(ChatGptWebAdapter::from_env())
            .with_adapter(ClaudeCodeAdapter::from_env())
            .with_adapter(CursorAdapter::from_env())
            .with_adapter(CodexAdapter::from_env()),
    ));
    assemble_with_agent_components(opener, registry)
}

fn assemble_with_agent_components(
    opener: Arc<dyn AgentSessionOpener>,
    registry: Arc<Mutex<AgentSourceRegistry>>,
) -> AdapterAssembly {
    let gate = SessionOpenGate::with_status_source(opener, registry.clone());
    let agent_restore = Arc::new(AgentSessionRestoreAdapter::for_restore_engine_with_gate(
        gate,
    ));
    let adapters: Vec<Arc<dyn thendock_core::RestoreAdapter>> = vec![
        Arc::new(BrowserAdapter::chrome_system()),
        Arc::new(BrowserAdapter::edge_system()),
        Arc::new(VSCodeAdapter::system()),
        Arc::new(PowerShellAdapter::system()),
        Arc::new(WindowsTerminalAdapter::system()),
        Arc::new(WordAdapter::system()),
        Arc::new(ExcelAdapter::system()),
        Arc::new(PowerPointAdapter::system()),
        agent_restore.clone(),
    ];
    let restore_adapter_ids = adapters
        .iter()
        .map(|adapter| adapter.adapter_id().to_owned())
        .collect::<Vec<_>>();
    let restore = Arc::new(RuntimeRestoreBackend::new(adapters));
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
        agent_registry: registry,
        agent_restore,
        agent_sources,
        agent_configuration,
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
}
