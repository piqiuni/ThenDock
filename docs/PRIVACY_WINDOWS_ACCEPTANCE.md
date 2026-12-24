# Windows 授权隐私验收步骤

本步骤只用于**另行明确授权**的专用 Windows 11 测试桌面。默认自动化、普通
开发者会话和当前工作台不得执行。结果必须记录为实机结果，不能由合成测试替代。

## 准入条件

- 使用专用 Windows 11 测试账户、专用数据目录和同一组织的可信测试显示器环境。
- 记录已获授权的测试时间、候选哈希、Windows 版本和屏幕数量；不记录账户名、
  机器名、真实路径或窗口内容。
- 桌面中只准备合成测试页面和合成文档，使用唯一哨兵文本（例如
  `THENDOCK-SYNTHETIC-PRIVATE-7F31`）标记不得进入截图派生链的内容。
- 不打开个人历史、浏览器配置、密码管理器、Agent 会话、邮件或生产数据。
- 预先准备展示许可；出现个人内容立即停止并删除本轮临时目录。

## 最小记录与恢复流程

生产版本已移除旧版无认证直接启动方式。`run` / `ui` 必须由可信父进程通过 stdin 管道
传入一次性 `--session-stdin` 凭据（`{"schema_version":1,"bearer_token":"<64-hex>","csrf_token":"<64-hex>"}`，
两个 32 字节随机十六进制值必须不同）；`tray` 自行管理按需 UI 会话，不接受
`--session-stdin` 或 `--no-runtime`。

以下命令均在专用测试账户的 PowerShell 7 中执行。先替换占位符，并把通过安全
渠道设置的 DPAPI 保护保存在隔离环境中，不把口令、Bearer 或 CSRF 令牌写入
命令行参数、URL、环境变量、ready 文件、日志或证据。

### 路径 1：主桌面产品启动（托盘托管按需 UI）

使用已验证候选包中的 `thendock.exe` 与 `thendock-ui.exe`：

```powershell
$env:THENDOCK_DATA_DIR = "<ISOLATED-DATA-DIR>"
$env:THENDOCK_KEY_PROVIDER = "dpapi"

thendock.exe grant --bootstrap-admin --agent-id local-acceptance `
  --permission manage,search_metadata,read_screenshot --json
thendock.exe doctor --json
thendock.exe tray --bind 127.0.0.1:0 --agent-id local-acceptance --json
```

`tray` 在点击“Open ThenDock”前不暴露常驻 loopback 监听；打开后由托盘主进程经
stdin 管道向按需 UI 子进程交付一次性会话凭据。

### 路径 2：受控运行时会话启动（管道认证 `--session-stdin`）

#### 2A. 合成无采集验证（`--no-runtime`，不触碰真实桌面）

在全新临时目录中使用临时合成口令运行以下命令。启动器会在进程内存中生成一次性
Bearer/CSRF 令牌并通过 stdin 管道交给 `ui --session-stdin --no-runtime`，验证匿名
`GET /healthz` 返回 `401`（`error.code == "session_required"`），再完成未同意拒绝恢复、
拒绝后历史可读、同意与暂停/恢复、关闭模块跨重启保留、跨进程撤权失败关闭、优雅关闭
与换端口重启、跨进程恢复与手动暂停保护及独立 CLI 回读：

```powershell
$env:THENDOCK_KEY_PROVIDER = "passphrase"
$env:THENDOCK_PASSPHRASE = "<EPHEMERAL-SYNTHETIC-PASSPHRASE>"
$env:THENDOCK_TEST_FAST_KDF = "1"
pwsh -NoProfile -File scripts/start-privacy-acceptance-session.ps1 `
  -ThendockExe "<PATH-TO-THENDOCK-EXE>" `
  -DataDir "<ISOLATED-TEMP-DATA-DIR>" `
  -OutputPath "<SAFE-REPORT-JSON>" `
  -AgentId "local-acceptance" `
  -NoRuntime `
  -DriveSyntheticProcedure
```

该模式报告固定 `data_origin=synthetic_fixture`、`real_acceptance_claimed=false` 与
`real_lock_screen=BLOCKED`，且 `--no-runtime` 不启动后台监督循环（跨进程调度收敛由
Rust 集成测试与下方授权实机流程验证）。

#### 2B. 授权专用环境实时会话（`run --session-stdin`，无 `--no-runtime`）

只有另行明确授权的专用 Windows 11 测试账户可执行此命令。缺少
`-AuthorizedDedicatedEnvironment` 时，启动器会写出 `status=BLOCKED` 报告并退出
`4`，不启动任何进程也不触碰数据目录。正式运行必须绑定候选提交与安装包哈希：

```powershell
$env:THENDOCK_DATA_DIR = "<ISOLATED-TEMP-DATA-DIR>"
$env:THENDOCK_KEY_PROVIDER = "dpapi"

thendock.exe grant --bootstrap-admin --agent-id local-acceptance `
  --permission manage,search_metadata,read_screenshot --json
thendock.exe doctor --json
pwsh -NoProfile -File scripts/start-privacy-acceptance-session.ps1 `
  -ThendockExe "<PATH-TO-THENDOCK-EXE>" `
  -DataDir "<ISOLATED-TEMP-DATA-DIR>" `
  -OutputPath "<SAFE-REPORT-JSON>" `
  -AgentId "local-acceptance" `
  -AuthorizedDedicatedEnvironment `
  -CampaignId "<CAMPAIGN-ID>" `
  -CandidateSha256 "<CANDIDATE-ZIP-SHA256>" `
  -CandidateRevision "<CANDIDATE-GIT-SHA40>" `
  -DeviceAlias "<DEVICE-ALIAS>" `
  -ModuleConfigurationSha256 "<MODULE-CONFIG-SHA256>"
```

启动器在父进程内存中持有令牌并完成：

- 通过 `Get-ThendockReadyEndpoint` 校验 `ready.txt` 仅含 `http://127.0.0.1:<port>` 且
  TCP 监听归属本次启动的 `thendock.exe` PID；
- 校验匿名 `GET /healthz` 返回 `401`（`error.code == "session_required"`）；
- 携带 `Authorization: Bearer`、精确 loopback `Origin` 与 `x-thendock-csrf` 调用
  `GET /healthz` 与 `GET /api/session`，仅输出不含令牌和路径的脱敏 readiness JSON 行；
- 接受无令牌 JSON 控制行（`{"action":"status"}`、`grant`、`decline`、`pause`、
  `resume`、`search`、`evidence_image`、`close`）驱动会话并仅返回脱敏状态或计数；
- 退出时经 `POST /api/window/close` 优雅关闭，确认监听释放（必要时仅终止本次持有的
  子进程句柄），清除内存凭据并仅删除本次新建的 `then-dock-privacy-session-*` 临时目录。

1. 启动后、记录授权前：确认匿名 `GET /healthz` 返回 `401 session_required`，受控会话
   读回 `consent=undecided`、`paused=true`；UI 显示记录授权条、暂停按钮不可用；检查
   `thendock.exe stats --json` 与 `doctor --json` 没有新增记录或运行中的采集器。
2. 显式授权一次（托盘 UI 点击“同意并开始记录”，或在受控会话发送
   `{"action":"grant"}`）；在合成应用中停留至少两个采样周期。记录 `stats` 前后计数、
   采集器状态以及实际采样时间。
3. 分别用合成中文关键词、合成网址和合成文件名检索（或发送 `search` 控制行）；核对
   结果只来自准备的数据，再经 `evidence_image` 查看所选视觉证据并确认哨兵在遮罩区域
   不可见。分别核对原图、缩略图和 OCR 输入的策略；OCR 未启用时标记 `SKIPPED`，不得
   把预填文字当作识别动作。
4. 快速切换两个合成窗口，再按下一节执行有人值守的锁屏/解锁并等待采样。检查锁屏区间
   为缺口且没有新证据；解锁后只恢复用户仍启用的模块。无法保证本地可恢复解锁时直接
   记为 `BLOCKED`。
5. 暂停记录（UI 点击暂停或发送 `{"action":"pause"}`），记录状态和计数，等待至少
   两个周期；确认不再新增元数据、blob、缩略图、OCR 或日志内容。再次恢复，确认不会
   补跑暂停期间采样。
6. 发送 `{"action":"close"}` 或关闭 UI，等待自有进程正常退出，核对监听、采集会话与
   临时文件释放。用相同数据目录重启并换一个 loopback 端口；核对已保留历史、同意状态
   与关闭的模块没有被自动重新启用。
7. 保持运行中进程不退出，在第二个 PowerShell 7 窗口中使用相同隔离数据目录执行
   `thendock.exe consent --decline --json`；在一个监督周期内确认 UI/状态显示暂停、
   activity/capture 已停止且计数不再增加。退出后按同一数据目录重启，确认仍为拒绝、
   暂停按钮不可用且已有合成历史仍能检索；再执行 `thendock.exe consent --grant --json`
   并确认只启动一次，手动暂停后重复读取/保存 granted 不会自动恢复。最后清理隔离目录。

### 有人值守、可恢复的锁屏/解锁步骤

只有专用测试账户、已知可用的本地解锁方式、现场值守人员和失败后的恢复路径都
已确认时才执行本节。远程会话无法保证解锁、缺少本地控制台回退或无法确认恢复
路径时应直接记为 `BLOCKED`，不得为了补证据执行锁屏。

1. 先确认专用测试账户不是个人账户，桌面只含合成目标；记录锁屏前状态计数。通过
   受控系统的账户设置确认本地密码输入和恢复方式可用，不在证据中记录口令、
   账户名、主机名或路径。
2. 由现场值守人员使用 `Win+L` 锁定。锁屏后不注入输入、不调用自动化解锁，也不
   在锁屏期间打开任何真实文档或配置。等待至少两个采样周期，尽量从锁屏前的独立
   监督进程读取计数。
3. 由值守人员在本地交互登录界面手动解锁。若规定时间内无法恢复登录，立即按预先
   确认的恢复路径处理并中止本轮；不要反复尝试或绕过安全策略。
4. 解锁后等待两个采样周期并独立读回：锁屏区间应形成缺口且没有新增证据；
   锁屏前手动暂停时解锁后仍为暂停；用户关闭的模块保持关闭；恢复采样只发生在
   用户重新明确恢复之后。任一项无法独立观察即记为 `BLOCKED`，不能以合成状态
   测试替代。

## 合成隐私哨兵与缩略图独立读回

以下命令只在新建临时目录、合成像素和合成密钥上运行，不读取真实桌面或应用数据，
也不需要真实采集、锁屏或应用操作授权：

```powershell
pwsh -NoProfile -File scripts/verify-privacy-sentinel.ps1
```

脚本调用生产
`PrivacyPolicyGate`/`CaptureEngine`/`EncryptedBlobStore`/
`EncryptedSqliteContextStore` 路径，先生成包含公开与受保护像素区域的合成帧并保存
加密原图和缩略图；随后把合成公开观测、遮罩证据和缺口写入生产 SQLite 层，并在
丢弃原密钥提供器和存储实例后，从落盘包装密钥重新打开数据库和 blob 存储。它同时
要求：

- 原图和缩略图的受保护区域全部为不透明遮罩；公开区域仍保留公开标记像素，
  全黑缩略图负例必须失败；
- 暂停、锁定、解锁后仍暂停、隐私拒绝、隐私不确定和显示关闭状态不新增图像、
  缩略图或 OCR 输入；`user-disabled` 模块由同一脚本中的模块恢复回归保护；
- 下游 OCR 边界只收到一个已遮罩且保留公开区的帧；以该边界结果为前提模拟公开
  OCR 文本，经生产 `insert_captured_visual_evidence` 写入并重新打开
  `ocr_eligible_evidence`，解析得到 1 条索引资格记录；
- 重新打开后，生产检索与时间点查询分别读到公开观测和公开视觉证据，受保护哨兵在
  观测与视觉证据中的命中均为 0；同时扫描实际 SQLite、加密 blob、密钥文件和任何
  生成的 `.log` 文件，不得出现公开或受保护标记明文或 PNG 明文；
- 报告固定 `data_origin=synthetic_fixture` 与
  `real_acceptance_claimed=false`，临时目录清理后才提交成功结果。

该工具证明合成路径和独立读回方法可复现，不是实机验收，也不新增系统认证接口或
明文导出通道。它没有启动生产 Windows OCR worker 或真实运行时日志 sink，因此报告
把这两项保持为 `BLOCKED`；实际 #25 的锁屏/解锁按上一节另行执行，未执行时同样
保持 `BLOCKED`。

2026-12-23 合成夹具结果为 `SYNTHETIC_PASS`：320×160 原图保留 40,000 个公开
非黑像素并遮罩 11,200 个受保护像素；160×80 缩略图保留 10,000 个公开非黑像素
并遮罩 2,800 个受保护像素。重新打开生产数据库得到 1 条视觉证据、1 条 OCR
索引资格记录和 6 条安全缺口，公开观测/视觉检索命中 `1/1`，受保护标记命中 `0/0`；
全黑缩略图负例被拒绝，临时目录在完成独立读回后删除。这些数字只描述合成夹具，
不是候选包、真实 OCR 或硬件资源实测。

## 脱敏记录模板

| 步骤 | 操作 | 预期 | 实际 | 结果 | 证据编号 |
|---|---|---|---|---|---|
| 首次启动未同意 | 打开 UI、读状态与计数 | 无采集任务、无新增记录 | 待执行 | `BLOCKED` | |
| 显式同意并记录 | 合成双屏/单屏、等待采样 | 元数据与遮罩证据增加 | 待执行 | `BLOCKED` | |
| 检索与看图 | 中文、网址、文件名、对象核对 | 仅命中合成数据，无串图 | 待执行 | `BLOCKED` | |
| 锁屏与快速切窗 | 锁定、解锁、切窗 | 缺口正确，无敏感派生 | 待执行 | `BLOCKED` | |
| 暂停与恢复 | 暂停两个周期后恢复 | 无新增、无补跑、禁用项不重启 | 待执行 | `BLOCKED` | |
| 关闭与重启 | 正常关闭后同目录换端口 | 资源释放，历史可读，策略保持 | 待执行 | `BLOCKED` | |
| 跨进程撤权 | 运行中由另一进程执行拒绝 | 一个周期内停采，计数不再增加；重启仍拒绝 | 待执行 | `BLOCKED` | |

只提交候选构建哈希、公开哈希、版本、布尔结果和经过复核的合成截图/ARIA 文本。
任何实机缺项都保持 `BLOCKED`，不得用合成测试替代或据此关闭 #25。

## 授权实测记录

### 真实记录与授权生命周期

授权 Windows 11 隔离虚拟桌面运行，使用合成全屏目标、新建临时加密目录与
`--no-runtime` 隔离浏览器配置；跨进程生命周期批次绑定候选
`0f4b2d9dca309efded90b65ff0960d8ec9ef1332`，更早的记录/OCR 报告未绑定候选：

- 未同意启动保持 `recording_state=paused`，activity/capture 均停止，等待 3 秒无
  新增视觉记录。
- 跨进程显式同意后只在同一 controller 启动一次 activity/capture；撤权后一个
  监督周期内停采且历史仍可检索；同目录重启保持 declined/paused。
- 手动暂停后重复保存 granted 不会自动恢复；暂停 3 秒视觉记录零增长。
- 正常关闭 UI 后监听释放；同目录重启换端口，历史、视觉内容哈希与关闭模块策略
  保持不变。
- 真实 Windows.Media.Ocr 在隔离捕获上完成 1 条索引，公开合成词可检索；该轮为
  合成目标，不包含个人窗口、历史或 Agent 存储。

### 真实敏感哨兵遮罩

候选 `3f40bcdafb0f2c508d3cb4d7877d1dc8e89ba97f`，Windows 11 隔离虚拟桌面
（4 → 5 → 4），公开窗口与命中内置 `payment` 标题规则的合成敏感窗口并排显示：

| 检查 | 结果 | 脱敏观察 |
|---|---|---|
| 落盘原图遮罩 | `PASS` | 1707×1067 截图的敏感半区纯黑像素比例 1.0，公开半区非黑比例 1.0 |
| OCR 与搜索 | `PASS` | 公开词 `ALPHA` 视觉 OCR 命中 1；受保护合成词 `OMEGA` 的 observation 与 visual evidence 命中均为 0 |
| 明文与日志 | `PASS` | 正常关闭 UI 后扫描隔离数据目录、UI 日志与截图，未出现受保护合成词明文 |
| 缩略图独立读取 | `SKIPPED` | 授权 UI 不暴露加密缩略图内容；共享生产捕获回归验证遮罩先于缩略图和 OCR 派生 |
| 真实锁屏/解锁 | `BLOCKED` | 无保证可恢复的远程解锁路径，本轮未执行锁屏，不得以合成锁状态替代 |

### 授权受控会话全流程实测（`8bfec7c`）

候选 `8bfec7c4b585890f0902c2188ca432d3b68a5356`（`ThenDock-Beta-0.1.0-windows-x64.zip`
SHA-256 `ffb346b6f330acb13b950f6e0d8855f019543671aed31daa7c142f1178cfaeef`，
`thendock.exe` SHA-256
`cbf124ebdb40dc0c8d954cd7421ae120bd855462adf832dccddde60c67bfdc1a`），
在授权 Windows 11 隔离虚拟桌面（`4 → 5 → 4`，`2560x1600`）经由
`scripts/start-privacy-acceptance-session.ps1 -AuthorizedDedicatedEnvironment`
（一次性 `stdin` 管道会话、`THENDOCK_KEY_PROVIDER=dpapi`、独立临时数据目录）执行
Path 2B 完整隐私验收，**26/26 项检查全部 `PASS`**：

| 检查 | 结果 | 脱敏观察 |
|---|---|---|
| 启动鉴权与默认未同意 | `PASS` | `doctor=ok`；匿名 `GET /healthz` 返回 `401 session_required`；启动态 `consent=undecided`、`paused=true`、`activity_live=false`、`capture_live=false` |
| 未同意前拒恢复与零增长 | `PASS` | 恢复请求返回 HTTP `403`；等待后观测、视觉证据与密文 blob 均保持 `0` |
| 显式同意与实时捕获 | `PASS` | `consent=granted`、`paused=false`、`activity_live=true`、`capture_live=true`；启用 `ocr` 后生成视觉证据 |
| 真实 OCR 与敏感排除 | `PASS` | 真实 `Windows.Media.Ocr`（`ocr_text_length=84`）命中公开英文 `ALPHA`、`THENDOCK`、`9124`、`synthetic` 与中文 `合成隐私验收测试`（API/CLI 视觉命中 `1/1`）；命中内置 `payment` 规则的受保护合成标记 `OMEGA` 与哨兵在 OCR 布尔核对、API 与 CLI 中均为 `0` 命中 |
| 落盘原图遮罩与加密缩略图 | `PASS` | `1707×1067` 原图（`28657` 字节）敏感半区纯黑像素比例 `1.0`，公开半区非黑比例 `0.986729`（深色文本像素比例 `0.014259`）；对应加密缩略图 blob（`*2d7468756d62.tdf`）已生成（`blob_count=2`、`thumb_blob_count=1`） |
| 暂停、恢复与跨进程撤权 | `PASS` | 手动暂停零增长并可恢复；跨进程 `consent --decline` 后监督周期内停采且零增长，历史仍可检索；禁用 `ocr` 并在关闭会话后释放监听 |
| 重启持久与手动暂停保护 | `PASS` | 换端口重启后匿名 `/healthz` 仍为 `401 session_required`，保持 `denied`/`paused`/`ocr` 禁用且历史可检索；跨进程 `consent --grant` 可重新启动，手动暂停后重复 `grant` 不覆盖暂停（`paused=true`、`runtime_status=paused`、零新增） |
| 静态密文与输出扫描 | `PASS` | 双会话均 `graceful_window_close` 且监听释放；扫描隔离数据目录 `11` 个文件（含 `4` 个 `.tdf` blob）与全部会话输出，明文哨兵命中 `0`、`.tdf` 内 PNG 文件头命中 `0` |
| 隔离与清理 | `PASS` | 虚拟桌面恢复 `4 → 5 → 4`，临时数据目录已移除，残留 `thendock`/`thendock-ui` 进程数为 `0` |
| 缩略图独立 UI 解码 | `SKIPPED` | 授权 UI 不暴露加密缩略图内容；加密缩略图存在性与静态扫描已实测通过，遮罩先于缩略图派生由共享生产捕获回归覆盖 |
| 真实锁屏/解锁（`Win+L`） | `BLOCKED` | 远端无人值守环境无保证可恢复的解锁路径，本轮未执行锁屏，不得以合成锁状态替代 |

上述实测只证明隔离合成目标上的行为；#25 仍因真实 `Win+L` 锁屏/解锁缺口保持开放。

### 授权本机三屏混合 DPI 跨屏遮罩与真实 OCR 实测（`35bba97`）

候选 `35bba979106013b191c1ddaed368214ef47f46e2`（`ThenDock-Beta-0.1.0-windows-x64.zip`
SHA-256 `45c1bc0c429f1e2bfc65cc1b6193feeb2e44b8bd9ec3c8e487fcbffc8e82b71c`，
`thendock.exe` SHA-256
`fd75be74db4f4e5524912677d3f55d056ebb05e674f5cf8294f5d366a7429e0a`），
在授权本机 Windows 11 空白隔离虚拟桌面（`5 → 6 → 5`，三屏混合 DPI，
`THENDOCK_KEY_PROVIDER=dpapi`、独立临时数据目录）执行 Path 2B 跨屏敏感遮罩验收，
**12/12 项检查全部 `PASS`**：

| 检查 | 结果 | 脱敏观察 |
|---|---|---|
| 启动鉴权与授权 | `PASS` | 匿名 `GET /healthz` 返回 `401 session_required`；显式 `grant` 成功 |
| 三屏物理分辨率采集 | `PASS` | `DISPLAY2`（175% 主屏）`3840×2160`、`DISPLAY3`（100% 竖屏）`1080×1920`、`DISPLAY1`（200% 副屏）`3072×1920`，无 DPI 虚拟化缩水 |
| 跨屏敏感窗口遮罩 | `PASS` | 横跨 `DISPLAY2`（175%）与 `DISPLAY3`（100% 竖屏）边界的合成 `payment` 窗口在两屏纯黑遮罩比例均为 `1.0`（`16,575` 与 `12,090` 采样点）；三屏公开区非黑比例分别为 `0.995092`、`0.998806`、`0.999074` |
| 真实 OCR 与零命中 | `PASS` | 真实 `Windows.Media.Ocr` 命中公开英文 `ALPHA` 与中文合成词；受保护哨兵在观测与视觉检索中均为 `0` 命中 |
| 静态密文扫描与清理 | `PASS` | 会话优雅关闭；扫描 `19` 个落盘文件（含 `12` 个 `.tdf` blob），明文哨兵命中 `0`、`.tdf` 内 PNG 文件头命中 `0`；临时目录已移除，残留进程 `0` |
| 真实锁屏/解锁（`Win+L`） | `BLOCKED` | 仍待现场人工 `Win+L` 锁屏与手动解锁验证，#25 保持开放 |
