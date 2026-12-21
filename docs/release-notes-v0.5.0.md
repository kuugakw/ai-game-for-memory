# AI Game for Memory v0.5.0

发布日期：2026-12-21 · 角色认知与游戏后果层

本版从游戏设计层补上 v0.4 的闭环：**角色默认只知道自己相信 / 观察到的内容；事件可撤回更正；摘要可回看历史且不能泄漏私有证据；触发可幂等并接受实际使用反馈；承诺能用证据结算；记忆可按角色遗忘；作者有只读审计。** `MemoryHub::SCHEMA_VERSION` 仍为 2；游戏状态 `GAME_VERSION` 升到 3，v1 / v2 自动读取并写回，不需迁移脚本。

## 1. 默认改为 Character 认知视图（行为变更）

v0.4 的 `RecallOptions::new` / 默认值与 `trigger_recall` 都按 scope 世界视图工作：`holder=None` 的知识全角色可见，world scope Episode 也自动可见。即使调用 `observed_only`，也只过滤 Episode。

v0.5 新增 `RecallMode::{Character, World}` 并默认 `Character`：

| 来源 | Character（默认） | World（v0.4 兼容） |
|---|---|---|
| Knowledge | 只取 `holder=actor` 且 scope 可访问的角色信念 | 客观事实 + 该角色信念 |
| Episode | 只取该角色 Active 观察（自动 observed-only） | scope OR Active 观察（可另设 observed_only） |
| Commitment | owner / counterparty / `request.known_to(actors)` | scope 可访问 |
| Summary | `summary.visible_to` 明确包含该角色 | scope 可访问 |
| Relationship | 仍只取 from=该角色 | 同左 |

`recall_for`、`due_commitments`、`due_commitment_steps` 与 `trigger_recall` 统一使用这个模式；`trigger_recall` 的 reminders 也不会再返回角色无权知道的 world 承诺。要复现 v0.4 行为，调用 `RecallOptions::world(query)` 或 `.mode(RecallMode::World)`。现有 v0.4 代码若使用 `.new` 且依赖世界知识 / scope Episode，升级后会看不到它们——这是本次有意的安全默认，须显式调整。

### 事实级角色信念

新增 `remember_belief(actor_id, RememberRequest)`：强制 `holder=actor`、`scope=actor:<actor>`、`verified=false`。一个 Knowledge 卡就是一条可独立真假的命题，宿主可以写：

- Alice 相信“钥匙在钟楼”，confidence 0.8；
- Alice 不知道 Carol 背叛；
- Bob 相信错误版本“钥匙在地窖”。

这样不再被迫把整段复合 Episode 共享同一个来源 / 置信度。`Knowledge.evidence` 可继续关联 Episode；`remember_private` 仍只是 scope 私有，`holder=None` 的私有事实在 Character 模式不算角色信念。

## 2. 事件可撤回 / 更正，并级联认知

新增：

```rust
game.retract_episode("evt_old", "现场记录错误")?;
let c = game.correct_episode(
    "evt_old",
    EpisodeRequest::new(now, "更正后的单一事件").episode_id("evt_new"),
    "方向写反了",
)?;
game.observe(ObservationRequest::new("alice", "evt_new", ObservationChannel::Witnessed))?;
```

- Episode 本体仍保留用于审计；旧事件永远不再进入召回（即使 include_closed / World 模式）。
- 更正可同时写一条替代 Episode；替代事件视为当前回合新记录，宿主必须重新 `observe`，系统不假设谁见过更正版本。
- 旧事件上的 Active 观察自动标 Retracted（保留 id / 来源 / 原因），引用旧事件的 Active 摘要自动 Invalidated，原因写“证据 Episode 已撤回 / 更正”。
- 新 API：`episode_corrections()` / `get_episode_correction(id)`。同原因重复 `retract_episode` 幂等；已有不同结果再次改会拒绝。`correct_episode` 不承诺重复调用幂等（会生成 / 插入替代事件）。

## 3. 摘要读者、私有证据与修订历史

`StorySummaryRequest` / `StorySummary` 新增 `visible_to: Vec<String>`，builder `.visible_to(["alice", ...])`：

- 空值按 scope 自动推导为当前所有可访问该 scope 的角色，并固化进摘要；以后新注册角色不会自动成为读者，需修订摘要。
- 每个读者都必须能通过 scope **或** 对该证据的 Active 观察看到每条 Episode；否则 `set_story_summary` 直接 `InvalidInput`。因此 world 摘要不再能引用只有 Bob 知道的私有事件。
- Character 只召回 `visible_to` 含自己的摘要；v0.4 留下的 `visible_to=[]` 旧摘要不会自动泄漏，须修订补读者（审计会提示）。
- scope 仍是摘要的上层边界：角色被 `revoke_scope` 后即使仍在 `visible_to` 也不再召回（不会把合法撤销写成 Corrupt，重新授权可恢复）。Character 每次召回还重新校验“scope 或当前 Active 观察”证据访问；`retract_observation` 后靠它读取私有证据的读者不再得到摘要。
- 新增 `StorySummaryRevision` / `story_summary_history(id)`：每次新建 / 修订保存一份不可变完整快照（含旧正文、证据、读者、revision、记录回合 / 时间）。v0.4 摘要第一次再修订时先补录旧版；失效只改变当前状态，不删除过去快照。

摘要失效级联仍保留 `superseded_by`；不能用同 ID 复活旧摘要，需新建。

## 4. 触发幂等与实际使用反馈

`TriggerRecallRequest` 新增 `trigger_id`（`.id("npc-alice-dialogue-42")`）与 `TriggerReceipt`：

- 同一 id + 同一规范化请求（actor / trigger / cue / due_window / options）重放返回 `replayed=true`、`usage_recorded=0`，不增加 recall_count；pending / committed 均可重放。
- 同 id 改角色或任一请求字段返回 `InvalidInput`；不指定 id 保持 v0.4 行为。
- `TriggerRecallRequest` 的签名在规范化 cue 之后、解析 SceneEnter 当前场景之前绑定，因此场景改变后重试同一 SceneEnter 请求不会被误判。`TriggeredRecall` 新增 `trigger_id / replayed`。
- 幂等重放不再解析已过期的显式 `scene_id`（例如先带 room1 触发，切到 room2 后原样重放）：返回当前有效视图、`replayed=true` 且不再增加 usage；不承诺与首次结果逐字段相同。

新增 `MemoryFeedback::{Used, Ignored}` 与 `record_memory_feedback(actor, source, memory_id, feedback)`，必须先有 trigger 使用记录。`MemoryUsage` 新增 `used_count / ignored_count`：

`strength = ln(1 + recall_count + 2*used_count) × 0.5^(age/8) × clamp(1 + 0.15*used_count - 0.10*ignored_count, 0.25, 4)`

“返回了”不再等于“用到了”：Used 的权重高于仅返回，Ignored 会降权；`recall_for` 仍只读，反馈随 pending / commit / discard 管理。

## 5. 承诺证据化结算与知情人

新增 `settle_commitment(commitment_id, status, reason, evidence_episode_ids)`：

- status 必须为 Fulfilled / Broken / Cancelled / Expired；Fulfilled / Broken 至少一条 Episode 证据，Cancelled / Expired 可空。
- 证据必须是已提交或本回合更早缓冲、未撤回 / 更正的事件，去重校验。
- reason 与 `CommitmentEvent.evidence_episode_ids` 一起写历史；`Commitment.last_resolution_reason` 保留最近结算原因。已关闭承诺不能再次结算成不同结果。
- 旧 `set_commitment_status_with_reason` 为兼容仍可用，但没有证据的 Fulfilled / Broken 会被 `audit_game_memory` 提示。
- 证据之后被 `retract_episode / correct_episode` 不会静默保持“有证据”的假象：`audit_game_memory` 返回 `settlement_evidence_corrected`，要求作者复核结果（系统不擅自改历史）。

`CommitmentRequest::known_to(actors)` / `Commitment.known_to`：Character 模式只有 owner、counterparty 或明确知情人能召回；world scope 本身不再使承诺对全角色可见。关系态度的证据历史（`RelationshipContext.episode`）继续沿用 v0.4；本版未加公开 / 私下双态度。

## 6. 角色级遗忘与只读审计

- `forget_memory_for_actor(actor, source, memory_id, reason)`：只对该角色隐藏 / 停止使用强度，不删除共享 Knowledge / Episode / Summary 或其他角色的信念。`restore_memory_for_actor` 可恢复，`actor_suppressions(actor)` 可查；记录能持久 / 随存档回滚。
- v0.5 是**显式遗忘 + 使用强度反馈**，不是自动后台遗忘：宿主仍决定阈值与何时遗忘；还没有按角色重要性自动归档。
- `audit_game_memory() -> GameAuditReport`：只读提示 world 事实未转角色信念、Active 观察指向撤回事件、v0.4 不可见摘要、过期 Open 承诺、Fulfilled / Broken 无证据、更正替代事件缺失。审计不等于内容真实或认证。
- 审计承认本回合尚未提交的 Episode（不再把“先 record_episode 再 observe”的正常 pending 误报为孤立观察）。

## 7. 持久化与兼容

- `GAME_VERSION` 从 2 升到 **3**；v1 / v2 打开时为缺失的新集合填默认值并写回 v3。`MemoryHub::SCHEMA_VERSION` 不变，无需迁移脚本。
- `GameSnapshot` 与 `PendingTurn` 新增摘要历史、Episode 更正、触发回执、角色遗忘记录与对应删除集合 / 计数；commit / discard / save_game / load_game 一起恢复。
- 重开校验新增摘要读者与 scope、历史版本范围、更正记录时间、触发请求哈希、遗忘 key / 原因 / 时间、承诺知情人 / 证据；pending 仍先投影提交后校验。
- 旧 v0.4 测试的 scope 世界视图显式使用 `RecallOptions::world` / `TriggerRecallRequest.options(...)`；v0.4 的 205 项 + 新增 9 项 = **214 项测试**（45 单元 + 168 集成 + 1 文档）。

## 8. 本版仍不做

- 不自动从文本抽取事实 / 生成摘要 / 判断真假，不维护嵌套信念或知识传播网络；宿主 / GM 仍需明确 `remember_belief`、observe、settle。
- 不提供关系公开 / 私下双态度或阵营 / 声望图；关系仍为 from→to 的数值态度 + 历史证据。
- 不自动后台遗忘；没有按角色独立阈值批量归档。
- 游戏层存档仍只绑定 MemoryHub + GameSnapshot，不包含宿主真实游戏状态；需宿主保证和外部存档的原子性。
- `game/state.json` 仍是无签名明文；校验增强不是篡改 / 身份认证。

详见 [游戏接入层](GAME_MEMORY.md)、[参数](PARAMETERS.md)、[已知限制](LIMITATIONS.md)。上一版见 [v0.4.1](release-notes-v0.4.1.md)。
