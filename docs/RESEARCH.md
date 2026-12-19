# ThenDock 到底在恢复什么？

活动追踪看重时间统计；视觉回溯看重找对画面；工作区恢复看重能否接着做。用户选择了重开应用、网页和文档，因此最终验收看第三项，前两项提供线索。

## 按设计影响排序的八个概念

| 概念与来源 | 在 ThenDock 中的含义 | 可直接交给开发 Agent 的任务 |
|---|---|---|
| 1. [工作区 Workspaces](https://learn.microsoft.com/en-us/windows/powertoys/workspaces) | 把协同使用的应用和窗口位置视作一组，恢复时可只选其中一部分。 | 将双屏工作区映射到单屏，逐窗报告结果。 |
| 2. [深度链接 Deep links](https://learn.microsoft.com/en-us/windows/ai/recall/) | 让应用直接打开具体内容，而不只启动主窗口。 | 验证每个适配器能否重开指定会话，失效时退回预览。 |
| 3. [快照 Snapshots](https://learn.microsoft.com/en-us/windows/ai/recall/) | 某一刻的视觉证据，只描述可见内容。 | 为每张图标记屏幕、实际采样时间及关联窗口。 |
| 4. [来源追踪 Provenance](https://www.w3.org/TR/prov-dm/) | 标明文件、活动与操作者之间的关联依据。 | 区分工具明确报告的文件变更和同一时段出现的文件。 |
| 5. [事件溯源 Event sourcing](https://learn.microsoft.com/en-us/azure/architecture/patterns/event-sourcing) | 根据有序事件推得记录系统自己的历史状态，不代表掌握外部应用全部变化。 | 用窗口事件和清单复原已知状态，遇到缺口标未知，不重放命令。 |
| 6. [物化视图 Materialized views](https://learn.microsoft.com/en-us/azure/architecture/patterns/event-sourcing) | 提前算好高频查询结果，避免每次打开时间轴都读完整历史。 | 验证日统计可从保留数据重建，删除后同步更新。 |
| 7. [全文检索 Full-text search](https://www.sqlite.org/fts5.html) | 用索引搜索已获授权的标题、正文和可选 OCR 结果。 | 测试中文短词、路径和带标点的报错，记录漏检。 |
| 8. [扩展服务工作线程 Service worker](https://developer.chrome.com/docs/extensions/get-started/tutorial/service-worker-events) | 浏览器扩展响应事件时处理任务，不依赖永久存活的页面。 | 验证扩展休眠重启后能补齐标签清单并去重。 |

## 三个可借鉴领域

- 桌面自动化：借用工作区和深度链接。窗口位置正确不代表文档、账号或光标正确。
- 数据库：借用事件溯源和物化视图。采集器只看得到部分事件，且必须支持删除，不采用永久不可删的日志。
- 科研数据管理：借用来源追踪。时间相邻只能提示关联，不能据此认定某个 Agent 修改了文件。

## 待验证

对 ActivityWatch、Windrecorder、Screenpipe 分别核对事件模型、截图策略和结构化采集接口。复用前记录具体版本、依赖、授权条款及进程组实测开销。尚未完成源码与许可证审查。
