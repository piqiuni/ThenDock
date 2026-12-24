use std::collections::BTreeSet;

use rusqlite::{Connection, TransactionBehavior};
use thendock_capture::thumbnail_blob_id;
use thendock_core::{
    BlobStore, CoreResult, DeleteFilter, DeleteReport, Gap, Observation, VisualEvidence,
    WorkspaceSnapshot,
};
use thendock_privacy::FieldCipher;

use super::matchutil::{
    device_matches, in_time_range, intervals_overlap, normalize_filter_key,
    observation_matches_delete, snapshot_matches_delete, validate_time_range,
};
use super::{
    db_error, delete_ocr_index_record, delete_record, delete_search_index_record, get_record,
    ocr_index_is_eligible, scan_records, KIND_OBSERVATION, KIND_VISUAL_EVIDENCE,
};

pub(super) fn delete(
    connection: &mut Connection,
    cipher: &FieldCipher,
    filter: &DeleteFilter,
    blobs: Option<&dyn BlobStore>,
) -> CoreResult<DeleteReport> {
    validate_time_range(filter.from, filter.to)?;
    let app_key = filter.app.as_deref().and_then(normalize_filter_key);
    let website_key = filter.website.as_deref().and_then(normalize_filter_key);
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let observation_ids = select_observations(
        &transaction,
        cipher,
        filter,
        app_key.as_deref(),
        website_key.as_deref(),
    )?;
    let snapshot_ids = select_snapshots(
        &transaction,
        cipher,
        filter,
        app_key.as_deref(),
        website_key.as_deref(),
    )?;
    let visuals = select_visuals(
        &transaction,
        cipher,
        filter,
        app_key.as_deref(),
        website_key.as_deref(),
    )?;
    let gap_ids = if app_key.is_none() && website_key.is_none() {
        select_gaps(&transaction, cipher, filter)?
    } else {
        Vec::new()
    };

    let mut report = DeleteReport::default();
    for id in observation_ids {
        let deleted = delete_record::<Observation>(&transaction, cipher, &id)?;
        if deleted > 0 {
            delete_search_index_record(&transaction, cipher, KIND_OBSERVATION, &id)?;
        }
        report.observations += deleted;
        report.derived_items += deleted;
    }
    for id in snapshot_ids {
        report.snapshots += delete_record::<WorkspaceSnapshot>(&transaction, cipher, &id)?;
    }
    let mut removed_blobs = BTreeSet::new();
    for (id, blob_id, has_derived_ocr, _eligible) in visuals {
        let deleted = delete_record::<VisualEvidence>(&transaction, cipher, &id)?;
        if deleted > 0 {
            delete_ocr_index_record(&transaction, cipher, &id)?;
            delete_search_index_record(&transaction, cipher, KIND_VISUAL_EVIDENCE, &id)?;
        }
        report.visual_evidence += deleted;
        if deleted > 0 {
            if has_derived_ocr {
                report.derived_items += 1;
            }
            removed_blobs.insert(blob_id);
        }
    }
    for id in gap_ids {
        report.gaps += delete_record::<Gap>(&transaction, cipher, &id)?;
    }
    transaction.commit().map_err(db_error)?;
    cleanup_removed_blobs(connection, cipher, blobs, removed_blobs)?;
    Ok(report)
}

fn select_observations(
    connection: &Connection,
    cipher: &FieldCipher,
    filter: &DeleteFilter,
    app_key: Option<&str>,
    website_key: Option<&str>,
) -> CoreResult<Vec<String>> {
    let mut ids = Vec::new();
    scan_records::<Observation, _>(connection, cipher, |observation| {
        if in_time_range(observation.observed_at, filter.from, filter.to)
            && device_matches(&observation.device_id, filter.device_id.as_deref())
            && observation_matches_delete(&observation, app_key, website_key)
        {
            ids.push(observation.id);
        }
        Ok(true)
    })?;
    Ok(ids)
}

fn select_snapshots(
    connection: &Connection,
    cipher: &FieldCipher,
    filter: &DeleteFilter,
    app_key: Option<&str>,
    website_key: Option<&str>,
) -> CoreResult<Vec<String>> {
    let mut ids = Vec::new();
    scan_records::<WorkspaceSnapshot, _>(connection, cipher, |snapshot| {
        if in_time_range(snapshot.observed_at, filter.from, filter.to)
            && device_matches(&snapshot.device_id, filter.device_id.as_deref())
            && snapshot_matches_delete(&snapshot, app_key, website_key)
        {
            ids.push(snapshot.id);
        }
        Ok(true)
    })?;
    Ok(ids)
}

fn select_visuals(
    connection: &Connection,
    cipher: &FieldCipher,
    filter: &DeleteFilter,
    app_key: Option<&str>,
    website_key: Option<&str>,
) -> CoreResult<Vec<(String, String, bool, bool)>> {
    let mut selected = Vec::new();
    scan_records::<VisualEvidence, _>(connection, cipher, |evidence| {
        if !in_time_range(evidence.captured_at, filter.from, filter.to)
            || !device_matches(&evidence.device_id, filter.device_id.as_deref())
        {
            return Ok(true);
        }
        if evidence_matches_delete(connection, cipher, &evidence, app_key, website_key)? {
            let has_derived_ocr = evidence
                .ocr_text
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty());
            let eligible = ocr_index_is_eligible(connection, cipher, &evidence.id)?;
            selected.push((evidence.id, evidence.blob_id, has_derived_ocr, eligible));
        }
        Ok(true)
    })?;
    Ok(selected)
}

pub(super) fn matching_eligible_ocr_ids(
    connection: &Connection,
    cipher: &FieldCipher,
    filter: &DeleteFilter,
) -> CoreResult<Vec<String>> {
    validate_time_range(filter.from, filter.to)?;
    let app_key = filter.app.as_deref().and_then(normalize_filter_key);
    let website_key = filter.website.as_deref().and_then(normalize_filter_key);
    Ok(select_visuals(
        connection,
        cipher,
        filter,
        app_key.as_deref(),
        website_key.as_deref(),
    )?
    .into_iter()
    .filter_map(|(id, _blob_id, _is_derived, eligible)| eligible.then_some(id))
    .collect())
}

fn evidence_matches_delete(
    connection: &Connection,
    cipher: &FieldCipher,
    evidence: &VisualEvidence,
    app_key: Option<&str>,
    website_key: Option<&str>,
) -> CoreResult<bool> {
    if app_key.is_none() && website_key.is_none() {
        return Ok(true);
    }
    for observation_id in &evidence.related_observation_ids {
        let Some(observation) = get_record::<Observation>(connection, cipher, observation_id)?
        else {
            continue;
        };
        if observation_matches_delete(&observation, app_key, website_key) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn select_gaps(
    connection: &Connection,
    cipher: &FieldCipher,
    filter: &DeleteFilter,
) -> CoreResult<Vec<String>> {
    let device_id = filter
        .device_id
        .as_deref()
        .filter(|value| !value.is_empty());
    let mut ids = Vec::new();
    scan_records::<Gap, _>(connection, cipher, |gap| {
        let device_matches = device_id.map_or(true, |device_id| {
            gap.device_id.as_deref() == Some(device_id)
        });
        if device_matches && intervals_overlap(gap.start, gap.end, filter.from, filter.to) {
            ids.push(gap.id);
        }
        Ok(true)
    })?;
    Ok(ids)
}

pub(super) fn cleanup_removed_blobs(
    connection: &Connection,
    cipher: &FieldCipher,
    blobs: Option<&dyn BlobStore>,
    removed_blob_ids: BTreeSet<String>,
) -> CoreResult<()> {
    let Some(blobs) = blobs else {
        return Ok(());
    };
    if removed_blob_ids.is_empty() {
        return Ok(());
    }
    let mut candidates = BTreeSet::new();
    for blob_id in removed_blob_ids {
        candidates.insert(thumbnail_blob_id(&blob_id));
        candidates.insert(blob_id);
    }
    scan_records::<VisualEvidence, _>(connection, cipher, |evidence| {
        candidates.remove(&evidence.blob_id);
        candidates.remove(&thumbnail_blob_id(&evidence.blob_id));
        Ok(!candidates.is_empty())
    })?;
    for id in candidates {
        blobs.delete(&id)?;
    }
    Ok(())
}
