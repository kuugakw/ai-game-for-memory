# 设计说明（Rust 重写）

> 面向维护者。用户文档见 [文档索引](README.md)，项目概览见 [主页](../README.md)。
>
> 分支约定：`main` 是 Rust 实现，是唯一的开发主线；`prototype` 是冻结的 Python 原型，只作参考、不再更新。

## 1. 背景

`ai-game-for-memory` 最初是一个用 Python 标准库写成的**分层记忆原型**：临时流水、分类归档、
状态快照、本地 BM25 + 哈希向量检索、正反合决策审查、行为三态、有上界的上下文窗口。
它的设计方向被同作者的 DSH 插件 `dsh-ai-for-memory` 验证并大幅推进：插件在真实使用中补上了
来源治理、冲突闸门、结构化决策审查、RRF 检索、原子写入、锁、体检等大量工程与产品经验。

原型长期未更新。本次任务把它重构为**可发布、可嵌入、可维护的 Rust 记忆引擎**。

### 目标

- 面向**本地 / 离线 AI 应用与游戏**：单机 NPC、游戏服务器、离线 Agent、本地桌面 AI；
- 根库 crate + `agfm` CLI，以及独立的 `publish = false` 引擎桥 crate；纯文件 JSON / JSONL，零网络依赖，无数据库 / 无外部服务；
- 把原型已经验证的“分层”做扎实：崩溃安全、幂等、可恢复、可审计；
- 吸收插件**跨场景通用**的成熟经验，而不是复制插件架构；
- 有类型、有测试、有文档、可持续演进。

### 非目标（v0.1）

- 不做 DSH 插件、面板、会话隔离 / 授权、用户画像、技能库、MCP / HTTP 服务、NAS / Git 同步、
  SQLite 镜像 / SQL 查询、本地模型启动、会话日志修复、自动注入……
  这些都由 DSH 的宿主模型驱动；独立 crate 面对的是不同的宿主（游戏循环、离线应用）。
- 不做分布式存储、多写者并发、加密、生产级向量数据库；
- 不追求百万级文档性能。

## 2. 架构

```text
                          ┌──────────────── MemoryHub ────────────────┐
  stage_action/error/...  │ StagingLog（JSONL，按小时滚动，dedup_id）  │
        │                 │        │ process_archival（幂等路由）       │
        ▼                 │        ▼                                  │
  ┌──────────┐            │ ArchivalStore（分类 JSONL + START_MARKER）  │
  │ 上下文窗口 │◄───────────┤ ContextWindow（entries + token 估算）      │
  └──────────┘ 自动加入    │        │ create_snapshot / restore       │
                          │        ▼                                  │
  remember / search ──────► KnowledgeStore（docs JSON + 内存索引）    │
  graph_* / associate ────► GraphStore（概念 + 有类型关系 JSON）     │
  record / search_episode ► EpisodeStore（events JSON + BM25 索引）   │
  review_decision ────────► DecisionStore（reviews/<id>.json）       │
  behavior_* ─────────────► BehaviorStore（behaviors/ + transitions） │
  snapshot_* ─────────────► SnapshotStore（调用方 state + 上下文）   │
  memory_checkpoint_* ────► MemoryCheckpointStore（全量业务副本）    │
                          └───────────────────────────────────────────┘
```

上层入口不改变内核的存储所有权：

```text
        agfm CLI / 其它 Rust 调用方               引擎桥接层（C# / C++ / GDScript 等）
                    │                                      │ 显式 protocol_version 的 JSON
                    ▼                                      ▼
                 MemoryHub ───────────────┐   独立 bridge crate：EngineMemory（安全句柄 / 错误码）
                    │                     │              │ 只调用公开 GameMemory API
                    │  十个存储 / 查询组件  └──────────────┤
                    ▼                                    ▼
        文件：JSON / JSONL（单写者）                 GameMemory（游戏回合 + 认知账本）
                                                       ├─ 核心：角色 / 场景 / 时间 / 关系 / 承诺 / pending 写入
                                                       ├─ GameContinuityState：观察 / 摘要 / 历史 / 回执 / 遗忘
                                                       ├─ 阵营声望 / 地点；由 continuity 模块拥有
                                                       └─ game/state.json + Hub checkpoint 存档绑定
```

`GameMemory` 私有持有 `MemoryHub`；`EngineMemory` 位于 workspace 成员 `agfm-engine-bridge`，
只依赖 `ai-game-for-memory` 的公开外观，核心不依赖亦不导出 bridge，没有反向依赖或第二套存储。
根包默认启用 `game` feature，包含 `GameMemory`、回合与游戏存档；`default-features = false`
会从编译、公开导出和文档移除整个 `src/game`，仅供游戏层调用的 `pub(crate)` 预检 / 快照助手
也不再编译。bridge 显式声明需要 `game`。这给通用核心一个可验证的编译边界，但仍是同一发布包
内的可选模块，不是两个独立版本化 crate。
核心回合状态与 `GameContinuityState / PendingContinuity` 在 Rust 内是不同所有者，但为了让
`GAME_VERSION = 5` 的旧 JSON 无需迁移，附加账本仍用 `serde(flatten)` 写为原来的扁平字段。
这降低了新增认知字段对回合主结构的侵入，**没有**把 `game/state.json` 与 Hub 文件变成同一事务。
`SCHEMA_VERSION = 3` 约束 Hub 文件格式；跨语言入口目前只有 JSON 命令协议，没有 C ABI。
提交顺序由 `src/game/turn.rs` 的短生命周期 `TurnTransaction` 独占：提交门、按 pending 顺序写 Hub、
投影关系 / 账本、最后原子写回游戏状态；`GameMemory::commit_turn` 仅委托。该对象不拥有锁、磁盘
或新的持久状态，因此它收口的是职责和排序，不是把跨文件 saga 偷换成跨文件事务。

`GameStateStore` 拥有当前状态、`game/state.json` 路径、旧档兼容预算与一次性恢复报告，并独占
编码 / 预算检查 / 原子写；`GameMemory` 仍先在每个写入口检查 Hub 隔离门，再委托仓库。社交 API
（承诺、关系、派系、地点、历史）集中在 `src/game/social.rs` 的领域 `impl`，只通过
`GameMemory::write_state` 写盘，不直接接触 Hub、路径或第二写通道。`GameMemory` 的 Deref 仅为
兼容已有内部字段访问，不把状态仓库或 Domain 方法暴露成新的公开入口。

存档 / 读档与中断恢复由 `src/game/archive.rs` 的短生命周期 `GameArchive` 编排：它借用
`GameMemory`，顺序写恢复意图、创建 `__safety_*` 自动保护槽、调用 Hub checkpoint 恢复并写回
游戏快照；原子存档包仍经同一个对象进入托管负载分支。`GameMemory` 只保留公开入口与供内部调用
的薄桥接，不拥有这份恢复状态机。`GameArchive` 没有 `Drop` 提交、独立状态或第二锁，退出中断
仍由原有 `pending_load / pending_host_apply` 栅栏恢复。

快照 / 状态 / 宿主引用及关系态的取值范围校验由 `src/game/validation.rs` 的纯函数独占：只读
已构造值与请求，返回原 `MemoryError`，不写盘、不取锁、不碰 Hub 或 pending 缓冲。状态仓库、
回合提交、领域写入、存档和测试通过同一组 `pub(super)` 校验函数共享不变量，不再各自维护版本。

workspace 的两个包职责分离但发布节奏不同：根包 `ai-game-for-memory` 不依赖 bridge；bridge
`agfm-engine-bridge` 依赖根包路径与版本，当前 `publish = false`，待包含所需游戏 API 的核心版本
发布后再单独发版。根包的 `exclude = ["bridge"]` 防止桥接源码混入核心发布包。

`MemoryHub` 打开 workspace 时按固定顺序做：校验配置 → 创建目录 → 取独占文件锁 → 检查 / 写入
`meta.json`（`schema_version`）→ 初始化十个组件。组件之间不互相引用，编排只在 `MemoryHub` 层发生
（快照包含上下文、清上下文前打快照、归档消耗 staging 等）。
生命周期不是单独存储层：共享策略 / 状态类型在 `lifecycle.rs`，上下文优先级由 ContextWindow 使用，
知识 / Episode 字段在各自 JSON 中，`MemoryHub` 编排显式清理；它天然随全量 checkpoint 一起保存 / 恢复。
批量巩固同样不是新存储层：`Hub::consolidate_episodes` 读 Episode、按策略构造普通 RememberRequest，
经既有 remember_from_episode 写入知识证据；幂等状态就是成功关联的 Episode 证据，不需要额外账本。

源码模块：

| 文件 | 职责 |
|---|---|
| `src/hub.rs` | `MemoryHub` 编排、`stats`、`full_cleanup`、`clear_all` |
| `bridge/src/lib.rs` | 独立 crate 的 `EngineMemory` 安全句柄、带版本的 JSON 命令协议、错误码归一化；不直接拥有 Store |
| `src/game/mod.rs` | `GameMemory` 薄公开入口：角色 / 场景管理、显式回合缓冲、提交 / 存档 / 维护委托与状态摘要 |
| `src/game/archive.rs` | `GameArchive`：保存槽绑定、自动保护槽、读档 / 中断恢复、Hub 恢复与意图次序 |
| `src/game/validation.rs` | 纯游戏状态不变量：快照 / pending 投影、状态全集、关系态度、宿主引用 |
| `src/game/turn.rs` | `TurnTransaction`：提交门、顺序投影 / Hub 写入、应用 pending、最后写回 `state.json` |
| `src/game/store.rs` | `GameStateStore`：游戏状态、路径、序列化、体积 / pending 预算、恢复报告与原子写 |
| `src/game/social.rs` | 社交领域编排：承诺、关系、派系声望、地点与对应历史；无第二写通道 |
| `src/game/cognition.rs` | 认知共享有效视图、`run_state_batch`、叙事摘要、使用强度 / 触发、遗忘、审计、到期与事件入口 |
| `src/game/cognition/observation.rs` | 角色观察写入状态机：`observe / observe_many / retell_observation / retract_observation` 与只读查询 / 派生链；不直接写 Hub |
| `src/game/cognition/correction.rs` | Episode 事实性撤回 / 更正、替代 Episode 缓冲与引用它的 Active 摘要失效级联；复用父模块有效视图与回合写保护 |
| `src/game/continuity.rs` | `GameContinuityState / PendingContinuity` 的附加账本所有权；flatten 保持磁盘兼容 |
| `src/game/bundle.rs` | 原子宿主存档包：内容寻址负载、待应用栅栏与孤儿回收 |
| `src/game/model.rs` | 游戏层公共模型与 `GameSnapshot`（组合 continuity，对旧访问保留 Deref） |
| `src/game/overlay.rs` | pending 覆盖已提交值的纯合并规则（全局 / 按角色共用） |
| `src/game/prompt.rs` | `RecallBundle::render_prompt`：只读召回结果到有预算模型上下文的确定性投影；不召回、不写状态 |
| `src/game/recall.rs` | `GameMemory::recall_for`：按角色 scope / 场景 / 意图合并有效视图，生成候选、解释与排序；不写盘或提交回执 |
| `src/staging.rs` | 第一层：流水记录、滚动文件、崩溃尾巴修复、扫描 |
| `src/archival.rs` | 第二层：路由、幂等、START_MARKER、计数 |
| `src/snapshot.rs` | 第三层：快照 CRUD、名称 / 前缀解析、安全 ID |
| `src/checkpoint.rs` | 全量记忆检查点、完整性 manifest、时间线分支、恢复事务与崩溃恢复 |
| `src/knowledge.rs` | 知识卡片、治理闸门、内存索引、BM25 / 向量 / RRF 检索 |
| `src/episode.rs` | 游戏事件记忆：作用域 / 游戏时间过滤、BM25 检索、持久化与损坏保护 |
| `src/graph.rs` | 概念节点 / 有类型权重关系、稳定 ID、多跳联想与路径解释 |
| `src/lifecycle.rs` | 重要度 / 强化 / 衰减 / 软归档的共享策略、状态与报告类型 |
| `src/consolidation.rs` | Episode→知识批量巩固的策略、结果枚举与报告类型 |
| `src/decision.rs` | 决策请求 / 审查记录 / 结构闸门 / 审计统计 |
| `src/behavior.rs` | 行为三态与切换日志 |
| `src/context.rs` | 上下文窗口、截断、淘汰、持久化、旧格式读取 |
| `src/text.rs` | NFKC、CJK 单字 + bigram 分词、哈希向量、余弦、Jaccard、摘要 |
| `src/doctor.rs` | 只读扫描全部数据文件并报告损坏 |
| `src/lock.rs` | `fs4` 跨平台独占文件锁 |
| `src/util.rs` | 时间戳、去重哈希、文件名脱敏、原子写、JSONL 追加 / 尾部修复 |
| `src/config.rs` | 配置与校验 |
| `src/model.rs` | 公共枚举（serde 为 snake_case，`FromStr`/`Display` 与 CLI 共用） |
| `src/error.rs` | `MemoryError` |
| `src/main.rs` | `agfm` CLI（clap） |

## 3. 关键设计决策

### 3.1 JSON 是底座，索引是派生视图

知识以 `knowledge/<hashed_stem>.json` 为唯一事实来源；内存 BM25 / 向量索引在启动时重建、写入时
增量更新。即使索引实现变化 / 损坏，也不会反向污染 JSON。归档、快照、行为、决策同理都是人类可读 JSON。

文件名使用 `hashed_stem = 脱敏的 ASCII 前缀 + 原始 ID 的 8 位 SHA-256`，**总是带哈希**：
- 处理了 Windows / macOS 默认大小写不敏感文件系统下 `Foo` / `foo` 互相覆盖的问题；
- 8 位后缀仍有碰撞可能：知识 / 行为在写前核对目标路径已有归属 / 保护状态，碰撞返回 `Corrupt`，不静默覆盖；文件名长度升级需要兼容迁移，v0.2.1 保持 0.2.0 布局；
- 也处理了 `a/b`、`a:b` 等 ID 映射到同一文件名的问题；
- **长度有界（v0.3.2）**：`hashed_stem` 结果最多 250 字节（安全前缀最多 241 + `_` + 8 位哈希），加 `.json` 后不超过常见 255 字节单组件；`safe_stem` 最多 223 字节，给快照 `_YYYYMMDD_HHMMSS`、数值冲突序号与 `.json` 留余量。超长安全前缀截断并保留原始输入哈希；普通长度布局不变。这里只约束单个文件名，不保证完整路径低于旧 Windows `MAX_PATH`；
- 文件名不用于还原逻辑 ID，`doc_id` 永远以文档内容为准。

快照“最新”的排序键是 `(绝对秒, 纳秒, 同一名称族内冲突序号, id)`：有效文件用内嵌 RFC3339 的时区偏移换算绝对时刻并保留小数秒，不比较本地钟面字符串、不截断到秒、也不信文件 mtime。名称冲突序号只表示同一秒同名文件的创建次序，**不能压过真实时刻**；它只在真实时间相同或需要同族确定次序时参与（v0.3.2 修正旧 `(秒, 序号, 毫秒, id)` 让 `_2` 旧快照压过毫秒更晚的新快照）。

只有 ID 可用的损坏候选没有内嵌小数秒：用 ID 的本地日期时间映射到绝对秒，并以秒内最大纳秒占位；是否阻断当前最佳有效快照另按名称族判断——同一秒不同名称族视为可能更新（报 `Corrupt`，不静默回退）；同一名称族内较低冲突序号可确定为旧，不阻断较新的有效快照，较高序号视为可能更新。这样既不会靠不同族的序号假装先后，也不会因较旧坏文件阻断。

### 3.2 单写者 + 原子写 + 可诊断的坏行

- **独占**：打开 workspace 时对 `.agfm.lock` 调用 `try_lock_exclusive`。第二个 hub（同进程或跨进程）
  得到 `MemoryError::Locked`。锁由 OS 在进程崩溃时释放，锁文件保留（删除它会引入 inode 竞态）。
- **整文件状态**（meta、context、知识文档、快照、行为、决策审查）用 `write_atomic`：
  写同目录短临时名 `.agfm-tmp-{pid}-{counter}` → `sync_all` → rename 覆盖 →（Unix）fsync 父目录。
  v0.3.2 起临时名不拼接目标文件名：否则接近 255 字节上限的合法目标名会在临时写入阶段
  `ENAMETOOLONG`。PID + 进程内单调计数器负责同目录唯一性；最终名长度边界由 `safe_stem` / `hashed_stem` 控制。
- **只追加日志**（staging / archival / transitions）按行写并 flush。读取按字节切行：单行非法 UTF-8
  只记为该行损坏，不会让整个文件不可读；写入前 `repair_trailing_newline` 修复上一次崩溃留下的半行。
  重启后 staging 从已有文件字节行数恢复 `entry_index`，保证新 `dedup_id` 不撞旧 ID；写失败后关闭并
  丢弃行数缓存，下次重新修复尾部。`MemoryHub::stage` 随后写上下文失败时会截断回滚刚追加的 staging 行。
  v0.3.2 起 `StagingLog::close -> Result<()>` 不再吞 `flush` 错误：显式 `MemoryHub::close`、创建 / 恢复全量
  检查点、滚动换文件和 `clear_all` 都在继续前传播失败。失败句柄被丢弃，重试关闭幂等，后续写入从磁盘重开；
  `clear_all` 在尚未移动业务路径时清理空事务壳再返回关闭错误。
- 不把错误打印后吞掉：库返回 `Result`；读取时跳过坏行是可用性策略，`doctor()` 把跳过的每一处明确列出来。

边界：JSONL 追加没有逐条 fsync；一次归档跨多个分类文件不是全局原子事务，靠 per-category `dedup_id`
幂等重放收敛。状态与日志也不是数据库事务，而是在每个可恢复的 I/O 失败点做内存回滚或撤销刚写文件
（例如上下文、知识删除）。行为状态使用 `pending_transition` 写前意图：先原子写入“新状态 + pending”，
再追加带同一 `transition_id` 的日志，最后清除 pending；状态与日志之间任何位置中断，下一次打开都会
按日志中是否已有该 ID 来补写或清除，不重复、不静默丢失。`append_json_lines` 在写入 / flush 失败时
截断回原长度。这是“本地优先、进程崩溃安全”的务实取舍，而不是数据库级保证。

`MemoryHub::clear_all()` 是唯一跨 Store 的多文件事务，利用同盘 `rename` 的原子性实现：
把 staging / archival / snapshots / knowledge / episodes / relations / checkpoints / workflow 的业务数据与 `context_state.json`
依次移入 workspace 根下的 `.agfm-clear-tx/<tx>/backup`，清单先写 `preparing`，全部移走后再写
`committed`。提交前任一 rename 或清单写入失败都会把已移走的路径逆序移回；提交后清空内存视图、
重建空目录并删除备份。进程中途退出时，打开 workspace 会读取清单：`preparing` 全部回滚，
`committed` 则丢弃备份完成清理。读取清单只有确认 `NotFound` 才能认定尚未移动任何数据；
权限 / 共享冲突等元数据错误直接拒绝 open。回滚或已提交事务的备份删除失败也拒绝 open，
避免带着仍可被后续恢复回滚的事务接受新写入。`meta.json`、锁、事务目录外的文件不动。该事务只负责 `clear_all`；
跨分类归档仍是上述按 `dedup_id` 幂等收敛的追加模型。

### 3.3 Staging → Archival：幂等靠 dedup_id，不靠 marker

`dedup_id = sha256(相对 workspace 的来源文件路径 + "\n" + entry_index + "\n")[:40]`。
相对路径让整个目录搬家后 ID 不变。归档前加载目标分类已出现的所有 `dedup_id`（跳过 `START_MARKER`
与坏行）；整理时对每个目标分类只打开一次文件追加“marker + 本批条目”。`START_MARKER` 仅用于人 / 审计
观察批次范围，**不**参与去重判断。I/O 失败会清除该分类的内存缓存，下次从磁盘重读。

同一记录允许被显式归档到多个分类（各分类独立去重）；自动路由按 `CoarseType` 唯一映射到
`ArchiveCategory`；`unknown → action_logs`。`ui_maps`、`snapshots` 保留给显式归档。
`ArchivalStats.failed` 同时统计无法解析的坏行与缺少 `dedup_id` 的记录；任一 `failed > 0` 时
`full_cleanup` 不删除任何过期 staging 文件，避免把尚未归档或可人工抢救的坏行连同源文件一起删掉。

### 3.4 状态与知识分开

- **状态**：任意 JSON 对象 + 上下文，进快照，要的是**精确**恢复；不进入语义检索；
- **知识**：一条一句的文本卡片，可检索、可改写、有来源与确认状态；
- **过程**：staging / archival 是流水与档案，不是“事实”。

这条界线来自原型，也被插件继续证明：清理上下文前存快照、需要旧细节时按问题检索上下文；知识库只收
可审查的稳定结论。

### 3.5 知识治理：默认不信任模型自述，冲突先确认

> 本节的旧规则已被后续游戏线扩展：当前视角 / 有效期 / 证据 / 生命周期等权威说明见 §3.10–§3.13；这里保留治理动机，字段与冲突域以下文为准。

原型的知识只是 `text/category/vector`，谁写进去都一样。插件暴露的真实问题是：**模型自述不是事实**，
而且模型很容易用新说法悄悄覆盖旧事实。Rust 版因此：

- `RememberRequest::new(text, category)` 默认 `provenance=model, verified=false, source=unknown`；
  trust 权重 `verified=1.0`，未确认时 `user=0.95 > authored=0.85 > model=0.70`，作为最终得分乘数；
- 确认动作独立：`confirm_knowledge(doc_id)` 升为 `verified=true, provenance=user, source=user-confirmed`，
  `revision+1` 并写 `changes`。再次确认是幂等的；
- `remember` 对相同正文返回 `unchanged` 时不改元数据；显式更新走 `Hub::update_knowledge_metadata(doc_id, KnowledgeUpdate)`：
  可设置分类、scope、holder、有效期、重要度、pinned、状态、来源、provenance、verified、confidence、tags、concepts、evidence、外部向量，`None` 保持原值，
   `clear_confidence / clear_vector / tags([]) / evidence(vec![])` 清空可选值；有变化才 `revision+1`、
  记 `metadata_updated` 并重建分类 / 标签 / 向量索引，输入校验失败不改盘也不改内存。移入同视角 / 有效期槽位已有同文会被拒绝；移动视角或有效期后与既有条目有效期重叠且近似，也会按相似闸门拒绝。CLI 为 `knowledge update`；
- **冲突闸门**（同视角：category 精确 + scope / holder 规范化相同；有效期有交集；token 集合 Jaccard ≥ `conflict_threshold`，默认 0.55，对齐 `dsh-ai-for-memory` 的 `CONFLICT_FLOOR`）：
  - 显式 `doc_id` 已存在且文本不同 → 未 `confirm` 返回 `needs_confirmation`，不改盘；`confirm` 覆盖，
    旧正文进 `changes`，`revision+1`；已有 evidence 与本次证据去重合并（显式清空走 KnowledgeUpdate）；
  - 文本规范化（NFKC + 小写 + 压缩空白）后完全相同 → `unchanged`；
  - 相似但不同 → 未 `confirm` 返回 `needs_confirmation`；`confirm` 时若无显式新 `doc_id` 则更新那条相似条目，
    若显式给了新的 `doc_id` 则按调用方意图新建独立条目（避免“换个 ID 就绕过闸门”与“显式 ID 被悄悄改写”两个极端）；
  - 不同视角 / 有效期不重叠不算冲突；
- 被拦下的写入不留任何痕迹（不写待处理队列）；调用方根据返回的 `similarity / conflict_reason / doc` 决定；
- `needs_confirmation` 是正常返回而非 `Err`：它需要宿主的交互决策，不是技术失败。

完全相同判断位于阈值开关之外：`conflict_threshold = 0` 只关闭“相似但不相同”的拦截，不关闭重复写入的
幂等去重。`unchanged` 只比较正文，不会应用本次请求里的 `verified / source / tags / evidence` 等元数据
修改；升级确认状态可用 `confirm_knowledge`，其它元数据用 `update_knowledge_metadata` / `KnowledgeUpdate`。

局限：Jaccard 是词面集合相似度，可能把“A 杀了 B”和“B 杀了 A”当成相似（bag-of-words 的经典盲点），
也可能漏掉完全改写措辞的冲突。它的定位是提示人工确认，不是自动事实核验。`0` 可关闭相似文本拦截
（显式 `doc_id` 覆盖确认仍然生效）。

### 3.6 决策审查：从“理由长度”改为结构闸门

原型按 `len(thesis) / (len(thesis) + len(antithesis))` 与风险阈值决定批准与否；这等于奖励把理由写长。
DSH 插件已经因此把决策逻辑改成：**声称不可逆就拒绝；声称可逆必须说明恢复路径；信息不足就要求补信息**，
理由长度只留在审计里。Rust 版直接采用这个成熟结论：

| 顺序 | 条件 | 结论 | gate |
|---|---|---|---|
| 1 | `irreversible == Some(true)` | rejected（即使 low） | `irreversible` |
| 2 | `low`，或 `medium` 且 `review_high_risk_only` | approved, `reviewed=false` | `auto` |
| 3 | 缺正面或反面理由 | needs_more_info | `missing_sides` |
| 4 | `irreversible == None` | needs_more_info | `missing_irreversible` |
| 5 | 可逆但没给 `recoverable_via` | needs_more_info | `missing_recovery` |
| 6 | 可逆且有恢复路径 | approved, `reviewed=true` | `recoverable` |

审计里的 `thesis_weight / antithesis_weight / risk_adjusted_score / risk_multiplier` 保留（权重字段
`advisory_only=true`），可读但不再参与任何比较。测试专门验证“理由长短不改变结论”。

这仍不是安全边界：`risk_level` / `irreversible` 都是调用方声明。文档与 README 都明确写了这一点；
后续可做的是把“可逆且有快照”与实际快照存在性关联，而不是再发明一套可被写理由操纵的评分。

### 3.7 检索：BM25 + 哈希向量，用 RRF 融合

- **分词**：NFKC + 小写。ASCII / 其他字母文字按 alnum（内部可含 `.`）切词；CJK 片段产出全部单字 +
  相邻 bigram；标点切断片段。单字保证“猫”这类单字查询可命中，bigram 提升词组精度。索引
  正文 + tags + category。
- **BM25**：`idf = ln(max(1, N/(df+1))) + 1`，`k1=1.2, b=0.2`（v0.3.1 按参考实战的短记忆语料基线校准）；N / df 用全语料统计，分类过滤只作用于候选，
  让同一查询在不同过滤下排序稳定。
- **哈希向量**：128 维，`crc32(token) % 128` 累加 TF，L2 归一化。确定、跨进程稳定，**不是语义 embedding**。
  向量通道只给与查询共享至少一个 token 的哈希文档非零分，避免哈希碰撞把零共享词的文档拉进来。
- **hybrid**：不再对分数做 min-max 线性混合（对分数量纲 / 离群值敏感），改为 RRF：
`score = Σ weight / (10 + rank)`，BM25 权重 1.0，向量权重 `hybrid_vector_weight`（默认 0.1，128 维词袋哈希只作 tie-breaker）。
  只有进入某通道正分排名才拿该通道的贡献；权重为 0 时不建立向量排名，不返回零分向量命中。
- **trust**：最终得分乘文档 trust 权重；`bm25_rank / vector_rank` 仍报告通道内原始名次。
- **外部向量**：文档带 `vector` 则标记为 external；只有调用方提供 `query_vector` 时才参与向量通道。
  没有 `query_vector` 时外部向量文档不参与向量通道（避免把哈希查询向量和外部空间混算）。
  两套向量可以共存：一次查询只走其中一种空间。`query_vector` 必须非空且全部有限，并与每个参与比较的
  外部文档向量严格同维；`text::cosine` 不再截断比较不同长度向量，维度不一致返回 `InvalidInput`。
  写入端还要求整个知识库只使用一种外部向量维度，之后的 `remember` 若维度不同直接返回 `InvalidInput`。
- **摘要**：`snippet` 对整串做与索引相同的 NFKC + 小写来定位最长命中 token，再用原文前缀规范化后
  的字符数二分映射回原文位置（处理 `İ` 扩张、`e + ◌́ → é` 之类跨字符规范化），向前 1/3 窗口、
  向后取满 max 160 字符，两端加 `…`；
  完整正文照旧在 `text`。没有做长文档分块（列在后续方向）。

### 3.8 上下文窗口

- 条目结构化：`{timestamp, source, text, tokens, importance}`（v0.2 新增重要度，旧数据默认 3）；`text` 是已经格式化的 `[source] 原文`，所以快照恢复
  不需要重新拼装；
- `current_tokens` 严格定义为各条目 `estimate_tokens(entry.text + "\n")` 之和；`add` 的淘汰循环保证
  `current_tokens <= max_tokens`；单条超过整个窗口时先二分找最长可容纳前缀再加 `…[truncated]`；
- 淘汰按 `keep = max(1, floor(len * (1 - eviction_ratio)))`，按 `(importance, 原索引)` 升序选取要删的条目（低重要度先，同重要度最旧先），再重算 tokens；新条目若在本次淘汰中落败，`add` 返回 `Ok(false)` 并恢复到仅规范化旧窗口的状态，不留下为它清除旧条目的副作用；
- 每个变更都 `write_json_atomic`，写盘失败会把内存状态恢复到调用前（`add / clear / restore_*`）；
  `clear_context` 的快照逻辑在 Hub 层（组件不互相调用）：
  默认先 `create_snapshot("before_context_clear", …, include_context=true)` 再清空；
- 恢复快照的上下文是原样替换（包括空 → 清空）；它可能超过当前更小的 `max_tokens`，下一次 `add` 会先按新上限淘汰旧窗口；若只剩一条仍超限，则按上限截断它。之后正常添加 / 淘汰并保证最终 `current_tokens <= max_tokens`。
  极小但合法的 `context_eviction_ratio` 被浮点舍入成“一条都不淘汰”时，`evict_once` 会在多条时强制至少淘汰一条。
- `context_state.json` 兼容原型扁平文本：`{context_window, context_tokens}` → 按非空行转为条目、重算 tokens。

### 3.9 游戏事件记忆：知识之外保留“经历”

通用 RAG 的知识卡能回答“世界是什么样”，却不能单独回答“昨晚在酒馆谁答应过什么”。归档流水虽然
保存了原始过程，但没有面向游戏的查询模型；上下文窗口又会淘汰。因此游戏线新增独立的 `EpisodeStore`，
它不是知识卡的别名，也不自动从 staging 乱推断：宿主明确记录一条可检索剧情事件。

- **数据模型**：`episode_id / game_time / summary / kind / scope / participants / location /
  importance / tags / source / details / recorded_at`。`game_time` 是宿主定义的单调整数刻度，
  `recorded_at` 才是真实保存时钟；两者不混。`importance` 只接受 `1..=5`，默认 3。
- **只追加与失败边界**：一事件一个 JSON，原子写成功后才更新内存；显式 ID 已存在返回 `InvalidInput`，
  目标路径存在却没被加载返回 `Corrupt`，不覆盖损坏文件。`remove` 先删文件再删内存，并可按精确 ID
  清理取证后的损坏文件。启动时坏文件跳过；有效 JSON 但内嵌 ID 与文件名不匹配 / 同 ID 多文件时该 ID 整组失败关闭（不加载，`record/remove` 返回 `Corrupt`），`doctor()` 在 `episodes` 层报告；`clear_all` 纳入
  `episodes/` 的同一事务，提交后清空内存视图。
- **作用域不是 ACL**：`scope` 是调用方可选的分区标签（默认 `world`），过滤是规范化后的精确相等；
  它允许一个 workspace 分存多个存档 / NPC 视角，但库没有身份认证，不能阻止调用方查询别的 scope。
  把结果交给哪个 NPC 由宿主负责。知识卡片也有 `scope / holder` 视角（见 3.10），但同样只是过滤。
- **检索**：`search_episodes` 先按 scope、全部 participants、location、kind、闭区间 game_time、
  最低重要度过滤候选，再在 `summary + kind + participants + location + tags` 上做 BM25
（`k1=1.2, b=0.2`；N / df 用过滤后的候选语料）。非空查询无共同 token 返回空；空查询按游戏时间倒序
  浏览，重要度只是字段，不用来压过“最近发生”。返回 `{episode, score, snippet}`。
- **巩固为知识**：`remember_from_episode` 复用原知识闸门，只保证附上 `Evidence(kind="episode",
  reference=episode_id, at=recorded_at)`；不把事件自动升级为已确认事实。`unchanged` 时通过元数据
  更新补证据，保留已有证据，重复同一事件幂等。冲突被拦截时不写知识也不留下新证据。
- **边界**：没有后台自动保留 / 衰减 / 巩固调度；Episode 由显式生命周期策略归档 / 强化，知识有效期 / `as_of` 见 3.10，旧 `Snapshot` 不含 Episode，但 3.11 的全量 Memory checkpoint 会连同 Episode 一起保存 / 恢复。

### 3.10 知识作用域、角色信念与有效期：同一命题可以既是真相又是误信，也会随时代改变

- **作用域与认知归属**：`KnowledgeDoc.scope` 是作用域 / 存档分区（默认 `world`），`holder` 是认知归属
  （`None` = 客观事实，`Some("alice")` = Alice 相信的命题），`is_belief()` 只是后者是否为 `Some`。
  旧 JSON 缺字段时 serde 默认 `world` / `None`，因此 `ai-game-for-memory 0.1.2` 的卡片无需迁移。
  `verified` 只表示宿主确认过这张卡；确认过“Alice 相信 X”不等于 X 客观为真。
- **精确槽位是 `(category, scope, holder, perspective, valid_from, valid_until)`**：分类精确相同，`scope / holder`
  规范化后相同、完整嵌套视角链相同，有效期端点也相同才精确去重。
  `perspective` 是外 → 内的角色 ID 链（最多 8 层），`holder` 恒为最外层；单层链规范回空 perspective，
  与旧 holder 完全等价。它表达“Alice 认为 Bob 相信 X”，只属于 Alice 的视角，Bob 作为内层被提及
  不会获得读取权。`uncertainty` 是 Speculative / Uncertain / Probable / Confident 的宿主声明秩序，
  不是校准概率，不与 numeric confidence 互相换算，也不改 BM25 / trust 权重。类似相似冲突只比较同视角且有效期有交集的条目；
  不同时间段可以有互相矛盾的事实，不会让旧时代的相似文本阻断新时代写法。同样正文可以同时作为世界事实、
  Alice 的信念、Bob 的信念存在。默认 world/事实/无有效期沿用旧确定性 ID 种子；带视角或有效期的新条目
  把它们纳入自动 ID。0 阈值仍做同槽精确去重。
  生成 ID 在非默认视角间只是几乎不碰撞，真正唯一性由域内 canonical 去重保证。
- **`KnowledgeView` 只是过滤器**：`scopes` 是允许作用域并集，`holders` 是允许的最外层持有者并集，
  `None` 项表示客观事实。空集合是通配；`facts()` / `holder(name)` 是构造糖。可选 `perspectives`
  要求完整链精确匹配任一允许项，与 holders 同时生效（不是并集），不会借内层角色扩宽 holder。
  `RecallOptions::belief_perspective` 在 Character / World 原持有者与 scope 限制内继续按链收窄。
  `SearchOptions::view(view)`
  在候选过滤阶段筛选，向量维度校验 / BM25 语料级 IDF 仍按原规则；`list_knowledge_in_view` 使用同一谓词。
  不设置 view 的旧检索、`list_knowledge` 与按 ID 读取仍全局可见；库无身份认证，NPC 可见性由宿主选 view。
- **游戏内有效期**：`valid_from / valid_until: Option<i64>`，与 Episode 的 `game_time` 同尺度、两端均含，
  单位与起算由宿主定义；`None` 端无界，旧卡片缺字段自动无界。`is_valid_at(t)` / `overlaps_validity` 是
  简单闭区间谓词，`valid_from > valid_until` 是 `InvalidInput`。有效期是记录上的显式事实，不会自动过期或
  触发写入；同一正文在不同槽位可表示随时间变化的同一命题。
- **`as_of` 只是候选过滤**：`SearchOptions.as_of(Some(t))` 排除不在有效期内的知识；`list_knowledge_in_view_at`
  用同一谓词列历史视角。不设置时返回全部历史 / 未来文档，旧检索不变。`SearchHit` 带回有效期端点；
  有效期不进入 BM25 索引、不改变语料级 IDF，也不影响 Episode 的 `game_time` 查询和 checkpoint 的整库语义。
- **更新与覆盖的原子校验**：`KnowledgeUpdate` 可设置 `scope`、`holder`、`perspective`、`uncertainty`、`valid_from/valid_until` 及对应 clear；
  分类 / 作用域 / 持有者 / 有效期按最终目标状态一起检查，若目标槽已有另一条规范化同文知识，返回
  `InvalidInput` 且不改内存；反向有效期也原子拒绝。
  显式 `doc_id + confirm` 覆盖同样检查目标域冲突，堵住以前可绕过“域内同文唯一”的路径；目标视角取自
  本次 `RememberRequest`，未指定是 `world` / 事实 / 无界有效期，保留原视角与有效期必须在确认重试时重传。
  通用去重只比较同槽规范化正文；显式已有 ID 且规范正文相同仍返回 `unchanged` 并保留原文档，不应用元数据。
- **损坏文件保护**：加载时 JSON 无法解析、空 `doc_id`、文件名与规范 `doc_path(doc_id)` 不匹配或重复的路径
  不进入 `docs`，而是加入 `protected_paths`。`upsert_doc` 在写前拒绝这些路径（`Corrupt`），所以显式同 ID
  remember / 自动哈希路径碰撞 / 元数据移动都不能覆盖取证文件；其它正常知识仍可写。只有 `clear_all`
  删除文件并清空保护，或人工备份后修复 / 清理再重开才能恢复。
- **边界**：这是宿主显式声明的有限嵌套归属，不是多主体认知逻辑求解器；不做自动嵌套推理、
  信念传递、可能性界、自动置信度传播或校准、自动修正、ACL 或 scoped 写入权限。内层 ID 只是
  被归属的标签，不要求是已注册角色也没有认证效果。检索的冲突启发式仍是词面 Jaccard，
  “世界真相 vs 误信”的最终裁决与叙事效果由宿主负责。

### 3.11 全量记忆检查点与时间线分支：整份记忆的存档，不是 Git

- **为什么另建一层**：`SnapshotStore` 只保存调用方 JSON state 与可选上下文，恢复时不会还原知识、事件、
  归档、行为与决策。真正读档需要覆盖全部业务文件；为避免破坏已发布的普通快照 API / 目录，新层用
  `checkpoints/`、`create_memory_checkpoint / restore_memory_checkpoint` 等独立名称，旧快照语义不变。
- **完整边界**：`MEMORY_DATA_TARGETS` 包括 staging、archival、snapshots、knowledge、episodes、relations、
  workflow/behaviors、workflow/reviews、workflow/transitions.log、context_state.json。排除 checkpoints
  自己、meta、锁、clear / restore 事务目录。每个检查点是一个不可变完整副本，不做增量去重或压缩。
- **manifest 与诊断**：`manifest.json` 写 `format/version/checkpoint/files`，每个文件记录相对路径、大小、
  SHA-256。复制只允许固定业务路径之下的普通相对路径，拒绝符号链接逃逸；正式目录由隐藏临时目录 rename
  产生。`doctor` 的 `memory_checkpoints` 层核对 manifest 与每个副本摘要；损坏恢复在移动 live 前报 `Corrupt`。
- **分支**：注册表 `registry.json` 保存 `active_branch`、`next_sequence`、各分支头与分叉起点。
  默认 main。检查点记创建时分支、该分支上一头为 `parent_checkpoint_id`、全局 `sequence`；创建更新该
  分支头。恢复 `branch=None` 把目标所属分支头设回目标；`branch=Some(new)` 只接受尚未存在的名字，
  以目标为分叉起点创建新头。其它分支的检查点保持不动；恢复已有分支用该分支上的检查点目标即可。
  没有合并 / rebase / cherry-pick；删除拒绝仍是分支头或其它检查点父节点的 ID。
- **自动保护**：默认 `save_current=true` 先在原分支创建 `before-restore-<name>` 检查点，再恢复目标。
  自动保护检查点保留为目标分支上的一个非头节点；原分支头一般被保护点推进，若恢复同分支旧点则头回退到目标。
  可用 `save_current(false)` 关闭，但库不再为当前状态提供这次回退副本。
- **恢复事务**：`prepare` 把注册表旧字节备份、记录每个目标原有 / 不存在，按 manifest 校验并复制到
  `.agfm-restore-tx/<id>/incoming`；`install` 先把 live 业务路径 rename 到 `backup/`，再把 incoming
  rename 到 live；`LoadedStores::load` 在局部变量中构建全部新 Store（不先破坏旧内存），写计划好的
  注册表，写事务 `committed`，最后才替换 `MemoryHub` 字段并清备份。普通失败在 drop 新 Store 后回滚
  文件及注册表；旧 Store 仍可用，staging 虽曾 close 但会按需重开。若回滚也失败，旧内存不能继续
  接受写入：`MemoryHub` 被 poisoned，后续变更 API 返回错误，直到 drop 后重新 open 完成恢复。
  注册表备份原子写 + fsync，回滚前验证格式 / 版本；manifest 对无法 UTF-8 表示的路径保存原生编码。
- **中断恢复**：打开 workspace 在建 Store 前扫描恢复事务。`preparing` 用 manifest 的 `had_original`
  删除可能已安装的新文件并移回备份，恢复旧注册表；`committed` 只清备份并保留已安装的新状态。
  两类事务目录先用可失败的 `file_type()` 明确分类型，类型 / 权限 / 共享查询错误直接拒绝 open；
  清单读取只有确认 `NotFound` 才可按无清单处理，其他读取 / 清理失败也不跳过恢复。
  旧版 clear 事务仍独立恢复；两种事务都属于单写者串行操作，不会正常并发。
- **清空 / 统计**：`clear_all` 把 `checkpoints/` 与 `relations/` 也纳入原 rename 事务，提交后内存注册表回到空 main、概念图清空。
  `HubStats` 增加检查点数 / 分支数 / 活动分支 / 概念数 / 关系数，`CleanupReport` 增加检查点数 / 概念数 / 关系数；CLI `checkpoint`
  提供 create / list / restore / branches / delete。
- **边界**：单 workspace 内使用，不是迁移包或备份压缩格式；副本与源数据同样明文，包含完整副本空间成本；
  恢复会替换活动状态，没有选择性层回滚、跨分支合并或真实并发写入。

### 3.12 记忆生命周期：显式强化、可解释衰减与不破坏性归档

- **上下文先保重要内容**：`ContextEntry.importance: u8` 默认 3；`ContextWindow::add` 保持旧默认，
  `add_with_importance` / `Hub::add_to_context_with_importance` / `StageOptions::context_importance`
  显式设置 `1..=5`。超限仍按 `eviction_ratio` 决定淘汰多少条，但选择顺序改为
  `(importance, 原始索引)` 升序；同重要度先最旧，全默认时与原 FIFO 完全等价。保留条目的相对顺序不变，
  token 重算与原上界不变，旧 state / 快照缺字段按 3 载入并 clamp 到合法范围。非法重要度在 staging / context
  写前拒绝。它只是淘汰优先级，不拆分、压缩或摘要条目。
- **知识与 Episode 的持久字段**：`importance`（1..=5，默认 3）、`pinned`、`status: active|archived`、
  `reinforcement_count`、`last_reinforced_at: Option<i64>`（游戏内时间）。旧 JSON 缺字段默认合法值。
  `pinned` 只阻止自动软归档，显式 `remove` / `clear_all` 仍按原语义执行。`importance` 不改变已有 BM25
  IDF / 向量 / trust 打分；`SearchHit` 带回字段供宿主再排序；Episode 的旧 `min_importance` 仍过滤原始重要度。
- **强化是显式写入**：`reinforce_knowledge` / `reinforce_episode` 重要度 +1（封顶 5）、强化次数饱和 +1、
  锚点设为本次 `game_time`、状态恢复 Active；知识 `revision+1` 并追加 `reinforced` change。强化时间早于
  当前锚点原子拒绝。读取 / 搜索不暗中强化，是否算“再次接触”必须由宿主决定，避免检索改变记忆。
- **衰减只是计算**：锚点对知识是 `last_reinforced_at.or(valid_from)`，对 Episode 是
  `last_reinforced_at.unwrap_or(event.game_time)`。`steps = max(0, floor((game_time - anchor)/stale_after))`；
  有效重要度 = `max(1, importance - steps)`（用 i128 做差防溢出）。无锚点知识不自动衰减；重要度原字段
  从不因时间自动减少，报告只说明本次的 `effective_importance / decay_steps`。创建 / 成功覆盖采用请求的
  显式 `last_reinforced_at`，不会把 `valid_from` 复制进去；因此从未真实强化的条目在 `update_knowledge_metadata`
  修正 `valid_from` 后会动态改用新锚点，只有显式 `reinforce` 才把锚点固定为最近强化并递增强化次数。
  v0.8 及更早写入的 `last_reinforced_at` 可能已被旧实现实体化为旧 `valid_from`，无法与显式初始锚点区分，
  不自动迁移；上述动态修正只适用于升级后新写入 / 显式覆盖的条目。
- **策略与清理**：`LifecyclePolicy { stale_after > 0, archive_at_or_below: 0..=5, archive_expired }`；
  `archive_at_or_below=0` 关闭衰减归档。`apply_memory_lifecycle(game_time, policy)` 先验证策略，再对所有
  Active / 非 pinned 条目计算：知识 `valid_until < game_time` 且允许则 `expired`（优先于衰减，即便重要度 5）；
  否则 `steps>0 && threshold>0 && effective<=threshold` 则 `decayed`。Episode 只可能是 `decayed`。
  pinned 跳过并计入报告；已 Archived 不重复报告。库不按真实时间 / 后台线程自动触发。
- **软归档状态机**：自动 / `KnowledgeUpdate::archive()` 只把状态设为 Archived；知识 `revision+1` 并追加
  `lifecycle_expired` / `lifecycle_decayed` 或 `metadata_updated`；Episode 只写状态。文件、正文、证据与
  有效期都保留，`get_* / list_*` 与 checkpoint 仍包含。默认知识检索、Episode 检索、视角 as-of 列表跳过
  Archived；`include_archived(true)` 可查；`KnowledgeUpdate::activate()` / `reinforce_*` 可恢复 Active。
  过期知识在未清理前如果带 `as_of` 仍按有效期排除，但不带 `as_of` 默认检索仍可能看见 Active 过期条目——
  这是显式清理与时间过滤正交的结果。
- **边界**：`apply_memory_lifecycle` 是多次单文件原子写入，不是跨知识 / Episode 的单一事务；中途 I/O 失败
  可能已归档一部分，重试幂等。没有自动摘要 / 自动巩固、自动重要度推断、动态 BM25 重要度权重、后台调度、
  硬删除或 TTL 秒表。上下文有保留优先级但没有“reinforce 单条上下文”的独立 API。

### 3.13 知识关系图：显式概念、有类型边与可解释多跳联想

- **独立概念节点而不是只连文档**：概念有稳定 `concept_id / name / aliases / description / 时间戳`，
  `upsert_concept` 完整替换同 ID 内容并保留 `created_at`；别名按规范文本去重。知识卡片通过
  `KnowledgeDoc.concepts: Vec<String>` 引用概念（RememberRequest / KnowledgeUpdate 可设置，旧卡片缺省空），
  不把图关系塞进正文或 tags。未知引用只是无法遍历，不阻止知识写入；删除概念级联删关系但不改知识正文。
- **关系模型**：`Relation { relation_id, from, to, kind, weight, note, created_at, updated_at }`。
  `kind` 是宿主自定义非空标签，不把游戏领域穷举成固定枚举；`weight ∈ (0,1]` 默认 1。`from == to` 拒绝。
  两个端点必须是已存在概念（`NotFound`）。`relation_id = rel_<sha256(from\\nkind\\nto) 前24hex>`，
  同一三元组再次写入更新 weight / note 并保留 `created_at`，不会重复建边。边有语义方向（如 Alice holds key），
  但联想按关联遍历可双向走边。
- **持久化与一致性**：`relations/graph.json` 是单文件 `{format, version, concepts, relations}`；整图一次
  `write_json_atomic` 成功后替换内存，写失败不改。概念 / 关系均是公开 `BTreeMap` 对应的 JSON 对象。
  旧 workspace 无文件即空图；坏 JSON / 未知 format/version / 关系指向不存在概念在打开时返回 `Corrupt`，
  不静默当空图覆盖。`doctor` 的 `relations` 层另外核对概念 ID 一致 / 名称非空、关系端点 / 类型 / 权重。
- **种子匹配**：`associate(query, options)` 把 query 规范文本与每个概念的 ID / name / alias / description
  比较：完全相等 1.0；query 包含长度 ≥2 的完整词项 0.9；query 的 token 集合全部包含于词项 token 0.75。
  显式 `options.seeds` 分数 1.0；未知 ID 报 `NotFound`。文本匹配是词面和可控的，不做 embedding / LLM 扩展。
- **遍历与分数**：默认 `max_hops=2`（允许 1..=8）、`hop_decay=0.5 ∈ (0,1]`、`min_score=0.05 ∈ [0,1]`。
  从种子 `(score, depth=0)` 出发；每个前沿节点对允许的关系（空 kinds 即全部，按规范文本比较）向另一端走一步，
  `next = current_score × weight × hop_decay`，低于 min_score 剪枝；只有严格更高分才更新该概念最佳路径，
  因此环不会无限循环 / 降低已有路径。每个 `ConceptHit` 返回完整节点、四舍五入 4 位的 score、hops、最佳 path。
  这是 best-score frontier relaxation，不是枚举所有路径 / 最短边数搜索。
- **知识归并**：对每篇知识，只考虑它引用且已经到达的概念，取最高概念路径分作为文档 score，
  `matched_concepts` 按分数降序 / ID 升序列出所有命中。按 score 降序 / doc_id 升序，截到 `top_k`（默认10）。
  默认只跳过非 Active；仅显式设置 `as_of` 时再检查有效期（未设置时与 search 一样保留 Active 的历史 / 未来知识）。`include_archived` / `view(KnowledgeView)` 可调。
  概念图全局，view 只过滤最终知识，不是 ACL。结果 `{query, seed_concepts, concepts, knowledge}` 完整可解释。
- **系统整合**：`GraphStore` 是 MemoryHub 的第十个子系统；`MEMORY_DATA_TARGETS` 加入 `relations`，全量
  checkpoint / restore 天然覆盖概念与关系，`clear_all` 的 rename 事务包含并清空它们，`stats` 报告
  concepts / relations。CLI 提供 graph concept add/remove、concepts、relations、relate/unrelate、associate；
  remember / knowledge update 有 `--concept`，update 可 `--clear-concepts`。
- **边界**：没有自动实体 / 关系抽取、关系类型推理 / 规则闭包、负权重 / 抑制、向量或异构图上检索、
  多跳路径枚举 / 概率推理、跨 workspace 合并，也不直接返回 Episode。只给显式图和显式 knowledge 引用做
  有界、可解释的关联候选发现。

### 3.14 批量巩固：原文、显式策略、证据幂等与不绕过确认

- **定位**：`consolidate_episodes(&ConsolidationPolicy)` 是宿主显式触发的一批 `remember_from_episode`，
  不做 LLM / 模板摘要、事实推断或自动关系抽取；知识正文逐字使用 Episode 原摘要。默认产出仍是
  `verified=false / provenance=model`，不会因为“重要”自动升格为已确认事实。成功关联不删除 Episode。
- **策略**：`min_importance`（1..=5，默认4）、非空 `category`、可选固定 `scope`（None 沿用 episode.scope）、
  可选 `episode_kinds`（规范比较，空即全部）、闭区间 `from/to_game_time`、`max_items>0`（默认20）、
  `include_archived`（默认false）。`validate` 在任何写入前执行；范围反向、空分类 / kind / scope、非法重要度、
  0 配额都返回 `InvalidInput`。
- **扫描顺序与过滤**：`episodes.list(None)` 已是游戏时间 / 记录时间 / ID 升序；先排除 Archived（除非 opt-in），
  再排除不满足重要度 / kind / 时间的。满足策略后，若已有任意知识（含 Archived，归档不因 active Episode 自动复活）的证据 `kind=="episode"` 且
  `reference==episode_id`，计 `already_linked` 并完全跳过，不占本次尝试额度。其余最多尝试 `max_items`
  条，超出计 `deferred_by_limit`；因此每次成功关联后下次会继续后面的候选，冲突或分批不会饿死批次。
- **RememberRequest 映射**：文字 = `episode.summary`，category = policy.category，scope = policy.scope
  或 episode.scope，importance / pinned 沿用 Episode，tags 复制，`last_reinforced_at =
  episode.last_reinforced_at.unwrap_or(episode.game_time)`，`source = "episode:<id>"`。因此巩固所得知识
  会随来源 Episode 的同一游戏时间锚点衰减，而不是永久 Active；命中已有知识时仍按 remember 规则保留其原锚点。
  若被复用的已有知识原本没有生命周期锚点（例如旧版遗留的巩固产物），补证据不会凭空赋锚点，它仍不自动衰减。
  经 `remember_from_episode` 自动补 `{kind:"episode", reference:id, at:episode.recorded_at}`。
  默认 `confirm=false`；结果 Created / Updated / Unchanged / NeedsConfirmation 分别映射为
  `ConsolidationOutcome::{Created, Updated, LinkedExisting, NeedsConfirmation}`。
- **幂等 / 去重**：同文新 Episode 会走 Existing doc 的 Unchanged 分支，`remember_from_episode` 把新证据补到
  同一知识（LinkedExisting），不会重复创建；若冲突，无写入、无证据。成功路径方法还核对返回文档确有该
  evidence，否则返回 `Corrupt`。持久证据是唯一“已巩固”状态：重启后 `already_linked` 相同，重试不会再次
  创建。一次调用可能部分成功，某条 I/O 失败后已写的保持完整，重试跳过它们继续剩余项。
- **冲突闸门**：自动巩固从不设置 `confirm=true`。相似 / 数值冲突只返回 needs_confirmation + similarity /
  conflict_reason + 既有冲突 doc_id（若可得）；不改正文、不附证据、不创建新知识。宿主显式调用
  `remember_from_episode(..., confirm(true))` 或人工合并后，确认改写会保留旧证据并去重合并新证据，因此旧 Episode 仍为 already_linked、新 Episode 也完成关联。注意相似 / 显式覆盖的其它请求元数据会按本次请求写回，证据是合并而非替换。
  未处理冲突每次运行都会再次出现并占一次尝试额度（报告可观测）。
- **报告与 CLI**：报告计 scanned / skipped_archived / skipped_by_policy / already_linked / deferred_by_limit /
  created / linked_existing / updated / needs_confirmation，并只列实际尝试的 items。`updated` 为既有语义预留，
  正常自动路径不确认覆盖。CLI `consolidate <category>` 输出同结构 JSON，needs_confirmation>0 时退出码3。
- **边界**：没有后台调度 / 模型摘要 / 事实推断 / 自动确认 / 自动建概念边 / Episode 硬删除；没有跨知识
  批量事务。修改 category / scope 不会重新巩固已有证据的 Episode；策略决定未来候选的基础知识字段。

### 3.15 游戏接入层 `GameMemory`

`MemoryHub` 是存储 / 检索内核，0.3 在其上增加私有持有 Hub 的 `GameMemory`，解决游戏循环里四个跨层问题：
谁可见、当前该想起什么、一个回合何时提交、读游戏存档时记忆和角色状态是否一起回滚。0.4 把“谁通过什么渠道
知道、何时被触发想起、长线剧情如何收束、关系 / 承诺为何改变”补成游戏认知层；事件仍只有一份，新增的是
角色对它的观察与使用记录，不把记忆层扩成任务 / 库存 / 战斗状态机。

- **角色与可见性**：持久 `ActorProfile { actor_id, display_name, accessible_scopes }`；actor ID 必须规范唯一
  （小写 / NFKC / 单空格），注册时默认授予 `world` 与 `actor:<id>`，`grant_scope / revoke_scope` 管理
  `group:party` 等但保留 `actor:*` 私有 scope 不可授予。当前默认 `RecallMode::Character` 下，`recall_for`
  的知识只取 `holder=actor` 的信念，Episode 只按该角色 Active 观察，承诺按 owner / counterparty / known_to，
  关系取 `from == actor` 的出边。显式 `RecallOptions::world` 才使用 v0.4 的 scope / holder=None 客观事实 /
  observed-only Episode 视图。`GameMemory` 不暴露 `&mut MemoryHub`，但调用方传 actor_id、宿主仍能读
  workspace 文件；这是 API 约束，不做身份认证，不是进程安全边界。
- **角色观察（0.4）**：`Observation` 独立于 Episode，字段为 actor / episode / channel
  （Witnessed / Heard / Read / Inferred）/ source_actor / source_note / confidence / learned_at /
  status（Active / Retracted）/ 回合。`observe` 校验已注册来源、**来源不能是自我**、置信度 [0,1]、
  `事件时间 <= learned_at <= 当前回合时间`、Episode 已提交或本回合更早缓冲；不复制事件。`retract_observation`
  保留记录并标 Retracted，重复撤回幂等；同 ID 不复用。同一 `(actor, episode)` 只允许一条 Active 观察，
  多来源合并进 source_note 或先撤回再建；v0.4.0 遗留的重复 Active 按渠道（亲历 > 读到 > 听说 > 推断）、
  置信度、获知时间、ID 的固定优先级选一条，不依赖 map 迭代偶然顺序。
  v0.5 默认 `RecallMode::Character`：Episode 只按 Active 观察可见，Knowledge 只取 holder=actor 的信念，
  承诺按 owner / counterparty / known_to，摘要按 visible_to；`RecallOptions::world` 才保留 v0.4 的
  **scope OR Active 观察** 与客观事实视图。事实级角色信念用 `remember_belief` 写 holder=actor 的
  私有 Knowledge 卡。`retract_episode / correct_episode` 做事实性撤回 / 更正：旧事件不再召回、保留审计，
  Active 观察自动撤回、引用它的 Active 摘要自动失效；替代事件需要宿主重新 observe。
  已生效更正的重试先于 replacement 的 ID 唯一性检查：目标、原因、replacement ID 与规范化稳定内容相同则
  幂等返回原 `EpisodeCorrection`；省略 replacement ID 的重试使用既有 `superseded_by` 匹配，不再生成新 ID。
  不同原因 / 目标 / 内容（含 importance）拒绝；GameMemory 不暴露 Episode 强化，已提交的替换内容在该层保持稳定。
- **场景 / 意图 / 可解释召回**：`Scene` 是记忆层当前场景（名称、地点、在场角色），`set_scene` 校验参与者已注册。
  `recall_for` 用有效时间 / 回合：有 pending 时取 `pending.game_time / turn_id`，否则取 current；Character 的知识只按
  holder=actor；World 才对知识按该时间
  + 有效期并以 holder 过滤，先多取 4× 候选以允许角色使用强度重排；
  Episode 排除未来时刻，按 scope 取回全部原始命中（不能用 max*3 预截断，否则会丢掉被 boost 的条目），
  再加主动观察独有的 Episode（observed-only 自建词面匹配也包含 participants），按同地点 +15%、角色亲历 +10%、在场者相关 +5%、渠道权重 × 置信度、
  角色使用强度 ×(1+0.08×strength) 加权（查询非空乘 BM25，空查询按游戏时间 / 重要度 / 强度 / 因果序号浏览）。
  `Planning` 在 `max_commitments` 内优先可访问 Open 承诺并按到期优先；其他意图用查询词过滤承诺；`Auto`
  固定等同 Dialogue，不自动推断。`RecallExplanation { id, source, reason }` 只有 `id / source` 是结构化字段；
  `reason` 是面向人的非稳定解释文本，其中可能包含 scope / holder / 得分 / 加权 / 观察来源 / 使用强度 / 到期 /
  步骤进度 / 关系原因。`RecallBundle` 原始条目提供业务字段与各自命中分，但不保证可还原全部加权分量。`RecallBundle` 另带
  `observations`（Episode→该角色最佳 Active 观察）与 `summaries`。pending 的承诺 / 关系 / 观察 / 摘要 /
  使用记录 / 回执 / 更正 / 遗忘叠进有效视图，discard 全部回滚；尚未写 Hub 的知识 / Episode 仍只在 commit 后可见。
- **触发式召回与使用强度（0.4）**：`recall_for` 只读；`trigger_recall(trigger, cue, due_window, options)`
  按游戏事件补默认线索 / 意图并写 `(actor, RecallSource, memory_id)` 的 `MemoryUsage { recall_count,
  used_count, ignored_count, last_recalled_turn, last_recalled_game_time }`。strength =
  `ln(1+recall_count+2*used_count) × 0.5^(回合年龄/8) × clamp(1+0.15*used-0.10*ignored,0.25,4)`，只影响排序，
  不改生命周期重要度。使用记录在 pending 内累计、commit 应用、discard 回滚；没有 pending 时直接写当前。
  `TriggerRecallRequest.id` 绑定同 actor / 同规范化请求的幂等回执，重放不增加计数；同键异请求拒绝。
  `record_memory_feedback(Used/Ignored)` 单独记录实际使用；`forget_memory_for_actor / restore` 是显式角色级隐藏，
  v0.5 不做自动后台批量遗忘。
  `ActionFailure` 默认 Reflection，`CommitmentDue` 默认 Planning，其他 Dialogue；SceneEnter 无 cue 时用当前
  场景地点 / 名称。触发同时返回可见的到期 Open 承诺（`due_at <= 有效时间+window`）与未完成 / 受阻步骤提醒；
  `due_commitments / due_commitment_steps / trigger_recall` 都用 pending 有效时间与承诺叠加；提醒是显式查询，不后台调度。
- **叙事摘要（0.4）**：`StorySummary { kind Chapter/Quest/Session/Arc, title, summary, scope, episode_ids,
  importance, tags, valid_from/valid_until, status Active/Invalidated, superseded_by,
  invalidation_reason, revision, created/updated turn/game_time }`。证据至少一条且必须已提交或本回合
  更早缓冲；同 Active ID 修订 revision+1；失效原因必填、替代须为 Active 且不能自指、失效后不能同 ID 复活；
  有效时间窗只决定 `is_effective(now)` / 召回可见性，不自动改状态。v0.5 新增 visible_to：留空按 scope 推导；
  每个读者需能经 scope 或 Active 观察看到每条证据，防止 world 摘要泄漏私有 Episode。Character 只召回读者含
  自己的摘要；`story_summary_history` 保存每次修订的不可变快照（v0.4 旧摘要首次再修订先补录旧版）。
  摘要文本由宿主提供，库不验证文本是否由证据逻辑蕴含。
- **模型上下文**：`render_prompt` 先输出角色、场景、时间、“有限所知不是全知、信念可能错误”的规则；
  holder=None 且 `verified=false` 标“未确认陈述（不等于客观事实）”，verified=true 才标“已确认的客观事实”；
  `holder 的信念` 始终标可能不可靠。Episode 有 Active 观察时标渠道 / 来源 / 置信度，否则按 participants
  区分“亲历”与“可访问事件记录”；承诺带步骤进度，关系带最近原因，摘要带修订 / 证据 / 有效时间。
  按意图决定五类资料顺序（Planning 先承诺；Reflection 先摘要、经历）；在 `estimate_tokens` 启发式预算下
  整条纳入或跳过，不截断正文，返回 included/omitted IDs。
  这不是模型真实 tokenizer，也不防提示注入（记忆文本仍来自游戏内容）。
- **显式回合**：`game/state.json` 持久当前快照 + `pending` + `saves` + `pending_load`。`begin_turn(game_time)`
  要求时间不回退且无另一 pending；`record_episode` 拒绝晚于当前回合的 game_time；`remember` / `record_episode`
  先预检 Hub 规则、补稳定 ID，然后只写 pending。缓冲预检还包括向量维度、同回合哈希碰撞 / 文件名占用。
  `remember` 的隐式相似确认（confirm=true 且无 doc_id）不允许缓冲，必须显式给冲突 doc_id；同一回合不允许
  重复知识 / Episode ID 或同一知识多条写入。`commit_turn` 在写 `commit_started=true` **之前**按 pending
  顺序投影知识集合，检查只有前序新增 / 覆盖后才出现的同槽同文冲突（如两条 confirm 都改成同一段话）；失败时
  尚未写 Hub，可安全 discard。`discard_turn` 仅在 `commit_started=false` 时安全；通过投影后才把
  `commit_started=true` 写盘。此后 pending 冻结：所有缓冲写入口（含会改使用记录的反馈 / 新触发）
  拒绝继续追加或修改；只有 `commit_turn` 重试可推进，已存在回执的只读幂等重放除外。
  `commit_turn` 顺序调用幂等 Hub Remember / Episode 写入，报告逐条 outcome；
  `Remember` 自动 ID 重试得到 Unchanged、显式确认重试同文得到 Unchanged / 已写文本、Episode 得到
  AlreadyPresent；观察 / 摘要 / 关系与承诺历史 / 使用记录 / 事件回执 / 关系 / 承诺 / 回合 / 时间最后随
  pending 清除原子写到 `game/state.json`。Hub 写入中途 I/O
  失败后 pending 保留且禁止丢弃，重试到收敛；这不是跨 Hub 与 game 文件的单一事务，而是可重放的幂等恢复。
  0.4 的新写 API（observe / retract / set_story_summary / invalidate / 步骤 / context / ingest_event）全部
  走同一 pending；引用本回合更早的 Episode 允许，未来 / 未知证据拒绝。`ingest_event` 的 key + 原始
  Episode 请求 SHA-256 绑定，同键同正文幂等返回回执（已提交时无需新回合），同键不同正文明确拒绝；父事件
  必须已存在或本回合更早缓冲；`sequence` 只用于同分 / 同游戏时间的召回排序。游戏层自动 ID 由域 + turn +
  game_time + nonce 的 SHA-256 前 16 hex 确定生成，便于相同输入重放，不把随机 checkpoint 名算作叙事数据。
- **游戏存档**：`save_game` 先要求无 pending，再创建 MemoryHub 全量 checkpoint（名称 `game-save:<id>:...`），
  把角色、scope 授予、场景、关系、承诺 / 步骤、观察、摘要、两类只追加历史、使用记录、事件回执与
  turn / game_time 的 `GameSnapshot` 与 checkpoint ID 一起存到保存槽。
  `load_game` 先把当前完整状态自动保存为可整体读回的 `__safety_*` 槽（普通 list_saves 不列，list_all_saves
  可见；返回 safety_save_id / safety_checkpoint），写 `pending_load` 意图，再调用 Hub restore（save_current=false），
  成功后原子替换当前游戏快照并清意图；中途退出时 `open` 重放同一 checkpoint 恢复并继续写快照。
  只有 restore 同步返回错误且 Hub 未被 poisoned、错误也不是“回滚也失败 / 事务保留”时，才能确认
  Hub 已回滚旧数据并清意图；poisoned 是结构化判据，错误文本只是兼容补充。结果不明时保留意图，
  后续读档 / 管理操作继续失败，不能被 `write_state_unchecked` 清掉。确认 / 删除 / 元数据纠错不在本版高层范围，宿主要谨慎。
  读旧档可丢掉未保存的记忆 / 承诺 / 关系，但 `saves` 表保留（其它槽仍可读取），`active_save_id` 记录最近读取。
- **承诺 / 关系 / 整理**：`Commitment` 是 Open/Fulfilled/Broken/Cancelled/Expired 的显式状态，
  owner / counterparty 需注册且可访问 scope，made/due 是游戏时间；`Relationship` 为 from→to 三维态度，
  trust/affinity ∈ [-1,1]、fear ∈ [0,1]，adjust 后钳制，remove 真正删除且同回合之后 adjust 以中性起算；
  Open 承诺有有序 `steps`（description / condition / optional / due_at / Pending-Done-Skipped-Blocked /
  note），`add_commitment_step / update_commitment_step` 仅对 Open 生效；步骤全完成不会自动把承诺置
  Fulfilled。`update_commitment` 新增 reason，`set_commitment_status_with_reason` 记录状态原因；每个
  Created / Updated / StatusChanged / StepChanged 追加 `CommitmentEvent`。关系新增 `set_relationship_with_context /
  adjust_relationship_with_context / remove_relationship_with_context`，上下文可带 reason 和已存在 Episode；
  每次变化在 `RelationshipEvent` 保存 before / after / kind，当前 `Relationship.last_reason` 供提示显示。
  `maintain` 无 pending 时先在 `game/state.json` 持久化 `pending_maintenance`，固定原回合 / 游戏时间 /
  完整策略，再调用 Hub apply_lifecycle、可选 consolidate，并把 due 已过的 Open 承诺标 Expired（也追加
  StatusChanged 历史）后清除意图。核心操作失败或两者之间中断时，`open` 或重试 `maintain` 继续同一幂等
  意图，不按重试时另传的新策略整理；其它入口自动恢复或明确拒绝。自动恢复报告由
  `take_maintenance_recovery_report()` 一次性取走。无后台线程、不自动判违约、不自动由事件改关系。
  `due_commitments / due_commitment_steps` 与 trigger 的 reminders 都是显式计算，窗口含边界，步骤提醒只含
  Pending / Blocked。角色 / scope / set_scene 是立即写盘的管理操作，不在回合缓冲里，有 pending 时拒绝修改。
  `host_confirm_knowledge` 是独立可信宿主 / 人类 / GM 入口，写 provenance=user，绝不能作为 NPC / 模型工具；
  角色信念不靠确认证明为真。
- **整合边界**：`game/` 不属于 `MEMORY_DATA_TARGETS` / `clear_all` / doctor；GameMemory 通过保存槽自己
  保存 / 恢复它，底层 Hub 的 checkpoint 不会捕获游戏层状态。普通 `MemoryHub::open / with_config`
  发现 `game/state.json` 时在加载或修改前以 `Config` 拒绝接管；只有包内 `with_config_for_game` 供
  `GameMemory` 使用，从入口上避免普通 Hub 清理 / 恢复游戏工作区的核心半边真相。`doctor` 目前只诊断 Hub
  数据；已经手工以普通 Hub 改写的旧工作区不在检测范围。合法 game pending 在 open 时保留，需显式
  commit/discard（若 commit_started 只能提交到成功）。`GAME_VERSION` v0.5 为 3、v0.7 为 4，当前未发布版本为
  `GAME_VERSION = 5`；旧 v1 / v2 / v3 / v4 状态缺新字段按 empty / 默认步骤加载后写回 v5；
  Hub 的 `SCHEMA_VERSION = 3`；重开时校验 current / 保存槽并把 pending
  投影为提交后快照再校验（观察置信度 / 摘要证据 / 状态 / 读者 / 有效替代 / 修订历史 / 历史时间 / 使用与反馈 /
  回执 / 更正 / 遗忘 / 公开立场 / 阵营声望 / 地点连接 / 转述链 / 宿主状态引用），并校验持久维护意图的回合 /
  时间 / 策略且不得与 pending 回合 / 读档 / 宿主待应用意图并存；同时检查 Active 摘要不得带替代、失效摘要替代必须存在。v0.5 的
  `settle_commitment` 要求 Fulfilled / Broken 有 Episode 证据并写承诺历史；`audit_game_memory` 只读检查
  world 事实未转信念、过期 Open 承诺、孤立观察 / 无证据结算等。摘要 / 观察 / 关系原因 / 步骤提醒都要求宿主或 GM 明确写入，
  不自动从对话抽取；v0.6 / v0.7 的双态度、阵营声望、地点图、转述来源链与冷启动遗忘约束见 §3.15.1–§3.15.2，已不再只有私下数值态度。

### 3.15.1 v0.6 游戏生活层：双态度、阵营声望、地点图与按角色遗忘

- **公开与私下是两套状态，不是两个模型推断**：同一 `from → to` 记录同时保存私下 `attitude`
  与可缺省 `public_attitude`；`RelationshipEvent.channel` 标明操作针对哪套状态，撤回分别写各自
  `Removed`。公开 / 私下都只是宿主声明的数值，不自动传播、不推导阵营立场。
- **阵营声望是角色持有的评价**：阵营成员列表与 `(actor, faction) → value` 声望分开存储；Character
  提示只带所属阵营与该角色自己持有的评价，不把其他角色私下评价视为已知。阵营 / 声望不自动随
  关系或事件变化。
- **地点图只做显式拓扑**：节点 + 无向非负整数边；`shortest_location_distance` 用 Dijkstra，
  不连通的节点为 `None`，`nearby_locations` 按 `(距离, ID)` 排序。不是坐标系统、场景切换器或
  宿主世界地图，重开校验边对称 / 端点存在 / 无自环。
- **自动遗忘策略也是显式的**：`ActorForgettingPolicy` 按角色使用记录强度、年龄与来源过滤，
  `preview_*` 只读，apply 在 pending 写 `ActorMemorySuppression`；不删共享存储，commit 持久、
  discard 回滚。`.unrecalled_min_age_turns` 仅扩展从未触发 Episode 召回的旧 Active 观察，不把
  从未使用的知识 / 承诺 / 摘要 / 关系纳入冷启动；没有后台定时器或自动重建。

### 3.15.2 v0.7：转述来源链、失效生命周期与冷启动遗忘

- **转述是有来源链的显式观察，不是自动谣言模拟**：`retell_observation` 从 Active 来源观察新建
  听者的观察，沿用同一 Episode，记录 `derived_from_observation_id / hop_count / origin_actor_id`，
  默认 Heard、置信度每手乘 0.8。仍受唯一 Active 约束；来源或整条祖先链撤回 / 缺失、事件更正后拒绝继续转述，
  已撤回 / 更正事件也拒绝重新 `observe`。重开校验手数连续、父 actor / Episode / 根源与时间一致；直接观察的根源只能是自己或旧缺省。
  `commit_turn` 在写 Hub 前先按重开同一规则校验提交后的投影，避免把不一致 pending 成功提交成无法重开的状态。
- **撤回向转述后代传播**：`retract_observation(id)` 遍历所有传递后代（即使中间已经被撤回），
  把仍 Active 的一并撤回，原因记“来源观察 … 已撤回”；幂等重试可修复旧 v0.7 数据残留，审计遍历完整祖先链并报告
  `derived_observation_source_inactive`。已经形成的转述链保留用于追溯，不再从默认召回可见。
  关系证据同样拒绝已更正 Episode；若存量关系史的事件证据之后失效，审计给 `relationship_evidence_corrected`。
- **摘要历史记录失效，不只记录正文改写**：显式失效与 Episode 级联失效追加相同 revision 的
  Invalidated 快照；升级前缺快照的失效版本在读取历史时补出。旧无历史数据只能保留当前正文 /
  证据 / 失效原因，不能伪造已丢失的旧状态元数据；召回仍对每位读者重新检查 scope 与 Active 证据，
  审计提示 `summary_evidence_unavailable_to_reader`。
- **冷启动候选与使用记录候选分开输出**：旧 `preview_actor_forgetting` 保持使用记录语义；
  `preview_actor_forgetting_candidates` 可附带 `strength=None / last_recalled_turn=None` 的冷启动
  观察候选。apply 统一写同一种 suppression，因此 restore / discard / 跨进程重开语义不变。
- **宿主状态引用不是跨存储事务**：`HostStateRef { state_id, revision, digest? }` 只作为保存槽的
  附属元数据；普通 save / 自动保护槽不继承旧绑定，覆盖槽时旧引用一起清除。读档报告把它原样
  回给宿主供核对；中断后 `open / with_config` 自动续完的读档通过 `take_recovery_report()` 提供同一报告
  （新格式含原安全槽；旧格式缺该字段时为 None），不会静默丢掉目标宿主引用。安全槽的持久化 `host_state` 必须为 None。库不读取宿主文件、
  不定义 digest 算法、不能保证两个文件一起提交或回滚；
  `host_state=None` 只代表未绑定，不代表任何宿主状态都匹配。

### 3.15.3 v0.8：恢复隔离与资源边界

- **失败后不再可用**：恢复 / 清空事务在“主操作失败且回滚失败”时保留磁盘事务并把 `MemoryHub`
  poisoned；所有公开变更入口先检查隔离状态，防止错误返回后的新写入被下一次 open 延迟回滚删除。
  `GameMemory` 的普通 / 无损预算路径写 `game/state.json` 前也检查 Hub 隔离状态，避免管理操作
  或失败读档清理只改上层状态而绕过下层拒绝。这不是自动修复；用户必须丢弃实例、重新打开让恢复完成。
- **召回 fail-closed**：`best_observation` 验证整条祖先链存在且 Active；审计仍报告遗留异常，
  但修复前不参与 Character 召回或摘要证据可见性。转述撤回级联仍负责修复旧残留。
- **结果级幂等**：摘要失效与承诺结算在已完成后只有完整结果相同才幂等返回；不同原因 / 证据 /
  替代明确失败。已失效摘要的 pending 新值也参与判断，不能借旧 committed 状态绕过。
- **有界写放大**：`GameMemory` 每次写回前将完整状态序列化为待写字节并检查 32 MiB 上限，
  另限制 pending 变化条目 1024；新增长超出在写盘前返回 `InvalidInput`。旧版已超限文件会
  按原大小 / 条目数获得只减不增的兼容预算，可 discard / commit 自救但不能继续增长。它覆盖模型可驱动的缓冲路径，
  但仍不是通用输入配额系统：Hub 直接调用、单字段长度、大量已提交节点与文件数没有同等硬上限。
- **维护中的时间库**：`chrono` 被 RustSec 标为 unmaintained，改用无已知公告且 MSRV 1.85
  的 `jiff 1.1.1`。持久化时间使用 UTC RFC3339 绝对时刻；本地时区只用于生成人类本地日期字段，
  绝对时刻仍准确。`util` 的时间类型属于
  公开 API，故下一版按 0.x semver 使用 0.8.0。

### 3.15.4 v0.8：从 1 个到十几个 NPC 的读取 / 写入路径

- **不按全世界克隆**：Character 召回原先先 `effective_*()` 克隆全部 observations /
  relationships / commitments / summaries / usage / suppressions / receipts，再 filter 成一个人；
  十几个 NPC 的稠密关系与观察让单次查询也复制 O(N²) 条记录。现在按目标角色构造视图（**减少深拷贝与分配，不是消除全局扫描**；过滤仍可能遍历整张 observation / relationship / usage 表）：
  observations 只取自己的观察及转述祖先闭包（祖先可能是别人，仍必须检查 Active）；关系只取
  `from=actor` 的出去边；承诺 / 摘要 / 声望 / 遗忘 / 使用强度先按同一可见性规则筛选再克隆；
  回执只生成 episode→seq，不复制 payload hash / parent IDs 等检索无关字段。
- **写路径同样按角色**：`trigger_recall` 的触发回执按 ID 查 pending→committed，使用强度只克隆
  该角色；`due_commitments*` 只看该角色的可见承诺；普通 `observe` 的重复 / 更正检查只扫描该
  角色观察；反馈、遗忘 / 恢复与遗忘预览不再复制所有角色的使用强度 / 遗忘表。
- **批量写摊薄**：`trigger_recalls` 与 `observe_many` 在内存顺序叠加同一回合的请求，成功只在
  最后做一次 `write_state`（一次完整 JSON 序列化、fsync、rename）；错误恢复调用前
  `GameStateFile` 快照，磁盘保持旧值。`trigger_recalls` 的幂等基于同一有效回执，批内后项
  能看到前项。上限 256 个请求，防止宿主把无限批次长期留在内存；它不自动提交回合，也不与
  Hub 的 checkpoint 写合成事务。单次 `trigger_recall` / `observe` 保持原 API 和逐次持久性。
- **批量合并规则集中**：`game/overlay.rs` 的通用 upsert / delete-overlay 同时服务全局和按角色
  过滤的按值合并表（观察、承诺、摘要、使用强度、遗忘、关系、阵营声望），pending 覆盖、删除
  后 upsert、过滤排除替换项在同一处测试；召回只调用按角色版本，验证 / 审计继续用全局版本。
  单 key 查找（触发回执、更正存在性、观察祖先）保留专用借用查询；事件回执序号表也刻意使用
  引用，避免为了共用 helper 深拷贝 payload。关系读取与 overlay / commit 统一为 upsert 胜 delete。
- **批量事务编排集中**：两个批量入口共用 `run_state_batch`，直接接收 `ExactSizeIterator` 驱动
  请求，预算、批前快照、失败恢复与最后单次写盘不再由调用方手传数量并补 `expect`。
  `StateWriteMode::{Immediate, Deferred}` 取代裸布尔参数；以后增加批量写入口应复用该编排名
  而不是复制回滚代码。
- **不承诺的扩展**：存储仍是单个 state.json，已提交条目和关系数量继续随世界规模增长；
  每位 NPC 已知的事件仍要参与该角色的召回候选排序，只是不再复制其他无关角色的成对数据。
  commit / save 仍是整状态与全量 checkpoint。探针只验证相对趋势和回归对照，不替代目标
  硬件上的容量规划；真正超大规模需要分片 / 增量存储，超出当前本地单写者设计。

### 3.15.5 v0.8.1 后（未发布）：自包含原子存档包

- **为什么不把宿主字节写进 `state.json`**：宿主世界可能远大于记忆状态，而且每
  `commit_turn` 都重写整张表会让保存成本进入热路径。`save_game_bundle` 把原始字节作为
  独立、不可变、内容寻址的负载文件；`state.json` 在 `HostStateRef` 之外保存私有托管来源
  标记，并用 `digest=SHA-256(payload)` 指向它。`GAME_VERSION` 从 4 升为 **5**：旧二进制
  默认忽略不认识的私有字段，若不升版会静默丢弃托管来源 / 待宿主应用意图，甚至清理仍在用
  的负载。v1 / v2 / v3 / v4 旧槽缺标记按非托管槽兼容加载并写回 v5。
- **提交顺序**：先写 `host_payloads/<sha256>.bin` 的临时文件、`sync_all`、原子改名；已存在
  同内容文件直接复用，已存在不同内容则返回 `Corrupt`，不覆盖可能的唯一副本。之后创建
  MemoryHub checkpoint，最后用 `GameMemory::write_state` 的原子替换提交保存槽指针。
  指针是最小提交点：提交前退出只留下孤儿负载 / 孤儿 checkpoint，原槽、原 active 状态和
  原宿主负载不变；提交后槽同时可达完整记忆与完整负载。下次 `open` 在锁内尽力删除没有被
  任何槽引用的 64 位小写十六进制 `.bin` 普通文件与本库 `.agfm-tmp-<pid>-<counter>`
  临时文件；同内容的多个槽共享一份，不误删仍引用项，不碰未知文件或符号链接，单个孤儿
  被占用不会阻塞打开。该目录不参与 MemoryHub checkpoint / `clear_all` / doctor。
- **读取顺序与宿主确认**：`load_game_bundle` 只接受带私有托管来源标记的槽（所以旧
  `save_game_with_host_state` 即使恰好使用 64 位 SHA-256 也仍是外部引用），读取完整字节
  并重算摘要；只有通过后才调用普通读档。最终状态提交同时持久化
  `pending_host_apply=host_state`，从提交前直到宿主应用成功之间任一时刻中断都能恢复：
  `pending_load.requires_host_apply` 让 open 的恢复收尾把待应用项写进最终状态；正常返回后
  该项已在状态中。存在待应用项时，公共 `&mut self` 入口在副作用前返回 `InvalidInput`：
  回合缓冲经 `pending_turn_for_mutation`，管理操作经 `ensure_admin_operation_allowed`，
  `commit_turn / maintain / host_confirm_knowledge / record_memory_feedback` 与批量/
  trigger 入口另有前置门禁；不能等 Hub 已修改或最后 `write_state` 才拒绝。
  因此缺失或篡改在执行安全槽保存、Hub 恢复或写 pending_load 前失败，UI 仍停留在旧状态。
  成功返回 `GameBundleLoadReport`，其中既有 `game` 报告，也有核验后的原始 `host_payload`。
  宿主完成 `pending_host_payload()` 的核验读取、把字节幂等应用到自身状态后调用
  `acknowledge_host_applied()`，才清除标记并继续。若宿主在应用后、确认前崩溃，重启会看到
  同一持久化待应用项（不是只存在内存中的恢复报告），重复应用同一字节后确认即可。普通
  `load_game` 拒绝托管包槽，防止绕过。库无法撤销一个已经完成的宿主应用，故“把字节写入
  宿主文件”仍由宿主采用临时文件替换 / 幂等加载；旧 `save_game_with_host_state` 的外部
  文件不在保护范围，其 `host_payload()` 返回 `None`。
- **预算与信任**：负载不计入 `MAX_GAME_STATE_BYTES` / pending 条目预算，不压缩、不加密、
  不计算业务真伪；可信宿主控制其大小和内容。资源风险是累计磁盘占用与读取时整块字节的
  内存峰值，不假装它是恶意输入隔离。该协议只保证一个工作区内已复制负载与记忆槽的可见
  一致性和摘要核验，不是跨目录文件系统的通用分布式事务。

### 3.15.6 v0.8.1 后（未发布）：结构化事件角色与直接因果

- **强类型但不强迫**：`EpisodeRole` 是有限的常用角色枚举（Actor / Patient / Target /
  Beneficiary / Witness），`EpisodeParticipantRole` 是参与者 ID + 角色；不与自由文本摘要或
  `details` 混用。`EpisodeRequest::role` 自动并入 `participants`，写入与重开按同一规范化
  去除首尾空白 / 重复；普通 `participants` 仍可没有角色。`participant_roles` 与 `caused_by`
  都缺省为空，旧 Episode JSON / pending EpisodeRequest 直接可读（两字段 serde default 且空值不重写），无 GAME_VERSION 变化。因为旧二进制会忽略并丢弃这些已持久字段，Hub `SCHEMA_VERSION` 从 2 升为 **3**：旧 Episode / pending 仍可读，旧二进制拒绝新 workspace，避免强化 / 生命周期 / 提交静默去边。
- **只记直接边，不造因果**：`caused_by` 是当前事件显式声明的直接前置 ID。游戏层在写入
  pending 前要求前置已提交或本回合更早缓冲，拒绝空 / 重复 / 自引用 / 未知 ID；由于只能
  指向已先存在的事件，API 产生的边天然向后且无环。底层 `EpisodeStore` 不做存在性检查，
  支持独立导入；它仍检查形状与自引用。`recall_for` 不因这些字段改变 BM25 打分，只在命中
  Episode 中完整返回结构；角色 / 因果标签是宿主声明，不是真值。
- **旧因果回执迁移的读时兼容**：v0.7/v0.8.1 的幂等父边只在 `EventReceipt.parent_event_ids`。
  新 `EventIngestRequest` 接受内联 `EpisodeRequest.caused_by`：旧字段单给时回填新 Episode，
  新字段单给时回填旧回执字段，双给必须一致；幂等哈希绑定回填后的有效正文，并兼容旧版
  “只给 parent_event_ids、Episode 无内联 causes”的哈希，因此旧形状 / 新内联 / 双给同一有效
  正文可互相重放，其余正文差异仍拒绝。旧已提交或 pending Episode 没有内建边时，
  `episode_causality` / pending 邻接与 `recall_for` 读取投影从既有回执补出父边（pending 提交前
  也已覆盖），不重写旧
  文件；直接访问底层 `EpisodeStore` 仍读到旧字段空值。被删除 Episode 的幂等回执不会删除，
  但目标存在性先于回执回退检查，结果也会过滤到仍存活的已提交 / 当前 pending 集合，死回执
  不能复活 ID。`outcome_episode_ids` 额外扫描当前
  pending 与保留的全部 Episode / 回执，仅返回直接反向边并按 ID 排序，不返回传递闭包 /
  推断边，可能包含归档 / 撤回 / 更正保留的历史。
- **查询与过滤**：`GameMemory::episode_causality` 对单条事件给前置与结果邻接；id 空 /
  不存在分别 `InvalidInput / NotFound`。`EpisodeSearchOptions::participant_roles` 要求每条
  指派都精确匹配（可与普通 participants / scope / 时间 / 类型并用）；搜索仍先用原有候选
  过滤，无倒排索引。代价是一次全表回执 / 事件扫描与克隆，面向任务分支的少量事件查询，
  不冒充大型因果图数据库或自动叙事理解。

### 3.15.7 v0.8.1 后（未发布）：引擎无关安全句柄与长回合保留基准

- **边界选择**：核心和独立 bridge 包都保持安全 Rust，不引入 `unsafe` / cdylib，也不复制业务逻辑。`EngineMemory` 位于单向依赖核心的 `agfm-engine-bridge`，不占核心发布包或依赖图；宿主语言桥（C# / C++ / GDScript 等）把版本化 JSON 请求转交 `execute_json`，Rust 可调用类型化 `execute`。这是可嵌入的命令句柄协议，不是目标引擎插件，不声称已提供 C ABI、内部线程安全或异步消息泵。
- **统一错误、命令与版本边界**：`EngineCommand` 内部标签 `op`（snake_case），`EngineReply` 内部标签 `kind`；所有响应包为 `protocol_version + ok + Option<result> + Option<error>`。线协议当前为 `ENGINE_PROTOCOL_VERSION = 1`；外部请求必须带同值 `protocol_version`，`encode_command` 是规范编码器。缺失字段为 `invalid_command`、其他版本为 `unsupported_protocol_version`，都在反序列化 / 执行业务命令前拒绝；错误响应也回报当前版本，解析器核验它。`EngineError.code` 稳定映射 `MemoryError`，`message` 仅日志。坏 JSON / 未知命令 / 缺参数都变成 `invalid_command`，未提交失败不会由适配层偷偷提交或丢弃；类型化方法返回 `Result<_, EngineError>` 且不经过线格式。协议只镜像闭环所需操作，高级 API 仍以原生 Rust 为准。
- **原样透传存档状态机**：命令 `save` 调 `save_game_bundle`，`load` 调 `load_game_bundle` 返回记忆报告与已核验宿主字节，`pending_host_payload` / `acknowledge_host_applied` 共用底层持久栅栏。协议确认必须带完整 `expected HostStateRef { state_id, revision, digest }`，而不是裸确认：无待应用时同引用可幂等重放；若新一次加载已有不同待应用引用，迟到旧确认返回 `invalid_input` 且不清栅栏。引擎在待应用时尝试推进同样得到 `invalid_input`，跨句柄重开仍如此。协议不把宿主应用原子化，也不把字节丢进日志；严格 `parse_envelope` 只把成功信封的 result 作为 Ok。JSON 数组传字节（0..255）是互操作折中，桥接层可为真实存档另行做二进制分帧；无新压缩 / 加密 / 远端传输。
- **确定性保留基准**：`examples/retention_benchmark.rs` 接受 rounds / seed（至少 3 回合），首回合写最早知识锚点、嵌套归因锚点与 Episode 锚点，并用 Alice Witnessed Active 观察让三类锚点都能以默认 Character 模式验证；其后随机唯一词写入新知识，每 3 回合一条随机 Episode、每 5 回合另一嵌套链。约 10 个中途检查点外，保证半程重开一次并在最终状态关闭重开后再跑最后检查，`reopens >= 2` 纳入 passed，丢失返回非零。输出样本 p50 / p95 / max、工作区字节与写入计数。固定种子使回归可重复，但不等于统计分布；默认 720 回合只是较长冒烟，更长的目标引擎测量仍应由宿主完成。无自动衰减 / 后台巩固，因此该基准不是遗忘曲线、吞吐或 SLA。

### 3.16 错误与体检

- `MemoryError`：`Io / Json / Config / InvalidInput / Locked / NotFound / Corrupt / UnsupportedFormat`；
- 读路径对坏行宽容（可用性），体检对坏行严格（可诊断性）；两者配合而不是互相替代；
- `meta.json` 必须匹配 `format` 且含合法整数 `schema_version`；大于当前支持值直接拒绝打开（不拿旧规则写新格式），
  缺失或类型错误按 `Corrupt` 拒绝。当前未发布为版本 3：v0.2.0 的版本 2 增加 episodes、relations 概念图、知识视角、生命周期字段与 checkpoints；v3 防止旧二进制重写 Episode 时静默丢失结构化角色 / 因果字段。版本 1 / 2 仍可打开，所有 Store
  成功加载后把标记原子升级为 3，此后不支持版本 3 的旧二进制会拒绝打开，避免它忽略事件层 / 因果字段或用旧的
  `clear_all` 漏删事件；
- `diagnose_workspace(path)` 是独立只读的体检入口：不构造 `MemoryHub`、不取独占锁、不创建目录或文件。
  它会对已存在的 `.agfm.lock` 取共享锁并持有到扫描结束，因此活跃写者不能同时追加；若独占锁已被写者持有，
  返回 `DoctorReport { healthy:false, busy:true, checked_files:0, issues:[workspace/请稍后重试] }`，
  不会把正在写入的尾行误报为损坏。没有锁文件（未初始化或旧 workspace）时仍按只读策略扫描。
  该无锁分支保持只读、不创建文件，因此与并发首次 `open` 之间存在无法协调的窗口；诊断可能看到
  追加中的尾行，写者稳定后重试即可。这是只读诊断的已知边界，不是损坏结论。
  如果外部删除或替换了稳定写者的锁文件，doctor 也走无锁分支，无法仅凭 `busy=false` 排除仍在
  持有旧 inode 锁的写者；这是受信单写者宿主的锁文件前提，不是应在运行中清理的临时文件。
  `MemoryHub::doctor()` 已持有独占锁，直接执行同一个扫描函数，不会与自己的锁冲突。
  因此 `meta.json` / `context_state.json` 损坏时 CLI 仍能得到报告并以 2 退出；目录或目录项读取失败也进入
  issues，不会被当成空目录。`busy=true` 不是数据损坏，写者关闭后重试即可。

## 4. 不变量

1. 同一 workspace 同时只有一个 `MemoryHub`；锁在 drop 时释放。各上层 Store 的构造器是 crate 内部可见，
   外部只能通过 `MemoryHub` 访问；删除快照、清空等写方法都要求 `&mut self`。
2. `context.current_tokens == sum(entry.tokens)` 且 `<= max_tokens`（恢复超大历史快照后的下一次 add 前例外）。
3. 每次 staging `append` 成功才推进 `entry_index`；`dedup_id` 在 workspace 搬迁后不变。
4. 归档对 `(category, dedup_id)` 幂等：重复 `process_archival` 不新增 `ARCHIVE_ENTRY`。
5. 知识文档的 `doc_id` 与文件名解耦；`changes` 只追加；覆盖 / 确认会让 `revision` 严格递增。
6. 任何 `needs_confirmation` 返回都不修改磁盘。
7. 决策审查的 `audit.advisory_only == true`，结论只由结构字段决定。
8. 所有 `snapshot_id` / `doc_id` 等不受信任字符串都不能逃出各自目录（`safe_stem` / `hashed_stem` /
   `is_safe_snapshot_id`）。
9. 空文本、空分类、非法枚举、越界 confidence、空或非有限向量、维度不一致的查询向量等一律
   `MemoryError::InvalidInput` / `Config`，不静默降级。
10. Episode 每个 `episode_id` 只对应一条记录：写入成功才入索引，显式 ID 与损坏路径都不覆盖；
    删除与 `clear_all` 提交后索引 / 内存不留已删事件的命中。
11. 知识视角规范化后为 `(category, scope, holder)`；精确槽位还包括 `(valid_from, valid_until)`。
    同一槽内规范化同文只能有一条，显式 ID 覆盖和元数据移动视角 / 有效期都不能制造重复；
    不同视角或不同有效期端点的相同命题互不覆盖，相似冲突只检查有效期有交集的同视角条目。
12. 检查点一经原子 rename 发布就不可变，manifest 的 SHA-256 与数据对应；恢复前必须完整校验并准备
    incoming，`committed` 之前中断必须回滚 live 和分支注册表，之后中断必须保留新状态；分支头 / 父链
    引用的检查点不能删除；`clear_all` 提交后不能留下旧检查点或旧分支头。
13. 知识有效期两端均含，反向端点必须原子拒绝；未设置 `as_of` 不删除 / 过滤历史，设置后只筛候选。
    无法正常加载或文件名与 `doc_id` 不匹配的知识文件受写保护，任何 remember / update / confirm
    都不能静默覆盖，只有显式清空或人工修复后重开才能解除。
14. 上下文超限先淘汰更低重要度，再淘汰同重要度中更旧者；合法重要度只能是 1..=5。生命周期清理
    只软归档 Active 且非 pinned 的条目，不删除文件、不改写衰减后的重要度；pinned 跳过，强化时间不能
    早于锚点，强化解除归档并刷新锚点；无效策略不得改动任何状态。
15. 概念 ID 与关系 `(from, kind, to)` 稳定；关系端点必须存在、无自环、kind 非空、weight ∈ (0,1]。
    删除概念级联删除相关关系但不改写知识引用。图联想最多 `max_hops` 跳，分数按边权和每跳衰减相乘、
    只保留更优路径，不无限遍历环；默认输出只包含 Active / 有效期内的知识。

## 5. 借鉴自 DSH 插件 vs 刻意不搬

| 主题 | 插件里的形态 | Rust 版的处理 |
|---|---|---|
| 模型自述默认未确认 | provenance / verified / 面板确认 | 完整保留，成为知识卡片字段与 trust 权重 |
| 冲突 / 更新闸门 | 相似度 + 数值 / URL / 开关变化检测、conflicts 审计 | 简化为同 `(category, scope, holder)` Jaccard + 显式 doc_id 覆盖确认；不做数值 / URL 差异检测（游戏事实多为文本）；被拦下的写入不写审计队列（返回给调用方） |
| 决策审查 | 长度比例 → 结构化 reversible / recoverable_via | 直接采用结构闸门；未加“用户明确授权”等绕过口子 |
| RRF 融合 | BM25 + 向量 + 时间序通道 | 只保留 BM25 + 向量两通道；时间序 / 追问补词等对话特性不做 |
| 长文档切块、渐进披露、缓存 | 为万级知识库优化 | v0.1 全量内存索引 + 摘要片段；无 LRU / chunk 评分 |
| 重要性 + TTL + 使用追踪 | 插件面板 / 自动流程驱动 | 部分实现：`importance`、`pinned`、显式强化、按游戏时间计算的衰减、知识过期与不破坏性软归档；不按真实时间 TTL 自动调度，不自动推断重要度，不自动摘要 / 巩固，也不把重要度混入 BM25 打分 |
| 知识关系图 | 概念 + 8 种关系 + 多跳 | 显式概念节点与知识引用；保留插件的关系类型思想但 `kind` 由宿主自定义，边带权重；做有界、带每跳衰减与路径解释的最佳分数联想，不自动抽边 / 不做图推理 / 向量图检索 |
| 对话隔离 / 共享 / ACL | 插件核心场景 | 知识有 `scope / holder` + `KnowledgeView` 联合候选视角，Episode 有 scope；两者都是宿主负责的标签 / 过滤，不是权限系统。硬隔离仍可用独立 workspace；身份认证、授权未做；有限嵌套 perspective / uncertainty 只是未发布的显式归属与语气标签，不是自动认知推理或校准概率 |
| 面板 / MCP / HTTP / SQLite / 本地模型 / 同步 / 修复 | DSH 平台能力 | 全部不做 |
| 细节经验 | 大小写文件名冲突、索引去重、标签 / 分类入索引、内容归一化、删除不留幽灵命中、路径脱敏、原子写、锁、体检、“模型自述”测试 | 全部吸收并写入测试 |

## 6. 测试策略

- 单元测试贴着实现（63）：分词 / NFKC / 向量 / 余弦 / Jaccard / 摘要；`safe_stem` / `hashed_stem`（含长 ID 的字节边界、Windows 设备名）/ `dedup_id` /
   `estimate_tokens`；原子写、短临时名、换行修复；staging 滚动与恢复（用注入的时间 `append_at` 验证跨小时）与 `close_with` 注入 flush 失败；上下文
  截断与旧格式；枚举 ↔ 字符串；trust 权重；审计统计；`clear_all` 未提交回滚、已提交清理恢复与无清单事务壳清理；
  检查点恢复事务在提交前崩溃会回滚 live 与注册表，提交后重开会保留新状态并清理事务。
- 0.8.1 恢复 / 语义加固：`GameMemory` 注入 poisoned Hub 后普通 / 管理 / 读档写入均拒绝且 `game/state.json`
  与 `pending_load` 不变；中断 commit 重开后的 `commit_started` 回合拒绝新 remember、反馈与新触发并最终可重试成功；
  `sha256_hex` 用空串 / `abc` 标准答案向量验证 0.11 API 迁移；clear 无清单事务壳 open 时清理。
- 集成测试只走公共 API（202）：每个子场景一个临时 workspace；重现原型修复过的所有问题，并覆盖新增的
  provenance / 冲突闸门 / 结构化决策 / 报告与退出码；`tests/regressions.rs` 用“把目标路径换成目录”
  等可移植方式注入保存 / 删除 / 日志追加失败，验证内存回滚、staging 补偿、坏行阻断清理、UTF-8 截断恢复、
  行为 pending 在两种中断窗口后的恢复、只读 doctor、向量维度校验、摘要规范化与快照绝对时刻 / 毫秒 /
  时区偏移排序、旧新损坏候选处理；
  还包括清空失败时自动快照回滚、同批重复 dedup 只归档一次、决策 ID 的 64 位格式检查、元数据更新 API 的
  设置 / 清空 / 无变化 / 非法输入、CLI `knowledge update`、活跃写者下独立 doctor 的 busy 状态；
  `tests/episodes.rs` 覆盖 Episode 回查 / 持久化 / 损坏保护 / 清空事务 / 知识证据巩固；
  `tests/knowledge_scopes.rs` 覆盖旧卡片缺省、跨视角同文与相似文本隔离、各持有者独立信念、
  `KnowledgeView` 联合候选、视角元数据更新 / 非法目标域原子回滚，以及显式覆盖的同文唯一性回归。
  `tests/knowledge_temporal.rs` 覆盖闭区间边界、`as_of` 与视角历史列表、旧文档无界缺省、同正文不同
  时间槽并存、非重叠相似事实、元数据移动 / 显式覆盖的槽位冲突与反向区间原子拒绝；
  `tests/knowledge_resilience.rs` 覆盖损坏知识不被同 ID 覆写、其它知识仍可写、`clear_all` 后重建。
  `tests/memory_lifecycle.rs` 覆盖低重要度上下文先淘汰 / 高重要度保留 / 同重要度仍最旧优先、
  StageOptions 重要度原子校验、知识 / Episode 衰减周期与有效重要度、pinned 跳过、过期归档、
  默认检索隐藏 Archived / include_archived 可见、强化升级 / 锚点重置 / 解除归档 / 时间回退拒绝、
  重启持久化与手动 archive / activate；CLI 测试覆盖 lifecycle、reinforce 与生命周期 flags。
  `tests/knowledge_graph.rs` 覆盖概念 upsert / 别名去重 / 关系稳定 ID 更新与校验、删除概念级联边、
  知识 concepts 字段与元数据替换、持久化 / clear_all、别名与显式种子多跳分数 / 路径 / 双向遍历、
  relation-kind / min_score / max_hops / top_k、as_of / view / include_archived 过滤、损坏图 doctor 层；
  CLI 测试覆盖 graph concept / relate / unrelate / associate 与知识概念引用 flags。
  `tests/episode_consolidation.rs` 覆盖重要度 / kind / 时间范围策略、非法策略原子拒绝、原摘要 / 作用域 /
  重要度 / tags / source / 证据映射、同文复用并累积证据、max_items 分批进度、重启后幂等、相似冲突只报告
  needs_confirmation、宿主显式 confirm 后才更新、Archived opt-in；CLI 覆盖 consolidate JSON 报告与退出码3。
  `tests/audit_regressions.rs` 覆盖 0.2.1 审计修复：恢复后图读写 / 重启、证据合并与巩固收敛、固定知识 /
  行为文件名碰撞拒绝、近似有效期移动冲突门禁、超大上下文 / false 返回、空查询与 BM25 参数校验、向量维度
  自覆盖、Episode 重复 / 错文件名与 doctor、事务目录诊断、只读锁诊断、概念 ID 模糊种子。
  `tests/audit_time_and_names.rs` 覆盖 0.3.2 审计修复：名称冲突序号不压过快照毫秒 / 纳秒（前缀最新与列表），
  Episode 跨时区绝对时刻排序（列表 / 空查询 / 词面同分），以及 250 字符快照名与知识 / Episode / 行为显式 ID 实际落盘。
  `tests/game_memory.rs` 覆盖 0.3 游戏接入层：角色 scope / 信念 / 关系可见性、共享 scope 授予与收回、
  规范唯一 ID / 保留私有 scope / holder 访问一致性、未确认标签 / 可信宿主确认持久化、prompt 预算、
  pending 回合重启继续 / discard 无副作用、游戏存档同时恢复 Hub 与游戏快照、自动保护槽可整体读回、
  同步读档失败清意图、顺序 confirm 投影 / 待写入哈希碰撞 / 向量预检、场景 + 亲历全局重排、未来 Episode 拒绝、
  关系删除后中性调整、承诺重谈、到期承诺 / 巩固整理、非法游戏写入与 NeedsConfirmation；`src/game/mod.rs` 三个模块内测试模拟
  部分提交后重试、提交前投影拒绝与部分读档后重启续完（含恢复报告）。
  `tests/game_cognition.rs` 覆盖 0.4 角色认知层：观察渠道 / 来源 / 置信度 / 来源校验 / 同回合观察 /
  observed_only / scope OR 观察 / 撤回与重启；触发召回的默认意图 / cue 校验 / per-actor 使用强度重排 /
  同回合累计与 discard 回滚 / 已提交立即写入 / 重启持久；章节摘要的证据必填 / 修订 revision /
  superseded_by / 失效后禁止复活 / 有效时间窗；关系 before-after 历史与原因、计划步骤状态与承诺历史、
  承诺与步骤到期提醒边界、到期过期历史；幂等事件的 pending / committed 重放、同键冲突、父因果、sequence
  排序、重启回执；全部新字段随 save_game / load_game 一起恢复；同一输入自动 ID 可复现；新字段坏数据
reopen 报 Corrupt；v1 游戏状态缺字段默认迁移到当前 GAME_VERSION（v5）。
  `tests/game_cognition_audit.rs` 覆盖 0.4.1 语义修正：同幂等键修改 source / parent / sequence 在 pending /
  committed 都拒绝、规范化空白可重放；observed_only 命中 participants、同 actor+episode 只允许一条 Active
  观察、撤回后新建可被选中；pending recall / trigger / due 使用有效回合时间及 pending 承诺 / 关系 / 摘要
  叠加，预存使用强度按 pending 年龄衰减且 commit 前后一致；损坏 pending 投影校验在 open 就报 Corrupt；
  Active 摘要幽灵替代引用被拒，revision u32::MAX 修订返回错误而非溢出。
  `tests/game_cognition_v05.rs` 覆盖默认 Character 认知边界 / World 兼容、事实级 belief、私有证据读者校验与
  摘要修订历史、Episode 更正与观察 / 摘要级联、触发幂等与 Used/Ignored 反馈、证据化承诺结算与 known_to、
  角色遗忘恢复，以及新集合 reopen / save-load。
  `tests/game_life_v06.rs` 覆盖公开 / 私下双态度、阵营声望、地点图与角色遗忘；`tests/game_social_v07.rs`
  覆盖转述来源链、撤回传播、摘要 / 关系证据生命周期、冷启动遗忘与审查回归；`tests/game_host_binding_v07.rs`
  覆盖宿主状态引用保存 / 中断恢复 / 自动保护槽与篡改拒绝。
  `tests/memory_checkpoints.rs` 覆盖全量层恢复与索引重建、自动保护、分支隔离 / 切换、父链删除保护、
  损坏副本拒绝、损坏 manifest 不阻断主 workspace / 新基线、清空注册表与无效目标不产生副作用；
  CLI 测试覆盖 checkpoint create/list/restore/branches。
- CLI 端到端：通过 `CARGO_BIN_EXE_agfm` 真正起子进程，检查 JSON 输出 / 人类输出 / 退出码；
- 文档测试保证 `src/lib.rs` 的 crate 级最小例子可编译运行；README 里的较长代码块目前由人工检查，
  没有接进 `cargo test`。

## 7. 后续工作（开放问题）

1. **身份、授权与更深认知模型**：知识已有 scope / holder / 有限嵌套 perspective / 离散
   uncertainty 与 KnowledgeView，Episode 有 scope 标签，但都是调用方负责的过滤 / 显式声明。
   真正的调用者身份 / ACL、作用域所有权、跨存档合并策略、自动信念传播、不确定度随证据演化 /
   自动时间推理尚未实现；当前不把标签当安全边界，也不把离散语气当校准概率。
2. **关系图进阶**：显式概念 / 类型权重边 / 多跳关联已落地；尚未做自动实体关系抽取、规则化的关系类型推理、
   图嵌入 / 向量图检索、负权重 / 抑制和更大规模图索引；不照搬插件的 400 行自动关系发现。
3. **自动生命周期 / 全自动巩固**：已有显式批量原文巩固、重要度策略和证据幂等；尚未做后台定时调度、
   自动推断重要度、LLM 摘要 / 新事实推断与全自动冲突裁决，仍不替宿主决定哪些记忆值得保留。
4. **更强的冲突判定**：按槽位 / 属性检测（“HP 上限 = 100 → 200”）而不仅靠 Jaccard；需要领域结构。
5. **性能**：索引全量内存、全量扫描查 df；到万级 / 十万级文档时的倒排 / 缓存策略；
6. **生命周期与检查点演进**：知识 / Episode 已有显式强化、衰减与软归档，也有显式批量原文巩固；但还没有
   后台自动过期调度 / 自动确认 / 动态检索加权，巩固和清理也不是跨 Store 单一事务。全量 checkpoint / branch 已落地，但没有增量 / 去重、
   加密、合并或选择性回滚。
7. **平台**：Windows MSVC 与 Ubuntu Linux 有 CI 矩阵（Rust 1.85.1，fmt / locked clippy / 全量测试 / rustdoc / 全部示例 / 包验证，tag 追加 publish dry-run），并已在 WSL Debian 本地验证；macOS 未验证。
