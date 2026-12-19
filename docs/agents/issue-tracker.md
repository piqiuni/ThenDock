# Issue tracker: GitHub

使用 `gh` 管理 `piqiuni/ThenDock` 的 GitHub Issues。每次会话首次写入前，运行 `gh repo view --json nameWithOwner` 核对目标；不一致时停止写入并确认。写入命令显式指定 `--repo piqiuni/ThenDock`。

## 规格与任务

- 读取已有需求时，用 `gh issue view <编号> --json number,title,body,labels,comments` 获取正文和评论。
- `to-spec` 将规格发布为一个 Issue。`to-tickets` 按已确认的拆分方案，先发布前置任务，再发布依赖它们的任务。
- 优先使用 GitHub 原生子 Issue 将任务关联到规格，并用原生阻塞关系表示依赖。平台不支持时，在任务正文使用 `Part of #编号` 和 `Blocked by: #编号`。拆分时不改写或关闭父规格。
- 公开前遵循[公开边界与忽略规则](../PUBLICATION.md)，示例使用合成数据，不附真实工作记录、凭据或本机路径。

## Triage labels

当前仅约定 `ready-for-agent`：规格或任务已明确，可由 Agent 接手。除非用户另有指示，`to-spec` 和 `to-tickets` 发布时使用 `--label ready-for-agent`。标签不代表依赖已解除；开始任务前仍需确认所有前置任务已关闭。

## Pull requests as a triage surface

**PRs as a request surface: no.** 外部 PR 不作为需求入口。
