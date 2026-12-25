# AI Game for Memory v0.8.1

本版发布于 **2026-12-25**，是 v0.8.0 之后的兼容性修复版，集中处理发布后复审确认的恢复隔离、持久化错误处理、游戏生命周期与幂等语义缺陷。没有新增公开 API、没有修改 `GAME_VERSION=4` 状态格式，也没有提高 Rust 1.85.1 的 MSRV；建议所有 0.8.0 使用方升级。

## 中断提交与恢复隔离

- `commit_started=true` 的 pending 回合现在冻结：`remember`、观察、摘要、承诺、关系、遗忘、反馈和新触发等写入口都拒绝继续修改。`commit_turn` 重试仍可推进，已有回执的只读幂等重放仍允许；不能再追加绕过首轮顺序预检的操作来拼出永久无法提交、也无法 discard 的回合。
- `GameMemory` 的普通写盘和恢复收尾写盘都检查底层 `MemoryHub` 是否 poisoned。Hub 因回滚失败被隔离后，清场、`begin_turn`、存档 / 读档等上层操作不会再只改 `game/state.json` 并清掉恢复意图。失败读档保留 `pending_load`，必须丢弃实例并重新 open 让恢复完成。
- `clear_all` 与 checkpoint restore 的恢复扫描不再使用会把权限 / 共享错误当作“不是目录”的 `Path::is_dir()`；事务清单读取只有确认 `NotFound` 才按无清单处理。回滚或已提交事务的备份清理失败会拒绝 open，不再接受可能被下一次恢复延迟回滚的新写入。

## 持久化与数据身份

- `meta.json`、`context_state.json`、快照和通用 JSON 文件读取只把真正的 `NotFound` 当缺省；权限、共享冲突等错误直接返回，不会先初始化空库或覆盖已有数据。
- 知识、行为、Episode、快照、Decision 与 checkpoint 的 ID 占用 / 目标路径检查改为可失败的存在性查询；知识 / 行为的旧 `symlink_metadata(...).is_ok()` 也不再吞掉元数据错误。
- 知识关系图在打开与 doctor 中同时校验概念 map key / 内嵌 `concept_id` / 名称，以及关系 map key / 内嵌 `relation_id` / `(from, kind, to)` 派生 ID。错配键、错配内嵌 ID 或非规范空白会得到 `Corrupt`，不会再出现列表显示一个 ID、按该 ID 查询或删除却 `NotFound`、甚至再插出重复内嵌 ID 的状态。

## 游戏语义

- **Episode 更正重试真正幂等**：相同的 `correct_episode` 重试按目标、原因、replacement ID 与完整规范化请求匹配；显式 ID 与自动生成 ID、同回合 pending 与提交后的新回合都返回原 `EpisodeCorrection`，不重复缓冲替换事件。不同原因、目标或内容（包括只改 `importance`）仍明确冲突，不悄悄忽略新请求。
- **生命周期锚点**：`remember` 不再把 `valid_from` 复制进 `last_reinforced_at`。未真实强化时，衰减锚点动态取 `valid_from`，修正有效起始时间会同步移动衰减时钟；`reinforce_knowledge` 后的最近强化时间仍拥有更高优先级。成功覆盖采用请求显式给出的 `last_reinforced_at`，不再从 `valid_from` 派生存储值。
- **Episode 巩固**：`consolidate_episodes` 新建 / 覆盖的知识采用来源 Episode 的生命周期锚点（`last_reinforced_at`，否则事件 `game_time`），因此会随来源 Episode 衰减，而不再永久 Active。命中已有知识仍保留原锚点；原本无锚点的旧条目补证据后仍无锚点。
- **关系历史**：只有公开立场占位（`private_explicit=false`）的关系首次写私下 `set_relationship` / `adjust_relationship` 时，Private 事件记录 `before=None`；增量仍以中性态度为起点，不再伪造“此前已有明确私下中性态度”。
- **CLI 文案**：人类可读的 `context add` 区分 `文本为空` 与 `非空但因预算 / 优先级被立即淘汰`；JSON 仍以 `added=false` 表达未保留。

## 依赖与 CI

- `fs4` 从 0.13 升至 **1.1.1**，迁移到 `FileExt::try_lock` / `try_lock_shared` 与 `TryLockError`：只有 `WouldBlock` 映射为已有的 `Locked` / 诊断占用，其他 I/O 错误继续上抛。Windows 上正常的锁竞争与重新打开路径已回归。
- `sha2` 从 0.10 升至并精确锁定 **0.11.0**，仍支持 Rust 1.85.1；没有采用要求 Rust 1.88 的 0.11.1+。Dependabot 暂时忽略 `sha2 >= 0.11.1`，并新增标准 SHA-256 已知答案向量防止迁移改变输出。
- `actions/checkout` 升至 **v7.0.1** 并保持完整 commit SHA pin；Dependabot 的 fs4 / sha2 / checkout 更新项已由主线变化取代并关闭。
- 文档补齐旧版本链接（GAME_MEMORY、LIMITATIONS），并把独立 doctor 的无锁边界写清：没有 `.agfm.lock`、或锁文件被外部删除 / 替换时无法凭 `busy=false` 排除写者；正常存在且未替换的锁文件仍通过共享锁协调。

## 升级说明与已知边界

- 状态格式仍是 `GAME_VERSION=4`，旧 workspace 可直接打开；没有数据迁移脚本，也不需要重新导入。
- **旧锚点不自动迁移**：v0.8.0 及更早已可能把旧 `valid_from` 实体化到 `last_reinforced_at`，与调用方显式设置的初始锚点无法可靠区分，因此本版不重写旧知识。动态修正 `valid_from` 的语义适用于升级后的新写入 / 显式覆盖；真实强化仍可修复旧条目的锚点。
- **归档知识不隐式复活**：巩固仍把任意知识（含 Archived）的 Episode 证据引用计为 `already_linked`，已有语义不变；若宿主希望已归档知识重新可见，请显式激活或强化。
- 独立 doctor 在没有锁文件时仍保持只读、不创建锁文件；与首次 open 或外部删除锁文件的活跃写者之间仍存在无法协调的窗口，这是只读诊断的已知边界，不是数据损坏结论。
- 发布标签为普通 annotated tag；不提供 GPG / SSH 签名标签、预编译二进制或 crates.io provenance。请以 Git 标签、crates.io SHA-256 校验和与源码包 `.cargo_vcs_info.json` 对应提交为准。

## 验证

- Windows MSVC 与 WSL Debian、Rust 1.85.1：fmt、clippy、**266 项测试**（63 单元 + 202 集成 + 1 文档）、rustdoc `-D warnings`、10 个示例、`cargo package --locked` 与 crates.io publish dry-run。
- 新增回归覆盖：冻结 pending / replay、poisoned GameMemory 写盘和恢复意图、clear/restore 恢复错误处理、固定 SHA-256 向量、显式 / 自动 replacement ID 的更正重试、仅公开占位的私下 before、`valid_from` 动态锚点与真实强化优先、Episode 巩固锚点、图谱键 / ID 校验、CLI 上下文淘汰文案。
- 新解析的 `fs4 1.1.1`、`sha2 0.11.0`、`digest 0.11.3` 等依赖在 crates.io / 本地 MSRV 实跑中核对均要求不高于 Rust 1.85.1；发布的 lockfile 只有一份 fs4 与 sha2，无旧版重复。更早的 release notes 保留 v0.8.0 历史验证数字（257 项）不回写。
