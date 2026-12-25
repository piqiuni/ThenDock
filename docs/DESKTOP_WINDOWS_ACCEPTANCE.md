# Windows 独立桌面 App 验收

本清单只用于另行明确授权的专用 Windows 11 桌面和临时数据目录。自动化
Playwright、包校验及 `native-shell` 合成旅程不能替代下面的真实 WebView2 窗口证据。

## 准入与基线

- 使用便携包内 `bin/thendock-ui.exe` 及同一包内的 `thendock.exe`，记录候选包 SHA-256、
  Git commit、Windows 构建、WebView2 Runtime 版本与隔离数据目录。
- 仅用公开合成记录、合成 PNG 和临时 dpapi/口令模式；不得打开个人历史、截图或文档。
- 记录 `thendock.exe`、`thendock-ui.exe`、WebView2 子进程、窗口、监听端口和专用
  `%TEMP%/thendock-ui-session-*` 目录的基线。
- 由 `thendock tray` 创建会话；凭据只从受信任父进程 stdin 传入。检查进程 argv、
  页面 URL、日志和报告均不含 Bearer 或 CSRF。

## 自动化窗口生命周期工具

先运行无桌面副作用的合成自测：

```powershell
pwsh -NoProfile -File scripts/test-desktop-session-lifecycle.ps1
```

只有获得专用 Windows 11 桌面授权后，才可用同一候选包运行：

```powershell
pwsh -NoProfile -File scripts/verify-desktop-session-lifecycle.ps1 `
  -AuthorizedDedicatedEnvironment `
  -ThendockExe C:\isolated\thendock.exe `
  -CampaignId alpha-desktop-01 `
  -CandidateSha256 <64-hex-package-sha256> `
  -CandidateRevision <40-hex-git-commit> `
  -DeviceAlias approved-lab-device-01 `
  -ModuleConfigurationSha256 <64-hex-module-snapshot-sha256> `
  -ExpectedThendockExeSha256 <64-hex-thendock.exe-sha256> `
  -ExpectedThendockUiExeSha256 <64-hex-thendock-ui.exe-sha256> `
  -OutputPath C:\isolated\desktop-session-report.json
```

启动任何进程前，工具会计算实际传入的 `thendock.exe` 与 `thendock-ui.exe` 的
SHA-256，并要求两个显式期望值完全匹配；不一致时退出 2，不生成报告也不启动桌面。
报告只记录安全基名、实际哈希和匹配状态，不写本地路径。`CandidateSha256` 继续作为
既有 campaign 的候选包标识。

工具自行启动本轮 `thendock tray`，使用新的临时 DPAPI 数据目录和未授权初始状态；
不读取就绪 URL、会话凭据或个人数据，也不解析或保存子进程输出（仅排空管道避免阻塞）。
它覆盖冷启动无管理监听、托盘与
真实 `Ctrl+Alt+K` 复用、重复激活、主窗/浮窗关闭、UI 根进程崩溃、宿主崩溃、
重启及托盘正常退出，并至少执行 20 轮托盘/Hotkey 交替开关。每轮保留窗口角色、
完整本轮进程树、回环监听端口、临时 `thendock-ui-session-*` 目录、句柄、私有工作集
以及 GPU Process Memory 专用/共享内存的脱敏快照。
重复托盘/Hotkey 激活会直接比较相关可见顶层窗口的 HWND、所属 UI PID 和进程创建身份；
即使 UI 进程与回环端口未变，窗口被销毁重建后句柄变化也必须判为复用失败。

进程归属同时记录 PID 创建时间；已观测后代在父进程退出后仍可识别。任一必填指标
缺失或未知、UI/WebView2 后代或窗口/监听/临时配置残留、非回环监听、WebView2
未启动、错误退出码、私有工作集超过 200 MB 或专用显存未回到接近零均记为 `FAIL`。
工具只允许终止本轮已观测身份的进程并清理本轮创建的临时配置目录，禁止按进程名或仅按 PID 清理。
每次终止都在同一个 Win32 进程句柄上再次核对创建时间，PID 复用不得终止无关进程。
为使“接近零”可重复判定，工具要求关闭阶段专用显存绝对值不超过 1 MiB，且不超过冷
基线 1 MiB；两个限制必须同时满足，冷基线本身高于 1 MiB 时也不能以“已回到基线”
放行；原始数值和不可用原因仍逐阶段保留，不得把缺样写成零。
存在本轮进程时，空 GPU 计数器数据集必须标记未知并失败；只有计数器数据集存在但没有
本轮 PID 行时才记为实测零，无本轮进程则单独标记 `not_applicable:no_owned_processes`。
原始窗口标题和窗口句柄只在内存中用于固定角色识别与关闭目标；序列化报告只写各角色
计数，不写入标题文本或句柄值。
临时配置目录只有在精确随机目录名与同一观察中存活的 UI PID 及创建时间对应时才登记为
本轮 claim。清理仅使用这些精确 claim，并在删除前重新快照进程：所属身份仍存活或该 PID
已被其他进程复用时拒绝删除；临时根目录、目标目录及其后代包含重解析点也拒绝删除。

生产 `UiProcessChildLauncher` 为每次 UI 会话创建独立的匿名 Job Object，并启用
`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`。UI 根进程先以暂停状态启动；只有把该子进程
绑定到作业后才恢复它的线程，因此 WebView2 后代只能在已绑定的本轮作业中创建。
作业创建、配置、绑定或恢复线程失败时，启动路径会终止并回收该子进程。
正常关闭会终止作业并等待直接子进程；UI 根进程崩溃（`ui_crash`）时，存活的托盘宿主终止作业后立即安全回收该子进程对应的 `%TEMP%/thendock-ui-session-<pid>-<32hex>` 目录（核对进程已退出且根目录、目标及后代无重解析点）。托盘宿主正常退出或异常崩溃（`host_crash`）时，作业句柄被系统关闭，作业内剩余 UI/WebView2 后代随之终止；因此 `host_crash` 阶段允许单个已崩溃 UI 临时配置目录延迟到下一次 `thendock.exe tray` 启动（`restart_after_host_crash`）前由产品基于 `active-ui-session.pid` 安全回收并验证归零。实现不按进程名或全局进程列表清理。

隔离的真实 Windows 测试创建两个互不相关的父/后代进程树：关闭其中一个作业句柄只
终止其拥有的后代树，另一棵树保持存活；显式终止作业也会终止其完整树。该证据证明
内核级 containment；授权专用桌面上的真实托盘崩溃恢复仍须按下述实机清单复验。
工具存在、合成自测通过或清理成功都不等于真实桌面通过。

## 必测步骤

1. **首次启动与单实例：** 在 `thendock tray` 上执行 Open；确认只出现一个
   `thendock-ui.exe` 和主窗口，托盘未打开时无管理端口。再次 Open 只聚焦同一窗口，
   不新增进程或监听。
2. **主题：** 依次选择跟随系统、浅色、深色；确认页面与原生标题栏同步变化。退出并
   重启 UI 后从加密偏好恢复最后一次明确选择，`localStorage` 不是唯一来源。
3. **授权与暂停：** 未授权时查看历史可用但采集不启动；同意后状态同步托盘，拒绝后
   保持暂停。验证手动暂停、15 分钟定时暂停/恢复和重新打开后的状态一致性。
4. **OCR：** 默认关闭；开启后显示合成索引进度，取消/关闭会释放处理状态并同步清理
   派生文本。记录实际 OCR 结果，不能用按钮状态代替。
5. **模块与资源：** 打开模块面板，确认 8 个模块的配置态与生效态。关闭 `activity` 后
   `screen_capture` 必须显示依赖阻塞；显式恢复默认可重新生效。使用隔离损坏夹具确认
   `fail_closed` 告警、开关禁用与显式重置，并核对资源面板不显示本机路径或错误文本。
6. **快捷搜索：** 在另一应用位于前台时按 `Ctrl+Alt+K`，确认出现独立置顶搜索窗；输入
   中文短词、文件名、网址和带标点报错，验证 ↑/↓、Enter 打开主窗口并定位对应 Observation
   或 VisualEvidence、Esc 关闭且释放浮窗。再次触发不得创建第二个浮窗或 UI 进程。
7. **截图与关闭：** 选择合成加密证据，确认解密 PNG 在 WebView2 内显示；切换到无图或
   缺失记录后旧画面消失。分别使用窗口关闭按钮、系统关闭和托盘 Exit；普通关闭必须使
   `thendock-ui.exe` 退出、临时 WebView2 数据目录清理、会话监听在有界时间内关闭，
   后台 scheduler 在按钮/系统关闭路径保持运行。
8. **排障浏览器隔离：** 仅显式 `--diagnostic-browser` 才打开隔离 Chromium Profile；
   关闭窗口后监听释放，且不进入默认产品入口。
9. **资源与清理：** 连续开关 20 次，记录进程树私有工作集、线程/句柄和端口；关闭后
   应回到纯 `thendock.exe` 托盘基线。移除本轮计划任务、窗口和进程，并确认无凭据写入
   报告或磁盘。

## 自动化工具不能替代的桌面专项

以下步骤仍需在明确授权的专用 Windows 11 桌面上人工或交互执行，并在结果中记录
Windows 构建、WebView2 Runtime、应用版本、显示配置和合成输入；不得记录真实用户
路径、个人窗口标题或截图。

1. **微软拼音：** 在隔离测试账户启用微软拼音，输入带候选词的中文短语，确认组合态、
   候选窗、提交和取消均正常；退出重开后无重复输入、残留候选窗或卡死。
2. **跨应用热键：** 让一个专用合成前台窗口获得焦点后按 `Ctrl+Alt+K`，确认只创建
   一个快捷搜索浮窗；再次按键只聚焦，不新增 UI/WebView2 进程或监听。Esc 后回到
   原应用，后台托盘仍存活。
3. **多屏 DPI：** 使用至少两台显示器和 100%/125%/150%/200% 混合缩放，将主窗与浮窗
   移到各屏；确认文字、按钮、候选窗和 100%–200% 证据预览无裁切、重叠或不可点击。
4. **原生主题：** 依次切换跟随系统、浅色、深色，核对标题栏、原生窗口和页面主题一致；
   关闭并重开仍从加密偏好恢复。
5. **软渲染：** 确认专用测试环境实际使用 Microsoft Basic Render Driver/WARP 或明确的
   软件渲染路径，执行完整 20 次开关；不能用硬件适配器结果替代，也不能用应用内缩放
   替代多屏 DPI。

软件渲染、混合 DPI、微软拼音和原生主题均不能由合成 Playwright 旅程或
`verify-desktop-session-lifecycle.ps1` 的计数快照替代。

## 当前记录

2026-12-23 的本地与 CI 合成证据：

- `PASS`：最终集成生产组装审计确认 native tray 只发现打包的
  `thendock-ui.exe`，Open 与 `Ctrl+Alt+K` 复用唯一按需 UI 会话；旧浏览器仅由显式
  `--diagnostic-browser` 启用，裸 `run/ui` 强制从 stdin 读取一次性会话。
- `PASS`：受保护 API 覆盖时间轴、证据、授权、OCR、托盘、删除、恢复计划与模块/
  资源操作；Bearer、Host、Origin、CSRF 和 CSP 拒绝矩阵以及真实 Edge 页面注入测试
  通过。
- `PASS`：`thendock-ui` session 单测、`thendock-ui-webview` 5 个单测、三 crate 严格
  Clippy、`thendock-ui` 全量测试。
- `PASS`：`native-shell` 真实 Edge 页面回归（无 Playwright context HTTP 头）；验证
  Bearer/CSRF 请求头、URL 不含凭据、只读桥、认证 blob 截图与 revoke、主题/关闭 IPC。
- `PASS`：`restore-panel` 合成 Edge 页面回归；验证当前时间轴可见恢复目标预览、逐项
  处置/原因/版本提示、部分勾选、确认子集、取消、逐项结果和撤权错误，所有
  `/api/restore/**` 请求由 Playwright 合成桩应答且不启动外部应用。
- `PASS`：search、local-date、timeline-search、evidence-inspector、settings、
  settings-empty 继续通过；`timeline-search` 另验证 96/24/1 桶 UTC 边界、同轨密集
  卡片无重叠且逐项可点、timeline/search 中止与迟到响应丢弃，以及 Gap 固定安全原因
  不泄露任意详情。
- `PASS`：`modules-quick-search` 合成 E2E、模块/资源面板依赖与 `fail_closed` 显式重置、
  独立快捷搜索页认证、中文/路径/标点结果、方向键选择、Enter 目标 IPC 与 Esc 关闭；
  Rust 测试覆盖生产托盘热键注册/注销与同一 UI 会话命令复用。
- `PASS`（本地）：fmt、workspace all-targets tests、严格 Clippy、九条 `Mode CI`
  Edge 合成旅程、`test-verify`、模块生命周期门禁自测与 release-gates 合成自测。
  `Mode CI` 报告为 `status=PASS`、`selected_features=9`、
  `missing_required_features=[]`、`cleanup.status=PASS`、`scratch_removed=true`、
  `evidence_retained=true`。
- `PASS`（Windows Beta CI）：重复上述检查，并完成 13 文件/5 可执行包构建、整包
  verifier 与 verifier 反例测试。
- `PASS`（合成）：`scripts/test-desktop-session-lifecycle.ps1` 覆盖残留、缺样、
  非回环端口、错误退出、父进程崩溃后的已知孤儿识别、同句柄身份复核、候选二进制哈希
  不匹配、临时配置精确 claim/无关同前缀目录保护、最终判定路径及未授权 `BLOCKED`
  路径；Windows Beta CI 在构建候选包前自动重跑同一合成自测，本项未启动真实托盘或
  WebView2，也不能替代下表的授权实机步骤。
- `PASS`（合成）：生产 `UiProcessChildLauncher` 以暂停方式启动 UI 根进程，先绑定
  独立 `KILL_ON_JOB_CLOSE` Job Object 再恢复执行；分配/恢复失败会回收子进程。
  真实 Windows 隔离测试证明关闭一个作业句柄只终止其拥有的父/后代树，独立树继续
  存活，显式终止作业可回收完整树。
- `PASS`（授权实机自动化生命周期）：候选 `8bfec7c4b585890f0902c2188ca432d3b68a5356`
  （`ThenDock-Beta-0.1.0-windows-x64.zip` SHA-256
  `ffb346b6f330acb13b950f6e0d8855f019543671aed31daa7c142f1178cfaeef`，
  `thendock.exe` SHA-256
  `cbf124ebdb40dc0c8d954cd7421ae120bd855462adf832dccddde60c67bfdc1a`，
  `thendock-ui.exe` SHA-256
  `18d424a40384d24457c294a22c0846c2c6602da1ca1d32d948a0c8ff3a97f06e`），
  在授权 Windows 11 隔离虚拟桌面（`4 → 5 → 4`，Build `26300`、`AMD64`、8 逻辑核、
  WebView2 Runtime `159.0.4402.78`）执行 `scripts/verify-desktop-session-lifecycle.ps1`
  得到 `status=PASS`、`automated_desktop_lifecycle_claimed=true`、`failures=[]`、
  `20/20` 交替开关轮次全部通过（退出码 `0`）：
  - `cold_start`：私有工作集 `1.75 MB`、专用显存 `0.0 MB`、句柄 `196`、
    无 UI/WebView2 进程、无管理监听、无临时配置目录。
  - `tray_open` / `tray_reuse`：`128.934 MB` / `125.578 MB`，同一 `thendock-ui.exe`
    身份、主窗 HWND 与回环端口 `6480`（`6` 个 WebView2 子进程，`1` 个临时配置目录）。
  - `hotkey_open` / `hotkey_reuse`：`foreground_was_external=true`，真实跨应用
    `Ctrl+Alt+K` 复用同一 UI 与端口 `6480`（`138.879 MB` / `147.82 MB`，`1` 主窗 +
    `1` 快捷搜索浮窗）。
  - `quick_search_close`：`136.461 MB`，浮窗关闭而主窗保持 `1`。
  - `graceful_close`：`2.023 MB`、专用显存 `0.0 MB`、共享 GPU `0.0 MB`、句柄 `208`、
    `0` UI/WebView2/监听/临时配置目录。
  - `ui_crash` / `restart_after_ui_crash`：强制终止 UI 根进程后存活托盘立即终止作业
    并回收临时配置目录（`2.129 MB`、`0.0 MB` 显存、`0` 残留）；随后重开恢复正常
    （`130.5 MB`、`0.0 MB` 显存）。
  - `host_crash` / `restart_after_host_crash`：强制终止托盘宿主后内核
    `KillOnCloseJob` 立即清除全部进程/窗口/监听（`0` 进程、`0.0 MB` 显存，1 个已崩溃
    临时配置目录按设计延迟至重启）；重新启动 `thendock.exe tray` 后立即回收该目录
    （`1.793 MB`、`0.0 MB` 显存、句柄 `196`、`0` 临时配置目录）。
  - `twenty_cycles`：`20/20 PASS`；全阶段峰值私有工作集 `148.461 MB`（≤ `200 MB`），
    关闭后最大私有工作集 `2.406 MB`、最大专用显存 `0.0 MB`（≤ `1 MiB`）；第 1 轮关闭
    `1.969 MB` / `208` 句柄，第 20 轮关闭 `2.191 MB` / `211` 句柄。
  - `final_closed_baseline` / `tray_exit` / `post_tray_exit`：托盘正常退出码 `0`，
    退出后 `0` 进程、`0` 监听、`0` 临时配置目录。
  - 清理核对：`harness_cleanup.profiles_removed=0`（全部由产品自行回收）、
    `final_cleanup_processes_stopped=0`、`temporary_data_removed=true`、
    `cleanup_identity_mismatches_rejected=1`（PID 复用保护实际拦截），虚拟桌面恢复
    `4 → 5 → 4`。
- `BLOCKED`（人工/特殊硬件桌面专项，#57 保持开放）：
  - **多屏混合 DPI**（测试机仅 1 台活跃显示器）。
  - **软渲染 / WARP**（测试机为硬件显卡路径，非 Microsoft Basic Render Driver）。
  - **微软拼音交互式输入**（无人工值守输入与候选窗目视确认）。
  - **原生主题标题栏目视确认**（未在授权会话执行人工深浅/系统主题外观复核）。

### 候选 `35bba97`（Per-Monitor V2 DPI 修复后）授权实测记录

候选 `35bba979106013b191c1ddaed368214ef47f46e2`（`ThenDock-Beta-0.1.0-windows-x64.zip`
SHA-256 `45c1bc0c429f1e2bfc65cc1b6193feeb2e44b8bd9ec3c8e487fcbffc8e82b71c`，
`thendock.exe` SHA-256
`fd75be74db4f4e5524912677d3f55d056ebb05e674f5cf8294f5d366a7429e0a`，
`thendock-ui.exe` SHA-256
`18d424a40384d24457c294a22c0846c2c6602da1ca1d32d948a0c8ff3a97f06e`）：

- `PASS`（授权远端 Windows 11 自动化生命周期 v2）：`VD 4 → 5 → 4`，
  `scripts/verify-desktop-session-lifecycle.ps1` 得到 `status=PASS`、
  `automated_desktop_lifecycle_claimed=true`、`failures=[]`、`20/20` 交替开关通过
  （退出码 `0`）；峰值打开私有工作集 `145.812 MB`（≤ `200 MB`），关闭后最大私有工作集
  `2.477 MB`，关闭后最大专用显存 `0.0 MB`（≤ `1 MiB`），`tray_exit_code=0`，
  `profiles_removed=0`（全部由产品回收），`final_cleanup_processes_stopped=0`，
  `cleanup_identity_mismatches_rejected=0`。（注：同机首轮 `v1` 15/15 阶段与 20/20 轮
  通过，但收尾清理遭遇 `cleanup:run_owned_process_stop_failed`；复跑 `v2` 干净 `PASS`。）
- `PASS`（授权本机三屏混合 DPI 主窗与 `Ctrl+Alt+K` 浮窗 `PrintWindow` 视觉核验）：
  `DISPLAY2`（175%，`dpi=168`：`2240×1500` 主窗、`960×520` 浮窗）、
  `DISPLAY3`（100% 竖屏，`dpi=96`：`594×800` 响应式主窗、`514×297` 浮窗）、
  `DISPLAY1`（200%，`dpi=192`：触发真实 `WM_DPICHANGED` 按 2x 缩放）；三屏文字、
  按钮与快捷搜索提示均清晰无裁切、无重叠，核验后临时窗口截图已即刻删除。
- `PASS`（原生主题标题栏与加密持久化）：`light` 态 `DWMWA_USE_IMMERSIVE_DARK_MODE=0`
  （浅色标题栏与浅色页面一致），`dark` 态 `DWMWA_USE_IMMERSIVE_DARK_MODE=1`
  （深色标题栏与深色页面一致），无 `--theme` 重启后仍保持 `1`（从加密偏好恢复）。
- `BLOCKED`（#57 保持开放）：
  - **软渲染 / WARP**：三组 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`（`--use-gl=angle --use-angle=warp`、
    `--disable-gpu --disable-gpu-compositing`、`--use-gl=angle --use-angle=swiftshader --enable-unsafe-swiftshader`）
    均未在 `msedgewebview2.exe --type=gpu-process` 命令行出现软件渲染标志，严格不以硬件结果替代。
  - **微软拼音交互式输入**：已确认测试机安装微软拼音，仍待现场人工按键目视确认候选窗位置、提交与 `Esc` 取消。

任何未执行项保持 `BLOCKED`，不得以合成旅程或打包成功关闭真实桌面验收。
