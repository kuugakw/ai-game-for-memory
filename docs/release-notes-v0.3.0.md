# AI Game for Memory v0.3.0

发布日期：2026-12-19 · 游戏接入层：角色可见性、回合 / 存档绑定、角色召回与上下文

本版新增 `GameMemory`，把底层 `MemoryHub` 从“需要宿主自己编排的记忆原语”提升为可接入游戏循环的接入层。没有删除现有 API，`SCHEMA_VERSION` 仍为 2，`MemoryHub` 既有文件格式与行为保持兼容。

## 为什么需要这一层

0.2.x 已有 Episode、角色视角、有效期、生命周期、图谱、巩固与全量 checkpoint，但这些能力需要宿主自己串起来：谁允许读取哪条记忆、当前场景应召回什么、提示如何裁剪、一个回合什么时候算提交、读游戏存档时怎样同步回滚记忆。`GameMemory` 提供这条最小纵向闭环：

**角色可见 → 场景 / 意图召回 → 可解释模型上下文 → 显式回合提交 → 游戏存档 / 读档一起恢复。**

## 主要能力

### 1. 角色与可见性

- `register_actor(actor_id, display_name)` 要求规范唯一的 actor ID，自动授予公共 `world` 与私有 `actor:<id>` scope；`grant_scope / revoke_scope` 管理 `group:party` 等共享作用域，但保留的 `actor:*` 私有 scope 不能授予。
- `remember_private(owner, request)` 写私有知识；普通 `remember / record_episode` 要求 scope 属于至少一个已注册角色可访问的集合。
- `recall_for(actor, options)` 只搜索角色可访问 scope 的 Episode；知识只返回可访问 scope 中 holder=None 的已确认 / 未确认陈述与该角色自己的 `holder` 信念，不混入其他角色信念；关系只返回以该角色为起点的态度。holder 必须能访问写入 scope，不能制造“自己看不到自己的信念”。调用方必须如实传 actor_id，库不做身份认证。
- 这是 `GameMemory` 接入层约束，不暴露可变底层 Hub；workspace 文件仍可被宿主读取，不是操作系统 / 恶意插件隔离。

### 2. 场景 / 意图召回与可解释性

- 当前场景（`set_scene`）的地点给同地 Episode 加权，角色亲历 / 在场者相关再分别加权；先合并全部原始命中再全局排序，避免被 boost 的条目遭 per-scope 预截断。`RecallIntent::{Dialogue, Planning, Reflection}` 改变提示编排（Auto 固定等同 Dialogue，不自动推断），Planning 在 `max_commitments` 内优先 Open 承诺并按到期时间排序。
- `RecallBundle` 包含知识 / Episode / 承诺 / 关系候选与逐条 `RecallExplanation`：scope、holder 是事实还是信念、检索分、场景加权、亲历、到期 / 显著度。

### 3. 有预算的模型提示

- `bundle.render_prompt(max_estimated_tokens)` 输出带角色、场景、游戏时间、记忆规则标题的文本块；未确认 holder=None 陈述标“未确认陈述（不等于客观事实）”，只有宿主确认（verified）才标“已确认客观事实”；角色信念始终标可能不可靠，Episode 区分亲历与可访问事件记录，明确“有限所知不是全知”。
- 按条目整体加入 / 跳过，绝不截断单条正文；返回 `estimated_tokens / included_ids / omitted_ids`。仍使用库的启发式估算，不是模型真实 tokenizer。

### 4. 显式回合与重试收敛

- `begin_turn(game_time)` → `remember / record_episode / add_commitment / set_commitment_status / update_commitment / set_relationship / adjust_relationship / remove_relationship` → `commit_turn`。Episode `game_time` 不得晚于本回合。缓冲写入 `game/state.json`，重启后可继续；未提交前底层 Hub 不变。
- `discard_turn` 在提交开始前安全丢弃；`commit_turn` 在 `commit_started` 前先做完整顺序投影预检：除单条 Hub 规则、向量维度、同回合哈希碰撞外，模拟前序新增 / 覆盖后的知识集合，提前发现“两条 confirm 都改成同一段话”类只有在第二条才暴露的同槽同文冲突。预检通过后写 `commit_started` 并禁止丢弃；已写入的知识 / Episode 重试是幂等结果（Created 重试成 Unchanged、Episode 成 AlreadyPresent 等），关系 / 承诺 / 时间最后原子写入。
- 新增 `PendingTurnInfo`、`TurnCommitReport`、`TurnMemoryOutcome`。同一回合内不允许对同一知识 / Episode ID 缓冲多条写入；自动分配稳定 ID。
- 回归包含“MemoryHub 已部分写入但最终游戏状态未写”的重启重试，以及“读档已恢复 Hub 但最终游戏快照未写”的重启续完。

### 5. 游戏存档绑定

- `save_game("slot", label)` 为 MemoryHub 创建完整 checkpoint，并将角色、scope、场景、关系、承诺、已提交回合 / 游戏时间快照一起放进保存槽。存在未提交回合时拒绝存档。
- `load_game("slot")` 将 NPC 记忆、角色、关系、承诺、场景一起恢复到存档点；未保存时间线里的记忆 / 承诺 / 关系状态不会残留。读取前自动保存可整体读回的 `__safety_*` 槽（`safety_save_id`，普通 `list_saves` 不显示），写恢复意图，Hub 恢复后原子写回游戏快照；下次 `open` 会续完中断恢复。同步失败且 Hub 已确认回滚时清除恢复意图，不锁死工作区；仅“回滚也失败 / 事务待恢复”保留意图。

### 6. 承诺、关系与时间整理

- `Commitment`：Promise / Plan / Obligation / Event，带 owner、counterparty、scope、made/due 游戏时间、Open / Fulfilled / Broken / Cancelled / Expired。`add_commitment`、`set_commitment_status`、`update_commitment`（Open 承诺可改摘要 / 对方 / due，保留 ID 重谈）、`commitments(status)`、`get_commitment`。
- `Relationship`：有向 `from → to`，trust / affinity ∈ [-1,1]、fear ∈ [0,1]；`set_relationship`、`adjust_relationship`、`remove_relationship`（真正退场，不留中性占位；同回合 remove 后 adjust 从中性起算），越界钳制，非法非有限输入拒绝；只对 from 的召回可见。
- `host_confirm_knowledge(doc_id)` 仅属于可信宿主 / 人类 / GM，会写 `provenance=user`，绝不能暴露给 NPC 决策或模型工具；角色信念不通过确认来证明为真。本版没有高层知识删除 / 元数据更新入口，直接使用底层 Hub 会绕过游戏层约束。
- `maintain(&MaintenancePolicy)` 在当前已提交游戏时间显式运行生命周期、可选巩固 Episode，并把 `due_at < game_time` 的 Open 承诺标 Expired；存在未提交回合时拒绝。没有后台调度，不会自动判违约或自动更新关系。

## 最小用法

```rust
use ai_game_for_memory::{
    CommitmentKind, CommitmentRequest, GameMemory, RecallOptions, RememberRequest,
};

fn main() -> Result<(), ai_game_for_memory::MemoryError> {
    let dir = tempfile::tempdir()?;
    let mut game = GameMemory::open(dir.path())?;
    game.register_actor("alice", "Alice")?;
    game.register_actor("bob", "Bob")?;
    game.begin_turn(10)?;
    game.remember(RememberRequest::new("冰盾只能用火破除", "lore"))?;
    game.remember_private("alice", RememberRequest::new("钥匙在东塔钟后", "secret"))?;
    game.add_commitment(CommitmentRequest::new(
        "alice",
        CommitmentKind::Promise,
        "天亮前把钥匙交给 Bob",
    ).counterparty("bob").due_at(12))?;
    game.commit_turn()?;
    game.save_game("slot1", Some("天亮前"))?;

    let bundle = game.recall_for("alice", &RecallOptions::new("钥匙"))?;
    println!("{}", bundle.render_prompt(600).text);
    game.load_game("slot1")?;
    Ok(())
}
```

更完整的可运行纵向切片见 `examples/game_memory.rs`：角色可见性 → Alice 的模型上下文 → 游戏存档 → 坏结局 → 读档丢弃未保存时间线。

## 兼容性与升级

- 版本为 **0.3.0**（minor），因为新增公共模块 / 类型，并给 `RememberRequest / EpisodeRequest` 增加 `Serialize / Deserialize`；未删除旧字段，`MemoryHub` 原 API 与磁盘 schema 2 不变。
- 新增保存状态文件 `<workspace>/game/state.json`，由 `GameMemory` 管理。它**不在**底层 MemoryHub 的 checkpoint / clear_all / doctor 中；不要一边用 `GameMemory`、一边直接拿 `MemoryHub` 修改同一工作区，否则会绕过可见性、回合和存档绑定。
- 角色 / scope 授予 / 场景设置是宿主管理操作，立即写盘、不属于回合缓冲，有 pending 回合时拒绝修改。记忆、关系、承诺属于回合。
- `RecallOptions.include_closed` 传入已归档知识 / Episode 与已关闭承诺的可见候选；默认只 Active / Open。知识同时按当前游戏时间过滤有效期，Episode 排除未来游戏时间。

## 验证

- Windows MSVC 与 WSL Debian，Rust 1.85.1：`cargo fmt --all --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked` **186 项通过（43 单元 + 142 集成 + 1 文档）**。
- 9 个示例（demo + 8 个 game_*，含新的 `game_memory`）、rustdoc `-D warnings` 通过。
- Windows `cargo package --locked`、crates.io publish dry-run 通过；GitHub Actions Windows + Ubuntu 在 release 提交与 `v0.3.0` 标签上全部通过。

## 仍保留的边界

- 这是游戏接入层的**最小纵向闭环**，不是完整 NPC 大脑：没有自动从对话抽事实 / 关系、LLM 摘要、传闻传播、嵌套信念 / 谎言推理、自动违约判定、情绪或关系自动变化。
- 没有后台线程 / 定时调度；巩固、生命周期、到期承诺都在 `maintain` 或表驱动显式调用。没有完整任务 / 库存 / 装备 / 场景状态机，承诺与关系是记忆层语义，不是权威游戏状态。
- 没有真实模型 tokenizer、长对话摘要、千人 NPC / 百万文档性能基准、HTTP / MCP / 编辑器式记忆 UI。
- 没有高层知识删除 / 元数据纠正 / 撤回入口，也没有完整的关系或承诺历史版本；承诺可改 Open 字段但未做谈判事件日志。
- 可见性是库 API 边界，不是进程 / 磁盘安全边界；需要多写者或隔离时用不同 workspace / 独立进程。

完整变化见 [CHANGELOG](../CHANGELOG.md)，设计边界见 [DESIGN](DESIGN.md)，旧版说明见 [v0.2.1](release-notes-v0.2.1.md)。
