# Windows 授权恢复验收步骤

本步骤只用于**另行明确授权**的专用 Windows 11 桌面和专用应用配置。默认自动化、
当前开发桌面及任何个人浏览器/编辑器/Office 配置都不得执行。结果必须记录为实机
证据，不能用合成 launcher/probe 测试替代。

## 准入与基线

- 使用专用测试账户、专用浏览器配置、专用 VS Code 用户数据/扩展目录和临时目录。
- Office 文档只使用公开生成的合成文件，不含真实工作内容、宏、外链、凭据或敏感元数据。
- 记录候选包 SHA-256、Windows 版本、应用版本与版本来源、配置身份和无障碍显示器布局；
  不记录账户名、机器名或真实个人路径。
- 先运行 `cargo test --locked -p thendock-restore -- --test-threads=1` 与
  `cargo test --locked -p thendock-terminal-office -- --test-threads=1`，确认合成回归通过。
- 记录授权后的进程、窗口、监听和临时文件基线。不得把已有个人窗口当作基线，也不得用
  浏览器按钮替代原生应用操作。
- 在同时安装 Microsoft Office 与 WPS 的机器上分别以
  `THENDOCK_OFFICE_SUITE=microsoft` 和 `THENDOCK_OFFICE_SUITE=wps` 启动独立进程；
  每次改变 `auto|microsoft|wps` 后重启。另测非法值，预期探测失败且零启动。

## 逐项恢复

1. **预览与取消：** 在隔离数据目录导入合成 `RestoreTarget`，调用
   `thendock preview-restore`。保存计划后不调用 `confirm-restore` 或取消计划；核对没有
   新进程、窗口、文件变动或位置变化。记录 `PASS` 或 `FAIL`，不能只凭计划文本判通过。
2. **Chrome 与 Edge：** 分别打开只含合成页面的独立配置。核对预览中的浏览器种类和
   配置身份；确认后只允许匹配配置中的既有标签被复用或打开一次。重复提交同一计划必须
   被拒绝，不能产生第二个标签或窗口。分别记录浏览器版本与来源。
3. **VS Code：** 使用专用 user-data-dir 打开合成 workspace 和文件，并准备两个不同
   目录中的同名文件。记录 workspace、完整文件身份、行列位置与版本；预览不启动进程。
   确认时必须重新核对授权、当前文件身份/版本与唯一窗口，原预览快照一旦变化就重新
   预览，不得沿用旧确认。VS Code 恢复预览必须同时取得只读内容哈希；哈希缺失或失败应使恢复
   在启动前不可用，不能用元数据单独声称身份已复核。只读 UIA 读回仅接受窗口底部区域
   内的固定 `status.editor.selection` 自动化项，且该窗口必须恰有一个已选中、路径
   可唯一解析的文件标签；未保存标签、缺失选中态、多个或冲突坐标及正文中的伪状态文本
   均不得提供位置。坐标须是唯一英文或中文 `Ln/Col`，启动参数和窗口标题不是位置
   证据。已存在唯一窗口应复用；多个同等候选窗口不得任选其一，必须创建一个独立新
   窗口。若还需后续目标，必须排除基线全部窗口 ID、在有界时间内独立确认唯一的新匹配
   窗口并聚焦后，才可发送 `--reuse-window`；无法确认时扣住全部剩余命令。
   预览位置越界、无法读取或确认后读回缺失时只允许打开对象，不传 `--goto` 且
   `verified=false`。文件缺失或配置身份不明时记录降级/跳过。
4. **Microsoft Word / Excel / PowerPoint：** 强制
   `THENDOCK_OFFICE_SUITE=microsoft`。使用合成 `.docx`、`.xlsx`、`.pptx`。确认后核对
   同一文档只在对应 Microsoft 实例中打开，
   位置读回与页码一致；组合的 page/paragraph/scroll 位置若不能全部读回，记录
   `Succeeded, verified=false`，不得写成定位通过。
   对 Excel 分别指定存在的 sheet/cell 与不存在的 sheet/cell；
   确认后核对工作簿只打开一次、活动 sheet 与 A1 地址准确；不存在目标应显示未验证/失败，
   不能声称定位成功。PowerPoint 核对同一演示文稿只打开一次、
   当前 slide 页码准确；越界页和受保护视图应降级为未验证或失败。
5. **WPS Writer / Spreadsheets / Presentation：** 强制
   `THENDOCK_OFFICE_SUITE=wps`。先确认预览显示 `WPS Office` 与
   `wps.exe`/`et.exe`/`wpp.exe` 的版本，而不是 Microsoft Office。确认后分别核对
   Writer 页码、Spreadsheets sheet/cell 和 Presentation slide；只有
   `verified=true` 才记录定位通过。`KWPS/KET/KWPP` 无法读回、`Application.Path`
   身份不匹配或受保护视图必须记录为未验证/降级，不能因为 WPS 窗口已打开而声称位置成功。
6. **套件隔离：** 在 Microsoft 套件中预览同一合成文档，再改变套件选择或可执行身份并确认；
   必须拒绝且不启动。不得让 WPS 与 Microsoft 同时持有同一文档并互相附着。
7. **确认前变动：** 在每种应用中先预览，再删除、重命名或以合成新版本替换目标。确认时
   文件缺失/身份不明必须 `Skipped` 且零启动；仍存在但版本变化时只允许打开当前版本，
   `VersionDiff.changed=true`，不得覆盖或回滚历史内容。
8. **确认前撤权：** 预览后由另一进程撤销 `restore` 权限，再确认。必须拒绝且没有新进程、
   新文档或重复打开；同时核对审计记录仅含主体、动作、结果代码和对象 ID。
9. **清理：** 正常关闭本轮专用应用和配置，核对 ThenDock 自有监听/任务已释放，再删除专用
   临时目录。只保留候选哈希、公开应用版本、布尔结果和经复核的合成截图/脱敏日志。

## 脱敏记录模板

| 目标 | 应用与版本 | 配置身份 | 操作 | 预期 | 实际 | 结果 | 证据编号 |
|---|---|---|---|---|---|---|---|
| 预览/取消 | 待记录 | 仅布尔匹配 | 预览后取消 | 零进程/零文件变化 | 待执行 | `BLOCKED` | |
| Chrome | 待记录 | 独立配置 | 确认一次，再重放计划 | 匹配配置内一处定位，重放被拒绝 | 待执行 | `BLOCKED` | |
| Edge | 待记录 | 独立配置 | 确认一次，再重放计划 | 匹配配置内一处定位，重放被拒绝 | 待执行 | `BLOCKED` | |
| VS Code | 待记录 | 独立用户数据目录 | 同名文件、歧义多窗口、确认 workspace/文件位置与越界负例 | 唯一对象/位置分别核验；歧义新开窗口；不能读回时不报定位成功 | 待执行 | `BLOCKED` | |
| Microsoft Word | 待记录 | 专用临时文档 + 显式 microsoft | 恢复 page/paragraph/scroll | 只打开当前 Microsoft 文档；仅完整读回时 verified | 待执行 | `BLOCKED` | |
| Microsoft Excel | 待记录 | 专用临时文档 + 显式 microsoft | 恢复 sheet/cell 与不存在目标 | 正确目标精确读回；不存在目标不报成功 | 待执行 | `BLOCKED` | |
| Microsoft PowerPoint | 待记录 | 专用临时文档 + 显式 microsoft | 恢复 slide 与越界页 | 正确页精确读回；越界页降级 | 待执行 | `BLOCKED` | |
| WPS Writer / Spreadsheets / Presentation | 待记录 | 专用临时文档 + 显式 wps | 分别恢复页码/sheet-cell/slide | 只启动 wps/et/wpp；仅读回时 verified | 待执行 | `BLOCKED` | |
| 套件身份切换 | 待记录 | 预览后切换 microsoft/wps | 使用旧计划确认 | 拒绝且零启动 | 待执行 | `BLOCKED` | |
| 确认前变动 | 待记录 | 专用临时文档 | 预览后删除/改版 | 缺失零启动；改版只打开当前版本 | 待执行 | `BLOCKED` | |
| 确认前撤权 | 待记录 | 隔离数据目录 | 预览后撤销 restore | 拒绝且零启动 | 待执行 | `BLOCKED` | |

任何未安装、未获授权、无法附着现有 Office 实例或未执行的项目保持 `BLOCKED`。只有全部
必测项通过并复核脱敏证据后才可更新能力矩阵；合成测试通过不构成真实应用验收。

## 授权实测记录

2026-12-22 的后续实机运行使用专用虚拟桌面、临时配置/数据目录、loopback 合成页面
与无宏/无外链 OOXML 合成文档；每次运行结束后虚拟桌面恢复、ThenDock 计划任务注销，
测试自有应用进程为 0。显式套件选择分别绑定 WPS `12.1.0.30323` 与 Microsoft Office
`16.0.19127.20154`。

| 应用 | 版本 | 预览/确认/拒绝 | 位置与限制 | 结果 |
|---|---|---|---|---|
| Microsoft Edge | 159.0.4402.78 | 预览零副作用；唯一窗口/tab 复用 `verified=true`；重放、确认前撤权、取消后确认均拒绝；窗口/tab 1/1 | 标签与地址栏由原生 UIA 确认 | `PASS` |
| Google Chrome | 159.0.8154.113 | 独立 user-data-dir；预览零副作用；唯一窗口/tab 复用 `verified=true`；重放、撤权、取消均拒绝 | 标签与地址栏由原生 UIA 确认 | `PASS` |
| Visual Studio Code | 1.151.1 Portable | 独立 `data`；预览零进程/窗口；确认后单一窗口标题含 workspace 与 `sample.txt`；重放 `not_found` 且 PID 集合不变 | 行列位置 `verified=false` | 启动/复用 `PASS`，定位 `BLOCKED` |
| WPS Writer / Spreadsheets / Presentation | 12.1.0.30323 | 三份文档均 `succeeded`；重放、撤权、取消均拒绝；无测试自有进程残留 | 位置 `0/3 verified`；12 秒 helper 等待在冷启动复现超时，候选改为 30 秒后通过打开检查 | 启动 `PASS`，定位 `BLOCKED` |
| Microsoft Word / Excel / PowerPoint | 16.0.19127.20154 | 强制 `microsoft` 后三份文档均 `succeeded`；重放、撤权、取消均拒绝；无测试自有进程残留 | 位置 `0/3 verified`；首次冷运行 Excel/PowerPoint 曾超时报 `unknown`，第二次运行通过 | 启动 `PASS`，定位 `BLOCKED` |

浏览器负例使用尚未打开的第二、第三目标：确认前由独立管理员账户撤销 `local-user`
的恢复授权，或关闭 MCP 使原计划失效；两次确认均未新增窗口、标签、进程或文档。
VS Code 与其他 Office 应用仍缺可信位置读回，因此 #33 保持开放。

## #87 合成核验边界

`cargo test --locked -p thendock-restore --all-targets -- --test-threads=1` 在合成
临时工程中验证：预览/取消零启动；原预览身份或版本在确认时变化会拒绝且零启动；
分开的 workspace 中同名文件按完整路径匹配；多个同等候选窗口请求独立新窗口；
位置越界时不传 `--goto` 且不声称 `verified`；新窗口在独立确认和聚焦前不会发送
后续 reuse 命令；生产内容哈希缺失或报错会使恢复不可用且零启动；检查超时有界；
Windows 原生 UIA 状态栏测试覆盖正文诱饵、越界状态项、冲突坐标、多个状态项及未保存
或缺失选中标签，不会出现“仅一个文件便自动归属”的回退。该测试使用
`NativeEditorInspector` 的后端契约和纯解析函数，没有启动真实 VS Code。

真实 VS Code 的选中标签与状态栏是否可被当前安装版本稳定暴露，仍须按上表在另行
授权的专用配置复验；实现存在和合成测试通过不替代该项实机证据。
