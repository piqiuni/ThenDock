# ThenDock Beta Windows 打包与验证

本目录提供可复现的 Windows 打包输入、脱敏报告模板、实测采集/转换工具、干净环境草稿清单和真实环境能力矩阵。当前工作树新增脚本已做短时合成进程冒烟；**真实 ThenDock 硬件、连续 8 小时、干净 Windows 11 安装和第三方应用能力均未实测，不得标记为达标**。

## 产物

- `capability-matrix.md`：各 Beta 应用与运行场景的证据状态；未提供真实证据的单元格统一标为“未实测（未达标）”。
- `report-template.md`：人工与自动共用的脱敏报告骨架；未知值必须保留“未实测”。
- `benchmark-dataset-template.json`：仅用于验证报告管线的合成失败夹具。它故意超过预算，不包含真实硬件、用户路径或工作记录。
- `acceptance-harness.md`：Windows 采集、转换、已实测判定、代理指标与隐私边界说明。
- `clean-windows11-acceptance-checklist.md`：干净 Windows 11 安装/启动/退出/卸载人工清单；所有结果仍为“未实测”。
- `scripts/measure-windows-beta.ps1`、`scripts/convert-windows-beta-measurement.ps1`：进程树采集脱敏 JSON 与 `BenchmarkDataset` 转换。
- `scripts/check-windows11-beta-acceptance.ps1`：安装包哈希、进程状态、卸载残留与系统预检（只做被动检查）。
- `scripts/windows-beta-common.ps1`、`scripts/test-windows-beta-acceptance-harness.ps1`：共享写前校验与短时合成进程冒烟。

## 可复现打包

在仓库根目录运行：

```powershell
pwsh -NoProfile -File scripts/build-windows-beta.ps1
```

脚本会检查 Git 工作树（除非显式使用 `-AllowDirty`）、运行格式与测试检查、使用 `--locked` 构建当前 Windows 架构、重映射编译路径、生成 `BUILD-INFO.json` 与 SHA-256 清单，并以固定时间戳写出 zip 和 `.sha256` 文件。默认输出到 `dist/`（已被 `.gitignore` 忽略）。

复现构建需要相同的 Git commit、Rust 工具链（`rustc -vV` 会记入 `BUILD-INFO.json`）和锁定依赖。发布包只包含报告工具、许可证、模板与能力矩阵；不代表完整产品安装器或干净机器验收已经完成。实测采集与干净环境验收脚本位于仓库 `scripts/`，当前 zip 不含这些长时/被动检查工具。

## 报告命令

从合成模板生成 JSON 与 Markdown：

```powershell
cargo run --locked -p thendock-resource --bin thendock-resource-report -- `
  --input packaging/windows-beta/benchmark-dataset-template.json `
  --preset balanced `
  --output dist/template-report.json `
  --markdown dist/template-report.md
```

自定义预算使用 `ResourceBudgets` JSON：

```powershell
thendock-resource-report --input samples.json --preset custom --budgets budgets.json --markdown report.md
```

采集真实数据前，先读 `report-template.md`：所有缺失字段标为“未实测”，已知超限标为“未达标”。合成数据即使全部预算检查通过，也只能证明计算逻辑，不能写成真实硬件达标。

## 实测采集与短时冒烟

完整采集、字段映射、未知值判定和隐私边界见 `acceptance-harness.md`。先跑短时合成进程冒烟，不执行 8 小时：

```powershell
pwsh -NoProfile -File scripts/test-windows-beta-acceptance-harness.ps1 `
  -OutputDirectory dist/acceptance-smoke
```

真实测量以 `measure-windows-beta.ps1` 分别采集无采集基线与采集阶段，再由 `convert-windows-beta-measurement.ps1` 转成 `BenchmarkDataset` 交给现有报告 CLI。请求 8 小时时脚本按首尾样本跨度实跑，不缩短冒充完成；本轮未执行 8 小时。

## 干净 Windows 11 验收

先读 `clean-windows11-acceptance-checklist.md`。`check-windows11-beta-acceptance.ps1` 只做被动预检、哈希、进程观测与卸载残留检查，固定输出 `clean_windows11_acceptance_claimed=false`。本工作树未在干净 Windows 11 镜像执行安装、启动、退出或卸载实测。
