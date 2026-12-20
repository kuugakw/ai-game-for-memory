# 使用指南

> [主页](../README.md) · [文档索引](README.md) · [游戏接入层](GAME_MEMORY.md) · [功能详解](FEATURES.md) · [配置与数据布局](CONFIGURATION.md)

本页保留完整库示例、常用 API 与 `agfm` 命令；主页只保留最小快速开始。

## 快速开始

### 作为库使用

```toml
# Cargo.toml
[dependencies]
ai-game-for-memory = "0.3.2"

# 或直接依赖 GitHub tag / 本地仓库：
# ai-game-for-memory = { git = "https://github.com/kuugakw/ai-game-for-memory", tag = "v0.3.2" }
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
# 从 crates.io 安装 v0.3.2（仓库根目录也可用 cargo install --path .）
cargo install ai-game-for-memory --version 0.3.2 --locked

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
