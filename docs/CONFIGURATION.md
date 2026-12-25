# 配置与数据布局

> [主页](../README.md) · [文档索引](README.md) · [参数默认值对照](PARAMETERS.md) · [使用指南](USAGE.md)

本页列出 `Config` 默认值、数据目录与持久化边界。

## Config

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
├── meta.json                    # {"format":"ai-game-for-memory","schema_version":3,...}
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
├── game/state.json              # 仅 GameMemory：当前未发布 GAME_VERSION=5、认知/承诺/关系/存档槽/恢复与待宿主应用意图
```

**保证**

- 所有整文件 JSON 状态（meta / context / 知识 / 事件 / 概念图 / 快照 / 行为 / 决策审查 / 检查点 manifest 与分支注册表）通过同目录短临时名 `.agfm-tmp-{pid}-{counter}` + `sync_all` + rename 原子替换；检查点数据文件也逐个原子写入临时目录后再整体 rename 为正式检查点。`hashed_stem` 结果最多 250 字节（加 `.json` 后不超过常见 255 字节单组件），超长显式 ID / 快照名的安全前缀截断并保留原始哈希；`safe_stem` 也会哈希 Windows 保留设备名；只约束单个文件名，不保证旧 Windows `MAX_PATH` 整路径；
- 内存状态在写盘失败时回滚：`ContextWindow` 的 `add / clear / restore_*` 失败不留下幽灵条目；`remove_knowledge` 删除失败时保持内存与磁盘一致；`clear_context` 清空失败时会回滚本次自动快照；行为状态变化先把 pending 迁移意图写入行为 JSON，再追加带同一 `transition_id` 的 `transitions.log` 行，最后清除 pending；普通失败会撤销刚发布的状态，进程中断则由下次打开补齐或清理日志；
- 同一个 workspace 只能被一个 `MemoryHub` 实例打开（同进程 / 跨进程）：打开时对 `.agfm.lock` 取操作系统级独占锁，拿不到返回 `MemoryError::Locked`；进程崩溃由操作系统自动释放锁；
- 流水与归档的 JSONL 追加是“写入 + flush”；单行坏数据被读取时跳过，`doctor()` 可查；重新打开会修复被截断的行尾。v0.3.2 起 `StagingLog::close -> Result<()>`，显式 `MemoryHub::close`、建 / 恢复检查点、滚动换文件与清空都会传播 `flush` 失败并丢弃失败句柄；
- `full_cleanup()` 先归档；本次归档有 `failed` 条目（包括无法解析的坏行）时跳过过期文件清理；当前正在写的文件永不清理；
- `restore_memory_checkpoint()` 先校验目标副本，再在 `.agfm-restore-tx/` 中保留当前业务文件与分支注册表备份，安装目标副本并重建全部内存 Store 后才提交。普通失败恢复旧文件 / 旧注册表 / 旧内存；若回滚也失败，`MemoryHub::poisoned_reason()` 报告原因并拒绝后续所有变更（包括 `close` 与 `clear_all`），必须 drop 后重新 `open` 让恢复完成。进程中断时下次打开会回滚未提交事务，已提交则只清理备份并保留新状态。registry 备份也原子写 + fsync，回滚前验证格式 / 版本。
- `clear_all()` 是跨全部 Store 的 rename 事务：先把 staging、archival、snapshots、knowledge、episodes、relations、checkpoints、workflow 数据与 `context_state.json` 原子移入 workspace 下的 `.agfm-clear-tx/` 备份并写 `preparing` 清单，全部移走后才写 `committed`；移动或提交前失败会全部移回原处，内存状态不变；若回滚也失败则 Hub 进入 poisoned 状态并拒绝后续操作。成功提交后重置各 Store（包括检查点回到空 `main` 分支）、创建空目录并清理备份；进程中途退出时，下次打开会自动回滚未提交事务或完成已提交事务的清理。`meta.json`、锁与空目录结构保留，hub 可继续使用。

**格式版本**：当前未发布 `SCHEMA_VERSION = 3`。v0.2.0 写出 v2（新增 `episodes/`、`relations/`、知识视角 / 生命周期字段与 `checkpoints/`）；当前未发布 v3 为 Episode 的结构化角色和因果字段防降级：旧二进制不认识这些已持久字段，重写强化 / 生命周期 / pending 时会静默丢边，所以新 workspace 写版本 3，已有版本 1 / 2 仍可打开，所有 Store 成功加载后自动把标记升级为 3。v0.8.1 等不支持 v3 的旧二进制以 `UnsupportedFormat` 拒绝打开。更高版本仍一律拒绝。

`game/state.json` 是 `GameMemory` 的独立接入层文件，不参与底层 Hub 的 checkpoint / clear_all / doctor。v0.5 的 `GAME_VERSION = 3` 增加摘要修订历史、Episode 更正、触发幂等回执、角色遗忘、使用反馈、承诺知情人 / 结算原因与证据；v0.7 升为 `GAME_VERSION = 4`，包含宿主存档引用等新字段；当前未发布版本升为 **5**，增加私有托管负载来源标记、恢复意图是否要求宿主应用及持久化待应用引用，避免 v4 旧二进制静默丢失它们。v1 / v2 / v3 / v4 文件缺这些字段时按空 / 默认值加载并自动写回 v5；旧二进制会拒绝 v5 而不是静默重写丢失新字段。它的当前快照随 `save_game` 的每个保存槽整体复制，Hub checkpoint ID 只恢复底层业务记忆；`game/state.json` 自身仍不内嵌宿主真实游戏状态。v0.8 起新写入限制为 `MAX_GAME_STATE_BYTES = 32 MiB` 且 pending 变更条目不超过 `MAX_PENDING_GAME_MUTATIONS = 1024`；旧版已超限文件打开后只获准保持 / 缩小（按原大小和条目数 grandfather），不会锁死 discard / commit，但不能继续增长。`trigger_recalls` / `observe_many` 每批最多 `MAX_GAME_BATCH_REQUESTS = 256`，只在整批成功后做一次状态写盘。这些是 GameMemory 层的预算，底层 Hub 直接调用和单字段长度仍没有同等配额。

可选的 `save_game_bundle` 把宿主状态原始字节写到同工作区的 `game/host_payloads/<sha256>.bin`：先 fsync 完整文件，再原子替换 `game/state.json` 指向它。同一内容的多个槽共享文件；没有槽再引用的崩溃残留文件与本库临时文件在下次 `open` 尽力回收，瞬时占用不阻塞打开。读包时先核对完整 SHA-256，再恢复记忆并返回原始字节，同时持久化 `pending_host_apply`；宿主应用后调用 `acknowledge_host_applied()` 前拒绝其他状态变更，重启可用 `pending_host_payload()` 重取同一份已核验字节。负载不压缩、不加密、不计入 32 MiB 预算；它不是 `MemoryHub::checkpoint` 或 `doctor` 的一部分，只受 `GameMemory` 的独占锁保护。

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
没有 `.agfm.lock` 时独立 doctor 保持只读、不创建锁文件；若它恰与另一个进程首次 `open` 同时发生，
这一窗口没有共同锁可协调，可能看到正在追加的尾行。首次写者稳定后应关闭再重新诊断；不要把该瞬时
结果当作持久损坏。即使写者稳定存活，若锁文件被外部删除或路径被替换，doctor 同样会落入无锁分支：
写者仍持有旧 inode 的独占锁，`busy=true` 不能证明没有活跃写者；只有锁文件仍存在且未被替换时，
才能由共享锁协调。受信单写者宿主不应删除或替换 `.agfm.lock`。
