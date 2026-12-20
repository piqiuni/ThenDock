use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use thendock_core::{
    CoreResult, Observation, SearchHit, SearchQuery, SearchResult, SourceKind, VisualEvidence,
    VisualSearchHit,
};

use crate::textmatch::{match_observation, match_visual, normalize_query};
pub(crate) use crate::textmatch::{observation_search_blob, visual_search_blob};
use crate::util::{
    db_error, normalize_filter_key, observation_matches_identity, parse_json, push_time_ge,
    push_time_le, timestamp_parts, validate_time_range,
};

enum SearchItem {
    Observation {
        time: (i64, u32),
        id: String,
        hit: Box<SearchHit>,
    },
    Visual {
        time: (i64, u32),
        id: String,
        hit: Box<VisualSearchHit>,
    },
}

impl SearchItem {
    fn sort_key(&self) -> ((i64, u32), &str, u8) {
        match self {
            Self::Observation { time, id, .. } => (*time, id.as_str(), 0),
            Self::Visual { time, id, .. } => (*time, id.as_str(), 1),
        }
    }
}

pub(crate) fn search(connection: &Connection, query: &SearchQuery) -> CoreResult<SearchResult> {
    validate_time_range(query.from, query.to)?;
    let normalized_query = query.text.as_deref().and_then(normalize_query);
    let app_key = query.app.as_deref().and_then(normalize_filter_key);
    let project_key = query.project.as_deref().and_then(normalize_filter_key);
    let mut items = Vec::new();

    for data_json in search_observation_rows(connection, query, normalized_query.as_deref())? {
        let observation: Observation = parse_json(&data_json)?;
        let (matched_fields, snippet) = match normalized_query.as_deref() {
            Some(needle) => {
                let (fields, snippet) = match_observation(&observation, needle);
                if fields.is_empty() {
                    continue;
                }
                (fields, snippet)
            }
            None => (Vec::new(), None),
        };
        items.push(SearchItem::Observation {
            time: timestamp_parts(observation.observed_at),
            id: observation.id.clone(),
            hit: Box::new(SearchHit {
                observation,
                matched_fields,
                snippet,
            }),
        });
    }

    if matches!(query.source, None | Some(SourceKind::Screen)) {
        for data_json in search_visual_rows(connection, query, normalized_query.as_deref())? {
            let evidence: VisualEvidence = parse_json(&data_json)?;
            if !evidence_matches_identity(
                connection,
                &evidence,
                app_key.as_deref(),
                project_key.as_deref(),
            )? {
                continue;
            }
            let (matched_field, snippet) = match normalized_query.as_deref() {
                Some(needle) => match match_visual(&evidence, needle) {
                    Some(snippet) => ("ocr_text".to_owned(), Some(snippet)),
                    None => continue,
                },
                None => ("captured_at".to_owned(), None),
            };
            items.push(SearchItem::Visual {
                time: timestamp_parts(evidence.captured_at),
                id: evidence.id.clone(),
                hit: Box::new(VisualSearchHit {
                    evidence,
                    matched_field,
                    snippet,
                }),
            });
        }
    }

    items.sort_by(|left, right| {
        let (left_time, left_id, left_kind) = left.sort_key();
        let (right_time, right_id, right_kind) = right.sort_key();
        right_time
            .cmp(&left_time)
            .then_with(|| left_id.cmp(right_id))
            .then_with(|| left_kind.cmp(&right_kind))
    });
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

fn search_observation_rows(
    connection: &Connection,
    query: &SearchQuery,
    normalized_query: Option<&str>,
) -> CoreResult<Vec<String>> {
    let mut conditions = vec!["1 = 1".to_owned()];
    let mut parameters = Vec::new();
    if let Some(from) = query.from {
        push_time_ge(&mut conditions, &mut parameters, "o.observed", from);
    }
    if let Some(to) = query.to {
        push_time_le(&mut conditions, &mut parameters, "o.observed", to);
    }
    if let Some(source) = query.source {
        conditions.push("o.source_kind = ?".to_owned());
        parameters.push(SqlValue::Text(source.to_string()));
    }
    if let Some(app_key) = query.app.as_deref().and_then(normalize_filter_key) {
        conditions.push("o.app_key = ?".to_owned());
        parameters.push(SqlValue::Text(app_key));
    }
    if let Some(project_key) = query.project.as_deref().and_then(normalize_filter_key) {
        conditions.push("o.project_key = ?".to_owned());
        parameters.push(SqlValue::Text(project_key));
    }
    if let Some(normalized_query) = normalized_query {
        conditions.push("instr(COALESCE(s.normalized_text, ''), ?) > 0".to_owned());
        parameters.push(SqlValue::Text(normalized_query.to_owned()));
    }
    let sql = format!(
        "SELECT o.data_json
         FROM observations o
         LEFT JOIN observation_search_index s ON s.observation_id = o.id
         WHERE {}
         ORDER BY o.observed_sec DESC, o.observed_nsec DESC, o.id ASC",
        conditions.join(" AND ")
    );
    query_json_rows(connection, &sql, parameters)
}

fn search_visual_rows(
    connection: &Connection,
    query: &SearchQuery,
    normalized_query: Option<&str>,
) -> CoreResult<Vec<String>> {
    let mut conditions = vec!["1 = 1".to_owned()];
    let mut parameters = Vec::new();
    if let Some(from) = query.from {
        push_time_ge(&mut conditions, &mut parameters, "v.captured", from);
    }
    if let Some(to) = query.to {
        push_time_le(&mut conditions, &mut parameters, "v.captured", to);
    }
    if let Some(normalized_query) = normalized_query {
        conditions.push("instr(COALESCE(s.normalized_ocr, ''), ?) > 0".to_owned());
        parameters.push(SqlValue::Text(normalized_query.to_owned()));
    }
    let sql = format!(
        "SELECT v.data_json
         FROM visual_evidence v
         LEFT JOIN visual_search_index s ON s.visual_evidence_id = v.id
         WHERE {}
         ORDER BY v.captured_sec DESC, v.captured_nsec DESC, v.id ASC",
        conditions.join(" AND ")
    );
    query_json_rows(connection, &sql, parameters)
}

fn query_json_rows(
    connection: &Connection,
    sql: &str,
    parameters: Vec<SqlValue>,
) -> CoreResult<Vec<String>> {
    let mut statement = connection.prepare(sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(parameters.iter()), |row| {
            row.get::<_, String>(0)
        })
        .map_err(db_error)?;
    let mut output = Vec::new();
    for row in rows {
        output.push(row.map_err(db_error)?);
    }
    Ok(output)
}

fn evidence_matches_identity(
    connection: &Connection,
    evidence: &VisualEvidence,
    app_key: Option<&str>,
    project_key: Option<&str>,
) -> CoreResult<bool> {
    if app_key.is_none() && project_key.is_none() {
        return Ok(true);
    }
    for observation_id in &evidence.related_observation_ids {
        let data_json: Option<String> = connection
            .query_row(
                "SELECT data_json FROM observations WHERE id = ?1",
                params![observation_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?;
        let Some(data_json) = data_json else {
            continue;
        };
        let observation: Observation = parse_json(&data_json)?;
        if observation_matches_identity(&observation, app_key, project_key) {
            return Ok(true);
        }
    }
    Ok(false)
}
