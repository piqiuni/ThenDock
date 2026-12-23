# Windows Beta CI 与包验证

状态日期：2026-12-23

## GitHub Actions 自动范围

`.github/workflows/windows-ci.yml` 在 `windows-latest` 的 PowerShell 7 上运行，面向 `epic/beta`、`integration/beta` 与 `main` 的 `push`/`pull_request`，并支持 `workflow_dispatch`。工作流只有 `contents: read` 权限，不使用 secrets，也不上传构建产物。

工作流依次执行：

1. `cargo fmt --all -- --check`
2. `cargo test --workspace --all-targets --locked`
3. `cargo clippy --workspace --all-targets --locked -- -D warnings`
4. `pwsh -NoProfile -File scripts/verify.ps1 -Mode CI`
5. `pwsh -NoProfile -File scripts/test-verify.ps1`
6. `pwsh -NoProfile -File scripts/test-module-lifecycle.ps1`
7. `pwsh -NoProfile -File scripts/test-windows-beta-release-gates.ps1`
8. `pwsh -NoProfile -File scripts/build-windows-beta.ps1`
9. 对生成的 zip 运行 `scripts/verify-windows-beta-package.ps1`
10. 运行 `scripts/test-windows-beta-package-verifier.ps1 -PackageZipPath <真实生成包>`
11. 运行 `scripts/test-windows-installer.ps1 -PackageZipPath <真实生成包> -ExpectedGitCommit <当前提交>`：先验证安装器包构建、清单、路径、升级历史/配置/所有权不变量、回滚清理失败与卸载选择的合成夹具，再用真实包 verifier 构建安装器并做无安装的只读检查。合成模式也执行真实 Windows 11/WebView2 前置检查，且全部目标位于唯一 run-owned 临时根。

工作流固定 Node 22，并让验证入口从 `tests/e2e/package-lock.json` 安装
`playwright-core@1.56.1`。该开发依赖位于忽略目录，不进入发布包。第 4 步运行
manifest 的全部必测合成旅程：UTC 搜索与 `Asia/Shanghai` 本地日期/UTC 边界、
时间轴与密集布局、证据缩放/删除、设置/E2E、隔离目录恢复、原生会话桥、
模块/快捷搜索和恢复计划面板。第 5 步同时启动两次正常搜索和一次模拟启动失败，
使用本机 Edge、独立浏览器配置和 `--no-runtime`，核对进程归属、报告、清理与缺必测项非零退出。
第 6 步只验证模块测量脚本的语法、授权门禁和无副作用失败路径，不会切换真实模块或采集桌面；真实逐模块测量仍需另行授权。
第 7 步只用临时目录中的合成测量/包记录验证五场景 8 小时候选门禁、预算/哈希/设备/模块负例、便携 ZIP 缺安装器阻塞和干净 Windows 11 证据聚合。输出只能是 `SYNTHETIC_PASS`，不会写入真实 8 小时或干净机成绩。
第 11 步不执行本机安装、升级或卸载，也不授予记录同意。它证明安装器工具与真实候选包的 verifier 契约能够接线；真实干净 Windows 11 运行仍需单独授权，不能由 CI 合成测试替代。

Cargo 与 npm 缓存可选；Cargo 缓存键包含 `Cargo.lock` 的哈希。

## 包验证器检查项

`scripts/verify-windows-beta-package.ps1` 只接受本地 zip 与其 `.zip.sha256`，检查：

- 校验文件名与 SHA-256，拒绝重解析点、通配符、目录、ADS 与非法输入路径。
- 在随机临时目录中安全解压，拒绝越界、绝对、重复、符号链接或超限条目。
- 核对恰好 13 个预期文件与五个 PE 入口（含独立 `thendock-ui.exe`）。
- 按 `MANIFEST.sha256` 逐文件重算 12 个文件的哈希。
- 核对 `BUILD-INFO.json` schema 1、包名/版本、Windows target 与平台、配置、Git commit、入口和运行标志。
- 在隔离数据目录以随机临时口令与快速 KDF 运行解压后的 `thendock.exe doctor --json`；口令不落盘、不出现在输出中。
- 只输出脱敏 JSON，并在结束时删除临时目录。

## 本地复现

在干净提交的仓库根目录运行：

```powershell
pwsh -NoProfile -File scripts/build-windows-beta.ps1
$zip = (Get-ChildItem -LiteralPath dist -Filter '*.zip' -File).FullName
pwsh -NoProfile -File scripts/verify-windows-beta-package.ps1 `
  -ZipPath $zip -ExpectedConfiguration Release
pwsh -NoProfile -File scripts/test-windows-beta-package-verifier.ps1 `
  -PackageZipPath $zip
```

测试脚本先解析 `scripts/` 下全部 `.ps1`，再验证真实生成包；坏哈希、缺文件、相对路径穿越、绝对路径与通配符输入均由真实包副本篡改生成，不把合成夹具当作 CI 真实通过证据。

## 不等于 Beta 验收

Windows runner 自动通过只证明：当前提交的格式、测试、Clippy、九条隔离合成 UI
旅程与验证隔离负例、托盘/会话/模块/恢复权限的合成测试、可复现打包接线、
zip/清单完整性、构建元数据与临时目录 `doctor` 冒烟可用。

它不证明也不替代：真实 WebView2 窗口、跨应用 OS 全局热键、微软拼音候选窗、
多屏 DPI、真实独显/WARP 与显存回落、真实显示与采集、真实第三方应用重开/定位、
连续 8 小时办公、资源预算实测、安装器执行、干净 Windows 11 安装/升级迁移/卸载、用户数据处置或人工证据。`check-windows-beta-release.ps1` 与 `check-windows11-clean-release.ps1` 在缺少真实授权证据时分别保持 `BLOCKED`，不能被第 7 步或第 11 步的合成自测替代。未在
GitHub 实际触发的 workflow 也仍只是可运行配置；相关缺口继续按
`capability-matrix.md` 与 `clean-windows11-acceptance-checklist.md` 保持“未实测
（未达标）”。
