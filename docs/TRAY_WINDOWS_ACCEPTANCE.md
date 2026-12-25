# Windows 原生托盘授权验收步骤

> U01 更新：下列 2026-12-22 报告记录了旧的常驻 loopback UI 模式。当前实现改为按需会话：
> 没有打开 UI 时不监听管理端口，Open 为唯一 UI 子进程创建一次性 Bearer/CSRF 会话，子进程退出
> 或显式关闭后撤销监听。旧报告保留为历史证据，不能作为新会话边界的实机通过记录；新实机项需按
> 当前版本另行复验。

本清单只用于**另行明确授权**的专用 Windows 11 测试账户和桌面。默认自动化、
当前桌面与普通开发者会话不得执行；不得用浏览器按钮或合成 controller 结果
替代原生托盘结果。

## 准入条件

- 使用专用测试账户、专用数据目录、合成历史与可丢弃的测试浏览器窗口。
- 记录候选构建 SHA、Windows 版本、屏幕数量和采样时长；不记录账户名、机器名、
  真实路径、窗口标题或浏览器历史。
- 确认没有个人文件、密码管理器、Agent 会话或生产 ThenDock 数据打开。
- 先完成公开的合成 Rust/HTTP 测试。下列步骤只有在明确获准操作桌面托盘后执行。

## 启动前

在专用测试账户的 PowerShell 7 中操作，口令不写入报告：

```powershell
$env:THENDOCK_DATA_DIR = "<ISOLATED-DATA-DIR>"
$env:THENDOCK_KEY_PROVIDER = "dpapi"
$ready = "<ISOLATED-READY-FILE>"
thendock.exe grant --bootstrap-admin --agent-id local-tray `
  --permission manage,search_metadata,read_screenshot --json
thendock.exe stats --json
thendock.exe doctor --json
thendock.exe tray --bind 127.0.0.1:0 --ready-file $ready --json
```

记录上述 `stats` 与 `doctor` 的脱敏计数。`ready` 文件给出本轮 loopback URL；
不要把包含本机路径的文件复制到公开报告。

## 原生托盘步骤

| 顺序 | 操作 | 预期 | 证据 |
|---|---|---|---|
| 1 | 查看通知区域中的 ThenDock 图标并悬停 | 图标由本轮进程创建；提示为 `Consent required`，不是录制中 | 结果、图标 tooltip、进程 PID 与合成计数 |
| 2 | 右键打开菜单 | 可见状态、打开、暂停、15 分钟暂停、恢复、退出；未同意时暂停/恢复均禁用 | 菜单截图（仅测试桌面）或脱敏文字记录 |
| 3 | 连续双击图标两次或选择“打开”两次 | 浏览器打开同一 loopback 服务；托盘进程与 activity/capture 创建次数不增加 | 两次打开记录、监听所有者、runtime 状态 |
| 4 | 在 UI 显式点击“同意并开始记录”，等待一个监督周期 | tooltip 变为录制中；暂停和定时暂停可用，恢复禁用；采集只启动一次 | 前后计数与受控状态 |
| 5 | 选择暂停，等待至少两个采样周期 | tooltip 为暂停；活动/截图任务停止；记录/blob 不增加 | 前后计数、任务状态 |
| 6 | 选择“15 分钟暂停”，或为缩短测试使用注入时钟的合成测试 | 到期后同一 controller 自动恢复；若用户此前手动暂停，后续显式同意/读取不得覆盖暂停 | 定时测试结果、控制器状态 |
| 7 | 暂停后选择恢复 | 已同意时可恢复；撤权/拒绝/未知时拒绝并保持暂停 | API/菜单结果与持久状态 |
| 8 | 重新打开 UI 并点击“关闭界面” | 在本页显示“界面已关闭”和重新打开按钮；托盘仍在，loopback `/healthz` 仍可读，采集状态由托盘控制 | UI 关闭前后状态、`/healthz`、进程仍在 |
| 9 | 点击“重新打开界面” | 原页面恢复且记录/设置不丢；托盘进程仍是同一个 | 页面 ARIA、PID、计数 |
| 10 | 打开 UI 后再从托盘选择“退出” | UI server 停止、监听和端口释放；活动/截图任务、订阅和托盘图标移除；自有进程自然退出 | 退出码、`netstat` 无监听、无子进程、图标消失 |
| 11 | 在同一隔离目录重启一次并保持未同意/拒绝 | 不会创建采集任务；历史可查看；只有新的明确同意 transition 才可记录 | 重启状态与计数 |
| 12 | 已运行一个托盘时，再用相同数据目录启动第二个 `tray` | 第二实例在创建图标和 scheduler 前明确拒绝；退出第一个后可以重新启动 | 退出码、单实例锁结果 |

Explorer 重启时图标应重新出现；如需验证，使用专用桌面并记录端到端时间。
不执行真实用户目录、真实 Agent 会话或真实屏幕抓取以外的步骤。

## 脱敏结果模板

| 项 | 状态 | 实际观察 | 证据编号 |
|---|---|---|---|
| 原生图标和状态 tooltip | `BLOCKED` | 尚无授权桌面执行 | |
| 原生菜单状态/打开/暂停/15 分钟/手动恢复/退出 | `BLOCKED` | 尚无授权桌面执行 | |
| 反复打开不增加采集器 | `BLOCKED` | 合成 controller PASS；原生窗口 BLOCKED | |
| 只关闭 UI 时后台继续 | `BLOCKED` | 合成 HTTP PASS；原生关闭按钮 BLOCKED | |
| 托盘退出释放图标、进程、任务、监听和端口 | `BLOCKED` | 尚无授权桌面执行 | |
| Explorer 重启后图标恢复 | `BLOCKED` | 尚无授权桌面执行 | |

只提交候选 SHA、公开计数、布尔结果与已复核的合成/专用桌面证据。任何未执行项
保持 `BLOCKED`；在获准实测完成前，该能力不得写成真实 Windows 已验收。

## 授权实测记录（历史旧 UI 模式）

本节记录候选 `3f40bcd` 的旧浏览器/常驻 loopback 入口。当前按需独立 App 的真实
窗口、原生主题、关闭回收与全局快捷搜索按
[Windows 独立桌面 App 验收](DESKTOP_WINDOWS_ACCEPTANCE.md) 单独复验；旧记录不能被
当作新会话边界或 WebView2 窗口的实机通过证据。

候选 `3f40bcdafb0f2c508d3cb4d7877d1dc8e89ba97f`，Windows 11，隔离虚拟桌面
（4 → 5 → 4），默认浏览器绑定 `MSEdgeDHTML`，仅使用本轮合成目标、新临时加密
数据目录与 `Shell_NotifyIconW` 原生托盘。基线可见 Edge 窗口为 0，结束后也为 0，
未关闭任何既有窗口。

| 验收项 | 结果 | 脱敏观察 |
|---|---|---|
| 原生图标、tooltip 与未授权状态 | `PASS` | `Shell_NotifyIconGetRect` 返回真实矩形；原生窗口类存在；`recording_state=paused`，activity/capture 均未启动 |
| 原生菜单状态 | `PASS` | 未授权为 `Consent required`，活动态为 `Recording`，暂停态为 `Paused`；各动作启用/禁用符合清单 |
| 同一数据目录第二实例 | `PASS` | 第二个 `tray` 非零退出，首个进程继续运行 |
| 打开与反复打开 | `PASS` | Open 仅新建 1 个地址栏匹配本轮 loopback 的 Edge 窗口；再次 Open 后仍为 1 个窗口、1 个 ThenDock 进程，托盘 PID/窗口未变 |
| 关闭 UI 与重开 | `PASS` | “关闭界面”后 `/healthz` 仍可读，activity/capture 保持 active，记录未减少；重开后页面恢复且仍为同一托盘 PID |
| Explorer 重启 | `PASS` | 原 Explorer 停止后新实例恢复；`TaskbarCreated` 重新注册同一托盘窗口，`Shell_NotifyIconGetRect` 恢复，菜单仍可操作，托盘 PID/原生窗口未变，恢复耗时约 39.9 秒 |
| 暂停、恢复与定时暂停 | `PASS` | Pause 后等待 3 秒视觉记录零增长；Resume 恢复 active；Pause for 15 minutes 进入 paused（到期自动恢复仍由受控时钟合成回归覆盖） |
| 活动态 Exit 与资源释放 | `PASS` | 退出码 0；loopback 监听释放；托盘窗口移除；本轮仍打开的 Edge UI 在退出后关闭，无可见 Edge 窗口残留 |

原始报告只保留候选 SHA、布尔断言、计数和耗时，不包含账户名、机器名、真实路径或
真实窗口内容。
