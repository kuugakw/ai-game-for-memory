# AI Game for Memory v0.7.0

发布日期：**2026-12-23**。本版在 Windows MSVC 与 WSL（Rust 1.85.1）上完成审查与完整门禁后发布；crates.io 与 GitHub Release 为 v0.7.0。

## 观察转述 / 谣言来源链

- `Observation` 新增 `derived_from_observation_id / hop_count / origin_actor_id`：直接观察为手数 0、根源是自己；v0.5 旧数据缺省 None / 0。
- 新增 `RetellObservationRequest::new(source_observation_id, listener_actor_id)` 与 `retell_observation`：
  - 来源必须是 Active 观察；说话者由来源观察的 actor 推出，不能转述给已经 Active 持有同事件的角色；
  - 默认渠道 Heard，置信度默认 `source.confidence × 0.8`，`hop_count + 1`，根源沿来源链继承；
  - 记录 `derived_from_observation_id`，可设置显式 observation ID / confidence / source_note；
  - 受同一 `(actor, episode)` 唯一 Active 观察约束，并在当前 pending 回合缓冲 / discard 回滚；
  - 来源、任一祖先撤回 / 缺失或事件被更正后不能再继续转述；已撤回 / 更正事件也不能重新 `observe`；已有转述链仍可审计。
- 新增 `observation_chain(id)`：从最初观察到当前观察返回完整链，带环检测。
- Character 召回 / prompt 对转述观察显示“转述第 N 手，根源 X”，分数解释也标注手数。
- 重开校验：转述父事件 / actor / 手数连续、根源存在、获知时间、事件已更正后的旧链；直接观察不能带手数；v0.5 旧观察保持兼容。
- 审查补强：直接观察的 `origin_actor_id` 必须是观察者本人或旧数据 None；已撤回 / 更正事件上的 Active 观察在重开时即拒绝；转述链重开往返与篡改拒绝有回归。
- 撤回传播：`retract_observation(root)` 同时撤回所有仍 Active 的传递转述后代，原因记“来源观察 `root` 已撤回”；即使根或中间已撤回，幂等重试仍沿链修复旧数据的 Active 残留，并保持根原先记录的撤回原因，不用重试传入的新原因改写历史或造成后代说明不一致。已有转述链继续可追溯，但默认召回不再使用。

## 摘要生命周期历史

- `invalidate_story_summary` 的失效现在追加 `StorySummaryRevision` 快照（相同 revision、状态 Invalidated、原因、回合 / 时间）。
- Episode 撤回 / 更正导致的摘要自动失效同样写入历史。
- v0.4 / v0.5 旧摘要若没有历史，在首次失效前先补录其 Active 正文，再记录失效版本。
- `story_summary_history` 现在能回看“过去相信的正文”以及“何时因何失效”；同一 revision 允许 Active → Invalidated 的相同修订号快照。
- 审查补强：升级前**已经失效**的旧摘要若缺少最终失效快照，读取历史时补出当前 Invalidated 版本（v0.5 的 Active 快照 + 失效版本可完整回看；更旧且完全无历史的记录至少保留正文 / 证据 / 失效原因，无法还原旧状态元数据）。

## 审计与自动遗忘闭环

- `audit_game_memory` 新增 `derived_observation_source_inactive`：遍历整条祖先链，提示 Active 转述的任一处来源已撤回 / 缺失 / 成环（旧数据遗留，可用幂等 retract 修复）；新增 `summary_evidence_unavailable_to_reader`：提示 visible_to 中某读者已失去摘要 scope 或全部证据访问、Character 召回会跳过整条摘要；新增 `relationship_evidence_corrected`：提示关系历史事件引用了之后被撤回 / 更正的 Episode。
- `ActorForgettingPolicy` 新增 `.unrecalled_min_age_turns(turns)` 可选冷启动阈值：仅当策略 sources 含 Episode 时，额外选择从未触发 Episode 召回、仍 Active 且创建回合达到阈值的观察。
- 新增 `ActorForgettingCandidate` 与 `preview_actor_forgetting_candidates`：返回 `last_recalled_turn / age_turns / strength`，冷启动的 `last_recalled_turn=None / strength=None`。旧 `preview_actor_forgetting -> Vec<MemoryUsage>` 保持兼容，只返回有使用记录的候选，不混入冷启动。
- `apply_actor_forgetting` 统一应用两类候选（只启用冷启动后）；仍写同一 `ActorMemorySuppression`，pending 生效、commit 持久、discard 回滚、restore 可恢复。默认不启用冷启动，行为与 v0.6 相同。
- [游戏接入文档](GAME_MEMORY.md)、[已知限制](LIMITATIONS.md)、[设计说明](DESIGN.md) 已同步 v0.6 / v0.7 的新字段、语义与边界，不再写“没有双态度 / 阵营 / 自动策略”。

## 宿主真实存档引用

- 新增 `HostStateRef { state_id, revision, digest? }`：`HostStateRef::new(id, revision)`，可 `.digest(value)`。state_id 与可选 digest 必须是 1..=256 字节、无首尾空白的字符串；digest 是宿主自定义校验和，本库不解释算法。
- 新增 `save_game_with_host_state(save_id, label, host_state)`；`GameSaveReport / GameLoadReport / SaveSlotInfo` 新增缺省兼容的 `host_state: Option<HostStateRef>`，保存与读档时原样回传。普通 `save_game` 与自动保护槽 `__safety_*` 不绑定宿主状态；用普通 save 覆盖同一记忆槽会清除旧绑定。
- 旧 v0.6 槽缺 `host_state` 按 None 加载；持久化非法 ID / digest 在重开校验时拒绝为 `Corrupt`。`save_game_with_host_state` 在有 pending 回合时仍按原规则拒绝。
- 因新增持久字段，`GAME_VERSION` 从 3 升为 **4**：v1 / v2 / v3 旧状态自动加载缺省并写回 v4；v0.6 等只支持 v3 的旧二进制会拒绝 v4，不会静默重写丢掉宿主绑定。`__safety_` 前缀由内部保存统一守卫，新 API 不能占用或覆盖自动保护槽。
- 中断读档自动续完时，`GameMemory::take_recovery_report() -> Option<GameLoadReport>` 返回自动恢复报告，含目标槽 `host_state`；新格式恢复意图还记录原读档的安全槽 ID / checkpoint（旧格式未记录该字段时为 None，不猜测补全），取出即清空。正常 `load_game` 仍直接返回自己的报告。自动保护槽的持久化 `host_state` 必须为 None，篡改即 `Corrupt`。
- 这只是跨存储的**显式绑定 / 核对**：不读取、复制或校验宿主文件，digest 不证明真实性，不提供记忆槽与宿主存档的原子提交或失败自动回滚。宿主仍需自己保存 / 恢复真实游戏状态，并在调用 `load_game` 前用返回引用核对。

## 发布前审查修正

- `observe` 拒绝已撤回 / 更正 Episode，不能借重新观察把 Active 观察挂回旧事件；`commit_turn` 在写 Hub / 置 `commit_started` 前按重开规则校验提交后投影，不能成功提交出库自己拒绝加载的 `game/state.json`。
- 关系 set / adjust / remove 的 Episode 证据必须未撤回 / 更正；历史中已失效证据由 `relationship_evidence_corrected` 审计，不自动改写旧历史。
- `correct_episode(reason)` 后再用同原因做纯 `retract_episode` 是冲突（结果不同），不再误当幂等成功；同结果重放语义不变。
- `retell_observation` 校验整条祖先链均 Active，审计不再只看直接父节点；旧残留断链节点不能继续向新听者传播。

## 验证

- `tests/game_social_v07.rs` 11 个公共 API 回归：三手转述 / 置信度衰减 / chain / prompt / 撤回后禁止继续转述与重开；显式失效与 Episode 更正级联的摘要历史；旧摘要失效前补录；升级前已失效摘要读取补最终快照；伪造根源与已更正事件 Active 观察被校验拒绝；转述撤回级联与旧残留修复；摘要读者失证据审计；冷启动遗忘 opt-in / 预览 / apply / discard / commit；发布前审查的重新观察 / 关系失效证据 / 更正撤回冲突 / 祖先链转述回归。
- `tests/game_host_binding_v07.rs` 3 个公共 API 回归：宿主引用保存 / 重开 / 读档 / 自动保护 / 普通 save 清旧绑定 / 旧槽兼容；非法输入与篡改持久化引用被拒绝；自动保护槽带合法形状 `host_state` 仍被拒绝。模块内回归覆盖中断读档 `take_recovery_report` 回传原绑定 / 新格式安全槽、旧 `pending_load` JSON 缺省兼容，以及提交前投影拒绝不一致 pending。
- Windows MSVC + WSL：fmt、clippy、**233 项测试**、10 示例、rustdoc、package / publish dry-run 全部通过。

## 仍不做 / 边界

- 转述仅由宿主显式调用，不自动推断谁会说、是否撒谎或听众是否相信；confidence 是宿主 / 固定衰减权重，不是校准概率。
- 转述置信度默认乘 0.8 是固定规则；可显式覆盖，但不按来源可信度 / 关系自动计算。
- 未新增自动谣言传播、来源信誉学习、会话摘要自动生成；摘要失效历史只记录显式失效 / Episode 级联，不自动因普通观察撤回令摘要失效。
- 冷启动自动遗忘只覆盖从未触发 Episode 召回的 Active 观察；从未使用的知识 / 承诺 / 摘要 / 关系不在冷启动范围，仍没有后台自动调度。
