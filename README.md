# ThenDock · 时光坞

> Return to where you left off. 找到上次停下的地方，接着做。

ThenDock 是面向 Windows 11 的本地工作现场恢复工具。计划以 Rust 实现，目前处于设计阶段，尚无可运行版本。

想象一下：周五你在改实验代码，周一只记得当时查过一个报错。搜索错误文本，在时间轴上找到周五下午的记录，核对当时打开的网页、VS Code 工作区和 Agent 会话。勾选需要的几项，再恢复到今天的屏幕上。

**关键区别：看见过去，不代表能重开过去。** 截图帮你辨认现场；文件路径、网址、工作区和会话标识才是重新打开内容的依据。文件已更新、会话失效或只有截图时，ThenDock 应在操作前说明差异，不自动回滚文件或重跑任务。

## 设计文档

- [需求与验收场景](docs/PRD.md)
- [概念、参考系统与待验证问题](docs/RESEARCH.md)
- [架构与数据流](docs/ARCHITECTURE.md)
- [性能预算](docs/PERFORMANCE.md)
- [隐私与权限](docs/SECURITY.md)
- [应用适配器](docs/PLUGINS.md)
- [路线图](docs/ROADMAP.md)
- [公开边界与忽略规则](docs/PUBLICATION.md)

## 开源状态

项目采用 MIT License。当前仓库只公开设计文档和后续可复用的程序代码，不公开任何个人工作记录。

发布前请用 `git status` 和 `git diff --cached` 检查待提交内容。ThenDock 的采集数据、截图、OCR、Agent 会话、浏览器历史、文件路径、备份和密钥都属于本地私有数据。
