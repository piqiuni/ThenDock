# `thendock-ui`

Issue #6 的本地时间轴与证据管理界面。它用 Rust/Axum 提供授权查询与静态 UI，默认仅绑定
`127.0.0.1:0`，每次绑定生成新的 256-bit Bearer 与 CSRF 凭据。`/api/*`（含恢复 API）和
`/healthz` 强制 Bearer、精确 Host/Origin、写请求 CSRF 与严格 CSP；静态壳本身不包含记录数据。
生产 `thendock.exe ui --session-stdin` 从受信任父进程的 stdin 读取会话，`tray` 只在该 UI
子进程存在时创建监听。`--diagnostic-browser` 使用隔离 Chromium 配置并通过本机调试通道向真实
页面注入认证头，不把令牌写入 URL 或命令行。本 crate 的 `UiService::demo()` 只供合成测试。

## 功能

- 按日期、粒度、来源、应用、项目和时间范围筛选；中文短词、文件名、网址与带标点报错可重复命中。快速连续查询会中止旧请求并丢弃迟到响应，加载态不阻塞筛选控件；同轨密集事件按实际布局分行，保持独立可点。
- 分来源显示实际观测时间、时间差、当前/过期/失效状态和缺口；缺口 UI 只使用固定安全原因与时间，不渲染任意后端详情。
- 并排查看证据画面、结构化对象与采样校验；画面支持 100%/150%/200% 缩放、滚动查看和重置，删除前需两次确认并实时检查 `delete` 权限，成功后同步清除时间轴、统计、缩略图/派生 OCR 与在途画面请求。快捷搜索、CLI、管理视图复用同一授权过滤。
- 受控 `/api/restore/*` 接口复用共享 `ApplicationService`，支持无副作用预览、选择性一次性确认和显式取消；版本变更提示与逐项结果不丢失。
- 时间轴“恢复计划”面板只预览当前可见且带可恢复目标的观测，逐项展示处置、原因与版本变化提示，允许部分勾选、一次性确认、取消，并隔离逐项结果与撤权错误。
- 受控 `/api/modules`、`/api/modules/toggle`、`/api/modules/reset` 与 `/api/resources` 接口位于按需会话的一次性 Bearer/Host/Origin/CSRF/CSP 保护下，并要求 `manage` 权限；它们通过生产 `UiModuleProvider` 直接读写共享 `ModuleController`，返回全部 8 个模块的配置态、生效态、依赖/策略阻塞原因与 `fail_closed`，资源快照同时包含观测/证据/缺口计数和调度器/Capture 的数值状态。
- `UiShellCommand`/`QuickSearchController` 提供常驻宿主到按需 UI 会话的纯 JSON 控制协议：`Ctrl+Alt+K` 首次打开、重复触发聚焦、回车携带 Observation/VisualEvidence 目标打开主窗口、Esc 显式关闭。真实独立窗口与全局快捷键绑定仍由后续桌面壳和托盘集成提供。
- OCR 默认关闭，启用后仅在空闲时处理并显示进度；关闭、删除证据或清除派生结果会停止 worker 并同步清理。
- 支持浅色、深色、跟随系统；生产装配把主题作为加密的应用偏好按数据目录保存，浏览器
  `localStorage` 只作同源绘制缓存，因此选择可跨端口重启保留。生产 UI 的托盘暂停/恢复和
  15 分钟定时暂停通过 `TrayControl` 驱动同一个 `RecordingController`。普通 `run/ui` 关闭窗口或
  诊断浏览器退出会退出 UI server 与运行时；原生 `tray` 只在按需 UI 会话存活时监听，关闭 UI
  或子进程退出会撤销该监听，后台 controller 和 scheduler 继续运行。本 crate 的 demo 生命周期
  仍保留内存中的托盘状态供合成测试。

## 验证

`cargo test -p thendock-ui` 使用合成数据与本地回环 HTTP 服务，覆盖检索、时间轴、权限一致性、OCR 生命周期、主题、共享托盘控制、受控恢复/模块/资源 API、快捷搜索壳协议与服务端 API/窗口退出行为。

## 未实测限制

- 本 crate 不提供演示可执行文件；生产独立窗口由 `thendock-ui-webview` crate 产出的 `thendock-ui.exe` 承载，它从 stdin 读取本 crate 的 `UiSessionLaunch`。普通隔离 `run/ui` 仍需受信任父进程提供 `--session-stdin`，真实采集和本地 Windows OCR 由应用运行时装配，原生托盘由 `thendock tray` 装配。
- 未在真实 Windows 11 桌面与多显示器环境验收 WebView2 窗口、全局快捷键、托盘图标和真实截图；当前远端不可达时保持 `BLOCKED`。
