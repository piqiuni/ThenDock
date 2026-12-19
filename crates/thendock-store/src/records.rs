use rusqlite::{params, Connection};
use thendock_core::{CoreError, CoreResult, Gap, Observation, VisualEvidence, WorkspaceSnapshot};

use crate::search::{observation_search_blob, visual_search_blob};
use crate::util::{db_error, normalize_filter_key, serialize_json, timestamp_parts};

fn require_identifier(label: &str, value: &str) -> CoreResult<()> {
    if value.trim().is_empty() {
        Err(CoreError::InvalidInput(format!(
            "{label} must not be empty"
        )))
    } else {
        Ok(())
    }
}

pub(crate) fn validate_observation(observation: &Observation) -> CoreResult<()> {
    require_identifier("observation id", &observation.id)?;
    require_identifier("observation device_id", &observation.device_id)?;
    require_identifier("observation source.adapter", &observation.source.adapter)?;
    require_identifier("observation object_id", &observation.object_id)
}

pub(crate) fn validate_snapshot(snapshot: &WorkspaceSnapshot) -> CoreResult<()> {
    require_identifier("snapshot id", &snapshot.id)?;
    require_identifier("snapshot device_id", &snapshot.device_id)
}

pub(crate) fn validate_visual(evidence: &VisualEvidence) -> CoreResult<()> {
    require_identifier("visual evidence id", &evidence.id)?;
    require_identifier("visual evidence device_id", &evidence.device_id)?;
    require_identifier("visual evidence display_id", &evidence.display_id)?;
    require_identifier("visual evidence blob_id", &evidence.blob_id)
}

pub(crate) fn validate_gap(gap: &Gap) -> CoreResult<()> {
    require_identifier("gap id", &gap.id)?;
    if gap.start > gap.end {
        return Err(CoreError::InvalidInput(format!(
            "gap {} starts after it ends",
            gap.id
        )));
    }
    Ok(())
}

pub(crate) fn insert_observation_in(
    connection: &Connection,
    observation: &Observation,
) -> CoreResult<bool> {
    let (observed_sec, observed_nsec) = timestamp_parts(observation.observed_at);
    let app_key = observation.app.as_deref().and_then(normalize_filter_key);
    let project_key = observation
        .project
        .as_deref()
        .and_then(normalize_filter_key);
    let data_json = serialize_json(observation)?;
    let inserted = connection
        .execute(
            "INSERT INTO observations (
                id, device_id, source_kind, source_adapter, observed_sec, observed_nsec,
                app_key, project_key, data_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO NOTHING",
            params![
                observation.id,
                observation.device_id,
                observation.source.kind.to_string(),
                observation.source.adapter,
                observed_sec,
                observed_nsec,
                app_key,
                project_key,
                data_json,
            ],
        )
        .map_err(db_error)?;
    if inserted == 0 {
        return Ok(false);
    }
    connection
        .execute(
            "INSERT INTO observation_search_index (observation_id, normalized_text)
             VALUES (?1, ?2)",
            params![observation.id, observation_search_blob(observation)],
        )
        .map_err(db_error)?;
    Ok(true)
}

pub(crate) fn insert_snapshot_in(
    connection: &Connection,
    snapshot: &WorkspaceSnapshot,
) -> CoreResult<bool> {
    let (observed_sec, observed_nsec) = timestamp_parts(snapshot.observed_at);
    let data_json = serialize_json(snapshot)?;
    let inserted = connection
        .execute(
            "INSERT INTO workspace_snapshots (
                id, device_id, observed_sec, observed_nsec, data_json
             ) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO NOTHING",
            params![
                snapshot.id,
                snapshot.device_id,
                observed_sec,
                observed_nsec,
                data_json
            ],
        )
        .map_err(db_error)?;
    Ok(inserted > 0)
}

pub(crate) fn insert_visual_in(
    connection: &Connection,
    evidence: &VisualEvidence,
) -> CoreResult<bool> {
    let (captured_sec, captured_nsec) = timestamp_parts(evidence.captured_at);
    let data_json = serialize_json(evidence)?;
    let inserted = connection
        .execute(
            "INSERT INTO visual_evidence (
                id, device_id, display_id, captured_sec, captured_nsec, data_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO NOTHING",
            params![
                evidence.id,
                evidence.device_id,
                evidence.display_id,
                captured_sec,
                captured_nsec,
                data_json,
            ],
        )
        .map_err(db_error)?;
    if inserted == 0 {
        return Ok(false);
    }
    if let Some(search_blob) = visual_search_blob(evidence) {
        connection
            .execute(
                "INSERT INTO visual_search_index (visual_evidence_id, normalized_ocr)
                 VALUES (?1, ?2)",
                params![evidence.id, search_blob],
            )
            .map_err(db_error)?;
    }
    Ok(true)
}

pub(crate) fn insert_gap_in(connection: &Connection, gap: &Gap) -> CoreResult<bool> {
    let (start_sec, start_nsec) = timestamp_parts(gap.start);
    let (end_sec, end_nsec) = timestamp_parts(gap.end);
    let data_json = serialize_json(gap)?;
    let inserted = connection
        .execute(
            "INSERT INTO gaps (
                id, device_id, start_sec, start_nsec, end_sec, end_nsec, data_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO NOTHING",
            params![
                gap.id,
                gap.device_id,
                start_sec,
                start_nsec,
                end_sec,
                end_nsec,
                data_json,
            ],
        )
        .map_err(db_error)?;
    Ok(inserted > 0)
}
