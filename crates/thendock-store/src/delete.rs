use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use thendock_core::{
    CoreResult, DeleteFilter, DeleteReport, Observation, VisualEvidence, WorkspaceSnapshot,
};

use crate::util::{
    db_error, normalize_filter_key, normalize_text, parse_json, push_time_ge, push_time_le,
    validate_time_range,
};

pub(crate) fn delete(
    connection: &mut Connection,
    filter: &DeleteFilter,
) -> CoreResult<DeleteReport> {
    validate_time_range(filter.from, filter.to)?;
    let app_key = filter.app.as_deref().and_then(normalize_filter_key);
    let website_key = filter.website.as_deref().and_then(normalize_filter_key);
    let transaction = connection.transaction().map_err(db_error)?;
    let mut report = DeleteReport::default();
    let observation_ids = select_delete_observations(
        &transaction,
        filter,
        app_key.as_deref(),
        website_key.as_deref(),
    )?;
    let snapshot_ids = select_delete_snapshots(
        &transaction,
        filter,
        app_key.as_deref(),
        website_key.as_deref(),
    )?;
    let visual_ids = select_delete_visuals(
        &transaction,
        filter,
        app_key.as_deref(),
        website_key.as_deref(),
    )?;
    let gap_ids = if app_key.is_none() && website_key.is_none() {
        select_delete_gaps(&transaction, filter)?
    } else {
        Vec::new()
    };

    for id in observation_ids {
        report.derived_items += transaction
            .execute(
                "DELETE FROM observation_search_index WHERE observation_id = ?1",
                params![id],
            )
            .map_err(db_error)?;
        report.observations += transaction
            .execute("DELETE FROM observations WHERE id = ?1", params![id])
            .map_err(db_error)?;
    }
    for id in snapshot_ids {
        report.snapshots += transaction
            .execute("DELETE FROM workspace_snapshots WHERE id = ?1", params![id])
            .map_err(db_error)?;
    }
    for id in visual_ids {
        report.derived_items += transaction
            .execute(
                "DELETE FROM visual_search_index WHERE visual_evidence_id = ?1",
                params![id],
            )
            .map_err(db_error)?;
        report.visual_evidence += transaction
            .execute("DELETE FROM visual_evidence WHERE id = ?1", params![id])
            .map_err(db_error)?;
    }
    for id in gap_ids {
        report.gaps += transaction
            .execute("DELETE FROM gaps WHERE id = ?1", params![id])
            .map_err(db_error)?;
    }
    transaction.commit().map_err(db_error)?;
    Ok(report)
}

fn select_delete_observations(
    connection: &Connection,
    filter: &DeleteFilter,
    app_key: Option<&str>,
    website_key: Option<&str>,
) -> CoreResult<Vec<String>> {
    let (sql, parameters) = filtered_record_query(
        "observations",
        "observed",
        filter.from,
        filter.to,
        filter.device_id.as_deref(),
    );
    let mut statement = connection.prepare(&sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(parameters.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(db_error)?;
    let mut ids = Vec::new();
    for row in rows {
        let (id, data_json) = row.map_err(db_error)?;
        let observation: Observation = parse_json(&data_json)?;
        if observation_matches_delete(&observation, app_key, website_key) {
            ids.push(id);
        }
    }
    Ok(ids)
}

fn select_delete_snapshots(
    connection: &Connection,
    filter: &DeleteFilter,
    app_key: Option<&str>,
    website_key: Option<&str>,
) -> CoreResult<Vec<String>> {
    let (sql, parameters) = filtered_record_query(
        "workspace_snapshots",
        "observed",
        filter.from,
        filter.to,
        filter.device_id.as_deref(),
    );
    let mut statement = connection.prepare(&sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(parameters.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(db_error)?;
    let mut ids = Vec::new();
    for row in rows {
        let (id, data_json) = row.map_err(db_error)?;
        let snapshot: WorkspaceSnapshot = parse_json(&data_json)?;
        if snapshot_matches_delete(&snapshot, app_key, website_key) {
            ids.push(id);
        }
    }
    Ok(ids)
}

fn select_delete_visuals(
    connection: &Connection,
    filter: &DeleteFilter,
    app_key: Option<&str>,
    website_key: Option<&str>,
) -> CoreResult<Vec<String>> {
    let (sql, parameters) = filtered_record_query(
        "visual_evidence",
        "captured",
        filter.from,
        filter.to,
        filter.device_id.as_deref(),
    );
    let mut statement = connection.prepare(&sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(parameters.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(db_error)?;
    let mut ids = Vec::new();
    for row in rows {
        let (id, data_json) = row.map_err(db_error)?;
        let evidence: VisualEvidence = parse_json(&data_json)?;
        if evidence_matches_delete(connection, &evidence, app_key, website_key)? {
            ids.push(id);
        }
    }
    Ok(ids)
}

fn select_delete_gaps(connection: &Connection, filter: &DeleteFilter) -> CoreResult<Vec<String>> {
    let mut conditions = vec!["1 = 1".to_owned()];
    let mut parameters = Vec::new();
    if let Some(from) = filter.from {
        push_time_ge(&mut conditions, &mut parameters, "end", from);
    }
    if let Some(to) = filter.to {
        push_time_le(&mut conditions, &mut parameters, "start", to);
    }
    if let Some(device_id) = filter
        .device_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        conditions.push("device_id = ?".to_owned());
        parameters.push(SqlValue::Text(device_id.to_owned()));
    }
    let sql = format!(
        "SELECT id FROM gaps WHERE {} ORDER BY start_sec ASC, start_nsec ASC, id ASC",
        conditions.join(" AND ")
    );
    let mut statement = connection.prepare(&sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(parameters.iter()), |row| {
            row.get::<_, String>(0)
        })
        .map_err(db_error)?;
    let mut ids = Vec::new();
    for row in rows {
        ids.push(row.map_err(db_error)?);
    }
    Ok(ids)
}

fn filtered_record_query(
    table: &str,
    time_column: &str,
    from: Option<thendock_core::Timestamp>,
    to: Option<thendock_core::Timestamp>,
    device_id: Option<&str>,
) -> (String, Vec<SqlValue>) {
    let mut conditions = vec!["1 = 1".to_owned()];
    let mut parameters = Vec::new();
    if let Some(from) = from {
        push_time_ge(&mut conditions, &mut parameters, time_column, from);
    }
    if let Some(to) = to {
        push_time_le(&mut conditions, &mut parameters, time_column, to);
    }
    if let Some(device_id) = device_id.filter(|value| !value.is_empty()) {
        conditions.push("device_id = ?".to_owned());
        parameters.push(SqlValue::Text(device_id.to_owned()));
    }
    let sql = format!(
        "SELECT id, data_json FROM {table} WHERE {} ORDER BY id ASC",
        conditions.join(" AND ")
    );
    (sql, parameters)
}

fn observation_matches_delete(
    observation: &Observation,
    app_key: Option<&str>,
    website_key: Option<&str>,
) -> bool {
    let app_matches = app_key.map_or(true, |key| {
        observation
            .app
            .as_deref()
            .and_then(normalize_filter_key)
            .as_deref()
            == Some(key)
    });
    let website_matches =
        website_key.map_or(true, |key| observation_contains_website(observation, key));
    app_matches && website_matches
}

fn observation_contains_website(observation: &Observation, website_key: &str) -> bool {
    observation
        .uri
        .as_deref()
        .is_some_and(|value| normalize_text(value).contains(website_key))
        || observation
            .restore
            .as_ref()
            .is_some_and(|restore| normalize_text(&restore.value).contains(website_key))
}

fn snapshot_matches_delete(
    snapshot: &WorkspaceSnapshot,
    app_key: Option<&str>,
    website_key: Option<&str>,
) -> bool {
    let app_matches = app_key.map_or(true, |key| {
        snapshot
            .windows
            .iter()
            .any(|window| normalize_filter_key(&window.app).as_deref() == Some(key))
    });
    let website_matches = website_key.map_or(true, |key| {
        snapshot.windows.iter().any(|window| {
            window
                .restore
                .as_ref()
                .is_some_and(|restore| normalize_text(&restore.value).contains(key))
        })
    });
    app_matches && website_matches
}

fn evidence_matches_delete(
    connection: &Connection,
    evidence: &VisualEvidence,
    app_key: Option<&str>,
    website_key: Option<&str>,
) -> CoreResult<bool> {
    if app_key.is_none() && website_key.is_none() {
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
        if observation_matches_delete(&observation, app_key, website_key) {
            return Ok(true);
        }
    }
    Ok(false)
}
