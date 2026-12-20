# AI Game for Memory v0.3.2

发布日期：2026-12-20 · 时间排序、长文件名与刷盘错误传播的审计修复

本版修四个审计问题，不改 `SCHEMA_VERSION`（仍为 2），普通长度数据布局不变。唯一公开签名变化：`StagingLog::close` 从 `()` 改为 `Result<()>`。

## 1. 快照“最新”按真实时刻，不按名称冲突序号

旧排序键 `(秒, 序号, 毫秒, id)` 会让同秒内带 `_2` 的较旧快照压过毫秒更晚的无后缀快照，影响 `load_snapshot / restore_snapshot` 的 ID 前缀取最新，以及 `list_snapshots` 的从旧到新顺序。

现在顺序是 `(绝对秒, 纳秒, 名称冲突序号, id)`。有效快照用内嵌 RFC3339 的绝对时间（带时区偏移、保留纳秒）；序号只在同一名称族、实际时刻相同或用来解平局时才参与。

损坏候选只有 ID 时仍保守：

- 同一秒、不同名称族：无法比较小数秒，视为可能更新并返回 `Corrupt`，不静默回退；
- 同一名称族、同一秒：较低冲突序号可确定为旧，较旧坏文件不阻断较新的有效快照；较高序号视为可能更新；
- 不同秒：仍按 ID 的本地墙上时间估算比较，作为无法读取时的保守上界。

回归覆盖：A=`snap-a_20261219_120000` 内嵌 `.900Z`；B=`snap-b_20261219_120000_2` 内嵌 `.100Z`。列表必须为 `B, A`，`load_snapshot("snap-")` 必须选中 A；原有损坏新 / 旧候选回归仍通过。

## 2. Episode 的 `recorded_at` 按绝对时间排序

列表升序与检索排序不再直接比较 RFC3339 字符串。`recorded_at` 先解析为绝对时刻（秒 + 纳秒），同瞬时不同写法再用原字符串 / ID 确定顺序；无效旧时间戳统一早于可解析时间戳，二者都无效时保留确定的字典序。

回归覆盖：A=`2026-12-20T08:30:00.100+08:00`（实际 `00:30:00.100Z`），B=`2026-12-20T00:30:00.900+00:00`。同游戏时间 / 重要度 / 摘要下：

- `list_episodes` 升序为 `A, B`；
- 空查询近期优先为 `B, A`；
- 同分词面得分的检索也为 `B, A`。

## 3. 文件名主干与原子写临时名都有边界

- `safe_stem`：结果最多 **223 字节**；超长 / 需替换的输入截断并追加原始输入 8 位 SHA-256。给快照的 `_YYYYMMDD_HHMMSS`、`_2…_4294967295` 与 `.json` 留出余量。
- `hashed_stem`：结果最多 **250 字节**（安全前缀最多 241 + `_` + 8 位哈希），加 `.json` 后正好不超过常见文件系统 255 字节单组件。
- `write_atomic` 的临时文件改为短名 **`.agfm-tmp-{pid}-{counter}`**，不再拼接目标文件名。否则最终文件名合法但内部临时名会先 `ENAMETOOLONG`；PID + 进程内计数仍然唯一，rename / sync / 失败清理语义不变。

边界只约束单个文件名组件，不保证完整路径低于旧 Windows `MAX_PATH`。普通长度的文件名布局不变；超长 ID 的旧命名在常见文件系统上原本写不进去，现在会使用截断 + 哈希名。回归实际写入 250 字符的快照名、知识 doc_id、Episode ID、行为 ID，并断言落盘文件组件不超过 255。

## 4. 显式关闭与建检查点传播刷盘错误

`StagingLog::close` 之前丢弃 `flush()` 结果。现在：

- `StagingLog::close() -> Result<()>` 返回 `MemoryError::Io`，包含流水文件路径，并丢弃刷盘失败的句柄；之后重开 / 重试是幂等关闭，下一次写入会从磁盘重新打开；
- `MemoryHub::close()` 直接返回该错误；
- `create_memory_checkpoint` 与 `restore_memory_checkpoint` 在继续前传播关闭错误；
- staging 滚动换文件、`StagingLog::clear_all` 同样传播；`clear_all` 在尚未移动任何业务路径时清掉空事务壳再报错；
- 写入失败后的内部补偿 / 清空提交后的重置仍不会把次生错误覆盖原始结果。

单元测试通过 `close_with` 注入 `flush` 失败，确认错误类型 / 消息、句柄已丢弃、重试成功，且之后仍可追加并读回两条记录。

## 兼容性

- `SCHEMA_VERSION` 仍为 2；`GameMemory`、知识 / Episode / 行为 / 快照的普通长度 ID 和磁盘布局不变。
- **直接调用 `StagingLog::close` 的代码需处理 `Result`**；`MemoryHub::close` 原本就返回 `Result<()>`。
- `safe_stem / hashed_stem` 对超长输入的输出改为截断 + 哈希；不再产生超过单个文件名安全边界的名称。
- 排序修正会让同一秒内原本误排的快照 / 跨时区 Episode 顺序变化，这是修复目标，不需要数据迁移。

## 验证

- WSL Debian 与 Windows MSVC，Rust 1.85.1：fmt、locked clippy、**191 项测试**（45 单元 + 145 集成 + 1 文档）通过。
- 9 个示例、rustdoc `-D warnings`、Windows package 与 crates.io publish dry-run 通过。
- GitHub Actions Windows + Ubuntu 在 release 提交与 `v0.3.2` 标签上通过。
- 新增 `tests/audit_time_and_names.rs`（3 个公共 API 回归）与 staging / util 单元回归（2 个）。

完整变化见 [CHANGELOG](../CHANGELOG.md)；上一版见 [v0.3.1](release-notes-v0.3.1.md)。
