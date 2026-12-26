//! AI Game for Memory — 面向本地 / 离线 AI 应用与游戏的分层记忆引擎。
#![forbid(unsafe_code)]
//!
//! - 纯 Rust、纯文件（JSON / JSONL）、无网络、无向量数据库依赖；
//! - 入口是 [`MemoryHub`]；
//! - 游戏线新增 [`EpisodeStore`]：带游戏时间、作用域、参与者、地点、重要度的事件记忆；
//! - 知识卡片支持 `scope` 与 `holder`，可用 [`KnowledgeView`] 区分客观事实和角色信念；
//! - 知识卡片可带游戏内 `valid_from / valid_until`，检索用 `SearchOptions::as_of` 回查历史；
//! - 上下文可设置保留优先级；知识与 Episode 支持显式强化、衰减计算与不破坏性软归档；
//! - 概念关系图支持有类型 / 权重的关系与可解释多跳关联，并按知识视角 / 有效期 / 归档状态筛选结果；
//! - 可按重要度 / 类型 / 时间策略显式批量巩固 Episode 摘要为知识，证据幂等且冲突不自动确认；
//! - 全量 Memory checkpoint 可恢复全部业务层，并支持保留旧检查点的命名时间线分支；
//! - [`GameMemory`] 提供游戏循环层：角色可见性、场景召回、模型上下文、显式回合提交与游戏存档绑定；
//! - 完整文档见仓库 README 与 `docs/DESIGN.md`。
//!
//! ```
//! use ai_game_for_memory::{MemoryHub, RememberRequest, SearchOptions};
//!
//! # fn main() -> Result<(), ai_game_for_memory::MemoryError> {
//! let dir = tempfile::tempdir()?;
//! let mut hub = MemoryHub::open(dir.path())?;
//! hub.stage_action("进入酒馆", Default::default())?;
//! let stats = hub.process_archival(None)?;
//! assert_eq!(stats.archived, 1);
//!
//! let result = hub.remember(RememberRequest::new("酒馆老板叫老约翰", "world_facts"))?;
//! assert!(result.is_written());
//! let hits = hub.search("酒馆老板", &SearchOptions::default())?;
//! assert!(!hits.is_empty());
//! # Ok(())
//! # }
//! ```

pub mod archival;
pub mod behavior;
pub mod checkpoint;
pub mod config;
pub mod consolidation;
pub mod context;
pub mod decision;
pub mod doctor;
pub mod engine;
pub mod episode;
pub mod error;
pub mod game;
pub mod graph;
pub mod hub;
pub mod knowledge;
pub mod lifecycle;
mod lock;
pub mod model;
pub mod snapshot;
pub mod staging;
pub mod text;
pub mod util;

pub use archival::{ArchivalStats, ArchivalStore};
pub use behavior::{Behavior, BehaviorStore, BehaviorTransition};
pub use checkpoint::{
    MemoryBranch, MemoryCheckpoint, MemoryCheckpointStore, MemoryRestoreOptions,
    MemoryRestoreReport,
};
pub use config::Config;
pub use consolidation::{
    ConsolidationItem, ConsolidationOutcome, ConsolidationPolicy, ConsolidationReport,
};
pub use context::{ContextEntry, ContextInfo, ContextState, ContextWindow};
pub use decision::{DecisionAudit, DecisionGate, DecisionRequest, DecisionReview, DecisionStore};
pub use doctor::{diagnose_workspace, DoctorReport, HealthIssue};
pub use engine::{
    EngineCommand, EngineEnvelope, EngineError, EngineMemory, EnginePendingHost,
    EngineRecallRequest, EngineReply, ENGINE_PROTOCOL_VERSION,
};
pub use episode::{
    Episode, EpisodeHit, EpisodeParticipantRole, EpisodeRequest, EpisodeRole, EpisodeSearchOptions,
    EpisodeStore, DEFAULT_EPISODE_TOP_K, MAX_EPISODE_IMPORTANCE, MIN_EPISODE_IMPORTANCE,
};
pub use error::{MemoryError, Result};
pub use game::*;
pub use graph::{
    AssociatedKnowledge, AssociationOptions, AssociationResult, Concept, ConceptHit,
    ConceptRequest, GraphAssociation, GraphStore, Relation, RelationRequest,
};
pub use hub::{CleanupReport, HubStats, MemoryHub, FORMAT_NAME, SCHEMA_VERSION};
pub use knowledge::{
    BeliefUncertainty, ConflictReason, Evidence, KnowledgeChange, KnowledgeDoc, KnowledgeStore,
    KnowledgeUpdate, KnowledgeView, RememberRequest, RememberResult, RememberStatus, SearchHit,
    SearchOptions, DEFAULT_KNOWLEDGE_SCOPE, MAX_BELIEF_NESTING,
};
pub use lifecycle::{
    LifecycleArchiveReason, LifecycleArchivedItem, LifecyclePolicy, LifecycleReport,
    LifecycleStatus, DEFAULT_MEMORY_IMPORTANCE, MAX_MEMORY_IMPORTANCE, MIN_MEMORY_IMPORTANCE,
};
pub use model::{
    ArchiveCategory, BehaviorStatus, CoarseType, Provenance, ReviewOutcome, RiskLevel, SearchMode,
    VerifyStatus,
};
pub use snapshot::{Snapshot, SnapshotContext, SnapshotMeta, SnapshotStore};
pub use staging::{
    CorruptLine, CurrentFileInfo, StageOptions, StagingLog, StagingRecord, StagingScan,
};
