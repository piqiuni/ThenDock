# 性能预算与验收草案

以下是目标，不是跑分。默认均衡模式，优先保证交互流畅。

| 场景 | 目标 |
|---|---|
| 后台常驻进程合计 | 内存不超过 200 MB，独立显存接近零 |
| 空闲 / 正常办公 | 整机归一化平均 CPU 分别不超过 0.1% / 1% |
| 每月新增存储 | 目标不超过 5 GB，分列图像、索引和备份 |

记录机器、分辨率、模块配置与采样时长。先测无采集基线，再测单屏、双屏、频繁切窗和连续办公八小时。统计进程组私有工作集、提交量、CPU、磁盘写入和交互卡顿；扩展增量和按需任务峰值另列。

逐项启停模块，核对监听、进程、缓冲区和内存回落；不能只看配置开关。高负载、电池、游戏和演示场景优先延后索引、减少截图，标记缺失原因。恢复负载后不得开启用户已关闭的模块。

生产模块生命周期和合成验证入口见
[模块功能地图](.cursor/skills/verify-thendock/features/modules.md)。真实逐模块
采样只允许在另行授权的专用 Windows 桌面执行
`scripts/measure-module-lifecycle-session.ps1 -AuthorizedDedicatedEnvironment ...`。
启动器复用受控一次性 UI 会话，凭据只经受控管道传递。
该脚本复用进程树私有工作集、归一化 CPU 与写盘增量采样，并补充线程、句柄、
监听、捕获缓冲和模块生效状态；合成测试的数值不得填入真实测量报告。

本地 OCR 使用同一可执行文件的受控 worker 子进程，验证了同时最多一个识别任务
（1 → 0）、启停与重复循环后不残留自有子进程、停用后父进程线程/句柄和 IPC
线程退出、子进程内已加载语言引擎缓存清空（合成标签 1 → 0），以及父进程异常
退出时由 Job Object 回收子进程。WinRT 线程与语言引擎句柄只存在于子进程，不计入
主进程常驻状态；测量关闭阶段的资源差额时仍把该产品子进程计入，仅显式排除
`conhost.exe`/`OpenConsole.exe` 系统控制台宿主。Windows 首次调用
`CreateProcessW`/`CreatePipe` 时会在父进程懒加载 `EtwRegistration`、`Key` 和
`File` 三个 OS 缓存句柄；UI/tray 启动在模块基线前用不带数据、立即退出的内部
prewarm 入口初始化它们，因此后续 OCR 启停循环仍按零线程/句柄容差判定，不能把
一次性 OS 缓存误记成 OCR 资源，也不放宽阈值。本机临时隔离探针中
`repeat_cycle_closed` 回到含预热的 closed baseline，但首个 `disabled` 阶段仍见
1 个瞬时句柄；因此保留严格零容差，并由安静的专用 Windows 桌面给出最终结论，
不能用调高容差掩盖。该生命周期计数不是 RSS、CPU 或八小时场景的实测替代。
入口见[本地 OCR 功能地图](.cursor/skills/verify-thendock/features/ocr.md)。

2026-12-22 的授权 Windows 11 隔离虚拟桌面完整运行（候选 `3f40bcd`）已完成 6 个
模块、48/48 原始阶段 JSON 均为 `dataset_ready=true` 且无采样缺口。`screen_capture`
回到基线；`activity`、`ocr`、`agent_adapters`、`restore_adapters`、`mcp` 仍出现
1–4 个线程/句柄瞬时差，严格零容差门禁判为 `FAIL`，因此 #31 保持开放。该轮所有
阶段监听数保持 1、捕获缓冲保持 0，所有关闭阶段的私有工作集均未超过各自基线的
4 MB 容差。

2026-12-23 的测量工具修复（PR #67）在不改变冷基线、显式隔离和零容差的前提下，
逐模块关闭无关任务并复用单一 `/healthz` HTTP 连接。候选 `3f40bcd` 的新一轮真实
Windows 11 运行仍为 `FAIL`：`ocr`、`agent_adapters`、`restore_adapters` 严格
回落；`activity` 关闭后多 1 个句柄、`screen_capture` 两个关闭阶段多 1 至 2 个
线程、`mcp` 重复关闭多 1 个线程。独立 Handle64 分项探针在相同持久连接下记录
`activity` 两轮均为 `185 -> 211 -> 185` handles，各 handle 类型归零，启用时
新增的线程 ID 均退出。该分项证据说明 Activity 自有对象已释放，但不能替代严格
聚合门禁，也不能据此关闭 #31。

随后 `/healthz` 统一进入一次性 UI 会话的 Bearer/Host/Origin 保护层，旧探针的匿名
请求因此返回 `401 session_required`。测量入口已恢复为只经受控 stdin 管道接收本轮
会话，HTTP 客户端在内存中携带一次性 Bearer、Origin 与 CSRF 头，并继续复用同一
连接；ReadyFile 还必须与目标可执行路径及其根 PID 拥有的监听端口一致。受信任的
`scripts/measure-module-lifecycle-session.ps1` 在内存中生成会话并分别通过管道交给
隔离 UI 与测量子进程，凭据不进入参数、文件、URL、环境变量、报告或日志。
`scripts/test-module-lifecycle.ps1` 用隔离生产 `thendock.exe ui --no-runtime` 验证
匿名、错误、串实例和过期会话被拒绝，正确会话可读回实例状态与捕获缓冲字段，拒绝
过程不修改模块配置。该结果只证明测量传输和清理，不能替代当前候选的授权实机测量；
修复后的六模块零容差重测仍为 `BLOCKED`，#31 不得据此关闭。

每个原有生命周期阶段还会并发执行受限的对象身份连续性诊断：持久 sidecar 在
严格阶段开始前收到请求，阶段结束时只检查响应是否已经完成，不等待未完成请求，
因此不增加阶段间等待或睡眠。诊断对归属进程的线程记录 TID 与启动时间，对句柄
记录通用 OS 类型与仅在内存中用于相等的不透明身份。它比较基线、启用、关闭与
重复关闭，区分稳定残留、仅瞬时出现和诊断缺样，诊断字段只保留
`Event`、`File`、`Thread`、`Other` 等通用类型计数以及安全结论，
不写 PID、句柄值、对象地址或命令，也不新增或删除 48 个阶段。诊断缺样显示为
unavailable，不能当作已释放；任何分项结论都不能覆盖严格聚合门禁。默认仍保持
六模块、两轮、原采样间隔、零线程/句柄容差和 4 MB 内存回落容差。

句柄类型映射会短暂调用 `DuplicateHandle`，在 sidecar 中增加一个内核对象引用；
每个临时副本都在快照返回前关闭，且不读取对象名称或路径。系统级句柄表缓冲区、
条目数和类型探测次数均有固定硬上限，超过上限时仅该诊断变为 unavailable。

## Alpha 候选包门禁

`scripts/check-windows-beta-release.ps1` 只接受同一候选 ZIP SHA-256、Git revision、
campaign、脱敏设备别名和模块配置 SHA-256 下的五份完整测量：无采集基线、单屏、
双屏、快速切窗、连续办公。五份都必须有至少 28800 秒实测跨度、完整定时与必填
指标，并共享相同 Windows 构建、硬件、资源策略、采样间隔和进程组。缺样、短跑、
哈希或设备/模块不一致、CPU/内存/GPU 越界都会非零失败。

月增预算按连续办公实测跨度线性外推，必须提供图像、索引、元数据、备份和其他字节
分项及办公小时数/月工作日依据；报告同时保留外推公式输入。真实运行必须显式授权
专用环境；合成夹具只能得到 `SYNTHETIC_PASS`，`real_acceptance_claimed` 永远为
`false`。工具与证据格式见
[`acceptance-harness.md`](../packaging/windows-beta/acceptance-harness.md)。
