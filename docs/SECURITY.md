# 隐私与安全说明

- 默认单机、本地加密。上下文元数据按记录独立认证加密；密钥保护、备份恢复、临时文件与索引仍按下面边界验证。真实工作记录不得存入代码仓库。
- 记录采集需要单独保存的明确同意。缺少旧版同意记录、记录格式未知、认证失败或读取失败时均保持暂停且不创建采集任务；用户通过 UI 的明确授权动作或 `thendock consent --grant` 后才能重新开始。拒绝和未知状态仍允许查看已有历史。
- 每份授权记录带随机 transition 标识。运行中的调度器在每个监督周期重新读取该加密记录；另一进程持久化拒绝、未决定或未知状态时，会在一个周期内撤销内存授权、停止活动与截图任务，不等待重启。只有新的显式同意 transition 才能再次启动；普通读取或重复保存 granted 不得覆盖用户的手动暂停。
- 模块开关与资源策略状态单独加密持久化，不含截图、窗口标题或工作内容。配置缺失采用产品默认（OCR 关闭）；损坏、未知版本或读取失败时按 fail-closed 隐藏全部有效模块并停止活动、截图与适配器入口，只有显式重置可恢复默认。`screen_capture` 不能在没有有效 `activity` 隐私清单时启动。关闭 MCP、恢复适配器、Agent 适配器或 OCR 后，执行前复核会拒绝新操作；运行中的 MCP 和调度器在监督周期内撤销并清理待办。
- 生产 OCR 启用后由同一可执行文件的隐藏 worker 子进程在本地调用已安装的 Windows.Media.Ocr 语言包，不下载模型、不访问网络。主进程不初始化 WinRT OCR；子进程只通过私有 stdio 管道接收证据 ID 和已遮罩 PNG，不接收标题、路径或完整记录，并清空继承环境，仅保留系统运行必需变量和可选 `THENDOCK_OCR_LANGUAGE`。子进程绑定带 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的 Job Object；停用、取消、超时、卸载或父进程异常退出都会使 worker 终止并等待回收，下一次启用重新创建，崩溃或超时按 fail-closed 结束当前轮次。独立桌面 UI 根进程同样先暂停启动并绑定每次会话独享的 `KILL_ON_JOB_CLOSE` Job Object，再恢复执行；WebView2 后代只能继承该作业，托盘宿主退出或异常结束时作业句柄关闭并终止剩余树。只有经隐私遮罩后由生产采集保存的视觉证据会写入独立的加密 OCR 资格/来源记录；导入图像、身份不明的图像和未经遮罩的 blob 不得进入识别队列。识别结果与原值分开跟踪，预填 `ocr_text` 不计作成功；清除只移除 ThenDock 派生文本并恢复原值。删除或保留期清理在同一索引事务中移除资格/派生记录，停用或取消会撤销 worker 并清空已加载语言引擎。
- Windows 原子替换继续使用同目录唯一临时文件、写入后 `sync_all`、`MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)` 与失败清理。对共享读造成的 `ERROR_ACCESS_DENIED`、`ERROR_SHARING_VIOLATION`、`ERROR_LOCK_VIOLATION` 只在最多 12 次尝试内以 2–40 ms 有界退避重试；其他错误立即返回，耗尽后退回最后一次原始 OS 错误，不把真实拒绝或损坏伪装成成功。
- 排除密码管理器、隐私窗口等敏感内容；任一屏幕上无法可靠遮挡时跳过相关截图。不记录全局按键，默认不读剪贴板。支持快捷暂停、定时隐私模式和可选 Windows Hello。
- 历史默认保留 30 天，可调整。删除须覆盖派生文本、缩略图、搜索索引和统计；独立备份的留存及恢复后防止旧记录重现须另行验证。
- AI 仅在用户发起查询时向指定服务发送必要内容。外部 Agent 可能转发结果，读取原文、截图和文件须单独授权。历史文本视为数据，不当作指令。
- 各 Agent 默认仅可查询已授权范围。恢复须预览并确认；覆盖文件、删除历史须额外授权及二次确认。审计只保留必要元数据。
- 不自动执行历史命令、发出提示词、切换 Git 分支或重连远端。停用模块后取消排队任务。
- AI Agent 会话仅在显式配置来源路径、记录明确版本依据并完成确认后，才可由
  显式配置的本地原生可执行文件按稳定会话 ID 重开；直接传递 argv，不经过
  shell，不附加提示词、消息、工具或分支参数。Cursor 与 ChatGPT 导出保持
  只读；撤权、禁用、身份或版本不明均在启动前降级并取消待处理重开。Windows
  重开使用新建独立控制台而不是 NUL/管道标准句柄，并在报告已打开前确认子进程
  未在启动窗口内退出。
- Microsoft Office 与 WPS 通过显式且 fail-closed 的套件身份隔离：
  `THENDOCK_OFFICE_SUITE=auto|microsoft|wps`，默认 `auto` 优先 Microsoft，仅其缺失时
  回退 WPS；非法值不进入恢复。首次预览绑定套件、可执行文件路径与版本，确认与执行前再次
  核对，跨套件、未知身份或版本变化不会启动，避免同一文档被另一套件接管。WPS 版本不回退
  Microsoft 注册表版本。
- Office 位置恢复只在用户确认后附着到刚由 ThenDock 打开且套件目录、完整路径匹配的现有
  实例，不创建第二个 Office/WPS 进程、不重新打开文档、不保存或修改正文。固定 Windows
  PowerShell COM 辅助脚本仅从环境变量读取已验证的套件、可执行文件、应用、路径和位置，
  对 Microsoft 使用 `Word/Excel/PowerPoint.Application`，对 WPS 使用
  `KWPS.Application`/`KET.Application`/`KWPP.Application`，只在 `Application.Path`
  匹配所选可执行文件目录后执行选择/视图定位，并在无法独立读回页码、sheet/cell 或 slide
  时报告未验证；受保护视图、实例不可附着或身份不明时保守降级。

## 增量加密上下文存储（schema v2）

`EncryptedSqliteContextStore` 使用 SQLite 保存加密上下文元数据，不再把全部历史解密到常驻内存，也不在每次写入时重建全库。

### 行布局与加密

- `encrypted_context_records` 每行只包含 `kind`、32 字节 `object_key` 和独立 `envelope`，主键为 `(kind, object_key)`，不保存明文记录 `id`。
- `object_key = HMAC-SHA256(master_key, domain || kind || id)`（域分离且带 `kind` 长度前缀）。没有密钥时无法从对象键枚举候选 `id`；同一对象跨进程重启保持稳定。`id` 泄密仍会暴露对应对象键的存在性，因此对象键不等同于匿名化能力。
- `envelope` 用 XChaCha20-Poly1305 加密记录 JSON；每条记录使用独立随机 24 字节 nonce。AAD 绑定格式域、`kind` 和 `object_key`，把密文换到另一行或另一 `kind` 会在认证解密时失败。
- `encrypted_context_meta` 仅保存域分离的 `key_check` HMAC，用于打开时立即验证主密钥是否正确，不读取历史密文。它不包含明文记录或密钥。
- `encrypted_context_records_kind_idx` 是仅为 `kind` 建立的覆盖索引，用于让 `stats` 直接执行 SQL `COUNT(*)`；索引不含 `id` 或正文。`kind` 和记录数量本身是可见元数据。

### 增量写与删除

- `insert_*` 先由对象键检查行是否存在：重复 `id` 不加密也不写入；新记录只序列化、加密并 `INSERT` 这一行。
- `upsert_visual_evidence` 和 `upsert_gap` 只重新加密并 `UPSERT` 目标 `(kind, object_key)` 行，其他行的密文和 SQLite 行保持不动。
- `import_scene` 在单个 SQLite 事务内逐行执行同样的检查与插入；重复记录跳过且不重写，任何校验或加密错误会回滚本批写入。
- `delete_visual_evidence_by_id` 只解密并删除目标视觉行。配置了 `BlobStore` 时，再流式检查剩余视觉引用，只有最后一个引用消失后才删除 blob。
- `delete(filter)` 在一个事务内只读筛选并删除匹配行，不执行全表 `DELETE` 或重新加密未匹配记录。报告中的派生项数量与 `thendock-store` 的观测/OCR 派生索引语义一致。

### 按需读、缓存与内存边界

- 存储对象常驻状态只有 `Mutex<Connection>`、密钥提供者和可选 blob 存储句柄；没有解密记录缓存。
- `get_observation` / `get_visual_evidence` 由 `id` 派生对象键，按主键只读并只解密一行。
- `query_context`、`search`、`list_gaps`、`all_visual_evidence` 按需流式解密所需 `kind`，不扫描无关种类。上下文查询只保留每个来源/设备/显示器的当前最新候选；带 `limit` 的搜索只保留排序最前的 `limit` 条。未设 `limit` 时结果集按 API 合同返回全部匹配项，内存随返回结果增长。
- `stats` 只用 `kind` 索引执行 SQL `COUNT(*)`，不读取 `envelope`，也不做认证解密。
- `open` 不枚举或解密历史 `envelope`，但保留 schema、`application_id`、`key_check` 和 SQLite `PRAGMA quick_check` 结构检查，因此打开耗时仍随数据库页数增长。
- 因为打开时不做全量认证解密，被篡改但不被访问的记录会在写入 SQLite 后保留；访问该行、扫描其 `kind` 或对应的点查/查询/搜索会失败且不返回明文。

### schema v1 迁移与失败语义

- 发现 `user_version = 1` 时，在单个 `BEGIN IMMEDIATE` 事务中逐行解密旧 AAD（`thendock:context:v1:{kind}`）记录，验证类型、必填标识和重复 `id`，写入新临时表并重新加密为 v2，最后替换旧表并设 `user_version = 2`。
- 错误密钥、锁定的密钥提供者、未知 `kind`、无法解密、畸形记录或重复 `id` 都会使迁移失败并回滚；原 v1 表、行和 `user_version = 1` 保持不变。迁移是一次性 O(n) 全量解密，是正常增量读路径之外唯一的全库解密过程。

### 视觉文件清理与孤儿对账

- 手动确认删除视觉证据时，只有最后一个元数据引用消失后才删除原图和 `-thumb` 缩略图；共享同一 blob 的剩余视觉证据继续持有两者。
- 手动删除把原图与缩略图键放入同一候选集，并同时从候选中移除全部剩余记录的原图键和缩略图键；即使某个派生键与另一条记录的原图 ID 相同，只要仍被引用就不会删除。
- 保留期清理或手动 `maintenance` 在删除元数据后对账：先以当前全部 `VisualEvidence.blob_id` 及对应缩略图键建立保护区，再仅删除未被保护的具体加密 Blob 文件。
- `EncryptedBlobStore::list_ids` 只检查已配置 blob 根目录的顶层常规 `.tdf` 文件。文件名必须能解码为 UTF-8 并通过 `blob_id` 字符集与长度校验；目录、链接、非 `.tdf`、无效文件名和嵌套内容不会进入删除集合。该过程只读取目录项，不读取或解密文件内容，且密钥锁定时失败关闭。
- 对账在同一次清理中可幂等重跑；删除文件失败会返回错误，下次保留期触发、手动维护或重启后维护会重新计算保护区并重试剩余孤儿。定时器由同一后台 Worker 串行执行采集 tick 与保留期对账，手动维护命令不启动采集运行时。

### 本地 OCR 资格与派生状态

- `encrypted_ocr_index` 只保存 32 字节 HMAC 对象键与本机密钥认证加密的 `OcrIndexRecord`；信封 AAD 使用独立 `thendock:ocr-index:v1:` 域并绑定对象键。记录包含证据 ID、内容哈希、可选原 OCR 文本和 `derived` 标记，不保存图像路径或明文识别内容。
- 只有生产 `RuntimeEvidenceSink` 保存通过遮罩的视觉证据时，才在同一 SQLite 事务内写入资格记录。CLI/MCP 导入、重复证据和无资格 blob 不会进入 OCR 队列。
- OCR 已启用且未取消/暂停时，保存新合格证据会按证据 ID 去重并唤醒空闲 worker，不依赖模块 revision 变化或全表重扫。禁用、取消或删除暂停期间的新证据不会入队；重新启用从加密资格记录对账补齐。
- `ocr_write_text` 在同一事务中更新加密证据文本和 `derived=true`；若原证据已有 `ocr_text`，首次识别前保存原值。`ClearDerived` 只撤销 ThenDock 派生文本并恢复原值。
- 视觉证据经手动删除或保留期删除时，同一事务删除其资格/派生记录；停用、取消或运行结束时，OCR worker 线程、队列、当前识别操作、IPC 线程、子进程 Job 和语言引擎缓存均被撤销并等待回收，工作区资源信号恢复不会重新打开用户明确关闭的 OCR。

## 30 天加密存储压力实测

以下均为 2026-12-20 在本机实际运行所得，不是预算或估算：

- 环境：Microsoft Windows 11 专业版 `10.0.26300`，Intel Core Ultra 9 285H，31.5 GiB 内存，`rustc`/`cargo 1.100.1`，`--release` 测试配置，临时目录位于本机磁盘。
- 命令：`cargo test -p thendock-app --release --test encrypted_store_benchmark -- --ignored --nocapture --test-threads=1`
- 合成数据：60 秒一条、30 天共 43,200 条 `VisualEvidence`，每条配一条 `Observation` 元数据，共 86,400 条独立加密记录；按每批 360 对、共 120 个 SQLite 事务导入。测试不含真实截图、OCR、blob 或网络数据。
- 载荷：含合成标题、URL、正文、JSON payload、OCR 文本、哈希、blob 引用和关联对象 id；记录键与内容均未写入明文到 SQLite。

| 实测项 | 结果 |
|---|---|
| 批量导入 86,400 条 | 32,622.5 ms（2,648.5 条/秒） |
| 数据库文件（含 sidecar） | 77,578,240 B（约 73.98 MiB，约 1,796 B/视觉+元数据对） |
| 单行增量 upsert（200 次） | 平均 8.15 ms，p50 8.01 ms，p95 9.83 ms |
| 按对象键点查（2,000 次） | 平均 0.076 ms，p50 0.060 ms，p95 0.159 ms |
| `stats`（20 次平均） | 11.62 ms |
| 关闭后重新打开 | 367.5 ms（含 `PRAGMA quick_check` 页级结构检查，不做记录解密） |
| 重新打开后首次 `stats` | 9.23 ms |
| 43,200 条上下文的 `query_context` | 616.1 ms（按需流式解密相关 kind） |
| 唯一关键词搜索（limit 50） | 844.0 ms（流式扫描相关 kind，按时间/pk 排序取前 50） |
| 进程峰值工作集 | 10,813,440 B（约 10.31 MiB） |
| 进程 `PeakPagefileUsage`（峰值私有提交量等效指标） | 5,095,424 B（约 4.86 MiB） |
| 重开后的当前工作集 / 当前私有字节 | 10,113,024 B（约 9.64 MiB）/ 4,644,864 B（约 4.43 MiB） |

内存数字来自 `GetProcessMemoryInfo(PROCESS_MEMORY_COUNTERS_EX)`，基线工作集为 5,529,600 B；峰值包含测试二进制、360 对批次输入、SQLite 页缓存和分配器开销，不是“纯存储对象”的精确归属。该单次运行峰值约 10.31 MiB，且确定性测试证明存储不保留解密记录缓存；重开耗时包含 SQLite 结构检查页扫描，而未做历史记录解密。

## 仍未实测的项目

- 真实多屏截图、PNG 编码/去重、`EncryptedBlobStore` 图像密文和磁盘占用；上述基准只覆盖上下文元数据存储，双屏 30 天将产生约 86,400 条视觉记录，尚未实测。
- 连续 8 小时或 30 天真实采集下的 CPU、写放大、锁竞争、多进程访问、Windows Defender/杀毒软件、慢盘或断电恢复。当前实现用单连接互斥与 5 秒 busy timeout。
- 在 43,200+ 条规模上从 v1 全量迁移的耗时与磁盘峰值；当前只有小规模迁移、重复 id 回滚和损坏回滚的确定性测试。
- 备份恢复、`VACUUM`、已删除页的物理残留/安全擦除，以及迁移后旧密文页由 SQLite 回收的时机。
- 加密搜索索引。当前搜索与上下文查询必须对目标 `kind` 流式解密扫描，时间随记录数线性增长；limit 可限制结果内存，但不能降低扫描时间。
