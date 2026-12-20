use serde::{Deserialize, Serialize};
use thendock_core::{CoreResult, DisplayInfo, WindowBounds};

pub trait DisplayTopology: Send + Sync {
    fn current_displays(&self) -> CoreResult<Vec<DisplayInfo>>;
}

#[derive(Debug, Clone, Default)]
pub struct StaticDisplayTopology {
    displays: Vec<DisplayInfo>,
}

impl StaticDisplayTopology {
    pub fn new(displays: Vec<DisplayInfo>) -> Self {
        Self { displays }
    }
}

impl DisplayTopology for StaticDisplayTopology {
    fn current_displays(&self) -> CoreResult<Vec<DisplayInfo>> {
        Ok(self.displays.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rect {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
}

impl Rect {
    fn from_bounds(bounds: WindowBounds) -> Self {
        Self {
            x: i64::from(bounds.x),
            y: i64::from(bounds.y),
            width: i64::from(bounds.width),
            height: i64::from(bounds.height),
        }
    }

    fn center(&self) -> (f64, f64) {
        (
            self.x as f64 + self.width as f64 / 2.0,
            self.y as f64 + self.height as f64 / 2.0,
        )
    }
}

fn intersection_area(left: Rect, right: Rect) -> i128 {
    let x1 = left.x.max(right.x);
    let y1 = left.y.max(right.y);
    let x2 = (left.x + left.width).min(right.x + right.width);
    let y2 = (left.y + left.height).min(right.y + right.height);
    if x2 <= x1 || y2 <= y1 {
        0
    } else {
        i128::from(x2 - x1) * i128::from(y2 - y1)
    }
}

fn contains_point(rect: Rect, x: f64, y: f64) -> bool {
    x >= rect.x as f64
        && x < (rect.x + rect.width) as f64
        && y >= rect.y as f64
        && y < (rect.y + rect.height) as f64
}

fn center_distance_squared(left: Rect, right: Rect) -> f64 {
    let (lx, ly) = left.center();
    let (rx, ry) = right.center();
    (lx - rx).powi(2) + (ly - ry).powi(2)
}

fn scale_of(display: &DisplayInfo) -> f64 {
    display
        .scale_factor
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(1.0)
}

struct UsableDisplay<'a> {
    info: &'a DisplayInfo,
    rect: Rect,
    scale: f64,
}

fn usable_displays(displays: &[DisplayInfo]) -> Vec<UsableDisplay<'_>> {
    displays
        .iter()
        .filter_map(|info| {
            let bounds = info.bounds?;
            let rect = Rect::from_bounds(bounds);
            (rect.width > 0 && rect.height > 0).then_some(UsableDisplay {
                info,
                rect,
                scale: scale_of(info),
            })
        })
        .collect()
}

/// Fit a historical window rectangle onto the current display topology.
///
/// When the original display still exists, its relative placement and DPI
/// factor are preserved. When a display has disappeared, the window is
/// centered on the nearest current display. If DPI scaling would exceed either
/// dimension of the target display, the window fills that display so a restored
/// target remains usable instead of being clipped. The returned rectangle is
/// always wholly inside a current display. `None` means no current display had
/// usable bounds.
pub fn fit_bounds_to_displays(
    historical_bounds: WindowBounds,
    historical_displays: &[DisplayInfo],
    current_displays: &[DisplayInfo],
) -> Option<WindowBounds> {
    let current = usable_displays(current_displays);
    if current.is_empty() {
        return None;
    }
    let historical = usable_displays(historical_displays);
    let window = Rect::from_bounds(historical_bounds);
    let (center_x, center_y) = window.center();

    let historical_display = historical
        .iter()
        .filter(|display| contains_point(display.rect, center_x, center_y))
        .max_by_key(|display| intersection_area(display.rect, window))
        .or_else(|| {
            historical
                .iter()
                .filter(|display| intersection_area(display.rect, window) > 0)
                .max_by_key(|display| intersection_area(display.rect, window))
        });

    let same_id_target = historical_display.and_then(|old| {
        current
            .iter()
            .find(|candidate| candidate.info.id == old.info.id)
    });
    let target = same_id_target
        .or_else(|| {
            current
                .iter()
                .filter(|candidate| intersection_area(candidate.rect, window) > 0)
                .max_by_key(|candidate| intersection_area(candidate.rect, window))
        })
        .or_else(|| {
            current.iter().min_by(|left, right| {
                let left_distance = center_distance_squared(left.rect, window);
                let right_distance = center_distance_squared(right.rect, window);
                left_distance
                    .total_cmp(&right_distance)
                    .then_with(|| right.info.primary.cmp(&left.info.primary))
            })
        })?;

    let matched_same_display = same_id_target.is_some();
    let ratio = historical_display
        .map(|old| target.scale / old.scale)
        .unwrap_or(1.0);
    let mut scaled_width = scale_dimension(window.width, ratio, target.rect.width);
    let mut scaled_height = scale_dimension(window.height, ratio, target.rect.height);

    let mut desired_x = window.x;
    let mut desired_y = window.y;
    if let Some(old) = historical_display {
        if matched_same_display {
            desired_x = target.rect.x + (window.x - old.rect.x);
            desired_y = target.rect.y + (window.y - old.rect.y);
        } else if intersection_area(target.rect, window) == 0 {
            desired_x = target.rect.x + (target.rect.width - scaled_width) / 2;
            desired_y = target.rect.y + (target.rect.height - scaled_height) / 2;
        }
    } else if current
        .iter()
        .all(|display| intersection_area(display.rect, window) == 0)
    {
        desired_x = target.rect.x + (target.rect.width - scaled_width) / 2;
        desired_y = target.rect.y + (target.rect.height - scaled_height) / 2;
    }

    let exceeds_width = (window.width as f64 * ratio).round() > target.rect.width as f64;
    let exceeds_height = (window.height as f64 * ratio).round() > target.rect.height as f64;
    if exceeds_width || exceeds_height {
        scaled_width = target.rect.width;
        scaled_height = target.rect.height;
        desired_x = target.rect.x;
        desired_y = target.rect.y;
    }
    let max_x = target.rect.x + target.rect.width - scaled_width;
    let max_y = target.rect.y + target.rect.height - scaled_height;
    Some(WindowBounds {
        x: desired_x.clamp(target.rect.x, max_x) as i32,
        y: desired_y.clamp(target.rect.y, max_y) as i32,
        width: scaled_width as u32,
        height: scaled_height as u32,
    })
}

fn scale_dimension(value: i64, ratio: f64, maximum: i64) -> i64 {
    let scaled = (value.max(1) as f64 * ratio).round();
    if scaled.is_finite() {
        (scaled as i64).clamp(1, maximum)
    } else {
        value.max(1).min(maximum)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdaptedBounds {
    pub bounds: WindowBounds,
}

pub fn bounds_visible_on_any_display(bounds: WindowBounds, displays: &[DisplayInfo]) -> bool {
    let window = Rect::from_bounds(bounds);
    usable_displays(displays).iter().any(|display| {
        window.width > 0
            && window.height > 0
            && window.x >= display.rect.x
            && window.y >= display.rect.y
            && window.x + window.width <= display.rect.x + display.rect.width
            && window.y + window.height <= display.rect.y + display.rect.height
    })
}
