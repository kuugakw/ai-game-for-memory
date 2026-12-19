# AI Game for Memory v0.3.1

发布日期：2026-12-19 · 按 `dsh-ai-for-memory` 实战基线校准检索 / 上下文默认参数

本版是参数默认值校准，不新增磁盘字段、不改 schema（仍为 2）、不增删 `Config` 字段 / 方法。`GameMemory` 与 `MemoryHub` 的 API 保持 v0.3.0 兼容。

## 变更

| 参数 | 0.3.0 | 0.3.1 | 实战参考 |
|---|---:|---:|---|
| 知识 BM25 `k1 / b` | 1.5 / 0.75 | **1.2 / 0.2** | `dsh-ai-for-memory` 的短记忆 / 分块默认值；低 b 不重罚长归档 |
| Episode BM25 `k1 / b` | 1.2 / 0.75 | **1.2 / 0.2** | 与知识侧统一 |
| `hybrid_vector_weight` | 0.5 | **0.1** | 128 维哈希向量仅作 tie-breaker；BM25 权重 1.0、RRF k=10 一致 |
| `context_max_tokens` | 128000 | **60000** | 参考的绝对输入预算，不让大模型窗口鼓励无限历史 |
| `conflict_threshold` | 0.6 | **0.55** | 参考 `CONFLICT_FLOOR`；只用于提示人工确认，不是自动合并 |
| `rag_top_k` | 5 | 5 | 已与参考一致，不变 |
| `context_eviction_ratio` | 0.5 | 0.5 | 参考 50% 使用率触发不是同一算法，保留但不等同 |
| `review_high_risk_only / snapshot_on_context_clear` | true / true | true / true | 已一致，不变 |

BM25 常量在 v0.3.1 仍是编译期常量，不是 `Config` 字段。需要旧值时可显式设置旧的上下文 / 冲突 / 向量权重；已有 workspace 不会被改写配置，新 `Config` 才采用新默认。

## 为什么没有把所有参考参数照搬

参考插件的一些高价值参数依赖本库目前没有的算法或单位不同，直接搬会变成无效配置：

- 追问 recency 通道 `0.35 / 72h / gapFill2`：没有仅追问触发的 recency 通道、first-use/updated_at 使用追踪、无词重叠补洞。
- 按回合自动整理 / 快照策略 `autoEveryRounds=5 / autoSnapshotEvery=5 / contextUsagePercent=50`：本库是显式调用，没有后台调度或真实模型窗口使用率输入。
- 知识 TTL / sweep `ttlDays=0 / grace7 / sweepMax50`：参考按真实时间清理未确认知识；本库用游戏内整数时间 + 显式生命周期软归档。当前 `retention_days=7` 只清 staging，不是知识 TTL。
- `maxContentChars=20000 / contextMaxChars=30000 / restoreMaxChars=12000`：本库尚无对应的字符裁剪 / 恢复预算语义，必须先定义截断与证据保留。
- `maxSnapshotBytes / maxMemoryExportBytes / prefetchMaxBytes` 与 `triggerMaxHits=3 / triggerBudgetChars=480`：对应资源上限、预取缓存或自动读前注入，本库没有同层机制。游戏层的默认候选宽度不是自动注入预算；喂模型时应显式收紧并传 `render_prompt` 的估算 token 上限。

完整对照、原因与后续差距见 [`docs/PARAMETERS.md`](PARAMETERS.md)。参考默认只作为实战起点，不代替本库自己的基准测试；本轮未做召回 / 延迟 benchmark。

## 验证

- WSL Debian 与 Windows MSVC，Rust 1.85.1：fmt、locked clippy、**186 项测试**全部通过。
- 9 个示例、rustdoc `-D warnings`、Windows package 与 crates.io publish dry-run 通过。
- GitHub Actions Windows + Ubuntu 在 release 提交与 `v0.3.1` 标签上通过。
- `Config` 单测锁定新默认：`context_max_tokens=60000`、`conflict_threshold=0.55`、`hybrid_vector_weight=0.1`、`rag_top_k=5`。

完整变化见 [CHANGELOG](../CHANGELOG.md)，游戏层见 [v0.3.0](release-notes-v0.3.0.md)。
