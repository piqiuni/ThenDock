# `thendock-agent-adapters`

Issue #9 的只读 AI Agent 历史适配器。它把已获授权的 Codex、Claude Code、Cursor 和 ChatGPT Web 导出解析为统一的 `AgentSession`，并提供跨来源检索、显式证据归属、撤销/删除生命周期与受控会话入口。

## 安全边界

- 默认不读取任何真实 Agent 历史。调用方必须显式配置授权的本地路径或导出文件。
- 提示词、回复、工具输入/输出和任务进度与元数据分开授权；`include_content` 需要 `ReadConversationContent`，核心 `Observation` 只保存元数据。
- 文件和 Git 事实只来自显式结构化字段、工具输入或工具结果。消息中提到文件名或时间接近不会产生修改归属。
- 会话入口只有明确确认预览后才可打开；不会重发提示、执行工具或切换 Git 分支。ViewOnly 来源只展示已保存历史。
- 禁用、撤销与删除按来源独立生效；删除缓存需要一次确认加二次确认。

## 支持来源

| 来源 | 本地输入 | 默认入口 | 降级规则 |
|---|---|---|---|
| Codex | 已授权的 JSONL sessions 目录 | `Supported` | 无效记录跳过；全部不可解析时标为 `Unknown` |
| Claude Code | 已授权的 projects 目录 | `Supported` | 同上 |
| Cursor | 明确授权且符合 `thendock.cursor.sessions.v1` 的 JSON 快照 | `ViewOnly` | 未知 schema 标为 `Unknown` |
| ChatGPT Web | 用户明确提供的导出 JSON（单会话或 `conversations` 数组） | `ViewOnly` | 无官方本地入口时保持 `NotConfigured` / `Unsupported` |

## 验证

`cargo test -p thendock-agent-adapters` 使用临时目录和合成会话，覆盖四来源授权与降级、显式 provenance、跨来源授权检索、独立禁用/撤销/删除、确认打开及元数据 Observation 不泄露正文。

## 未实测限制

- 未读取本机真实 Codex、Claude Code、Cursor 或 ChatGPT 数据；真实安装版本、历史格式变化与导出权限需要在授权环境中逐项验证。
- 真实桌面打开器未接入；测试只验证确认门闸和“不重放动作”契约，不能替代对各应用入口的实际验收。
- `ChatGptWebAdapter` 不访问网页、Cookies 或非公开接口；没有授权导出时明确返回未配置/不支持。
