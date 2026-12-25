# 本地工作上下文 CLI

本页说明合成场景格式与查询语义。生产入口 `thendock.exe` / `thendock-cli.exe` 使用 `thendock-app` 组合根、逐条加密的 SQLite 元数据、加密授权与 `ApplicationService`；`thendock-cli-fixture` 仅保留为直接 SQLite 合成夹具，不得当作生产入口。

## 边界与数据

- 所有输入都应是合成 `SyntheticScene` JSON；不要放入真实截图、浏览器历史、Agent 会话或本机工作记录。
- 生产存储由 `THENDOCK_DATA_DIR` 指定，不读取真实用户数据；fixture 的明文 SQLite 才使用 `--store <path>`。
- 每次生产命令都重新解锁并打开加密数据库，因此进程退出后数据仍可读取，未解锁时读取失败。
- `VisualEvidence.blob_id` 只是证据引用；本任务不写入或加密图片文件。`RestoreTarget` 只描述恢复入口，不会打开应用或修改文件。
- 自动化测试只用合成临时目录，不访问真实屏幕、浏览器历史、Agent 会话或外网；真实 Windows 采集、系统托盘和第三方应用验收仍未完成。

## 记录分层

- `Observation` 是某来源在实际时间对一个稳定对象的描述，保存 `source`（类别、适配器和版本）、`device_id`、`object_id`、`observed_at`、能力、版本依据（`version` / `git`）及可选的恢复入口。
- `WorkspaceSnapshot` 独立保存设备在采样时刻的窗口、前台状态、最小化状态、虚拟桌面与显示器布局。
- `VisualEvidence` 独立保存实际采样时间 `captured_at`、设备/屏幕、`blob_id`、哈希、尺寸和可选 OCR 文本，不把截图当作结构化观测。
- `RestoreTarget` 是观测或窗口中的恢复入口描述，只说明如何重开以及应用/配置/位置提示，不表示已经恢复。

## 命令

```pwsh
$env:THENDOCK_DATA_DIR = "$env:TEMP\thendock-synthetic"
thendock.exe import synthetic-scene.json --json
thendock-cli.exe search --agent-id agent-a --query quartz --json
thendock.exe doctor --json
```

所有时间使用带时区的 RFC3339；输入偏移会归一化为 UTC 存储和输出。

| 命令 | 用途 |
|---|---|
| `import <scene.json> [--json]` | 解锁加密库并在事务中导入合成场景，重复 ID 跳过 |
| `context --agent-id ID --at <time> [--device-id id] [--source kind] [--json]` | 经共享授权查询目标时刻可见的各层证据与时间差 |
| `search --agent-id ID [--query text] [--from t] [--to t] ... [--json]` | 按授权、包含边界的时间范围和关键词检索 |
| `gaps --agent-id ID --from <time> --to <time> [--json]` | 列出与时间范围重叠的缺口 |
| `stats [--json]` | 查看各层记录数（不解密内容） |
| `delete-history --agent-id ID [filters] --confirm --second-confirmation` | 明确确认后经共享应用服务删除匹配记录及 blob |

`--source` 接受 `activity`、`workspace`、`screen`、`browser`、`editor`、`terminal`、`office`、`agent`、`file`、`other`。`delete` 支持 `--from`、`--to`、`--app`、`--site`（别名 `--website`）、`--device`；没有 `--confirm` 时直接失败且不删除任何记录。

## 合成场景示例

`SyntheticScene` 的 `schema_version` 目前必须为 `1`。以下完整示例只有合成标识：

```json
{
  "schema_version": 1,
  "observations": [
    {
      "id": "obs-editor-1530",
      "device_id": "device-synthetic-1",
      "source": {"kind": "editor", "adapter": "demo-editor", "version": "synthetic-1.0"},
      "object_id": "synthetic://workspace/main.rs",
      "observed_at": "2026-12-18T15:30:00Z",
      "recorded_at": "2026-12-18T15:30:01Z",
      "capabilities": {
        "record": "supported",
        "search": "supported",
        "reopen": "supported",
        "locate": "supported"
      },
      "title": "Synthetic editor task",
      "app": "DemoEditor",
      "project": "project-synthetic",
      "uri": "synthetic://workspace/main.rs",
      "searchable_text": "synthetic keyword quartz",
      "version": {"kind": "content_hash", "value": "sha256:synthetic-1"},
      "restore": {
        "kind": "file",
        "value": "synthetic://workspace/main.rs",
        "app": "DemoEditor",
        "profile": "profile-synthetic"
      },
      "payload": {"synthetic": true}
    }
  ],
  "snapshots": [
    {
      "id": "snap-1530",
      "device_id": "device-synthetic-1",
      "observed_at": "2026-12-18T15:30:00Z",
      "recorded_at": "2026-12-18T15:30:01Z",
      "windows": [
        {
          "app": "DemoEditor",
          "title": "Synthetic editor task",
          "stable_id": "stable-editor-1",
          "focused": true,
          "virtual_desktop": "desktop-synthetic"
        }
      ],
      "virtual_desktop": "desktop-synthetic"
    }
  ],
  "visual_evidence": [
    {
      "id": "shot-1531",
      "device_id": "device-synthetic-1",
      "display_id": "display-1",
      "captured_at": "2026-12-18T15:31:00Z",
      "recorded_at": "2026-12-18T15:31:01Z",
      "blob_id": "blob-shot-1531",
      "content_hash": "sha256:synthetic-shot",
      "width": 1280,
      "height": 720,
      "mime_type": "image/png",
      "ocr_text": "screenshot quartz",
      "related_observation_ids": ["obs-editor-1530"]
    }
  ],
  "gaps": [
    {
      "id": "gap-idle-1",
      "device_id": "device-synthetic-1",
      "start": "2026-12-18T15:20:00Z",
      "end": "2026-12-18T15:25:00Z",
      "reason": "idle",
      "detail": "synthetic idle interval"
    }
  ]
}
```

## 查询与导入语义

### 点时刻上下文

`context --at T` 只读取实际采样时间不晚于 `T` 的记录，不使用更晚的观测、清单或画面。计算方式如下：

- 观测：每个 `(source.kind, source.adapter)` 取不晚于 `T` 的最新一条。
- 工作区清单：每台设备取最新一条。
- 视觉证据：每个 `(device_id, display_id)` 取最新一帧。
- `delta_seconds = query_at - observed_at`（画面使用 `captured_at`），始终不小于 `0`。文本输出写成 `Ns before query`。
- 缺口列出与 `T` 之前 24 小时窗口重叠的记录；未列缺口不代表采集曾连续运行。
- 未指定 `--source` 时，`missing_sources` 明确列出缺少证据的工作区和画面层；指定 `--source` 时，列出该来源是否缺失。不补猜测值。

未知字段保持缺失：JSON 中不写该字段（不是编造空字符串或默认值），文本输出显示 `<unknown>` 并列出 `unknown fields`。

### 关键词与时间范围

`search` 的 `--from`/`--to` 都是包含边界。文本按大小写折叠后的字面子串匹配，`%` 和 `_` 不具有通配符含义。结构化观测检索 `title`、`app`、`project`、`uri`、`searchable_text`；视觉证据只检索明确保存的 `ocr_text`，缺 OCR 时保持未知。视觉证据带 `--app`/`--project` 过滤时只通过 `related_observation_ids` 关联匹配。

### 幂等、重启与删除

- 各类记录分别按 `id` 去重；重复导入同一场景会跳过已有记录，并在 `ImportReport.duplicates_skipped` 中报告数量。
- 加密适配器先校验输入，再在单个 SQLite 事务内按记录增量写入密文；重复记录不重新加密，校验或写入失败不会改动已有记录。
- 加密 SQLite 跨进程持久化；重启后需先成功解锁，未解锁或密文认证失败时读取直接拒绝。
- 删除经共享应用服务要求 `delete` 权限与二次确认，更新加密记录并清理不再被引用的加密 blob；审计不记录正文。
