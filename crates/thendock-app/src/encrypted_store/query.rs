use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;
use thendock_core::{
    ContextQuery, ContextResult, CoreResult, Gap, Observation, ObservationHit, SnapshotHit,
    SourceKind, TimeRange, VisualEvidence, VisualEvidenceHit, WorkspaceSnapshot,
};
use thendock_privacy::FieldCipher;

use super::matchutil::{intervals_overlap, validate_time_range};
use super::scan_records;

pub(super) fn query_context(
    connection: &Connection,
    cipher: &FieldCipher,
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
    query_latest_observations(connection, cipher, query, &mut result.observations)?;
    if matches!(query.source, None | Some(SourceKind::Workspace)) {
        query_latest_snapshots(connection, cipher, query, &mut result.snapshots)?;
    }
    if matches!(query.source, None | Some(SourceKind::Screen)) {
        query_latest_visual_evidence(connection, cipher, query, &mut result.visual_evidence)?;
    }
    let gap_window_start = query
        .at
        .checked_sub_signed(Duration::hours(24))
        .unwrap_or(DateTime::<Utc>::MIN_UTC);
    result.gaps = query_gaps(
        connection,
        cipher,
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
    cipher: &FieldCipher,
    query: &ContextQuery,
    output: &mut Vec<ObservationHit>,
) -> CoreResult<()> {
    let device = query.device_id.as_deref().filter(|value| !value.is_empty());
    let mut latest: HashMap<(SourceKind, String), Observation> = HashMap::new();
    scan_records::<Observation, _>(connection, cipher, |observation| {
        if observation.observed_at > query.at
            || device.is_some_and(|device| observation.device_id != device)
            || query
                .source
                .is_some_and(|source| observation.source.kind != source)
        {
            return Ok(true);
        }
        let key = (observation.source.kind, observation.source.adapter.clone());
        let replace = latest.get(&key).map_or(true, |current| {
            observation.observed_at > current.observed_at
                || (observation.observed_at == current.observed_at && observation.id < current.id)
        });
        if replace {
            latest.insert(key, observation);
        }
        Ok(true)
    })?;
    let mut observations = latest.into_values().collect::<Vec<_>>();
    observations.sort_by(|left, right| {
        right
            .observed_at
            .cmp(&left.observed_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    output.extend(observations.into_iter().map(|observation| ObservationHit {
        delta_seconds: delta_seconds(query.at, observation.observed_at),
        observation,
    }));
    Ok(())
}

fn query_latest_snapshots(
    connection: &Connection,
    cipher: &FieldCipher,
    query: &ContextQuery,
    output: &mut Vec<SnapshotHit>,
) -> CoreResult<()> {
    let device = query.device_id.as_deref().filter(|value| !value.is_empty());
    let mut latest: HashMap<String, WorkspaceSnapshot> = HashMap::new();
    scan_records::<WorkspaceSnapshot, _>(connection, cipher, |snapshot| {
        if snapshot.observed_at > query.at
            || device.is_some_and(|device| snapshot.device_id != device)
        {
            return Ok(true);
        }
        let replace = latest.get(&snapshot.device_id).map_or(true, |current| {
            snapshot.observed_at > current.observed_at
                || (snapshot.observed_at == current.observed_at && snapshot.id < current.id)
        });
        if replace {
            latest.insert(snapshot.device_id.clone(), snapshot);
        }
        Ok(true)
    })?;
    let mut snapshots = latest.into_values().collect::<Vec<_>>();
    snapshots.sort_by(|left, right| {
        right
            .observed_at
            .cmp(&left.observed_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    output.extend(snapshots.into_iter().map(|snapshot| SnapshotHit {
        delta_seconds: delta_seconds(query.at, snapshot.observed_at),
        snapshot,
    }));
    Ok(())
}

fn query_latest_visual_evidence(
    connection: &Connection,
    cipher: &FieldCipher,
    query: &ContextQuery,
    output: &mut Vec<VisualEvidenceHit>,
) -> CoreResult<()> {
    let device = query.device_id.as_deref().filter(|value| !value.is_empty());
    let mut latest: HashMap<(String, String), VisualEvidence> = HashMap::new();
    scan_records::<VisualEvidence, _>(connection, cipher, |evidence| {
        if evidence.captured_at > query.at
            || device.is_some_and(|device| evidence.device_id != device)
        {
            return Ok(true);
        }
        let key = (evidence.device_id.clone(), evidence.display_id.clone());
        let replace = latest.get(&key).map_or(true, |current| {
            evidence.captured_at > current.captured_at
                || (evidence.captured_at == current.captured_at && evidence.id < current.id)
        });
        if replace {
            latest.insert(key, evidence);
        }
        Ok(true)
    })?;
    let mut evidence = latest.into_values().collect::<Vec<_>>();
    evidence.sort_by(|left, right| {
        right
            .captured_at
            .cmp(&left.captured_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    output.extend(evidence.into_iter().map(|evidence| VisualEvidenceHit {
        delta_seconds: delta_seconds(query.at, evidence.captured_at),
        evidence,
    }));
    Ok(())
}

fn query_gaps(
    connection: &Connection,
    cipher: &FieldCipher,
    from: Option<thendock_core::Timestamp>,
    to: Option<thendock_core::Timestamp>,
    device_id: Option<&str>,
    include_global_gaps: bool,
) -> CoreResult<Vec<Gap>> {
    let device_id = device_id.filter(|value| !value.is_empty());
    let mut gaps = Vec::new();
    scan_records::<Gap, _>(connection, cipher, |gap| {
        let device_matches = device_id.map_or(true, |device_id| {
            if include_global_gaps {
                gap.device_id.is_none() || gap.device_id.as_deref() == Some(device_id)
            } else {
                gap.device_id.as_deref() == Some(device_id)
            }
        });
        if device_matches && intervals_overlap(gap.start, gap.end, from, to) {
            gaps.push(gap);
        }
        Ok(true)
    })?;
    gaps.sort_by(|left, right| {
        left.start
            .cmp(&right.start)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(gaps)
}

pub(super) fn list_gaps(
    connection: &Connection,
    cipher: &FieldCipher,
    range: &TimeRange,
) -> CoreResult<Vec<Gap>> {
    validate_time_range(Some(range.from), Some(range.to))?;
    query_gaps(
        connection,
        cipher,
        Some(range.from),
        Some(range.to),
        None,
        false,
    )
}

fn delta_seconds(query_at: thendock_core::Timestamp, observed_at: thendock_core::Timestamp) -> i64 {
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
