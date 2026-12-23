# ThenDock Beta Windows 实测采集与验收工具

状态日期：2026-12-21

本目录新增的 PowerShell 7 工具用于真实采集、脱敏转换与被动验收检查。工具存在和短时冒烟通过只证明脚本逻辑可运行；**真实 ThenDock 长时运行、连续 8 小时、真实多屏/办公与干净 Windows 11 安装均未在本轮实测，仍不得标记为达标**。

## 文件

| 文件 | 作用 |
|---|---|
| `scripts/windows-beta-common.ps1` | 写前路径校验、脱敏写入、错误原因码与 JSON 日期保留 |
| `scripts/measure-windows-beta.ps1` | 按 PID/名称采集进程树，输出脱敏 `windows_beta_measurement` JSON |
| `scripts/convert-windows-beta-measurement.ps1` | 把基线与采集 JSON 转成 `BenchmarkDataset` |
| `scripts/measure-module-lifecycle-session.ps1` | 在内存生成一次性 UI 会话，经 stdin 管道启动隔离 UI 并驱动模块测量 |
| `scripts/thendock-runtime-session.ps1` | 校验实例归属并构造带 Bearer/Host/Origin/CSRF 的受控读回客户端 |
| `scripts/check-windows11-beta-acceptance.ps1` | 被动检查安装包哈希、进程状态、卸载残留与系统预检 |
| `scripts/test-windows-beta-acceptance-harness.ps1` | 短时合成进程冒烟；不是 Beta 验收证据 |
| `scripts/verify-windows-beta-package.ps1` | 校验 zip、清单、构建信息和隔离 `doctor`；只输出脱敏结果 |
| `scripts/test-windows-beta-package-verifier.ps1` | 解析全部 PowerShell 并以真实包副本验证正反例 |
| `ci-and-verification.md` | 说明 Windows runner 自动范围与未覆盖的真实验收 |
| `clean-windows11-acceptance-checklist.md` | 干净 Windows 11 安装/启动/退出/卸载人工清单 |

## 运行命令

先测无采集基线，再测采集阶段。脚本不会替你切换 ThenDock 的采集开关：运行 `Baseline` 时由操作者确保采集关闭，运行 `Collection` 时确保采集开启。

```powershell
# 无采集基线（示例时长 600 秒，切勿用短时结果冒充 8 小时）
pwsh -NoProfile -File scripts/measure-windows-beta.ps1 `
  -Stage Baseline -ProcessId 1234 `
  -DurationSeconds 600 -SampleIntervalSeconds 60 `
  -ScenarioName baseline_no_collection `
  -Policy balanced -OutputPath dist/baseline.json

# 连续办公采集（仅真实运行完成时才有效）
pwsh -NoProfile -File scripts/measure-windows-beta.ps1 `
  -Stage Collection -ProcessId 1234 `
  -DurationSeconds 28800 -SampleIntervalSeconds 60 `
  -ScenarioKind eight_hour_office -ScenarioName office_8h `
  -Policy balanced -OutputPath dist/office-8h.json
```

`-ProcessName` 可替代 `-ProcessId`。若同时提供，会合并两类根进程并递归包含当前子进程。`-DurationSeconds` 表示首尾样本跨度下限：脚本在首个采样间隔后取第一点，并持续到样本跨度达到请求值，因此实际墙钟时间至少为请求时长加一个采样间隔与查询开销。请求 8 小时时不会提前结束或用短跑标成完成。

```powershell
# 转换并调用现有报告 CLI
pwsh -NoProfile -File scripts/convert-windows-beta-measurement.ps1 `
  -BaselinePath dist/baseline.json -RunPath dist/office-8h.json `
  -OutputPath dist/dataset.json

cargo run --locked -p thendock-resource --bin thendock-resource-report -- `
  --input dist/dataset.json --preset balanced `
  --output dist/report.json --markdown dist/report.md
```

`-RunPath` 为字符串数组；在已打开的 pwsh 会话中可用 `@('dist/a.json','dist/b.json')` 一次转换多个采集文件（上面的 `pwsh -File` 示例为单文件）。基线、各采集文件的 Windows/硬件/GPU/策略/采样间隔/进程组必须一致，否则转换器拒绝混合数据。

转换器还支持 `-OfficeHoursPerDay`、`-WorkdaysPerMonth` 与安全 ASCII 标签 `-ReportTitle`，用于月增外推和报告元数据。

## Alpha 五场景 8 小时发布门禁

`scripts/check-windows-beta-release.ps1` 是严格候选门禁，不复用单文件转换器对
`display_config` 相等的假设。它要求同一候选包的以下五份独立测量，每份都至少
28800 秒：无采集关键基线（`Stage=Baseline`）、`single_screen`、`dual_screen`、
`rapid_window_switch` 和 `eight_hour_office`。

先构建并验证候选 ZIP；验证器输出可保存为门禁输入：

```powershell
$build = pwsh -NoProfile -File scripts/build-windows-beta.ps1 | ConvertFrom-Json
$zip = $build.archive
$candidateSha = $build.sha256
$revision = $build.git_commit
pwsh -NoProfile -File scripts/verify-windows-beta-package.ps1 `
  -ZipPath $zip -ExpectedGitCommit $revision -ExpectedConfiguration Release |
  Set-Content -LiteralPath dist\package-verification.json -Encoding utf8
```

为已批准专用环境生成一次安全标签的模块配置摘要并保存原始标准 JSON 的内部
受控副本；只把 SHA-256 写入测量文件：

```powershell
$dataDir = '<isolated-temporary-data-dir>'
$exe = '<built-or-extracted-thendock.exe>'
& $exe --data-dir $dataDir modules --json |
  Set-Content -LiteralPath dist\modules-unmeasured.json -Encoding utf8
$moduleSha = (Get-FileHash -LiteralPath dist\modules-unmeasured.json -Algorithm SHA256).Hash.ToLowerInvariant()
```

每个 8 小时窗口共享相同 `-AuthorizedDedicatedEnvironment`、`-CampaignId`、
`-CandidateSha256`、`-CandidateRevision`、`-DeviceAlias` 与
`-ModuleConfigurationSha256`。例如连续办公阶段：

```powershell
pwsh -NoProfile -File scripts/measure-windows-beta.ps1 `
  -Stage Collection -ProcessId 1234 -DurationSeconds 28800 `
  -SampleIntervalSeconds 60 -ScenarioKind eight_hour_office `
  -ScenarioName office_8h_continuous -Policy balanced `
  -OutputPath dist\office-8h.json `
  -AuthorizedDedicatedEnvironment `
  -CampaignId alpha12-lab-01 -CandidateSha256 $candidateSha `
  -CandidateRevision $revision -DeviceAlias approved-lab-device-01 `
  -ModuleConfigurationSha256 $moduleSha
```

其余三次 Collection 把 `ScenarioKind`/`ScenarioName` 改为相应的
`single_screen`、`dual_screen`、`rapid_window_switch`；无采集关键基线使用
`-Stage Baseline -ScenarioKind idle -ScenarioName baseline_no_collection`。不得缩短
任何一段，也不得把同一份数据改标签重复使用。

连续办公窗口开始与结束前后，分别对隔离数据目录及已配置的备份目标做只读字节
计数，把窗口内增量写入从
`packaging/windows-beta/storage-accounting-template.json` 派生的文件。`images_bytes`
来自加密 blob，`index_bytes`/`metadata_bytes` 来自 SQLite、WAL 与派生索引，
`backup_bytes` 来自已配置备份目标，`other_bytes` 明示剩余项。文件中的起止时间
必须与 office 测量首尾样本完全相同；`office_hours_per_day` 与
`workdays_per_month` 是线性外推依据，模板默认 8 小时、22 个工作日。

在已授权且五份完整测量与分类账齐备后运行：

```powershell
pwsh -NoProfile -File scripts/check-windows-beta-release.ps1 `
  -CandidateZipPath $zip -CandidateVerificationPath dist\package-verification.json `
  -BaselinePath dist\baseline-8h.json `
  -RunPath 'dist\single-8h.json,dist\dual-8h.json,dist\rapid-8h.json,dist\office-8h.json' `
  -StorageAccountingPath dist\storage-accounting.json `
  -OutputPath dist\release-gate.json -MarkdownPath dist\release-gate.md `
  -AuthorizedDedicatedEnvironment
```

门禁从原始样本重新计算内存峰值、归一化 CPU/GPU 均值、提交趋势与写盘，不信任
摘要中的汇总值。后台进程树私有工作集峰值须 ≤200 MB；无采集基线 CPU 均值须
≤0.1%，四个采集场景须 ≤1%；上下文的 GPU Engine 利用率代理均值须 ≤1%；分类
月增合计须 ≤5,000,000,000 字节。没有 GPU 覆盖、未知必填指标、样本间隔超限、
候选/设备/模块/策略不一致都失败。退出码：`0` 真正授权通过，`3` 证据失败，
`4` 未授权而阻塞，`2` 输入无效。

`scripts/test-windows-beta-release-gates.ps1` 只生成 `data_origin=synthetic_fixture`
的短测量记录验证正反例，必须得到 `SYNTHETIC_PASS` 且
`real_acceptance_claimed=false`；它不能作为候选包实测证据。真实模式没有
`-AuthorizedDedicatedEnvironment` 时只写 `BLOCKED`，不会读取或汇总场景。

短时冒烟只运行合成进程并调用现有报告 CLI：

```powershell
pwsh -NoProfile -File scripts/test-windows-beta-acceptance-harness.ps1 `
  -OutputDirectory dist/acceptance-smoke
```

冒烟通常需约 1–2 分钟（取决于 WMI 冷启动，首次 Cargo 构建另计），输出只位于指定目录，产物标记 `not_acceptance_evidence=true`。

逐模块启停和资源回落使用同一采样器，但必须先获得单独授权，并只在专用的
Windows 测试桌面运行。下面的受信任父进程会生成本轮一次性会话，只经 stdin
管道分别交给隔离 UI 与测量子进程；它不授予记录同意或管理权限。临时数据目录须
事先准备好合成的显式同意，以及所选 `AgentId` 的 `manage,search_metadata` 授权：

```powershell
pwsh -NoProfile -File scripts/measure-module-lifecycle-session.ps1 `
  -AuthorizedDedicatedEnvironment `
  -ThendockExe C:\isolated\thendock.exe `
  -DataDir C:\isolated\temp-data `
  -OutputDirectory C:\isolated\module-evidence `
  -AgentId module-measurement `
  -OwnershipDiagnosticSamples 3 `
  -OwnershipDiagnosticIntervalMilliseconds 125
```

启动器校验显式授权、临时数据目录、可执行文件、回环 ReadyFile、根进程和监听端口
归属。临时数据目录必须存在，且自身及到 Windows 临时根之间的父链不得经过重解析点；
输出目录只做不创建的绝对路径校验，直到下层确认认证、记录同意和运行时均有效后才
创建。会话不进入参数、文件、URL、环境变量、报告或输出日志。下层
`scripts/measure-module-lifecycle.ps1` 必须带 `-SessionStdin`，从受控管道读取会话，
再用带 Bearer、精确 Host/Origin 与 CSRF 头的持久连接读取运行时、生效模块和捕获
缓冲字段。匿名、错误、过期及串实例请求必须失败且不产生配置副作用；关闭时优先调用
受鉴权的 `/api/window/close`，否则只终止本轮拥有的 UI 进程树。

任何数据读取或模块切换前，脚本还检查已有记录同意。它逐个切换目标模块并记录
`closed_baseline`、`enabled`、`stable`、`disabled`、`repeat_cycle_active` 与
`repeat_cycle_closed`，最后在 `finally` 中恢复原配置。报告区分
`activated_and_returned`、`returned_without_observable_resident_delta` 和
`not_returned`；未回落项给出内存、线程、句柄、监听或缓冲的具体原因。脚本
不授予同意，也不应指向个人数据目录。两个测量脚本共用同一进程树归属规则：
显式排除并透明记录 Windows 控制台宿主 `conhost.exe` 与 `OpenConsole.exe`，
保留 ThenDock 自身的 worker 子进程（例如 OCR worker）和显式选定的根进程；
内存、线程、句柄阈值及关闭判定均不变。

同一 48 阶段中，持久诊断 sidecar 会在每个原始严格阶段开始前收到请求，并在原有
阶段窗口内并发生成 `ownership_identity_snapshot`。阶段结束时不等待未完成响应，
而是将其记为 unavailable 并结束该 sidecar；不会增加阶段间等待。该字段只包含
安全的状态、样本数和通用 OS 类型计数；原始线程 TID/启动时间、句柄值、对象地址与
进程创建身份仅在内存中用于比较，不进入 JSON。模块汇总的
`ownership_diagnostic` 对比关闭基线、启用、首次关闭和重复关闭，可给出
`persistent_new_identity_after_repeat_close`、
`new_identity_cleared_after_repeat_close` 或
`aggregate_difference_without_stable_new_identity` 等结论；身份快照缺样时为
`ownership_diagnostic_incomplete`，不得解释为资源已释放。

报告的 `strict_aggregate_gate` 是唯一权威生命周期门禁，记录实际/要求阶段数与
未回落模块，并固定 `diagnostic_can_override=false`。分项身份诊断用于回答
“观察到的是稳定新对象，还是瞬时/无法归属的计数差”，不能把严格聚合 FAIL
改写成 PASS；真实授权运行仍须同时给出严格门禁结论。

句柄类型映射会在 sidecar 中短暂调用 `DuplicateHandle` 以增加临时对象引用，
每个副本均在快照返回前关闭；不查询或输出对象名称/路径。系统级句柄缓冲区最大
64 MiB、最多处理 1,000,000 条句柄记录、类型探测最多 64 次，超限只让分项诊断
降级为 unavailable，不改变严格采样或门禁。

隔离合成回归不启动真实运行时，也不采集桌面：

```powershell
pwsh -NoProfile -File scripts/test-module-lifecycle.ps1
```

该测试用生产 `thendock.exe ui --no-runtime` 覆盖匿名 `401 session_required`、
正确会话读回、错误/过期/串实例拒绝、无配置副作用、凭据不落参数/文件/URL/日志，
以及捕获缓冲响应契约。它不能作为 #31 当前候选的实机通过证据。

## 原始 JSON 字段

顶层包含 `schema_version`、`kind`、`data_origin: automated_harness`、`authorized_dedicated_environment`、`campaign`、`stage`、`scenario`、`policy`、`status`、`requested_duration_seconds`、`sample_interval_seconds`、`wall_duration_seconds`、`measured_span_seconds`、`timing_complete`、`max_sample_gap_seconds`、`max_sample_jitter_ms`、`target`、`environment`、`summary`、`samples`、`limitations`。`campaign` 在使用发布门禁时包含同一 `authorization_campaign_id`、`candidate_sha256`、`candidate_revision`、`device_alias` 与 `module_configuration_sha256`；只提供部分字段或未带显式授权开关会在采集前被拒绝。

每个样本字段：

| 采集字段 | 含义 | 转成 `BenchmarkDataset` |
|---|---|---|
| `timestamp` | UTC RFC3339 采样时刻，严格递增 | `timestamp` |
| `private_working_set_mb` | 当前观察到的进程树私有工作集合计 MB | `private_working_set_mb` |
| `commit_mb` | 进程树私有提交字节合计 MB | `commit_mb` |
| `cpu_pct` | 区间 CPU 时间除以墙钟与逻辑处理器数，0–100% | `cpu_pct` |
| `gpu_pct` | 进程树 GPU Engine 利用率合计代理，封顶 100%；不可用为 `null` | 有值才写入 `gpu_pct` |
| `gpu_engine_utilization_sum_pct` | 封顶前原始合计，仅用于审计 | 不写入 |
| `disk_write_bytes_delta` | 本采样区间进程树写入 I/O 增量字节 | `disk_write_bytes` |
| `ui_unresponsive_pct` | 有主窗口进程中 `Get-Process.Responding=false` 的比例；无窗口为 `null` | 有值才写入 `frame_jank_pct` |
| `sample_jitter_ms` | 采样相对计划时刻的延迟 | 不写入 |
| `metric_status` | 每项为 `measured` 或 `unknown:<reason>` | 转换器按规则拒绝或略过可选项 |

`summary.metrics` 保存覆盖率和统计值，均值/峰值在无已知样本时为 `null`。`gpu_pct`、`ui_unresponsive_pct` 是可选指标；删去它们会生成报告中的 GPU/卡顿“未实测”告警，而不是 0。`on_demand_working_set_mb` 在数据集 schema 中可选，但本采集器未单独测按需任务峰值，不会伪造该值。

`target` 另含 `excluded_os_host_process_count_start` 和
`excluded_os_host_process_names`，用于说明从产品归属中排除了哪些系统控制台
宿主；模块生命周期报告的每个观察项则以 `excluded_os_host_process_count` 与
`excluded_os_host_processes` 记录同一归属信息。它们不是业务进程，也不降低任何
资源阈值。Windows 首次创建进程/管道时懒加载的三个系统缓存句柄由 UI/tray
启动时的无数据内部 prewarm 在模块基线前初始化；OCR 启停与重复循环仍按零线程、
零句柄容差检查。即使在本地临时隔离探针中仍然观察到首个 `disabled` 阶段的
瞬时句柄波动，因此不能用放宽阈值替代安静的专用 Windows 桌面复测。

## 未知、失败与未达标判定

- 计数器失败、权限不足、进程退出、新进程跨采样间隙或样本不足时，字段保持 `null`，并附 `unknown:<reason>`；不得补 0。
- `collection_complete=true` 要求：至少 2 个样本；实测跨度达到请求值；相邻样本间隔不超过 `max(5s, 1.25 × 采样间隔 + 2s)`；私有工作集、提交内存、CPU、磁盘增量在所有样本均为已知；目标进程未丢失。
- GPU/UI 代理缺失不阻断原始 JSON 转换，状态为 `completed_with_unknowns`；报告会把对应预算项判为未实测并未通过。
- 转换器遇到必填指标 `null`、样本不足或非递增时间戳时拒绝生成数据集。`eight_hour_office` 必须是 `Collection`、请求时长不少于 28800 秒、实际样本跨度不少于 28800 秒且 `timing_complete=true`。
- 采集脚本退出码：`0` 采集完整（可含可选未知）；`3` 未完成/目标丢失/必填未知；`2` 参数或路径无效。转换脚本退出码：`0` 成功；`3` 数据未完成或 8 小时条件不满足；`2` 格式、元数据或路径错误。
- 报告工具 `passed=true` 只表示给定预算检查通过，不等于 Beta 整体验收；干净安装、真实应用能力与人工证据仍须单独取证。

## 代理指标与限制

- 进程树由 Win32 Toolhelp 原生快照及其父子关系构建；内存、提交与 CPU 来自按当前目标树 PID 过滤的 `Win32_PerfRawData_PerfProc_Process`（首次选择目标时使用全量查询，随后仍发现匹配名称的根与全部新子进程）。过滤只读取实现测量所需行，不改变样本间隔、完整性门限或任何预算阈值。进程树变化时跨间隙无法精确归属的 CPU/写入 I/O 标为未知。`conhost.exe`/`OpenConsole.exe` 系统控制台宿主不计入产品树，并在目标或观察项字段中透明列出。
- GPU 使用匹配进程树的 `Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine` 利用率合计并封顶 100%；更新或不可用时为未知，不是驱动级独占显存指标。
- 卡顿字段是“交互主窗口未响应样本比例”代理，`sample_jitter_ms` 另记采集调度延迟；两者都不是帧同步或显示帧节奏测量。
- 磁盘增量是采样瞬间可见进程树的写入 I/O 差值，采样间出现又消失的短命进程可能不可见；月增仍由报告工具按办公时长外推，必须人工审查适用性。

## 隐私与写前路径校验

- 输出不记录真实路径、用户名、主机名、窗口标题、命令行、屏幕内容、会话正文、令牌或完整 PID 列表；只写安全进程基名、时间、通用硬件/显示模式与指标原因码。操作者输入的 `-ProcessName`、场景名与报告标题会先做基名化或安全标签校验。
- 每个脚本要求显式 `-OutputPath`（冒烟为 `-OutputDirectory`），写入前拒绝目录、重解析点、通配符、非法文件名和 ADS 路径；不会写额外日志或临时证据文件。相对路径以当前目录解析。
- 原始 JSON 仍含硬件型号、GPU 型号、时间戳与进程基名；公开前需按报告模板人工复查，必要时仅发布报告工具生成的脱敏报告。

## 干净 Windows 11 与生命周期检查

```powershell
pwsh -NoProfile -File scripts/check-windows11-beta-acceptance.ps1 `
  -Stage Preflight -OutputPath dist/clean-preflight.json

pwsh -NoProfile -File scripts/check-windows11-beta-acceptance.ps1 `
  -Stage InstallerIntegrity -InstallerPath C:\artifacts\ThenDock-Setup.exe `
  -ExpectedInstallerSha256 <64-hex-sha256> -OutputPath dist/installer.json
```

脚本还支持 `ProcessRunning`、`ProcessStopped` 与 `PostUninstall`：分别观测进程存在/退出和检查安装目录、卸载注册表项、进程残留。它只做被动检查，不会启动安装器、触发安装、发送退出信号或卸载；这些步骤及选择性重开、权限授权、真实应用能力必须按 `clean-windows11-acceptance-checklist.md` 人工执行并留证。

```powershell
pwsh -NoProfile -File scripts/check-windows11-beta-acceptance.ps1 `
  -Stage ProcessRunning -ProcessName thendock -OutputPath dist/running.json
pwsh -NoProfile -File scripts/check-windows11-beta-acceptance.ps1 `
  -Stage ProcessStopped -ProcessName thendock -OutputPath dist/stopped.json
pwsh -NoProfile -File scripts/check-windows11-beta-acceptance.ps1 `
  -Stage PostUninstall -InstallDirectory C:\ProgramData\ThenDock `
  -ProcessName thendock -ProductDisplayName ThenDock `
  -OutputPath dist/post-uninstall.json
```

所有检查输出都固定 `clean_windows11_acceptance_claimed=false` 与 `manual_attestation_required=true`，未提供参数或不能验证时返回 `unmeasured`/`unknown`，不会把当前机器宣称为干净环境。退出码：`0` 自动检查通过；`3` 检查失败；`4` 未知或未实测；`2` 路径/输入无效。

### 干净 Windows 11 最终门禁

`scripts/check-windows11-clean-release.ps1`只被动校验证据，不运行安装器或卸载器。
获准的专用环境先使用相同 campaign 参数调用现有 `check-windows11-beta-acceptance.ps1`，
并把这些结果保存到同一证据目录：`preflight.json`、
`installer-integrity.json`、`process-running.json`、`process-stopped.json` 和
`post-uninstall.json`。每份必须带相同的 Campaign、候选 SHA/revision、设备别名
和模块配置 SHA。

人工按 `clean-windows11-acceptance-checklist.md` 完成安装、首次启动/授权、
升级或迁移、真实应用选择性重开、正常退出、卸载、用户数据处置与残留检查后，
从 `manual-clean-attestation-template.json` 派生
`manual-attestation.json`。只记录脱敏布尔结果、PASS 状态、公开哈希和安全标签；
不写用户名、主机名、机器标识、原始路径、屏幕、凭据或私有记录。

```powershell
pwsh -NoProfile -File scripts/check-windows11-clean-release.ps1 `
  -CandidateZipPath $zip -CandidateVerificationPath dist\package-verification.json `
  -EvidenceDirectory dist\clean-evidence -InstallerPath C:\isolated\ThenDock-Setup.exe `
  -ExpectedInstallerSha256 '<approved-64-hex-sha256>' `
  -OutputPath dist\clean-release-gate.json -MarkdownPath dist\clean-release-gate.md `
  -AuthorizedDedicatedEnvironment
```

当前交付只有便携 ZIP，没有安装器；在获得真实安装器与专用干净镜像前，该门禁必须
输出 `BLOCKED`（`installer_missing` 或未授权），退出码 `4`。便携 ZIP 可以按
Beta README 解压使用，但不能替代安装、升级迁移、卸载和用户数据处置验收。
