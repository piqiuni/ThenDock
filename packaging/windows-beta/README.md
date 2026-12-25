# ThenDock Beta Windows 打包与验证

本目录提供可复现的 Windows 打包输入、脱敏报告模板、实测采集/转换工具、干净环境草稿清单和真实环境能力矩阵。当前工作树已包含生产组合根 `thendock-app`、加密本地存储、默认运行时的活动/截图/retention 调度、doctor/健康检查、生产 UI/CLI/MCP 入口、二进制级合成集成测试和短时合成进程冒烟；**真实桌面上的屏幕/活动采集、真实第三方应用恢复、连续 8 小时、干净 Windows 11 安装与卸载仍未实测，不得把这些合成验证写成真实 Windows 验收**。

## 产物

- `bin/thendock.exe`：主应用入口，无参数或 `run`/`ui` 启动本地 UI 与生产后台运行时；`tray` 启动原生 Windows 通知区宿主并升级为原生菜单驱动的单一后台 scheduler（`--duration` 可限时，`--no-runtime` 仅供普通隔离冒烟且 `tray` 会拒绝）。首次没有记录授权时运行时保持暂停且不创建采集任务，只有 UI 显式同意或 `consent --grant` 才启用记录。它也承载 `doctor`、`import`、`stats`、`maintenance`、`consent`、`modules`、`mcp` 及授权查询命令。
- `bin/thendock-cli.exe`：同一生产组合根的命令行入口，适合脚本调用。
- `bin/thendock-mcp.exe`：纯 stdio JSON-RPC MCP 入口，要求在启动前为声明主体建立本地授权。
- `bin/thendock-resource-report.exe`：资源报告计算工具，只用于验证报告管线，不代表完整产品。
- `bin/thendock-ui.exe`：按需启动的独立 wry/WebView2 桌面壳。它不创建数据、后台调度或监听，只从受信任父进程的 stdin 读取本次会话地址和短期 Bearer/CSRF 凭据；URL、argv、环境变量和日志均不含凭据。系统/浅色/深色主题同步到内容与原生窗口，关闭窗口即退出并由托盘回收会话监听。
- `capability-matrix.md`：各 Beta 应用与运行场景的证据状态；未提供真实证据的单元格统一标为“未实测（未达标）”。
- `report-template.md`：人工与自动共用的脱敏报告骨架；未知值必须保留“未实测”。
- `benchmark-dataset-template.json`：仅用于验证报告管线的合成失败夹具。它故意超过预算，不包含真实硬件、用户路径或工作记录。
- `storage-accounting-template.json`：同一 office 测量窗口的图像、索引、元数据、备份和其他字节分项模板；未填写时不得作为真实存储证据。
- `manual-clean-attestation-template.json`：专用干净 Windows 11 人工安装、升级迁移、退出、卸载与用户数据处置证据模板。
- `acceptance-harness.md`：Windows 采集、转换、已实测判定、代理指标与隐私边界说明。
- `clean-windows11-acceptance-checklist.md`：干净 Windows 11 安装/启动/退出/卸载人工清单；所有结果仍为“未实测”。
- `scripts/measure-windows-beta.ps1`、`scripts/convert-windows-beta-measurement.ps1`：进程树采集脱敏 JSON 与 `BenchmarkDataset` 转换。
- `scripts/measure-module-lifecycle-session.ps1` / `measure-module-lifecycle.ps1`：仅在另行授权且确认专用 Windows 桌面后运行；启动器在内存生成一次性会话并经受控 stdin 管道启动隔离 UI 与测量子进程，下层逐模块记录关闭、开启、稳定、关闭和循环阶段。未授权时在任何数据读写前拒绝执行，真实逐模块结果当前为 `BLOCKED`。
- `scripts/check-windows-beta-release.ps1`：绑定同一候选 ZIP SHA、revision、campaign、脱敏设备别名和模块配置摘要，强制五个场景各至少 8 小时，并从原始样本复核内存/CPU/GPU 和分类月增。
- `scripts/check-windows11-clean-release.ps1`：合并被动阶段证据与人工 attestation，校验候选包和安装器哈希；安装器包虽可构建，但没有获准专用干净镜像上的真实执行证据时仍保持 `BLOCKED`。
- `scripts/test-windows-beta-release-gates.ps1`：只用明确标记的合成夹具验证上述门禁正反例，输出 `SYNTHETIC_PASS`，永不声明真实验收。
- `scripts/check-windows11-beta-acceptance.ps1`：安装包哈希、进程状态、卸载残留与系统预检（只做被动检查）。
- `scripts/windows-beta-common.ps1`、`scripts/test-windows-beta-acceptance-harness.ps1`：共享写前校验与短时合成进程冒烟。
- `scripts/verify-windows-beta-package.ps1`、`scripts/test-windows-beta-package-verifier.ps1`：包哈希/清单/构建元数据、隔离 `doctor` 冒烟及反例测试。
- `scripts/build-windows-installer.ps1`、`scripts/thendock-windows-setup.ps1`、`scripts/thendock-windows-installer-common.ps1`：把已核验的 13 文件便携包包装成独立安装器介质，并提供默认只预览、显式 `-Apply` 才执行的安装、事务化升级与默认保留数据的卸载。安装器使用独立清单，不改变原包 verifier 契约。
- `scripts/test-windows-installer.ps1`：在唯一 run-owned 临时根中用合成夹具验证确定性构建、清单/路径负例、真实 Windows 11/WebView2 前置检查、升级历史/配置/所有权不变量、回滚失败显式上报、受信旧版本清理、卸载数据选择和无关目录保护；传入真实候选 ZIP 时再由现有 verifier 走一次无安装的构建与只读检查。
- `installer-delivery.md`：安装器包格式、安装/升级/卸载边界、合成证据和另行授权的干净 Windows 11 操作与读回清单。
- `ci-and-verification.md`：GitHub Actions 自动范围、包验证检查和仍未覆盖的真实验收边界。

## 可复现打包

在仓库根目录运行：

```powershell
pwsh -NoProfile -File scripts/build-windows-beta.ps1
```

脚本会检查 Git 工作树（除非显式使用 `-AllowDirty`）、运行格式与测试检查、使用 `--locked` 构建当前 Windows 架构、重映射编译路径、对打包后的 `thendock.exe doctor --json` 做隔离临时目录冒烟、生成 `BUILD-INFO.json` 与逐文件 SHA-256 清单，并以固定时间戳写出 zip 和 `.sha256` 文件。默认输出到 `dist/`（已被 `.gitignore` 忽略）。包内没有安装器、通知区快捷方式或自动启动项；`tray` 需由用户显式运行。

复现构建需要相同的 Git commit、Rust 工具链（`rustc -vV` 会记入 `BUILD-INFO.json`）和锁定依赖。发布包包含上述五个真实入口、许可证、模板与能力矩阵，不包含 `UiService::demo()`、`MemoryContextStore` 或 legacy fixture 可执行文件。实测采集与干净环境验收脚本位于仓库 `scripts/`，当前 zip 不含这些长时/被动检查工具；它仍不是安装器，也不代表干净机器验收已经完成。

生成 zip 后可运行包验证器和反例测试，再用 `build-windows-installer.ps1` 生成独立安装器介质；命令、检查项与 GitHub Actions 自动范围见 [`ci-and-verification.md`](ci-and-verification.md) 和 [`installer-delivery.md`](installer-delivery.md)。Windows runner 自动通过仍不等于真实显示/应用、连续 8 小时或干净 Windows 11 验收。

## 首次运行与数据边界

设置隔离目录。省略 `THENDOCK_PASSPHRASE` 时，Windows 默认用 DPAPI 保护主密钥；也可显式提供口令。密钥或口令不能写入仓库、报告或聊天记录。

```powershell
$env:THENDOCK_DATA_DIR = "$env:LOCALAPPDATA\ThenDock"
.\bin\thendock.exe doctor --json
.\bin\thendock.exe grant --bootstrap-admin --agent-id local-admin `
  --permission manage,search_metadata,read_file_content,read_screenshot
.\bin\thendock.exe grant --caller-id local-admin --agent-id local-user `
  --permission manage,search_metadata,read_file_content,read_screenshot
.\bin\thendock.exe run
```

首次打开 UI 时，在记录授权条中点击“同意并开始记录”才会启动采集；点击“继续不记录”会保持暂停并保留历史查看能力。也可显式执行 `thendock.exe consent --grant --json` 或 `--decline --json`。暂停按钮或“恢复”不是记录授权入口。

Office 恢复默认使用 `THENDOCK_OFFICE_SUITE=auto`：同时安装时选择 Microsoft Office；没有 Microsoft 时可发现 WPS。可在启动前显式设为 `microsoft` 或 `wps` 强制套件；其他值、套件缺失或身份不明时该恢复项保持不可用，不会跨套件回退。更改选择后需重启 ThenDock。WPS 启动目标为 `wps.exe`、`et.exe`、`wpp.exe`，位置读回仍须以预览中的套件/版本和最终 `verified` 结果为准。

需要原生通知区宿主时，在完成上述授权准备后显式运行：

```powershell
.\bin\thendock.exe tray
```

该命令启动单一后台 scheduler 和原生 Windows 菜单，不预留常驻管理端口。每次 Open 才创建一次性会话并启动或聚焦独立 `thendock-ui.exe`；关闭窗口只退出 UI 子进程并回收本次监听，后台 scheduler 继续运行，选择“Exit ThenDock”才会退出托盘核心。`--diagnostic-browser` 是显式排障入口，仍使用同一鉴权。相同数据目录的第二托盘实例会被拒绝；真实独立窗口、图标、菜单与 Explorer 交互仍须按专用授权桌面清单验收。

授权文件包含每次显式变更的随机 transition 标识，运行中的 scheduler 每 250 ms 监督周期重新对账：另一进程保存 `denied`、`undecided` 或损坏/未知记录后，当前进程会在一个周期内停止 activity/capture；保存新的 `granted` transition 才能重新启动。用户手动暂停后，重复读取或再次保存 `granted` 不会自动解除暂停。

`doctor` 会检查数据目录可写、密钥已解锁、SQLite 加密元数据 schema、加密 blob、隐私生命周期、调度器真实运行状态、授权存储、采集/活动/恢复适配器及未接通能力。UI、CLI、MCP 读取同一加密目录、同一授权文件与同一 `ApplicationService`；运行时修改/撤销 grant 会对已启动 UI 的下一次请求生效。启动失败会返回非零状态并说明原因。

数据分层：`context.sqlite3` 每行只保存记录类型、对象 ID 和 XChaCha20-Poly1305 密文；截图 blob、grant、排除策略与活动检查点分别加密落盘；`audit.jsonl` 只记录白名单元数据，不写标题、URL、正文或 OCR。`THENDOCK_TEST_FAST_KDF=1` 只供临时目录中的合成测试加速，生产使用默认 Argon2id 参数或 DPAPI。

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

严格候选门禁要求无采集基线、单屏、双屏、快速切窗、连续办公各至少 28800 秒，
全部使用同一候选包/设备别名/模块配置摘要。门禁从原始样本重算预算，接受
分类存储账本做月增线性外推；合成自测只验证规则，真实门禁在未获授权时写
`BLOCKED`。完整命令与字段见 `acceptance-harness.md`。

## 干净 Windows 11 验收

先读 `clean-windows11-acceptance-checklist.md` 与 `installer-delivery.md`。仓库现在可以确定性构建独立安装器 ZIP，并通过合成夹具验证安装、升级、卸载与数据保护语义；`check-windows11-beta-acceptance.ps1` 仍只做被动预检、哈希、进程观测与卸载残留检查，固定输出 `clean_windows11_acceptance_claimed=false`。最终门禁
`check-windows11-clean-release.ps1`还需要真实安装器执行、五份自动阶段证据和完整人工 attestation；当前未在获准干净 Windows 11 镜像执行安装、升级、退出或卸载实测，因此该门禁保持 `BLOCKED`，不是 PASS。安装器存在或合成自测通过都不能写成本机或干净机验收。
