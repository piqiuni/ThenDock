use chrono::{DateTime, Duration, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params_from_iter, Connection};
use std::collections::HashSet;
use thendock_core::{
    ContextQuery, ContextResult, CoreResult, Gap, Observation, ObservationHit, SnapshotHit,
    SourceKind, Timestamp, VisualEvidence, VisualEvidenceHit, WorkspaceSnapshot,
};

use crate::util::{db_error, parse_json, push_time_ge, push_time_le};

pub(crate) fn query_context(
    connection: &Connection,
    query: &ContextQuery,
) -> CoreResult<ContextResult> {
    let mut result = ContextResult {
        query_at: query.at,
        observations: Vec::new(),
        snapshots: Vec::new(),
        visual_evidence: Vec::new(),
        gaps: Vec::new(),
        missing_sources: Vec::new(),
    };

    query_latest_observations(connection, query, &mut result.observations)?;
    if matches!(query.source, None | Some(SourceKind::Workspace)) {
        query_latest_snapshots(connection, query, &mut result.snapshots)?;
    }
    if matches!(query.source, None | Some(SourceKind::Screen)) {
        query_latest_visual_evidence(connection, query, &mut result.visual_evidence)?;
    }

    let gap_window_start = query
        .at
        .checked_sub_signed(Duration::hours(24))
        .unwrap_or(DateTime::<Utc>::MIN_UTC);
    result.gaps = query_gaps_overlapping(
        connection,
        Some(gap_window_start),
        Some(query.at),
        query.device_id.as_deref(),
        true,
    )?;
    result.missing_sources = missing_sources(query, &result);
    Ok(result)
}

fn query_latest_observations(
    connection: &Connection,
    query: &ContextQuery,
    output: &mut Vec<ObservationHit>,
) -> CoreResult<()> {
    let mut conditions = vec!["1 = 1".to_owned()];
    let mut parameters = Vec::new();
    push_time_le(&mut conditions, &mut parameters, "observed", query.at);
    if let Some(device_id) = query.device_id.as_deref().filter(|value| !value.is_empty()) {
        conditions.push("device_id = ?".to_owned());
        parameters.push(SqlValue::Text(device_id.to_owned()));
    }
    if let Some(source) = query.source {
        conditions.push("source_kind = ?".to_owned());
        parameters.push(SqlValue::Text(source.to_string()));
    }
    let sql = format!(
        "SELECT data_json FROM observations WHERE {}
         ORDER BY observed_sec DESC, observed_nsec DESC, id ASC",
        conditions.join(" AND ")
    );
    let mut statement = connection.prepare(&sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(parameters.iter()), |row| {
            row.get::<_, String>(0)
        })
        .map_err(db_error)?;
    let mut seen = HashSet::new();
    for row in rows {
        let observation: Observation = parse_json(&row.map_err(db_error)?)?;
        let key = (observation.source.kind, observation.source.adapter.clone());
        if seen.insert(key) {
            output.push(ObservationHit {
                delta_seconds: delta_seconds(query.at, observation.observed_at),
                observation,
            });
        }
    }
    Ok(())
}

fn query_latest_snapshots(
    connection: &Connection,
    query: &ContextQuery,
    output: &mut Vec<SnapshotHit>,
) -> CoreResult<()> {
    let mut conditions = vec!["1 = 1".to_owned()];
    let mut parameters = Vec::new();
    push_time_le(&mut conditions, &mut parameters, "observed", query.at);
    if let Some(device_id) = query.device_id.as_deref().filter(|value| !value.is_empty()) {
        conditions.push("device_id = ?".to_owned());
        parameters.push(SqlValue::Text(device_id.to_owned()));
    }
    let sql = format!(
        "SELECT data_json FROM workspace_snapshots WHERE {}
         ORDER BY observed_sec DESC, observed_nsec DESC, id ASC",
        conditions.join(" AND ")
    );
    let mut statement = connection.prepare(&sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(parameters.iter()), |row| {
            row.get::<_, String>(0)
        })
        .map_err(db_error)?;
    let mut seen_devices = HashSet::new();
    for row in rows {
        let snapshot: WorkspaceSnapshot = parse_json(&row.map_err(db_error)?)?;
        if seen_devices.insert(snapshot.device_id.clone()) {
            output.push(SnapshotHit {
                delta_seconds: delta_seconds(query.at, snapshot.observed_at),
                snapshot,
            });
        }
    }
    Ok(())
}

fn query_latest_visual_evidence(
    connection: &Connection,
    query: &ContextQuery,
    output: &mut Vec<VisualEvidenceHit>,
) -> CoreResult<()> {
    let mut conditions = vec!["1 = 1".to_owned()];
    let mut parameters = Vec::new();
    push_time_le(&mut conditions, &mut parameters, "captured", query.at);
    if let Some(device_id) = query.device_id.as_deref().filter(|value| !value.is_empty()) {
        conditions.push("device_id = ?".to_owned());
        parameters.push(SqlValue::Text(device_id.to_owned()));
    }
    let sql = format!(
        "SELECT data_json FROM visual_evidence WHERE {}
         ORDER BY captured_sec DESC, captured_nsec DESC, id ASC",
        conditions.join(" AND ")
    );
    let mut statement = connection.prepare(&sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(parameters.iter()), |row| {
            row.get::<_, String>(0)
        })
        .map_err(db_error)?;
    let mut seen_displays = HashSet::new();
    for row in rows {
        let evidence: VisualEvidence = parse_json(&row.map_err(db_error)?)?;
        if seen_displays.insert((evidence.device_id.clone(), evidence.display_id.clone())) {
            output.push(VisualEvidenceHit {
                delta_seconds: delta_seconds(query.at, evidence.captured_at),
                evidence,
            });
        }
    }
    Ok(())
}

fn delta_seconds(query_at: Timestamp, observed_at: Timestamp) -> i64 {
    (query_at - observed_at).num_seconds().max(0)
}

fn missing_sources(query: &ContextQuery, result: &ContextResult) -> Vec<SourceKind> {
    match query.source {
        None => {
            let mut missing = Vec::new();
            if result.snapshots.is_empty() {
                missing.push(SourceKind::Workspace);
            }
            if result.visual_evidence.is_empty() {
                missing.push(SourceKind::Screen);
            }
            missing
        }
        Some(source) => {
            let present = if source == SourceKind::Workspace {
                !result.snapshots.is_empty() || !result.observations.is_empty()
            } else if source == SourceKind::Screen {
                !result.visual_evidence.is_empty() || !result.observations.is_empty()
            } else {
                !result.observations.is_empty()
            };
            if present {
                Vec::new()
            } else {
                vec![source]
            }
        }
    }
}

pub(crate) fn query_gaps_overlapping(
    connection: &Connection,
    from: Option<Timestamp>,
    to: Option<Timestamp>,
    device_id: Option<&str>,
    include_global_gaps: bool,
) -> CoreResult<Vec<Gap>> {
    let mut conditions = vec!["1 = 1".to_owned()];
    let mut parameters = Vec::new();
    if let Some(from) = from {
        push_time_ge(&mut conditions, &mut parameters, "end", from);
    }
    if let Some(to) = to {
        push_time_le(&mut conditions, &mut parameters, "start", to);
    }
    if let Some(device_id) = device_id.filter(|value| !value.is_empty()) {
        if include_global_gaps {
            conditions.push("(device_id IS NULL OR device_id = ?)".to_owned());
        } else {
            conditions.push("device_id = ?".to_owned());
        }
        parameters.push(SqlValue::Text(device_id.to_owned()));
    }
    let sql = format!(
        "SELECT data_json FROM gaps WHERE {}
         ORDER BY start_sec ASC, start_nsec ASC, id ASC",
        conditions.join(" AND ")
    );
    let mut statement = connection.prepare(&sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(parameters.iter()), |row| {
            row.get::<_, String>(0)
        })
        .map_err(db_error)?;
    let mut gaps = Vec::new();
    for row in rows {
        gaps.push(parse_json(&row.map_err(db_error)?)?);
    }
    Ok(gaps)
}
