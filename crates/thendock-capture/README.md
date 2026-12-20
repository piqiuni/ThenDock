# `thendock-capture`

Issue #5 的屏幕证据采集引擎。它只通过注入的屏幕源、时钟与加密 `BlobStore` 工作，默认活动屏每 60 秒采样，其他启用屏只在画面变化时保存新 blob。

## 行为边界

- 活动屏可按屏关闭与调频；活动屏被关闭时回退到下一个启用屏。
- 静止帧去重仍更新最近观测时间；变化帧创建新 blob，旧记录共享同一 blob，只有最后一个引用删除时才删除 blob。
- 离席、锁屏、隐私暂停或捕获失败时停止/释放会话，只写固定安全原因；隐私决策支持 `Allowed`、`Mask(regions)`、`Excluded`、`Uncertain`。
- `Mask` 在哈希、缩略图、PNG 编码、blob 写入和 OCR 输入前校验全部区域并原子覆盖为不透明黑色；无效、越界或帧尺寸不一致的遮罩整屏跳过。
- 主图与缩略图分别通过 `BlobStore` 写入；删除与到期联动清理记录、待办索引和两个 blob。
- `PrivacyPolicyGate` 消费 `thendock-privacy` 的进程、标题、网站规则与 `must_mask`，结合窗口几何、可见性和可靠遮罩事实生成精确的显示局部遮罩；无法可靠精确遮罩的副屏或局部重叠整屏跳过。
- `WindowsScreenSource` 使用 GDI 按屏采集并释放 DC/位图资源；真实窗口网站与遮挡事实由上游 `WindowPrivacySource` 提供，缺失或冲突时 fail-closed。

## 验证

`cargo test -p thendock-capture` 使用合成双屏与像素，覆盖 60 秒默认频率、按屏策略、变化/去重、安全缺口、删除联动，以及真实 `ExclusionPolicy`、`PrivacyPolicyGate` 与 `EncryptedBlobStore` 的端到端遮罩链路：解码主图/缩略图像素、扫描 blob 字节并检查 OCR 输入均不含哨兵。

## 未实测限制

- 未读取真实屏幕；双屏、混合 DPI、热插拔、HDR/受保护内容与长期资源占用需要在隔离授权环境验证。
- 混合 DPI、窗口移动竞态、DWM 组合/阴影、跨屏窗口和真实遮挡事实仍需要在隔离授权环境实测；当前适配器只信任与快照不冲突的精确矩形和可靠遮罩标记。
