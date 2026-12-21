# AI Game for Memory v0.4.1

发布日期：2026-12-21 · 游戏认知层语义审计修复

本版是 v0.4.0 的补丁：不新增游戏功能、不改 `MemoryHub::SCHEMA_VERSION`（2）或 `game/state.json` 的 `GAME_VERSION`（2），旧数据无需迁移。修的是新增认知层在“重放、pending 视图、观察唯一性、校验时机”上的真实语义缺口。

## 1. 幂等键现在绑定完整请求

v0.4.0 的 `ingest_event` 重放只比较 `EpisodeRequest` 的 SHA-256；同 key 改 `source_event_id`、父事件或 `sequence` 会返回旧回执，甚至跳过父事件 / 自身因果校验。这与方法契约相反。

现在重放同时比较：

- Episode 正文哈希；
- 规范化（去首尾空白）后的 `source_event_id`；
- 规范化父事件列表；
- `sequence`。

任一项不同返回 `InvalidInput("…另一条 Episode 正文或不同的来源 / 父事件 / 序号…")`；只有空白规范化后相同的元数据仍视为同一请求。pending 与 committed 回执都按此检查。父事件存在性只在新请求路径校验，不会绕过元数据冲突检查。

回归：`tests/game_cognition_audit.rs::idempotency_replay_rejects_changed_source_parent_or_sequence_for_the_same_key`。

## 2. pending 回合使用有效时间与叠加视图

v0.4.0 的 `recall_for` 总是读取已提交 `current.game_time / current.turn`，而 `trigger_recall` 已把使用记录写成 pending 时间，导致提交前：

- 已使用记忆的年龄少算一回合；
- `valid_from` 等于 pending 回合时间的摘要看不到；
- 到期承诺提醒仍是旧时间；
- pending 新承诺 / 新关系不可召回，但 pending 使用 / 观察 / 摘要却已生效，视图不一致。

现在 `recall_for`、`trigger_recall`、`due_commitments`、`due_commitment_steps` 统一取有效回合：有 pending 用 `pending.turn_id / pending.game_time`，否则用 current；有效承诺 / 关系视图叠加 pending 变更，观察 / 摘要 / 使用记录 / 事件回执沿用有效叠加。尚未写 Hub 的 pending 知识 / Episode 仍只在 commit 后可见；已提交 getter（`commitments()` / `relationships()` / `observations()` 等）仍只返回 current；`discard_turn` 仍整体回滚。

回归：`pending_recall_uses_effective_turn_time_commitments_relationships_and_usage_age`，验证预存使用强度在 pending 回合按年龄 1 得 `0.636`（而非旧值 `0.693`）、未来时窗摘要与 pending 承诺 / 关系可见、触发承诺 / 步骤提醒按 pending 时间，且提交前后使用解释一致。

## 3. 同角色 / 同事件只允许一条 Active 观察

v0.4.0 只防 observation ID 重复，会接受同一 actor 对同一 episode 的多条 Active 观察；召回用 `BTreeMap` 中按 ID 排序的 `.find()` 取第一条，改 ID 就能改权重，`RecallBundle.observations` 也只能放一条。

现在 `observe` 拒绝同一 `(actor_id, episode_id)` 的第二条 Active 记录：多个来源合并进 `source_note`，或者先 `retract_observation` 再新建。撤回旧项保留审计记录，新 Active 项可正常被选中。v0.4.0 已写入的重复 Active 记录不再拒绝打开，召回时按固定优先级取最佳一条：渠道（亲历 > 读到 > 听说 > 推断）→ 置信度 → 获知时间 → observation ID。

同时修复 `observed_only` 的自建词面检索遗漏 `participants`：现在与 Hub Episode 索引一致，查询仅命中参与者也能召回被观察的事件。

回归：`observed_only_matches_participants_and_active_observations_are_unique`。

## 4. pending 损坏记录在 open 时就被挡住

v0.4.0 的 `validate_state` 只校验 pending 的回合 / 时间；`commit_turn` 直接把 pending 的观察 / 摘要 / 历史 / 使用 / 回执合并进 current。把 pending 观察置信度改成 `7.0` 后，open 成功、commit 成功，下一次 open 才 `Corrupt`。

现在 open 会把 pending 投影成“提交后快照”（合并 upsert、应用关系删除、采用 pending 回合 / 时间），用同一套 `validate_snapshot` 校验后再接受状态；损坏 pending 在 open 即返回 `Corrupt`，不再能被 commit 洗成已提交。

回归：`corrupt_pending_cognition_payload_is_rejected_before_it_can_commit`。

## 5. 已提交不变量与修订号溢出

- Active 摘要必须没有 `superseded_by / invalidation_reason`；Invalidated 摘要的替代必须存在于同一快照、不能指向自己；检查摘要 created / updated 回合与游戏时间；支持后续替代链（替代项以后也可被另一条替代）。
- 校验观察回合 / 撤回状态、关系与承诺事件的回合 / 游戏时间界限、使用记录 key / 次数 / 最后回合与时间、事件回执回合 / 游戏时间 / 重复 Episode 或父 / 自指，以及当前关系 key。
- `set_story_summary` 的 `revision + 1` 改用 `checked_add`：已有 `revision = u32::MAX` 时再次修订返回 `InvalidInput`，不再 debug panic / release 回绕。

回归：`committed_summary_replacement_must_exist_and_revision_overflow_is_an_error`。

## 边界

`game/state.json` 仍是无签名明文。本版校验增强的是结构 / 语义 / pending 投影，不会把任意被同时改写正文、哈希与引用的文件证明为“原版”；回执哈希用于幂等绑定，不是来源真实性证明。跨 `MemoryHub` / `game` 文件的加密一致性、自动观察感知、后台调度、增量存档 / 历史压缩仍不在本补丁范围。

完整使用更新见 [游戏接入层](GAME_MEMORY.md)；上一版见 [v0.4.0](release-notes-v0.4.0.md)。
