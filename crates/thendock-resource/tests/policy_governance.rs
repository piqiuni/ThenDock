use chrono::{Duration, TimeZone, Utc};
use thendock_core::GapReason;
use thendock_resource::{
    DegradationTrigger, ModuleBlockReason, ModuleStateSnapshot, ResourceBudgets, ResourceGovernor,
    ResourceModule, ResourcePolicy, ResourcePreset, ResourceSignals,
};

fn at(seconds: i64) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap() + Duration::seconds(seconds)
}

#[test]
fn presets_and_custom_budgets_validate() {
    let power = ResourcePolicy::power_saver();
    let balanced = ResourcePolicy::balanced();
    let full = ResourcePolicy::full();
    assert_eq!(power.preset, ResourcePreset::PowerSaver);
    assert_eq!(balanced.preset, ResourcePreset::Balanced);
    assert_eq!(full.preset, ResourcePreset::Full);
    assert!(power.budgets.memory_mb < balanced.budgets.memory_mb);
    assert!(balanced.budgets.memory_mb < full.budgets.memory_mb);
    assert!(power.budgets.cpu_idle_pct < balanced.budgets.cpu_idle_pct);
    assert!(balanced.budgets.cpu_office_pct < full.budgets.cpu_office_pct);
    assert_eq!(balanced.budgets.memory_mb, 200);
    assert_eq!(balanced.budgets.cpu_idle_pct, 0.1);
    assert_eq!(balanced.budgets.cpu_office_pct, 1.0);
    assert_eq!(balanced.budgets.monthly_storage_bytes, 5_000_000_000);
    for policy in [&power, &balanced, &full] {
        policy.validate().unwrap();
    }

    let custom_budgets = ResourceBudgets {
        memory_mb: 180,
        cpu_office_pct: 0.8,
        ..ResourceBudgets::balanced()
    };
    let custom = ResourcePolicy::custom(custom_budgets.clone());
    assert_eq!(custom.preset, ResourcePreset::Custom);
    assert_eq!(custom.budgets, custom_budgets);
    custom.validate().unwrap();

    let mut invalid = custom_budgets.clone();
    invalid.memory_mb = 0;
    assert!(ResourcePolicy::custom(invalid).validate().is_err());
    let mut invalid = custom_budgets.clone();
    invalid.high_load_cpu_pct = invalid.recovery_cpu_pct;
    assert!(ResourcePolicy::custom(invalid).validate().is_err());
    let mut invalid = custom_budgets.clone();
    invalid.cpu_idle_pct = f64::NAN;
    assert!(ResourcePolicy::custom(invalid).validate().is_err());
    let mut invalid = custom_budgets;
    invalid.gpu_pct = 100.1;
    assert!(ResourcePolicy::custom(invalid).validate().is_err());
}

#[test]
fn recovery_does_not_reenable_a_module_disabled_by_the_user() {
    let mut governor = ResourceGovernor::new(ResourcePolicy::balanced());
    governor.set_module_enabled(ResourceModule::Ocr, true);
    let mut battery = ResourceSignals::healthy(at(0), 50_000_000_000);
    battery.on_battery = true;
    let decision = governor.evaluate(&battery);
    assert!(decision.degraded);
    assert!(decision.triggers.contains(&DegradationTrigger::Battery));
    assert!(decision.capture_allowed && decision.capture_reduced);
    assert!(decision.capture_interval_multiplier >= 2.0);
    assert!(decision.defer_ocr && decision.defer_indexing && decision.defer_compression);
    assert!(!decision.effective_modules.contains(&ResourceModule::Ocr));
    assert!(decision
        .effective_modules
        .contains(&ResourceModule::ScreenCapture));

    governor.set_module_enabled(ResourceModule::Indexing, false);
    let pending = governor.evaluate(&ResourceSignals::healthy(at(1), 50_000_000_000));
    assert!(pending.degraded);
    assert!(pending.recovery_pending);
    assert_eq!(pending.recovery_hold_remaining_secs, Some(60));
    assert!(!pending
        .effective_modules
        .contains(&ResourceModule::Indexing));

    let held = governor.evaluate(&ResourceSignals::healthy(at(60), 50_000_000_000));
    assert!(held.degraded);
    assert_eq!(held.recovery_hold_remaining_secs, Some(1));
    let recovered = governor.evaluate(&ResourceSignals::healthy(at(61), 50_000_000_000));
    assert!(!recovered.degraded);
    assert!(!recovered.recovery_pending);
    assert!(recovered.effective_modules.contains(&ResourceModule::Ocr));
    assert!(!recovered
        .effective_modules
        .contains(&ResourceModule::Indexing));
}

#[test]
fn all_degradation_triggers_apply_reason_and_resource_effects() {
    let healthy = ResourceSignals::healthy(at(0), 50_000_000_000);

    let mut gaming = healthy.clone();
    gaming.gaming = true;
    let decision = ResourceGovernor::new(ResourcePolicy::balanced()).evaluate(&gaming);
    assert!(decision.triggers.contains(&DegradationTrigger::Gaming));
    assert!(decision.capture_reduced);
    assert!(decision.capture_interval_multiplier >= 4.0);
    assert!(!decision
        .effective_modules
        .contains(&ResourceModule::Indexing));
    assert!(decision.reasons.contains(&GapReason::Gaming));

    let mut presentation = healthy.clone();
    presentation.presentation = true;
    let decision = ResourceGovernor::new(ResourcePolicy::balanced()).evaluate(&presentation);
    assert!(decision
        .triggers
        .contains(&DegradationTrigger::Presentation));
    assert!(!decision.capture_allowed);
    assert!(!decision.capture_reduced);
    assert!(!decision
        .effective_modules
        .contains(&ResourceModule::ScreenCapture));
    assert!(decision.reasons.contains(&GapReason::Presentation));

    let mut high_load = healthy.clone();
    high_load.cpu_load_pct = 75.0;
    let decision = ResourceGovernor::new(ResourcePolicy::balanced()).evaluate(&high_load);
    assert!(decision.triggers.contains(&DegradationTrigger::HighLoad));
    assert!(decision.capture_reduced);
    assert!(decision.capture_interval_multiplier >= 3.0);
    assert!(decision.defer_indexing);
    assert!(decision.reasons.contains(&GapReason::HighLoad));

    let mut low_disk = healthy.clone();
    low_disk.disk_free_bytes = 1_000_000_000;
    let decision = ResourceGovernor::new(ResourcePolicy::balanced()).evaluate(&low_disk);
    assert!(decision.triggers.contains(&DegradationTrigger::LowDisk));
    assert!(decision.low_disk && !decision.capture_allowed);
    assert!(decision.reasons.contains(&GapReason::Budget));

    let mut storage = healthy;
    storage.projected_monthly_storage_bytes = Some(5_000_000_001);
    let decision = ResourceGovernor::new(ResourcePolicy::balanced()).evaluate(&storage);
    assert!(decision
        .triggers
        .contains(&DegradationTrigger::MonthlyStorageBudget));
    assert!(decision.monthly_budget_exceeded && decision.capture_allowed);
    assert!(decision.capture_reduced);
    assert!(decision.capture_interval_multiplier >= 4.0);
    assert!(decision.reasons.contains(&GapReason::Budget));
}

#[test]
fn backwards_clock_cannot_shorten_recovery_hold() {
    let mut governor = ResourceGovernor::new(ResourcePolicy::balanced());
    let mut busy = ResourceSignals::healthy(at(0), 50_000_000_000);
    busy.cpu_load_pct = 80.0;
    assert!(governor.evaluate(&busy).degraded);
    let started = governor.evaluate(&ResourceSignals::healthy(at(10), 50_000_000_000));
    assert_eq!(started.recovery_hold_remaining_secs, Some(60));
    let backwards = governor.evaluate(&ResourceSignals::healthy(at(5), 50_000_000_000));
    assert_eq!(backwards.evaluated_at, at(10));
    assert_eq!(backwards.recovery_hold_remaining_secs, Some(60));
    assert!(backwards.degraded);
    assert!(
        governor
            .evaluate(&ResourceSignals::healthy(at(69), 50_000_000_000))
            .degraded
    );
    assert!(
        !governor
            .evaluate(&ResourceSignals::healthy(at(70), 50_000_000_000))
            .degraded
    );
}

#[test]
fn capture_dependency_is_enforced_and_explains_why_it_is_blocked() {
    let mut governor = ResourceGovernor::new(ResourcePolicy::balanced());
    governor.set_module_enabled(ResourceModule::ScreenCapture, true);
    governor.set_module_enabled(ResourceModule::Activity, false);
    let decision = governor.evaluate(&ResourceSignals::healthy(at(0), 50_000_000_000));

    assert!(!decision
        .effective_modules
        .contains(&ResourceModule::ScreenCapture));
    assert_eq!(
        decision
            .dependency_blocked_modules
            .get(&ResourceModule::ScreenCapture),
        Some(&vec![ResourceModule::Activity])
    );
    assert!(decision
        .user_enabled_modules
        .contains(&ResourceModule::ScreenCapture));

    let snapshot = ModuleStateSnapshot {
        configured_modules: decision.user_enabled_modules,
        effective_modules: decision.effective_modules,
        dependency_blocked_modules: decision.dependency_blocked_modules,
        triggers: decision.triggers,
        ..ModuleStateSnapshot::default()
    };
    let capture = snapshot.availability(ResourceModule::ScreenCapture);
    assert!(!capture.allowed);
    assert!(capture
        .reasons
        .contains(&ModuleBlockReason::DependencyDisabled {
            dependencies: vec![ResourceModule::Activity]
        }));
    assert!(!snapshot.availability(ResourceModule::Activity).allowed);
    assert!(snapshot
        .availability(ResourceModule::Activity)
        .reasons
        .contains(&ModuleBlockReason::UserDisabled));
    assert!(!snapshot.availability(ResourceModule::Ocr).allowed);
}

#[test]
fn module_names_round_trip_for_the_production_switch_surface() {
    for module in ResourceModule::ALL {
        assert_eq!(ResourceModule::parse(module.as_str()), Some(module));
    }
    assert_eq!(
        ResourceModule::parse("screen-capture"),
        Some(ResourceModule::ScreenCapture)
    );
    assert_eq!(ResourceModule::parse("unknown"), None);
    assert!(!ResourceModule::default_user_enabled().contains(&ResourceModule::Ocr));
    assert!(ResourceModule::default_user_enabled().contains(&ResourceModule::Mcp));
    assert!(ResourceModule::default_user_enabled().contains(&ResourceModule::RestoreAdapters));
}
