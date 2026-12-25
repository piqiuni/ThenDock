use chrono::{Duration, TimeZone, Utc};
use thendock_resource::{
    build_report, estimate_monthly_storage, render_markdown, sanitize_text, BenchmarkDataset,
    BenchmarkMetadata, DataOrigin, ResourceBudgets, ResourcePreset, ResourceSample, ScenarioKind,
    ScenarioRun, StorageProfile,
};

fn at(minutes: i64) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 9, 0, 0).unwrap() + Duration::minutes(minutes)
}

#[allow(clippy::too_many_arguments)]
fn sample(
    minutes: i64,
    ws: f64,
    cpu: f64,
    gpu: Option<f64>,
    commit: f64,
    disk_write_bytes: u64,
    jank: Option<f64>,
    on_demand: Option<f64>,
) -> ResourceSample {
    ResourceSample {
        timestamp: at(minutes),
        private_working_set_mb: ws,
        cpu_pct: cpu,
        gpu_pct: gpu,
        commit_mb: commit,
        disk_write_bytes,
        frame_jank_pct: jank,
        on_demand_working_set_mb: on_demand,
    }
}

fn metadata(origin: DataOrigin) -> BenchmarkMetadata {
    BenchmarkMetadata {
        report_title: "Synthetic fixture - not a measurement".to_owned(),
        data_origin: origin,
        windows_version: "synthetic-windows-11".to_owned(),
        hardware_profile: "synthetic CPU / 16 GB placeholder".to_owned(),
        memory_gb: 16,
        gpu_profile: "synthetic GPU placeholder".to_owned(),
        policy: ResourcePreset::Balanced,
        display_config: "synthetic dual display".to_owned(),
        sample_interval_secs: 60,
        measurement_method: "synthetic deterministic samples".to_owned(),
        office_hours_per_day: 8.0,
        workdays_per_month: 22.0,
        process_group: vec!["synthetic-process-a".to_owned()],
        notes: Some("Synthetic-only test fixture; no real hardware or work record.".to_owned()),
    }
}

fn baseline() -> Vec<ResourceSample> {
    vec![
        sample(0, 100.0, 0.04, Some(0.0), 50.0, 0, Some(0.0), None),
        sample(60, 102.0, 0.06, Some(0.0), 50.0, 0, Some(0.0), None),
    ]
}

fn single_screen() -> ScenarioRun {
    ScenarioRun {
        name: "synthetic single screen".to_owned(),
        kind: ScenarioKind::SingleScreen,
        samples: vec![
            sample(0, 150.0, 0.4, Some(0.1), 120.0, 5_000_000, Some(1.2), None),
            sample(60, 160.0, 0.5, Some(0.3), 128.0, 5_000_000, Some(1.8), None),
        ],
        notes: None,
    }
}

fn on_demand() -> ScenarioRun {
    ScenarioRun {
        name: "synthetic on demand".to_owned(),
        kind: ScenarioKind::OnDemand,
        samples: vec![
            sample(0, 120.0, 2.0, Some(0.0), 200.0, 0, Some(5.0), Some(280.0)),
            sample(10, 130.0, 3.0, Some(0.0), 202.0, 0, Some(10.0), Some(360.0)),
        ],
        notes: None,
    }
}

#[test]
fn synthetic_report_contains_extension_peak_trend_jank_and_budget_results() {
    let estimate =
        estimate_monthly_storage(&StorageProfile::representative_weekday(), 5_000_000_000).unwrap();
    let dataset = BenchmarkDataset {
        schema_version: 1,
        metadata: metadata(DataOrigin::Synthetic),
        baseline: baseline(),
        runs: vec![single_screen(), on_demand()],
        storage: Some(estimate),
    };
    let budgets = ResourceBudgets::balanced();
    let report = build_report(&dataset, &budgets).unwrap();
    assert!(report.passed);
    assert_eq!(report.metadata.data_origin, DataOrigin::Synthetic);
    assert!(report.baseline.is_some());
    assert_eq!(report.storage.as_ref().unwrap().budget_bytes, 5_000_000_000);
    assert!(report.storage.as_ref().unwrap().within_budget);

    let single = report
        .scenarios
        .iter()
        .find(|item| item.kind == ScenarioKind::SingleScreen)
        .unwrap();
    assert!(single.passed);
    assert!((single.extension_mean_delta_mb.unwrap() - 54.0).abs() < 1e-9);
    assert!((single.extension_peak_delta_mb.unwrap() - 59.0).abs() < 1e-9);
    assert!((single.stats.commit_net_growth_mb - 8.0).abs() < 1e-9);
    assert!((single.stats.commit_slope_mb_per_hour.unwrap() - 8.0).abs() < 1e-9);
    assert!((single.stats.frame_jank_mean_pct.unwrap() - 1.5).abs() < 1e-9);
    assert!((single.stats.frame_jank_peak_pct.unwrap() - 1.8).abs() < 1e-9);
    assert!((single.stats.monthly_projected_disk_bytes.unwrap() - 1_760_000_000.0).abs() < 1.0);
    assert!((single.cpu_delta_vs_baseline_pct.unwrap() - 0.4).abs() < 1e-9);
    assert!((single.gpu_delta_vs_baseline_pct.unwrap() - 0.2).abs() < 1e-9);

    let peak = report
        .scenarios
        .iter()
        .find(|item| item.kind == ScenarioKind::OnDemand)
        .unwrap();
    assert_eq!(peak.stats.on_demand_peak_mb, Some(360.0));
    assert!(peak
        .budget_checks
        .iter()
        .all(|check| check.metric != "cpu_mean"));
    assert!(report.warnings.is_empty());
    assert!(report
        .limitations
        .iter()
        .any(|item| item.contains("eight_hour_office") && item.contains("未实测")));

    let markdown = render_markdown(&report);
    assert!(markdown.contains("扩展增量与按需峰值"));
    assert!(markdown.contains("合成数据"));
    assert!(markdown.contains("360.00"));
    assert!(markdown.contains("未实测"));
    assert!(markdown.contains("eight_hour_office"));
}

#[test]
fn missing_metrics_and_failed_budgets_are_unmeasured_or_not_met() {
    let failing = ScenarioRun {
        name: "synthetic failing scenario".to_owned(),
        kind: ScenarioKind::SingleScreen,
        samples: vec![
            sample(0, 205.0, 1.4, None, 300.0, 100_000_000, None, None),
            sample(60, 210.0, 1.6, None, 310.0, 100_000_000, None, None),
        ],
        notes: None,
    };
    let dataset = BenchmarkDataset {
        schema_version: 1,
        metadata: metadata(DataOrigin::AutomatedHarness),
        baseline: vec![],
        runs: vec![failing],
        storage: None,
    };
    let report = build_report(&dataset, &ResourceBudgets::balanced()).unwrap();
    assert!(!report.passed);
    assert!(report.baseline.is_none());
    assert!(report.warnings.iter().any(|item| item.contains("GPU")));
    assert!(report
        .warnings
        .iter()
        .any(|item| item.contains("Frame-jank")));
    let scenario = &report.scenarios[0];
    assert!(!scenario.passed);

    let check = |metric: &str| {
        scenario
            .budget_checks
            .iter()
            .find(|check| check.metric == metric)
            .unwrap()
    };
    assert!(!check("private_working_set_peak").passed);
    assert!(!check("cpu_mean").passed);
    assert!(!check("gpu_mean").passed);
    assert_eq!(check("gpu_mean").observed, -1.0);
    assert!(!check("monthly_storage_projected").passed);
    assert!(report
        .checks
        .iter()
        .any(|check| check.metric == "baseline_samples" && !check.passed));

    let markdown = render_markdown(&report);
    assert!(markdown.contains("未达标"));
    assert!(markdown.contains("未实测"));
    assert!(markdown.contains("没有 GPU") || markdown.contains("GPU samples"));
    assert!(markdown.contains("存储画像分解：未实测"));
    assert!(!markdown.contains("自动结论：**自动预算检查通过"));
}

#[test]
fn report_sanitizes_paths_accounts_hosts_and_identifiers() {
    let mut meta = metadata(DataOrigin::Synthetic);
    meta.report_title = r"Run from C:\Users\alice\secret work".to_owned();
    meta.hardware_profile = "alice@example.test workstation.corp".to_owned();
    meta.gpu_profile = "GPU 123e4567-e89b-12d3-a456-426614174000".to_owned();
    meta.process_group = vec![r"\\fileserver.corp\share".to_owned()];
    meta.notes = Some(r"contact alice@example.test via \\server\share".to_owned());
    let mut run = single_screen();
    run.name = r"UNC \\host\share for alice@example.test".to_owned();
    let dataset = BenchmarkDataset {
        schema_version: 1,
        metadata: meta,
        baseline: baseline(),
        runs: vec![run],
        storage: None,
    };
    let report = build_report(&dataset, &ResourceBudgets::balanced()).unwrap();
    let json = serde_json::to_string(&report).unwrap();
    let markdown = render_markdown(&report);
    for secret in [
        r"C:\Users\alice",
        "alice@example.test",
        "workstation.corp",
        "123e4567-e89b-12d3-a456-426614174000",
        r"\\fileserver.corp\share",
        r"\\host\share",
    ] {
        assert!(!json.contains(secret), "JSON leaked {secret}");
        let escaped = secret.replace('\\', "\\\\");
        assert!(!json.contains(&escaped), "JSON leaked escaped {secret}");
        assert!(!markdown.contains(secret), "Markdown leaked {secret}");
    }
    assert!(json.contains("redacted-path"));
    assert!(json.contains("redacted-email"));
    assert!(json.contains("redacted-id"));
    assert!(json.contains("redacted-host"));
    assert_eq!(
        sanitize_text("no private identifiers"),
        "no private identifiers"
    );
}

#[test]
fn dataset_validation_rejects_invalid_schema_samples_and_metadata() {
    let valid = BenchmarkDataset {
        schema_version: 1,
        metadata: metadata(DataOrigin::Synthetic),
        baseline: baseline(),
        runs: vec![single_screen()],
        storage: None,
    };
    valid.validate().unwrap();

    let mut invalid = valid.clone();
    invalid.schema_version = 2;
    assert!(invalid.validate().is_err());
    let mut invalid = valid.clone();
    invalid.runs.clear();
    assert!(invalid.validate().is_err());
    let mut invalid = valid.clone();
    invalid.metadata.hardware_profile.clear();
    assert!(invalid.validate().is_err());
    let mut invalid = valid.clone();
    invalid.metadata.sample_interval_secs = 0;
    assert!(invalid.validate().is_err());

    let mut invalid = valid.clone();
    invalid.runs[0].samples[1].timestamp = invalid.runs[0].samples[0].timestamp;
    assert!(invalid.validate().is_err());
    let mut invalid = valid.clone();
    invalid.runs[0].samples[1].cpu_pct = f64::NAN;
    assert!(invalid.validate().is_err());
    let mut invalid = valid.clone();
    invalid.runs[0].samples[1].frame_jank_pct = Some(100.1);
    assert!(invalid.validate().is_err());
    let mut invalid = valid.clone();
    invalid.runs[0].samples.pop();
    assert!(invalid.validate().is_err());

    let duplicate = [single_screen(), single_screen()];
    let mut invalid = valid;
    invalid.runs = duplicate.to_vec();
    assert!(invalid.validate().is_err());
}
