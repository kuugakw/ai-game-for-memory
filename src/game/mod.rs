//! 面向游戏循环的高层接入层：角色可见性、场景召回、模型上下文、回合提交与存档绑定。
//!
//! [`GameMemory`] 私有持有 [`MemoryHub`] 并独占其工作区锁。所有游戏层写入先进入显式回合，
//! `commit_turn` 后对底层 Hub 可见；`save_game / load_game` 将 MemoryHub checkpoint 与本文件
//! 保存的角色、关系、承诺、场景一起绑定。直接使用 [`MemoryHub`] 会绕过这些约束，不应与同一
//! 工作区的 `GameMemory` 混用。

mod model;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::episode::{EpisodeHit, EpisodeRequest, EpisodeSearchOptions};
use crate::error::{MemoryError, Result};
use crate::hub::MemoryHub;
use crate::knowledge::{
    KnowledgeDoc, KnowledgeView, RememberRequest, RememberStatus, SearchOptions,
};
use crate::text;
use crate::util;

pub use model::*;

const GAME_FORMAT: &str = "agfm-game-memory";
const GAME_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SaveSlot {
    info: SaveSlotInfo,
    snapshot: GameSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingLoad {
    save_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum PendingMemoryOp {
    Remember { request: Box<RememberRequest> },
    RecordEpisode { request: EpisodeRequest },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingTurn {
    turn_id: u64,
    game_time: i64,
    started_at: String,
    memory_ops: Vec<PendingMemoryOp>,
    commitment_upserts: BTreeMap<String, Commitment>,
    relationship_upserts: BTreeMap<String, Relationship>,
    #[serde(default)]
    relationship_deletes: BTreeSet<String>,
    #[serde(default)]
    commit_started: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GameStateFile {
    format: String,
    version: u32,
    current: GameSnapshot,
    saves: BTreeMap<String, SaveSlot>,
    pending: Option<PendingTurn>,
    pending_load: Option<PendingLoad>,
    active_save_id: Option<String>,
}

impl GameStateFile {
    fn new() -> Self {
        Self {
            format: GAME_FORMAT.to_string(),
            version: GAME_VERSION,
            current: GameSnapshot::default(),
            saves: BTreeMap::new(),
            pending: None,
            pending_load: None,
            active_save_id: None,
        }
    }
}

/// 游戏记忆接入层。
pub struct GameMemory {
    hub: MemoryHub,
    state: GameStateFile,
    state_path: PathBuf,
}

impl GameMemory {
    /// 使用默认配置打开 / 创建游戏记忆工作区。
    pub fn open(workspace: impl AsRef<Path>) -> Result<Self> {
        Self::with_config(Config::new(workspace.as_ref()))
    }

    /// 使用完整 MemoryHub 配置打开 / 创建游戏记忆工作区。
    pub fn with_config(config: Config) -> Result<Self> {
        let hub = MemoryHub::with_config(config)?;
        let dir = hub.workspace().join("game");
        fs::create_dir_all(&dir)?;
        let state_path = dir.join("state.json");
        let state = match util::read_json_file::<GameStateFile>(&state_path)? {
            Some(state) => {
                validate_state(&state)?;
                state
            }
            None => GameStateFile::new(),
        };
        let mut game = Self {
            hub,
            state,
            state_path,
        };
        game.recover_pending_load()?;
        Ok(game)
    }

    /// 底层 workspace 根目录。
    pub fn workspace(&self) -> &Path {
        self.hub.workspace()
    }

    fn write_state(&self, state: &GameStateFile) -> Result<()> {
        util::write_json_atomic(&self.state_path, state)
    }

    fn pending_turn(&self) -> Result<&PendingTurn> {
        self.state
            .pending
            .as_ref()
            .ok_or_else(|| MemoryError::InvalidInput("当前没有打开的回合；请先 begin_turn".into()))
    }

    /// 当前角色作用域的私有命名。
    pub fn private_scope(actor_id: &str) -> String {
        format!("actor:{}", text::canonical_text(actor_id.trim()))
    }

    fn actor_has_scope(actor: &ActorProfile, scope: &str) -> bool {
        let wanted = text::canonical_text(scope);
        actor
            .accessible_scopes
            .iter()
            .any(|candidate| text::canonical_text(candidate) == wanted)
    }

    fn scope_known(&self, scope: &str) -> bool {
        self.state
            .current
            .actors
            .values()
            .any(|actor| Self::actor_has_scope(actor, scope))
    }

    fn ensure_admin_operation_allowed(&mut self) -> Result<()> {
        self.recover_pending_load()?;
        if self.state.pending.is_some() {
            return Err(MemoryError::InvalidInput(
                "角色 / scope / 场景是宿主管理操作，有未提交回合时不能修改；请先 commit_turn / discard_turn"
                    .into(),
            ));
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // 角色、作用域与场景
    // ------------------------------------------------------------------

    /// 注册角色；默认获得公共 `world` 与私有 `actor:<id>` 作用域。
    pub fn register_actor(
        &mut self,
        actor_id: impl Into<String>,
        display_name: impl Into<String>,
    ) -> Result<ActorProfile> {
        self.ensure_admin_operation_allowed()?;
        let actor_id = actor_id.into().trim().to_string();
        let display_name = display_name.into().trim().to_string();
        if actor_id.is_empty() || display_name.is_empty() {
            return Err(MemoryError::InvalidInput(
                "actor_id / display_name 必须为非空字符串".into(),
            ));
        }
        if text::canonical_text(&actor_id) != actor_id {
            return Err(MemoryError::InvalidInput(
                "actor_id 必须是规范形式（小写 / NFKC / 单空格）；请用稳定 ID，显示名放 display_name"
                    .into(),
            ));
        }
        if self.state.current.actors.contains_key(&actor_id) {
            return Err(MemoryError::InvalidInput(format!(
                "角色 `{actor_id}` 已存在"
            )));
        }
        let mut accessible_scopes = BTreeSet::new();
        accessible_scopes.insert(WORLD_SCOPE.to_string());
        accessible_scopes.insert(Self::private_scope(&actor_id));
        let profile = ActorProfile {
            actor_id: actor_id.clone(),
            display_name,
            accessible_scopes,
        };
        let mut next = self.state.clone();
        next.current.actors.insert(actor_id, profile.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(profile)
    }

    /// 读取角色资料。
    pub fn actor(&self, actor_id: &str) -> Option<&ActorProfile> {
        self.state.current.actors.get(actor_id.trim())
    }

    /// 全部角色，按 ID 排序。
    pub fn actors(&self) -> Vec<ActorProfile> {
        self.state.current.actors.values().cloned().collect()
    }

    /// 把一个额外作用域（例如 `group:party`）授予角色。
    pub fn grant_scope(&mut self, actor_id: &str, scope: &str) -> Result<ActorProfile> {
        self.ensure_admin_operation_allowed()?;
        let actor_id = actor_id.trim();
        let scope = text::canonical_text(scope.trim());
        if scope.is_empty() {
            return Err(MemoryError::InvalidInput("scope 必须为非空字符串".into()));
        }
        if scope.starts_with("actor:") {
            return Err(MemoryError::InvalidInput(
                "actor:* 是保留的私有作用域，不能通过 grant_scope 授予；请使用 group:* 等共享 scope"
                    .into(),
            ));
        }
        let mut next = self.state.clone();
        let actor = next
            .current
            .actors
            .get_mut(actor_id)
            .ok_or_else(|| MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")))?;
        actor.accessible_scopes.insert(scope);
        let result = actor.clone();
        self.write_state(&next)?;
        self.state = next;
        Ok(result)
    }

    /// 收回一个额外作用域；公共 `world` 与角色自己的私有 scope 不可收回。
    pub fn revoke_scope(&mut self, actor_id: &str, scope: &str) -> Result<ActorProfile> {
        self.ensure_admin_operation_allowed()?;
        let actor_id = actor_id.trim();
        let scope = text::canonical_text(scope.trim());
        let private = Self::private_scope(actor_id);
        if scope.is_empty() {
            return Err(MemoryError::InvalidInput("scope 必须为非空字符串".into()));
        }
        if scope == text::canonical_text(WORLD_SCOPE) || scope == text::canonical_text(&private) {
            return Err(MemoryError::InvalidInput(
                "不能收回公共 world 或角色自己的私有 scope".into(),
            ));
        }
        let mut next = self.state.clone();
        let actor = next
            .current
            .actors
            .get_mut(actor_id)
            .ok_or_else(|| MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")))?;
        actor.accessible_scopes.remove(&scope);
        let result = actor.clone();
        self.write_state(&next)?;
        self.state = next;
        Ok(result)
    }

    /// 设置当前场景；参与者必须是已注册角色。
    pub fn set_scene(&mut self, request: SceneRequest) -> Result<Scene> {
        self.ensure_admin_operation_allowed()?;
        let scene_id = request.scene_id.trim().to_string();
        let name = request.name.trim().to_string();
        let location = request
            .location
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        if scene_id.is_empty() || name.is_empty() {
            return Err(MemoryError::InvalidInput(
                "场景 scene_id / name 必须为非空字符串".into(),
            ));
        }
        let mut participants = BTreeSet::new();
        for id in request.participant_ids {
            let id = id.trim().to_string();
            if !self.state.current.actors.contains_key(&id) {
                return Err(MemoryError::NotFound(format!(
                    "场景参与者 `{id}` 未注册为角色"
                )));
            }
            participants.insert(id);
        }
        let scene = Scene {
            scene_id,
            name,
            location,
            participant_ids: participants,
        };
        let mut next = self.state.clone();
        next.current.scene = Some(scene.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(scene)
    }

    /// 当前场景。
    pub fn current_scene(&self) -> Option<&Scene> {
        self.state.current.scene.as_ref()
    }

    /// 清除当前场景。
    pub fn clear_scene(&mut self) -> Result<()> {
        self.ensure_admin_operation_allowed()?;
        let mut next = self.state.clone();
        next.current.scene = None;
        self.write_state(&next)?;
        self.state = next;
        Ok(())
    }

    /// 由**可信宿主 / 人类 / GM**确认一条已提交知识（不进入回合缓冲）。
    ///
    /// 该入口会把 `verified=true`、`provenance=user`、`source=user-confirmed`；绝不能暴露给 NPC
    /// 决策、模型工具或普通角色行为调用，否则等于让被审查者自我背书。角色“相信自己的信念”
    /// 不需要确认——`holder` 已经表达归属；此方法只用于独立的人类 / 宿主确认。
    pub fn host_confirm_knowledge(&mut self, doc_id: &str) -> Result<KnowledgeDoc> {
        self.recover_pending_load()?;
        if self.state.pending.is_some() {
            return Err(MemoryError::InvalidInput(
                "确认知识是已提交治理操作；请先 commit_turn / discard_turn".into(),
            ));
        }
        self.hub.confirm_knowledge(doc_id.trim())
    }

    // ------------------------------------------------------------------
    // 显式回合：缓冲、提交、丢弃
    // ------------------------------------------------------------------

    /// 打开一个新回合；游戏时间不得早于当前已提交时间。
    pub fn begin_turn(&mut self, game_time: i64) -> Result<u64> {
        self.recover_pending_load()?;
        if self.state.pending.is_some() {
            return Err(MemoryError::InvalidInput(
                "已有未提交回合；请先 commit_turn / discard_turn".into(),
            ));
        }
        if game_time < self.state.current.game_time {
            return Err(MemoryError::InvalidInput(format!(
                "回合游戏时间 {game_time} 不能早于当前 {}",
                self.state.current.game_time
            )));
        }
        let turn_id = self
            .state
            .current
            .turn
            .checked_add(1)
            .ok_or_else(|| MemoryError::Corrupt("回合号已耗尽".into()))?;
        let mut next = self.state.clone();
        next.pending = Some(PendingTurn {
            turn_id,
            game_time,
            started_at: util::now_timestamp(),
            memory_ops: Vec::new(),
            commitment_upserts: BTreeMap::new(),
            relationship_upserts: BTreeMap::new(),
            relationship_deletes: BTreeSet::new(),
            commit_started: false,
        });
        self.write_state(&next)?;
        self.state = next;
        Ok(turn_id)
    }

    /// 当前未提交回合摘要。
    pub fn pending_turn_info(&self) -> Option<PendingTurnInfo> {
        self.state.pending.as_ref().map(|pending| PendingTurnInfo {
            turn_id: pending.turn_id,
            game_time: pending.game_time,
            memory_operations: pending.memory_ops.len(),
            commitment_changes: pending.commitment_upserts.len(),
            relationship_changes: pending.relationship_upserts.len()
                + pending.relationship_deletes.len(),
            commit_started: pending.commit_started,
        })
    }

    /// 丢弃当前未提交回合；底层 Hub 从未被改写。
    pub fn discard_turn(&mut self) -> Result<bool> {
        if self.state.pending.is_none() {
            return Ok(false);
        }
        if self
            .state
            .pending
            .as_ref()
            .is_some_and(|pending| pending.commit_started)
        {
            return Err(MemoryError::InvalidInput(
                "commit_turn 已开始且可能部分写入 MemoryHub；不能直接丢弃，请重试 commit_turn 至成功"
                    .into(),
            ));
        }
        let mut next = self.state.clone();
        next.pending = None;
        self.write_state(&next)?;
        self.state = next;
        Ok(true)
    }

    fn pending_has_knowledge_id(&self, doc_id: &str) -> bool {
        self.state.pending.as_ref().is_some_and(|pending| {
            pending.memory_ops.iter().any(|operation| match operation {
                PendingMemoryOp::Remember { request } => request.doc_id.as_deref() == Some(doc_id),
                PendingMemoryOp::RecordEpisode { .. } => false,
            })
        })
    }

    fn pending_has_episode_id(&self, episode_id: &str) -> bool {
        self.state.pending.as_ref().is_some_and(|pending| {
            pending.memory_ops.iter().any(|operation| match operation {
                PendingMemoryOp::RecordEpisode { request } => {
                    request.episode_id.as_deref() == Some(episode_id)
                }
                PendingMemoryOp::Remember { .. } => false,
            })
        })
    }

    /// 缓冲一条知识 / 信念写入；未设置 `doc_id` 时由游戏层生成稳定 ID。
    ///
    /// `confirm=true` 且无 `doc_id` 的隐式“更新相似条目”语义不缓冲，需显式给 `doc_id`。
    pub fn remember(&mut self, mut request: RememberRequest) -> Result<String> {
        let pending = self.pending_turn()?;
        let scope = request.scope.trim().to_string();
        if !self.scope_known(&scope) {
            return Err(MemoryError::InvalidInput(format!(
                "scope `{scope}` 不属于任何已注册角色的可访问作用域"
            )));
        }
        request.scope = scope;
        let scope_for_holder = request.scope.clone();
        if let Some(holder) = request.holder.as_deref() {
            let holder_profile = self
                .state
                .current
                .actors
                .get(holder.trim())
                .ok_or_else(|| {
                    MemoryError::NotFound(format!("信念持有者 `{}` 未注册为角色", holder.trim()))
                })?;
            if !Self::actor_has_scope(holder_profile, &scope_for_holder) {
                return Err(MemoryError::InvalidInput(format!(
                    "信念持有者 `{}` 不能访问 scope `{scope_for_holder}`；角色不能持有自己看不到的信念",
                    holder_profile.actor_id
                )));
            }
            request.holder = Some(holder.trim().to_string());
        }
        if request.confirm && request.doc_id.is_none() {
            return Err(MemoryError::InvalidInput(
                "回合缓冲中的 confirm=true 必须显式指定 doc_id；请先取得冲突文档 ID".into(),
            ));
        }
        let doc_id = match request.doc_id.take() {
            Some(id) => {
                let id = id.trim().to_string();
                if id.is_empty() {
                    return Err(MemoryError::InvalidInput("doc_id 必须为非空字符串".into()));
                }
                if self.pending_has_knowledge_id(&id) {
                    return Err(MemoryError::InvalidInput(format!(
                        "本回合已缓冲过 doc_id `{id}`；为保证重试幂等，请合并为一次写入"
                    )));
                }
                id
            }
            None => loop {
                let candidate = format!("g_{}", util::unique_hex(16));
                if self.hub.get_knowledge(&candidate).is_none()
                    && !self.pending_has_knowledge_id(&candidate)
                {
                    break candidate;
                }
            },
        };
        request.doc_id = Some(doc_id.clone());
        self.hub.preflight_remember(&request)?;
        if pending.memory_ops.iter().any(|operation| match operation {
            PendingMemoryOp::Remember { request: other } => {
                other.doc_id.as_deref().is_some_and(|other_id| {
                    util::path_identity(Path::new(&util::hashed_stem(other_id, "doc")))
                        == util::path_identity(Path::new(&util::hashed_stem(&doc_id, "doc")))
                })
            }
            PendingMemoryOp::RecordEpisode { .. } => false,
        }) {
            return Err(MemoryError::Corrupt(format!(
                "本回合已缓冲的其它 doc_id 与 `{doc_id}` 派生同一知识文件名（哈希碰撞）；拒绝提交"
            )));
        }
        if let Some(vector) = request.vector.as_deref() {
            // 回合内多条新文档在缓冲时尚未进入 Hub；先把它们的向量空间一起检查，
            // 并禁止通过回合缓冲改变既有向量维度，避免第一条成功、第二条维度冲突后卡住重试。
            let mut existing_dimensions = self
                .hub
                .list_knowledge(None)
                .iter()
                .filter_map(|doc| doc.vector.as_ref().map(Vec::len))
                .collect::<BTreeSet<_>>();
            for operation in &pending.memory_ops {
                if let PendingMemoryOp::Remember {
                    request: pending_request,
                } = operation
                {
                    if let Some(pending_vector) = pending_request.vector.as_deref() {
                        existing_dimensions.insert(pending_vector.len());
                    }
                }
            }
            if existing_dimensions.iter().any(|len| *len != vector.len()) {
                return Err(MemoryError::InvalidInput(format!(
                    "GameMemory 回合写入的外部向量维度 {} 与当前 / 本回合待写入维度 {:?} 不一致；回合缓冲不支持改变向量维度",
                    vector.len(),
                    existing_dimensions
                )));
            }
        }
        let mut next = self.state.clone();
        let pending = next
            .pending
            .as_mut()
            .ok_or_else(|| MemoryError::InvalidInput("当前没有打开的回合".into()))?;
        pending.memory_ops.push(PendingMemoryOp::Remember {
            request: Box::new(request),
        });
        self.write_state(&next)?;
        self.state = next;
        Ok(doc_id)
    }

    /// 缓冲一条只对 `owner` 可见的私有知识（scope=`actor:<owner>`）。
    pub fn remember_private(
        &mut self,
        owner: &str,
        mut request: RememberRequest,
    ) -> Result<String> {
        if !self.state.current.actors.contains_key(owner.trim()) {
            return Err(MemoryError::NotFound(format!(
                "角色 `{}` 不存在",
                owner.trim()
            )));
        }
        request.scope = Self::private_scope(owner);
        self.remember(request)
    }

    /// 缓冲一条 Episode；未设置 ID 时由游戏层生成稳定 ID。
    pub fn record_episode(&mut self, mut request: EpisodeRequest) -> Result<String> {
        let turn_game_time = self.pending_turn()?.game_time;
        if request.game_time > turn_game_time {
            return Err(MemoryError::InvalidInput(format!(
                "Episode game_time {} 晚于当前回合时间 {turn_game_time}；未来事件请作为计划 / 承诺记录，不能冒充已发生经历",
                request.game_time
            )));
        }
        let scope = request.scope.trim().to_string();
        if !self.scope_known(&scope) {
            return Err(MemoryError::InvalidInput(format!(
                "scope `{scope}` 不属于任何已注册角色的可访问作用域"
            )));
        }
        request.scope = scope;
        let episode_id = match request.episode_id.take() {
            Some(id) => {
                let id = id.trim().to_string();
                if id.is_empty() {
                    return Err(MemoryError::InvalidInput(
                        "episode_id 必须为非空字符串".into(),
                    ));
                }
                if self.pending_has_episode_id(&id) {
                    return Err(MemoryError::InvalidInput(format!(
                        "本回合已缓冲过 episode_id `{id}`"
                    )));
                }
                id
            }
            None => loop {
                let candidate = format!("ep_{}", util::unique_hex(16));
                if self.hub.get_episode(&candidate).is_none()
                    && !self.pending_has_episode_id(&candidate)
                {
                    break candidate;
                }
            },
        };
        request.episode_id = Some(episode_id.clone());
        self.hub.preflight_episode(&request)?;
        if self.state.pending.as_ref().is_some_and(|pending| {
            pending.memory_ops.iter().any(|operation| match operation {
                PendingMemoryOp::RecordEpisode { request: other } => {
                    other.episode_id.as_deref().is_some_and(|other_id| {
                        util::path_identity(Path::new(&util::hashed_stem(other_id, "episode")))
                            == util::path_identity(Path::new(&util::hashed_stem(
                                &episode_id,
                                "episode",
                            )))
                    })
                }
                PendingMemoryOp::Remember { .. } => false,
            })
        }) {
            return Err(MemoryError::Corrupt(format!(
                "本回合已缓冲的其它 episode_id 与 `{episode_id}` 派生同一事件文件名（哈希碰撞）；拒绝提交"
            )));
        }
        let mut next = self.state.clone();
        let pending = next
            .pending
            .as_mut()
            .ok_or_else(|| MemoryError::InvalidInput("当前没有打开的回合".into()))?;
        pending
            .memory_ops
            .push(PendingMemoryOp::RecordEpisode { request });
        self.write_state(&next)?;
        self.state = next;
        Ok(episode_id)
    }

    /// 提交当前回合：先幂等应用 Hub 写入，再原子写回游戏层状态。
    ///
    /// 中途 I/O / 校验失败时 pending 保留；已成功写入的 Remember 重试为 `Unchanged` /
    /// `Updated` 等幂等结果，Episode 重试报告 `EpisodeAlreadyPresent`。同一回合内不允许对同一
    /// 知识 / Episode ID 缓冲多条写入，避免重放破坏幂等。
    pub fn commit_turn(&mut self) -> Result<TurnCommitReport> {
        let pending = self.state.pending.clone().ok_or_else(|| {
            MemoryError::InvalidInput("当前没有打开的回合；请先 begin_turn".into())
        })?;
        if !pending.commit_started {
            self.preflight_pending_knowledge(&pending)?;
            let mut started = self.state.clone();
            started
                .pending
                .as_mut()
                .expect("已确认 pending 存在")
                .commit_started = true;
            self.write_state(&started)?;
            self.state = started;
        }
        let mut memory = Vec::with_capacity(pending.memory_ops.len());
        for (index, operation) in pending.memory_ops.iter().enumerate() {
            match operation {
                PendingMemoryOp::Remember { request } => {
                    let result = self.hub.remember((**request).clone())?;
                    let doc = result.doc.ok_or_else(|| {
                        MemoryError::Corrupt(format!("remember 结果缺少文档（op_index={index}）"))
                    })?;
                    let outcome = match result.status {
                        RememberStatus::Created => TurnMemoryOutcome::Created,
                        RememberStatus::Updated => TurnMemoryOutcome::Updated,
                        RememberStatus::Unchanged => TurnMemoryOutcome::Unchanged,
                        RememberStatus::NeedsConfirmation => TurnMemoryOutcome::NeedsConfirmation,
                    };
                    memory.push(TurnMemoryResult {
                        operation_index: index,
                        id: doc.doc_id,
                        outcome,
                        similarity: result.similarity,
                        conflict_reason: result.conflict_reason,
                    });
                }
                PendingMemoryOp::RecordEpisode { request } => {
                    let id = request.episode_id.clone().ok_or_else(|| {
                        MemoryError::Corrupt("缓冲的 Episode 缺少游戏层已分配的 episode_id".into())
                    })?;
                    let (outcome, similarity, conflict_reason) =
                        if self.hub.get_episode(&id).is_some() {
                            (TurnMemoryOutcome::EpisodeAlreadyPresent, None, None)
                        } else {
                            let episode = self.hub.record_episode(request.clone())?;
                            let _ = episode;
                            (TurnMemoryOutcome::EpisodeRecorded, None, None)
                        };
                    memory.push(TurnMemoryResult {
                        operation_index: index,
                        id,
                        outcome,
                        similarity,
                        conflict_reason,
                    });
                }
            }
        }

        let mut next = self.state.clone();
        let commitments_applied = pending.commitment_upserts.len();
        let relationships_applied =
            pending.relationship_upserts.len() + pending.relationship_deletes.len();
        next.current.commitments.extend(pending.commitment_upserts);
        for key in &pending.relationship_deletes {
            next.current.relationships.remove(key);
        }
        next.current
            .relationships
            .extend(pending.relationship_upserts);
        next.current.turn = pending.turn_id;
        next.current.game_time = pending.game_time;
        next.pending = None;
        self.write_state(&next)?;
        self.state = next;
        Ok(TurnCommitReport {
            turn: pending.turn_id,
            game_time: pending.game_time,
            memory,
            commitments_applied,
            relationships_applied,
        })
    }

    /// 在真正写 Hub 前，按 pending 顺序投影知识集合，找出只有顺序应用后才出现的硬错误
    /// （最典型：同回合确认覆盖两条文档为同一段文字，第二条会撞上第一条）。
    fn preflight_pending_knowledge(&self, pending: &PendingTurn) -> Result<()> {
        let mut docs: BTreeMap<String, ProjectedKnowledge> = self
            .hub
            .list_knowledge(None)
            .into_iter()
            .map(|doc| {
                (
                    doc.doc_id.clone(),
                    ProjectedKnowledge {
                        doc_id: doc.doc_id,
                        text: doc.text,
                        category: doc.category,
                        scope: text::canonical_text(&doc.scope),
                        holder: doc.holder.as_deref().map(text::canonical_text),
                        valid_from: doc.valid_from,
                        valid_until: doc.valid_until,
                    },
                )
            })
            .collect();
        let threshold = self.hub.config().conflict_threshold;
        for (index, operation) in pending.memory_ops.iter().enumerate() {
            let PendingMemoryOp::Remember { request } = operation else {
                continue;
            };
            let id = request.doc_id.as_deref().ok_or_else(|| {
                MemoryError::Corrupt("缓冲的知识写入缺少游戏层已分配的 doc_id".into())
            })?;
            let candidate = ProjectedKnowledge::from_request(id, request);
            let candidate_canonical = candidate.canonical_text();
            if let Some(existing) = docs.get(id).cloned() {
                if existing.canonical_text() == candidate_canonical {
                    continue;
                }
                if !request.confirm {
                    continue;
                }
                if let Some(other) = docs.values().find(|other| {
                    other.doc_id != id
                        && other.same_perspective(&candidate)
                        && other.same_validity(&candidate)
                        && other.canonical_text() == candidate_canonical
                }) {
                    return Err(MemoryError::InvalidInput(format!(
                        "本回合顺序投影：第 {} 条 confirm 覆盖 {} 会与 {} 同视角同有效期同文；请先合并 / 删除另一条或拆分回合",
                        index + 1,
                        id,
                        other.doc_id
                    )));
                }
                docs.insert(id.to_string(), candidate);
                continue;
            }
            // 新文档先走 Hub 的 exact 槽位去重：若已有同文同槽，会返回 Unchanged 而不是新建请求 ID。
            if docs.values().any(|other| {
                other.same_perspective(&candidate)
                    && other.same_validity(&candidate)
                    && other.canonical_text() == candidate_canonical
            }) {
                continue;
            }
            if threshold > 0.0 {
                let candidate_tokens = text::token_set(&candidate.text);
                let similar = docs.values().any(|other| {
                    other.same_perspective(&candidate)
                        && other.overlaps_validity(candidate.valid_from, candidate.valid_until)
                        && text::jaccard(&candidate_tokens, &text::token_set(&other.text))
                            >= threshold
                });
                if similar && !request.confirm {
                    // Hub 会返回 NeedsConfirmation，不写任何文档，后续投影保持不变。
                    continue;
                }
            }
            docs.insert(id.to_string(), candidate);
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // 承诺与关系态度
    // ------------------------------------------------------------------

    /// 缓冲新增承诺 / 计划 / 义务 / 进行中事件。
    pub fn add_commitment(&mut self, request: CommitmentRequest) -> Result<Commitment> {
        let pending = self.pending_turn()?;
        let owner = request.owner.trim().to_string();
        let counterparty = request
            .counterparty
            .as_deref()
            .map(str::trim)
            .map(str::to_string);
        let scope = request.scope.trim().to_string();
        let summary = request.summary.trim().to_string();
        if owner.is_empty() || summary.is_empty() || scope.is_empty() {
            return Err(MemoryError::InvalidInput(
                "承诺 owner / summary / scope 必须为非空字符串".into(),
            ));
        }
        let owner_profile = self
            .state
            .current
            .actors
            .get(&owner)
            .ok_or_else(|| MemoryError::NotFound(format!("角色 `{owner}` 不存在")))?;
        if !Self::actor_has_scope(owner_profile, &scope) {
            return Err(MemoryError::InvalidInput(format!(
                "角色 `{owner}` 不能访问承诺 scope `{scope}`"
            )));
        }
        if let Some(counterparty) = counterparty.as_deref() {
            let profile = self.state.current.actors.get(counterparty).ok_or_else(|| {
                MemoryError::NotFound(format!("对方角色 `{counterparty}` 不存在"))
            })?;
            if !Self::actor_has_scope(profile, &scope) {
                return Err(MemoryError::InvalidInput(format!(
                    "对方角色 `{counterparty}` 不能访问承诺 scope `{scope}`"
                )));
            }
        }
        let made_at = request.made_at.unwrap_or(pending.game_time);
        if made_at > pending.game_time {
            return Err(MemoryError::InvalidInput(
                "承诺 made_at 不能晚于当前回合游戏时间".into(),
            ));
        }
        if let Some(due_at) = request.due_at {
            if due_at < made_at {
                return Err(MemoryError::InvalidInput(
                    "承诺 due_at 不能早于 made_at".into(),
                ));
            }
        }
        let commitment_id = match request.commitment_id.as_deref().map(str::trim) {
            Some(id) if !id.is_empty() => {
                if self.state.current.commitments.contains_key(id)
                    || pending.commitment_upserts.contains_key(id)
                {
                    return Err(MemoryError::InvalidInput(format!(
                        "承诺 `{id}` 已存在；状态变更请用 set_commitment_status"
                    )));
                }
                id.to_string()
            }
            _ => loop {
                let candidate = format!("cm_{}", util::unique_hex(16));
                if !self.state.current.commitments.contains_key(&candidate)
                    && !pending.commitment_upserts.contains_key(&candidate)
                {
                    break candidate;
                }
            },
        };
        let commitment = Commitment {
            commitment_id: commitment_id.clone(),
            owner,
            counterparty,
            kind: request.kind,
            summary,
            scope,
            made_at_game_time: made_at,
            due_at: request.due_at,
            status: CommitmentStatus::Open,
            created_turn: pending.turn_id,
            updated_turn: pending.turn_id,
        };
        let mut next = self.state.clone();
        let pending = next
            .pending
            .as_mut()
            .ok_or_else(|| MemoryError::InvalidInput("当前没有打开的回合".into()))?;
        pending
            .commitment_upserts
            .insert(commitment_id, commitment.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(commitment)
    }

    /// 在回合内重谈一条尚为 Open 的承诺：可改摘要、对方、到期时间，保留稳定 ID。
    pub fn update_commitment(
        &mut self,
        commitment_id: &str,
        update: &CommitmentUpdate,
    ) -> Result<Commitment> {
        let pending = self.pending_turn()?;
        let id = commitment_id.trim();
        let mut commitment = pending
            .commitment_upserts
            .get(id)
            .or_else(|| self.state.current.commitments.get(id))
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("承诺 `{id}` 不存在")))?;
        if commitment.status != CommitmentStatus::Open {
            return Err(MemoryError::InvalidInput(format!(
                "承诺 `{id}` 当前不是 Open；请先把状态改回 Open 再重谈"
            )));
        }
        if update.summary.is_none() && update.counterparty.is_none() && update.due_at.is_none() {
            return Ok(commitment);
        }
        if let Some(summary) = update.summary.as_deref() {
            let summary = summary.trim();
            if summary.is_empty() {
                return Err(MemoryError::InvalidInput("承诺摘要不能为空".into()));
            }
            commitment.summary = summary.to_string();
        }
        if let Some(counterparty) = update.counterparty.as_ref() {
            if let Some(counterparty) = counterparty.as_deref() {
                let counterparty = counterparty.trim();
                let profile = self.state.current.actors.get(counterparty).ok_or_else(|| {
                    MemoryError::NotFound(format!("对方角色 `{counterparty}` 不存在"))
                })?;
                if !Self::actor_has_scope(profile, &commitment.scope) {
                    return Err(MemoryError::InvalidInput(format!(
                        "对方角色 `{counterparty}` 不能访问承诺 scope `{}`",
                        commitment.scope
                    )));
                }
                commitment.counterparty = Some(counterparty.to_string());
            } else {
                commitment.counterparty = None;
            }
        }
        if let Some(due_at) = update.due_at {
            if due_at.is_some_and(|due| due < commitment.made_at_game_time) {
                return Err(MemoryError::InvalidInput(
                    "承诺 due_at 不能早于 made_at；要取消请用 commitment status".into(),
                ));
            }
            commitment.due_at = due_at;
        }
        commitment.updated_turn = pending.turn_id;
        let mut next = self.state.clone();
        next.pending
            .as_mut()
            .expect("已确认打开回合")
            .commitment_upserts
            .insert(id.to_string(), commitment.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(commitment)
    }

    /// 缓冲修改承诺状态，支持在回合内更新刚新增且尚未提交的承诺。
    pub fn set_commitment_status(
        &mut self,
        commitment_id: &str,
        status: CommitmentStatus,
    ) -> Result<Commitment> {
        let pending = self.pending_turn()?;
        let id = commitment_id.trim();
        let mut commitment = pending
            .commitment_upserts
            .get(id)
            .or_else(|| self.state.current.commitments.get(id))
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("承诺 `{id}` 不存在")))?;
        commitment.status = status;
        commitment.updated_turn = pending.turn_id;
        let mut next = self.state.clone();
        next.pending
            .as_mut()
            .expect("已确认打开回合")
            .commitment_upserts
            .insert(id.to_string(), commitment.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(commitment)
    }

    /// 全部承诺（可按状态过滤），按 ID 排序。
    pub fn commitments(&self, status: Option<CommitmentStatus>) -> Vec<Commitment> {
        self.state
            .current
            .commitments
            .values()
            .filter(|commitment| status.is_none_or(|wanted| commitment.status == wanted))
            .cloned()
            .collect()
    }

    /// 按 ID 读取已提交承诺。
    pub fn get_commitment(&self, commitment_id: &str) -> Option<&Commitment> {
        self.state.current.commitments.get(commitment_id.trim())
    }

    /// 完整设置 `from → to` 的态度（只对 `from` 的对话召回可见）。
    pub fn set_relationship(&mut self, request: RelationshipRequest) -> Result<Relationship> {
        let pending = self.pending_turn()?;
        let from = request.from.trim().to_string();
        let to = request.to.trim().to_string();
        self.validate_relationship_endpoints(&from, &to)?;
        validate_attitude(&request.attitude)?;
        let relationship = Relationship {
            from,
            to,
            attitude: request.attitude,
            updated_turn: pending.turn_id,
        };
        let mut next = self.state.clone();
        let key = format!("{}\n{}", relationship.from, relationship.to);
        let pending = next.pending.as_mut().expect("已确认打开回合");
        pending.relationship_deletes.remove(&key);
        pending
            .relationship_upserts
            .insert(key, relationship.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(relationship)
    }

    /// 对已有 / 中性态度做增量并钳制到合法范围。
    pub fn adjust_relationship(
        &mut self,
        from: &str,
        to: &str,
        delta: AttitudeDelta,
    ) -> Result<Relationship> {
        let pending = self.pending_turn()?;
        let from = from.trim().to_string();
        let to = to.trim().to_string();
        self.validate_relationship_endpoints(&from, &to)?;
        if !(delta.trust.is_finite() && delta.affinity.is_finite() && delta.fear.is_finite()) {
            return Err(MemoryError::InvalidInput(
                "关系态度增量必须为有限数字".into(),
            ));
        }
        let key = format!("{from}\n{to}");
        let current = if pending.relationship_deletes.contains(&key) {
            Attitude::default()
        } else {
            pending
                .relationship_upserts
                .get(&key)
                .or_else(|| self.state.current.relationships.get(&key))
                .map_or(Attitude::default(), |relationship| relationship.attitude)
        };
        let attitude = Attitude {
            trust: (current.trust + delta.trust).clamp(-1.0, 1.0),
            affinity: (current.affinity + delta.affinity).clamp(-1.0, 1.0),
            fear: (current.fear + delta.fear).clamp(0.0, 1.0),
        };
        validate_attitude(&attitude)?;
        let relationship = Relationship {
            from,
            to,
            attitude,
            updated_turn: pending.turn_id,
        };
        let mut next = self.state.clone();
        let pending = next.pending.as_mut().expect("已确认打开回合");
        pending.relationship_deletes.remove(&key);
        pending
            .relationship_upserts
            .insert(key, relationship.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(relationship)
    }

    /// 缓冲移除一段有向关系态度；不存在时返回 `false`，不会留下中性占位。
    pub fn remove_relationship(&mut self, from: &str, to: &str) -> Result<bool> {
        let pending = self.pending_turn()?;
        let from = from.trim().to_string();
        let to = to.trim().to_string();
        self.validate_relationship_endpoints(&from, &to)?;
        let key = format!("{from}\n{to}");
        let existed_in_pending = pending.relationship_upserts.contains_key(&key);
        let existed_committed = self.state.current.relationships.contains_key(&key);
        if !existed_in_pending
            && (!existed_committed || pending.relationship_deletes.contains(&key))
        {
            return Ok(false);
        }
        let mut next = self.state.clone();
        let pending = next.pending.as_mut().expect("已确认打开回合");
        pending.relationship_upserts.remove(&key);
        if existed_committed {
            pending.relationship_deletes.insert(key);
        }
        self.write_state(&next)?;
        self.state = next;
        Ok(true)
    }

    fn validate_relationship_endpoints(&self, from: &str, to: &str) -> Result<()> {
        if from.is_empty() || to.is_empty() {
            return Err(MemoryError::InvalidInput(
                "关系 from / to 必须为非空字符串".into(),
            ));
        }
        if from == to {
            return Err(MemoryError::InvalidInput(
                "关系 from 与 to 不能是同一角色".into(),
            ));
        }
        for actor in [from, to] {
            if !self.state.current.actors.contains_key(actor) {
                return Err(MemoryError::NotFound(format!("角色 `{actor}` 不存在")));
            }
        }
        Ok(())
    }

    /// 以 `from` 为起点的关系态度；`None` 表示全部。
    pub fn relationships(&self, from: Option<&str>) -> Vec<Relationship> {
        self.state
            .current
            .relationships
            .values()
            .filter(|relationship| from.is_none_or(|wanted| relationship.from == wanted))
            .cloned()
            .collect()
    }

    // ------------------------------------------------------------------
    // 按角色 / 场景 / 意图召回与模型上下文
    // ------------------------------------------------------------------

    /// 按角色可访问 scope、当前有效期、当前场景与意图组装召回候选。
    ///
    /// 只返回该角色可访问 scope，以及“客观事实 + 该角色自己的信念”；它不会把其他角色的
    /// `holder` 信念混入。`scope / holder` 仍是宿主声明标签，本保证针对通过 GameMemory 的 API。
    pub fn recall_for(&self, actor_id: &str, options: &RecallOptions) -> Result<RecallBundle> {
        if self.state.pending_load.is_some() {
            return Err(MemoryError::Corrupt(
                "存在未完成的读档恢复；请重新打开 GameMemory 或重试 load_game".into(),
            ));
        }
        let actor_id = actor_id.trim();
        let actor = self
            .state
            .current
            .actors
            .get(actor_id)
            .ok_or_else(|| MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")))?;
        let now = self.state.current.game_time;
        let scene = match options.scene_id.as_deref() {
            Some(scene_id) => Some(
                self.state
                    .current
                    .scene
                    .clone()
                    .filter(|scene| scene.scene_id == scene_id.trim())
                    .ok_or_else(|| {
                        MemoryError::NotFound(format!("场景 `{}` 不存在", scene_id.trim()))
                    })?,
            ),
            None => self.state.current.scene.clone(),
        };
        let query = options.query.trim().to_string();
        let include_closed = options.include_closed;

        let knowledge = if options.max_knowledge == 0 || query.is_empty() {
            Vec::new()
        } else {
            let view = KnowledgeView::new()
                .scopes(actor.accessible_scopes.iter().cloned())
                .facts()
                .holder(actor.actor_id.clone());
            let search = SearchOptions::default()
                .top_k(options.max_knowledge)
                .view(view)
                .as_of(now)
                .include_archived(include_closed);
            self.hub.search(&query, &search)?
        };

        let mut episodes: Vec<(EpisodeHit, f64, String)> = Vec::new();
        if options.max_episodes > 0 {
            let mut by_id: HashMap<String, (EpisodeHit, f64, String)> = HashMap::new();
            for scope in &actor.accessible_scopes {
                let search = EpisodeSearchOptions::default()
                    // 场景 / 亲历 boost 发生在合并后的全局排序；先拿到全部原始命中，
                    // 否则被 boost 的低原始名次条目会在 per-scope 预截断时丢掉。
                    .top_k(usize::MAX)
                    .scope(scope.clone())
                    .game_time_range(i64::MIN, now)
                    .include_archived(include_closed);
                for hit in self.hub.search_episodes(&query, &search)? {
                    let mut boost = 1.0f64;
                    let mut why = format!("检索分 {:.4}", hit.score);
                    if let Some(location) =
                        scene.as_ref().and_then(|scene| scene.location.as_deref())
                    {
                        if hit.episode.location.as_deref().is_some_and(|value| {
                            text::canonical_text(value) == text::canonical_text(location)
                        }) {
                            boost += 0.15;
                            why.push_str("；同地点 +15%");
                        }
                    }
                    let actor_participated = hit.episode.participants.iter().any(|participant| {
                        text::canonical_text(participant) == text::canonical_text(&actor.actor_id)
                    });
                    if actor_participated {
                        boost += 0.10;
                        why.push_str("；角色亲历 +10%");
                    }
                    if scene.as_ref().is_some_and(|scene| {
                        hit.episode.participants.iter().any(|participant| {
                            scene.participant_ids.iter().any(|present| {
                                text::canonical_text(participant) == text::canonical_text(present)
                            })
                        })
                    }) {
                        boost += 0.05;
                        why.push_str("；在场者相关 +5%");
                    }
                    let rank = if query.is_empty() {
                        boost
                    } else {
                        hit.score * boost
                    };
                    let id = hit.episode.episode_id.clone();
                    let replace = by_id.get(&id).is_none_or(|(_, current, _)| rank > *current);
                    if replace {
                        by_id.insert(id, (hit, rank, why));
                    }
                }
            }
            episodes = by_id.into_values().collect();
            if query.is_empty() {
                episodes.sort_by(|left, right| {
                    right
                        .0
                        .episode
                        .game_time
                        .cmp(&left.0.episode.game_time)
                        .then_with(|| right.0.episode.importance.cmp(&left.0.episode.importance))
                        .then_with(|| left.0.episode.episode_id.cmp(&right.0.episode.episode_id))
                });
            } else {
                episodes.sort_by(|left, right| {
                    right
                        .1
                        .total_cmp(&left.1)
                        .then_with(|| left.0.episode.episode_id.cmp(&right.0.episode.episode_id))
                });
            }
            episodes.truncate(options.max_episodes);
        }

        let mut commitments: Vec<(Commitment, usize)> = Vec::new();
        if options.max_commitments > 0 {
            let query_tokens: BTreeSet<String> = text::tokenize(&query).into_iter().collect();
            let planning = options.intent == RecallIntent::Planning;
            for commitment in self.state.current.commitments.values() {
                if !Self::actor_has_scope(actor, &commitment.scope) {
                    continue;
                }
                if !include_closed && commitment.status != CommitmentStatus::Open {
                    continue;
                }
                let searchable = format!(
                    "{} {} {}",
                    commitment.commitment_id,
                    commitment.summary,
                    commitment.kind_label()
                );
                let searchable = text::canonical_text(&searchable);
                let term_tokens: BTreeSet<String> =
                    text::tokenize(&searchable).into_iter().collect();
                let matched = query_tokens
                    .iter()
                    .filter(|token| term_tokens.contains(*token))
                    .count();
                if !planning && !query.is_empty() && matched == 0 {
                    continue;
                }
                commitments.push((commitment.clone(), matched));
            }
            commitments.sort_by(|left, right| {
                let due = |commitment: &Commitment| commitment.due_at.unwrap_or(i64::MAX);
                if planning {
                    due(&left.0)
                        .cmp(&due(&right.0))
                        .then_with(|| right.1.cmp(&left.1))
                } else {
                    right
                        .1
                        .cmp(&left.1)
                        .then_with(|| due(&left.0).cmp(&due(&right.0)))
                }
                .then_with(|| left.0.commitment_id.cmp(&right.0.commitment_id))
            });
            commitments.truncate(options.max_commitments);
        }

        let mut relationships: Vec<Relationship> = self
            .state
            .current
            .relationships
            .values()
            .filter(|relationship| relationship.from == actor.actor_id)
            .cloned()
            .collect();
        relationships.sort_by(|left, right| {
            right
                .attitude
                .salience()
                .total_cmp(&left.attitude.salience())
                .then_with(|| left.to.cmp(&right.to))
        });
        relationships.truncate(options.max_relationships);

        let mut explanations = Vec::new();
        for hit in &knowledge {
            let holder = hit.holder.as_deref().map_or_else(
                || {
                    if hit.verified {
                        "已确认的客观事实".to_string()
                    } else {
                        "未确认陈述（不等于客观事实）".to_string()
                    }
                },
                |holder| format!("{holder} 的信念（未必为真）"),
            );
            explanations.push(RecallExplanation {
                id: hit.doc_id.clone(),
                source: RecallSource::Knowledge,
                reason: format!(
                    "scope `{}` 可访问；{holder}；有效时间已按当前游戏时间校验；得分 {:.4}",
                    hit.scope, hit.score
                ),
            });
        }
        for (hit, rank, why) in &episodes {
            explanations.push(RecallExplanation {
                id: hit.episode.episode_id.clone(),
                source: RecallSource::Episode,
                reason: format!(
                    "scope `{}` 可访问；{why}；综合排序 {rank:.4}",
                    hit.episode.scope
                ),
            });
        }
        for (commitment, matched) in &commitments {
            explanations.push(RecallExplanation {
                id: commitment.commitment_id.clone(),
                source: RecallSource::Commitment,
                reason: format!(
                    "scope `{}` 可访问；状态 {:?}；关键词命中 {matched}；到期 {:?}",
                    commitment.scope, commitment.status, commitment.due_at
                ),
            });
        }
        for relationship in &relationships {
            explanations.push(RecallExplanation {
                id: format!("{}->{}", relationship.from, relationship.to),
                source: RecallSource::Relationship,
                reason: format!(
                    "以 {} 为起点的有向态度；显著度 {:.3}",
                    relationship.from,
                    relationship.attitude.salience()
                ),
            });
        }

        Ok(RecallBundle {
            actor_id: actor.actor_id.clone(),
            actor_name: actor.display_name.clone(),
            query,
            intent: options.intent,
            game_time: now,
            scene,
            knowledge,
            episodes: episodes.into_iter().map(|(hit, _, _)| hit).collect(),
            commitments: commitments
                .into_iter()
                .map(|(commitment, _)| commitment)
                .collect(),
            relationships,
            explanations,
        })
    }

    // ------------------------------------------------------------------
    // 游戏时间整理
    // ------------------------------------------------------------------

    /// 在当前已提交游戏时间显式运行生命周期 / 可选巩固，并把到期 Open 承诺标为 Expired。
    ///
    /// 需要没有未提交回合；不会后台调度。底层生命周期 / 巩固可能部分完成，重试幂等。
    pub fn maintain(&mut self, policy: &MaintenancePolicy) -> Result<MaintenanceReport> {
        self.recover_pending_load()?;
        if self.state.pending.is_some() {
            return Err(MemoryError::InvalidInput(
                "整理不能在未提交回合中运行；请先 commit_turn / discard_turn".into(),
            ));
        }
        let game_time = self.state.current.game_time;
        let turn = self.state.current.turn;
        let lifecycle = self
            .hub
            .apply_memory_lifecycle(game_time, policy.lifecycle)?;
        let consolidation = match &policy.consolidation {
            Some(policy) => Some(self.hub.consolidate_episodes(policy)?),
            None => None,
        };
        let mut next = self.state.clone();
        let mut expired_commitments = 0;
        for commitment in next.current.commitments.values_mut() {
            if commitment.status == CommitmentStatus::Open
                && commitment.due_at.is_some_and(|due| due < game_time)
            {
                commitment.status = CommitmentStatus::Expired;
                commitment.updated_turn = turn;
                expired_commitments += 1;
            }
        }
        if expired_commitments > 0 {
            self.write_state(&next)?;
            self.state = next;
        }
        Ok(MaintenanceReport {
            turn,
            game_time,
            expired_commitments,
            lifecycle,
            consolidation,
        })
    }

    // ------------------------------------------------------------------
    // 保存 / 读档绑定
    // ------------------------------------------------------------------

    /// 保存一个游戏槽：为全部 MemoryHub 业务层建 checkpoint，并在同一槽内保存角色 / 关系 /
    /// 承诺 / 场景 / 回合快照。存在未提交回合时拒绝。
    pub fn save_game(&mut self, save_id: &str, label: Option<&str>) -> Result<GameSaveReport> {
        let save_id = save_id.trim();
        if save_id.starts_with("__safety_") {
            return Err(MemoryError::InvalidInput(
                "save_id 前缀 `__safety_` 为自动保护槽保留".into(),
            ));
        }
        self.save_game_internal(save_id, label, false)
    }

    fn save_game_internal(
        &mut self,
        save_id: &str,
        label: Option<&str>,
        is_safety: bool,
    ) -> Result<GameSaveReport> {
        let save_id = save_id.trim();
        if save_id.is_empty() {
            return Err(MemoryError::InvalidInput("save_id 必须为非空字符串".into()));
        }
        if self.state.pending.is_some() {
            return Err(MemoryError::InvalidInput(
                "有未提交回合，不能存档；请先 commit_turn / discard_turn".into(),
            ));
        }
        self.recover_pending_load()?;
        let label = label
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let checkpoint_name = format!(
            "game-save:{}:turn-{}:{}",
            save_id,
            self.state.current.turn,
            util::unique_hex(8)
        );
        let checkpoint = self
            .hub
            .create_memory_checkpoint(&checkpoint_name, label.as_deref())?;
        let info = SaveSlotInfo {
            save_id: save_id.to_string(),
            label: label.clone(),
            checkpoint_id: checkpoint.checkpoint_id.clone(),
            turn: self.state.current.turn,
            game_time: self.state.current.game_time,
            created_at: checkpoint.created_at.clone(),
            is_safety,
        };
        let mut next = self.state.clone();
        next.saves.insert(
            save_id.to_string(),
            SaveSlot {
                info: info.clone(),
                snapshot: next.current.clone(),
            },
        );
        // checkpoint 可能已经成为孤儿，但未被当前状态引用；重试会创建新的完整绑定。
        self.write_state(&next)?;
        self.state = next;
        Ok(GameSaveReport {
            save_id: info.save_id,
            label: info.label,
            checkpoint_id: info.checkpoint_id,
            turn: info.turn,
            game_time: info.game_time,
            created_at: info.created_at,
        })
    }

    /// 列出玩家可见保存槽（不含 `__safety_*` 自动保护槽），按 ID 排序。
    pub fn list_saves(&self) -> Vec<SaveSlotInfo> {
        self.state
            .saves
            .values()
            .filter(|slot| !slot.info.is_safety)
            .map(|slot| slot.info.clone())
            .collect()
    }

    /// 列出所有保存槽（包括自动保护槽），按 ID 排序。
    pub fn list_all_saves(&self) -> Vec<SaveSlotInfo> {
        self.state
            .saves
            .values()
            .map(|slot| slot.info.clone())
            .collect()
    }

    /// 读取一个保存槽摘要。
    pub fn get_save(&self, save_id: &str) -> Option<&SaveSlotInfo> {
        self.state.saves.get(save_id.trim()).map(|slot| &slot.info)
    }

    /// 读取保存槽：先记录恢复意图，再恢复 MemoryHub checkpoint，最后原子写回游戏层快照。
    ///
    /// 读取前会把当前完整游戏状态自动保存为一个 `__safety_*` 槽；返回的 `safety_save_id`
    /// 可通过 `load_game` 整体回到读档前。中途退出时下次打开会按恢复意图重试；有未提交回合时拒绝。
    pub fn load_game(&mut self, save_id: &str) -> Result<GameLoadReport> {
        let save_id = save_id.trim().to_string();
        if self.state.pending.is_some() {
            return Err(MemoryError::InvalidInput(
                "有未提交回合，不能读档；请先 commit_turn / discard_turn".into(),
            ));
        }
        if self.state.pending_load.is_some() {
            self.recover_pending_load()?;
        }
        let slot = self
            .state
            .saves
            .get(&save_id)
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("保存槽 `{save_id}` 不存在")))?;
        let safety_id = loop {
            let candidate = format!("__safety_{}", util::unique_hex(12));
            if !self.state.saves.contains_key(&candidate) {
                break candidate;
            }
        };
        let safety = self.save_game_internal(&safety_id, Some("自动保护：读取存档之前"), true)?;
        let mut intent = self.state.clone();
        intent.pending_load = Some(PendingLoad {
            save_id: save_id.clone(),
        });
        self.write_state(&intent)?;
        self.state = intent;
        if let Err(err) = self.hub.restore_memory_checkpoint(
            &slot.info.checkpoint_id,
            crate::checkpoint::MemoryRestoreOptions::new().save_current(false),
        ) {
            if !hub_restore_outcome_unknown(&err) {
                // Hub 已在返回错误前回滚旧文件与内存；清除意图，实例 / 下次打开仍可恢复使用。
                let mut cleared = self.state.clone();
                cleared.pending_load = None;
                self.write_state(&cleared)?;
                self.state = cleared;
            }
            return Err(err);
        }
        let mut next = self.state.clone();
        next.current = slot.snapshot;
        next.pending = None;
        next.pending_load = None;
        next.active_save_id = Some(save_id.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(GameLoadReport {
            save_id,
            checkpoint_id: slot.info.checkpoint_id,
            turn: slot.info.turn,
            game_time: slot.info.game_time,
            safety_checkpoint: Some(safety.checkpoint_id),
            safety_save_id: Some(safety.save_id),
        })
    }

    fn recover_pending_load(&mut self) -> Result<()> {
        let Some(intent) = self.state.pending_load.clone() else {
            return Ok(());
        };
        let slot = self
            .state
            .saves
            .get(&intent.save_id)
            .cloned()
            .ok_or_else(|| {
                MemoryError::Corrupt(format!("恢复意图引用了不存在的保存槽 `{}`", intent.save_id))
            })?;
        if let Err(err) = self.hub.restore_memory_checkpoint(
            &slot.info.checkpoint_id,
            crate::checkpoint::MemoryRestoreOptions::new().save_current(false),
        ) {
            if !hub_restore_outcome_unknown(&err) {
                let mut cleared = self.state.clone();
                cleared.pending_load = None;
                self.write_state(&cleared)?;
                self.state = cleared;
            }
            return Err(err);
        }
        let mut next = self.state.clone();
        next.current = slot.snapshot;
        next.pending = None;
        next.pending_load = None;
        next.active_save_id = Some(intent.save_id);
        self.write_state(&next)?;
        self.state = next;
        Ok(())
    }

    /// 游戏层状态摘要。
    pub fn info(&self) -> GameInfo {
        GameInfo {
            turn: self.state.current.turn,
            game_time: self.state.current.game_time,
            actor_count: self.state.current.actors.len(),
            current_scene: self
                .state
                .current
                .scene
                .as_ref()
                .map(|scene| scene.scene_id.clone()),
            pending_turn: self.state.pending.as_ref().map(|pending| pending.turn_id),
            active_save_id: self.state.active_save_id.clone(),
            save_count: self.state.saves.len(),
            commitment_count: self.state.current.commitments.len(),
            open_commitment_count: self
                .state
                .current
                .commitments
                .values()
                .filter(|commitment| commitment.status == CommitmentStatus::Open)
                .count(),
            relationship_count: self.state.current.relationships.len(),
        }
    }
}

impl RecallBundle {
    /// 把召回候选按意图排成有限预算的模型上下文。
    ///
    /// 预算用库的启发式 `estimate_tokens` 估算，不是模型真实 tokenizer；单条不截断而是整体
    /// 省略并记入 `omitted_ids`。提示明确区分事实与角色信念，要求模型不要把有限所知当全知。
    pub fn render_prompt(&self, max_estimated_tokens: usize) -> PromptContext {
        let scene = self.scene.as_ref().map_or_else(
            || "（未设置）".to_string(),
            |scene| {
                let location = scene
                    .location
                    .as_deref()
                    .map_or(String::new(), |location| format!(" / {location}"));
                format!("{}（{}）{location}", scene.name, scene.scene_id)
            },
        );
        let header = format!(
            "【角色】{}（{}）\n【场景】{scene}\n【当前游戏时间】{}\n【记忆规则】以下只代表该角色可获取的记忆，不是全知事实。标注为“信念”的内容可能错误或不完整；不要声称看到了未提供的记忆。\n",
            self.actor_name, self.actor_id, self.game_time
        );
        let mut text = truncate_to_estimated_tokens(&header, max_estimated_tokens);
        let mut included_ids = Vec::new();
        let mut omitted_ids = Vec::new();

        #[derive(Clone, Copy)]
        enum Section {
            Knowledge,
            Episode,
            Commitment,
            Relationship,
        }
        let order: &[Section] = match self.intent {
            RecallIntent::Planning => &[
                Section::Commitment,
                Section::Relationship,
                Section::Episode,
                Section::Knowledge,
            ],
            RecallIntent::Reflection => &[
                Section::Episode,
                Section::Knowledge,
                Section::Commitment,
                Section::Relationship,
            ],
            RecallIntent::Dialogue | RecallIntent::Auto => &[
                Section::Knowledge,
                Section::Episode,
                Section::Commitment,
                Section::Relationship,
            ],
        };

        let mut lines: Vec<(String, String)> = Vec::new();
        for section in order {
            match section {
                Section::Knowledge => {
                    for hit in &self.knowledge {
                        let label = hit.holder.as_deref().map_or_else(
                            || {
                                if hit.verified {
                                    "已确认的客观事实".to_string()
                                } else {
                                    "未确认陈述（不等于客观事实）".to_string()
                                }
                            },
                            |holder| format!("{holder} 的信念（可能不可靠）"),
                        );
                        let verified = if hit.verified {
                            "已确认"
                        } else {
                            "未确认"
                        };
                        lines.push((
                            format!("knowledge:{}", hit.doc_id),
                            format!(
                                "- [知识:{}][{label}][{verified}] {}（重要度 {}）",
                                hit.doc_id, hit.text, hit.importance
                            ),
                        ));
                    }
                }
                Section::Episode => {
                    for hit in &self.episodes {
                        let location = hit.episode.location.as_deref().unwrap_or("未知");
                        let participants = if hit.episode.participants.is_empty() {
                            "无记录".to_string()
                        } else {
                            hit.episode.participants.join("、")
                        };
                        let witnessed = hit.episode.participants.iter().any(|participant| {
                            text::canonical_text(participant)
                                == text::canonical_text(&self.actor_id)
                        });
                        let experience = if witnessed {
                            "亲历"
                        } else {
                            "可访问事件记录（角色未亲历）"
                        };
                        lines.push((
                            format!("episode:{}", hit.episode.episode_id),
                            format!(
                                "- [{experience}:{}][游戏时间 {}] {}（地点：{}；参与者：{}；重要度 {}）",
                                hit.episode.episode_id,
                                hit.episode.game_time,
                                hit.episode.summary,
                                location,
                                participants,
                                hit.episode.importance
                            ),
                        ));
                    }
                }
                Section::Commitment => {
                    for commitment in &self.commitments {
                        let due = commitment
                            .due_at
                            .map_or_else(|| "无期限".to_string(), |due| due.to_string());
                        let counterparty = commitment
                            .counterparty
                            .as_deref()
                            .map_or_else(|| "无明确对方".to_string(), str::to_string);
                        lines.push((
                            format!("commitment:{}", commitment.commitment_id),
                            format!(
                                "- [承诺:{}][{}][{}] {}（负责：{}；对方：{}；到期游戏时间：{}）",
                                commitment.commitment_id,
                                commitment.kind_label(),
                                commitment.status_label(),
                                commitment.summary,
                                commitment.owner,
                                counterparty,
                                due
                            ),
                        ));
                    }
                }
                Section::Relationship => {
                    for relationship in &self.relationships {
                        lines.push((
                            format!("relationship:{}->{}", relationship.from, relationship.to),
                            format!(
                                "- [关系] 对 {}：信任 {:+.2} / 好感 {:+.2} / 恐惧 {:.2}",
                                relationship.to,
                                relationship.attitude.trust,
                                relationship.attitude.affinity,
                                relationship.attitude.fear
                            ),
                        ));
                    }
                }
            }
        }

        for (id, line) in lines {
            let candidate = if text.is_empty() {
                line.clone()
            } else {
                format!("{text}\n{line}")
            };
            if util::estimate_tokens(&candidate) <= max_estimated_tokens {
                text = candidate;
                included_ids.push(id);
            } else {
                omitted_ids.push(id);
            }
        }
        PromptContext {
            estimated_tokens: util::estimate_tokens(&text),
            text,
            included_ids,
            omitted_ids,
        }
    }
}

fn truncate_to_estimated_tokens(text: &str, max_estimated_tokens: usize) -> String {
    if util::estimate_tokens(text) <= max_estimated_tokens {
        return text.to_string();
    }
    if max_estimated_tokens == 0 {
        return String::new();
    }
    let mut output = String::new();
    for character in text.chars() {
        output.push(character);
        if util::estimate_tokens(&output) > max_estimated_tokens {
            output.pop();
            break;
        }
    }
    output
}

impl Commitment {
    fn kind_label(&self) -> &'static str {
        match self.kind {
            CommitmentKind::Promise => "承诺",
            CommitmentKind::Plan => "计划",
            CommitmentKind::Obligation => "义务",
            CommitmentKind::Event => "进行中事件",
        }
    }

    fn status_label(&self) -> &'static str {
        match self.status {
            CommitmentStatus::Open => "未完成",
            CommitmentStatus::Fulfilled => "已完成",
            CommitmentStatus::Broken => "已违背",
            CommitmentStatus::Cancelled => "已取消",
            CommitmentStatus::Expired => "已过期",
        }
    }
}

#[derive(Clone)]
struct ProjectedKnowledge {
    doc_id: String,
    text: String,
    category: String,
    scope: String,
    holder: Option<String>,
    valid_from: Option<i64>,
    valid_until: Option<i64>,
}

impl ProjectedKnowledge {
    fn from_request(doc_id: &str, request: &RememberRequest) -> Self {
        Self {
            doc_id: doc_id.to_string(),
            text: request.text.trim().to_string(),
            category: request.category.trim().to_string(),
            scope: text::canonical_text(request.scope.trim()),
            holder: request
                .holder
                .as_deref()
                .map(|holder| text::canonical_text(holder.trim())),
            valid_from: request.valid_from,
            valid_until: request.valid_until,
        }
    }

    fn canonical_text(&self) -> String {
        text::canonical_text(&self.text)
    }

    fn same_perspective(&self, other: &Self) -> bool {
        self.category == other.category && self.scope == other.scope && self.holder == other.holder
    }

    fn same_validity(&self, other: &Self) -> bool {
        self.valid_from == other.valid_from && self.valid_until == other.valid_until
    }

    fn overlaps_validity(&self, from: Option<i64>, until: Option<i64>) -> bool {
        !matches!((self.valid_until, from), (Some(end), Some(start)) if end < start)
            && !matches!((until, self.valid_from), (Some(end), Some(start)) if end < start)
    }
}

/// Hub restore 的错误若非“回滚也失败 / 事务保留待恢复”，可确认旧数据已回滚，不应留下永久恢复意图。
fn hub_restore_outcome_unknown(err: &MemoryError) -> bool {
    match err {
        MemoryError::Io(io) => {
            let message = io.to_string();
            message.contains("回滚也失败")
                || message.contains("继续恢复事务")
                || message.contains("事务保留")
        }
        _ => false,
    }
}

fn validate_attitude(attitude: &Attitude) -> Result<()> {
    if !(attitude.trust.is_finite()
        && (-1.0..=1.0).contains(&attitude.trust)
        && attitude.affinity.is_finite()
        && (-1.0..=1.0).contains(&attitude.affinity)
        && attitude.fear.is_finite()
        && (0.0..=1.0).contains(&attitude.fear))
    {
        return Err(MemoryError::InvalidInput(
            "关系态度必须为有限数字：trust / affinity ∈ [-1,1]，fear ∈ [0,1]".into(),
        ));
    }
    Ok(())
}

fn validate_snapshot(snapshot: &GameSnapshot) -> Result<()> {
    for (id, actor) in &snapshot.actors {
        if id.is_empty()
            || actor.actor_id != *id
            || actor.display_name.trim().is_empty()
            || actor.accessible_scopes.is_empty()
            || actor
                .accessible_scopes
                .iter()
                .any(|scope| scope.trim().is_empty())
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的角色 `{id}` 不合法"
            )));
        }
    }
    if let Some(scene) = &snapshot.scene {
        if scene.scene_id.trim().is_empty() || scene.name.trim().is_empty() {
            return Err(MemoryError::Corrupt("game 当前场景为空".into()));
        }
        if scene
            .participant_ids
            .iter()
            .any(|id| !snapshot.actors.contains_key(id))
        {
            return Err(MemoryError::Corrupt(
                "game 当前场景引用了不存在的角色".into(),
            ));
        }
    }
    for (id, commitment) in &snapshot.commitments {
        if commitment.commitment_id != *id
            || commitment.summary.trim().is_empty()
            || commitment.scope.trim().is_empty()
            || !snapshot.actors.contains_key(&commitment.owner)
            || commitment
                .counterparty
                .as_ref()
                .is_some_and(|actor| !snapshot.actors.contains_key(actor))
            || commitment
                .due_at
                .is_some_and(|due| due < commitment.made_at_game_time)
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的承诺 `{id}` 不合法"
            )));
        }
    }
    for (key, relationship) in &snapshot.relationships {
        validate_attitude(&relationship.attitude).map_err(|err| {
            MemoryError::Corrupt(format!("game 状态中的关系 `{key}` 不合法: {err}"))
        })?;
        if relationship.from == relationship.to
            || !snapshot.actors.contains_key(&relationship.from)
            || !snapshot.actors.contains_key(&relationship.to)
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的关系 `{key}` 引用了不存在的角色或自环"
            )));
        }
    }
    Ok(())
}

fn validate_state(state: &GameStateFile) -> Result<()> {
    if state.format != GAME_FORMAT {
        return Err(MemoryError::Corrupt(format!(
            "game 状态 format 不是 {GAME_FORMAT}"
        )));
    }
    if state.version != GAME_VERSION {
        return Err(MemoryError::UnsupportedFormat(format!(
            "game 状态 version={}，当前支持 {GAME_VERSION}",
            state.version
        )));
    }
    validate_snapshot(&state.current)?;
    for (id, slot) in &state.saves {
        if slot.info.save_id != *id
            || slot.info.checkpoint_id.trim().is_empty()
            || slot.info.turn != slot.snapshot.turn
            || slot.info.game_time != slot.snapshot.game_time
            || slot.info.is_safety != id.starts_with("__safety_")
        {
            return Err(MemoryError::Corrupt(format!(
                "game 保存槽 `{id}` 与内嵌快照不一致"
            )));
        }
        validate_snapshot(&slot.snapshot)?;
    }
    if let Some(intent) = &state.pending_load {
        if !state.saves.contains_key(&intent.save_id) {
            return Err(MemoryError::Corrupt(format!(
                "game 恢复意图引用了不存在的保存槽 `{}`",
                intent.save_id
            )));
        }
    }
    if let Some(pending) = &state.pending {
        if pending.turn_id != state.current.turn.saturating_add(1)
            || pending.game_time < state.current.game_time
        {
            return Err(MemoryError::Corrupt(
                "game 未提交回合号 / 游戏时间与当前快照不一致".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_commit_retry_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        game.begin_turn(5).unwrap();
        game.record_episode(
            EpisodeRequest::new(5, "Alice found the moon key").episode_id("ep_partial"),
        )
        .unwrap();
        game.remember(RememberRequest::new("The moon key is silver", "lore"))
            .unwrap();
        game.add_commitment(CommitmentRequest::new(
            "alice",
            CommitmentKind::Plan,
            "Use the moon key at the observatory",
        ))
        .unwrap();

        // 模拟：MemoryHub 写入已成功，但最终游戏状态尚未来得及原子提交。
        let pending = game.state.pending.clone().unwrap();
        for operation in &pending.memory_ops {
            match operation {
                PendingMemoryOp::Remember { request } => {
                    game.hub.remember((**request).clone()).unwrap();
                }
                PendingMemoryOp::RecordEpisode { request } => {
                    game.hub.record_episode(request.clone()).unwrap();
                }
            }
        }
        game.state.pending.as_mut().unwrap().commit_started = true;
        game.write_state(&game.state).unwrap();
        drop(game);

        let mut game = GameMemory::open(dir.path()).unwrap();
        assert!(game.pending_turn_info().unwrap().commit_started);
        assert!(matches!(
            game.discard_turn(),
            Err(MemoryError::InvalidInput(_))
        ));
        let report = game.commit_turn().unwrap();
        assert_eq!(report.turn, 1);
        assert!(report
            .memory
            .iter()
            .any(|item| item.outcome == TurnMemoryOutcome::EpisodeAlreadyPresent));
        assert!(report
            .memory
            .iter()
            .any(|item| item.outcome == TurnMemoryOutcome::Unchanged));
        assert_eq!(report.commitments_applied, 1);
        let bundle = game
            .recall_for(
                "alice",
                &RecallOptions::new("moon key").intent(RecallIntent::Planning),
            )
            .unwrap();
        assert_eq!(bundle.episodes.len(), 1);
        assert_eq!(bundle.knowledge.len(), 1);
        assert_eq!(bundle.commitments.len(), 1);
        assert_eq!(game.info().turn, 1);
    }

    #[test]
    fn interrupted_load_finishes_restoring_both_hub_and_game_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        game.begin_turn(10).unwrap();
        game.remember(
            RememberRequest::new("The bridge is intact", "world").doc_id("bridge_before"),
        )
        .unwrap();
        game.commit_turn().unwrap();
        game.save_game("slot", None).unwrap();
        game.begin_turn(20).unwrap();
        game.remember(
            RememberRequest::new("The bridge is destroyed", "world").doc_id("bridge_after"),
        )
        .unwrap();
        game.commit_turn().unwrap();
        let slot = game.state.saves.get("slot").unwrap().clone();

        // 模拟：恢复意图已写盘且 MemoryHub 已恢复到目标，但最终游戏快照写入前进程退出。
        game.state.pending_load = Some(PendingLoad {
            save_id: "slot".into(),
        });
        game.write_state(&game.state).unwrap();
        game.hub
            .restore_memory_checkpoint(
                &slot.info.checkpoint_id,
                crate::checkpoint::MemoryRestoreOptions::new().save_current(false),
            )
            .unwrap();
        drop(game);

        let game = GameMemory::open(dir.path()).unwrap();
        assert_eq!(game.info().turn, 1);
        assert_eq!(game.info().game_time, 10);
        assert_eq!(game.info().active_save_id.as_deref(), Some("slot"));
        assert!(game.state.pending_load.is_none());
        let bundle = game
            .recall_for("alice", &RecallOptions::new("bridge"))
            .unwrap();
        assert_eq!(bundle.knowledge.len(), 1);
        assert_eq!(bundle.knowledge[0].doc_id, "bridge_before");
    }
}
