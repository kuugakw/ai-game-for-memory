# 游戏接入层 GameMemory

> [主页](../README.md) · [文档索引](README.md) · [使用指南](USAGE.md)

`GameMemory` 是面向游戏循环的高层入口：在底层 `MemoryHub` 之上管理角色可见性、召回、回合和游戏存档。下面只列游戏层专有约定；完整可运行切片见 [`examples/game_memory.rs`](../examples/game_memory.rs)，背景与取舍见 [`release-notes-v0.3.0.md`](release-notes-v0.3.0.md)。

`MemoryHub` 仍是底层引擎；`GameMemory` 私有持有它，专门承载游戏循环：

- **角色 / 可见性**：注册角色 ID 必须是规范形式（小写 / NFKC / 单空格），自动有公共 `world` 与私有 `actor:<id>` scope；`grant_scope` 可共享 `group:party` 等作用域，但保留的 `actor:*` 私有 scope 不能授予。`remember_private` 写私有知识；`recall_for(actor, …)` 只取角色可访问 scope 中 `holder=None` 的已确认 / 未确认陈述 + 该角色自己的信念，不混入其他角色信念。`actor_id` 由调用方传入，库不做身份认证。
- **场景 / 意图召回**：当前场景地点给同地 Episode 加权、参与者亲历 / 在场关联加权；`RecallIntent::{Dialogue, Planning, Reflection}` 改变知识 / 经历 / 承诺 / 关系编排。`RecallBundle` 带逐条 `RecallExplanation`（scope、holder、得分、亲历 / 同地点、到期等）。
- **模型上下文**：`RecallBundle::render_prompt(max_estimated_tokens)` 输出有预算的提示块，明确“有限所知不是全知”。`verified=false` 的 holder=None 内容标为“未确认陈述（不等于客观事实）”，已由可信宿主确认的才标“已确认的客观事实”；角色信念始终标“持有者信念（可能不可靠）”。Episode 区分“亲历”与“可访问事件记录”。被预算省略的候选列入 `omitted_ids`；仍是启发式 token 估算。
- **显式回合**：`begin_turn(time)` → `remember / record_episode / add_commitment / set_commitment_status / update_commitment / set_relationship / adjust_relationship / remove_relationship` → `commit_turn`。Episode `game_time` 不能晚于当前回合。回合缓冲会落盘，重启后仍可继续；`discard_turn` 在未开始提交时丢弃。提交前做顺序投影预检（含同回合多条 confirm 的同槽冲突、哈希碰撞、向量维度）；开始提交后先幂等应用 Hub 写入，再原子写关系 / 承诺 / 时间，中途崩溃可重试收敛，开始提交后不能直接丢弃。角色 / scope / 场景是宿主管理操作，有 pending 回合时拒绝修改。
- **纠错与信任边界**：`host_confirm_knowledge(doc_id)` 是**可信宿主 / 人类 / GM**入口，会写 `provenance=user`；不能暴露给 NPC 或模型工具。角色相信自己的信念只靠 `holder`，不需要也不得通过此入口“自我确认真实”。宿主确认只表示卡片经审查，角色信念仍按可能不可靠渲染。当前 `GameMemory` 未暴露知识删除 / 元数据更新；底层 `MemoryHub` 可用，但直接混用会绕过本层，删除纠错仍属后续。
- **游戏存档**：`save_game(save_id, label)` 将全部 MemoryHub checkpoint 与角色、作用域、场景、关系、承诺、回合快照绑定；`load_game(save_id)` 一起回滚，并带中断恢复意图。读档前自动保存 `__safety_*` 槽，`safety_save_id` 可通过 `load_game` 整体恢复；`list_saves` 不列自动槽，`list_all_saves` 才列。同步读档失败且 Hub 已回滚时清除恢复意图，不锁死工作区。读档不会留下未保存时间线里的 NPC 记忆、承诺或关系。存档与恢复意图是 `game/state.json`，schema 仍 2；通过 `GameMemory` 使用即可，不要与直接 `MemoryHub` 写入混用。
- **承诺 / 关系**：Promise / Plan / Obligation / Event 带 owner、counterparty、scope、made/due 游戏时间与 Open/Fulfilled/Broken/Cancelled/Expired；Open 承诺可用 `update_commitment` 改摘要 / 对方 / 到期时间（保留稳定 ID），已关闭的先改状态再重谈。关系是 `from → to` 的 trust / affinity / fear 三维有向态度，`remove_relationship` 可真正退场而非留中性占位。`maintain` 在已提交时间显式归档生命周期、可选巩固 Episode，并把过期 Open 承诺标 Expired（不后台调度）。

完整纵向切片见 `examples/game_memory.rs`（可见性 → 场景提示 → 存档 → 坏结局 → 读档）。
