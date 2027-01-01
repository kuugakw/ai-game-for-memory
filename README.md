# AI Game for Memory

[![tests](https://github.com/kuugakw/ai-game-for-memory/actions/workflows/tests.yml/badge.svg)](https://github.com/kuugakw/ai-game-for-memory/actions/workflows/tests.yml)
[![Rust](https://img.shields.io/badge/Rust-1.85.1%2B-orange.svg)](https://www.rust-lang.org)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Release](https://img.shields.io/badge/release-0.8.1-blue.svg)](https://github.com/kuugakw/ai-game-for-memory/releases/tag/v0.8.1)
[![crates.io](https://img.shields.io/crates/v/ai-game-for-memory.svg)](https://crates.io/crates/ai-game-for-memory)

> 给**本地 / 离线 AI 应用与游戏**用的分层记忆引擎：纯 Rust、JSON / JSONL 文件、无数据库、无网络依赖。
>
> 上下文有上界，记忆按需检索；事实与角色信念分开记录；改写有确认，状态可恢复。

**仓库**：<https://github.com/kuugakw/ai-game-for-memory> · **crate**：`ai-game-for-memory` · **库导入名**：`ai_game_for_memory` · **命令行**：`agfm`

当前版本 **0.8.1**：[GitHub Release](https://github.com/kuugakw/ai-game-for-memory/releases/tag/v0.8.1) · [crates.io](https://crates.io/crates/ai-game-for-memory/0.8.1) · [更新记录](CHANGELOG.md)

## 它是什么

`ai-game-for-memory` 是一个可以嵌进单机游戏、游戏服务器、离线 Agent、桌面本地 AI 的分层记忆引擎：不依赖外部数据库或模型服务，JSON 文档是事实来源，内存索引可从磁盘重建。

```text
游戏 / 本地 AI 宿主
   │  写入动作、对话、事实、决策、状态
   ▼
MemoryHub — Rust 库 / agfm CLI
   ├── 过程        staging、archival：发生了什么，按类整理
   ├── 记忆        knowledge、episodes、概念关系图：事实、角色信念、经历与显式关联
   ├── 恢复        snapshots、checkpoints：宿主状态、全量记忆与时间线分支
   └── 判断与窗口  context、decisions、behaviors：有界上下文、风险审查与做事方法
```

做游戏循环时，可在 `MemoryHub` 之上使用 **`GameMemory`**：它把角色可见性、观察 / 听说 / 相信、触发式召回、章节 / 任务摘要、公开 / 私下关系历史、阵营声望、地点图、自动角色遗忘、承诺计划与提醒、显式回合和游戏存档绑成一个接入层。

## 最小示例

```toml
[dependencies]
ai-game-for-memory = "0.8.1"
# 仅使用通用 MemoryHub、不启用 GameMemory 时：
# ai-game-for-memory = { version = "0.8.1", default-features = false }
```

默认 feature `game` 提供完整 SDK（含 `GameMemory`、回合与游戏存档）；`default-features = false` 会从编译、公开 API 和文档中移除游戏层，只保留通用记忆核心与 `agfm` 核心 CLI。该开关是同一发布包内的可选编译边界，不代表两个独立版本化的 crate。

```rust
use ai_game_for_memory::{MemoryHub, RememberRequest, SearchOptions};

fn main() -> Result<(), ai_game_for_memory::MemoryError> {
    // 每个存档 / NPC 一个 workspace；同一目录只允许一个实例打开
    let mut hub = MemoryHub::open("memory_data")?;
    hub.remember(RememberRequest::new("酒馆老板叫老约翰", "world_facts"))?;

    let hits = hub.search("酒馆老板", &SearchOptions::default())?;
    println!("{}", hits[0].text);
    Ok(())
}
```

想直接看游戏用法：

```bash
cargo run --example game_memory   # 角色可见性 → 模型上下文 → 存档 → 坏结局 → 读档
cargo run --example game_cognition # 观察来源 → 触发召回 → 章节摘要 → 关系史 → 计划提醒 → 幂等事件
```

也可以安装命令行：`cargo install ai-game-for-memory --version 0.8.1 --locked`，用 `agfm --help` 查看全部命令。

## 能力概览

- **分层记忆**：临时流水、分类归档、结构化知识、游戏事件 Episode、概念关系图、上下文窗口和宿主快照各司其职；全量检查点可恢复全部业务记忆并开时间线分支。
- **本地检索**：BM25 + 128 维词袋哈希向量，RRF 排名融合；支持分类、标签、`scope / holder` 视角与知识游戏内有效期。
- **来源治理**：知识带来源、证据、确认状态与修改历史；默认模型自述未确认，相似改写先返回 `needs_confirmation`。
- **游戏语义**：`GameMemory` 提供角色 / 作用域可见性、按角色的观察来源 / 置信度 / 撤回、触发式召回与使用强度、可追溯可失效的叙事摘要、公开 / 私下双态度及通道历史、阵营与声望、无向地点图最短路、按角色阈值预览 / 应用自动遗忘、承诺计划步骤与到期 / 步骤提醒、幂等事件入口与因果序号、显式回合提交、游戏存档整体回滚。
- **判断与生命周期**：结构化的正反合决策审查、行为三态、重要度 / 强化 / 衰减与显式软归档、Episode 显式批量巩固。

接口与行为细节都在专题文档里，主页不展开。

## 文档导航

| 想了解 | 文档 |
|---|---|
| 第一次接入、完整 Rust 示例、CLI | [使用指南](docs/USAGE.md) |
| 游戏角色观察 / 触发召回 / 摘要 / 关系史 / 计划提醒 / 回合 / 存档 | [游戏接入层 `GameMemory`](docs/GAME_MEMORY.md) |
| 每层功能与检索 / 写入行为 | [功能详解](docs/FEATURES.md) |
| 配置字段、默认值、目录布局 | [配置与数据布局](docs/CONFIGURATION.md) |
| 默认参数为什么这样定、与实战项目对照 | [参数默认值对照](docs/PARAMETERS.md) |
| 设计取舍、不变量与恢复细节 | [设计说明](docs/DESIGN.md) |
| 已知边界与后续方向 | [已知限制与后续方向](docs/LIMITATIONS.md) |
| 测试范围与本地质量门禁 | [测试与质量门禁](docs/TESTING.md) |
| 项目来源与其它项目的关系 | [来源、原型与 DSH 插件](docs/ORIGIN.md) |
| 全部文档 | [文档索引](docs/README.md) |

## 质量与边界

当前在 Windows 与 Linux 上通过 **305 项默认 feature 测试**、核心-only 构建门禁、可选 `core-shadow` 真实内核集成测试、10 个示例、rustdoc、打包与发布 dry-run；说明见 [测试与质量门禁](docs/TESTING.md)。这是本地单写者记忆层，不是分布式数据库或身份认证系统；词面检索、启发式 token 估算、宿主驱动等边界见 [已知限制](docs/LIMITATIONS.md)。

## 来源与许可

同作者的 Python 原型与 DSH 记忆插件 [`dsh-ai-for-memory`](https://github.com/kuugakw/dsh-ai-for-memory) 提供了方向和实战经验；本项目是独立维护的 Rust crate，具体传承与差异只在 [来源说明](docs/ORIGIN.md) 中保留。

MIT，见 [LICENSE](LICENSE)。
