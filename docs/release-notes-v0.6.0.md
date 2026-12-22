# AI Game for Memory v0.6.0

发布日期：**2026-12-22**。本版在 Windows MSVC 与 WSL（Rust 1.85.1）上完成审查与完整门禁后发布；crates.io 与 GitHub Release 均为 v0.6.0。

## 公开 / 私下关系

- `Relationship` 新增 `public_attitude / public_updated_turn / public_last_reason`，与私下 `attitude` 分离。
- 新增 `set_public_relationship_with_context / adjust_public_relationship_with_context / remove_public_relationship_with_context`；修改公开立场不覆盖私下态度，修改私下态度保留公开立场。
- `RelationshipEvent` 新增 `RelationshipChannel::{Private, Public}`；`relationship_history` 同时返回两类历史。提示块同时显示私下态度与公开立场。
- 全量 `remove_relationship_with_context` 会按实际存在的内容分别留下 Private / Public 两个 `Removed` 历史；只有公开立场的记录不再伪造私下移除，清空公开立场后若无私下态度则移除占位记录。

## 阵营与声望

- `register_faction(id, name, members) -> Faction`：成员必须已注册，管理员操作（有 pending 时拒绝）。
- `adjust_faction_reputation(actor, faction, delta, reason) -> FactionReputation`：回合内缓冲，值钳制在 [-1,1]，原因必填；`factions(member?)` / `faction_reputations(actor?, faction?)` 可查。
- `RecallBundle` 新增 `factions`（该角色所属）与 `faction_reputations`（该角色自己持有的阵营评价）；`render_prompt` 输出阵营与声望说明。阵营记录与声望随快照 / 存档恢复。

## 地点图

- `register_location(id, name)`、`link_locations(from, to, distance)`（无向、距离为非负整数）；`locations()`、`shortest_location_distance(from, to)`、`nearby_locations(from, max_distance)`。
- 最短路径在游戏时间距离上计算，不连通的节点返回 `None`；重开校验邻接对称、端点存在、距离非负。
- `nearby_locations` 按距离再按 ID 排序；校验拒绝自环、缺少更新时间的公开原因 / 声望原因、只有中性私下占位的孤立记录。

## 自动角色遗忘

- `ActorForgettingPolicy::new(max_strength, min_age_turns)`（可按 `sources` 缩小范围）、`preview_actor_forgetting(actor, &policy)`（只读）、`apply_actor_forgetting(actor, &policy)`（pending 中写入，commit 持久，discard 回滚）。
- 仅考虑已有 `trigger_recall` 使用记录且当前强度不高于阈值、回合年龄不少于阈值的记忆；从未召回过的内容不在本策略范围。高强度 / Recently used / Used 权重足够的记忆保留。
- 遗忘仍复用 `ActorMemorySuppression` / `restore_memory_for_actor`，不删除共享存储，仅对指定角色隐藏并停止加权。

## 校验与测试

- 重开校验扩展：关系公开立场有限 / 回合与 reason、阵营成员、声望 key / 范围、地点连接端点 / 非负 / 对称；pending 投影包含阵营声望。
- 新增 `tests/game_life_v06.rs` 4 个公共 API 回归：公开 / 私下态度分离与历史、阵营声望、地点图、自动遗忘预览 / apply / rollback。
- 独立审查修正了关系全量移除漏记公开通道、仅公开关系的伪造私下移除、地点邻近查询排序、公开原因 / 声望原因校验、地点自环校验；对应回归已补入。
- 双平台门禁：Windows MSVC 与 WSL：fmt、clippy、**218 项测试**、10 示例、rustdoc、Windows package、发布 dry-run 全部通过。

## 仍不做

- 仍是宿主 / GM 驱动的本地单写者记忆层；没有后台线程 / 自动调度。
- 公开 / 私下是同一 from→to 关系记录的两套态度；本版不做动态社交网络 / 传播模拟。
- 阵营 / 声望是显式记录，不自动因关系或事件改变；没有派系战争模拟。
- 地点图是显式室内 / 城镇连接图，不提供坐标、寻路代理或自动场景切换。
- 自动遗忘只基于角色使用记录强度与年龄，不基于语义重要度 / 情绪；没有自动重建。
