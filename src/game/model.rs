//! 面向游戏循环的公开模型。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::consolidation::{ConsolidationPolicy, ConsolidationReport};
use crate::episode::EpisodeHit;
use crate::knowledge::{ConflictReason, SearchHit};
use crate::lifecycle::{LifecyclePolicy, LifecycleReport};

/// 所有角色默认可访问的公共作用域。
pub const WORLD_SCOPE: &str = "world";

/// 一个角色的稳定身份与可见作用域集合。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActorProfile {
    /// 稳定角色 ID。
    pub actor_id: String,
    /// 玩家可见名称。
    pub display_name: String,
    /// 该角色可读取的 scope；私有 scope 为 `actor:<actor_id>`。
    pub accessible_scopes: BTreeSet<String>,
}

/// 当前场景（只保存记忆层需要的参与者 / 地点，不是完整场景状态机）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scene {
    /// 稳定场景 ID。
    pub scene_id: String,
    /// 场景名称。
    pub name: String,
    /// 可选地点，用于给同地点 Episode 轻微加权。
    pub location: Option<String>,
    /// 在场角色 ID。
    pub participant_ids: BTreeSet<String>,
}

/// 设置当前场景的请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneRequest {
    /// 稳定场景 ID。
    pub scene_id: String,
    /// 场景名称。
    pub name: String,
    /// 可选地点。
    pub location: Option<String>,
    /// 在场角色 ID。
    pub participant_ids: Vec<String>,
}

impl SceneRequest {
    /// 创建场景请求。
    pub fn new(scene_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            scene_id: scene_id.into(),
            name: name.into(),
            location: None,
            participant_ids: Vec::new(),
        }
    }

    /// 设置地点。
    pub fn location(mut self, location: impl Into<String>) -> Self {
        self.location = Some(location.into());
        self
    }

    /// 设置在场角色。
    pub fn participants<I, S>(mut self, actor_ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.participant_ids = actor_ids.into_iter().map(Into::into).collect();
        self
    }
}

/// 召回的主要意图；只改变结果编排和承诺筛选，不改变可见性。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecallIntent {
    /// 未指定意图；固定按 Dialogue 的知识 / 经历 / 承诺 / 关系顺序处理，不自动推断意图。
    Auto,
    /// 日常对话：知识、经历、承诺、关系。
    Dialogue,
    /// 行动规划：承诺与关系优先，并在 `max_commitments` 内优先保留可见未完成承诺。
    Planning,
    /// 回忆反思：经历与知识优先。
    Reflection,
}

/// 一次角色召回请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallOptions {
    /// 检索问题；空串是场景浏览，不返回无查询的知识候选。
    pub query: String,
    /// 场景 ID；`None` 使用当前场景，显式未知 ID 报 `NotFound`。
    pub scene_id: Option<String>,
    /// 召回意图。
    pub intent: RecallIntent,
    /// 最多返回知识数。
    pub max_knowledge: usize,
    /// 最多返回 Episode 数。
    pub max_episodes: usize,
    /// 最多返回承诺数。
    pub max_commitments: usize,
    /// 最多返回关系数。
    pub max_relationships: usize,
    /// 是否纳入生命周期 / 承诺已归档或关闭的项。
    pub include_closed: bool,
}

impl Default for RecallOptions {
    fn default() -> Self {
        Self {
            query: String::new(),
            scene_id: None,
            intent: RecallIntent::Auto,
            max_knowledge: 5,
            max_episodes: 5,
            max_commitments: 5,
            max_relationships: 10,
            include_closed: false,
        }
    }
}

impl RecallOptions {
    /// 创建带查询的默认召回。
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            ..Self::default()
        }
    }

    /// 指定场景；不会自动创建场景。
    pub fn scene(mut self, scene_id: impl Into<String>) -> Self {
        self.scene_id = Some(scene_id.into());
        self
    }

    /// 设置意图。
    pub fn intent(mut self, intent: RecallIntent) -> Self {
        self.intent = intent;
        self
    }

    /// 设置知识上限。
    pub fn max_knowledge(mut self, max: usize) -> Self {
        self.max_knowledge = max;
        self
    }

    /// 设置 Episode 上限。
    pub fn max_episodes(mut self, max: usize) -> Self {
        self.max_episodes = max;
        self
    }

    /// 设置承诺上限。
    pub fn max_commitments(mut self, max: usize) -> Self {
        self.max_commitments = max;
        self
    }

    /// 设置关系上限。
    pub fn max_relationships(mut self, max: usize) -> Self {
        self.max_relationships = max;
        self
    }

    /// 纳入已归档知识 / Episode 与已关闭承诺。
    pub fn include_closed(mut self, include: bool) -> Self {
        self.include_closed = include;
        self
    }
}

/// 召回来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecallSource {
    /// 知识 / 信念。
    Knowledge,
    /// 经历事件。
    Episode,
    /// 承诺 / 计划 / 义务 / 进行中事件。
    Commitment,
    /// 角色态度。
    Relationship,
}

/// 为什么一条记忆被纳入候选集合。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecallExplanation {
    /// 原对象 ID。
    pub id: String,
    /// 来源类型。
    pub source: RecallSource,
    /// 面向宿主 / 调试的简短解释。
    pub reason: String,
}

/// 角色可见记忆与场景上下文；不是全知数据库视图。
#[derive(Debug, Clone, Serialize)]
pub struct RecallBundle {
    /// 被召回角色 ID。
    pub actor_id: String,
    /// 被召回角色名称。
    pub actor_name: String,
    /// 原始查询。
    pub query: String,
    /// 请求的意图。
    pub intent: RecallIntent,
    /// 当前游戏时间。
    pub game_time: i64,
    /// 用于本次召回的当前场景。
    pub scene: Option<Scene>,
    /// 对角色可见的 holder=None 陈述（含未确认 / 已确认）与本角色信念的检索命中。
    pub knowledge: Vec<SearchHit>,
    /// 对角色可见的 Episode 命中。
    pub episodes: Vec<EpisodeHit>,
    /// 对角色可见的承诺（默认仅 Open）。
    pub commitments: Vec<Commitment>,
    /// 以该角色为起点的关系态度。
    pub relationships: Vec<Relationship>,
    /// 每条选中记忆的来源与理由。
    pub explanations: Vec<RecallExplanation>,
}

/// 渲染给模型的提示文本与预算结果。
#[derive(Debug, Clone, Serialize)]
pub struct PromptContext {
    /// 可直接拼接到宿主提示中的文本。
    pub text: String,
    /// 按库的启发式估算的 token 数。
    pub estimated_tokens: usize,
    /// 实际纳入的条目 ID。
    pub included_ids: Vec<String>,
    /// 因预算被省略的候选条目 ID。
    pub omitted_ids: Vec<String>,
}

/// 保存槽的公开摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSlotInfo {
    /// 保存槽 ID。
    pub save_id: String,
    /// 可选人类标签。
    pub label: Option<String>,
    /// 绑定的 MemoryHub checkpoint ID。
    pub checkpoint_id: String,
    /// 保存时已提交的回合。
    pub turn: u64,
    /// 保存时游戏时间。
    pub game_time: i64,
    /// 保存时间。
    pub created_at: String,
    /// 是否为读档前自动保护槽（`__safety_*`）；默认不列入 `list_saves`。
    pub is_safety: bool,
}

/// 保存结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameSaveReport {
    /// 保存槽 ID。
    pub save_id: String,
    /// 可选标签。
    pub label: Option<String>,
    /// 记忆 checkpoint ID。
    pub checkpoint_id: String,
    /// 已提交回合。
    pub turn: u64,
    /// 游戏时间。
    pub game_time: i64,
    /// 保存时间。
    pub created_at: String,
}

/// 读档结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameLoadReport {
    /// 读取的保存槽。
    pub save_id: String,
    /// 恢复的 checkpoint。
    pub checkpoint_id: String,
    /// 恢复后的已提交回合。
    pub turn: u64,
    /// 恢复后的游戏时间。
    pub game_time: i64,
    /// 恢复旧记忆前自动保存的当前记忆 checkpoint。
    pub safety_checkpoint: Option<String>,
    /// 可在 `GameMemory` 中整体读回的自动保护保存槽 ID。
    pub safety_save_id: Option<String>,
}

/// 结构化游戏层状态摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GameInfo {
    /// 已提交回合。
    pub turn: u64,
    /// 当前游戏时间。
    pub game_time: i64,
    /// 已注册角色数。
    pub actor_count: usize,
    /// 当前场景 ID。
    pub current_scene: Option<String>,
    /// 未提交回合的 ID。
    pub pending_turn: Option<u64>,
    /// 最近成功读取的保存槽。
    pub active_save_id: Option<String>,
    /// 保存槽数量。
    pub save_count: usize,
    /// 承诺总数。
    pub commitment_count: usize,
    /// Open 承诺数。
    pub open_commitment_count: usize,
    /// 关系态度总数。
    pub relationship_count: usize,
}

/// 未提交回合摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingTurnInfo {
    /// 即将提交的回合号。
    pub turn_id: u64,
    /// 提交后的游戏时间。
    pub game_time: i64,
    /// 缓冲的知识 / Episode 写入数。
    pub memory_operations: usize,
    /// 缓冲的承诺新增 / 更新数。
    pub commitment_changes: usize,
    /// 缓冲的关系新增 / 更新数。
    pub relationship_changes: usize,
    /// 是否已开始向 MemoryHub 应用（开始后不能直接丢弃，只能重试提交到幂等收敛）。
    pub commit_started: bool,
}

/// 承诺 / 计划 / 义务 / 进行中事件的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitmentKind {
    /// 角色许下的承诺。
    Promise,
    /// 计划。
    Plan,
    /// 义务 / 债务。
    Obligation,
    /// 仍在进行的事件。
    Event,
}

/// 承诺状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitmentStatus {
    /// 未完成。
    Open,
    /// 已完成。
    Fulfilled,
    /// 已违背。
    Broken,
    /// 已取消。
    Cancelled,
    /// 到期后由维护任务标记。
    Expired,
}

/// 新增承诺请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitmentRequest {
    /// 可选显式 ID；无则生成 `cm_<16hex>`。
    pub commitment_id: Option<String>,
    /// 承诺人 / 计划所有者。
    pub owner: String,
    /// 可选对方。
    pub counterparty: Option<String>,
    /// 种类。
    pub kind: CommitmentKind,
    /// 摘要。
    pub summary: String,
    /// 可见 scope。
    pub scope: String,
    /// 做出时的游戏时间；默认使用当前未提交回合的时间。
    pub made_at: Option<i64>,
    /// 到期游戏时间（含）；`None` 为无期限。
    pub due_at: Option<i64>,
}

impl CommitmentRequest {
    /// 创建承诺请求，默认 scope=`world`。
    pub fn new(owner: impl Into<String>, kind: CommitmentKind, summary: impl Into<String>) -> Self {
        Self {
            commitment_id: None,
            owner: owner.into(),
            counterparty: None,
            kind,
            summary: summary.into(),
            scope: WORLD_SCOPE.to_string(),
            made_at: None,
            due_at: None,
        }
    }

    /// 指定显式 ID。
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.commitment_id = Some(id.into());
        self
    }

    /// 指定对方。
    pub fn counterparty(mut self, actor_id: impl Into<String>) -> Self {
        self.counterparty = Some(actor_id.into());
        self
    }

    /// 指定可见 scope。
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = scope.into();
        self
    }

    /// 指定做出时间。
    pub fn made_at(mut self, game_time: i64) -> Self {
        self.made_at = Some(game_time);
        self
    }

    /// 指定到期时间。
    pub fn due_at(mut self, game_time: i64) -> Self {
        self.due_at = Some(game_time);
        self
    }
}

/// 对未完成承诺的再协商更新；`None` 字段保持原值。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitmentUpdate {
    /// 新摘要。
    pub summary: Option<String>,
    /// `Some(Some(actor))` 换对方，`Some(None)` 清空。
    pub counterparty: Option<Option<String>>,
    /// `Some(Some(time))` 延期 / 提前，`Some(None)` 改为无期限。
    pub due_at: Option<Option<i64>>,
}

impl CommitmentUpdate {
    /// 空更新。
    pub fn new() -> Self {
        Self::default()
    }

    /// 修改摘要。
    pub fn summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = Some(summary.into());
        self
    }

    /// 换一个对方角色。
    pub fn counterparty(mut self, actor_id: impl Into<String>) -> Self {
        self.counterparty = Some(Some(actor_id.into()));
        self
    }

    /// 清空对方。
    pub fn clear_counterparty(mut self) -> Self {
        self.counterparty = Some(None);
        self
    }

    /// 设置新到期时间。
    pub fn due_at(mut self, game_time: i64) -> Self {
        self.due_at = Some(Some(game_time));
        self
    }

    /// 改成无期限。
    pub fn clear_due_at(mut self) -> Self {
        self.due_at = Some(None);
        self
    }
}

/// 持久承诺 / 计划。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commitment {
    /// 稳定 ID。
    pub commitment_id: String,
    /// 承诺人 / 所有者。
    pub owner: String,
    /// 可选对方。
    pub counterparty: Option<String>,
    /// 种类。
    pub kind: CommitmentKind,
    /// 摘要。
    pub summary: String,
    /// 可见 scope。
    pub scope: String,
    /// 做出时游戏时间。
    pub made_at_game_time: i64,
    /// 到期游戏时间（含）。
    pub due_at: Option<i64>,
    /// 当前状态。
    pub status: CommitmentStatus,
    /// 创建回合。
    pub created_turn: u64,
    /// 最近变更回合。
    pub updated_turn: u64,
}

/// 角色对另一角色的三维态度。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Attitude {
    /// 信任，`[-1, 1]`。
    pub trust: f32,
    /// 好感，`[-1, 1]`。
    pub affinity: f32,
    /// 恐惧，`[0, 1]`。
    pub fear: f32,
}

impl Default for Attitude {
    fn default() -> Self {
        Self {
            trust: 0.0,
            affinity: 0.0,
            fear: 0.0,
        }
    }
}

impl Attitude {
    /// 创建三维态度；范围校验在写入关系时执行，非法数值不会由本构造函数报错。
    pub fn new(trust: f32, affinity: f32, fear: f32) -> Self {
        Self {
            trust,
            affinity,
            fear,
        }
    }

    /// 用量级排序关系显著度。
    pub fn salience(&self) -> f32 {
        self.trust.abs() + self.affinity.abs() + self.fear.abs()
    }
}

/// 新建 / 完整替换一段单向关系态度。
#[derive(Debug, Clone, PartialEq)]
pub struct RelationshipRequest {
    /// 态度持有者。
    pub from: String,
    /// 态度对象。
    pub to: String,
    /// 三维态度。
    pub attitude: Attitude,
}

impl RelationshipRequest {
    /// 创建中性态度请求。
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            attitude: Attitude::default(),
        }
    }

    /// 设置完整态度。
    pub fn attitude(mut self, attitude: Attitude) -> Self {
        self.attitude = attitude;
        self
    }

    /// 设置信任。
    pub fn trust(mut self, value: f32) -> Self {
        self.attitude.trust = value;
        self
    }

    /// 设置好感。
    pub fn affinity(mut self, value: f32) -> Self {
        self.attitude.affinity = value;
        self
    }

    /// 设置恐惧。
    pub fn fear(mut self, value: f32) -> Self {
        self.attitude.fear = value;
        self
    }
}

/// 对关系态度的增量调整。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AttitudeDelta {
    /// 信任增量。
    pub trust: f32,
    /// 好感增量。
    pub affinity: f32,
    /// 恐惧增量。
    pub fear: f32,
}

impl AttitudeDelta {
    /// 创建增量。
    pub fn new(trust: f32, affinity: f32, fear: f32) -> Self {
        Self {
            trust,
            affinity,
            fear,
        }
    }
}

/// 一段有方向的角色态度。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Relationship {
    /// 态度持有者。
    pub from: String,
    /// 态度对象。
    pub to: String,
    /// 三维态度。
    pub attitude: Attitude,
    /// 最近更新回合。
    pub updated_turn: u64,
}

/// 回合内知识写入的结果类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnMemoryOutcome {
    /// 新建知识。
    Created,
    /// 确认覆盖知识。
    Updated,
    /// 同文幂等。
    Unchanged,
    /// 冲突未写，等待宿主决定。
    NeedsConfirmation,
    /// 新记录 Episode。
    EpisodeRecorded,
    /// 重试时 Episode 已存在。
    EpisodeAlreadyPresent,
}

/// 单条回合写入结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnMemoryResult {
    /// 在 `BeginTurn` 缓冲中的序号（从 0 起）。
    pub operation_index: usize,
    /// 知识 doc_id 或 Episode ID。
    pub id: String,
    /// 结果类别。
    pub outcome: TurnMemoryOutcome,
    /// 知识冲突相似度（若有）。
    pub similarity: Option<f64>,
    /// 知识冲突原因（若有）。
    pub conflict_reason: Option<ConflictReason>,
}

/// `commit_turn` 报告。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnCommitReport {
    /// 已提交回合号。
    pub turn: u64,
    /// 已提交游戏时间。
    pub game_time: i64,
    /// 知识 / Episode 逐条结果。
    pub memory: Vec<TurnMemoryResult>,
    /// 应用的新增 / 更新承诺数。
    pub commitments_applied: usize,
    /// 应用的关系态度变更数。
    pub relationships_applied: usize,
}

/// 由宿主显式触发的游戏时间整理策略。
#[derive(Debug, Clone)]
pub struct MaintenancePolicy {
    /// 生命周期归档策略。
    pub lifecycle: LifecyclePolicy,
    /// 可选 Episode → 知识巩固策略。
    pub consolidation: Option<ConsolidationPolicy>,
}

impl MaintenancePolicy {
    /// 只运行生命周期策略。
    pub fn new(lifecycle: LifecyclePolicy) -> Self {
        Self {
            lifecycle,
            consolidation: None,
        }
    }

    /// 同时运行显式巩固。
    pub fn with_consolidation(mut self, consolidation: ConsolidationPolicy) -> Self {
        self.consolidation = Some(consolidation);
        self
    }
}

/// 游戏时间整理报告。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaintenanceReport {
    /// 当前已提交回合。
    pub turn: u64,
    /// 当前游戏时间。
    pub game_time: i64,
    /// 本次因到期而标记 Expired 的承诺数。
    pub expired_commitments: usize,
    /// 生命周期报告。
    pub lifecycle: LifecycleReport,
    /// 可选巩固报告。
    pub consolidation: Option<ConsolidationReport>,
}

/// 持久化的游戏层快照（不含保存槽与未提交 / 恢复意图）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GameSnapshot {
    pub(crate) actors: BTreeMap<String, ActorProfile>,
    pub(crate) scene: Option<Scene>,
    pub(crate) game_time: i64,
    pub(crate) turn: u64,
    pub(crate) commitments: BTreeMap<String, Commitment>,
    pub(crate) relationships: BTreeMap<String, Relationship>,
}
