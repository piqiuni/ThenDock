use std::cmp::min;

use chrono::DateTime;
use thendock_core::{Timestamp, WindowSnapshot};

use crate::WindowInfo;

pub(crate) fn sanitize_stable_id(raw: Option<&str>, hwnd: Option<u64>) -> Option<String> {
    let value = raw?.trim();
    if value.is_empty() {
        return None;
    }
    let lower = value.to_ascii_lowercase();
    if let Some(hwnd) = hwnd {
        let decimal = hwnd.to_string();
        let hex = format!("{hwnd:x}");
        let prefixed_hex = format!("0x{hex}");
        if lower == decimal || lower == hex || lower == prefixed_hex {
            return None;
        }
    }
    let looks_like_decimal = lower.bytes().all(|byte| byte.is_ascii_digit());
    let looks_like_hex = lower
        .strip_prefix("0x")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit()));
    let looks_like_handle_label = lower.starts_with("hwnd")
        || lower.starts_with("window_handle")
        || lower.starts_with("window-handle")
        || lower.starts_with("handle:")
        || lower.starts_with("handle=");
    if looks_like_decimal || looks_like_hex || looks_like_handle_label {
        return None;
    }
    Some(value.to_owned())
}

pub(crate) fn normalize_window(mut window: WindowInfo) -> WindowInfo {
    if window.app.trim().is_empty() {
        window.app = "unknown".to_owned();
    }
    window.stable_id = sanitize_stable_id(window.stable_id.as_deref(), window.matching_hints.hwnd);
    window
}

pub(crate) fn stable_id_for_window(window: &WindowInfo) -> Option<String> {
    sanitize_stable_id(window.stable_id.as_deref(), window.matching_hints.hwnd)
}

pub(crate) fn object_id_for_window(window: &WindowInfo) -> String {
    if let Some(stable_id) = stable_id_for_window(window) {
        format!("window:{stable_id}")
    } else {
        let app = window.app.trim().to_ascii_lowercase();
        let app = if app.is_empty() {
            "unknown"
        } else {
            app.as_str()
        };
        format!("app:{app}")
    }
}

pub(crate) fn to_window_snapshot(window: &WindowInfo, focused: bool) -> WindowSnapshot {
    WindowSnapshot {
        app: if window.app.trim().is_empty() {
            "unknown".to_owned()
        } else {
            window.app.clone()
        },
        title: window.title.clone(),
        stable_id: stable_id_for_window(window),
        pid: window.matching_hints.pid,
        focused,
        minimized: window.minimized,
        visible: window.visible,
        bounds: window.bounds,
        virtual_desktop: window.virtual_desktop.clone(),
        restore: window.restore.clone(),
    }
}

pub(crate) fn same_window_instance(left: Option<&WindowInfo>, right: Option<&WindowInfo>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            let left_stable = stable_id_for_window(left);
            let right_stable = stable_id_for_window(right);
            let hwnds = (left.matching_hints.hwnd, right.matching_hints.hwnd);
            match (&left_stable, &right_stable) {
                (Some(left), Some(right)) if left != right => return false,
                (Some(_), Some(_)) => {
                    return match hwnds {
                        (Some(left), Some(right)) => left == right,
                        _ => true,
                    };
                }
                _ => {}
            }
            match hwnds {
                (Some(left), Some(right)) if left == right => return true,
                (Some(_), Some(_)) => return false,
                _ => {}
            }
            if left_stable.is_some() != right_stable.is_some() {
                return false;
            }
            left.app.eq_ignore_ascii_case(&right.app)
                && left.title == right.title
                && left.matching_hints.pid == right.matching_hints.pid
        }
        _ => false,
    }
}

pub(crate) fn day_key(at: Timestamp, offset_secs: i32) -> String {
    let local_seconds = at.timestamp() + i64::from(offset_secs);
    DateTime::<chrono::Utc>::from_timestamp(local_seconds, 0)
        .map(|value| value.date_naive().format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".to_owned())
}

pub(crate) fn next_day_boundary_after(at: Timestamp, offset_secs: i32) -> Timestamp {
    let offset = i64::from(offset_secs);
    let local_seconds = at.timestamp() + offset;
    let next_local_midnight = (local_seconds.div_euclid(86_400) + 1) * 86_400;
    let boundary_seconds = next_local_midnight - offset;
    Timestamp::from_timestamp(boundary_seconds, 0).unwrap_or(at)
}

pub(crate) fn split_at_day_boundaries(
    start: Timestamp,
    end: Timestamp,
    offset_secs: i32,
) -> Vec<(Timestamp, Timestamp, String, u32)> {
    let mut chunks = Vec::new();
    let mut cursor = start;
    let mut index = 0u32;
    while cursor < end {
        let boundary = next_day_boundary_after(cursor, offset_secs);
        let chunk_end = min(boundary, end);
        chunks.push((cursor, chunk_end, day_key(cursor, offset_secs), index));
        cursor = chunk_end;
        index += 1;
    }
    chunks
}
