use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thendock_core::{
    AgentGrant, AuditAction, AuditOutcome, BlobStore, ContextQuery, ContextResult, ContextStore,
    Gap, Observation, PermissionScope, Principal, SearchQuery, SearchResult, SourceKind, TimeRange,
    Timestamp, VisualEvidence,
};

use crate::{
    base64_encode, evidence_deep_link, AccessController, AuditDetails, AuditRecorder, ServiceError,
    ServiceResult,
};

/// Optional id lookup extension over `ContextStore`. Core intentionally keeps
/// the persistence trait small, so integrations may implement this either on
/// the same type as their store or with a thin wrapper.
pub trait ContextCatalog: Send + Sync {
    fn get_observation(&self, id: &str) -> ServiceResult<Option<Observation>>;
    fn get_visual_evidence(&self, id: &str) -> ServiceResult<Option<VisualEvidence>>;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EvidencePayload {
    pub evidence: VisualEvidence,
    pub mime_type: String,
    pub bytes_base64: String,
    pub deep_link: String,
}

pub struct EvidenceAccess {
    pub evidence: VisualEvidence,
    pub bytes: Option<Vec<u8>>,
    pub related_observations: Vec<Observation>,
}

impl std::fmt::Debug for EvidenceAccess {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EvidenceAccess")
            .field("evidence_id", &self.evidence.id)
            .field("byte_len", &self.bytes.as_ref().map(Vec::len))
            .field(
                "related_observation_count",
                &self.related_observations.len(),
            )
            .finish()
    }
}

#[derive(Clone, Copy)]
struct EvidenceReadOptions {
    tool: &'static str,
    query_at: Option<Timestamp>,
    include_bytes: bool,
    prefer_thumbnail: bool,
    include_related: bool,
    require_search_metadata: bool,
    map_scope_denial_to_not_found: bool,
    missing_blob_is_unavailable: bool,
}

#[derive(Clone)]
pub struct QueryService {
    store: Arc<dyn ContextStore>,
    catalog: Option<Arc<dyn ContextCatalog>>,
    blobs: Option<Arc<dyn BlobStore>>,
    access: AccessController,
    audit: AuditRecorder,
}

impl QueryService {
    pub fn new(
        store: Arc<dyn ContextStore>,
        access: AccessController,
        audit: AuditRecorder,
        catalog: Option<Arc<dyn ContextCatalog>>,
        blobs: Option<Arc<dyn BlobStore>>,
    ) -> Self {
        Self {
            store,
            catalog,
            blobs,
            access,
            audit,
        }
    }

    pub fn store(&self) -> Arc<dyn ContextStore> {
        Arc::clone(&self.store)
    }

    pub fn access(&self) -> &AccessController {
        &self.access
    }

    pub fn audit(&self) -> &AuditRecorder {
        &self.audit
    }

    pub fn search(&self, principal: &Principal, query: SearchQuery) -> ServiceResult<SearchResult> {
        let grant = match self
            .access
            .authorize(principal, PermissionScope::SearchMetadata)
        {
            Ok(grant) => grant,
            Err(error) => {
                self.record(
                    &principal.id,
                    AuditAction::Search,
                    AuditOutcome::Denied,
                    Vec::new(),
                    |details| {
                        details.code("tool", "search_context");
                    },
                )?;
                return Err(error);
            }
        };
        match self.search_with_grant(&grant, &query) {
            Ok(result) => {
                let object_ids = result
                    .observations
                    .iter()
                    .map(|hit| hit.observation.id.clone())
                    .chain(
                        result
                            .visual_evidence
                            .iter()
                            .map(|hit| hit.evidence.id.clone()),
                    )
                    .collect();
                self.record(
                    &principal.id,
                    AuditAction::Search,
                    AuditOutcome::Allowed,
                    object_ids,
                    |details| {
                        details.code("tool", "search_context");
                        details.count("results", result.observations.len());
                        details.count("visual_evidence", result.visual_evidence.len());
                    },
                )?;
                Ok(result)
            }
            Err(error) => {
                self.record(
                    &principal.id,
                    AuditAction::Search,
                    error.audit_outcome(),
                    Vec::new(),
                    |details| {
                        details.code("tool", "search_context");
                        details.code("reason_code", error.code());
                    },
                )?;
                Err(error)
            }
        }
    }

    pub(crate) fn search_with_grant(
        &self,
        grant: &AgentGrant,
        request: &SearchQuery,
    ) -> ServiceResult<SearchResult> {
        let now = self.access.now();
        let original_query = request.clone();
        if request.source.is_some_and(|source| {
            !grant.source_filter.is_empty() && !grant.source_filter.contains(&source)
        }) || request.project.as_ref().is_some_and(|project| {
            !grant.project_filter.is_empty()
                && !grant
                    .project_filter
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(project))
        }) {
            return Ok(SearchResult {
                query: original_query,
                observations: Vec::new(),
                visual_evidence: Vec::new(),
            });
        }

        let mut effective = request.clone();
        if effective.source.is_none() && grant.source_filter.len() == 1 {
            effective.source = grant.source_filter.first().copied();
        }
        effective.limit = None;
        let result = self.store.search(&effective)?;
        let mut observations = Vec::new();
        for mut hit in result.observations {
            if !observation_in_scope(grant, &hit.observation) {
                continue;
            }
            let content_allowed = content_allowed(grant, now, hit.observation.source.kind);
            let needle = request
                .text
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty());
            if let Some(needle) = needle {
                let metadata_match = metadata_matches(&hit.observation, needle);
                let content_match = content_allowed && content_matches(&hit.observation, needle);
                let store_content_match = content_allowed
                    && hit
                        .matched_fields
                        .iter()
                        .any(|field| is_content_field(field));
                if !metadata_match && !content_match && !store_content_match {
                    continue;
                }
            }
            sanitize_observation(&mut hit.observation, content_allowed);
            if !content_allowed {
                hit.snippet = None;
                hit.matched_fields.retain(|field| !is_content_field(field));
            }
            observations.push(hit);
        }

        let mut visual_evidence = Vec::new();
        for mut hit in result.visual_evidence {
            if !self.visual_in_scope(grant, &hit.evidence)? {
                continue;
            }
            let screenshot_allowed = grant.allows(PermissionScope::ReadScreenshot, now);
            let needle = request
                .text
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty());
            if !screenshot_allowed {
                let metadata_match = needle.map_or(true, |needle| {
                    hit.evidence
                        .id
                        .to_lowercase()
                        .contains(&needle.to_lowercase())
                        || hit
                            .evidence
                            .mime_type
                            .to_lowercase()
                            .contains(&needle.to_lowercase())
                });
                if !metadata_match || is_content_field(&hit.matched_field) {
                    continue;
                }
                hit.evidence.ocr_text = None;
                hit.snippet = None;
            }
            visual_evidence.push(hit);
        }
        if let Some(limit) = request.limit {
            observations.truncate(limit);
            let remaining = limit.saturating_sub(observations.len());
            visual_evidence.truncate(remaining);
        }

        Ok(SearchResult {
            query: original_query,
            observations,
            visual_evidence,
        })
    }

    pub fn context_at(
        &self,
        principal: &Principal,
        query: ContextQuery,
    ) -> ServiceResult<ContextResult> {
        let grant = match self
            .access
            .authorize(principal, PermissionScope::SearchMetadata)
        {
            Ok(grant) => grant,
            Err(error) => {
                self.record(
                    &principal.id,
                    AuditAction::ContextQuery,
                    AuditOutcome::Denied,
                    Vec::new(),
                    |details| {
                        details.code("tool", "context_at");
                    },
                )?;
                return Err(error);
            }
        };
        match self.context_with_grant(&grant, &query) {
            Ok(result) => {
                let object_ids = result
                    .observations
                    .iter()
                    .map(|hit| hit.observation.id.clone())
                    .chain(result.snapshots.iter().map(|hit| hit.snapshot.id.clone()))
                    .chain(
                        result
                            .visual_evidence
                            .iter()
                            .map(|hit| hit.evidence.id.clone()),
                    )
                    .collect();
                self.record(
                    &principal.id,
                    AuditAction::ContextQuery,
                    AuditOutcome::Allowed,
                    object_ids,
                    |details| {
                        details.code("tool", "context_at");
                        details.count("observations", result.observations.len());
                        details.count("snapshots", result.snapshots.len());
                        details.count("visual_evidence", result.visual_evidence.len());
                    },
                )?;
                Ok(result)
            }
            Err(error) => {
                self.record(
                    &principal.id,
                    AuditAction::ContextQuery,
                    error.audit_outcome(),
                    Vec::new(),
                    |details| {
                        details.code("tool", "context_at");
                        details.code("reason_code", error.code());
                    },
                )?;
                Err(error)
            }
        }
    }

    pub(crate) fn context_with_grant(
        &self,
        grant: &AgentGrant,
        query: &ContextQuery,
    ) -> ServiceResult<ContextResult> {
        let now = self.access.now();
        if query.source.is_some_and(|source| {
            !grant.source_filter.is_empty() && !grant.source_filter.contains(&source)
        }) {
            return Ok(ContextResult {
                query_at: query.at,
                observations: Vec::new(),
                snapshots: Vec::new(),
                visual_evidence: Vec::new(),
                gaps: Vec::new(),
                missing_sources: query.source.into_iter().collect(),
            });
        }
        let result = self.store.query_context(query)?;
        let mut observations = Vec::new();
        for mut hit in result.observations {
            if !observation_in_scope(grant, &hit.observation) {
                continue;
            }
            let content_allowed = content_allowed(grant, now, hit.observation.source.kind);
            sanitize_observation(&mut hit.observation, content_allowed);
            observations.push(hit);
        }
        let mut snapshots = result.snapshots;
        let workspace_allowed =
            grant.source_filter.is_empty() || grant.source_filter.contains(&SourceKind::Workspace);
        if !workspace_allowed || !grant.project_filter.is_empty() {
            snapshots.clear();
        }
        let mut visual_evidence = Vec::new();
        for mut hit in result.visual_evidence {
            if !self.visual_in_scope(grant, &hit.evidence)? {
                continue;
            }
            if !grant.allows(PermissionScope::ReadScreenshot, now) {
                hit.evidence.ocr_text = None;
            }
            visual_evidence.push(hit);
        }
        let mut gaps = result.gaps;
        if !gaps_allowed(grant) {
            gaps.clear();
        }
        let missing_sources = result
            .missing_sources
            .into_iter()
            .filter(|source| grant.source_filter.is_empty() || grant.source_filter.contains(source))
            .collect();
        Ok(ContextResult {
            query_at: result.query_at,
            observations,
            snapshots,
            visual_evidence,
            gaps,
            missing_sources,
        })
    }

    pub fn list_gaps(&self, principal: &Principal, range: TimeRange) -> ServiceResult<Vec<Gap>> {
        let grant = match self
            .access
            .authorize(principal, PermissionScope::SearchMetadata)
        {
            Ok(grant) => grant,
            Err(error) => {
                self.record(
                    &principal.id,
                    AuditAction::ContextQuery,
                    AuditOutcome::Denied,
                    Vec::new(),
                    |details| {
                        details.code("tool", "list_gaps");
                    },
                )?;
                return Err(error);
            }
        };
        let gaps = if gaps_allowed(&grant) {
            match self.store.list_gaps(&range) {
                Ok(gaps) => gaps,
                Err(error) => {
                    let error = ServiceError::from(error);
                    self.record(
                        &principal.id,
                        AuditAction::ContextQuery,
                        error.audit_outcome(),
                        Vec::new(),
                        |details| {
                            details.code("tool", "list_gaps");
                            details.code("reason_code", error.code());
                        },
                    )?;
                    return Err(error);
                }
            }
        } else {
            Vec::new()
        };
        self.record(
            &principal.id,
            AuditAction::ContextQuery,
            AuditOutcome::Allowed,
            gaps.iter().map(|gap| gap.id.clone()).collect(),
            |details| {
                details.code("tool", "list_gaps");
                details.count("results", gaps.len());
            },
        )?;
        Ok(gaps)
    }

    pub fn get_evidence(
        &self,
        principal: &Principal,
        evidence_id: &str,
    ) -> ServiceResult<EvidencePayload> {
        let access = self.access_evidence(
            principal,
            evidence_id,
            EvidenceReadOptions {
                tool: "get_evidence",
                query_at: None,
                include_bytes: true,
                prefer_thumbnail: false,
                include_related: false,
                require_search_metadata: false,
                map_scope_denial_to_not_found: false,
                missing_blob_is_unavailable: false,
            },
        )?;
        let bytes = access.bytes.expect("evidence byte access requested");
        Ok(EvidencePayload {
            mime_type: access.evidence.mime_type.clone(),
            deep_link: evidence_deep_link(&access.evidence.id),
            evidence: access.evidence,
            bytes_base64: base64_encode(&bytes),
        })
    }

    pub(crate) fn get_evidence_detail_at(
        &self,
        principal: &Principal,
        evidence_id: &str,
        query_at: Timestamp,
    ) -> ServiceResult<EvidenceAccess> {
        self.access_evidence(
            principal,
            evidence_id,
            EvidenceReadOptions {
                tool: "ui_evidence_detail",
                query_at: Some(query_at),
                include_bytes: false,
                prefer_thumbnail: false,
                include_related: true,
                require_search_metadata: true,
                map_scope_denial_to_not_found: true,
                missing_blob_is_unavailable: false,
            },
        )
    }

    pub(crate) fn get_evidence_content_at(
        &self,
        principal: &Principal,
        evidence_id: &str,
        query_at: Timestamp,
    ) -> ServiceResult<EvidenceAccess> {
        self.access_evidence(
            principal,
            evidence_id,
            EvidenceReadOptions {
                tool: "ui_evidence_content",
                query_at: Some(query_at),
                include_bytes: true,
                prefer_thumbnail: false,
                include_related: false,
                require_search_metadata: true,
                map_scope_denial_to_not_found: true,
                missing_blob_is_unavailable: true,
            },
        )
    }

    pub(crate) fn get_evidence_thumbnail_at(
        &self,
        principal: &Principal,
        evidence_id: &str,
        query_at: Timestamp,
    ) -> ServiceResult<EvidenceAccess> {
        self.access_evidence(
            principal,
            evidence_id,
            EvidenceReadOptions {
                tool: "ui_evidence_thumbnail",
                query_at: Some(query_at),
                include_bytes: true,
                prefer_thumbnail: true,
                include_related: false,
                require_search_metadata: true,
                map_scope_denial_to_not_found: true,
                missing_blob_is_unavailable: true,
            },
        )
    }

    fn access_evidence(
        &self,
        principal: &Principal,
        evidence_id: &str,
        options: EvidenceReadOptions,
    ) -> ServiceResult<EvidenceAccess> {
        let grant = match self
            .access
            .authorize(principal, PermissionScope::ReadScreenshot)
        {
            Ok(grant) => grant,
            Err(error) => {
                self.record_evidence_error(
                    principal,
                    evidence_id,
                    options.tool,
                    error.audit_outcome(),
                    error.code(),
                )?;
                return Err(error);
            }
        };
        if options.require_search_metadata
            && !grant.allows(PermissionScope::SearchMetadata, self.access.now())
        {
            let error =
                ServiceError::PermissionDenied("search metadata permission is required".to_owned());
            self.record_evidence_error(
                principal,
                evidence_id,
                options.tool,
                AuditOutcome::Denied,
                error.code(),
            )?;
            return Err(error);
        }
        let evidence = match self.resolve_evidence_for_grant(&grant, evidence_id) {
            Ok(evidence) => evidence,
            Err(error) => {
                self.record_evidence_error(
                    principal,
                    evidence_id,
                    options.tool,
                    error.audit_outcome(),
                    error.code(),
                )?;
                if options.map_scope_denial_to_not_found
                    && matches!(error, ServiceError::PermissionDenied(_))
                {
                    return Err(ServiceError::NotFound(format!("evidence `{evidence_id}`")));
                }
                return Err(error);
            }
        };
        if let Some(query_at) = options.query_at {
            if evidence.captured_at > query_at {
                let error = ServiceError::NotFound("evidence is later than query_at".to_owned());
                self.record_evidence_error(
                    principal,
                    evidence_id,
                    options.tool,
                    error.audit_outcome(),
                    error.code(),
                )?;
                return Err(error);
            }
        }
        let related_observations = if options.include_related {
            match self.related_observations_for_grant(&grant, &evidence) {
                Ok(observations) => observations,
                Err(error) => {
                    self.record_evidence_error(
                        principal,
                        evidence_id,
                        options.tool,
                        error.audit_outcome(),
                        error.code(),
                    )?;
                    return Err(error);
                }
            }
        } else {
            Vec::new()
        };
        let bytes = if options.include_bytes {
            let result = if options.missing_blob_is_unavailable {
                match self.blobs.as_ref() {
                    Some(blobs) => {
                        if !blobs.exists(&evidence.blob_id).unwrap_or(false) {
                            Err(ServiceError::Unavailable(
                                "evidence content unavailable".to_owned(),
                            ))
                        } else {
                            let thumb_id = format!("{}-thumb", evidence.blob_id);
                            let target_id = if options.prefer_thumbnail
                                && blobs.exists(&thumb_id).unwrap_or(false)
                            {
                                thumb_id.as_str()
                            } else {
                                evidence.blob_id.as_str()
                            };
                            blobs.get(target_id).map_err(ServiceError::from)
                        }
                    }
                    None => Err(ServiceError::Unavailable(
                        "evidence content unavailable".to_owned(),
                    )),
                }
            } else {
                match self.blobs.as_ref() {
                    Some(blobs) => blobs.get(&evidence.blob_id).map_err(ServiceError::from),
                    None => Err(ServiceError::Unavailable(
                        "encrypted blob store is not configured".to_owned(),
                    )),
                }
            };
            match result {
                Ok(bytes) => Some(bytes),
                Err(error) => {
                    self.record_evidence_error(
                        principal,
                        evidence_id,
                        options.tool,
                        error.audit_outcome(),
                        error.code(),
                    )?;
                    return Err(error);
                }
            }
        } else {
            None
        };
        let byte_count = bytes.as_ref().map(Vec::len);
        self.record(
            &principal.id,
            AuditAction::ReadScreenshot,
            AuditOutcome::Allowed,
            vec![evidence_id.to_owned()],
            |details| {
                details.code("tool", options.tool);
                if let Some(byte_count) = byte_count {
                    details.count("bytes", byte_count);
                }
            },
        )?;
        Ok(EvidenceAccess {
            evidence,
            bytes,
            related_observations,
        })
    }

    fn record_evidence_error(
        &self,
        principal: &Principal,
        evidence_id: &str,
        tool: &str,
        outcome: AuditOutcome,
        reason_code: &str,
    ) -> ServiceResult<()> {
        self.record(
            &principal.id,
            AuditAction::ReadScreenshot,
            outcome,
            vec![evidence_id.to_owned()],
            |details| {
                details.code("tool", tool);
                details.code("reason_code", reason_code);
            },
        )
    }

    fn resolve_evidence_for_grant(
        &self,
        grant: &AgentGrant,
        evidence_id: &str,
    ) -> ServiceResult<VisualEvidence> {
        let catalog = self.catalog.as_ref().ok_or_else(|| {
            ServiceError::Unavailable("evidence catalog is not configured".to_owned())
        })?;
        let evidence = catalog
            .get_visual_evidence(evidence_id)?
            .ok_or_else(|| ServiceError::NotFound(format!("evidence `{evidence_id}`")))?;
        if !self.visual_in_scope(grant, &evidence)? {
            return Err(ServiceError::PermissionDenied(format!(
                "evidence `{evidence_id}` is outside the agent grant scope"
            )));
        }
        if !grant.allows(PermissionScope::ReadScreenshot, self.access.now()) {
            return Err(ServiceError::PermissionDenied(
                "screenshot permission is required".to_owned(),
            ));
        }
        Ok(evidence)
    }

    fn related_observations_for_grant(
        &self,
        grant: &AgentGrant,
        evidence: &VisualEvidence,
    ) -> ServiceResult<Vec<Observation>> {
        if evidence.related_observation_ids.is_empty() {
            return Ok(Vec::new());
        }
        let result = self.search_with_grant(
            grant,
            &SearchQuery {
                limit: None,
                ..SearchQuery::default()
            },
        )?;
        let mut observations = result
            .observations
            .into_iter()
            .filter(|hit| {
                evidence
                    .related_observation_ids
                    .contains(&hit.observation.id)
            })
            .map(|hit| hit.observation)
            .collect::<Vec<_>>();
        observations.sort_by(|left, right| {
            right
                .observed_at
                .cmp(&left.observed_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(observations)
    }

    pub(crate) fn resolve_observations(
        &self,
        grant: &AgentGrant,
        ids: &[String],
    ) -> ServiceResult<Vec<Observation>> {
        let catalog = self.catalog.as_ref().ok_or_else(|| {
            ServiceError::Unavailable("observation catalog is not configured".to_owned())
        })?;
        let mut observations = Vec::new();
        for id in ids {
            let observation = catalog
                .get_observation(id)?
                .ok_or_else(|| ServiceError::NotFound(format!("observation `{id}`")))?;
            if !observation_in_scope(grant, &observation) {
                return Err(ServiceError::PermissionDenied(format!(
                    "observation `{id}` is outside the agent grant scope"
                )));
            }
            observations.push(observation);
        }
        Ok(observations)
    }

    fn visual_in_scope(
        &self,
        grant: &AgentGrant,
        evidence: &VisualEvidence,
    ) -> ServiceResult<bool> {
        if !grant.source_filter.is_empty() && !grant.source_filter.contains(&SourceKind::Screen) {
            return Ok(false);
        }
        if grant.project_filter.is_empty() {
            return Ok(true);
        }
        let Some(catalog) = self.catalog.as_ref() else {
            return Ok(false);
        };
        if evidence.related_observation_ids.is_empty() {
            return Ok(false);
        }
        for id in &evidence.related_observation_ids {
            if let Some(observation) = catalog.get_observation(id)? {
                if observation.project.as_ref().is_some_and(|project| {
                    grant
                        .project_filter
                        .iter()
                        .any(|allowed| allowed.eq_ignore_ascii_case(project))
                }) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn record<F>(
        &self,
        principal_id: &str,
        action: AuditAction,
        outcome: AuditOutcome,
        object_ids: Vec<String>,
        build: F,
    ) -> ServiceResult<()>
    where
        F: FnOnce(&mut AuditDetails),
    {
        let mut details = AuditDetails::new();
        build(&mut details);
        self.audit
            .record(principal_id, action, outcome, object_ids, details)
    }
}

pub(crate) fn observation_in_scope(grant: &AgentGrant, observation: &Observation) -> bool {
    let source_ok =
        grant.source_filter.is_empty() || grant.source_filter.contains(&observation.source.kind);
    let project_ok = grant.project_filter.is_empty()
        || observation.project.as_ref().is_some_and(|project| {
            grant
                .project_filter
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(project))
        });
    source_ok && project_ok
}

fn gaps_allowed(grant: &AgentGrant) -> bool {
    grant.project_filter.is_empty()
        && (grant.source_filter.is_empty() || grant.source_filter.contains(&SourceKind::Activity))
}

fn content_scope_for(kind: SourceKind) -> Option<PermissionScope> {
    match kind {
        SourceKind::Screen => Some(PermissionScope::ReadScreenshot),
        SourceKind::Agent | SourceKind::Browser => Some(PermissionScope::ReadConversationContent),
        SourceKind::Editor | SourceKind::Terminal | SourceKind::Office | SourceKind::File => {
            Some(PermissionScope::ReadFileContent)
        }
        SourceKind::Activity | SourceKind::Workspace | SourceKind::Other => None,
    }
}

fn content_allowed(grant: &AgentGrant, now: thendock_core::Timestamp, kind: SourceKind) -> bool {
    content_scope_for(kind).is_some_and(|scope| grant.allows(scope, now))
}

fn sanitize_observation(observation: &mut Observation, content_allowed: bool) {
    if !content_allowed {
        observation.searchable_text = None;
        observation.payload = Value::Null;
    }
}

fn metadata_matches(observation: &Observation, needle: &str) -> bool {
    let needle = needle.to_lowercase();
    [
        observation.title.as_deref(),
        observation.app.as_deref(),
        observation.project.as_deref(),
        observation.uri.as_deref(),
        Some(observation.object_id.as_str()),
        Some(observation.source.adapter.as_str()),
    ]
    .into_iter()
    .flatten()
    .any(|value| value.to_lowercase().contains(&needle))
}

fn content_matches(observation: &Observation, needle: &str) -> bool {
    let needle = needle.to_lowercase();
    observation
        .searchable_text
        .as_deref()
        .is_some_and(|text| text.to_lowercase().contains(&needle))
        || (!observation.payload.is_null()
            && observation
                .payload
                .to_string()
                .to_lowercase()
                .contains(&needle))
}

fn is_content_field(field: &str) -> bool {
    let field = field.to_ascii_lowercase();
    [
        "searchable_text",
        "payload",
        "content",
        "body",
        "ocr",
        "snippet",
        "full_text",
    ]
    .iter()
    .any(|marker| field.contains(marker))
        || field == "text"
}
