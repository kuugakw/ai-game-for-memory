# AI Game for Memory v0.2.1

发布日期：2026-12-19 · 发布后审计修复：恢复一致性、证据幂等与输入硬化

本版是 v0.2.0 的补丁修复，建议所有 0.2.0 用户升级。没有新增运行时依赖或磁盘 schema 变化（仍为 2）；修复发布后复审确认的 3 个高优先级缺陷，并收口上下文、搜索、加载 / 诊断、只读诊断、文档与 CI 的缺口。

## 高优先级修复

- **checkpoint 恢复后概念图一致**：`restore_memory_checkpoint` 成功路径漏替换内存 `graph`，恢复后 API 仍看到旧概念 / 关系，下一次图写入会把旧图写回已恢复的 `relations/graph.json`。现补 `self.graph = loaded.graph`，并回归“恢复 → 立即读 → 写图 → 重启核对”。
- **确认改写不再清除旧证据**：`remember` 的显式 ID / 相似文本 `confirm=true` 更新保留旧 `evidence` 并与本次证据去重合并；清空只走 `KnowledgeUpdate::evidence(vec![])`。修复确认一个 Episode 冲突导致其它 Episode 失联、巩固永远无法收敛的问题。**注意**：其它请求字段（importance / pinned / tags / source / provenance / verified / confidence / concepts / vector / scope / holder / 有效期 等）仍按确认请求写回，未设置的默认值会生效；要保留需重传 builder。
- **文件哈希碰撞拒绝覆盖**：`hashed_stem` 只有 SHA-256 前 8 位，不同用户 ID 可碰撞。`KnowledgeStore` 与 `BehaviorStore` 现于写前核对目标路径是否已占用 / 受保护 / 属另一 ID，碰撞返回 `Corrupt`，不再覆盖另一条的唯一文件。为兼容 0.2.0 的磁盘布局仍用原文件名格式；增大哈希长度需兼容迁移，留待后续。

## 其它稳定性与一致性修复

- **元数据移动受相似闸门约束**：改变视角 / 有效期后若同槽同文，继续拒绝；若近似文本的有效期与既有条目重叠，也返回 `InvalidInput`，失败不改内存。完全同文的不同有效期槽仍可按既有约定并存。
- **上下文严格上限 + 真实返回值**：恢复 / 重开遗留的超大单条在下次 `add` 先按当前上限截断；新条目若因优先级最低立即出局，`add_to_context*` 返回 `Ok(false)` 并恢复旧窗口（不会留下为它淘汰旧条目的副作用）。成功添加后 `current_tokens <= max_tokens`。`stage_*` 仍写 staging，但对应上下文低位条目可能被淘汰。
- **搜索先校验后查询**：空查询同样校验 `top_k`、view、query_vector 格式；提供 query_vector 时先校验与 workspace 外部向量空间的维度一致，不受 SearchMode 与语料是否有外部向量文档影响。
- **覆盖自己的旧向量**：显式 ID 确认覆盖 / 相似确认更新可在真正写盘时替换自己原维度的外部向量；新建或与其它文档维度冲突仍在写前拒绝。
- **加载 / doctor 同口径**：知识 / Episode / 行为校验内嵌 ID 与文件名的绑定；Episode / 行为的重复 ID 或错文件名整组失败关闭（不加载，写入 / 删除按 `Corrupt` 拒绝，备份人工修复）。知识写保护覆盖大小写不敏感路径与 `.JSON` 扩展名。`doctor` 报告绑定 / 重复问题，并报告 `.agfm-clear-tx` / `.agfm-restore-tx` 下待恢复或损坏的事务（只读，不自动恢复）。
- **只读诊断 / 悬空链接回滚**：共享锁用只读句柄打开，只读锁文件 / 只读 workspace 可正常扫描；`clear_all` 回滚用 `symlink_metadata` 检测备份 / 目标，悬空符号链接不再被误判不存在而删除。
- **概念 ID 模糊种子**：`associate` 现也把 `concept_id` 参与相等 / 包含 / 词元匹配（此前只精确匹配 ID，文档说得更宽）。
- **文档与 CI**：README / DESIGN 删除“时间线 / 有效期 / 回滚尚未实现”等旧声明，修正默认只返回 `as_of` 未过期知识的错误说法及旧冲突 / 上下文 / 清理规则；CI 改为 Windows + Ubuntu 矩阵，锁定依赖，运行全部 8 个示例、rustdoc `-D warnings`、`cargo package --locked`，版本 tag 增加 crates.io publish dry-run；`rust-version = "1.85.1"` 与实际验证工具链一致。

## 从 0.2.0 升级

- 版本号是 **0.2.1**，未删除公开类型 / 字段，未改变 `SCHEMA_VERSION`（2）或磁盘文件名格式；0.2.0 workspace 可直接打开，无需迁移。
- 行为变化：
  - `confirm` 覆盖保留并合并 evidence；其它元数据按本次请求覆盖，文档已明确。
  - `add_to_context*` 可能对“新条目立即被淘汰”返回 `false`（此前错误返回 true）。
  - 通过元数据移动近似冲突的有效期会返回 `InvalidInput`。
  - 哈希碰撞、重复 / 错文件名的取证文件返回 `Corrupt` / doctor 报问题，不再静默覆盖或歧义加载。
  - `DoctorReport.issues` 可能新增 `transactions` 层；若存在中断事务目录会报不健康，重新打开 Hub 会自动恢复 / 清理。
- v0.2.0 的 crates.io 页面已缓存当时 README 的旧边界话术，只能通过 0.2.1 更新；代码修复也以本版为准。

## 安装

```toml
# Cargo.toml
[dependencies]
ai-game-for-memory = "0.2.1"
```

```bash
cargo install ai-game-for-memory --version 0.2.1 --locked
```

也可在 [crates.io](https://crates.io/crates/ai-game-for-memory/0.2.1) 与
[GitHub Release v0.2.1](https://github.com/kuugakw/ai-game-for-memory/releases/tag/v0.2.1) 查看。

## 验证

- Windows MSVC 与 WSL Debian，Rust 1.85.1：fmt、clippy `--locked --all-targets -D warnings`、`cargo test --locked` **166 项通过（41 单元 + 124 集成 + 1 文档）**。
- 8 个示例（demo + 7 个 game_*）、rustdoc `-D warnings`、Windows `cargo package --locked` 与 `cargo publish --locked --registry crates-io --dry-run` 通过。
- 新增 `tests/audit_regressions.rs` 覆盖：恢复后图读写 / 重启、证据合并 / 巩固收敛、固定知识 / 行为哈希碰撞、近似有效期重叠拒绝、超大上下文 / false 返回、搜索非法选项、向量维度替换、重复 Episode / doctor 绑定与事务报告、只读锁诊断、概念 ID 种子。
- GitHub Actions 在 release 提交与 `v0.2.1` 标签上运行 Windows + Ubuntu 矩阵并全部通过。

## 仍保留的边界

- 哈希文件名仍是 8 位后缀（兼容 0.2.0 文件）；碰撞会被检测并拒绝，不会热迁移成更长哈希；大目录 / 恶意 ID 的可用性风险待后续格式版本处理。
- 生命周期、巩固、关联仍是显式调用，不跑后台任务；不做 LLM 摘要、新事实推断、自动确认、自动建图边或权限认证。
- 全量 checkpoint 不是增量 / 压缩 / 加密；恢复事务、批量巩固、生命周期不是跨 Store 的单一数据库事务。
- 只读诊断遇到中断事务只报告；实际恢复需用当前 Hub 打开 workspace。损坏 / 重复 ID 文件也只报告 / 失败关闭，需备份后人工修复。

完整逐项变化见 [CHANGELOG](../CHANGELOG.md)；设计见 [DESIGN](DESIGN.md)。
