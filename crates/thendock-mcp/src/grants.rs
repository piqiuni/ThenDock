use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use thendock_core::{AgentGrant, Clock, PermissionScope, Principal};

use crate::{ServiceError, ServiceResult};

static GRANT_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GrantFile {
    #[serde(default = "default_schema_version")]
    schema_version: u32,
    #[serde(default)]
    grants: Vec<AgentGrant>,
}

impl Default for GrantFile {
    fn default() -> Self {
        Self {
            schema_version: default_schema_version(),
            grants: Vec::new(),
        }
    }
}

fn default_schema_version() -> u32 {
    1
}

/// Persistent per-agent grants. Implementations must isolate records by the
/// exact principal id and preserve revocation/expiry semantics.
pub trait GrantStore: Send + Sync {
    fn get(&self, principal_id: &str) -> ServiceResult<Option<AgentGrant>>;
    fn list(&self) -> ServiceResult<Vec<AgentGrant>>;
    fn put(&self, grant: AgentGrant) -> ServiceResult<()>;
    /// Returns `true` when the principal existed.
    fn revoke(&self, principal_id: &str) -> ServiceResult<bool>;
}

#[derive(Debug)]
pub struct GrantRegistry {
    grants: RwLock<BTreeMap<String, AgentGrant>>,
    path: Option<PathBuf>,
    write_lock: Mutex<()>,
}

impl GrantRegistry {
    pub fn in_memory() -> Self {
        Self {
            grants: RwLock::new(BTreeMap::new()),
            path: None,
            write_lock: Mutex::new(()),
        }
    }

    pub fn open(path: impl AsRef<Path>) -> ServiceResult<Self> {
        let path = path.as_ref().to_path_buf();
        let mut grants = BTreeMap::new();
        match fs::read_to_string(&path) {
            Ok(contents) => {
                if !contents.trim().is_empty() {
                    let document: GrantFile = serde_json::from_str(&contents).map_err(|error| {
                        ServiceError::Serialization(format!("invalid grant file: {error}"))
                    })?;
                    if document.schema_version != 1 {
                        return Err(ServiceError::InvalidInput(format!(
                            "unsupported grant file schema version {}",
                            document.schema_version
                        )));
                    }
                    for grant in document.grants {
                        validate_grant(&grant)?;
                        grants.insert(grant.principal_id.clone(), grant);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(Self {
            grants: RwLock::new(grants),
            path: Some(path),
            write_lock: Mutex::new(()),
        })
    }

    pub fn is_empty(&self) -> ServiceResult<bool> {
        Ok(self.list()?.is_empty())
    }

    fn persist(&self, grants: &BTreeMap<String, AgentGrant>) -> ServiceResult<()> {
        let Some(path) = self.path.as_ref() else {
            return Ok(());
        };
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| ServiceError::Storage("grant store lock poisoned".to_owned()))?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let document = GrantFile {
            schema_version: 1,
            grants: grants.values().cloned().collect(),
        };
        let bytes = serde_json::to_vec_pretty(&document)?;
        let sequence = GRANT_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp_path = path.with_extension(format!("tmp-{}-{sequence}", std::process::id()));
        fs::write(&temp_path, bytes)?;
        match fs::rename(&temp_path, path) {
            Ok(()) => Ok(()),
            Err(error) if path.exists() => {
                fs::remove_file(path)?;
                fs::rename(&temp_path, path)?;
                let _ = error;
                Ok(())
            }
            Err(error) => {
                let _ = fs::remove_file(&temp_path);
                Err(error.into())
            }
        }
    }
}

impl GrantStore for GrantRegistry {
    fn get(&self, principal_id: &str) -> ServiceResult<Option<AgentGrant>> {
        let grants = self
            .grants
            .read()
            .map_err(|_| ServiceError::Storage("grant store lock poisoned".to_owned()))?;
        Ok(grants.get(principal_id).cloned())
    }

    fn list(&self) -> ServiceResult<Vec<AgentGrant>> {
        let grants = self
            .grants
            .read()
            .map_err(|_| ServiceError::Storage("grant store lock poisoned".to_owned()))?;
        Ok(grants.values().cloned().collect())
    }

    fn put(&self, grant: AgentGrant) -> ServiceResult<()> {
        validate_grant(&grant)?;
        let mut grants = self
            .grants
            .write()
            .map_err(|_| ServiceError::Storage("grant store lock poisoned".to_owned()))?;
        grants.insert(grant.principal_id.clone(), grant);
        self.persist(&grants)
    }

    fn revoke(&self, principal_id: &str) -> ServiceResult<bool> {
        let mut grants = self
            .grants
            .write()
            .map_err(|_| ServiceError::Storage("grant store lock poisoned".to_owned()))?;
        let Some(grant) = grants.get_mut(principal_id) else {
            return Ok(false);
        };
        grant.revoked = true;
        self.persist(&grants)?;
        Ok(true)
    }
}

fn validate_grant(grant: &AgentGrant) -> ServiceResult<()> {
    if grant.principal_id.trim().is_empty() {
        return Err(ServiceError::InvalidInput(
            "grant principal_id cannot be empty".to_owned(),
        ));
    }
    if grant
        .principal_id
        .bytes()
        .any(|byte| byte.is_ascii_control())
    {
        return Err(ServiceError::InvalidInput(
            "grant principal_id contains control characters".to_owned(),
        ));
    }
    Ok(())
}

/// Shared authorization boundary used by CLI, MCP and GUI integrations.
#[derive(Clone)]
pub struct AccessController {
    store: Arc<dyn GrantStore>,
    clock: Arc<dyn Clock>,
}

impl AccessController {
    pub fn new(store: Arc<dyn GrantStore>, clock: Arc<dyn Clock>) -> Self {
        Self { store, clock }
    }

    pub fn store(&self) -> Arc<dyn GrantStore> {
        Arc::clone(&self.store)
    }

    pub fn now(&self) -> thendock_core::Timestamp {
        self.clock.now()
    }

    pub fn authorize(
        &self,
        principal: &Principal,
        scope: PermissionScope,
    ) -> ServiceResult<AgentGrant> {
        if principal.id.trim().is_empty() {
            return Err(ServiceError::PermissionDenied(
                "principal id is empty".to_owned(),
            ));
        }
        let grant = self.store.get(&principal.id)?.ok_or_else(|| {
            ServiceError::PermissionDenied(format!(
                "no grant exists for principal `{}`",
                principal.id
            ))
        })?;
        if grant.revoked {
            return Err(ServiceError::PermissionDenied(format!(
                "grant for `{}` is revoked",
                principal.id
            )));
        }
        let now = self.clock.now();
        if grant.expires_at.is_some_and(|expires| expires <= now) {
            return Err(ServiceError::PermissionDenied(format!(
                "grant for `{}` is expired",
                principal.id
            )));
        }
        if !grant.allows(scope, now) {
            return Err(ServiceError::PermissionDenied(format!(
                "principal `{}` lacks {} permission",
                principal.id,
                scope_name(scope)
            )));
        }
        Ok(grant)
    }

    pub fn is_empty(&self) -> ServiceResult<bool> {
        Ok(self.store.list()?.is_empty())
    }
}

pub fn scope_name(scope: PermissionScope) -> &'static str {
    match scope {
        PermissionScope::SearchMetadata => "search_metadata",
        PermissionScope::ReadScreenshot => "read_screenshot",
        PermissionScope::ReadConversationContent => "read_conversation_content",
        PermissionScope::ReadFileContent => "read_file_content",
        PermissionScope::Restore => "restore",
        PermissionScope::Delete => "delete",
        PermissionScope::Overwrite => "overwrite",
        PermissionScope::Manage => "manage",
    }
}

pub fn parse_permission(value: &str) -> ServiceResult<PermissionScope> {
    match value.trim().to_ascii_lowercase().as_str() {
        "search_metadata" | "metadata" => Ok(PermissionScope::SearchMetadata),
        "read_screenshot" | "screenshot" => Ok(PermissionScope::ReadScreenshot),
        "read_conversation_content" | "conversation" | "conversation_content" => {
            Ok(PermissionScope::ReadConversationContent)
        }
        "read_file_content" | "file_content" => Ok(PermissionScope::ReadFileContent),
        "restore" => Ok(PermissionScope::Restore),
        "delete" => Ok(PermissionScope::Delete),
        "overwrite" => Ok(PermissionScope::Overwrite),
        "manage" => Ok(PermissionScope::Manage),
        other => Err(ServiceError::InvalidInput(format!(
            "unknown permission `{other}`"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use thendock_core::{AgentGrant, PermissionScope, Principal, PrincipalKind};

    use super::{GrantRegistry, GrantStore};
    use crate::time::FixedClock;
    use chrono::{TimeZone, Utc};

    #[test]
    fn revoked_and_expired_grants_fail_authorization() {
        let now = Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap();
        let registry = Arc::new(GrantRegistry::in_memory());
        let mut grant = AgentGrant::read_only_metadata("agent-1");
        grant.expires_at = Some(now);
        registry.put(grant).unwrap();
        let access = super::AccessController::new(registry.clone(), Arc::new(FixedClock::new(now)));
        let principal = Principal {
            id: "agent-1".into(),
            kind: PrincipalKind::Agent,
            display_name: None,
        };
        assert!(access
            .authorize(&principal, PermissionScope::SearchMetadata)
            .is_err());
        registry.revoke("agent-1").unwrap();
        assert!(registry.get("agent-1").unwrap().unwrap().revoked);
    }
}
