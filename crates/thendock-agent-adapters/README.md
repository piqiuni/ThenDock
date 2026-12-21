# `thendock-agent-adapters`

Issue #9 的只读 AI Agent 历史适配器。它把已获授权的 Codex、Claude Code、Cursor 和 ChatGPT Web 导出解析为统一的 `AgentSession`，并提供跨来源检索、显式证据归属、撤销/删除生命周期与受控会话入口。

## 安全边界

- 默认不读取任何真实 Agent 历史。调用方必须显式配置授权的本地路径或导出文件。
- 提示词、回复、工具输入/输出和任务进度与元数据分开授权；`include_content` 需要 `ReadConversationContent`，核心 `Observation` 只保存元数据。
- 文件和 Git 事实只来自显式结构化字段、工具输入或工具结果。消息中提到文件名或时间接近不会产生修改归属。
- 会话入口只有明确确认预览后才可打开；不会重发提示、执行工具或切换 Git 分支。ViewOnly 来源只展示已保存历史。
- 禁用、撤销与删除按来源独立生效；删除缓存需要一次确认加二次确认。

## 支持来源

| 来源 | 本地输入 | 默认可检索/定位 | 安全重开 | 降级规则 |
|---|---|---|---|---|
| Codex | 已授权的 JSONL sessions 目录 | 元数据；正文独立授权 | 显式配置的本地原生可执行文件执行 `resume <session-id>` | 版本未知、身份不符或入口不可用时只读；无效记录跳过，全部不可解析标为 `Unknown` |
| Claude Code | 已授权的 projects 目录 | 元数据；正文独立授权 | 显式配置的本地原生可执行文件执行 `--resume <session-id>` | 同上 |
| Cursor | 明确授权且符合 `thendock.cursor.sessions.v1` 的 JSON 快照 | 元数据；正文独立授权 | 无经验证入口，保持 `ViewOnly` | 未知 schema 标为 `Unknown` |
| ChatGPT Web | 用户明确提供的导出 JSON（单会话或 `conversations` 数组） | 元数据；正文独立授权 | 无官方本地入口，保持 `ViewOnly` | 无显式导出时保持 `NotConfigured` / `Unsupported` |

生产打开器只读取两个显式配置项：`THENDOCK_CODEX_EXECUTABLE` 与
`THENDOCK_CLAUDE_EXECUTABLE`，值必须是原生可执行文件的绝对路径。它直接传递
argv，不经过 shell，不拼接命令；稳定会话 ID 不以 `-` 开头且不含控制字符，
命令中不附带 prompt、消息、工具或分支参数。预览阶段不启动进程；确认执行前
再次检查共享来源状态，撤权、禁用、来源身份不符或版本依据缺失都会在启动前
拒绝。Windows 使用 `CREATE_NEW_CONSOLE` 为原生交互式子进程建立独立可见控制台，
不把标准输入/输出/错误接到 NUL 或调用方管道，因此 Codex/Claude Code 的 TUI
拥有真实 TTY。启动后会观察一秒启动窗口；若进程已退出，则报告失败而不是
“已打开”。进程保持独立运行直到用户退出；非 Windows 继承父交互终端。

生产流程先使用 `thendock agents status|sync` 查看能力或把已显式配置来源的
**无正文元数据**加密写入本地存储，再用现有 `search`、`preview-restore` 与
`confirm-restore` 检索和逐项确认。`sync` 幂等；它不导入提示词、回复或工具
输出。可用原生入口不存在时，Codex/Claude 会话仍可查看和检索已保存元数据。

## 验证

`cargo test -p thendock-agent-adapters` 使用临时目录和合成会话，覆盖四来源稳定
ID、来源、项目与显式版本关联，授权与降级、显式 provenance、跨来源授权检索、
独立禁用/撤销/删除、打开前实时复核、确认打开及元数据 Observation 不泄露正文。
`cargo test -p thendock-app --test agent_sessions` 使用生产二进制和无真实进程的
注入测试，验证 `agents status|sync`、幂等加密导入、搜索与只读预览。

本轮合成夹具版本：适配器 `0.1.0`；Codex/Claude 合成 JSONL；Cursor
`thendock.cursor.sessions.v1`（`schema_version=1`）；ChatGPT 合成导出
`mapping/create_time`。打开命令语法另于 2026-12-21 对照本机
`codex-cli 0.179.0-alpha.5.1`（Codex Store 26.1215.5372.0）与
`Claude Code 2.1.138` 的 `--help` 核对；自动测试没有启动真实会话。

## 未实测限制

- 未读取本机真实 Codex、Claude Code、Cursor 或 ChatGPT 数据；真实安装版本、历史格式变化与导出权限需要在授权环境中逐项验证。
- 受控打开器已接入，但自动测试使用注入的假 launcher 和假启动观察器；真实
  终端窗口、应用版本兼容和逐应用定位仍须在获准的专用桌面环境验收。
- `ChatGptWebAdapter` 不访问网页、Cookies 或非公开接口；没有授权导出时明确返回未配置/不支持。
