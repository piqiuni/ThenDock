# thendock-mcp

ThenDock Beta 的 Agent 接口与按需 AI 查询 crate。GUI、CLI、MCP 都调用同一个
`ApplicationService`，因此授权、范围隔离、脱敏、审计和确认规则只有一套实现。
本 crate 遵守 ADR 0001，只依赖 `thendock-core` 契约，不修改共享核心。

## 权限边界

每个 Agent 以 `principal_id` 单独持有 `AgentGrant`。没有 grant、已撤销、已过期或
范围不匹配时一律拒绝；默认授权只有 `search_metadata`，默认只读。

- `read_screenshot`：允许视觉证据 OCR 检索、`get_evidence` 原始字节以及 AI 请求附带截图。
- `read_conversation_content`：允许 Agent/Browser 会话正文的检索与返回。
- `read_file_content`：允许 Editor/Terminal/Office/File 文件内容进入检索结果或 AI 请求。
- `restore`：允许确认执行预览过的恢复计划。
- `delete` / `overwrite`：更高权限，删除与覆盖还必须 `second_confirmation=true`。
- `manage`：允许管理 grant、撤权与读取审计。

搜索结果会在服务层按 `source_filter`、`project_filter` 和权限再做一次过滤；未授权的
`searchable_text`、`payload`、OCR 与截图字节不会返回给 GUI、CLI、MCP 或云端。

## 确认、撤权与历史

`preview_restore` 只生成计划，不产生副作用；`confirm_restore` 只能执行同一主体预览过的
计划与条目。删除历史要求 `delete`、`confirm=true`、`second_confirmation=true`；覆盖恢复
要求 `restore`、`overwrite`、`second_confirmation=true`。撤权会立即取消该 Agent 的待处理
操作，不影响其他 Agent 的待办。

审计只记录主体、动作、结果、对象 ID 和受白名单约束的元数据，不记录问题、正文、OCR、
截图、提示词或凭据。历史片段始终附有不可信数据声明，只作为模型输入的数据；服务不会
解析回答并执行删除、覆盖、恢复或工具调用。

## 按需 AI 与本地回退

构造、检索、上下文查询、证据读取和 MCP 初始化都不会调用云端 provider。只有显式
`ask_ai` / `ask` 才调用 `CloudAiProvider`，且只提交该 Agent 已授权的片段；默认最多
5 条、绝对上限 8 条、单条 480 字符，截图字节默认不附带。

`AskResult` 的 citation 包含原始 `evidence_id` 与 `thendock://` 深链。provider 离线、
拒绝或失败时返回 `Offline`/`Failed`，同时保留 `local_results`；本地 `search` 不受影响。

## 生命周期与接口

`McpServer::serve` 只在显式启动 `serve` 时运行，EOF 时关闭应用服务。`disable_ai` 可独立
停用外部 AI 并释放 provider，同时保持本地检索可用；`ApplicationService::shutdown`
会取消全部待办、卸载并丢弃 provider、拒绝后续调用，`enable` + `enable_ai` 可按需重启。

当前可执行文件使用 `MemoryContextStore` 与合成 `SyntheticScene`：

```powershell
cargo run -p thendock-mcp -- --scene synthetic.json --grant-file grants.json --audit-file audit.jsonl grant --bootstrap-admin --agent-id local-admin --permission manage
cargo run -p thendock-mcp -- --scene synthetic.json --grant-file grants.json search --agent-id agent-a --query "Build notes" --json
cargo run -p thendock-mcp -- --scene synthetic.json --grant-file grants.json serve --agent-id agent-a
```

## 验证与限制

`cargo test -p thendock-mcp` 只用合成场景、临时内存与 `CloudAiProvider` mock，覆盖
CLI/MCP/GUI 一致结果、Agent 隔离、独立内容授权、恢复/覆盖/删除确认、撤权取消、审计
脱敏、历史指令不执行、无主动外发、授权片段最小化、深链、离线回退与资源释放。

`MemoryBlobStore` 仅供合成测试，不是生产加密实现；真实存储与 GUI 集成分别由 #2、#6
接入同一 `ApplicationService`。`CommandAiProvider` 只在显式 `ask` 时启动指定的本地
进程，不会自动发现或访问任何真实云端服务。
