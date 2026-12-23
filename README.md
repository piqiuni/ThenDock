# ThenDock · 时光坞

> Return to where you left off. 找到上次停下的地方，接着做。

ThenDock 是面向 Windows 11 的本地工作现场恢复工具，使用 Rust 实现。当前已有生产组合根与 `thendock` UI/CLI/MCP 入口、逐条加密的 SQLite 元数据与 blob、隐私生命周期、`doctor` 健康检查，以及预览优先的恢复适配器装配；自动化验收仍只用临时目录与合成数据，真实屏幕/活动采集和第三方应用恢复尚未完成真实 Windows 验收。

想象一下：周五你在改实验代码，周一只记得当时查过一个报错。搜索错误文本，在时间轴上找到周五下午的记录，核对当时打开的网页、VS Code 工作区和 Agent 会话。勾选需要的几项，再恢复到今天的屏幕上。

**关键区别：看见过去，不代表能重开过去。** 截图帮你辨认现场；文件路径、网址、工作区和会话标识才是重新打开内容的依据。文件已更新、会话失效或只有截图时，ThenDock 应在操作前说明差异，不自动回滚文件或重跑任务。

## 设计文档

- [需求与验收场景](docs/PRD.md)
- [概念、参考系统与待验证问题](docs/RESEARCH.md)
- [架构与数据流](docs/ARCHITECTURE.md)
- [性能预算](docs/PERFORMANCE.md)
- [隐私与权限](docs/SECURITY.md)
- [应用适配器](docs/PLUGINS.md)
- [路线图](docs/ROADMAP.md)
- [公开边界与忽略规则](docs/PUBLICATION.md)

## 生产入口与本地工作上下文

`thendock.exe` 是主应用入口，`thendock-cli.exe` 与 `thendock-mcp.exe` 复用同一加密存储、授权与 `ApplicationService`；`thendock-ui.exe` 是按需启动的独立 wry/WebView2 桌面子进程，只经 stdin 接收该次会话的高熵凭据。数据目录通过 `THENDOCK_DATA_DIR` 隔离；Windows 默认用 DPAPI 保护主密钥，也可用 `THENDOCK_PASSPHRASE` 口令模式。用法与边界见 [Windows Beta 打包与验证](packaging/windows-beta/README.md) 和[本地工作上下文](docs/LOCAL_CONTEXT.md)。

Office 文档恢复默认使用 `THENDOCK_OFFICE_SUITE=auto`（优先 Microsoft，缺失时发现 WPS）；可在启动前设为 `microsoft` 或 `wps` 强制套件，非法值、未知身份和跨套件计划不会启动。

自动化测试在临时目录运行，不读取真实的屏幕、浏览器历史、Agent 会话或本机工作记录，也不访问外网。Windows 活动监听与 GDI 截图后端已接入生产默认运行时，原生 Windows 托盘宿主也可由 `thendock tray` 启动；真实桌面图标与菜单交互、多屏、第三方应用会话检查与恢复执行仍未完成真实 Windows 验收。

## 持续运行与后台生命周期

`thendock run` 和 `thendock ui` 是由受信任父进程供给一次性会话的隔离 UI 进程，必须从 stdin 读取
`--session-stdin` 凭据；管理 API 与 `/healthz` 强制 Bearer、精确 Host/Origin、写请求 CSRF 与
CSP。`--diagnostic-browser` 是显式排障入口：在隔离浏览器配置中启动本机默认支持的
Chromium 浏览器，并通过仅本机的调试通道注入页眉，凭据不进入 URL、命令行或日志。
`thendock tray` 持有原生 Windows 通知区图标和唯一 scheduler；没有打开的 UI 时不监听本地
HTTP 管理端口，每次 Open 才创建独立会话并拉起或聚焦唯一 `thendock-ui.exe`，子进程退出、
主窗口关闭或显式诊断浏览器关闭会在有界时间内撤销监听而不停止后台 controller。首次启动
没有记录授权时运行时保持暂停，不创建活动
监听或截图任务；必须在 UI 点击“同意并开始记录”，或执行 `thendock consent --grant` 后才可记录。
`thendock consent --decline` 持久化拒绝且仍可查看历史。`tray` 不接受 `--no-runtime`；该开关
只用于隔离的普通 UI 测试或不采集的冒烟。

- 后台监督线程统一管理 Windows `ActivityCollector`（前台、锁屏、空闲与工作区）、`CaptureEngine` 定时 tick，以及 `LifecycleService::purge_expired` 定期清理。
- 截图 tick 默认每 5 秒检查一次（`THENDOCK_CAPTURE_TICK_INTERVAL_SECS`，1–60），到期清理默认每小时执行并在启动时立即执行一次（`THENDOCK_RETENTION_PURGE_INTERVAL_SECS`，60–86400）；历史默认保留 30 天。
- 暂停与记录授权统一来自 `RecordingController`。未同意、拒绝、未知或暂停状态都不能恢复采集；UI 托盘的暂停/恢复会暂停活动监听并关闭抓取会话，恢复后不会补跑暂停期间的截图 tick；暂停期间过期清理继续执行。授权记录损坏或版本未知时按 `unknown` 拒绝。
- 每次显式保存授权都会生成新的加密 transition 标识。已运行的无参数 UI/`run`/`ui` scheduler 在每个监督周期（默认 250 ms）对账该持久标识：另一进程写入 `denied`、`undecided` 或 `unknown` 后，当前进程会撤销内存授权并停止 activity/capture，不再继续写入；随后显式写入新的 `granted` transition 会启动一次。用户手动暂停后，重复读取或再次保存 `granted` 不会越过暂停自动恢复，必须由用户明确执行恢复。
- 独立模块开关通过 `thendock modules [--enable A,B] [--disable A,B] [--reset-defaults] [--json]` 管理，并以加密配置持久化。`screen_capture` 依赖有效的 `activity` 隐私清单；停用活动会同时停用截图。`ocr` 默认关闭，生产组合根通过 `ModuleStateSource::availability(Ocr)` 向按需 OCR worker 暴露统一资源门禁。MCP、恢复适配器及 Agent 适配器在执行前复核开关；配置损坏时所有模块按 fail-closed 停用，需显式 `--reset-defaults`。
- 独立 App 的“模块与资源”面板展示同一套 8 模块配置态、生效态、依赖阻塞、资源策略延后原因与运行计数，并为损坏配置提供显式恢复默认入口。常驻托盘注册全局 `Ctrl+Alt+K`，按需复用唯一 UI 会话打开独立置顶快捷搜索窗，支持中文短词、文件名、网址和带标点报错，以及方向键、Enter 定位与 Esc 关闭。
- 生产 OCR 使用本机 Windows.Media.Ocr，默认关闭且不下载语言包；只处理经隐私遮罩后由生产采集保存、并带独立加密资格标记的视觉证据。启用后新捕获的合格证据会直接通知空闲 worker 入队，无需重启或全表重扫；停用时不会入队，重新启用再对账补齐。预填 `ocr_text` 不计作识别成功；停用、取消、删除或保留期到期会停止 worker、释放识别语言缓存并同步清理派生状态与搜索数据。
- UI 主题由应用按数据目录加密保存，点击主题按钮或传入 `--theme` 会更新该设置；浏览器 `localStorage` 只作当前源的绘制缓存，因此主题可随同数据目录在新端口恢复，筛选与选择等临时页面状态不作跨端口承诺。
- 普通 `run`/`ui` 中，UI 窗口关闭、诊断浏览器退出、Ctrl+C 或 `--duration` 到期都会停止活动监听、释放抓取会话、等待后台线程退出并注销录制状态订阅。`tray` 中的 UI 子进程或诊断浏览器退出只撤销本次会话监听，后台 controller 和 scheduler 保持；重复 Open 只聚焦已有实例。托盘“Exit ThenDock”、Ctrl+C 或 `--duration` 才停止任务并关闭任何仍存活的会话子进程。原生菜单提供状态、打开、暂停、15 分钟暂停、手动恢复和退出；菜单不能授予记录同意。每个数据目录用一个 Windows 命名互斥锁阻止第二个托盘宿主重复创建 scheduler。

运行时可注入合成 provider、时钟与 tick hook；自动化测试不会触碰真实屏幕或用户数据。生产默认使用 Windows Win32 活动提供器与 GDI 截图后端，但**真实 Windows 11 原生托盘交互、多屏、第三方应用、连续 8 小时和干净安装验收尚未执行，不能把合成测试视为实测通过**。专用授权桌面步骤见 [Windows 原生托盘验收](docs/TRAY_WINDOWS_ACCEPTANCE.md)。

独立 App 壳层的合成与实机边界见 [Windows 独立桌面 App 验收](docs/DESKTOP_WINDOWS_ACCEPTANCE.md)。当前真实 WebView2 窗口交互受远端环境不可达影响，保持 `BLOCKED`。

自动化的模块启停与回落见[模块验证地图](.cursor/skills/verify-thendock/features/modules.md)。真实逐模块测量只允许在另行授权的专用 Windows 桌面通过 `scripts/measure-module-lifecycle-session.ps1 -AuthorizedDedicatedEnvironment ...` 执行；启动器只在内存生成一次性会话，并经受控 stdin 管道交给隔离 UI 与测量子进程。当前仓库不包含该实机结果。

## 开源状态

项目采用 MIT License。当前仓库只公开设计文档和后续可复用的程序代码，不公开任何个人工作记录。

发布前请用 `git status` 和 `git diff --cached` 检查待提交内容。ThenDock 的采集数据、截图、OCR、Agent 会话、浏览器历史、文件路径、备份和密钥都属于本地私有数据。
