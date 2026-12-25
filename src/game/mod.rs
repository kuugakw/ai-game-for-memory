//! 面向游戏循环的高层接入层：角色可见性、场景召回、模型上下文、回合提交与存档绑定。
//!
//! [`GameMemory`] 私有持有 [`MemoryHub`] 并独占其工作区锁。所有游戏层写入先进入显式回合，
//! `commit_turn` 后对底层 Hub 可见；`save_game / load_game` 将 MemoryHub checkpoint 与本文件
//! 保存的角色、关系、承诺、场景一起绑定。直接使用 [`MemoryHub`] 会绕过这些约束，不应与同一
//! 工作区的 `GameMemory` 混用。

mod bundle;
mod cognition;
mod model;
mod overlay;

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
const GAME_VERSION: u32 = 5;

/// 单个游戏工作区 `state.json` 的持久化上限。每次缓冲写入都会检查，
/// 包含已提交快照、存档槽与完整 pending；超限返回 `InvalidInput` 且不改变状态。
pub const MAX_GAME_STATE_BYTES: usize = 32 * 1024 * 1024;
/// 单个未提交回合允许的显式变化条目上限，避免模型驱动的逐条全量重写形成无界 O(N²) 写放大。
pub const MAX_PENDING_GAME_MUTATIONS: usize = 1024;
/// 一次 `trigger_recalls` / `observe_many` 批量的最大请求数；整批只做一次状态写盘。
pub const MAX_GAME_BATCH_REQUESTS: usize = 256;

fn pending_mutation_count(state: &GameStateFile) -> usize {
    state.pending.as_ref().map_or(0, |pending| {
        pending
            .memory_ops
            .len()
            .saturating_add(pending.commitment_upserts.len())
            .saturating_add(pending.relationship_upserts.len())
            .saturating_add(pending.relationship_deletes.len())
            .saturating_add(pending.observation_upserts.len())
            .saturating_add(pending.summary_upserts.len())
            .saturating_add(pending.relationship_events.len())
            .saturating_add(pending.commitment_events.len())
            .saturating_add(pending.usage_upserts.len())
            .saturating_add(pending.event_receipts.len())
            .saturating_add(
                pending
                    .summary_revisions
                    .values()
                    .map(Vec::len)
                    .sum::<usize>(),
            )
            .saturating_add(pending.episode_corrections.len())
            .saturating_add(pending.trigger_receipts.len())
            .saturating_add(pending.actor_suppressions.len())
            .saturating_add(pending.actor_suppression_deletes.len())
            .saturating_add(pending.faction_reputation_upserts.len())
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SaveSlot {
    info: SaveSlotInfo,
    snapshot: GameSnapshot,
    /// 由 `save_game_bundle` 托管的内容寻址负载摘要；旧槽与外部引用槽没有这个标记。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_payload_digest: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingLoad {
    save_id: String,
    #[serde(default)]
    safety_save_id: Option<String>,
    #[serde(default)]
    safety_checkpoint: Option<String>,
    /// 原子存档包读档在提交最终快照时还必须转入持久化的宿主待应用意图。
    #[serde(default)]
    requires_host_apply: bool,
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
    observation_upserts: BTreeMap<String, Observation>,
    #[serde(default)]
    summary_upserts: BTreeMap<String, StorySummary>,
    #[serde(default)]
    relationship_events: Vec<RelationshipEvent>,
    #[serde(default)]
    commitment_events: Vec<CommitmentEvent>,
    #[serde(default)]
    usage_upserts: BTreeMap<String, MemoryUsage>,
    #[serde(default)]
    event_receipts: BTreeMap<String, EventReceipt>,
    #[serde(default)]
    summary_revisions: BTreeMap<String, Vec<StorySummaryRevision>>,
    #[serde(default)]
    episode_corrections: BTreeMap<String, EpisodeCorrection>,
    #[serde(default)]
    trigger_receipts: BTreeMap<String, TriggerReceipt>,
    #[serde(default)]
    actor_suppressions: BTreeMap<String, ActorMemorySuppression>,
    #[serde(default)]
    actor_suppression_deletes: BTreeSet<String>,
    #[serde(default)]
    faction_reputation_upserts: BTreeMap<String, FactionReputation>,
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
    /// 记忆已恢复到目标，但宿主尚未确认已幂等应用对应负载；确认前拒绝其他变更。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_host_apply: Option<HostStateRef>,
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
            pending_host_apply: None,
            active_save_id: None,
        }
    }
}

/// 游戏记忆接入层。
pub struct GameMemory {
    hub: MemoryHub,
    state: GameStateFile,
    state_path: PathBuf,
    recovery_report: Option<GameLoadReport>,
    /// 当前实例允许写出的状态上限。默认是 [`MAX_GAME_STATE_BYTES`]；为兼容
    /// v0.7 已合法写出的超大状态，打开时只会抬到该旧文件的实际大小，之后不得再增长。
    state_write_limit: usize,
    /// 当前实例允许的 pending 条目上限；同样允许旧文件保持原有规模并逐步缩小。
    pending_mutation_limit: usize,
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
        let (state, original_version) = match util::read_json_file::<GameStateFile>(&state_path)? {
            Some(mut state) => {
                validate_state(&state)?;
                let original_version = state.version;
                state.version = GAME_VERSION;
                (state, Some(original_version))
            }
            None => (GameStateFile::new(), None),
        };
        let state_write_limit = Self::encode_state(&state)?.len().max(MAX_GAME_STATE_BYTES);
        let pending_mutation_limit = pending_mutation_count(&state).max(MAX_PENDING_GAME_MUTATIONS);
        let mut game = Self {
            hub,
            state,
            state_path,
            recovery_report: None,
            state_write_limit,
            pending_mutation_limit,
        };
        // 没有已有文件或需要从旧 GAME_VERSION 升级时才写。当前版本文件原样保留，
        // 不能因为新增长预算而让本来合法的旧 workspace 在 open 阶段就永久失败。
        if original_version != Some(GAME_VERSION) {
            game.write_state_unchecked(&game.state)?;
        }
        game.recover_pending_load()?;
        // 内容寻址负载先落盘、存档槽后提交；若在两者之间退出，留下的只是不可达
        // 的完整文件。每次打开持有独占锁后回收这些孤儿，不改仍被任何槽引用的负载。
        // 清理只是卫生工作；瞬时占用 / 权限问题不能让所有记忆与存档都打不开。
        let _ = game.prune_orphan_host_payloads();
        Ok(game)
    }

    /// 取走最近一次**自动完成的中断读档**恢复报告；不持久化，取出后清空。
    ///
    /// `open / with_config` 按 `pending_load` 恢复，或其它方法在操作前自动完成遗留恢复时，
    /// 会存入 `GameLoadReport`（含 `host_state` 与原读档的安全槽 ID，若旧格式未记录后者则为
    /// None）。正常 `load_game` 成功时直接返回报告并清空这里的旧恢复报告，不重复入队。
    pub fn take_recovery_report(&mut self) -> Option<GameLoadReport> {
        self.recovery_report.take()
    }

    /// 底层 workspace 根目录。
    pub fn workspace(&self) -> &Path {
        self.hub.workspace()
    }

    fn encode_state(state: &GameStateFile) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec_pretty(state)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    fn ensure_host_payload_applied(&self) -> Result<()> {
        if self.state.pending_host_apply.is_some() {
            return Err(MemoryError::InvalidInput(
                "上一个原子存档包的宿主负载尚未确认应用；请先完成宿主恢复并调用 acknowledge_host_applied"
                    .into(),
            ));
        }
        Ok(())
    }

    /// 写状态并执行本实例预算。默认预算即公开常量；旧版已超限文件仅获准保持 / 缩小，
    /// 不允许继续增长，因此不会在 open 后失去 discard / commit 的自救路径。
    fn write_state(&mut self, state: &GameStateFile) -> Result<()> {
        // MemoryHub 一旦因回滚失败被隔离，就不能再提交只改游戏状态文件的操作；
        // 否则调用方会误以为管理 / 读档已修复，而上层 Hub 实际仍保留不可用状态。
        self.hub.ensure_usable()?;
        if self.state.pending_host_apply.is_some() && state.pending_host_apply.is_some() {
            return Err(MemoryError::InvalidInput(
                "原子存档包的宿主负载尚未确认应用；请先完成宿主恢复并调用 acknowledge_host_applied"
                    .into(),
            ));
        }
        let mutations = pending_mutation_count(state);
        if mutations > self.pending_mutation_limit {
            return Err(MemoryError::InvalidInput(format!(
                "未提交回合的变化条目数 {mutations} 超过上限 {}；请先 commit_turn / discard_turn 后拆分回合",
                self.pending_mutation_limit
            )));
        }
        let bytes = Self::encode_state(state)?;
        if bytes.len() > self.state_write_limit {
            return Err(MemoryError::InvalidInput(format!(
                "游戏状态大小 {} 字节超过上限 {} 字节；请缩减单条正文 / 集合或拆分存档",
                bytes.len(),
                self.state_write_limit
            )));
        }
        util::write_atomic(&self.state_path, &bytes)?;
        // 每次成功写回后按实际状态收紧；旧超限文件只能逐步缩小，不能先减后增，
        // 也不能在 commit / discard 后继续使用旧的大额度。
        self.state_write_limit = bytes.len().max(MAX_GAME_STATE_BYTES);
        self.pending_mutation_limit = mutations.max(MAX_PENDING_GAME_MUTATIONS);
        Ok(())
    }

    /// 仅用于首次创建、旧 GAME_VERSION 升级与中断恢复收尾：这些写不增长新的用户输入，
    /// 必须能在新预算之外完成，否则旧 workspace 会卡在无法 open 的状态。
    fn write_state_unchecked(&self, state: &GameStateFile) -> Result<()> {
        self.hub.ensure_usable()?;
        util::write_atomic(&self.state_path, &Self::encode_state(state)?)
    }

    fn next_auto_id(
        &self,
        prefix: &str,
        domain: &str,
        mut taken: impl FnMut(&str) -> bool,
    ) -> String {
        let (turn, game_time) = self.state.pending.as_ref().map_or(
            (
                self.state.current.turn.saturating_add(1),
                self.state.current.game_time,
            ),
            |pending| (pending.turn_id, pending.game_time),
        );
        let mut nonce = 0u64;
        loop {
            let seed = format!("agfm-game-id-v1|{domain}|{turn}|{game_time}|{nonce}");
            let candidate = format!("{prefix}_{}", &util::sha256_hex(seed)[..16]);
            if !taken(&candidate) {
                return candidate;
            }
            nonce = nonce.saturating_add(1);
        }
    }

    fn pending_turn(&self) -> Result<&PendingTurn> {
        self.state
            .pending
            .as_ref()
            .ok_or_else(|| MemoryError::InvalidInput("当前没有打开的回合；请先 begin_turn".into()))
    }

    /// 获取仍可变更的 pending 回合。`commit_started` 是提交恢复标记：此时 Hub
    /// 可能已被部分改写，pending 必须冻结，只允许重试 `commit_turn`，不能追加
    /// 操作、调整关系或通过其他缓冲写入口绕过重试时的顺序预检。
    fn pending_turn_for_mutation(&self) -> Result<&PendingTurn> {
        self.ensure_host_payload_applied()?;
        let pending = self.pending_turn()?;
        self.ensure_pending_not_frozen()?;
        Ok(pending)
    }

    fn ensure_pending_not_frozen(&self) -> Result<()> {
        if self
            .state
            .pending
            .as_ref()
            .is_some_and(|pending| pending.commit_started)
        {
            return Err(MemoryError::InvalidInput(
                "commit_turn 已开始且可能部分写入 MemoryHub；当前回合已冻结，请重试 commit_turn 至成功，不能继续缓冲或修改内容"
                    .into(),
            ));
        }
        Ok(())
    }

    fn ensure_no_pending_load(&self) -> Result<()> {
        if self.state.pending_load.is_some() {
            return Err(MemoryError::Corrupt(
                "存在未完成的读档恢复；请重新打开 GameMemory 或重试 load_game".into(),
            ));
        }
        Ok(())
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
        self.ensure_host_payload_applied()?;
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
        self.ensure_host_payload_applied()?;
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
        self.ensure_host_payload_applied()?;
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
            observation_upserts: BTreeMap::new(),
            summary_upserts: BTreeMap::new(),
            relationship_events: Vec::new(),
            commitment_events: Vec::new(),
            usage_upserts: BTreeMap::new(),
            event_receipts: BTreeMap::new(),
            summary_revisions: BTreeMap::new(),
            episode_corrections: BTreeMap::new(),
            trigger_receipts: BTreeMap::new(),
            actor_suppressions: BTreeMap::new(),
            actor_suppression_deletes: BTreeSet::new(),
            faction_reputation_upserts: BTreeMap::new(),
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
            observation_changes: pending.observation_upserts.len(),
            summary_changes: pending.summary_upserts.len(),
            usage_changes: pending.usage_upserts.len(),
            event_changes: pending.event_receipts.len(),
            commit_started: pending.commit_started,
        })
    }

    /// 丢弃当前未提交回合；底层 Hub 从未被改写。
    pub fn discard_turn(&mut self) -> Result<bool> {
        self.ensure_host_payload_applied()?;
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
        let pending = self.pending_turn_for_mutation()?;
        let scope = request.scope.trim().to_string();
        if !self.scope_known(&scope) {
            return Err(MemoryError::InvalidInput(format!(
                "scope `{scope}` 不属于任何已注册角色的可访问作用域"
            )));
        }
        request.scope = scope;
        request.normalize_belief_metadata()?;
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
            None => self.next_auto_id("g", "knowledge", |candidate| {
                self.hub.get_knowledge(candidate).is_some()
                    || self.pending_has_knowledge_id(candidate)
            }),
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

    /// 写入该角色自己持有的一条信念（card = 一个可独立真假的命题），强制 holder=该角色、
    /// scope=其私有 scope。Character 模式只召回这类知识，不会把世界事实自动当作角色知识。
    pub fn remember_belief(
        &mut self,
        actor_id: &str,
        mut request: RememberRequest,
    ) -> Result<String> {
        let actor_id = actor_id.trim();
        if !self.state.current.actors.contains_key(actor_id) {
            return Err(MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")));
        }
        request.holder = Some(actor_id.to_string());
        request.scope = Self::private_scope(actor_id);
        request.verified = false;
        self.remember(request)
    }

    /// 缓冲一条 Episode；未设置 ID 时由游戏层生成稳定 ID。
    pub fn record_episode(&mut self, request: EpisodeRequest) -> Result<String> {
        let request = self.prepare_episode_request(request)?;
        let episode_id = request
            .episode_id
            .clone()
            .ok_or_else(|| MemoryError::Corrupt("准备 Episode 后缺少 ID".into()))?;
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

    /// 校验 Episode 并补齐显式 ID，但不修改 pending 状态。
    pub(super) fn prepare_episode_request(
        &self,
        mut request: EpisodeRequest,
    ) -> Result<EpisodeRequest> {
        let turn_game_time = self.pending_turn_for_mutation()?.game_time;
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
        request.normalize_causality()?;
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
            None => self.next_auto_id("ep", "episode", |candidate| {
                self.hub.get_episode(candidate).is_some() || self.pending_has_episode_id(candidate)
            }),
        };
        if request.caused_by.iter().any(|cause| cause == &episode_id) {
            return Err(MemoryError::InvalidInput(
                "事件不能把自己列为因果前置".into(),
            ));
        }
        for cause in &request.caused_by {
            self.require_pending_episode(cause)?;
        }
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
        Ok(request)
    }

    /// 提交当前回合：先幂等应用 Hub 写入，再原子写回游戏层状态。
    ///
    /// 中途 I/O / 校验失败时 pending 保留；已成功写入的 Remember 重试为 `Unchanged` /
    /// `Updated` 等幂等结果，Episode 重试报告 `EpisodeAlreadyPresent`。同一回合内不允许对同一
    /// 知识 / Episode ID 缓冲多条写入，避免重放破坏幂等。
    pub fn commit_turn(&mut self) -> Result<TurnCommitReport> {
        self.ensure_host_payload_applied()?;
        let pending = self.state.pending.clone().ok_or_else(|| {
            MemoryError::InvalidInput("当前没有打开的回合；请先 begin_turn".into())
        })?;
        // pending 写入 API 可以逐步拼出一个最终不一致的快照；在写 Hub / 置
        // commit_started 之前先按 open 的同一套规则校验“提交后投影”，防止成功提交
        // 后留下库自己无法重开的状态。
        validate_state(&self.state)?;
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
        let observations_applied = pending.observation_upserts.len();
        let summaries_applied = pending.summary_upserts.len();
        let relationship_events_applied = pending.relationship_events.len();
        let commitment_events_applied = pending.commitment_events.len();
        let usage_updates_applied = pending.usage_upserts.len();
        let event_receipts_applied = pending.event_receipts.len();
        let summary_revisions_applied: usize =
            pending.summary_revisions.values().map(Vec::len).sum();
        let episode_corrections_applied = pending.episode_corrections.len();
        let trigger_receipts_applied = pending.trigger_receipts.len();
        let actor_suppressions_applied = pending.actor_suppressions.len();
        let faction_reputations_applied = pending.faction_reputation_upserts.len();
        next.current.commitments.extend(pending.commitment_upserts);
        for key in &pending.relationship_deletes {
            next.current.relationships.remove(key);
        }
        next.current
            .relationships
            .extend(pending.relationship_upserts);
        next.current
            .observations
            .extend(pending.observation_upserts);
        next.current.summaries.extend(pending.summary_upserts);
        next.current
            .relationship_events
            .extend(pending.relationship_events);
        next.current
            .commitment_events
            .extend(pending.commitment_events);
        next.current.memory_usage.extend(pending.usage_upserts);
        next.current.event_receipts.extend(pending.event_receipts);
        for (summary_id, revisions) in pending.summary_revisions {
            next.current
                .summary_revisions
                .entry(summary_id)
                .or_default()
                .extend(revisions);
        }
        next.current
            .episode_corrections
            .extend(pending.episode_corrections);
        next.current
            .trigger_receipts
            .extend(pending.trigger_receipts);
        for key in &pending.actor_suppression_deletes {
            next.current.actor_suppressions.remove(key);
        }
        next.current
            .actor_suppressions
            .extend(pending.actor_suppressions);
        next.current
            .faction_reputations
            .extend(pending.faction_reputation_upserts);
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
            observations_applied,
            summaries_applied,
            relationship_events_applied,
            commitment_events_applied,
            usage_updates_applied,
            event_receipts_applied,
            summary_revisions_applied,
            episode_corrections_applied,
            trigger_receipts_applied,
            actor_suppressions_applied,
            faction_reputations_applied,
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
                        perspective: if doc.perspective.is_empty() {
                            doc.holder
                                .iter()
                                .map(|holder| text::canonical_text(holder))
                                .collect()
                        } else {
                            doc.perspective
                                .iter()
                                .map(|holder| text::canonical_text(holder))
                                .collect()
                        },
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
        let pending = self.pending_turn_for_mutation()?;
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
        let mut known_to = BTreeSet::new();
        for raw in request.known_to {
            let actor_id = raw.trim();
            if actor_id.is_empty() {
                return Err(MemoryError::InvalidInput(
                    "承诺 known_to 不能包含空字符串".into(),
                ));
            }
            if !self.state.current.actors.contains_key(actor_id) {
                return Err(MemoryError::NotFound(format!(
                    "承诺知情人 `{actor_id}` 不存在"
                )));
            }
            if actor_id != owner && counterparty.as_deref() != Some(actor_id) {
                known_to.insert(actor_id.to_string());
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
            _ => self.next_auto_id("cm", "commitment", |candidate| {
                self.state.current.commitments.contains_key(candidate)
                    || pending.commitment_upserts.contains_key(candidate)
            }),
        };
        let steps = self.normalize_commitment_steps(pending, request.steps, made_at)?;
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
            steps,
            known_to: known_to.into_iter().collect(),
            last_resolution_reason: None,
        };
        let event = self.make_commitment_event(
            &commitment_id,
            CommitmentEventKind::Created,
            None,
            CommitmentStatus::Open,
            None,
            Some(commitment.summary.clone()),
            pending.turn_id,
            pending.game_time,
        );
        let mut next = self.state.clone();
        let pending = next
            .pending
            .as_mut()
            .ok_or_else(|| MemoryError::InvalidInput("当前没有打开的回合".into()))?;
        pending
            .commitment_upserts
            .insert(commitment_id, commitment.clone());
        pending.commitment_events.push(event);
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
        let pending = self.pending_turn_for_mutation()?.clone();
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
        let reason = match update.reason.as_deref().map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "承诺重谈 reason 不能为空字符串".into(),
                ));
            }
            value => value.map(str::to_string),
        };
        let mut changes = Vec::new();
        if let Some(summary) = update.summary.as_deref() {
            let summary = summary.trim();
            if summary.is_empty() {
                return Err(MemoryError::InvalidInput("承诺摘要不能为空".into()));
            }
            commitment.summary = summary.to_string();
            changes.push("summary");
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
            changes.push("counterparty");
        }
        if let Some(due_at) = update.due_at {
            if due_at.is_some_and(|due| due < commitment.made_at_game_time) {
                return Err(MemoryError::InvalidInput(
                    "承诺 due_at 不能早于 made_at；要取消请用 commitment status".into(),
                ));
            }
            commitment.due_at = due_at;
            changes.push("due_at");
        }
        commitment.updated_turn = pending.turn_id;
        let event = self.make_commitment_event(
            id,
            CommitmentEventKind::Updated,
            Some(commitment.status),
            commitment.status,
            reason,
            Some(changes.join(",")),
            pending.turn_id,
            pending.game_time,
        );
        let mut next = self.state.clone();
        let next_pending = next.pending.as_mut().expect("已确认打开回合");
        next_pending
            .commitment_upserts
            .insert(id.to_string(), commitment.clone());
        next_pending.commitment_events.push(event);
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
        self.set_commitment_status_with_reason(commitment_id, status, None)
    }

    /// 缓冲修改承诺状态并记录可选原因，追加到只追加的承诺历史。
    pub fn set_commitment_status_with_reason(
        &mut self,
        commitment_id: &str,
        status: CommitmentStatus,
        reason: Option<&str>,
    ) -> Result<Commitment> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let id = commitment_id.trim();
        let mut commitment = pending
            .commitment_upserts
            .get(id)
            .or_else(|| self.state.current.commitments.get(id))
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("承诺 `{id}` 不存在")))?;
        if commitment.status == status {
            return Ok(commitment);
        }
        let reason = match reason.map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "承诺状态变更原因不能是空字符串；不提供请传 None".into(),
                ));
            }
            value => value.map(str::to_string),
        };
        let from_status = commitment.status;
        commitment.status = status;
        commitment.updated_turn = pending.turn_id;
        let event = self.make_commitment_event(
            id,
            CommitmentEventKind::StatusChanged,
            Some(from_status),
            status,
            reason,
            None,
            pending.turn_id,
            pending.game_time,
        );
        let mut next = self.state.clone();
        let next_pending = next.pending.as_mut().expect("已确认打开回合");
        next_pending
            .commitment_upserts
            .insert(id.to_string(), commitment.clone());
        next_pending.commitment_events.push(event);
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

    /// 已提交承诺历史（可按 commitment_id 过滤），按追加顺序。
    pub fn commitment_history(&self, commitment_id: Option<&str>) -> Vec<CommitmentEvent> {
        self.state
            .current
            .commitment_events
            .iter()
            .filter(|event| commitment_id.is_none_or(|wanted| event.commitment_id == wanted.trim()))
            .cloned()
            .collect()
    }

    fn normalize_relationship_context(
        &self,
        context: RelationshipContext,
    ) -> Result<(Option<String>, Option<String>)> {
        let reason = match context.reason.as_deref().map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "关系变化 reason 不能为空字符串".into(),
                ));
            }
            value => value.map(str::to_string),
        };
        let episode_id = match context.episode_id.as_deref().map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "关系变化 episode_id 不能为空字符串".into(),
                ));
            }
            Some(id) => {
                self.require_pending_episode(id)?;
                if self.effective_episode_corrections().contains_key(id) {
                    return Err(MemoryError::InvalidInput(format!(
                        "关系变化不能引用已撤回 / 更正的 Episode `{id}`"
                    )));
                }
                Some(id.to_string())
            }
            None => None,
        };
        Ok((reason, episode_id))
    }

    fn next_relationship_event_id(&self, pending: &PendingTurn) -> String {
        self.next_auto_id("rh", "relationship_event", |candidate| {
            self.state
                .current
                .relationship_events
                .iter()
                .any(|event| event.event_id == candidate)
                || pending
                    .relationship_events
                    .iter()
                    .any(|event| event.event_id == candidate)
        })
    }

    fn next_commitment_event_id(&self, pending_events: &[CommitmentEvent]) -> String {
        self.next_auto_id("ch", "commitment_event", |candidate| {
            self.state
                .current
                .commitment_events
                .iter()
                .any(|event| event.event_id == candidate)
                || pending_events
                    .iter()
                    .any(|event| event.event_id == candidate)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn make_commitment_event(
        &self,
        commitment_id: &str,
        kind: CommitmentEventKind,
        from_status: Option<CommitmentStatus>,
        to_status: CommitmentStatus,
        reason: Option<String>,
        detail: Option<String>,
        turn: u64,
        game_time: i64,
    ) -> CommitmentEvent {
        let pending_events = self
            .state
            .pending
            .as_ref()
            .map_or(&[][..], |pending| pending.commitment_events.as_slice());
        CommitmentEvent {
            event_id: self.next_commitment_event_id(pending_events),
            commitment_id: commitment_id.to_string(),
            kind,
            from_status,
            to_status,
            reason,
            detail,
            evidence_episode_ids: Vec::new(),
            turn,
            game_time,
        }
    }

    fn effective_relationship(&self, pending: &PendingTurn, key: &str) -> Option<Relationship> {
        // 与 overlay / commit 投影一致：显式 upsert 胜同 key 的 delete。
        if let Some(relationship) = pending.relationship_upserts.get(key) {
            return Some(relationship.clone());
        }
        if pending.relationship_deletes.contains(key) {
            return None;
        }
        self.state.current.relationships.get(key).cloned()
    }

    fn effective_faction_reputations_for_actor(
        &self,
        actor_id: &str,
    ) -> BTreeMap<String, FactionReputation> {
        overlay::overlay_if(
            &self.state.current.faction_reputations,
            self.state
                .pending
                .as_ref()
                .map(|pending| &pending.faction_reputation_upserts),
            |item| item.actor_id == actor_id,
        )
    }

    /// 完整设置 `from → to` 的态度（只对 `from` 的对话召回可见）。
    pub fn set_relationship(&mut self, request: RelationshipRequest) -> Result<Relationship> {
        self.set_relationship_with_context(request, RelationshipContext::default())
    }

    /// 完整设置关系，并记录原因 / Episode 证据到只追加历史。
    pub fn set_relationship_with_context(
        &mut self,
        request: RelationshipRequest,
        context: RelationshipContext,
    ) -> Result<Relationship> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let from = request.from.trim().to_string();
        let to = request.to.trim().to_string();
        self.validate_relationship_endpoints(&from, &to)?;
        validate_attitude(&request.attitude)?;
        let (reason, episode_id) = self.normalize_relationship_context(context)?;
        let key = format!("{from}\n{to}");
        let existing = self.effective_relationship(&pending, &key);
        // 仅公开立场的占位 attitude 是默认中性值，并非曾经明确设置的私下态度；
        // 首次写私下通道时 before 必须为 None，不能伪造一段中性历史。
        let before = existing
            .as_ref()
            .filter(|item| item.private_explicit)
            .map(|item| item.attitude);
        let event_id = self.next_relationship_event_id(&pending);
        let relationship = Relationship {
            from: from.clone(),
            to: to.clone(),
            attitude: request.attitude,
            updated_turn: pending.turn_id,
            last_reason: reason.clone(),
            private_explicit: true,
            public_attitude: existing.as_ref().and_then(|item| item.public_attitude),
            public_updated_turn: existing.as_ref().and_then(|item| item.public_updated_turn),
            public_last_reason: existing
                .as_ref()
                .and_then(|item| item.public_last_reason.clone()),
        };
        let event = RelationshipEvent {
            event_id,
            from,
            to,
            kind: RelationshipEventKind::Set,
            channel: RelationshipChannel::Private,
            before,
            after: Some(request.attitude),
            reason,
            episode_id,
            turn: pending.turn_id,
            game_time: pending.game_time,
        };
        let mut next = self.state.clone();
        let pending = next.pending.as_mut().expect("已确认打开回合");
        pending.relationship_deletes.remove(&key);
        pending
            .relationship_upserts
            .insert(key, relationship.clone());
        pending.relationship_events.push(event);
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
        self.adjust_relationship_with_context(from, to, delta, RelationshipContext::default())
    }

    /// 增量调整关系，并记录原因 / Episode 证据到只追加历史。
    pub fn adjust_relationship_with_context(
        &mut self,
        from: &str,
        to: &str,
        delta: AttitudeDelta,
        context: RelationshipContext,
    ) -> Result<Relationship> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let from = from.trim().to_string();
        let to = to.trim().to_string();
        self.validate_relationship_endpoints(&from, &to)?;
        if !(delta.trust.is_finite() && delta.affinity.is_finite() && delta.fear.is_finite()) {
            return Err(MemoryError::InvalidInput(
                "关系态度增量必须为有限数字".into(),
            ));
        }
        let (reason, episode_id) = self.normalize_relationship_context(context)?;
        let key = format!("{from}\n{to}");
        let existing = self.effective_relationship(&pending, &key);
        let before = existing
            .as_ref()
            .filter(|item| item.private_explicit)
            .map(|item| item.attitude);
        // 增量仍从中性起算；但历史 before 只在私下态度曾经明确存在时记录。
        let current = existing
            .as_ref()
            .map(|item| item.attitude)
            .unwrap_or_default();
        let attitude = Attitude {
            trust: (current.trust + delta.trust).clamp(-1.0, 1.0),
            affinity: (current.affinity + delta.affinity).clamp(-1.0, 1.0),
            fear: (current.fear + delta.fear).clamp(0.0, 1.0),
        };
        validate_attitude(&attitude)?;
        let event_id = self.next_relationship_event_id(&pending);
        let relationship = Relationship {
            from: from.clone(),
            to: to.clone(),
            attitude,
            updated_turn: pending.turn_id,
            last_reason: reason.clone(),
            private_explicit: true,
            public_attitude: existing.as_ref().and_then(|item| item.public_attitude),
            public_updated_turn: existing.as_ref().and_then(|item| item.public_updated_turn),
            public_last_reason: existing
                .as_ref()
                .and_then(|item| item.public_last_reason.clone()),
        };
        let event = RelationshipEvent {
            event_id,
            from,
            to,
            kind: RelationshipEventKind::Adjusted,
            channel: RelationshipChannel::Private,
            before,
            after: Some(attitude),
            reason,
            episode_id,
            turn: pending.turn_id,
            game_time: pending.game_time,
        };
        let mut next = self.state.clone();
        let pending = next.pending.as_mut().expect("已确认打开回合");
        pending.relationship_deletes.remove(&key);
        pending
            .relationship_upserts
            .insert(key, relationship.clone());
        pending.relationship_events.push(event);
        self.write_state(&next)?;
        self.state = next;
        Ok(relationship)
    }

    /// 缓冲移除一段有向关系态度；不存在时返回 `false`，不会留下中性占位。
    pub fn remove_relationship(&mut self, from: &str, to: &str) -> Result<bool> {
        self.remove_relationship_with_context(from, to, RelationshipContext::default())
    }

    /// 移除关系并记录原因 / Episode 证据；不存在时返回 `false` 且不写历史。
    pub fn remove_relationship_with_context(
        &mut self,
        from: &str,
        to: &str,
        context: RelationshipContext,
    ) -> Result<bool> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let from = from.trim().to_string();
        let to = to.trim().to_string();
        self.validate_relationship_endpoints(&from, &to)?;
        let (reason, episode_id) = self.normalize_relationship_context(context)?;
        let key = format!("{from}\n{to}");
        let Some(existing) = self.effective_relationship(&pending, &key) else {
            return Ok(false);
        };
        let existed_committed = self.state.current.relationships.contains_key(&key);
        let mut id_pending = pending.clone();
        let mut events = Vec::new();
        if existing.private_explicit {
            let event = RelationshipEvent {
                event_id: self.next_relationship_event_id(&id_pending),
                from: from.clone(),
                to: to.clone(),
                kind: RelationshipEventKind::Removed,
                channel: RelationshipChannel::Private,
                before: Some(existing.attitude),
                after: None,
                reason: reason.clone(),
                episode_id: episode_id.clone(),
                turn: pending.turn_id,
                game_time: pending.game_time,
            };
            id_pending.relationship_events.push(event.clone());
            events.push(event);
        }
        if let Some(public) = existing.public_attitude {
            let event = RelationshipEvent {
                event_id: self.next_relationship_event_id(&id_pending),
                from: from.clone(),
                to: to.clone(),
                kind: RelationshipEventKind::Removed,
                channel: RelationshipChannel::Public,
                before: Some(public),
                after: None,
                reason,
                episode_id,
                turn: pending.turn_id,
                game_time: pending.game_time,
            };
            id_pending.relationship_events.push(event.clone());
            events.push(event);
        }
        if events.is_empty() {
            return Ok(false);
        }
        let mut next = self.state.clone();
        let pending = next.pending.as_mut().expect("已确认打开回合");
        pending.relationship_upserts.remove(&key);
        if existed_committed {
            pending.relationship_deletes.insert(key);
        }
        pending.relationship_events.extend(events);
        self.write_state(&next)?;
        self.state = next;
        Ok(true)
    }

    /// 完整设置公开立场 / 表现，不改私下 `attitude`，并写入 channel=Public 的历史。
    pub fn set_public_relationship_with_context(
        &mut self,
        request: RelationshipRequest,
        context: RelationshipContext,
    ) -> Result<Relationship> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let from = request.from.trim().to_string();
        let to = request.to.trim().to_string();
        self.validate_relationship_endpoints(&from, &to)?;
        validate_attitude(&request.attitude)?;
        let (reason, episode_id) = self.normalize_relationship_context(context)?;
        let key = format!("{from}\n{to}");
        let existing = self.effective_relationship(&pending, &key);
        let before = existing.as_ref().and_then(|item| item.public_attitude);
        let mut relationship = existing.unwrap_or_else(|| Relationship {
            from: from.clone(),
            to: to.clone(),
            attitude: Attitude::default(),
            updated_turn: pending.turn_id,
            last_reason: None,
            private_explicit: false,
            public_attitude: None,
            public_updated_turn: None,
            public_last_reason: None,
        });
        relationship.public_attitude = Some(request.attitude);
        relationship.public_updated_turn = Some(pending.turn_id);
        relationship.public_last_reason = reason.clone();
        let event = RelationshipEvent {
            event_id: self.next_relationship_event_id(&pending),
            from,
            to,
            kind: RelationshipEventKind::Set,
            channel: RelationshipChannel::Public,
            before,
            after: Some(request.attitude),
            reason,
            episode_id,
            turn: pending.turn_id,
            game_time: pending.game_time,
        };
        let mut next = self.state.clone();
        let next_pending = next.pending.as_mut().expect("已确认打开回合");
        next_pending.relationship_deletes.remove(&key);
        next_pending
            .relationship_upserts
            .insert(key, relationship.clone());
        next_pending.relationship_events.push(event);
        self.write_state(&next)?;
        self.state = next;
        Ok(relationship)
    }

    /// 增量调整公开立场，不改私下 `attitude`。
    pub fn adjust_public_relationship_with_context(
        &mut self,
        from: &str,
        to: &str,
        delta: AttitudeDelta,
        context: RelationshipContext,
    ) -> Result<Relationship> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let from = from.trim().to_string();
        let to = to.trim().to_string();
        self.validate_relationship_endpoints(&from, &to)?;
        if !(delta.trust.is_finite() && delta.affinity.is_finite() && delta.fear.is_finite()) {
            return Err(MemoryError::InvalidInput(
                "关系态度增量必须为有限数字".into(),
            ));
        }
        let (reason, episode_id) = self.normalize_relationship_context(context)?;
        let key = format!("{from}\n{to}");
        let existing = self.effective_relationship(&pending, &key);
        let before = existing.as_ref().and_then(|item| item.public_attitude);
        let current = before.unwrap_or_default();
        let attitude = Attitude {
            trust: (current.trust + delta.trust).clamp(-1.0, 1.0),
            affinity: (current.affinity + delta.affinity).clamp(-1.0, 1.0),
            fear: (current.fear + delta.fear).clamp(0.0, 1.0),
        };
        validate_attitude(&attitude)?;
        let mut relationship = existing.unwrap_or_else(|| Relationship {
            from: from.clone(),
            to: to.clone(),
            attitude: Attitude::default(),
            updated_turn: pending.turn_id,
            last_reason: None,
            private_explicit: false,
            public_attitude: None,
            public_updated_turn: None,
            public_last_reason: None,
        });
        relationship.public_attitude = Some(attitude);
        relationship.public_updated_turn = Some(pending.turn_id);
        relationship.public_last_reason = reason.clone();
        let event = RelationshipEvent {
            event_id: self.next_relationship_event_id(&pending),
            from,
            to,
            kind: RelationshipEventKind::Adjusted,
            channel: RelationshipChannel::Public,
            before,
            after: Some(attitude),
            reason,
            episode_id,
            turn: pending.turn_id,
            game_time: pending.game_time,
        };
        let mut next = self.state.clone();
        let next_pending = next.pending.as_mut().expect("已确认打开回合");
        next_pending.relationship_deletes.remove(&key);
        next_pending
            .relationship_upserts
            .insert(key, relationship.clone());
        next_pending.relationship_events.push(event);
        self.write_state(&next)?;
        self.state = next;
        Ok(relationship)
    }

    /// 清除公开立场，保留私下态度；本来没有公开立场时返回 false 且不写历史。
    pub fn remove_public_relationship_with_context(
        &mut self,
        from: &str,
        to: &str,
        context: RelationshipContext,
    ) -> Result<bool> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let from = from.trim().to_string();
        let to = to.trim().to_string();
        self.validate_relationship_endpoints(&from, &to)?;
        let (reason, episode_id) = self.normalize_relationship_context(context)?;
        let key = format!("{from}\n{to}");
        let Some(mut relationship) = self.effective_relationship(&pending, &key) else {
            return Ok(false);
        };
        let Some(before) = relationship.public_attitude else {
            return Ok(false);
        };
        relationship.public_attitude = None;
        relationship.public_updated_turn = Some(pending.turn_id);
        relationship.public_last_reason = reason.clone();
        let event = RelationshipEvent {
            event_id: self.next_relationship_event_id(&pending),
            from: from.clone(),
            to: to.clone(),
            kind: RelationshipEventKind::Removed,
            channel: RelationshipChannel::Public,
            before: Some(before),
            after: None,
            reason,
            episode_id,
            turn: pending.turn_id,
            game_time: pending.game_time,
        };
        let existed_committed = self.state.current.relationships.contains_key(&key);
        let mut next = self.state.clone();
        let next_pending = next.pending.as_mut().expect("已确认打开回合");
        next_pending.relationship_deletes.remove(&key);
        next_pending.relationship_upserts.remove(&key);
        if relationship.private_explicit {
            next_pending.relationship_upserts.insert(key, relationship);
        } else if existed_committed {
            next_pending.relationship_deletes.insert(key);
        }
        next_pending.relationship_events.push(event);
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
    // 阵营、声望与地点图（宿主 / GM 显式管理）
    // ------------------------------------------------------------------

    /// 注册一个阵营；成员必须已注册。管理员操作，有 pending 时拒绝。
    pub fn register_faction<I, S>(
        &mut self,
        faction_id: &str,
        name: &str,
        members: I,
    ) -> Result<Faction>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.ensure_admin_operation_allowed()?;
        let faction_id = faction_id.trim();
        let name = name.trim();
        if faction_id.is_empty() || name.is_empty() {
            return Err(MemoryError::InvalidInput(
                "阵营 faction_id / name 必须为非空字符串".into(),
            ));
        }
        if self.state.current.factions.contains_key(faction_id) {
            return Err(MemoryError::InvalidInput(format!(
                "阵营 `{faction_id}` 已存在"
            )));
        }
        let mut unique = BTreeSet::new();
        for raw in members {
            let actor_id = raw.into();
            let actor_id = actor_id.trim();
            if actor_id.is_empty() || !self.state.current.actors.contains_key(actor_id) {
                return Err(MemoryError::NotFound(format!(
                    "阵营成员 `{actor_id}` 不存在"
                )));
            }
            unique.insert(actor_id.to_string());
        }
        let faction = Faction {
            faction_id: faction_id.to_string(),
            name: name.to_string(),
            members: unique.into_iter().collect(),
            created_turn: self.state.current.turn,
        };
        let mut next = self.state.clone();
        next.current
            .factions
            .insert(faction_id.to_string(), faction.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(faction)
    }

    /// 增量调整角色对某阵营的声望评价，范围钳制到 `[-1, 1]`；需在回合内缓冲。
    pub fn adjust_faction_reputation(
        &mut self,
        actor_id: &str,
        faction_id: &str,
        delta: f32,
        reason: &str,
    ) -> Result<FactionReputation> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let actor_id = actor_id.trim();
        let faction_id = faction_id.trim();
        let reason = reason.trim();
        if !self.state.current.actors.contains_key(actor_id) {
            return Err(MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")));
        }
        if !self.state.current.factions.contains_key(faction_id) {
            return Err(MemoryError::NotFound(format!("阵营 `{faction_id}` 不存在")));
        }
        if !delta.is_finite() || reason.is_empty() {
            return Err(MemoryError::InvalidInput(
                "阵营声望 delta 必须有限且 reason 必须为非空字符串".into(),
            ));
        }
        let key = format!("{actor_id}\n{faction_id}");
        let current = pending
            .faction_reputation_upserts
            .get(&key)
            .or_else(|| self.state.current.faction_reputations.get(&key))
            .map_or(0.0, |item| item.value);
        let record = FactionReputation {
            actor_id: actor_id.to_string(),
            faction_id: faction_id.to_string(),
            value: (current + delta).clamp(-1.0, 1.0),
            reason: Some(reason.to_string()),
            updated_turn: pending.turn_id,
            updated_game_time: pending.game_time,
        };
        let mut next = self.state.clone();
        next.pending
            .as_mut()
            .expect("已确认打开回合")
            .faction_reputation_upserts
            .insert(key, record.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(record)
    }

    /// 已提交阵营；可按成员角色过滤。
    pub fn factions(&self, member: Option<&str>) -> Vec<Faction> {
        self.state
            .current
            .factions
            .values()
            .filter(|faction| {
                member
                    .is_none_or(|wanted| faction.members.iter().any(|actor| actor == wanted.trim()))
            })
            .cloned()
            .collect()
    }

    /// 已提交阵营声望；可按角色 / 阵营过滤。
    pub fn faction_reputations(
        &self,
        actor_id: Option<&str>,
        faction_id: Option<&str>,
    ) -> Vec<FactionReputation> {
        self.state
            .current
            .faction_reputations
            .values()
            .filter(|item| {
                actor_id.is_none_or(|wanted| item.actor_id == wanted.trim())
                    && faction_id.is_none_or(|wanted| item.faction_id == wanted.trim())
            })
            .cloned()
            .collect()
    }

    /// 注册一个地点节点；管理员操作，有 pending 时拒绝。
    pub fn register_location(&mut self, location_id: &str, name: &str) -> Result<LocationNode> {
        self.ensure_admin_operation_allowed()?;
        let location_id = location_id.trim();
        let name = name.trim();
        if location_id.is_empty() || name.is_empty() {
            return Err(MemoryError::InvalidInput(
                "地点 location_id / name 必须为非空字符串".into(),
            ));
        }
        if self.state.current.locations.contains_key(location_id) {
            return Err(MemoryError::InvalidInput(format!(
                "地点 `{location_id}` 已存在"
            )));
        }
        let location = LocationNode {
            location_id: location_id.to_string(),
            name: name.to_string(),
            links: BTreeMap::new(),
        };
        let mut next = self.state.clone();
        next.current
            .locations
            .insert(location_id.to_string(), location.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(location)
    }

    /// 连接两个地点，距离为非负整数游戏时间单位；无向图，同一条边覆盖旧距离。
    pub fn link_locations(&mut self, from: &str, to: &str, distance: i64) -> Result<()> {
        self.ensure_admin_operation_allowed()?;
        let from = from.trim();
        let to = to.trim();
        if from.is_empty() || to.is_empty() || from == to || distance < 0 {
            return Err(MemoryError::InvalidInput(
                "地点连接要求两个不同非空 ID 且 distance >= 0".into(),
            ));
        }
        if !self.state.current.locations.contains_key(from)
            || !self.state.current.locations.contains_key(to)
        {
            return Err(MemoryError::NotFound("连接的地点至少一个尚未注册".into()));
        }
        let mut next = self.state.clone();
        let left = next
            .current
            .locations
            .get_mut(from)
            .expect("已校验地点存在");
        left.links.insert(to.to_string(), distance);
        let right = next.current.locations.get_mut(to).expect("已校验地点存在");
        right.links.insert(from.to_string(), distance);
        self.write_state(&next)?;
        self.state = next;
        Ok(())
    }

    /// 地点图当前快照。
    pub fn locations(&self) -> Vec<LocationNode> {
        self.state.current.locations.values().cloned().collect()
    }

    fn shortest_location_distance_i128(&self, from: &str, to: &str) -> Result<Option<i128>> {
        let from = from.trim();
        let to = to.trim();
        if !self.state.current.locations.contains_key(from)
            || !self.state.current.locations.contains_key(to)
        {
            return Err(MemoryError::NotFound("查询距离的地点尚未注册".into()));
        }
        if from == to {
            return Ok(Some(0));
        }
        // 边权各自是 i64 不代表一条合法路径的和仍是 i64；用 i128 累加，
        // 超过公开返回类型时显式报错，不能把真实存在的远路静默当成不可达。
        let mut dist: BTreeMap<String, i128> = BTreeMap::new();
        let mut unvisited: BTreeSet<String> =
            self.state.current.locations.keys().cloned().collect();
        dist.insert(from.to_string(), 0);
        while let Some(current) = unvisited
            .iter()
            .filter(|id| dist.contains_key(*id))
            .min_by_key(|id| (dist[*id], *id))
            .cloned()
        {
            unvisited.remove(&current);
            let base = dist[&current];
            for (next, weight) in &self.state.current.locations[&current].links {
                if let Some(distance) = base.checked_add(i128::from(*weight)) {
                    if dist.get(next).is_none_or(|old| distance < *old) {
                        dist.insert(next.clone(), distance);
                    }
                }
            }
        }
        Ok(dist.get(to).copied())
    }

    /// 两地点最短距离；同一地点为 0，不可达返回 None。
    pub fn shortest_location_distance(&self, from: &str, to: &str) -> Result<Option<i64>> {
        match self.shortest_location_distance_i128(from, to)? {
            Some(distance) if distance > i128::from(i64::MAX) => Err(MemoryError::InvalidInput(
                "地点最短距离超出 i64 范围；请降低边长或拆分地点图".into(),
            )),
            Some(distance) => Ok(Some(distance as i64)),
            None => Ok(None),
        }
    }

    /// 给定最大路程内的其他地点，按距离 / ID 排序。
    pub fn nearby_locations(&self, from: &str, max_distance: i64) -> Result<Vec<(String, i64)>> {
        if max_distance < 0 {
            return Err(MemoryError::InvalidInput(
                "地点半径 max_distance 不能为负数".into(),
            ));
        }
        let from = from.trim();
        if !self.state.current.locations.contains_key(from) {
            return Err(MemoryError::NotFound(format!("地点 `{from}` 不存在")));
        }
        let mut nearby = Vec::new();
        for location_id in self.state.current.locations.keys() {
            if location_id == from {
                continue;
            }
            if let Some(distance) = self.shortest_location_distance_i128(from, location_id)? {
                if distance <= i128::from(max_distance) {
                    nearby.push((location_id.clone(), distance as i64));
                }
            }
        }
        nearby.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0)));
        Ok(nearby)
    }

    /// 已提交关系历史（可按 from / to 过滤），按追加顺序。
    pub fn relationship_history(
        &self,
        from: Option<&str>,
        to: Option<&str>,
    ) -> Vec<RelationshipEvent> {
        self.state
            .current
            .relationship_events
            .iter()
            .filter(|event| {
                from.is_none_or(|wanted| event.from == wanted.trim())
                    && to.is_none_or(|wanted| event.to == wanted.trim())
            })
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
        self.ensure_no_pending_load()?;
        let actor_id = actor_id.trim();
        let actor = self
            .state
            .current
            .actors
            .get(actor_id)
            .ok_or_else(|| MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")))?;
        // 空查询 / max_knowledge=0 会跳过知识检索，但不能因此把非法视角当作成功请求。
        if let Some(perspective) = &options.belief_perspective {
            KnowledgeView::new()
                .perspective(perspective.clone())
                .validate()?;
        }
        let now = self.effective_game_time();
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
        if options.observed_only && !options.include_observations {
            return Err(MemoryError::InvalidInput(
                "observed_only=true 与 include_observations=false 不能同时使用".into(),
            ));
        }
        let current_turn = self.effective_turn();
        // NPC 数量增长时，全局状态里的成对关系与观察数量会按 O(N²) 增长。
        // 单角色召回只构造自己的候选闭包，不能先克隆整张全局表再过滤。
        let usage = self.effective_usage_for_actor(&actor.actor_id);
        let observations = self.effective_observations_for_actor(&actor.actor_id);
        let effective_summaries =
            self.effective_summaries_for_actor(actor, options.mode == RecallMode::Character);
        let episode_sequences = self.effective_episode_sequences();
        let effective_commitments = self.effective_commitments_for_actor(
            &actor.actor_id,
            options.mode == RecallMode::Character,
        );
        let effective_relationships =
            self.effective_outgoing_relationships_for_actor(&actor.actor_id);
        let faction_reputations: Vec<FactionReputation> = self
            .effective_faction_reputations_for_actor(&actor.actor_id)
            .into_values()
            .collect();
        let factions: Vec<Faction> = self
            .state
            .current
            .factions
            .values()
            .filter(|item| item.members.contains(&actor.actor_id))
            .cloned()
            .collect();
        let suppressions = self.effective_suppressions_for_actor(&actor.actor_id);
        let character_mode = options.mode == RecallMode::Character;

        let mut knowledge = if options.max_knowledge == 0 || query.is_empty() {
            Vec::new()
        } else {
            let mut view = KnowledgeView::new().scopes(actor.accessible_scopes.iter().cloned());
            if character_mode {
                // Character 模式只承认角色自己持有的信念，不把 holder=None 的世界事实当成知识。
                view = view.holder(actor.actor_id.clone());
            } else {
                view = view.facts().holder(actor.actor_id.clone());
            }
            if let Some(perspective) = &options.belief_perspective {
                view = view.perspective(perspective.clone());
            }
            let search = SearchOptions::default()
                // 先多取候选，再应用角色使用强度后重新截断；否则一条原本排在第
                // max_knowledge 之后的高强度记忆永远无法通过角色熟悉度进入上下文。
                .top_k(options.max_knowledge.saturating_mul(4))
                .view(view)
                .as_of(now)
                .include_archived(include_closed);
            self.hub.search(&query, &search)?
        };
        for hit in &mut knowledge {
            hit.score *= Self::usage_boost(
                &usage,
                &actor.actor_id,
                RecallSource::Knowledge,
                &hit.doc_id,
                current_turn,
            );
        }
        knowledge.sort_by(|left, right| {
            right
                .score
                .total_cmp(&left.score)
                .then_with(|| left.doc_id.cmp(&right.doc_id))
        });
        knowledge.retain(|hit| {
            !suppressions.contains_key(&cognition::usage_key(
                &actor.actor_id,
                RecallSource::Knowledge,
                &hit.doc_id,
            ))
        });
        knowledge.truncate(options.max_knowledge);

        let mut episodes: Vec<(EpisodeHit, f64, String)> = Vec::new();
        if options.max_episodes > 0 {
            let mut by_id: HashMap<String, (EpisodeHit, f64, String)> = HashMap::new();
            if !character_mode && !options.observed_only {
                for scope in &actor.accessible_scopes {
                    let search = EpisodeSearchOptions::default()
                        // 场景 / 亲历 / 观察 / 使用强度 boost 发生在合并后的全局排序；先拿到
                        // 全部原始命中，否则低原始名次条目会在 per-scope 预截断时丢掉。
                        .top_k(usize::MAX)
                        .scope(scope.clone())
                        .game_time_range(i64::MIN, now)
                        .include_archived(include_closed);
                    for hit in self.hub.search_episodes(&query, &search)? {
                        let id = hit.episode.episode_id.clone();
                        let observation = options
                            .include_observations
                            .then(|| {
                                cognition::best_observation(&observations, &actor.actor_id, &id)
                            })
                            .flatten();
                        let (rank, why) = score_episode_candidate(
                            &actor.actor_id,
                            scene.as_ref(),
                            &query,
                            &hit,
                            observation,
                            &usage,
                            current_turn,
                        );
                        let replace = by_id.get(&id).is_none_or(|(_, current, _)| rank > *current);
                        if replace {
                            by_id.insert(id, (hit, rank, why));
                        }
                    }
                }
            }
            // 主动观察可让角色知道不在其 scope 内的事件；只使用已提交 Episode。
            if options.include_observations {
                let query_tokens: BTreeSet<String> = text::tokenize(&query).into_iter().collect();
                let observed_episode_ids: BTreeSet<String> = observations
                    .values()
                    .filter(|observation| {
                        observation.actor_id == actor.actor_id
                            && observation.status == ObservationStatus::Active
                    })
                    .map(|observation| observation.episode_id.clone())
                    .collect();
                for episode_id in observed_episode_ids {
                    if by_id.contains_key(&episode_id) {
                        continue;
                    }
                    let Some(observation) =
                        cognition::best_observation(&observations, &actor.actor_id, &episode_id)
                    else {
                        continue;
                    };
                    let Some(episode) = self.hub.get_episode(&episode_id) else {
                        continue;
                    };
                    if episode.game_time > now
                        || (!include_closed
                            && episode.status != crate::lifecycle::LifecycleStatus::Active)
                    {
                        continue;
                    }
                    let (score, snippet) = if query.is_empty() {
                        (0.0, episode.summary.chars().take(120).collect::<String>())
                    } else {
                        let searchable = format!(
                            "{} {} {} {} {}",
                            episode.summary,
                            episode.kind,
                            episode.location.as_deref().unwrap_or(""),
                            episode.tags.join(" "),
                            episode.participants.join(" ")
                        );
                        let haystack: BTreeSet<String> =
                            text::tokenize(&searchable).into_iter().collect();
                        let matched = query_tokens
                            .iter()
                            .filter(|token| haystack.contains(*token))
                            .count();
                        if matched == 0 {
                            continue;
                        }
                        (
                            matched as f64,
                            text::snippet(
                                &episode.summary,
                                &query_tokens.iter().cloned().collect::<Vec<_>>(),
                                120,
                            ),
                        )
                    };
                    let hit = EpisodeHit {
                        episode: episode.clone(),
                        score,
                        snippet,
                    };
                    let (rank, why) = score_episode_candidate(
                        &actor.actor_id,
                        scene.as_ref(),
                        &query,
                        &hit,
                        Some(observation),
                        &usage,
                        current_turn,
                    );
                    by_id.insert(episode_id, (hit, rank, why));
                }
            }
            if character_mode || options.observed_only {
                by_id.retain(|episode_id, _| {
                    // observed_only 也必须验证整条祖先链。只查“存在 Active 后代”会让
                    // 已撤回祖先的遗留数据在 World 模式重新泄漏。
                    cognition::best_observation(&observations, &actor.actor_id, episode_id)
                        .is_some()
                });
            }
            by_id.retain(|episode_id, _| {
                !suppressions.contains_key(&cognition::usage_key(
                    &actor.actor_id,
                    RecallSource::Episode,
                    episode_id,
                )) && !self.episode_is_corrected(episode_id)
            });
            episodes = by_id.into_values().collect();
            let sequence =
                |episode_id: &str| episode_sequences.get(episode_id).copied().unwrap_or(0);
            if query.is_empty() {
                episodes.sort_by(|left, right| {
                    right
                        .0
                        .episode
                        .game_time
                        .cmp(&left.0.episode.game_time)
                        .then_with(|| right.0.episode.importance.cmp(&left.0.episode.importance))
                        .then_with(|| {
                            Self::usage_strength(
                                &usage,
                                &actor.actor_id,
                                RecallSource::Episode,
                                &right.0.episode.episode_id,
                                current_turn,
                            )
                            .total_cmp(&Self::usage_strength(
                                &usage,
                                &actor.actor_id,
                                RecallSource::Episode,
                                &left.0.episode.episode_id,
                                current_turn,
                            ))
                        })
                        .then_with(|| {
                            sequence(&right.0.episode.episode_id)
                                .cmp(&sequence(&left.0.episode.episode_id))
                        })
                        .then_with(|| left.0.episode.episode_id.cmp(&right.0.episode.episode_id))
                });
            } else {
                episodes.sort_by(|left, right| {
                    right
                        .1
                        .total_cmp(&left.1)
                        .then_with(|| {
                            sequence(&right.0.episode.episode_id)
                                .cmp(&sequence(&left.0.episode.episode_id))
                        })
                        .then_with(|| left.0.episode.episode_id.cmp(&right.0.episode.episode_id))
                });
            }
            episodes.truncate(options.max_episodes);
        }

        let mut commitments: Vec<(Commitment, usize)> = Vec::new();
        if options.max_commitments > 0 {
            let query_tokens: BTreeSet<String> = text::tokenize(&query).into_iter().collect();
            let planning = options.intent == RecallIntent::Planning;
            for commitment in &effective_commitments {
                let audience = if character_mode {
                    commitment.owner == actor.actor_id
                        || commitment.counterparty.as_deref() == Some(actor.actor_id.as_str())
                        || commitment.known_to.iter().any(|id| id == &actor.actor_id)
                } else {
                    Self::actor_has_scope(actor, &commitment.scope)
                };
                if !audience
                    || suppressions.contains_key(&cognition::usage_key(
                        &actor.actor_id,
                        RecallSource::Commitment,
                        &commitment.commitment_id,
                    ))
                {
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
                .then_with(|| {
                    Self::usage_strength(
                        &usage,
                        &actor.actor_id,
                        RecallSource::Commitment,
                        &right.0.commitment_id,
                        current_turn,
                    )
                    .total_cmp(&Self::usage_strength(
                        &usage,
                        &actor.actor_id,
                        RecallSource::Commitment,
                        &left.0.commitment_id,
                        current_turn,
                    ))
                })
                .then_with(|| left.0.commitment_id.cmp(&right.0.commitment_id))
            });
            commitments.truncate(options.max_commitments);
        }

        let mut relationships = effective_relationships;
        relationships.sort_by(|left, right| {
            right
                .attitude
                .salience()
                .total_cmp(&left.attitude.salience())
                .then_with(|| {
                    Self::usage_strength(
                        &usage,
                        &actor.actor_id,
                        RecallSource::Relationship,
                        &format!("{}->{}", right.from, right.to),
                        current_turn,
                    )
                    .total_cmp(&Self::usage_strength(
                        &usage,
                        &actor.actor_id,
                        RecallSource::Relationship,
                        &format!("{}->{}", left.from, left.to),
                        current_turn,
                    ))
                })
                .then_with(|| left.to.cmp(&right.to))
        });
        relationships.retain(|relationship| {
            !suppressions.contains_key(&cognition::usage_key(
                &actor.actor_id,
                RecallSource::Relationship,
                &format!("{}->{}", relationship.from, relationship.to),
            ))
        });
        relationships.truncate(options.max_relationships);

        let mut summaries: Vec<(StorySummary, f64)> = Vec::new();
        if options.max_summaries > 0 {
            let query_tokens: BTreeSet<String> = text::tokenize(&query).into_iter().collect();
            for summary in &effective_summaries {
                let audience = if character_mode {
                    Self::actor_has_scope(actor, &summary.scope)
                        && summary.visible_to.iter().any(|id| id == &actor.actor_id)
                } else {
                    Self::actor_has_scope(actor, &summary.scope)
                };
                let evidence_visible = !character_mode
                    || summary.episode_ids.iter().all(|episode_id| {
                        let scope = self.effective_episode_scope(episode_id);
                        scope.as_deref().is_some_and(|scope| {
                            Self::actor_has_scope(actor, scope)
                                || cognition::best_observation(
                                    &observations,
                                    &actor.actor_id,
                                    episode_id,
                                )
                                .is_some()
                        })
                    });
                if !audience
                    || !evidence_visible
                    || suppressions.contains_key(&cognition::usage_key(
                        &actor.actor_id,
                        RecallSource::Summary,
                        &summary.summary_id,
                    ))
                    || summary
                        .episode_ids
                        .iter()
                        .any(|id| self.episode_is_corrected(id))
                    || !summary.is_effective(now)
                {
                    continue;
                }
                let rank = if query.is_empty() {
                    0.0
                } else {
                    let searchable = format!(
                        "{} {} {}",
                        summary.title,
                        summary.summary,
                        summary.tags.join(" ")
                    );
                    let tokens: BTreeSet<String> =
                        text::tokenize(&searchable).into_iter().collect();
                    let matched = query_tokens
                        .iter()
                        .filter(|token| tokens.contains(*token))
                        .count();
                    if matched == 0 {
                        continue;
                    }
                    matched as f64
                        * (1.0 + f64::from(summary.importance) * 0.05)
                        * Self::usage_boost(
                            &usage,
                            &actor.actor_id,
                            RecallSource::Summary,
                            &summary.summary_id,
                            current_turn,
                        )
                };
                summaries.push((summary.clone(), rank));
            }
            if query.is_empty() {
                summaries.sort_by(|left, right| {
                    right
                        .0
                        .updated_game_time
                        .cmp(&left.0.updated_game_time)
                        .then_with(|| {
                            Self::usage_strength(
                                &usage,
                                &actor.actor_id,
                                RecallSource::Summary,
                                &right.0.summary_id,
                                current_turn,
                            )
                            .total_cmp(&Self::usage_strength(
                                &usage,
                                &actor.actor_id,
                                RecallSource::Summary,
                                &left.0.summary_id,
                                current_turn,
                            ))
                        })
                        .then_with(|| right.0.importance.cmp(&left.0.importance))
                        .then_with(|| left.0.summary_id.cmp(&right.0.summary_id))
                });
            } else {
                summaries.sort_by(|left, right| {
                    right
                        .1
                        .total_cmp(&left.1)
                        .then_with(|| right.0.importance.cmp(&left.0.importance))
                        .then_with(|| left.0.summary_id.cmp(&right.0.summary_id))
                });
            }
            summaries.truncate(options.max_summaries);
        }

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
            let strength = Self::usage_strength(
                &usage,
                &actor.actor_id,
                RecallSource::Knowledge,
                &hit.doc_id,
                current_turn,
            );
            let usage_note = (strength > 0.0)
                .then(|| format!("；角色使用强度 {strength:.3}"))
                .unwrap_or_default();
            explanations.push(RecallExplanation {
                id: hit.doc_id.clone(),
                source: RecallSource::Knowledge,
                reason: format!(
                    "scope `{}` 可访问；{holder}；有效时间已按当前游戏时间校验；得分 {:.4}{usage_note}",
                    hit.scope, hit.score,
                ),
            });
        }
        for (hit, rank, why) in &episodes {
            let id = &hit.episode.episode_id;
            let observation = options.include_observations.then(|| {
                cognition::best_observation(&observations, &actor.actor_id, id)
                    .map(|item| {
                        format!(
                            "；{}观察（来源 {:?} / {:?}，置信度 {:.2}，获知于 {}）",
                            item.channel.label(),
                            item.source_actor_id,
                            item.source_note,
                            item.confidence,
                            item.learned_at
                        )
                    })
                    .unwrap_or_default()
            });
            let observation = observation.unwrap_or_default();
            let strength = Self::usage_strength(
                &usage,
                &actor.actor_id,
                RecallSource::Episode,
                id,
                current_turn,
            );
            let usage_note = (strength > 0.0)
                .then(|| format!("；角色使用强度 {strength:.3}"))
                .unwrap_or_default();
            explanations.push(RecallExplanation {
                id: id.clone(),
                source: RecallSource::Episode,
                reason: format!(
                    "scope `{}` 可访问或角色有主动观察；{why}{observation}{usage_note}；综合排序 {rank:.4}",
                    hit.episode.scope,
                ),
            });
        }
        for (commitment, matched) in &commitments {
            let strength = Self::usage_strength(
                &usage,
                &actor.actor_id,
                RecallSource::Commitment,
                &commitment.commitment_id,
                current_turn,
            );
            let usage_note = (strength > 0.0)
                .then(|| format!("；角色使用强度 {strength:.3}"))
                .unwrap_or_default();
            explanations.push(RecallExplanation {
                id: commitment.commitment_id.clone(),
                source: RecallSource::Commitment,
                reason: format!(
                    "scope `{}` 可访问；状态 {:?}；关键词命中 {matched}；到期 {:?}；步骤 {}/{}{usage_note}",
                    commitment.scope,
                    commitment.status,
                    commitment.due_at,
                    commitment
                        .steps
                        .iter()
                        .filter(|step| step.status == CommitmentStepStatus::Done)
                        .count(),
                    commitment.steps.len(),
                ),
            });
        }
        for relationship in &relationships {
            let memory_id = format!("{}->{}", relationship.from, relationship.to);
            let strength = Self::usage_strength(
                &usage,
                &actor.actor_id,
                RecallSource::Relationship,
                &memory_id,
                current_turn,
            );
            let usage_note = (strength > 0.0)
                .then(|| format!("；角色使用强度 {strength:.3}"))
                .unwrap_or_default();
            explanations.push(RecallExplanation {
                id: memory_id,
                source: RecallSource::Relationship,
                reason: format!(
                    "以 {} 为起点的有向态度；显著度 {:.3}{}{usage_note}",
                    relationship.from,
                    relationship.attitude.salience(),
                    relationship
                        .last_reason
                        .as_deref()
                        .map(|reason| format!("；最近原因：{reason}"))
                        .unwrap_or_default()
                ),
            });
        }
        for (summary, rank) in &summaries {
            let strength = Self::usage_strength(
                &usage,
                &actor.actor_id,
                RecallSource::Summary,
                &summary.summary_id,
                current_turn,
            );
            let usage_note = (strength > 0.0)
                .then(|| format!("；角色使用强度 {strength:.3}"))
                .unwrap_or_default();
            explanations.push(RecallExplanation {
                id: summary.summary_id.clone(),
                source: RecallSource::Summary,
                reason: format!(
                    "{}摘要；scope `{}` 可访问；有效时间窗命中；依据 {} 条 Episode；排序 {rank:.3}{usage_note}",
                    summary.kind.label(),
                    summary.scope,
                    summary.episode_ids.len()
                ),
            });
        }

        let episode_observations: BTreeMap<String, Observation> = episodes
            .iter()
            .filter_map(|(hit, _, _)| {
                if !options.include_observations {
                    return None;
                }
                let id = &hit.episode.episode_id;
                cognition::best_observation(&observations, &actor.actor_id, id)
                    .map(|observation| (id.clone(), observation.clone()))
            })
            .collect();

        let has_receipts = !self.state.current.event_receipts.is_empty()
            || self
                .state
                .pending
                .as_ref()
                .is_some_and(|pending| !pending.event_receipts.is_empty());
        let causality_receipts = if has_receipts
            && episodes
                .iter()
                .any(|(hit, _, _)| hit.episode.caused_by.is_empty())
        {
            self.effective_receipts()
        } else {
            BTreeMap::new()
        };
        let episodes = episodes
            .into_iter()
            .map(|(mut hit, _, _)| {
                // 旧版 Episode 无内建边时从仍保留的接收回执投影，不修改旧事件文件。
                hit.episode.caused_by =
                    Self::episode_causes_with_receipts(&hit.episode, &causality_receipts);
                hit
            })
            .collect();
        Ok(RecallBundle {
            actor_id: actor.actor_id.clone(),
            actor_name: actor.display_name.clone(),
            query,
            intent: options.intent,
            game_time: now,
            scene,
            knowledge,
            episodes,
            commitments: commitments
                .into_iter()
                .map(|(commitment, _)| commitment)
                .collect(),
            relationships,
            summaries: summaries.into_iter().map(|(summary, _)| summary).collect(),
            observations: episode_observations,
            factions,
            faction_reputations,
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
        self.ensure_host_payload_applied()?;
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
        let mut expiry_events = Vec::new();
        for commitment in next.current.commitments.values_mut() {
            if commitment.status == CommitmentStatus::Open
                && commitment.due_at.is_some_and(|due| due < game_time)
            {
                let event_id = self.next_commitment_event_id(&expiry_events);
                let commitment_id = commitment.commitment_id.clone();
                commitment.status = CommitmentStatus::Expired;
                commitment.updated_turn = turn;
                expired_commitments += 1;
                expiry_events.push(CommitmentEvent {
                    event_id,
                    commitment_id,
                    kind: CommitmentEventKind::StatusChanged,
                    from_status: Some(CommitmentStatus::Open),
                    to_status: CommitmentStatus::Expired,
                    reason: Some("due_at 已早于当前游戏时间".into()),
                    detail: Some("maintain:expired".into()),
                    evidence_episode_ids: Vec::new(),
                    turn,
                    game_time,
                });
            }
        }
        if expired_commitments > 0 {
            next.current.commitment_events.extend(expiry_events);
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
        self.save_game_internal(save_id, label, false, None, None)
    }

    /// 保存记忆并将宿主真实游戏存档引用绑定到此槽；宿主状态本体仍由宿主保存。
    ///
    /// `host_state` 可为 `HostStateRef::new(state_id, revision).digest(digest)`；本库验证
    /// ID / digest 为规范化非空短字符串后原样持久化，并在 `GameLoadReport.host_state` /
    /// `list_saves / get_save` 回传。它用于核对，不是跨两个存储的原子事务。
    pub fn save_game_with_host_state(
        &mut self,
        save_id: &str,
        label: Option<&str>,
        host_state: HostStateRef,
    ) -> Result<GameSaveReport> {
        validate_host_state_ref(&host_state)?;
        self.save_game_internal(save_id, label, false, Some(host_state), None)
    }

    fn save_game_internal(
        &mut self,
        save_id: &str,
        label: Option<&str>,
        is_safety: bool,
        host_state: Option<HostStateRef>,
        host_payload_digest: Option<&str>,
    ) -> Result<GameSaveReport> {
        let save_id = save_id.trim();
        if save_id.is_empty() {
            return Err(MemoryError::InvalidInput("save_id 必须为非空字符串".into()));
        }
        if save_id.starts_with("__safety_") != is_safety {
            return Err(MemoryError::InvalidInput(
                "save_id 前缀 `__safety_` 为自动保护槽保留；普通保存不能使用".into(),
            ));
        }
        if self.state.pending.is_some() {
            return Err(MemoryError::InvalidInput(
                "有未提交回合，不能存档；请先 commit_turn / discard_turn".into(),
            ));
        }
        if let Some(reference) = &host_state {
            validate_host_state_ref(reference)?;
        }
        if let Some(digest) = host_payload_digest {
            if is_safety
                || !bundle::is_managed_digest(digest)
                || host_state
                    .as_ref()
                    .and_then(|reference| reference.digest.as_deref())
                    != Some(digest)
            {
                return Err(MemoryError::InvalidInput(
                    "托管宿主负载必须由普通槽携带与 SHA-256 一致的引用".into(),
                ));
            }
        }
        self.recover_pending_load()?;
        if self.state.pending_host_apply.is_some() {
            return Err(MemoryError::InvalidInput(
                "上一个原子存档包的宿主负载尚未确认应用；请先完成宿主恢复并调用 acknowledge_host_applied".into(),
            ));
        }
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
            host_state: host_state.clone(),
        };
        let mut next = self.state.clone();
        next.saves.insert(
            save_id.to_string(),
            SaveSlot {
                info: info.clone(),
                snapshot: next.current.clone(),
                host_payload_digest: host_payload_digest.map(str::to_string),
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
            host_state: info.host_state,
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
        self.load_game_internal(save_id, false)
    }

    fn load_game_internal(
        &mut self,
        save_id: &str,
        requires_host_apply: bool,
    ) -> Result<GameLoadReport> {
        let save_id = save_id.trim().to_string();
        if self.state.pending.is_some() {
            return Err(MemoryError::InvalidInput(
                "有未提交回合，不能读档；请先 commit_turn / discard_turn".into(),
            ));
        }
        if self.state.pending_load.is_some() {
            self.recover_pending_load()?;
        }
        if self.state.pending_host_apply.is_some() {
            return Err(MemoryError::InvalidInput(
                "上一个原子存档包的宿主负载尚未确认应用；请先完成宿主恢复并调用 acknowledge_host_applied".into(),
            ));
        }
        let slot = self
            .state
            .saves
            .get(&save_id)
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("保存槽 `{save_id}` 不存在")))?;
        if slot.host_payload_digest.is_some() != requires_host_apply {
            return Err(MemoryError::InvalidInput(if requires_host_apply {
                format!("保存槽 `{save_id}` 不是由 save_game_bundle 创建，不能按原子存档包读取")
            } else {
                format!("保存槽 `{save_id}` 是原子存档包，请使用 load_game_bundle 读取")
            }));
        }
        let safety_id = loop {
            let candidate = format!("__safety_{}", util::unique_hex(12));
            if !self.state.saves.contains_key(&candidate) {
                break candidate;
            }
        };
        let safety =
            self.save_game_internal(&safety_id, Some("自动保护：读取存档之前"), true, None, None)?;
        let mut intent = self.state.clone();
        intent.pending_load = Some(PendingLoad {
            save_id: save_id.clone(),
            safety_save_id: Some(safety.save_id.clone()),
            safety_checkpoint: Some(safety.checkpoint_id.clone()),
            requires_host_apply,
        });
        self.write_state(&intent)?;
        self.state = intent;
        if let Err(err) = self.hub.restore_memory_checkpoint(
            &slot.info.checkpoint_id,
            crate::checkpoint::MemoryRestoreOptions::new().save_current(false),
        ) {
            if !hub_restore_outcome_unknown(&self.hub, &err) {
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
        if requires_host_apply {
            next.pending_host_apply = slot.info.host_state.clone();
        }
        next.active_save_id = Some(save_id.clone());
        self.write_state(&next)?;
        self.state = next;
        self.recovery_report = None;
        let host_state = slot.info.host_state;
        Ok(GameLoadReport {
            save_id,
            checkpoint_id: slot.info.checkpoint_id,
            turn: slot.info.turn,
            game_time: slot.info.game_time,
            safety_checkpoint: Some(safety.checkpoint_id),
            safety_save_id: Some(safety.save_id),
            host_state,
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
            if !hub_restore_outcome_unknown(&self.hub, &err) {
                let mut cleared = self.state.clone();
                cleared.pending_load = None;
                self.write_state_unchecked(&cleared)?;
                self.state = cleared;
            }
            return Err(err);
        }
        let mut next = self.state.clone();
        next.current = slot.snapshot;
        next.pending = None;
        next.pending_load = None;
        if intent.requires_host_apply {
            let reference = slot.info.host_state.clone().ok_or_else(|| {
                MemoryError::Corrupt("原子存档包恢复意图引用的槽缺少 host_state".into())
            })?;
            if slot.host_payload_digest.as_deref()
                != Some(reference.digest.as_deref().unwrap_or_default())
            {
                return Err(MemoryError::Corrupt(
                    "原子存档包恢复意图引用的槽缺少匹配的托管负载摘要".into(),
                ));
            }
            next.pending_host_apply = Some(reference);
        }
        next.active_save_id = Some(intent.save_id.clone());
        self.write_state_unchecked(&next)?;
        self.state = next;
        // 旧版中断读档可能恢复到比原 state.json 更大的快照；该既有目标状态
        // 不应被新预算卡死，但之后同样只能保持或缩小，不能借恢复无限增长。
        self.state_write_limit = Self::encode_state(&self.state)?
            .len()
            .max(MAX_GAME_STATE_BYTES);
        self.pending_mutation_limit = MAX_PENDING_GAME_MUTATIONS;
        self.recovery_report = Some(GameLoadReport {
            save_id: intent.save_id,
            checkpoint_id: slot.info.checkpoint_id,
            turn: slot.info.turn,
            game_time: slot.info.game_time,
            safety_checkpoint: intent.safety_checkpoint,
            safety_save_id: intent.safety_save_id,
            host_state: slot.info.host_state,
        });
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
            observation_count: self.state.current.observations.len(),
            active_observation_count: self
                .state
                .current
                .observations
                .values()
                .filter(|observation| observation.status == ObservationStatus::Active)
                .count(),
            summary_count: self.state.current.summaries.len(),
            active_summary_count: self
                .state
                .current
                .summaries
                .values()
                .filter(|summary| summary.status == StorySummaryStatus::Active)
                .count(),
            commitment_step_count: self
                .state
                .current
                .commitments
                .values()
                .map(|commitment| commitment.steps.len())
                .sum(),
            relationship_event_count: self.state.current.relationship_events.len(),
            commitment_event_count: self.state.current.commitment_events.len(),
            event_receipt_count: self.state.current.event_receipts.len(),
            memory_usage_count: self.state.current.memory_usage.len(),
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
            Summary,
            Knowledge,
            Episode,
            Commitment,
            Relationship,
        }
        let order: &[Section] = match self.intent {
            RecallIntent::Planning => &[
                Section::Commitment,
                Section::Summary,
                Section::Relationship,
                Section::Episode,
                Section::Knowledge,
            ],
            RecallIntent::Reflection => &[
                Section::Summary,
                Section::Episode,
                Section::Knowledge,
                Section::Commitment,
                Section::Relationship,
            ],
            RecallIntent::Dialogue | RecallIntent::Auto => &[
                Section::Summary,
                Section::Knowledge,
                Section::Episode,
                Section::Commitment,
                Section::Relationship,
            ],
        };

        let mut lines: Vec<(String, String)> = Vec::new();
        for section in order {
            match section {
                Section::Summary => {
                    for summary in &self.summaries {
                        let replaced = summary
                            .superseded_by
                            .as_deref()
                            .map(|id| format!("，已由 {id} 替代"))
                            .unwrap_or_default();
                        let validity = match (summary.valid_from, summary.valid_until) {
                            (None, None) => "不限".to_string(),
                            (Some(from), None) => format!("{from} 起"),
                            (None, Some(until)) => format!("至 {until}"),
                            (Some(from), Some(until)) => format!("{from}..={until}"),
                        };
                        lines.push((
                            format!("summary:{}", summary.summary_id),
                            format!(
                                "- [{}摘要:{}][rev {}][重要度 {}] {}：{}（依据事件：{}；有效游戏时间：{validity}{replaced}）",
                                summary.kind.label(),
                                summary.summary_id,
                                summary.revision,
                                summary.importance,
                                summary.title,
                                summary.summary,
                                summary.episode_ids.join("、"),
                            ),
                        ));
                    }
                }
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
                        let experience = self
                            .observations
                            .get(&hit.episode.episode_id)
                            .map(|observation| {
                                let source = match (
                                    observation.source_actor_id.as_deref(),
                                    observation.source_note.as_deref(),
                                ) {
                                    (Some(actor), Some(note)) => {
                                        format!("来自 {actor}，来源备注：{note}")
                                    }
                                    (Some(actor), None) => format!("来自 {actor}"),
                                    (None, Some(note)) => note.to_string(),
                                    (None, None) => "未注明来源".to_string(),
                                };
                                let relay = if observation.hop_count > 0 {
                                    format!(
                                        "，转述第 {} 手，根源 {}",
                                        observation.hop_count,
                                        observation.origin_actor_id.as_deref().unwrap_or("未知")
                                    )
                                } else {
                                    String::new()
                                };
                                format!(
                                    "{}（{source}，置信度 {:.2}{relay}）",
                                    observation.channel.label(),
                                    observation.confidence
                                )
                            })
                            .unwrap_or_else(|| {
                                let witnessed =
                                    hit.episode.participants.iter().any(|participant| {
                                        text::canonical_text(participant)
                                            == text::canonical_text(&self.actor_id)
                                    });
                                if witnessed {
                                    "亲历".to_string()
                                } else {
                                    "可访问事件记录（角色未亲历）".to_string()
                                }
                            });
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
                        let steps = if commitment.steps.is_empty() {
                            String::new()
                        } else {
                            let done = commitment
                                .steps
                                .iter()
                                .filter(|step| step.status == CommitmentStepStatus::Done)
                                .count();
                            let pending: Vec<&str> = commitment
                                .steps
                                .iter()
                                .filter(|step| step.status != CommitmentStepStatus::Done)
                                .map(|step| step.description.as_str())
                                .collect();
                            format!(
                                "；步骤 {done}/{}；未完成：{}",
                                commitment.steps.len(),
                                if pending.is_empty() {
                                    "无".to_string()
                                } else {
                                    pending.join("、")
                                }
                            )
                        };
                        lines.push((
                            format!("commitment:{}", commitment.commitment_id),
                            format!(
                                "- [承诺:{}][{}][{}] {}（负责：{}；对方：{}；到期游戏时间：{}{steps}）",
                                commitment.commitment_id,
                                commitment.kind_label(),
                                commitment.status_label(),
                                commitment.summary,
                                commitment.owner,
                                counterparty,
                                due,
                            ),
                        ));
                    }
                }
                Section::Relationship => {
                    for relationship in &self.relationships {
                        let reason = relationship
                            .last_reason
                            .as_deref()
                            .map(|reason| format!("；最近原因：{reason}"))
                            .unwrap_or_default();
                        let public = relationship
                            .public_attitude
                            .map(|public| {
                                format!(
                                    "；公开立场 信任 {:+.2} / 好感 {:+.2} / 恐惧 {:.2}",
                                    public.trust, public.affinity, public.fear
                                )
                            })
                            .unwrap_or_default();
                        lines.push((
                            format!("relationship:{}->{}", relationship.from, relationship.to),
                            format!(
                                "- [关系] 对 {}：私下 信任 {:+.2} / 好感 {:+.2} / 恐惧 {:.2}{public}{reason}",
                                relationship.to,
                                relationship.attitude.trust,
                                relationship.attitude.affinity,
                                relationship.attitude.fear
                            ),
                        ));
                    }
                    for faction in &self.factions {
                        lines.push((
                            format!("faction:{}", faction.faction_id),
                            format!(
                                "- [阵营] {}（{}）：成员 {}",
                                faction.name,
                                faction.faction_id,
                                faction.members.join("、")
                            ),
                        ));
                    }
                    for reputation in &self.faction_reputations {
                        lines.push((
                            format!(
                                "faction-reputation:{}:{}",
                                reputation.actor_id, reputation.faction_id
                            ),
                            format!(
                                "- [阵营声望] {}：{:+.2}（{}）",
                                reputation.faction_id,
                                reputation.value,
                                reputation.reason.as_deref().unwrap_or("无说明")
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

#[allow(clippy::too_many_arguments)]
fn score_episode_candidate(
    actor_id: &str,
    scene: Option<&Scene>,
    query: &str,
    hit: &EpisodeHit,
    observation: Option<&Observation>,
    usage: &BTreeMap<String, MemoryUsage>,
    current_turn: u64,
) -> (f64, String) {
    let mut boost = 1.0f64;
    let mut why = format!("检索分 {:.4}", hit.score);
    if let Some(location) = scene.and_then(|scene| scene.location.as_deref()) {
        if hit
            .episode
            .location
            .as_deref()
            .is_some_and(|value| text::canonical_text(value) == text::canonical_text(location))
        {
            boost += 0.15;
            why.push_str("；同地点 +15%");
        }
    }
    let actor_participated = hit
        .episode
        .participants
        .iter()
        .any(|participant| text::canonical_text(participant) == text::canonical_text(actor_id));
    if actor_participated {
        boost += 0.10;
        why.push_str("；角色亲历 +10%");
    }
    if scene.is_some_and(|scene| {
        hit.episode.participants.iter().any(|participant| {
            scene
                .participant_ids
                .iter()
                .any(|present| text::canonical_text(participant) == text::canonical_text(present))
        })
    }) {
        boost += 0.05;
        why.push_str("；在场者相关 +5%");
    }
    if let Some(observation) = observation {
        let gain = observation.channel.boost_weight() * f64::from(observation.confidence);
        boost += gain;
        why.push_str(&format!(
            "；{}观察 ×{:.2} +{:.0}%",
            observation.channel.label(),
            observation.confidence,
            gain * 100.0
        ));
        if observation.hop_count > 0 {
            why.push_str(&format!("；转述第 {} 手", observation.hop_count));
        }
    }
    let strength = GameMemory::usage_strength(
        usage,
        actor_id,
        RecallSource::Episode,
        &hit.episode.episode_id,
        current_turn,
    );
    if strength > 0.0 {
        boost *= 1.0 + 0.08 * f64::from(strength);
        why.push_str(&format!("；角色使用强度 {strength:.3}"));
    }
    let rank = if query.is_empty() {
        boost
    } else {
        hit.score * boost
    };
    (rank, why)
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
    perspective: Vec<String>,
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
            perspective: if request.perspective.is_empty() {
                request
                    .holder
                    .iter()
                    .map(|holder| text::canonical_text(holder))
                    .collect()
            } else {
                request
                    .perspective
                    .iter()
                    .map(|holder| text::canonical_text(holder))
                    .collect()
            },
            valid_from: request.valid_from,
            valid_until: request.valid_until,
        }
    }

    fn canonical_text(&self) -> String {
        text::canonical_text(&self.text)
    }

    fn same_perspective(&self, other: &Self) -> bool {
        self.category == other.category
            && self.scope == other.scope
            && self.holder == other.holder
            && self.perspective == other.perspective
    }

    fn same_validity(&self, other: &Self) -> bool {
        self.valid_from == other.valid_from && self.valid_until == other.valid_until
    }

    fn overlaps_validity(&self, from: Option<i64>, until: Option<i64>) -> bool {
        !matches!((self.valid_until, from), (Some(end), Some(start)) if end < start)
            && !matches!((until, self.valid_from), (Some(end), Some(start)) if end < start)
    }
}

/// Hub restore 的错误若非“回滚也失败 / 事务保留待恢复”，可确认旧数据已回滚，
/// 不应留下永久恢复意图。结构化 poisoned 状态优先于错误文本，避免隔离实例
/// 被下一次读档 / 管理操作误判为可清理。
fn hub_restore_outcome_unknown(hub: &MemoryHub, err: &MemoryError) -> bool {
    if hub.poisoned_reason().is_some() {
        return true;
    }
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
                .known_to
                .iter()
                .any(|actor| !snapshot.actors.contains_key(actor))
            || commitment
                .last_resolution_reason
                .as_deref()
                .is_some_and(|reason| reason.trim().is_empty())
            || commitment
                .due_at
                .is_some_and(|due| due < commitment.made_at_game_time)
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的承诺 `{id}` 不合法"
            )));
        }
        let mut step_ids = BTreeSet::new();
        for step in &commitment.steps {
            if step.step_id.trim().is_empty()
                || step.description.trim().is_empty()
                || !step_ids.insert(step.step_id.as_str())
                || step
                    .due_at
                    .is_some_and(|due| due < commitment.made_at_game_time)
            {
                return Err(MemoryError::Corrupt(format!(
                    "game 状态中的承诺 `{id}` 含不合法或重复步骤"
                )));
            }
        }
    }
    for (key, relationship) in &snapshot.relationships {
        validate_attitude(&relationship.attitude).map_err(|err| {
            MemoryError::Corrupt(format!("game 状态中的关系 `{key}` 不合法: {err}"))
        })?;
        if relationship
            .public_attitude
            .is_some_and(|attitude| validate_attitude(&attitude).is_err())
            || (relationship.public_attitude.is_some()
                && relationship.public_updated_turn.is_none())
            || (relationship.public_last_reason.is_some()
                && relationship.public_updated_turn.is_none())
            || relationship
                .public_updated_turn
                .is_some_and(|turn| turn == 0 || turn > snapshot.turn)
            || relationship
                .public_last_reason
                .as_deref()
                .is_some_and(|reason| reason.trim().is_empty())
            || !relationship.private_explicit && relationship.public_attitude.is_none()
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的关系公开立场 `{key}` 不合法"
            )));
        }
        if *key != format!("{}\n{}", relationship.from, relationship.to)
            || relationship.from == relationship.to
            || !snapshot.actors.contains_key(&relationship.from)
            || !snapshot.actors.contains_key(&relationship.to)
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的关系 `{key}` 引用了不存在的角色或自环"
            )));
        }
    }
    for (id, observation) in &snapshot.observations {
        if observation.observation_id != *id
            || observation.episode_id.trim().is_empty()
            || !snapshot.actors.contains_key(&observation.actor_id)
            || observation.source_actor_id.as_ref().is_some_and(|source| {
                !snapshot.actors.contains_key(source) || source == &observation.actor_id
            })
            || !(observation.confidence.is_finite()
                && (0.0..=1.0).contains(&observation.confidence))
            || observation.learned_at > snapshot.game_time
            || observation.created_turn == 0
            || observation.created_turn > observation.updated_turn
            || observation.updated_turn > snapshot.turn
            || (observation.status == ObservationStatus::Active
                && (observation.retracted_turn.is_some()
                    || observation.retraction_reason.is_some()))
            || observation
                .retracted_turn
                .is_some_and(|turn| turn > snapshot.turn)
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的观察 `{id}` 不合法"
            )));
        }
        if observation.status == ObservationStatus::Active
            && snapshot
                .episode_corrections
                .contains_key(&observation.episode_id)
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的 Active 观察 `{id}` 指向已撤回 / 更正的事件"
            )));
        }
        if observation
            .origin_actor_id
            .as_ref()
            .is_some_and(|origin| !snapshot.actors.contains_key(origin))
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的观察 `{id}` 来源链根源角色不存在"
            )));
        }
        match &observation.derived_from_observation_id {
            None if observation.hop_count != 0 => {
                return Err(MemoryError::Corrupt(format!(
                    "game 状态中的直接观察 `{id}` 不能带转述手数"
                )));
            }
            None => {
                if observation
                    .origin_actor_id
                    .as_deref()
                    .is_some_and(|origin| origin != observation.actor_id)
                {
                    return Err(MemoryError::Corrupt(format!(
                        "game 状态中的直接观察 `{id}` 根源必须是观察者本人或旧数据缺省"
                    )));
                }
            }
            Some(parent_id) => {
                let parent = snapshot.observations.get(parent_id).ok_or_else(|| {
                    MemoryError::Corrupt(format!(
                        "game 状态中的观察 `{id}` 引用不存在的转述父 `{parent_id}`"
                    ))
                })?;
                let parent_origin = parent
                    .origin_actor_id
                    .as_deref()
                    .unwrap_or(parent.actor_id.as_str());
                if parent_id == id
                    || parent.episode_id != observation.episode_id
                    || observation.source_actor_id.as_deref() != Some(parent.actor_id.as_str())
                    || parent.hop_count.checked_add(1) != Some(observation.hop_count)
                    || observation.origin_actor_id.as_deref() != Some(parent_origin)
                    || parent.learned_at > observation.learned_at
                {
                    return Err(MemoryError::Corrupt(format!(
                        "game 状态中的观察 `{id}` 转述链不一致"
                    )));
                }
            }
        }
    }
    for (id, summary) in &snapshot.summaries {
        let unique: BTreeSet<&str> = summary.episode_ids.iter().map(String::as_str).collect();
        if summary.summary_id != *id
            || summary.title.trim().is_empty()
            || summary.summary.trim().is_empty()
            || summary.scope.trim().is_empty()
            || !(1..=5).contains(&summary.importance)
            || summary.revision == 0
            || summary.episode_ids.is_empty()
            || unique.len() != summary.episode_ids.len()
            || summary
                .episode_ids
                .iter()
                .any(|item| item.trim().is_empty())
            || summary
                .visible_to
                .iter()
                .any(|actor| !snapshot.actors.contains_key(actor))
            || {
                let unique_visible: BTreeSet<&str> =
                    summary.visible_to.iter().map(String::as_str).collect();
                unique_visible.len() != summary.visible_to.len()
            }
            || matches!((summary.valid_from, summary.valid_until), (Some(from), Some(until)) if from > until)
            || summary.created_turn == 0
            || summary.updated_turn < summary.created_turn
            || summary.updated_turn > snapshot.turn
            || summary.updated_game_time < summary.created_game_time
            || summary.updated_game_time > snapshot.game_time
            || (summary.status == StorySummaryStatus::Active
                && (summary.superseded_by.is_some() || summary.invalidation_reason.is_some()))
            || (summary.status == StorySummaryStatus::Invalidated
                && summary
                    .invalidation_reason
                    .as_deref()
                    .is_none_or(|reason| reason.trim().is_empty()))
            || summary.superseded_by.as_ref().is_some_and(|replacement| {
                replacement == id || !snapshot.summaries.contains_key(replacement)
            })
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的叙事摘要 `{id}` 不合法"
            )));
        }
    }
    for (index, event) in snapshot.relationship_events.iter().enumerate() {
        if event.event_id.trim().is_empty()
            || !snapshot.actors.contains_key(&event.from)
            || !snapshot.actors.contains_key(&event.to)
            || event.from == event.to
            || event.before.is_none() && event.after.is_none()
            || event
                .before
                .is_some_and(|attitude| validate_attitude(&attitude).is_err())
            || event
                .after
                .is_some_and(|attitude| validate_attitude(&attitude).is_err())
            || (event.kind == RelationshipEventKind::Removed && event.after.is_some())
            || (event.kind != RelationshipEventKind::Removed && event.after.is_none())
            || event.turn > snapshot.turn
            || event.game_time > snapshot.game_time
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的关系历史事件 #{index} 不合法"
            )));
        }
    }
    for (index, event) in snapshot.commitment_events.iter().enumerate() {
        if event.event_id.trim().is_empty()
            || event.commitment_id.trim().is_empty()
            || event.from_status.is_none() && event.kind != CommitmentEventKind::Created
            || event
                .evidence_episode_ids
                .iter()
                .any(|id| id.trim().is_empty())
            || {
                let unique: BTreeSet<&str> = event
                    .evidence_episode_ids
                    .iter()
                    .map(String::as_str)
                    .collect();
                unique.len() != event.evidence_episode_ids.len()
            }
            || event.turn > snapshot.turn
            || event.game_time > snapshot.game_time
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的承诺历史事件 #{index} 不合法"
            )));
        }
    }
    for (key, usage) in &snapshot.memory_usage {
        if *key != cognition::usage_key(&usage.actor_id, usage.source, &usage.memory_id)
            || !snapshot.actors.contains_key(&usage.actor_id)
            || usage.memory_id.trim().is_empty()
            || usage.recall_count == 0
            || usage.last_recalled_turn > snapshot.turn
            || usage.last_recalled_game_time > snapshot.game_time
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的记忆使用记录 `{key}` 不合法"
            )));
        }
    }
    for (key, receipt) in &snapshot.event_receipts {
        if receipt.idempotency_key != *key
            || receipt.episode_id.trim().is_empty()
            || receipt.payload_sha256.len() != 64
            || !receipt
                .payload_sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || receipt
                .parent_event_ids
                .iter()
                .any(|parent| parent.trim().is_empty())
            || receipt
                .parent_event_ids
                .iter()
                .any(|parent| parent == &receipt.episode_id)
            || receipt.ingested_turn > snapshot.turn
            || receipt.ingested_game_time > snapshot.game_time
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的事件回执 `{key}` 不合法"
            )));
        }
    }
    let mut receipt_episodes = BTreeSet::new();
    for receipt in snapshot.event_receipts.values() {
        let mut parents = BTreeSet::new();
        if !receipt_episodes.insert(receipt.episode_id.as_str())
            || receipt
                .parent_event_ids
                .iter()
                .any(|parent| !parents.insert(parent.as_str()))
        {
            return Err(MemoryError::Corrupt(
                "game 状态中的事件回执存在重复 Episode 或重复因果父".into(),
            ));
        }
    }
    for (id, correction) in &snapshot.episode_corrections {
        if correction.episode_id != *id
            || correction.reason.trim().is_empty()
            || correction.superseded_by.as_deref() == Some(id.as_str())
            || correction.turn > snapshot.turn
            || correction.game_time > snapshot.game_time
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的 Episode 更正记录 `{id}` 不合法"
            )));
        }
    }
    for (id, revisions) in &snapshot.summary_revisions {
        if !snapshot.summaries.contains_key(id) {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的摘要历史引用了不存在的摘要 `{id}`"
            )));
        }
        let mut last_revision = 0;
        for revision in revisions {
            let item = &revision.summary;
            if item.summary_id != *id
                || item.revision == 0
                || item.revision < last_revision
                || item.revision > snapshot.summaries[id].revision
                || revision.recorded_turn == 0
                || revision.recorded_turn > snapshot.turn
                || revision.recorded_game_time > snapshot.game_time
            {
                return Err(MemoryError::Corrupt(format!(
                    "game 状态中的摘要 `{id}` 历史版本不合法"
                )));
            }
            last_revision = item.revision;
        }
    }
    for (id, receipt) in &snapshot.trigger_receipts {
        if receipt.trigger_id != *id
            || receipt.actor_id.trim().is_empty()
            || !snapshot.actors.contains_key(&receipt.actor_id)
            || receipt.request_sha256.len() != 64
            || !receipt
                .request_sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || receipt.recalled_turn > snapshot.turn
            || receipt.recalled_game_time > snapshot.game_time
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的触发回执 `{id}` 不合法"
            )));
        }
    }
    for (key, suppression) in &snapshot.actor_suppressions {
        if *key
            != cognition::usage_key(
                &suppression.actor_id,
                suppression.source,
                &suppression.memory_id,
            )
            || !snapshot.actors.contains_key(&suppression.actor_id)
            || suppression.memory_id.trim().is_empty()
            || suppression.reason.trim().is_empty()
            || suppression.turn > snapshot.turn
            || suppression.game_time > snapshot.game_time
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的角色遗忘记录 `{key}` 不合法"
            )));
        }
    }
    for (id, faction) in &snapshot.factions {
        let unique: BTreeSet<&str> = faction.members.iter().map(String::as_str).collect();
        if faction.faction_id != *id
            || faction.name.trim().is_empty()
            || unique.len() != faction.members.len()
            || faction
                .members
                .iter()
                .any(|member| !snapshot.actors.contains_key(member))
            || faction.created_turn > snapshot.turn
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的阵营 `{id}` 不合法"
            )));
        }
    }
    for (key, reputation) in &snapshot.faction_reputations {
        if *key != format!("{}\n{}", reputation.actor_id, reputation.faction_id)
            || !snapshot.actors.contains_key(&reputation.actor_id)
            || !snapshot.factions.contains_key(&reputation.faction_id)
            || !reputation.value.is_finite()
            || !(-1.0..=1.0).contains(&reputation.value)
            || reputation.updated_turn > snapshot.turn
            || reputation.updated_game_time > snapshot.game_time
            || reputation
                .reason
                .as_deref()
                .is_none_or(|reason| reason.trim().is_empty())
        {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的阵营声望 `{key}` 不合法"
            )));
        }
    }
    for (id, location) in &snapshot.locations {
        if location.location_id != *id || location.name.trim().is_empty() {
            return Err(MemoryError::Corrupt(format!(
                "game 状态中的地点 `{id}` 不合法"
            )));
        }
        for (other, distance) in &location.links {
            if other == id
                || *distance < 0
                || !snapshot.locations.contains_key(other)
                || snapshot.locations[other].links.get(id) != Some(distance)
            {
                return Err(MemoryError::Corrupt(format!(
                    "game 状态中的地点 `{id}` 连接不合法或不对称"
                )));
            }
        }
    }
    Ok(())
}

fn validate_host_state_ref(reference: &HostStateRef) -> Result<()> {
    if reference.state_id.is_empty()
        || reference.state_id.trim() != reference.state_id
        || reference.state_id.len() > 256
    {
        return Err(MemoryError::InvalidInput(
            "host_state.state_id 必须为 1..=256 字节、无首尾空白的字符串".into(),
        ));
    }
    if reference
        .digest
        .as_deref()
        .is_some_and(|digest| digest.is_empty() || digest.trim() != digest || digest.len() > 256)
    {
        return Err(MemoryError::InvalidInput(
            "host_state.digest 若提供必须为 1..=256 字节、无首尾空白的字符串".into(),
        ));
    }
    Ok(())
}

fn validate_state(state: &GameStateFile) -> Result<()> {
    if state.format != GAME_FORMAT {
        return Err(MemoryError::Corrupt(format!(
            "game 状态 format 不是 {GAME_FORMAT}"
        )));
    }
    if state.version == 0 || state.version > GAME_VERSION {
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
        if let Some(reference) = &slot.info.host_state {
            validate_host_state_ref(reference).map_err(|err| {
                MemoryError::Corrupt(format!("game 保存槽 `{id}` 的 host_state 不合法：{err}"))
            })?;
            if slot.info.is_safety {
                return Err(MemoryError::Corrupt(format!(
                    "game 自动保护槽 `{id}` 不能携带 host_state"
                )));
            }
        }
        if let Some(digest) = &slot.host_payload_digest {
            if slot.info.is_safety
                || !bundle::is_managed_digest(digest)
                || slot
                    .info
                    .host_state
                    .as_ref()
                    .and_then(|reference| reference.digest.as_deref())
                    != Some(digest.as_str())
            {
                return Err(MemoryError::Corrupt(format!(
                    "game 保存槽 `{id}` 的托管宿主负载摘要与引用不一致"
                )));
            }
        }
        validate_snapshot(&slot.snapshot)?;
    }
    if let Some(reference) = &state.pending_host_apply {
        if state.pending_load.is_some() {
            return Err(MemoryError::Corrupt(
                "pending_load 与 pending_host_apply 不能同时存在".into(),
            ));
        }
        validate_host_state_ref(reference)
            .map_err(|err| MemoryError::Corrupt(format!("pending_host_apply 不合法：{err}")))?;
        let valid_reference = state.saves.values().any(|slot| {
            slot.host_payload_digest.as_deref() == reference.digest.as_deref()
                && slot.info.host_state.as_ref() == Some(reference)
        });
        if !valid_reference {
            return Err(MemoryError::Corrupt(
                "pending_host_apply 没有匹配的托管存档槽引用".into(),
            ));
        }
    }
    if let Some(intent) = &state.pending_load {
        let Some(target_slot) = state.saves.get(&intent.save_id) else {
            return Err(MemoryError::Corrupt(format!(
                "game 恢复意图引用了不存在的保存槽 `{}`",
                intent.save_id
            )));
        };
        if intent.requires_host_apply
            && (target_slot.host_payload_digest.is_none()
                || target_slot.host_payload_digest.as_deref()
                    != target_slot
                        .info
                        .host_state
                        .as_ref()
                        .and_then(|reference| reference.digest.as_deref()))
        {
            return Err(MemoryError::Corrupt(
                "原子存档包恢复意图引用的槽缺少匹配的 host_state".into(),
            ));
        }
        let valid_safety = match (&intent.safety_save_id, &intent.safety_checkpoint) {
            (None, None) => true,
            (Some(save_id), Some(checkpoint_id)) => state.saves.get(save_id).is_some_and(|slot| {
                slot.info.is_safety && slot.info.checkpoint_id == *checkpoint_id
            }),
            _ => false,
        };
        if !valid_safety {
            return Err(MemoryError::Corrupt(
                "game 恢复意图的安全保护槽引用不完整或不一致".into(),
            ));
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
        // pending 的记录尚未进入 current，但 commit_turn 会直接合并；因此这里先投影出
        // “提交后的快照”并做同一套校验，不能让损坏的 pending 成功提交、到下次 open 才报错。
        let mut projected = state.current.clone();
        projected
            .commitments
            .extend(pending.commitment_upserts.clone());
        for key in &pending.relationship_deletes {
            projected.relationships.remove(key);
        }
        projected
            .relationships
            .extend(pending.relationship_upserts.clone());
        projected
            .observations
            .extend(pending.observation_upserts.clone());
        projected.summaries.extend(pending.summary_upserts.clone());
        projected
            .relationship_events
            .extend(pending.relationship_events.clone());
        projected
            .commitment_events
            .extend(pending.commitment_events.clone());
        projected.memory_usage.extend(pending.usage_upserts.clone());
        projected
            .event_receipts
            .extend(pending.event_receipts.clone());
        for (summary_id, revisions) in &pending.summary_revisions {
            projected
                .summary_revisions
                .entry(summary_id.clone())
                .or_default()
                .extend(revisions.clone());
        }
        projected
            .episode_corrections
            .extend(pending.episode_corrections.clone());
        projected
            .trigger_receipts
            .extend(pending.trigger_receipts.clone());
        for key in &pending.actor_suppression_deletes {
            projected.actor_suppressions.remove(key);
        }
        projected
            .actor_suppressions
            .extend(pending.actor_suppressions.clone());
        projected
            .faction_reputations
            .extend(pending.faction_reputation_upserts.clone());
        projected.turn = pending.turn_id;
        projected.game_time = pending.game_time;
        validate_snapshot(&projected)
            .map_err(|err| MemoryError::Corrupt(format!("game pending 提交后状态不合法: {err}")))?;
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
        game.trigger_recall(
            TriggerRecallRequest::new("alice", RecallTriggerKind::Manual).id("freeze-replay"),
        )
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
        let snapshot = game.state.clone();
        game.write_state(&snapshot).unwrap();
        drop(game);

        let mut game = GameMemory::open(dir.path()).unwrap();
        assert!(game.pending_turn_info().unwrap().commit_started);
        // Hub 已部分写入后，新追加的 pending 操作不会经过首轮顺序预检，
        // 可能让重试永久卡在冲突上；恢复窗口内必须冻结整个回合。
        let frozen = serde_json::to_vec(&game.state).unwrap();
        let replay = game
            .trigger_recall(
                TriggerRecallRequest::new("alice", RecallTriggerKind::Manual).id("freeze-replay"),
            )
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.usage_recorded, 0);
        assert_eq!(serde_json::to_vec(&game.state).unwrap(), frozen);
        let late_append = game
            .remember(RememberRequest::new(
                "late append after partial commit",
                "lore",
            ))
            .unwrap_err();
        assert!(
            matches!(&late_append, MemoryError::InvalidInput(message) if message.contains("当前回合已冻结")),
            "unexpected error: {late_append:?}"
        );
        let late_feedback = game
            .record_memory_feedback(
                "alice",
                RecallSource::Knowledge,
                "doc",
                MemoryFeedback::Used,
            )
            .unwrap_err();
        assert!(
            matches!(&late_feedback, MemoryError::InvalidInput(message) if message.contains("当前回合已冻结")),
            "unexpected error: {late_feedback:?}"
        );
        let late_trigger = game
            .trigger_recall(TriggerRecallRequest::new(
                "alice",
                RecallTriggerKind::Manual,
            ))
            .unwrap_err();
        assert!(
            matches!(&late_trigger, MemoryError::InvalidInput(message) if message.contains("当前回合已冻结")),
            "unexpected error: {late_trigger:?}"
        );
        assert_eq!(serde_json::to_vec(&game.state).unwrap(), frozen);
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
                &RecallOptions::world("moon key").intent(RecallIntent::Planning),
            )
            .unwrap();
        assert_eq!(bundle.episodes.len(), 1);
        assert_eq!(bundle.knowledge.len(), 1);
        assert_eq!(bundle.commitments.len(), 1);
        assert_eq!(game.info().turn, 1);
    }

    #[test]
    fn poisoned_hub_blocks_game_state_writes_and_preserves_recovery_intent() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        game.hub
            .poison_for_test("injected rollback failure before game write");
        let state_path = game.state_path.clone();
        let before = fs::read(&state_path).unwrap();
        for result in [
            game.clear_scene().map(|_| ()),
            game.begin_turn(10).map(|_| ()),
        ] {
            assert!(
                matches!(result, Err(MemoryError::Io(ref err)) if err.to_string().contains("被隔离")),
                "unexpected result: {result:?}"
            );
        }
        assert_eq!(fs::read(&state_path).unwrap(), before);
        drop(game);

        let mut game = GameMemory::open(dir.path()).unwrap();
        game.save_game("slot", None).unwrap();
        let mut intent = game.state.clone();
        intent.pending_load = Some(PendingLoad {
            save_id: "slot".into(),
            safety_save_id: None,
            safety_checkpoint: None,
            requires_host_apply: false,
        });
        game.state = intent;
        let snapshot = game.state.clone();
        game.write_state(&snapshot).unwrap();
        let before = fs::read(&state_path).unwrap();
        game.hub
            .poison_for_test("injected rollback failure during load recovery");

        for result in [
            game.load_game("slot").map(|_| ()),
            game.clear_scene(),
            game.begin_turn(10).map(|_| ()),
        ] {
            assert!(
                matches!(result, Err(MemoryError::Io(ref err)) if err.to_string().contains("被隔离")),
                "unexpected result: {result:?}"
            );
        }
        assert_eq!(game.state.pending_load.as_ref().unwrap().save_id, "slot");
        assert_eq!(fs::read(&state_path).unwrap(), before);
        drop(game);

        let recovered = GameMemory::open(dir.path()).unwrap();
        assert!(recovered.state.pending_load.is_none());
        assert!(recovered.recovery_report.is_some());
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
        let host_state = HostStateRef::new("host-slot-a", 7).digest("host-digest");
        game.save_game_with_host_state("slot", None, host_state.clone())
            .unwrap();
        game.begin_turn(20).unwrap();
        game.remember(
            RememberRequest::new("The bridge is destroyed", "world").doc_id("bridge_after"),
        )
        .unwrap();
        game.commit_turn().unwrap();
        let slot = game.state.saves.get("slot").unwrap().clone();
        let safety = game
            .save_game_internal(
                "__safety_recovery",
                Some("自动保护：恢复报告"),
                true,
                None,
                None,
            )
            .unwrap();

        // 模拟：恢复意图已写盘且 MemoryHub 已恢复到目标，但最终游戏快照写入前进程退出。
        game.state.pending_load = Some(PendingLoad {
            save_id: "slot".into(),
            safety_save_id: Some(safety.save_id.clone()),
            safety_checkpoint: Some(safety.checkpoint_id.clone()),
            requires_host_apply: false,
        });
        let snapshot = game.state.clone();
        game.write_state(&snapshot).unwrap();
        game.hub
            .restore_memory_checkpoint(
                &slot.info.checkpoint_id,
                crate::checkpoint::MemoryRestoreOptions::new().save_current(false),
            )
            .unwrap();
        drop(game);

        let mut game = GameMemory::open(dir.path()).unwrap();
        assert_eq!(game.info().turn, 1);
        assert_eq!(game.info().game_time, 10);
        assert_eq!(game.info().active_save_id.as_deref(), Some("slot"));
        assert!(game.state.pending_load.is_none());
        let recovered = game.take_recovery_report().unwrap();
        assert_eq!(recovered.save_id, "slot");
        assert_eq!(recovered.checkpoint_id, slot.info.checkpoint_id);
        assert_eq!(recovered.turn, 1);
        assert_eq!(recovered.game_time, 10);
        assert_eq!(
            recovered.safety_save_id.as_deref(),
            Some(safety.save_id.as_str())
        );
        assert_eq!(
            recovered.safety_checkpoint.as_deref(),
            Some(safety.checkpoint_id.as_str())
        );
        assert_eq!(recovered.host_state.as_ref(), Some(&host_state));
        assert!(game.take_recovery_report().is_none());
        let bundle = game
            .recall_for("alice", &RecallOptions::world("bridge"))
            .unwrap();
        assert_eq!(bundle.knowledge.len(), 1);
        assert_eq!(bundle.knowledge[0].doc_id, "bridge_before");

        // 旧 v0.7 写出的 pending_load 只有 save_id；缺省读取后安全槽字段为 None，
        // 仍可完成恢复并报告目标 host_state。
        game.state.pending_load = Some(PendingLoad {
            save_id: "slot".into(),
            safety_save_id: None,
            safety_checkpoint: None,
            requires_host_apply: false,
        });
        let snapshot = game.state.clone();
        game.write_state(&snapshot).unwrap();
        drop(game);
        let path = dir.path().join("game").join("state.json");
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let pending = state["pending_load"].as_object_mut().unwrap();
        assert!(pending.remove("safety_save_id").is_some());
        assert!(pending.remove("safety_checkpoint").is_some());
        std::fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
        let mut reopened = GameMemory::open(dir.path()).unwrap();
        let legacy_report = reopened.take_recovery_report().unwrap();
        assert_eq!(legacy_report.host_state.as_ref(), Some(&host_state));
        assert!(legacy_report.safety_save_id.is_none());
        assert!(legacy_report.safety_checkpoint.is_none());
    }

    #[test]
    fn interrupted_bundle_load_recovers_host_apply_intent_and_blocks_divergence() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        game.begin_turn(10).unwrap();
        game.remember(
            RememberRequest::new("The bridge is intact", "world").doc_id("bridge_before"),
        )
        .unwrap();
        game.commit_turn().unwrap();
        let payload = b"host state paired with the bridge".to_vec();
        let saved = game
            .save_game_bundle("slot", None, "host-slot", 3, &payload)
            .unwrap();
        let reference = saved.host_state.unwrap();
        game.begin_turn(20).unwrap();
        game.remember(
            RememberRequest::new("The bridge is destroyed", "world").doc_id("bridge_after"),
        )
        .unwrap();
        game.commit_turn().unwrap();
        let slot = game.state.saves.get("slot").unwrap().clone();

        // 模拟：原子包读档已写 requires_host_apply 意图并恢复 Hub，但最终游戏快照
        // 尚未提交时进程退出。open 必须同时收尾记忆快照与持久待宿主应用项。
        game.state.pending_load = Some(PendingLoad {
            save_id: "slot".into(),
            safety_save_id: None,
            safety_checkpoint: None,
            requires_host_apply: true,
        });
        let snapshot = game.state.clone();
        game.write_state(&snapshot).unwrap();
        game.hub
            .restore_memory_checkpoint(
                &slot.info.checkpoint_id,
                crate::checkpoint::MemoryRestoreOptions::new().save_current(false),
            )
            .unwrap();
        drop(game);

        let mut game = GameMemory::open(dir.path()).unwrap();
        assert!(game.state.pending_load.is_none());
        let recovered = game.take_recovery_report().unwrap();
        assert_eq!(recovered.save_id, "slot");
        assert_eq!(recovered.host_state.as_ref(), Some(&reference));
        assert_eq!(game.pending_host_apply(), Some(&reference));
        assert_eq!(
            game.pending_host_payload().unwrap(),
            Some((reference.clone(), payload))
        );
        assert!(matches!(
            game.save_game("blocked", None),
            Err(MemoryError::InvalidInput(_))
        ));
        let recalled = game
            .recall_for("alice", &RecallOptions::world("bridge"))
            .unwrap();
        assert_eq!(recalled.knowledge.len(), 1);
        assert_eq!(recalled.knowledge[0].doc_id, "bridge_before");
        game.acknowledge_host_applied().unwrap();
        assert!(game.pending_host_apply().is_none());
        assert!(game.pending_host_payload().unwrap().is_none());
        game.save_game("after_apply", None).unwrap();
    }

    #[test]
    fn commit_turn_rejects_projected_snapshot_that_would_not_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        game.begin_turn(10).unwrap();
        game.record_episode(EpisodeRequest::new(10, "old").episode_id("ev_old"))
            .unwrap();
        game.record_episode(EpisodeRequest::new(10, "live").episode_id("ev_live"))
            .unwrap();
        game.commit_turn().unwrap();
        game.begin_turn(20).unwrap();
        game.correct_episode(
            "ev_old",
            EpisodeRequest::new(20, "replacement").episode_id("ev_replacement"),
            "corrected",
        )
        .unwrap();
        game.commit_turn().unwrap();
        game.begin_turn(30).unwrap();
        game.observe(
            ObservationRequest::new("alice", "ev_live", ObservationChannel::Witnessed)
                .id("obs_valid"),
        )
        .unwrap();
        // 模拟：缓冲区后来被旧 writer / 损坏输入污染，使提交投影不再满足重开规则。
        game.state
            .pending
            .as_mut()
            .unwrap()
            .observation_upserts
            .get_mut("obs_valid")
            .unwrap()
            .episode_id = "ev_old".into();
        assert!(matches!(
            game.commit_turn(),
            Err(MemoryError::Corrupt(message))
                if message.contains("pending 提交后状态不合法")
        ));
        assert!(!game.state.pending.as_ref().unwrap().commit_started);
        game.state
            .pending
            .as_mut()
            .unwrap()
            .observation_upserts
            .get_mut("obs_valid")
            .unwrap()
            .episode_id = "ev_live".into();
        game.commit_turn().unwrap();
        drop(game);
        GameMemory::open(dir.path()).unwrap();
    }

    #[test]
    fn game_state_budget_rejects_oversized_write_without_buffering() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        game.begin_turn(10).unwrap();
        let oversized = "x".repeat(MAX_GAME_STATE_BYTES + 1);
        assert!(matches!(
            game.remember(RememberRequest::new(oversized, "world").doc_id("too_big")),
            Err(MemoryError::InvalidInput(message)) if message.contains("超过上限")
        ));
        assert!(game.state.pending.as_ref().unwrap().memory_ops.is_empty());
        assert!(game.hub.get_knowledge("too_big").is_none());
        game.discard_turn().unwrap();
        drop(game);
        let reopened = GameMemory::open(dir.path()).unwrap();
        assert!(reopened.hub.get_knowledge("too_big").is_none());
    }

    #[test]
    fn pending_mutation_budget_rejects_malformed_oversized_buffer() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        game.begin_turn(10).unwrap();
        game.remember(RememberRequest::new("small", "world").doc_id("one"))
            .unwrap();
        let mut projected = game.state.clone();
        let pending = projected.pending.as_mut().unwrap();
        let first = pending.memory_ops[0].clone();
        pending.memory_ops = vec![first; MAX_PENDING_GAME_MUTATIONS + 1];
        assert!(matches!(
            game.write_state(&projected),
            Err(MemoryError::InvalidInput(message)) if message.contains("变化条目数")
        ));
        assert_eq!(game.state.pending.as_ref().unwrap().memory_ops.len(), 1);
    }

    #[test]
    fn trigger_batch_restores_memory_when_final_budget_write_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        game.begin_turn(1).unwrap();
        game.remember(RememberRequest::new("shared budget secret", "world").doc_id("budget_doc"))
            .unwrap();
        game.commit_turn().unwrap();
        game.begin_turn(10).unwrap();
        let mut nearly_full = game.state.clone();
        nearly_full.pending.as_mut().unwrap().trigger_receipts = (0..MAX_PENDING_GAME_MUTATIONS)
            .map(|index| {
                let id = format!("synthetic_{index}");
                (
                    id.clone(),
                    TriggerReceipt {
                        trigger_id: id,
                        actor_id: "alice".into(),
                        request_sha256: "synthetic".into(),
                        recalled_turn: 1,
                        recalled_game_time: 1,
                    },
                )
            })
            .collect();
        game.write_state_unchecked(&nearly_full).unwrap();
        game.state = nearly_full;
        let before_disk = fs::read(&game.state_path).unwrap();
        let request = TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
            .cue("shared budget secret")
            .id("overflow_trigger")
            .options(RecallOptions::new("shared budget secret"));
        assert!(matches!(
            game.trigger_recalls(vec![request]),
            Err(MemoryError::InvalidInput(message)) if message.contains("变化条目数")
        ));
        assert_eq!(fs::read(&game.state_path).unwrap(), before_disk);
        let pending = game.state.pending.as_ref().unwrap();
        assert!(!pending.trigger_receipts.contains_key("overflow_trigger"));
        assert!(!pending
            .usage_upserts
            .keys()
            .any(|key| key.contains("budget_doc")));
    }

    #[test]
    fn observe_batch_restores_memory_when_final_budget_write_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        game.begin_turn(1).unwrap();
        game.record_episode(EpisodeRequest::new(1, "seed event").episode_id("evt_seed"))
            .unwrap();
        game.record_episode(EpisodeRequest::new(1, "target event").episode_id("evt_target"))
            .unwrap();
        let template = game
            .observe(ObservationRequest::new(
                "alice",
                "evt_seed",
                ObservationChannel::Witnessed,
            ))
            .unwrap();
        let mut nearly_full = game.state.clone();
        // 两次 record_episode + 1022 条观察恰好达到上限；只再加一条观察就越界。
        nearly_full.pending.as_mut().unwrap().observation_upserts = (0..MAX_PENDING_GAME_MUTATIONS
            - 2)
            .map(|index| {
                let mut observation = template.clone();
                let id = format!("synthetic_obs_{index}");
                observation.observation_id = id.clone();
                (id, observation)
            })
            .collect();
        assert_eq!(
            pending_mutation_count(&nearly_full),
            MAX_PENDING_GAME_MUTATIONS
        );
        game.write_state_unchecked(&nearly_full).unwrap();
        game.state = nearly_full;
        let before_disk = fs::read(&game.state_path).unwrap();
        let request = ObservationRequest::new("alice", "evt_target", ObservationChannel::Witnessed)
            .id("overflow_observation");
        assert!(matches!(
            game.observe_many(vec![request]),
            Err(MemoryError::InvalidInput(message)) if message.contains("变化条目数")
        ));
        assert_eq!(fs::read(&game.state_path).unwrap(), before_disk);
        assert!(!game
            .state
            .pending
            .as_ref()
            .unwrap()
            .observation_upserts
            .contains_key("overflow_observation"));
    }

    #[test]
    fn feedback_rejects_unfinished_load_even_before_looking_up_usage() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.state.pending_load = Some(PendingLoad {
            save_id: "unfinished".into(),
            safety_save_id: None,
            safety_checkpoint: None,
            requires_host_apply: false,
        });
        assert!(matches!(
            game.record_memory_feedback(
                "alice",
                RecallSource::Knowledge,
                "anything",
                MemoryFeedback::Used
            ),
            Err(MemoryError::Corrupt(message)) if message.contains("未完成的读档恢复")
        ));
        assert!(game.state.pending_load.is_some());
        assert!(game.state.current.memory_usage.is_empty());
    }

    #[test]
    fn legacy_oversized_pending_opens_and_can_still_discard_but_not_grow() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        game.begin_turn(10).unwrap();
        let mut legacy = game.state.clone();
        legacy.version = 3;
        legacy.pending.as_mut().unwrap().memory_ops = (0..=MAX_PENDING_GAME_MUTATIONS)
            .map(|index| PendingMemoryOp::Remember {
                request: Box::new(
                    RememberRequest::new("legacy small item", "world")
                        .doc_id(format!("legacy_{index}")),
                ),
            })
            .collect();
        game.write_state_unchecked(&legacy).unwrap();
        drop(game);

        let mut reopened = GameMemory::open(dir.path()).unwrap();
        assert_eq!(reopened.state.version, GAME_VERSION);
        assert_eq!(
            reopened.state.pending.as_ref().unwrap().memory_ops.len(),
            MAX_PENDING_GAME_MUTATIONS + 1
        );
        assert!(matches!(
            reopened.remember(RememberRequest::new("one more", "world").doc_id("one_more")),
            Err(MemoryError::InvalidInput(message)) if message.contains("超过上限")
        ));
        reopened.discard_turn().unwrap();
        assert_eq!(reopened.pending_mutation_limit, MAX_PENDING_GAME_MUTATIONS);
        assert!(reopened.state_write_limit >= MAX_GAME_STATE_BYTES);
        assert!(reopened.state_write_limit < 2 * MAX_GAME_STATE_BYTES);
        drop(reopened);
        let final_game = GameMemory::open(dir.path()).unwrap();
        assert!(final_game.state.pending.is_none());
        assert!(final_game.hub.get_knowledge("legacy_0").is_none());
    }

    #[test]
    fn effective_relationship_prefers_upsert_over_same_key_delete_like_commit() {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        game.register_actor("bob", "Bob").unwrap();
        game.begin_turn(1).unwrap();
        game.set_relationship(RelationshipRequest::new("alice", "bob").trust(0.8))
            .unwrap();
        let key = "alice\nbob";
        // 防御旧数据或内部损坏留下同 key 的 delete + upsert：读取视图必须像 overlay
        // 和 commit 投影一样让 upsert 生效，而不是先看 delete 就返回 None。
        game.state
            .pending
            .as_mut()
            .unwrap()
            .relationship_deletes
            .insert(key.to_string());
        let pending = game.pending_turn().unwrap().clone();
        assert_eq!(
            game.effective_relationship(&pending, key)
                .expect("upsert 应覆盖同 key delete")
                .attitude
                .trust,
            0.8
        );
    }
}
