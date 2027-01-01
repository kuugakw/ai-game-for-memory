# 功能详解

> [主页](../README.md) · [文档索引](README.md) · [配置与数据布局](CONFIGURATION.md) · [设计说明](DESIGN.md)

这一页是 `MemoryHub` / `GameMemory` 的详细功能说明。只看概览请回主页；看维护者取舍与不变量看 [`DESIGN.md`](DESIGN.md)。

## 记忆层总览

| 层 | 磁盘位置 | 作用 |
|---|---|---|
| 临时流水 | `staging/staging_<YYYYMMDDTHH00>.jsonl` | 每一步过程原样追加；按小时滚动；崩溃最多坏最后一行 |
| 分类归档 | `archival/<category>.jsonl` | 幂等、可重放的事务整理结果；每批带 `START_MARKER` 审计 |
| 快照 | `snapshots/<id>.json` | 调用方 JSON state + 可选上下文；只恢复这两项，**不是全量记忆回滚** |
| 全量检查点 | `checkpoints/<checkpoint_id>/{manifest.json,data/...}` | 带逐文件 SHA-256 清单的完整业务副本 + 分支 / 父指针；可恢复与分叉 |
| 知识库 | `knowledge/<stem>_<hash>.json` | 一条一句的结构化知识；JSON 是唯一事实来源 |
| 概念关系图 | `relations/graph.json` | 概念节点、有类型 / 权重关系、别名词表；知识用 `concepts` 引用概念 |
| 游戏事件 | `episodes/<stem>_<hash>.json` | 游戏时间、作用域、参与者、地点、重要度；可检索并可巩固为知识证据 |
| 决策 | `workflow/reviews/<decision_id>.json` | 正反理由、可逆性声明、结论与审计 |
| 行为三态 | `workflow/behaviors/<stem>_<hash>.json` | `in_progress / done / retired` + `transitions.log` |
| 上下文 | `context_state.json` | 有 token 上界的当前窗口 |

### 1. 临时流水 Staging

- 追加到按 `staging_roll_hours` 对齐的 JSONL 文件；`entry_index` 从 0 递增；`dedup_id = sha256(相对路径 + 换行 + 序号 + 换行)[:40]`；
- 相对路径使整个数据目录搬家后 `dedup_id` 不变；
- 每行写完 `flush`；读到坏行跳过，`doctor()` 报出路径与行号；v0.3.2 起显式 `MemoryHub::close`、建 / 恢复检查点、滚动换文件与清空遇到 `flush` 失败会返回 `MemoryError::Io`，不再当成功；
- JSONL 按字节切行，单行损坏（包括被截断的 UTF-8 中文字符）只影响该行；打开文件时若末尾没有换行（上次写了一半崩溃），先补 `\n` 再追加，避免两条记录粘成一行；
- 追加中途 I/O 失败会关闭并丢弃当前句柄，下次从文件字节行数恢复序号；`stage` 若随后写上下文失败，会截断回滚刚追加的流水行，避免调用方重试产生重复记录；
- 重启后从已有文件恢复序号；
- **与原型一致**：`MemoryHub::stage_*` 在写流水的同时把 `[ACTION] …` 这样的条目加入上下文窗口；
- `error` 默认 `verify_status=fail`、`risk_level=medium`，其余默认 `pending/low`；可用 `StageOptions` 覆盖；`metadata` 为任意 JSON。

### 2. 分类归档 Archival

- `CoarseType → ArchiveCategory` 路由：`action→action_logs`、`decision/reasoning→decisions_reasoning`、`error→errors_fixes`、`screenshot→ui_facts`、`state→behavior_tristate`、`unknown→action_logs`；`ui_maps`、`snapshots` 是保留分类，可用 `process_archival(Some(..))` 或 `archive_to_category` 显式写入；
- 幂等按“目标分类 + `dedup_id`”去重；同一记录可以被显式归档到多个分类，各自独立去重；
- 只有确实有待归档条目时才会写 `START_MARKER`（含 `batch_id / timestamp / source_files / category`）；真正防重复靠 `dedup_id`；
- 批次写入后更新内存已处理集合；I/O 失败会丢弃该分类缓存，下次从磁盘重读，避免内存与磁盘不一致；
- 崩溃后重新调用 `process_archival` 即补齐缺失条目，不会重复；无法解析的坏行计入 `failed`，且会阻断 `full_cleanup` 删除过期 staging 文件。

### 3. 上下文 / 宿主状态快照 Snapshot（不是全量记忆）

- `create_snapshot(name, state, include_context, metadata)`：`state` 必须是 JSON 对象；`state=None` 记录当前上下文统计；
- 快照 ID = `safe_stem(name) + "_" + 本地时间(YYYYMMDD_HHMMSS)`，同一秒同名自动 `_2`、`_3`… 不覆盖；
- `name` 只影响文件名（脱敏 + 哈希；超长安全前缀截断为最多 223 字节主干的截断 + 原始哈希），原始名称保存在内容里；查找支持精确 ID → 名称（取最新）→ ID 前缀（取最新），“最新”按内嵌时间戳的绝对秒、纳秒、同名称族冲突序号与 ID 比较，**不截断到本地钟面秒**，也不依赖文件 mtime；若损坏候选只有 ID 可用，则以 ID 本地时间的保守秒内上界估算，可能比当前最佳有效快照更新就返回错误，不会静默回退；同名称族较低冲突序号可判旧、不阻断新快照；较旧的损坏文件或仅共享名称前缀的其它快照不会阻断查询；
- `restore_snapshot` 返回保存的 `state`；若快照带上下文，则**精确替换**当前上下文窗口；保存的“空上下文”也会把当前窗口清空；
- `delete_snapshot` 只接受精确且安全的 `snapshot_id`，路径穿越字符串返回 `false`；
- 快照的 `context` 字段新版是结构化 [`ContextState`]，同时能读取 Python 原型写出的纯文本 `context`。
- **边界**：它不会保存或恢复知识、Episode、staging、archival、行为、决策与标准快照文件本身。需要读档回滚整份记忆、保留另一条时间线时，用下一节的全量 Memory checkpoint；两者 API 与目录都分开。

### 4. 全量记忆检查点与时间线分支（游戏线新增）

```rust
use ai_game_for_memory::{MemoryHub, MemoryRestoreOptions, RememberRequest};

hub.remember(RememberRequest::new("首领的冰盾只能用火破除", "world_facts"))?;
let base = hub.create_memory_checkpoint("before_boss", Some("首领战前完整记忆"))?;

// 之后的失败尝试会改动流水、上下文、知识、行为等；从 base 开一个独立 what-if 分支。
let report = hub.restore_memory_checkpoint(
    &base.checkpoint_id,
    MemoryRestoreOptions::new().branch("what-if"),
)?;
assert_eq!(report.branch, "what-if");
// report.safety_checkpoint 是自动保存在原分支的“恢复前状态”。
```

- **与 `snapshot` 的区别**：`create_memory_checkpoint(name, message)` 复制 `staging/`、`archival/`、`snapshots/`、`knowledge/`、`episodes/`、`relations/`、`workflow/behaviors/`、`workflow/reviews/`、`workflow/transitions.log`、`context_state.json` 的全部文件；不包含 `checkpoints/` 自己、`meta.json`、文件锁和事务目录。它是显式全量存档，避免“HP 回来了但宝箱知识、行为、归档还在”的跨时间线泄漏。
- **不可变内容**：每次创建一个 `checkpoints/ckpt_<8位序号>_<16hex>/`，`data/` 是业务文件完整副本，`manifest.json` 记录名称、分支、父检查点、序号、时间、备注、文件数 / 字节数和每个文件的 SHA-256。创建先写隐藏临时目录再 rename；检查点不修改、不与旧快照共用目录。名称可以重复，按名称查找取最新序号；ID 唯一。**不做增量 / 去重 / 压缩**，每个检查点占完整状态大小的空间。
- **自动保护**：`restore_memory_checkpoint` 默认先在当前分支保存 `before-restore-<目标名>`，然后恢复目标。返回 `MemoryRestoreReport { checkpoint_id, previous_branch, branch, safety_checkpoint, files_restored, bytes_restored }`。`MemoryRestoreOptions::new().save_current(false)` 可关闭自动保护，代价是当前状态不再有临时回退副本。
- **回退 / 切换与分叉**：`MemoryRestoreOptions::new()`（`branch=None`）把目标检查点所属分支的头移回该目标并切换过去；同分支更晚的检查点仍保留，可按 ID 再恢复。`.branch("what-if")` 则从目标状态建立并切到**尚不存在**的新分支，原分支及后续检查点不动。要切回已有分支，就恢复该分支上的目标检查点。`list_memory_branches()` 返回 `{ name, active, head_checkpoint_id, forked_from_checkpoint_id, created_at }`；`current_memory_branch()` 查看活动分支。**没有合并 / rebase / cherry-pick**。
- **恢复事务**：先验证目标 manifest 与每个文件的大小 / SHA-256，复制到 `.agfm-restore-tx/<id>/incoming`；再关闭 staging 句柄，把当前业务路径 rename 到同事务 `backup/`，安装 incoming，重建全部新 Store，写入目标分支注册表，最后写 `committed`。任一步普通失败会恢复旧文件、旧注册表与旧内存视图；若回滚也失败，Hub 被隔离（`poisoned_reason()`）且拒绝后续所有变更，必须重开让恢复完成。进程中断时下次打开会自动完成已提交清理或回滚未提交事务。registry 备份也原子写 + fsync 并验证格式。恢复后 staging 序号、知识 / Episode BM25 索引、行为 pending 等全部由磁盘重新加载。
- **损坏与诊断**：`doctor()` 的 `memory_checkpoints` 层核对注册表、manifest 与每个副本的 SHA-256；副本损坏时恢复在改线上文件前返回 `Corrupt`。`list_memory_checkpoints()` 按序号升序；`get_memory_checkpoint(id_or_name)` 精确 ID 优先，否则精确名称取最新；`delete_memory_checkpoint(exact_id)` 只删除既非分支头、也非其它检查点父节点的检查点。
- **清空与分支注册表**：分支注册表是 `checkpoints/registry.json`；首个分支 `main`。`clear_all()` 会把检查点与分支注册表一起纳入原事务并清空，之后回到只有空 `main` 分支。`stats()` 报告 `memory_checkpoints / memory_branches / memory_branch`，`full_cleanup` 报告检查点数。检查点与真实业务数据一样是**明文**，不会因为改名 checkpoint 而获得加密。
- **CLI**：`agfm checkpoint create <name> [--message ...]`、`list`、`restore <id|name> [--branch NEW] [--no-save]`、`branches`、`delete <exact_id>`；`--json` 输出对应结构。
- **限制**：同一 workspace 内使用，不是跨 workspace 归档格式；不支持增量、压缩、合并、跨分支三向合并、选择性回滚、加密或云同步。恢复会替换恢复点之后的整个活动状态，因此恢复前务必保留自动保护或自行备份。

### 5. 知识库与来源治理

每条知识是一张 JSON 卡片：

```json
{
  "doc_id": "k_921036f3a1b2",
  "text": "酒馆老板叫老约翰",
  "category": "world_facts",
  "scope": "world",
  "source": "dialogue",
  "provenance": "model",
  "verified": false,
  "confidence": 0.8,
  "tags": ["tavern"],
  "evidence": [{ "kind": "dialogue", "reference": "turn-42" }],
  "revision": 1,
  "created_at": "2026-12-17T19:30:00.000+08:00",
  "updated_at": "2026-12-17T19:30:00.000+08:00"
}
```

**作用域与角色信念**

- `scope` 是分区标签，默认 `world`，例如存档 `save:slot-1`；`holder` 是认知归属，缺省 / `null`
  表示客观事实，`Some("alice")` 表示“Alice 相信这条命题”。`KnowledgeDoc::is_belief()` 等价于
  `holder.is_some()`。`verified` 仍只表示宿主是否确认了这张卡片，不代表角色信念符合世界真相。
- 同样一句“钥匙在东塔”可以同时是世界事实和 Alice 的误信：**分类精确相同、scope / holder
  规范化后相同、且有效期端点也相同才是同一精确时间槽**。跨作用域、跨持有者或不同有效期不精确去重；
  相似冲突只比较同视角且有效期有交集的条目，所以同一持有者写不同时代的信念不会误撞，
  同一时代的近似改写仍走确认闸门。旧卡片没有这些字段，加载后自动为 `scope="world", holder=None, valid_from/valid_until=None`。
- 用 `KnowledgeView` 选择候选并集：`KnowledgeView::new().scopes(["world", "save:slot-1"]).facts().holder("alice")`
  表示“这些作用域内的客观事实，加上 Alice 的信念”。`scopes([])` / `holders([])` 分别是不限制作用域 /
  不限制持有者；`.facts()` 表示 `holder=None`，`.holder(name)` 表示 `Some(name)`。作用域和持有者按
  NFKC + 小写 + 压缩空白比较。
- **v0.8.2 的嵌套信念与离散不确定度**：`RememberRequest::perspective(["alice", "bob"])`（或 `KnowledgeUpdate::perspective`）保存外 → 内的归属链，最多 `MAX_BELIEF_NESTING = 8` 层；`holder` 恒为最外层，单层链与普通 `holder` 等价，内层角色不获得读取权。`uncertainty(BeliefUncertainty::{Speculative, Uncertain, Probable, Confident})` 只是宿主声明的秩序标签，不改数值 `confidence`、不参与排名、不是概率。`KnowledgeView::perspective([..])` 按完整链精确过滤（与 holders 为 AND）；`RecallOptions::belief_perspective([..])` 只在原 scope / holder 可见性内继续收窄，`SearchHit` 携带 `perspective / uncertainty`。长 1/2/3… 层与旧 holder 卡片是不同槽位，链进入冲突、自动 ID 与更新校验；旧 JSON 两字段缺省为空，`SCHEMA_VERSION=3` 拒绝旧二进制丢字段。

```rust
use ai_game_for_memory::{KnowledgeView, SearchOptions};

let view = KnowledgeView::new()
    .scopes(["world", "save:slot-1"])
    .facts()
    .holder("alice");
let hits = hub.search("钥匙 东塔", &SearchOptions::default().view(view.clone()))?;
let readable = hub.list_knowledge_in_view(Some("lore"), &view)?;
```

- **这是读取视角，不是权限系统**：默认 `SearchOptions::default()` 与 `list_knowledge()` 仍返回全部卡片，
  保持旧 API 行为；`get_knowledge(doc_id)` 也按 ID 全局可见。NPC 只能看到什么由宿主选择 `KnowledgeView`
  并决定是否调用全局入口，库内没有认证。嵌套 perspective 只是显式的有限归属，不是可能世界语义、自动信念传播、校准概率或授权机制。

**游戏内有效期与 `as_of` 历史查询**

- `valid_from` / `valid_until` 是可选 `i64`，与 Episode 的 `game_time` 同一宿主自定义游戏内时间尺度，**两端均含**；
  `None` 表示该端无界，旧卡片两端缺省即“始终有效”。`valid_from > valid_until` 返回 `InvalidInput`。
  `KnowledgeDoc::is_valid_at(t)` 判断某个游戏时间点是否有效，`overlaps_validity(...)` 判断时间交集。
- `RememberRequest::new(...).valid_from(0).valid_until(10)` 写入一段有效期；同一正文 / 视角可以在另一段有效期再写一条，
  用历史记录表达“旧桥完好 → 新桥完好”或“门开着 → 门封了”。只改正文仍沿用原冲突确认机制；不设置 `as_of` 的检索
  保留历史与未来全部文档，不会自动删除过期知识。
- `SearchOptions::default().as_of(5)` 只在候选过滤阶段保留 `valid_from <= 5 <= valid_until` 的文档；`SearchHit`
  带回 `valid_from / valid_until`（无界时省略）。按视角列历史用 `list_knowledge_in_view_at(category, view, game_time)`。
  有效期不参与全文索引；状态检索、Episode 的游戏时间过滤、Memory checkpoint 各管各的维度，checkpoint 会连同有效期一起保存。

```rust
hub.remember(
    RememberRequest::new("东门完好", "world_facts")
        .valid_from(0)
        .valid_until(10),
)?;
hub.remember(
    RememberRequest::new("东门已封死", "world_facts")
        .valid_from(11)
        .valid_until(20),
)?;
let at_five = hub.search("东门", &SearchOptions::default().as_of(5))?;
```

**来源与确认**

- `RememberRequest::new(...)` 的默认值：`provenance = model`、`verified = false`、`source = unknown`；
- 模型 / NPC 自己写入 ≠ 事实。宿主确认后调用 `confirm_knowledge(doc_id)`：`verified=true`、`provenance=user`、`source=user-confirmed`、`revision+1`，并记一条 `changes`；
- 宿主明确知道是玩家 / 文档事实时，也可以在请求上 `.verified(true).provenance(Provenance::User)`，或使用 `Provenance::Authored` 表示可追溯的导入；
- 检索时最终分数会乘可解释的 **trust 权重**：已确认 `1.00`；未确认 `user 0.95`、`authored 0.85`、`model 0.70`。这只影响排序，不删结果；命中里带 `verified / provenance / trust_weight`，方便调用方自行过滤。

**元数据更新**

正文没变但元数据要改时，用独立入口 `hub.update_knowledge_metadata(doc_id, KnowledgeUpdate::new()...)`：

- 可更新 `category / scope / holder / valid_from / valid_until / importance / pinned / status / concepts / source / provenance / verified / confidence / tags / evidence / vector`；未设置的字段保持原值；`.archive()` / `.activate()` 手动软归档 / 重新激活，`.importance(1..=5)` / `.pinned(bool)` 直接调整生命周期字段；`.concepts([...])` 完整替换概念引用、`.clear_concepts()` 清空；
- `clear_holder()` 把角色信念变为客观事实；`clear_confidence()`、`tags([])`、`evidence(vec![])`、`clear_vector()` 用于显式清空其它可选值；
- `clear_valid_from()` / `clear_valid_until()` 清除单个时间端点；设置后仍要求开始不晚于结束；共享同一同文时间槽的移动也会拒绝；
- 没有实际变化时原样返回且不增加 `revision`；有变化时原子写回、`revision + 1`、追加一条
  `changes.reason = "metadata_updated"`，并重建分类 / 标签 / 向量索引；
- 校验全部在写盘前完成：空分类 / 作用域 / 持有者、反向有效期、越界置信度、空 / 非有限 / 错维外部向量、无此 `doc_id` 都返回错误且不改内存；
  把条目移入已有规范化同文条目的**目标时间槽**（分类 / 作用域 / 持有者 / 有效期端点一起判断）也会被拒绝；
- 正文、`doc_id`、`created_at` 不变；改正文仍走 `remember` 的冲突确认 / 覆盖路径。

**冲突与更新闸门**（默认 `conflict_threshold = 0.55`，按同一视角且有效期有交集的 token 集合 Jaccard 相似度）

| 情况 | 未 `confirm` | `confirm = true` |
|---|---|---|
| 显式 `doc_id` 已存在，文本不同 | `needs_confirmation`（`existing_doc_id`），不改盘 | 覆盖该条：`revision+1`，旧正文写入 `changes`，`previous_text` 保留 |
| 显式 `doc_id` 已存在，规范化后文本相同 | `unchanged` | 同左 |
| 新 `doc_id` / 无 `doc_id`，同视角且有效期重叠，存在相似度 ≥ 阈值、文本不完全相同且有效期端点不完全相同的条目 | `needs_confirmation`（`similar_text`），不改盘 | 无显式新 `doc_id`：更新那条相似条目（采用本次有效期）；**显式给了新的 `doc_id`：按调用方意图新建独立条目** |
| 同视角、有效期端点相同且文本规范化后完全相同 | `unchanged` | 同左 |
| 不同分类 / 作用域 / 持有者 / 有效期端点，或仅有效期不重叠而文本相同 | 不冲突，正常新建 | 正常新建 |

规范化比较使用 NFKC + 小写 + 压缩空白；相似度只管“像到需要问一下”，被拦下的写入不会留任何痕迹。
`conflict_threshold = 0` 只关闭“相似但不相同”的拦截，同一时间槽内规范化完全相同仍然去重。
通用去重只把同一时间槽的规范化同文视为重复；显式 `doc_id` 已存在且正文规范化相同仍按旧约定返回 `Unchanged`，即使请求里的有效期 / 视角 / `verified / provenance / source / tags / evidence` 不同，也不会移动或应用这些元数据。
已有条目要升级确认状态可用 `confirm_knowledge`（只改验证状态与确认来源），或通过上面的
`update_knowledge_metadata` 显式更新任意受支持的元数据。
`confirm` 的语义是“批准覆盖冲突报告里返回的那条已有知识”，不是跳过所有校验：空文本、空分类、越界
`confidence`、空 / 非有限 `vector` 依然返回错误。`RememberResult` 的 `doc` 字段在四种状态下都会返回
对应文档（新建的、更新后的、或冲突 / 未变更时磁盘上已有的）。
显式 `doc_id` 或相似文本 `confirm` 覆盖时，正文之外的请求字段都按**本次请求**写回（未设置即默认值，包括 `scope / holder / valid_from / valid_until / importance / pinned / tags / concepts / source / provenance / verified / confidence / vector`）；要保留原元数据，确认重试时必须重新传对应 builder。`evidence` 是例外：**保留已有证据并去重合并本次证据**（需要清空走 `KnowledgeUpdate::evidence(vec![])`），确保改写不破坏 Episode 巩固幂等。若目标时间槽已有同文条目，即使 `confirm=true`
也返回 `InvalidInput`，不会制造重复。`unchanged` 仍只比较正文并保留已有卡片及其视角。

**其它**

- `remove_knowledge(doc_id)` 删除知识并同步移除内存索引，不会留下“幽灵命中”；
- `list_knowledge(Some(category))`、`knowledge_stats()` 查看全局内容；按视角读取用 `list_knowledge_in_view`；
- 加载时无法解析、`doc_id` 与文件名不匹配或重复的文件不会被当作正常知识；这些路径受写保护，`remember / update / confirm` 不会覆盖它们。`doctor()` 报告损坏；只有显式 `clear_all()` 或人工备份后修复 / 清理才能解除，普通新知识仍可继续写入。
- 文件名用 `hashed_stem`（ASCII 脱敏 + 8 位哈希）**总是带哈希**，以兼容 v0.2.0 磁盘布局。结果最多 250 字节（加 `.json` 后不超过常见 255 字节单组件），超长前缀截断并保留原始输入哈希；普通长度布局不变。8 位哈希仍存在碰撞可能；写入前会核对目标路径是否被另一个 `doc_id` 占用 / 受保护，碰撞返回 `Corrupt` 而不会静默覆盖。`BehaviorStore` 同样拒绝 ID/文件名绑定异常与碰撞；后续若升级哈希长度需提供旧文件兼容迁移。

### 6. 游戏事件记忆 Episode（游戏线新增）

知识卡回答“相信什么”，Episode 回答“何时、何地、谁经历了什么”。NPC 对话、承诺、目击和动作
可以单独写入事件层，不会随上下文窗口淘汰，也不要求宿主自己全量读取归档 JSONL。

```rust
use ai_game_for_memory::{EpisodeRequest, EpisodeSearchOptions, RememberRequest};

// game_time 是宿主定义的游戏内时钟（回合、分钟或任意单调整数），不是真实时间。
let episode = hub.record_episode(
    EpisodeRequest::new(120, "老约翰在酒馆答应今晚把仓库钥匙交给 Ellie")
        .kind("promise")
        .scope("save:slot-1/npc:ellie")
        .participants(["老约翰", "Ellie"])
        .location("酒馆")
        .importance(5)
        .tag("主线")
        .source("dialogue-turn-42"),
)?;

let recent = hub.search_episodes(
    "酒馆 仓库钥匙 答应",
    &EpisodeSearchOptions::default()
        .scope("save:slot-1/npc:ellie")
        .participant("Ellie")
        .game_time_range(100, 200)
        .min_importance(4),
)?;
assert_eq!(recent[0].episode.episode_id, episode.episode_id);

// 把事件巩固成知识卡片；事件 ID 自动进入 evidence（kind = "episode"）。
hub.remember_from_episode(
    &episode.episode_id,
    RememberRequest::new("老约翰答应把仓库钥匙交给 Ellie", "world_facts")
        .source("dialogue"),
)?;
```

- **字段**：`game_time`、`summary` 必填；`kind` 默认 `event`、`scope` 默认 `world`、
  `importance` 默认 3 且只接受 `1..=5`；可选 `participants / location / tags / source / details`；
  `recorded_at` 是实际保存时间，与游戏内时间分开。`participants` / `tags` 会 trim 并在规范化后去重。
- **v0.8.2 的结构化事件扩展**：可选 `participant_roles` 用 `EpisodeRole::{Actor, Patient, Target, Beneficiary, Witness}` 标注“谁担任什么角色”，`.role(participant, role)` 自动并入普通参与者；可选 `caused_by` 保存直接前置 Episode ID，游戏层写入要求已存在或本回合更早缓冲，拒绝空 / 重复 / 自引用 / 未知前置。`EpisodeSearchOptions::role(participant, role)` 做精确角色过滤，命中与 `recall_for` 原样携带字段。`GameMemory::episode_causality` 返回直接前置与反向结果（含 pending；旧版仅有回执父边时读时回退，不改写旧事件文件）。这些字段缺省为空、旧 Episode 兼容，不参与 BM25 加分，不做因果推断 / 传递闭包。
- **记录**：`record_episode` 原子写 `episodes/<stem>_<hash>.json`，成功后才进入索引；默认 ID
  `ep_<16hex>`，也可传 `episode_id`。事件只追加，重复显式 ID 返回 `InvalidInput`；
  若目标文件存在但加载失败，返回 `Corrupt` 拒绝覆盖，保留取证机会。
- **检索**：`search_episodes(query, &EpisodeSearchOptions::default())` 支持 `top_k`、`scope`、
  必须全部出席的 `participant` 或 `participants([..])`、`location`、`kind`、
  `game_time_range(from, to)`（闭区间）、`min_importance` 与可选 `role(participant, role)`。作用域、参与者、地点、类型按
  NFKC + 小写 + 压缩空白比较；地点 / 类型 / 作用域是“存在且相等”才通过。
- **BM25 与排序**：在 `summary + kind + participants + location + tags` 上做本地词面检索，
  `k1=1.2, b=0.2`，没有共同 token 返回空；同分按重要度、游戏时间、保存时间、ID。
  空查询是浏览：返回过滤后的全部候选，按游戏时间倒序（不按重要度压过时间）。纯标点查询返回空。
  返回 `EpisodeHit { episode, score, snippet }`，`score` 不可跨查询比较。
- **作用域边界**：`scope` 是分区标签，**不是权限系统**。它让同一 workspace 能区分存档或角色视角，
  但库不会认证调用者；宿主必须只为 NPC 查询其可见作用域，不能把别的 scope 结果交给它。
  知识卡片也可用 `scope / holder` 组成读取视角，但仍只是调用方声明的过滤条件，不是 ACL。
- **查看、删除与持久化**：`get_episode`、`list_episodes(Some(scope))`（游戏时间升序）、
  `episode_count`、`episode_stats`。`remove_episode(id)` 先删文件再清索引，返回是否删除了已加载或
  磁盘上存在的精确 ID（因此也能清理取证后的损坏文件）。启动时从 JSON 重建索引；损坏单文件被跳过，
  `doctor()` 在 `episodes` 层报告。**文件名与内嵌 ID 不匹配或同 ID 多文件时整组失败关闭**：
  该 ID 不加载，`record` / `remove` 返回 `Corrupt`，需备份后人工修复；`doctor()` 报具体不匹配 / 重复问题。
  `clear_all` 把 `episodes/` 纳入同一事务；`stats` / `full_cleanup` 报告事件数量。
- **巩固为知识**：`remember_from_episode(episode_id, RememberRequest)` 仍完全遵守 `remember` 的
  冲突 / 确认闸门与默认“模型自述未确认”；它只额外把事件作为 `Evidence { kind: "episode" }` 附上。
  若正文已是 `unchanged`，仍会通过元数据更新补上这条证据（可能 `revision + 1`）；多个事件可累积，
  重复巩固同一事件不会重复加证据或反复升版本。
- **生命周期 / 回滚边界**：Episode 的重要度/时间/生命周期由显式 API 驱动，不会后台自动强化、自动归档或自动巩固；游戏内有效期与 `as_of`、全量 checkpoint / 恢复 / 分支见 §§3–5，需要宿主显式调用。Episode 的 `recorded_at` 是真实保存时间，游戏时间线由宿主自己的 `game_time` 表达。

### 7. 本地检索

| 模式 | 行为 |
|---|---|
| `bm25` | 仅词面 BM25（`k1=1.2, b=0.2`，按 `dsh-ai-for-memory` 的短记忆基线校准） |
| `vector` | 仅余弦相似度（本地 128 维哈希向量，或外部向量） |
| `hybrid`（默认） | BM25 排名与向量排名做 **RRF**：`Σ weight / (10 + rank)`，BM25 权重 1.0，向量权重 `hybrid_vector_weight`（默认 0.1，哈希向量只作 tie-breaker） |

- **分词**：先 NFKC 归一化并转小写；拉丁字母 / 数字按连续词（允许内部 `.`，如 `127.0.0.1`）切分；
  CJK 连续片段产出**单字 + 相邻双字 bigram**，兼顾单字查询和词组精度；标点切断片段；
- **索引内容**：正文 + `tags` + `category`；所以按标签或分类词检索也能命中；
- **BM25**：IDF 使用整个语料（分类过滤只限制候选，不改变 IDF）；文档长度 = 所有索引 token 数（含标签 / 分类）；
- **哈希向量**：128 维，token 的 CRC32 取模落到某一维，词频累加后 L2 归一化；本质是词袋哈希向量，**不是语义 embedding**。同一段文本在任何进程 / 平台都得到同一向量；
- **防碰撞误命中**：哈希向量通道只给“与查询至少共享一个 token”的文档打非零分；没有共同词的查询在所有模式都返回空；
- **可信度加权**：各通道原始得分排名后，最终 `score` 再乘 trust 权重；命中返回 `score / bm25_score / vector_score / bm25_rank / vector_rank / trust_weight / verified / provenance / category / scope / holder（若有）/ valid_from / valid_until / importance / pinned / status / concepts / snippet / text`。`SearchOptions::view(KnowledgeView)` 只限制参与候选的作用域与事实 / 信念持有者，`as_of` / `include_archived` 同样只筛候选，不改变索引内容与语料级 IDF；重要度也不自动加权；
- **摘要片段**：`snippet` 是围绕最佳命中 token 的约 160 字符窗口（超长加 `…`），全文仍在 `text`；
- **外部 embedding**：`RememberRequest::vector(vec![...])` 存的向量只与 `SearchOptions::query_vector(...)` 的查询在向量通道比较；没有 `query_vector` 时这些文档不参与向量通道。一个知识库只接受一种外部向量维度：写入维度不一致的第二个向量会返回 `InvalidInput`；查询向量也必须是同维度的非空有限数字列表（不比较部分维度）。同一空间内仍请使用同一模型；
- 结果只保留分数 > 0 的文档，按 `score` 降序（同分按 `doc_id`）；空 / 纯标点查询返回空；`top_k` 默认取 `rag_top_k`，显式传 0 返回 `InvalidInput`；
  `hybrid_vector_weight = 0` 表示 hybrid 不启用向量通道，不会泄漏零分向量命中；
- 内存索引由文档构建，写入 / 覆盖 / 删除时增量维护；启动时从 `knowledge/*.json` 重建。单篇 JSON 损坏会被跳过，`doctor()` 报告。

### 8. 决策审查：正反合 + 结构闸门

```rust
let review = hub.review_decision(
    DecisionRequest::new("删除所有存档", RiskLevel::High)
        .thesis("释放磁盘空间")
        .antithesis("可能丢失玩家进度")
        .irreversible(false)
        .recoverable_via("从 before_boss_fight 快照回滚"),
)?;
assert!(review.approved);
```

规则按顺序：

1. **`irreversible = true`** → 一律 `rejected`（`gate = irreversible`），即使风险标为 `low`；
2. **`low`**，或 **`medium` 且 `review_high_risk_only = true`**（默认）→ 自动 `approved`，`reviewed = false`（`gate = auto`）；
3. 需要审查但**缺少正面或反面理由** → `needs_more_info`（`missing_sides`）；
4. 没有声明 `irreversible`（`None`）→ `needs_more_info`（`missing_irreversible`）；
5. 声明 `irreversible = false` 但 `recoverable_via` 为空 → `needs_more_info`（`missing_recovery`）；
6. 声明可逆且给出恢复路径 → `approved`（`gate = recoverable`）。

`thesis_weight / antithesis_weight / risk_adjusted_score / risk_multiplier / thesis_length / antithesis_length`
仍然会被计算并保存在 `audit` 里，但 `audit.advisory_only` 恒为 `true`，**不参与任何判定**——把理由写长不能改变结论。
每条审查（包括自动放行）都会原子写入 `workflow/reviews/<decision_id>.json`；ID 为 `decision_` + 16 位十六进制（64 位），写盘前还会检查文件名未占用，避免覆盖已有审查记录。

> ⚠️ 这是**流程约束**，不是安全边界：`risk_level`、`irreversible` 都是调用方声明的。宿主（尤其
> 暴露给 LLM 工具时）必须确保声明诚实；真正的不可逆操作仍应配合备份 / 权限 / 人工授权。

### 9. 行为三态

```rust
hub.register_behavior(
    "handle_timeout",
    "重试 3 次 → 记录错误 → 通知用户",
    "处理 API 超时的标准行为模式",
    BehaviorStatus::InProgress,
)?;
hub.complete_behavior("handle_timeout")?;   // → done
hub.activate_behavior("handle_timeout")?;   // → in_progress
hub.retire_behavior("handle_timeout")?;     // → retired
```

- 重新 `register` 同一 ID 会更新 `pattern / description / status`；
- 状态发生变化（包括 `register` 时状态不同）追加一行 `workflow/transitions.log`：`{transition_id, timestamp, behavior_id, from, to}`；状态文件在提交期间会临时带 `pending_transition`，下次打开据此补齐或清理日志（正常完成后该字段不写出）；
- 状态相同的重复调用是幂等的，不追加日志；未知 ID 的 `complete/activate/retire` 返回 `Ok(false)`，`get_behavior` 返回 `None`。

### 10. 上下文窗口

- `add_to_context(text, source)` 把 `[source] text` 作为一条 `ContextEntry` 追加，默认重要度 3；`add_to_context_with_importance(..., 1..=5)` 可指定保留优先级；`text` 为空**或因优先级最低在本次淘汰中被立即丢弃**返回 `Ok(false)`（被拒时不留下为它淘汰旧条目的副作用），非法重要度返回 `InvalidInput`；
- `current_tokens` 是各条目估算之和（条目正文 + 换行）：中文约 1.5 字符 / token，其他约 4 字符 / token；只是估算，不是 tokenizer；
- 超过 `context_max_tokens` 时按 `context_eviction_ratio`（默认 0.5）选出一批条目淘汰：**先低重要度，再同重要度内最旧**；默认全为 3 时就是原来的最旧优先。正常 `add` 后保证 `current_tokens <= max_tokens`；从磁盘 / 快照恢复的旧窗口可能暂时超限，下一次 `add` 会先按当前上限淘汰 / 截断；
- 单条内容本身超过整个窗口时截断为最长可行前缀 + `…[truncated]`（窗口小到连标记都放不下时直接硬截断）；整条也算上换行符，上界严格成立；
- 每次变更原子保存到 `context_state.json`，重启后可恢复；旧原型的 `{context_window: "...", context_tokens: N}` 格式会被容忍读取并按行转成条目；
- `clear_context(None)` 按配置 `snapshot_on_context_clear`（默认 `true`）先创建 `before_context_clear` 快照（含上下文）再清空；`clear_context(Some(false))` 不创建；返回被清掉的 token 数；
- `restore_snapshot` 恢复的上下文是**原样恢复**（包括快照里保存的空上下文）；若历史快照比当前 `max_tokens` 大，会先完整恢复，下一次 `add_to_context` 时按新上限淘汰到最多保留一条；若单条本身仍超限，会截断该条。新条目若在淘汰中落败则返回 `Ok(false)`。

### 11. 记忆生命周期：重要度、强化、衰减与软归档（横切能力，游戏线新增）

- **上下文保留优先级**：`ContextEntry.importance` 为 `1..=5`（旧条目 / 旧快照缺字段默认 3）。`StageOptions::context_importance(...)` 可让一次 `stage_*` 同步写入上下文时带优先级；CLI 为 `stage ... --context-importance 1..5`。非法值在任何 staging / context 写入前拒绝。
- **知识与 Episode 的字段**：知识新增 `importance`（默认 3）、`pinned`、`status: active | archived`、`reinforcement_count`、`last_reinforced_at`；创建用 `RememberRequest::new(...).importance(5).pinned(true).last_reinforced_at(game_time)`。Episode 同样新增这些字段（`EpisodeRequest::pinned(...)`；旧事件锚点回退为自身 `game_time`）。旧 JSON 缺字段自动为重要度 3、未固定、Active、未强化、无锚点。
- **强化**：`reinforce_knowledge(doc_id, game_time)` / `reinforce_episode(episode_id, game_time)` 表示角色再次接触或使用该记忆：原始重要度 +1（封顶 5）、`reinforcement_count +1`、`last_reinforced_at = Some(game_time)`、状态恢复 Active；知识 `revision +1` 并记录 `changes.reason="reinforced"`。时间不得早于当前锚点。普通 `search` 是只读操作，不会暗改记忆；何时算“再次接触”由宿主调用。
- **显式衰减策略**：`LifecyclePolicy::new(stale_after)`（`stale_after > 0`），`.archive_at_or_below(1)`（默认 1；0 关闭衰减归档），`.archive_expired(true)`（默认 true）。`hub.apply_memory_lifecycle(game_time, policy)` 才触发一次清理，库不会后台按真实时间调度。
- 每越过 `stale_after` 个游戏时间刻度衰减 1 级：`steps = floor((game_time - anchor) / stale_after)`，`effective = max(1, importance - steps)`。知识锚点是 `last_reinforced_at.or(valid_from)`；创建时的 `valid_from` 不会伪造成 `last_reinforced_at`，所以未真实强化前修正有效起始时间会同步移动衰减锚点，真实强化后才固定在最近接触时间。两者都没有则不会自动衰减；Episode 锚点是 `last_reinforced_at.unwrap_or(game_time)`；未来才到锚点不衰减。
  - 未 pinned 的 Active 知识在 `valid_until < game_time` 时归档（原因 `expired`，即使重要度 5）；否则若 `steps > 0` 且有效重要度 ≤ 阈值则归档（原因 `decayed`）。Episode 只参与衰减归档。原始 `importance` 不会被衰减改写，报告带 `effective_importance / decay_steps`。
  - 返回 `LifecycleReport { game_time, archived_knowledge, archived_episodes, skipped_pinned_knowledge, skipped_pinned_episodes, active_knowledge, active_episodes }`。已 Archived 的条目不会重复报告；`pinned` 跳过自动归档。无效策略返回 `InvalidInput` 且不改任何条目。
- **软归档不是删除**：只把 `status` 改为 Archived（知识同时 `revision+1` / 追加 `lifecycle_expired|lifecycle_decayed`），文件、正文、证据、有效期和 checkpoint 内容全部保留。默认知识 / Episode 检索与 `list_knowledge_in_view_at` 不看 Archived；`SearchOptions::include_archived(true)` / `EpisodeSearchOptions::include_archived(true)` 可查，`get_*`、`list_knowledge`、`list_episodes` 仍能体检到。`SearchHit` / Episode 对象带回重要度、固定状态与生命周期状态（不参与既有 BM25 打分，宿主可据此再排序）。`KnowledgeUpdate` 可 `.importance(...)`、`.pinned(...)`、`.archive()`、`.activate()`；Episode 用 `reinforce_episode` 重新激活。
- **CLI**：`lifecycle <game_time> --stale-after N [--archive-at-or-below N] [--keep-expired]`；`remember --importance N [--pinned] [--last-reinforced-at T]`；`recall --include-archived`；`knowledge update --importance N --pinned true|false --archive|--activate`；`knowledge reinforce <doc_id> --game-time T`。新增 `examples/game_lifecycle.rs`。
- **边界**：这是宿主驱动的“保留 / 衰减 / 不破坏性归档”；没有后台定时任务、自动删除、自动摘要 / 自动把 Episode 巩固为知识、跨 Store 的批量事务或动态 BM25 加权。一次清理按单个文档原子写盘，若中途 I/O 失败可能已有部分条目归档（已写的各自完整，重试幂等：已归档不再处理）。

### 12. 概念关系图与多跳联想（游戏线新增）

- **概念节点**：`Concept { concept_id, name, aliases, description, created_at, updated_at }`。`ConceptRequest::new(id, name).alias(...).description(...)` 经 `upsert_concept` 创建或完整替换；同一 ID 保留 `created_at`，别名按规范形式去重。`get_concept / list_concepts / remove_concept` 可读 / 删。
- **有类型、有方向、有权重的关系**：`Relation { relation_id, from, to, kind, weight, note, ... }`。`RelationRequest::new(from, to, kind).weight(0.8).note(...)` 经 `relate_concepts` 写入；`kind` 是宿主自定义非空类型（如 `holds / unlocks / located_in / rival_of`），`weight` 为 `(0, 1]` 默认 1。相同 `(from, kind, to)` 的 ID 稳定并更新权重 / 备注，不会重复建边。未知端点返回 `NotFound`，自环 / 空类型 / 非法权重返回 `InvalidInput`；`unrelate(relation_id)` 精确删除。
- **知识——概念引用**：`KnowledgeDoc.concepts: Vec<String>`（旧卡片缺省为空）；`RememberRequest::new(...).concept("alice")` 或 `.concepts([...])`，`KnowledgeUpdate::new().concepts([...])` 完整替换、`.clear_concepts()` 清空；搜索命中 `SearchHit.concepts` 同样返回。引用不要求概念已存在，未知引用不参与联想。删除概念会级联删除相关**关系**，但不会改写知识卡片上的字符串引用（它们只是变为不可达）。
- **多跳联想**：`hub.associate(query, &AssociationOptions::new())`。查询文本匹配概念 ID、名称、别名、描述的规范相等 / 包含，或词元全包含；`.seed("concept_id")` 可直接给种子（分数 1.0，未知种子返回 `NotFound`）。遍历从种子出发，对允许 `relation_kinds` 的边**按方向可用于双向关联**（`from` 或 `to` 都能走向另一端），最多 `max_hops`（1..=8，默认 2）；每跳乘 `weight × hop_decay`（默认 0.5）并剪掉低于 `min_score`（默认 0.05）的分支，环不会无限扩展也不重复更新更差路径。
- **可解释结果**：`AssociationResult { query, seed_concepts, concepts, knowledge }`。`ConceptHit` 带最佳 `score / hops / path`（路径含种子到目标）；`AssociatedKnowledge` 用最高命中概念分数给知识打分，带 `matched_concepts`。知识按分数降序、ID 升序，`top_k` 默认 10。默认只过滤 Active（与 `search` 一致，未设置 `as_of` 时保留历史 / 未来知识）；只有显式 `.as_of(game_time)` 才检查有效期，另支持 `.include_archived(true)`、`.view(KnowledgeView)` 复用既有作用域 / 持有者视角。概念图本身是全局的，视角只过滤最终知识，不是 ACL。
- **持久化与一致性**：所有概念 / 关系在 `relations/graph.json`（含 format/version），整个图一次原子替换；写入失败不改内存。它在 `clear_all` 与全量 Memory checkpoint 中（checkpoint 的 `data/` 会带 `relations/graph.json`）；打开与 `doctor()` 的 `relations` 层都校验格式、概念 map key / 内嵌 ID / 名称，及关系 map key / 内嵌 ID / 由 `(from, kind, to)` 派生的稳定 ID、端点 / 权重 / 类型。损坏图文件、错配键或内嵌 ID 在打开时返回 `Corrupt`，不会当作空图覆盖，也不会展示一个 ID 却只能用另一个隐藏键操作。`stats / full_cleanup` 报告概念 / 关系数。
- **CLI 与示例**：`agfm graph concept add <id> <name> [--alias ...] [--description ...]`、`concept remove <id>`、`concepts`、`relations`、`relate <from> <to> <kind> [--weight W] [--note ...]`、`unrelate <relation_id>`、`associate <query> [--max-hops N] [--top-k N] [--hop-decay X] [--min-score X] [--relation-kind K]... [--seed ID]... [--as-of T] [--include-archived] [--scope S]... [--facts] [--holder H]...`。`remember / knowledge update` 新增可重复 `--concept`，update 有 `--clear-concepts`。新增 `examples/game_graph.rs`。
- **边界**：这是显式写入的轻量图，不做 LLM / 规则自动抽概念或自动建边，不做向量图上检索、关系类型推理（例如不自动从 `holds` 推出“有权使用”）、负权重 / 抑制边或跨工作区同步。联想返回知识而不直接返回 Episode；多跳是图路径发现，不是生成式推理。

### 13. 显式批量 Episode → 知识巩固（游戏线新增）

- **不是模型摘要**：`hub.consolidate_episodes(&policy)` 只筛已有 Episode，并把**原摘要**作为知识正文，不做 LLM 生成、不补事实、不自动删除 Episode。每条请求沿用 `remember_from_episode` 的治理：默认 `verified=false / provenance=model`、原 `importance` 与 `pinned`、复制 tags，知识 `source = "episode:<episode_id>"`，并写入 `{kind:"episode", reference:episode_id, at:recorded_at}` 证据。默认不把重要剧情直接当已确认事实。
- **策略**：`ConsolidationPolicy::new(category)` 必须给知识分类；默认 `min_importance=4`、所有 Episode kind、所有游戏时间、`max_items=20`、`include_archived=false`。可 `.min_importance(1..=5)`、`.episode_kind(...)` / `.episode_kinds(...)`、`.game_time_range(from, to)`（闭区间）、`.scope("...")`（固定知识作用域；不设则沿用每条 Episode 自己的 scope）、`.max_items(N>0)`、`.include_archived(true)`。无效策略（空 category / kind / scope、越界重要度、反向区间、max_items=0）返回 `InvalidInput` 且不写任何条目。
- **筛选与批量进度**：扫描 `episodes.list(None)`（游戏时间 / 记录时间 / ID 升序）。先跳过非 Active（除非 include_archived），再按重要度 / kind / 时间过滤；满足策略但已有**任意知识**（包括 Host 已归档的知识）以 `kind="episode"` 证据引用该 ID 的计入 `already_linked` 并跳过、不占尝试额度；其余候选最多实际尝试 `max_items` 条，超出计 `deferred_by_limit`。已关联不耗额度，所以一批冲突或多次运行不会饿死后续条目。归档知识不会因 active Episode 被隐式复活；若宿主希望它重新可见，需显式激活 / 强化该知识。
- **结果与证据幂等**：`ConsolidationOutcome` 为 `created / linked_existing / updated / needs_confirmation`。同文 Episode 第二次得到 `unchanged` 时，既有 `remember_from_episode` 会把新 Episode 证据补到同一知识（`linked_existing`），不重复创建；成功关联后持久证据本身就是“已巩固”标记，重启 / 重试无需额外账本即可跳过（`already_linked`）。`max_items` 只限制本次尝试；重复调用直到 `deferred_by_limit=0`。I/O 失败可能已成功一部分，下次重试继续剩余项。
- **冲突闸门绝不绕过**：相似 / 数值变化冲突只返回 `needs_confirmation`，报告带冲突 `similarity / conflict_reason` 和既有知识 `doc_id`（若可得），**不会**传 `confirm=true`、不会覆盖正文、不会添加 Episode 证据、也不会创建新知识。宿主看过报告后，显式 `remember_from_episode(..., request.confirm(true))` 或手工合并；确认改写会保留已有证据并与本次证据去重合并，因此旧 Episode 仍为 `already_linked`，新 Episode 也关联成功。重复运行未处理的冲突会再次报告，直到宿主决定。
- **报告**：`ConsolidationReport { scanned_episodes, skipped_archived, skipped_by_policy, already_linked, deferred_by_limit, created, linked_existing, updated, needs_confirmation, items }`；`items` 仅列本次实际尝试，含 `episode_id / outcome / doc_id / similarity / conflict_reason`（可选字段省略）。`updated` 留给既有 remember 语义，正常自动巩固为 0。
- **CLI 与示例**：`agfm consolidate <category> [--min-importance N] [--episode-kind KIND]... [--scope S] [--from-game-time T] [--to-game-time T] [--max-items N] [--include-archived]`；`--json` 输出报告，若 `needs_confirmation > 0` 返回退出码 `3`（与 remember 的待确认一致），否则 0。新增 `examples/game_consolidate.rs`。
- **边界**：显式调用批量巩固，不跑后台线程 / 自动定时；不生成摘要、不自动抽概念或图边、不自动确认冲突、不删除 Episode，也不是跨多条 knowledge 的单一事务。成功关联只以已有证据为准；修改策略 classification / scope 不会让已经关联的 Episode 重新生成第二条知识。

### 14a. `GameMemory` 角色认知与游戏后果层（v0.5.0，优先于下面的 v0.4 说明）

- **默认 Character**：`RecallOptions::new / Default` 与 `trigger_recall` 只按角色信念（`holder=actor`）、该角色 Active 观察 Episode、owner / counterparty / `known_to` 承诺、`visible_to` 内容摘要召回；不把 `holder=None` 世界事实或 world scope Episode 自动视作角色已知。`RecallOptions::world(query)` / `.mode(RecallMode::World)` 显式恢复 v0.4 scope 世界视图，`observed_only` 只在该模式里再筛 Episode。`remember_belief(actor, RememberRequest)` 写一条事实级角色信念（强制 holder / 私有 scope / verified=false）。事实可以沿用 Episode 观察作来源，也可以是角色自己相信的错误命题。
- **事件更正 / 摘要证据闭环**：`retract_episode` / `correct_episode` 让旧 Episode 保留审计但从所有召回隐藏，其 Active 观察自动撤回，引用旧事件的 Active 摘要自动失效；`correct_episode` 可写替代事件，替代事件需要重新 observe。摘要新增 `visible_to`，每个读者必须能通过 scope 或 Active 观察看到每条证据，否则拒绝；Character 只召回归属于该角色的摘要。`story_summary_history` 保存每次修订的不可变快照，v0.4 旧摘要首次再修订先补录旧版。
- **更正重试**：相同的 `correct_episode` 重试（同目标、原因、显式或自动 replacement ID 与规范化完整请求内容）在 pending 与提交后都幂等返回原 `EpisodeCorrection`，不会重复缓冲或改写成新替换事件；不同结果（包括仅 importance 不同）仍拒绝。
- **触发幂等 / 使用反馈**：`TriggerRecallRequest::id` 对 actor + trigger + cue + due_window + options 幂等，同键重放不增加使用计数、异请求拒绝；`TriggeredRecall` 有 `trigger_id / replayed`。`record_memory_feedback(Used/Ignored)` 与 `MemoryUsage.{used_count,ignored_count}` 区分“被返回”和“实际用到”；强度含反馈权重，不再只是 ln(召回次数) × 时间衰减。
- **证据化承诺 / 知情人**：`settle_commitment` 对 Fulfilled / Broken 强制 Episode 证据、原因与历史证据字段；`CommitmentRequest.known_to` 控制 Character 下的读者。`audit_game_memory` 只读提示 world 事实未转信念、孤立观察、过期 Open 承诺、无证据结算、`settlement_evidence_corrected`、`derived_observation_source_inactive`、`summary_evidence_unavailable_to_reader`、`relationship_evidence_corrected`、幽灵替代事件等。
- **角色级遗忘**：`forget_memory_for_actor / restore_memory_for_actor / actor_suppressions` 按角色隐藏 / 恢复记忆，不删共享存储；v0.5 是显式遗忘，仍不自动按阈值后台归档。
- **GAME_VERSION=4（v0.7）**：v1 / v2 / v3 旧状态自动加载缺省字段并写回 v4；摘要历史、更正、触发回执、遗忘结果 / 反馈、公开 / 私下关系、阵营声望、地点图、转述来源、保存槽宿主存档引用都随 commit / discard / save / load。自动遗忘策略参数只是调用参数，不持久化；持久化的是 apply 产生的 suppression。中断读档自动恢复报告用 `take_recovery_report()` 取走；`HostStateRef` 本身只做显式绑定核对。新增的 `save_game_bundle / load_game_bundle / host_payload / pending_host_payload / acknowledge_host_applied` 可把宿主真实状态字节按 SHA-256 内容寻址存为自包含存档包，并随存档槽原子发布、核验后读回，宿主确认应用前持久阻止其他变更；旧的 `save_game_with_host_state` 仍不读取或复制外部宿主文件。为保护新私有来源与待应用字段，当前 v0.8.2 的 `GAME_VERSION` 升为 5，v1-v4 自动迁移，旧二进制拒绝 v5。详细信息见 [游戏接入层](GAME_MEMORY.md)。
- **v0.8 的资源边界**：`GameMemory` 写回前检查完整状态不超过 `MAX_GAME_STATE_BYTES`（32 MiB）、pending 变化条目不超过 `MAX_PENDING_GAME_MUTATIONS`（1024）；超限返回 `InvalidInput`。这是对模型驱动缓冲写放大的总预算，不是单字段配额或 Hub 直接层的通用限制。
- **v0.8 多 NPC 扩展**：`recall_for` / 触发提醒 / 反馈 / 遗忘预览 / 观察查重均按目标角色构造有效集合，不再深拷贝全局成对关系与所有观察；但部分过滤仍遍历全表，不是索引 / 复杂度降阶。新增原子批量 `trigger_recalls` / `observe_many`（每批 ≤ `MAX_GAME_BATCH_REQUESTS = 256`），全部成功只写盘一次、失败恢复整批前内存；单 NPC 继续使用原单次 API 即可。

### 14b. `GameMemory` 游戏认知层（v0.4.0 兼容说明）

- **观察 / 认知**：`observe(ObservationRequest)` 把角色与 Episode 关联为 `Witnessed / Heard / Read / Inferred`，记录 source actor / note、confidence、learned_at、回合；来源须已注册、不能是本人，获知时间在事件与当前回合之间，Episode 可已提交或本回合更早缓冲。同一事件只存一份，角色观察可分别不同；同一 `(actor, episode)` 只允许一条 Active 观察（多来源合并 note，先撤回再新建；旧重复项按渠道 / 置信度 / 时间 / ID 固定选优）。`retract_observation` 保留审计记录并默认不再召回；重复幂等、同 ID 不复用。v0.4 当时默认 Episode 可见性为 scope OR Active 观察，`RecallOptions::observed_only(true)` 只取有观察的 Episode；当前默认 Character 只取该角色 Active 观察，显式 `RecallOptions::world` 才用 scope OR 观察（观察可让角色知道 scope 外事件，不撤销 scope 本身授权）。
- **触发召回 / 使用强度**：`trigger_recall` 接受 `SceneEnter / MeetActor / DialogueCue / ActionFailure / CommitmentDue / Manual`，按事件给默认线索 / 意图（ActionFailure→Reflection，CommitmentDue→Planning），写按角色 × 来源 × ID 的使用记录；`strength = ln(1 + recall_count + 2*used_count) × 0.5^(回合年龄/8) × clamp(1 + 0.15*used_count - 0.10*ignored_count, 0.25, 4)`，排序乘 1+0.08×strength，不改生命周期重要度。使用记录在回合内缓冲，commit 应用 / discard 回滚；无 pending 时立即写。`recall_for / due_* / trigger_recall` 在 pending 时以 pending 回合 / 游戏时间及承诺 / 关系 / 观察 / 摘要 / 使用 / 回执叠加作为有效视图，age 不会在提交前多算一回合、到期与时间窗不会落后；未写 Hub 的知识 / Episode 仍只在 commit 后可见。`RecallBundle` 含 observations / summaries / explanations，提示展示渠道 / 来源 / 置信度 / 强度 / 步骤进度 / 最近关系原因。
- **叙事摘要**：`set_story_summary(StorySummaryRequest)` 支持 Chapter / Quest / Session / Arc、至少一条已存在 / 本回合先前 Episode 证据、重要度、tags、有效时间窗、revision。同 Active ID 修订 revision+1（到达 u32 上限返回错误）；`invalidate_story_summary` 原因必填，可指定 Active 的 `superseded_by`，已失效 ID 不能复活。召回只取 Active 且有效时间在窗口内的摘要；校验保证 Active 摘要不带替代 / 失效原因，失效替代必须存在且不自指。摘要文本由宿主提供，不自动生成或验证文本蕴含。
- **关系历史 / 承诺计划**：`set_relationship_with_context` / `adjust_relationship_with_context` / `remove_relationship_with_context` 追加 before / after / kind / reason / episode_id 的 `RelationshipEvent`，原方法兼容；当前 `Relationship.last_reason` 进提示。承诺可带有序 `steps`（description、condition、optional、due_at、状态、note），`add_commitment_step` / `update_commitment_step` 仅 Open；`set_commitment_status_with_reason`、`update_commitment(...reason)`、步骤变更、自动 Expired 都追加 `CommitmentEvent`。`due_commitments` 与 `due_commitment_steps` 给窗口内到期提醒（步骤只取 Pending / Blocked）；仍由宿主显式触发，不后台调度。
- **幂等事件 / 确定性**：`ingest_event(EventIngestRequest)` 按调用方 idempotency_key + Episode 原始请求 SHA-256 + 规范化 source_event_id / parent_event_ids / sequence 去重，四项任一不同都拒绝；同键同请求（pending 或 committed）重放返回 EventReceipt，支持已存在或本回合先前父事件。`event_receipts / event_receipt_for_episode` 可查；同分 / 同游戏时间按 sequence 降序。自动 ID 由域 + turn + game_time + nonce 的 SHA-256 确定生成，便于重放。重开既校验已提交快照也把 pending 投影后校验，损坏记录不能经 commit 洗成已提交。完整说明见 [游戏接入层](GAME_MEMORY.md)，示例见 `examples/game_cognition.rs`。
- **边界（v0.4 兼容说明）**：观察 / 摘要 / 原因 / 步骤全部是宿主或 GM 写入，不自动感知、抽事实、判谎、生成循环计划或改态度；v0.4 当时游戏关系只有三维有向数值、无阵营 / 声望图，当前 v0.6 / v0.7 能力见 14a；`game/state.json` 不属 Hub doctor / clear_all，随 GameMemory 保存槽回滚；历史 / 使用记录没有自动压缩配额。

### 15. 引擎无关句柄与长回合保留基准（v0.8.2）

- **句柄协议**：独立 workspace 包 `agfm-engine-bridge`（lib `agfm_engine_bridge`）提供引擎类型，核心包不反向依赖。`EngineMemory::open` 独占工作区；`execute(EngineCommand)` 类型化调用，`execute_json` 收发内部 `op` 标签命令和统一 `{protocol_version:1,ok,result?,error?}` 信封。跨语言请求必须由 `encode_command` 或桥接层显式携带 `protocol_version: 1`；缺失 `invalid_command`，其他版本 `unsupported_protocol_version`，响应也必带版本。覆盖注册角色、开回合、知识 / 嵌套信念、Episode、幂等事件、因果邻接、角色召回、提交 / 丢弃、状态，以及 `save / load / pending_host_payload` 的同一原子宿主存档栅栏。确认必须带完整 `expected HostStateRef`，过期／不同代确认是 `invalid_input`，不能解除新恢复；无待应用时幂等重放成功。严格信封解析只对成功返回 result。错误码稳定、消息仅诊断；坏 JSON 也返回 `invalid_command`，不退出宿主。字节字段在 JSON 中是数字数组。无 C ABI、内部锁、异步调度或第二轮业务语义，桥接层与调用线程由引擎负责。
- **长回合基准**：`cargo run --release --example retention_benchmark -- 720 42` 用固定 seed 运行确定性知识 / Episode / 嵌套归因写入、周期性 Character 模式召回检查与至少两次重开（半程一次 + 最终关闭重开后再检查）。三类最早锚点都经 Alice 的默认可见性（最早 Episode 有 Witnessed 观察），报告命中、样本延迟与工作区字节；任一锚点未命中或重开次数不足非零退出。它检查保留而非统计显著性、通用吞吐或 SLA，不能代替目标引擎上的性能验收。
