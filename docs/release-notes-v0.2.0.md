# AI Game for Memory v0.2.0

发布日期：2026-12-19 · 游戏记忆层完整升级：Episode、视角信念、时间、生命周期、知识图谱、批量巩固与全量检查点

本版在 v0.1.2 的 staging / archival / snapshot / 知识治理基础上，把引擎扩展为面向游戏的完整分层记忆：
事件经历、带作用域与持有者的知识、游戏内有效期、重要度生命周期、显式概念关系图、可审计的 Episode 批量巩固，
以及可分支的全量 Memory checkpoint。没有新增运行时依赖，MSRV 仍为 Rust 1.85；**建议所有 v0.1.x 用户升级**。

## 亮点

### Episode 事件记忆与可审计巩固

- 新增独立 `EpisodeStore` 与 `MemoryHub::record_episode / get_episode / list_episodes / search_episodes / remove_episode / remember_from_episode`。
  事件有游戏时间、作用域、kind、参与者、地点、重要度、tags、source、details 与真实 recorded_at；在摘要、类型、参与者、地点、tags 上做 BM25，可按时间 / 参与者 / 地点 / 类型 / 重要度过滤。
- `remember_from_episode` 复用知识冲突 / 确认闸门，将 `{kind:"episode", reference:id, at:recorded_at}` 写入证据；同文复用已有知识并累积证据。
- 新增 `ConsolidationPolicy` + `MemoryHub::consolidate_episodes`：按最低重要度、Episode kind、游戏时间闭区间、scope、max_items 等显式策略批量把重要事件**原摘要**写成普通未确认知识。
  - 默认 `verified=false / provenance=model`，继承 importance / pinned / tags，source 为 `episode:<id>`。
  - 成功关联后依据持久证据幂等；重启 / 重试不会重复创建，`max_items` 分批可继续推进。
  - 相似 / 数值冲突只报告 `needs_confirmation` 与 conflict_reason / similarity，**绝不自动确认覆盖**；宿主显式 confirm 后才更新。
  - `already_linked / skipped_archived / skipped_by_policy / deferred_by_limit` 等统计与逐条结果可审计。
- CLI 新增 `consolidate <category>`；有 needs_confirmation 时退出码 3 并仍输出 JSON 报告。

### 视角、信念与游戏内有效期

- `KnowledgeDoc.scope`（默认 `world`）与 `holder` 区分客观世界事实和指定 NPC 的信念；同一正文可同时是真相与同一角色的误信。
- 新增 `KnowledgeView` + `SearchOptions::view` / `list_knowledge_in_view` 联合候选过滤（作用域、事实、指定持有者）。这是宿主声明的读取视角，不是 ACL。
- 知识新增游戏内 `valid_from / valid_until` 闭区间与 `as_of` 检索 / 列表；精确去重槽位包含有效期端点，相似冲突只比较有效期有交集的条目，不同时代同一命题可以并存。
- 去重 / 冲突域调整为 `(category, scope, holder)`，并在有效期相交范围内判定；`KnowledgeUpdate` 可移动视角 / 有效期并原子检查目标域冲突。

### 重要度生命周期与不破坏性归档

- 上下文条目新增保留优先级 `importance: 1..=5`（默认 3）；超限仍按原 `eviction_ratio`，但先淘汰低重要度、同重要度再淘汰最旧；全默认时与原 FIFO 等价。
- 知识 / Episode 新增 `importance`、`pinned`、`status: active|archived`、`reinforcement_count`、`last_reinforced_at`。
- `reinforce_knowledge / reinforce_episode` 表示再次使用：重要度 +1（封顶 5）、刷新游戏时间锚点、恢复 Active；时间不可回退。
- `MemoryHub::apply_memory_lifecycle(game_time, policy)` 显式清理：每越过一个 `stale_after` 周期有效重要度降一级（不改写原字段）；过期知识归档为 expired，未 pinned 的低重要度知识 / Episode 归档为 decayed。
- 归档只改状态，不删除文件、正文或证据；默认知识与 Episode 检索跳过 Archived，`include_archived(true)` 可查，checkpoint 保留全部内容。`pinned` 跳过自动归档。
- `KnowledgeUpdate` 可 `.importance / .pinned / .archive / .activate`；CLI 新增 `lifecycle`、`knowledge reinforce`、`remember / recall / stage` 相关 flags。

### 概念关系图与可解释多跳联想

- 新增 `Concept / Relation / GraphStore` 与 `upsert_concept / remove_concept / relate_concepts / unrelate / list_*`：
  - 概念含 ID、名称、别名、描述；关系含方向、宿主自定义 kind、`(0,1]` 权重、备注。
  - 同一 `(from, kind, to)` 生成稳定 relation_id，重复写入只更新权重 / 备注。
  - 未知端点 NotFound，自环 / 空类型 / 非法权重 InvalidInput；删除概念级联删除相关关系。
- 知识新增 `concepts: Vec<String>`（RememberRequest / KnowledgeUpdate / SearchHit），支持 `.concept / .concepts / .clear_concepts`。
- `MemoryHub::associate(query, &AssociationOptions)`：从名称 / 别名 / 描述匹配或显式种子出发，双向沿允许关系最多 `max_hops` 跳；路径分数 = 种子分 × Π(边权 × hop_decay)，低于 min_score 剪枝，只保留更优路径。结果返回概念的最佳 score / hops / path，以及引用已到达知识且按 `top_k` 排序的关联知识。
- 结果可复用 `as_of`、`include_archived`、`KnowledgeView` 过滤；不支持自动抽实体 / 关系、关系类型推理、负权重或向量图检索。
- CLI 新增 `graph concept add / remove`、`graph concepts / relations`、`graph relate / unrelate`、`graph associate`；remember / knowledge update 支持 `--concept` / `--clear-concepts`。

### 全量 Memory checkpoint、分支与事务恢复

- 新增 `MemoryCheckpointStore` 与 `create_memory_checkpoint / list / get / delete / restore_memory_checkpoint`。
- 检查点复制所有业务层：staging、archival、snapshots、knowledge、episodes、relations、行为 / 决策工作流、context_state；每份 manifest 含逐文件 SHA-256，副本不可变。
- 恢复前完整校验；通过事务目录备份旧业务文件与分支注册表，普通失败回滚，进程在提交前中断回滚，提交后保留新状态并清理备份。
- `MemoryRestoreOptions` 支持恢复前自动保护旧状态（`before-restore-*`）与 `branch("what-if")` 从旧检查点开独立时间线；分支有独立头 / 父链，分支头与父节点删除受保护。没有 merge / rebase / cherry-pick。
- CLI 新增 `checkpoint create / list / restore / branches / delete`。

### 硬化与诊断

- 知识加载写保护：无法解析、空 ID、文件名与内嵌 ID 不匹配或重复的坏文件不会被 remember / update / confirm 覆盖，其它知识仍可写，`clear_all` 或人工修复后重开可解除。
- 快照“最新”选择使用内嵌 RFC3339 绝对秒 + 同秒序号 + 毫秒 + ID，不依赖 mtime；旧 / 新损坏候选按可比性处理。
- staging 截断 UTF-8 行只坏该行并修复；归档坏行阻断过期清理；行为 pending 迁移与审计日志的两种中断窗口由下次打开补齐 / 清理。
- `doctor` 覆盖 meta、context、staging、archival、snapshots、knowledge、episodes、relations、行为 / 决策、checkpoints manifest / SHA-256；独立 doctor 与活跃写者协调返回 busy，不误报正在写的尾行。
- `clear_all` 是跨全部业务层的 rename 事务，包含 episodes、relations 与 checkpoints；失败 / 进程中断后可回滚或完成清理。`stats` 报告事件、概念 / 关系、检查点 / 分支与上下文。

## 从 0.1.2 升级

- 包版本为 **0.2.0**：本版加入大量公开 API、持久化层与行为变化，按 0.x semver bump minor，不是补丁版。
- **格式版本升级为 2**。首次用 v0.2.0 成功打开旧 workspace 会把 `meta.json` 的 schema_version 升到 2，并把缺少的新字段按默认值读入，不重写旧 JSON；
  旧二进制之后会以 `UnsupportedFormat` 拒绝打开。升级前请备份 workspace；不要用 0.1.x 与新版本交替写同一 workspace。
- 旧知识 / 上下文 / Episode / 行为 / 决策缺新字段的安全默认值：scope=`world`、holder=`None`、期限无界、
  importance=3、pinned=false、status=active、reinforcement_count=0、concepts=[]。全默认的上下文仍按最旧优先淘汰。
- Rust API 有源码级破坏点：多个公开结构体新增字段（`KnowledgeDoc / RememberRequest / KnowledgeUpdate / SearchOptions / SearchHit / ContextEntry / ContextState / Episode / EpisodeRequest / EpisodeSearchOptions / StageOptions` 等），
  外部用结构体字面量构造会需要补字段；`HubStats / CleanupReport` 新增统计字段。新公开类型在根模块导出。
- `clear_all` 现在同时清空 episodes、relations、checkpoints / 分支并重置 `main`；返回的文件计数包含这些新数据。
- 默认知识 / Episode 检索跳过 `status=archived`；旧数据加载为 Active，因此默认检索不变；需要查看归档时使用 `include_archived(true)`。
  知识 `as_of` 只筛候选；未设置 `as_of` 时 Active 的历史 / 未来知识仍可见，过期条目的归档需显式生命周期清理。
- CLI 新增 `lifecycle / consolidate / graph / checkpoint / knowledge reinforce` 与大量 flags；`consolidate` 有未处理冲突时退出码 3。
  所有原有命令的 JSON 字段只会增加，不删除旧字段；具体见 [CHANGELOG](../CHANGELOG.md)。
- 新 workspace 会创建 `episodes/`、`relations/` 等空目录；旧 Python 原型的 `rag_index/documents` 仍不自动迁移。

## 安装

```toml
# Cargo.toml
[dependencies]
ai-game-for-memory = "0.2.0"
```

```bash
cargo install ai-game-for-memory --version 0.2.0 --locked
```

也可在 [crates.io](https://crates.io/crates/ai-game-for-memory/0.2.0) 与
[GitHub Release v0.2.0](https://github.com/kuugakw/ai-game-for-memory/releases/tag/v0.2.0) 查看本版本。

## 验证

- Windows MSVC（x86_64-pc-windows-msvc，Rust 1.85.1）与 WSL Debian：`cargo fmt --all --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --locked` **155 项通过（41 单元 + 113 集成 + 1 文档）**。
- 七个游戏示例 + 原 demo：`game_episode / game_beliefs / game_checkpoint / game_timeline / game_lifecycle / game_graph / game_consolidate` 通过；`RUSTDOCFLAGS=-D warnings cargo doc --no-deps --locked` 通过。
- Windows 上发布包 `cargo package --locked` 构建 / 验证与 `cargo publish --locked --registry crates-io --dry-run` 通过；CI 在发布提交与标签上为绿。
- 主要集成覆盖：时间有效期、视角 / 信念、生命周期、概念图、Episode 批量巩固、全量 checkpoint / 恢复事务 / 分支、知识损坏保护与只读 doctor 等。

## 已知边界

- 默认单写者、本地文件、明文 JSON；没有分布式 / 多写者 / 加密 / WAL，也没有百万级文档性能验证。
- 检索是 BM25 + 词袋哈希向量，不是语义 embedding；scope / holder 不是权限系统；没有嵌套信念或不确定度。
- 生命周期、巩固、关联都是**宿主显式调用**的策略，不跑后台定时任务：不自动推断重要度，不自动摘要或生成新事实，
  不自动确认冲突，不自动抽实体 / 关系或做关系类型推理，不动态提升 BM25 权重。
- 生命周期清理逐文档原子写盘，批量巩固逐条调用知识写入；进程 / I/O 失败可能已处理一部分，重试分别靠状态幂等与证据幂等，但都不是跨 Store 单一事务。
- 全量 checkpoint 是完整副本，没有增量去重 / 压缩 / 加密 / 合并 / rebase / 选择性回滚。
- 可信度字段与决策的 reversible / recoverable_via 声明由宿主如实填写；不是安全边界。CLI 与 API 都是本地进程内的单写者模型。

完整逐项变化、API 字段和所有加固见 [CHANGELOG](../CHANGELOG.md)；设计与不变量见 [DESIGN](DESIGN.md)。
