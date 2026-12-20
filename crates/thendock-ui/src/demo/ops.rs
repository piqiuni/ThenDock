use std::collections::BTreeSet;

use thendock_core::{
    ContextQuery, ContextResult, DeleteFilter, DeleteReport, Gap, Observation, ObservationHit,
    SearchHit, SearchQuery, SearchResult, SnapshotHit, SourceKind, TimeRange, VisualEvidence,
    VisualEvidenceHit, VisualSearchHit,
};

use super::store::MemoryData;

const ALL_SOURCES: [SourceKind; 10] = [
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

fn normalized(value: &str) -> String {
    value.trim().to_lowercase()
}

fn has_filter(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|item| !item.trim().is_empty())
}

pub(super) fn context_result(data: &MemoryData, query: &ContextQuery) -> ContextResult {
    let mut observations = Vec::new();
    let mut present = BTreeSet::new();
    for item in &data.observations {
        if item.observed_at > query.at
            || query
                .device_id
                .as_deref()
                .is_some_and(|id| id != item.device_id)
            || query.source.is_some_and(|kind| kind != item.source.kind)
        {
            continue;
        }
        present.insert(item.source.kind);
        observations.push(ObservationHit {
            delta_seconds: (query.at - item.observed_at).num_seconds().max(0),
            observation: item.clone(),
        });
    }
    observations.sort_by(|left, right| {
        right
            .observation
            .observed_at
            .cmp(&left.observation.observed_at)
            .then_with(|| left.observation.id.cmp(&right.observation.id))
    });

    let allow_workspace = query.source.is_none() || query.source == Some(SourceKind::Workspace);
    let mut snapshots = Vec::new();
    if allow_workspace {
        for item in &data.snapshots {
            if item.observed_at > query.at
                || query
                    .device_id
                    .as_deref()
                    .is_some_and(|id| id != item.device_id)
            {
                continue;
            }
            present.insert(SourceKind::Workspace);
            snapshots.push(SnapshotHit {
                delta_seconds: (query.at - item.observed_at).num_seconds().max(0),
                snapshot: item.clone(),
            });
        }
        snapshots.sort_by(|left, right| {
            right
                .snapshot
                .observed_at
                .cmp(&left.snapshot.observed_at)
                .then_with(|| left.snapshot.id.cmp(&right.snapshot.id))
        });
    }

    let allow_screen = query.source.is_none() || query.source == Some(SourceKind::Screen);
    let mut visual_evidence = Vec::new();
    if allow_screen {
        for item in &data.visual_evidence {
            if item.captured_at > query.at
                || query
                    .device_id
                    .as_deref()
                    .is_some_and(|id| id != item.device_id)
            {
                continue;
            }
            present.insert(SourceKind::Screen);
            visual_evidence.push(VisualEvidenceHit {
                delta_seconds: (query.at - item.captured_at).num_seconds().max(0),
                evidence: item.clone(),
            });
        }
        visual_evidence.sort_by(|left, right| {
            right
                .evidence
                .captured_at
                .cmp(&left.evidence.captured_at)
                .then_with(|| left.evidence.id.cmp(&right.evidence.id))
        });
    }

    let mut gaps: Vec<Gap> = data
        .gaps
        .iter()
        .filter(|gap| {
            let device_ok = query
                .device_id
                .as_deref()
                .map_or(true, |id| gap.device_id.as_deref() == Some(id));
            device_ok && gap.start <= query.at && gap.end >= query.at
        })
        .cloned()
        .collect();
    gaps.sort_by(|left, right| {
        left.start
            .cmp(&right.start)
            .then_with(|| left.id.cmp(&right.id))
    });

    let missing_sources = ALL_SOURCES
        .iter()
        .copied()
        .filter(|kind| query.source.map_or(true, |wanted| wanted == *kind))
        .filter(|kind| !present.contains(kind))
        .collect();
    ContextResult {
        query_at: query.at,
        observations,
        snapshots,
        visual_evidence,
        gaps,
        missing_sources,
    }
}

pub(super) fn gaps_in_range(data: &MemoryData, range: &TimeRange) -> Vec<Gap> {
    let mut gaps: Vec<Gap> = data
        .gaps
        .iter()
        .filter(|gap| gap.start <= range.to && gap.end >= range.from)
        .cloned()
        .collect();
    gaps.sort_by(|left, right| {
        left.start
            .cmp(&right.start)
            .then_with(|| left.id.cmp(&right.id))
    });
    gaps
}

fn query_term(query: &SearchQuery) -> Option<String> {
    query
        .text
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_lowercase)
}

fn matches_time(
    at: thendock_core::Timestamp,
    from: Option<thendock_core::Timestamp>,
    to: Option<thendock_core::Timestamp>,
) -> bool {
    from.map_or(true, |start| at >= start) && to.map_or(true, |end| at <= end)
}

fn matches_exact_filter(filter: &Option<String>, value: Option<&str>) -> bool {
    if !has_filter(filter) {
        return true;
    }
    value.is_some_and(|found| normalized(found) == normalized(filter.as_deref().unwrap_or("")))
}

fn snippet(text: &str) -> String {
    text.chars().take(160).collect()
}

fn observation_search_hit(
    observation: &Observation,
    query: &SearchQuery,
    term: Option<&str>,
) -> Option<SearchHit> {
    if !matches_time(observation.observed_at, query.from, query.to)
        || query
            .source
            .is_some_and(|kind| kind != observation.source.kind)
        || !matches_exact_filter(&query.app, observation.app.as_deref())
        || !matches_exact_filter(&query.project, observation.project.as_deref())
    {
        return None;
    }
    let fields = [
        ("title", observation.title.as_deref()),
        ("object_id", Some(observation.object_id.as_str())),
        ("uri", observation.uri.as_deref()),
        ("app", observation.app.as_deref()),
        ("project", observation.project.as_deref()),
        ("searchable_text", observation.searchable_text.as_deref()),
        ("source.adapter", Some(observation.source.adapter.as_str())),
    ];
    let matched_fields: Vec<String> = match term {
        None => Vec::new(),
        Some(needle) => fields
            .iter()
            .filter(|(_, value)| value.is_some_and(|text| text.to_lowercase().contains(needle)))
            .map(|(name, _)| (*name).to_owned())
            .collect(),
    };
    if term.is_some() && matched_fields.is_empty() {
        return None;
    }
    let snippet = observation
        .searchable_text
        .as_deref()
        .or(observation.title.as_deref())
        .map(snippet);
    Some(SearchHit {
        observation: observation.clone(),
        matched_fields,
        snippet,
    })
}

fn visual_matches_filters(
    data: &MemoryData,
    evidence: &VisualEvidence,
    query: &SearchQuery,
) -> bool {
    if !matches_time(evidence.captured_at, query.from, query.to) {
        return false;
    }
    if query.source.is_some_and(|kind| kind != SourceKind::Screen) {
        return false;
    }
    if !has_filter(&query.app) && !has_filter(&query.project) {
        return true;
    }
    data.observations.iter().any(|observation| {
        evidence.related_observation_ids.contains(&observation.id)
            && matches_exact_filter(&query.app, observation.app.as_deref())
            && matches_exact_filter(&query.project, observation.project.as_deref())
    })
}

fn visual_search_hit(
    data: &MemoryData,
    evidence: &VisualEvidence,
    query: &SearchQuery,
    term: Option<&str>,
) -> Option<VisualSearchHit> {
    if !visual_matches_filters(data, evidence, query) {
        return None;
    }
    let matched = match term {
        None => true,
        Some(needle) => evidence
            .ocr_text
            .as_deref()
            .is_some_and(|text| text.to_lowercase().contains(needle)),
    };
    if !matched {
        return None;
    }
    Some(VisualSearchHit {
        matched_field: if term.is_some() {
            "ocr_text".to_owned()
        } else {
            "visual_evidence".to_owned()
        },
        snippet: evidence.ocr_text.as_deref().map(snippet),
        evidence: evidence.clone(),
    })
}

pub(super) fn search_result(data: &MemoryData, query: &SearchQuery) -> SearchResult {
    let term = query_term(query);
    let mut observations: Vec<SearchHit> = data
        .observations
        .iter()
        .filter_map(|item| observation_search_hit(item, query, term.as_deref()))
        .collect();
    observations.sort_by(|left, right| {
        right
            .observation
            .observed_at
            .cmp(&left.observation.observed_at)
            .then_with(|| left.observation.id.cmp(&right.observation.id))
    });

    let mut visual_evidence: Vec<VisualSearchHit> = data
        .visual_evidence
        .iter()
        .filter_map(|item| visual_search_hit(data, item, query, term.as_deref()))
        .collect();
    visual_evidence.sort_by(|left, right| {
        right
            .evidence
            .captured_at
            .cmp(&left.evidence.captured_at)
            .then_with(|| left.evidence.id.cmp(&right.evidence.id))
    });

    let limit = query.limit.unwrap_or(usize::MAX);
    observations.truncate(limit);
    let remaining = limit.saturating_sub(observations.len());
    visual_evidence.truncate(remaining);
    SearchResult {
        query: query.clone(),
        observations,
        visual_evidence,
    }
}

fn matches_website(filter: &Option<String>, values: &[&str]) -> bool {
    if !has_filter(filter) {
        return true;
    }
    let needle = normalized(filter.as_deref().unwrap_or(""));
    values
        .iter()
        .any(|value| value.to_lowercase().contains(&needle))
}

pub(super) fn observation_matches_delete(observation: &Observation, filter: &DeleteFilter) -> bool {
    matches_time(observation.observed_at, filter.from, filter.to)
        && filter
            .device_id
            .as_deref()
            .map_or(true, |id| id == observation.device_id)
        && matches_exact_filter(&filter.app, observation.app.as_deref())
        && matches_website(
            &filter.website,
            &[
                observation.object_id.as_str(),
                observation.uri.as_deref().unwrap_or(""),
            ],
        )
}

pub(super) fn evidence_matches_delete(
    data: &MemoryData,
    evidence: &VisualEvidence,
    filter: &DeleteFilter,
) -> bool {
    if !matches_time(evidence.captured_at, filter.from, filter.to)
        || filter
            .device_id
            .as_deref()
            .is_some_and(|id| id != evidence.device_id)
    {
        return false;
    }
    if !has_filter(&filter.app) && !has_filter(&filter.website) {
        return true;
    }
    data.observations.iter().any(|observation| {
        evidence.related_observation_ids.contains(&observation.id)
            && matches_exact_filter(&filter.app, observation.app.as_deref())
            && matches_website(
                &filter.website,
                &[
                    observation.object_id.as_str(),
                    observation.uri.as_deref().unwrap_or(""),
                ],
            )
    })
}

fn link_to_deleted_observation(evidence: &VisualEvidence, removed_ids: &BTreeSet<String>) -> bool {
    evidence
        .related_observation_ids
        .iter()
        .any(|id| removed_ids.contains(id))
}

pub(super) fn delete_filtered(data: &mut MemoryData, filter: &DeleteFilter) -> DeleteReport {
    let removed_observation_ids: BTreeSet<String> = data
        .observations
        .iter()
        .filter(|item| observation_matches_delete(item, filter))
        .map(|item| item.id.clone())
        .collect();
    let before_observations = data.observations.len();
    data.observations
        .retain(|item| !observation_matches_delete(item, filter));

    let before_snapshots = data.snapshots.len();
    data.snapshots.retain(|snapshot| {
        let device_ok = filter
            .device_id
            .as_deref()
            .map_or(true, |id| id == snapshot.device_id);
        let windows_ok = snapshot.windows.iter().any(|window| {
            matches_exact_filter(&filter.app, Some(window.app.as_str()))
                && matches_website(
                    &filter.website,
                    &[window
                        .restore
                        .as_ref()
                        .map(|target| target.value.as_str())
                        .unwrap_or("")],
                )
        });
        let remove = matches_time(snapshot.observed_at, filter.from, filter.to)
            && device_ok
            && (!has_filter(&filter.app) && !has_filter(&filter.website) || windows_ok);
        !remove
    });

    let removed_evidence_ids: BTreeSet<String> = data
        .visual_evidence
        .iter()
        .filter(|evidence| {
            evidence_matches_delete(data, evidence, filter)
                || link_to_deleted_observation(evidence, &removed_observation_ids)
        })
        .map(|evidence| evidence.id.clone())
        .collect();
    let before_evidence = data.visual_evidence.len();
    let mut derived_items = 0;
    for evidence in &mut data.visual_evidence {
        if removed_evidence_ids.contains(&evidence.id) && evidence.ocr_text.take().is_some() {
            derived_items += 1;
        }
    }
    data.visual_evidence
        .retain(|evidence| !removed_evidence_ids.contains(&evidence.id));

    let before_gaps = data.gaps.len();
    data.gaps.retain(|gap| {
        if has_filter(&filter.app) || has_filter(&filter.website) {
            return true;
        }
        let device_ok = filter
            .device_id
            .as_deref()
            .map_or(true, |id| gap.device_id.as_deref() == Some(id));
        let time_ok = filter.from.map_or(true, |from| gap.end >= from)
            && filter.to.map_or(true, |to| gap.start <= to);
        !(device_ok && time_ok)
    });

    DeleteReport {
        observations: before_observations.saturating_sub(data.observations.len()),
        snapshots: before_snapshots.saturating_sub(data.snapshots.len()),
        visual_evidence: before_evidence.saturating_sub(data.visual_evidence.len()),
        gaps: before_gaps.saturating_sub(data.gaps.len()),
        derived_items,
        cancelled_tasks: 0,
    }
}

pub(super) fn matching_ocr_ids(data: &MemoryData, filter: &DeleteFilter) -> Vec<String> {
    let removed_observation_ids: BTreeSet<String> = data
        .observations
        .iter()
        .filter(|item| observation_matches_delete(item, filter))
        .map(|item| item.id.clone())
        .collect();
    data.visual_evidence
        .iter()
        .filter(|evidence| {
            evidence_matches_delete(data, evidence, filter)
                || link_to_deleted_observation(evidence, &removed_observation_ids)
        })
        .map(|evidence| evidence.id.clone())
        .collect()
}
