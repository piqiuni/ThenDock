use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use thendock_resource::{BenchmarkReport, ResourceBudgets};

fn temp_root(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "thendock-resource-cli-{label}-{}-{nanos}",
        std::process::id()
    ))
}

fn synthetic_dataset() -> &'static str {
    r#"{
  "schema_version": 1,
  "metadata": {
    "report_title": "Synthetic CLI fixture - not a measurement",
    "data_origin": "synthetic",
    "windows_version": "synthetic-windows-11",
    "hardware_profile": "synthetic placeholder",
    "memory_gb": 16,
    "gpu_profile": "synthetic GPU placeholder",
    "policy": "balanced",
    "display_config": "synthetic single display",
    "sample_interval_secs": 60,
    "measurement_method": "synthetic deterministic samples",
    "office_hours_per_day": 8.0,
    "workdays_per_month": 22.0,
    "process_group": ["synthetic-process"]
  },
  "baseline": [
    {"timestamp":"2026-12-20T09:00:00Z","private_working_set_mb":80.0,"cpu_pct":0.02,"gpu_pct":0.0,"commit_mb":40.0,"disk_write_bytes":0,"frame_jank_pct":0.0},
    {"timestamp":"2026-12-20T10:00:00Z","private_working_set_mb":82.0,"cpu_pct":0.03,"gpu_pct":0.0,"commit_mb":40.0,"disk_write_bytes":0,"frame_jank_pct":0.0}
  ],
  "runs": [
    {
      "name": "synthetic single screen",
      "kind": "single_screen",
      "samples": [
        {"timestamp":"2026-12-20T09:00:00Z","private_working_set_mb":110.0,"cpu_pct":0.4,"gpu_pct":0.1,"commit_mb":50.0,"disk_write_bytes":5000000,"frame_jank_pct":0.5},
        {"timestamp":"2026-12-20T10:00:00Z","private_working_set_mb":120.0,"cpu_pct":0.6,"gpu_pct":0.2,"commit_mb":54.0,"disk_write_bytes":5000000,"frame_jank_pct":1.0}
      ]
    }
  ]
}"#
}

#[test]
fn cli_writes_json_and_markdown_reports_from_synthetic_dataset() {
    let root = temp_root("files");
    fs::create_dir_all(&root).unwrap();
    let input = root.join("dataset.json");
    fs::write(&input, synthetic_dataset()).unwrap();
    let output = root.join("nested").join("report.json");
    let markdown = root.join("nested").join("report.md");
    let result = Command::new(env!("CARGO_BIN_EXE_thendock-resource-report"))
        .arg("--input")
        .arg(&input)
        .arg("--preset")
        .arg("balanced")
        .arg("--output")
        .arg(&output)
        .arg("--markdown")
        .arg(&markdown)
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert!(result.stdout.is_empty());
    let json_text = fs::read_to_string(&output).unwrap();
    let report: BenchmarkReport = serde_json::from_str(&json_text).unwrap();
    assert!(report.passed);
    assert_eq!(report.scenarios.len(), 1);
    assert_eq!(report.metadata.data_origin.label(), "synthetic");
    let markdown_text = fs::read_to_string(&markdown).unwrap();
    assert!(markdown_text.contains("合成数据"));
    assert!(markdown_text.contains("未实测"));
    assert!(markdown_text.contains("扩展增量与按需峰值"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cli_custom_budgets_can_fail_without_suppressing_report_output() {
    let root = temp_root("custom");
    fs::create_dir_all(&root).unwrap();
    let input = root.join("dataset.json");
    fs::write(&input, synthetic_dataset()).unwrap();
    let mut budgets = ResourceBudgets::balanced();
    budgets.memory_mb = 100;
    let budget_path = root.join("budgets.json");
    fs::write(&budget_path, serde_json::to_vec(&budgets).unwrap()).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_thendock-resource-report"))
        .args(["--input"])
        .arg(&input)
        .args(["--preset", "custom", "--budgets"])
        .arg(&budget_path)
        .args(["--markdown", "-", "--fail-on-budget"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(3));
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(stdout.contains("未达标"));
    assert!(stdout.contains("private_working_set_peak"));
    let _ = fs::remove_dir_all(root);
}
