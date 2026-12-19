# `thendock-terminal-office`

Issue #8 的终端与 Office 恢复适配器，实现 `thendock-core::RestoreAdapter`。

## 安全边界

- `preview` 只调用注入的 `FileProbe` / `AppProbe` 并生成 `RestorePlanItem`，不启动进程、不打开文档、不修改文件。
- `execute` 由已确认的计划驱动；本 crate 的 `execute_confirmed` 会拒绝未出现在 `approved_item_ids` 的项目，并隔离每项错误，单项失败不会阻断其余项目。
- 所有启动都使用 `ProcessLauncher` 的程序 + 参数数组；`SystemProcessLauncher` 只调用 `std::process::Command`，没有 shell 字符串插值。
- 终端适配器只保存工作目录、shell 标识和远程目标元数据，不保存或重放命令、密码、token 等凭据。检测到凭据样式的远程目标时会隐藏该值。
- 远程目标在预览中固定为 `ViewOnly`；即使被确认，`execute` 也返回 `Skipped`，不会自动重连或启动本地 shell。
- Office 只向应用传递当前文档路径，不写入、不覆盖、不回滚。版本不一致或无法核对时仍默认打开当前版本，并在 `VersionDiff` 中说明。
- 取消（未确认）或计划 ID 不匹配时不会调用任何 launcher。

## 适配器与目标格式

| 适配器 ID | `SourceKind` | 目标 `kind` | 主要字段 |
|---|---|---|---|
| `powershell` | `terminal` | `directory` / `local_workspace` / `workspace` | cwd、shell、`remote_target` |
| `windows-terminal` | `terminal` | 同上 | cwd、shell、`remote_target` |
| `word` | `office` | `office_document` | 文档路径、Word 阅读位置 |
| `excel` | `office` | `office_document` | 工作簿路径、sheet + cell |
| `powerpoint` | `office` | `office_document` | 演示文稿路径、slide |

终端观察的 `restore_target.value` 为 cwd；同样支持 `metadata.cwd` / `payload.cwd`（或 `working_directory`）回退。远程目标可放在 `restore_target.remote_target`、`metadata.remote_target` 或 `payload.remote_target`。

Office 位置放在 `restore_target.position`（也兼容 `metadata` / `payload` 中的 `position` 或同名字段）。规范 JSON 如下：

```json
{"kind": "reading_position", "page": 2, "paragraph": 5, "offset": 12, "scroll_percent": 40.0}
```

```json
{"sheet": "Budget", "cell": "B7"}
```

```json
{"slide": 3}
```

位置解析接受常见别名：Word 的 `page_number` / `paragraphNumber` / `characterOffset` / `scrollPercent` 及 `reading_position` 嵌套；Excel 的 `worksheet` / `sheet_name` / `activeCell` / `address`；PowerPoint 的 `slide_number` / `slideNumber` / `index` / 纯数字以及嵌套 `slide.number`。Excel cell 会校验 A1 语法与列/行上限；非法位置不会阻止重新打开当前文档，但会明确标记降级。

## 能力矩阵

下表描述当前代码可声明的能力；“搜索”仅覆盖结构化元数据，不包含文档正文或终端命令正文。

| 适配器 | record | search | reopen | locate | 说明 |
|---|---|---|---|---|---|
| PowerShell | Supported | Supported | Supported | Supported | 本地目录打开；含远程目标时该项降级为 ViewOnly |
| Windows Terminal | Supported | Supported | Supported | Supported | `wt.exe -d <cwd>`；含远程目标时该项降级为 ViewOnly |
| Word | Supported | Partial | Supported | 由 restorer 决定 | 默认 `Unsupported`（降级）；注入接口后可 Supported/Partial |
| Excel | Supported | Partial | Supported | 由 restorer 决定 | 验证工作簿存在与 sheet/cell 语法；真实定位取决于 restorer |
| PowerPoint | Supported | Partial | Supported | 由 restorer 决定 | 验证演示文稿存在与 slide 元数据；真实定位取决于 restorer |

`locate=Unsupported/Unknown/ViewOnly` 时，预览会给出 `Degraded:` 原因，执行后仍可打开当前文档但 `verified=false`。若 restorer 执行失败，结果为 `Failed`、`verified=false`，消息明确标记 `Partial restore`；若 restorer 返回未经验证的结果，也不会声称位置已验证。

## 实测与验证状态

- 合成环境验证（已通过）：`cargo test -p thendock-terminal-office`。全部使用临时目录与 fake launcher/probe/restorer，不读取真实 Office 文档，不启动真实应用。
- 只读 Windows 版本探测（2026-12-20 在本开发机执行 `cargo run -p thendock-terminal-office --example probe_capabilities`）：
  - PowerShell `7.6.11.500`
  - Windows Terminal `1.25.2611.9001`
  - Word / Excel / PowerPoint `16.0.17932.21222`
  - 版本来源均为 `windows_file_version`。这些版本是可变的观测值，可用同一命令重新探测。
- 真实应用启动与位置恢复（待人工/实机验证）：自动测试未打开真实终端窗口、Word、Excel 或 PowerPoint 文档。Office 默认使用 `NoOfficePositionRestorer`，因此当前版本如实声明 `locate=Unsupported`；真实 COM/UI Automation 定位接口仍未实现/验收。
- 真实 Office 的工作簿内 sheet/cell 是否存在、阅读位置坐标以及 slide 是否可跳转，只有在接入并实测位置恢复接口后才能声称验证通过；当前预览仅验证文件、版本、位置结构和能力降级。

## 快速用法

```rust
use std::sync::Arc;

use chrono::Utc;
use thendock_core::{RestoreAdapter, RestoreConfirmation};
use thendock_terminal_office::{
    build_terminal_observation, execute_confirmed, preview_plan, NoOfficePositionRestorer,
    PowerShellAdapter, SystemAppProbe, SystemFileProbe, SystemProcessLauncher, TerminalApp,
    TerminalObservationSpec, WordAdapter,
};

let launcher = Arc::new(SystemProcessLauncher);
let files = Arc::new(SystemFileProbe);
let apps = Arc::new(SystemAppProbe);
let powershell = PowerShellAdapter::new(launcher.clone(), files.clone(), apps.clone());
let word = WordAdapter::new(
    launcher.clone(),
    files.clone(),
    apps.clone(),
    Arc::new(NoOfficePositionRestorer),
);
let adapters: Vec<Box<dyn RestoreAdapter>> = vec![
    Box::new(powershell),
    Box::new(word),
];

let observed_at = Utc::now();
let directory = std::env::temp_dir();
let observation = build_terminal_observation(TerminalObservationSpec::new(
    "demo-terminal",
    "device-demo",
    TerminalApp::PowerShell,
    directory,
    observed_at.clone(),
))
.expect("safe synthetic observation");
let plan = preview_plan(
    "plan-demo",
    observed_at.clone(),
    &adapters,
    &[observation],
);
let confirmation = RestoreConfirmation {
    plan_id: plan.id.clone(),
    approved_item_ids: plan.items.iter().map(|item| item.id.clone()).collect(),
    confirmed_at: observed_at,
    second_confirmation: false,
};
let results = execute_confirmed(&plan, &confirmation, &adapters);
```

典型流程：

1. 用 `build_terminal_observation` / `build_office_observation` 从已观测状态生成核心 `Observation`。
2. 把适配器和观察传给 `preview_plan(plan_id, created_at, &adapters, &observations)`，检查逐项 disposition、原因与 `VersionDiff`。
3. 用户确认后构造 `RestoreConfirmation`，调用 `execute_confirmed(&plan, &confirmation, &adapters)`；未确认项不会执行。
4. 调用对应适配器的 `verify(&item)` 获取执行时的核验结果；没有执行记录时返回 `Unknown`。

## 版本比较与降级规则

- `file_metadata_version_evidence` 生成 `kind=file_metadata`、`size=...;mtime_ms=...;hash=...`；hash 只有在 `FileProbe` 提供时才会出现。
- 比较支持 `file_metadata`、`content_hash` / `sha256`、`file_size`、`file_mtime`、`file_version` 以及 JSON 形式的 metadata。历史记录只有 size/mtime 时，不会因为当前多了 hash 而误报变化。
- `VersionDiff.changed=true` 同时表示“发生变更”或“无法证明未变更”（包括缺少历史证据）；无论哪种情况都只打开当前版本，不提供覆盖或回滚。

## 已知限制

- 未实现真实 Office COM / UI Automation restorer；它通过 `OfficePositionRestorer` trait 保留扩展点，默认安全降级。
- `SystemFileProbe` 默认不读取文档内容计算 hash；需要 hash 场景可注入带 `content_hash` 的 `FileProbe` 实现。
- Windows Terminal 的 `wt.exe` 若只暴露 0.0.0.0 的执行别名版本，视为未知版本。
- `verify` 返回适配器记录的执行/核验结果，不启动或修改真实应用来重复核验。
