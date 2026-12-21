# 来源、原型与 DSH 插件的关系

> [主页](../README.md) · [文档索引](README.md) · [设计说明](DESIGN.md)

一句话：`ai-game-for-memory` 是同作者独立维护的 Rust 记忆引擎；Python 原型与 [`dsh-ai-for-memory`](https://github.com/kuugakw/dsh-ai-for-memory) 提供了方向和实战经验，但本项目不是二者的兼容替代品。下面保留具体背景与差异。

原型（纯 Python 标准库、约 500 行 README 的原型）验证了分层记忆的方向，之后长期未动。
DSH 插件在真实使用中把不少设计打磨成熟。这次重写只吸收**对所有本地 AI 应用都通用**的经验，
不照搬插件形态：

| 原型 | Rust 版 | 来自哪里的经验 |
|---|---|---|
| 单文件复制运行的 Python 包 | 带类型、`Result` 错误、配置校验的 Rust crate + `agfm` CLI + 200 个测试 + CI | 工程化 |
| 状态直接用 `open(..., "w")` 写 | 所有 JSON 状态 **原子写**（临时文件 + `sync_all` + rename） | 崩溃安全 |
| 无并发保护 | 每个 workspace 打开时获取**操作系统级独占文件锁** | 单写者是硬约束 |
| 错误打印一行然后吞掉 | 库返回 [`MemoryError`](../src/error.rs)，读取坏行时跳过但 `doctor()` 可查 | 诚实报错 |
| 知识只有 `text / category / vector` | 知识有 `source`、`provenance`、`verified`、`tags`、`evidence`、`revision`、`changes` | 插件：模型自述不是事实 |
| 相同 `doc_id` 直接覆盖、相似文本随便写 | 改写已有 `doc_id` 或与同分类已有条目高度相似 → 返回 `needs_confirmation`，`confirm` 才覆盖，并记录旧正文 | 插件：冲突 / 更新闸门 |
| BM25 与 128 维哈希向量做 min-max 分数线性混合 | BM25 与向量各自排名后做 **RRF 排名融合**；token 加 NFKC + 中文单字/双字；标签与分类可检索；结果带摘要片段 | 插件：RRF、分词与召回经验 |
| 正反合按**理由文本长度**决定批准 / 拒绝 | 长度占比降级为**仅审计**；改为**结构闸门**：不可逆一律拒绝、可逆必须给出恢复路径、缺信息返回 `needs_more_info` | 插件：长度阈值会被“多写点理由”绕过，已废弃 |
| 纯文本上下文 / 恢复时按行切 | 结构化上下文条目；快照保存结构化 `ContextState`；仍兼容读取原型的旧纯文本 | 状态精确恢复 |
| 原型 `rag_index/documents` 目录 | `knowledge/<脱敏ID>_<哈希>.json`；**JSON 文档是唯一事实来源**，内存索引由文档构建 / 增量更新 | 派生视图可丢 |

## 没有从 DSH 插件照搬的部分

插件是 DSH 的插件，它的很多能力只对 DSH 的宿主模型成立；本项目**刻意不做**：

对话隔离 / 共享层授权、DSH 面板与工具 schema、用户画像层、技能库、MCP / HTTP 服务、
NAS / Git 同步、SQLite 镜像与 SQL 查询、本地 llama.cpp 引擎、DSH 会话日志修复、
自动注入与上下文续接包。

适用范围不同：插件管理**一个项目里多个对话**的长期协作记忆；本 crate 是可嵌入的记忆层。
知识卡片已有 `scope` 分区与 `holder` 认知归属，Episode 也有 `scope` 标签与游戏时间；
底层 `MemoryHub` 的 `scope / holder` 仍只是宿主声明的标签，不是 ACL。0.3 的 `GameMemory` 在其上增加**接入层可见性**：调用方按 actor_id 召回时只返回该角色可访问 scope 中 holder=None 的已确认 / 未确认陈述 + 该角色自己的信念，关系只读取以该角色为起点的态度，并在存档中一起快照。调用方必须如实传当前 NPC 的 actor_id（没有身份认证）；这不是操作系统 / 进程级安全边界——宿主与磁盘读取者能访问整个 workspace，对抗恶意插件需要进程隔离或不同 workspace。

## 与 Python 原型的数据兼容性

- **可读**：旧的 `context_state.json`（`context_window` 纯文本）会被转换读取；快照里的旧纯文本 `context` 可恢复；`staging/*.jsonl`、`archival/*.jsonl`、`workflow/behaviors/*.json` 的字段形状基本一致，通常可直接读取；
- **不自动迁移**：原型的知识在 `rag_index/documents/`，Rust 版读 `knowledge/`；旧决策记录的字段结构不同（没有新的 `audit` / `irreversible` 语义）；原型 `workflow/reviews` 可能被 `doctor()` 标为不可解析；
- 如果需要迁移旧知识：读取旧 JSON 的 `doc_id / text / category`，用 `RememberRequest::new(text, category).doc_id(id).verified(true).provenance(Provenance::Authored)`（或先按模型自述写入再确认）重新 `remember` 即可；旧向量是 128 维 CRC32 哈希向量但分词实现不同，不建议直接复用。

## 致谢与许可

- 思路来自本仓库的 Python 原型，以及同作者的 DSH 记忆插件 [`dsh-ai-for-memory`](https://github.com/kuugakw/dsh-ai-for-memory)：来源治理、冲突闸门、结构化决策审查、RRF 检索、原子写入 / 锁 / 体检等经验均来自它在真实使用中的迭代；
- 依赖：`serde` / `serde_json`、`chrono`、`clap`、`thiserror`、`sha2`、`crc32fast`、`unicode-normalization`、`fs4`；
- MIT，见 [LICENSE](../LICENSE)。
