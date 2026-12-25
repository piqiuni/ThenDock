# ADR 0002：独立桌面壳的 GPUI Go/No-Go 与 WebView2 回退

- 状态：已接受
- 日期：2026-12-23
- 关联：ADR 0001、Issue #49、Issue #51

## 背景

ThenDock 的独立桌面壳必须同时满足三项边界：

1. 常驻托盘进程继续使用纯 Rust/Win32，不链接 GPUI、wry、WebView2 或 GPU 渲染依赖。
2. 独立 UI 子进程只消费托盘宿主创建的受控一次性会话，关闭窗口后进程与会话监听立即释放。
3. 在采用渲染框架前，必须保留可复现的 Windows 11 实机证据，不能用合成测试、本机
   `cargo check` 或应用内缩放冒充真机门槛。

ADR 0001 规定核心工作区 `rust-version = "1.80"`。GPUI 使用 Rust 2024 edition，并在其
官方 README 中明确不承诺 MSRV、跟随最新 stable 演进；因此不能把更高工具链要求静默
升级到整个产品工作区。

## 评估版本与许可证

原型固定以下精确版本，不使用浮动版本：

| 组件 | 固定版本 | 许可证 | 来源 |
|---|---|---|---|
| GPUI | `gpui 0.3.0` | Apache-2.0 | `zed-industries/gpui` |
| Windows 平台层 | `gpui_platform 0.3.0`、D3D11 与 Win32 平台 crate `0.3.0` | Apache-2.0 | `zed-industries/gpui` |
| 组件库 | `gpui-component 1.1.0`、`gpui-base 1.1.0` | Apache-2.0 | `longbridge/gpui-kit` |
| 回退 WebView 壳 | `wry 0.57.4`、`tao 0.37.3`（`rwh_06`） | Apache-2.0 OR MIT | `tauri-apps/wry`、`tauri-apps/tao` |

`gpui-component 1.1.0` 是本次组件层评估对象；原型只用其 `InputState` 验证微软拼音
组合输入，不将 75+ 组件视为已验收 UI 组件库。回退方案不依赖 GPUI 或该组件库。

## 工具链与 MSRV 策略

- 根 `Cargo.toml` 的 `workspace.package.rust-version` 保持 `1.80`；常驻托盘及所有
  既有产品 crate 继续继承 ADR 0001 的工具链下限，不因 UI 评估而静默升级。
- 只有可选的 `thendock-ui-gpui` 与 `thendock-ui-webview` 在自身 manifest 中显式声明
  `rust-version = "1.90"`。`gpui 0.3.0` 使用 Rust 2024（至少 1.85）且不保证 MSRV；
  `wry 0.57.4` 声明至少 1.85。`1.90` 是这两个独立 UI crate 的保守评估基线，不是核心
  工作区的升级，也不代表上游未来版本继续支持该基线。
- 实际编译与测试环境为 `rustc 1.100.1` / `cargo 1.100.1`（Windows MSVC）。CI 继续
  使用 stable；高 MSRV 必须留在独立 UI crate，GPUI 升级还要重新执行构建、依赖隔离
  和本 ADR 的 Windows 实机门槛。
- `Cargo.lock` 是渲染依赖的可复现边界。新增 GPUI、组件库与 wry/tao 均固定版本；
  托盘二进制及其生产组合根不得出现这些包。

## 原型与隔离

新增两个独立工作区 crate：

- `crates/thendock-ui-gpui`：仅用于 Go/No-Go 的 GPUI 原型。包含微软拼音输入控件、
  中文标题、640×360 合成 PNG、100%/125%/150%/200% 应用内缩放、浅/深主题与关闭即退出。
- `crates/thendock-ui-webview`：保守回退的最小 `wry`/WebView2 独立窗口。它使用独立
  WebView2 数据目录、内联静态 HTML、禁止外部资源和脚本的 CSP，并拒绝新窗口请求。
  后续 #52 在这一骨架上接入 #50 的一次性会话；凭据仍只能经 stdin/匿名管道下发。

两个原型都不被测进 `thendock-app`。`scripts/test-gpui-gate-isolation.ps1` 用
`cargo tree` 同时检查：托盘生产图不含 GPUI/wry/tao/WebView2；GPUI 原型含固定
`0.3.0`/`1.1.0`；WebView2 回退含固定 `0.57.4`/`0.37.3`/`webview2-com 0.39.x`。

合成图片由 `scripts/generate-gpui-gate-fixture.ps1` 生成：640×360 PNG、中文标题、
四色条、棋盘格与 1 px 边界，不含真实桌面内容；已检入的脱敏夹具 SHA-256 为
`40a8e15288a83f050b27a0a239619baec4fe75f3ad019e1cea1966129762fe43`。

## Windows 11 硬门槛结果

本轮在获得授权的 Windows 11 隔离虚拟桌面执行时段，远端 `piqiuni` 的 SSH/网络连接
持续不可达；现场只读核对还显示当前仅有一个活动显示器（2560×1600，活动显示适配器为
Intel UHD）。没有启动、截图、输入或推断任何本次实机窗口。

| 硬门槛 | 状态 | 证据与边界 |
|---|---|---|
| 微软拼音组合态输入与候选窗位置 | `BLOCKED` | 远端不可达，未执行真实输入；合成输入控件与日志通道不作为实机通过 |
| 中文字体与合成 PNG 100%–200% 缩放清晰度 | `BLOCKED` | 合成 PNG 与本地构建/单测通过；未取得真实 GPUI 窗口像素证据 |
| 125%–200% 多屏缩放拖动 | `BLOCKED` | 授权现场仅一个活动显示器；应用内按钮切换不算多屏 DPI 门槛 |
| 虚拟机/远程桌面软渲染稳定性 | `BLOCKED` | 未确认处于 Microsoft Basic Render Driver/WARP；不能把硬件 Intel 适配器误报为软渲染 |
| 连续 20 次开关后进程退出、显存与句柄回落 | `BLOCKED` | 远端不可达；未以脚本存在或本地编译代替真实循环结果 |

没有把上述 `BLOCKED` 记作失败，也没有把本地 `cargo check`、单测或合成夹具记作实机
`PASS`。可复用的实机脚本留在本轮被忽略的验收工件区，等远端恢复后必须原样执行并
补齐报告；届时成功项仍须与当前 `BLOCKED` 分列，不能合并成已通过历史。

## 决策

**保守 No-Go：本轮不锁定 GPUI 作为生产桌面壳，改用极薄的 wry/WebView2 独立子进程
回退。**

理由不是任何硬门槛被观测为失败，而是 Go 的前提是全部硬门槛 PASS；当前四项仍为
`BLOCKED`，无法证明中文 IME、多屏 DPI、软渲染与资源全回落同时成立。继续把 GPUI
设为生产前置条件会阻塞 #52–#57，因此按规格的 No-Go 分支推进，同时保留 GPUI 原型、
固定版本和复验入口，不把保守决策写成对 GPUI 能力的否定。

回退的最小改动面：

1. 保持 ADR 0001 与 #50 的进程边界、Host/Origin/CSRF/CSP 与一次性会话契约不变。
2. #52 在 `thendock-ui-webview` 中用 `tao` 创建独立原生窗口，用 `wry` 承载本地受控
   会话页面；WebView2 使用每次会话独立的临时数据目录。
3. 托盘只启动 UI 子进程并通过 stdin/匿名管道交付凭据；UI 关闭或崩溃由 #50 宿主关闭
   会话监听，托盘二进制不增加 WebView2 或 GPU 依赖。
4. 旧浏览器页只作为显式排障模式保留；所有产品界面在此壳内复用既有 Rust 后端契约。
5. 若未来必须重新评估 GPUI，应先获得多屏与强制软渲染环境，重跑本 ADR 的全部实机
   门槛并新增 ADR；不能仅凭新的上游版本删除这些证据要求。

## 本地验证边界

- GPUI 原型：`cargo check`、release 构建、2 个单测与严格 Clippy通过；这些只证明依赖
  可解析、原型可编译和合成夹具/选项契约成立。
- WebView2 回退：`cargo check`、1 个 CSP 单测与严格 Clippy通过；尚未宣称在真实桌面
  打开或完成 #52 功能。
- 依赖隔离：由 `test-gpui-gate-isolation.ps1` 检查生产托盘与两个原型依赖图分离。
- Windows 11 实机硬门槛全部保持 `BLOCKED`，因此本 ADR 不提供 GPUI Go 结论。
