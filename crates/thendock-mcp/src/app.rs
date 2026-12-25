use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thendock_core::{
    AgentGrant, AuditAction, AuditOutcome, BlobStore, Clock, ContextQuery, ContextResult,
    ContextStore, DeleteReport, Gap, PermissionScope, Principal, RestoreConfirmation, SearchQuery,
    SearchResult, SystemClock, TimeRange,
};

use crate::{
    restore_service::{
        validate_confirmation_ids, validate_preview_request, validate_restore_plan, PendingRestore,
    },
    AccessController, AskRequest, AskResult, AskService, AuditDetails, AuditLog, AuditRecorder,
    CancelRestoreRequest, CloudAiProvider, ConfirmRestoreRequest, ContextCatalog,
    DeleteHistoryRequest, EvidenceAccess, EvidencePayload, GrantRegistry, GrantStore,
    InMemoryAuditLog, PendingKind, PendingRegistry, PreviewRestoreRequest, QueryService,
    RestoreBackend, RestoreCancellation, RestoreConfirmationResult, RestorePreview, ServiceError,
    ServiceResult,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevokeReport {
    pub principal_id: String,
    pub cancelled_tasks: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShutdownReport {
    pub cancelled_tasks: usize,
    pub provider_unloaded: bool,
}

pub struct ApplicationServiceBuilder {
    store: Arc<dyn ContextStore>,
    catalog: Option<Arc<dyn ContextCatalog>>,
    blobs: Option<Arc<dyn BlobStore>>,
    grants: Option<Arc<dyn GrantStore>>,
    audit_log: Option<Arc<dyn AuditLog>>,
    clock: Option<Arc<dyn Clock>>,
    restore_backend: Option<Arc<dyn RestoreBackend>>,
    ai_provider: Option<Arc<dyn CloudAiProvider>>,
}

impl ApplicationServiceBuilder {
    pub fn catalog(mut self, catalog: Arc<dyn ContextCatalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    pub fn blob_store(mut self, blobs: Arc<dyn BlobStore>) -> Self {
        self.blobs = Some(blobs);
        self
    }

    pub fn grant_store(mut self, grants: Arc<dyn GrantStore>) -> Self {
        self.grants = Some(grants);
        self
    }

    pub fn audit_log(mut self, audit_log: Arc<dyn AuditLog>) -> Self {
        self.audit_log = Some(audit_log);
        self
    }

    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    pub fn restore_backend(mut self, backend: Arc<dyn RestoreBackend>) -> Self {
        self.restore_backend = Some(backend);
        self
    }

    pub fn ai_provider(mut self, provider: Arc<dyn CloudAiProvider>) -> Self {
        self.ai_provider = Some(provider);
        self
    }

    pub fn build(self) -> ApplicationService {
        let clock = self.clock.unwrap_or_else(|| Arc::new(SystemClock));
        let grants = self
            .grants
            .unwrap_or_else(|| Arc::new(GrantRegistry::in_memory()));
        let audit_log = self
            .audit_log
            .unwrap_or_else(|| Arc::new(InMemoryAuditLog::new()));
        let access = AccessController::new(grants, clock.clone());
        let audit = AuditRecorder::new(audit_log, clock.clone());
        let query = QueryService::new(
            Arc::clone(&self.store),
            access.clone(),
            audit.clone(),
            self.catalog,
            self.blobs,
        );
        let ask = AskService::new(
            query.clone(),
            access.clone(),
            audit.clone(),
            self.ai_provider,
        );
        ApplicationService {
            inner: Arc::new(ApplicationInner {
                store: self.store,
                query,
                access,
                audit,
                pending: PendingRegistry::new(),
                restore_backend: self.restore_backend,
                ask,
                clock,
                enabled: AtomicBool::new(true),
            }),
        }
    }
}

#[derive(Clone)]
pub struct ApplicationService {
    inner: Arc<ApplicationInner>,
}

struct ApplicationInner {
    store: Arc<dyn ContextStore>,
    query: QueryService,
    access: AccessController,
    audit: AuditRecorder,
    pending: PendingRegistry<PendingRestore>,
    restore_backend: Option<Arc<dyn RestoreBackend>>,
    ask: AskService,
    clock: Arc<dyn Clock>,
    enabled: AtomicBool,
}

impl ApplicationService {
    pub fn builder(store: Arc<dyn ContextStore>) -> ApplicationServiceBuilder {
        ApplicationServiceBuilder {
            store,
            catalog: None,
            blobs: None,
            grants: None,
            audit_log: None,
            clock: None,
            restore_backend: None,
            ai_provider: None,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::SeqCst)
    }

    pub fn enable(&self) {
        self.inner.enabled.store(true, Ordering::SeqCst);
    }

    pub fn pending_count(&self) -> ServiceResult<usize> {
        self.inner.pending.active_len()
    }

    pub fn access(&self) -> &AccessController {
        &self.inner.access
    }

    fn ensure_enabled(&self) -> ServiceResult<()> {
        if self.is_enabled() {
            Ok(())
        } else {
            Err(ServiceError::Unavailable(
                "thendock application service is disabled".to_owned(),
            ))
        }
    }

    pub fn search(&self, principal: &Principal, query: SearchQuery) -> ServiceResult<SearchResult> {
        self.ensure_enabled()?;
        self.inner.query.search(principal, query)
    }

    pub fn context_at(
        &self,
        principal: &Principal,
        query: ContextQuery,
    ) -> ServiceResult<ContextResult> {
        self.ensure_enabled()?;
        self.inner.query.context_at(principal, query)
    }

    pub fn list_gaps(&self, principal: &Principal, range: TimeRange) -> ServiceResult<Vec<Gap>> {
        self.ensure_enabled()?;
        self.inner.query.list_gaps(principal, range)
    }

    pub fn get_evidence(
        &self,
        principal: &Principal,
        evidence_id: &str,
    ) -> ServiceResult<EvidencePayload> {
        self.ensure_enabled()?;
        self.inner.query.get_evidence(principal, evidence_id)
    }

    pub fn read_evidence_detail_at(
        &self,
        principal: &Principal,
        evidence_id: &str,
        query_at: thendock_core::Timestamp,
    ) -> ServiceResult<EvidenceAccess> {
        self.ensure_enabled()?;
        self.inner
            .query
            .get_evidence_detail_at(principal, evidence_id, query_at)
    }

    pub fn read_evidence_content_at(
        &self,
        principal: &Principal,
        evidence_id: &str,
        query_at: thendock_core::Timestamp,
    ) -> ServiceResult<EvidenceAccess> {
        self.ensure_enabled()?;
        self.inner
            .query
            .get_evidence_content_at(principal, evidence_id, query_at)
    }

    pub fn read_evidence_thumbnail_at(
        &self,
        principal: &Principal,
        evidence_id: &str,
        query_at: thendock_core::Timestamp,
    ) -> ServiceResult<EvidenceAccess> {
        self.ensure_enabled()?;
        self.inner
            .query
            .get_evidence_thumbnail_at(principal, evidence_id, query_at)
    }

    pub fn ask_ai(&self, principal: &Principal, request: AskRequest) -> ServiceResult<AskResult> {
        self.ensure_enabled()?;
        self.inner.ask.ask(principal, request)
    }

    pub fn disable_ai(&self) -> bool {
        self.inner.ask.disable()
    }

    pub fn ai_disabled(&self) -> bool {
        self.inner.ask.is_disabled()
    }

    pub fn enable_ai(&self, provider: Arc<dyn CloudAiProvider>) -> ServiceResult<()> {
        self.ensure_enabled()?;
        self.inner.ask.install_provider(provider)
    }

    pub fn bootstrap_grant(&self, grant: AgentGrant) -> ServiceResult<AgentGrant> {
        self.ensure_enabled()?;
        if !self.inner.access.is_empty()? {
            let error = ServiceError::PermissionDenied(
                "grant store is not empty; use set_grant with Manage permission".to_owned(),
            );
            self.record_management(
                &grant.principal_id,
                AuditAction::GrantChanged,
                AuditOutcome::Denied,
                vec![grant.principal_id.clone()],
                "bootstrap_grant",
                Some(error.code()),
            )?;
            return Err(error);
        }
        self.inner.access.store().put(grant.clone())?;
        self.inner.audit.record(
            &grant.principal_id,
            AuditAction::GrantChanged,
            AuditOutcome::Allowed,
            vec![grant.principal_id.clone()],
            details_with_counts("bootstrap_grant", "grants", 1),
        )?;
        Ok(grant)
    }

    pub fn set_grant(&self, caller: &Principal, grant: AgentGrant) -> ServiceResult<AgentGrant> {
        self.ensure_enabled()?;
        if let Err(error) = self.inner.access.authorize(caller, PermissionScope::Manage) {
            self.record_management(
                &caller.id,
                AuditAction::GrantChanged,
                AuditOutcome::Denied,
                vec![grant.principal_id.clone()],
                "set_grant",
                Some(error.code()),
            )?;
            return Err(error);
        }
        self.inner.access.store().put(grant.clone())?;
        self.inner.audit.record(
            &caller.id,
            AuditAction::GrantChanged,
            AuditOutcome::Allowed,
            vec![grant.principal_id.clone()],
            details_with_counts("set_grant", "grants", 1),
        )?;
        Ok(grant)
    }

    pub fn list_grants(&self, caller: &Principal) -> ServiceResult<Vec<AgentGrant>> {
        self.ensure_enabled()?;
        if let Err(error) = self.inner.access.authorize(caller, PermissionScope::Manage) {
            self.record_management(
                &caller.id,
                AuditAction::GrantChanged,
                AuditOutcome::Denied,
                Vec::new(),
                "list_grants",
                Some(error.code()),
            )?;
            return Err(error);
        }
        let grants = self.inner.access.store().list()?;
        self.inner.audit.record(
            &caller.id,
            AuditAction::GrantChanged,
            AuditOutcome::Allowed,
            Vec::new(),
            details_with_counts("list_grants", "grants", grants.len()),
        )?;
        Ok(grants)
    }

    pub fn revoke_agent(
        &self,
        caller: &Principal,
        target_principal_id: &str,
    ) -> ServiceResult<RevokeReport> {
        self.ensure_enabled()?;
        if let Err(error) = self.inner.access.authorize(caller, PermissionScope::Manage) {
            self.record_management(
                &caller.id,
                AuditAction::Revoke,
                AuditOutcome::Denied,
                vec![target_principal_id.to_owned()],
                "revoke_agent",
                Some(error.code()),
            )?;
            return Err(error);
        }
        if target_principal_id.trim().is_empty() {
            return Err(ServiceError::InvalidInput(
                "target_principal_id cannot be empty".to_owned(),
            ));
        }
        if !self.inner.access.store().revoke(target_principal_id)? {
            let error = ServiceError::NotFound(format!("agent `{target_principal_id}`"));
            self.record_management(
                &caller.id,
                AuditAction::Revoke,
                AuditOutcome::Failed,
                vec![target_principal_id.to_owned()],
                "revoke_agent",
                Some(error.code()),
            )?;
            return Err(error);
        }
        let cancelled_tasks = self
            .inner
            .pending
            .cancel_for_principal(target_principal_id)?;
        let mut details = AuditDetails::new();
        details.code("tool", "revoke_agent");
        details.code("status", "revoked");
        details.count("cancelled_tasks", cancelled_tasks);
        self.inner.audit.record(
            &caller.id,
            AuditAction::Revoke,
            AuditOutcome::Allowed,
            vec![target_principal_id.to_owned()],
            details,
        )?;
        Ok(RevokeReport {
            principal_id: target_principal_id.to_owned(),
            cancelled_tasks,
        })
    }

    pub fn audit_events(
        &self,
        caller: &Principal,
    ) -> ServiceResult<Vec<thendock_core::AuditEvent>> {
        self.ensure_enabled()?;
        if let Err(error) = self.inner.access.authorize(caller, PermissionScope::Manage) {
            let mut details = AuditDetails::new();
            details.code("tool", "audit_events");
            details.code("reason_code", error.code());
            let _ = self.inner.audit.record(
                &caller.id,
                AuditAction::ContextQuery,
                AuditOutcome::Denied,
                Vec::new(),
                details,
            );
            return Err(error);
        }
        let events = self.inner.audit.log().list()?;
        let mut details = AuditDetails::new();
        details.code("tool", "audit_events");
        details.count("events", events.len());
        self.inner.audit.record(
            &caller.id,
            AuditAction::ContextQuery,
            AuditOutcome::Allowed,
            Vec::new(),
            details,
        )?;
        Ok(events)
    }

    /// Cancels pending operations, unloads and drops the AI provider, and
    /// rejects subsequent calls until `enable` is invoked again.
    pub fn shutdown(&self) -> ShutdownReport {
        self.inner.enabled.store(false, Ordering::SeqCst);
        let cancelled_tasks = self
            .inner
            .pending
            .cancel_and_clear_all()
            .unwrap_or_default();
        let provider_unloaded = self.inner.ask.disable();
        ShutdownReport {
            cancelled_tasks,
            provider_unloaded,
        }
    }

    fn record_management(
        &self,
        principal_id: &str,
        action: AuditAction,
        outcome: AuditOutcome,
        object_ids: Vec<String>,
        tool: &str,
        reason_code: Option<&str>,
    ) -> ServiceResult<()> {
        let mut details = AuditDetails::new();
        details.code("tool", tool);
        if let Some(code) = reason_code {
            details.code("reason_code", code);
        }
        self.inner
            .audit
            .record(principal_id, action, outcome, object_ids, details)
    }

    pub fn preview_restore(
        &self,
        principal: &Principal,
        request: PreviewRestoreRequest,
    ) -> ServiceResult<RestorePreview> {
        self.ensure_enabled()?;
        if let Err(error) = validate_preview_request(&request) {
            self.record_restore_error(
                &principal.id,
                AuditAction::RestorePreview,
                AuditOutcome::Denied,
                "preview_restore",
                &error,
            )?;
            return Err(error);
        }
        let grant = match self
            .inner
            .access
            .authorize(principal, PermissionScope::SearchMetadata)
        {
            Ok(grant) => grant,
            Err(error) => {
                self.record_restore_error(
                    &principal.id,
                    AuditAction::RestorePreview,
                    AuditOutcome::Denied,
                    "preview_restore",
                    &error,
                )?;
                return Err(error);
            }
        };
        let observations = match self
            .inner
            .query
            .resolve_observations(&grant, &request.observation_ids)
        {
            Ok(observations) => observations,
            Err(error) => {
                self.record_restore_error(
                    &principal.id,
                    AuditAction::RestorePreview,
                    error.audit_outcome(),
                    "preview_restore",
                    &error,
                )?;
                return Err(error);
            }
        };
        let backend = match self.inner.restore_backend.as_ref() {
            Some(backend) => backend,
            None => {
                let error =
                    ServiceError::Unavailable("restore backend is not configured".to_owned());
                self.record_restore_error(
                    &principal.id,
                    AuditAction::RestorePreview,
                    AuditOutcome::Failed,
                    "preview_restore",
                    &error,
                )?;
                return Err(error);
            }
        };
        let plan = match backend.preview(
            self.inner.store.as_ref(),
            &grant,
            &observations,
            request.overwrite,
        ) {
            Ok(plan) => plan,
            Err(error) => {
                self.record_restore_error(
                    &principal.id,
                    AuditAction::RestorePreview,
                    error.audit_outcome(),
                    "preview_restore",
                    &error,
                )?;
                return Err(error);
            }
        };
        if let Err(error) = self.ensure_enabled() {
            self.record_restore_error(
                &principal.id,
                AuditAction::RestorePreview,
                error.audit_outcome(),
                "preview_restore",
                &error,
            )?;
            return Err(error);
        }
        if let Err(error) = validate_restore_plan(&plan, &request.observation_ids) {
            self.record_restore_error(
                &principal.id,
                AuditAction::RestorePreview,
                AuditOutcome::Denied,
                "preview_restore",
                &error,
            )?;
            return Err(error);
        }
        if let Err(error) = self.inner.pending.insert(
            plan.id.clone(),
            principal.id.clone(),
            PendingKind::Restore,
            self.inner.clock.now(),
            PendingRestore {
                plan: plan.clone(),
                overwrite: request.overwrite,
                restore_was_allowed: grant.allows(PermissionScope::Restore, self.inner.clock.now()),
            },
        ) {
            self.record_restore_error(
                &principal.id,
                AuditAction::RestorePreview,
                AuditOutcome::Failed,
                "preview_restore",
                &error,
            )?;
            return Err(error);
        }
        if let Err(error) = self.ensure_enabled() {
            let _ = self.inner.pending.remove(&plan.id);
            self.record_restore_error(
                &principal.id,
                AuditAction::RestorePreview,
                error.audit_outcome(),
                "preview_restore",
                &error,
            )?;
            return Err(error);
        }
        let mut details = AuditDetails::new();
        details.code("tool", "preview_restore");
        details.code("plan_id", &plan.id);
        details.count("items", plan.items.len());
        details.flag("overwrite", request.overwrite);
        self.inner.audit.record(
            &principal.id,
            AuditAction::RestorePreview,
            AuditOutcome::Allowed,
            plan.items
                .iter()
                .map(|item| item.observation_id.clone())
                .collect(),
            details,
        )?;
        Ok(RestorePreview {
            plan,
            overwrite: request.overwrite,
        })
    }

    pub fn confirm_restore(
        &self,
        principal: &Principal,
        request: ConfirmRestoreRequest,
    ) -> ServiceResult<RestoreConfirmationResult> {
        self.ensure_enabled()?;
        let grant = match self
            .inner
            .access
            .authorize(principal, PermissionScope::Restore)
        {
            Ok(grant) => grant,
            Err(error) => {
                if self.cancelled_restore_for(&principal.id, &request.plan_id) {
                    let cancelled = ServiceError::Cancelled(
                        "restore plan was cancelled by revocation or shutdown".to_owned(),
                    );
                    self.record_restore_error(
                        &principal.id,
                        AuditAction::RestoreConfirm,
                        AuditOutcome::Cancelled,
                        "confirm_restore",
                        &cancelled,
                    )?;
                    return Err(cancelled);
                }
                self.record_restore_error(
                    &principal.id,
                    AuditAction::RestoreConfirm,
                    AuditOutcome::Denied,
                    "confirm_restore",
                    &error,
                )?;
                return Err(error);
            }
        };
        let pending = match self.inner.pending.get(&request.plan_id) {
            Ok(Some(pending)) => pending,
            Ok(None) => {
                let error = ServiceError::NotFound(format!("restore plan `{}`", request.plan_id));
                self.record_restore_error(
                    &principal.id,
                    AuditAction::RestoreConfirm,
                    AuditOutcome::Failed,
                    "confirm_restore",
                    &error,
                )?;
                return Err(error);
            }
            Err(error) => {
                self.record_restore_error(
                    &principal.id,
                    AuditAction::RestoreConfirm,
                    error.audit_outcome(),
                    "confirm_restore",
                    &error,
                )?;
                return Err(error);
            }
        };
        if pending.principal_id() != principal.id {
            let error = ServiceError::PermissionDenied(
                "restore plan belongs to another principal".to_owned(),
            );
            self.record_restore_error(
                &principal.id,
                AuditAction::RestoreConfirm,
                AuditOutcome::Denied,
                "confirm_restore",
                &error,
            )?;
            return Err(error);
        }
        if pending.is_cancelled() {
            let _ = self.inner.pending.remove(&request.plan_id);
            let error = ServiceError::Cancelled(
                "restore plan was cancelled by revocation or shutdown".to_owned(),
            );
            self.record_restore_error(
                &principal.id,
                AuditAction::RestoreConfirm,
                AuditOutcome::Cancelled,
                "confirm_restore",
                &error,
            )?;
            return Err(error);
        }
        let plan = pending.value().plan.clone();
        let overwrite = pending.value().overwrite;
        if overwrite {
            if !grant.allows(PermissionScope::Overwrite, self.inner.clock.now()) {
                let error = ServiceError::PermissionDenied(
                    "overwrite permission is required for this restore plan".to_owned(),
                );
                self.record_restore_error(
                    &principal.id,
                    AuditAction::Overwrite,
                    AuditOutcome::Denied,
                    "confirm_restore",
                    &error,
                )?;
                return Err(error);
            }
            if !request.second_confirmation {
                let error = ServiceError::SecondConfirmationRequired(
                    "overwrite restore requires second_confirmation=true".to_owned(),
                );
                self.record_restore_error(
                    &principal.id,
                    AuditAction::Overwrite,
                    AuditOutcome::Denied,
                    "confirm_restore",
                    &error,
                )?;
                return Err(error);
            }
        }
        if let Err(error) = validate_confirmation_ids(&plan, &request.approved_item_ids) {
            self.record_restore_error(
                &principal.id,
                AuditAction::RestoreConfirm,
                AuditOutcome::Denied,
                "confirm_restore",
                &error,
            )?;
            return Err(error);
        }
        let backend = match self.inner.restore_backend.as_ref() {
            Some(backend) => backend,
            None => {
                let error =
                    ServiceError::Unavailable("restore backend is not configured".to_owned());
                self.record_restore_error(
                    &principal.id,
                    AuditAction::RestoreConfirm,
                    AuditOutcome::Failed,
                    "confirm_restore",
                    &error,
                )?;
                return Err(error);
            }
        };
        if !pending.try_claim() {
            let _ = self.inner.pending.remove(&request.plan_id);
            let error =
                ServiceError::Cancelled("restore plan was already claimed or cancelled".to_owned());
            self.record_restore_error(
                &principal.id,
                AuditAction::RestoreConfirm,
                AuditOutcome::Cancelled,
                "confirm_restore",
                &error,
            )?;
            return Err(error);
        }
        let _ = self.inner.pending.remove(&request.plan_id);
        let confirmation = RestoreConfirmation {
            plan_id: plan.id.clone(),
            approved_item_ids: request.approved_item_ids.clone(),
            confirmed_at: self.inner.clock.now(),
            second_confirmation: request.second_confirmation,
        };
        let items =
            match backend.execute(self.inner.store.as_ref(), &plan, &confirmation, overwrite) {
                Ok(items) => items,
                Err(error) => {
                    self.record_restore_error(
                        &principal.id,
                        AuditAction::RestoreConfirm,
                        AuditOutcome::Failed,
                        "confirm_restore",
                        &error,
                    )?;
                    return Err(error);
                }
            };
        let mut details = AuditDetails::new();
        details.code("tool", "confirm_restore");
        details.code("plan_id", &plan.id);
        details.count("approved_items", request.approved_item_ids.len());
        details.count("items", items.len());
        details.flag("overwrite", overwrite);
        details.flag("second_confirmation", request.second_confirmation);
        details.count(
            "succeeded",
            items
                .iter()
                .filter(|item| item.status == thendock_core::RestoreStatus::Succeeded)
                .count(),
        );
        details.count(
            "failed",
            items
                .iter()
                .filter(|item| item.status == thendock_core::RestoreStatus::Failed)
                .count(),
        );
        details.count(
            "verified",
            items.iter().filter(|item| item.verified).count(),
        );
        let object_ids = plan
            .items
            .iter()
            .filter(|item| request.approved_item_ids.contains(&item.id))
            .map(|item| item.observation_id.clone())
            .collect::<Vec<_>>();
        self.inner.audit.record(
            &principal.id,
            AuditAction::RestoreConfirm,
            AuditOutcome::Allowed,
            object_ids.clone(),
            details,
        )?;
        if overwrite {
            let mut overwrite_details = AuditDetails::new();
            overwrite_details.code("tool", "confirm_restore");
            overwrite_details.flag("overwrite", true);
            overwrite_details.flag("second_confirmation", true);
            overwrite_details.count("items", items.len());
            self.inner.audit.record(
                &principal.id,
                AuditAction::Overwrite,
                AuditOutcome::Allowed,
                object_ids,
                overwrite_details,
            )?;
        }
        Ok(RestoreConfirmationResult {
            plan_id: plan.id,
            items,
        })
    }

    pub fn cancel_restore(
        &self,
        principal: &Principal,
        request: CancelRestoreRequest,
    ) -> ServiceResult<RestoreCancellation> {
        self.ensure_enabled()?;
        let _grant = match self
            .inner
            .access
            .authorize(principal, PermissionScope::SearchMetadata)
        {
            Ok(grant) => grant,
            Err(error) => {
                self.record_restore_error(
                    &principal.id,
                    AuditAction::RestoreConfirm,
                    AuditOutcome::Denied,
                    "cancel_restore",
                    &error,
                )?;
                return Err(error);
            }
        };
        if request.plan_id.trim().is_empty() || request.plan_id.len() > 256 {
            let error = ServiceError::InvalidInput(
                "restore plan id must be between 1 and 256 bytes".to_owned(),
            );
            self.record_restore_error(
                &principal.id,
                AuditAction::RestoreConfirm,
                AuditOutcome::Denied,
                "cancel_restore",
                &error,
            )?;
            return Err(error);
        }
        let pending = match self.inner.pending.get(&request.plan_id) {
            Ok(Some(pending)) => pending,
            Ok(None) => {
                let error = ServiceError::NotFound(format!("restore plan `{}`", request.plan_id));
                self.record_restore_error(
                    &principal.id,
                    AuditAction::RestoreConfirm,
                    AuditOutcome::Failed,
                    "cancel_restore",
                    &error,
                )?;
                return Err(error);
            }
            Err(error) => {
                self.record_restore_error(
                    &principal.id,
                    AuditAction::RestoreConfirm,
                    error.audit_outcome(),
                    "cancel_restore",
                    &error,
                )?;
                return Err(error);
            }
        };
        if pending.principal_id() != principal.id {
            let error = ServiceError::PermissionDenied(
                "restore plan belongs to another principal".to_owned(),
            );
            self.record_restore_error(
                &principal.id,
                AuditAction::RestoreConfirm,
                AuditOutcome::Denied,
                "cancel_restore",
                &error,
            )?;
            return Err(error);
        }
        if !pending.is_cancelled() && !pending.cancel() {
            let error = ServiceError::Unavailable(
                "restore plan is already executing and cannot be cancelled".to_owned(),
            );
            self.record_restore_error(
                &principal.id,
                AuditAction::RestoreConfirm,
                AuditOutcome::Failed,
                "cancel_restore",
                &error,
            )?;
            return Err(error);
        }
        let _ = self.inner.pending.remove(&request.plan_id);
        let mut details = AuditDetails::new();
        details.code("tool", "cancel_restore");
        details.code("plan_id", &request.plan_id);
        // The frozen core audit action set has no separate cancel variant.
        self.inner.audit.record(
            &principal.id,
            AuditAction::RestoreConfirm,
            AuditOutcome::Cancelled,
            Vec::new(),
            details,
        )?;
        Ok(RestoreCancellation {
            plan_id: request.plan_id,
            cancelled: true,
        })
    }

    pub fn delete_history(
        &self,
        principal: &Principal,
        request: DeleteHistoryRequest,
    ) -> ServiceResult<DeleteReport> {
        self.ensure_enabled()?;
        let grant = match self
            .inner
            .access
            .authorize(principal, PermissionScope::Delete)
        {
            Ok(grant) => grant,
            Err(error) => {
                self.record_delete_error(&principal.id, AuditOutcome::Denied, Some(error.code()))?;
                return Err(error);
            }
        };
        if !grant.source_filter.is_empty() || !grant.project_filter.is_empty() {
            let error = ServiceError::PermissionDenied(
                "delete_history requires an unscoped delete grant because the core delete filter has no source/project field".to_owned(),
            );
            self.record_delete_error(&principal.id, AuditOutcome::Denied, Some(error.code()))?;
            return Err(error);
        }
        if !request.confirm {
            let error = ServiceError::InvalidInput(
                "delete_history requires explicit confirm=true".to_owned(),
            );
            self.record_delete_error(&principal.id, AuditOutcome::Denied, Some(error.code()))?;
            return Err(error);
        }
        if !request.second_confirmation {
            let error = ServiceError::SecondConfirmationRequired(
                "delete_history requires second_confirmation=true".to_owned(),
            );
            self.record_delete_error(&principal.id, AuditOutcome::Denied, Some(error.code()))?;
            return Err(error);
        }
        let report = match self.inner.store.delete(&request.filter) {
            Ok(report) => report,
            Err(error) => {
                let error = ServiceError::from(error);
                self.record_delete_error(&principal.id, error.audit_outcome(), Some(error.code()))?;
                return Err(error);
            }
        };
        let mut details = AuditDetails::new();
        details.code("tool", "delete_history");
        details.flag("confirmed", true);
        details.flag("second_confirmation", true);
        details.count("deleted_observations", report.observations);
        details.count("deleted_snapshots", report.snapshots);
        details.count("deleted_visual_evidence", report.visual_evidence);
        details.count("deleted_gaps", report.gaps);
        details.count("derived_items", report.derived_items);
        details.count("cancelled_tasks", report.cancelled_tasks);
        self.inner.audit.record(
            &principal.id,
            AuditAction::Delete,
            AuditOutcome::Allowed,
            Vec::new(),
            details,
        )?;
        Ok(report)
    }

    fn cancelled_restore_for(&self, principal_id: &str, plan_id: &str) -> bool {
        let Ok(Some(pending)) = self.inner.pending.get(plan_id) else {
            return false;
        };
        if pending.principal_id() != principal_id {
            return false;
        }
        let already_cancelled = pending.is_cancelled();
        // Another process can withdraw the persistent grant without notifying
        // this session's in-memory pending registry.
        let grant_withdrawn = if pending.value().restore_was_allowed {
            match self.inner.access.store().get(principal_id) {
                Ok(grant) => !grant.is_some_and(|grant| {
                    grant.allows(PermissionScope::Restore, self.inner.clock.now())
                }),
                Err(_) => false,
            }
        } else {
            false
        };
        if !already_cancelled && !(grant_withdrawn && pending.cancel()) {
            return false;
        }
        let _ = self.inner.pending.remove(plan_id);
        true
    }

    fn record_restore_error(
        &self,
        principal_id: &str,
        action: AuditAction,
        outcome: AuditOutcome,
        tool: &str,
        error: &ServiceError,
    ) -> ServiceResult<()> {
        let mut details = AuditDetails::new();
        details.code("tool", tool);
        details.code("reason_code", error.code());
        self.inner
            .audit
            .record(principal_id, action, outcome, Vec::new(), details)
    }

    fn record_delete_error(
        &self,
        principal_id: &str,
        outcome: AuditOutcome,
        reason_code: Option<&str>,
    ) -> ServiceResult<()> {
        let mut details = AuditDetails::new();
        details.code("tool", "delete_history");
        if let Some(code) = reason_code {
            details.code("reason_code", code);
        }
        self.inner.audit.record(
            principal_id,
            AuditAction::Delete,
            outcome,
            Vec::new(),
            details,
        )
    }
}

fn details_with_counts(tool: &str, key: &str, count: usize) -> AuditDetails {
    let mut details = AuditDetails::new();
    details.code("tool", tool);
    details.count(key, count);
    details
}
