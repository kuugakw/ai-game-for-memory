# 参数默认值与 `dsh-ai-for-memory` 实战基线的对照

本文记录 v0.3.1 参数校准的来源与边界。参考实现是同一作者的 `dsh-ai-for-memory`（至少经历过真实使用的 DSH 插件），只对齐**语义可比**的默认值；不把插件中不同层的数值生搬到游戏记忆引擎。

参考文件：

- `lib/retrieval-defaults.js`：`topK=5`、`hybridBm25Weight=1`、`hybridVectorWeight=0.1`、`hybridRrfK=10`、`recencyWeight=0.35`、`recencyWindowHours=72`、`recencyGapFill=2`；
- `lib/config.js`：`bm25K1=1.2`、`bm25B=0.2`、`contextMaxTokens=60000`、`contextUsagePercent=50`、`defaultTopK=5`、`triggerMaxHits=3`、`triggerBudgetChars=480` 等；
- `lib/knowledge.js`：`CONFLICT_FLOOR=0.55`、`DUPLICATE_JACCARD=0.85`，并在近似重复上检查数值变化 / 极性反转。

## 已对齐

| 参数 | v0.3.0 | v0.3.1 | 参考值 / 依据 | 说明 |
|---|---:|---:|---|---|
| `Config::rag_top_k` | 5 | 5 | 5 | 已一致，不变 |
| 知识 BM25 `k1` | 1.5 | **1.2** | 1.2 | 短记忆片段，限制词频饱和 |
| 知识 BM25 `b` | 0.75 | **0.2** | 0.2 | 长归档片段不应仅因长度被重罚；参考源码明确写明是为短且分块的记忆文档校准 |
| Episode BM25 `k1 / b` | 1.2 / 0.75 | **1.2 / 0.2** | 与知识侧共用同一短记忆基线 | 避免两个本地检索器默认值漂移 |
| `Config::hybrid_vector_weight` | 0.5 | **0.1** | 0.1 | 128 维词袋哈希向量仅作 tie-breaker；参考的 BM25 权重固定 1.0、RRF k=10 均与 Rust 侧一致 |
| `Config::conflict_threshold` | 0.6 | **0.55** | `CONFLICT_FLOOR=0.55` | 低于参考值时更早提示人工确认；Rust 仍只把“显式同文同槽”去重，其余近似改写都需确认，没有参考的 0.85 自动合并层 |
| `Config::context_max_tokens` | 128000 | **60000** | `contextMaxTokens=60000` | 参考把它当独立于模型窗口的绝对输入预算；Rust 用它作为上下文硬上限，仍可按游戏需要显式调高 |
| `Config::context_eviction_ratio` | 0.5 | 0.5 | `contextUsagePercent=50` | 不是同一算法（参考按使用率触发 clear，本库达上限后按比例淘汰），保留保守方向但不声称等价 |
| `Config::review_high_risk_only` | true | true | true | 已一致，不变 |
| `Config::snapshot_on_context_clear` | true | true | 自动快照默认开启 | 清理前可恢复的保守默认一致；参考的定时 / 使用率 / 上限快照调度未移植 |

BM25 的 `k1 / b` 目前是编译期常量，不是 `Config` 字段；如需按语料调参需要后续把常量提升为配置。v0.3.1 只校准了默认值，没有新增公开字段。

## 有意不直接照搬

| 参考参数 / 机制 | 参考默认 | 为什么不在 v0.3.1 直接搬 |
|---|---|---|
| `recencyWeight / recencyWindowHours / recencyGapFill` | 0.35 / 72 / 2 | Rust 还没有“仅追问触发的 recency 通道”、first-use/updated_at 使用追踪、无词重叠的补洞；只有权重没有对应算法会制造虚假参数。游戏层已有独立场景 / 亲历 boost。 |
| `contextUsagePercent`、`autoEveryRounds`、`autoSnapshotEvery`、`autoSnapshotMax` | 50 / 5 / 5 / 10 | 这些需要宿主提供模型真实窗口使用率、后台按回合调度；Rust 设计是显式 `clear_context` / `maintain` / checkpoint，不假装已有后台策略。 |
| `ttlDays / sweepGraceDays / sweepMax` | 0 / 7 / 50 | 参考是未确认知识按真实时间 TTL 衰减并显式 sweep；Rust 是游戏内整数时间 + 显式生命周期策略（过期 / 衰减软归档），语义不同。当前 Rust `retention_days=7` 只清 staging，不是知识 TTL，不能对齐成同一个值。 |
| `maxContentChars / maxContextChars / restoreMaxChars / restoreReasoningChars` | 20000 / 30000 / 12000 / 2000 | Rust 没有字符级内容裁剪 / 恢复预算；v0.8 的 `GameMemory` 32 MiB 状态总上限不等于这些单字段配额，需要先定义截断并保留证据的语义，不能只改数字。 |
| `maxSnapshotBytes / maxMemoryExportBytes / prefetchMaxBytes` | 256 KiB / 64 MiB / 8 MiB | Rust 没有对应的快照 / 导出 / 预取大小上限或预取缓存；v0.8 只对 `game/state.json` 加总预算、pending 条目上限、单批 256 个 trigger / observation 请求，属于部分资源加固，Hub 直接输入与单字段仍需宿主约束。 |
| `triggerMaxHits / triggerBudgetChars` | 3 / 480 | 参考用于自动读前注入；Rust `RecallOptions` 是调用方显式请求，prompt 预算由 `render_prompt(max_estimated_tokens)` 传入。默认候选宽度与自动注入上限不应混为一个参数。 |
| `maxContextChars=30000` 与 `contextMaxTokens=60000` 同时存在 | 同时 | 一个是字符预算、一个是 token 预算，不能只挑一个当 Rust 的“默认上下文大小”。 |

## 游戏层（v0.3.0 `GameMemory`）的默认值

`RecallOptions::default()` 仍是知识 5 / Episode 5 / 承诺 5 / 关系 10，方便游戏导演自行再排序；它们不是自动注入预算。真正喂模型时应显式收紧，例如：

```rust
let options = RecallOptions::new("关于这把钥匙，我们知道什么？")
    .max_knowledge(3)
    .max_episodes(3)
    .max_commitments(3)
    .max_relationships(3);
let prompt = game.recall_for("alice", &options)?.render_prompt(480);
assert!(prompt.estimated_tokens <= 480);
```

这里的 `480` 是**估算 token**预算，不是参考插件的 480 字符预算；`estimate_tokens` 不是模型真实 tokenizer。参考最高价值启发是“自动注入要小而准”，不是把 480 这个数字跨单位照搬成同义配置。

## 0.4 游戏认知层默认值

这些是编译期常量 / `Default`，未新增 `Config` 字段，因此不会改变已有配置序列化或调用方：

- `RecallOptions::default().max_summaries = 2`；摘要证据 / 有效期 / `revision` 无自动摘要器。
- 触发召回的渠道加权系数：亲历 `0.15`、读到 `0.10`、听说 `0.05`、推断 `0.02`，统一乘宿主 `confidence`；这是排序偏置，不是概率。
- 召回默认 `RecallMode::Character`：只取 holder=actor 的信念、Active 观察 Episode、owner / counterparty / known_to 承诺、visible_to 含该角色的摘要；`RecallOptions::world` 恢复 v0.4 scope 视图。
- 角色使用强度：`ln(1 + recall_count + 2 × used_count) × 0.5^(回合年龄 / 8) × clamp(1 + 0.15 × used_count - 0.10 × ignored_count, 0.25, 4)`，其中年龄按已提交 / pending 回合号计；召回得分乘 `1 + 0.08 × strength`。used / ignored 来自 `record_memory_feedback`，无反馈时退化为 v0.4 公式。知识先多取 `4 × max_knowledge` 候选再重排。
- 提醒窗口 `due_window` 默认 0（只含已到期或此刻到期），`due_at <= 有效时间 + window`（有 pending 回合用 pending 游戏时间和承诺叠加，否则用最后已提交状态）；`maintain` 仍只把 `due_at < 当前时间` 的 Open 承诺标 Expired。步骤提醒只包含 Pending / Blocked 的步骤。
- 摘要 / 关系 / 承诺历史没有自动压缩配额；阶段摘要、观察来源、关系原因与步骤状态均由宿主 / GM / 可选外部模型明确写入。

## 验证

- `Config::default()` 单测锁定：`context_max_tokens=60000`、`conflict_threshold=0.55`、`hybrid_vector_weight=0.1`、`rag_top_k=5`。
- 现有 214 项测试在 WSL Debian 与 Windows MSVC（Rust 1.85.1）通过；10 个示例、rustdoc `-D warnings`、package / publish dry-run 通过。v0.5 默认认知模式与记忆强度公式发生变化，并新增 API / GAME_VERSION=3；详见发布说明。
