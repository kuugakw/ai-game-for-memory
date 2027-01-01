# 可选实验：独立 agfm-core 影子库

> [主页](../README.md) · [文档索引](README.md) · [两仓边界](CORE_BOUNDARY.md)

**这是默认关闭的原型，不是新存储后端，也不是发布兼容承诺。** 它为下一阶段“按游戏价值选择性复用”提供真实依赖和失败边界验证；现有 `GameMemory`、旧内嵌 Hub、工作区格式、回合、召回、存档与桥接均不切换到它。

## 启用

`core-shadow` feature 依赖 `game`，并引入 crates.io 的 `agfm-core = "=0.11.2"`。默认构建不编译该模块：

```bash
cargo test --locked -p ai-game-for-memory --features core-shadow --test game_core_shadow
```

```rust,ignore
// 仅同步已经提交、可完整映射的简单世界事实。
let report = game.sync_core_shadow_world_facts()?;
let hits = game.search_core_shadow_world_facts("星门在哪里", 5)?;
// hits 是宿主审计 / 调试结果，不是 Character 或 World 模式召回，不能直接给 NPC。
```

完整可运行范围和报告字段以 Rustdoc 的 `CoreShadowSyncReport`、`CoreShadowHit` 与两个方法说明为准。

## 这一版只证明什么

影子库位于当前工作区的 `game/core-shadow/`，是独立 `agfm-core` workspace，拥有自己的 `meta.json`、锁与索引。同步只把**已提交**的简单世界事实复制过去，随后由真正的 `agfm-core 0.11.2` 保存和做 BM25 检索，从而走通“旧游戏 DTO → 保守转换 → 独立内核写入 → 内核检索读回”。

只有同时满足以下条件的知识可以进入影子：

- 已提交、状态为 Active；
- `scope = world` 且 `holder = None`；
- `perspective` 与 `uncertainty` 均为空；
- 没有游戏有效期、没有外部向量。

正文、ID、分类、来源、置信度、验证标记、标签、概念引用、证据、重要度、固定与强化锚点按明确映射复制。带角色信念视角、有效期、向量或归档状态的内容一律不复制，只增加 `skipped_unsupported`。这个筛选故意很窄：先把无损子集跑通，不用字段降级换取表面覆盖率。

同步是派生快照，不是双写：源事实改变后再次同步会按相同 doc_id 更新；不再合格的旧镜像会从影子移除；重复同步对相同内容返回 `unchanged`。清单只在一次完整同步成功后原子更新，若中途失败，影子可能已有部分变化，但下一次重试会重新收敛；源工作区事实不受影响。`agfm-core` 若因正文重复保留另一个 doc_id，或仍要求确认，文档不会计入镜像集合，而是列入 `skipped_id_conflicts`。

## 明确不做的事

- **不替换游戏存储或内核。** 默认 feature 下不编译 `agfm-core`，旧 Hub schema 3、`game/state.json` 和所有游戏语义保持不变。
- **不参与正常游戏流程。** 影子不进入 `recall_for`、`trigger_recall`、`render_prompt`、回合提交、维护、检查点、存档包或桥接协议；没有自动同步或实时双写。
- **不接管旧数据。** `agfm-core` 的打开能力绝不用于旧工作区根；只允许打开本工作区下专用的 `game/core-shadow`。该目标若缺失、为链接、含旧游戏／关系标记、非空但无 meta，或 meta 不是 `agfm-core` schema 7，就在调用内核前拒绝。旧工作区不会因启用这个 feature 被升级。
- **不把检索结果当作可见性授权。** `search_core_shadow_world_facts` 只查已筛选的简单世界事实，结果没有角色观察、视角、隐藏事实或当前场景裁决；它仅供宿主审计／诊断。需要角色证据时仍使用游戏自己的召回。
- **不默认建立、不自动修复旧库。** 未同步前调用搜索返回 `NotFound`，不会悄悄创建空影子库。有回合、维护、读档或宿主负载确认未完成时，同步与搜索都拒绝，避免复制中间态。

## 为什么先做这个切片

两仓直接替换首轮会出现约 77 个结构错误：通用内核的 namespace 不能表达游戏的角色信念与多 scope 排序，请求 DTO、Episode 状态机和磁盘格式也不同。影子库把“真实使用独立内核”与“改变游戏语义”解耦：先验证一部分确实兼容的事实型数据，失败只影响派生影子，可停用或重建。

游戏内更有价值、但不适合直接套内核存储的改进也已单独落地：`audit_game_memory` 现在会只读报告知识引用已撤回／更正或缺失的 Episode 证据，包括本回合 pending 的 Remember；不自动归档，不改变召回。这借鉴了内核“派生知识证据审计”的问题意识，但使用游戏自己的更正账本与回合语义。

后续仍按游戏价值逐项评估：证据包的预算／可信度／引用解释、写侧资源账本、原始历史取证的扫描预算等。被证明不合适的部分继续保留游戏实现，不因为内核提供了就导入。
