# 测试与质量门禁

> [主页](../README.md) · [文档索引](README.md) · [已知限制](LIMITATIONS.md)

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
cargo run --locked --example game_cognition
cargo package --locked
```

当前发布的 v0.8.2 为 **305** 项测试（78 单元 + 226 集成 + 1 文档；较 v0.8.1 新增自包含原子存档包、结构化事件角色 / 因果、嵌套信念 / 离散不确定度、独立引擎句柄、性能与架构回归以及派生知识证据审计）；另可选 `core-shadow` feature 增加 3 项真实 `agfm-core 0.11.2` 影子库集成测试，不包含在默认数字中。已发布的 v0.8.1 为 **266** 项（63 单元 + 202 集成 + 1 文档），v0.8.0 为 **257** 项（60 单元 + 196 集成 + 1 文档），v0.7.0 当时为 233 项。当前集成覆盖：流水 / 归档 / 快照 / 上下文 / 知识检索与视角 / 知识有效期 / 生命周期 / 知识图谱 / Episode / 批量巩固 / 全量检查点 / 审计回归 / 时间与文件名回归 / 游戏接入层 / 游戏认知层 / 游戏认知审计回归 / 游戏认知 v0.5 / 游戏生活层 v0.6 / 游戏社会层 v0.7 / 游戏宿主绑定 v0.7 / 多人 NPC 扩展 v0.8 / 游戏原子存档包 / 游戏结构化事件 / 游戏嵌套信念 / 引擎句柄协议 / 架构边界 / 决策 / 行为 / 总控与体检 / CLI 端到端 / 故障注入回归 / 游戏派生知识证据审计。覆盖包括：

- 供应链门禁：Actions 全部 pin 到 commit SHA；独立 `audit` job 用 rustsec/audit-check 检查 `Cargo.lock`（仅有 checks: write 额外权限），Dependabot 每周检查 Cargo 与 Actions；`SECURITY.md` 说明私有漏洞报告与发布验证边界。
- 流水按小时滚动、重启恢复序号与 `dedup_id`、半行修复、坏行跳过与 `doctor` 报告；
- 归档路由 / 幂等重放 / 强制分类 / 坏行容忍 / 过期文件清理；
- 快照命名冲突、名称与前缀查找、路径穿越防护、空上下文恢复、上下界淘汰与截断；
- 快照最新选择使用内嵌时间戳的绝对秒、纳秒、同名称族冲突序号与 ID（保留时区偏移），不依赖 mtime；名称冲突序号不再压过真实时刻，旧、新损坏候选不会错误阻断或静默回退；
- 知识新建 / 重复 / 相似冲突 / 显式 ID 覆盖 / 历史记录 / 确认升级 / 元数据更新（设置、清空、无变化、非法输入、索引重建与持久化）/ 删除 / 可信度降权 / 外部向量 / 摘要；世界事实与各 NPC 信念分域、旧卡片缺省、视角联合过滤、移动视角 / 覆盖时的目标域同文唯一性；
- 知识游戏内有效期：闭区间边界、`as_of` 检索 / 视角列表、旧文档无界缺省、同正文不同时间槽并存、有效期不相交的相似事实不冲突、元数据移动时间槽的冲突回滚；损坏知识文件写保护、`doctor` 报告与显式清空后重建；
- 生命周期：低重要度上下文先于高重要度被淘汰（同重要度仍最旧优先）、`StageOptions::context_importance` 原子校验；知识与 Episode 的衰减级数 / 有效重要度、pinned 跳过、过期归档、软归档后默认检索隐藏而 include_archived 可见、强化升级 / 刷新锚点 / 重新激活、时间回退拒绝、重启持久化与手动 archive / activate；
- 知识图谱：概念 upsert / 别名去重 / 关系稳定 ID 更新 / 未知端点与非法权重校验 / 持久化 / 删除概念级联删边、知识概念引用与元数据替换；别名种子、双向多跳路径分数 / 跳数 / 路径解释、max_hops / relation-kind / min_score / top_k、显式种子反向遍历、as_of / view / include_archived 过滤；损坏图 doctor 报告；CLI concept / relate / associate；
- Episode 记录 / 作用域与游戏时间过滤 / BM25 / 重启恢复 / 损坏文件不覆盖 / 删除与清空事务 / 事件证据巩固，以及 CLI 的 `--scope / --holder / --facts`；
- 批量 Episode 巩固：重要度 / kind / 时间范围策略、非法策略不写入、原文与作用域 / 重要度 / tags / 来源 / 证据映射、同文复用既有知识并累积证据、已关联跳过 / max_items 分批进度 / 重启幂等、相似冲突只报告 needs_confirmation 不覆写、宿主 confirm 后才更新、Archived opt-in、CLI consolidate 的退出码 3 与 JSON 报告；
- 全量 Memory checkpoint：所有业务层保存与恢复、索引重建、自动保护检查点、main / what-if 独立分支与切换、父链删除保护、损坏副本在改线上数据前被拒绝、`clear_all` 清空注册表；单元测试模拟未提交恢复中断回滚（含分支注册表）与已提交清理后重开，CLI `checkpoint create/list/restore/branches`；
- 0.2.1 审计回归：恢复后立即读取概念图 / 关系 / 联想并再写图后重启核对；多 Episode 证据在相似冲突确认后仍合并并收敛；知识 / 行为固定哈希碰撞拒绝覆盖；近似事实移动有效期重叠被拒绝；超大恢复上下文截断、低优先级新条目 `false` 返回且无副作用；空查询 / BM25 的非法选项与错误向量维度；覆盖自身旧向量维度；重复 Episode / 错文件名知识 doctor 报告、只读锁诊断、中断事务报告、概念 ID 模糊种子；
- 0.3.0 游戏接入层：角色私有 scope / 额外共享 scope 的授予与收回、actor ID 规范唯一、保留私有 scope 禁止授予、holder 与 scope 一致、未确认陈述 / 客观事实 / 角色信念标签、actor 字段不参与确认、可信宿主确认持久化、关系只读自己发出的态度与同回合 remove→adjust 中性基数、场景 / 亲历全局加权、Planning 承诺优先、prompt 预算省略、显式回合缓冲重启继续、discard 无副作用、同回合 confirm 顺序投影 / 标识碰撞 / 向量维度预检、提交中途崩溃幂等重试、存档同时恢复 Hub + 角色 / 场景 / 关系 / 承诺、自动保护槽可整体读回、同步读档失败清意图、部分读档恢复续完、到期承诺 / 重谈 / 显式巩固、未来 Episode 拒绝；
- 0.3.1 参数基线：默认上下文上限 / 冲突下限 / hybrid 向量权重锁定并与参考实战基线对照；BM25 `1.2/0.2` 使用在知识检索与 Episode 检索；未生搬依赖缺失算法的 recency / TTL / 字符预算参数，详细表见 [`docs/PARAMETERS.md`](PARAMETERS.md)；
- 0.3.2 审计回归：名称冲突序号不再压过快照毫秒 / 纳秒（ID 前缀取最新与全量列表），旧损坏同名候选仍不阻断新快照；Episode 跨 `+08:00` / `+00:00` 的列表升序、空查询近期优先与同分词面排序按绝对时刻；250 字符快照名与知识 / Episode / 行为显式 ID 实际落盘（含短原子写临时名）；`close_with` 注入 flush 失败验证 `MemoryError::Io`、句柄丢弃、重试与重开追加；
- 0.4 游戏认知层（`tests/game_cognition.rs` 9 个公共 API 回归，旧 scope 世界视图显式用 `RecallOptions::world`）：观察的四种渠道 / 来源角色与备注 / 置信度 / 获知时间校验，同回合先 record_episode 再 observe，按角色 `observed_only`、World 的 scope OR 观察、撤回幂等与重启持久；触发召回的事件默认意图 / cue 必填、同一回合重复使用计入 pending、discard 回滚、commit / 无 pending 持久、按角色隔离与使用强度解释；章节摘要的证据必填 / 不重复、修订 revision、替代失效、失效后禁止同 ID 复活、有效时间窗未来才可见、缺 / 重复证据拒绝；关系 Set → Adjusted → Removed 的 before / after / reason / episode 历史，承诺 Created / StepChanged / StatusChanged 历史，步骤 Done 后不再提醒、承诺 / 步骤到期窗口边界与 `maintain` 自动过期历史；幂等事件 pending / committed 重放、同键异文拒绝、未知父 / 自身因果拒绝、回执字段、sequence 同分排序；全部认知字段随存档 / 读档恢复；相同输入自动 ID 可复现、新回合不复用；新字段损坏 reopen 报 `Corrupt`；v1 游戏状态缺字段默认加载并写回当前游戏格式版本（当前 v4）；另由 `examples/game_cognition.rs` 跑完整纵向切片。
- 0.4.1 认知语义审计（`tests/game_cognition_audit.rs` 5 个公共 API 回归）：同幂等键改 source / parent / sequence（pending 或已提交）全部拒绝、仅空白规范化可重放；`observed_only` 查询仅命中 participants 也能找到，同 actor+episode 拒绝第二条 Active 观察、撤回后可新建且旧记录仍可审计；pending 回合的 recall / trigger / due 使用有效回合时间，看到 pending 新承诺 / 新关系 / 新摘要与未来时间窗，使用强度年龄不在 commit 前多算一回合且提交前后解释一致；损坏 pending 观察置信度在 open 就返回 `Corrupt` 而不是提交后才发现；Active 摘要幽灵 `superseded_by` 被拒绝、revision=u32::MAX 的再次修订返回错误不溢出。
- 0.5 游戏认知与后果层（`tests/game_cognition_v05.rs` 9 个公共 API 回归）：默认 Character 只取角色信念 / 观察 / 知情人承诺 / visible_to 摘要且 World 显式兼容；私有证据不能进入 world 摘要，修订历史保存旧正文且读者隔离；Episode 更正隐藏旧事件、撤回旧观察、失效引用摘要并可给替代事件重新观察；触发同键重放不加使用次数 / 异请求拒绝，Used / Ignored 反馈进入强度和 pending 回滚；Fulfilled / Broken 强制证据与 known_to 知情圈；按角色遗忘 / 恢复；摘要历史、更正、触发回执、反馈、遗忘随 reopen 与 save/load 一起恢复；revoke_scope / 撤回观察后摘要访问重验且状态仍可重开；切换场景后同 trigger_id 重放、pending 审计不误报；结算证据之后被更正会由审计发现。旧 0.4 世界视图测试改为显式 `RecallOptions::world`。
- 0.6 本地生活层（`tests/game_life_v06.rs` 4 个公共 API 回归）：私自态度与公开立场分离、公开 / 私下历史通道与提示；阵营成员 / 声望缓冲、按角色召回与持久化；地点图最短路 / 可达范围 / 链接校验；自动遗忘策略只选低强度旧使用记录、保留高使用反馈记忆、pending 生效并可 discard 回滚。
- 0.7 社会层（`tests/game_social_v07.rs` 14 个公共 API 回归）：三手观察转述的置信度衰减、来源链 / 根源 / prompt、重复转述与撤回后禁转述、重开持久；显式摘要失效、Episode 更正级联失效与旧版补录的生命周期历史；升级前已失效摘要读取补最终快照；直接观察伪造根源与已更正事件上 Active 观察被校验拒绝；转述来源撤回的传递级联 / 旧残留幂等修复与审计；摘要读者失去 scope / 证据的审计；冷启动遗忘 opt-in、候选预览、pending / discard / commit；审查回归覆盖撤回 / 更正事件禁止重新观察且提交后能重开、关系证据拒绝已更正事件及存量失效审计、更正后同原因纯撤回视为冲突、断链祖先不可继续转述。0.8 增补：断链 Active 后代召回 fail-closed、摘要失效完整结果幂等、承诺结算原因 / 证据幂等、地点距离溢出显式错误。
- 0.7 宿主绑定（`tests/game_host_binding_v07.rs` 3 个公共 API 回归）：宿主状态引用保存 / 重开 / 读档回传、自动保护槽不继承、普通 save 覆盖清除旧绑定、v0.6 旧槽缺省 None；非法 state_id / digest 与篡改持久化引用被拒绝；安全槽伪造合法 host_state 仍被重开校验拒绝。`src/game/mod.rs` 模块内回归覆盖中断读档 `take_recovery_report` 返回原目标绑定 / 新格式安全槽、旧 `pending_load` JSON 缺省兼容，以及提交前投影校验拒绝不一致 pending。
- 0.8 安全 / 工程回归：`src/hub.rs` 验证 poisoned 后 stage / remember / checkpoint / clear_all / close 均拒绝且重开恢复；`src/game/mod.rs` 覆盖 32 MiB 状态与 pending 条目上限、未完成读档时反馈拒绝；`src/util.rs` 覆盖 Windows 设备名哈希；`src/checkpoint.rs` 覆盖非 UTF-8 原生路径 round-trip。
- 0.8.1 恢复 / 持久化加固回归：`interrupted_commit_retry_is_idempotent` 在真实中断重开后断言冻结 pending 拒绝 remember / 反馈 / 新触发且状态字节不变，重试仍成功；`poisoned_hub_blocks_game_state_writes_and_preserves_recovery_intent` 覆盖 Hub 隔离后普通写、清场、begin_turn、失败读档不落盘且保留恢复意图，重开能自动恢复；`sha256_matches_standard_known_answer_vectors` 固定空串 / `abc` 向量；`clear_transaction_shell_without_manifest_is_removed_on_open` 覆盖无清单事务壳回收；Dependabot 升级由 Windows / WSL 原门禁复跑。
- 0.8.1 游戏语义回归：`tests/game_social_v07.rs` 覆盖显式 / 自动 replacement ID 的更正重试在同回合与提交后幂等返回、不重复缓冲，以及仅公开占位首次写私下 set / adjust 的 `before=None`；`tests/memory_lifecycle.rs` 覆盖 `valid_from` 修正移动未强化锚点、真实强化优先；`tests/episode_consolidation.rs` 覆盖巩固知识继承来源 Episode 锚点并实际衰减；`tests/knowledge_graph.rs` 覆盖错配概念 / 关系 ID 同时被 doctor 报告并阻止打开；`tests/cli.rs` 覆盖非空 context 被预算淘汰与空文本的人类可读文案区分。
- v0.8.2 原子存档包回归（`tests/game_save_bundle.rs` 5 项）：非 UTF-8 二进制 / 零字节负载与记忆往返、重开按引用重新取得负载、篡改 / 缺失在创建安全槽和恢复记忆前拒绝、覆盖同槽后回收旧孤儿 / 本库临时文件但保留共享新负载、未知文件不碰、无效请求不留负载，旧普通槽 / 外部引用槽不被误当成托管包，读包后的宿主待应用意图跨重开持续阻止 `begin_turn / save_game`，只有显式确认才解除并可继续保存；`host_confirm_knowledge` 与 `maintain` 在确认前被拒绝且已提交知识文件字节不变，证明门禁发生在任何 Hub 副作用之前。
- 原子包中断恢复单元回归：模拟 `requires_host_apply` 的 `pending_load` 已写盘且 Hub 已恢复、最终游戏快照尚未提交；重开同时完成快照并保留持久 `pending_host_apply`，记忆已到目标但宿主状态仍待恢复时拒绝新的存档，显式确认后才可继续。
- 结构化事件回归（`tests/game_structured_events.rs` 5 项）：类型化角色随 Episode 持久化并可组合角色 / 参与者精确过滤；同回合与重开后可直接查询前置和结果，自引用 / 重复 / 未知前置被拒绝且 pending 不变；内联 `caused_by` 与旧 `parent_event_ids` 一致、冲突拒绝，同一有效正文可在旧 parent-only / 新 inline-only / 双给形状间幂等重放；旧请求 JSON 正确反序列化且空字段不重写；模拟旧版仅回执保存父边时不改写 Episode 文件，`episode_causality` 与召回投影仍返回完整因果边；模拟 v0.8.1 pending 请求缺新字段可直接打开并在提交前 / 后从回执投影因果边；删除 Episode 后残留回执不能让该 ID 被查询或继续列为结果；Hub schema 写为 3。
- 嵌套信念回归（`tests/game_nested_beliefs.rs` 5 项）：嵌套 `perspective` 与离散 `uncertainty` 落盘 / 重开并随 SearchHit 返回，数值 confidence 独立；KnowledgeView / RecallOptions 只在最外层 holder 可见范围内按精确链收窄，内层与旁观角色读不到；同文的外层信念与嵌套信念是不同槽位，自动 ID / 冲突 / 更新保持一致；改 holder 会收敛旧链；非法外层、空层、超深度在 Hub 与 pending 写入前拒绝；手工把 holder 改成与 perspective 首层不一致的损坏文件被隔离，不会成为新持有者的可见信念；确认覆盖迁移到另一嵌套链时回合顺序投影按完整链判断不误撞，提交并重开保留两条独立视角。
- 引擎句柄回归（`bridge/tests/adapter.rs` 4 项，由 workspace 测试执行）：JSON 命令完整闭环覆盖注册 / 开回合 / 嵌套信念 / Episode 直接因果 / 幂等事件重放 / 提交后召回 / 因果查询；保存后继续推进，再读档必须恢复旧世界、返回原始字节数组和持久待应用引用，跨 EngineMemory 重开栅栏仍阻止推进；重取字节、带完整引用幂等确认后解开；两代加载间迟到旧确认被 `invalid_input` 拒绝且新栅栏仍阻止推进。严格 `parse_envelope` 拒绝伪造成功信封与未来协议版本；请求必须带当前 `protocol_version`，缺失 `invalid_command`、其他版本 `unsupported_protocol_version`，响应含版本。坏 JSON / 未知 op / 缺少字段、空查询或零知识上限下的非法视角均返回稳定错误，未知角色 `not_found`，非法角色 ID / 重复开回合 `invalid_input` 且 pending 不变；同一工作区第二句柄 `locked`，释放后可重开。
- 架构边界回归（`tests/architecture_boundaries.rs` 3 项）：引擎句柄仅依赖公开 `GameMemory` 而不直接引用 Hub 或私有字段；bridge manifest 必须单向路径依赖核心、暂不发布，根包必须排除 bridge；底层存储不向上依赖 game / engine（检查清单已覆盖 hub / config / lifecycle / consolidation / doctor / model / text / util / lock / error），`GameMemory` 不反向依赖 engine，且提交入口只委托给 `TurnTransaction`，提交排序 / 预检 / 写盘留在事务模块；普通 Hub 的公开构造必须拒绝游戏状态目录，只有 `pub(crate) with_config_for_game` 可放行且只能由 GameMemory 使用；状态仓库 / 社交规则 / 连续账本 / 存档恢复 / 纯不变量校验分别拥有对应职责，主模块不得重新出现状态编码、社交 API、校验器、提示渲染、召回实现、观察写入状态机、Episode 更正状态机或 checkpoint 恢复实现，社交与存档模块不得绕过受保护的写边界，校验模块不得接触文件或 Hub。维护必须持久保存意图、完成时清除意图并允许恢复写，状态仓库必须拒绝带着旧维护意图继续普通写入。架构总览必须列出真实入口 / store / social / archive / validation / continuity / turn / prompt / recall / observation / correction 模块及当前 `GAME_VERSION = 5` / `SCHEMA_VERSION = 3`，防止图表与版本再次漂移。模块内 continuity 2 项还验证附加账本由子状态拥有且序列化仍为旧扁平字段，旧快照与旧 pending 缺字段可直接读取。
- 模型上下文投影由 `src/game/prompt.rs` 独占 `RecallBundle::render_prompt` 与预算截断辅助；架构测试禁止主模块重新定义、禁止投影模块出现状态写入 / Hub / 原子写。既有游戏召回、提示、预算与存档测试必须保持原始文本、包含 / 省略顺序和估算 token 结果不变。
- 角色召回由 `src/game/recall.rs` 独占 `GameMemory::recall_for` 与 Episode 候选组合评分辅助；架构测试要求继续以 `&self` 读取有效视图、先拒绝未完成读档恢复，并禁止写状态、提交 Hub 记忆、记录回执或原子写。共享的 `ProjectedKnowledge` 与承诺标签仍留在父模块供 turn / prompt 复用，不随召回迁徙；既有召回、场景、认知与性能回归必须保持候选、解释文本、顺序和分数不变。
- 观察写入状态机由 `src/game/cognition/observation.rs` 独占：`observe / observe_many / observe_inner / retell_observation / observation_chain / retract_observation / observations / get_observation` 必须从父模块移出；架构测试禁止父模块重新定义，要求观察模块只经 `self.write_state` 持久化且不直接访问 Hub / 原子写。多领域共用的有效观察视图、`best_observation`、`StateWriteMode` 和 `run_state_batch` 留在 `cognition.rs`，不能为拆文件复制一套。既有观察来源、三手转述、置信度衰减、批量回滚、幂等撤回、召回与存档测试必须保持行为不变。
- Episode 更正状态机由 `src/game/cognition/correction.rs` 独占：事实性撤回、替代 Episode、更正应用 / 查询及私有摘要失效级联必须从父模块移出；架构测试要求父模块继续拥有共享的有效更正视图，禁止重新定义更正入口，并要求子模块复用回合写保护、只经 `write_state` 持久化且不含原子写。它唯一允许的直接 Hub 访问是幂等重试时只读 `get_episode(replacement_id)`；不得提交 Hub 写入。既有事实撤回、替代事件、摘要级联、观察保留、重放幂等与因果 / 召回测试必须保持原始行为。
- 核心独立构建门禁（Windows / Linux CI）：根包 `default = ["game"]`，bridge 显式要求 `game`；禁用默认 feature 后检查核心库与 `agfm` 二进制、运行 51 项核心 lib 测试、严格 clippy 与 `-D warnings` rustdoc，确认 `src/game`、游戏专用导出及仅供其调用的 crate-private 助手未参与编译。默认 feature 的完整工作区测试、示例、打包与发布门禁不变。
- 工作区所有权回归（`tests/game_core_boundary.rs` 1 项）：GameMemory 写出的 `game/state.json` 存在后，普通 `MemoryHub::open` 必须返回 `Config`、字节不被改动，随后 GameMemory 仍能正常重开。模块内维护恢复 3 项覆盖：Hub 已完成生命周期归档与可选 Episode 巩固但承诺 / 意图未落盘即退出，重开自动重放两项整理并完成到期承诺，一次性报告可取且历史不重复；同一进程重试 `maintain(new_policy)` 只续完持久化原策略，新激进策略（含会新增知识的巩固）不生效；故意压低普通状态预算时维护意图写盘先失败，Hub 知识 / 承诺均未改变。维护意图写盘后若最终提交失败仍保留于磁盘，后续重试 / 打开继续；现有全仓测试用于确认旧 v5 文件缺字段与正常回合 / 存取路径不回归。
- 长回合基准（`examples/retention_benchmark.rs`）：命令 `cargo run --release --example retention_benchmark -- <rounds> <seed>` 默认 720 / 42，rounds 至少 3；确定性写入知识、Episode 与嵌套归因，最早 Episode 由 Alice Witnessed 观察，三类锚点都在默认 Character 可见性内验证。约 10 个中途检查点外，保证半程一次重开以及最终关闭重开后再检查，`reopens >= 2` 是 passed 的必要条件。任何锚点丢失或重开不足非零退出；报告仅是该固定负载的功能保留 / 样本延迟与磁盘大小，不替代统计基准或 SLA。
- 0.8 多 NPC 扩展（`tests/game_npc_scale_v08.rs` 7 个公共 API 回归）：1 / 12 NPC 批量触发后每角色使用次数与回执隔离、重开持久、同批第二个重复 trigger_id 幂等且不增加计数；失败批不写盘且不留下前项使用记录；同批冲突回滚已成功的前项；超 256 trigger / observation 请求在写前拒绝；1 / 12 NPC 批量观察全部成功并重开可召回、失败批恢复且不留下观察；批量与逐次触发返回及最终持久状态（除独立墙钟 `started_at`）逐字段一致。lib 内部回归另注入近满预算使最终写拒绝，确认 trigger / observation 批都恢复批前内存且磁盘字节不变；social 回归覆盖 World + observed_only 断链祖先 fail-closed。`examples/npc_scale_probe.rs` 是可复现的相对诊断探针，测量 1 / 12 / 32 NPC 的召回、顺序 / 批量触发、commit、save。
- `game/overlay.rs` 的 3 个单元回归直接验证共享有效视图规则：pending 同 key 覆盖不改 current、过滤替换无需保留旧项且新匹配项被加入、显式 delete 后 upsert 优先且过滤可移除另一角色的替代项。全局与按角色视图共用这些函数，避免性能专用路径另写一套叠加语义。
- 索引一致性回归：知识 `PerspectiveKey` 视角桶覆盖 scope / holder 规范化等价查找、元数据移动后的旧桶移除与新桶加入、重开重建、删除与清空；`DocIndex` 缓存的正文字词仍与现算 Jaccard 逐位一致且排除标签、分类。Episode 多作用域轻量排序回归对每个 scope 独立查询的命中逐 ID 比较 `f64::to_bits()` 分数，并覆盖空查询；该路径复用各作用域自己的 BM25 文档频率与平均长度，不改变公开 `search` 的 top_k、排序与 snippet。
- 状态写失败回滚回归：提交门写失败会恢复 `commit_started=false` 且不触碰 Hub；最终提交写失败会恢复磁盘上已持久化的 `commit_started=true` pending、内存序列化字节不变，恢复路径后重试可提交且重开可见；`begin_turn` / `discard_turn` 写失败分别恢复 `pending=None` 与原 pending，已缓冲 Hub 操作不外泄。序列化缓冲区仅在内存复用并清空内容，不属于 `GameStateFile` 或磁盘格式。
- 窄回滚快照回归：在已有半回合 pending 的状态下，让下一次 `remember` 的普通缓冲写失败，整份内存状态序列化字节必须与调用前相同、既有 pending 仍保留且未写入 Hub；让 `register_actor` 写失败，整份状态字节同样不变且新角色不可见。辅助路径仍经同一 `write_current_state` 预算、提交门与原子写，不改变正常成功的状态投影。
- 派生知识证据审计：Episode 经 `Episode` 证据巩固进知识后再被撤回，审计必须报告 `derived_knowledge_source_inactive`；指向不存在事件的证据报告 `derived_knowledge_source_missing`；非 Episode 引用不误报。已提交与 pending Remember 都检查，但只读报告，不自动归档或改变召回。
- 可选独立内核影子库（仅 `core-shadow`）：真实读取 pinned `agfm-core 0.11.2`；只镜像 Active、world、无 holder／perspective／uncertainty／有效期／外部向量的简单事实；重复同步 `unchanged`、已提交事实更新会 `updated`，排除的信念／私有／限时知识不进入内核检索；同步不改 `game/state.json`；pending 时拒绝同步与搜索；未同步前搜索不创建目录；已有旧 schema 的专用目标在调用内核前拒绝且残留字节不变。CI 的 Windows、Ubuntu 都单独运行该 feature 的测试与 Clippy。
- lib 的游戏关系视图回归在 pending 同时含同 key delete + upsert 时断言 `effective_relationship` 仍返回 upsert（与 overlay / commit 投影一致），覆盖旧状态或内部损坏数据的防御性边界；正常写 API 不产生这种冲突。
- 决策 6 种闸门与“理由长度不影响结论”、行为三态与审计日志；
- 独占锁与释放、格式版本、总体统计、`clear_all` 事务及未提交回滚 / 已提交清理恢复、活跃写者时独立 doctor 的 `busy` 报告、损坏体检、重启恢复；
- `agfm` 的 stage→archive→remember→recall→knowledge update→snapshot→context→stats→doctor→clear-all 等端到端流程与错误退出码。
- 失败注入回归：只读/拒绝写入目录场景下的上下文回滚、清空失败自动快照回滚、`stage` 流水补偿、知识删除与行为日志一致性、pending 迁移在两种中断窗口后的恢复、非活动旧文件的坏行阻断过期清理、截断 UTF-8 尾部恢复、独立 doctor、外部向量维度校验、全角/组合字符摘要与快照排序。

CI 见 [`.github/workflows/tests.yml`](../.github/workflows/tests.yml)。
