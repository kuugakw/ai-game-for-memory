//! 面向游戏循环的公开模型。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::consolidation::{ConsolidationPolicy, ConsolidationReport};
use crate::episode::{EpisodeHit, EpisodeRequest};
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

/// 召回的角色认知边界。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RecallMode {
    /// 角色认知：知识只取该角色持有的信念，Episode 只取 Active 观察，承诺按参与者 /
    /// known_to，摘要按 visible_to，绝不把 `world` scope 的客观事实自动算作角色知识。
    #[default]
    Character,
    /// 兼容 v0.4 的世界 / scope 视图：知识含客观事实，Episode 按 scope OR 观察。
    World,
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
    /// 认知边界；默认 Character。v0.4 的 scope 世界视图请显式 `.mode(RecallMode::World)`。
    #[serde(default)]
    pub mode: RecallMode,
    /// 最多返回知识数。
    pub max_knowledge: usize,
    /// 最多返回 Episode 数。
    pub max_episodes: usize,
    /// 最多返回承诺数。
    pub max_commitments: usize,
    /// 最多返回关系数。
    pub max_relationships: usize,
    /// 最多返回章节 / 任务摘要数。
    #[serde(default = "default_max_summaries")]
    pub max_summaries: usize,
    /// 是否纳入生命周期 / 承诺已归档或关闭的项。
    pub include_closed: bool,
    /// 是否把该角色的主动观察纳入 Episode 召回（即便事件 scope 不授予该角色）。
    #[serde(default = "default_true")]
    pub include_observations: bool,
    /// 只返回该角色有 Active 观察的 Episode；不混入仅凭 scope 可见的记录。
    #[serde(default)]
    pub observed_only: bool,
    /// 只返回该精确嵌套信念视角链的知识（外 → 内）；`None` 保留全部直接与嵌套信念。
    /// 它只缩窄 KnowledgeView，不会绕过角色 scope / 最外层 holder 可见性。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub belief_perspective: Option<Vec<String>>,
}

fn default_true() -> bool {
    true
}

fn default_max_summaries() -> usize {
    2
}

impl Default for RecallOptions {
    fn default() -> Self {
        Self {
            query: String::new(),
            scene_id: None,
            intent: RecallIntent::Auto,
            mode: RecallMode::Character,
            max_knowledge: 5,
            max_episodes: 5,
            max_commitments: 5,
            max_relationships: 10,
            max_summaries: 2,
            include_closed: false,
            include_observations: true,
            observed_only: false,
            belief_perspective: None,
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

    /// v0.4 兼容的世界 / scope 视图；显式选择才返回 holder=None 的客观事实与 scope 内 Episode。
    pub fn world(query: impl Into<String>) -> Self {
        Self {
            mode: RecallMode::World,
            ..Self::new(query)
        }
    }

    /// 设置认知边界。
    pub fn mode(mut self, mode: RecallMode) -> Self {
        self.mode = mode;
        self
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

    /// 设置摘要上限。
    pub fn max_summaries(mut self, max: usize) -> Self {
        self.max_summaries = max;
        self
    }

    /// 是否纳入角色观察（默认为 true）。
    pub fn include_observations(mut self, include: bool) -> Self {
        self.include_observations = include;
        self
    }

    /// 只返回该角色明确观察过的 Episode。
    pub fn observed_only(mut self, only: bool) -> Self {
        self.observed_only = only;
        self
    }

    /// 只检索该精确嵌套视角链的知识；单层 `["alice"]` 不匹配 `["alice", "bob"]`。
    pub fn belief_perspective<I, S>(mut self, holders: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.belief_perspective = Some(holders.into_iter().map(Into::into).collect());
        self
    }

    /// 纳入已归档知识 / Episode 与已关闭承诺。
    pub fn include_closed(mut self, include: bool) -> Self {
        self.include_closed = include;
        self
    }
}

/// 召回来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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
    /// 可追溯的章节 / 任务摘要。
    Summary,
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
    /// 可追溯的章节 / 任务 / 会话摘要。
    pub summaries: Vec<StorySummary>,
    /// 已返回 Episode 对应的该角色 Active 观察，不包含其他角色的观察。
    pub observations: BTreeMap<String, Observation>,
    /// 该角色所属阵营。
    pub factions: Vec<Faction>,
    /// 该角色自己持有的阵营声望评价。
    pub faction_reputations: Vec<FactionReputation>,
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

/// 宿主真实游戏存档的显式引用；只做绑定 / 核对，不把宿主状态复制进本库。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostStateRef {
    /// 宿主自己的存档槽 / 状态 ID（不透明字符串，不要求是本库 save_id）。
    pub state_id: String,
    /// 宿主存档的修订号 / 代数。
    pub revision: u64,
    /// 可选宿主校验和（例如 SHA-256）；本库只存储并回传，不解释或验证其算法。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

impl HostStateRef {
    /// 创建宿主状态引用；ID 与可选 digest 必须已在宿主侧确定。
    pub fn new(state_id: impl Into<String>, revision: u64) -> Self {
        Self {
            state_id: state_id.into(),
            revision,
            digest: None,
        }
    }

    /// 附带宿主校验和；空字符串会被保存 API 拒绝。
    pub fn digest(mut self, digest: impl Into<String>) -> Self {
        self.digest = Some(digest.into());
        self
    }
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
    /// 与此记忆槽绑定的宿主真实存档引用；v0.6 及以前旧槽为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_state: Option<HostStateRef>,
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
    /// 此槽绑定的宿主真实存档引用（原样回传）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_state: Option<HostStateRef>,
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
    /// 恢复的记忆槽所绑定的宿主状态引用；宿主应在恢复自己的状态前 / 后核对。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_state: Option<HostStateRef>,
}

/// 读取原子存档包的结果：完整游戏 / 记忆已恢复，并附经摘要核验的宿主状态字节。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameBundleLoadReport {
    /// 与普通 `load_game` 相同的记忆、安全槽和宿主绑定恢复报告。
    pub game: GameLoadReport,
    /// 与该保存槽绑定的宿主状态原始字节，已核验等于保存时登记的 SHA-256。
    pub host_payload: Vec<u8>,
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
    /// 观察记录总数（含已撤回）。
    pub observation_count: usize,
    /// Active 观察数。
    pub active_observation_count: usize,
    /// 叙事摘要总数（含已失效）。
    pub summary_count: usize,
    /// Active 叙事摘要数。
    pub active_summary_count: usize,
    /// 承诺计划步骤总数。
    pub commitment_step_count: usize,
    /// 关系事件历史条数。
    pub relationship_event_count: usize,
    /// 承诺事件历史条数。
    pub commitment_event_count: usize,
    /// 幂等事件回执数。
    pub event_receipt_count: usize,
    /// 按角色使用的记忆强度记录数。
    pub memory_usage_count: usize,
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
    /// 缓冲的观察新增 / 撤回数。
    pub observation_changes: usize,
    /// 缓冲的叙事摘要新增 / 修改 / 失效数。
    pub summary_changes: usize,
    /// 缓冲的记忆使用计数更新数。
    pub usage_changes: usize,
    /// 缓冲的幂等事件回执数。
    pub event_changes: usize,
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

/// 计划步骤状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitmentStepStatus {
    /// 尚未完成。
    Pending,
    /// 已完成。
    Done,
    /// 已跳过（可选步骤或不再适用）。
    Skipped,
    /// 受阻，仍需宿主处理。
    Blocked,
}

/// 新增计划步骤的请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitmentStepRequest {
    /// 可选显式 ID；无则由游戏层稳定生成。
    pub step_id: Option<String>,
    /// 步骤内容。
    pub description: String,
    /// 可选完成条件。
    pub condition: Option<String>,
    /// 是否可跳过而不影响承诺完成度。
    pub optional: bool,
    /// 可选步骤截止游戏时间。
    pub due_at: Option<i64>,
}

impl CommitmentStepRequest {
    /// 创建待办步骤。
    pub fn new(description: impl Into<String>) -> Self {
        Self {
            step_id: None,
            description: description.into(),
            condition: None,
            optional: false,
            due_at: None,
        }
    }

    /// 指定显式步骤 ID。
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.step_id = Some(id.into());
        self
    }

    /// 设置完成条件。
    pub fn condition(mut self, condition: impl Into<String>) -> Self {
        self.condition = Some(condition.into());
        self
    }

    /// 标记为可选步骤。
    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    /// 设置步骤截止游戏时间。
    pub fn due_at(mut self, game_time: i64) -> Self {
        self.due_at = Some(game_time);
        self
    }
}

/// 已持久化的计划步骤。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitmentStep {
    /// 稳定步骤 ID（在同一承诺内唯一）。
    pub step_id: String,
    /// 步骤内容。
    pub description: String,
    /// 完成条件。
    pub condition: Option<String>,
    /// 是否可跳过。
    pub optional: bool,
    /// 步骤截止游戏时间。
    pub due_at: Option<i64>,
    /// 当前状态。
    pub status: CommitmentStepStatus,
    /// 最近一次状态变更回合。
    pub updated_turn: Option<u64>,
    /// 最近一次变更的说明 / 证据。
    pub note: Option<String>,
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
    /// 计划步骤；初始均 Pending，同一承诺内 step_id 必须唯一。
    #[serde(default)]
    pub steps: Vec<CommitmentStepRequest>,
    /// 除 owner / counterparty 外，明确知道此承诺的角色；Character 模式只向这些人召回。
    #[serde(default)]
    pub known_to: Vec<String>,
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
            steps: Vec::new(),
            known_to: Vec::new(),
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

    /// 追加一个计划步骤。
    pub fn step(mut self, step: CommitmentStepRequest) -> Self {
        self.steps.push(step);
        self
    }

    /// 追加多个计划步骤。
    pub fn steps<I>(mut self, steps: I) -> Self
    where
        I: IntoIterator<Item = CommitmentStepRequest>,
    {
        self.steps.extend(steps);
        self
    }

    /// 指定额外知情人（owner / counterparty 始终可见）。
    pub fn known_to<I, S>(mut self, actors: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.known_to.extend(actors.into_iter().map(Into::into));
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
    /// 重谈原因 / 证据说明。
    pub reason: Option<String>,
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

    /// 设置本次重谈的原因。
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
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
    /// 有序计划步骤；旧数据缺省为空。
    #[serde(default)]
    pub steps: Vec<CommitmentStep>,
    /// 除 owner / counterparty 外明确知情的角色。
    #[serde(default)]
    pub known_to: Vec<String>,
    /// 最近一次证据化结算的原因（Fulfilled / Broken / Cancelled）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_resolution_reason: Option<String>,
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
    /// 最近一次变化的原因（由宿主提供，不是模型推断）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reason: Option<String>,
    /// 是否明确拥有私下态度；只设置公开立场的记录由系统创建中性私下占位时为 false。
    #[serde(default = "default_true")]
    pub private_explicit: bool,
    /// 公开表现 / 立场的态度；与私下 `attitude` 分离。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_attitude: Option<Attitude>,
    /// 最近更新公开态度的回合。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_updated_turn: Option<u64>,
    /// 最近一次公开态度变化原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_last_reason: Option<String>,
}

/// 关系写入的因果上下文。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationshipContext {
    /// 变化原因。
    pub reason: Option<String>,
    /// 支撑这次变化的已提交 / 本回合已缓冲 Episode。
    pub episode_id: Option<String>,
}

impl RelationshipContext {
    /// 空上下文。
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置原因。
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// 关联一条事件证据。
    pub fn episode(mut self, episode_id: impl Into<String>) -> Self {
        self.episode_id = Some(episode_id.into());
        self
    }
}

/// 关系变化类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipEventKind {
    /// 完整设置。
    Set,
    /// 增量调整。
    Adjusted,
    /// 移除态度。
    Removed,
}

/// 关系历史操作的是私下态度还是公开立场。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipChannel {
    /// 私下态度（v0.4 默认）。
    #[default]
    Private,
    /// 公开表现 / 立场。
    Public,
}

/// 只追加的关系变化历史。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelationshipEvent {
    /// 稳定事件 ID。
    pub event_id: String,
    /// 态度持有者。
    pub from: String,
    /// 态度对象。
    pub to: String,
    /// 变化类别。
    pub kind: RelationshipEventKind,
    /// 操作通道：私下态度或公开立场。
    #[serde(default)]
    pub channel: RelationshipChannel,
    /// 变化前态度；此前不存在时为 None。
    pub before: Option<Attitude>,
    /// 变化后态度；移除时为 None。
    pub after: Option<Attitude>,
    /// 原因。
    pub reason: Option<String>,
    /// 证据 Episode ID。
    pub episode_id: Option<String>,
    /// 发生回合。
    pub turn: u64,
    /// 发生游戏时间。
    pub game_time: i64,
}

/// 承诺 / 计划历史事件类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitmentEventKind {
    /// 新建。
    Created,
    /// 摘要 / 对方 / 到期时间重谈。
    Updated,
    /// 状态变化。
    StatusChanged,
    /// 计划步骤新增或状态变化。
    StepChanged,
}

/// 只追加的承诺 / 计划历史。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitmentEvent {
    /// 稳定事件 ID。
    pub event_id: String,
    /// 所属承诺。
    pub commitment_id: String,
    /// 类别。
    pub kind: CommitmentEventKind,
    /// 变化前状态。
    pub from_status: Option<CommitmentStatus>,
    /// 变化后状态。
    pub to_status: CommitmentStatus,
    /// 原因。
    pub reason: Option<String>,
    /// 变更细节（例如步骤 ID / 新到期时间）。
    pub detail: Option<String>,
    /// 支持本次状态变化的已提交 / 本回合缓冲 Episode 证据。
    #[serde(default)]
    pub evidence_episode_ids: Vec<String>,
    /// 发生回合。
    pub turn: u64,
    /// 发生游戏时间。
    pub game_time: i64,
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
    /// 应用的观察新增 / 撤回数。
    #[serde(default)]
    pub observations_applied: usize,
    /// 应用 / 修订 / 失效的摘要数。
    #[serde(default)]
    pub summaries_applied: usize,
    /// 追加的关系历史事件数。
    #[serde(default)]
    pub relationship_events_applied: usize,
    /// 追加的承诺历史事件数。
    #[serde(default)]
    pub commitment_events_applied: usize,
    /// 更新的角色记忆使用记录数。
    #[serde(default)]
    pub usage_updates_applied: usize,
    /// 新增的幂等事件回执数。
    #[serde(default)]
    pub event_receipts_applied: usize,
    /// 新增的摘要历史快照数。
    #[serde(default)]
    pub summary_revisions_applied: usize,
    /// 新增的 Episode 撤回 / 更正记录数。
    #[serde(default)]
    pub episode_corrections_applied: usize,
    /// 新增的触发幂等回执数。
    #[serde(default)]
    pub trigger_receipts_applied: usize,
    /// 新增的角色级遗忘 / 屏蔽数。
    #[serde(default)]
    pub actor_suppressions_applied: usize,
    /// 更新的阵营声望记录数。
    #[serde(default)]
    pub faction_reputations_applied: usize,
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

/// 角色获知一条事件的渠道。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationChannel {
    /// 亲历。
    Witnessed,
    /// 听他人说（可能是谣言 / 谎言）。
    Heard,
    /// 阅读到。
    Read,
    /// 由已知信息推断。
    Inferred,
}

impl ObservationChannel {
    /// 面向提示与解释的中文标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Witnessed => "亲历",
            Self::Heard => "听说",
            Self::Read => "读到",
            Self::Inferred => "推断",
        }
    }

    fn default_confidence(self) -> f32 {
        match self {
            Self::Witnessed => 1.0,
            Self::Read => 0.9,
            Self::Heard => 0.7,
            Self::Inferred => 0.5,
        }
    }

    pub(super) fn boost_weight(self) -> f64 {
        match self {
            Self::Witnessed => 0.15,
            Self::Read => 0.10,
            Self::Heard => 0.05,
            Self::Inferred => 0.02,
        }
    }

    pub(super) fn precedence(self) -> u8 {
        match self {
            Self::Witnessed => 4,
            Self::Read => 3,
            Self::Heard => 2,
            Self::Inferred => 1,
        }
    }
}

/// 角色观察的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationStatus {
    /// 当前仍生效。
    Active,
    /// 已撤回，不再参与默认召回，但记录仍保留供审计。
    Retracted,
}

/// 新增一条角色观察的请求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservationRequest {
    /// 可选显式 ID；无则由游戏层生成。
    pub observation_id: Option<String>,
    /// 获知者角色 ID。
    pub actor_id: String,
    /// 被观察到的事件 ID；可引用本回合已经缓冲的 Episode。
    pub episode_id: String,
    /// 获知渠道。
    pub channel: ObservationChannel,
    /// 来源角色（例如告诉该角色的人）。
    pub source_actor_id: Option<String>,
    /// 自由来源说明（书、物件、流言等）。
    pub source_note: Option<String>,
    /// 置信度 `[0,1]`。
    pub confidence: f32,
    /// 获知游戏时间；默认当前回合时间。
    pub learned_at: Option<i64>,
}

impl ObservationRequest {
    /// 创建观察请求；默认置信度按渠道取值（亲历 1.0 / 读到 0.9 / 听说 0.7 / 推断 0.5）。
    pub fn new(
        actor_id: impl Into<String>,
        episode_id: impl Into<String>,
        channel: ObservationChannel,
    ) -> Self {
        Self {
            observation_id: None,
            actor_id: actor_id.into(),
            episode_id: episode_id.into(),
            channel,
            source_actor_id: None,
            source_note: None,
            confidence: channel.default_confidence(),
            learned_at: None,
        }
    }

    /// 指定显式 ID。
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.observation_id = Some(id.into());
        self
    }

    /// 指定来源角色。
    pub fn source_actor(mut self, actor_id: impl Into<String>) -> Self {
        self.source_actor_id = Some(actor_id.into());
        self
    }

    /// 指定自由来源说明。
    pub fn source_note(mut self, note: impl Into<String>) -> Self {
        self.source_note = Some(note.into());
        self
    }

    /// 设置置信度。
    pub fn confidence(mut self, confidence: f32) -> Self {
        self.confidence = confidence;
        self
    }

    /// 设置获知游戏时间。
    pub fn learned_at(mut self, game_time: i64) -> Self {
        self.learned_at = Some(game_time);
        self
    }
}

/// 从一个已存在的 Active 观察向另一角色转述 / 传播同一条事件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetellObservationRequest {
    /// 转述所依据的说话者 / 作者观察 ID。
    pub source_observation_id: String,
    /// 听到 / 读到转述的角色。
    pub listener_actor_id: String,
    /// 可选显式新观察 ID。
    pub observation_id: Option<String>,
    /// 新渠道；默认 Heard。
    pub channel: ObservationChannel,
    /// 可选置信度；默认 `source.confidence × 0.8`，每多一手衰减。
    pub confidence: Option<f32>,
    /// 可选新来源说明（例如“Bob 在酒馆说”）。
    pub source_note: Option<String>,
}

impl RetellObservationRequest {
    /// 向 listener 转述 source_observation_id 对应的内容，默认渠道 Heard。
    pub fn new(
        source_observation_id: impl Into<String>,
        listener_actor_id: impl Into<String>,
    ) -> Self {
        Self {
            source_observation_id: source_observation_id.into(),
            listener_actor_id: listener_actor_id.into(),
            observation_id: None,
            channel: ObservationChannel::Heard,
            confidence: None,
            source_note: None,
        }
    }

    /// 指定新观察 ID。
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.observation_id = Some(id.into());
        self
    }

    /// 设置新渠道。
    pub fn channel(mut self, channel: ObservationChannel) -> Self {
        self.channel = channel;
        self
    }

    /// 覆盖默认衰减置信度。
    pub fn confidence(mut self, confidence: f32) -> Self {
        self.confidence = Some(confidence);
        self
    }

    /// 设置新来源说明。
    pub fn source_note(mut self, note: impl Into<String>) -> Self {
        self.source_note = Some(note.into());
        self
    }
}

/// 一个角色对一条事件的具体获知记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    /// 稳定观察 ID。
    pub observation_id: String,
    /// 获知者。
    pub actor_id: String,
    /// 被获知的事件。
    pub episode_id: String,
    /// 获知渠道。
    pub channel: ObservationChannel,
    /// 来源角色。
    pub source_actor_id: Option<String>,
    /// 自由来源说明。
    pub source_note: Option<String>,
    /// 置信度 `[0,1]`。
    pub confidence: f32,
    /// 获知游戏时间。
    pub learned_at: i64,
    /// 当前状态。
    pub status: ObservationStatus,
    /// 创建回合。
    pub created_turn: u64,
    /// 最近更新回合。
    pub updated_turn: u64,
    /// 撤回回合。
    pub retracted_turn: Option<u64>,
    /// 撤回原因。
    pub retraction_reason: Option<String>,
    /// 这条观察是从哪条观察转述 / 传播而来；直接观察为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_from_observation_id: Option<String>,
    /// 转述手数：直接观察为 0，每转述一次加 1。
    #[serde(default)]
    pub hop_count: u8,
    /// 最初获知该事件的观察者；v0.5 旧数据为 None（按直接观察者处理）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_actor_id: Option<String>,
}

/// 叙事摘要种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorySummaryKind {
    /// 章节摘要。
    Chapter,
    /// 任务摘要。
    Quest,
    /// 会话摘要。
    Session,
    /// 故事弧摘要。
    Arc,
}

impl StorySummaryKind {
    /// 面向提示与解释的中文标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Chapter => "章节",
            Self::Quest => "任务",
            Self::Session => "会话",
            Self::Arc => "故事弧",
        }
    }
}

/// 叙事摘要状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorySummaryStatus {
    /// 当前有效。
    Active,
    /// 已显式失效（被更正 / 替代）。
    Invalidated,
}

/// 新建或修订一条叙事摘要的请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorySummaryRequest {
    /// 可选显式 ID；指定已存在的 Active ID 表示修订并增加 revision。
    pub summary_id: Option<String>,
    /// 摘要种类。
    pub kind: StorySummaryKind,
    /// 标题。
    pub title: String,
    /// 摘要正文。
    pub summary: String,
    /// 可见 scope。
    pub scope: String,
    /// 可追溯的 Episode 证据 ID，至少一条且必须已存在或本回合已缓冲。
    pub episode_ids: Vec<String>,
    /// 重要度 `1..=5`。
    pub importance: u8,
    /// 标签。
    pub tags: Vec<String>,
    /// 摘要有效开始游戏时间（含）。
    pub valid_from: Option<i64>,
    /// 摘要有效结束游戏时间（含）。
    pub valid_until: Option<i64>,
    /// 明确能读到这份摘要的角色。留空时按 scope 的当前角色集合自动推导并固化。
    #[serde(default)]
    pub visible_to: Vec<String>,
}

impl StorySummaryRequest {
    /// 创建需要证据的摘要请求。
    pub fn new(
        kind: StorySummaryKind,
        title: impl Into<String>,
        summary: impl Into<String>,
        episode_ids: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            summary_id: None,
            kind,
            title: title.into(),
            summary: summary.into(),
            scope: WORLD_SCOPE.to_string(),
            episode_ids: episode_ids.into_iter().map(Into::into).collect(),
            importance: 3,
            tags: Vec::new(),
            valid_from: None,
            valid_until: None,
            visible_to: Vec::new(),
        }
    }

    /// 指定显式 ID（也用于修订已有 Active 摘要）。
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.summary_id = Some(id.into());
        self
    }

    /// 设置 scope。
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = scope.into();
        self
    }

    /// 设置重要度。
    pub fn importance(mut self, importance: u8) -> Self {
        self.importance = importance;
        self
    }

    /// 追加标签。
    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.tags.push(tag.into());
        self
    }

    /// 设置有效时间范围。
    pub fn valid_range(mut self, from: Option<i64>, until: Option<i64>) -> Self {
        self.valid_from = from;
        self.valid_until = until;
        self
    }

    /// 指定能读到摘要的角色；每个读者都必须能通过 scope / Active 观察看到所有证据。
    pub fn visible_to<I, S>(mut self, actors: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.visible_to.extend(actors.into_iter().map(Into::into));
        self
    }
}

/// 可追溯、可修订、可失效的章节 / 任务摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorySummary {
    /// 稳定摘要 ID。
    pub summary_id: String,
    /// 种类。
    pub kind: StorySummaryKind,
    /// 标题。
    pub title: String,
    /// 摘要正文。
    pub summary: String,
    /// 可见 scope。
    pub scope: String,
    /// 证据 Episode ID。
    pub episode_ids: Vec<String>,
    /// 重要度 `1..=5`。
    pub importance: u8,
    /// 标签。
    pub tags: Vec<String>,
    /// 有效开始游戏时间（含）。
    pub valid_from: Option<i64>,
    /// 有效结束游戏时间（含）。
    pub valid_until: Option<i64>,
    /// 当前状态。
    pub status: StorySummaryStatus,
    /// 替代它的新摘要 ID。
    pub superseded_by: Option<String>,
    /// 失效原因。
    pub invalidation_reason: Option<String>,
    /// 修订号，从 1 起。
    pub revision: u32,
    /// 创建回合。
    pub created_turn: u64,
    /// 最近更新回合。
    pub updated_turn: u64,
    /// 创建时游戏时间。
    pub created_game_time: i64,
    /// 最近更新游戏时间。
    pub updated_game_time: i64,
    /// 明确读者；空值表示 v0.4 旧摘要，只在 World 模式按 scope 可见。
    #[serde(default)]
    pub visible_to: Vec<String>,
}

/// 摘要某个修订版本的不可变快照，供回看角色过去相信过什么。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorySummaryRevision {
    /// 当时完整的摘要（含状态、证据、读者等）。
    pub summary: StorySummary,
    /// 快照写入回合。
    pub recorded_turn: u64,
    /// 快照写入游戏时间。
    pub recorded_game_time: i64,
}

impl StorySummary {
    /// 当前游戏时间下是否可作为有效记忆召回（Active 且在有效时间窗内）。
    pub fn is_effective(&self, game_time: i64) -> bool {
        self.status == StorySummaryStatus::Active
            && self.valid_from.is_none_or(|from| from <= game_time)
            && self.valid_until.is_none_or(|until| game_time <= until)
    }
}

/// 一条角色对某类记忆的累计使用情况。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryUsage {
    /// 使用记忆的角色。
    pub actor_id: String,
    /// 记忆来源类型。
    pub source: RecallSource,
    /// 记忆对象 ID（关系为 `from->to`）。
    pub memory_id: String,
    /// 由触发式召回记录的累计次数。
    pub recall_count: u32,
    /// 最近一次触发召回回合。
    pub last_recalled_turn: u64,
    /// 最近一次触发召回的游戏时间。
    pub last_recalled_game_time: i64,
    /// 宿主确认“实际用到了”的次数。
    #[serde(default)]
    pub used_count: u32,
    /// 宿主确认“被返回但不应采用 / 无关”的次数。
    #[serde(default)]
    pub ignored_count: u32,
}

impl MemoryUsage {
    /// 推算到 `current_turn` 的使用强度。实际使用权重高于被返回，明确忽略会降权：
    /// `ln(1 + recall_count + 2*used_count) × 0.5^(age/8) × clamp(1 + 0.15*used - 0.10*ignored, 0.25, 4)`。
    pub fn strength(&self, current_turn: u64) -> f32 {
        if self.recall_count == 0 {
            return 0.0;
        }
        let age = current_turn.saturating_sub(self.last_recalled_turn) as f32;
        let recency = 0.5_f32.powf(age / 8.0);
        let evidence = self
            .recall_count
            .saturating_add(self.used_count.saturating_mul(2)) as f32;
        let feedback = (1.0 + 0.15 * self.used_count as f32 - 0.10 * self.ignored_count as f32)
            .clamp(0.25, 4.0);
        evidence.ln_1p() * recency * feedback
    }
}

/// 触发式召回的游戏事件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecallTriggerKind {
    /// 进入场景。
    SceneEnter,
    /// 遇到角色；需要 `cue` 指定对方 ID / 名称。
    MeetActor,
    /// 对话出现线索；需要 `cue`。
    DialogueCue,
    /// 行动失败；需要 `cue`，默认使用 Reflection 意图。
    ActionFailure,
    /// 承诺临期 / 到期检查；默认使用 Planning 意图。
    CommitmentDue,
    /// 宿主手动触发。
    Manual,
}

/// 触发式召回的请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerRecallRequest {
    /// 被召回角色。
    pub actor_id: String,
    /// 游戏事件类型。
    pub trigger: RecallTriggerKind,
    /// 触发线索；`None` 时使用 `options.query`。
    pub cue: Option<String>,
    /// 承诺到期提醒窗口（向前看多少游戏时间，可为 0 只含已到期 / 此时到期）。
    pub due_window: i64,
    /// 具体召回选项。
    pub options: RecallOptions,
    /// 可选调用方幂等键；同键同请求重放不再增加使用次数，同键异请求拒绝。
    #[serde(default)]
    pub trigger_id: Option<String>,
}

impl TriggerRecallRequest {
    /// 以默认召回选项创建触发请求。
    pub fn new(actor_id: impl Into<String>, trigger: RecallTriggerKind) -> Self {
        Self {
            actor_id: actor_id.into(),
            trigger,
            cue: None,
            due_window: 0,
            options: RecallOptions::default(),
            trigger_id: None,
        }
    }

    /// 设置触发线索。
    pub fn cue(mut self, cue: impl Into<String>) -> Self {
        self.cue = Some(cue.into());
        self
    }

    /// 设置承诺到期提醒窗口。
    pub fn due_window(mut self, window: i64) -> Self {
        self.due_window = window;
        self
    }

    /// 替换召回选项。
    pub fn options(mut self, options: RecallOptions) -> Self {
        self.options = options;
        self
    }

    /// 设置调用方触发幂等键。
    pub fn id(mut self, trigger_id: impl Into<String>) -> Self {
        self.trigger_id = Some(trigger_id.into());
        self
    }
}

/// 一次触发式召回的结果。
#[derive(Debug, Clone, Serialize)]
pub struct TriggeredRecall {
    /// 触发类型。
    pub trigger: RecallTriggerKind,
    /// 本次按角色可见性组装的召回。
    pub bundle: RecallBundle,
    /// 该角色可见且在提醒窗口内到期的 Open 承诺。
    pub reminders: Vec<Commitment>,
    /// 该角色可见的 Open 承诺中，在提醒窗口内到期的未完成 / 受阻计划步骤。
    pub step_reminders: Vec<CommitmentStepReminder>,
    /// 本次新写入的角色使用记录数。
    pub usage_recorded: usize,
    /// 幂等键；未指定为 None。
    pub trigger_id: Option<String>,
    /// `true` 表示命中旧触发回执，本次未增加使用强度。
    pub replayed: bool,
}

/// 触发召回的幂等回执；只保存请求绑定与时间，不复制整份召回结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerReceipt {
    /// 调用方触发 ID。
    pub trigger_id: String,
    /// 被召回角色。
    pub actor_id: String,
    /// 规范化请求的 SHA-256。
    pub request_sha256: String,
    /// 首次触发回合。
    pub recalled_turn: u64,
    /// 首次触发游戏时间。
    pub recalled_game_time: i64,
}

/// 宿主对一条已返回记忆的实际使用反馈。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryFeedback {
    /// 角色确实在回答 / 决策中使用了它。
    Used,
    /// 被返回但不相关 / 不应采用。
    Ignored,
}

/// 一条 Episode 的事实性撤回 / 更正；Episode 本体仍保留用于审计。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeCorrection {
    /// 被撤回 / 更正的 Episode ID。
    pub episode_id: String,
    /// 是否用新事件替代。
    pub superseded_by: Option<String>,
    /// 原因。
    pub reason: String,
    /// 操作回合。
    pub turn: u64,
    /// 操作游戏时间。
    pub game_time: i64,
}

/// 角色级的明确遗忘 / 屏蔽；不删共享存储，只对指定角色隐藏并停止加权。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActorMemorySuppression {
    /// 遗忘该记忆的角色。
    pub actor_id: String,
    /// 记忆来源。
    pub source: RecallSource,
    /// 记忆对象 ID。
    pub memory_id: String,
    /// 遗忘原因。
    pub reason: String,
    /// 操作回合。
    pub turn: u64,
    /// 操作游戏时间。
    pub game_time: i64,
}

/// 自动角色遗忘策略：默认只选择已有使用记录的低强度旧记忆；
/// 可选 `unrecalled_min_age_turns` 额外覆盖从未触发 Episode 召回的旧 Active 观察。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActorForgettingPolicy {
    /// 考虑的记忆来源。
    pub sources: Vec<RecallSource>,
    /// 距最近一次召回至少经过多少回合。
    pub min_age_turns: u64,
    /// 使用强度不高于此值才遗忘。
    pub max_strength: f32,
    /// 可选冷启动遗忘：角色的 Active 观察从未触发过 Episode 召回时，
    /// 按观察创建回合计时，至少经过这么多回合同样可遗忘。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unrecalled_min_age_turns: Option<u64>,
}

impl ActorForgettingPolicy {
    /// 创建覆盖五类记忆的策略。
    pub fn new(max_strength: f32, min_age_turns: u64) -> Self {
        Self {
            sources: vec![
                RecallSource::Knowledge,
                RecallSource::Episode,
                RecallSource::Commitment,
                RecallSource::Relationship,
                RecallSource::Summary,
            ],
            min_age_turns,
            max_strength,
            unrecalled_min_age_turns: None,
        }
    }

    /// 只考虑指定来源。
    pub fn sources(mut self, sources: impl IntoIterator<Item = RecallSource>) -> Self {
        self.sources = sources.into_iter().collect();
        self
    }

    /// 启用冷启动遗忘：从未触发召回的 Active 观察，在创建回合达到阈值时也可遗忘。
    /// 只影响 `sources` 含 `RecallSource::Episode` 的策略。
    pub fn unrecalled_min_age_turns(mut self, turns: u64) -> Self {
        self.unrecalled_min_age_turns = Some(turns);
        self
    }
}

/// 一次自动角色遗忘预览的候选：既有使用强度低的旧记忆，也有可选的冷启动观察。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActorForgettingCandidate {
    /// 将对其隐藏记忆的角色。
    pub actor_id: String,
    /// 被考虑的召回来源。
    pub source: RecallSource,
    /// 来源内的记忆 ID（Episode 遗忘时是 episode_id）。
    pub memory_id: String,
    /// 最近一次触发召回的回合；从未召回为 None。
    pub last_recalled_turn: Option<u64>,
    /// 距最近召回（或对冷启动观察：距观察创建）的回合数。
    pub age_turns: u64,
    /// 当前使用强度；冷启动 / 从未召回为 None。
    pub strength: Option<f32>,
}

/// 一个阵营及其成员。阵营本身在所有角色间可见，声望是角色持有的评价。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Faction {
    /// 稳定阵营 ID。
    pub faction_id: String,
    /// 显示名称。
    pub name: String,
    /// 成员角色 ID。
    pub members: Vec<String>,
    /// 建立回合。
    pub created_turn: u64,
}

/// 角色对某阵营的声望评价，`value ∈ [-1, 1]`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactionReputation {
    /// 评价持有者。
    pub actor_id: String,
    /// 被评价阵营。
    pub faction_id: String,
    /// 声望值。
    pub value: f32,
    /// 最近变化原因。
    pub reason: Option<String>,
    /// 最近更新回合。
    pub updated_turn: u64,
    /// 最近更新游戏时间。
    pub updated_game_time: i64,
}

/// 地点图节点；相邻距离是游戏时间单位。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationNode {
    /// 稳定地点 ID。
    pub location_id: String,
    /// 显示名称。
    pub name: String,
    /// 邻接地点 → 距离（非负整数）。
    pub links: BTreeMap<String, i64>,
}

/// 游戏层一致性审计发现；审计只读，不自动修改记忆。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameAuditIssue {
    /// 机器可读问题类别。
    pub code: String,
    /// 面向作者的说明。
    pub message: String,
    /// 相关对象 ID。
    pub memory_ids: Vec<String>,
}

/// 游戏层一致性审计结果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameAuditReport {
    /// 发现的问题；空表示主要一致性检查通过，不代表内容真实。
    pub issues: Vec<GameAuditIssue>,
}

/// 一条计划步骤到期提醒。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitmentStepReminder {
    /// 所属承诺。
    pub commitment_id: String,
    /// 计划步骤。
    pub step_id: String,
    /// 步骤内容。
    pub description: String,
    /// 是否可选步骤。
    pub optional: bool,
    /// 到期游戏时间。
    pub due_at: i64,
    /// 当前游戏时间是否已晚于 due_at。
    pub overdue: bool,
}

/// 幂等事件入口请求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventIngestRequest {
    /// 调用方提供的去重键；相同键 + 相同正文幂等返回旧回执。
    pub idempotency_key: String,
    /// 要记录的事件。
    pub episode: EpisodeRequest,
    /// 上游世界事件 ID。
    pub source_event_id: Option<String>,
    /// 因果父事件 ID；必须已存在或本回合更早缓冲。
    pub parent_event_ids: Vec<String>,
    /// 同源事件序号，用于同分召回的确定性先后。
    pub sequence: Option<u64>,
}

impl EventIngestRequest {
    /// 创建带去重键的事件入口。
    pub fn new(idempotency_key: impl Into<String>, episode: EpisodeRequest) -> Self {
        Self {
            idempotency_key: idempotency_key.into(),
            episode,
            source_event_id: None,
            parent_event_ids: Vec::new(),
            sequence: None,
        }
    }

    /// 设置上游事件 ID。
    pub fn source_event_id(mut self, source_event_id: impl Into<String>) -> Self {
        self.source_event_id = Some(source_event_id.into());
        self
    }

    /// 追加一个因果父事件。
    pub fn caused_by(mut self, episode_id: impl Into<String>) -> Self {
        self.parent_event_ids.push(episode_id.into());
        self
    }

    /// 设置同源事件序号。
    pub fn sequence(mut self, sequence: u64) -> Self {
        self.sequence = Some(sequence);
        self
    }
}

/// 幂等事件入口的持久回执，也是 Episode 的因果元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventReceipt {
    /// 去重键。
    pub idempotency_key: String,
    /// 实际持久化的 Episode ID。
    pub episode_id: String,
    /// 上游世界事件 ID。
    pub source_event_id: Option<String>,
    /// 因果父事件 ID。
    pub parent_event_ids: Vec<String>,
    /// 同源事件序号。
    pub sequence: Option<u64>,
    /// 原始请求正文的 SHA-256；用于拒绝同键不同正文。
    pub payload_sha256: String,
    /// 接收回合。
    pub ingested_turn: u64,
    /// 接收时游戏时间。
    pub ingested_game_time: i64,
}

/// 幂等事件入口结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventIngestResult {
    /// 新生成或复用的回执。
    pub receipt: EventReceipt,
    /// `true` 表示此去重键已处理过，本次未新增 Episode。
    pub replayed: bool,
}

/// 一条事件的直接因果邻接；只含显式记录的边，不推断、不做传递闭包。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeCausality {
    /// 查询的事件 ID。
    pub episode_id: String,
    /// 本事件显式声明的直接前置事件 ID。
    pub cause_episode_ids: Vec<String>,
    /// 其他已保留或本回合缓冲事件中，显式把本事件列为前置的事件 ID。
    pub outcome_episode_ids: Vec<String>,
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
    #[serde(default)]
    pub(crate) observations: BTreeMap<String, Observation>,
    #[serde(default)]
    pub(crate) summaries: BTreeMap<String, StorySummary>,
    #[serde(default)]
    pub(crate) relationship_events: Vec<RelationshipEvent>,
    #[serde(default)]
    pub(crate) commitment_events: Vec<CommitmentEvent>,
    #[serde(default)]
    pub(crate) memory_usage: BTreeMap<String, MemoryUsage>,
    #[serde(default)]
    pub(crate) event_receipts: BTreeMap<String, EventReceipt>,
    /// 每个摘要 ID 的历史修订快照。
    #[serde(default)]
    pub(crate) summary_revisions: BTreeMap<String, Vec<StorySummaryRevision>>,
    /// Episode 的撤回 / 更正标记。
    #[serde(default)]
    pub(crate) episode_corrections: BTreeMap<String, EpisodeCorrection>,
    /// 触发召回幂等回执。
    #[serde(default)]
    pub(crate) trigger_receipts: BTreeMap<String, TriggerReceipt>,
    /// 角色级明确遗忘 / 屏蔽。
    #[serde(default)]
    pub(crate) actor_suppressions: BTreeMap<String, ActorMemorySuppression>,
    #[serde(default)]
    pub(crate) factions: BTreeMap<String, Faction>,
    #[serde(default)]
    pub(crate) faction_reputations: BTreeMap<String, FactionReputation>,
    #[serde(default)]
    pub(crate) locations: BTreeMap<String, LocationNode>,
}
