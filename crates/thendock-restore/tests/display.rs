use std::sync::Arc;

use chrono::Utc;
use thendock_core::{
    Capabilities, CoreResult, DisplayInfo, Observation, RestoreAdapter, RestoreDisposition,
    RestoreItemResult, RestorePlanItem, SourceKind, SourceRef, WindowBounds,
};
use thendock_restore::{
    bounds_visible_on_any_display, fit_bounds_to_displays, RestoreEngine, StaticDisplayTopology,
};

fn display(
    id: &str,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
    primary: bool,
) -> DisplayInfo {
    DisplayInfo {
        id: id.into(),
        bounds: Some(WindowBounds {
            x,
            y,
            width,
            height,
        }),
        scale_factor: Some(scale),
        primary,
    }
}

fn bounds(x: i32, y: i32, width: u32, height: u32) -> WindowBounds {
    WindowBounds {
        x,
        y,
        width,
        height,
    }
}

struct StaticAdapter;

impl RestoreAdapter for StaticAdapter {
    fn adapter_id(&self) -> &str {
        "static"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::all_supported()
    }

    fn can_handle(&self, observation: &Observation) -> bool {
        observation.source.adapter == "static"
    }

    fn preview(&self, observation: &Observation) -> CoreResult<RestorePlanItem> {
        Ok(RestorePlanItem {
            id: String::new(),
            observation_id: observation.id.clone(),
            adapter_id: "static".into(),
            title: "synthetic window".into(),
            source_kind: SourceKind::Workspace,
            disposition: RestoreDisposition::Reopenable,
            reason: None,
            proposed_action: "open synthetic window".into(),
            current_state: Some("{\"fake\":true}".into()),
            version_diff: None,
        })
    }

    fn execute(&self, _item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        unreachable!("display tests are preview-only")
    }

    fn verify(&self, _item: &RestorePlanItem) -> CoreResult<RestoreItemResult> {
        unreachable!("display tests are preview-only")
    }
}

#[test]
fn dual_screen_history_fits_inside_single_screen_at_100_and_150_percent() {
    let historical_displays = vec![
        display("primary", 0, 0, 1920, 1080, 1.0, true),
        display("secondary", 1920, 0, 1920, 1080, 1.0, false),
    ];
    let historical_window = bounds(2100, 120, 1200, 800);

    let single_100 = vec![display("primary", 0, 0, 1920, 1080, 1.0, true)];
    let fitted_100 =
        fit_bounds_to_displays(historical_window, &historical_displays, &single_100).unwrap();
    assert!(bounds_visible_on_any_display(fitted_100, &single_100));
    assert!(fitted_100.x >= 0 && fitted_100.y >= 0);
    assert!(fitted_100.x + fitted_100.width as i32 <= 1920);
    assert!(fitted_100.y + fitted_100.height as i32 <= 1080);

    let single_150 = vec![display("primary", 0, 0, 1920, 1080, 1.5, true)];
    let fitted_150 =
        fit_bounds_to_displays(historical_window, &historical_displays, &single_150).unwrap();
    assert!(bounds_visible_on_any_display(fitted_150, &single_150));
    assert!(fitted_150.width <= 1920 && fitted_150.height <= 1080);
    assert!(fitted_150.x >= 0 && fitted_150.y >= 0);
    assert!(fitted_150.x + fitted_150.width as i32 <= 1920);
    assert!(fitted_150.y + fitted_150.height as i32 <= 1080);

    let scaled_logical = vec![display("primary", 0, 0, 1280, 720, 1.5, true)];
    let fitted_scaled =
        fit_bounds_to_displays(historical_window, &historical_displays, &scaled_logical).unwrap();
    assert!(bounds_visible_on_any_display(
        fitted_scaled,
        &scaled_logical
    ));
    assert_eq!(fitted_scaled, bounds(0, 0, 1280, 720));
}

#[test]
fn same_display_preserves_offset_and_applies_dpi_scale() {
    let historical_displays = vec![display("main", 0, 0, 1920, 1080, 1.0, true)];
    let current_displays = vec![display("main", 0, 0, 1920, 1080, 1.5, true)];
    let historical_window = bounds(100, 50, 800, 600);
    let fitted =
        fit_bounds_to_displays(historical_window, &historical_displays, &current_displays).unwrap();
    assert_eq!(fitted, bounds(100, 50, 1200, 900));
    assert!(bounds_visible_on_any_display(fitted, &current_displays));

    let smaller = vec![display("main", 0, 0, 1280, 720, 1.5, true)];
    let clamped =
        fit_bounds_to_displays(historical_window, &historical_displays, &smaller).unwrap();
    assert_eq!(clamped, bounds(0, 0, 1280, 720));
    assert!(bounds_visible_on_any_display(clamped, &smaller));
}

#[test]
fn negative_origins_huge_windows_and_empty_topologies_are_handled() {
    let historical_displays = vec![display("left", -1920, 0, 1920, 1080, 1.25, false)];
    let current_displays = vec![display("left", -1920, 0, 1920, 1080, 1.25, false)];
    let historical_window = bounds(-1800, 50, 800, 600);
    let fitted =
        fit_bounds_to_displays(historical_window, &historical_displays, &current_displays).unwrap();
    assert!(bounds_visible_on_any_display(fitted, &current_displays));
    assert!(fitted.x >= -1920 && fitted.y >= 0);
    assert!(fitted.x + fitted.width as i32 <= 0);

    let oversized = bounds(50_000, -50_000, 9_000, 8_000);
    let simple = vec![display("only", -1280, 0, 1280, 720, 1.0, true)];
    let clamped = fit_bounds_to_displays(oversized, &[], &simple).unwrap();
    assert_eq!(clamped, bounds(-1280, 0, 1280, 720));

    let unusable = vec![DisplayInfo {
        id: "none".into(),
        bounds: None,
        scale_factor: None,
        primary: true,
    }];
    assert_eq!(
        fit_bounds_to_displays(historical_window, &[], &unusable),
        None
    );
}

#[test]
fn engine_adds_adapted_bounds_to_plan_current_state() {
    let historical_displays = vec![
        display("primary", 0, 0, 1920, 1080, 1.0, true),
        display("secondary", 1920, 0, 1920, 1080, 1.0, false),
    ];
    let current_displays = vec![display("primary", 0, 0, 1920, 1080, 1.0, true)];
    let observation = Observation {
        id: "obs-window".into(),
        device_id: "device-synthetic".into(),
        source: SourceRef::new(SourceKind::Workspace, "static"),
        object_id: "synthetic-window".into(),
        observed_at: Utc::now(),
        recorded_at: Utc::now(),
        capabilities: Capabilities::unknown(),
        title: Some("selected window".into()),
        app: None,
        project: None,
        uri: None,
        searchable_text: None,
        version: None,
        git: None,
        restore: None,
        payload: serde_json::json!({
            "bounds": bounds(2100, 120, 1200, 800),
            "historical_displays": historical_displays,
        }),
    };
    let engine = RestoreEngine::new(vec![Arc::new(StaticAdapter)]).with_display_topology(Arc::new(
        StaticDisplayTopology::new(current_displays.clone()),
    ));
    let plan = engine.build_plan(&[observation]);
    assert!(plan.warnings.is_empty());
    let state: serde_json::Value =
        serde_json::from_str(plan.items[0].current_state.as_deref().unwrap()).unwrap();
    let adapted: WindowBounds = serde_json::from_value(state["adapted_bounds"].clone()).unwrap();
    assert_eq!(state["fake"], serde_json::json!(true));
    assert!(bounds_visible_on_any_display(adapted, &current_displays));
}
