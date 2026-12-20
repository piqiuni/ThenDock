use rusqlite::types::Value as SqlValue;
use serde::de::DeserializeOwned;
use thendock_core::{CoreError, CoreResult, Observation, Timestamp};

pub(crate) fn db_error(error: rusqlite::Error) -> CoreError {
    CoreError::Storage(error.to_string())
}

pub(crate) fn timestamp_parts(timestamp: Timestamp) -> (i64, u32) {
    (timestamp.timestamp(), timestamp.timestamp_subsec_nanos())
}

pub(crate) fn parse_json<T: DeserializeOwned>(value: &str) -> CoreResult<T> {
    serde_json::from_str(value).map_err(CoreError::from)
}

pub(crate) fn serialize_json<T: serde::Serialize>(value: &T) -> CoreResult<String> {
    serde_json::to_string(value).map_err(CoreError::from)
}

pub(crate) fn normalize_text(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

pub(crate) fn normalize_filter_key(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(normalize_text(trimmed))
    }
}

pub(crate) fn validate_time_range(
    from: Option<Timestamp>,
    to: Option<Timestamp>,
) -> CoreResult<()> {
    if from.zip(to).is_some_and(|(from, to)| from > to) {
        Err(CoreError::InvalidInput(
            "time range start must not be after its end".into(),
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn push_time_ge(
    conditions: &mut Vec<String>,
    parameters: &mut Vec<SqlValue>,
    column: &str,
    timestamp: Timestamp,
) {
    let (sec, nsec) = timestamp_parts(timestamp);
    conditions.push(format!(
        "({column}_sec > ? OR ({column}_sec = ? AND {column}_nsec >= ?))"
    ));
    parameters.push(SqlValue::Integer(sec));
    parameters.push(SqlValue::Integer(sec));
    parameters.push(SqlValue::Integer(i64::from(nsec)));
}

pub(crate) fn push_time_le(
    conditions: &mut Vec<String>,
    parameters: &mut Vec<SqlValue>,
    column: &str,
    timestamp: Timestamp,
) {
    let (sec, nsec) = timestamp_parts(timestamp);
    conditions.push(format!(
        "({column}_sec < ? OR ({column}_sec = ? AND {column}_nsec <= ?))"
    ));
    parameters.push(SqlValue::Integer(sec));
    parameters.push(SqlValue::Integer(sec));
    parameters.push(SqlValue::Integer(i64::from(nsec)));
}

pub(crate) fn observation_matches_identity(
    observation: &Observation,
    app_key: Option<&str>,
    project_key: Option<&str>,
) -> bool {
    let app_matches = app_key.map_or(true, |key| {
        observation
            .app
            .as_deref()
            .and_then(normalize_filter_key)
            .as_deref()
            == Some(key)
    });
    let project_matches = project_key.map_or(true, |key| {
        observation
            .project
            .as_deref()
            .and_then(normalize_filter_key)
            .as_deref()
            == Some(key)
    });
    app_matches && project_matches
}
