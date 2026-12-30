//! 游戏事件记忆（Episode）：NPC 的对话、行动、承诺与目击。
//!
//! 知识层保存“事实 / 信念”，Episode 层保存“何时、何地、谁参与、发生了什么”。
//! 事件是只追加的独立记录，不会因为上下文窗口淘汰而消失；可以按作用域、游戏时间、
//! 参与者、地点、类型与重要度过滤，再用本地 BM25 检索摘要。
//!
//! 这一层不替代归档流水：归档保留原始过程，Episode 是宿主明确记录的可检索剧情事件。

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{MemoryError, Result};
use crate::knowledge::Evidence;
use crate::lifecycle::{
    decay_steps, decayed_importance, LifecycleArchiveReason, LifecycleArchivedItem,
    LifecyclePolicy, LifecycleStatus,
};
use crate::text;
use crate::util;

/// 未显式指定时 `search_episodes` 返回的最大条数。
pub const DEFAULT_EPISODE_TOP_K: usize = 10;
/// 重要度允许的最小值。
pub const MIN_EPISODE_IMPORTANCE: u8 = 1;
/// 重要度允许的最大值。
pub const MAX_EPISODE_IMPORTANCE: u8 = 5;

// Episode 与知识共用同一套短记忆 BM25 默认，避免两套检索器参数漂移。
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.2;
const DEFAULT_KIND: &str = "event";
const DEFAULT_SCOPE: &str = "world";
const DEFAULT_IMPORTANCE: u8 = 3;

fn default_kind() -> String {
    DEFAULT_KIND.to_string()
}

fn default_scope() -> String {
    DEFAULT_SCOPE.to_string()
}

fn default_importance() -> u8 {
    DEFAULT_IMPORTANCE
}

/// 参与者在事件中的类型化角色；与自由文本摘要、标签和任意 `details` 分开保存。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpisodeRole {
    /// 发起或执行动作的角色。
    Actor,
    /// 动作直接承受者 / 状态被改变者。
    Patient,
    /// 动作指向但不一定为其结果承受者的目标角色。
    Target,
    /// 从事件结果获益的角色。
    Beneficiary,
    /// 在场目击但没有被建模为动作对象的角色。
    Witness,
}

/// 一条“某角色在事件中担任某角色”的类型化指派。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EpisodeParticipantRole {
    /// 被指派的参与者 ID。
    pub participant: String,
    /// 该参与者在事件中的角色。
    pub role: EpisodeRole,
}

impl EpisodeParticipantRole {
    /// 创建一条角色指派；保存 / 检索时参与者 ID 只做首尾空白与重复规范化。
    pub fn new(participant: impl Into<String>, role: EpisodeRole) -> Self {
        Self {
            participant: participant.into(),
            role,
        }
    }
}

/// 一条已持久化的游戏事件。
///
/// `game_time` 是宿主定义的游戏内时间刻度（可以是分钟、回合数或任意单调整数），
/// 与 `recorded_at` 的真实保存时间完全分开。`scope` 是不透明的作用域标签，
/// 例如 `world`、`save:slot-1`、`npc:alice`；只有完全相等的规范化作用域才会互相召回。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Episode {
    /// 唯一标识。
    pub episode_id: String,
    /// 宿主定义的游戏内时间刻度。
    pub game_time: i64,
    /// 事件摘要，也是主要的词面检索正文。
    pub summary: String,
    /// 事件类型，如 `dialogue`、`action`、`promise`、`observation`。
    #[serde(default = "default_kind")]
    pub kind: String,
    /// 作用域标签；默认 `world`。
    #[serde(default = "default_scope")]
    pub scope: String,
    /// 参与者标识；检索时要求同时包含过滤条件里的每一位。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub participants: Vec<String>,
    /// 类型化参与者角色；每位角色指派者同时出现在 `participants`，但普通参与者可以没有角色。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub participant_roles: Vec<EpisodeParticipantRole>,
    /// 导致本事件的直接前置 Episode ID（不包含传递闭包）；旧事件缺省为空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caused_by: Vec<String>,
    /// 地点。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// 剧情重要度 `1..=5`，默认 3。
    #[serde(default = "default_importance")]
    pub importance: u8,
    /// 是否固定住、跳过自动生命周期归档。
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned: bool,
    /// 生命周期状态；Archived 仍保留文件，默认事件检索跳过。
    #[serde(default)]
    pub status: LifecycleStatus,
    /// 显式强化次数。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub reinforcement_count: u32,
    /// 最近一次强化时间；旧事件缺省时以事件自身 `game_time` 为锚点。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reinforced_at: Option<i64>,
    /// 标签，也参与词面检索。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// 来源标识。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// 结构化补充信息；核心检索只索引摘要、类型、参与者、地点和标签。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// 实际保存时间（RFC 3339），不是游戏内时间。
    pub recorded_at: String,
}

impl Episode {
    /// 把本事件转换成知识条目可引用的证据。
    pub fn evidence(&self) -> Evidence {
        let mut evidence = Evidence::new("episode", &self.episode_id);
        evidence.at = Some(self.recorded_at.clone());
        evidence
    }

    /// 是否属于正常参与默认检索的 Active 事件。
    pub fn is_active(&self) -> bool {
        self.status == LifecycleStatus::Active
    }

    /// 衰减锚点：最近强化时间，否则事件自身游戏时间。
    pub fn lifecycle_anchor(&self) -> i64 {
        self.last_reinforced_at.unwrap_or(self.game_time)
    }

    /// 在给定游戏时间与衰减周期下的有效重要度；不修改原 `importance`。
    pub fn effective_importance_at(&self, game_time: i64, stale_after: i64) -> u8 {
        decayed_importance(
            self.importance,
            decay_steps(Some(self.lifecycle_anchor()), game_time, stale_after),
        )
    }

    #[cfg(feature = "game")]
    pub(crate) fn request_snapshot(&self) -> EpisodeRequest {
        EpisodeRequest {
            episode_id: Some(self.episode_id.clone()),
            game_time: self.game_time,
            summary: self.summary.clone(),
            kind: self.kind.clone(),
            scope: self.scope.clone(),
            participants: self.participants.clone(),
            participant_roles: self.participant_roles.clone(),
            caused_by: self.caused_by.clone(),
            location: self.location.clone(),
            importance: self.importance,
            pinned: self.pinned,
            tags: self.tags.clone(),
            source: self.source.clone(),
            details: self.details.clone(),
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// 记录一条事件的请求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EpisodeRequest {
    /// 可选显式 ID；不传时生成唯一的 `ep_<16hex>`。
    pub episode_id: Option<String>,
    /// 游戏内时间刻度。
    pub game_time: i64,
    /// 事件摘要。
    pub summary: String,
    /// 事件类型。
    pub kind: String,
    /// 作用域标签。
    pub scope: String,
    /// 参与者。
    pub participants: Vec<String>,
    /// 类型化参与者角色；其参与者自动并入 `participants`。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub participant_roles: Vec<EpisodeParticipantRole>,
    /// 直接因果前置 Episode ID；游戏层要求每条已存在或是本回合更早的缓冲事件。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caused_by: Vec<String>,
    /// 地点。
    pub location: Option<String>,
    /// 剧情重要度 `1..=5`。
    pub importance: u8,
    /// 是否固定住、跳过自动生命周期归档；默认 false。
    pub pinned: bool,
    /// 标签。
    pub tags: Vec<String>,
    /// 来源标识。
    pub source: Option<String>,
    /// 结构化补充数据。
    pub details: Option<Value>,
}

impl EpisodeRequest {
    /// 创建一条默认 `kind=event`、`scope=world`、`importance=3` 的事件请求。
    pub fn new(game_time: i64, summary: impl Into<String>) -> Self {
        Self {
            episode_id: None,
            game_time,
            summary: summary.into(),
            kind: DEFAULT_KIND.to_string(),
            scope: DEFAULT_SCOPE.to_string(),
            participants: Vec::new(),
            participant_roles: Vec::new(),
            caused_by: Vec::new(),
            location: None,
            importance: DEFAULT_IMPORTANCE,
            pinned: false,
            tags: Vec::new(),
            source: None,
            details: None,
        }
    }

    /// 按 EpisodeStore::record 的落盘规则规范化字段（ID 只 trim，不自动生成），
    /// 供纠正重试比较原始请求是否相同。
    #[cfg(feature = "game")]
    pub(crate) fn normalized_for_equality(&self) -> Result<Self> {
        let episode_id = match &self.episode_id {
            Some(id) => {
                let id = id.trim();
                if id.is_empty() {
                    return Err(MemoryError::InvalidInput(
                        "episode_id 必须为非空字符串".into(),
                    ));
                }
                Some(id.to_string())
            }
            None => None,
        };
        if !(MIN_EPISODE_IMPORTANCE..=MAX_EPISODE_IMPORTANCE).contains(&self.importance) {
            return Err(MemoryError::InvalidInput(format!(
                "importance 必须在 {MIN_EPISODE_IMPORTANCE}..={MAX_EPISODE_IMPORTANCE} 范围内"
            )));
        }
        let mut participants = normalized_list(self.participants.clone(), "participant")?;
        let participant_roles =
            normalized_participant_roles(self.participant_roles.clone(), &mut participants)?;
        let caused_by = normalized_episode_refs(self.caused_by.clone(), "caused_by")?;
        if episode_id
            .as_deref()
            .is_some_and(|id| caused_by.iter().any(|cause| cause == id))
        {
            return Err(MemoryError::InvalidInput(
                "事件不能把自己列为因果前置".into(),
            ));
        }
        Ok(Self {
            episode_id,
            game_time: self.game_time,
            summary: required_trimmed(&self.summary, "summary")?,
            kind: required_trimmed(&self.kind, "kind")?,
            scope: required_trimmed(&self.scope, "scope")?,
            participants,
            participant_roles,
            caused_by,
            location: normalized_optional(self.location.clone(), "location")?,
            importance: self.importance,
            pinned: self.pinned,
            tags: normalized_list(self.tags.clone(), "tag")?,
            source: normalized_optional(self.source.clone(), "source")?,
            details: self.details.clone(),
        })
    }

    /// 规范化可选的角色指派与因果前置，并让角色指派者自动并入参与者。
    #[cfg(feature = "game")]
    pub(crate) fn normalize_causality(&mut self) -> Result<()> {
        let mut participants =
            normalized_list(std::mem::take(&mut self.participants), "participant")?;
        let participant_roles = normalized_participant_roles(
            std::mem::take(&mut self.participant_roles),
            &mut participants,
        )?;
        self.participants = participants;
        self.participant_roles = participant_roles;
        self.caused_by = normalized_episode_refs(std::mem::take(&mut self.caused_by), "caused_by")?;
        Ok(())
    }

    /// 指定显式事件 ID。ID 已存在或对应损坏文件时，`record_episode` 会拒绝覆盖。
    pub fn episode_id(mut self, episode_id: impl Into<String>) -> Self {
        self.episode_id = Some(episode_id.into());
        self
    }

    /// 设置事件类型。
    pub fn kind(mut self, kind: impl Into<String>) -> Self {
        self.kind = kind.into();
        self
    }

    /// 设置作用域。
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = scope.into();
        self
    }

    /// 追加一位参与者。
    pub fn participant(mut self, participant: impl Into<String>) -> Self {
        self.participants.push(participant.into());
        self
    }

    /// 追加多位参与者。
    pub fn participants<I, S>(mut self, participants: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.participants
            .extend(participants.into_iter().map(Into::into));
        self
    }

    /// 追加一个类型化参与者角色；同时确保该参与者出现在普通参与者集合中。
    pub fn role(mut self, participant: impl Into<String>, role: EpisodeRole) -> Self {
        let participant = participant.into();
        self.participant_roles
            .push(EpisodeParticipantRole::new(participant.clone(), role));
        self.participants.push(participant);
        self
    }

    /// 追加一个直接因果前置事件；游戏层要求它已提交或是本回合更早的缓冲事件。
    pub fn caused_by(mut self, episode_id: impl Into<String>) -> Self {
        self.caused_by.push(episode_id.into());
        self
    }

    /// 设置地点。
    pub fn location(mut self, location: impl Into<String>) -> Self {
        self.location = Some(location.into());
        self
    }

    /// 设置剧情重要度 `1..=5`。
    pub fn importance(mut self, importance: u8) -> Self {
        self.importance = importance;
        self
    }

    /// 固定住这条事件，使自动生命周期清理跳过它。
    pub fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = pinned;
        self
    }

    /// 追加一个标签。
    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.tags.push(tag.into());
        self
    }

    /// 追加多个标签。
    pub fn tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tags.extend(tags.into_iter().map(Into::into));
        self
    }

    /// 设置来源标识。
    pub fn source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// 附加任意结构化详情；详情原样保存，不参与核心检索。
    pub fn details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

/// Episode 检索选项。
///
/// 所有过滤条件同时生效；`participants` 里的每一位都必须出现在事件参与者中。
/// `from_game_time` / `to_game_time` 都是闭区间。`scope` 过滤是分区而不是权限系统：
/// 调用方负责只向某个 NPC 暴露其可见作用域的检索结果。
#[derive(Debug, Clone, Default)]
pub struct EpisodeSearchOptions {
    /// 返回条数，`None` 时用 [`DEFAULT_EPISODE_TOP_K`]；显式 0 返回 `InvalidInput`。
    pub top_k: Option<usize>,
    /// 限定规范化后完全相等的作用域。
    pub scope: Option<String>,
    /// 必须全部出席的参与者。
    pub participants: Vec<String>,
    /// 必须全部匹配的类型化角色指派；与 `participants` 同时生效。
    pub participant_roles: Vec<EpisodeParticipantRole>,
    /// 限定地点。
    pub location: Option<String>,
    /// 限定事件类型。
    pub kind: Option<String>,
    /// 游戏时间下界（含）。
    pub from_game_time: Option<i64>,
    /// 游戏时间上界（含）。
    pub to_game_time: Option<i64>,
    /// 最低重要度。
    pub min_importance: Option<u8>,
    /// 是否也检索已软归档事件；默认 false。
    pub include_archived: bool,
}

impl EpisodeSearchOptions {
    /// 设置返回条数。
    pub fn top_k(mut self, top_k: usize) -> Self {
        self.top_k = Some(top_k);
        self
    }

    /// 限定作用域。
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    /// 追加一位必须出席的参与者。
    pub fn participant(mut self, participant: impl Into<String>) -> Self {
        self.participants.push(participant.into());
        self
    }

    /// 追加多位必须全部出席的参与者。
    pub fn participants<I, S>(mut self, participants: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.participants
            .extend(participants.into_iter().map(Into::into));
        self
    }

    /// 追加一个必须匹配的角色指派；同一角色可同时担任多个角色。
    pub fn role(mut self, participant: impl Into<String>, role: EpisodeRole) -> Self {
        self.participant_roles
            .push(EpisodeParticipantRole::new(participant, role));
        self
    }

    /// 限定地点。
    pub fn location(mut self, location: impl Into<String>) -> Self {
        self.location = Some(location.into());
        self
    }

    /// 限定事件类型。
    pub fn kind(mut self, kind: impl Into<String>) -> Self {
        self.kind = Some(kind.into());
        self
    }

    /// 设置游戏时间闭区间。
    pub fn game_time_range(mut self, from: i64, to: i64) -> Self {
        self.from_game_time = Some(from);
        self.to_game_time = Some(to);
        self
    }

    /// 设置最低重要度。
    pub fn min_importance(mut self, importance: u8) -> Self {
        self.min_importance = Some(importance);
        self
    }

    /// 是否包含已软归档事件；默认不包含。
    pub fn include_archived(mut self, include: bool) -> Self {
        self.include_archived = include;
        self
    }
}

/// 一条 Episode 检索命中。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EpisodeHit {
    /// 命中事件。
    pub episode: Episode,
    /// BM25 得分；空查询的浏览结果为 0。只在同一查询内可比。
    pub score: f64,
    /// 围绕命中词的摘要片段；完整正文仍在 `episode.summary`。
    pub snippet: String,
}

/// 已按原始相关性排序的轻量 Episode 候选；供游戏世界召回在应用角色加权前使用。
#[derive(Debug, Clone)]
pub(crate) struct RankedEpisode {
    pub(crate) episode_id: String,
    pub(crate) score: f64,
}

struct EpisodeIndex {
    tf: HashMap<String, u32>,
    len: usize,
}

struct NormalizedEpisodeFilters {
    participants: Vec<String>,
    roles: Vec<(String, EpisodeRole)>,
    location: Option<String>,
    kind: Option<String>,
}

impl NormalizedEpisodeFilters {
    fn new(options: &EpisodeSearchOptions) -> Self {
        Self {
            participants: options
                .participants
                .iter()
                .map(|participant| text::canonical_text(participant.trim()))
                .collect(),
            roles: options
                .participant_roles
                .iter()
                .map(|assignment| {
                    (
                        text::canonical_text(assignment.participant.trim()),
                        assignment.role,
                    )
                })
                .collect(),
            location: options.location.as_deref().map(text::canonical_text),
            kind: options.kind.as_deref().map(text::canonical_text),
        }
    }

    fn matches(&self, episode: &Episode, options: &EpisodeSearchOptions) -> bool {
        self.location.as_ref().is_none_or(|location| {
            episode
                .location
                .as_ref()
                .is_some_and(|value| canonical_equals(location, value))
        }) && self
            .kind
            .as_ref()
            .is_none_or(|kind| canonical_equals(kind, &episode.kind))
            && options
                .from_game_time
                .is_none_or(|from| episode.game_time >= from)
            && options
                .to_game_time
                .is_none_or(|to| episode.game_time <= to)
            && options
                .min_importance
                .is_none_or(|min| episode.importance >= min)
            && (options.include_archived || episode.status == LifecycleStatus::Active)
            && self.participants.iter().all(|required| {
                episode
                    .participants
                    .iter()
                    .any(|actual| canonical_equals(required, actual))
            })
            && self.roles.iter().all(|(participant, role)| {
                episode.participant_roles.iter().any(|actual| {
                    actual.role == *role && canonical_equals(participant, &actual.participant)
                })
            })
    }
}

/// Episode 存储与内存 BM25 索引。
pub struct EpisodeStore {
    dir: PathBuf,
    episodes: BTreeMap<String, Episode>,
    index: HashMap<String, EpisodeIndex>,
    blocked_ids: HashSet<String>,
}

impl EpisodeStore {
    pub(crate) fn new(workspace: &Path) -> Result<Self> {
        let dir = workspace.join("episodes");
        fs::create_dir_all(&dir)?;
        let mut store = Self {
            dir,
            episodes: BTreeMap::new(),
            index: HashMap::new(),
            blocked_ids: HashSet::new(),
        };
        store.load()?;
        Ok(store)
    }

    /// Episode 目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn episode_path(&self, episode_id: &str) -> PathBuf {
        self.dir
            .join(format!("{}.json", util::hashed_stem(episode_id, "episode")))
    }

    fn load(&mut self) -> Result<()> {
        self.episodes.clear();
        self.index.clear();
        self.blocked_ids.clear();
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if util::has_json_extension(&path) {
                paths.push(path);
            }
        }
        paths.sort();
        for path in paths {
            let bytes = fs::read(&path)?;
            // 坏的单个事件不阻止其它事件加载；doctor() 会报告该文件。
            let Ok(episode) = serde_json::from_slice::<Episode>(&bytes) else {
                continue;
            };
            if episode.episode_id.trim().is_empty() {
                continue;
            }
            let episode_id = episode.episode_id.clone();
            if self.episode_path(&episode_id) != path
                || self.episodes.contains_key(&episode_id)
                || self.blocked_ids.contains(&episode_id)
            {
                // 同 ID 多文件或文件名绑定不一致时整组失败关闭，避免按路径排序静默遮蔽版本。
                self.blocked_ids.insert(episode_id.clone());
                self.episodes.remove(&episode_id);
                self.index.remove(&episode_id);
                continue;
            }
            let index = build_index(&episode);
            self.episodes.insert(episode_id.clone(), episode);
            self.index.insert(episode_id, index);
        }
        Ok(())
    }

    fn next_episode_id(&self) -> Result<String> {
        loop {
            let candidate = format!("ep_{}", util::unique_hex(16));
            if !self.episodes.contains_key(&candidate)
                && !self.episode_path(&candidate).try_exists()?
            {
                return Ok(candidate);
            }
        }
    }

    /// 游戏回合缓冲前的完整只读预检，不写盘、不改内存。
    #[cfg(feature = "game")]
    pub(crate) fn validate_for_record(&self, request: &EpisodeRequest) -> Result<()> {
        required_trimmed(&request.summary, "summary")?;
        required_trimmed(&request.kind, "kind")?;
        required_trimmed(&request.scope, "scope")?;
        if !(MIN_EPISODE_IMPORTANCE..=MAX_EPISODE_IMPORTANCE).contains(&request.importance) {
            return Err(MemoryError::InvalidInput(format!(
                "importance 必须在 {MIN_EPISODE_IMPORTANCE}..={MAX_EPISODE_IMPORTANCE} 范围内"
            )));
        }
        let mut participants = normalized_list(request.participants.clone(), "participant")?;
        normalized_participant_roles(request.participant_roles.clone(), &mut participants)?;
        let caused_by = normalized_episode_refs(request.caused_by.clone(), "caused_by")?;
        normalized_list(request.tags.clone(), "tag")?;
        normalized_optional(request.location.clone(), "location")?;
        normalized_optional(request.source.clone(), "source")?;
        if let Some(id) = request.episode_id.as_deref() {
            let id = id.trim();
            if id.is_empty() {
                return Err(MemoryError::InvalidInput(
                    "episode_id 必须为非空字符串".into(),
                ));
            }
            if self.episodes.contains_key(id) {
                return Err(MemoryError::InvalidInput(format!(
                    "episode_id `{id}` 已存在；事件只追加，不支持覆盖"
                )));
            }
            if self.blocked_ids.contains(id) {
                return Err(MemoryError::Corrupt(format!(
                    "episode_id `{id}` 存在文件名不一致或重复的取证文件，拒绝写入；请先备份后手动修复"
                )));
            }
            if caused_by.iter().any(|cause| cause == id) {
                return Err(MemoryError::InvalidInput(
                    "事件不能把自己列为因果前置".into(),
                ));
            }
            let path = self.episode_path(id);
            match fs::metadata(&path) {
                Ok(_) => {
                    return Err(MemoryError::Corrupt(format!(
                        "{} 已存在但未能加载；拒绝覆盖可能是唯一副本的损坏事件文件",
                        path.display()
                    )))
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }

    /// 记录一条事件并原子写入单文件；写入失败不改内存。
    pub fn record(&mut self, request: EpisodeRequest) -> Result<Episode> {
        let summary = required_trimmed(&request.summary, "summary")?;
        let kind = required_trimmed(&request.kind, "kind")?;
        let scope = required_trimmed(&request.scope, "scope")?;
        if !(MIN_EPISODE_IMPORTANCE..=MAX_EPISODE_IMPORTANCE).contains(&request.importance) {
            return Err(MemoryError::InvalidInput(format!(
                "importance 必须在 {MIN_EPISODE_IMPORTANCE}..={MAX_EPISODE_IMPORTANCE} 范围内"
            )));
        }
        let mut participants = normalized_list(request.participants, "participant")?;
        let participant_roles =
            normalized_participant_roles(request.participant_roles, &mut participants)?;
        let caused_by = normalized_episode_refs(request.caused_by, "caused_by")?;
        let tags = normalized_list(request.tags, "tag")?;
        let location = normalized_optional(request.location, "location")?;
        let source = normalized_optional(request.source, "source")?;
        let episode_id = match request.episode_id {
            Some(id) => {
                let id = id.trim().to_string();
                if id.is_empty() {
                    return Err(MemoryError::InvalidInput(
                        "episode_id 必须为非空字符串".into(),
                    ));
                }
                if self.episodes.contains_key(&id) {
                    return Err(MemoryError::InvalidInput(format!(
                        "episode_id `{id}` 已存在；事件只追加，不支持覆盖"
                    )));
                }
                if self.blocked_ids.contains(&id) {
                    return Err(MemoryError::Corrupt(format!(
                        "episode_id `{id}` 存在文件名不一致或重复的取证文件，拒绝写入；请先备份后手动修复"
                    )));
                }
                id
            }
            None => self.next_episode_id()?,
        };
        if caused_by.iter().any(|cause| cause == &episode_id) {
            return Err(MemoryError::InvalidInput(
                "事件不能把自己列为因果前置".into(),
            ));
        }

        let path = self.episode_path(&episode_id);
        if self.blocked_ids.contains(&episode_id) {
            return Err(MemoryError::Corrupt(format!(
                "episode_id `{episode_id}` 存在文件名不一致或重复的取证文件，拒绝覆盖"
            )));
        }
        match fs::metadata(&path) {
            Ok(_) => {
                return Err(MemoryError::Corrupt(format!(
                    "{} 已存在但未能加载；拒绝覆盖可能是唯一副本的损坏事件文件",
                    path.display()
                )))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }

        let episode = Episode {
            episode_id,
            game_time: request.game_time,
            summary,
            kind,
            scope,
            participants,
            participant_roles,
            caused_by,
            location,
            importance: request.importance,
            pinned: request.pinned,
            status: LifecycleStatus::Active,
            reinforcement_count: 0,
            last_reinforced_at: None,
            tags,
            source,
            details: request.details,
            recorded_at: util::now_timestamp(),
        };
        util::write_json_atomic(&path, &episode)?;
        self.index
            .insert(episode.episode_id.clone(), build_index(&episode));
        self.episodes
            .insert(episode.episode_id.clone(), episode.clone());
        Ok(episode)
    }

    /// 再次经历 / 使用一条事件：重要度升一级（最高 5）、记录强化次数与游戏时间锚点；
    /// 已软归档的事件会重新激活。强化时间不能早于事件锚点。
    pub fn reinforce(&mut self, episode_id: &str, game_time: i64) -> Result<Episode> {
        let existing = self
            .episodes
            .get(episode_id)
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("Episode 不存在: {episode_id}")))?;
        let anchor = existing.lifecycle_anchor();
        if game_time < anchor {
            return Err(MemoryError::InvalidInput(format!(
                "强化时间 {game_time} 不能早于 Episode {episode_id} 的锚点 {anchor}"
            )));
        }
        let mut episode = existing;
        episode.importance = episode
            .importance
            .saturating_add(1)
            .min(MAX_EPISODE_IMPORTANCE);
        episode.reinforcement_count = episode.reinforcement_count.saturating_add(1);
        episode.last_reinforced_at = Some(game_time);
        episode.status = LifecycleStatus::Active;
        let path = self.episode_path(&episode.episode_id);
        util::write_json_atomic(&path, &episode)?;
        self.index
            .insert(episode.episode_id.clone(), build_index(&episode));
        self.episodes
            .insert(episode.episode_id.clone(), episode.clone());
        Ok(episode)
    }

    /// 按显式游戏时间策略，把长期未强化并衰减到阈值的 Active Episode 软归档（不删除）。
    /// `pinned` 条目直接跳过；每个事件单独原子写盘。
    pub fn apply_lifecycle(
        &mut self,
        game_time: i64,
        policy: &LifecyclePolicy,
    ) -> Result<Vec<LifecycleArchivedItem>> {
        policy.validate()?;
        let mut targets = Vec::new();
        for episode in self.episodes.values() {
            if episode.status != LifecycleStatus::Active || episode.pinned {
                continue;
            }
            let steps = decay_steps(
                Some(episode.lifecycle_anchor()),
                game_time,
                policy.stale_after,
            );
            let effective = decayed_importance(episode.importance, steps);
            if policy.archive_at_or_below > 0
                && steps > 0
                && effective <= policy.archive_at_or_below
            {
                targets.push((
                    episode.clone(),
                    LifecycleArchivedItem {
                        id: episode.episode_id.clone(),
                        reason: LifecycleArchiveReason::Decayed,
                        effective_importance: effective,
                        decay_steps: steps,
                    },
                ));
            }
        }
        let mut archived = Vec::with_capacity(targets.len());
        for (mut episode, item) in targets {
            episode.status = LifecycleStatus::Archived;
            let path = self.episode_path(&episode.episode_id);
            util::write_json_atomic(&path, &episode)?;
            self.index
                .insert(episode.episode_id.clone(), build_index(&episode));
            self.episodes.insert(episode.episode_id.clone(), episode);
            archived.push(item);
        }
        Ok(archived)
    }

    /// 按 ID 取事件。
    pub fn get(&self, episode_id: &str) -> Option<&Episode> {
        self.episodes.get(episode_id)
    }

    /// 列出全部事件（可按作用域限定），按游戏时间、保存时间、ID 升序。
    pub fn list(&self, scope: Option<&str>) -> Vec<Episode> {
        let scope = scope.map(text::canonical_text);
        let mut episodes: Vec<Episode> = self
            .episodes
            .values()
            .filter(|episode| {
                scope
                    .as_ref()
                    .is_none_or(|scope| canonical_equals(scope, &episode.scope))
            })
            .cloned()
            .collect();
        episodes.sort_by(|a, b| {
            a.game_time
                .cmp(&b.game_time)
                .then_with(|| compare_recorded_at(&a.recorded_at, &b.recorded_at))
                .then_with(|| a.episode_id.cmp(&b.episode_id))
        });
        episodes
    }

    /// 删除事件：先删磁盘文件，成功后再移除内存索引；文件已不存在时仍清理内存。
    ///
    /// 也允许按精确 ID 删除加载时被跳过的损坏文件，便于宿主在备份取证后显式清理；
    /// ID 不存在时返回 `false`。
    pub fn remove(&mut self, episode_id: &str) -> Result<bool> {
        if self.blocked_ids.contains(episode_id) {
            return Err(MemoryError::Corrupt(format!(
                "Episode `{episode_id}` 存在文件名不一致或重复的取证文件，不能只删一个规范路径；请备份后手动修复"
            )));
        }
        let path = self.episode_path(episode_id);
        let file_existed = match fs::remove_file(&path) {
            Ok(()) => true,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => return Err(err.into()),
        };
        let was_loaded = self.episodes.remove(episode_id).is_some();
        self.index.remove(episode_id);
        Ok(was_loaded || file_existed)
    }

    /// 仅清空内存视图，供 `MemoryHub::clear_all` 提交后调用。
    pub(crate) fn reset_after_clear(&mut self) {
        self.episodes.clear();
        self.index.clear();
        self.blocked_ids.clear();
    }

    /// 事件总数。
    pub fn len(&self) -> usize {
        self.episodes.len()
    }

    /// 是否没有任何事件。
    pub fn is_empty(&self) -> bool {
        self.episodes.is_empty()
    }

    /// 按作用域统计事件数量。
    pub fn scope_stats(&self) -> BTreeMap<String, usize> {
        let mut stats = BTreeMap::new();
        for episode in self.episodes.values() {
            *stats.entry(episode.scope.clone()).or_insert(0) += 1;
        }
        stats
    }

    /// 检索事件。
    ///
    /// 非空查询使用 BM25，只在摘要、类型、参与者、地点、标签中做词面匹配；没有共同
    /// token 的事件不返回。空查询是带过滤条件的浏览：返回全部候选，按游戏时间倒序。
    /// 非空但只有标点的查询返回空，与知识检索一致。
    pub fn search(&self, query: &str, options: &EpisodeSearchOptions) -> Result<Vec<EpisodeHit>> {
        self.validate_search_options(options)?;
        let trimmed = query.trim();
        let query_tokens = text::tokenize(trimmed);
        if !trimmed.is_empty() && query_tokens.is_empty() {
            return Ok(Vec::new());
        }
        let terms = sorted_unique_terms(&query_tokens);
        let filter_scope = options.scope.as_deref().map(text::canonical_text);
        let filters = NormalizedEpisodeFilters::new(options);
        let candidates: Vec<&Episode> = self
            .episodes
            .values()
            .filter(|episode| {
                filter_scope
                    .as_ref()
                    .is_none_or(|scope| text::canonical_text(&episode.scope) == *scope)
                    && filters.matches(episode, options)
            })
            .collect();
        let top_k = options.top_k.unwrap_or(DEFAULT_EPISODE_TOP_K);
        let ranked = self.rank_candidates(&terms, &candidates, Some(top_k));
        Ok(ranked
            .into_iter()
            .map(|row| {
                let episode = self
                    .episodes
                    .get(&row.episode_id)
                    .expect("排名候选必须仍存在于 EpisodeStore");
                EpisodeHit {
                    snippet: text::snippet(&episode.summary, &query_tokens, 120),
                    episode: episode.clone(),
                    score: row.score,
                }
            })
            .collect())
    }

    /// 一组候选共享同一作用域的 BM25 语料统计，返回完整的相关性排序。
    fn rank_candidates(
        &self,
        terms: &[String],
        candidates: &[&Episode],
        top_k: Option<usize>,
    ) -> Vec<RankedEpisode> {
        let mut document_frequency: HashMap<&str, usize> = HashMap::new();
        if !terms.is_empty() {
            for term in terms {
                let frequency = candidates
                    .iter()
                    .filter(|episode| {
                        self.index
                            .get(&episode.episode_id)
                            .is_some_and(|index| index.tf.contains_key(term))
                    })
                    .count();
                document_frequency.insert(term, frequency);
            }
        }
        let count = candidates.len() as f64;
        let average_length = if candidates.is_empty() {
            0.0
        } else {
            candidates
                .iter()
                .map(|episode| {
                    self.index
                        .get(&episode.episode_id)
                        .map_or(0, |index| index.len) as f64
                })
                .sum::<f64>()
                / count
        };

        struct ScoredEpisode<'a> {
            episode: &'a Episode,
            score: f64,
        }
        let mut scored = Vec::new();
        for episode in candidates {
            let index = self.index.get(&episode.episode_id);
            let score = if terms.is_empty() {
                0.0
            } else {
                let Some(index) = index else {
                    continue;
                };
                let mut score = 0.0;
                for term in terms {
                    let tf = *index.tf.get(term).unwrap_or(&0) as f64;
                    if tf == 0.0 {
                        continue;
                    }
                    let df = *document_frequency.get(term.as_str()).unwrap_or(&0) as f64;
                    let idf = (1.0 + (count - df + 0.5) / (df + 0.5)).ln();
                    let length_norm = 1.0 - BM25_B + BM25_B * index.len as f64 / average_length;
                    score += idf * (tf * (BM25_K1 + 1.0)) / (tf + BM25_K1 * length_norm);
                }
                if score <= 0.0 {
                    continue;
                }
                score
            };
            scored.push(ScoredEpisode { episode, score });
        }
        let compare = |a: &ScoredEpisode<'_>, b: &ScoredEpisode<'_>| {
            let relevance = if terms.is_empty() {
                // 空查询是“最近发生了什么”的浏览：游戏时间优先于重要度与词面分数。
                b.episode
                    .game_time
                    .cmp(&a.episode.game_time)
                    .then_with(|| b.episode.importance.cmp(&a.episode.importance))
            } else {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| b.episode.importance.cmp(&a.episode.importance))
                    .then_with(|| b.episode.game_time.cmp(&a.episode.game_time))
            };
            relevance
                .then_with(|| compare_recorded_at(&b.episode.recorded_at, &a.episode.recorded_at))
                .then_with(|| a.episode.episode_id.cmp(&b.episode.episode_id))
        };
        if let Some(top_k) = top_k {
            if scored.len() > top_k {
                scored.select_nth_unstable_by(top_k, compare);
                scored.truncate(top_k);
            }
        }
        scored.sort_unstable_by(compare);
        scored
            .into_iter()
            .map(|row| RankedEpisode {
                episode_id: row.episode.episode_id.clone(),
                score: row.score,
            })
            .collect()
    }

    /// 游戏世界召回专用：多作用域只扫描一次 Episode，但仍在各作用域自己的候选集合内
    /// 计算 BM25 文档频率与平均长度，数值与逐作用域调用 [`Self::search`] 相同。
    /// `scopes` 是调用方合并的去重规范化作用域；`options.scope` 在此入口不参与过滤。
    #[cfg(feature = "game")]
    pub(crate) fn search_ranked_in_scopes(
        &self,
        query: &str,
        options: &EpisodeSearchOptions,
        scopes: &[String],
    ) -> Result<Vec<RankedEpisode>> {
        self.validate_search_options(options)?;
        if scopes.is_empty() {
            return Ok(Vec::new());
        }
        let trimmed = query.trim();
        let query_tokens = text::tokenize(trimmed);
        if !trimmed.is_empty() && query_tokens.is_empty() {
            return Ok(Vec::new());
        }
        let terms = sorted_unique_terms(&query_tokens);
        let filters = NormalizedEpisodeFilters::new(options);
        let wanted: HashSet<String> = scopes
            .iter()
            .map(|scope| text::canonical_text(scope))
            .collect();
        let mut grouped: HashMap<String, Vec<&Episode>> = HashMap::new();
        for episode in self.episodes.values() {
            if !filters.matches(episode, options) {
                continue;
            }
            let scope = text::canonical_text(&episode.scope);
            if wanted.contains(&scope) {
                grouped.entry(scope).or_default().push(episode);
            }
        }
        let mut ranked = Vec::new();
        for candidates in grouped.values() {
            ranked.extend(self.rank_candidates(&terms, candidates, None));
        }
        Ok(ranked)
    }

    fn validate_search_options(&self, options: &EpisodeSearchOptions) -> Result<()> {
        if options.top_k == Some(0) {
            return Err(MemoryError::InvalidInput("top_k 必须大于 0".into()));
        }
        if let (Some(from), Some(to)) = (options.from_game_time, options.to_game_time) {
            if from > to {
                return Err(MemoryError::InvalidInput(
                    "from_game_time 不能大于 to_game_time".into(),
                ));
            }
        }
        if let Some(importance) = options.min_importance {
            if !(MIN_EPISODE_IMPORTANCE..=MAX_EPISODE_IMPORTANCE).contains(&importance) {
                return Err(MemoryError::InvalidInput(format!(
                    "min_importance 必须在 {MIN_EPISODE_IMPORTANCE}..={MAX_EPISODE_IMPORTANCE} 范围内"
                )));
            }
        }
        for participant in &options.participants {
            if participant.trim().is_empty() {
                return Err(MemoryError::InvalidInput(
                    "participant 过滤条件必须为非空字符串".into(),
                ));
            }
        }
        for assignment in &options.participant_roles {
            if assignment.participant.trim().is_empty() {
                return Err(MemoryError::InvalidInput(
                    "participant_roles 过滤条件的参与者必须为非空字符串".into(),
                ));
            }
        }
        Ok(())
    }
}

fn required_trimmed(value: &str, field: &str) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(MemoryError::InvalidInput(format!(
            "{field} 必须为非空字符串"
        )));
    }
    Ok(trimmed.to_string())
}

fn normalized_optional(value: Option<String>, field: &str) -> Result<Option<String>> {
    match value {
        Some(value) => Ok(Some(required_trimmed(&value, field)?)),
        None => Ok(None),
    }
}

fn normalized_list(values: Vec<String>, field: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(MemoryError::InvalidInput(format!(
                "{field} 必须为非空字符串"
            )));
        }
        let canonical = text::canonical_text(trimmed);
        if seen.insert(canonical) {
            result.push(trimmed.to_string());
        }
    }
    Ok(result)
}

fn normalized_participant_roles(
    values: Vec<EpisodeParticipantRole>,
    participants: &mut Vec<String>,
) -> Result<Vec<EpisodeParticipantRole>> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for assignment in values {
        let participant = assignment.participant.trim();
        if participant.is_empty() {
            return Err(MemoryError::InvalidInput(
                "participant_roles.participant 必须为非空字符串".into(),
            ));
        }
        if seen.insert((text::canonical_text(participant), assignment.role)) {
            if !participants
                .iter()
                .any(|existing| canonical_equals(existing, participant))
            {
                participants.push(participant.to_string());
            }
            result.push(EpisodeParticipantRole::new(participant, assignment.role));
        }
    }
    Ok(result)
}

fn normalized_episode_refs(values: Vec<String>, field: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for value in values {
        let value = value.trim();
        if value.is_empty() {
            return Err(MemoryError::InvalidInput(format!(
                "{field} 必须为非空 Episode ID"
            )));
        }
        if !seen.insert(value.to_string()) {
            return Err(MemoryError::InvalidInput(format!(
                "{field} 重复引用 `{value}`"
            )));
        }
        result.push(value.to_string());
    }
    Ok(result)
}

fn sorted_unique_terms(query_tokens: &[String]) -> Vec<String> {
    let mut terms: Vec<String> = query_tokens
        .iter()
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    terms.sort();
    terms
}

fn canonical_equals(left: &str, right: &str) -> bool {
    text::canonical_text(left) == text::canonical_text(right)
}

/// 保存时间是带时区偏移的 RFC 3339 字符串；必须比较绝对时刻，不能比较字面字典序。
///
/// 同一绝对时刻不同写法用原字符串打破平局；无效旧时间戳统一早于可解析时间戳，二者都无效时
/// 保留确定的字典序，避免旧数据在列表中随机漂移。
fn compare_recorded_at(left: &str, right: &str) -> Ordering {
    let instant = |value: &str| {
        value
            .parse::<Timestamp>()
            .ok()
            .map(|time| (time.as_second(), time.subsec_nanosecond() as u32))
    };
    match (instant(left), instant(right)) {
        (Some(left_instant), Some(right_instant)) => left_instant
            .cmp(&right_instant)
            .then_with(|| left.cmp(right)),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => left.cmp(right),
    }
}

fn build_index(episode: &Episode) -> EpisodeIndex {
    let mut tokens = text::tokenize(&episode.summary);
    tokens.extend(text::tokenize(&episode.kind));
    if let Some(location) = &episode.location {
        tokens.extend(text::tokenize(location));
    }
    for participant in &episode.participants {
        tokens.extend(text::tokenize(participant));
    }
    for tag in &episode.tags {
        tokens.extend(text::tokenize(tag));
    }
    let len = tokens.len();
    EpisodeIndex {
        tf: text::token_frequencies(&tokens),
        len,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "game")]
    fn multi_scope_ranked_scores_match_independent_scope_searches() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = EpisodeStore::new(dir.path()).unwrap();
        for (id, scope, summary) in [
            ("a1", "ScopeA", "lantern at north gate"),
            ("a2", "ScopeA", "lantern lantern north gate"),
            ("b1", "ScopeB", "lantern by the south river dock keeper"),
            ("b2", "ScopeB", "market bells and quiet streets"),
        ] {
            store
                .record(EpisodeRequest::new(1, summary).episode_id(id).scope(scope))
                .unwrap();
        }
        let options = EpisodeSearchOptions::default().top_k(usize::MAX);
        let mut expected = BTreeMap::new();
        for scope in ["ScopeA", "ScopeB"] {
            for hit in store
                .search("lantern", &options.clone().scope(scope))
                .unwrap()
            {
                expected.insert(hit.episode.episode_id, hit.score.to_bits());
            }
        }
        let scopes = ["ScopeA".to_string(), "ScopeB".to_string()];
        let actual: BTreeMap<String, u64> = store
            .search_ranked_in_scopes("lantern", &options, &scopes)
            .unwrap()
            .into_iter()
            .map(|row| (row.episode_id, row.score.to_bits()))
            .collect();
        assert_eq!(expected.len(), 3);
        assert_eq!(actual, expected);

        let empty_actual: BTreeMap<String, u64> = store
            .search_ranked_in_scopes("", &options, &scopes)
            .unwrap()
            .into_iter()
            .map(|row| (row.episode_id, row.score.to_bits()))
            .collect();
        assert_eq!(empty_actual.len(), 4);
        assert!(empty_actual.values().all(|bits| *bits == 0u64));
    }
}
