# `thendock-terminal-office`

Issue #8 的终端与 Office 恢复适配器，实现 `thendock-core::RestoreAdapter`。

## 安全边界

- `preview` 只调用注入的 `FileProbe` / `AppProbe` 并生成 `RestorePlanItem`，不启动进程、不打开文档、不修改文件。
- `execute` 由已确认的计划驱动；本 crate 的 `execute_confirmed` 会拒绝未出现在 `approved_item_ids` 的项目，并隔离每项错误，单项失败不会阻断其余项目。
- 所有启动都使用 `ProcessLauncher` 的程序 + 参数数组；`SystemProcessLauncher` 只调用 `std::process::Command`，没有 shell 字符串插值。
- 终端适配器只保存工作目录、shell 标识和远程目标元数据，不保存或重放命令、密码、token 等凭据。检测到凭据样式的远程目标时会隐藏该值。
- 远程目标在预览中固定为 `ViewOnly`；即使被确认，`execute` 也返回 `Skipped`，不会自动重连或启动本地 shell。
- Office 只向应用传递当前文档路径，不写入、不覆盖、不回滚。版本不一致或无法核对时仍默认打开当前版本，并在 `VersionDiff` 中说明。
- Office 套件身份分为 `microsoft` 与 `wps`。适配器首次有效预览会绑定套件、可执行文件和可执行文件版本；后续探测返回不同套件、未知套件、与声明套件不符的可执行文件或变化后的版本时拒绝执行，避免同一文档被另一个套件接管。
- Windows 系统的 Office 位置恢复把启动 pid 与立即捕获的进程创建时间绑定为同一身份，并要求套件目录、可执行文件版本和完整文档路径一致。普通 single-instance handoff 仅在启动前严格读回证明目标文档未打开、服务器组件和进程身份唯一且没有歧义时允许；否则不附着预存窗口。它从不创建第二个 Office 应用、打开第二份文档或修改正文。多进程、同名文档或多份匹配文档会保守降级。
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

## Office 套件选择

`THENDOCK_OFFICE_SUITE` 是唯一公开的套件选择契约，值为 `auto`、`microsoft` 或 `wps`（大小写不敏感，首尾空白忽略）：

- 未设置或空值等价于默认 `auto`；`auto` 始终优先发现并选择 Microsoft Office，只有 Microsoft 不可用时才回退 WPS，因此保留现有 Microsoft 行为。
- `microsoft` 只查找 `WINWORD.EXE`、`EXCEL.EXE`、`POWERPNT.EXE`，不会以 WPS 兼容 ProgID 或可执行文件回退。
- `wps` 只查找 `wps.exe`、`et.exe`、`wpp.exe`，即使同一主机已安装 Microsoft Office 也强制选 WPS；缺失时保持 `Unavailable`，不会回退 Microsoft。
- 其他值在探测阶段返回明确错误，恢复预览 fail-closed 为不可用。一次运行中 Office 适配器首次有效预览后锁定已选套件；改变环境选择需重启 ThenDock，而不是让同一计划跨套件执行。

Windows 下的套件发现顺序为：

1. `App Paths` 注册项（含 `ksolaunch.exe` 时只解析到其相邻 `office6` 内的目标可执行文件）；
2. WPS 的 `KWPS.Application` / `KET.Application` / `KWPP.Application` 的 `CLSID` → `LocalServer32`；
3. `ProgramW6432`、`ProgramFiles`、`ProgramFiles(x86)`、`LOCALAPPDATA` 下的公开 `Kingsoft/WPS Office/<version>/office6` 候选，版本目录按自然版本号降序；
4. `PATH`。不依赖单个硬编码用户目录。

WPS 版本只使用可执行文件的 Windows file version，不回退 Microsoft Click-to-Run 注册表版本。预览状态会同时显示 `Microsoft Office` / `WPS Office`、具体应用、版本与版本来源。

## 能力矩阵

下表描述当前代码可声明的能力；“搜索”仅覆盖结构化元数据，不包含文档正文或终端命令正文。

| 适配器 | record | search | reopen | locate | 说明 |
|---|---|---|---|---|---|
| PowerShell | Supported | Supported | Supported | Supported | 本地目录打开；含远程目标时该项降级为 ViewOnly |
| Windows Terminal | Supported | Supported | Supported | Supported | `wt.exe -d <cwd>`；含远程目标时该项降级为 ViewOnly |
| Word | Supported | Partial | Supported | 由 restorer 决定 | Microsoft Word 与 WPS Writer 分别绑定套件、可执行文件版本和启动 pid；只有页、段落/偏移与滚动字段的快照读回全部匹配才声明定位成功 |
| Excel | Supported | Partial | Supported | 由 restorer 决定 | Microsoft Excel 与 WPS Spreadsheets 分别绑定套件、可执行文件版本和启动 pid；独立核对活动工作簿、工作表和 A1 单元格 |
| PowerPoint | Supported | Partial | Supported | 由 restorer 决定 | Microsoft PowerPoint 与 WPS Presentation 分别绑定套件、可执行文件版本和启动 pid；独立核对活动演示文稿和 slide 序号 |

`locate=Unsupported/Unknown/ViewOnly` 时，预览会给出 `Degraded:` 原因，执行后仍可打开当前文档但 `verified=false`。若 restorer 执行失败，结果为 `Failed`、`verified=false`，消息明确标记 `Partial restore`；若 restorer 返回未经验证的结果，也不会声称位置已验证。

## 实测与验证状态

- 合成环境验证（已通过）：`cargo test -p thendock-terminal-office`。全部使用临时目录与 fake launcher/probe/restorer，不读取真实 Office 文档，不启动真实应用。
- 只读 Windows 版本探测（2026-12-20 在本开发机执行 `cargo run -p thendock-terminal-office --example probe_capabilities`）：
  - PowerShell `7.6.11.500`
  - Windows Terminal `1.25.2611.9001`
  - Word / Excel / PowerPoint `16.0.17932.21222`
  - 版本来源均为 `windows_file_version`。这些版本是可变的观测值，可用同一命令重新探测。
- 真实应用启动与位置恢复（待人工/实机验证）：自动测试未打开真实终端窗口、Microsoft Office、WPS 或真实桌面。Windows 生产构造器接入 `SystemOfficePositionRestorer`，能力仍保守声明为 `Partial`；固定、非交互的 Windows PowerShell COM 辅助脚本按套件选择 Microsoft ProgID 或 `KWPS.Application` / `KET.Application` / `KWPP.Application`，严格枚举运行对象表。直接路径要求 pid 与创建时间匹配；single-instance handoff 还要求启动前得到 `KnownClosed`、服务器可执行文件目录/组件版本/进程创建时间/完整文档路径唯一且没有歧义。脚本不创建 Office/WPS 实例、不打开新文档、不保存或修改正文，路径、位置、版本、pid 与创建时间只经环境变量传入固定脚本。
- Word 会在修改前确认活动文档就是唯一目标，并在全部设置完成后重新核对活动文档、选择区页码、段落起点、字符选择边界与滚动百分比；Excel 重新读取活动工作簿、工作表和单元格；PowerPoint 重新读取活动演示文稿和 slide。任何字段缺失、越界、身份不符或读回不一致都返回固定状态码且 `verified=false`。
- 真实 Microsoft Office 与 WPS 的工作簿内 sheet/cell、阅读位置以及 slide/page 仍需按获准的专用桌面步骤分别按组件和确切版本实测；合成测试覆盖套件选择、Microsoft 保持、auto 回退、缺失 WPS、错误/变更套件、精确启动、一次确认、pid/创建时间绑定、直接与 handoff 解析、轮询竞态、多窗口、逐字段读回及保守降级，不构成真实 GUI 验收。
- 辅助脚本源码位于 `src/office_position_helper.ps1`，由 `include_str!` 编译进固定 Rust 程序；合成契约脚本 `tests/office_position_helper_contract.ps1` 注入假候选对象和进程快照，覆盖 `Resolve-UniqueOfficeTarget` 的成功、歧义、消失与复用、迟到打开、超时和 handoff，不调用真实 COM 应用。
- 同一契约还直接验证真实 `Get-ProcessSnapshotForTarget`：同名进程并存时保留请求 pid 的创建时间；启动进程退出而同名服务器仍存活时返回缺失创建时间，不能把服务器身份误记到启动 pid。测试只创建并清理隔离的 PowerShell 子进程，不启动 Office/WPS。

## 快速用法

```rust
use std::sync::Arc;

use chrono::Utc;
use thendock_core::{RestoreAdapter, RestoreConfirmation};
use thendock_terminal_office::{
    build_terminal_observation, execute_confirmed, preview_plan, PowerShellAdapter,
    SystemAppProbe, SystemFileProbe, SystemOfficePositionRestorer, SystemProcessLauncher,
    TerminalApp, TerminalObservationSpec, WordAdapter,
};

let launcher = Arc::new(SystemProcessLauncher);
let files = Arc::new(SystemFileProbe);
let apps = Arc::new(SystemAppProbe);
let powershell = PowerShellAdapter::new(launcher.clone(), files.clone(), apps.clone());
let word = WordAdapter::new(
    launcher.clone(),
    files.clone(),
    apps.clone(),
    Arc::new(SystemOfficePositionRestorer::new()),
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

- Windows COM 位置恢复是保守的最佳努力实现：直接路径只接受 pid 与创建时间一致的目标；handoff 只接受启动前严格证明目标未打开、服务器套件目录、版本、pid/创建时间、完整路径和打开文档均唯一的目标。受保护视图、多个窗口或实例、未注册对象、身份不明、没有可用 Windows PowerShell、WPS 不提供该组件/版本的兼容读回，或无法读回任一请求字段时返回未验证/降级，不会创建第二个应用或修改文档。真实 WPS Writer/Spreadsheets/Presentation 与 Microsoft Word/Excel/PowerPoint 须按组件和确切版本分别记录。
- `SystemFileProbe` 默认不读取文档内容计算 hash；需要 hash 场景可注入带 `content_hash` 的 `FileProbe` 实现。
- Windows Terminal 的 `wt.exe` 若只暴露 0.0.0.0 的执行别名版本，视为未知版本。
- `verify` 返回适配器记录的执行/核验结果，不启动或修改真实应用来重复核验。
