# Windows 安装、升级与卸载交付工具

状态日期：2026-12-23

本工具把现有受验证的 13 文件便携 ZIP 包装成独立安装介质，并提供事务化的安装、升级和卸载执行器。它不改变 `verify-windows-beta-package.ps1` 的 13 文件契约，也不代表干净 Windows 11 已实测。

安装器在 PowerShell 7 中运行，至少需要随项目验证边界提供的 `pwsh` 7；它不是带数字签名的 MSI 或 Setup.exe，不能把脚本存在写成代码签名或真实干净机安装通过。

## 产物与边界

- `scripts/build-windows-installer.ps1`：调用现有包 verifier，生成带独立 `MANIFEST.sha256`、元数据、固定校验和与确定性 ZIP 的 `ThenDock-Installer-<version>-<platform>.zip`。
- `scripts/thendock-windows-setup.ps1`：从安装器包运行。`Inspect` 和未带 `-Apply` 的 `Install`/`Upgrade`/`Uninstall` 只输出计划，不修改目标目录。
- `scripts/thendock-windows-installer-common.ps1`：安装器共享的路径、清单、ZIP、状态和所有权校验。
- `scripts/test-windows-installer.ps1`：只用临时目录和合成文件验证构建、清单、路径、升级失败、卸载选择与数据保护；传入真实候选包时再以现有 verifier 验证实际候选。

安装器包内保存原候选 ZIP、校验和与候选包验证报告，不向原包加入文件。WebView2 仅为前置条件检测：缺失时安装器退出 4 并给出缺失提示，不会自行安装或绕过。安装器不会执行 consent，也不会写入任何记录授权。`-SyntheticFixture` 只用于临时故障注入，不再跳过 Windows 11 或 WebView2 检查；它必须同时提供一个位于系统临时目录下、名称匹配 `ThenDock-synthetic-<32-hex>` 的 run-owned `-SyntheticRoot`，安装、数据与输出路径都必须严格位于该根目录内。

## 构建与核验

在已经生成并验证候选 ZIP 的提交上运行：

```powershell
$candidate = (Get-ChildItem -LiteralPath dist -Filter 'ThenDock-Beta-*.zip' -File |
  Select-Object -First 1).FullName
$commit = (git rev-parse HEAD).Trim()
pwsh -NoProfile -File scripts/build-windows-installer.ps1 `
  -PackageZipPath $candidate `
  -ExpectedGitCommit $commit `
  -ExpectedPlatform windows-x64 `
  -OutputDirectory dist
```

构建器不信任调用者提供的成功状态：它运行现有 `verify-windows-beta-package.ps1`，核对 verifier JSON、候选 ZIP SHA-256、校验和、`BUILD-INFO.json`、平台与提交，再用安装器自己的清单校验提取结果。输出 JSON 记录安装器 SHA-256、候选 SHA-256、版本、架构和提交。

安装器 ZIP 的 SHA-256 必须与其 `.sha256` 文件在分发链路上单独记录。解压到操作者控制的隔离目录后，可先做只读检查：

```powershell
pwsh -NoProfile -File .\ThenDock-Setup.ps1 `
  -Mode Inspect `
  -InstallDirectory C:\ThenDock-Acceptance\app `
  -DataDirectory C:\ThenDock-Acceptance\data
```

## 安装、升级与卸载语义

- `Install -Apply` 只接受不存在或空白的安装目录，以及不存在或空白的专用数据目录。首次安装写入数据目录所有权标记，但不创建数据库、不授予记录同意，也不启动应用。
- `Upgrade -Apply` 要求安装状态和 `DataDirectory` 都与当前安装匹配，并要求数据目录已经存在、所有权标记与安装 ID 匹配、`context.sqlite3` 为非空普通加密历史文件，且 `policy` 或 `preferences` 中已有非空的已知 ThenDock 加密配置记录。升级绝不创建数据目录或所有权标记；缺失或不匹配时在变更前失败。
- 新版本先解压到临时版本目录，核对清单后原子切换状态中的活动版本；前一版本保留为回滚版本。升级从不改写数据目录内容。成功升级只清理受信前一版状态明确记录、且目录名、清单与 `BUILD-INFO.json` 均匹配的旧版本；不匹配的受记录目录保守保留并在结果中报告，任何未记录目录都不删除。
- 状态提交前任一步失败都会尝试清理临时目录和本次新版本，活动版本与数据目录保持原状。若任一清理动作失败，结果固定返回 `rollback_incomplete`，附固定 `rollback_failures` 原因码与 `rollback_cause_code`，不会报告为成功；事务记录会保留供显式恢复。
- `Uninstall -Apply` 默认保留用户数据。它只删除安装器状态列出的版本、启动器与状态文件；安装目录中的无关文件或目录会保留。
- 只有同时提供 `-RemoveUserData` 和精确确认 `REMOVE-THENDOCK-DATA` 才会清理数据，而且数据目录必须与安装状态绑定、包含匹配的安装 ID 所有权标记、不是重解析点且不与安装目录嵌套。

所有变更示例都必须由明确获准的专用环境执行。公开仓库和验收报告不得记录真实用户目录、主机名、令牌或工作记录。安装器报告只输出安全哈希、版本、架构和行为结论。

## 合成自测

```powershell
pwsh -NoProfile -File scripts/test-windows-installer.ps1
```

当前合成自测覆盖：确定性安装器构建、独立清单与元数据、WebView2 前置结果、无副作用计划、非空无关目录保护、安装状态独立读回、升级前数据目录歧义、缺失/不匹配所有权标记、缺失历史和配置、状态提交前故障回滚、回滚清理失败显式上报、升级保留合成历史和配置、受信旧版本清理、未记录目录保留、清单篡改、ZIP 路径穿越、卸载默认保留、精确删除确认和错误数据目录拒绝。全部夹具位于唯一 run-owned 临时根内，运行后清理，不执行本机安装或卸载；测试不会通过覆盖参数跳过真实 Windows 11/WebView2 检测。

## 干净 Windows 11 操作与读回清单

状态：**BLOCKED / 未实测（未达标）**。需另行获准专用干净 Windows 11 镜像、真实安装器 SHA-256 与完整人工证据。至少执行：

1. 在干净快照记录 Windows build、架构和候选/安装器公开 SHA-256；运行现有 `Preflight`、`InstallerIntegrity` 并保存到同一 campaign。
2. 仅用合成目标执行只读 `Inspect`；确认版本、架构、WebView2 前置条件、记录授权状态为未授予且安装目录无变化。
3. 执行 `Install -Apply`，独立读回活动版本、可执行文件、应用启动和首次授权前零采集；记录安装目录内预先存在无关文件时安装被拒绝且文件未受影响的负例。
4. 用最小权限启动，确认拒绝记录授权仍可退出、搜索已有合成历史和正常关闭进程树；不得用安装步骤代替授权。
5. 从批准前一版本执行 `Upgrade -Apply`。升级前后分别记录合成加密历史与配置的公开哈希；确认可解锁、可检索、活动版本切换、旧版本回滚目录仍存在，且数据未重置。
6. 另在独立夹具中触发升级提交前失败，独立读回活动版本与数据哈希均未变化。
7. 执行默认 `Uninstall -Apply`，确认受管程序文件移除、用户数据保留、安装目录中的无关文件未被删除，并运行 `ProcessStopped` 与 `PostUninstall`。
8. 在另一独立安装夹具上执行精确确认的数据清理，确认只有带匹配所有权标记的数据目录被删除；错误路径、错误所有权标记或错误确认词必须无副作用失败。
9. 按 `manual-clean-attestation-template.json` 记录人工结果并运行 `check-windows11-clean-release.ps1`。只有真实安装器、同一 campaign 的全部自动阶段证据与完整人工 attestation 同时通过，才能记录 `PASS`。

安装器脚本、确定性构建和合成夹具通过只证明工程能力；未在获准干净 Windows 11 环境执行第 1–9 项时，状态必须保持 `BLOCKED`，不能据此关闭 #35 或 #89 的实机验收。
