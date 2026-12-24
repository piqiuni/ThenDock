use serde::{Deserialize, Serialize};
use thendock_core::StoreStats;
use thendock_resource::ModuleStateSnapshot;

use crate::scheduler::{AgentSyncSummary, RuntimeTaskStatus, SchedulerCaptureSummary};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub status: String,
    pub data_dir: String,
    pub data_dir_writable: bool,
    pub key_provider: String,
    pub key_unlocked: bool,
    pub metadata: MetadataReport,
    pub blob: BackendReport,
    pub privacy: PrivacyReport,
    pub grants: GrantReport,
    pub audit: AuditReport,
    pub runtime: RuntimeReport,
    pub capture: BackendReport,
    pub activity: BackendReport,
    pub restore: RestoreReport,
    pub agent_sources: Vec<AgentSourceReport>,
    pub ai: BackendReport,
    pub unknown_capabilities: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetadataReport {
    pub backend: String,
    pub schema_version: i64,
    pub path: String,
    pub records: StoreStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackendReport {
    pub backend: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivacyReport {
    pub recording_state: String,
    pub retention_days: u32,
    pub policy_rules: usize,
    pub lifecycle_backend: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantReport {
    pub backend: String,
    pub count: usize,
    pub ui_principal: String,
    pub ui_principal_ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditReport {
    pub backend: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeReport {
    pub backend: String,
    pub status: String,
    pub recording_state: String,
    pub capture_tick_interval_secs: u64,
    pub retention_purge_interval_secs: u64,
    pub activity: RuntimeTaskStatus,
    pub capture: RuntimeTaskStatus,
    pub retention: RuntimeTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_sync: Option<RuntimeTaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_agent_sync: Option<AgentSyncSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_status: Option<SchedulerCaptureSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_state: Option<ModuleStateSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreReport {
    pub backend: String,
    pub adapters: Vec<String>,
    pub invocation: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSourceReport {
    pub name: String,
    pub configured_via_env: bool,
    pub status: String,
}

impl DoctorReport {
    pub fn render_text(&self) -> String {
        let mut lines = vec![
            format!("status: {}", self.status),
            format!("data_dir: {}", self.data_dir),
            format!("data_dir_writable: {}", self.data_dir_writable),
            format!(
                "key_provider: {} (unlocked={})",
                self.key_provider, self.key_unlocked
            ),
            format!(
                "metadata: {} schema={} observations={} snapshots={} visual={} gaps={}",
                self.metadata.backend,
                self.metadata.schema_version,
                self.metadata.records.observations,
                self.metadata.records.snapshots,
                self.metadata.records.visual_evidence,
                self.metadata.records.gaps
            ),
            format!("blob: {} ({})", self.blob.backend, self.blob.status),
            format!(
                "privacy: recording={} retention_days={} policy_rules={}",
                self.privacy.recording_state,
                self.privacy.retention_days,
                self.privacy.policy_rules
            ),
            format!(
                "grants: {} count={} ui_principal={} ready={}",
                self.grants.backend,
                self.grants.count,
                self.grants.ui_principal,
                self.grants.ui_principal_ready
            ),
            format!(
                "runtime: {} state={} recording={} capture_interval={}s purge_interval={}s",
                self.runtime.backend,
                self.runtime.status,
                self.runtime.recording_state,
                self.runtime.capture_tick_interval_secs,
                self.runtime.retention_purge_interval_secs
            ),
            format!(
                "runtime resources: buffered_frame_bytes={} effective_modules={}",
                self.runtime
                    .capture_status
                    .as_ref()
                    .map(|status| status.buffered_frame_bytes.to_string())
                    .unwrap_or_else(|| "unavailable".to_owned()),
                self.runtime
                    .module_state
                    .as_ref()
                    .map(|state| {
                        state
                            .effective_modules
                            .iter()
                            .map(|module| module.as_str())
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_else(|| "unavailable".to_owned())
            ),
            format!(
                "capture: {} ({})",
                self.capture.backend, self.capture.status
            ),
            format!(
                "activity: {} ({})",
                self.activity.backend, self.activity.status
            ),
            format!(
                "restore: enabled={} adapters={}",
                self.restore.enabled,
                self.restore.adapters.join(", ")
            ),
            format!("ai: {} ({})", self.ai.backend, self.ai.status),
        ];
        lines.push("unknown capabilities:".to_owned());
        lines.extend(
            self.unknown_capabilities
                .iter()
                .map(|item| format!("- {item}")),
        );
        lines.join("\n")
    }
}
