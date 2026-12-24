//! Activity duration summary aggregation and protected HTTP endpoint.

use std::collections::BTreeMap;

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thendock_core::{
    CoreError, CoreResult, Gap, GapReason, Observation, SearchQuery, SourceKind, TimeRange,
    Timestamp,
};

use crate::{server::AppState, UiService};

const MAX_SUMMARY_WINDOW_DAYS: i64 = 366;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ActivitySummaryRequest {
    #[serde(default)]
    pub date: Option<NaiveDate>,
    #[serde(default)]
    pub from: Option<Timestamp>,
    #[serde(default)]
    pub to: Option<Timestamp>,
    #[serde(default)]
    pub timezone_offset_minutes: i32,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivityDurationBucket {
    pub name: String,
    pub duration_ms: i64,
    pub segments: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivityDaySummary {
    pub day: String,
    pub active_ms: i64,
    pub gap_ms: i64,
    pub segments: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivityGapSummary {
    pub reason: GapReason,
    pub duration_ms: i64,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivitySummaryResult {
    pub from: Timestamp,
    pub to: Timestamp,
    pub timezone_offset_minutes: i32,
    pub window_ms: i64,
    pub active_ms: i64,
    pub total_gap_ms: i64,
    pub unobserved_ms: i64,
    pub segment_count: usize,
    pub gap_count: usize,
    pub by_app: Vec<ActivityDurationBucket>,
    pub by_project: Vec<ActivityDurationBucket>,
    pub by_day: Vec<ActivityDaySummary>,
    pub gaps_by_reason: Vec<ActivityGapSummary>,
}

pub(crate) fn router() -> Router<AppState> {
    Router::new().route("/api/activity/summary", get(activity_summary))
}

struct SummaryApiError(CoreError);

impl From<CoreError> for SummaryApiError {
    fn from(error: CoreError) -> Self {
        Self(error)
    }
}

impl IntoResponse for SummaryApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            CoreError::PermissionDenied(_) => (StatusCode::FORBIDDEN, "permission_denied"),
            CoreError::InvalidInput(_) => (StatusCode::BAD_REQUEST, "invalid_input"),
            CoreError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            CoreError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            CoreError::Storage(_) | CoreError::Io(_) | CoreError::Serialization(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
        };
        (
            status,
            Json(json!({"error": {"code": code, "message": self.0.to_string()}})),
        )
            .into_response()
    }
}

async fn activity_summary(
    State(state): State<AppState>,
    Query(request): Query<ActivitySummaryRequest>,
) -> Result<Json<ActivitySummaryResult>, SummaryApiError> {
    Ok(Json(state.service.activity_summary_for_current(&request)?))
}

impl UiService {
    pub fn activity_summary_for_current(
        &self,
        request: &ActivitySummaryRequest,
    ) -> CoreResult<ActivitySummaryResult> {
        let now = self.now();
        let (from, to, offset) = resolve_summary_range(request, now)?;
        let app = non_empty_trimmed(request.app.as_deref());
        let project = non_empty_trimmed(request.project.as_deref());
        let device_id = non_empty_trimmed(request.device_id.as_deref());

        let found = self.search_for_current(&SearchQuery {
            source: Some(SourceKind::Activity),
            from: Some(from),
            to: Some(to),
            app,
            project,
            limit: None,
            ..SearchQuery::default()
        })?;
        let observations: Vec<Observation> = found
            .observations
            .into_iter()
            .map(|hit| hit.observation)
            .filter(|obs| obs.source.kind == SourceKind::Activity)
            .filter(|obs| {
                device_id
                    .as_deref()
                    .map_or(true, |wanted| obs.device_id == wanted)
            })
            .collect();
        let gaps: Vec<Gap> = self
            .store()
            .list_gaps(&TimeRange { from, to })?
            .into_iter()
            .filter(|gap| {
                device_id
                    .as_deref()
                    .map_or(true, |wanted| gap.device_id.as_deref() == Some(wanted))
            })
            .collect();
        Ok(summarize_activity(
            &observations,
            &gaps,
            from,
            to,
            request.timezone_offset_minutes,
            offset,
        ))
    }
}

fn non_empty_trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn resolve_summary_range(
    request: &ActivitySummaryRequest,
    now: Timestamp,
) -> CoreResult<(Timestamp, Timestamp, FixedOffset)> {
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
            "summary from must precede to".to_owned(),
        ));
    }
    if (to - from) > Duration::days(MAX_SUMMARY_WINDOW_DAYS) {
        return Err(CoreError::InvalidInput(format!(
            "summary range exceeds {MAX_SUMMARY_WINDOW_DAYS} days"
        )));
    }
    Ok((from, to, offset))
}

fn parse_segment_bounds(observation: &Observation) -> Option<(Timestamp, Timestamp)> {
    let start = observation
        .payload
        .get("start")
        .and_then(|v| v.as_str())
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or(observation.observed_at);
    let end = observation
        .payload
        .get("end")
        .and_then(|v| v.as_str())
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|| {
            observation
                .payload
                .get("duration_ms")
                .and_then(|v| v.as_i64())
                .filter(|&ms| ms > 0)
                .and_then(|ms| start.checked_add_signed(Duration::milliseconds(ms)))
        })?;
    (end > start).then_some((start, end))
}

fn clamp_interval(
    start: Timestamp,
    end: Timestamp,
    from: Timestamp,
    to: Timestamp,
) -> Option<(Timestamp, Timestamp)> {
    let clamped_start = start.max(from);
    let clamped_end = end.min(to);
    (clamped_end > clamped_start).then_some((clamped_start, clamped_end))
}

fn merge_intervals(mut intervals: Vec<(Timestamp, Timestamp)>) -> Vec<(Timestamp, Timestamp)> {
    if intervals.is_empty() {
        return intervals;
    }
    intervals.sort_by_key(|(start, end)| (*start, *end));
    let mut merged: Vec<(Timestamp, Timestamp)> = Vec::with_capacity(intervals.len());
    for (start, end) in intervals {
        if let Some((_, last_end)) = merged.last_mut() {
            if start <= *last_end {
                if end > *last_end {
                    *last_end = end;
                }
                continue;
            }
        }
        merged.push((start, end));
    }
    merged
}

fn split_by_local_day(start: Timestamp, end: Timestamp, offset: FixedOffset) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    let mut cursor = start;
    while cursor < end {
        let local_date = cursor.with_timezone(&offset).date_naive();
        let next_date = local_date.succ_opt().unwrap_or(local_date);
        let next_midnight = next_date
            .and_hms_opt(0, 0, 0)
            .and_then(|dt| offset.from_local_datetime(&dt).single())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(end);
        let chunk_end = next_midnight.min(end);
        if chunk_end <= cursor {
            break;
        }
        let duration_ms = (chunk_end - cursor).num_milliseconds();
        if duration_ms > 0 {
            out.push((local_date.format("%Y-%m-%d").to_string(), duration_ms));
        }
        cursor = chunk_end;
    }
    out
}

pub fn summarize_activity(
    observations: &[Observation],
    gaps: &[Gap],
    from: Timestamp,
    to: Timestamp,
    timezone_offset_minutes: i32,
    offset: FixedOffset,
) -> ActivitySummaryResult {
    let window_ms = (to - from).num_milliseconds().max(0);
    let mut active_ms = 0_i64;
    let mut segment_count = 0_usize;
    let mut app_totals: BTreeMap<String, (i64, usize)> = BTreeMap::new();
    let mut project_totals: BTreeMap<String, (i64, usize)> = BTreeMap::new();
    let mut day_totals: BTreeMap<String, (i64, i64, usize)> = BTreeMap::new();

    for observation in observations {
        let Some((seg_start, seg_end)) = parse_segment_bounds(observation) else {
            continue;
        };
        let Some((start, end)) = clamp_interval(seg_start, seg_end, from, to) else {
            continue;
        };
        let duration_ms = (end - start).num_milliseconds();
        if duration_ms <= 0 {
            continue;
        }
        active_ms = active_ms.saturating_add(duration_ms);
        segment_count += 1;

        let app_name =
            non_empty_trimmed(observation.app.as_deref()).unwrap_or_else(|| "unknown".to_owned());
        let app_entry = app_totals.entry(app_name).or_insert((0, 0));
        app_entry.0 = app_entry.0.saturating_add(duration_ms);
        app_entry.1 += 1;

        if let Some(project_name) = non_empty_trimmed(observation.project.as_deref()) {
            let proj_entry = project_totals.entry(project_name).or_insert((0, 0));
            proj_entry.0 = proj_entry.0.saturating_add(duration_ms);
            proj_entry.1 += 1;
        }

        for (day, chunk_ms) in split_by_local_day(start, end, offset) {
            let day_entry = day_totals.entry(day).or_insert((0, 0, 0));
            day_entry.0 = day_entry.0.saturating_add(chunk_ms);
            day_entry.2 += 1;
        }
    }

    type GapReasonAcc = (GapReason, Vec<(Timestamp, Timestamp)>, usize);
    let mut all_gap_intervals = Vec::new();
    let mut gaps_by_reason_raw: BTreeMap<String, GapReasonAcc> = BTreeMap::new();
    let mut gap_count = 0_usize;

    for gap in gaps {
        let Some((start, end)) = clamp_interval(gap.start, gap.end, from, to) else {
            continue;
        };
        gap_count += 1;
        all_gap_intervals.push((start, end));
        let key = serde_json::to_value(gap.reason)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".to_owned());
        let entry = gaps_by_reason_raw
            .entry(key)
            .or_insert_with(|| (gap.reason, Vec::new(), 0));
        entry.1.push((start, end));
        entry.2 += 1;
    }

    let merged_gaps = merge_intervals(all_gap_intervals);
    let mut total_gap_ms = 0_i64;
    for (start, end) in merged_gaps {
        let ms = (end - start).num_milliseconds().max(0);
        total_gap_ms = total_gap_ms.saturating_add(ms);
        for (day, chunk_ms) in split_by_local_day(start, end, offset) {
            let day_entry = day_totals.entry(day).or_insert((0, 0, 0));
            day_entry.1 = day_entry.1.saturating_add(chunk_ms);
        }
    }

    let unobserved_ms = window_ms.saturating_sub(active_ms.saturating_add(total_gap_ms));

    let mut by_app: Vec<ActivityDurationBucket> = app_totals
        .into_iter()
        .map(|(name, (duration_ms, segments))| ActivityDurationBucket {
            name,
            duration_ms,
            segments,
        })
        .collect();
    by_app.sort_by(|a, b| {
        b.duration_ms
            .cmp(&a.duration_ms)
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut by_project: Vec<ActivityDurationBucket> = project_totals
        .into_iter()
        .map(|(name, (duration_ms, segments))| ActivityDurationBucket {
            name,
            duration_ms,
            segments,
        })
        .collect();
    by_project.sort_by(|a, b| {
        b.duration_ms
            .cmp(&a.duration_ms)
            .then_with(|| a.name.cmp(&b.name))
    });

    let by_day: Vec<ActivityDaySummary> = day_totals
        .into_iter()
        .map(|(day, (active_ms, gap_ms, segments))| ActivityDaySummary {
            day,
            active_ms,
            gap_ms,
            segments,
        })
        .collect();

    let mut gaps_by_reason: Vec<ActivityGapSummary> = gaps_by_reason_raw
        .into_values()
        .map(|(reason, intervals, count)| {
            let duration_ms: i64 = merge_intervals(intervals)
                .into_iter()
                .map(|(s, e)| (e - s).num_milliseconds().max(0))
                .sum();
            ActivityGapSummary {
                reason,
                duration_ms,
                count,
            }
        })
        .collect();
    gaps_by_reason.sort_by_key(|a| std::cmp::Reverse(a.duration_ms));

    ActivitySummaryResult {
        from,
        to,
        timezone_offset_minutes,
        window_ms,
        active_ms,
        total_gap_ms,
        unobserved_ms,
        segment_count,
        gap_count,
        by_app,
        by_project,
        by_day,
        gaps_by_reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use thendock_core::{Capabilities, SourceRef};

    fn utc(y: i32, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> Timestamp {
        Utc.with_ymd_and_hms(y, m, d, hh, mm, ss).unwrap()
    }

    fn activity_obs(
        id: &str,
        app: &str,
        project: Option<&str>,
        start: Timestamp,
        end: Timestamp,
    ) -> Observation {
        Observation {
            id: id.to_owned(),
            device_id: "dev-1".to_owned(),
            source: SourceRef::new(SourceKind::Activity, "windows-activity"),
            object_id: format!("window:{id}"),
            observed_at: start,
            recorded_at: end,
            capabilities: Capabilities::view_only(),
            title: Some(format!("{app} window")),
            app: Some(app.to_owned()),
            project: project.map(str::to_owned),
            uri: None,
            searchable_text: None,
            version: None,
            git: None,
            restore: None,
            payload: json!({
                "start": start.to_rfc3339(),
                "end": end.to_rfc3339(),
                "duration_ms": (end - start).num_milliseconds(),
            }),
        }
    }

    #[test]
    fn clamps_splits_utc_plus_eight_merges_gaps_and_hides_gap_detail() {
        let from = utc(2026, 12, 24, 15, 0, 0);
        let to = utc(2026, 12, 24, 17, 0, 0);
        let offset = FixedOffset::east_opt(8 * 3600).unwrap();

        // Starts before `from` and crosses UTC+8 midnight (16:00Z = 00:00+08:00).
        let observations = vec![
            activity_obs(
                "o1",
                "Code",
                Some("ThenDock"),
                utc(2026, 12, 24, 14, 30, 0),
                utc(2026, 12, 24, 16, 15, 0),
            ),
            activity_obs(
                "o2",
                "Edge",
                None,
                utc(2026, 12, 24, 16, 15, 0),
                utc(2026, 12, 24, 16, 30, 0),
            ),
        ];
        // Overlapping gaps with a sensitive detail sentinel.
        let gaps = vec![
            Gap {
                id: "g1".to_owned(),
                device_id: Some("dev-1".to_owned()),
                start: utc(2026, 12, 24, 16, 30, 0),
                end: utc(2026, 12, 24, 16, 45, 0),
                reason: GapReason::Paused,
                detail: Some("SECRET_SENTINEL_DO_NOT_LEAK".to_owned()),
            },
            Gap {
                id: "g2".to_owned(),
                device_id: Some("dev-1".to_owned()),
                start: utc(2026, 12, 24, 16, 40, 0),
                end: utc(2026, 12, 24, 16, 50, 0),
                reason: GapReason::Locked,
                detail: Some("OTHER_SECRET".to_owned()),
            },
        ];

        let summary = summarize_activity(&observations, &gaps, from, to, 480, offset);
        assert_eq!(summary.window_ms, 7_200_000);
        // o1 clamped to 15:00-16:15 (75m) + o2 16:15-16:30 (15m) = 90m.
        assert_eq!(summary.active_ms, 90 * 60 * 1000);
        // g1 (16:30-16:45) U g2 (16:40-16:50) = 20m merged.
        assert_eq!(summary.total_gap_ms, 20 * 60 * 1000);
        // Remaining 16:50-17:00 = 10m unobserved.
        assert_eq!(summary.unobserved_ms, 10 * 60 * 1000);
        assert_eq!(summary.by_app[0].name, "Code");
        assert_eq!(summary.by_project[0].name, "ThenDock");
        assert_eq!(summary.by_day.len(), 2);
        assert_eq!(summary.by_day[0].day, "2026-12-24");
        assert_eq!(summary.by_day[0].active_ms, 60 * 60 * 1000);
        assert_eq!(summary.by_day[1].day, "2026-12-25");
        assert_eq!(summary.by_day[1].active_ms, 30 * 60 * 1000);
        assert_eq!(summary.by_day[1].gap_ms, 20 * 60 * 1000);

        let serialized = serde_json::to_string(&summary).unwrap();
        assert!(!serialized.contains("SECRET_SENTINEL_DO_NOT_LEAK"));
        assert!(!serialized.contains("OTHER_SECRET"));
    }
}
