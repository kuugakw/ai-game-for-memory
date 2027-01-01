# 与 agfm-core 的边界对照与收口方案

> [主页](../README.md) · [文档索引](README.md) · [设计说明](DESIGN.md)

**对照日期：2027-01-01。** 本文是两仓架构盘点，不代表迁移已经完成。

## 基线

- 通用内核：本地 `D:\ai\工作区\agfm-core`，`agfm-core 0.11.2`。对照时 `main` / `origin/main` 为 `aa52122`，已正式发布，磁盘 schema **7**，线协议 **v10**。
- 游戏仓库：本仓库 `ai-game-for-memory`，Cargo 版本仍为已发布的 `0.8.1`；对照基线为 `fe4860a`。近期游戏写路径优化已在未发布 `main` 上，未改版本或发布。
- 本仓库 [Cargo.toml](../Cargo.toml) 与 `Cargo.lock` 当前没有 `agfm-core`；[bridge/Cargo.toml](../bridge/Cargo.toml) 只依赖本仓库。
- 本仓库内嵌旧通用实现使用 `FORMAT_NAME = "ai-game-for-memory"`、`SCHEMA_VERSION = 3`；`agfm-core 0.11.2` 使用 `FORMAT_NAME = "agfm-core"`、`SCHEMA_VERSION = 7`。两者不是同一磁盘格式。

## 结论

**当前不能靠“删掉重复文件、添加 `agfm-core = "0.11.2"`、再 re-export”完成收口。**

在隔离 worktree 中做了最小依赖试编译：只保留 `game` 与根 re-export，将原内嵌通用模块替换为 `pub use agfm_core::*`，库目标首轮即出现约 **77 个编译错误**。错误不是缺几个 builder 或路径重命名，而是旧游戏层与当前通用内核在身份模型、知识模型、事件模型、持久化 DTO 与 Hub 能力上已发生结构性分叉。

因此下一步应先选定边界模型，再做纵向迁移切片。直接机械替换会破坏游戏可见性、排序、历史语义及旧工作区兼容性。

## 代码分布

本仓库当前约 25,796 行 `src/*.rs`，可分为：

| 分区 | 当前内容 | 约行数 | 判断 |
|---|---|---:|---|
| 内嵌旧通用实现与入口 | `archival / behavior / checkpoint / config / consolidation / context / decision / doctor / episode / error / graph / hub / knowledge / lifecycle / lock / model / snapshot / staging / text / util` 及入口 | 14,509 | 应收敛到 `agfm-core`；暂时仍是实际编译路径和公开 API |
| 游戏特化层 | `src/game/**`：模型、认知、观察、社会、回合、存档、校验、投影等 | 11,287 | 游戏仓库的长期主体；需适配通用内核新契约 |

`agfm-core 0.11.2` 不仅包含上表通用模块的更新版本，还新增了 `access / batch / derivation / erasure / history / maintenance / quality / quota / recall / usage` 等实现。即使同名模块行数接近，语义也未必兼容，例如内核的 `knowledge.rs`、`hub.rs`、`episode.rs` 已显著扩展。

## 结构性差异

| 主题 | 本仓库内嵌旧实现 | `agfm-core 0.11.2` | 对游戏层的影响 |
|---|---|---|---|
| 知识与可见性 | `RememberRequest` / `KnowledgeDoc` / `SearchHit` 带 `scope`、`holder`、`perspective`、`uncertainty`；`KnowledgeView` 按这些字段过滤 | 以 `namespace` 为分区，以能力 / 会话为访问边界；没有上述游戏信念字段 | `GameMemory` 的 world、私有 actor scope、group scope、嵌套视角不能只做字段改名；直接映射到 namespace 会改变可见范围与检索候选集 |
| 知识时间 | 游戏内整数闭区间及 `as_of` | 主张字段为 `[valid_from, valid_until)` 左闭右开，并引入 `claim_key / supersedes` | 边界相等的旧数据与新查询语义不同，必须有显式转换规则和测试 |
| Episode | 游戏层直接依赖 `game_time`、`scope`、`pinned` 等字段，以及按多 scope 的排序召回 | `Episode` / `EpisodeRequest` 以 `occurred_at`、`namespace`、`details`、`EpisodeStatus` 等组织；没有相同 scope 召回入口 | 事件类型、时间、游戏生命周期与因果排序都需要游戏侧 DTO／投影或通用内核新契约 |
| Pending 持久化 | 旧 `RememberRequest` / `EpisodeRequest` 等直接 `Serialize + Deserialize` 进 `game/state.json` | 当前通用请求类型不提供同样的 serde 持久化形状 | 不能把内核请求对象原样塞进 pending；游戏层需要独立、版本化的待应用 DTO，并在 replay 时转换 |
| Hub 测试与恢复钩子 | 游戏层调用 `with_config_for_game`、`apply_memory_lifecycle`、`preflight_remember` / `preflight_episode`、`search_episodes_ranked_in_scopes`、`ensure_usable`、`poison_for_test` 等 | 其中多项不存在或为私有；生命周期、检索、会话与配额 API 已改变 | 不能依赖私有字段或复制内核实现来“补洞”；需要公开的通用边界，或把游戏专属逻辑移回游戏层 |
| 配置、报告与策略 | 旧 `Config` / `LifecycleReport` / `ConsolidationPolicy` 形状 | 同名类型已有新字段／方法，部分旧字段不存在 | 适配不仅是调用改名，还涉及配置持久化、检查报告和策略选择 |

持久化需要特别注意：旧通用状态和 `GameMemory` 的 pending、摘要、观察、关系、承诺存在跨文件提交顺序。迁移不能只转换 JSON 字段；必须继续保证“内核效果可幂等重放、游戏最终快照最后提交、宿主负载确认前不继续写”的顺序。

## 可选路线

| 路线 | 内容 | 主要代价与风险 | 判断 |
|---|---|---|---|
| A. 直接替换依赖 | 删除旧模块，游戏类型别名到新内核 | 已由试编译证明不可行；字段、DTO、行为与磁盘格式均不兼容 | 不采用 |
| B. 游戏职责回移内核 | 给 `agfm-core` 增加可选游戏视角、多 scope 召回、游戏时间等能力，再由游戏层调用 | 两仓要共同版本化；通用内核会重新承担游戏概念；但可保留原生过滤与排序 | 仅在通用内核明确接受“可选游戏适配协议”时采用 |
| C. 游戏侧扩展账本 | 内核保存通用知识／Episode 与检索原语；游戏账本按内核 ID 保存 scope、holder、perspective、uncertainty、观察来源、游戏时间等，并负责过滤／排序／投影 | 需要设计双文件一致性、重放、分页取候选、删除／擦除联动；不能偷偷改排序或可见性 | **推荐的长期边界**：保持 `agfm-core` 通用，游戏语义归游戏仓库；需先做契约与纵向原型 |
| D. 暂时冻结现状 | 旧内嵌通用实现只修安全问题，不再加通用能力；游戏新优化只做特化层 | 暂不破坏兼容，但双实现债务继续存在 | 只能作为迁移期的过渡状态 |

路线 C 中可以把 namespace 用作访问分区或索引提示，但**不能把 `scope → namespace` 当成语义等价**：分区会改变“全库词频”与候选集，旧评分、召回率和跨 scope 排序必须逐项对照。

## 推荐收口步骤

### 1. 冻结与决策

- 在本仓库把内嵌通用模块标为 legacy：除安全、数据损坏修复外，不再在此处新增或优化通用检索／通用图／通用检查点能力。
- 新的通用能力只在 `agfm-core` 实现；本仓库只提交游戏特化变化。
- 选定路线 B 或 C，并明确兼容承诺：下一次游戏大版本是否提供单向旧工作区导入；是否保留旧 `ai-game-for-memory` 通用 re-export 的弃用周期。
- 决定 CLI 命名：两仓当前二进制都叫 `agfm`。作为库依赖时不会安装内核二进制，但同一环境面向用户安装两包时会有命名冲突，需要在发布前决定游戏 CLI 是子命令委托还是改名。

### 2. 先做公开契约的纵向切片

不要先全量删文件。先在隔离分支以 `agfm-core = "=0.11.2"` 为真实依赖做一个垂直切片：

1. `GameMemory::open` 创建／锁住核心工作区，并仍独占 `game/state.json`。
2. 一条知识缓冲 `remember` → 回合标记 → commit → 核心公开写入 → 游戏最终快照；用独立游戏 DTO 保存 pending。
3. 一条带 `actor:alice`、`perspective=["alice","bob"]`、游戏有效期的读取投影，证明可见性、候选、排序与旧实现逐项一致，或把差异写成明确迁移说明。
4. 在该切片注入最终写失败，验证内核幂等重放和游戏 pending 恢复仍成立。
5. 再验证一次完整存档包／宿主负载握手；这是跨越通用内核、游戏状态和宿主负载的最高风险路径。

切片不通过时停止扩展，不删除旧实现。若瓶颈是内核缺少公开且通用的能力，应把最小需求提交到 `agfm-core`，而不是访问私有函数或再次在游戏仓库复制一份。

### 3. 再迁移数据与 API

- 为旧 `ai-game-for-memory` 工作区提供显式、可备份、可验证的升级入口；检测旧格式时拒绝“像空工作区一样打开”，避免旧内核文件被新格式覆盖。
- 规定单向升级标记；旧二进制与新二进制不能交替写同一目录。迁移逐条校验 ID、作用域、视角、有效期、状态、证据与游戏 pending。
- 移除游戏 crate 对通用层的公开 re-export 前给出弃用说明；或者明确保留为未发布兼容别名，但不继续拥有实现。
- CLI 通用命令归 `agfm-core`，游戏命令只保留游戏事务与存档语义；桥接 `agfm-engine-bridge` 改为只面向游戏层公开 API。
- 最后删除旧通用模块与文件，将纯通用测试归入 `agfm-core`；游戏集成测试保留并改为新依赖。

### 4. 验收条件

- 正常依赖树中只有 `agfm-core 0.11.2+` 一份通用实现，游戏 crate 不再编译旧 `hub / knowledge / episode / graph / checkpoint` 等副本。
- 游戏层不访问通用内核私有路径、私有字段或测试后门；需要的操作有公开 API。
- `GameMemory` 的角色可见性、认知投影、触发排序、回合回滚、中断恢复、原子存档包、宿主确认与桥接协议回归通过。
- 旧工作区要么被完整导入并重开健康，要么在写入前被明确拒绝；绝不静默丢字段。
- Windows 与 Linux 的格式、Clippy、rustdoc、默认测试和核心-only 构建门禁通过；发布前再决定版本与迁移说明。

## 本轮没有做什么

没有把试验性 `Cargo.toml`／`lib.rs` 改动留在本仓库，没有删除任何旧模块，没有伪造 `agfm-core` 依赖，也没有改版本或发布。原因是直接替换无法编译且会改变公开语义；下一步需要按上述路线选择先定游戏扩展契约，再做小切片，而不是把未验证的大爆炸迁移推到主线。
