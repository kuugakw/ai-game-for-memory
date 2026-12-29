# 游戏接入层 GameMemory

> [主页](../README.md) · [文档索引](README.md) · [使用指南](USAGE.md) · [v0.8.1 发布说明](release-notes-v0.8.1.md) · [v0.8.0 发布说明](release-notes-v0.8.0.md)

`GameMemory` 是面向游戏循环的高层入口：在底层 `MemoryHub` 之上管理角色可见性、角色获知、触发式召回、上下文、回合、承诺 / 计划、关系、叙事摘要和游戏存档。`MemoryHub` 仍是存储 / 检索内核；`GameMemory` 私有持有它，不暴露可变 Hub。根包默认 feature `game` 启用这一层；只需通用记忆核心时可用 `default-features = false`，此时 `GameMemory` 及游戏专用内部助手不编译，核心 `MemoryHub` 与 `agfm` CLI 保持可用。

可运行切片：

- [`examples/game_memory.rs`](../examples/game_memory.rs)：角色可见性 → 场景召回 → 模型上下文 → 存档 / 读档；
- [`examples/game_cognition.rs`](../examples/game_cognition.rs)：观察来源 → 章节摘要 → 计划提醒 → 幂等事件 → 撤回 / 失效 → 读档恢复。

## 1. 角色、scope 与观察 / 认知

- 注册角色 ID 必须规范唯一（小写 / NFKC / 单空格），默认有公共 `world` 与私有 `actor:<id>` scope；`grant_scope / revoke_scope` 可共享 `group:party` 等，但私有 scope 不能授予。`remember_private` 写 scope 私有知识；`host_confirm_knowledge` 是独立可信宿主 / GM 入口，绝不能暴露给 NPC 或模型工具。
- **v0.5 默认认知模式为 Character**：`RecallOptions::new` / `Default` 的知识只取 `holder=actor` 且 scope 可访问的角色信念，**不取 holder=None 世界事实**；Episode 只取该角色 Active 观察。`RecallOptions::world(query)` / `.mode(RecallMode::World)` 保留 v0.4 的客观事实 + scope Episode 视图。`actor_id` 仍由调用方传入，库不做身份认证。
- 事实级角色信念用 `remember_belief(actor, RememberRequest)`：强制 holder=该角色、scope=`actor:<id>`、verified=false；一张知识卡为一个可独立真假的命题，confidence 可不同。`remember_private` 不会把 holder=None 事实自动变成 Character 信念。
- **观察**（写入、派生、撤回与查询状态机由 `cognition/observation.rs` 独占）是一条轻量认知记录，不复制 Episode：`observe(ObservationRequest::new(actor, episode, channel))`。渠道为 `Witnessed / Heard / Read / Inferred`；可记录 `source_actor`、`source_note`、`confidence ∈ [0,1]`、`learned_at`。获知时间不能早于事件，也不能晚于当前回合；来源角色必须已注册且不能是观察者自己。观察子模块只经父模块的有效视图、回合写保护和状态原子写入口工作，不直接访问 Hub；两个批量入口共用的 `run_state_batch` 留在 `cognition.rs`。
- 一条事件只存一次，可有多个角色观察：Alice 亲历、Bob 听 Alice 说、Carol 读到失真记录。`recall_for` 默认返回 `observations: { episode_id → Observation }` 与逐条解释；提示会标“听说（来自 Alice，置信度 0.65）”。Character 默认只看 Active 观察；`include_observations(false)` 会关闭观察 Episode。`observed_only(true)` 在 World 模式仍可显式只用观察（不能与 include_observations=false 同用）。
- 同一 `(actor, episode)` 只允许一条 Active 观察：多个消息来源请合并进 `source_note`，或先撤回旧观察再新建。v0.4.0 留下的历史重复 Active 记录按固定优先级选一条（亲历 > 读到 > 听说 > 推断，再置信度、获知时间、ID），排序不再依赖 map 的偶然顺序。
- **观察转述 / 来源链（v0.7）**：`retell_observation(RetellObservationRequest::new(source_observation_id, listener_actor_id))` 从一条 Active 观察向另一角色转述；记录 `derived_from_observation_id / hop_count / origin_actor_id`，默认 Heard、置信度每手乘 0.8，可覆盖 confidence / note / observation ID。同一 `(actor, episode)` 仍有唯一 Active 约束；来源撤回、任一祖先失活或事件更正后不能继续转述，旧事件也不能重新 `observe`。`observation_chain(id)` 按“最初观察 → 当前”返回完整链，prompt 标“转述第 N 手，根源 X”。转述不自动推断谁会说、谁相信或是否撒谎。
- **Character 默认 Episode 只按 Active 观察可见**；World 模式才是 scope 可访问 OR 有观察。`retract_observation(id, reason)` 将该观察及其所有仍 Active 的转述后代标 Retracted、默认不再召回，仍保留审计记录；即使根已撤回，幂等重试仍会修复旧数据里遗留的 Active 后代，已经继承的转述链可继续审计。同 ID 不能复用，纠正请撤回后新建。
- `retract_episode(id, reason)` 做事实性撤回：Episode 保留审计但从所有召回隐藏，其 Active 观察自动撤回，引用它的 Active 摘要自动失效；`correct_episode(id, replacement_request, reason)` 可同时写替代 Episode，替代事件需宿主重新 observe。`episode_corrections()` / `get_episode_correction(id)` 可查。完全相同的更正重试是幂等成功（显式或自动 replacement ID、同回合 pending 或提交后都可），不会重复缓冲替换；同目标换原因 / ID 或改替换内容则拒绝。
- 观察只表达“谁通过什么渠道知道”，不自动判断真假、意图或嵌套信念；谎言的撤回 / 覆盖和人物是否在场仍由宿主决定。

## 2. 触发式召回、使用强度与上下文

- `recall_for` 是只读召回（实现由 `game/recall.rs` 独占）：存在 pending 回合时以该回合的 `game_time` / `turn_id` 作为有效时间，否则用已提交值；知识按有效时间校验有效期，Episode 排除未来 / 默认排除归档。Character 模式只取 holder=actor 的信念和 Active 观察 Episode；World 模式才按 scope 检索再合并观察（匹配字段包含 participants）。随后按同地点 +15%、参与者亲历 +10%、在场者相关 +5%、观察渠道 / 置信度、角色使用强度加权。查询非空乘 BM25；空查询按游戏时间 / 重要度 / 强度 / 因果序号浏览。pending 中尚未写 Hub 的知识 / Episode 仍不可见；pending 的承诺、关系、观察、摘要、更正、使用记录、反馈、触发回执和遗忘叠加到有效视图，discard 后一并回滚。`recall.rs` 不写盘、不提交回执或使用强度；这些修改由显式 `trigger_recall` 写入路径负责。
- **多 NPC 内存扩展（v0.8）**：`recall_for` 不深拷贝全局按角色集合；只为目标角色构造有效观察闭包（自己的观察及转述链祖先）、自己的使用强度和关系、可见承诺 / 摘要 / 声望，回执只建 episode→最大序号表（仍遍历全部回执，但不复制其 payload）。`effective_*_for_actor` 合并顺序保持 pending upsert 覆盖 committed、删除先于 upsert；World / Character 的可见性规则完全沿用。1 个 NPC 与十几个 NPC 都走同一路径，不靠特殊分支。**这是深拷贝 / 分配优化，不是 index 或复杂度降阶**：部分过滤仍扫全局 observation / relationship / usage 等表，成对关系仍占 O(N²) 状态空间；全局回执、关系和成对数据越多，单次召回仍可能更慢。
- `trigger_recall(TriggerRecallRequest::new(actor, trigger).cue(…).due_window(…))` 是写使用记录的游戏事件入口。`RecallTriggerKind`：`SceneEnter`、`MeetActor`、`DialogueCue`、`ActionFailure`、`CommitmentDue`、`Manual`。`SceneEnter` 无 cue 时用当前场景地点 / 名称；`MeetActor / DialogueCue / ActionFailure` 需要非空 cue。`Auto` 意图按触发映射为 Dialogue，`ActionFailure → Reflection`，`CommitmentDue → Planning`。
- 触发返回 `TriggeredRecall { trigger, bundle, reminders, step_reminders, usage_recorded }`：`reminders` 是窗口内到期的 Open 承诺，`step_reminders` 是窗口内到期的未完成 / 受阻步骤（已完成 / 已跳过不提醒）。窗口向前看 `due_window` 个有效游戏时间，0 表示只含已到期 / 此刻到期；`due_commitments / due_commitment_steps / trigger_recall` 都使用 pending 回合时间（若有）及其承诺叠加，否则用最后已提交状态，不后台调度。
- **批量触发 / 观察（v0.8）**：`trigger_recalls(Vec<TriggerRecallRequest>)` 一次为多个 NPC 记录使用强度 / 回执，`observe_many(Vec<ObservationRequest>)` 一次记录多个 NPC 的观察；每批最多 `MAX_GAME_BATCH_REQUESTS = 256`，恢复窗口外空批成功且不写盘。批内按顺序叠加（后面的请求能看到前面的 pending 结果），全部成功才一次原子写 + fsync；任一错误恢复批前内存，磁盘不变。它们与逐次调用同语义；`trigger_recalls` 内重复 trigger_id 按有效回执幂等重放，批失败不残留使用次数 / 回执。不是跨方法通用事务，也不自动 commit_turn 或并行执行。
- **触发幂等**：`TriggerRecallRequest::id("caller-id")` 同 id + 同规范化请求重放返回 `replayed=true / usage_recorded=0`，不增加计数；同 id 改 actor / trigger / cue / due_window / options 返回 `InvalidInput`，场景解析前的签名绑定 SceneEnter。`trigger_receipts()` 可查；未指定 id 保持每次触发计数。
- **实际使用反馈**：`record_memory_feedback(actor, source, memory_id, MemoryFeedback::Used/Ignored)` 必须先有触发使用记录；`MemoryUsage` 有 `recall_count / used_count / ignored_count`。`strength = ln(1 + recall_count + 2*used_count) × 0.5^(回合年龄/8) × clamp(1 + 0.15*used_count - 0.10*ignored_count, 0.25, 4)`，召回排序乘 `1 + 0.08 × strength`；仅被返回、实际使用、明确忽略不再等价。它只改排序，不直接改生命周期重要度。`memory_usage(actor)` 可检查累计；没有角色间共享计数。
- 使用记录跟着回合：`trigger_recall` 在 pending 中先写 `usage_upserts`，`commit_turn` 才成为已提交记忆，`discard_turn` 一并丢弃；没有未提交回合时立即原子写入已提交状态。`recall_for` 不写任何东西，避免查询调试产生副作用。知识候选先多取 4× 再做角色强度重排，强度高的旧条目才有机会进入 top-k。
- **角色级遗忘**：`forget_memory_for_actor(actor, source, memory_id, reason)` 只对该角色隐藏 / 停止加权，不删共享存储；`restore_memory_for_actor` 可恢复；`actor_suppressions(actor)` 可查。`ActorForgettingPolicy::new(max_strength, min_age_turns)` + `preview_actor_forgetting_candidates` / `apply_actor_forgetting` 可按角色阈值自动选择低强度旧使用记录；策略 `.unrecalled_min_age_turns(turns)` 额外覆盖从未触发过 Episode 召回、仍 Active 且创建回合足够旧的观察（仅 Episode 来源、显式 opt-in）。**策略参数只是调用参数，不持久化**；持久化的是 apply 产生的 `ActorMemorySuppression`。旧 `preview_actor_forgetting` 仍只返回使用记录，不混入冷启动候选。apply 在 pending 缓冲、commit 持久、discard 回滚；没有后台调度。
- `RecallBundle` 带知识、Episode、承诺、关系、摘要、观察和逐条 `RecallExplanation { id, source, reason }`。只有 `id / source` 是结构化字段；`reason` 是面向人的解释文本（包含 scope / holder / 渠道 / 置信度 / 强度 / 到期 / 步骤进度等），不是稳定的机器接口。原始条目提供业务字段与各自命中分，但不保证能还原全部加权分量。`render_prompt(max_estimated_tokens)` 由只读模块 `game/prompt.rs` 独占：它只投影已召回结果，不参与可见性 / 评分 / pending，也不写状态。该方法按意图排序五类资料（Planning 先承诺，Reflection 先摘要 / 经历），用 `estimate_tokens` 启发式预算整条纳入或省略，不截断正文；`verified=false` 的 holder=None 内容标未确认陈述，角色信念始终标可能不可靠。它不是实际 tokenizer，也不防提示注入。

## 3. 可追溯、可修订、可失效的章节 / 任务摘要

- `set_story_summary(StorySummaryRequest::new(kind, title, summary, episode_ids))` 缓冲写入。`StorySummaryKind = Chapter / Quest / Session / Arc`；`scope` 默认 world，`importance ∈ 1..=5`，可带 tags 与 `valid_from / valid_until` 游戏时间闭区间。
- **证据必填**：至少一条 Episode ID，必须已提交或本回合更早缓冲；重复 / 空 / 不存在直接拒绝。摘要记录 `episode_ids` 与修订号 `revision`，召回 / 提示会显示“依据事件：…”。摘要文本是宿主 / GM / 可选 LLM 给的，库不验证文本是否由证据逻辑推出。
- 指定已经存在且 Active 的 `summary_id` 是修订：替换字段并 `revision + 1`，保留 created 时间；其他 Active 摘要用新 ID。`invalidate_story_summary(id, reason, superseded_by)` 显式失效，原因必填；替代必须指向仍 Active 的摘要且不能是自己。已失效的 ID 不能复活，请新建摘要。重复失效仅在原因与替代结果完全一致时幂等；已失效后改原因 / 替代返回 `InvalidInput`，不再静默成功（同回合 pending 也如此）。
- 失效是保留记录的审计状态；默认 `story_summaries(None, false)` 与召回跳过 Invalidated。`valid_from / valid_until` 只影响当前时刻是否 `is_effective(now)` 并进入召回，不自动改状态；到未来时间窗后恢复可见。撤回观察不会自动让摘要失效；若摘要依据了错误信息，需要宿主显式修订 / 失效。
- **v0.5 读者**：`StorySummaryRequest.visible_to(actors)` 明确读者；留空按 scope 当前可访问角色推导并固化进摘要。每个读者都必须经 scope 或 Active 观察看到每条证据，否则拒绝（防止 world 摘要泄漏私有 Episode）。Character 只召回包含该角色的 visible_to 摘要；v0.4 `visible_to=[]` 旧摘要默认不召回、审计提示。每次召回都重验读者 scope 与每条证据访问；某读者失去证据后整条摘要对该角色跳过，审计给 `summary_evidence_unavailable_to_reader`。
- **生命周期历史（v0.7）**：`story_summary_history(id)` 返回修订与失效快照。显式失效和 Episode 撤回 / 更正的级联失效都会追加 Invalidated revision（保留同一 revision 号、原因、回合 / 时间）；升级前已失效但缺最终快照的旧摘要读取时补出 Invalidated 版本。v0.4 / v0.5 旧摘要在首次失效前补录 Active 正文；更旧且完全无历史的失效记录无法还原旧状态元数据，但当前正文 / 证据 / 失效原因仍保留。
- World 模式仍按 scope 可见；`observed_only` 只筛 Episode。

## 4. 承诺 / 计划、步骤与历史

- `CommitmentRequest` 仍是 Promise / Plan / Obligation / Event，带 owner、counterparty、scope、made / due 游戏时间；状态 Open / Fulfilled / Broken / Cancelled / Expired。owner / counterparty 必须注册且可访问 scope，due 不能早于 made。
- `CommitmentRequest.step(CommitmentStepRequest::new(desc))` 带有序计划步骤：可设显式 `step_id`（同一承诺内唯一）、`condition`、`optional`、步骤 `due_at`（不得早于承诺 made）。`Commitment.steps` 初始 Pending；`update_commitment_step(commitment_id, step_id, status, note)` 改 Done / Skipped / Blocked / Pending，`add_commitment_step` 只允许给 Open 承诺追加。库不自动将“全部步骤 Done”提升为承诺 Fulfilled，也不自动判违约，由宿主显式定。
- `update_commitment` 可改摘要 / 对方 / due 并保留 ID，新增 `CommitmentUpdate::reason(…)`；`set_commitment_status_with_reason` 改状态并记录原因（原 `set_commitment_status` 等价于无原因包装）。`maintain` 仍显式运行生命周期 / 可选 Episode 巩固，并把 due 早于当前时间的 Open 承诺标 Expired，同时追加一条历史。**跨 Hub / 游戏状态可恢复**：先把 `pending_maintenance` 与原回合 / 时间 / 策略写入 `game/state.json`，再执行 Hub 整理并提交到期承诺；失败或中断后重试 `maintain(policy)` 会继续原意图，重试时另传策略不会生效。`open` 或其它入口自动完成遗留意图后的报告由 `take_maintenance_recovery_report()` 返回（取出即清空）；恢复期间其它写入被拒绝。报告只统计这次重放实际产生的增量，已完成的归档 / 巩固不重复累计，退出前未返回的计数不保证重建。策略先通过常规状态预算，意图未落盘时不会改 Hub。
- **只追加历史**：`commitment_history(commitment_filter)` 返回 Created / Updated / StatusChanged / StepChanged 事件，含前后状态、原因 / 说明、回合与游戏时间；`relationship_history` 同理。历史随游戏存档快照回滚；修改旧状态不会改写历史。没有后台线程或自动循环承诺生成器。
- `settle_commitment(id, status, reason, evidence_episode_ids)` 做证据化结算：Fulfilled / Broken 至少一条有效 Episode 证据，原因 / 证据进入历史与 `Commitment.last_resolution_reason`；Cancelled / Expired 可无证据。已关闭承诺不能改写成另一结果；同状态重复调用仅在同原因、同证据集合时幂等，改为新原因 / 证据返回 `InvalidInput`。旧 `set_commitment_status_with_reason` 仍可用但无证据会被审计提示。
- `CommitmentRequest.known_to(actors)` 指定额外知情人；Character 模式只召回 owner / counterparty / known_to，World 模式按 scope。
- `due_commitments(actor, window)` 与 `due_commitment_steps` 默认 Character 受众（owner / counterparty / known_to），`trigger_recall` 按请求的 mode 使用；均用有效时间与 pending 叠加，是显式调用。

## 5. 关系、阵营与地点图

- 关系仍是 `from → to` 的有向三维态度：trust / affinity ∈ [-1,1]、fear ∈ [0,1]，钳制后校验。`set_relationship` / `adjust_relationship` / `remove_relationship` 保留原行为。
- 想留下因果时使用 `set_relationship_with_context(request, RelationshipContext::new().reason(…).episode(…))`、`adjust_relationship_with_context`、`remove_relationship_with_context`。Episode 证据必须已提交或本回合更早缓冲且未撤回 / 更正；原方法等价于空上下文。若历史事件证据之后被撤回 / 更正，审计提示 `relationship_evidence_corrected`。
- `RelationshipEvent { event_id, kind: Set/Adjusted/Removed, channel: Private/Public, before, after, reason, episode_id, turn, game_time }` 只追加；`remove_relationship` 真正删当前态度，但历史保留。`Relationship.last_reason` 是最新一次原因，召回 / 提示会展示；完整原因链用 `relationship_history(from, to)`。同回合连续修改按顺序记录每次 before / after，移除不存在的关系返回 false 且不写历史。只有公开立场的占位（`private_explicit=false`）首次写私下通道时 `before=None`；增量仍以中性值为起点，但不会伪造“此前有明确私下中性态度”。
- **公开 / 私下双态度（v0.6）**：`Relationship.public_attitude / public_updated_turn / public_last_reason` 与私下 `attitude` 独立。`set_public_relationship_with_context / adjust_public_relationship_with_context / remove_public_relationship_with_context` 只改公开立场并追加 Public 通道事件，不改私下态度；改私下态度也保留公开立场。全量 remove 会按实际存在分别追加 Private / Public Removed；仅公开立场的占位不伪造私下历史。提示同时显示两种态度；不做动态社交传播或自动态度变化。
- **阵营与声望（v0.6）**：`register_faction(id, name, members)`（管理员操作）、`adjust_faction_reputation(actor, faction, delta, reason)`（pending，范围 [-1,1]，原因必填）、`factions(member?)`、`faction_reputations(actor?, faction?)`。Character 召回包含该角色所属阵营与其自己持有的评价；不自动因事件改声望。
- **地点图（v0.6）**：`register_location(id, name)`、`link_locations(from, to, distance)`（无向、非负整数、两端已注册）、`locations()`、`shortest_location_distance(from, to)`、`nearby_locations(from, max_distance)`（距离再 ID 排序）。不提供坐标 / 路线规划或自动切场景。

## 6. 幂等事件入口与确定性

- `ingest_event(EventIngestRequest::new(idempotency_key, EpisodeRequest))` 带调用方去重键（1~512 字节）、可选 `source_event_id`、`parent_event_ids`（`caused_by`）、`sequence`。相同键 + 相同 Episode 正文 + 相同规范化来源 / 父事件 / 序号在 pending 或已提交状态下都返回原 `EventReceipt` 且 `replayed=true`，不新增 Episode；已提交回执的重放不需要新回合。同键但正文、来源、父事件或序号任一不同都返回 `InvalidInput`，绝不静默接受另一事件。
- 因果父事件必须已提交或本回合更早缓冲，不能引用未来 / 自己；`event_receipts()` / `event_receipt_for_episode(id)` 可查回执。回执存原始请求 SHA-256、上游 ID、父 ID、序号、接收回合 / 时间。召回在原始检索分相同时用 `sequence` 降序再按 ID 排，早 / 晚事件有确定顺序；它不替代游戏权威事件日志或分布式去重。
- 游戏层自动 ID（知识 `g_`、Episode `ep_`、承诺 `cm_`、步骤 `cs_`、观察 `ob_`、摘要 `ss_`、关系事件 `rh_`、承诺事件 `ch_`）由 `SHA-256(domain | turn | game_time | nonce)` 前 16 hex 确定生成；相同状态与相同输入顺序会产生相同 ID，便于回放测试，新一回合不会复用。显式 ID 仍受哈希碰撞 / 文件名保护。保存前自动保护槽 `__safety_*` 与 MemoryHub checkpoint 名称仍有随机后缀，不属于叙事数据。

## 7. 显式回合、存档与版本

- `begin_turn(game_time)` 要求时间不回退且没有另一 pending；`remember / remember_belief / record_episode / observe / retell_observation / retract_observation / retract_episode / correct_episode / set_story_summary / invalidate_story_summary / add_commitment / add_commitment_step / update_commitment_step / update_commitment / set_commitment_status(_with_reason) / settle_commitment / set_relationship_with_context / adjust_relationship_with_context / remove_relationship_with_context / set_public_relationship_with_context / adjust_public_relationship_with_context / remove_public_relationship_with_context / adjust_faction_reputation / ingest_event / forget_memory_for_actor / restore_memory_for_actor / apply_actor_forgetting` 都进入 pending；`trigger_recall` 的使用记录 / 触发回执与反馈也缓冲；`register_faction / register_location / link_locations` 是管理员操作，有 pending 时拒绝。`commit_turn` 先幂等应用 Hub 写入，再把观察、摘要历史、关系 / 承诺历史、更正、使用、触发回执、遗忘、阵营声望、当前关系 / 承诺和时间一并写回 `game/state.json`；任意一步失败保留 pending，可重试至收敛。`discard_turn` 仅允许在 `commit_started=false` 时，一次性丢弃所有缓冲。**`commit_started=true` 后 pending 冻结**：普通记忆 / 观察 / 关系 / 提要 / 反馈和新触发写入均拒绝，只有 `commit_turn` 重试能推进（已有回执的只读幂等重放除外）；此时也不能通过清场、begin_turn、存档或读档绕过恢复。
- 同一回合观察 / 摘要 / 关系证据可引用本回合更早缓冲的 Episode；引用未提交未来项、未知来源、非法步骤、非法摘要等都在写 pending 前拒绝。`observations()` / `story_summaries()` / `commitments()` / `relationships()` 等已提交读接口只返回 current；`recall_for / due_* / trigger_recall` 叠加上文所述的有效 pending 视图。`pending_turn_info()` 给出各类待提交变化数。
- `game/state.json` 的 `GAME_VERSION` 在 v0.7 升为 **4**：新增关系公开立场 / `private_explicit`、阵营 / 声望、地点图、观察转述 `derived_from_observation_id / hop_count / origin_actor_id`、摘要历史 / 更正 / 触发回执 / 遗忘 / 反馈等集合、保存槽 `host_state`；遗忘策略参数不落盘，持久化的是 apply 产生的 suppression。**未发布版本升为 5**：新增私有托管负载来源标记、原子包读档意图的 `requires_host_apply`、持久化 `pending_host_apply` 与维护意图 `pending_maintenance`，防止旧二进制忽略新字段后丢弃托管来源 / 待应用意图 / 整理恢复。`pending_maintenance` 仅在缺失时默认 None，旧 v5 临时文件可直接打开；v1–v4 缺字段默认加载并自动写回当前版本，无迁移脚本；v4 旧二进制会拒绝 v5。重开既校验 current / 每个保存槽，也把 pending 投影成“提交后快照”校验，并校验维护意图绑定当前回合 / 时间、两个策略合法且不与任何其它恢复意图并存；`commit_turn` 在写 Hub 前也做同一投影校验。校验覆盖公开立场时间 / 原因、阵营成员 / 声望、地点连接对称 / 非负 / 无自环、转述父 / 手数 / 根源 / 时间链、已撤回 / 更正事件上不得有 Active 观察或重新观察、自动保护槽 `host_state` 必须为 None、宿主引用 ID / digest、托管来源标记与宿主引用 / 待应用引用的一致性。损坏状态返回 `Corrupt`。
- **资源边界（v0.8）**：每次 `GameMemory` 写回前把完整状态序列化并检查 `MAX_GAME_STATE_BYTES = 32 MiB`，未提交回合的显式变化条目不得超过 `MAX_PENDING_GAME_MUTATIONS = 1024`；新增长超限返回 `InvalidInput` 且不落盘。旧版已经合法超限的状态可以打开，实例获得按原大小 / 条目数只减不增的兼容预算，能 discard / commit 而非被新限额锁死，但不能继续增长。该总预算不是单字段字符配额，也不是底层 `MemoryHub` 的通用输入配额。`record_memory_feedback` 与召回 / trigger 一样在未完成读档恢复窗口拒绝写入。
- `save_game` / `load_game` 将 MemoryHub checkpoint 与完整 `GameSnapshot`（角色、scope、场景、承诺 / 步骤 / 知情人 / 结算、私/公开关系、阵营 / 声望、地点图、观察 / 转述 / 摘要历史、更正、承诺 / 关系历史、使用 / 反馈、事件 / 触发回执、遗忘、回合 / 时间）绑定；读档前 `__safety_*` 仍可整体回滚。**它仍不包含宿主真实游戏状态**。`game/` 不参与底层 Hub 的 `clear_all` / doctor。**工作区所有权已设入口栅栏**：普通 `MemoryHub::open / with_config` 遇到已有 `game/state.json` 会返回 `MemoryError::Config`，不加载、不清理、不升级元数据；只有 `GameMemory` 通过包内构造入口接管。曾经由普通 Hub 直接改写的旧游戏目录不会自动识别 / 修复；手工删掉游戏状态文件再绕过栅栏不在保护承诺内。
- **宿主存档引用（v0.7）**：`save_game_with_host_state(save_id, label, HostStateRef::new(host_state_id, revision).digest(digest))` 在记忆槽上绑定宿主自己的存档 ID / 修订 / 可选宿主校验和。`GameSaveReport.host_state`、`GameLoadReport.host_state`、`list_saves / list_all_saves / get_save` 原样回传。普通 `save_game`（以及自动保护槽）不携带绑定；用普通 save 覆盖同一槽会清除旧绑定。`open / with_config` 自动完成遗留 `pending_load` 时，宿主用 `take_recovery_report() -> Option<GameLoadReport>` 取走恢复报告（含目标槽 `host_state`；新格式意图还含原安全槽 ID / checkpoint，旧格式缺省为 None；取出即清空）；正常 `load_game` 直接返回报告。它只做显式配对 / 核对，不读取 / 复制 / 校验宿主存档，也不提供跨两个文件的原子事务。
- **自包含原子存档包（未发布）**：`save_game_bundle(save_id, label, state_id, revision, payload)` 把宿主真实状态的原始字节作为不透明负载存到 `game/host_payloads/<sha256>.bin`，并把库计算的 SHA-256 写入返回的 `host_state.digest`；槽内另有私有来源标记，旧 `save_game_with_host_state` 即使使用同格式 SHA-256 也不会被误认。负载先原子落盘并 fsync，再创建 MemoryHub checkpoint，最后通过一次 `game/state.json` 替换发布存档槽。可见槽要么仍是旧版本，要么同时引用完整记忆和完整宿主字节；提交前退出只留下未引用文件 / 临时文件，下次 `open` 尽力回收（仍被任一槽引用的内容寻址文件不会被删，同内容多槽共享一份；瞬时占用不会阻止打开）。`load_game_bundle(save_id) -> GameBundleLoadReport { game, host_payload }` 先核验负载存在且 SHA-256 匹配，再恢复记忆，返回记忆 / 安全槽 / 宿主绑定报告及原始字节；缺失或篡改返回 `Corrupt`，不会先恢复记忆或创建安全槽。成功后持久化 `pending_host_apply`，宿主把字节应用到运行时 / 外部存档并调用 `acknowledge_host_applied()` 前，其他游戏状态变更 / 读档都拒绝；普通 `load_game` 拒绝托管包槽。若读档中断或宿主在应用 / 确认前退出，重开后用 `pending_host_apply()` 查看待应用引用、`pending_host_payload()` 重取同一字节；`host_payload(&host_state)` 只接受仍被托管槽引用的内容，已登记但缺失返回 `Corrupt`，未托管 / 已被覆盖的旧引用返回 `None`。**保证范围仅限传进存档包并随工作区保存的负载**：旧的 `save_game_with_host_state` 仍只是外部引用；宿主应用负载到自身文件不是库事务，宿主应使用自己的幂等加载或临时文件原子替换。负载不压缩、不加密、不计入 `MAX_GAME_STATE_BYTES`，大小由可信宿主控制。
- `audit_game_memory()` 是只读审计：world 事实未转角色信念、孤立 Active 观察、`derived_observation_source_inactive`（Active 转述的祖先链任一处已撤回 / 缺失 / 成环）、旧不可见摘要、`summary_evidence_unavailable_to_reader`（读者失 scope / 证据，召回会跳过）、过期 Open 承诺、无证据 Fulfilled / Broken、`settlement_evidence_corrected`、`relationship_evidence_corrected`（关系历史引用之后撤回 / 更正的事件）、幽灵更正替代；不自动更改数据，也不证明内容为真。审计只提示，但 Character 召回 / 摘要证据可见性自身 fail-closed：祖先链不完整的 Active 后代在修复前不会被当作有效知情。

## 8. 推荐游戏循环

```text
register_actor / set_scene
begin_turn(game_time)
  ingest_event(幂等键, Episode) 或 record_episode
  observe(actor, episode, Witnessed/Heard/Read/Inferred, source, confidence)
  set_story_summary(章节/任务, episode_ids, valid_window)
  add_commitment(...steps) / update_commitment_step
  set_relationship_with_context / adjust_relationship_with_context
  trigger_recall(actor, DialogueCue/ActionFailure/CommitmentDue, cue, due_window)
commit_turn

render_prompt(budget) → NPC / 叙事生成
maintain(policy) 显式归档 / 巩固 / 过期承诺
save_game_bundle / load_game_bundle
```

触发召回与使用强度、到期提醒均由宿主在适合的游戏时刻调用；没有后台线程、自动 LLM 摘要、自动事实抽取、自动谎言识别或自动违约判定。边界与后续方向见 [已知限制](LIMITATIONS.md)。

## 9. 结构化事件角色与直接因果（未发布）

- `EpisodeRole::{Actor, Patient, Target, Beneficiary, Witness}` + `EpisodeParticipantRole { participant, role }` 保存“谁在事件中担任什么角色”。用 `EpisodeRequest::role("alice", EpisodeRole::Actor)` 追加，指派者自动并入普通 `participants`；角色、参与者都是宿主显式给的结构化标签，库不从摘要或模型输出猜角色，首尾空白 / 同参与者同角色的重复会规范化。`Episode.participant_roles` / `EpisodeRequest.participant_roles` 缺省为空，旧 Episode 与旧 pending EpisodeRequest JSON 都因 serde 默认 / 空值跳过而可直接打开并保持旧幂等哈希，不需要迁移脚本。因旧二进制会忽略这些新持久字段，未发布 Hub `SCHEMA_VERSION` 从 2 升为 **3**，v1 / v2 自动写回 v3，旧二进制拒绝 v3。
- `Episode.caused_by: Vec<String>` 保存**直接前置事件 ID**，用 `EpisodeRequest::caused_by("ev_fire")` 追加。`GameMemory::record_episode` / `ingest_event` 要求每个前置已提交或在本回合更早缓冲，拒绝空 ID、重复、自引用和未知 / 未来前置；失败发生在写入 pending 前。底层 `EpisodeStore::record` 只校验形状与自引用，不强制引用存在，游戏层才拥有时间线与 pending 的完整性约束。边是宿主声明，不是因果推断或真实性证明，也不做传递闭包。
- `EventIngestRequest.parent_event_ids` 继续兼容：只给旧字段时自动回填 Episode 的 `caused_by`，只在 `EpisodeRequest.caused_by` 提供时同时写进回执 `parent_event_ids`；两边都提供必须一致，含糊时返回 `InvalidInput`。同幂等键校验来源 / 有效父事件 / 序号，并把正文哈希绑定到回填后的有效正文；为兼容 v0.8.1 旧回执，额外接受“只移除内联 causes”或“回填 causes”后哈希相符且有效父列表一致的旧形状。因此同一有效正文可从旧 parent-only / 新 inline-only / 双给形状互相重放，其他正文或原因变化仍拒绝，且不新增 Episode。
- `GameMemory::episode_causality(id) -> Result<EpisodeCausality>` 返回 `cause_episode_ids`（内建直接前置）和 `outcome_episode_ids`（其他已保留事件中直接声明本事件为前置的 ID，按 ID 排序）。查询含当前 pending 视图；结果可能含已归档 / 撤回 / 更正的保留历史，不能把“图里有边”当成真实发生或应继续采信。空 / 未知 ID 分别 `InvalidInput / NotFound`。v0.8.1 旧已提交或旧 pending 事件没有内建 `caused_by` 时，读查询、pending 邻接与 `recall_for` 从仍保存的 `EventReceipt.parent_event_ids` 回退投影，不重写旧事件文件；`episode_causality` 包含 pending 与保留事件，直接调用底层 Hub 的旧事件字段可能仍是空集合。删除 Episode 不清幂等回执，但目标必须先真实存在，且结果只收仍存在的已提交 / 当前 pending 事件，死回执不能复活已删除 ID。
- `EpisodeSearchOptions::participant_roles` / `.role(participant, role)` 可与普通 `participants`、scope、时间等同时过滤，只匹配显式精确角色；`EpisodeHit` 与 `RecallBundle.episodes` 原样携带完整 `participant_roles / caused_by`，任务逻辑可直接判断“谁是 Actor / Patient、谁导致谁”，无需解析摘要文本或 `details`。角色字段不改变 BM25 打分，也不是访问控制。

## 10. 嵌套信念与离散不确定度（未发布）

- `RememberRequest::perspective(["alice", "bob"])`（低层 Hub 或 `GameMemory::remember`）写入外 → 内的视角链：卡片属于最外层 Alice 的信念，内容是“Alice 认为 Bob 相信正文”。`KnowledgeDoc.holder` 恒等于最外层；单层 `.perspective(["alice"])` 规范成旧式 `holder=alice` 且 `perspective=[]`，保持旧自动 ID。链最多 `MAX_BELIEF_NESTING = 8`，任一层空 / 最外层不等于 holder / 超深返回 `InvalidInput`，在写入 pending 前拒绝。内层只是显式归属标签：不要求注册、不赋予读取权，也不自动验证 Bob 是否真的相信。
- 最外层持有者是唯一可见性归属：默认 Character 仍只取该角色 `holder` 的知识并保留其中多层嵌套，World 仍只取事实与该角色最外层持有的知识。Bob 不会仅因出现在 `["alice", "bob"]` 就召回 Alice 对他的归因；宿主若要为 Bob 建模“我猜 Alice 觉得…”，应另写一条以 Bob 为最外层的独立卡片。`KnowledgeView::new().holder("alice").perspective(["alice","bob"])` 精确过滤该链；`RecallOptions::belief_perspective(["alice","bob"])` 只在原 scope / holder 限制内收窄。`SearchHit` 原样带 `perspective / uncertainty`。`KnowledgeView` / 召回过滤是候选筛选，不是 ACL。
- `BeliefUncertainty::{Speculative, Uncertain, Probable, Confident}` 是宿主声明的有序语气，只说明最外层持有者对整张卡（包括嵌套归属）的态度；它是标签，不是校准概率、置信区间或真值评分，也不自动随嵌套层数相乘 / 相加。已有数值 `confidence: Option<f64>` 仍是独立的可选排序权重，新离散字段不改变 BM25 / trust 权重；二者互不推导，允许同时存在或都不设。
- `KnowledgeUpdate::perspective([..])` 可完整改链（最外层成为 holder），`KnowledgeUpdate::holder(..)` 改变 holder 时旧嵌套链收敛为新的单层，避免矛盾；`clear_holder` 清链变事实。`uncertainty(..)` / `clear_uncertainty()` 独立更新，不碰 confidence。`(category, scope, 完整 perspective / 等价 holder, 有效期)` 决定同槽重复 / 相似冲突；嵌套链参与自动 ID，不能与同文的外层直接信念互相去重。旧 `KnowledgeDoc` / `RememberRequest` JSON 两个新字段缺省为空，`SearchHit` 同样；`SCHEMA_VERSION = 3` 防旧 0.8.1 重写丢掉它们。
- 加载校验拒绝把未规范化 / 不一致的归属当成正常卡片：非空 `perspective` 必须是最多 8 层的多层链、每层非空且已 trim、最外层等于 `holder`；单层应规范回 `perspective=[]`。手工篡改 `holder:"bob", perspective:["alice","bob"]` 的文件会被隔离为受保护路径（`get_knowledge` 不可见、不能覆盖），而不是被 Bob 的视图当作自己的信念读出。损坏文件保护仍不阻止其它正常知识打开。

## 11. 引擎无关句柄与 JSON 命令（未发布）

- 引擎句柄在独立包 `agfm-engine-bridge`（lib `agfm_engine_bridge`），调用方从该 crate 导入 `EngineMemory / EngineCommand / EngineReply / EngineEnvelope / EngineError / ENGINE_PROTOCOL_VERSION`；核心 `ai-game-for-memory` 不再拥有或导出引擎协议。`EngineMemory::open(path)` 独占一个 workspace；`execute(EngineCommand)` 是类型化安全 Rust 调用，`execute_json(&str) -> String` 是可交给任何语言桥接层的 JSON 协议。命令用内部标签 `op`（snake_case）：`register_actor / begin_turn / remember / record_episode / ingest_event / recall / commit_turn / discard_turn / episode_causality / save / load / pending_host_payload / acknowledge_host_applied / status`。跨语言请求必须显式带 `protocol_version: 1`（`ENGINE_PROTOCOL_VERSION`）；`EngineMemory::encode_command` 为类型化命令补上该字段。缺失为 `invalid_command`，其他数值版本为 `unsupported_protocol_version`，在业务命令反序列化前拒绝。返回信封固定有 `protocol_version: 1`、`ok`，成功带 `result { kind, ... }`，失败带 `error { code, message }`；坏 JSON / 未知 op / 缺参数为 `invalid_command`，`MemoryError` 映射到 io / json / config / invalid_input / locked / not_found / corrupt / unsupported_format，程序分支应按 `code` 而非消息文本。`EngineMemory::parse_envelope` 同时核验协议版本与信封，只向成功调用返回 `result`；失败信封转 `EngineError`，缺版本 / 伪造 `{ok:true}` / 缺 result 为 `invalid_response`，未来版本为 `unsupported_protocol_version`。
- 这是 `GameMemory` 上的一层安全句柄，不是第二套存储或完整 API 镜像。`EngineMemory::game()` 提供只读访问，复杂操作仍可使用原生 Rust API。协议 `recall` 的请求是 `EngineRecallRequest { query, mode?, max_knowledge?, max_episodes?, include_closed?, belief_perspective? }`；未传 mode 默认 Character，不扩宽 scope / holder 可见性。
- `save { save_id, label?, state_id, revision, host_payload: [bytes] }` 直接调用 `save_game_bundle`；`load` 返回 `game` 报告、原始 `host_payload` 和 `pending_host_apply`。只要宿主未确认，会改状态的命令按同一持久栅栏失败；进程 / EngineMemory 重开后可通过 `pending_host_payload` 重取同一已核验字节。协议确认必须为 `acknowledge_host_applied { expected: { state_id, revision, digest } }`：无待应用时可幂等重放；当前待应用引用与 expected 不同则 `invalid_input`，所以迟到的旧代确认不能解除新一次读档的栅栏。JSON 的字节是 0..255 的数字数组，不是 base64；大宿主状态由桥接层自行编码 / 分帧。库不提供 C ABI、线程安全内部锁、异步调度、后台泵或引擎特定类型，宿主负责调用线程与互斥。
- 可运行示例 / 回归见 `bridge/tests/adapter.rs` 与 `examples/retention_benchmark.rs`。后者固定 seed 与工作量测长期保留样本，不承诺通用吞吐或 SLA。
- **状态所有权**：`GameSnapshot` 与 `PendingTurn` 的观察 / 摘要 / 历史 / 回执 / 遗忘 / 阵营地点字段现在由 `game/continuity.rs` 的 `GameContinuityState / PendingContinuity` 拥有，`GameSnapshot` / `PendingTurn` 通过组合与 Deref 保留旧访问语法；提交时由 `GameContinuityState::apply_pending` 合并。`serde(flatten)` 确保 `GAME_VERSION = 5` 的 JSON 仍是原扁平形状，旧档无需迁移也不因纯重构升版。核心回合与附加账本的 Rust 所有权已分开，但二者仍共享一个 `state.json`、一个锁与一套跨 Hub 的可重放恢复，**不是**独立事务域；新增认知能力应优先落在 continuity 内，不应继续扩张核心回合字段。`GameStateStore`（`game/store.rs`）是 `state.json` 当前状态、路径、序列化 / 预算与恢复报告的所有者；`GameMemory` 保留 Hub 隔离门并委托落盘。承诺 / 关系 / 派系 / 地点 / 历史 API 在 `game/social.rs`，只经同一个 `GameMemory::write_state`，没有第二条写通道或新磁盘状态。保存 / 读档 / 中断恢复由 `game/archive.rs` 的 `GameArchive` 借入编排；它不拥有锁、状态或析构提交，只独占恢复顺序与恢复意图转换。快照 / pending 投影 / 状态 / 态度 / 宿主引用的规则集中在 `game/validation.rs` 的纯校验函数，所有写入口与存储共用，不在各模块复制。
