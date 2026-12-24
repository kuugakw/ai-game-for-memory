# AI Game for Memory v0.8.0（未发布）

本版是针对 v0.7.0 安全 / 工程复审的修复提交，**尚未提交到远端、未打 tag、未发布 crates.io**。
其中时间 API 的公开返回类型发生破坏性变化，下一正式版本按 0.x semver 使用 **0.8.0**，不能作为 0.7.1 发布。

## 恢复与数据完整性

- 恢复检查点或 `clear_all` 在回滚失败后，`MemoryHub` 会被隔离；`poisoned_reason()` 返回原因。此后所有会改变状态的 API（包括 `close` 和 `clear_all`）返回错误，必须 drop 后重新 `open` 完成恢复，防止错误返回之后已确认的新写入被下一次打开静默回滚。
- 所有 `MemoryHub` 公开变更入口统一经过隔离检查；新增模块内回归验证隔离实例拒绝 stage / remember / checkpoint / clear_all / close，重新打开后恢复可用。
- 恢复事务的 registry 备份使用原子写 + fsync，回滚前检查备份的 format / version，损坏备份不会覆盖正式注册表。JSONL 追加逐条无 fsync 的既有边界不变。

## 可见性与语义

- 转述召回改为 fail-closed：`best_observation` 要求整条祖先链存在且 Active；Character、World `observed_only` 与摘要证据共用该检查。旧 / 损坏状态留下的断链 Active 后代仍可 open、审计并幂等修复，但修复前不会被这些路径召回或充当摘要证据。
- `settle_commitment` 只在状态、原因、证据集合都与已有结算一致时幂等成功；同状态但新原因 / 新证据明确返回 `InvalidInput`。
- `invalidate_story_summary` 对已失效摘要比较完整结果，仅同原因、同替代时幂等；不同请求返回冲突。 pending 与本回合先前更新也使用最新状态，不再被旧 committed 值绕过。
- `record_memory_feedback` 与召回 / trigger 一样拒绝未完成 `pending_load` 的恢复窗口，避免已确认反馈在恢复时丢失。

## 资源边界与平台

- `GameMemory::MAX_GAME_STATE_BYTES = 32 MiB`，`MAX_PENDING_GAME_MUTATIONS = 1024`；每次状态写前计算完整序列化字节与 pending 变化条目数，新增长超限返回 `InvalidInput`，不写入磁盘、不更新内存。旧 v0.7 已合法写出的超大状态仍可 open：实例获得按原文件大小 / 条目数为准的只减不增兼容预算，能 discard / commit 但不能继续增长；中断恢复收尾与旧 GAME_VERSION 升级不受新预算阻断。
- 该上限把模型驱动逐条缓冲造成的写放大限制在有限范围；尚未做单字段配额、批量 WAL 或组提交，`MemoryHub` 直接层仍以可信宿主为前提。
- `util::safe_stem` 不再原样输出 Windows 保留设备名；已加哈希并保留可逆 / 稳定规则。
- 地点最短路用 i128 累加；`shortest_location_distance` 对超过 `i64` 的结果返回 `InvalidInput` 而非误报不可达；`nearby_locations` 在 i128 中按半径筛选，只排除半径外的远点，不会让溢出远点使整个查询失败。
- 检查点 manifest 为合法 UTF-8 路径保持旧格式；Unix 非 UTF-8 路径存原生字节，Windows 未配对代理项存 UTF-16 code units，恢复与 doctor 共用严格相对路径校验。

## 大型 / 单 NPC 游戏扩展

- **按角色构造召回视图**：`recall_for` 不再先深拷贝全局 observations / relationships / commitments / summaries / usage / suppressions / event receipts 再过滤。只克隆目标角色的观察、关系和摘要等；观察闭包额外包含其转述链祖先以保持 fail-closed；使用强度、遗忘、承诺提醒和摘要候选按同一可见性规则先过滤。World 与 Character 语义未改，默认 Character 不允许读其他角色 holder 或无关私密关系。**注意这是分配 / 内存峰值优化，不是复杂度降阶**：过滤本身仍可能要遍历全局 observation / relationship / 使用记录表，成对关系与每个角色已知事件增多仍会增加扫描。
- **热路径去全局表**：`trigger_recall` 的幂等回执查询改为按 ID 叠加读取，使用强度按角色读取，到期承诺 / 步骤只看本角色可见候选；`record_memory_feedback`、遗忘 / 恢复、遗忘预览、普通 `observe` 的重复 / 更正检查也只读相关角色集合。
- **原子批量 API**：`trigger_recalls(Vec<TriggerRecallRequest>)` 与 `observe_many(Vec<ObservationRequest>)` 按输入顺序在当前回合叠加，所有请求成功后才做一次状态原子写 + fsync；成功只保留一份批前回滚快照，任一失败会恢复批前内存且磁盘保持原样。上限 `MAX_GAME_BATCH_REQUESTS = 256`，恢复窗口外的空批不写盘。`trigger_recalls` 与等价的逐次 `trigger_recall` 返回及最终持久状态相同（仅独立 `begin_turn` 的墙钟 `started_at` 不同），重复键批内 / 跨批重放不会增加使用次数。
- **1 个 NPC 不改用法**：无需批处理、额外 actor 或配置；单个 `trigger_recall` / `observe` 保持原 API，仅受惠于按角色视图。批量 API 是可选优化，不引入线程、后台任务或并发写者。
- **批量合并与事务编排集中**：全局和按角色过滤的按值合并表复用 `game/overlay.rs` 的 upsert / delete-overlay；单 key 查询继续借用专用 helper，事件回执序号表不复制 payload。`trigger_recalls` / `observe_many` 共用 `run_state_batch` 的预算、回滚和单次落盘，直接由迭代器驱动请求，后续批量入口无需复制事务代码，`StateWriteMode` 明确区分单次立即写与批内延迟写。关系读取与写入投影统一为 upsert 胜 delete。
- **复现探针**：`examples/npc_scale_probe.rs` 建模 1 / 12 / 32 NPC，含每个角色 12 条私有信念、每人观察所有事件、到其他每个角色一条关系；测量只读召回、顺序 / 批量触发、commit 与 save。该探针是诊断近似，不是稳定计时基准；不要求宿主采用稠密全关系图。方法、原始前后采样与边界见 [NPC 数量扩展诊断](NPC_SCALE.md)。

## 时间与供应链

- 移除 `chrono`（RustSec unmaintained，`RUSTSEC-2026-0543`），改用 `jiff = 1.1.1`（MSRV 1.85，OSV 无已知公告）。曾评估 `time` 但未采用：0.3.45 受 `RUSTSEC-2026-0009` 影响，其修复版要求 Rust 1.88。**破坏性 API**：`util::now_local()` / `format_timestamp()` 使用 `jiff::ZonedDateTime`；存盘时间字符串使用 UTC RFC-3339 绝对时刻。Rust 调用者需随日期类型一起迁移。
- `tests.yml` 的 `actions/checkout`、`dtolnay/rust-toolchain`、`Swatinem/rust-cache` 全部 pin 到 40 位 commit SHA；新增独立的 RustSec audit job（只读 contents + checks write）及 Cargo / Actions Dependabot。
- 新增 `SECURITY.md`，说明私有漏洞报告、支持范围、标签 / 文件威胁模型与当前未签名的发布验证边界。
- README MSRV 徽章改为 1.85.1+；依赖清单同步移除 chrono。

## 仍未自动完成的安全发布配置

- annotated tag / 发布 artifact 签名需要维护者自己的 GPG / SSH 签名身份。
- crates.io Trusted Publishing 与 provenance 需要在 crates.io 账户页注册可信发布者和 GitHub environment，再添加发布 job；本轮不携带凭据、不更改远端配置，也不发布。

## 验证

- Windows MSVC 与 WSL Debian / Rust 1.85.1：fmt、clippy、**257 项测试**、rustdoc、10 个功能示例、package / publish dry-run；`npc_scale_probe` 诊断探针另在 Windows release 构建运行。
- 新增回归覆盖恢复隔离、祖先链 fail-closed 召回、完整结果幂等、反馈 pending_load、资源上限与旧大状态只减不增迁移、Windows 设备名、i128 距离溢出 / nearby 筛选、DST fold / gap、非 UTF-8 检查点实际恢复路径。
- 对 73 个锁定依赖的 OSV 批量查询无已知公告；不再依赖 chrono 或受 DoS 公告影响的 time。
