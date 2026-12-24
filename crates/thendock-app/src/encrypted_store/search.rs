use std::cmp::Ordering;

use rusqlite::Connection;
use thendock_core::{
    CoreResult, Observation, SearchHit, SearchQuery, SearchResult, SourceKind, Timestamp,
    VisualEvidence, VisualSearchHit,
};
use thendock_privacy::FieldCipher;

use super::matchutil::{
    in_time_range, match_observation, match_visual, normalize_filter_key, normalize_query,
    observation_matches_identity, observation_search_blob, validate_time_range,
};
use super::{
    get_record, scan_records, scan_search_index, search_index_covers_kind, KIND_OBSERVATION,
    KIND_VISUAL_EVIDENCE,
};

enum SearchItem {
    Observation {
        time: Timestamp,
        id: String,
        hit: Box<SearchHit>,
    },
    Visual {
        time: Timestamp,
        id: String,
        hit: Box<VisualSearchHit>,
    },
}

impl SearchItem {
    fn sort_key(&self) -> (Timestamp, &str, u8) {
        match self {
            Self::Observation { time, id, .. } => (*time, id.as_str(), 0),
            Self::Visual { time, id, .. } => (*time, id.as_str(), 1),
        }
    }
}

fn compare_items(left: &SearchItem, right: &SearchItem) -> Ordering {
    let (left_time, left_id, left_kind) = left.sort_key();
    let (right_time, right_id, right_kind) = right.sort_key();
    right_time
        .cmp(&left_time)
        .then_with(|| left_id.cmp(right_id))
        .then_with(|| left_kind.cmp(&right_kind))
}

fn push_limited(items: &mut Vec<SearchItem>, item: SearchItem, limit: Option<usize>) {
    match limit {
        Some(0) => {}
        Some(limit) if items.len() >= limit => {
            let worst = items
                .iter()
                .enumerate()
                .max_by(|(_, left), (_, right)| compare_items(left, right))
                .map(|(index, _)| index)
                .expect("non-empty bounded search results");
            if compare_items(&item, &items[worst]) == Ordering::Less {
                items[worst] = item;
            }
        }
        _ => items.push(item),
    }
}

pub(super) fn search(
    connection: &Connection,
    cipher: &FieldCipher,
    query: &SearchQuery,
) -> CoreResult<SearchResult> {
    validate_time_range(query.from, query.to)?;
    let normalized_query = query.text.as_deref().and_then(normalize_query);
    let app_key = query.app.as_deref().and_then(normalize_filter_key);
    let project_key = query.project.as_deref().and_then(normalize_filter_key);
    let mut items = Vec::new();

    if search_index_covers_kind(connection, KIND_OBSERVATION)? {
        scan_search_index(connection, cipher, KIND_OBSERVATION, |record| {
            if !in_time_range(record.timestamp, query.from, query.to)
                || query
                    .source
                    .is_some_and(|source| record.source_kind != Some(source))
                || app_key
                    .as_deref()
                    .is_some_and(|key| record.app_key.as_deref() != Some(key))
                || project_key
                    .as_deref()
                    .is_some_and(|key| record.project_key.as_deref() != Some(key))
                || normalized_query
                    .as_deref()
                    .is_some_and(|needle| !record.normalized_text.contains(needle))
            {
                return Ok(true);
            }
            let Some(observation) = get_record::<Observation>(connection, cipher, &record.id)?
            else {
                return Ok(true);
            };
            let (matched_fields, snippet) = match normalized_query.as_deref() {
                Some(needle) => {
                    let (fields, snippet) = match_observation(&observation, needle);
                    if fields.is_empty() {
                        return Ok(true);
                    }
                    (fields, snippet)
                }
                None => (Vec::new(), None),
            };
            push_limited(
                &mut items,
                SearchItem::Observation {
                    time: observation.observed_at,
                    id: observation.id.clone(),
                    hit: Box::new(SearchHit {
                        observation,
                        matched_fields,
                        snippet,
                    }),
                },
                query.limit,
            );
            Ok(true)
        })?;
    } else {
        scan_records::<Observation, _>(connection, cipher, |observation| {
            if !in_time_range(observation.observed_at, query.from, query.to)
                || query
                    .source
                    .is_some_and(|source| observation.source.kind != source)
                || app_key.as_deref().is_some_and(|key| {
                    observation
                        .app
                        .as_deref()
                        .and_then(normalize_filter_key)
                        .as_deref()
                        != Some(key)
                })
                || project_key.as_deref().is_some_and(|key| {
                    observation
                        .project
                        .as_deref()
                        .and_then(normalize_filter_key)
                        .as_deref()
                        != Some(key)
                })
            {
                return Ok(true);
            }
            let (matched_fields, snippet) = match normalized_query.as_deref() {
                Some(needle) => {
                    if !observation_search_blob(&observation).contains(needle) {
                        return Ok(true);
                    }
                    let (fields, snippet) = match_observation(&observation, needle);
                    if fields.is_empty() {
                        return Ok(true);
                    }
                    (fields, snippet)
                }
                None => (Vec::new(), None),
            };
            push_limited(
                &mut items,
                SearchItem::Observation {
                    time: observation.observed_at,
                    id: observation.id.clone(),
                    hit: Box::new(SearchHit {
                        observation,
                        matched_fields,
                        snippet,
                    }),
                },
                query.limit,
            );
            Ok(true)
        })?;
    }

    if matches!(query.source, None | Some(SourceKind::Screen)) {
        if search_index_covers_kind(connection, KIND_VISUAL_EVIDENCE)? {
            scan_search_index(connection, cipher, KIND_VISUAL_EVIDENCE, |record| {
                if !in_time_range(record.timestamp, query.from, query.to)
                    || normalized_query
                        .as_deref()
                        .is_some_and(|needle| !record.normalized_text.contains(needle))
                {
                    return Ok(true);
                }
                let Some(evidence) = get_record::<VisualEvidence>(connection, cipher, &record.id)?
                else {
                    return Ok(true);
                };
                if !evidence_matches_identity(
                    connection,
                    cipher,
                    &evidence,
                    app_key.as_deref(),
                    project_key.as_deref(),
                )? {
                    return Ok(true);
                }
                let (matched_field, snippet) = match normalized_query.as_deref() {
                    Some(needle) => match match_visual(&evidence, needle) {
                        Some(snippet) => ("ocr_text".to_owned(), Some(snippet)),
                        None => return Ok(true),
                    },
                    None => ("captured_at".to_owned(), None),
                };
                push_limited(
                    &mut items,
                    SearchItem::Visual {
                        time: evidence.captured_at,
                        id: evidence.id.clone(),
                        hit: Box::new(VisualSearchHit {
                            evidence,
                            matched_field,
                            snippet,
                        }),
                    },
                    query.limit,
                );
                Ok(true)
            })?;
        } else {
            scan_records::<VisualEvidence, _>(connection, cipher, |evidence| {
                if !in_time_range(evidence.captured_at, query.from, query.to) {
                    return Ok(true);
                }
                if !evidence_matches_identity(
                    connection,
                    cipher,
                    &evidence,
                    app_key.as_deref(),
                    project_key.as_deref(),
                )? {
                    return Ok(true);
                }
                let (matched_field, snippet) = match normalized_query.as_deref() {
                    Some(needle) => match match_visual(&evidence, needle) {
                        Some(snippet) => ("ocr_text".to_owned(), Some(snippet)),
                        None => return Ok(true),
                    },
                    None => ("captured_at".to_owned(), None),
                };
                push_limited(
                    &mut items,
                    SearchItem::Visual {
                        time: evidence.captured_at,
                        id: evidence.id.clone(),
                        hit: Box::new(VisualSearchHit {
                            evidence,
                            matched_field,
                            snippet,
                        }),
                    },
                    query.limit,
                );
                Ok(true)
            })?;
        }
    }

    items.sort_by(compare_items);
    if let Some(limit) = query.limit {
        items.truncate(limit);
    }

    let mut result = SearchResult {
        query: query.clone(),
        observations: Vec::new(),
        visual_evidence: Vec::new(),
    };
    for item in items {
        match item {
            SearchItem::Observation { hit, .. } => result.observations.push(*hit),
            SearchItem::Visual { hit, .. } => result.visual_evidence.push(*hit),
        }
    }
    Ok(result)
}

fn evidence_matches_identity(
    connection: &Connection,
    cipher: &FieldCipher,
    evidence: &VisualEvidence,
    app_key: Option<&str>,
    project_key: Option<&str>,
) -> CoreResult<bool> {
    if app_key.is_none() && project_key.is_none() {
        return Ok(true);
    }
    for observation_id in &evidence.related_observation_ids {
        let Some(observation) = get_record::<Observation>(connection, cipher, observation_id)?
        else {
            continue;
        };
        if observation_matches_identity(&observation, app_key, project_key) {
            return Ok(true);
        }
    }
    Ok(false)
}
