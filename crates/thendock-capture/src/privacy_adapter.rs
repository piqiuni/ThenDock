//! Production glue between `thendock-privacy` rules and capture decisions.

use std::fmt;
use std::sync::Arc;

use thendock_core::{CoreResult, DisplayInfo, GapReason, WindowBounds, WindowSnapshot};
use thendock_privacy::{ExclusionPolicy, PrivacyWindow, WindowContext, WindowVisibility};

use crate::traits::{DisplayPrivacy, MaskRegion, PrivacyGate};

/// Optional per-window facts supplied by browser and window-observation
/// sources. Missing fields fall back to `WindowSnapshot` geometry only.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct WindowPrivacyFacts {
    pub website: Option<String>,
    pub visibility: Option<WindowVisibility>,
    pub bounds: Option<WindowBounds>,
}

impl fmt::Debug for WindowPrivacyFacts {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WindowPrivacyFacts")
            .field("website", &self.website.as_ref().map(|_| "[REDACTED]"))
            .field("visibility", &self.visibility)
            .field("bounds", &self.bounds)
            .finish()
    }
}

/// Source of website, occlusion and geometry facts for one visible window.
pub trait WindowPrivacySource: Send + Sync {
    fn facts(
        &self,
        display: &DisplayInfo,
        window: &WindowSnapshot,
    ) -> CoreResult<WindowPrivacyFacts>;
}

/// Default source: uses only observed window fields and exact bounds.
#[derive(Debug, Clone, Copy, Default)]
pub struct SnapshotPrivacySource;

impl WindowPrivacySource for SnapshotPrivacySource {
    fn facts(
        &self,
        _display: &DisplayInfo,
        window: &WindowSnapshot,
    ) -> CoreResult<WindowPrivacyFacts> {
        let website = window
            .restore
            .as_ref()
            .filter(|restore| {
                restore.kind.eq_ignore_ascii_case("url") && !restore.value.trim().is_empty()
            })
            .map(|restore| restore.value.clone());
        Ok(WindowPrivacyFacts {
            website,
            ..WindowPrivacyFacts::default()
        })
    }
}

/// Production privacy gate backed by the shared `ExclusionPolicy`.
pub struct PrivacyPolicyGate {
    policy: ExclusionPolicy,
    source: Arc<dyn WindowPrivacySource>,
}

impl PrivacyPolicyGate {
    pub fn new(policy: ExclusionPolicy) -> Self {
        Self::with_source(policy, Arc::new(SnapshotPrivacySource))
    }

    pub fn with_source(policy: ExclusionPolicy, source: Arc<dyn WindowPrivacySource>) -> Self {
        Self { policy, source }
    }

    pub fn policy(&self) -> &ExclusionPolicy {
        &self.policy
    }
}

struct ScreenedWindow {
    privacy: PrivacyWindow,
    bounds: Option<WindowBounds>,
}

impl PrivacyGate for PrivacyPolicyGate {
    fn evaluate(&self, display: &DisplayInfo, windows: &[WindowSnapshot]) -> DisplayPrivacy {
        let mut screened = Vec::new();
        for window in windows {
            let facts = match self.source.facts(display, window) {
                Ok(facts) => facts,
                Err(_) => return DisplayPrivacy::Uncertain,
            };
            let Some(context) = matching_context(&self.policy, window, facts.website.as_deref())
            else {
                continue;
            };
            let bounds = match (window.bounds, facts.bounds) {
                (Some(observed), Some(reported)) if observed != reported => {
                    return DisplayPrivacy::Uncertain;
                }
                _ => facts.bounds.or(window.bounds),
            };
            let visibility = match facts.visibility {
                Some(visibility) => {
                    if !visibility_consistent(display, window, bounds, &visibility) {
                        return DisplayPrivacy::Uncertain;
                    }
                    visibility
                }
                None => derived_visibility(display, window, bounds),
            };
            screened.push(ScreenedWindow {
                privacy: PrivacyWindow {
                    window_id: window.stable_id.clone(),
                    context,
                    visibility,
                },
                bounds,
            });
        }
        if screened.is_empty() {
            return DisplayPrivacy::Allowed;
        }
        let privacy_windows: Vec<_> = screened.iter().map(|item| item.privacy.clone()).collect();
        let decision = self.policy.evaluate_screen(&display.id, &privacy_windows);
        if !decision.allowed {
            return if decision.gap_reason == Some(GapReason::PrivacyExcluded) {
                DisplayPrivacy::Excluded
            } else {
                DisplayPrivacy::Uncertain
            };
        }
        if !decision.must_mask {
            return DisplayPrivacy::Allowed;
        }
        mask_decision(display, &screened)
    }
}

fn matching_context(
    policy: &ExclusionPolicy,
    window: &WindowSnapshot,
    website: Option<&str>,
) -> Option<WindowContext> {
    let mut processes = Vec::new();
    if let Some(path) = window
        .stable_id
        .as_deref()
        .and_then(|id| id.strip_prefix("exe:"))
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        processes.push(path.to_owned());
    }
    let app = window.app.trim();
    if !app.is_empty()
        && !processes
            .iter()
            .any(|value| value.eq_ignore_ascii_case(app))
    {
        processes.push(app.to_owned());
    }
    if processes.is_empty() {
        processes.push(String::new());
    }
    for process in processes {
        let context = WindowContext {
            process: (!process.is_empty()).then_some(process),
            title: window.title.clone(),
            website: website.map(str::to_owned),
        };
        if !policy.evaluate_window(&context).allowed {
            return Some(context);
        }
    }
    None
}

fn derived_visibility(
    display: &DisplayInfo,
    window: &WindowSnapshot,
    bounds: Option<WindowBounds>,
) -> WindowVisibility {
    if window.minimized {
        return WindowVisibility::Minimized;
    }
    if !window.visible {
        return WindowVisibility::Hidden;
    }
    if let (Some(display_bounds), Some(window_bounds)) = (display.bounds, bounds) {
        if intersects(display_bounds, window_bounds) {
            return WindowVisibility::Visible {
                display_ids: vec![display.id.clone()],
                masking_reliable: true,
            };
        }
        return WindowVisibility::Hidden;
    }
    WindowVisibility::Visible {
        display_ids: Vec::new(),
        masking_reliable: false,
    }
}

fn visibility_consistent(
    display: &DisplayInfo,
    window: &WindowSnapshot,
    bounds: Option<WindowBounds>,
    visibility: &WindowVisibility,
) -> bool {
    match visibility {
        WindowVisibility::Unknown => true,
        WindowVisibility::Hidden | WindowVisibility::Minimized => {
            !window.visible || window.minimized
        }
        WindowVisibility::Visible { display_ids, .. } => {
            if !window.visible || window.minimized || display_ids.is_empty() {
                return !window.minimized && window.visible;
            }
            let (Some(display_bounds), Some(window_bounds)) = (display.bounds, bounds) else {
                return true;
            };
            let geometry_on_display = intersects(display_bounds, window_bounds);
            let explicit_on_display = display_ids
                .iter()
                .any(|id| id == "*" || id.eq_ignore_ascii_case(&display.id));
            geometry_on_display == explicit_on_display
        }
    }
}

fn mask_decision(display: &DisplayInfo, screened: &[ScreenedWindow]) -> DisplayPrivacy {
    let mut regions = Vec::new();
    for item in screened {
        let WindowVisibility::Visible {
            display_ids,
            masking_reliable,
        } = &item.privacy.visibility
        else {
            continue;
        };
        let visible_here = display_ids
            .iter()
            .any(|id| id == "*" || id.eq_ignore_ascii_case(&display.id));
        if !visible_here {
            continue;
        }
        if !masking_reliable {
            return DisplayPrivacy::Uncertain;
        }
        let (Some(display_bounds), Some(window_bounds)) = (display.bounds, item.bounds) else {
            return DisplayPrivacy::Uncertain;
        };
        let Some(region) = clipped_mask_region(display_bounds, window_bounds) else {
            return DisplayPrivacy::Uncertain;
        };
        if region
            .validate_within(display_bounds.width, display_bounds.height)
            .is_err()
        {
            return DisplayPrivacy::Uncertain;
        }
        regions.push(region);
    }
    if regions.is_empty() {
        return DisplayPrivacy::Uncertain;
    }
    regions.sort();
    regions.dedup();
    DisplayPrivacy::Mask(regions)
}

fn clipped_mask_region(display: WindowBounds, window: WindowBounds) -> Option<MaskRegion> {
    if display.width == 0 || display.height == 0 || window.width == 0 || window.height == 0 {
        return None;
    }
    let display_left = i64::from(display.x);
    let display_top = i64::from(display.y);
    let display_right = display_left + i64::from(display.width);
    let display_bottom = display_top + i64::from(display.height);
    let window_left = i64::from(window.x);
    let window_top = i64::from(window.y);
    let window_right = window_left + i64::from(window.width);
    let window_bottom = window_top + i64::from(window.height);
    let left = display_left.max(window_left);
    let top = display_top.max(window_top);
    let right = display_right.min(window_right);
    let bottom = display_bottom.min(window_bottom);
    if left >= right || top >= bottom {
        return None;
    }
    Some(MaskRegion::new(
        (left - display_left) as u32,
        (top - display_top) as u32,
        (right - left) as u32,
        (bottom - top) as u32,
    ))
}

fn intersects(left: WindowBounds, right: WindowBounds) -> bool {
    let left_right = i64::from(left.x) + i64::from(left.width);
    let left_bottom = i64::from(left.y) + i64::from(left.height);
    let right_right = i64::from(right.x) + i64::from(right.width);
    let right_bottom = i64::from(right.y) + i64::from(right.height);
    i64::from(left.x) < right_right
        && left_right > i64::from(right.x)
        && i64::from(left.y) < right_bottom
        && left_bottom > i64::from(right.y)
}

#[cfg(test)]
mod tests {
    use super::WindowPrivacyFacts;

    #[test]
    fn debug_output_redacts_sensitive_website() {
        let facts = WindowPrivacyFacts {
            website: Some("https://secret.example.test/token=abc".into()),
            ..WindowPrivacyFacts::default()
        };
        let output = format!("{facts:?}");
        assert!(!output.contains("secret.example.test"));
        assert!(output.contains("REDACTED"));
    }

    #[test]
    fn snapshot_source_masks_browser_window_from_restore_url_even_with_benign_title() {
        use super::{PrivacyPolicyGate, WindowBounds};
        use crate::traits::{DisplayPrivacy, MaskRegion, PrivacyGate};
        use thendock_core::{DisplayInfo, RestoreTarget, WindowSnapshot};
        use thendock_privacy::ExclusionPolicy;

        let display = DisplayInfo {
            id: "display-primary".into(),
            bounds: Some(WindowBounds {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }),
            scale_factor: Some(1.0),
            primary: true,
        };
        let window = WindowSnapshot {
            app: "msedge".into(),
            title: Some("Dashboard - Microsoft Edge".into()),
            stable_id: Some("exe:c:/edge/msedge.exe".into()),
            pid: Some(99),
            focused: true,
            minimized: false,
            visible: true,
            bounds: Some(WindowBounds {
                x: 100,
                y: 80,
                width: 800,
                height: 600,
            }),
            virtual_desktop: None,
            restore: Some(RestoreTarget {
                kind: "url".into(),
                value: "https://login.example.test/sso".into(),
                app: Some("edge".into()),
                ..RestoreTarget::default()
            }),
        };
        let gate = PrivacyPolicyGate::new(ExclusionPolicy::with_defaults());
        assert_eq!(
            gate.evaluate(&display, &[window]),
            DisplayPrivacy::Mask(vec![MaskRegion::new(100, 80, 800, 600)])
        );
    }
}
