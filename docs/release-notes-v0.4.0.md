# AI Game for Memory v0.4.0

发布日期：2026-12-21 · 游戏认知与叙事记忆层

上一版 `GameMemory` 已有角色 / scope、召回、提示、承诺、关系和存档，但角色“怎么知道”、游戏事件“何时触发想起”、长线剧情“怎么收束”、关系 / 承诺“为什么改变”仍要宿主自己拼。v0.4.0 把这六块补成同一回合、同一存档、同一检索闭环。

底层 `MemoryHub::SCHEMA_VERSION` 仍为 **2**；`game/state.json` 的 `GAME_VERSION` 从 1 升到 **2**，v1 旧状态自动按默认空集合加载并写回，无需迁移脚本。没有删除旧方法；新能力通过新类型 / 新方法加入。

## 1. 角色观察 / 认知层

- `Observation` 把角色与一条已存在 Episode 关联，不复制事件。
- 渠道：`Witnessed / Heard / Read / Inferred`；记录 `source_actor_id / source_note / confidence / learned_at / created_turn / updated_turn / status`。
- `observe(ObservationRequest)` 进 pending；可引用底层已提交事件或本回合更早缓冲的 Episode。来源角色须注册且不能是观察者本人；`事件时间 <= learned_at <= 当前回合时间`；confidence ∈ [0,1]。
- `retract_observation(id, reason)` 保留记录并标 Retracted，默认不再召回；重复撤回幂等、同 ID 不复用。纠正请撤回后新建。
- `observations(actor_filter, include_retracted)` 与 `get_observation` 读取已提交观察。
- **Episode 默认可见性变为 scope 可访问 OR 有 Active 观察**：观察可以让角色知道 scope 外的一条事件；scope 授权不会因为观察撤回而消失。`RecallOptions::observed_only(true)` 只返回该角色有 Active 观察的 Episode；`include_observations(false)` 可恢复纯 scope；二者不能互相矛盾。
- 召回按渠道权重 × 置信度轻微加权（亲历 0.15 / 读到 0.10 / 听说 0.05 / 推断 0.02），`RecallBundle.observations` 返回已召回 Episode 对应的该角色 Active 观察，提示显示“听说（来自 alice，来源备注：…，置信度 0.65）”。

边界：仍不自动识别谁在场、谁撒谎或嵌套信念；confidence 是排序权重，不是概率。摘要 / 知识 / 承诺仍按 scope 返回，`observed_only` 只筛 Episode。

## 2. 触发式召回与按角色使用强度

- `trigger_recall(TriggerRecallRequest::new(actor, trigger))` 是副作用入口；`recall_for` 保持只读。
- `RecallTriggerKind`：`SceneEnter / MeetActor / DialogueCue / ActionFailure / CommitmentDue / Manual`。
  - `Auto` 映射：ActionFailure → Reflection；CommitmentDue → Planning；其余 Dialogue。
  - MeetActor / DialogueCue / ActionFailure 需要非空 cue；SceneEnter 无 cue 用当前场景地点或名称。
  - `due_window` 可为 0（只含已到期 / 此刻到期），负数拒绝。
- 返回 `TriggeredRecall { trigger, bundle, reminders, step_reminders, usage_recorded }`。`reminders` 为窗口内到期的 Open 承诺；`step_reminders` 为可见 Open 承诺中 Pending / Blocked 且步骤 due 在窗口内的提醒，已完成 / 已跳过不提醒。基于最后已提交游戏时间，不后台调度。
- `MemoryUsage { actor_id, source, memory_id, recall_count, last_recalled_turn, last_recalled_game_time }`，按角色 × 来源（Knowledge / Episode / Commitment / Relationship / Summary） × ID 独立。
- 强度公式：`ln(1 + recall_count) × 0.5^(回合年龄 / 8)`；知识 / Episode / 承诺 / 关系 / 摘要排序乘 `1 + 0.08 × strength`，不直接修改生命周期重要度。知识先多取 4× 候选再按角色强度重排，避免 top-k 外的高强度记忆永远出不来。
- 触发在 pending 回合内写 `usage_upserts`，可多次累计，`commit_turn` 应用 / `discard_turn` 回滚；没有未提交回合时直接原子写入已提交状态。`memory_usage(actor_filter)` 可查。

## 3. 可追溯、可修订、可失效的章节 / 任务摘要

- `StorySummary` 类型：Chapter / Quest / Session / Arc；字段含 title、summary、scope、`episode_ids`、importance 1..5、tags、`valid_from / valid_until`、status Active / Invalidated、`superseded_by`、`invalidation_reason`、revision、创建 / 更新回合与游戏时间。
- `set_story_summary(StorySummaryRequest::new(kind, title, summary, episode_ids))`：证据至少一条，必须已提交或本回合更早缓冲，不能重复 / 空 / 不存在。
- 指定现有 Active ID 是修订：替换字段并 `revision + 1`；已失效摘要不能同 ID 复活，新建摘要用新 ID。
- `invalidate_story_summary(id, reason, superseded_by)`：原因必填；替代摘要必须存在、Active、不能是自己。重复失效幂等。
- 默认 `story_summaries(kind_filter, false)` 与召回只取 Active；时窗只决定 `is_effective(now)` 并影响召回，不自动改状态，到未来窗口可再次生效。`get_story_summary` 按 ID 读。
- 召回新 `summaries` 与 `RecallSource::Summary` 解释；提示显示种类、revision、重要度、证据列表、有效时间与替代关系。摘要按 scope 可见，不因 observed_only 过滤。

边界：摘要文本由宿主 / GM / 外部模型写，库只保证证据存在、版本、有效性、失效 / 替代；不自动生成、不检查文本是否由证据逻辑推出、不因观察撤回自动失效摘要。

## 4. 关系事件历史

- 原 `set_relationship / adjust_relationship / remove_relationship` 保留，等价于空上下文。
- 新 `set_relationship_with_context / adjust_relationship_with_context / remove_relationship_with_context` 接受 `RelationshipContext::new().reason(…).episode(…)`。
- `RelationshipEvent { kind: Set/Adjusted/Removed, before, after, reason, episode_id, turn, game_time }` 只追加；`relationship_history(from, to)` 可查。同回合每次修改记录自己的 before / after；移除不存在 false 且不写历史。
- 当前 `Relationship.last_reason` 还会进提示。关系仍是三维数值态度，没有 faction / reputation / 类型图或自动传播。

## 5. 承诺计划步骤、历史与提醒

- `CommitmentRequest::step(CommitmentStepRequest::new(desc))` / `.steps`；`CommitmentStep` 有 step_id、description、condition、optional、due_at、Pending/Done/Skipped/Blocked、note、updated_turn。同承诺内 step_id 唯一；步骤 due 不早于承诺 made。
- `add_commitment_step` / `update_commitment_step` 仅对 Open 承诺；修改记 note / 回合。全部步骤完成不会自动把承诺状态改成 Fulfilled，也不自动判违约。
- `CommitmentUpdate::reason` 可用；`set_commitment_status_with_reason` 记录原因，旧 `set_commitment_status` 包装无原因。
- `CommitmentEvent::{Created, Updated, StatusChanged, StepChanged}` 只追加，`commitment_history(commitment_filter)` 可查；`maintain` 自动标 Expired 也追加 StatusChanged 历史。
- `due_commitments(actor, window)` 返回可见 Open 且 `due_at <= 当前已提交时间 + window`；`due_commitment_steps(actor, window)` 返回可见 Open 中 Pending / Blocked 且步骤 due 在窗口内的 `CommitmentStepReminder`（optional / overdue）。`trigger_recall(...CommitmentDue...)` 同时返回两类提醒。仍然不后台定时、不自动完成、不生成循环承诺。

## 6. 幂等事件入口、因果与确定性

- `EventIngestRequest::new(idempotency_key, EpisodeRequest)`，可 `.source_event_id(…)`、`.caused_by(parent_id)`、`.sequence(n)`；`ingest_event` 返回 `EventIngestResult { receipt, replayed }`。
- 去重键 1~512 字节；与原始 Episode 请求的 SHA-256 绑定。相同键 + 相同正文（pending 内或已提交后）幂等返回旧 `EventReceipt`，`replayed=true` 且不新增 Episode；已提交回执不需要先开新回合。同键 + 不同正文返回 `InvalidInput`。
- `EventReceipt` 存上游 source_event_id、父事件、sequence、payload_sha256、接收回合 / 时间。父事件必须已提交或本回合更早缓冲，不能未来 / 自己；`event_receipts / event_receipt_for_episode` 可查。
- 同分 / 同游戏时间的 Episode 召回用 sequence 降序再按 ID，明确先后；它不替代游戏权威事件日志或分布式去重。
- 游戏层自动 ID（g / ep / cm / cs / ob / ss / rh / ch）由 `SHA-256(domain | turn | game_time | nonce)` 前 16 hex 生成，相同状态 + 输入顺序可复现，新回合不复用显式 ID 仍受碰撞保护。安全槽 / checkpoint 名随机后缀不属于叙事数据。

## 回合、存档与迁移

- 所有新写入走现有 pending 回合，部分 Hub 写入失败后保留 pending 可重试；新元数据在 Hub Apply 成功后一起原子写回。`discard_turn` 丢弃观察 / 摘要 / 历史 / 使用 / 回执，不留下未提交时间线痕迹。
- `save_game / load_game` 的 `GameSnapshot` 现在一起保存并恢复观察、摘要、关系 / 承诺历史、使用记录、事件回执、计划步骤、最近关系原因；`__safety_*` 槽同样完整。
- `game/state.json` v1 自动读取为 v2（新集合默认空、步骤空、last_reason None）；打开即写回 v2。重开时校验新字段的置信度 / 摘要证据 & 状态 / 历史引用 / 使用键 / 回执哈希等，坏数据明确 `Corrupt`。
- 新 `GameInfo` / `PendingTurnInfo` / `TurnCommitReport` 统计字段带 serde 默认；新增枚举 variant / struct 字段属于 0.x 的 API 变化：外部构造请求应使用 builder，match `RecallSource` 需覆盖 Summary。
- 历史 / 使用 / 回执没有自动压缩配额，保存槽仍全量复制；`game/state.json` 仍不属底层 Hub clear_all / doctor，不要混用两种写入口。

## 验证与示例

- 新 [`examples/game_cognition.rs`](../examples/game_cognition.rs) 跑完整切片：观察来源 → 章节摘要 → 计划 → 提醒 → 幂等重放 → 撤回 / 失效 / 关系历史 → 存档回滚。
- 新 `tests/game_cognition.rs` 9 个公共 API 回归；WSL Debian 与 Windows MSVC Rust 1.85.1：fmt、locked clippy、**200 项测试**（45 单元 + 154 集成 + 1 文档）、10 个示例、rustdoc `-D warnings`、Windows package 与 crates.io publish dry-run 通过；CI Windows + Ubuntu 在提交与 `v0.4.0` 标签上通过。

完整使用说明见 [游戏接入层](GAME_MEMORY.md)，边界见 [已知限制](LIMITATIONS.md)，上一版见 [v0.3.2](release-notes-v0.3.2.md)。
