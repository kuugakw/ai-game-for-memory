//! `MemoryHub`：整个记忆引擎的统一入口。
//!
//! 它协调十个子系统：
//! - [`StagingLog`] 临时流水
//! - [`ArchivalStore`] 分类归档
//! - [`SnapshotStore`] 精确状态快照
//! - [`KnowledgeStore`] 知识库 + 本地检索
//! - [`crate::episode::EpisodeStore`] 游戏事件记忆（Episode）
//! - [`GraphStore`] 概念关系图与多跳知识联想
//! - [`crate::checkpoint::MemoryCheckpointStore`] 全量记忆检查点与时间线分支
//! - [`DecisionStore`] 决策审查
//! - [`BehaviorStore`] 行为三态
//! - [`ContextWindow`] 有上界的上下文窗口
//!
//! 打开 workspace 时会获取操作系统级独占文件锁；同一个 workspace 只允许一个
//! `MemoryHub` 实例（同进程 / 跨进程都会得到 [`MemoryError::Locked`]）。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::archival::{ArchivalStats, ArchivalStore};
use crate::behavior::{Behavior, BehaviorStore};
use crate::checkpoint::{
    self, MemoryBranch, MemoryCheckpoint, MemoryCheckpointStore, MemoryRestoreOptions,
    MemoryRestoreReport,
};
use crate::config::Config;
use crate::consolidation::{
    ConsolidationItem, ConsolidationOutcome, ConsolidationPolicy, ConsolidationReport,
};
use crate::context::{ContextInfo, ContextWindow};
use crate::decision::{DecisionRequest, DecisionReview, DecisionStore};
use crate::doctor::DoctorReport;
use crate::episode::{Episode, EpisodeHit, EpisodeRequest, EpisodeSearchOptions, EpisodeStore};
use crate::error::{MemoryError, Result};
use crate::graph::{
    AssociatedKnowledge, AssociationOptions, AssociationResult, Concept, ConceptRequest,
    GraphStore, Relation, RelationRequest,
};
use crate::knowledge::{
    KnowledgeDoc, KnowledgeStore, KnowledgeUpdate, KnowledgeView, RememberRequest, RememberResult,
    RememberStatus, SearchHit, SearchOptions,
};
use crate::lifecycle::{
    LifecyclePolicy, LifecycleReport, LifecycleStatus, DEFAULT_MEMORY_IMPORTANCE,
};
use crate::lock::WorkspaceLock;
use crate::model::{
    ArchiveCategory, BehaviorStatus, CoarseType, RiskLevel, SearchMode, VerifyStatus,
};
use crate::snapshot::{Snapshot, SnapshotContext, SnapshotMeta, SnapshotStore};
use crate::staging::{StageOptions, StagingLog, StagingRecord, StagingScan};
use crate::text;
use crate::util;

/// 当前磁盘格式版本；出现在 `<workspace>/meta.json`。
///
/// 版本 2（v0.2.0 起）新增 `episodes/`、`relations/`、知识视角 / 生命周期字段与 `checkpoints/`；旧版本二进制不识别它们。
/// 打开版本 1 的 workspace 成功后会把 `meta.json` 升级到版本 2，从而阻止旧二进制继续写入同一个 workspace。
pub const SCHEMA_VERSION: u64 = 3;
/// 磁盘格式的标识名。
pub const FORMAT_NAME: &str = "ai-game-for-memory";
/// `clear_all` 的事务目录；位于 workspace 根下，不属于业务数据。
const CLEAR_TX_DIR: &str = ".agfm-clear-tx";
const CLEAR_TX_FORMAT: &str = "agfm-clear-transaction";
const CLEAR_TX_VERSION: u32 = 1;
/// clear_all 纳入同一事务的路径（相对 workspace）。meta.json 与文件锁不在其中。
const CLEAR_TARGETS: [&str; 11] = [
    "staging",
    "archival",
    "snapshots",
    "knowledge",
    "episodes",
    "relations",
    "workflow/behaviors",
    "workflow/reviews",
    "workflow/transitions.log",
    "context_state.json",
    "checkpoints",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClearTxState {
    Preparing,
    Committed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClearTxManifest {
    format: String,
    version: u32,
    state: ClearTxState,
    entries: Vec<String>,
    created_at: String,
}

fn count_files(path: &Path) -> Result<usize> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Ok(1);
    }
    let mut count = 0;
    for entry in fs::read_dir(path)? {
        count += count_files(&entry?.path())?;
    }
    Ok(count)
}

/// 把已经移入事务备份的路径按相反顺序移回原位。
fn rollback_clear_moves(
    workspace: &Path,
    tx_dir: &Path,
    entries: &[String],
) -> std::io::Result<()> {
    let backup_dir = tx_dir.join("backup");
    for (index, original) in entries.iter().enumerate().rev() {
        let backup = backup_dir.join(format!("b{index}"));
        match fs::symlink_metadata(&backup) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        }
        let destination = workspace.join(original);
        match fs::symlink_metadata(&destination) {
            Ok(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!(
                        "回滚目标 {} 已存在，无法自动恢复事务备份",
                        destination.display()
                    ),
                ));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&backup, &destination)?;
    }
    Ok(())
}

fn load_clear_manifest(tx_dir: &Path) -> Result<Option<ClearTxManifest>> {
    let path = tx_dir.join("manifest.json");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let manifest: ClearTxManifest = serde_json::from_slice(&bytes)
        .map_err(|err| MemoryError::Corrupt(format!("解析 {} 失败: {err}", path.display())))?;
    if manifest.format != CLEAR_TX_FORMAT || manifest.version != CLEAR_TX_VERSION {
        return Err(MemoryError::Corrupt(format!(
            "{} 不是受支持的 clear_all 事务清单",
            path.display()
        )));
    }
    if manifest
        .entries
        .iter()
        .any(|entry| !CLEAR_TARGETS.contains(&entry.as_str()))
    {
        return Err(MemoryError::Corrupt(format!(
            "{} 含有非 clear_all 目标的路径",
            path.display()
        )));
    }
    Ok(Some(manifest))
}

/// 打开 workspace 时恢复中断的 clear_all 事务。
///
/// - `preparing`：尚未提交，把已移走的业务数据全部移回原位；
/// - `committed`：清理已经提交，仅删除事务备份，业务目录保持为空。
fn recover_clear_transactions(workspace: &Path) -> Result<()> {
    let tx_root = workspace.join(CLEAR_TX_DIR);
    let entries = match fs::read_dir(&tx_root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    let mut dirs = Vec::new();
    for entry in entries {
        let entry = entry?;
        // 恢复扫描不能使用 Path::is_dir()：它把权限 / 共享冲突等 metadata 错误
        // 当成“不是目录”并跳过事务。只有明确读到目录类型才入队。
        if entry.file_type()?.is_dir() {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    for tx_dir in dirs {
        // 清单是原子写的；确认 NotFound 才能认定还没移动任何数据。权限 /
        // 共享冲突等元数据错误不能当成“没有清单”，否则会先 open 成功，
        // 下一次可读时却回滚并覆盖其间新写入。
        let manifest = match load_clear_manifest(&tx_dir)? {
            Some(manifest) => manifest,
            None => {
                match fs::remove_dir_all(&tx_dir) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
                continue;
            }
        };
        if manifest.state == ClearTxState::Preparing {
            rollback_clear_moves(workspace, &tx_dir, &manifest.entries).map_err(|err| {
                MemoryError::Io(std::io::Error::other(format!(
                    "恢复未提交的 clear_all 事务 {} 失败: {err}",
                    tx_dir.display()
                )))
            })?;
        }
        // committed 的数据已经不可见；preparing 已完整回滚。备份现在都只是垃圾。
        match fs::remove_dir_all(&tx_dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    let _ = fs::remove_dir(&tx_root);
    Ok(())
}

/// `full_cleanup` 的结果报告。
#[derive(Debug, Clone, Serialize)]
pub struct CleanupReport {
    /// 本次归档统计。
    pub archival: ArchivalStats,
    /// 被清理的过期临时流水文件数（归档失败时为 0）。
    pub expired_staging_removed: usize,
    /// 当前已有归档文件的分类名。
    pub archival_categories: Vec<String>,
    /// 各知识分类的文档数。
    pub knowledge_category_stats: BTreeMap<String, usize>,
    /// 当前事件记忆数量。
    pub episodes: usize,
    /// 上下文窗口信息。
    pub context_info: ContextInfo,
    /// 当前快照数量。
    pub snapshots: usize,
    /// 当前全量记忆检查点数量。
    pub memory_checkpoints: usize,
    /// 当前概念节点数量。
    pub concepts: usize,
    /// 当前关系数量。
    pub relations: usize,
}

/// `MemoryHub::stats` 的总体统计。
#[derive(Debug, Clone, Serialize)]
pub struct HubStats {
    /// workspace 路径。
    pub workspace: String,
    /// 临时流水记录总数（已解析成功的）。
    pub staging_records: usize,
    /// 各归档分类的条目数。
    pub archived_by_category: BTreeMap<String, usize>,
    /// 快照数量。
    pub snapshots: usize,
    /// 知识文档总数。
    pub knowledge_docs: usize,
    /// 各知识分类的文档数。
    pub knowledge_by_category: BTreeMap<String, usize>,
    /// 游戏事件总数。
    pub episodes: usize,
    /// 各作用域的事件数。
    pub episodes_by_scope: BTreeMap<String, usize>,
    /// 行为模式数量。
    pub behaviors: usize,
    /// 上下文窗口信息。
    pub context: ContextInfo,
    /// 当前正在写的临时流水文件（未写入过则为 `None`）。
    pub active_staging_file: Option<String>,
    /// 全量记忆检查点数量。
    pub memory_checkpoints: usize,
    /// 记忆时间线分支数量。
    pub memory_branches: usize,
    /// 当前活动记忆分支。
    pub memory_branch: String,
    /// 知识图谱概念节点数量。
    pub concepts: usize,
    /// 知识图谱关系数量。
    pub relations: usize,
}

/// 分层记忆引擎的统一入口。
pub struct MemoryHub {
    config: Config,
    workspace: PathBuf,
    _lock: WorkspaceLock,
    staging: StagingLog,
    archival: ArchivalStore,
    snapshots: SnapshotStore,
    knowledge: KnowledgeStore,
    episodes: EpisodeStore,
    graph: GraphStore,
    checkpoints: MemoryCheckpointStore,
    decisions: DecisionStore,
    behaviors: BehaviorStore,
    context: ContextWindow,
    /// 恢复 / 清空事务回滚失败后，磁盘状态只能由下一次 open 修复。
    /// 在此之前拒绝所有会改变状态的调用，避免已确认的新写入被延迟回滚删除。
    poisoned: Option<String>,
}

struct LoadedStores {
    staging: StagingLog,
    archival: ArchivalStore,
    snapshots: SnapshotStore,
    knowledge: KnowledgeStore,
    episodes: EpisodeStore,
    graph: GraphStore,
    decisions: DecisionStore,
    behaviors: BehaviorStore,
    context: ContextWindow,
}

impl LoadedStores {
    fn load(config: &Config, workspace: &Path) -> Result<Self> {
        Ok(Self {
            staging: StagingLog::new(workspace, config.staging_roll_hours)?,
            archival: ArchivalStore::new(workspace)?,
            snapshots: SnapshotStore::new(workspace)?,
            knowledge: KnowledgeStore::new(
                workspace,
                config.rag_top_k,
                config.conflict_threshold,
                config.hybrid_vector_weight,
            )?,
            episodes: EpisodeStore::new(workspace)?,
            graph: GraphStore::new(workspace)?,
            decisions: DecisionStore::new(workspace, config.review_high_risk_only)?,
            behaviors: BehaviorStore::new(workspace)?,
            context: ContextWindow::open(
                workspace,
                config.context_max_tokens,
                config.context_eviction_ratio,
            )?,
        })
    }
}

impl MemoryHub {
    /// 使用默认配置打开（或创建）一个普通记忆 workspace。
    ///
    /// 若目录已有 `game/state.json`，返回 [`MemoryError::Config`]；游戏工作区必须由
    /// `GameMemory` 接管，普通 Hub 的清理 / checkpoint / doctor 不理解游戏状态。
    pub fn open(workspace: impl AsRef<Path>) -> Result<Self> {
        Self::with_config(Config::new(workspace.as_ref()))
    }

    /// 使用完整配置打开（或创建）一个 workspace。
    ///
    /// 与 [`Self::open`] 相同，拒绝接管已有 `game/state.json` 的游戏工作区，避免把
    /// Hub 的恢复 / 清空作用于只保存了一半真相的数据。该拒绝发生在修改 Hub 元数据前。
    pub fn with_config(config: Config) -> Result<Self> {
        Self::with_config_inner(config, false)
    }

    /// 仅供同包的 `GameMemory` 打开可能已含游戏状态的 workspace。
    ///
    /// 普通公开构造入口拒绝接管含 `game/state.json` 的目录：Hub 的清理、checkpoint
    /// 与诊断不认识游戏层的回执 / 约束，分开使用两个句柄会绕过 GameMemory 的恢复协议。
    #[cfg(feature = "game")]
    pub(crate) fn with_config_for_game(config: Config) -> Result<Self> {
        Self::with_config_inner(config, true)
    }

    fn with_config_inner(config: Config, allow_game_workspace: bool) -> Result<Self> {
        config.validate()?;
        let workspace = config.workspace.clone();
        fs::create_dir_all(&workspace)?;
        let lock = WorkspaceLock::acquire(&workspace)?;
        if !allow_game_workspace && workspace.join("game").join("state.json").try_exists()? {
            return Err(MemoryError::Config(
                "该 workspace 已包含游戏层状态（game/state.json）；普通 MemoryHub 不会接管或清理游戏数据，请用 GameMemory 打开它"
                    .into(),
            ));
        }

        let meta_path = workspace.join("meta.json");
        let mut meta_to_upgrade: Option<Value> = None;
        match fs::read(&meta_path) {
            Ok(bytes) => {
                let meta: Value = serde_json::from_slice(&bytes).map_err(|err| {
                    MemoryError::Corrupt(format!("解析 {} 失败: {err}", meta_path.display()))
                })?;
                if meta.get("format").and_then(Value::as_str) != Some(FORMAT_NAME) {
                    return Err(MemoryError::Corrupt(format!(
                        "{} 的 format 不是 {FORMAT_NAME}",
                        meta_path.display()
                    )));
                }
                let version = meta
                    .get("schema_version")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        MemoryError::Corrupt(format!(
                            "{} 缺少合法的整数 schema_version",
                            meta_path.display()
                        ))
                    })?;
                if version > SCHEMA_VERSION {
                    return Err(MemoryError::UnsupportedFormat(format!(
                        "{} 的 schema_version={version} 高于当前支持的 {SCHEMA_VERSION}",
                        meta_path.display()
                    )));
                }
                if version < SCHEMA_VERSION {
                    meta_to_upgrade = Some(meta);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                util::write_json_atomic(
                    &meta_path,
                    &json!({
                        "format": FORMAT_NAME,
                        "schema_version": SCHEMA_VERSION,
                        "created_at": util::now_timestamp(),
                    }),
                )?;
            }
            Err(err) => return Err(err.into()),
        }

        // 必须在加载各 Store 之前完成中断的恢复 / clear_all 事务。
        checkpoint::recover_restore_transactions(&workspace)?;
        recover_clear_transactions(&workspace)?;

        let loaded = LoadedStores::load(&config, &workspace)?;
        let checkpoints = MemoryCheckpointStore::new(&workspace)?;
        if let Some(mut meta) = meta_to_upgrade {
            // 所有 Store 成功加载后才升级标记；写入失败则本次打开失败且旧标记保持不变。
            meta["schema_version"] = json!(SCHEMA_VERSION);
            util::write_json_atomic(&meta_path, &meta)?;
        }

        Ok(Self {
            config,
            workspace,
            _lock: lock,
            staging: loaded.staging,
            archival: loaded.archival,
            snapshots: loaded.snapshots,
            knowledge: loaded.knowledge,
            episodes: loaded.episodes,
            graph: loaded.graph,
            checkpoints,
            decisions: loaded.decisions,
            behaviors: loaded.behaviors,
            context: loaded.context,
            poisoned: None,
        })
    }

    /// 当前配置。
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// workspace 根路径。
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// 因恢复 / 清空事务未能回滚而隔离时返回原因；此时必须 drop 后重新 open。
    pub fn poisoned_reason(&self) -> Option<&str> {
        self.poisoned.as_deref()
    }

    pub(crate) fn ensure_usable(&self) -> Result<()> {
        if let Some(reason) = &self.poisoned {
            return Err(MemoryError::Io(std::io::Error::other(format!(
                "MemoryHub 因未完成的恢复事务被隔离：{reason}；请 drop 后重新 open 再继续"
            ))));
        }
        Ok(())
    }

    #[cfg(test)]
    #[cfg(feature = "game")]
    pub(crate) fn poison_for_test(&mut self, reason: &str) {
        self.poisoned = Some(reason.to_string());
    }

    fn poison(&mut self, message: String) -> MemoryError {
        self.poisoned = Some(message.clone());
        MemoryError::Io(std::io::Error::other(message))
    }

    // ------------------------------------------------------------------
    // 第一层：临时流水
    // ------------------------------------------------------------------

    /// 追加一条临时流水，并（与原型一致）把它写入上下文窗口。
    ///
    /// 风险 / 验证状态的默认值按类型确定：`error` 默认 `fail` / `medium`，
    /// 其余类型默认 `pending` / `low`；可在 `opts` 里覆盖。
    pub fn stage(
        &mut self,
        coarse_type: CoarseType,
        content: &str,
        opts: StageOptions,
    ) -> Result<StagingRecord> {
        self.ensure_usable()?;
        let StageOptions {
            source,
            verify_status,
            risk_level,
            metadata,
            context_importance,
        } = opts;
        if let Some(importance) = context_importance {
            crate::lifecycle::validate_importance(importance)?;
        }
        let (default_verify, default_risk) = match coarse_type {
            CoarseType::Error => (VerifyStatus::Fail, RiskLevel::Medium),
            _ => (VerifyStatus::Pending, RiskLevel::Low),
        };
        let verify = verify_status.unwrap_or(default_verify);
        let risk = risk_level.unwrap_or(default_risk);
        let record = self
            .staging
            .append(content, coarse_type, &source, verify, risk, metadata)?;
        if let Err(context_err) = self.context.add_with_importance(
            &format!("[{}] {}", coarse_type.context_label(), content),
            &source,
            context_importance.unwrap_or(DEFAULT_MEMORY_IMPORTANCE),
        ) {
            // 两个文件无法组成一个真正的原子事务；在 context 保存失败时撤销刚写的流水行，
            // 让调用方看到的 Err 不会留下一条以后会被再次重试的“幽灵记录”。
            return match self.staging.rollback_last() {
                Ok(()) => Err(context_err),
                Err(rollback_err) => Err(MemoryError::Io(std::io::Error::other(format!(
                    "上下文写入失败（{context_err}），且回滚临时流水失败（{rollback_err}）"
                )))),
            };
        }
        Ok(record)
    }

    /// 追加一条动作流水。
    pub fn stage_action(&mut self, content: &str, opts: StageOptions) -> Result<StagingRecord> {
        self.ensure_usable()?;
        self.stage(CoarseType::Action, content, opts)
    }

    /// 追加一条决策流水。
    pub fn stage_decision(&mut self, content: &str, opts: StageOptions) -> Result<StagingRecord> {
        self.ensure_usable()?;
        self.stage(CoarseType::Decision, content, opts)
    }

    /// 追加一条错误流水（默认 `verify_status = fail`、`risk_level = medium`）。
    pub fn stage_error(&mut self, content: &str, opts: StageOptions) -> Result<StagingRecord> {
        self.ensure_usable()?;
        self.stage(CoarseType::Error, content, opts)
    }

    /// 追加一条截图摘要流水。
    pub fn stage_screenshot(&mut self, content: &str, opts: StageOptions) -> Result<StagingRecord> {
        self.ensure_usable()?;
        self.stage(CoarseType::Screenshot, content, opts)
    }

    /// 追加一条推理过程流水。
    pub fn stage_reasoning(&mut self, content: &str, opts: StageOptions) -> Result<StagingRecord> {
        self.ensure_usable()?;
        self.stage(CoarseType::Reasoning, content, opts)
    }

    /// 追加一条状态流水。
    pub fn stage_state(&mut self, content: &str, opts: StageOptions) -> Result<StagingRecord> {
        self.ensure_usable()?;
        self.stage(CoarseType::State, content, opts)
    }

    /// 读取全部临时流水（跳过坏行）。
    pub fn read_all_staging(&self) -> Result<Vec<StagingRecord>> {
        self.staging.read_all()
    }

    /// 扫描全部临时流水，同时拿到坏行信息。
    pub fn scan_staging(&self) -> Result<StagingScan> {
        self.staging.scan()
    }

    // ------------------------------------------------------------------
    // 第二层：分类归档
    // ------------------------------------------------------------------

    /// 处理临时流水：`category = None` 时按粗分类自动路由，否则全部写入指定分类。
    pub fn process_archival(&mut self, category: Option<ArchiveCategory>) -> Result<ArchivalStats> {
        self.ensure_usable()?;
        self.archival.process_staging(&self.staging, category)
    }

    /// 手动把一条流水记录归档到指定分类。
    pub fn archive_to_category(
        &mut self,
        category: ArchiveCategory,
        record: &StagingRecord,
    ) -> Result<bool> {
        self.ensure_usable()?;
        self.archival.archive_entry(category, record)
    }

    /// 统计归档条目数（不含 `START_MARKER`）；`None` 统计全部。
    pub fn get_archived_count(&self, category: Option<ArchiveCategory>) -> Result<usize> {
        self.archival.get_archived_count(category)
    }

    /// 列出已有归档文件的分类名。
    pub fn list_archival_categories(&self) -> Result<Vec<String>> {
        self.archival.list_categories()
    }

    // ------------------------------------------------------------------
    // 第三层：快照
    // ------------------------------------------------------------------

    /// 创建全量状态快照。
    ///
    /// - `state = None` 时只记录当前上下文的统计信息；
    /// - `include_context = true` 时把当前上下文窗口原文一并存入快照；
    /// - `state` 必须是 JSON 对象。
    pub fn create_snapshot(
        &mut self,
        name: &str,
        state: Option<Value>,
        include_context: bool,
        metadata: Option<Value>,
    ) -> Result<SnapshotMeta> {
        self.ensure_usable()?;
        let state = state.unwrap_or_else(|| {
            json!({
                "context_tokens": self.context.current_tokens(),
                "context_entries": self.context.entry_count(),
            })
        });
        let context = if include_context {
            Some(SnapshotContext::State(self.context.state()))
        } else {
            None
        };
        self.snapshots.create(name, &state, context, metadata)
    }

    /// 按 ID / 名称 / ID 前缀恢复快照，返回快照里的 `state`。
    ///
    /// 若快照保存了上下文，会同时精确恢复上下文窗口；找不到返回 `Ok(None)`。
    pub fn restore_snapshot(&mut self, id_or_name: &str) -> Result<Option<Value>> {
        self.ensure_usable()?;
        let Some(snapshot) = self.snapshots.load(id_or_name)? else {
            return Ok(None);
        };
        if let Some(context) = snapshot.context.clone() {
            match context {
                SnapshotContext::State(state) => self.context.restore_state(state)?,
                SnapshotContext::LegacyText(text) => self.context.restore_legacy_text(&text)?,
            }
        }
        Ok(Some(snapshot.state))
    }

    /// 按 ID / 名称读取完整快照（包括 context / metadata）。
    pub fn load_snapshot(&self, id_or_name: &str) -> Result<Option<Snapshot>> {
        self.snapshots.load(id_or_name)
    }

    /// 列出所有快照元信息（从旧到新）。
    pub fn list_snapshots(&self) -> Result<Vec<SnapshotMeta>> {
        self.snapshots.list()
    }

    /// 按精确 snapshot_id 删除快照。
    pub fn delete_snapshot(&mut self, snapshot_id: &str) -> Result<bool> {
        self.ensure_usable()?;
        self.snapshots.delete(snapshot_id)
    }

    // ------------------------------------------------------------------
    // 全量记忆检查点与时间线分支
    // ------------------------------------------------------------------

    /// 保存全部业务记忆层的检查点，而不是只保存上下文或某个业务对象。
    ///
    /// 包含 staging、archival、普通 snapshots、knowledge、episodes、行为 / 决策工作流和
    /// `context_state.json`；不包含检查点本身、元数据、锁和事务目录。检查点不可变，名称可重复。
    pub fn create_memory_checkpoint(
        &mut self,
        name: &str,
        message: Option<&str>,
    ) -> Result<MemoryCheckpoint> {
        self.ensure_usable()?;
        self.staging.close()?;
        self.checkpoints.create(&self.workspace, name, message)
    }

    /// 列出全部有效检查点（按创建序号升序）。
    pub fn list_memory_checkpoints(&self) -> Vec<MemoryCheckpoint> {
        self.checkpoints.list()
    }

    /// 按精确检查点 ID 或精确名称查找；同名取序号最新的检查点。
    pub fn get_memory_checkpoint(&self, id_or_name: &str) -> Option<MemoryCheckpoint> {
        self.checkpoints.get(id_or_name)
    }

    /// 列出时间线分支及其头指针。
    pub fn list_memory_branches(&self) -> Vec<MemoryBranch> {
        self.checkpoints.branches()
    }

    /// 当前活动的记忆时间线分支名。
    pub fn current_memory_branch(&self) -> &str {
        self.checkpoints.active_branch()
    }

    /// 删除精确检查点 ID；仍被分支头或其它检查点父链引用时拒绝删除。
    pub fn delete_memory_checkpoint(&mut self, checkpoint_id: &str) -> Result<bool> {
        self.ensure_usable()?;
        self.checkpoints.delete(checkpoint_id)
    }

    /// 从检查点恢复全部业务记忆层，并重建内存索引。
    ///
    /// 默认先自动保存当前状态（`save_current=true`），再校验检查点每个文件的大小与 SHA-256，
    /// 把旧业务路径移入备份、安装新状态、构建全部新 Store，最后写提交标记。任一步失败都会
    /// 恢复旧文件、旧分支注册表和原内存视图。`branch=None` 回到目标所属分支 / 检查点；
    /// `branch=Some(new_name)` 从目标状态创建并切到新分支，原分支的检查点保持不动。
    pub fn restore_memory_checkpoint(
        &mut self,
        checkpoint_id_or_name: &str,
        options: MemoryRestoreOptions,
    ) -> Result<MemoryRestoreReport> {
        self.ensure_usable()?;
        let target = self.checkpoints.get(checkpoint_id_or_name).ok_or_else(|| {
            MemoryError::NotFound(format!("记忆检查点不存在: {checkpoint_id_or_name}"))
        })?;
        // 先验证目标分支计划，避免无效分支名触发不必要的自动保护检查点。
        self.checkpoints
            .plan_restore(&target, options.branch.as_deref())?;
        let previous_branch = self.checkpoints.active_branch().to_string();
        self.staging.close()?;
        let safety_checkpoint = if options.save_current {
            Some(self.checkpoints.create(
                &self.workspace,
                &format!("before-restore-{}", target.name),
                Some("自动保护：恢复全量记忆检查点之前的当前状态"),
            )?)
        } else {
            None
        };
        let planned = self
            .checkpoints
            .plan_restore(&target, options.branch.as_deref())?;
        let manifest = self
            .checkpoints
            .manifest(&target.checkpoint_id)
            .cloned()
            .ok_or_else(|| {
                MemoryError::Corrupt(format!("检查点 {} 的 manifest 丢失", target.checkpoint_id))
            })?;
        let mut transaction = checkpoint::prepare_restore_transaction(
            &self.workspace,
            &target.checkpoint_id,
            &manifest,
        )?;
        if let Err(err) = transaction.install_restored_state(&self.workspace) {
            if transaction.rollback_failed() {
                self.poisoned = Some(format!(
                    "恢复检查点 {} 失败且回滚未完成：{err}",
                    target.checkpoint_id
                ));
            }
            return Err(err);
        }
        let loaded = match LoadedStores::load(&self.config, &self.workspace) {
            Ok(loaded) => loaded,
            Err(err) => {
                return Err(match transaction.rollback_restored_state(&self.workspace) {
                    Ok(()) => err,
                    Err(rollback_err) => {
                        let message = format!(
                            "恢复后构建 Store 失败（{err}），回滚也失败（{rollback_err}）；下次打开 workspace 会继续恢复事务"
                        );
                        self.poisoned = Some(message.clone());
                        MemoryError::Io(std::io::Error::other(message))
                    }
                });
            }
        };
        if let Err(err) = self.checkpoints.write_planned_registry(&planned) {
            // 新 Store 的 staging 可能持有恢复后文件的打开句柄；Windows 回滚前必须先释放。
            drop(loaded);
            return Err(match transaction.rollback_restored_state(&self.workspace) {
                Ok(()) => err,
                Err(rollback_err) => {
                    let message = format!(
                        "写入恢复后的分支注册表失败（{err}），回滚也失败（{rollback_err}）；下次打开 workspace 会继续恢复事务"
                    );
                    self.poisoned = Some(message.clone());
                    MemoryError::Io(std::io::Error::other(message))
                }
            });
        }
        if let Err(err) = transaction.mark_committed() {
            drop(loaded);
            return Err(match transaction.rollback_restored_state(&self.workspace) {
                Ok(()) => err,
                Err(rollback_err) => {
                    let message = format!(
                        "写恢复事务提交标记失败（{err}），回滚也失败（{rollback_err}）；下次打开 workspace 会继续恢复事务"
                    );
                    self.poisoned = Some(message.clone());
                    MemoryError::Io(std::io::Error::other(message))
                }
            });
        }
        self.checkpoints.replace_registry(planned);
        self.staging = loaded.staging;
        self.archival = loaded.archival;
        self.snapshots = loaded.snapshots;
        self.knowledge = loaded.knowledge;
        self.episodes = loaded.episodes;
        self.graph = loaded.graph;
        self.decisions = loaded.decisions;
        self.behaviors = loaded.behaviors;
        self.context = loaded.context;
        transaction.cleanup_after_commit();
        Ok(MemoryRestoreReport {
            checkpoint_id: target.checkpoint_id,
            previous_branch,
            branch: self.checkpoints.active_branch().to_string(),
            safety_checkpoint,
            files_restored: manifest.files.len(),
            bytes_restored: manifest.checkpoint.total_bytes,
        })
    }

    // ------------------------------------------------------------------
    // 知识库 + 检索
    // ------------------------------------------------------------------

    /// 写入一条知识（带冲突闸门，见 [`KnowledgeStore::remember`]）。
    pub fn remember(&mut self, request: RememberRequest) -> Result<RememberResult> {
        self.ensure_usable()?;
        self.knowledge.remember(request)
    }

    /// 游戏层缓冲写入前的只读预检，不改变任何状态。
    #[cfg(feature = "game")]
    pub(crate) fn preflight_remember(&self, request: &RememberRequest) -> Result<()> {
        self.knowledge.validate_remember_for_game(request)
    }

    /// 游戏层缓冲 Episode 前的只读预检，不改变任何状态。
    #[cfg(feature = "game")]
    pub(crate) fn preflight_episode(&self, request: &EpisodeRequest) -> Result<()> {
        self.episodes.validate_for_record(request)
    }

    /// 检索知识。
    pub fn search(&self, query: &str, options: &SearchOptions) -> Result<Vec<SearchHit>> {
        self.knowledge.search(query, options)
    }

    /// 便捷检索（与原型 `rag_search(query, top_k, category, mode)` 对应）。
    pub fn rag_search(
        &self,
        query: &str,
        top_k: Option<usize>,
        category: Option<&str>,
        mode: SearchMode,
    ) -> Result<Vec<SearchHit>> {
        let mut options = SearchOptions::default().mode(mode);
        if let Some(top_k) = top_k {
            options = options.top_k(top_k);
        }
        if let Some(category) = category {
            options = options.category(category);
        }
        self.search(query, &options)
    }

    /// 按 ID 获取一条知识。
    pub fn get_knowledge(&self, doc_id: &str) -> Option<&KnowledgeDoc> {
        self.knowledge.get(doc_id)
    }

    /// 列出知识（可按分类过滤）。
    pub fn list_knowledge(&self, category: Option<&str>) -> Vec<KnowledgeDoc> {
        self.knowledge.list(category)
    }

    /// 列出某读取视角内可见的知识（作用域与事实 / 信念持有者联合过滤）。
    ///
    /// `view` 是调用方声明的查询范围，不是访问控制；库没有调用者身份。
    pub fn list_knowledge_in_view(
        &self,
        category: Option<&str>,
        view: &KnowledgeView,
    ) -> Result<Vec<KnowledgeDoc>> {
        self.knowledge.list_in_view(category, view)
    }

    /// 列出某读取视角内、在给定游戏时间点有效的知识（有效期两端均含）。
    pub fn list_knowledge_in_view_at(
        &self,
        category: Option<&str>,
        view: &KnowledgeView,
        game_time: i64,
    ) -> Result<Vec<KnowledgeDoc>> {
        self.knowledge.list_in_view_at(category, view, game_time)
    }

    /// 确认一条知识（`verified = true`、`provenance = user`、`source = user-confirmed`）。
    pub fn confirm_knowledge(&mut self, doc_id: &str) -> Result<KnowledgeDoc> {
        self.ensure_usable()?;
        self.knowledge.confirm(doc_id)
    }

    /// 更新一条已有知识的元数据；正文不变。字段语义见 [`KnowledgeUpdate`]。
    pub fn update_knowledge_metadata(
        &mut self,
        doc_id: &str,
        update: KnowledgeUpdate,
    ) -> Result<KnowledgeDoc> {
        self.ensure_usable()?;
        self.knowledge.update_metadata(doc_id, update)
    }

    /// 再次接触 / 使用一条知识：重要度升一级（最高 5）、强化次数 +1、刷新游戏时间锚点；
    /// 已软归档的条目重新激活。时间不能逆着原锚点回退。
    pub fn reinforce_knowledge(&mut self, doc_id: &str, game_time: i64) -> Result<KnowledgeDoc> {
        self.ensure_usable()?;
        self.knowledge.reinforce(doc_id, game_time)
    }

    /// 删除一条知识；返回是否确实删除了。
    pub fn remove_knowledge(&mut self, doc_id: &str) -> Result<bool> {
        self.ensure_usable()?;
        self.knowledge.remove(doc_id)
    }

    /// 各知识分类的文档数。
    pub fn knowledge_stats(&self) -> BTreeMap<String, usize> {
        self.knowledge.category_stats()
    }

    // ------------------------------------------------------------------
    // 概念关系图与多跳知识联想
    // ------------------------------------------------------------------

    /// 创建或完整替换一个概念节点。
    pub fn upsert_concept(&mut self, request: ConceptRequest) -> Result<Concept> {
        self.ensure_usable()?;
        self.graph.upsert_concept(request)
    }

    /// 按 ID 获取概念。
    pub fn get_concept(&self, concept_id: &str) -> Option<&Concept> {
        self.graph.get_concept(concept_id)
    }

    /// 列出全部概念，按 ID 排序。
    pub fn list_concepts(&self) -> Vec<Concept> {
        self.graph.list_concepts()
    }

    /// 删除概念并级联删除所有引用它的关系；知识卡片上的概念引用保留为不可达字符串。
    pub fn remove_concept(&mut self, concept_id: &str) -> Result<bool> {
        self.ensure_usable()?;
        self.graph.remove_concept(concept_id)
    }

    /// 新增关系，或更新同一 `(from, kind, to)` 三元组的权重 / 备注。
    pub fn relate_concepts(&mut self, request: RelationRequest) -> Result<Relation> {
        self.ensure_usable()?;
        self.graph.relate(request)
    }

    /// 按精确 relation_id 删除关系。
    pub fn unrelate(&mut self, relation_id: &str) -> Result<bool> {
        self.ensure_usable()?;
        self.graph.unrelate(relation_id)
    }

    /// 列出全部关系，按 relation_id 排序。
    pub fn list_relations(&self) -> Vec<Relation> {
        self.graph.list_relations()
    }

    /// 从查询文本（匹配概念名 / 别名 / 描述）或显式种子出发，沿关系做有界多跳联想。
    ///
    /// 概念图本身是全局的；最终知识按可选 `KnowledgeView`、`as_of` 与 `include_archived`
    /// 过滤。每条知识分数取其引用且已到达概念的最高路径分数，结果按分数降序、ID 升序。
    pub fn associate(
        &self,
        query: &str,
        options: &AssociationOptions,
    ) -> Result<AssociationResult> {
        let graph = self.graph.associate(query, options)?;
        let mut knowledge = Vec::new();
        for doc in self.knowledge.list(None) {
            if !options.include_archived && doc.status != LifecycleStatus::Active {
                continue;
            }
            if options
                .as_of
                .is_some_and(|game_time| !doc.is_valid_at(game_time))
            {
                continue;
            }
            if options
                .view
                .as_ref()
                .is_some_and(|view| !view.matches(&doc))
            {
                continue;
            }
            let mut matched: Vec<(String, f64)> = doc
                .concepts
                .iter()
                .filter_map(|concept_id| {
                    graph
                        .concepts
                        .iter()
                        .find(|hit| hit.concept.concept_id == *concept_id)
                        .map(|hit| (concept_id.clone(), hit.score))
                })
                .collect();
            if matched.is_empty() {
                continue;
            }
            matched.sort_by(|left, right| {
                right
                    .1
                    .total_cmp(&left.1)
                    .then_with(|| left.0.cmp(&right.0))
            });
            let score = matched[0].1;
            knowledge.push(AssociatedKnowledge {
                doc,
                score,
                matched_concepts: matched.into_iter().map(|(id, _)| id).collect(),
            });
        }
        knowledge.sort_by(|left, right| {
            right
                .score
                .total_cmp(&left.score)
                .then_with(|| left.doc.doc_id.cmp(&right.doc.doc_id))
        });
        knowledge.truncate(options.top_k);
        Ok(AssociationResult {
            query: graph.query,
            seed_concepts: graph.seed_concepts,
            concepts: graph.concepts,
            knowledge,
        })
    }

    // ------------------------------------------------------------------
    // 游戏事件记忆（Episode）
    // ------------------------------------------------------------------

    /// 记录一条带游戏时间、作用域与参与者的事件；原子写盘成功后才进入内存索引。
    pub fn record_episode(&mut self, request: EpisodeRequest) -> Result<Episode> {
        self.ensure_usable()?;
        self.episodes.record(request)
    }

    /// 按 ID 获取一条事件。
    pub fn get_episode(&self, episode_id: &str) -> Option<&Episode> {
        self.episodes.get(episode_id)
    }

    /// 列出事件（可按作用域限定），按游戏时间升序。
    pub fn list_episodes(&self, scope: Option<&str>) -> Vec<Episode> {
        self.episodes.list(scope)
    }

    /// 再次经历 / 使用一条事件：重要度升一级（最高 5）、强化次数 +1、刷新游戏时间锚点；
    /// 已软归档的事件重新激活。时间不能逆着原锚点回退。
    pub fn reinforce_episode(&mut self, episode_id: &str, game_time: i64) -> Result<Episode> {
        self.ensure_usable()?;
        self.episodes.reinforce(episode_id, game_time)
    }

    /// 按游戏时间、角色、地点、类型、重要度过滤并对事件摘要做 BM25 检索。
    pub fn search_episodes(
        &self,
        query: &str,
        options: &EpisodeSearchOptions,
    ) -> Result<Vec<EpisodeHit>> {
        self.episodes.search(query, options)
    }

    /// 游戏世界召回专用：一次扫描返回多个作用域各自的原始相关性排序。
    /// 只返回 ID 与分数，是否按角色加权、克隆完整 Episode 由调用方决定。
    #[cfg(feature = "game")]
    pub(crate) fn search_episodes_ranked_in_scopes(
        &self,
        query: &str,
        options: &EpisodeSearchOptions,
        scopes: &[String],
    ) -> Result<Vec<crate::episode::RankedEpisode>> {
        self.episodes
            .search_ranked_in_scopes(query, options, scopes)
    }

    /// 删除一条事件并同步移除索引；返回是否确实删除了。
    pub fn remove_episode(&mut self, episode_id: &str) -> Result<bool> {
        self.ensure_usable()?;
        self.episodes.remove(episode_id)
    }

    /// 事件总数。
    pub fn episode_count(&self) -> usize {
        self.episodes.len()
    }

    /// 各作用域的事件数。
    pub fn episode_stats(&self) -> BTreeMap<String, usize> {
        self.episodes.scope_stats()
    }

    /// 显式执行一次重要度生命周期清理：归档已过期知识，以及长期未强化并衰减到阈值的
    /// 低重要度知识 / Episode。只软归档、不删除，pinned 条目跳过；默认检索不再返回 Archived，
    /// 可用 `include_archived(true)` 查看。调用前请使用显式策略参数，库不会自动按真实时间调度。
    pub fn apply_memory_lifecycle(
        &mut self,
        game_time: i64,
        policy: LifecyclePolicy,
    ) -> Result<LifecycleReport> {
        self.ensure_usable()?;
        policy.validate()?;
        let skipped_pinned_knowledge = self
            .knowledge
            .list(None)
            .iter()
            .filter(|doc| doc.status == LifecycleStatus::Active && doc.pinned)
            .count();
        let skipped_pinned_episodes = self
            .episodes
            .list(None)
            .iter()
            .filter(|episode| episode.status == LifecycleStatus::Active && episode.pinned)
            .count();
        let archived_knowledge = self.knowledge.apply_lifecycle(game_time, &policy)?;
        let archived_episodes = self.episodes.apply_lifecycle(game_time, &policy)?;
        let active_knowledge = self
            .knowledge
            .list(None)
            .iter()
            .filter(|doc| doc.status == LifecycleStatus::Active)
            .count();
        let active_episodes = self
            .episodes
            .list(None)
            .iter()
            .filter(|episode| episode.status == LifecycleStatus::Active)
            .count();
        Ok(LifecycleReport {
            game_time,
            archived_knowledge,
            archived_episodes,
            skipped_pinned_knowledge,
            skipped_pinned_episodes,
            active_knowledge,
            active_episodes,
        })
    }

    /// 把事件巩固为一条知识，并把事件 ID 写入证据链。
    ///
    /// 正文与元数据仍完全遵守 [`MemoryHub::remember`] 的冲突 / 确认规则；本方法只额外
    /// 保证 `Evidence { kind: "episode", reference: episode_id, at: recorded_at }` 被记录。
    /// 若同一正文已存在而 `remember` 返回 `unchanged`，仍会通过元数据更新补齐这条证据
    /// （可能使该条知识的 `revision + 1`）。多个事件可依次巩固到同一知识条目，证据累积。
    pub fn remember_from_episode(
        &mut self,
        episode_id: &str,
        mut request: RememberRequest,
    ) -> Result<RememberResult> {
        self.ensure_usable()?;
        let episode = self
            .episodes
            .get(episode_id)
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("事件 `{episode_id}` 不存在")))?;
        if !request
            .evidence
            .iter()
            .any(|evidence| evidence.kind == "episode" && evidence.reference == episode_id)
        {
            request.evidence.push(episode.evidence());
        }
        let mut result = self.remember(request)?;
        if result.status == RememberStatus::Unchanged {
            let doc = result.doc.clone().ok_or_else(|| {
                MemoryError::Corrupt("unchanged 结果缺少已有知识文档".to_string())
            })?;
            let already_linked = doc
                .evidence
                .iter()
                .any(|evidence| evidence.kind == "episode" && evidence.reference == episode_id);
            if !already_linked {
                let mut evidence = doc.evidence.clone();
                evidence.push(episode.evidence());
                result.doc = Some(self.update_knowledge_metadata(
                    &doc.doc_id,
                    KnowledgeUpdate::new().evidence(evidence),
                )?);
            }
        }
        Ok(result)
    }

    /// 按显式策略批量把重要 Episode 巩固为知识；正文就是 Episode 摘要，不生成新事实。
    ///
    /// 成功写入时沿用 `remember` 的验证 / 冲突规则并通过证据链关联 Episode；相同正文会复用
    /// 既有知识并补上证据，已有任意 Episode 证据的条目跳过，所以重复调用 / 重启后不会重复创建。
    /// 相似冲突只报告 `needs_confirmation`，不会传 `confirm=true`。成功关联即持久化在知识证据中，
    /// 不引入额外账本；单次可能部分成功，I/O 失败后重试会跳过已经关联的条目。
    pub fn consolidate_episodes(
        &mut self,
        policy: &ConsolidationPolicy,
    ) -> Result<ConsolidationReport> {
        self.ensure_usable()?;
        policy.validate()?;
        let episodes = self.episodes.list(None);
        let allowed_kinds: HashSet<String> = policy
            .episode_kinds
            .iter()
            .map(|kind| text::canonical_text(kind))
            .collect();
        let linked: HashSet<String> = self
            .knowledge
            .list(None)
            .into_iter()
            .flat_map(|doc| {
                doc.evidence
                    .into_iter()
                    .filter(|evidence| evidence.kind == "episode")
                    .map(|evidence| evidence.reference)
            })
            .collect();
        let mut report = ConsolidationReport {
            scanned_episodes: episodes.len(),
            skipped_archived: 0,
            skipped_by_policy: 0,
            already_linked: 0,
            deferred_by_limit: 0,
            created: 0,
            linked_existing: 0,
            updated: 0,
            needs_confirmation: 0,
            items: Vec::new(),
        };
        for episode in episodes {
            if !policy.include_archived && episode.status != LifecycleStatus::Active {
                report.skipped_archived += 1;
                continue;
            }
            let kind_matches = allowed_kinds.is_empty()
                || allowed_kinds.contains(&text::canonical_text(&episode.kind));
            let in_range = policy
                .from_game_time
                .is_none_or(|from| episode.game_time >= from)
                && policy.to_game_time.is_none_or(|to| episode.game_time <= to);
            if episode.importance < policy.min_importance || !kind_matches || !in_range {
                report.skipped_by_policy += 1;
                continue;
            }
            if linked.contains(&episode.episode_id) {
                report.already_linked += 1;
                continue;
            }
            if report.items.len() >= policy.max_items {
                report.deferred_by_limit += 1;
                continue;
            }
            let scope = policy
                .scope
                .as_deref()
                .unwrap_or(&episode.scope)
                .trim()
                .to_string();
            let mut request = RememberRequest::new(episode.summary.clone(), policy.category.trim())
                .scope(scope)
                .importance(episode.importance)
                .pinned(episode.pinned)
                .last_reinforced_at(episode.last_reinforced_at.unwrap_or(episode.game_time))
                .source(format!("episode:{}", episode.episode_id));
            for tag in episode.tags.clone() {
                request = request.tag(tag);
            }
            let result = self.remember_from_episode(&episode.episode_id, request)?;
            if result.status != RememberStatus::NeedsConfirmation {
                let linked_now = result.doc.as_ref().is_some_and(|doc| {
                    doc.evidence.iter().any(|evidence| {
                        evidence.kind == "episode" && evidence.reference == episode.episode_id
                    })
                });
                if !linked_now {
                    return Err(MemoryError::Corrupt(format!(
                        "Episode {} 巩固结果缺少 episode 证据引用",
                        episode.episode_id
                    )));
                }
            }
            let item = ConsolidationItem::from_remember(
                episode.episode_id,
                result.status,
                result.doc.map(|doc| doc.doc_id),
                result.similarity,
                result.conflict_reason,
            );
            match item.outcome {
                ConsolidationOutcome::Created => report.created += 1,
                ConsolidationOutcome::LinkedExisting => report.linked_existing += 1,
                ConsolidationOutcome::Updated => report.updated += 1,
                ConsolidationOutcome::NeedsConfirmation => report.needs_confirmation += 1,
            }
            report.items.push(item);
        }
        Ok(report)
    }

    // ------------------------------------------------------------------
    // 决策审查 + 行为三态
    // ------------------------------------------------------------------

    /// 评估并落盘一条决策审查记录。
    pub fn review_decision(&mut self, request: DecisionRequest) -> Result<DecisionReview> {
        self.ensure_usable()?;
        self.decisions.review(request)
    }

    /// 当前配置下某风险等级是否需要进入正反合审查。
    pub fn should_review(&self, risk_level: RiskLevel) -> bool {
        self.decisions.should_review(risk_level)
    }

    /// 注册 / 更新一个行为模式。
    pub fn register_behavior(
        &mut self,
        behavior_id: &str,
        pattern: &str,
        description: &str,
        status: BehaviorStatus,
    ) -> Result<Behavior> {
        self.ensure_usable()?;
        self.behaviors
            .register(behavior_id, pattern, description, status)
    }

    /// 将行为标记为 `in_progress`。
    pub fn activate_behavior(&mut self, behavior_id: &str) -> Result<bool> {
        self.ensure_usable()?;
        self.behaviors.activate(behavior_id)
    }

    /// 将行为标记为 `done`。
    pub fn complete_behavior(&mut self, behavior_id: &str) -> Result<bool> {
        self.ensure_usable()?;
        self.behaviors.complete(behavior_id)
    }

    /// 将行为标记为 `retired`。
    pub fn retire_behavior(&mut self, behavior_id: &str) -> Result<bool> {
        self.ensure_usable()?;
        self.behaviors.retire(behavior_id)
    }

    /// 获取一个行为模式。
    pub fn get_behavior(&self, behavior_id: &str) -> Option<&Behavior> {
        self.behaviors.get(behavior_id)
    }

    /// 列出行为模式（可按状态过滤）。
    pub fn list_behaviors(&self, status: Option<BehaviorStatus>) -> Vec<Behavior> {
        self.behaviors.list(status)
    }

    // ------------------------------------------------------------------
    // 上下文窗口
    // ------------------------------------------------------------------

    /// 往上下文窗口追加一条内容；`text` 为空返回 `Ok(false)`。
    pub fn add_to_context(&mut self, text: &str, source: &str) -> Result<bool> {
        self.ensure_usable()?;
        self.context.add(text, source)
    }

    /// 以指定保留优先级（`1..=5`）追加上下文；淘汰时先移除低重要度，同重要度先移除最旧。
    /// 新条目若因优先级最低在本次淘汰中立即出局，返回 `Ok(false)` 且不留下副作用。
    pub fn add_to_context_with_importance(
        &mut self,
        text: &str,
        source: &str,
        importance: u8,
    ) -> Result<bool> {
        self.ensure_usable()?;
        self.context.add_with_importance(text, source, importance)
    }

    /// 上下文窗口摘要信息。
    pub fn context_info(&self) -> ContextInfo {
        self.context.info()
    }

    /// 当前上下文窗口渲染后的文本。
    pub fn context_text(&self) -> String {
        self.context.render()
    }

    /// 清除上下文窗口，返回被清掉的 token 数。
    ///
    /// `create_snapshot = None` 时遵循配置 `snapshot_on_context_clear`。
    pub fn clear_context(&mut self, create_snapshot: Option<bool>) -> Result<usize> {
        self.ensure_usable()?;
        let should_snapshot = create_snapshot.unwrap_or(self.config.snapshot_on_context_clear);
        let created = if should_snapshot {
            let state = json!({
                "context_tokens": self.context.current_tokens(),
                "context_entries": self.context.entry_count(),
            });
            let context = Some(SnapshotContext::State(self.context.state()));
            Some(
                self.snapshots
                    .create("before_context_clear", &state, context, None)?,
            )
        } else {
            None
        };
        match self.context.clear() {
            Ok(cleared) => Ok(cleared),
            Err(err) => {
                // 上下文没有真正清空时，不应留下一个只会让下一次清理重复堆积的自动快照。
                if let Some(meta) = created {
                    if let Err(rollback_err) = self.snapshots.delete(&meta.snapshot_id) {
                        return Err(MemoryError::Io(std::io::Error::other(format!(
                            "上下文清空失败（{err}），且回滚自动快照失败（{rollback_err}）"
                        ))));
                    }
                }
                Err(err)
            }
        }
    }

    // ------------------------------------------------------------------
    // 整理、清理、统计、体检
    // ------------------------------------------------------------------

    fn cleanup_expired_staging(&mut self) -> Result<usize> {
        let active = self.staging.current_file_path().map(Path::to_path_buf);
        let now = SystemTime::now();
        let retention = Duration::from_secs(u64::from(self.config.retention_days) * 86_400);
        let entries = match fs::read_dir(self.staging.staging_dir()) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err.into()),
        };
        let mut removed = 0;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "jsonl") {
                continue;
            }
            if active.as_deref() == Some(path.as_path()) {
                continue; // 正在写的文件不删
            }
            let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
                continue;
            };
            let is_expired = now
                .duration_since(modified)
                .is_ok_and(|age| age > retention);
            if is_expired {
                match fs::remove_file(&path) {
                    Ok(()) => removed += 1,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
        }
        Ok(removed)
    }

    /// 完整整理：归档 → 清理过期临时文件 → 返回统计。
    ///
    /// 如果本次归档有失败条目（`failed > 0`，包括无法解析的坏行），跳过过期文件清理，
    /// 避免“归档没成功、源文件先被删掉”。
    pub fn full_cleanup(&mut self) -> Result<CleanupReport> {
        self.ensure_usable()?;
        let archival = self.process_archival(None)?;
        let expired_staging_removed = if archival.failed == 0 {
            self.cleanup_expired_staging()?
        } else {
            0
        };
        let archival_categories = self.list_archival_categories()?;
        let knowledge_category_stats = self.knowledge_stats();
        let episodes = self.episodes.len();
        let context_info = self.context_info();
        let snapshots = self.list_snapshots()?.len();
        let memory_checkpoints = self.checkpoints.len();
        let concepts = self.graph.list_concepts().len();
        let relations = self.graph.list_relations().len();
        Ok(CleanupReport {
            archival,
            expired_staging_removed,
            archival_categories,
            knowledge_category_stats,
            episodes,
            context_info,
            snapshots,
            memory_checkpoints,
            concepts,
            relations,
        })
    }

    /// 清空所有业务数据（流水、归档、快照、知识、事件、检查点与分支、决策、行为、上下文）。
    ///
    /// 所有数据路径先被原子 rename 到同一个事务备份目录，全部成功后才写入提交标记；
    /// 任一步失败会移回原处，内存状态不变。提交成功后重置各 Store 并清理逻辑上已删除的备份。
    /// 若进程在事务中途退出，下次打开 workspace 会自动回滚未提交事务或完成已提交事务的清理。
    ///
    /// 返回被清除的数据文件总数（包含 `context_state.json`；不含目录本身）；
    /// workspace 目录、文件锁、`meta.json` 与空的数据目录 / 空上下文文件保留。
    pub fn clear_all(&mut self) -> Result<usize> {
        self.ensure_usable()?;
        let tx_root = self.workspace.join(CLEAR_TX_DIR);
        fs::create_dir_all(&tx_root)?;
        let tx_dir = loop {
            let candidate = tx_root.join(util::unique_hex(16));
            if !candidate.try_exists()? {
                break candidate;
            }
        };
        fs::create_dir_all(tx_dir.join("backup"))?;

        let mut entries = Vec::new();
        let mut removed = 0usize;
        for target in CLEAR_TARGETS {
            let path = self.workspace.join(target);
            match fs::symlink_metadata(&path) {
                Ok(_) => {
                    removed += count_files(&path)?;
                    entries.push(target.to_string());
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        let mut manifest = ClearTxManifest {
            format: CLEAR_TX_FORMAT.to_string(),
            version: CLEAR_TX_VERSION,
            state: ClearTxState::Preparing,
            entries: entries.clone(),
            created_at: util::now_timestamp(),
        };
        let manifest_path = tx_dir.join("manifest.json");
        util::write_json_atomic(&manifest_path, &manifest)?;

        // staging 可能持有当前文件句柄；Windows 上重命名目录前必须先关闭。
        if let Err(err) = self.staging.close() {
            // 此时尚未移动任何业务路径；清掉刚建的事务壳，避免留下无备份的 Preparing 事务。
            let _ = fs::remove_dir_all(&tx_dir);
            let _ = fs::remove_dir(&tx_root);
            return Err(err);
        }
        let backup_dir = tx_dir.join("backup");
        for (index, original) in entries.iter().enumerate() {
            let source = self.workspace.join(original);
            let backup = backup_dir.join(format!("b{index}"));
            if let Err(move_err) = fs::rename(&source, &backup) {
                return match rollback_clear_moves(&self.workspace, &tx_dir, &entries) {
                    Ok(()) => {
                        let _ = fs::remove_dir_all(&tx_dir);
                        let _ = fs::remove_dir(&tx_root);
                        Err(move_err.into())
                    }
                    Err(rollback_err) => {
                        let message = format!(
                            "clear_all 移动 {} 失败（{move_err}），回滚也失败（{rollback_err}）；事务保留在 {}，重新打开 workspace 会再次尝试恢复",
                            source.display(),
                            tx_dir.display()
                        );
                        Err(self.poison(message))
                    }
                };
            }
        }

        manifest.state = ClearTxState::Committed;
        if let Err(commit_err) = util::write_json_atomic(&manifest_path, &manifest) {
            return match rollback_clear_moves(&self.workspace, &tx_dir, &entries) {
                Ok(()) => {
                    let _ = fs::remove_dir_all(&tx_dir);
                    let _ = fs::remove_dir(&tx_root);
                    Err(commit_err)
                }
                Err(rollback_err) => {
                    let message = format!(
                        "clear_all 写提交标记失败（{commit_err}），回滚备份失败（{rollback_err}）；事务保留在 {}，重新打开 workspace 会再次尝试回滚",
                        tx_dir.display()
                    );
                    Err(self.poison(message))
                }
            };
        }

        // 事务已提交：磁盘上的业务路径已全部移走。现在只重置内存并尽力重建空目录。
        self.reset_after_clear_commit();
        let _ = fs::remove_dir_all(&tx_dir);
        let _ = fs::remove_dir(&tx_root);
        Ok(removed)
    }

    fn reset_after_clear_commit(&mut self) {
        // 内存重置本身不可失败；即使随后重建空目录 / 空上下文文件遇到 I/O 错误，
        // 旧数据也已经提交为“已清除”，不能让调用方误以为还能回滚。
        self.staging.reset_after_clear();
        self.archival.reset_after_clear();
        self.knowledge.reset_after_clear();
        self.episodes.reset_after_clear();
        self.graph.reset_after_clear();
        self.checkpoints.reset_after_clear();
        self.behaviors.reset_after_clear();
        self.context.reset_after_clear();
        for dir in [
            "staging",
            "archival",
            "snapshots",
            "knowledge",
            "episodes",
            "relations",
            "checkpoints",
            "workflow/behaviors",
            "workflow/reviews",
        ] {
            let _ = fs::create_dir_all(self.workspace.join(dir));
        }
        // 保留一个空 context_state.json；失败时内存仍是空状态，下一次 open 也可从缺文件恢复为空。
        let _ = self.context.clear();
    }

    /// 总体统计。
    pub fn stats(&self) -> Result<HubStats> {
        let staging_records = self.staging.read_all()?.len();
        let mut archived_by_category = BTreeMap::new();
        for name in self.archival.list_categories()? {
            if let Ok(category) = name.parse::<ArchiveCategory>() {
                archived_by_category
                    .insert(name, self.archival.get_archived_count(Some(category))?);
            }
        }
        let snapshots = self.snapshots.list()?.len();
        let knowledge_by_category = self.knowledge_stats();
        let knowledge_docs = knowledge_by_category.values().sum();
        let episodes = self.episodes.len();
        let episodes_by_scope = self.episode_stats();
        let behaviors = self.behaviors.list(None).len();
        let active_staging_file = self
            .staging
            .current_file_path()
            .map(|path| path.to_string_lossy().into_owned());
        Ok(HubStats {
            workspace: self.workspace.to_string_lossy().into_owned(),
            staging_records,
            archived_by_category,
            snapshots,
            knowledge_docs,
            knowledge_by_category,
            episodes,
            episodes_by_scope,
            behaviors,
            context: self.context_info(),
            active_staging_file,
            memory_checkpoints: self.checkpoints.len(),
            memory_branches: self.checkpoints.branches().len(),
            memory_branch: self.checkpoints.active_branch().to_string(),
            concepts: self.graph.list_concepts().len(),
            relations: self.graph.list_relations().len(),
        })
    }

    /// 数据体检：扫描所有 JSON / JSONL 文件并报告无法解析的行或文件。
    pub fn doctor(&self) -> Result<DoctorReport> {
        crate::doctor::check(&self.workspace)
    }

    /// 显式关闭：刷新流水文件句柄。之后可继续使用该实例（会自动重新打开）。
    pub fn close(&mut self) -> Result<()> {
        self.ensure_usable()?;
        self.staging.close()
    }
}

#[cfg(test)]
mod clear_transaction_tests {
    use super::*;

    fn simulate_interrupted_clear(workspace: &Path, state: ClearTxState) {
        let tx_root = workspace.join(CLEAR_TX_DIR);
        let tx_dir = tx_root.join("interrupted");
        let backup = tx_dir.join("backup");
        fs::create_dir_all(&backup).unwrap();
        let mut entries = Vec::new();
        for target in CLEAR_TARGETS {
            let source = workspace.join(target);
            if source.exists() {
                fs::rename(&source, backup.join(format!("b{}", entries.len()))).unwrap();
                entries.push(target.to_string());
            }
        }
        let manifest = ClearTxManifest {
            format: CLEAR_TX_FORMAT.to_string(),
            version: CLEAR_TX_VERSION,
            state,
            entries,
            created_at: "test".to_string(),
        };
        util::write_json_atomic(&tx_dir.join("manifest.json"), &manifest).unwrap();
    }

    fn populated_workspace() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        let doc = hub
            .remember(RememberRequest::new("事务恢复知识", "lore"))
            .unwrap()
            .doc
            .unwrap();
        hub.stage_action("事务恢复动作", StageOptions::default())
            .unwrap();
        hub.add_to_context("事务恢复上下文", "user").unwrap();
        hub.close().unwrap();
        (dir, doc.doc_id)
    }

    #[test]
    fn uncommitted_clear_transaction_is_rolled_back_on_open() {
        let (dir, doc_id) = populated_workspace();
        simulate_interrupted_clear(dir.path(), ClearTxState::Preparing);

        let hub = MemoryHub::open(dir.path()).unwrap();
        assert_eq!(hub.get_knowledge(&doc_id).unwrap().text, "事务恢复知识");
        assert_eq!(hub.read_all_staging().unwrap().len(), 1);
        assert_eq!(hub.context_info().entry_count, 2);
        assert!(!dir.path().join(CLEAR_TX_DIR).exists());
    }

    #[test]
    fn committed_clear_transaction_discards_backups_on_open() {
        let (dir, doc_id) = populated_workspace();
        simulate_interrupted_clear(dir.path(), ClearTxState::Committed);

        let hub = MemoryHub::open(dir.path()).unwrap();
        assert!(hub.get_knowledge(&doc_id).is_none());
        assert!(hub.read_all_staging().unwrap().is_empty());
        assert_eq!(hub.context_info().entry_count, 0);
        assert!(!dir.path().join(CLEAR_TX_DIR).exists());
    }

    #[test]
    fn clear_transaction_shell_without_manifest_is_removed_on_open() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(CLEAR_TX_DIR).join("incomplete/backup")).unwrap();

        let _hub = MemoryHub::open(dir.path()).unwrap();

        assert!(!dir.path().join(CLEAR_TX_DIR).exists());

        // 非 NotFound 的读取错误不能被当作“没有清单”而继续 open。
        let broken = tempfile::tempdir().unwrap();
        let manifest = broken
            .path()
            .join(CLEAR_TX_DIR)
            .join("unreadable/manifest.json");
        fs::create_dir_all(&manifest).unwrap();
        let err = MemoryHub::open(broken.path())
            .err()
            .expect("读取错误必须拒绝 open");
        assert!(
            matches!(err, MemoryError::Io(_)),
            "unexpected error: {err:?}"
        );
        assert!(manifest.exists());
    }

    #[test]
    fn poisoned_hub_rejects_mutations_until_reopened() {
        let dir = tempfile::tempdir().unwrap();
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        let _ = hub.poison("injected rollback failure".into());
        assert_eq!(hub.poisoned_reason(), Some("injected rollback failure"));
        for result in [
            hub.stage_action("must not persist", StageOptions::default())
                .map(|_| ()),
            hub.remember(RememberRequest::new("must not persist", "lore"))
                .map(|_| ()),
            hub.create_memory_checkpoint("must-not-create", None)
                .map(|_| ()),
            hub.clear_all().map(|_| ()),
            hub.close(),
        ] {
            assert!(matches!(
                result,
                Err(MemoryError::Io(err)) if err.to_string().contains("被隔离")
            ));
        }
        drop(hub);
        let reopened = MemoryHub::open(dir.path()).unwrap();
        assert!(reopened.poisoned_reason().is_none());
        assert!(reopened.read_all_staging().unwrap().is_empty());
    }
}
