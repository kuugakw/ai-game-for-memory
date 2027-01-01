# 更新记录

## 0.8.2 — 2027-01-01 · 游戏认知与存档能力、选择性独立内核原型、性能与结构收整

- **发布验证**：Windows MSVC 与 WSL Debian、Rust 1.85.1 下完成正式版门禁；默认 feature 工作区 **305 项**（78 单元 + 226 集成 + 1 文档），开启 `core-shadow` 为 **308 项**（额外 3 项真实 `agfm-core 0.11.2` 集成测试），核心-only 为 **51 项** lib 测试；fmt、clippy、rustdoc、10 个示例、`cargo package --locked` 与 crates.io publish dry-run 通过。完整说明、兼容性与升级须知见 [v0.8.2 发布说明](docs/release-notes-v0.8.2.md)。
- **游戏派生知识证据审计（只读）**：`audit_game_memory` 现在检查已提交知识与本回合 pending `Remember` 的 `kind="episode"` 证据。引用已经撤回／更正的事件报告 `derived_knowledge_source_inactive`；引用不存在且没有更正记录的报告 `derived_knowledge_source_missing`；非 Episode 证据与其他既有审计项不变。借鉴独立内核“派生知识证据失效”的问题意识，但读取游戏自己的更正账本与有效事件投影；不自动软归档、删文或改变召回。新增默认集成测试，工作区默认门禁 **305 项**。
- **可选 `core-shadow`：真实依赖 `agfm-core 0.11.2` 的最小影子库原型**：feature 默认关闭，开启后才编译 crates.io pinned 依赖；旧内嵌内核、默认依赖树、磁盘格式、游戏回合、召回、存档与桥接不切换。`sync_core_shadow_world_facts` 只复制已提交、Active、world、无 holder／perspective／uncertainty／有效期／外部向量的简单事实到独立 `game/core-shadow` workspace，记录派生清单并按 doc_id 幂等更新／移除；`search_core_shadow_world_facts` 由真实内核做 BM25，仅作宿主审计，不是 Character／World 召回。目标必须是专用真实目录或空目录，已有旧格式／旧游戏标记、非 `agfm-core` schema 7 在调用内核前拒绝；pending／维护／读档／待宿主确认时 fail-closed，搜索不自动建库。新增 3 项 feature 集成测试（筛选、幂等更新、pending 拒绝、旧目标零污染、不改游戏状态），CI 两平台运行该 feature 测试与 Clippy；默认测试数不计这 3 项。边界、启用方式与后续候选见 [CORE_SHADOW.md](docs/CORE_SHADOW.md)。

- **架构盘点：记录两仓边界与“按游戏价值选择性复用”原则**：更新 [两仓边界对照](docs/CORE_BOUNDARY.md)，记录当前仓库尚未依赖 `agfm-core`；最小依赖试编译在库目标出现约 77 个结构性错误，涉及 scope / holder / perspective 与 namespace 权限、游戏时间与作用域、pending DTO 的 serde 形状、Hub 恢复／预检钩子，以及 `ai-game-for-memory` schema 3 与 `agfm-core` schema 7 的磁盘格式差异。目标不是把通用内核的全部能力搬进游戏，也不是删除所有游戏化通用实现：角色视角、观察、关系、承诺、回合和存档等深度语义继续由游戏层负责，只对正确性、恢复、性能或维护成本有明确收益的候选逐项验证后复用，没选中的能力不必跟进。本轮只完成对照与原则修正，没有删除旧模块、添加依赖、改版本或发布。
- **普通缓冲写只回滚实际修改的状态分区（不改公开 API、磁盘 JSON 或 fsync）**：新增 `write_pending_change` 与 `write_current_change` 两个原地事务入口。前者只复制 `pending` 作为失败回滚副本，闭包修改失败或整状态写盘失败都恢复原 pending；后者只复制 `current` 快照，不复制 pending 与存档槽。25 个只改 pending 的写入入口（知识 / Episode 缓冲、承诺与步骤、关系、故事摘要、观察、遗忘、幂等事件回执、阵营声望等）与 9 个只改 current 的入口（角色、scope、场景、阵营、地点、图连接及无 pending 时的记忆使用反馈）已迁移，成功时写出的整状态字节与原先 clone→修改→write→assign 相同。新增 1 项模块回归：在已有 pending 时让普通 `remember` 与 `register_actor` 的目标写失败，确认完整内存状态字节、已有缓冲和可见性均恢复且未写 Hub。临时 debug 微基准（约 5 MB 的 current + saves、空 pending、40 次纯克隆）显示整状态克隆约 50–174 ms，而 pending 克隆约 0.0–0.1 ms；端到端整状态写仍由序列化与 fsync 主导并受机器负载波动影响，不把该复制收益外推成固定延迟加速。默认 feature 工作区 **304 项**测试通过。
- **游戏状态写入减少重复克隆与序列化分配（不改公开 API、磁盘 JSON 形状或 fsync 语义）**：`GameStateStore` 持有一份仅在内存复用、每次写入后清空内容的 pretty JSON 缓冲区；首次打开时已编码的容量直接复用，写回、恢复后重算预算和提交门都经同一缓冲，避免每次整状态写盘都重新分配并扩容。`begin_turn` 原地设置 pending 后写当前状态，失败只回退该字段；`discard_turn` 暂时取出 pending 后直接写无 pending 的当前状态，失败恢复原 pending，不再克隆整份状态。`commit_turn` 不再克隆整份状态来写 `commit_started=true` 提交门，而是原地置位并持久化，失败回退；最终快照在暂时取出 pending 后克隆，因此不再把整份 pending 再复制进最终快照，Hub 成功但最终写盘失败时把未经消费的原 pending 放回内存，维持 `commit_started=true` 的磁盘一致重试语义。隔离 fsync 的 release 失败写路径微基准（约 3 MB 状态、60 次，写入目标父路径故意无效）：纯编码约 402 → 263 ms，`begin_turn` 失败约 507 → 248 ms，最终提交失败约 518 → 375 ms；重复运行方向一致。该微基准测内存复制／序列化，不代表整次持久化延迟或 SLA；端到端仍主要受逐次 fsync 与机器磁盘波动影响。新增 3 项模块回归覆盖提交门／最终提交／begin-discard 的写失败内存与磁盘回滚。默认 feature 工作区 **303 项**测试通过。
- **热点路径继续收敛：知识视角桶与 World 轻量召回（不改公开 API、评分或磁盘格式）**：`KnowledgeStore` 为规范化 `(category, scope, perspective/holder chain)` 维护按 `doc_id` 有序的视角桶，并在安装 / 覆盖 / 元数据移动 / 删除 / 清空 / 重开时同步更新；`remember`、游戏预检和元数据移动的同文与 Jaccard 候选只在目标视角桶内查找，旧文档的标签与分类仍不参与正文冲突。World 召回不再对每个可访问 scope 分别克隆全部 Episode：新增内部多作用域轻量查询，一次扫描后仍按各 scope 自己的候选集合计算 BM25 文档频率与平均长度，返回 ID 和原始分数，再由角色加成统一排序，最终只为 `max_episodes` 内的条目克隆完整正文与生成 snippet；公开 Episode `search` 仍保留 top_k 选择后物化，原始分数与逐 scope 查询逐位一致。Windows 本机 release 临时基准：1000 篇分布在 1000 个视角的累计写入约 10.4 → 8.0 秒，2000 篇／2000 视角约 28.3–28.8 → 20.6–21.7 秒（逐文档 fsync 仍占主要成本）；400 Episode／32 可见 scope 的 World 召回暖样本均值约 29.8 → 1.18 ms，800 Episode／32 scope 约 56.1 → 3.26 ms（单机单次诊断观察，非 SLA）。新增 2 项单元回归（视角桶生命周期与索引一致；多 scope 原始分数与独立查询逐位一致）。默认 feature 工作区 **300 项**测试通过。
- **热点路径性能优化（不改公开 API、评分或磁盘格式）**：知识 BM25 / Vector / Hybrid 检索先在轻量评分行上按最终分数与 `doc_id` 选取 top_k，再只为入选条目克隆完整 `SearchHit` 与生成 snippet；Episode 检索同样把完整 Episode 克隆和 snippet 延后到 top_k 选择之后。知识写入在内存 `DocIndex` 中复用规范化正文与仅正文的 token 集合，使同文检查及 Jaccard 冲突扫描不再逐篇重新规范化 / 分词；标签和分类仍只进入检索索引，不混入正文冲突比较。召回每次只扫描角色有效观察闭包一次，建立 `episode → 最佳 Active 观察` 索引，保留渠道、置信度、获知时间、ID 决胜与断链 fail-closed；使用强度在召回开始时预计算，关系排序和抑制检查不再在比较器内反复拼 key，回执序号表改用引用 HashMap 且只在确有 Episode 候选时构建。Windows 本机 release 复测：2000 篇全命中文档的 Hybrid `top_k=1` 微基准约 7.14 → 1.50 ms，32 NPC 顺序模式单角色召回约 867 → 342 µs（单次诊断观察，非 SLA）；新增 3 项单元回归（缓存 Jaccard 与现算逐位一致且排除标签分类、观察索引与逐条选择一致并保留旧重复项决胜）。默认 feature 工作区 **298 项**测试通过。
- **架构收口：Episode 更正状态机抽为 `game/cognition/correction.rs`**：将 `cascade_summary_invalidation / retract_episode / correct_episode / apply_episode_correction / episode_corrections / get_episode_correction` 共约 235 行从 `game/cognition.rs` 移入其子模块。事实性撤回、原 Active 观察级联撤回、引用该 Episode 的 Active 摘要失效、同一回合替代 Episode 的参数预检 / 缓冲和更正查询保持原语义；模块复用父模块的有效更正 / 摘要视图与 `pending_turn_for_mutation`，只经 `write_state` 写游戏层。唯一直接的 Hub 访问是幂等重试时只读 `get_episode(replacement_id)` 比较已提交替代事件，不提交 Hub 写入。共享的有效更正读取助手留在父模块，其他领域不改归属。架构测试要求父模块不得重定义更正入口；`cognition.rs` 从约 2,635 行降至约 2,395 行，默认 API、磁盘格式与核心-only feature 边界不变。
- **架构收口：角色观察状态机抽为 `game/cognition/observation.rs`**：将 `observe / observe_many / observe_inner / retell_observation / observation_chain / retract_observation / observations / get_observation` 共约 480 行从 `game/cognition.rs` 移入其子模块，公开方法路径、请求校验、派生置信度衰减、撤回幂等修复、批量回滚与持久化格式均不变。多领域共用的有效观察视图、`best_observation`、`StateWriteMode` 与 `run_state_batch` 留在父模块；编译验证后也把误随观察块移动的共享批量事务归位。观察模块只经父模块的回合写保护和 `write_state` 修改游戏状态，不直接触达 Hub 或文件；架构测试禁止父模块重新定义观察入口。`cognition.rs` 从约 3,080 行降至约 2,635 行；默认 API、磁盘格式与核心-only feature 边界不变。
- **架构收口：角色召回抽为只读 `game/recall.rs`**：将约 700 行的 `GameMemory::recall_for` 与仅由它使用的 `score_episode_candidate` 从 `game/mod.rs` 移入独立模块，仍由公开 `GameMemory::recall_for(&self, ...)` 调用。模块继续集中处理角色 scope、场景、Character / World 可见性、有效期、pending 有效叠加、候选合并、解释、Episode 评分、引用与排序，不改变任何阈值、原因文本或输出；它不写盘、不提交使用强度 / 回执，后者仍归显式 trigger 写路径。共享 `ProjectedKnowledge`、承诺标签与 cognition 的 effective 助手留在原所有者，架构测试禁止主模块重定义召回实现并禁止召回模块持久写入。主入口降至约 1,970 行，默认 API、磁盘格式与核心-only feature 不变。
- **架构收口：模型上下文投影抽为只读 `game/prompt.rs`**：将 `RecallBundle::render_prompt` 与 `truncate_to_estimated_tokens` 从 `game/mod.rs` 移入独立模块，仍由公开 `RecallBundle` 方法调用，不改提示文本、条目顺序、省略 ID 或启发式 token 预算。该模块只消费已召回结果，不拥有可见性 / 评分 / pending / 存储逻辑；架构测试要求主模块不再包含提示渲染实现，并禁止投影模块访问 Hub、写状态或原子写。主入口从约 3,070 行降至约 2,750 行，默认 API、磁盘格式与核心-only feature 边界不变。
- **核心-only 编译边界**：根包新增默认 feature `game`；默认构建与公开 API 不变，设置 `default-features = false` 时不再编译或导出 `game` 模块、`GameMemory` 及仅供游戏层调用的 `pub(crate)` 预检 / 快照助手，通用 `MemoryHub` 与 `agfm` CLI 可独立构建。bridge 显式声明 `features = ["game"]`，不会因使用方只依赖核心而意外丢失游戏外观。CI 与两平台本地门禁新增核心-only check / 51 项 lib 测试 / clippy / rustdoc；README 与设计说明同步为同一发布包内的可选模块边界，不是拆分成两个 crate。
- **核心 / 游戏边界：工作区所有权栅栏与可恢复维护**：普通 `MemoryHub::open / with_config` 发现已有 `game/state.json` 时返回 `MemoryError::Config`，在加载、清空、恢复或升级元数据前拒绝接管；只有包内 `with_config_for_game` 供 `GameMemory` 使用，避免普通 Hub 清理或 checkpoint 恢复游戏工作区的核心半边真相。`GameMemory::maintain` 先在游戏状态中持久化 `pending_maintenance`（原回合、固定游戏时间、生命周期 / 可选巩固策略），再写 Hub 并提交到期承诺 / 历史；核心调用失败或中间退出后，`open` 或重试 `maintain` 幂等继续原策略，重试另传策略不会生效。自动完成报告用新增 `take_maintenance_recovery_report()` 一次性取走；其它写入在意图状态下被拒绝或先自动恢复。策略先通过普通状态预算，意图未写成不触碰 Hub。`GAME_VERSION` 保持 5，旧文件缺字段默认 None。新增 `tests/game_core_boundary.rs` 与模块内 3 项恢复回归；架构测试补充普通构造入口 / 包内游戏构造入口、状态写入维护闸门及更多核心模块反向依赖检查。设计说明同步纠正“单 crate 库”的陈旧描述。
- **架构收口：游戏状态不变量成为纯验证模块**：将 `validate_attitude / validate_snapshot / validate_host_state_ref / validate_state` 共约 650 行从 `game/mod.rs` 移入 `game/validation.rs`，统一以 `pub(super)` 供状态仓库、回合提交、社交写入、存档 / 宿主包与测试调用；仍返回原有错误类型与文本，未改任何长度、时间、视角、证据、预算或投影规则。仅用于存档恢复错误分类的 `hub_restore_outcome_unknown` 同时移回 `GameArchive`。主模块降至约 2,800 行；架构测试要求验证模块保持纯函数（无文件 I/O、原子写或 Hub），主模块不得重新定义这些校验器。
- **架构收口：存档与恢复编排抽为 `GameArchive`**：保存槽绑定、普通 / 托管宿主负载分支、自动保护槽、恢复意图 `pending_load`、Hub checkpoint 恢复、中断后预算刷新与一次性恢复报告流程从 `game/mod.rs` 移入 `game/archive.rs`。`GameArchive<'a>` 只借用 `GameMemory`，不拥有状态 / 锁，也没有析构时隐式提交；公开 `save_game / save_game_with_host_state / load_game` 和内部原子包 / 恢复入口均为薄委托。原有恢复顺序、`__safety_*` 保护、失败回滚策略、宿主未确认栅栏，以及 `GAME_VERSION = 5` / `SCHEMA_VERSION = 3` 磁盘格式保持不变。主模块降至约 3,500 行；架构测试禁止主模块重新包含 checkpoint 恢复实现，并确认存档模块只经受保护的 `write_state` 写盘。
- **架构收口：状态仓库与社交领域拆分**：新增 `game/store.rs` 的 `GameStateStore`，独占当前 `GameStateFile`、`state.json` 路径、序列化、体积 / pending 兼容预算、一次性恢复报告与原子写；`GameMemory` 仍私有持有 Hub 并先执行隔离门，再委托仓库落盘。`GameMemory` 通过内部 `Deref` 保持既有字段访问语法，仓库字段 / 方法均为 `pub(super)`，不新增公开入口，也不改变 `state.json` 字节格式。承诺、关系态度、派系声望、地点连接及历史编排整体迁入 `game/social.rs` 的领域 `impl`，只经 `GameMemory::write_state` 写盘，不直接访问 Hub / 路径。主模块从约 4,900 行降到约 3,700 行；状态所有权、Hub 门禁、事务排序与社交规则现在分别落在 store / 主入口 / turn / social，仍共享一个锁与可重放恢复，并非多个事务域。
- **架构收口：独立 bridge workspace 与回合事务对象**：`EngineMemory`、`EngineCommand`、`EngineReply`、`EngineEnvelope`、`EngineError` 与 `ENGINE_PROTOCOL_VERSION` 从核心 `src/engine.rs` 移入独立包 `agfm-engine-bridge`（`bridge/src/lib.rs`，lib `agfm_engine_bridge`）；它单向依赖 `ai-game-for-memory` 公开 API，核心不再拥有或导出引擎协议模块。根包与 bridge 组成 Cargo workspace，分别以 `exclude = ["bridge"]` 和路径依赖划清发布内容；bridge 暂 `publish = false`，避免在所需核心 API 发布前把不可安装的包发到 crates.io。调用方改从 `agfm_engine_bridge` 导入引擎类型，核心 API 与磁盘格式不变。游戏回合提交主体从 `src/game/mod.rs` 移到 `src/game/turn.rs` 的短生命周期 `TurnTransaction`：独占提交门、Hub 写入顺序、pending 应用与最后状态写盘，`GameMemory::commit_turn` 仅委托；它不拥有新状态 / 锁，不改变跨文件可重放恢复语义。CI 显式以 `--workspace` 检查、测试、文档，并以 `-p ai-game-for-memory` 打包与发布 dry-run；架构边界测试同步约束桥接依赖方向、workspace 归属和事务入口。
- **架构收口：连续性账本与版本化引擎线协议**：将 `GameSnapshot` / `PendingTurn` 中持续增长的观察、摘要、两类事件历史、使用强度、回执、更正、遗忘与阵营地点字段提为 `game/continuity.rs` 的 `GameContinuityState / PendingContinuity` 子状态，提交合并由 `GameContinuityState::apply_pending` 独占，核心回合只保留角色 / 场景 / 时间 / 关系 / 承诺 / 待写记忆与提交门。为保持 `GAME_VERSION = 5` 旧 JSON 零迁移，子状态用 `#[serde(flatten)]` 写回原扁平字段；这不是把 game 与 Hub 文件合成事务，跨文件仍靠幂等重放恢复。新增 `tests/architecture_boundaries.rs` 静态边界与总览版本漂移检查，更新架构总览纳入 `GameMemory / EngineMemory / continuity / bundle`。`EngineEnvelope` 新增 `protocol_version = ENGINE_PROTOCOL_VERSION = 1`；所有 `execute_json` 请求必须顶层携带同一 `protocol_version`，`EngineMemory::encode_command` 负责编码；缺失为 `invalid_command`、其他版本为 `unsupported_protocol_version`，在反序列化业务命令前拒绝；响应即使失败也回报版本，`parse_envelope` 核验它。类型化 `execute` 不经过线格式。
- **引擎无关句柄与 JSON 协议**：新增安全 Rust `EngineMemory` / `EngineCommand` / `EngineReply` / `EngineEnvelope` / `EngineError`。`execute_json` 接受内部 `op` 标签命令并总返回带当前 `protocol_version` 的 `{protocol_version,ok,result?,error?}`（后一项架构收口要求请求也显式带版本）；坏 JSON / 未知命令为 `invalid_command`，底层 `MemoryError` 映射为 io / json / config / invalid_input / locked / not_found / corrupt / unsupported_format，消息仅供人读。`parse_envelope` 严格验证成功 / 失败信封并只向成功调用返回 `result`。类型化 `execute` 覆盖注册角色、开回合、知识 / 嵌套信念、Episode、幂等事件、因果邻接、角色召回、提交 / 丢弃、状态，以及带原始字节的 `save_game_bundle / load_game_bundle / pending_host_payload` 持久栅栏。`acknowledge_host_applied` 必须携带宿主实际应用的完整 `HostStateRef { state_id, revision, digest }`：当前无待应用时可幂等重放，但若新加载的引用不同则 `invalid_input`，迟到旧确认不能解除新恢复栅栏。JSON 字节以 `Vec<u8>` 数字数组传递。它是引擎桥接的协议入口，不增加 C ABI、异步调度、线程池或第二套存储语义。
- **确定性长回合保留基准**：新增 `examples/retention_benchmark.rs`，固定 seed 每回合写入无共同词的新知识与周期性 Episode / 嵌套归因；最早 Episode 由 Alice Witnessed 观察，三类锚点全部按默认 Character 可见性召回（知识、精确 perspective 嵌套归因、Character Episode）。约 10 个检查点之外保证一次中途重开与最终关闭重开后再检查，`reopens >= 2` 纳入通过条件；rounds 至少 3。输出 JSON 的命中数、p50 / p95 / max 样本延迟、工作区字节。任意锚点丢失或重开条件不满足非零退出。它测量显式工作负载的功能保留与样本延迟，不是统计显著、长期性能保证或概率校准。
- **嵌套信念与离散不确定度**：`KnowledgeDoc / RememberRequest / SearchHit` 新增可选 `perspective: Vec<String>`（外 → 内，最多 `MAX_BELIEF_NESTING = 8` 层）与 `uncertainty: Option<BeliefUncertainty>`（`Speculative / Uncertain / Probable / Confident`）；`.perspective([..])` 定义“Alice 认为 Bob 相信…”，`.uncertainty(..)` 只是宿主声明的有序语气，不换算概率、不改 `confidence`、不参与 BM25 / trust 权重。`holder` 始终是最外层持有者，单层 perspective 规范回旧 holder；内层被提及不获得读取权，Character/World 仍只允许事实与该角色最外层持有的卡片。`KnowledgeView::perspective` 可精确选链；`RecallOptions::belief_perspective` 只在原 scope / holder 可见性内继续收窄。视角链进入同槽冲突、自动 ID 与 `KnowledgeUpdate::perspective`（修改 holder 会收敛旧链），`uncertainty` 可独立更新 / 清除。两个新字段 serde default 且空值不序列化，旧知识 JSON / pending RememberRequest 兼容；未发布 Hub `SCHEMA_VERSION=3` / `GAME_VERSION=5` 已防旧二进制丢弃新字段。
- **结构化事件角色与直接因果**：`EpisodeRole` 提供 `Actor / Patient / Target / Beneficiary / Witness`，`EpisodeParticipantRole` 把“谁在事件中担任什么角色”作为独立于摘要、标签和自由 `details` 的可选强类型数据；`EpisodeRequest::role(actor, role)` 自动并入普通参与者，`Episode` / `EpisodeRequest` 的 `participant_roles / caused_by` 缺省为空、serde 默认并跳过空值，旧 Episode 文件、旧 pending EpisodeRequest JSON 与旧请求幂等哈希均无需改写。`EpisodeRequest::caused_by(id)` 与 `Episode.caused_by` 保存直接前置事件；`GameMemory` 写入要求前置已提交或是本回合更早的缓冲事件，拒绝空 / 重复 / 自引用，不把计划中的未来事件冒充原因。`EventIngestRequest.parent_event_ids` 保持兼容并与内联 `caused_by` 对齐：只给旧字段时回填 Episode，只给内联时回填回执，两者都给必须一致；幂等哈希绑定回填后的有效正文，同时兼容旧版无内联 causes 的哈希，所以同一有效正文从旧 parent-only / 新 inline-only / 双给形状可互相重放，其余变化拒绝。`GameMemory::episode_causality` 返回直接前置与直接结果（含 pending，已归档 / 撤回保留历史也保留边），不解析摘要、不推断、不做传递闭包；旧版仅在 `EventReceipt` 保存的父边在已提交与 pending 查询 / 邻接及 `recall_for` 中回退投影，不迁移改写旧事件文件。`EpisodeSearchOptions::role(participant, role)` 支持按角色精确过滤；召回携带完整 `participant_roles / caused_by`。为防 v0.8.1 旧二进制重写 Episode / pending 时静默丢掉新字段，未发布 Hub `SCHEMA_VERSION` 从 2 升为 **3**；v1 / v2 自动迁移写回，旧二进制拒绝 v3。
- **自包含原子存档包**：新增 `GameMemory::save_game_bundle(save_id, label, state_id, revision, payload)`、`load_game_bundle`、`host_payload`、`pending_host_apply`、`pending_host_payload`、`acknowledge_host_applied` 与 `prune_orphan_host_payloads`。宿主状态作为不透明原始字节写入 `game/host_payloads/<sha256>.bin`（内容寻址、原子写 + fsync），随后创建 MemoryHub checkpoint，并以一次 `game/state.json` 原子替换发布槽；崩溃在指针提交前只会留下下次 open 尽力回收的孤儿 / 临时文件，仍被任一槽引用的共享负载不会删除，瞬时占用不阻塞打开。读包先核对完整 SHA-256，再恢复记忆并返回 `GameBundleLoadReport { game, host_payload }`；缺失或篡改在恢复记忆 / 创建安全槽前返回 `Corrupt`。`.digest` 是库计算的负载 SHA-256；零字节合法，负载不压缩 / 加密、不受 32 MiB 状态预算约束。读包成功会持久化 `pending_host_apply`，宿主应用字节并调用 `acknowledge_host_applied` 前所有会改变游戏状态 / Hub 的公共 `&mut self` 入口都在副作用前拒绝（含 `commit_turn / maintain / host_confirm_knowledge / record_memory_feedback` 与批量 trigger）；崩溃或重开后可用 `pending_host_payload()` 重取已核验的同一字节继续恢复。托管来源用私有槽标记保存，不靠摘要格式猜测，旧 SHA-256 外部绑定不会被误认。`save_game_with_host_state` 的外部引用语义不变；宿主把字节应用到自己的运行时 / 文件仍须使用幂等加载或原子替换。
- **游戏状态版本**：为不让仍只认识旧字段的已发布二进制静默丢弃托管来源标记、待宿主应用意图并误清理负载，`GAME_VERSION` 从 4 升为 **5**；v1 / v2 / v3 / v4 缺字段自动迁移并写回 v5，旧二进制会拒绝 v5。底层 Hub `SCHEMA_VERSION` 不变。
- **回归与示例**：`tests/game_save_bundle.rs` 5 项覆盖二进制 / 空负载往返、重开与重新取字节、篡改 / 缺失在读档前拒绝、覆盖与共享内容寻址的孤儿 / 临时文件回收、无效请求不留负载、旧普通 / 外部绑定读取边界，待宿主应用意图跨重开阻止状态分歧直到显式确认，以及 `maintain / host_confirm_knowledge` 等直写 Hub 入口在确认前不留任何副作用；模块内新增 1 项模拟 `requires_host_apply` 读档中断并在 open 中转入持久待应用项的恢复回归；`examples/game_memory.rs` 改用原子存档包演示。`tests/game_structured_events.rs` 5 项覆盖类型化角色持久化与精确过滤、同回合因果前置 / 反查结果、自引用 / 重复 / 未知前置拒绝且 pending 不变、重开保留、内联与旧回执父字段兼容 / 冲突拒绝 / 跨形状幂等重放、旧 Episode 只有回执保存父边时读取投影仍可见且旧文件字节不变，以及旧 pending EpisodeRequest JSON 仍可打开并在提交前 / 后回退回执因果边。`tests/game_nested_beliefs.rs` 5 项覆盖视角链 / 离散语气的落盘与重开、精确 KnowledgeView 过滤、内层与旁观角色不获得读取权、Recall 透视收窄、单层规范与旧 JSON，视角进入冲突与自动 ID、holder / perspective 元数据一致更新，非法链 / 超深度在缓冲前拒绝且 pending 不变，以及确认覆盖跨嵌套链迁移时回合投影不误撞并可提交 / 重开。`bridge/tests/adapter.rs` 4 项覆盖 JSON 闭环（注册 / 开回合 / 嵌套信念 / Episode 因果 / 幂等事件重放 / 召回 / 提交）、原子保存后继续推进再读档恢复旧世界、宿主未确认时跨进程重开仍阻止推进并可重取原字节、严格信封校验、坏 JSON / 非法视角稳定错误包与 pending 不变、两代加载间迟到旧确认不能解新栅栏，以及工作区独占锁释放。

## 0.8.1 — 2026-12-25 · 恢复与持久化加固、生命周期及更正修正

- **依赖与 CI 维护**：`fs4` 0.13 升至 1.1.1，锁接口迁移到 `FileExt::try_lock` / `try_lock_shared` 与 `TryLockError`；只有 `WouldBlock` 映射为已有的 `Locked` / 诊断占用，其他 I/O 错误继续向上返回。`sha2` 升至并精确锁定仍支持 Rust 1.85.1 的 0.11.0，并通过 Dependabot 规则暂不追需要 Rust 1.88 的 0.11.1+；`actions/checkout` 升至 v7.0.1 并维持完整 commit SHA pin。未修改状态格式、公开 API 或 MSRV。
- **中断提交 / 读档的隔离收口**：`commit_started=true` 的 pending 回合现在冻结，所有缓冲写入口只允许重试 `commit_turn`，不能追加会绕过首轮顺序预检的操作；`GameMemory` 的两种落盘入口统一拒绝已 poisoned 的 `MemoryHub`，失败读档仍保留恢复意图，不再被下一次读档 / 宿主管理操作误清。`clear_all` / restore 恢复扫描不再用 `is_dir()` 把目录类型查询错误吞成“不是事务目录”，只有明确目录才入队；清单读取只有确认 NotFound 才按无清单处理。未提交回滚后的备份 / 已提交事务清理失败不再忽略，避免打开成功后在下次重启延迟回滚新写入。
- **回归 / 验证**：新增固定 SHA-256 已知答案向量、poisoned `GameMemory` 写入门与恢复意图回归、无清单 clear 事务壳清理回归，并扩展现有中断 commit 重试测试覆盖 remember / 反馈 / 新触发冻结。
- **只读 doctor 边界**：明确无 `.agfm.lock`（含锁文件被外部删除 / 替换）时只读诊断无法与首次 open 或仍持旧 inode 锁的写者协调；`busy=false` 不能证明无活跃写者。已有且路径未替换的锁文件仍用共享锁得到 busy，不改变正常诊断协议。
- **持久化读取不再把 I/O 错误当“不存在”**：`meta.json` / `context_state.json` / snapshot / `read_json_file` 只把真实 `NotFound` 当缺省；ID 分配、快照路径与知识 / 行为“目标已被占用”检查改用可失败的 `try_exists` / `symlink_metadata` 分支。权限、共享冲突等元数据错误现在返回失败，不再被当成空库 / 不存在而继续初始化或覆盖已有记录。
- **Episode 更正的真正幂等重试**：`correct_episode` 先匹配已生效更正并比较同一目标、原因、替换 ID 与规范化替换内容，再做 replacement 的重复检查；显式 ID 与自动生成 ID 在同回合 pending、提交后新回合都能幂等返回原 `EpisodeCorrection`。不同原因 / 目标 / 内容仍冲突，不会重复缓冲或丢失旧更正的审计信息。
- **生命周期锚点收敛**：`remember` 不再把 `valid_from` 永久复制进 `last_reinforced_at`；未真实强化时锚点动态取 `valid_from`，修正有效起始时间会同步纠正衰减时钟，真实强化后仍固定在最近强化时间。Episode 巩固生成的知识以来源 Episode 的生命周期锚点（最近强化时间，否则事件 game_time）初始化，不再永久跳过衰减；复用已有知识时保留原锚点，原本无锚点的旧条目仍不自动衰减。新语义适用于升级后的新写入 / 覆盖；v0.8 及更早已把旧 `valid_from` 实体化到 `last_reinforced_at`，与显式初始锚点无法可靠区分，因此不做自动迁移。
- **关系历史不再伪造私下前态**：仅公开立场占位（`private_explicit=false`）首次 `set_relationship` / `adjust_relationship` 的 Private 事件 `before=None`；增量仍从中性起算。`context add` 的人类可读输出也区分空文本与“非空但被预算 / 优先级立即淘汰”，JSON 的 `added=false` 语义不变。
- **图谱持久身份校验**：打开与 doctor 现在同时校验概念 map key == 内嵌 `concept_id`、关系 map key == `relation_id` == `(from, kind, to)` 的稳定派生 ID，并拒绝非规范空白；损坏的键 / 内嵌 ID 不再出现“列表显示一个 ID、按该 ID 操作却 NotFound”。
- **回归 / 验证**：本版共 **266** 项（63 单元 + 202 集成 + 1 文档），新增纠正重试、私下关系 before、valid_from 锚点、巩固锚点、图谱键校验与 CLI 淘汰文案回归。完整说明见 [v0.8.1 发布说明](docs/release-notes-v0.8.1.md)。

## 0.8.0 — 2026-12-24 · 恢复隔离、安全与多 NPC 扩展

- **恢复事务失败隔离**：`restore_memory_checkpoint` / `clear_all` 的回滚失败后 `MemoryHub` 进入 poisoned 状态，所有后续写 API / 事务 / `close` 拒绝执行，`poisoned_reason()` 可查；必须 drop 后重新 `open` 让下一次恢复完成，不能再接受会被延迟回滚删除的新写入。
- **可见性 fail-closed**：Character 召回、World `observed_only` 与摘要证据可见性都要求 Active 观察的整条转述祖先链都 Active；遗留断链数据仍可打开、审计和用幂等撤回修复，但修复前不再被召回。
- **恢复耐久性**：恢复事务的 `registry-before.json` 改为原子写 + fsync，回滚前验证 registry 备份格式 / 版本；JSONL 逐条 fsync 仍明确不在保证范围。
- **结果级幂等**：重复结算承诺仅在同状态、同原因、同证据集合时返回成功，否则冲突；重复失效摘要仅在同原因、同替代时幂等，已失效后改原因 / 替代（包括不存在 ID）不再静默成功；同回合 pending 也使用最新有效状态判断。
- **资源边界**：`GameMemory` 新增 `MAX_GAME_STATE_BYTES`（32 MiB）与 `MAX_PENDING_GAME_MUTATIONS`（1024），新写入超限返回 `InvalidInput` 且不缓冲。打开旧版已超限 workspace 会按原文件大小 / 条目数授予只减不增的兼容预算，仍能 discard / commit 自救，不会在 open 时被新限额锁死。它缓解模型驱动小写入造成的无界 O(N²) 全量重写；单字段配额 / Group Commit 仍未实施。
- **多 NPC 在线扩展**：Character / World 缺省召回不再深拷贝全局观察、关系、承诺、摘要、使用强度、遗忘和回执表，而是只为目标角色构造“自己的记录 + 自己转述链祖先 + 可见承诺 / 摘要”的视图；触发承诺提醒、反馈、遗忘预览与普通观察的重复检查也改用角色过滤路径。这是减少分配 / 序列化开销，**不是把扫描复杂度降阶**：部分过滤仍会遍历全局表，完整 index / 分片仍属后续。1 个 NPC 仍走同一路径，不要求开启批处理或改变可见性设置。
- **批量触发与观察**：新增 `trigger_recalls` / `observe_many`，每批最多 `MAX_GAME_BATCH_REQUESTS = 256`；同批全部请求按顺序叠加，成功只做一次原子写 + fsync，任一错误恢复整批前内存且不改磁盘。`trigger_recalls` 支持批内 / 跨批幂等重放；同请求与逐次调用返回及持久状态等价（墙钟 started_at 除外）。这避免 12 个 NPC 在线时每轮十几次整状态重写；不是后台并发或数据库事务。
- **内部可维护性**：全局与按角色过滤的按值合并表共用 `game/overlay.rs` 的 upsert / delete 规则；单 key 和只读引用查询保留专用路径。两个批量写入口共用 `run_state_batch` 的预算、回滚和单次写盘，直接接收迭代器，`StateWriteMode` 取代裸布尔参数；关系读取统一为 upsert 胜 delete。新增 3 个 overlay 合并回归和 1 个冲突优先级回归，文档明确性能是减少深拷贝 / 写盘而非索引降阶。
- **平台与边界**：`safe_stem` 对 Windows 设备名（CON / PRN / AUX / NUL / COM1–9 / LPT1–9，大小写不敏感）加哈希；地点最短路用 i128 累加，超出 i64 返回 `InvalidInput` 而非静默不可达；检查点 manifest 无损保存 Unix 非 UTF-8 字节 / Windows 未配对 UTF-16 代理项路径。
- **依赖维护**：移除不再维护的 `chrono`（RUSTSEC-2026-0543，INFO），迁到无已知 RustSec 公告、MSRV 1.85 的 `jiff 1.1.1`（没有采用仍有 DoS 公告的旧 `time`）。**公开破坏性变更**：`util::now_local()` / `format_timestamp()` 返回 / 接收 `jiff::ZonedDateTime`，存盘时间字符串使用 UTC RFC3339 绝对时刻；因此下一版按 0.x semver 升为 0.8.0，不能作为 0.7.1 发布。
- **供应链 / 工程**：CI Actions pin 完整 commit SHA；新增独立最小权限 RustSec audit job、`.github/dependabot.yml` 与 `SECURITY.md`；MSRV 徽章修正为 1.85.1+。签名 tag 与 crates.io Trusted Publishing 仍需维护者身份的账户配置，本轮未伪造签名或自动发布。

## 0.7.0 — 2026-12-23 · 来源链、宿主存档引用与审查收口

- 新增观察转述 / 谣言链：`RetellObservationRequest` / `retell_observation` / `observation_chain`，记录 `derived_from_observation_id / hop_count / origin_actor_id`，默认置信度每转一手乘 0.8，提示显示转述手数与根源；重开校验转述链一致。摘要失效 / Episode 更正级联失效也写入 `story_summary_history`（含旧版补录）。详见 [v0.7.0 发布说明](docs/release-notes-v0.7.0.md)。
- 审查修正：升级前已失效摘要读取时补最终 Invalidated 快照；直接观察伪造根源、已更正事件上 Active 观察被拒绝；更旧且无历史的摘要只能保留当前正文 / 证据 / 失效原因，无法还原失效前状态元数据。
- 闭环补强：`retract_observation` 级联撤回仍 Active 的转述后代并支持幂等修复旧残留；审计新增转述来源失活、摘要读者证据不可见；自动遗忘支持显式冷启动旧观察候选与新 `preview_actor_forgetting_candidates`；游戏接入 / 限制 / 设计文档同步 v0.6 / v0.7。
- 宿主存档引用：新增 `HostStateRef` 与 `save_game_with_host_state`，保存 / 读档报告与槽摘要原样回传；普通覆盖 / 自动保护槽清理旧绑定；重开校验非空 ID / 可选 digest。只做绑定核对，不包含或原子提交宿主真实状态。
- 存储版本：`GAME_VERSION` 从 3 升为 **4**；v1 / v2 / v3 状态缺省加载并写回 v4，旧二进制会拒绝 v4 而非静默丢弃新增字段。保留 `__safety_` 前缀由内部保存统一守卫，普通宿主绑定保存不能占用或覆盖自动保护槽。
- 发布前修正确认的问题：撤回 / 更正 Episode 后 `observe` 不再能重新挂 Active 观察，`commit_turn` 写 Hub 前先校验提交后投影（旧路径会成功提交出无法重开的状态）；关系变化拒绝已撤回 / 更正证据，审计新增 `relationship_evidence_corrected`；更正后同原因纯撤回不再误判幂等；自动保护槽持久化 `host_state` 必须为 None；转述要求整条祖先链 Active，审计识别任意祖先失活。中断读档恢复新增 `GameMemory::take_recovery_report()` 回传目标 `host_state` 及新格式原安全槽（旧格式安全槽字段为 None）；策略参数明确不持久化；CI 与测试文档补齐第 10 个 `game_cognition` 示例。双平台 fmt / clippy / **233 项测试**、10 示例、rustdoc、package / publish dry-run 通过。

## 0.6.0 — 2026-12-22 · 游戏生活层

- 新增关系公开 / 私下双态度与通道历史、阵营与声望、无向地点图最短路 / 邻近查询、按角色阈值自动遗忘与预览；角色级召回 / 提示与快照校验同步扩展。双平台 fmt / clippy / **218 项测试**、10 示例、rustdoc、package / publish dry-run 通过；独立审查修正了关系全量移除历史、地点排序和持久化校验缺口。详见 [发布说明](docs/release-notes-v0.6.0.md)。

## 0.5.0 — 2026-12-21 · 角色认知与游戏后果层

- **默认认知边界改变**：新增 `RecallMode::{Character, World}`，`RecallOptions::new / Default` 与 `trigger_recall` 默认 **Character**。Character 的知识只取 `holder=actor` 的信念，Episode 只取该角色 Active 观察（`observed_only` 自动成立），承诺按 owner / counterparty / `known_to`，摘要按 `visible_to`；不再把 `holder=None` 世界事实和 world scope Episode 自动算作 NPC 已知。v0.4 scope 视图用新构造 `RecallOptions::world(query)` 或 `.mode(RecallMode::World)`；现有 v0.4 调用若未调整，默认行为会收紧，见 release notes。
- **事实级信念入口**：新增 `remember_belief(actor, RememberRequest)`，强制 `holder=actor`、`scope=actor:<actor>`、`verified=false`；一个知识卡就是一条可独立真假的命题，不再必须整段 Episode 共享同一来源 / 置信度。`remember_private` 保持旧 scope 行为，但 Character 不把 holder=None 的私有事实当作信念。
- **Episode 撤回 / 更正 + 级联**：新增 `retract_episode / correct_episode / episode_corrections / get_episode_correction`。更正可写入替代 Episode；旧事件永久从召回隐藏（审计保留），其 Active 观察自动撤回，引用它的 Active 摘要自动失效。宿主需给替代事件重新 observe；审计报告旧观察 / 幽灵替代。
- **摘要读者与历史**：`StorySummaryRequest / StorySummary` 新增 `visible_to`（留空按 scope 角色集合推导并固化）；读者必须能经 scope 或 Active 观察看到每条证据，否则拒绝，防止 world 摘要泄漏私有事件。新增 `StorySummaryRevision / story_summary_history`，每次新建 / 修订保存不可变快照；旧 v0.4 摘要在首次再修订时先补录旧版。Character 只召回明确读者包含自己的摘要；v0.4 `visible_to=[]` 旧摘要由审计提示。
- **触发幂等 / 实际使用反馈**：`TriggerRecallRequest` 新增 `trigger_id`（`.id(...)`）与 `TriggerReceipt`。同键同规范化请求重放不增加使用强度、不重复回执（即使 pending / committed），同键异请求或角色返回 `InvalidInput`；结果新增 `trigger_id / replayed`。新增 `MemoryFeedback::{Used, Ignored}`、`record_memory_feedback`，`MemoryUsage` 增加 `used_count / ignored_count`；强度改为 `ln(1+recall_count+2*used_count) × 年龄衰减 × clamp(1+0.15*used-0.10*ignored,0.25,4)`，实际使用比仅被返回权重更高，明确忽略会降权。
- **证据化承诺结算 / 知情人**：新增 `settle_commitment(id, status, reason, evidence_episode_ids)`；Fulfilled / Broken 必须有非空有效 Episode 证据，原因与证据进入 `CommitmentEvent.evidence_episode_ids`，合约新增 `known_to / last_resolution_reason`。`CommitmentRequest::known_to` 让 Character 模式只给 owner / counterparty / 明确知情人召回；世界模式仍按 scope。旧 `set_commitment_status_with_reason` 保留供迁移，但无证据的 Fulfilled / Broken 会被审计提示。
- **角色级遗忘**：新增 `forget_memory_for_actor / restore_memory_for_actor / actor_suppressions`，按 `(actor, source, memory_id)` 隐藏并停止加权，不删共享存储；在 pending 缓冲，commit 持久，discard 回滚。v0.5 是显式遗忘 + 使用强度反馈，尚未自动按强度批量遗忘。
- **只读审计**：新增 `audit_game_memory() -> GameAuditReport` / `GameAuditIssue`，提示 world 事实未转角色信念、孤立观察、过期 Open 承诺、旧摘要 / 缺证据结算、幽灵替代事件等；不自动修改数据。
- **存储 / 迁移**：`GAME_VERSION` 升到 **3**，`GameSnapshot / PendingTurn` 新增 `summary_revisions`、`episode_corrections`、`trigger_receipts`、`actor_suppressions` 等集合；v1 / v2 状态缺字段默认加载并写回 v3，Hub `SCHEMA_VERSION` 仍为 2。校验覆盖摘要读者与替代、历史版本、更正记录、触发回执、遗忘记录、承诺知情人 / 证据；pending 仍投影成提交后快照校验。
- **回归 / 验证**：新增 `tests/game_cognition_v05.rs` 9 个公共 API 回归（Character 默认边界、私有摘要证据与历史、Episode 更正级联、触发幂等 / 反馈、承诺证据结算、角色遗忘、新集合 reopen / save-load）；旧 v0.4 视图测试显式改 `RecallOptions::world`。双平台 fmt / clippy / **214 项测试**、10 示例、rustdoc、package / publish dry-run 与 CI 通过。
- **发布前语义审计修复**：角色 `revoke_scope` 后即使仍在摘要 `visible_to` 也不再召回（状态不判 Corrupt，重新授权可恢复）；Character 每次召回重验摘要证据的 scope / Active 观察访问，单独撤回观察后摘要不再泄漏；承诺结算证据之后被撤回 / 更正会由 `audit_game_memory` 标 `settlement_evidence_corrected`，不静默当作有效；显式 `scene_id` 切换场景后按 trigger_id 重放不再 NotFound；审计不再误报本回合合法 pending 观察。

## 0.4.1 — 2026-12-21 · 游戏认知层语义审计修复

- **幂等事件元数据绑定**：`ingest_event` 的重放检查原先只比 Episode 正文哈希，同键改 `source_event_id / parent_event_ids / sequence` 会被静默当成旧请求。现在同时比较规范化后的全部元数据，任一变化返回 `InvalidInput`；仅首尾空白规范化相等仍幂等。pending / committed 行为一致。
- **pending 有效时间 / 叠加视图**：`recall_for`、`trigger_recall`、`due_commitments`、`due_commitment_steps` 在有未提交回合时统一使用 `pending.turn_id / pending.game_time`，并把 pending 的承诺 / 关系 / 观察 / 摘要 / 使用记录 / 回执叠进有效视图（尚未写 Hub 的知识 / Episode 仍只在 commit 后可见）。修正提交前使用强度年龄少一回合、摘要未来时间窗 / 到期承诺在 pending 时间下不生效、同回合新承诺 / 关系不可召回的不一致；discard 仍全部回滚，已提交 getter 仍只读 current。
- **观察唯一性 / 确定性选优**：同一 `(actor, episode)` 只允许一条 Active 观察，多来源合并进 `source_note`，或先撤回再新建（旧记录保留审计）；v0.4.0 遗留的重复 Active 记录按渠道（亲历 > 读到 > 听说 > 推断）、置信度、获知时间、ID 固定优先级选一条，不再依赖 map 迭代次序。`observed_only` 的自建检索字段补上 `participants`，仅由参与者命中的事件不会再漏掉。
- **pending 完整性**：`validate_state` 现在也把 pending 的观察 / 摘要 / 关系 / 承诺历史 / 使用 / 回执投影成“提交后快照”校验；损坏 pending 置信度等会在 open 就报 `Corrupt`，不再成功 commit 后下一次 open 才失败。
- **已提交不变量 / 溢出**：Active 摘要不得带 `superseded_by` / 失效原因；失效摘要的替代必须存在且非自身；校验历史 / 使用 / 回执的回合与游戏时间界限、回执重复 Episode / 父 / 自指，以及当前关系键。摘要修订号用 `checked_add`，达到 `u32::MAX` 时返回 `InvalidInput` 而不是 debug panic / release 回绕。
- **回归 / 验证**：新增 `tests/game_cognition_audit.rs` 5 个公共 API 回归；WSL Debian 与 Windows MSVC Rust 1.85.1：fmt、locked clippy、**205 项测试**（45 单元 + 159 集成 + 1 文档）、10 个示例、rustdoc `-D warnings`、Windows package 与 crates.io publish dry-run 通过；CI Windows + Ubuntu 在提交与 `v0.4.1` 标签通过。

## 0.4.0 — 2026-12-21 · 游戏认知与叙事记忆层

- **角色观察 / 认知（`GameMemory`）**：新增 `Observation` 与 `observe / retract_observation / observations / get_observation`。同一 Episode 只存一次，角色以 `Witnessed / Heard / Read / Inferred` 获知，记录 source actor / note、confidence、learned_at、回合与撤回原因；来源须注册且非本人、获知时间在事件与当前回合之间、证据可已提交或本回合更早缓冲。撤回保留审计记录、重复幂等、同 ID 不复用。默认 Episode 可见性为 scope OR Active 观察；新增 `RecallOptions::observed_only / include_observations`，观察渠道 × 置信度参与排序，`RecallBundle.observations` 与提示解释标出“听说（来自谁、置信度）”。不复制事件、不自动判断真假或嵌套信念。
- **触发式召回 / 使用强度**：新增 `trigger_recall`、`RecallTriggerKind::{SceneEnter, MeetActor, DialogueCue, ActionFailure, CommitmentDue, Manual}`、`TriggerRecallRequest / TriggeredRecall`。按事件补默认线索 / 意图，返回常规 bundle、可见到期承诺 reminders 与 Pending/Blocked 步骤 `step_reminders`。使用记录按 `(actor, source, memory_id)` 存 `recall_count / last_recalled_turn / last_recalled_game_time`；strength=`ln(1+次数)×0.5^(回合年龄/8)`，排序乘 1+0.08×strength，不改生命周期重要度。记录在 pending 内累计、commit 应用、discard 回滚；无 pending 时直接落盘。`recall_for` 保持只读；知识先取 4× 候选再重排；承诺 / 关系 / 摘要也受角色强度影响。
- **可追溯、可修订、可失效的叙事摘要**：新增 `StorySummary`、`StorySummaryKind::{Chapter, Quest, Session, Arc}`、`set_story_summary / invalidate_story_summary / story_summaries / get_story_summary`。摘要至少引用一条已存在或本回合先前缓冲的 Episode；记录 scope、重要度、tags、有效时间窗、revision、有效 / 失效状态、失效原因与 `superseded_by`。同 Active ID 修订 revision+1；失效后禁止同 ID 复活，新摘要替代旧摘要；默认召回只取 Active 且当前时间窗有效项。摘要文本仍由宿主 / GM 提供，库验证证据存在但不做蕴含推理或自动摘要。
- **关系事件历史**：新增 `RelationshipEvent::{Set, Adjusted, Removed}`、`RelationshipContext`、`relationship_history`，以及 `set_relationship_with_context / adjust_relationship_with_context / remove_relationship_with_context`；原 API 保持无上下文兼容。每次变化只追加 before / after / reason / episode_id / 回合 / 游戏时间；移除保留历史；`Relationship.last_reason` 进提示。`remove_relationship` 不存在仍 false 且不写历史。
- **承诺计划、步骤与历史**：`CommitmentRequest` 支持 `.step / .steps`，`Commitment.steps` 带 description、condition、optional、due_at、Pending/Done/Skipped/Blocked、note；新增 `add_commitment_step / update_commitment_step`（仅 Open）。`CommitmentUpdate.reason`、`set_commitment_status_with_reason`、重谈 / 步骤变更 / 自动 Expired 都追加 `CommitmentEvent::{Created, Updated, StatusChanged, StepChanged}`；`commitment_history` 可查，旧无原因 API 保留。新增 `due_commitments / due_commitment_steps`，窗口含边界、只提醒 Open 与 Pending/Blocked 步骤；仍不后台调度、不自动完成步骤或判违约。
- **幂等事件入口 / 因果 / 确定性**：新增 `EventIngestRequest / EventReceipt / EventIngestResult` 与 `ingest_event / event_receipts / event_receipt_for_episode`。按 1~512 字节去重键 + Episode 原始请求 SHA-256 幂等；pending 与已提交重放均返回旧回执且不新增 Episode，同键异文拒绝。source_event_id、父事件（已提交或本回合更早缓冲，不能未来 / 自身）与 sequence 进入回执；同分 / 同游戏时间召回按 sequence 降序。游戏层自动知识 / Episode / 承诺 / 步骤 / 观察 / 摘要 / 两类历史事件 ID 改为域 + turn + game_time + nonce 的确定性 SHA-256 前缀，新回合不复用；随机安全槽 / checkpoint 名不算叙事数据。
- **回合 / 存档 / 版本**：所有新写 API 进入同一 pending；`commit_turn` 在 Hub 写入后原子应用观察 / 摘要 / 两类历史 / 使用 / 回执 / 当前关系与承诺，失败保留 pending 可重试。`save_game / load_game` 的 `GameSnapshot` 包含全部新集合，读档同时回滚；`GameInfo / PendingTurnInfo / TurnCommitReport` 增加对应计数（带 serde 默认）。`game/state.json` `GAME_VERSION` 升为 2；旧 v1（0.3.x）缺失字段按 empty / 默认加载并自动写回，无需迁移脚本；底层 `SCHEMA_VERSION` 仍为 2。reopen 校验新集合，损坏置信度 / 摘要证据 / 历史引用 / 使用键 / 回执哈希报 `Corrupt`。
- **测试 / 文档 / 示例**：新增 `tests/game_cognition.rs` 9 个公共 API 回归（观察、触发使用、摘要、历史 / 计划 / 提醒、幂等事件、存档回滚、确定性 ID、坏数据、v1 迁移）与 `examples/game_cognition.rs`；重写 `docs/GAME_MEMORY.md` 并同步 DESIGN / FEATURES / TESTING / CONFIGURATION / PARAMETERS / LIMITATIONS / ROOT README。
- **验证**：WSL Debian 与 Windows MSVC Rust 1.85.1：fmt、locked clippy、**200 项测试**（45 单元 + 154 集成 + 1 文档）、10 个示例、rustdoc `-D warnings`、Windows package 与 crates.io publish dry-run 通过；CI Windows + Ubuntu 在提交与 `v0.4.0` 标签上通过。

## 0.3.2 — 2026-12-20 · 时间排序、长文件名与刷盘错误传播的审计修复

- **快照最新判断**：`RecencyKey` 改为 `(绝对秒, 纳秒, 同一名称族内冲突序号, id)`。名称冲突序号不再排在毫秒 / 纳秒之前；ID 前缀取最新与全量从旧到新都按真实内嵌时刻。只有 ID 的损坏候选仍保守处理：不同名称族同秒视为可能更新（报损坏，不静默回退），同一名称族内较低序号可判为较旧，保留“旧坏文件不阻断新有效快照”的行为。新增回归构造 A `.900` 无后缀 / B `.100` 带 `_2`。
- **Episode 保存时间排序**：列表升序、空查询近期优先、同分词面分排序都不再比较 `recorded_at` 字面字符串，而是 `DateTime::parse_from_rfc3339` 转绝对秒 + 纳秒后比较；同一瞬时不同偏移用原字符串 / ID 确定平局。无效旧时间戳统一排在有效时间戳之前，二者都无效时用字典序保证确定性。新增 `+08:00` 与 `+00:00` 同 UTC 秒内的回归。
- **文件名长度边界**：`safe_stem` 结果限制 223 字节（给快照时间 / 冲突序号 / `.json` 留余量），`hashed_stem` 结果限制 250 字节（加 `.json` 正好不超过常见 255 字节单组件）；超长前缀截断并保留原始输入 8 位 SHA-256 以避免截断后歧义。只约束文件名组件，不承诺旧 Windows `MAX_PATH` 整路径。`write_atomic` 的临时名改为不拼接目标文件名的短 `.agfm-tmp-{pid}-{counter}`，否则最终名合法但临时名仍会 `ENAMETOOLONG`；成功 / 失败清理与 rename 语义不变。新增 250 字符快照名、知识 / Episode / 行为显式 ID 的落盘回归。
- **刷盘错误传播**：`StagingLog::close` 改为 `Result<()>`，返回真实 `flush` 错误并丢弃不可继续信任的句柄；`MemoryHub::close`、创建全量 checkpoint、恢复前关闭、`StagingLog::clear_all` 与滚动换文件都传播错误。`clear_all` 在关闭失败时尚未移动业务路径，会清理空事务壳再报错；错误路径清理 / 重置仍显式忽略次生错误。新增可注入 flush 失败的单元测试验证 `MemoryError::Io`、句柄丢弃与后续重开幂等。
- **兼容性**：`SCHEMA_VERSION` 仍为 2；普通长度的文件名布局、既有数据与 API（除 `StagingLog::close` 返回类型从 `()` 改为 `Result<()>`）不变。超过旧安全长度的新文件名会截断加哈希；在常见 255 字节组件文件系统上原本无法写入的 ID 现可写入。调用方若直接使用 `StagingLog::close`，请处理返回的 `Result`。
- **验证**：WSL Debian 与 Windows MSVC Rust 1.85.1：fmt、locked clippy、**191 项测试**（45 单元 + 145 集成 + 1 文档）、9 个示例、rustdoc `-D warnings`、package / publish dry-run 通过；CI Windows + Ubuntu 提交与 `v0.3.2` 标签矩阵通过。

## 0.3.1 — 2026-12-19 · 按 `dsh-ai-for-memory` 实战基线校准检索 / 上下文默认参数

- **BM25**：知识与 Episode 的 `k1/b` 从 `1.5/0.75`、`1.2/0.75` 对齐为同一短记忆基线 **`1.2/0.2`**。参考插件明确说明记忆文档短且分块，低 `b` 避免长归档片段仅因长度被重罚；仍保留本库的语料级 IDF 与 scope / validity 候选过滤。
- **Hybrid RRF**：`hybrid_vector_weight` 默认从 `0.5` 降到 **`0.1`**。参考把 128 维词袋哈希向量当 BM25 的 tie-breaker；BM25 权重 1.0、RRF k=10 原本已一致，本次只收向量通道权重。
- **上下文硬上限**：`context_max_tokens` 默认从 `128000` 降到 **`60000`**，与参考的绝对输入预算一致；模型窗口大不代表应无限塞入记忆。`context_eviction_ratio=0.5` 保留，但它与参考按使用率触发清空的算法不是同一参数。
- **冲突提示下限**：`conflict_threshold` 默认从 `0.6` 降到 **`0.55`**，对齐参考 `CONFLICT_FLOOR`。Rust 仍只自动去重显式同槽同文，其余近似改写一律进入人工确认；没有照搬参考的 0.85 自动合并 / 数值极性检测。
- **没有生搬的参考参数**：追问 recency 通道 0.35 / 72h / gapFill2、自动按回合整理与快照、知识 TTL / sweep grace / max、字符裁剪与恢复预算、快照 / 导出 / 预取上限、自动注入 `triggerMaxHits=3 / budgetChars=480`。这些在本库缺少同语义算法或按不同单位工作，直接赋值会制造“看起来可调、其实无效”的参数。完整对照、依据与后续差距见 [`docs/PARAMETERS.md`](docs/PARAMETERS.md)。
- **兼容性**：`Config` 字段 / 方法未增删，`SCHEMA_VERSION=2` 与磁盘格式不变；只改默认值。已有 workspace 的配置不会被重写，新开的 `Config::new(...)` 采用新默认；需要旧行为可显式 `.with_context_max_tokens(128_000)` / `.with_conflict_threshold(0.6)` / `.with_hybrid_vector_weight(0.5)`，BM25 常量在 v0.3.1 尚不可配置。
- **验证**：WSL Debian 与 Windows MSVC Rust 1.85.1：fmt、locked clippy、**186 项测试**、9 个示例、rustdoc `-D warnings`、package / publish dry-run 通过；CI Windows + Ubuntu 的提交与 `v0.3.1` 标签矩阵通过。

## 0.3.0 — 2026-12-19 · 游戏接入层：角色可见性、回合 / 存档绑定、角色召回与上下文

### 新增 `GameMemory`

- **角色与作用域**：`GameMemory::open / with_config` 私有持有 `MemoryHub`。`register_actor` 要求规范唯一 actor ID，默认给公共 `world` + 私有 `actor:<id>`；`grant_scope / revoke_scope` 管理共享 scope，但保留的 `actor:*` 私有 scope 不能授予。`remember_private` 写私有知识；底层 `remember / record_episode` 也要求 scope 属于已注册角色可访问集合；holder 必须能访问该 scope，防止造出角色自己看不到的信念。角色 / scope / 场景管理操作有 pending 时拒绝。
- **按角色 / 场景 / 意图召回**：`recall_for(actor, &RecallOptions)` 只检索角色可访问 scope 的 Episode，知识视角为“可访问 scope 中 holder=None 的已确认 / 未确认陈述 + 该角色自己的 holder 信念”；其他角色信念不混入。关系只返回以该角色为起点的出边；当前场景地点 / 亲历 / 在场给 Episode 加权，先合并全部原始命中再全局排序（防止 boost 条目被 per-scope 预截断）；`Dialogue / Planning / Reflection` 控制提示排序（Auto 固定等同 Dialogue，不自动推断），Planning 在 `max_commitments` 内优先 Open 承诺并按到期时间优先。
- **可解释与模型上下文**：`RecallBundle` 带知识 / Episode / 承诺 / 关系四类候选和逐条 `RecallExplanation`。`render_prompt(max_estimated_tokens)` 输出带角色、场景、游戏时间与“有限所知不是全知”规则的提示块；未确认 holder=None 陈述标“未确认陈述（不等于客观事实）”，只有 `verified` 才标“已确认的客观事实”；角色信念始终标可能不可靠；Episode 区分“亲历”与“可访问事件记录”。按预算整体纳入 / 省略并返回 `included_ids / omitted_ids`。仍是启发式 token 估算。
- **显式回合缓冲**：`begin_turn(game_time)` 后 `remember / record_episode / add_commitment / set_commitment_status / update_commitment / set_relationship / adjust_relationship / remove_relationship` 写入 `game/state.json` pending，重启后仍可继续；未提交时 Hub 看不到知识 / Episode / 承诺 / 关系变更。Episode `game_time` 不得晚于回合。`discard_turn` 在提交开始前安全丢弃。缓冲预检覆盖 Hub 字段规则、向量维度、哈希碰撞；`commit_turn` 在 `commit_started` 前再做 pending 顺序投影（同回合多条 confirm 覆盖造成同槽同文冲突等），通过后才开始应用。报告逐条 Created / Updated / Unchanged / NeedsConfirmation / EpisodeRecorded / EpisodeAlreadyPresent；开始后禁止丢弃，Hub 写入重试幂等，关系 / 承诺 / 时间最后原子写回。
- **游戏存档绑定**：`save_game(save_id, label)` 为 MemoryHub 建完整 checkpoint，并在 `game/state.json` 保存槽内一起捕获角色（含 scope 授予）、场景、关系、承诺、回合 / 游戏时间快照；`load_game` 读档先自动保存可整体读回的 `__safety_*` 槽（不进普通 `list_saves`，`list_all_saves` 可见），写恢复意图、恢复 Hub checkpoint，最后原子恢复游戏快照。读档中途退出下次 open 自动续完；同步失败且 Hub 已确认回滚时清除意图，不永久锁死；仅“回滚也失败 / 事务待恢复”保留意图。读旧档会移除未保存时间线里的 NPC 记忆、承诺与关系状态。
- **承诺 / 计划 / 义务 / 进行中事件**：`Commitment` 带 owner、counterparty、kind、scope、made/due 游戏时间与 Open/Fulfilled/Broken/Cancelled/Expired 状态；Open 承诺可用 `update_commitment` 重谈摘要 / 对方 / 到期时间并保留 ID；`maintain` 在已提交游戏时间显式运行生命周期、可选 Episode→知识巩固，并把到期 Open 承诺标 Expired。仍有未提交回合时拒绝运行。
- **关系态度与纠错**：有向 `Relationship` 带 trust / affinity ∈ [-1,1]、fear ∈ [0,1]，支持设置、增量钳制与 `remove_relationship` 真正退场（同回合 remove 后 adjust 从中性起算）；只对态度持有者的召回可见。新增仅由可信宿主 / 人类 / GM 调用的 `host_confirm_knowledge(doc_id)`，不得暴露给 NPC 或模型工具；角色信念不靠确认证明为真。未提供高层的知识删除 / 元数据更新，仍需后续；不要用可变 Hub 绕过。
- **示例与测试**：新增 `examples/game_memory.rs` 纵向切片（Alice / Bob 角色可见性、场景模型上下文、存档、坏结局时间线、读档回滚）；新增 `tests/game_memory.rs` 18 个集成场景和 2 个模块内崩溃恢复测试（部分提交重试、部分读档恢复续完）。

### 兼容性与边界

- **0.3.0 是 minor**：新增 `GameMemory` 模块与公开类型；为回合缓冲把 `RememberRequest / EpisodeRequest` 增加 `Serialize / Deserialize` derive，不删除公开字段或改变 `MemoryHub` 原有行为。`SCHEMA_VERSION` 仍为 2，`MemoryHub` 文件布局不变；新文件是工作区下 `game/state.json`，由 `GameMemory` 管理，不纳入底层 `MemoryHub` checkpoint / clear_all / doctor，直接混用两者会绕过游戏层约束。
- **可见性是接入层边界**：`GameMemory` 不暴露可变 Hub 句柄，recall 强制 scope / holder 规则；但 workspace 是可读文件，宿主可绕过，不是进程级 ACL。角色 / scope 授予、场景设置是宿主管理操作，立即持久化，不属于回合缓冲；游戏内容的记忆 / 关系 / 承诺在回合缓冲。
- **仍未做**：后台调度、LLM 摘要 / 传闻传播 / 嵌套信念 / 谎言推理、自动从对话抽实体 / 关系、真实模型 tokenizer、完整任务 / 库存 / 装备状态机、性能大规模基准、独立 HTTP / MCP / UI。承诺到期只标 Expired，不自动判定违约；关系不会自动由事件更新，仍由宿主调用。
- **验证**：Windows MSVC 与 WSL Debian Rust 1.85.1：fmt、clippy `--locked --all-targets -D warnings`、`cargo test --locked` **186 项（43 单元 + 142 集成 + 1 文档）**；9 个示例（demo + 8 个 game_*）、rustdoc `-D warnings`、package 与发布包验证通过；CI Windows + Ubuntu 矩阵。

## 0.2.1 — 2026-12-19 · 发布后审计修复：恢复一致性、证据幂等与输入硬化

### 高危修复

- **全量 checkpoint 恢复补上概念图内存替换**：`restore_memory_checkpoint` 成功路径此前漏了 `self.graph = loaded.graph`，恢复后 `list_concepts / associate / stats` 仍用旧内存图，下一次图写入会把旧图写回已恢复的 `relations/graph.json`。现在恢复后立即与磁盘一致；回归覆盖“恢复 → 读图 → 写图 → 重启核对”。
- **确认覆盖不再丢证据**：`remember` 的显式 ID / 相似文本 `confirm=true` 更新现在保留旧 `evidence` 并与本次证据去重合并；只有 `KnowledgeUpdate::evidence(vec![])` 显式清空。修复了确认一个 Episode 冲突会抹掉其它 Episode 证据、批量巩固永远无法收敛的问题；其它请求元数据仍按确认请求写回，文档已明确。
- **哈希文件名碰撞拒绝覆盖**：知识 / 行为写入前校验派生路径是否已存在、受保护或属于另一个 ID（含 Windows/macOS 默认大小写不敏感路径）；碰撞返回 `Corrupt` 而不静默覆盖另一篇知识 / 行为。为兼容 v0.2.0 磁盘布局保留 8 位哈希，真正修复的是落盘身份校验；`BehaviorStore` 同时检查内嵌 ID 与文件名绑定、重复 ID 失败关闭。新增固定碰撞对回归。

### 其它修复

- **元数据移动不再绕过相似冲突**：`update_knowledge_metadata` 改变视角 / 有效期时，除同槽同文检查外，还拒绝把近似文本移入与既有条目有效期重叠的视角；完全同文的不同有效期槽仍按既有约定可并存。失败不改内存。
- **上下文上限与返回值**：恢复 / 重开后遗留的超大单条会在下一次 `add_to_context*` 先按当前上限截断；新条目若因优先级最低在本次淘汰中立即出局，返回 `Ok(false)` 并恢复旧窗口（不留下为它淘汰旧条目的副作用），`add` 完成后严格满足当前 token 上限。`stage_*` 仍会写入 staging，但其上下文条目可能因优先级被淘汰。
- **搜索参数统一校验**：空查询也先校验 `top_k`、`KnowledgeView`、`query_vector` 非空 / 有限；提供 `query_vector` 时先按 workspace 外部向量空间校验维度（不论模式与是否有外部向量文档），再走 BM25 / hybrid / vector。
- **外部向量覆盖**：`remember` 的显式 ID 确认覆盖 / 相似确认更新在真正写盘时排除将被覆盖的旧文档，可用新维度替换自己的旧向量；新建或真正混入其它维度仍在写前拒绝。
- **Episode / 知识 / 行为加载与 doctor 同口径**：有效 JSON 但内嵌 ID 与文件名不匹配或同 ID 多文件时，Episode 该 ID 整组失败关闭（不加载，`record/remove` 拒绝），行为同 ID 失败关闭；知识继续写保护并扩展到大小写不敏感路径与 `.JSON` 扩展名。`doctor` 现在检查 ID / 文件名绑定与重复，并报告 `.agfm-clear-tx / .agfm-restore-tx` 下待恢复或清单损坏的事务目录（只读诊断不自动修复）。
- **只读诊断与回滚边缘**：共享诊断锁改以只读句柄打开，只读锁文件 / 只读 workspace 不再因探锁失败而跳过扫描；`clear_all` 回滚按 `symlink_metadata` 判断备份 / 目标，悬空符号链接不再被当作“不存在”而被遗留事务清理删除。
- **概念 ID 种子匹配**：`associate` 的模糊匹配现把 `concept_id` 与 name / aliases / description 一并参与规范相等、包含与词元匹配；此前文档声称支持但实现只匹配 ID 完全相等。
- **文档 / CI 收口**：修正 README / DESIGN 中与 0.2.0 矛盾的“尚未实现”和旧冲突 / 上下文 / 有效期默认规则；CI 扩为 Windows + Ubuntu 矩阵、全部 `--locked`、两个 rustdoc / 8 个示例 / `cargo package --locked` 门禁，并在版本 tag 上跑 crates.io publish dry-run；`rust-version` 改为实际验证的 `1.85.1`。

### 接口 / 行为说明

- 补丁版未删除公开类型 / 字段；行为变化如上：`add_to_context*` 可在新条目立即被淘汰时返回 `false`；`confirm` 写入合并证据；`update_metadata` 对近似冲突返回 `InvalidInput`；哈希碰撞 / 重复 ID 返回 `Corrupt` 而不是覆盖 / 歧义加载；doctor 新增 `transactions` 层问题。
- 未改磁盘 schema（仍为 2）或哈希文件名格式；0.2.0 workspace 直接打开，无需迁移。旧版可以继续读取未受这些异常影响的数据，但建议全部升级。

### 验证

- Windows MSVC 与 WSL Debian Rust 1.85.1：`cargo fmt --all --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked` **166 项通过（41 单元 + 124 集成 + 1 文档）**；8 个示例与 rustdoc `-D warnings` 通过。
- Windows 上 `cargo package --locked`、`cargo publish --locked --registry crates-io --dry-run` 通过；GitHub Actions Windows + Ubuntu 在发布提交与 `v0.2.1` 标签上通过。

## 0.2.0 — 2026-12-19 · 游戏记忆：Episode、信念、时间、生命周期、知识图谱、批量巩固与全量检查点

### 新增

- **独立 Episode 层**：新增 `Episode`、`EpisodeRequest`、`EpisodeSearchOptions`、`EpisodeHit`、`EpisodeStore` 及 `MemoryHub::record_episode / get_episode / list_episodes / search_episodes / remove_episode / episode_count / episode_stats / remember_from_episode`。事件保存游戏内时间 `game_time`、作用域 `scope`、类型、参与者、地点、重要度 `1..=5`、标签、来源、结构化 `details` 与真实保存时间 `recorded_at`，不依赖上下文窗口，也不占用知识分类。
- **按游戏视角回查**：`search_episodes` 支持作用域、全部出席的参与者（规范化后比较）、地点、类型、游戏时间闭区间、最低重要度、`top_k`；在摘要 / 类型 / 参与者 / 地点 / 标签上做 BM25（`k1=1.2, b=0.75`）。空查询按游戏时间倒序浏览，非空查询无共同 token 返回空。
- **事件 → 知识证据**：`remember_from_episode` 复用原冲突 / 确认闸门，把 `Evidence { kind: "episode", reference: episode_id, at: recorded_at }` 写入证据链；正文已存在而 `remember` 返回 `unchanged` 时通过元数据更新补证据，多个事件可累积，重复同一事件幂等。
- **持久化与诊断**：`episodes/<hashed_stem>.json` 原子写入，成功后才更新内存 BM25 索引；启动重建索引，损坏单文件跳过并让 `doctor()` 在 `episodes` 层报告；显式 ID 已存在或对应损坏文件时拒绝覆盖；`remove_episode` 仍可按精确 ID 清理取证后的损坏文件。`clear_all` 把 `episodes/` 纳入同一 rename 事务，`stats` 增加 `episodes / episodes_by_scope`，`full_cleanup` 报告事件总数。
- **示例与文档**：新增 `examples/game_episode.rs`，README / DESIGN 记录 API、语义与边界；新增 5 项 `tests/episodes.rs` 集成测试。
- **知识卡片 `scope / holder`**：`KnowledgeDoc`、`RememberRequest` 新增 `scope`（默认 `world`）与 `holder: Option<String>`（`None` 是客观事实，`Some(name)` 是指定角色相信的命题），`KnowledgeDoc::is_belief()`。旧版知识 JSON 缺字段时自动按 `world` / 事实加载，不做文件迁移。同一句正文可同时是世界真相与某 NPC 的误信，不互相覆盖或去重。
- **按视角联合读取**：新增 `KnowledgeView { scopes, holders }`、`SearchOptions::view(...)`、`MemoryHub::list_knowledge_in_view`。例如 `.scopes(["world","save:slot-1"]).facts().holder("alice")` 只让这些分区的客观事实与 Alice 的信念进入候选；`SearchHit` 带回 `scope / holder`。默认未设 view 的检索 / 列表仍全局可见。`KnowledgeView` 是宿主选择的过滤视角，不是认证 / ACL。
- **冲突域与更新规则**：去重、相似文本闸门与自动 ID 改为围绕 `(category, scope, holder)`（分类精确，作用域 / 持有者规范化后比较）；不同作用域 / 持有者不互相冲突，同视角仍保持旧闸门。`KnowledgeUpdate` 可 `.scope(...)`、`.holder(...)`、`.clear_holder()`；元数据移动与显式 `doc_id + confirm` 覆盖都会按最终目标视角检查同文唯一性，冲突时返回 `InvalidInput` 且不改内存。显式覆盖的目标视角取自本次请求，确认重试保留旧视角时需重传。
- **CLI 与示例**：`remember` 新增 `--scope / --holder`，`recall` 与 `knowledge list` 新增可重复 `--scope / --holder` 及 `--facts`，`knowledge update` 新增 `--scope / --holder / --clear-holder`；新增 `examples/game_beliefs.rs` 与 4 项 `tests/knowledge_scopes.rs`、1 项 CLI 视角测试。
- **全量 Memory checkpoint**：新增 `MemoryCheckpoint`、`MemoryCheckpointStore` 与 `MemoryHub::create_memory_checkpoint / list_memory_checkpoints / get_memory_checkpoint / delete_memory_checkpoint`。复制 staging、archival、snapshots、knowledge、episodes、行为 / 决策工作流与 context_state 的全部文件；每份 `checkpoints/ckpt_.../manifest.json` 记录元数据与逐文件 SHA-256。它独立于只保存 state + context 的普通 `SnapshotStore`，不会恢复部分层。
- **带自动保护的全量恢复**：新增 `MemoryRestoreOptions`、`MemoryRestoreReport` 与 `MemoryHub::restore_memory_checkpoint`。默认先在原分支保存 `before-restore-<目标名>`；恢复前校验全部副本摘要，通过 `.agfm-restore-tx` 备份旧业务路径、安装 incoming、重建全部 Store、写分支注册表与提交标记。普通失败回滚旧文件 / 注册表 / 内存视图；进程中断后 `preparing` 回滚、`committed` 保留新状态并清理备份。损坏检查点在动 live 前返回 `Corrupt`，`doctor()` 新增 `memory_checkpoints` 层核对摘要。
- **时间线分支**：`MemoryRestoreOptions::branch("what-if")` 从目标状态创建并切换到一个尚不存在的新分支；不指定则回到目标所属分支 / 检查点。注册表记录各分支头、分叉起点、活动分支与父链；原分支后续检查点保留且不串写。`list_memory_branches` / `current_memory_branch` 可读；删除拒绝分支头或其它检查点的父节点。没有 merge / rebase / cherry-pick。
- **检查点持久化与 CLI**：`checkpoints/registry.json` + 不可变 manifest / 完整副本；`clear_all` 将检查点与分支一起清空并回到空 `main`，`stats` 报告检查点 / 分支数量与当前分支。新增 `agfm checkpoint create / list / restore [--branch ...] [--no-save] / branches / delete`。新增 `examples/game_checkpoint.rs`、5 项 `tests/memory_checkpoints.rs` 集成测试、2 项恢复事务单元测试与 1 项 CLI checkpoint 测试。
- **知识游戏内有效期**：`KnowledgeDoc` / `RememberRequest` 新增 `valid_from: Option<i64>` 与 `valid_until: Option<i64>`（与 Episode `game_time` 同一宿主尺度，两端均含，`None` 为无界）；新增 `is_valid_at`、`overlaps_validity` 与 `.valid_from(...) / .valid_until(...)`。旧卡片缺字段自动无界兼容；反向区间返回 `InvalidInput`。`KnowledgeUpdate` 可设置 / 清除单个端点；精确去重 / 同文冲突槽位包含有效期端点，相似冲突只比较有效期有交集的事实，因此同一正文可在不同时代并存。
- **`as_of` 历史读取**：`SearchOptions::as_of(t)` 在候选过滤阶段只保留有效期含 `t` 的文档；`SearchHit` 带回有效期端点；新增 `MemoryHub::list_knowledge_in_view_at` / `KnowledgeStore::list_in_view_at`。不设置时仍返回全部历史 / 未来文档，旧检索行为不变。CLI `remember` 支持 `--valid-from / --valid-until`，`recall` 与 `knowledge list` 支持 `--as-of`，`knowledge update` 支持设置、清除有效期端点。新增 `examples/game_timeline.rs`、2 项 `tests/knowledge_temporal.rs` 与 1 项 CLI 时间测试。
- **审计一致性修复**：快照“最新”键不再截断到本地秒；它用内嵌 RFC3339 的绝对秒 + 同秒数值序号 + 毫秒 + ID，保留时区偏移与毫秒精度，ID-only 损坏候选以保守秒内上界比较，避免同秒不同名选错及损坏文件静默回退。知识加载把无法解析、空 ID、文件名与内嵌 `doc_id` 不匹配或重复的路径记入写保护；`upsert` 对这些路径返回 `Corrupt`，`remember / update / confirm` 不会覆盖取证文件，其它知识仍可写，只有 `clear_all` 或人工修复后重开解除保护。新增 `tests/knowledge_resilience.rs` 与快照毫秒 / 时区回归。
- **重要度感知的上下文淘汰**：`ContextEntry` 新增 `importance: 1..=5`（默认 3）；超限仍按 `context_eviction_ratio` 决定淘汰数量，但先选低重要度、同重要度再选最旧（全默认时与旧 FIFO 等价），保留条目原顺序不变。新增 `ContextWindow::add_with_importance`、`MemoryHub::add_to_context_with_importance`、`StageOptions::context_importance(...)` 与 CLI `stage --context-importance`；非法重要度在 staging / context 写入前返回 `InvalidInput`。
- **知识与 Episode 生命周期字段**：新增 `importance`（默认 3）、`pinned`、`status: active|archived`、`reinforcement_count`、`last_reinforced_at`；旧 JSON 缺字段自动默认合法值。`RememberRequest` 可 `.importance(...) / .pinned(...) / .last_reinforced_at(...)`，`EpisodeRequest` 可 `.pinned(...)`。新增 `KnowledgeDoc::is_active / lifecycle_anchor / effective_importance_at` 与对应 Episode 辅助方法。
- **显式强化与可解释衰减**：新增 `MemoryHub::reinforce_knowledge / reinforce_episode`：重要度 +1（封顶 5）、强化次数 +1、设置游戏时间锚点并恢复 Active；知识 `revision+1` 并追加 `reinforced` change，早于锚点的时间回退原子拒绝。新增 `LifecycleStatus`、`LifecyclePolicy`、`LifecycleArchiveReason`、`LifecycleArchivedItem`、`LifecycleReport` 与 `MemoryHub::apply_memory_lifecycle(game_time, policy)`：按完整 `stale_after` 周期计算 `effective = max(1, importance - steps)`，不改写原重要度；未 pinned 的过期知识归档为 `expired`，衰减到阈值归档为 `decayed`；Episode 参与衰减。无效策略不改状态。
- **不破坏性软归档**：`status=archived` 保留全部 JSON、正文与证据，但有界默认检索（知识 / Episode）和知识 as-of 视角列表跳过；`SearchOptions::include_archived(true)` / `EpisodeSearchOptions::include_archived(true)` 可查，`get_* / list_*` 与 checkpoint 仍包含。`KnowledgeUpdate` 新增 `.importance(...) / .pinned(...) / .archive() / .activate()`。CLI 新增 `lifecycle <game_time> --stale-after ...`、`recall --include-archived`、`knowledge reinforce`、生命周期 update flags、remember importance / pinned / 锚点 flags；新增 `examples/game_lifecycle.rs`、4 项 `tests/memory_lifecycle.rs` 与 1 项 CLI 生命周期测试。
- **概念关系图**：新增 `Concept` / `ConceptRequest` / `Relation` / `RelationRequest` / `GraphStore` 与 `MemoryHub::upsert_concept / get_concept / list_concepts / remove_concept / relate_concepts / unrelate / list_relations`。概念含 ID、名称、别名、描述；关系含方向、宿主自定义 `kind`、`(0,1]` 权重与备注；同一 `(from,kind,to)` 有稳定 relation ID，再次写入只更新。未知端点 `NotFound`，自环 / 非法权重 / 空类型 `InvalidInput`，删除概念级联删关系。整图原子存于 `relations/graph.json`，坏图在打开时 `Corrupt`。
- **知识引用概念 + 多跳联想**：`KnowledgeDoc` / `RememberRequest` / `KnowledgeUpdate` / `SearchHit` 新增 `concepts`，支持 `.concept(...) / .concepts(...) / .clear_concepts()`，未知引用不参与遍历；删除概念不改写知识字符串引用。新增 `AssociationOptions`、`ConceptHit`、`AssociatedKnowledge`、`AssociationResult` 与 `MemoryHub::associate`：文本匹配概念名 / 别名 / 描述或显式种子，双向沿允许关系最多 `max_hops` 跳，路径分数按边权 × 每跳 `hop_decay` 衰减、`min_score` 剪枝，只保留严格更优路径；返回概念最佳 `score / hops / path` 以及引用已到达概念的 Active / 有效期 / 视角过滤知识（最高概念分排序，`top_k`）。支持 `as_of` / `include_archived` / `KnowledgeView`。
- **图谱整合、CLI 与示例**：`relations/` 纳入全量 Memory checkpoint / restore、`clear_all`、`stats`（`concepts / relations`）与 `full_cleanup`；`doctor` 新增 `relations` 层校验图格式、概念与关系。CLI 新增 `graph concept add / remove`、`graph concepts / relations`、`graph relate / unrelate`、`graph associate` 及筛选 flags；`remember` 与 `knowledge update` 新增可重复 `--concept`（update 有 `--clear-concepts`）。新增 `examples/game_graph.rs`、3 项 `tests/knowledge_graph.rs` 与 1 项 CLI 图谱测试。
- **显式批量 Episode → 知识巩固**：新增 `ConsolidationPolicy`（最低重要度4 / 非空 category / 可选固定 scope / episode kinds / 闭区间游戏时间 / max_items / include_archived）、`ConsolidationOutcome`、`ConsolidationItem`、`ConsolidationReport` 与 `MemoryHub::consolidate_episodes`。按游戏时间顺序筛选 Active Episode，通过既有 `remember_from_episode` 把**原摘要**写成普通未确认知识，复制 importance / pinned / tags，source 为 `episode:<id>` 并附 episode 证据；不生成摘要、不自动确认冲突、不删除 Episode。
- **证据幂等 / 冲突报告**：满足策略且已有任意知识证据引用该 Episode 的计入 `already_linked` 并跳过（不占 `max_items`），同文复用既有知识并累积证据（`linked_existing`），成功后只凭持久证据重启 / 重试也不会重复创建。相似 / 数值冲突只返回 `needs_confirmation` 与 similarity / conflict_reason，不写入、不附证据；宿主显式 confirm 后下次才变为已关联。报告含 skipped_archived / skipped_by_policy / deferred_by_limit 与各结果计数；`max_items` 分批可继续推进。CLI 新增 `consolidate <category>`，`needs_confirmation > 0` 返回退出码 3 并仍输出 JSON 报告；新增 `examples/game_consolidate.rs`、3 项 `tests/episode_consolidation.rs` 与 1 项 CLI 巩固测试。

### 兼容性 / 格式 / API 变化

- 从 **0.1.2** 升级到 **0.2.0**：原有知识、上下文、快照、staging / archival、行为 / 决策数据缺新字段时自动取安全默认值（scope=`world` / holder=`None` / 有效期无界 / importance=3 / pinned=false / status=active / reinforcement_count=0 / concepts=[]），不做文件重写迁移；上下文旧条目 importance=3，全默认时淘汰顺序与原 FIFO 等价。旧 JSON 的默认检索结果不因新增字段改变。
- `SCHEMA_VERSION` 升级为 `2`。版本 2 包含 episodes、relations 概念图、知识视角 / 生命周期字段与 checkpoints；新 workspace 写版本 2，已有版本 1 workspace 成功加载全部 Store 后自动升级标记，之后不认识这些层的旧二进制会被 `UnsupportedFormat` 拒绝打开。升级前建议备份 workspace；不支持旧二进制与升级后 workspace 混写。
- `HubStats` 新增 `episodes / episodes_by_scope / memory_checkpoints / memory_branches / memory_branch / concepts / relations`，`CleanupReport` 新增 `episodes / memory_checkpoints / concepts / relations`（序列化输出增加字段；Rust 结构体字面量会受影响）。公开导出 Episode、检查点与分支类型、图谱类型、巩固策略 / 结果 / 报告；`KnowledgeView`、`DEFAULT_KNOWLEDGE_SCOPE`、生命周期策略 / 报告 / 状态；`KnowledgeDoc` / RememberRequest / KnowledgeUpdate / SearchOptions / SearchHit / ContextEntry / ContextState / Episode / EpisodeRequest / EpisodeSearchOptions / StageOptions 的公开字段相应增加。`clear_all` 现在也删除概念图、检查点与分支并重置 `main`。
- `scope / holder` 是调用方负责的分区与认知标签，不是权限 / ACL；有效期是显式游戏内整数闭区间、`as_of` 是候选过滤。生命周期是宿主显式策略：没有后台调度、自动重要度推断、自动摘要 / 全自动巩固或动态 BM25 重要度加权，清理逐文档原子写盘而非跨 Store 单一事务。批量巩固只复制 Episode 原文并显式调用，不做 LLM 摘要 / 新事实推断 / 自动确认 / 自动建图边，不删除 Episode；I/O 失败可能已成功一部分，重试靠证据幂等。图谱也是显式写入：没有自动抽概念 / 边、关系类型推理、负权重、向量图检索或跨 workspace 同步，`associate` 只返回概念路径与知识。没有身份认证、嵌套信念或不确定度。检查点也没有增量去重、压缩、加密、合并或选择性回滚。

### 验证

- WSL Debian 与 Windows MSVC Rust 1.85.1：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、全量 **155 项测试（41 单元 + 113 集成 + 1 文档）** 通过；七个游戏示例、rustdoc `-D warnings`、`cargo package --locked` 与发布包验证通过。

## 0.1.2 — 2026-12-18 · 元数据更新、清理事务与诊断协调

### 新增

- **知识元数据更新 API**：新增 `KnowledgeUpdate`、`KnowledgeStore::update_metadata` 与 `MemoryHub::update_knowledge_metadata`。可显式设置 `category / source / provenance / verified / confidence / tags / evidence / vector`，支持清空可选字段；无变化不升 revision，有变化才原子写盘、`revision + 1`、追加 `metadata_updated` 并重建分类 / 标签 / 向量索引。非法输入与写盘失败不改内存；移入已有同文条目的分类会被拒绝。CLI 新增 `agfm knowledge update`（标量、标签及清空 flags；evidence / vector 通过 Rust API）。
- **可恢复的 `clear_all` 事务**：所有业务数据路径先原子 rename 到 `.agfm-clear-tx` 备份，清单从 `preparing` 提交为 `committed` 后才清内存并删除备份。提交前移动 / 清单写入失败会全部移回原位、内存不变；提交点之后立即重置内存。进程中断后下次打开会自动回滚未提交事务或完成已提交清理。事务目录由打开 workspace 时自动恢复，不删除 `meta.json` / 锁。
- **诊断与写者协调**：`DoctorReport` 新增 `busy: bool`。独立 `diagnose_workspace` 对已存在的 `.agfm.lock` 取共享锁；有活跃写者时返回 `healthy=false, busy=true, checked_files=0` 的未扫描报告，不再把写入中的 JSONL 尾行误报为损坏。已持锁的 `MemoryHub::doctor` 仍直接扫描。

### 加固

- `clear_context` 在上下文清空保存失败时删除本次自动创建的 `before_context_clear` 快照，避免失败后留下无用快照。
- 归档扫描在写入前对 `(category, dedup_id)` 做同批去重：同一 staging 文件里重复的合法行只写一条 `ARCHIVE_ENTRY`，重复项计入 `skipped`。
- 决策审查 ID 从 32 位 `decision_<8hex>` 加长到 64 位 `decision_<16hex>`，并在写盘前检查目标文件未占用，避免覆盖历史审查记录。

### API / 行为变化

- 新增公开导出 `KnowledgeUpdate`；`DoctorReport` 增加 `busy` 字段（JSON 输出同步增加）。
- `MemoryHub::clear_all` 返回的删除文件数现在统计事务移动的全部数据文件（含 `context_state.json`），并保留空目录结构与空上下文文件。
- 新增 7 项回归测试；测试总数 118（39 单元 + 78 集成 + 1 文档）。README / DESIGN 同步更新。

## 0.1.1 — 2026-12-17 · 数据安全与体检修复

### 修复

- **只读体检**：新增 `diagnose_workspace(path)`；`agfm doctor` 不再先创建 / 打开 `MemoryHub`，不会创建目录、写 meta 或抢独占锁。`meta.json` / `context_state.json` 损坏、workspace 不存在、目录不可读都会进入 `DoctorReport`，`--json` 输出报告并退出 2。
- **清理保护**：归档扫描把无法解析的坏行计入 `failed`；`full_cleanup` 在有坏行时不再删除过期 staging 文件。
- **崩溃尾巴**：staging / archival 的 JSONL 改为按字节切行，单行截断的 UTF-8 只算该行损坏；staging 写失败会关闭并重置行数缓存，`stage` 随后写上下文失败会截断回滚刚追加的行。
- **失败回滚**：`ContextWindow` 保存失败回滚内存；知识删除改为先删文件后更新内存，`clear_all` 失败后从磁盘重建视图；`append_json_lines` 写入 / flush 失败时截断回原长度。行为状态变化改为 `pending_transition` 写前意图 + 带 `transition_id` 的迁移日志，普通失败回滚旧状态并返回组合错误，进程在状态与日志之间中断则由下次打开补写或清除，不重复、不静默丢失审计。
- **知识检索**：`conflict_threshold=0` 仍保留同分类完全同文的幂等去重；`query_vector` 校验非空 / 有限 / 同维，写入端也拒绝混入不同维度的外部向量；`text::cosine` 不再截断比较不同长度向量；hybrid 向量权重为 0 不再返回零分向量命中；摘要对整串做与索引相同的规范化，再用前缀二分映射回原文（覆盖全角、组合字符与小写扩张）。
- **快照**：按快照内嵌创建时间和数值序号排序 / 取最新，不再依赖文件 mtime；损坏候选只在按 ID 时间/序号可能比当前最佳有效快照更新时才报告错误，不静默恢复旧快照，较旧损坏或仅共享前缀的其它名称不阻断查询。
- **边界**：极小正的 `context_eviction_ratio` 不会导致窗口突破上限；`meta.json` 校验 `format` 和整数 `schema_version`，缺失 / 类型错误按 `Corrupt` 拒绝。
- **CLI**：`remember` 需确认退出 3，`decide` 需更多信息退出 3、拒绝退出 4，`archive` / `cleanup` 有失败退出 2，`clear-all` 缺 `--yes` 的 JSON 输出统一为结构化对象；`--json` 下的运行期错误输出 `{"ok":false,"error":...}`。

### API / 行为变化

- 上层 Store 的构造器（`StagingLog::new`、`KnowledgeStore::new`、`SnapshotStore::new` 等）改为 crate 内部可见；外部统一通过持有 workspace 锁的 `MemoryHub` 使用。`SnapshotStore::create/delete/clear_all`、`MemoryHub::delete_snapshot` 要求 `&mut self`。
- `MemoryHub::close` 改为 `&mut self`，与“关闭后还可继续使用”的文档一致。
- `Behavior` 新增 `pending_transition: Option<BehaviorTransition>`（序列化时 `None` 省略，旧行为 JSON 仍可读），并导出 `BehaviorTransition`；迁移日志每行新增 `transition_id` 字段。
- 新增回归测试；测试总数 108（37 单元 + 70 集成 + 1 文档）。README / DESIGN 同步更新。

## 0.1.0 — 2026-12-17 · 首个 Rust 版本

Python 原型重构为独立的 Rust 记忆引擎（库 `ai_game_for_memory` + CLI `agfm`）。

### 新增 / 重构

- **类型化配置、错误与枚举**：`Config` + `with_*` builder 校验；`MemoryError`；`RiskLevel / VerifyStatus / CoarseType / ArchiveCategory / ReviewOutcome / Provenance / BehaviorStatus / SearchMode`。
- **持久化硬化**：所有整文件 JSON 原子写（临时文件 + `sync_all` + rename）；workspace 级操作系统独占锁（`fs4`），二次打开返回 `MemoryError::Locked`；staging 半行修复；`doctor()` 只读体检报告（坏行 / 坏文件 / 未知归档记录）。
- **知识治理**：知识卡片新增 `source / provenance / verified / confidence / tags / evidence / revision / changes`；默认“模型自述、未确认”；`confirm_knowledge` 升级为已验证；检索按 trust 权重降权未确认模型自述。
- **冲突 / 更新闸门**：`remember` 支持 `needs_confirmation`（显式 `doc_id` 已存在且不同 / 同分类 Jaccard ≥ 阈值）；`confirm` 才覆盖，旧正文入 `changes`，`revision + 1`；显式新 `doc_id` + `confirm` 创建独立条目。
- **检索重做**：NFKC 归一化、CJK 单字 + bigram、拉丁词 / 数字；tags 与 category 入索引；BM25 (k1=1.5, b=0.75) 与 128 维 CRC32 哈希向量用 **RRF** 融合（K=10，向量权重默认 0.5）；命中带 ranks / trust / snippet；支持外部向量 + `query_vector`；去除原型 min-max 线性混合。
- **决策审查改版**：废弃“理由长度决定结果”；改为结构闸门（`irreversible=true` 一律拒绝；低 / 配置范围内中风险自动放行；缺理由 / 缺可逆性声明 / 可逆但缺恢复路径 → `needs_more_info`；可逆 + 有恢复路径 → 批准）。长度占比仅作 `audit.advisory_only = true` 的审计字段。
- **上下文窗口**：结构化 `ContextEntry / ContextState`；严格 token 上界 + 截断标记；空上下文快照可恢复并清空窗口；兼容读取原型旧纯文本上下文格式。
- **快照**：完整 JSON state + 结构化上下文；名称 / 前缀 / ID 解析；同秒同名自动序号；删除接口路径穿越防护。
- **行为三态**：重新 `register` 更新定义并在状态变化时写审计；`transitions.log`；幂等的同状态调用。
- **CLI `agfm`**：stage / log / archive / snapshot / remember / recall / knowledge / decide / behavior / context / cleanup / stats / doctor / clear-all，全部支持 `--json`；`doctor` 损坏退出码 2；`clear-all` 需 `--yes`。
- **工程**：`examples/demo.rs`、README 重写、`docs/DESIGN.md`、CI（fmt / clippy / test / demo）、89 项测试。
- **兼容性**：旧 `context_state.json`、快照纯文本 `context`、旧 staging / archival / behaviors 字段形状可读；旧 `rag_index/documents` 知识不自动迁移；旧决策记录字段不同不读取。

### 移除

- Python 包 `ai_game_for_memory/`、`pyproject.toml`、Python 示例与测试（完整保留在 `prototype` 分支，已冻结、不再更新；也在 git 历史中）。
