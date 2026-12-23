# ThenDock Beta 干净 Windows 11 安装/启动/退出/卸载验收清单

状态：**未实测 / 未填写**。本清单与自动化脚本都不证明当前机器是干净环境；没有真实干净镜像与人工证据时，结论必须保持“未实测（未达标）”。

## 环境与证据边界

- 干净镜像来源、VM/实体机标识、快照名称、日期：`[待填写；公开报告请使用脱敏标识]`
- Windows 11 版本/构建/架构、补丁级别：`未实测`
- 安装包公开下载来源或内部制品编号、SHA-256：`未实测`
- 候选 ZIP SHA-256 / Git revision：`未实测`
- Campaign 标识、脱敏设备别名与模块配置 SHA-256：`未实测`
- 安装前系统还原点/VM 快照已创建：`[ ] 未实测`
- 只记录布尔结果、脱敏版本与公开哈希；不得粘贴用户名、主机名、真实用户目录、窗口标题、命令行、令牌、截图或工作记录。

## 自动预检

下列命令只在明确获准的专用干净 Windows 11 环境运行，统一带同一组
`-AuthorizedDedicatedEnvironment -CampaignId <safe-id> -CandidateSha256 <zip-sha>
-CandidateRevision <git-rev> -DeviceAlias <safe-alias>
-ModuleConfigurationSha256 <module-json-sha>`。为便于最终门禁聚合，五份阶段证据
固定保存为 `preflight.json`、`installer-integrity.json`、`process-running.json`、
`process-stopped.json` 与 `post-uninstall.json`。

```powershell
pwsh -NoProfile -File scripts/check-windows11-beta-acceptance.ps1 `
  -Stage Preflight -OutputPath dist/clean-evidence/preflight.json
pwsh -NoProfile -File scripts/check-windows11-beta-acceptance.ps1 `
  -Stage InstallerIntegrity -InstallerPath <公开安装包路径> `
  -ExpectedInstallerSha256 <公开 SHA-256> -OutputPath dist/clean-evidence/installer-integrity.json
```

- [ ] `Preflight` 显示 Windows 11 构建通过、无待重启；脚本从不签署“干净环境”。
- [ ] `InstallerIntegrity` 哈希匹配；安装包执行仍未执行（脚本只校验）。
- [ ] 人工确认该镜像没有旧版 ThenDock、旧数据目录、测试证书或预装工作数据：`未实测`

## 人工步骤（全部留空待实测）

| 步骤 | 操作与记录要求 | 结果 |
|---|---|---|
| 1. 安装 | 通过系统界面运行公开安装包，记录安装向导结果、重启要求、安装后版本；保存脱敏截图/日志编号。 | 未实测 |
| 2. 首次启动 | 在干净用户环境中首次启动；确认主界面/托盘出现、无崩溃、无预先存在的用户数据；记录启动耗时区间。 | 未实测 |
| 3. 权限授权 | 分别验证最小权限与所需权限提示，确认拒绝授权后应用仍可退出且不偷偷重试；记录授权条目（不记录令牌）。 | 未实测 |
| 4. 选择性重开 | 仅在实现支持时验证网页、编辑器、终端、Office、Agent 代表应用；逐项在 `capability-matrix.md` 记录，不得以声明代替实测。 | 未实测 |
| 5. 退出 | 通过产品界面/托盘执行正常退出，不先用任务管理器强杀；确认进程树、监听、模型与托盘全部消失。 | 未实测 |
| 6. 卸载 | 通过 Windows 设置/应用与功能卸载，记录是否需要重启及卸载向导结果。 | 未实测 |
| 7. 残留检查 | 卸载后人工复查安装目录、开始菜单、计划任务、服务、防火墙规则与工作数据清理策略；只记录布尔结果。 | 未实测 |
| 8. 升级/迁移 | 从批准的前一版本升级；先确认现有数据目录、所有权标记、加密历史与 `.tdj` 配置齐全且匹配，再核对升级后数据可解锁、可检索、旧版本未被静默重置。另用缺失历史/标记的独立夹具确认升级在任何写入前保守失败。 | 未实测 |
| 9. 用户数据处置 | 明确选择移除或由用户保留；核验加密数据、派生索引和备份的处置结果，不把卸载等同于自动删数据。 | 未实测 |

## 进程与残留自动观测

人工完成启动、退出或卸载动作后运行对应阶段：

```powershell
pwsh -NoProfile -File scripts/check-windows11-beta-acceptance.ps1 `
  -Stage ProcessRunning -ProcessName <name> -ExecutablePath <path> `
  -OutputPath dist/clean-evidence/process-running.json
pwsh -NoProfile -File scripts/check-windows11-beta-acceptance.ps1 `
  -Stage ProcessStopped -ProcessName <name> -ExecutablePath <path> `
  -OutputPath dist/clean-evidence/process-stopped.json
pwsh -NoProfile -File scripts/check-windows11-beta-acceptance.ps1 `
  -Stage PostUninstall -InstallDirectory <install-dir> `
  -ProcessName <name> -ProductDisplayName <display-name> `
  -OutputPath dist/clean-evidence/post-uninstall.json
```

- `ProcessRunning` 通过只证明脚本运行时观测到进程，不证明脚本完成过首次启动。
- `ProcessStopped` 通过不替代人工验证正常退出与内存/模型释放。
- `PostUninstall` 通过只覆盖安装目录、精确显示名卸载项与进程；不替代人工残留清单。

人工步骤完成后，从 `manual-clean-attestation-template.json` 派生
`dist/clean-evidence/manual-attestation.json`，仅填写安全标签、公开哈希和布尔/状态
结果，并把真实人工记录的 `data_origin` 设为 `manual_collected`。随后通过最终门禁：

```powershell
pwsh -NoProfile -File scripts/check-windows11-clean-release.ps1 `
  -CandidateZipPath <candidate.zip> `
  -CandidateVerificationPath <package-verification.json> `
  -EvidenceDirectory dist/clean-evidence `
  -InstallerPath <approved-installer.exe> `
  -ExpectedInstallerSha256 <approved-installer-sha256> `
  -ManualAttestationPath dist/clean-evidence/manual-attestation.json `
  -OutputPath dist/clean-release-gate.json -MarkdownPath dist/clean-release-gate.md `
  -AuthorizedDedicatedEnvironment
```

门禁要求候选 ZIP、安装器、所有阶段文档和人工 attestation 的 campaign、候选
SHA/revision、设备别名与模块配置摘要完全一致。缺失授权、安装器或专用环境返回
`BLOCKED`；证据缺项、哈希不符或任一步骤未 PASS 返回 `FAIL`。只有真实完整运行
才能返回 `PASS`；合成夹具只能返回 `SYNTHETIC_PASS`。

## 最终判定

| 验收项 | 自动证据 | 人工证据 | 判定 |
|---|---|---|---|
| 干净 Windows 11 镜像与安装 | `未实测` | `未填写` | 未实测（未达标） |
| 首次启动与权限授权 | `未实测` | `未填写` | 未实测（未达标） |
| 升级与加密数据迁移 | `未实测` | `未填写` | 未实测（未达标） |
| 选择性重开真实应用 | 不适用 | `未填写` | 未实测（未达标） |
| 正常退出与资源释放 | `未实测` | `未填写` | 未实测（未达标） |
| 卸载、用户数据处置与残留清理 | `未实测` | `未填写` | 未实测（未达标） |

只有自动检查与人工证据同时齐全、且真实应用能力矩阵有对应证据时，才可提交 Beta 验收评审；任一缺项都保持“未实测（未达标）”。

仓库现已提供从已核验便携 ZIP 构建的独立安装器包，以及默认只预览、显式
`-Apply` 才执行的安装、事务化升级、默认保留数据的卸载和精确确认清理入口。
安装器执行步骤与独立读回见 `installer-delivery.md`。当前仍未获得专用干净
Windows 11 镜像并实际执行安装、升级、退出或卸载，也未取得完整人工 attestation，
因此 `check-windows11-clean-release.ps1` 的真实结果保持 `BLOCKED`，不能由
安装器构建、ZIP 校验或合成门禁测试替代。
