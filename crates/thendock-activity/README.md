# thendock-activity

Windows 11 活动时间轴、工作区清单、运行标记与缺口恢复。本 crate 复用
`thendock-core` 的 `Observation`、`WorkspaceSnapshot`、`Gap`、`Clock` 和
`ContextStore` 契约，不定义第二套数据模型。

## 模块边界

- `ActivityEngine` 是纯确定性状态机，通过注入的 `Clock`、`ActivitySink` 与
  `RunMarkerStore` 推进时间和持久化结果，不直接调用桌面 API。
- `windows::WindowsActivityProvider` 是 Win32 平台边界，只实现
  `ActivityProvider` 的采集、钩子与停止释放；自动化测试不实例化它。
- `FileRunMarkerStore` 用同目录临时文件加原子重命名保存运行标记，用于异常
  退出恢复；进程内测试也可使用 `MemoryRunMarkerStore`。

## 验收语义

### 前台活动与计时

- 前台切换通过 `ActivityEvent::ForegroundChanged` 记录，输出带
  `SourceKind::Activity`、适配器 `windows-activity` 的 `Observation`，其负载为
  `ActivitySegment`。
- 相邻片段首尾相接，零时长片段不写出，因此快速切窗不会重复计时。同一窗口
  句柄若对应不同稳定对象身份会切开片段；原始句柄不能充当 `stable_id` 或
  `object_id`。
- 跨日时按 UTC 或 `day_boundary_offset_secs` 指定的本地午夜切分，并写入
  `day_key` 与 `split_index`。
- 已知最后输入时间且超过 `idle_threshold_secs` 后，离席区间从最后输入时间
  （不早于当前片段起点）开始记为 `GapReason::Idle`；锁屏、暂停同样只写缺口。
  恢复输入后才重新开始工作片段，解锁无近期输入时进入离席，事件到达前也会先
  结算已超时的离席区间。

### 工作区清单

- `ActivityConfig::default().snapshot_interval_secs` 为 300 秒（五分钟），可通过
  配置调整并按周期对齐调度；暂停、锁屏和离席期间不生成清单。
- `WorkspaceState` 包含前台、后台、最小化窗口、显示布局和每个窗口的虚拟桌面
  归属。写入 `WorkspaceSnapshot` 时只保留稳定身份、`pid` 提示、位置和恢复入口，
  不保存窗口句柄字段；跨重启对象身份不依赖旧句柄。
- 窗口优先使用 `stable_id`，缺失时退化为应用级 `app:<name>`，不会把纯数字、
  十六进制或 `hwnd` 标签认作稳定身份。

### 停用与异常恢复

- 默认每 30 秒及结构变化时写入运行标记检查点。异常退出后再次 `start` 会把
  标记中的未结片段或缺口补到最近心跳，再为心跳至重启之间写入
  `GapReason::Crash`；正常 `stop` 写 `LifecycleState::Clean`，重启不会产生
  虚假的崩溃缺口。
- `ActivityCollector::stop`（以及 `Drop`）发送停止命令并等待工作线程退出，
  调用 `provider.stop()` 解除 WinEvent 钩子与 COM 初始化，随后关闭未结片段和
  缺口并写入干净标记；停止后的 provider 事件不再投递。

## 隐私与验证范围

在 Issue #4 的隐私排除、暂停授权和加密生命周期接入前，禁止启动
`WindowsActivityProvider` 或读取真实桌面。自动化测试只构造合成窗口、合成
布局、人工时钟和临时标记文件，不读取真实截图、窗口标题、浏览器历史、路径
或本机工作记录。

尚未在真实 Windows 11 会话实测的能力包括：WinEvent 钩子安装与卸载、真实
锁屏桌面的识别、多显示器与 DPI 布局、真实虚拟桌面归属，以及睡眠/休眠恢复。
这些项目必须在隔离且获授权的测试环境中单独出具实测记录，不能用合成测试替代。

## 验证命令

```pwsh
cargo test -p thendock-activity
cargo check -p thendock-activity
cargo check --workspace
```
