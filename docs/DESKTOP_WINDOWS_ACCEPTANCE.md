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
- `BLOCKED`：授权远端 `piqiuni` 网络/SSH 不可达；未运行真实 wry/WebView2 窗口，未声明
  原生关闭、主题栏、数据目录清理、跨应用全局热键或 20 次资源回落通过。

任何未执行项保持 `BLOCKED`，不得以合成旅程或打包成功关闭真实桌面验收。
