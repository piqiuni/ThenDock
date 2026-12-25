use std::collections::BTreeMap;

use chrono::{Datelike, Duration, FixedOffset, NaiveDate, TimeZone, Timelike, Utc};
use serde::{Deserialize, Serialize};
use thendock_core::{
    BlobStore, Capabilities, ContextQuery, ContextStore, CoreError, CoreResult, Gap, Observation,
    RestoreTarget, SourceKind, SourceRef, Timestamp, VersionEvidence, VisualEvidence,
};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TimelineGranularity {
    #[serde(alias = "15m", alias = "15_minutes")]
    FifteenMinutes,
    #[default]
    #[serde(alias = "1h")]
    Hour,
    #[serde(alias = "1d")]
    Day,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TimelineRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Timestamp>,
    #[serde(default)]
    pub timezone_offset_minutes: i32,
    #[serde(default)]
    pub granularity: TimelineGranularity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after_seconds: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TimelineBucket {
    pub start: Timestamp,
    pub end: Timestamp,
    pub label: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceValidity {
    Valid,
    Stale,
    Invalidated,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    Current,
    Stale,
    Invalidated,
    Missing,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TimelineItemKind {
    Observation,
    Workspace,
    VisualEvidence,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TimelineItem {
    pub id: String,
    pub kind: TimelineItemKind,
    pub source: SourceRef,
    pub observed_at: Timestamp,
    pub recorded_at: Timestamp,
    pub delta_seconds: i64,
    pub validity: EvidenceValidity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validity_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub object_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Capabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<RestoreTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<VersionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_observation_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SourceLane {
    pub source: SourceRef,
    pub source_kind: SourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_seconds: Option<i64>,
    pub state: SourceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_reason: Option<String>,
    #[serde(default)]
    pub items: Vec<TimelineItem>,
    #[serde(default)]
    pub gaps: Vec<Gap>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TimelineResult {
    pub from: Timestamp,
    pub to: Timestamp,
    pub query_at: Timestamp,
    pub timezone_offset_minutes: i32,
    pub granularity: TimelineGranularity,
    pub buckets: Vec<TimelineBucket>,
    pub lanes: Vec<SourceLane>,
    pub gaps: Vec<Gap>,
    pub missing_sources: Vec<SourceKind>,
    pub total_items: usize,
    pub invalidated_items: usize,
}

pub fn build_timeline(
    store: &dyn ContextStore,
    blobs: &dyn BlobStore,
    request: &TimelineRequest,
    now: Timestamp,
) -> CoreResult<TimelineResult> {
    let (from, to, query_at, offset) = resolve_range(request, now)?;
    let buckets = build_buckets(from, to, request.granularity, offset)?;
    let context = store.query_context(&ContextQuery {
        at: query_at,
        device_id: request.device_id.clone(),
        source: None,
    })?;
    let gap_range = thendock_core::TimeRange {
        from: from.min(query_at),
        to: to.max(query_at),
    };
    let mut gaps: Vec<Gap> = store.list_gaps(&gap_range)?;
    if let Some(device) = request.device_id.as_deref() {
        gaps.retain(|gap| gap.device_id.as_deref().map_or(true, |id| id == device));
    }
    let stale_after = request.stale_after_seconds.unwrap_or(86_400).max(0);
    let mut drafts: BTreeMap<String, LaneDraft> = BTreeMap::new();

    for hit in &context.observations {
        let observation = &hit.observation;
        if !matches_observation_request(observation, request) {
            continue;
        }
        let delta = (query_at - observation.observed_at).num_seconds().max(0);
        let (validity, reason) = time_validity(delta, stale_after);
        let item = TimelineItem {
            id: observation.id.clone(),
            kind: TimelineItemKind::Observation,
            source: observation.source.clone(),
            observed_at: observation.observed_at,
            recorded_at: observation.recorded_at,
            delta_seconds: delta,
            validity,
            validity_reason: reason,
            title: observation.title.clone(),
            object_id: observation.object_id.clone(),
            uri: observation.uri.clone(),
            app: observation.app.clone(),
            project: observation.project.clone(),
            capabilities: Some(observation.capabilities.clone()),
            restore: observation.restore.clone(),
            version: observation.version.clone(),
            evidence_id: None,
            display_id: None,
            mime_type: None,
            thumbnail_path: None,
            related_observation_ids: Vec::new(),
        };
        add_item(&mut drafts, item, from, to);
    }

    for hit in &context.snapshots {
        let snapshot = &hit.snapshot;
        if request
            .source
            .is_some_and(|source| source != SourceKind::Workspace)
            || request
                .app
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .is_some_and(|wanted| {
                    !snapshot.windows.iter().any(|window| {
                        window.app.trim().to_lowercase() == wanted.trim().to_lowercase()
                    })
                })
            || request
                .project
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
        {
            continue;
        }
        let delta = (query_at - snapshot.observed_at).num_seconds().max(0);
        let (validity, reason) = time_validity(delta, stale_after);
        let item = TimelineItem {
            id: snapshot.id.clone(),
            kind: TimelineItemKind::Workspace,
            source: SourceRef::new(SourceKind::Workspace, "system"),
            observed_at: snapshot.observed_at,
            recorded_at: snapshot.recorded_at,
            delta_seconds: delta,
            validity,
            validity_reason: reason,
            title: Some(format!("工作区清单 · {} 个窗口", snapshot.windows.len())),
            object_id: snapshot.id.clone(),
            uri: None,
            app: None,
            project: None,
            capabilities: None,
            restore: None,
            version: None,
            evidence_id: None,
            display_id: None,
            mime_type: None,
            thumbnail_path: None,
            related_observation_ids: Vec::new(),
        };
        add_item(&mut drafts, item, from, to);
    }

    let all_visual = &context.visual_evidence;
    for hit in all_visual {
        let evidence = &hit.evidence;
        if !matches_visual_request(evidence, &context.observations, request) {
            continue;
        }
        let delta = (query_at - evidence.captured_at).num_seconds().max(0);
        let (validity, reason) = visual_validity(blobs, evidence, all_visual, delta, stale_after);
        let thumb_id = format!("{}-thumb", evidence.blob_id);
        let has_thumbnail =
            validity != EvidenceValidity::Invalidated && blobs.exists(&thumb_id).unwrap_or(false);
        let item = TimelineItem {
            id: evidence.id.clone(),
            kind: TimelineItemKind::VisualEvidence,
            source: SourceRef::new(SourceKind::Screen, "system"),
            observed_at: evidence.captured_at,
            recorded_at: evidence.recorded_at,
            delta_seconds: delta,
            validity,
            validity_reason: reason,
            title: Some(format!("屏幕证据 · {}", evidence.display_id)),
            object_id: evidence.display_id.clone(),
            uri: None,
            app: None,
            project: None,
            capabilities: None,
            restore: None,
            version: None,
            evidence_id: Some(evidence.id.clone()),
            display_id: Some(evidence.display_id.clone()),
            mime_type: Some(evidence.mime_type.clone()),
            thumbnail_path: has_thumbnail
                .then(|| crate::server::canonical_thumbnail_path(&evidence.id)),
            related_observation_ids: evidence.related_observation_ids.clone(),
        };
        add_item(&mut drafts, item, from, to);
    }

    let mut lanes: Vec<SourceLane> = drafts
        .into_values()
        .map(|mut draft| {
            draft.items.sort_by(|left, right| {
                right
                    .observed_at
                    .cmp(&left.observed_at)
                    .then_with(|| left.id.cmp(&right.id))
            });
            if draft.items.is_empty() {
                if let Some(latest) = draft.latest {
                    draft.items.push(latest);
                }
            }
            let latest = draft.items.first();
            let (state, state_reason) = match latest {
                None => (SourceState::Missing, None),
                Some(item) => match item.validity {
                    EvidenceValidity::Valid => (SourceState::Current, None),
                    EvidenceValidity::Stale => (SourceState::Stale, item.validity_reason.clone()),
                    EvidenceValidity::Invalidated => {
                        (SourceState::Invalidated, item.validity_reason.clone())
                    }
                },
            };
            SourceLane {
                source_kind: draft.source.kind,
                source: draft.source,
                observed_at: latest.map(|item| item.observed_at),
                delta_seconds: latest.map(|item| item.delta_seconds),
                state,
                state_reason,
                items: draft.items,
                gaps: gaps.clone(),
            }
        })
        .collect();
    lanes.sort_by(|left, right| {
        left.source_kind
            .cmp(&right.source_kind)
            .then_with(|| left.source.adapter.cmp(&right.source.adapter))
    });
    let present: Vec<SourceKind> = lanes.iter().map(|lane| lane.source_kind).collect();
    let missing_sources = ALL_SOURCE_KINDS
        .iter()
        .copied()
        .filter(|kind| request.source.map_or(true, |wanted| wanted == *kind))
        .filter(|kind| !present.contains(kind))
        .collect();
    let total_items: usize = lanes.iter().map(|lane| lane.items.len()).sum();
    let invalidated_items = lanes
        .iter()
        .flat_map(|lane| lane.items.iter())
        .filter(|item| item.validity == EvidenceValidity::Invalidated)
        .count();
    Ok(TimelineResult {
        from,
        to,
        query_at,
        timezone_offset_minutes: request.timezone_offset_minutes,
        granularity: request.granularity,
        buckets,
        lanes,
        gaps,
        missing_sources,
        total_items,
        invalidated_items,
    })
}

const ALL_SOURCE_KINDS: [SourceKind; 10] = [
    SourceKind::Activity,
    SourceKind::Workspace,
    SourceKind::Screen,
    SourceKind::Browser,
    SourceKind::Editor,
    SourceKind::Terminal,
    SourceKind::Office,
    SourceKind::Agent,
    SourceKind::File,
    SourceKind::Other,
];

struct LaneDraft {
    source: SourceRef,
    items: Vec<TimelineItem>,
    latest: Option<TimelineItem>,
}

fn add_item(
    drafts: &mut BTreeMap<String, LaneDraft>,
    item: TimelineItem,
    from: Timestamp,
    to: Timestamp,
) {
    let key = format!("{:?}|{}", item.source.kind, item.source.adapter);
    let draft = drafts.entry(key).or_insert_with(|| LaneDraft {
        source: item.source.clone(),
        items: Vec::new(),
        latest: None,
    });
    let newer = draft.latest.as_ref().map_or(true, |current| {
        item.observed_at > current.observed_at
            || item.observed_at == current.observed_at && item.id < current.id
    });
    if newer {
        draft.latest = Some(item.clone());
    }
    if item.observed_at >= from && item.observed_at <= to {
        draft.items.push(item);
    }
}

fn text_matches(filter: Option<&str>, value: Option<&str>) -> bool {
    let Some(filter) = filter.map(str::trim).filter(|value| !value.is_empty()) else {
        return true;
    };
    value.is_some_and(|value| value.trim().to_lowercase() == filter.to_lowercase())
}

fn matches_observation_request(observation: &Observation, request: &TimelineRequest) -> bool {
    request
        .source
        .map_or(true, |kind| kind == observation.source.kind)
        && request
            .device_id
            .as_deref()
            .map_or(true, |device| device == observation.device_id)
        && text_matches(request.app.as_deref(), observation.app.as_deref())
        && text_matches(request.project.as_deref(), observation.project.as_deref())
}

fn matches_visual_request(
    evidence: &VisualEvidence,
    observations: &[thendock_core::ObservationHit],
    request: &TimelineRequest,
) -> bool {
    if request
        .source
        .is_some_and(|kind| kind != SourceKind::Screen)
        || request
            .device_id
            .as_deref()
            .is_some_and(|device| device != evidence.device_id)
    {
        return false;
    }
    let has_app = request
        .app
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());
    let has_project = request
        .project
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());
    if !has_app && !has_project {
        return true;
    }
    observations.iter().any(|hit| {
        evidence
            .related_observation_ids
            .contains(&hit.observation.id)
            && text_matches(request.app.as_deref(), hit.observation.app.as_deref())
            && text_matches(
                request.project.as_deref(),
                hit.observation.project.as_deref(),
            )
    })
}

fn time_validity(delta: i64, stale_after: i64) -> (EvidenceValidity, Option<String>) {
    if delta > stale_after {
        (
            EvidenceValidity::Stale,
            Some(format!("观测距今 {} 秒，超过新鲜度阈值", delta)),
        )
    } else {
        (EvidenceValidity::Valid, None)
    }
}

fn visual_validity(
    blobs: &dyn BlobStore,
    evidence: &VisualEvidence,
    all_evidence: &[thendock_core::VisualEvidenceHit],
    delta: i64,
    stale_after: i64,
) -> (EvidenceValidity, Option<String>) {
    let blob_id = if let Some(original_id) = evidence.duplicate_of.as_deref() {
        match all_evidence
            .iter()
            .find(|hit| hit.evidence.id == original_id)
        {
            Some(original) => original.evidence.blob_id.as_str(),
            None => {
                return (
                    EvidenceValidity::Invalidated,
                    Some("去重源不可用".to_owned()),
                )
            }
        }
    } else {
        evidence.blob_id.as_str()
    };
    if !blobs.exists(blob_id).unwrap_or(false) {
        return (
            EvidenceValidity::Invalidated,
            Some("证据内容不可用".to_owned()),
        );
    }
    time_validity(delta, stale_after)
}

fn resolve_range(
    request: &TimelineRequest,
    now: Timestamp,
) -> CoreResult<(Timestamp, Timestamp, Timestamp, FixedOffset)> {
    if !(-14 * 60..=14 * 60).contains(&request.timezone_offset_minutes) {
        return Err(CoreError::InvalidInput(
            "timezone_offset_minutes is out of range".to_owned(),
        ));
    }
    let offset = FixedOffset::east_opt(request.timezone_offset_minutes * 60)
        .ok_or_else(|| CoreError::InvalidInput("invalid timezone offset".to_owned()))?;
    let local_now = now.with_timezone(&offset);
    let date = request.date.unwrap_or_else(|| local_now.date_naive());
    let midnight = date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| CoreError::InvalidInput("invalid date".to_owned()))?;
    let day_start = offset
        .from_local_datetime(&midnight)
        .single()
        .ok_or_else(|| CoreError::InvalidInput("ambiguous local date".to_owned()))?
        .with_timezone(&Utc);
    let from = request.from.unwrap_or(day_start);
    let to = request.to.unwrap_or_else(|| {
        if request.date.is_some() {
            day_start + Duration::days(1)
        } else {
            from + Duration::days(1)
        }
    });
    if from >= to {
        return Err(CoreError::InvalidInput(
            "timeline from must precede to".to_owned(),
        ));
    }
    let query_at = request.at.unwrap_or(to);
    Ok((from, to, query_at, offset))
}

fn build_buckets(
    from: Timestamp,
    to: Timestamp,
    granularity: TimelineGranularity,
    offset: FixedOffset,
) -> CoreResult<Vec<TimelineBucket>> {
    let unit_secs = match granularity {
        TimelineGranularity::FifteenMinutes => 15 * 60,
        TimelineGranularity::Hour => 60 * 60,
        TimelineGranularity::Day => 24 * 60 * 60,
    };
    let local_start = from.with_timezone(&offset).timestamp();
    let mut cursor = local_start.div_euclid(unit_secs) * unit_secs;
    let end_ts = to.timestamp();
    let mut buckets = Vec::new();
    while cursor < end_ts {
        if buckets.len() >= 512 {
            return Err(CoreError::InvalidInput(
                "time range is too large for the selected granularity".to_owned(),
            ));
        }
        let start = offset
            .timestamp_opt(cursor, 0)
            .single()
            .ok_or_else(|| CoreError::InvalidInput("invalid bucket start".to_owned()))?
            .with_timezone(&Utc);
        let end = offset
            .timestamp_opt(cursor + unit_secs, 0)
            .single()
            .ok_or_else(|| CoreError::InvalidInput("invalid bucket end".to_owned()))?
            .with_timezone(&Utc);
        let local = start.with_timezone(&offset);
        let label = match granularity {
            TimelineGranularity::FifteenMinutes => {
                format!("{:02}:{:02}", local.hour(), local.minute())
            }
            TimelineGranularity::Hour => format!("{:02}:00", local.hour()),
            TimelineGranularity::Day => format!("{:02}-{:02}", local.month(), local.day()),
        };
        buckets.push(TimelineBucket { start, end, label });
        cursor += unit_secs;
    }
    Ok(buckets)
}
