# AI Game for Memory v0.8.2

本版发布于 **2027-01-01**，汇总 v0.8.1 之后的主线改动：游戏层新增深层认知、结构化事件和原子存档包；独立引擎句柄进入可测试的 workspace 包；新增只读派生知识证据审计；写路径、召回与模块结构继续收整；并提供默认关闭、真实依赖 `agfm-core 0.11.2` 的影子库原型。仍支持 Rust 1.85.1，目标平台不变。

## 升级前须知

- **备份旧工作区。** 本版把 Hub `SCHEMA_VERSION` 从 2 升为 **3**、游戏 `GAME_VERSION` 从 4 升为 **5**。旧知识 / Episode / pending 与 v1–v4 游戏状态按缺省字段兼容读取，成功打开后会写回新版本；不提供降级脚本，v0.8.1 及更早二进制会拒绝新版本，避免它们忽略新增持久字段后重写出错。托管负载来源标记和待宿主应用意图要求这个防降级门。
- **引擎类型的位置变了。** `EngineMemory / EngineCommand / EngineReply / EngineEnvelope / EngineError / ENGINE_PROTOCOL_VERSION` 不再由核心包 `ai-game-for-memory` 导出或包含，改从本仓库独立 workspace 包 `agfm-engine-bridge` 导入（lib `agfm_engine_bridge`）。bridge 单向依赖核心公开 API，仍为 `publish = false`，且根包 `exclude = ["bridge"]`；只安装 crates.io 根包不能获得它，需要引擎协议的使用方应使用仓库 workspace 源码，或暂留 v0.8.1。
- **JSON 引擎线协议带显式版本。** `execute_json` 请求顶层必须带 `protocol_version: 1`；缺失为 `invalid_command`，其他版本为 `unsupported_protocol_version`，响应无论成功失败都回报该版本。`acknowledge_host_applied` 必须给实际应用的完整 `HostStateRef { state_id, revision, digest }`，迟到旧确认不能解除新的恢复栅栏。
- **默认 feature 不变，核心-only 是新边界。** 默认仍为 `game`；设置 `default-features = false` 后只编译通用 `MemoryHub` / `agfm`，不再包含或导出 `GameMemory`。需要游戏层的依赖方须启用 `game`（或保留默认）。
- **`core-shadow` 是可选原型。** 它只在显式启用 feature 时编译 crates.io 精确锁定的 `agfm-core = "=0.11.2"`，默认构建与旧存储路径不切换，也不是可直接喂给角色的记忆后端。

## 游戏能力

### 自包含原子存档包与宿主确认

- 新增 `save_game_bundle(save_id, label, state_id, revision, payload)`、`load_game_bundle`、`host_payload`、`pending_host_apply`、`pending_host_payload`、`acknowledge_host_applied` 与 `prune_orphan_host_payloads`。不透明宿主字节按 SHA-256 内容寻址写入 `game/host_payloads/`，先落盘并 fsync，再创建记忆检查点，最后原子替换 `game/state.json` 的存档槽指针。
- 读包先核验负载完整摘要，再恢复记忆并返回 `GameBundleLoadReport { game, host_payload }`；缺失或篡改不会先建安全槽或恢复记忆。读包成功后持久化待宿主应用引用，宿主确认前拒绝改变游戏状态 / Hub 的入口；重开后可重取同一已核验字节继续恢复。零字节负载合法，负载不压缩、不加密，也不受 32 MiB 状态预算约束。
- 这项一致性只覆盖工作区内的库数据与传入的负载。宿主把字节写回自己的运行时 / 外部存档，仍需使用自己的幂等加载或原子替换，再显式确认。

### 结构化事件角色与直接因果

- 新增 `EpisodeRole::{Actor, Patient, Target, Beneficiary, Witness}`、`EpisodeParticipantRole` 与 `EpisodeRequest::role(actor, role)`；`EpisodeSearchOptions::role` 可精确过滤，召回命中携带完整结构化角色。角色与普通 `participants` 是独立维度。
- `EpisodeRequest::caused_by` / `Episode.caused_by` 保存直接前置事件；`GameMemory` 要求前置已经提交或在本回合更早缓冲，拒绝空 ID、重复、自引用和计划中的未来原因。`GameMemory::episode_causality` 返回直接前置与直接结果，不推断、不做传递闭包。
- 旧 `EventIngestRequest.parent_event_ids` 与新内联因果互相对齐：只给一侧会补另一侧，两侧都给必须一致；旧回执保存的父边继续在已提交 / pending 查询、邻接与召回中只读回退可见，旧文件与旧幂等哈希不必迁移。

### 嵌套信念与离散不确定度

- `RememberRequest::perspective(["alice", "bob"])` / `KnowledgeUpdate::perspective` 保存外 → 内归属链，最多 8 层；`holder` 恒为最外层，单层规范回旧式 holder。内层被提及不获得读取权；`KnowledgeView::perspective` 精确选链，`RecallOptions::belief_perspective` 只收窄当前角色可见集合。
- `BeliefUncertainty::{Speculative, Uncertain, Probable, Confident}` 是宿主声明的有序语气，不是概率、置信区间或真值判断；不改变 `confidence`、BM25 或 trust 权重，也不随嵌套层数自动传播。
- 新字段 serde 缺省且空值不序列化；旧知识与 pending `RememberRequest` 可直接打开。视角链进入同槽冲突、自动 ID 与元数据迁移校验，非法链 / 超深度在写 pending 前拒绝。

## 证据审计与可选独立内核

- `audit_game_memory` 新增只读派生证据检查：已提交知识与本回合 pending Remember 的 `kind="episode"` 引用，若事件已撤回 / 更正报告 `derived_knowledge_source_inactive`，若事件不存在报告 `derived_knowledge_source_missing`。它使用游戏自己的更正账本与有效事件投影，不自动归档、改正文或改变召回；非 Episode 证据不误报。
- 新 `core-shadow` feature 的 `sync_core_shadow_world_facts` 只把已提交、Active、world、无 holder / perspective / uncertainty / 游戏有效期 / 外部向量的简单事实复制到独立 `game/core-shadow/` workspace，由真实内核按 doc_id 幂等更新并移除不再合格的旧镜像；`search_core_shadow_world_facts` 走内核 BM25，只供宿主审计 / 调试，不是 Character / World 召回，也不能直接进入角色 prompt。
- 影子同步在 pending、维护、读档或宿主确认未完成时拒绝；未同步前搜索不自动建库；目标经链接逃逸、含旧游戏 / 关系标记、非 `agfm-core` schema 7 或非空无 meta 时在调用内核前拒绝。它不修改 `game/state.json`、正常召回、回合、存档或桥接。详见 [CORE_SHADOW.md](CORE_SHADOW.md) 与 [两仓边界](CORE_BOUNDARY.md)。

## 恢复、持久化与性能

- 普通 `MemoryHub::open / with_config` 遇到已有 `game/state.json` 在加载或修改前以 `Config` 拒绝，只有 `GameMemory` 的包内构造入口可接管。`maintain` 先把原回合、固定时间与策略持久化为 `pending_maintenance`，中途失败或重开后按原策略幂等恢复，报告由 `take_maintenance_recovery_report()` 一次取走。
- 普通缓冲写改为只复制实际修改的 pending / current 分区并在写入失败时恢复，不再每次克隆整份存档状态；`GameStateStore` 复用序列化缓冲，`begin_turn` / `discard_turn` / `commit_turn` 去掉重复整状态克隆，同时保持提交门、最后快照失败重试与磁盘回滚语义。
- 知识与 Episode 检索先在轻量评分行上按最终分数和 doc_id 选 top_k，再只为入选条目物化完整命中与 snippet；知识视角桶、缓存正文 token 集合与一次扫描的观察索引减少视图外扫描和重复分词。World 召回保持每个 scope 的原始相关性统计与角色加成排序，不改变评分规则或磁盘格式。
- Windows release 微基准的样本方向包括：2000 篇全命中 Hybrid `top_k=1` 约 7.14 → 1.50 ms；400 Episode / 32 可见 scope 的 World 召回暖样本约 29.8 → 1.18 ms；约 3 MB 状态、隔离 fsync 的失败写路径编码约 402 → 263 ms。它们是单机诊断观察，不是 SLA、跨机器保证或端到端持久化延迟承诺。

## 结构与仓库

- `GameMemory` 拆出 `GameStateStore`、只读 `recall` / `prompt`、纯 `validation`、`GameArchive`、`TurnTransaction`、连续性账本 `GameContinuityState` 与认知子域 `correction` / `observation`；共享状态仍留在原扁平 JSON，`#[serde(flatten)]` 只改内部结构而不改 `GAME_VERSION=5` 布局。
- 社交领域独立为 `game/social.rs`；bridge 移出核心为独立 workspace 包并增加 `protocol_version`；静态架构测试约束边界。这些是内部结构收整，不是把 Hub 与游戏文件变成单一事务。
- 新增 `examples/retention_benchmark.rs`，固定 seed、至少 3 回合、约 10 次检查点并包含中途与最终重开，输出命中、样本延迟与工作区字节；它检查显式工作负载下三类锚点保留，不是大规模随机质量基准。

## 验证与发布边界

- Windows MSVC 与 WSL Debian、Rust 1.85.1：`cargo fmt --all -- --check`；默认 workspace clippy 与测试；`rustdoc -D warnings`；10 个示例；`cargo package --locked`；crates.io publish dry-run。
- 默认 feature **305 项**测试（78 单元 + 226 集成 + 1 文档）；`core-shadow` feature **308 项**（额外 3 项真实内核镜像测试）；核心-only **51 项** lib 测试。CI 在 Windows、Ubuntu 都运行默认门禁与可选 `core-shadow` 测试 / Clippy，并在版本标签上运行发布 dry-run。
- 发布标签是普通 annotated tag，不提供 GPG / SSH 签名标签、预编译二进制或 crates.io provenance。请以 Git 提交、crates.io 的源码包校验和及 `.cargo_vcs_info.json` 对应提交为准。
- `agfm-engine-bridge` 仍不单独发布；`core-shadow` 仍是原型。没有将全部通用内核能力搬入游戏，也没有删除游戏自己的视角、观察、关系、承诺、回合或存档语义。
