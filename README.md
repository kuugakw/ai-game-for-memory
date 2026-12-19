# AI Game for Memory

[![tests](https://github.com/kuugakw/ai-game-for-memory/actions/workflows/tests.yml/badge.svg)](https://github.com/kuugakw/ai-game-for-memory/actions/workflows/tests.yml)
[![Rust](https://img.shields.io/badge/Rust-1.85%2B-orange.svg)](https://www.rust-lang.org)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Release](https://img.shields.io/badge/release-0.3.1-blue.svg)](https://github.com/kuugakw/ai-game-for-memory/releases/tag/v0.3.1)
[![crates.io](https://img.shields.io/crates/v/ai-game-for-memory.svg)](https://crates.io/crates/ai-game-for-memory)

> 给**本地 / 离线 AI 应用与游戏**用的分层记忆引擎：纯 Rust、纯文件（JSON / JSONL）、零网络依赖、无数据库。
>
> 上下文有上界，记忆无上界；状态用快照精确恢复，知识用本地检索按需取出；模型自述默认未确认，
> 冲突改写必须先确认；高风险决策按结构闸门审查——不是按谁的文笔更长。

**仓库**：<https://github.com/kuugakw/ai-game-for-memory> · **crate**：`ai-game-for-memory` · **库导入名**：`ai_game_for_memory` · **命令行**：`agfm`

> 最新发布版本 **0.3.1**（[GitHub Release](https://github.com/kuugakw/ai-game-for-memory/releases/tag/v0.3.1) · [crates.io](https://crates.io/crates/ai-game-for-memory/0.3.1)）。0.3.0 新增 **`GameMemory` 游戏接入层**（角色可见性、场景 / 意图召回、模型上下文、回合 / 存档绑定）；0.3.1 参考实战项目 `dsh-ai-for-memory` 校准 BM25 / RRF / 冲突阈值 / 上下文预算默认值，见 [`docs/PARAMETERS.md`](docs/PARAMETERS.md)。底层 `MemoryHub`、Episode / 信念 / 有效期 / 生命周期 / 图谱 / checkpoint 全部保留，磁盘 schema 仍为 2。`main` 分支是 Rust 实现；Python 原型保留在 `prototype` 分支，只作参考、不再更新。

### 游戏接入层 `GameMemory`（0.3.0）

`MemoryHub` 仍是底层引擎；`GameMemory` 私有持有它，专门承载游戏循环：

- **角色 / 可见性**：注册角色 ID 必须是规范形式（小写 / NFKC / 单空格），自动有公共 `world` 与私有 `actor:<id>` scope；`grant_scope` 可共享 `group:party` 等作用域，但保留的 `actor:*` 私有 scope 不能授予。`remember_private` 写私有知识；`recall_for(actor, …)` 只取角色可访问 scope 中 `holder=None` 的已确认 / 未确认陈述 + 该角色自己的信念，不混入其他角色信念。`actor_id` 由调用方传入，库不做身份认证。
- **场景 / 意图召回**：当前场景地点给同地 Episode 加权、参与者亲历 / 在场关联加权；`RecallIntent::{Dialogue, Planning, Reflection}` 改变知识 / 经历 / 承诺 / 关系编排。`RecallBundle` 带逐条 `RecallExplanation`（scope、holder、得分、亲历 / 同地点、到期等）。
- **模型上下文**：`RecallBundle::render_prompt(max_estimated_tokens)` 输出有预算的提示块，明确“有限所知不是全知”。`verified=false` 的 holder=None 内容标为“未确认陈述（不等于客观事实）”，已由可信宿主确认的才标“已确认的客观事实”；角色信念始终标“持有者信念（可能不可靠）”。Episode 区分“亲历”与“可访问事件记录”。被预算省略的候选列入 `omitted_ids`；仍是启发式 token 估算。
- **显式回合**：`begin_turn(time)` → `remember / record_episode / add_commitment / set_commitment_status / update_commitment / set_relationship / adjust_relationship / remove_relationship` → `commit_turn`。Episode `game_time` 不能晚于当前回合。回合缓冲会落盘，重启后仍可继续；`discard_turn` 在未开始提交时丢弃。提交前做顺序投影预检（含同回合多条 confirm 的同槽冲突、哈希碰撞、向量维度）；开始提交后先幂等应用 Hub 写入，再原子写关系 / 承诺 / 时间，中途崩溃可重试收敛，开始提交后不能直接丢弃。角色 / scope / 场景是宿主管理操作，有 pending 回合时拒绝修改。
- **纠错与信任边界**：`host_confirm_knowledge(doc_id)` 是**可信宿主 / 人类 / GM**入口，会写 `provenance=user`；不能暴露给 NPC 或模型工具。角色相信自己的信念只靠 `holder`，不需要也不得通过此入口“自我确认真实”。宿主确认只表示卡片经审查，角色信念仍按可能不可靠渲染。当前 `GameMemory` 未暴露知识删除 / 元数据更新；底层 `MemoryHub` 可用，但直接混用会绕过本层，删除纠错仍属后续。
- **游戏存档**：`save_game(save_id, label)` 将全部 MemoryHub checkpoint 与角色、作用域、场景、关系、承诺、回合快照绑定；`load_game(save_id)` 一起回滚，并带中断恢复意图。读档前自动保存 `__safety_*` 槽，`safety_save_id` 可通过 `load_game` 整体恢复；`list_saves` 不列自动槽，`list_all_saves` 才列。同步读档失败且 Hub 已回滚时清除恢复意图，不锁死工作区。读档不会留下未保存时间线里的 NPC 记忆、承诺或关系。存档与恢复意图是 `game/state.json`，schema 仍 2；通过 `GameMemory` 使用即可，不要与直接 `MemoryHub` 写入混用。
- **承诺 / 关系**：Promise / Plan / Obligation / Event 带 owner、counterparty、scope、made/due 游戏时间与 Open/Fulfilled/Broken/Cancelled/Expired；Open 承诺可用 `update_commitment` 改摘要 / 对方 / 到期时间（保留稳定 ID），已关闭的先改状态再重谈。关系是 `from → to` 的 trust / affinity / fear 三维有向态度，`remove_relationship` 可真正退场而非留中性占位。`maintain` 在已提交时间显式归档生命周期、可选巩固 Episode，并把过期 Open 承诺标 Expired（不后台调度）。

完整纵向切片见 `examples/game_memory.rs`（可见性 → 场景提示 → 存档 → 坏结局 → 读档）。

---

## 这是什么

`ai-game-for-memory` 是一个可以嵌进**单机游戏、游戏服务器、离线 Agent、桌面本地 AI** 的记忆层：

```text
游戏 / 本地 AI 宿主
   │  写入动作、对话、事实、决策、状态
   ▼
MemoryHub（Rust 库 / agfm CLI）
   ├── 临时流水 staging   每一刻发生了什么（追加写 JSONL，按小时滚动）
   ├── 分类归档 archival  按粗分类整理后的档案（幂等、可重放）
   ├── 快照 snapshots     宿主 state + 可选上下文；不覆盖知识 / 归档等其它层
   ├── 知识库 knowledge   世界事实、NPC 设定、角色信念……带 scope / holder，可检索、可审查、可更新
   ├── 概念关系图 relations 概念节点 + 有类型 / 权重的边；知识引用概念，可做有界多跳联想
   ├── 事件 memory episodes 谁在何时何地做了什么：游戏时间、参与者、地点与重要度，可检索、可批量巩固为知识
   ├── 全量记忆检查点 checkpoints 全部业务层的一致存档；可回退或从旧存档开独立分支
   ├── 决策审查 decisions 高风险动作的正反合 + 可逆性 / 恢复路径闸门
   ├── 行为三态 behaviors 可复用、可完成、可退场的做事方法
   └── 上下文 context     有 token 上界的当前窗口，清空前自动存档
```

它**不是**：

- DSH 插件。另一份成熟项目 [`dsh-ai-for-memory`](https://github.com/kuugakw/dsh-ai-for-memory) 是面向 DSH 的项目级记忆插件，强依赖 DSH 的会话、工具、面板和模型运行时；本项目是独立的 Rust crate + CLI。
- 聊天记录收藏夹、向量数据库或托管服务。
- 生产级分布式存储。默认单写者、单机本地文件；没有事务性 WAL、没有并发写保护之外的写入协调。
- 安全边界。决策审查是调用方声明驱动的流程；可信度字段由宿主负责如实填写。

### 从 Python 原型到 Rust：保留什么，改了什么

原型（纯 Python 标准库、约 500 行 README 的原型）验证了分层记忆的方向，之后长期未动。
DSH 插件在真实使用中把不少设计打磨成熟。这次重写只吸收**对所有本地 AI 应用都通用**的经验，
不照搬插件形态：

| 原型 | Rust 版 | 来自哪里的经验 |
|---|---|---|
| 单文件复制运行的 Python 包 | 带类型、`Result` 错误、配置校验的 Rust crate + `agfm` CLI + 186 个测试 + CI | 工程化 |
| 状态直接用 `open(..., "w")` 写 | 所有 JSON 状态 **原子写**（临时文件 + `sync_all` + rename） | 崩溃安全 |
| 无并发保护 | 每个 workspace 打开时获取**操作系统级独占文件锁** | 单写者是硬约束 |
| 错误打印一行然后吞掉 | 库返回 [`MemoryError`](src/error.rs)，读取坏行时跳过但 `doctor()` 可查 | 诚实报错 |
| 知识只有 `text / category / vector` | 知识有 `source`、`provenance`、`verified`、`tags`、`evidence`、`revision`、`changes` | 插件：模型自述不是事实 |
| 相同 `doc_id` 直接覆盖、相似文本随便写 | 改写已有 `doc_id` 或与同分类已有条目高度相似 → 返回 `needs_confirmation`，`confirm` 才覆盖，并记录旧正文 | 插件：冲突 / 更新闸门 |
| BM25 与 128 维哈希向量做 min-max 分数线性混合 | BM25 与向量各自排名后做 **RRF 排名融合**；token 加 NFKC + 中文单字/双字；标签与分类可检索；结果带摘要片段 | 插件：RRF、分词与召回经验 |
| 正反合按**理由文本长度**决定批准 / 拒绝 | 长度占比降级为**仅审计**；改为**结构闸门**：不可逆一律拒绝、可逆必须给出恢复路径、缺信息返回 `needs_more_info` | 插件：长度阈值会被“多写点理由”绕过，已废弃 |
| 纯文本上下文 / 恢复时按行切 | 结构化上下文条目；快照保存结构化 `ContextState`；仍兼容读取原型的旧纯文本 | 状态精确恢复 |
| 原型 `rag_index/documents` 目录 | `knowledge/<脱敏ID>_<哈希>.json`；**JSON 文档是唯一事实来源**，内存索引由文档构建 / 增量更新 | 派生视图可丢 |

### 没有从 DSH 插件照搬的部分

插件是 DSH 的插件，它的很多能力只对 DSH 的宿主模型成立；本项目**刻意不做**：

对话隔离 / 共享层授权、DSH 面板与工具 schema、用户画像层、技能库、MCP / HTTP 服务、
NAS / Git 同步、SQLite 镜像与 SQL 查询、本地 llama.cpp 引擎、DSH 会话日志修复、
自动注入与上下文续接包。

适用范围不同：插件管理**一个项目里多个对话**的长期协作记忆；本 crate 是可嵌入的记忆层。
知识卡片已有 `scope` 分区与 `holder` 认知归属，Episode 也有 `scope` 标签与游戏时间；
底层 `MemoryHub` 的 `scope / holder` 仍只是宿主声明的标签，不是 ACL。0.3 的 `GameMemory` 在其上增加**接入层可见性**：调用方按 actor_id 召回时只返回该角色可访问 scope 中 holder=None 的已确认 / 未确认陈述 + 该角色自己的信念，关系只读取以该角色为起点的态度，并在存档中一起快照。调用方必须如实传当前 NPC 的 actor_id（没有身份认证）；这不是操作系统 / 进程级安全边界——宿主与磁盘读取者能访问整个 workspace，对抗恶意插件需要进程隔离或不同 workspace。

---

## 快速开始

### 作为库使用

```toml
# Cargo.toml
[dependencies]
ai-game-for-memory = "0.3.1"

# 或直接依赖 GitHub tag / 本地仓库：
# ai-game-for-memory = { git = "https://github.com/kuugakw/ai-game-for-memory", tag = "v0.3.1" }
# ai-game-for-memory = { path = "../ai-game-for-memory" }
```

```rust
use ai_game_for_memory::{
    Config, DecisionRequest, KnowledgeUpdate, MemoryHub, RememberRequest, RiskLevel, SearchOptions,
    StageOptions,
};

fn main() -> Result<(), ai_game_for_memory::MemoryError> {
    // 每个存档 / NPC 一个 workspace；同目录只允许一个实例打开
    let mut hub = MemoryHub::open("save_001_memory")?;
    // 或者：MemoryHub::with_config(Config::new("save_001_memory")
    //     .with_context_max_tokens(8_000).with_rag_top_k(3))?

    // ① 临时流水：动作、错误、推理……写下来，同时进入上下文窗口
    hub.stage_action("进入酒馆", StageOptions::default().source("game_loop"))?;
    hub.stage_error("存档写入超时", StageOptions::default().source("save_api"))?;

    // ② 归档：按粗分类幂等路由；重复调用不会写重复条目
    let stats = hub.process_archival(None)?;
    println!("archived={} skipped={} failed={}", stats.archived, stats.skipped, stats.failed);

    // ③ 知识：默认是“模型自述、未确认”，检索时会降权
    let created = hub.remember(
        RememberRequest::new("酒馆老板叫老约翰", "world_facts")
            .source("dialogue")
            .tag("tavern"),
    )?;
    let doc = created.doc.expect("created 一定带 doc");

    // 显式更新元数据（正文不变）：标签、置信度、来源、证据、分类或外部向量
    let curated = hub.update_knowledge_metadata(
        &doc.doc_id,
        KnowledgeUpdate::new()
            .confidence(0.95)
            .tags(["tavern", "owner"]),
    )?;
    println!("metadata revision={}", curated.revision);

    // 用户 / 宿主确认之后才升级可信度（verified=true, provenance=user）
    hub.confirm_knowledge(&doc.doc_id)?;

    // 冲突闸门：改口说“叫小约翰”不会直接覆盖——先返回 needs_confirmation
    let blocked = hub.remember(RememberRequest::new("酒馆老板叫小约翰", "world_facts"))?;
    println!("{:?}", blocked.status); // NeedsConfirmation
    // 确认后才更新同一条，revision + 1，旧正文进 changes
    let updated = hub.remember(
        RememberRequest::new("酒馆老板叫小约翰", "world_facts").confirm(true),
    )?;
    println!("{:?}", updated.status); // Updated

    // ④ 本地检索：BM25 + 128 维哈希向量 RRF 融合；也可以指定 category / mode
    let hits = hub.search("酒馆老板", &SearchOptions::default().top_k(3))?;
    for hit in &hits {
        println!("{:.4} {} {} {}", hit.score, hit.doc_id, hit.category, hit.snippet);
    }

    // ⑤ 快照：不可逆操作前保存任意 JSON 状态，需要时精确恢复
    hub.add_to_context("玩家接受了酒馆老板的委托", "dialogue")?;
    let snap = hub.create_snapshot(
        "before_boss_fight",
        Some(serde_json::json!({"hp": 87, "gold": 120, "quest": "find_key"})),
        true, // 连当前上下文窗口一起存
        None,
    )?;
    let restored = hub.restore_snapshot(&snap.snapshot_id)?; // 同时精确恢复上下文

    // ⑥ 决策审查：结构闸门，不是文笔比赛
    let review = hub.review_decision(
        DecisionRequest::new("删除所有存档", RiskLevel::High)
            .thesis("释放磁盘空间")
            .antithesis("可能丢失玩家进度")
            .irreversible(false)
            .recoverable_via("从 before_boss_fight 快照回滚"),
    )?;
    println!("{:?} gateway={:?}", review.outcome, review.audit.gate);

    // ⑦ 清空上下文前默认会自动打快照
    let _cleared = hub.clear_context(None)?;
    let _ = restored;
    Ok(())
}
```

更完整的可运行示例：

```bash
cargo run --example demo
```

### 作为命令行工具使用

```bash
# 从 crates.io 安装 v0.3.1（仓库根目录也可用 cargo install --path .）
cargo install ai-game-for-memory --version 0.3.1 --locked

agfm -w save_001_memory stage action "进入酒馆" --source game_loop
agfm -w save_001_memory archive
agfm -w save_001_memory remember "酒馆老板叫老约翰" --category world_facts --source dialogue
agfm -w save_001_memory recall "酒馆老板" --top-k 3
agfm -w save_001_memory decide "删除所有存档" --risk high \
  --thesis "释放空间" --antithesis "可能丢失进度" --irreversible false --recoverable-via "从快照回滚"
agfm -w save_001_memory snapshot create checkpoint --state '{"hp":42}' --include-context
agfm -w save_001_memory snapshot list
agfm -w save_001_memory stats
agfm -w save_001_memory doctor
```

所有子命令都支持 `--json` 输出（stdout 为机器可读 JSON）；默认输出中文摘要。`--json` 下的运行期错误和
`clear-all` 拒执行也会在 stdout 输出 JSON（分别为 `{"ok":false,"error":...}` 和
`{"refused":true,...}`）；clap 的参数解析错误仍由 clap 自行输出。
`-w / --workspace` 可放在子命令前后，也可用环境变量 `AGFM_WORKSPACE` 指定。
默认 workspace 是当前目录下的 `ai_game_for_memory_data/`。

退出码：`0` 成功；`1` 运行期 / 技术错误；`2` 数据不健康或需用户补标志（`doctor` 不健康、`archive` / `cleanup`
有 `failed`、`clear-all` 缺 `--yes`）；clap 的参数 / 用法错误同样退出 `2`，但输出在 stderr 且不是 JSON；
`3` 需要补充信息（`remember` 的 `needs_confirmation`、`decide` 的 `needs_more_info`）；`4` 决策被拒绝。
脚本应同时检查 `status / outcome / healthy` 等 JSON 字段。

常用命令：

| 命令 | 作用 |
|---|---|
| `stage <action\|screenshot\|decision\|error\|reasoning\|state\|unknown> <content>` | 追加一条临时流水（`--source/--risk/--verify/--metadata`） |
| `log [--limit N]` | 查看最近的流水 |
| `archive [--category C]` | 归档（幂等）；不带分类时按粗分类自动路由 |
| `remember <text> --category C [--doc-id ID] [--source S] [--provenance model\|user\|authored] [--verified] [--tag T]... [--confirm]` | 写知识；默认未确认模型自述；相似 / 改写冲突需 `--confirm` |
| `recall <query> [--top-k N] [--category C] [--mode hybrid\|bm25\|vector]` | 检索知识 |
| `knowledge list\|get\|confirm\|update\|remove` | 管理知识；`confirm` 把条目升级为已验证事实；`update` 显式更新元数据 |
| `snapshot create\|list\|restore\|delete` | 快照；`restore` 会打印 state 并同时恢复上下文 |
| `decide <text> --risk low\|medium\|high [--thesis S] [--antithesis S] [--irreversible true\|false] [--recoverable-via S]` | 正反合 / 可逆性审查 |
| `behavior register\|list\|get\|activate\|complete\|retire` | 行为三态 |
| `context add\|info\|show\|clear` | 有上界的上下文窗口；`clear` 默认先快照 |
| `cleanup` | 归档 + 清理过期流水 + 统计 |
| `stats` / `doctor` | 总览统计 / 只读体检（有损坏或 workspace 忙时退出码 2） |
| `clear-all --yes` | 清空全部业务数据（不加 `--yes` 拒绝执行） |

`--state`、`--metadata` 接受 JSON 字符串或 `@文件路径`。

`knowledge update <doc_id>` 支持 `--category / --source / --provenance / --verified true|false / --confidence / --clear-confidence / --tag / --clear-tags`；
未传字段保持原值，`--tag` 传入时完整替换标签。
`evidence` 与外部 `vector` 的更新使用 Rust API 的 `KnowledgeUpdate::evidence / vector / clear_vector`。

---

## 十层能力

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
- 每行写完 `flush`；读到坏行跳过，`doctor()` 报出路径与行号；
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
- `name` 只影响文件名（脱敏 + 哈希），原始名称保存在内容里；查找支持精确 ID → 名称（取最新）→ ID 前缀（取最新），“最新”按内嵌时间戳的绝对秒（保留时区偏移）、同秒数值序号、毫秒与 ID 比较，**不截断到本地钟面秒**，也不依赖文件 mtime；若损坏候选只有 ID 可用，则以 ID 本地时间的保守秒内上界估算，可能比当前最佳有效快照更新就返回错误，不会静默回退；较旧的损坏文件或仅共享名称前缀的其它快照不会阻断查询；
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
- **恢复事务**：先验证目标 manifest 与每个文件的大小 / SHA-256，复制到 `.agfm-restore-tx/<id>/incoming`；再关闭 staging 句柄，把当前业务路径 rename 到同事务 `backup/`，安装 incoming，重建全部新 Store，写入目标分支注册表，最后写 `committed`。任一步普通失败会恢复旧文件、旧注册表与旧内存视图；进程中断时下次打开会自动完成已提交清理或回滚未提交事务。恢复后 staging 序号、知识 / Episode BM25 索引、行为 pending 等全部由磁盘重新加载。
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
  并决定是否调用全局入口，库内没有认证。只是第一阶的“谁相信什么”，没有嵌套信念 / 可能世界语义。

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
- 文件名用 `hashed_stem`（ASCII 脱敏 + 8 位哈希）**总是带哈希**，以兼容 v0.2.0 磁盘布局。8 位哈希仍存在碰撞可能；写入前会核对目标路径是否被另一个 `doc_id` 占用 / 受保护，碰撞返回 `Corrupt` 而不会静默覆盖。`BehaviorStore` 同样拒绝 ID/文件名绑定异常与碰撞；后续若升级哈希长度需提供旧文件兼容迁移。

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
- **记录**：`record_episode` 原子写 `episodes/<stem>_<hash>.json`，成功后才进入索引；默认 ID
  `ep_<16hex>`，也可传 `episode_id`。事件只追加，重复显式 ID 返回 `InvalidInput`；
  若目标文件存在但加载失败，返回 `Corrupt` 拒绝覆盖，保留取证机会。
- **检索**：`search_episodes(query, &EpisodeSearchOptions::default())` 支持 `top_k`、`scope`、
  必须全部出席的 `participant` 或 `participants([..])`、`location`、`kind`、
  `game_time_range(from, to)`（闭区间）和 `min_importance`。作用域、参与者、地点、类型按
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
  - 每越过 `stale_after` 个游戏时间刻度衰减 1 级：`steps = floor((game_time - anchor) / stale_after)`，`effective = max(1, importance - steps)`。知识锚点是 `last_reinforced_at.or(valid_from)`，两者都没有则不会自动衰减；Episode 锚点是 `last_reinforced_at.unwrap_or(game_time)`；未来才到锚点不衰减。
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
- **持久化与一致性**：所有概念 / 关系在 `relations/graph.json`（含 format/version），整个图一次原子替换；写入失败不改内存。它在 `clear_all` 与全量 Memory checkpoint 中（checkpoint 的 `data/` 会带 `relations/graph.json`）；`doctor()` 的 `relations` 层校验格式、概念 ID / 名称及每条关系的端点 / 权重 / 类型。损坏图文件在打开时返回 `Corrupt`，不会当作空图覆盖。`stats / full_cleanup` 报告概念 / 关系数。
- **CLI 与示例**：`agfm graph concept add <id> <name> [--alias ...] [--description ...]`、`concept remove <id>`、`concepts`、`relations`、`relate <from> <to> <kind> [--weight W] [--note ...]`、`unrelate <relation_id>`、`associate <query> [--max-hops N] [--top-k N] [--hop-decay X] [--min-score X] [--relation-kind K]... [--seed ID]... [--as-of T] [--include-archived] [--scope S]... [--facts] [--holder H]...`。`remember / knowledge update` 新增可重复 `--concept`，update 有 `--clear-concepts`。新增 `examples/game_graph.rs`。
- **边界**：这是显式写入的轻量图，不做 LLM / 规则自动抽概念或自动建边，不做向量图上检索、关系类型推理（例如不自动从 `holds` 推出“有权使用”）、负权重 / 抑制边或跨工作区同步。联想返回知识而不直接返回 Episode；多跳是图路径发现，不是生成式推理。

### 13. 显式批量 Episode → 知识巩固（游戏线新增）

- **不是模型摘要**：`hub.consolidate_episodes(&policy)` 只筛已有 Episode，并把**原摘要**作为知识正文，不做 LLM 生成、不补事实、不自动删除 Episode。每条请求沿用 `remember_from_episode` 的治理：默认 `verified=false / provenance=model`、原 `importance` 与 `pinned`、复制 tags，知识 `source = "episode:<episode_id>"`，并写入 `{kind:"episode", reference:episode_id, at:recorded_at}` 证据。默认不把重要剧情直接当已确认事实。
- **策略**：`ConsolidationPolicy::new(category)` 必须给知识分类；默认 `min_importance=4`、所有 Episode kind、所有游戏时间、`max_items=20`、`include_archived=false`。可 `.min_importance(1..=5)`、`.episode_kind(...)` / `.episode_kinds(...)`、`.game_time_range(from, to)`（闭区间）、`.scope("...")`（固定知识作用域；不设则沿用每条 Episode 自己的 scope）、`.max_items(N>0)`、`.include_archived(true)`。无效策略（空 category / kind / scope、越界重要度、反向区间、max_items=0）返回 `InvalidInput` 且不写任何条目。
- **筛选与批量进度**：扫描 `episodes.list(None)`（游戏时间 / 记录时间 / ID 升序）。先跳过非 Active（除非 include_archived），再按重要度 / kind / 时间过滤；满足策略但已有**任意知识**以 `kind="episode"` 证据引用该 ID 的计入 `already_linked` 并跳过、不占尝试额度；其余候选最多实际尝试 `max_items` 条，超出计 `deferred_by_limit`。已关联不耗额度，所以一批冲突或多次运行不会饿死后续条目。
- **结果与证据幂等**：`ConsolidationOutcome` 为 `created / linked_existing / updated / needs_confirmation`。同文 Episode 第二次得到 `unchanged` 时，既有 `remember_from_episode` 会把新 Episode 证据补到同一知识（`linked_existing`），不重复创建；成功关联后持久证据本身就是“已巩固”标记，重启 / 重试无需额外账本即可跳过（`already_linked`）。`max_items` 只限制本次尝试；重复调用直到 `deferred_by_limit=0`。I/O 失败可能已成功一部分，下次重试继续剩余项。
- **冲突闸门绝不绕过**：相似 / 数值变化冲突只返回 `needs_confirmation`，报告带冲突 `similarity / conflict_reason` 和既有知识 `doc_id`（若可得），**不会**传 `confirm=true`、不会覆盖正文、不会添加 Episode 证据、也不会创建新知识。宿主看过报告后，显式 `remember_from_episode(..., request.confirm(true))` 或手工合并；确认改写会保留已有证据并与本次证据去重合并，因此旧 Episode 仍为 `already_linked`，新 Episode 也关联成功。重复运行未处理的冲突会再次报告，直到宿主决定。
- **报告**：`ConsolidationReport { scanned_episodes, skipped_archived, skipped_by_policy, already_linked, deferred_by_limit, created, linked_existing, updated, needs_confirmation, items }`；`items` 仅列本次实际尝试，含 `episode_id / outcome / doc_id / similarity / conflict_reason`（可选字段省略）。`updated` 留给既有 remember 语义，正常自动巩固为 0。
- **CLI 与示例**：`agfm consolidate <category> [--min-importance N] [--episode-kind KIND]... [--scope S] [--from-game-time T] [--to-game-time T] [--max-items N] [--include-archived]`；`--json` 输出报告，若 `needs_confirmation > 0` 返回退出码 `3`（与 remember 的待确认一致），否则 0。新增 `examples/game_consolidate.rs`。
- **边界**：显式调用批量巩固，不跑后台线程 / 自动定时；不生成摘要、不自动抽概念或图边、不自动确认冲突、不删除 Episode，也不是跨多条 knowledge 的单一事务。成功关联只以已有证据为准；修改策略 classification / scope 不会让已经关联的 Episode 重新生成第二条知识。

---

## 配置

```rust
let config = Config::new("my_workspace")
    .with_context_max_tokens(8_000)
    .with_context_eviction_ratio(0.5)
    .with_staging_roll_hours(1)
    .with_rag_top_k(5)
    .with_review_high_risk_only(true)
    .with_snapshot_on_context_clear(true)
    .with_retention_days(7)
.with_conflict_threshold(0.55)
.with_hybrid_vector_weight(0.1);
let hub = MemoryHub::with_config(config)?;
```

| 字段 | 默认值 | 说明 |
|---|---|---|
| `workspace` | `ai_game_for_memory_data` | 数据目录 |
| `context_max_tokens` | `60000` | 上下文窗口估算 token 上限，必须 > 0；对齐参考的绝对输入预算 |
| `context_eviction_ratio` | `0.5` | 超限时一次淘汰多少条的比例，`(0, 1]`；先低重要度，再同重要度最旧 |
| `staging_roll_hours` | `1` | 流水滚动小时数，`1..=24` |
| `rag_top_k` | `5` | 检索默认返回条数，必须 > 0 |
| `review_high_risk_only` | `true` | `true`：只审查高风险；`false`：中风险也审查 |
| `snapshot_on_context_clear` | `true` | 清空上下文前自动快照 |
| `retention_days` | `7` | 流水文件保留天数；`full_cleanup` 按文件修改时间清理过期文件（跳过当前活动文件） |
| `conflict_threshold` | `0.55` | 同视角 / 有效期交集相似文本冲突下限（Jaccard），`0` 关闭相似度拦截（完全同文仍去重） |
| `hybrid_vector_weight` | `0.1` | hybrid RRF 中向量通道权重，`[0, 1]`；默认只作 tie-breaker |

`MemoryHub::with_config` 会先 `validate()`；非法配置返回 `MemoryError::Config`，不会创建半个 hub 或残留锁。

---

## 数据目录与持久化边界

```text
my_workspace/
├── meta.json                    # {"format":"ai-game-for-memory","schema_version":2,...}
├── .agfm.lock                   # 独占锁文件（内容无意义，不要删）
├── context_state.json           # 结构化上下文状态
├── staging/
│   └── staging_20261217T1900.jsonl
├── archival/
│   ├── action_logs.jsonl        # 每行 START_MARKER 或 ARCHIVE_ENTRY
│   └── ...
├── snapshots/
│   └── before_boss_fight_20261217_193000.json
├── knowledge/
│   └── k_921036f3a1b2_3f6a1c2d.json
├── episodes/
│   └── evt_tavern_promise_<hash>.json
├── relations/
│   └── graph.json                 # 概念节点 + 有类型/权重关系（含 format/version）
├── checkpoints/
│   ├── registry.json             # 活动分支 / 各分支头 / 下一个序号
│   └── ckpt_00000001_<16hex>/
│       ├── manifest.json         # 元数据 + 每个业务文件的 SHA-256
│       └── data/...              # 完整业务层副本（staging / knowledge / ...）
└── workflow/
    ├── behaviors/<stem>_<hash>.json
    ├── reviews/decision_<16hex>.json
    └── transitions.log
```

**保证**

- 所有整文件 JSON 状态（meta / context / 知识 / 事件 / 概念图 / 快照 / 行为 / 决策审查 / 检查点 manifest 与分支注册表）通过临时文件 + `sync_all` + rename 原子替换；检查点数据文件也逐个原子写入临时目录后再整体 rename 为正式检查点；
- 内存状态在写盘失败时回滚：`ContextWindow` 的 `add / clear / restore_*` 失败不留下幽灵条目；`remove_knowledge` 删除失败时保持内存与磁盘一致；`clear_context` 清空失败时会回滚本次自动快照；行为状态变化先把 pending 迁移意图写入行为 JSON，再追加带同一 `transition_id` 的 `transitions.log` 行，最后清除 pending；普通失败会撤销刚发布的状态，进程中断则由下次打开补齐或清理日志；
- 同一个 workspace 只能被一个 `MemoryHub` 实例打开（同进程 / 跨进程）：打开时对 `.agfm.lock` 取操作系统级独占锁，拿不到返回 `MemoryError::Locked`；进程崩溃由操作系统自动释放锁；
- 流水与归档的 JSONL 追加是“写入 + flush”；单行坏数据被读取时跳过，`doctor()` 可查；重新打开会修复被截断的行尾；
- `full_cleanup()` 先归档；本次归档有 `failed` 条目（包括无法解析的坏行）时跳过过期文件清理；当前正在写的文件永不清理；
- `restore_memory_checkpoint()` 先校验目标副本，再在 `.agfm-restore-tx/` 中保留当前业务文件与分支注册表备份，安装目标副本并重建全部内存 Store 后才提交。普通失败恢复旧文件 / 旧注册表 / 旧内存；进程中断时下次打开会回滚未提交事务，已提交则只清理备份并保留新状态。
- `clear_all()` 是跨全部 Store 的 rename 事务：先把 staging、archival、snapshots、knowledge、episodes、relations、checkpoints、workflow 数据与 `context_state.json` 原子移入 workspace 下的 `.agfm-clear-tx/` 备份并写 `preparing` 清单，全部移走后才写 `committed`；移动或提交前失败会全部移回原处，内存状态不变。成功提交后重置各 Store（包括检查点回到空 `main` 分支）、创建空目录并清理备份；进程中途退出时，下次打开会自动回滚未提交事务或完成已提交事务的清理。`meta.json`、锁与空目录结构保留，hub 可继续使用。

**格式版本**：当前 `SCHEMA_VERSION = 2`（v0.2.0 新增 `episodes/`、`relations/`、知识视角 / 生命周期字段与 `checkpoints/`）。新 workspace 写版本 2；已有版本 1 workspace 仍可打开，所有 Store 成功加载后自动把标记升级为 2。升级后仍不认识这些层的旧二进制会以 `UnsupportedFormat` 拒绝打开，避免旧 `clear_all` 漏删事件 / 关系图 / 检查点层。更高版本仍一律拒绝。

**不保证**

- 不是数据库事务：一次整理跨多个分类文件，不是全局原子提交（靠 `dedup_id` 幂等重放收敛）；每次 JSONL 追加不调用 `fsync`，掉电可能丢最后若干条已 flush 的记录；
- 没有多写者并发协调；不要绕过 `MemoryHub` 直接改文件再同时读写。单写者、串行调用是设计前提：上层 Store 的构造器仅 crate 内部可见，外部统一通过 `MemoryHub` 使用，且其写 API 要求 `&mut self`（`&self` 方法只读）；
- 没有数据加密 / 脱敏 / 访问控制；数据目录里可能是完整玩家对话；
- `doctor` 检查元数据、类型、可解析性和检查点副本 SHA-256，不做其它跨层逻辑一致性校验，例如不会验证归档 dedup 是否覆盖 staging 全部记录；全量恢复的跨路径原子性由单独恢复事务负责。

**数据体检**

```bash
agfm -w save_001_memory doctor
```

`diagnose_workspace(path)` 与 `MemoryHub::doctor()` 只读扫描 meta、context、staging、archival、snapshots、
knowledge、episodes、relations、workflow 下的 JSON / JSONL 与 transitions 日志，并校验 `checkpoints/` 的注册表、
manifest 与副本摘要，返回
`DoctorReport { healthy, busy, checked_files, issues }`；每条 issue 带 `layer / path / line / message`。
诊断不构造 `MemoryHub`、不创建目录或文件，也不会写文件内容，因此在 `meta.json` 或 `context_state.json` 已损坏时
仍能给出报告；目录枚举失败也会成为 issue。发现损坏时 CLI 退出码为 2。
独立 `diagnose_workspace` 会对已存在的 `.agfm.lock` 尝试取得共享锁并在扫描期间持有：若已有活跃写者，
它返回 `healthy=false, busy=true, checked_files=0` 与一条 `layer="workspace"` 的“请稍后重试”提示，而不是把
正在写入的尾行误报为损坏；写者关闭后再运行即可扫描。已经持有独占锁的 `MemoryHub::doctor()` 直接扫描自己的
workspace，不受此限制。`busy=true` 只表示没有扫描，不代表数据损坏。

---

## 与 Python 原型的数据兼容性

这是一次重构而不是原地升级，磁盘格式有变化：

- **可读**：旧的 `context_state.json`（`context_window` 纯文本）会被转换读取；快照里的旧纯文本 `context` 可恢复；`staging/*.jsonl`、`archival/*.jsonl`、`workflow/behaviors/*.json` 的字段形状基本一致，通常可直接读取；
- **不自动迁移**：原型的知识在 `rag_index/documents/`，Rust 版读 `knowledge/`；旧决策记录的字段结构不同（没有新的 `audit` / `irreversible` 语义）；原型 `workflow/reviews` 可能被 `doctor()` 标为不可解析；
- 如果需要迁移旧知识：读取旧 JSON 的 `doc_id / text / category`，用 `RememberRequest::new(text, category).doc_id(id).verified(true).provenance(Provenance::Authored)`（或先按模型自述写入再确认）重新 `remember` 即可；旧向量是 128 维 CRC32 哈希向量但分词实现不同，不建议直接复用。

---

## 测试与质量门禁

主要面向 **Windows**（`x86_64-pc-windows-msvc`）。CI 在 `windows-latest` 与 `ubuntu-latest` 上以 Rust 1.85.1 运行以下 locked 门禁；也在 WSL Debian 本地验证通过。版本 tag 额外运行 crates.io `publish --dry-run`；macOS 未验证：

```bash
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
cargo run --locked --example demo
cargo run --locked --example game_episode
cargo run --locked --example game_beliefs
cargo run --locked --example game_checkpoint
cargo run --locked --example game_timeline
cargo run --locked --example game_lifecycle
cargo run --locked --example game_graph
cargo run --locked --example game_consolidate
cargo run --locked --example game_memory
cargo package --locked
```

测试共 **186** 项：43 个单元测试 + 142 个集成测试（流水 / 归档 / 快照 / 上下文 / 知识检索与视角 / 知识有效期 / 生命周期 / 知识图谱 / Episode / 批量巩固 / 全量检查点 / 审计回归 / 游戏接入层 / 决策 / 行为 / 总控与体检 / CLI 端到端 / 故障注入回归）+ 1 个文档测试。覆盖包括：

- 流水按小时滚动、重启恢复序号与 `dedup_id`、半行修复、坏行跳过与 `doctor` 报告；
- 归档路由 / 幂等重放 / 强制分类 / 坏行容忍 / 过期文件清理；
- 快照命名冲突、名称与前缀查找、路径穿越防护、空上下文恢复、上下界淘汰与截断；
- 快照最新选择使用内嵌时间戳的绝对秒、同秒数值序号与毫秒（保留时区偏移），不依赖 mtime；旧、新损坏候选不会错误阻断或静默回退；
- 知识新建 / 重复 / 相似冲突 / 显式 ID 覆盖 / 历史记录 / 确认升级 / 元数据更新（设置、清空、无变化、非法输入、索引重建与持久化）/ 删除 / 可信度降权 / 外部向量 / 摘要；世界事实与各 NPC 信念分域、旧卡片缺省、视角联合过滤、移动视角 / 覆盖时的目标域同文唯一性；
- 知识游戏内有效期：闭区间边界、`as_of` 检索 / 视角列表、旧文档无界缺省、同正文不同时间槽并存、有效期不相交的相似事实不冲突、元数据移动时间槽的冲突回滚；损坏知识文件写保护、`doctor` 报告与显式清空后重建；
- 生命周期：低重要度上下文先于高重要度被淘汰（同重要度仍最旧优先）、`StageOptions::context_importance` 原子校验；知识与 Episode 的衰减级数 / 有效重要度、pinned 跳过、过期归档、软归档后默认检索隐藏而 include_archived 可见、强化升级 / 刷新锚点 / 重新激活、时间回退拒绝、重启持久化与手动 archive / activate；
- 知识图谱：概念 upsert / 别名去重 / 关系稳定 ID 更新 / 未知端点与非法权重校验 / 持久化 / 删除概念级联删边、知识概念引用与元数据替换；别名种子、双向多跳路径分数 / 跳数 / 路径解释、max_hops / relation-kind / min_score / top_k、显式种子反向遍历、as_of / view / include_archived 过滤；损坏图 doctor 报告；CLI concept / relate / associate；
- Episode 记录 / 作用域与游戏时间过滤 / BM25 / 重启恢复 / 损坏文件不覆盖 / 删除与清空事务 / 事件证据巩固，以及 CLI 的 `--scope / --holder / --facts`；
- 批量 Episode 巩固：重要度 / kind / 时间范围策略、非法策略不写入、原文与作用域 / 重要度 / tags / 来源 / 证据映射、同文复用既有知识并累积证据、已关联跳过 / max_items 分批进度 / 重启幂等、相似冲突只报告 needs_confirmation 不覆写、宿主 confirm 后才更新、Archived opt-in、CLI consolidate 的退出码 3 与 JSON 报告；
- 全量 Memory checkpoint：所有业务层保存与恢复、索引重建、自动保护检查点、main / what-if 独立分支与切换、父链删除保护、损坏副本在改线上数据前被拒绝、`clear_all` 清空注册表；单元测试模拟未提交恢复中断回滚（含分支注册表）与已提交清理后重开，CLI `checkpoint create/list/restore/branches`；
- 0.2.1 审计回归：恢复后立即读取概念图 / 关系 / 联想并再写图后重启核对；多 Episode 证据在相似冲突确认后仍合并并收敛；知识 / 行为固定哈希碰撞拒绝覆盖；近似事实移动有效期重叠被拒绝；超大恢复上下文截断、低优先级新条目 `false` 返回且无副作用；空查询 / BM25 的非法选项与错误向量维度；覆盖自身旧向量维度；重复 Episode / 错文件名知识 doctor 报告、只读锁诊断、中断事务报告、概念 ID 模糊种子；
- 0.3.0 游戏接入层：角色私有 scope / 额外共享 scope 的授予与收回、actor ID 规范唯一、保留私有 scope 禁止授予、holder 与 scope 一致、未确认陈述 / 客观事实 / 角色信念标签、actor 字段不参与确认、可信宿主确认持久化、关系只读自己发出的态度与同回合 remove→adjust 中性基数、场景 / 亲历全局加权、Planning 承诺优先、prompt 预算省略、显式回合缓冲重启继续、discard 无副作用、同回合 confirm 顺序投影 / 标识碰撞 / 向量维度预检、提交中途崩溃幂等重试、存档同时恢复 Hub + 角色 / 场景 / 关系 / 承诺、自动保护槽可整体读回、同步读档失败清意图、部分读档恢复续完、到期承诺 / 重谈 / 显式巩固、未来 Episode 拒绝；
- 0.3.1 参数基线：默认上下文上限 / 冲突下限 / hybrid 向量权重锁定并与参考实战基线对照；BM25 `1.2/0.2` 使用在知识检索与 Episode 检索；未生搬依赖缺失算法的 recency / TTL / 字符预算参数，详细表见 [`docs/PARAMETERS.md`](docs/PARAMETERS.md)；
- 决策 6 种闸门与“理由长度不影响结论”、行为三态与审计日志；
- 独占锁与释放、格式版本、总体统计、`clear_all` 事务及未提交回滚 / 已提交清理恢复、活跃写者时独立 doctor 的 `busy` 报告、损坏体检、重启恢复；
- `agfm` 的 stage→archive→remember→recall→knowledge update→snapshot→context→stats→doctor→clear-all 等端到端流程与错误退出码。
- 失败注入回归：只读/拒绝写入目录场景下的上下文回滚、清空失败自动快照回滚、`stage` 流水补偿、知识删除与行为日志一致性、pending 迁移在两种中断窗口后的恢复、非活动旧文件的坏行阻断过期清理、截断 UTF-8 尾部恢复、独立 doctor、外部向量维度校验、全角/组合字符摘要与快照排序。

CI 见 [`.github/workflows/tests.yml`](.github/workflows/tests.yml)。

---

## 已知限制与后续方向

**有意不做 / 已接受的边界**

1. 检索是词面 BM25 + 词袋哈希向量；同义改写、跨语言语义召回做不到（可传外部 embedding 自己补语义通道）；
2. 冲突检测是 token 集合 Jaccard，可能漏报、误报；阈值可配，0 关闭；被拦截的条目不会自动排队，需要调用方采纳 `needs_confirmation` 的返回；
3. 可信度字段是宿主声明，库无法验证“用户真的确认过”；把它暴露给模型时，规则是：模型调用默认 `model` / 未确认，只有独立的人类确认入口才调用 `confirm_knowledge`；`GameMemory::host_confirm_knowledge` 同理，只是可信宿主 / GM 入口，不能作为 NPC 行为或模型工具调用；
4. 决策审查是流程而不是安全边界；风险标签与可逆性声明由调用方负责；
5. 没有多写者 / 分布式 / 加密 / 事务 WAL / 大规模（百万级文档）性能验证；
6. token 是启发式估算，不是任何模型的真实 tokenizer。
7. `scope / holder` 与 `KnowledgeView` 是宿主声明的标签 / 候选过滤器，不是身份、权限或安全边界；也没有嵌套信念或不确定度，也不会自动修正信念。Episode 的 `scope` 同理。
8. 全量内存检查点是完整副本，没有增量 / 去重 / 压缩；分支只有独立检查点链，没有合并、rebase、选择性回滚或跨 workspace 迁移；检查点数据与业务数据一样明文保存。
9. 知识有效期是宿主显式提供的游戏内整数闭区间，只影响查询候选；不自动让旧文档过期、不做时间调度或时间旅行式写入，默认检索仍能看到历史 / 未来文档。`as_of` 作用于知识 `search` / `knowledge list` / `associate`，不改变 Episode、上下文或 checkpoint 路径。
10. 生命周期由宿主显式策略 / 游戏时间触发，不跑后台定时任务、不自动删除、不自动摘要；重要度不参与现有 BM25 打分（命中带字段，宿主可再排序）。一次清理逐文档原子写盘，不是跨 Store 的单一事务，I/O 失败时可能已归档一部分（重试幂等）。
11. 概念图只包含宿主显式写入的概念与关系，不自动抽概念 / 建边，不做关系类型推理、向量图检索、负权重 / 抑制边或跨工作区同步；`associate` 返回概念路径与知识，不直接返回 Episode，也不是生成式推理。概念图全局可见，知识视角只过滤最终知识。
12. 批量巩固是显式调用、原文复制，不做 LLM 摘要 / 新事实推断 / 自动确认，也不后台定时运行；它不自动抽概念或建边，不删除 Episode，I/O 失败时可能已巩固一部分（重试幂等）。`max_items` 是新尝试额度，未处理的冲突重复出现并可能占额度；成功关联仅以知识证据为准，改策略不会为已关联 Episode 另建知识。

**后续可做（按价值排序）**

- [x] 游戏事件 Episode：作用域分区标签、游戏时间、参与者 / 地点 / 重要度与本地回查（当前仅 Rust API）；
- [x] 知识卡片的 `scope / holder` 与 `KnowledgeView`：区分世界事实与各角色相信的命题，联合读取多个允许的作用域；
- [ ] 真正的身份认证 / ACL、所有权与嵌套信念 / 不确定度模型（当前 `scope / holder` 是宿主声明的标签，不是权限系统）；
- [x] 全量 Memory checkpoint / branch：保存 / 恢复全部业务记忆层，自动保护旧状态，可从旧检查点开独立时间线；
- [x] 知识游戏内有效期与 `as_of` 历史检索 / 视角列表：闭区间、旧数据无界兼容、不同时间槽并存与冲突隔离；
- [x] 重要度驱动的上下文保留优先级、知识 / Episode 强化、显式衰减与过期软归档；
- [x] 显式批量 Episode→知识巩固：原文、重要度 / 类型 / 时间策略、证据幂等、冲突不自动确认、分批与 CLI；
- [ ] 后台定时调度 / LLM 摘要与全自动巩固、自动抽取重要度以及动态检索加权；
- [x] 知识关系图：显式概念节点、有类型 / 权重关系、知识概念引用、有界多跳可解释联想与视角 / 有效期 / 生命周期过滤；
- [ ] 自动实体 / 关系抽取、关系类型推理、图嵌入或更大规模图索引；
- [ ] 更结构化的决策理由（不是长度，而是引用证据 / 关联快照），以及可恢复操作自动校验前置快照存在；
- [ ] 长文档分块与 chunk 级评分、可选真实 embedding / reranker trait；
- [ ] 可选 HTTP / MCP 适配层（独立 opt-in crate，不进入核心依赖）；
- [ ] 与原型 `rag_index/documents` 的一键导入命令；
- [ ] 基准数据（延迟、召回、体积）与规模压测。

设计取舍的详细解释见 [`docs/DESIGN.md`](docs/DESIGN.md)；版本变化见 [`CHANGELOG.md`](CHANGELOG.md)；
本版摘要与升级注意见 [`docs/release-notes-v0.3.1.md`](docs/release-notes-v0.3.1.md)；v0.3.0 见 [`docs/release-notes-v0.3.0.md`](docs/release-notes-v0.3.0.md)，更早版本见 [`docs/release-notes-v0.1.2.md`](docs/release-notes-v0.1.2.md)。

---

## 致谢与许可

- 思路来自本仓库的 Python 原型，以及同作者的 DSH 记忆插件 [`dsh-ai-for-memory`](https://github.com/kuugakw/dsh-ai-for-memory)：来源治理、冲突闸门、结构化决策审查、RRF 检索、原子写入 / 锁 / 体检等经验均来自它在真实使用中的迭代；
- 依赖：`serde` / `serde_json`、`chrono`、`clap`、`thiserror`、`sha2`、`crc32fast`、`unicode-normalization`、`fs4`；
- MIT，见 [LICENSE](LICENSE)。
