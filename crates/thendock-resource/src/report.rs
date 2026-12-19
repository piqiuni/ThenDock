use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::policy::{ResourceBudgets, ResourcePreset};
use crate::storage::MonthlyStorageEstimate;
use crate::{ResourceError, ResourceResult};

pub const BENCHMARK_SCHEMA_VERSION: u32 = 1;

struct Sanitizer {
    path: Regex,
    email: Regex,
    identifier: Regex,
    host: Regex,
}

fn sanitizer() -> &'static Sanitizer {
    static SANITIZER: OnceLock<Sanitizer> = OnceLock::new();
    SANITIZER.get_or_init(|| Sanitizer {
        path: Regex::new(
            r"(?i)(?:[a-z]:[\\/][^\r\n,;|]+|\\\\[^\s,;|]+|/(?:users|home)/[^\s,;|]+)",
        )
        .expect("path redaction regex is valid"),
        email: Regex::new(r"(?i)\b[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}\b")
            .expect("email redaction regex is valid"),
        identifier: Regex::new(
            r"(?i)\b(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}\b|\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\b|\b[0-9a-f]{24,}\b",
        )
        .expect("identifier redaction regex is valid"),
        host: Regex::new(r"(?i)\b(?:[a-z0-9-]+\.)+(?:local|lan|corp|internal|home\.arpa)\b")
            .expect("host redaction regex is valid"),
    })
}

/// Redact common machine and account identifiers from free-form report text.
pub fn sanitize_text(input: &str) -> String {
    let rules = sanitizer();
    let text = rules.path.replace_all(input, "[redacted-path]");
    let text = rules.email.replace_all(&text, "[redacted-email]");
    let text = rules.identifier.replace_all(&text, "[redacted-id]");
    rules
        .host
        .replace_all(&text, "[redacted-host]")
        .into_owned()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DataOrigin {
    Synthetic,
    AutomatedHarness,
    ManualCollected,
}

impl DataOrigin {
    pub fn label(self) -> &'static str {
        match self {
            Self::Synthetic => "synthetic",
            Self::AutomatedHarness => "automated harness",
            Self::ManualCollected => "manual collected",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioKind {
    Idle,
    SingleScreen,
    DualScreen,
    RapidWindowSwitch,
    Office,
    EightHourOffice,
    OnDemand,
    Custom,
}

impl ScenarioKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::SingleScreen => "single_screen",
            Self::DualScreen => "dual_screen",
            Self::RapidWindowSwitch => "rapid_window_switch",
            Self::Office => "office",
            Self::EightHourOffice => "eight_hour_office",
            Self::OnDemand => "on_demand",
            Self::Custom => "custom",
        }
    }

    fn cpu_limit(self, budgets: &ResourceBudgets) -> Option<f64> {
        match self {
            Self::Idle => Some(budgets.cpu_idle_pct),
            Self::OnDemand => None,
            _ => Some(budgets.cpu_office_pct),
        }
    }

    fn checks_monthly_storage(self) -> bool {
        matches!(
            self,
            Self::SingleScreen
                | Self::DualScreen
                | Self::RapidWindowSwitch
                | Self::Office
                | Self::EightHourOffice
                | Self::Custom
        )
    }
}

fn default_office_hours() -> f64 {
    8.0
}

fn default_workdays() -> f64 {
    22.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BenchmarkMetadata {
    pub report_title: String,
    pub data_origin: DataOrigin,
    pub windows_version: String,
    pub hardware_profile: String,
    pub memory_gb: u32,
    pub gpu_profile: String,
    pub policy: ResourcePreset,
    pub display_config: String,
    pub sample_interval_secs: u64,
    pub measurement_method: String,
    #[serde(default = "default_office_hours")]
    pub office_hours_per_day: f64,
    #[serde(default = "default_workdays")]
    pub workdays_per_month: f64,
    #[serde(default)]
    pub process_group: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResourceSample {
    pub timestamp: DateTime<Utc>,
    pub private_working_set_mb: f64,
    pub cpu_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_pct: Option<f64>,
    pub commit_mb: f64,
    #[serde(default)]
    pub disk_write_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_jank_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_demand_working_set_mb: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScenarioRun {
    pub name: String,
    #[serde(alias = "scenario")]
    pub kind: ScenarioKind,
    #[serde(default)]
    pub samples: Vec<ResourceSample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BenchmarkDataset {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub metadata: BenchmarkMetadata,
    #[serde(default)]
    pub baseline: Vec<ResourceSample>,
    #[serde(default)]
    pub runs: Vec<ScenarioRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<MonthlyStorageEstimate>,
}

fn default_schema_version() -> u32 {
    BENCHMARK_SCHEMA_VERSION
}

impl BenchmarkDataset {
    pub fn from_json_str(input: &str) -> ResourceResult<Self> {
        let dataset: Self = serde_json::from_str(input)?;
        dataset.validate()?;
        Ok(dataset)
    }

    pub fn validate(&self) -> ResourceResult<()> {
        if self.schema_version != BENCHMARK_SCHEMA_VERSION {
            return Err(ResourceError::InvalidInput(format!(
                "unsupported benchmark schema version {}",
                self.schema_version
            )));
        }
        validate_metadata(&self.metadata)?;
        if !self.baseline.is_empty() {
            validate_samples("baseline", &self.baseline, true)?;
        }
        if self.runs.is_empty() {
            return Err(ResourceError::InvalidInput(
                "benchmark dataset needs at least one scenario run".to_owned(),
            ));
        }
        let mut names = BTreeSet::new();
        for run in &self.runs {
            if run.name.trim().is_empty() {
                return Err(ResourceError::InvalidInput(
                    "scenario name cannot be empty".to_owned(),
                ));
            }
            if !names.insert(run.name.clone()) {
                return Err(ResourceError::InvalidInput(format!(
                    "duplicate scenario name `{}`",
                    run.name
                )));
            }
            validate_samples(&run.name, &run.samples, true)?;
        }
        Ok(())
    }
}

fn validate_metadata(metadata: &BenchmarkMetadata) -> ResourceResult<()> {
    let required = [
        ("report_title", metadata.report_title.as_str()),
        ("windows_version", metadata.windows_version.as_str()),
        ("hardware_profile", metadata.hardware_profile.as_str()),
        ("gpu_profile", metadata.gpu_profile.as_str()),
        ("display_config", metadata.display_config.as_str()),
        ("measurement_method", metadata.measurement_method.as_str()),
    ];
    for (name, value) in required {
        if value.trim().is_empty() {
            return Err(ResourceError::InvalidInput(format!(
                "metadata field `{name}` cannot be empty"
            )));
        }
    }
    if metadata.memory_gb == 0 || metadata.sample_interval_secs == 0 {
        return Err(ResourceError::InvalidInput(
            "memory_gb and sample_interval_secs must be positive".to_owned(),
        ));
    }
    if !metadata.office_hours_per_day.is_finite()
        || metadata.office_hours_per_day <= 0.0
        || !metadata.workdays_per_month.is_finite()
        || metadata.workdays_per_month <= 0.0
    {
        return Err(ResourceError::InvalidInput(
            "office-hour projection inputs must be finite and positive".to_owned(),
        ));
    }
    Ok(())
}

fn validate_samples(
    label: &str,
    samples: &[ResourceSample],
    require_span: bool,
) -> ResourceResult<()> {
    if require_span && samples.len() < 2 {
        return Err(ResourceError::InvalidInput(format!(
            "`{label}` needs at least two samples to compute trends"
        )));
    }
    let mut previous: Option<DateTime<Utc>> = None;
    for (index, sample) in samples.iter().enumerate() {
        let numeric = [
            ("private_working_set_mb", sample.private_working_set_mb),
            ("cpu_pct", sample.cpu_pct),
            ("commit_mb", sample.commit_mb),
        ];
        for (name, value) in numeric {
            if !value.is_finite() || value < 0.0 {
                return Err(ResourceError::InvalidInput(format!(
                    "`{label}` sample {index} has invalid {name}"
                )));
            }
        }
        for (name, value) in [
            ("gpu_pct", sample.gpu_pct),
            ("on_demand_working_set_mb", sample.on_demand_working_set_mb),
        ] {
            if value.is_some_and(|v| !v.is_finite() || v < 0.0) {
                return Err(ResourceError::InvalidInput(format!(
                    "`{label}` sample {index} has invalid {name}"
                )));
            }
        }
        if sample
            .frame_jank_pct
            .is_some_and(|v| !v.is_finite() || !(0.0..=100.0).contains(&v))
        {
            return Err(ResourceError::InvalidInput(format!(
                "`{label}` sample {index} has invalid frame_jank_pct"
            )));
        }
        if let Some(last) = previous {
            if sample.timestamp <= last {
                return Err(ResourceError::InvalidInput(format!(
                    "`{label}` sample {index} timestamp must be strictly increasing"
                )));
            }
        }
        previous = Some(sample.timestamp);
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SummaryStats {
    pub sample_count: usize,
    pub duration_seconds: f64,
    pub private_ws_mean_mb: f64,
    pub private_ws_peak_mb: f64,
    pub cpu_mean_pct: f64,
    pub cpu_peak_pct: f64,
    pub gpu_mean_pct: Option<f64>,
    pub gpu_peak_pct: Option<f64>,
    pub gpu_sample_coverage_pct: f64,
    pub commit_mean_mb: f64,
    pub commit_first_mb: f64,
    pub commit_last_mb: f64,
    pub commit_net_growth_mb: f64,
    pub commit_slope_mb_per_hour: Option<f64>,
    pub disk_write_total_bytes: u64,
    pub disk_write_bytes_per_hour: Option<f64>,
    pub monthly_projected_disk_bytes: Option<f64>,
    pub frame_jank_mean_pct: Option<f64>,
    pub frame_jank_peak_pct: Option<f64>,
    pub on_demand_peak_mb: Option<f64>,
}

fn summarize(
    samples: &[ResourceSample],
    metadata: &BenchmarkMetadata,
) -> ResourceResult<SummaryStats> {
    validate_samples("samples", samples, true)?;
    let count = samples.len();
    let n = count as f64;
    let first = &samples[0];
    let last = &samples[count - 1];
    let duration_seconds = (last.timestamp - first.timestamp).num_milliseconds() as f64 / 1000.0;
    let mean = |items: &[f64]| items.iter().sum::<f64>() / items.len() as f64;
    let peak = |items: &[f64]| items.iter().copied().fold(0.0_f64, f64::max);
    let ws: Vec<f64> = samples.iter().map(|s| s.private_working_set_mb).collect();
    let cpu: Vec<f64> = samples.iter().map(|s| s.cpu_pct).collect();
    let commit: Vec<f64> = samples.iter().map(|s| s.commit_mb).collect();
    let gpu: Vec<f64> = samples.iter().filter_map(|s| s.gpu_pct).collect();
    let jank: Vec<f64> = samples.iter().filter_map(|s| s.frame_jank_pct).collect();
    let on_demand = samples
        .iter()
        .filter_map(|s| s.on_demand_working_set_mb)
        .fold(None, |acc: Option<f64>, value| {
            Some(acc.map_or(value, |current| current.max(value)))
        });
    let mut disk_write_total_bytes = 0_u64;
    for sample in samples {
        disk_write_total_bytes = disk_write_total_bytes
            .checked_add(sample.disk_write_bytes)
            .ok_or_else(|| {
                ResourceError::InvalidInput("disk write byte total overflowed".to_owned())
            })?;
    }
    let duration_hours = duration_seconds / 3600.0;
    let bytes_per_hour = if duration_hours > 0.0 {
        Some(disk_write_total_bytes as f64 / duration_hours)
    } else {
        None
    };
    let monthly_projected = bytes_per_hour
        .map(|rate| rate * metadata.office_hours_per_day * metadata.workdays_per_month);
    let commit_slope = linear_slope_per_hour(samples, &commit);
    Ok(SummaryStats {
        sample_count: count,
        duration_seconds,
        private_ws_mean_mb: mean(&ws),
        private_ws_peak_mb: peak(&ws),
        cpu_mean_pct: mean(&cpu),
        cpu_peak_pct: peak(&cpu),
        gpu_mean_pct: (!gpu.is_empty()).then(|| mean(&gpu)),
        gpu_peak_pct: (!gpu.is_empty()).then(|| peak(&gpu)),
        gpu_sample_coverage_pct: gpu.len() as f64 / n * 100.0,
        commit_mean_mb: mean(&commit),
        commit_first_mb: first.commit_mb,
        commit_last_mb: last.commit_mb,
        commit_net_growth_mb: last.commit_mb - first.commit_mb,
        commit_slope_mb_per_hour: commit_slope,
        disk_write_total_bytes,
        disk_write_bytes_per_hour: bytes_per_hour,
        monthly_projected_disk_bytes: monthly_projected,
        frame_jank_mean_pct: (!jank.is_empty()).then(|| mean(&jank)),
        frame_jank_peak_pct: (!jank.is_empty()).then(|| peak(&jank)),
        on_demand_peak_mb: on_demand,
    })
}

fn linear_slope_per_hour(samples: &[ResourceSample], values: &[f64]) -> Option<f64> {
    if samples.len() < 2 {
        return None;
    }
    let first = samples[0].timestamp;
    let xs: Vec<f64> = samples
        .iter()
        .map(|sample| (sample.timestamp - first).num_milliseconds() as f64 / 3_600_000.0)
        .collect();
    let mean_x = xs.iter().sum::<f64>() / xs.len() as f64;
    let mean_y = values.iter().sum::<f64>() / values.len() as f64;
    let mut covariance = 0.0;
    let mut variance = 0.0;
    for (x, y) in xs.iter().zip(values) {
        covariance += (x - mean_x) * (y - mean_y);
        variance += (x - mean_x) * (x - mean_x);
    }
    (variance > 1e-12).then_some(covariance / variance)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BudgetCheck {
    pub scope: String,
    pub metric: String,
    pub observed: f64,
    pub limit: f64,
    pub unit: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScenarioReport {
    pub name: String,
    pub kind: ScenarioKind,
    pub stats: SummaryStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_delta_vs_baseline_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_delta_vs_baseline_pct: Option<f64>,
    /// Mean private WS minus baseline mean private WS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_mean_delta_mb: Option<f64>,
    /// Peak private WS minus baseline mean private WS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_peak_delta_mb: Option<f64>,
    pub budget_checks: Vec<BudgetCheck>,
    pub passed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BenchmarkReport {
    pub schema_version: u32,
    pub generated_by: String,
    pub metadata: BenchmarkMetadata,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<SummaryStats>,
    pub scenarios: Vec<ScenarioReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<MonthlyStorageEstimate>,
    pub checks: Vec<BudgetCheck>,
    pub passed: bool,
    pub warnings: Vec<String>,
    pub limitations: Vec<String>,
}

pub fn build_report(
    dataset: &BenchmarkDataset,
    budgets: &ResourceBudgets,
) -> ResourceResult<BenchmarkReport> {
    dataset.validate()?;
    budgets.validate()?;
    let metadata = sanitized_metadata(&dataset.metadata);
    let baseline = if dataset.baseline.is_empty() {
        None
    } else {
        Some(summarize(&dataset.baseline, &dataset.metadata)?)
    };
    let mut checks = Vec::new();
    let has_baseline = baseline.is_some();
    checks.push(BudgetCheck {
        scope: "baseline".to_owned(),
        metric: "baseline_samples".to_owned(),
        observed: dataset.baseline.len() as f64,
        limit: 2.0,
        unit: "samples".to_owned(),
        passed: has_baseline,
        detail: if has_baseline {
            "no-collection baseline is present".to_owned()
        } else {
            "missing no-collection baseline; delta claims are unavailable".to_owned()
        },
    });
    let mut warnings = Vec::new();
    if !has_baseline {
        warnings.push(
            "No-collection baseline is missing; delta and extension columns are n/a.".to_owned(),
        );
    }
    let mut scenarios = Vec::with_capacity(dataset.runs.len());
    let mut any_gpu_missing = false;
    let mut any_jank_missing = false;
    let mut any_on_demand_missing = false;
    for run in &dataset.runs {
        let stats = summarize(&run.samples, &dataset.metadata)?;
        any_gpu_missing |= stats.gpu_sample_coverage_pct < 99.999;
        any_jank_missing |= run
            .samples
            .iter()
            .any(|sample| sample.frame_jank_pct.is_none());
        if run.kind == ScenarioKind::OnDemand {
            any_on_demand_missing |= run
                .samples
                .iter()
                .any(|sample| sample.on_demand_working_set_mb.is_none());
        }
        let sanitized_name = sanitize_text(&run.name);
        let mut scenario_checks = vec![memory_check(&sanitized_name, &stats, budgets)];
        if let Some(limit) = run.kind.cpu_limit(budgets) {
            scenario_checks.push(BudgetCheck {
                scope: sanitized_name.clone(),
                metric: "cpu_mean".to_owned(),
                observed: stats.cpu_mean_pct,
                limit,
                unit: "percent".to_owned(),
                passed: stats.cpu_mean_pct <= limit,
                detail: format!("scenario kind: {}", run.kind.as_str()),
            });
        }
        scenario_checks.push(gpu_check(&sanitized_name, &stats, budgets));
        if run.kind.checks_monthly_storage() {
            let observed = stats.monthly_projected_disk_bytes.unwrap_or(-1.0);
            let projected = stats.monthly_projected_disk_bytes.is_some();
            scenario_checks.push(BudgetCheck {
                scope: sanitized_name.clone(),
                metric: "monthly_storage_projected".to_owned(),
                observed,
                limit: budgets.monthly_storage_bytes as f64,
                unit: "bytes".to_owned(),
                passed: projected && observed <= budgets.monthly_storage_bytes as f64,
                detail: format!(
                    "{} h/day x {} workdays/month",
                    dataset.metadata.office_hours_per_day, dataset.metadata.workdays_per_month
                ),
            });
        }
        let passed = scenario_checks.iter().all(|check| check.passed);
        checks.extend(scenario_checks.iter().cloned());
        let cpu_delta = baseline
            .as_ref()
            .map(|base| stats.cpu_mean_pct - base.cpu_mean_pct);
        let gpu_delta = baseline.as_ref().and_then(|base| {
            stats
                .gpu_mean_pct
                .zip(base.gpu_mean_pct)
                .map(|(run, base)| run - base)
        });
        let extension_mean = baseline
            .as_ref()
            .map(|base| stats.private_ws_mean_mb - base.private_ws_mean_mb);
        let extension_peak = baseline
            .as_ref()
            .map(|base| stats.private_ws_peak_mb - base.private_ws_mean_mb);
        scenarios.push(ScenarioReport {
            name: sanitized_name,
            kind: run.kind,
            stats,
            cpu_delta_vs_baseline_pct: cpu_delta,
            gpu_delta_vs_baseline_pct: gpu_delta,
            extension_mean_delta_mb: extension_mean,
            extension_peak_delta_mb: extension_peak,
            budget_checks: scenario_checks,
            passed,
        });
    }

    let storage = dataset.storage.clone().map(|mut estimate| {
        estimate.profile_name = sanitize_text(&estimate.profile_name);
        let total = estimate.total_monthly_bytes;
        let budget = budgets.monthly_storage_bytes;
        estimate.budget_bytes = budget;
        estimate.within_budget = total <= budget;
        estimate.headroom_bytes = budget.saturating_sub(total);
        estimate.overage_bytes = total.saturating_sub(budget);
        estimate
    });
    if let Some(estimate) = &storage {
        checks.push(BudgetCheck {
            scope: "storage_estimate".to_owned(),
            metric: "monthly_storage_plan".to_owned(),
            observed: estimate.total_monthly_bytes as f64,
            limit: budgets.monthly_storage_bytes as f64,
            unit: "bytes".to_owned(),
            passed: estimate.total_monthly_bytes <= budgets.monthly_storage_bytes,
            detail: format!(
                "{} planning profile; {} workdays/month",
                estimate.profile_name, estimate.workdays_per_month
            ),
        });
    }
    if any_gpu_missing {
        warnings.push(
            "GPU utilization samples are incomplete; missing GPU results are 未实测.".to_owned(),
        );
    }
    if any_jank_missing {
        warnings
            .push("Frame-jank samples are incomplete; missing jank results are 未实测.".to_owned());
    }
    if any_on_demand_missing {
        warnings
            .push("On-demand working-set peak is 未实测 for the on-demand scenario.".to_owned());
    }
    let mut limitations = Vec::new();
    if metadata.data_origin == DataOrigin::Synthetic {
        limitations.push(
            "合成数据仅验证计算与报告流程，不代表真实硬件、8 小时或指定 Beta 应用的性能实测。"
                .to_owned(),
        );
    }
    for kind in [
        ScenarioKind::SingleScreen,
        ScenarioKind::DualScreen,
        ScenarioKind::RapidWindowSwitch,
        ScenarioKind::EightHourOffice,
    ] {
        if !dataset.runs.iter().any(|run| run.kind == kind) {
            limitations.push(format!("场景 `{}` 未实测。", kind.as_str()));
        }
    }
    if !dataset
        .runs
        .iter()
        .any(|run| run.kind == ScenarioKind::OnDemand)
    {
        limitations.push("按需峰值场景未实测。".to_owned());
    }
    limitations.push(
        "本自动报告不能替代干净 Windows 11 安装、选择性重开、真实应用矩阵及卸载验收；这些项目在仓库能力矩阵中仍需单独取证。"
            .to_owned(),
    );
    limitations.sort();
    limitations.dedup();
    warnings.sort();
    warnings.dedup();
    let passed = !checks.is_empty() && checks.iter().all(|check| check.passed);
    Ok(BenchmarkReport {
        schema_version: BENCHMARK_SCHEMA_VERSION,
        generated_by: format!("thendock-resource-report {}", env!("CARGO_PKG_VERSION")),
        metadata,
        baseline,
        scenarios,
        storage,
        checks,
        passed,
        warnings,
        limitations,
    })
}

fn sanitized_metadata(metadata: &BenchmarkMetadata) -> BenchmarkMetadata {
    let mut sanitized = metadata.clone();
    sanitized.report_title = sanitize_text(&metadata.report_title);
    sanitized.windows_version = sanitize_text(&metadata.windows_version);
    sanitized.hardware_profile = sanitize_text(&metadata.hardware_profile);
    sanitized.gpu_profile = sanitize_text(&metadata.gpu_profile);
    sanitized.display_config = sanitize_text(&metadata.display_config);
    sanitized.measurement_method = sanitize_text(&metadata.measurement_method);
    sanitized.process_group = metadata
        .process_group
        .iter()
        .map(|item| sanitize_text(item))
        .collect();
    sanitized.notes = metadata.notes.as_deref().map(sanitize_text);
    sanitized
}

fn memory_check(scope: &str, stats: &SummaryStats, budgets: &ResourceBudgets) -> BudgetCheck {
    let limit = f64::from(budgets.memory_mb);
    BudgetCheck {
        scope: scope.to_owned(),
        metric: "private_working_set_peak".to_owned(),
        observed: stats.private_ws_peak_mb,
        limit,
        unit: "MB".to_owned(),
        passed: stats.private_ws_peak_mb <= limit,
        detail: format!(
            "private WS mean {:.2} MB; peak {:.2} MB",
            stats.private_ws_mean_mb, stats.private_ws_peak_mb
        ),
    }
}

fn gpu_check(scope: &str, stats: &SummaryStats, budgets: &ResourceBudgets) -> BudgetCheck {
    match stats.gpu_mean_pct {
        Some(mean) => BudgetCheck {
            scope: scope.to_owned(),
            metric: "gpu_mean".to_owned(),
            observed: mean,
            limit: budgets.gpu_pct,
            unit: "percent".to_owned(),
            passed: stats.gpu_sample_coverage_pct >= 99.999 && mean <= budgets.gpu_pct,
            detail: format!(
                "mean GPU utilization; coverage {:.1}%; peak {}",
                stats.gpu_sample_coverage_pct,
                stats
                    .gpu_peak_pct
                    .map(|value| format!("{value:.2}%"))
                    .unwrap_or_else(|| "未实测".to_owned())
            ),
        },
        None => BudgetCheck {
            scope: scope.to_owned(),
            metric: "gpu_mean".to_owned(),
            observed: -1.0,
            limit: budgets.gpu_pct,
            unit: "percent".to_owned(),
            passed: false,
            detail: "GPU utilization 未实测; no GPU samples were supplied".to_owned(),
        },
    }
}

fn md_cell(input: &str) -> String {
    sanitize_text(input)
        .replace(['\r', '\n'], " ")
        .replace('|', "\\|")
}

fn opt_num(value: Option<f64>) -> String {
    value
        .map(|item| format!("{item:.2}"))
        .unwrap_or_else(|| "未实测".to_owned())
}

/// Render a human-readable, sanitized Markdown report.
pub fn render_markdown(report: &BenchmarkReport) -> String {
    let mut out = String::new();
    let origin = report.metadata.data_origin;
    let _ = writeln!(out, "# {}", md_cell(&report.metadata.report_title));
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- 数据来源：`{}`（{}）",
        origin.label(),
        origin_label(origin)
    );
    let _ = writeln!(out, "- 报告生成器：`{}`", md_cell(&report.generated_by));
    let conclusion = match (report.passed, origin) {
        (true, DataOrigin::Synthetic) => "合成样本自动检查通过（不代表真实硬件性能达标）",
        (true, _) => "自动预算检查通过（仍需真实环境验收证据）",
        (false, _) => "未达标（存在失败的自动预算检查）",
    };
    let _ = writeln!(out, "- 自动结论：**{conclusion}**");
    let _ = writeln!(
        out,
        "- 范围：本报告只计算输入样本；缺失硬件、8 小时或真实应用证据会明确标为“未实测”。"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "## 台架与配置");
    let _ = writeln!(out);
    let _ = writeln!(out, "| 字段 | 值 |");
    let _ = writeln!(out, "|---|---|");
    let memory_gb = report.metadata.memory_gb.to_string();
    let preset = format!("{:?}", report.metadata.policy);
    let sample_interval = report.metadata.sample_interval_secs.to_string();
    let office_schedule = format!(
        "{} h/day, {} workdays/month",
        report.metadata.office_hours_per_day, report.metadata.workdays_per_month
    );
    let process_group = report.metadata.process_group.join(", ");
    let notes = report.metadata.notes.as_deref().unwrap_or("未提供");
    let metadata_rows = [
        ("Windows", report.metadata.windows_version.as_str()),
        ("硬件配置", report.metadata.hardware_profile.as_str()),
        ("内存 (GB)", memory_gb.as_str()),
        ("GPU", report.metadata.gpu_profile.as_str()),
        ("显示配置", report.metadata.display_config.as_str()),
        ("策略", preset.as_str()),
        ("采样间隔 (s)", sample_interval.as_str()),
        ("测量方法", report.metadata.measurement_method.as_str()),
        ("办公时长/月天数", office_schedule.as_str()),
        ("进程组", process_group.as_str()),
        ("备注", notes),
    ];
    for (label, value) in metadata_rows {
        let _ = writeln!(out, "| {label} | {} |", md_cell(value));
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "## 无采集基线");
    let _ = writeln!(out);
    if let Some(baseline) = &report.baseline {
        write_summary_table(&mut out, baseline);
    } else {
        let _ = writeln!(out, "未实测：未提供无采集基线，扩展增量保持为空。");
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "## 扩展增量与按需峰值");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| 场景 | 扩展均值增量 (MB) | 扩展峰值增量 (MB) | 按需峰值 (MB) | 提交净增 (MB) | 提交趋势 (MB/h) | 卡顿均值 (%) | 卡顿峰值 (%) |"
    );
    let _ = writeln!(out, "|---|---:|---:|---:|---:|---:|---:|---:|");
    for scenario in &report.scenarios {
        let s = &scenario.stats;
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {:.2} | {} | {} | {} |",
            md_cell(&scenario.name),
            opt_num(scenario.extension_mean_delta_mb),
            opt_num(scenario.extension_peak_delta_mb),
            opt_num(s.on_demand_peak_mb),
            s.commit_net_growth_mb,
            opt_num(s.commit_slope_mb_per_hour),
            opt_num(s.frame_jank_mean_pct),
            opt_num(s.frame_jank_peak_pct),
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "## 场景明细");
    for scenario in &report.scenarios {
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "### {} (`{}`)",
            md_cell(&scenario.name),
            scenario.kind.as_str()
        );
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "- 自动预算结果：{}",
            if scenario.passed {
                "通过"
            } else {
                "未达标"
            }
        );
        write_summary_table(&mut out, &scenario.stats);
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "## 月增预算与存储分解");
    let _ = writeln!(out);
    if let Some(storage) = &report.storage {
        let _ = writeln!(out, "- 存储画像：{}", md_cell(&storage.profile_name));
        let _ = writeln!(out, "- 月工作日：{}", storage.workdays_per_month);
        let _ = writeln!(
            out,
            "- 日增量（字节）：图像 {}；索引 {}；元数据 {}；备份 {}；其他 {}",
            storage.daily.images_bytes,
            storage.daily.index_bytes,
            storage.daily.metadata_bytes,
            storage.daily.backup_bytes,
            storage.daily.other_bytes
        );
        let _ = writeln!(
            out,
            "- 月增量（字节）：图像 {}；索引 {}；元数据 {}；备份 {}；其他 {}",
            storage.monthly.images_bytes,
            storage.monthly.index_bytes,
            storage.monthly.metadata_bytes,
            storage.monthly.backup_bytes,
            storage.monthly.other_bytes
        );
        let _ = writeln!(
            out,
            "- 月合计：{} bytes；预算：{} bytes；{}",
            storage.total_monthly_bytes,
            storage.budget_bytes,
            if storage.within_budget {
                "通过"
            } else {
                "未达标"
            }
        );
    } else {
        let _ = writeln!(
            out,
            "存储画像分解：未实测（未提供 `storage` 规划画像）；场景磁盘写入仍按采样折算月增。"
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "## 自动预算检查");
    let _ = writeln!(out);
    let _ = writeln!(out, "| 范围 | 指标 | 观测值 | 上限 | 单位 | 结果 | 说明 |");
    let _ = writeln!(out, "|---|---|---:|---:|---|---|---|");
    for check in &report.checks {
        let observed = if check.observed < 0.0 {
            "未实测".to_owned()
        } else {
            format!("{:.2}", check.observed)
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} | {:.2} | {} | {} | {} |",
            md_cell(&check.scope),
            md_cell(&check.metric),
            observed,
            check.limit,
            md_cell(&check.unit),
            if check.passed { "通过" } else { "未达标" },
            md_cell(&check.detail)
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "## 警告");
    let _ = writeln!(out);
    if report.warnings.is_empty() {
        let _ = writeln!(out, "无。");
    } else {
        for warning in &report.warnings {
            let _ = writeln!(out, "- {}", md_cell(warning));
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "## 限制与未实测项");
    let _ = writeln!(out);
    if report.limitations.is_empty() {
        let _ = writeln!(out, "无附加限制。");
    } else {
        for limitation in &report.limitations {
            let _ = writeln!(out, "- {}", md_cell(limitation));
        }
    }
    out
}

fn origin_label(origin: DataOrigin) -> &'static str {
    match origin {
        DataOrigin::Synthetic => "合成数据，仅用于验证计算，非真实硬件实测",
        DataOrigin::AutomatedHarness => "自动化采集，仍需环境证据核验",
        DataOrigin::ManualCollected => "人工采集，仍需独立核验",
    }
}

fn write_summary_table(out: &mut String, stats: &SummaryStats) {
    let _ = writeln!(out, "| 指标 | 值 |");
    let _ = writeln!(out, "|---|---:|");
    let rows = [
        ("样本数", stats.sample_count.to_string()),
        ("时长 (s)", format!("{:.2}", stats.duration_seconds)),
        (
            "私有 WS 均值 (MB)",
            format!("{:.2}", stats.private_ws_mean_mb),
        ),
        (
            "私有 WS 峰值 (MB)",
            format!("{:.2}", stats.private_ws_peak_mb),
        ),
        ("CPU 均值 (%)", format!("{:.2}", stats.cpu_mean_pct)),
        ("CPU 峰值 (%)", format!("{:.2}", stats.cpu_peak_pct)),
        ("GPU 均值 (%)", opt_num(stats.gpu_mean_pct)),
        ("GPU 峰值 (%)", opt_num(stats.gpu_peak_pct)),
        (
            "GPU 样本覆盖 (%)",
            format!("{:.1}", stats.gpu_sample_coverage_pct),
        ),
        ("提交均值 (MB)", format!("{:.2}", stats.commit_mean_mb)),
        ("提交首值 (MB)", format!("{:.2}", stats.commit_first_mb)),
        ("提交末值 (MB)", format!("{:.2}", stats.commit_last_mb)),
        (
            "提交净增 (MB)",
            format!("{:.2}", stats.commit_net_growth_mb),
        ),
        ("提交趋势 (MB/h)", opt_num(stats.commit_slope_mb_per_hour)),
        (
            "磁盘写入合计 (bytes)",
            stats.disk_write_total_bytes.to_string(),
        ),
        (
            "磁盘写入速率 (bytes/h)",
            opt_num(stats.disk_write_bytes_per_hour),
        ),
        (
            "月增折算 (bytes)",
            opt_num(stats.monthly_projected_disk_bytes),
        ),
        ("卡顿均值 (%)", opt_num(stats.frame_jank_mean_pct)),
        ("卡顿峰值 (%)", opt_num(stats.frame_jank_peak_pct)),
        ("按需峰值 (MB)", opt_num(stats.on_demand_peak_mb)),
    ];
    for (label, value) in rows {
        let _ = writeln!(out, "| {label} | {value} |");
    }
}
