# ADR 0001：Beta Rust 工作区与共享契约

- 状态：已接受
- 日期：2026-12-20

## 背景

ThenDock Beta 的 10 个任务已有原生依赖关系，但用户要求 10 个 worker 并发实现。若并行分支同时修改同一套模型和入口文件，合并冲突会掩盖真正的接口差异。仓库此前只有设计文档，没有可运行代码。

## 决策

1. 使用单个 Cargo 工作区，成员为 `crates/*`。二进制也放在各自 crate 内，不再另设顶层应用目录。
2. `crates/thendock-core` 是共享契约：数据模型、权限、隐私、恢复计划、查询结果与 trait。并行开发期间由集成者维护，功能任务只依赖、不修改它。
3. 每个任务拥有独立 crate，平行分支不修改根 `Cargo.toml`、其他任务 crate 或共享核心；需要扩展时在本 crate 提供扩展 trait 或实现 `thendock-core` 的 trait。
4. 数据分层坚持四条边界：`Observation`、`WorkspaceSnapshot`、`VisualEvidence` 和 `RestoreTarget` 分离；时间统一为 UTC；查询只取 `observed_at <= at` 的记录并返回时间差；未知字段保持缺失，不补猜测值。
5. 核心定义 `ContextStore`、`BlobStore`、`RestoreAdapter`、`Clock`：存储、加密 blob、应用恢复与确定性测试都通过接口组合，避免不同模块直接依赖彼此的内部结构。
6. 自动化测试只用合成数据与临时目录，不读取真实截图、浏览器历史、Agent 会话或本机工作记录。Windows 实测能力与依赖真实应用的场景在报告中单独列出，未实测不得声称通过。

## 并行任务所有权

| Issue | Crate / 产物 | 说明 |
|---|---|---|
| #2 | `crates/thendock-store`、`crates/thendock-cli` | SQLite 本地服务、检索、幂等导入、`thendock` CLI |
| #3 | `crates/thendock-activity` | Windows 前台活动、离席/锁屏、工作区清单、缺口 |
| #4 | `crates/thendock-privacy` | 排除规则、暂停状态、授权、加密与数据生命周期 |
| #5 | `crates/thendock-capture` | 按屏截图策略、去重、隐私跳过、证据落盘 |
| #6 | `crates/thendock-ui` | 时间轴与证据检索的本地界面、主题、快捷搜索与托盘入口 |
| #7 | `crates/thendock-restore` | 恢复计划引擎，Chrome/Edge 与 VS Code 适配器 |
| #8 | `crates/thendock-terminal-office` | PowerShell/Windows Terminal 与 Word/Excel/PowerPoint 适配器 |
| #9 | `crates/thendock-agent-adapters` | Codex、Claude Code、Cursor、ChatGPT 网页版上下文适配器 |
| #10 | `crates/thendock-mcp` | MCP、授权隔离、审计、按需 AI 查询与对应 CLI |
| #11 | `crates/thendock-resource`、`packaging/`、`scripts/` | 资源策略、自动降级、预算、长时验证工具与 Beta 打包 |

## 后果

- 每个任务在独立 `worktree` 和分支上可单独编译、测试、提交并开 PR。
- 集成者先合并 #2 的存储与 CLI，再按依赖顺序合并其他 crate，并把各适配器注册到共享服务和恢复引擎。
- 硬件、真实多屏、真实应用版本、8 小时资源与干净 Windows 11 安装等验收必须有可复现脚本和真实报告；自动化测试只能标记为“合成环境验证”，不能代替实测。
