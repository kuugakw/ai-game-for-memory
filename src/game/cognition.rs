//! 角色认知、触发召回、叙事摘要、使用强度与幂等事件入口。

use super::overlay;
use super::*;
use crate::episode::Episode;

struct NormalizedSummary {
    title: String,
    summary: String,
    scope: String,
    episode_ids: Vec<String>,
    tags: Vec<String>,
    visible_to: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StateWriteMode {
    Immediate,
    Deferred,
}

impl GameMemory {
    pub(super) fn effective_episode_scope(&self, episode_id: &str) -> Option<String> {
        if let Some(pending) = &self.state.pending {
            for operation in pending.memory_ops.iter().rev() {
                if let PendingMemoryOp::RecordEpisode { request } = operation {
                    if request.episode_id.as_deref() == Some(episode_id) {
                        return Some(request.scope.trim().to_string());
                    }
                }
            }
        }
        self.hub
            .get_episode(episode_id)
            .map(|episode| episode.scope.clone())
    }
}

/// 同一个角色 / 事件在旧状态里若有多条 Active 观察，按固定优先级选一条：
/// 渠道（亲历 > 读到 > 听说 > 推断）、置信度、获知时间、ID。新 API 不再允许新增重复项。
pub(super) fn best_observation<'a>(
    observations: &'a BTreeMap<String, Observation>,
    actor_id: &str,
    episode_id: &str,
) -> Option<&'a Observation> {
    observations
        .values()
        .filter(|observation| {
            observation.actor_id == actor_id
                && observation.episode_id == episode_id
                && observation.status == ObservationStatus::Active
                && observation_chain_is_active(observations, &observation.observation_id)
        })
        .max_by(|left, right| {
            left.channel
                .precedence()
                .cmp(&right.channel.precedence())
                .then_with(|| left.confidence.total_cmp(&right.confidence))
                .then_with(|| left.learned_at.cmp(&right.learned_at))
                .then_with(|| left.observation_id.cmp(&right.observation_id))
        })
}

/// 召回 / 摘要证据可见性必须 fail-closed：观察自身 Active 还不够，派生的整条
/// 祖先链也必须存在且仍为 Active。旧状态或损坏状态可能留下断链的 Active 后代，
/// 审计会提示并可用幂等 retract 修复，但在修复前绝不能把它当作有效知情。
fn observation_chain_is_active(
    observations: &BTreeMap<String, Observation>,
    observation_id: &str,
) -> bool {
    let mut current = Some(observation_id);
    let mut visited = BTreeSet::new();
    while let Some(id) = current {
        if !visited.insert(id) {
            return false;
        }
        let Some(observation) = observations.get(id) else {
            return false;
        };
        if observation.status != ObservationStatus::Active {
            return false;
        }
        current = observation.derived_from_observation_id.as_deref();
    }
    true
}

fn source_code(source: RecallSource) -> &'static str {
    match source {
        RecallSource::Knowledge => "k",
        RecallSource::Episode => "e",
        RecallSource::Commitment => "c",
        RecallSource::Relationship => "r",
        RecallSource::Summary => "s",
    }
}

/// 角色 × 记忆类型 × 记忆 ID 的无歧义稳定键。
pub(super) fn usage_key(actor_id: &str, source: RecallSource, memory_id: &str) -> String {
    format!(
        "{}:{}:{}:{}",
        source_code(source),
        actor_id.len(),
        actor_id,
        memory_id
    )
}

impl GameMemory {
    pub(super) fn effective_turn(&self) -> u64 {
        self.state
            .pending
            .as_ref()
            .map_or(self.state.current.turn, |pending| pending.turn_id)
    }

    pub(super) fn effective_game_time(&self) -> i64 {
        self.state
            .pending
            .as_ref()
            .map_or(self.state.current.game_time, |pending| pending.game_time)
    }

    pub(super) fn effective_commitments(&self) -> BTreeMap<String, Commitment> {
        overlay::overlay(
            &self.state.current.commitments,
            self.state
                .pending
                .as_ref()
                .map(|pending| &pending.commitment_upserts),
        )
    }

    pub(super) fn effective_episode_corrections(&self) -> BTreeMap<String, EpisodeCorrection> {
        overlay::overlay(
            &self.state.current.episode_corrections,
            self.state
                .pending
                .as_ref()
                .map(|pending| &pending.episode_corrections),
        )
    }

    pub(super) fn effective_observations(&self) -> BTreeMap<String, Observation> {
        overlay::overlay(
            &self.state.current.observations,
            self.state
                .pending
                .as_ref()
                .map(|pending| &pending.observation_upserts),
        )
    }

    pub(super) fn effective_summaries(&self) -> BTreeMap<String, StorySummary> {
        overlay::overlay(
            &self.state.current.summaries,
            self.state
                .pending
                .as_ref()
                .map(|pending| &pending.summary_upserts),
        )
    }

    pub(super) fn effective_receipts(&self) -> BTreeMap<String, EventReceipt> {
        overlay::overlay(
            &self.state.current.event_receipts,
            self.state
                .pending
                .as_ref()
                .map(|pending| &pending.event_receipts),
        )
    }

    /// 召回只需要一个角色自己的使用强度；避免随在线角色数克隆整张全局表。
    pub(super) fn effective_usage_for_actor(
        &self,
        actor_id: &str,
    ) -> BTreeMap<String, MemoryUsage> {
        overlay::overlay_if(
            &self.state.current.memory_usage,
            self.state
                .pending
                .as_ref()
                .map(|pending| &pending.usage_upserts),
            |item| item.actor_id == actor_id,
        )
    }

    /// 只看该角色的遗忘集合；pending delete / upsert 的顺序与全局视图一致。
    pub(super) fn effective_suppressions_for_actor(
        &self,
        actor_id: &str,
    ) -> BTreeMap<String, ActorMemorySuppression> {
        let pending = self.state.pending.as_ref();
        overlay::overlay_with_deletes_if(
            &self.state.current.actor_suppressions,
            pending.map(|turn| &turn.actor_suppression_deletes),
            pending.map(|turn| &turn.actor_suppressions),
            |item| item.actor_id == actor_id,
        )
    }

    /// 该角色发出的关系才参与 Character 召回；不克隆其他人的成对关系。
    pub(super) fn effective_outgoing_relationships_for_actor(
        &self,
        actor_id: &str,
    ) -> Vec<Relationship> {
        let pending = self.state.pending.as_ref();
        overlay::overlay_with_deletes_if(
            &self.state.current.relationships,
            pending.map(|turn| &turn.relationship_deletes),
            pending.map(|turn| &turn.relationship_upserts),
            |item| item.from == actor_id,
        )
        .into_values()
        .collect()
    }

    /// 只构造一个角色可见的观察闭包：自己的观察 + 这些观察转述链的祖先。
    /// 祖先可能是别的角色，所以不能只按 actor_id 过滤；但无关角色的观察不克隆。
    pub(super) fn effective_observations_for_actor(
        &self,
        actor_id: &str,
    ) -> BTreeMap<String, Observation> {
        let mut selected = overlay::overlay_if(
            &self.state.current.observations,
            self.state
                .pending
                .as_ref()
                .map(|pending| &pending.observation_upserts),
            |item| item.actor_id == actor_id,
        );
        let mut to_visit: Vec<String> = selected.keys().cloned().collect();
        while let Some(id) = to_visit.pop() {
            let parent = selected
                .get(&id)
                .and_then(|observation| observation.derived_from_observation_id.clone());
            let Some(parent_id) = parent else {
                continue;
            };
            if selected.contains_key(&parent_id) {
                continue;
            }
            let found = self
                .state
                .pending
                .as_ref()
                .and_then(|pending| pending.observation_upserts.get(&parent_id))
                .or_else(|| self.state.current.observations.get(&parent_id));
            if let Some(observation) = found {
                selected.insert(parent_id.clone(), observation.clone());
                to_visit.push(parent_id);
            }
        }
        selected
    }

    /// Character 承诺的候选集合；只保留该角色能作为当事人或知情人看到的项。
    pub(super) fn effective_commitments_for_actor(
        &self,
        actor_id: &str,
        character_mode: bool,
    ) -> Vec<Commitment> {
        let actor = self.state.current.actors.get(actor_id);
        let visible = |commitment: &Commitment| {
            if character_mode {
                commitment.owner == actor_id
                    || commitment.counterparty.as_deref() == Some(actor_id)
                    || commitment.known_to.iter().any(|id| id == actor_id)
            } else {
                actor.is_some_and(|actor| Self::actor_has_scope(actor, &commitment.scope))
            }
        };
        overlay::overlay_if(
            &self.state.current.commitments,
            self.state
                .pending
                .as_ref()
                .map(|pending| &pending.commitment_upserts),
            visible,
        )
        .into_values()
        .collect()
    }

    /// 摘要候选按读者过滤后再克隆；pending 更新可能加入或移出可见集合。
    pub(super) fn effective_summaries_for_actor(
        &self,
        actor: &ActorProfile,
        character_mode: bool,
    ) -> Vec<StorySummary> {
        let visible = |summary: &StorySummary| {
            Self::actor_has_scope(actor, &summary.scope)
                && (!character_mode || summary.visible_to.iter().any(|id| id == &actor.actor_id))
        };
        overlay::overlay_if(
            &self.state.current.summaries,
            self.state
                .pending
                .as_ref()
                .map(|pending| &pending.summary_upserts),
            visible,
        )
        .into_values()
        .collect()
    }

    /// 同一 Episode 的有效因果序号，供召回同分时排序；不克隆全部回执。
    pub(super) fn effective_episode_sequences(&self) -> HashMap<String, u64> {
        // 回执只读序号，故意保留引用而不是复用按值克隆的 overlay，避免复制 payload hash 等字段。
        let mut effective: BTreeMap<&str, &EventReceipt> = self
            .state
            .current
            .event_receipts
            .iter()
            .map(|(key, receipt)| (key.as_str(), receipt))
            .collect();
        if let Some(pending) = &self.state.pending {
            for (key, receipt) in &pending.event_receipts {
                effective.insert(key, receipt);
            }
        }
        let mut sequences = HashMap::new();
        for receipt in effective.values() {
            if let Some(sequence) = receipt.sequence {
                sequences
                    .entry(receipt.episode_id.clone())
                    .and_modify(|old: &mut u64| *old = (*old).max(sequence))
                    .or_insert(sequence);
            }
        }
        sequences
    }

    pub(super) fn effective_trigger_receipt(&self, trigger_id: &str) -> Option<&TriggerReceipt> {
        self.state
            .pending
            .as_ref()
            .and_then(|pending| pending.trigger_receipts.get(trigger_id))
            .or_else(|| self.state.current.trigger_receipts.get(trigger_id))
    }

    pub(super) fn episode_is_corrected(&self, episode_id: &str) -> bool {
        self.state
            .current
            .episode_corrections
            .contains_key(episode_id)
            || self
                .state
                .pending
                .as_ref()
                .is_some_and(|pending| pending.episode_corrections.contains_key(episode_id))
    }

    pub(super) fn usage_strength(
        usage: &BTreeMap<String, MemoryUsage>,
        actor_id: &str,
        source: RecallSource,
        memory_id: &str,
        current_turn: u64,
    ) -> f32 {
        usage
            .get(&usage_key(actor_id, source, memory_id))
            .map_or(0.0, |entry| entry.strength(current_turn))
    }

    pub(super) fn usage_boost(
        usage: &BTreeMap<String, MemoryUsage>,
        actor_id: &str,
        source: RecallSource,
        memory_id: &str,
        current_turn: u64,
    ) -> f64 {
        1.0 + 0.08
            * f64::from(Self::usage_strength(
                usage,
                actor_id,
                source,
                memory_id,
                current_turn,
            ))
    }

    pub(super) fn pending_or_hub_episode_fact(&self, episode_id: &str) -> Option<(String, i64)> {
        if let Some(pending) = &self.state.pending {
            for operation in pending.memory_ops.iter().rev() {
                if let PendingMemoryOp::RecordEpisode { request } = operation {
                    if request.episode_id.as_deref() == Some(episode_id) {
                        return Some((request.scope.clone(), request.game_time));
                    }
                }
            }
        }
        self.hub
            .get_episode(episode_id)
            .map(|episode| (episode.scope.clone(), episode.game_time))
    }

    pub(super) fn require_pending_episode(&self, episode_id: &str) -> Result<(String, i64)> {
        self.pending_or_hub_episode_fact(episode_id).ok_or_else(|| {
            MemoryError::NotFound(format!(
                "Episode `{episode_id}` 不存在，也不是本回合已缓冲的事件"
            ))
        })
    }

    // ------------------------------------------------------------------
    // 角色观察 / 认知层
    // ------------------------------------------------------------------

    /// 缓冲一条角色观察；不复制 Episode，只记录该角色何时、通过谁 / 什么渠道知道它。
    ///
    /// 可观察底层已提交事件，也可观察本回合更早缓冲的 Episode。显式 ID 重复会拒绝；
    /// 想纠正同一认知请先 `retract_observation` 再新建观察。
    pub fn observe(&mut self, request: ObservationRequest) -> Result<Observation> {
        self.observe_inner(request, StateWriteMode::Immediate)
    }

    /// 批量记录观察；整批只写盘一次。任一项失败会恢复整批前状态，不留下 Half world。
    pub fn observe_many(&mut self, requests: Vec<ObservationRequest>) -> Result<Vec<Observation>> {
        self.run_state_batch("observe_many", requests.into_iter(), |game, request| {
            game.observe_inner(request, StateWriteMode::Deferred)
        })
    }

    /// 两个批量入口共用的事务编排：回调只能在内存中调用相应的 inner 方法；
    /// 成功后只写盘一次，任何一项失败都恢复到批前快照。
    fn run_state_batch<I, T>(
        &mut self,
        operation: &str,
        requests: I,
        mut apply: impl FnMut(&mut Self, I::Item) -> Result<T>,
    ) -> Result<Vec<T>>
    where
        I: ExactSizeIterator,
    {
        let request_count = requests.len();
        self.ensure_no_pending_load()?;
        self.ensure_host_payload_applied()?;
        if request_count > MAX_GAME_BATCH_REQUESTS {
            return Err(MemoryError::InvalidInput(format!(
                "{operation} 单批最多 {MAX_GAME_BATCH_REQUESTS} 个请求"
            )));
        }
        if request_count == 0 {
            return Ok(Vec::new());
        }
        let original = self.state.clone();
        let mut results = Vec::with_capacity(request_count);
        for request in requests {
            match apply(self, request) {
                Ok(value) => results.push(value),
                Err(err) => {
                    self.state = original;
                    return Err(err);
                }
            }
        }
        // 把批前快照放回 self.state，同时拿出批后状态单独写；只需保留一份回滚快照。
        // 写失败时 self.state 已经是批前状态，不需要再次克隆或恢复。
        let completed = std::mem::replace(&mut self.state, original);
        self.write_state(&completed)?;
        self.state = completed;
        Ok(results)
    }

    fn observe_inner(
        &mut self,
        request: ObservationRequest,
        write_mode: StateWriteMode,
    ) -> Result<Observation> {
        let pending = self.pending_turn_for_mutation()?;
        let turn = pending.turn_id;
        let now = pending.game_time;
        let actor_id = request.actor_id.trim().to_string();
        if actor_id.is_empty() || !self.state.current.actors.contains_key(&actor_id) {
            return Err(MemoryError::NotFound(format!(
                "观察者角色 `{actor_id}` 不存在"
            )));
        }
        let episode_id = request.episode_id.trim().to_string();
        if episode_id.is_empty() {
            return Err(MemoryError::InvalidInput(
                "观察引用的 episode_id 必须为非空字符串".into(),
            ));
        }
        if self
            .effective_observations_for_actor(&actor_id)
            .values()
            .any(|observation| {
                observation.actor_id == actor_id
                    && observation.episode_id == episode_id
                    && observation.status == ObservationStatus::Active
            })
        {
            return Err(MemoryError::InvalidInput(format!(
                "角色 `{actor_id}` 已有事件 `{episode_id}` 的 Active 观察；多个来源请合并进 source_note，或先撤回后重新观察"
            )));
        }
        let (_, episode_game_time) = self.require_pending_episode(&episode_id)?;
        if self.episode_is_corrected(&episode_id) {
            return Err(MemoryError::InvalidInput(format!(
                "Episode `{episode_id}` 已撤回 / 更正，不能重新观察旧内容"
            )));
        }
        let learned_at = request.learned_at.unwrap_or(now);
        if learned_at > now {
            return Err(MemoryError::InvalidInput(
                "观察 learned_at 不能晚于当前回合游戏时间".into(),
            ));
        }
        if learned_at < episode_game_time {
            return Err(MemoryError::InvalidInput(
                "观察 learned_at 不能早于事件发生时间".into(),
            ));
        }
        if !(request.confidence.is_finite() && (0.0..=1.0).contains(&request.confidence)) {
            return Err(MemoryError::InvalidInput(
                "观察 confidence 必须是 [0,1] 内的有限数字".into(),
            ));
        }
        let source_actor_id = match request.source_actor_id.as_deref().map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "观察 source_actor_id 不能为空字符串".into(),
                ));
            }
            Some(source) => {
                if !self.state.current.actors.contains_key(source) {
                    return Err(MemoryError::NotFound(format!(
                        "观察来源角色 `{source}` 不存在"
                    )));
                }
                if source == actor_id {
                    return Err(MemoryError::InvalidInput(
                        "观察来源角色不能是观察者自身；亲历 / 推断请留空来源角色".into(),
                    ));
                }
                Some(source.to_string())
            }
            None => None,
        };
        let source_note = match request.source_note.as_deref().map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "观察 source_note 不能为空字符串".into(),
                ));
            }
            Some(note) => Some(note.to_string()),
            None => None,
        };
        let observation_id = match request.observation_id.as_deref().map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "observation_id 不能为空字符串".into(),
                ));
            }
            Some(id) => {
                if self.state.current.observations.contains_key(id)
                    || pending.observation_upserts.contains_key(id)
                {
                    return Err(MemoryError::InvalidInput(format!(
                        "观察 `{id}` 已存在；纠正请先撤回再新建"
                    )));
                }
                id.to_string()
            }
            None => {
                let current = &self.state.current.observations;
                let buffered = &pending.observation_upserts;
                self.next_auto_id("ob", "observation", |candidate| {
                    current.contains_key(candidate) || buffered.contains_key(candidate)
                })
            }
        };
        let observation = Observation {
            observation_id: observation_id.clone(),
            actor_id: actor_id.clone(),
            episode_id,
            channel: request.channel,
            source_actor_id,
            source_note,
            confidence: request.confidence,
            learned_at,
            status: ObservationStatus::Active,
            created_turn: turn,
            updated_turn: turn,
            retracted_turn: None,
            retraction_reason: None,
            derived_from_observation_id: None,
            hop_count: 0,
            origin_actor_id: Some(actor_id),
        };
        if write_mode == StateWriteMode::Deferred {
            self.state
                .pending
                .as_mut()
                .expect("已确认打开回合")
                .observation_upserts
                .insert(observation_id, observation.clone());
        } else {
            let mut next = self.state.clone();
            next.pending
                .as_mut()
                .expect("已确认打开回合")
                .observation_upserts
                .insert(observation_id, observation.clone());
            self.write_state(&next)?;
            self.state = next;
        }
        Ok(observation)
    }

    /// 从一条 Active 观察向另一角色转述 / 传播事件，记录转述链、根源与手数。
    ///
    /// 默认渠道 Heard、置信度每多一手乘 0.8；说话者由 source observation 的 actor 推出。
    /// 转述和直接观察一样受同一角色 / 事件唯一 Active 观察约束，并随回合缓冲。
    pub fn retell_observation(&mut self, request: RetellObservationRequest) -> Result<Observation> {
        let pending = self.pending_turn_for_mutation()?;
        let turn = pending.turn_id;
        let now = pending.game_time;
        let source_id = request.source_observation_id.trim();
        let listener_id = request.listener_actor_id.trim();
        if source_id.is_empty() || listener_id.is_empty() {
            return Err(MemoryError::InvalidInput(
                "转述 source_observation_id / listener_actor_id 必须为非空字符串".into(),
            ));
        }
        let observations = self.effective_observations();
        let source = observations
            .get(source_id)
            .ok_or_else(|| MemoryError::NotFound(format!("来源观察 `{source_id}` 不存在")))?;
        if source.status != ObservationStatus::Active {
            return Err(MemoryError::InvalidInput(format!(
                "来源观察 `{source_id}` 已撤回，不能继续转述"
            )));
        }
        let mut ancestor_id = source.derived_from_observation_id.clone();
        let mut visited = BTreeSet::new();
        while let Some(parent_id) = ancestor_id {
            if !visited.insert(parent_id.clone()) {
                return Err(MemoryError::Corrupt(format!(
                    "观察转述链存在环：`{parent_id}`"
                )));
            }
            let parent = observations.get(&parent_id).ok_or_else(|| {
                MemoryError::Corrupt(format!(
                    "来源观察 `{source_id}` 的祖先 `{parent_id}` 不存在"
                ))
            })?;
            if parent.status != ObservationStatus::Active {
                return Err(MemoryError::InvalidInput(format!(
                    "来源观察 `{source_id}` 的祖先 `{parent_id}` 已撤回，不能继续转述"
                )));
            }
            ancestor_id = parent.derived_from_observation_id.clone();
        }
        if !self.state.current.actors.contains_key(listener_id) {
            return Err(MemoryError::NotFound(format!(
                "听者角色 `{listener_id}` 不存在"
            )));
        }
        let speaker_id = source.actor_id.clone();
        if speaker_id == listener_id {
            return Err(MemoryError::InvalidInput(
                "不能把一条观察转述给它的原持有者；多来源请合并 source_note".into(),
            ));
        }
        let episode_id = source.episode_id.clone();
        if self
            .effective_episode_corrections()
            .contains_key(&episode_id)
        {
            return Err(MemoryError::InvalidInput(format!(
                "Episode `{episode_id}` 已撤回 / 更正，不能继续转述旧内容"
            )));
        }
        if observations.values().any(|item| {
            item.actor_id == listener_id
                && item.episode_id == episode_id
                && item.status == ObservationStatus::Active
        }) {
            return Err(MemoryError::InvalidInput(format!(
                "角色 `{listener_id}` 已有事件 `{episode_id}` 的 Active 观察；不要重复转述"
            )));
        }
        if source.hop_count == u8::MAX {
            return Err(MemoryError::InvalidInput(
                "观察转述链已达到 255 手上限".into(),
            ));
        }
        let confidence = match request.confidence {
            Some(value) if value.is_finite() && (0.0..=1.0).contains(&value) => value,
            Some(_) => {
                return Err(MemoryError::InvalidInput(
                    "转述 confidence 必须是 [0,1] 内的有限数字".into(),
                ));
            }
            None => (source.confidence * 0.8).clamp(0.0, 1.0),
        };
        let source_note = match request.source_note.as_deref().map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "转述 source_note 不能为空字符串；不提供请传 None".into(),
                ));
            }
            Some(note) => Some(note.to_string()),
            None => None,
        };
        let observation_id = match request.observation_id.as_deref().map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "observation_id 不能为空字符串".into(),
                ));
            }
            Some(id) => {
                if self.state.current.observations.contains_key(id)
                    || pending.observation_upserts.contains_key(id)
                {
                    return Err(MemoryError::InvalidInput(format!(
                        "观察 `{id}` 已存在；纠正请先撤回再新建"
                    )));
                }
                id.to_string()
            }
            None => {
                let current = &self.state.current.observations;
                let buffered = &pending.observation_upserts;
                self.next_auto_id("ob", "observation", |candidate| {
                    current.contains_key(candidate) || buffered.contains_key(candidate)
                })
            }
        };
        let observation = Observation {
            observation_id: observation_id.clone(),
            actor_id: listener_id.to_string(),
            episode_id,
            channel: request.channel,
            source_actor_id: Some(speaker_id.clone()),
            source_note,
            confidence,
            learned_at: now,
            status: ObservationStatus::Active,
            created_turn: turn,
            updated_turn: turn,
            retracted_turn: None,
            retraction_reason: None,
            derived_from_observation_id: Some(source_id.to_string()),
            hop_count: source.hop_count.saturating_add(1),
            origin_actor_id: source.origin_actor_id.clone().or(Some(speaker_id)),
        };
        let mut next = self.state.clone();
        next.pending
            .as_mut()
            .expect("已确认打开回合")
            .observation_upserts
            .insert(observation_id, observation.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(observation)
    }

    /// 追溯一条观察的转述链，按“最初观察 → … → 当前观察”返回。
    pub fn observation_chain(&self, observation_id: &str) -> Result<Vec<Observation>> {
        let observations = self.effective_observations();
        let mut chain = Vec::new();
        let mut visited = BTreeSet::new();
        let mut current_id = observation_id.trim().to_string();
        loop {
            let observation = observations
                .get(&current_id)
                .ok_or_else(|| MemoryError::NotFound(format!("来源观察 `{current_id}` 不存在")))?;
            if !visited.insert(current_id.clone()) {
                return Err(MemoryError::Corrupt(format!(
                    "观察转述链存在环：`{current_id}`"
                )));
            }
            chain.push(observation.clone());
            match &observation.derived_from_observation_id {
                Some(parent) => current_id = parent.clone(),
                None => break,
            }
        }
        chain.reverse();
        Ok(chain)
    }

    /// 撤回一条观察：默认召回不再使用，但记录仍保留；重复撤回幂等。
    pub fn retract_observation(
        &mut self,
        observation_id: &str,
        reason: Option<&str>,
    ) -> Result<Observation> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let id = observation_id.trim();
        let observations = self.effective_observations();
        let observation = observations
            .get(id)
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("观察 `{id}` 不存在")))?;
        // 先找出所有仍 Active 的传递后代；即使根早已撤回，也允许幂等调用修复旧数据里
        // 遗留的 Active 子观察。
        let mut family = BTreeSet::from([id.to_string()]);
        loop {
            let added: Vec<String> = observations
                .values()
                .filter(|item| {
                    !family.contains(&item.observation_id)
                        && item
                            .derived_from_observation_id
                            .as_ref()
                            .is_some_and(|parent| family.contains(parent))
                })
                .map(|item| item.observation_id.clone())
                .collect();
            if added.is_empty() {
                break;
            }
            family.extend(added);
        }
        let mut to_retract: BTreeSet<String> = family
            .into_iter()
            .filter(|candidate| {
                observations
                    .get(candidate)
                    .is_some_and(|item| item.status == ObservationStatus::Active)
            })
            .collect();
        if to_retract.is_empty() {
            return Ok(observation);
        }
        // 已撤回的根保持原原因；幂等重试传入的新 reason 不会覆盖已记录的历史，
        // 后代修复说明也沿用原原因，避免根与后代的来源描述不一致。
        let already_retracted = observation.status == ObservationStatus::Retracted;
        let reason = if already_retracted {
            None
        } else {
            match reason.map(str::trim) {
                Some("") => {
                    return Err(MemoryError::InvalidInput(
                        "撤回原因不能是空字符串；不提供请传 None".into(),
                    ));
                }
                value => value.map(str::to_string),
            }
        };
        let target_reason = reason.or_else(|| observation.retraction_reason.clone());
        let mut retracted_target = observation.clone();
        let mut next = self.state.clone();
        let next_pending = next.pending.as_mut().expect("已确认打开回合");
        for candidate in std::mem::take(&mut to_retract) {
            let mut item = observations[&candidate].clone();
            item.status = ObservationStatus::Retracted;
            item.updated_turn = pending.turn_id;
            item.retracted_turn = Some(pending.turn_id);
            item.retraction_reason = if candidate == id {
                target_reason.clone()
            } else {
                Some(match &target_reason {
                    Some(root_reason) => {
                        format!("来源观察 `{id}` 已撤回：{root_reason}")
                    }
                    None => format!("来源观察 `{id}` 已撤回"),
                })
            };
            if candidate == id {
                retracted_target = item.clone();
            }
            next_pending.observation_upserts.insert(candidate, item);
        }
        self.write_state(&next)?;
        self.state = next;
        Ok(retracted_target)
    }

    /// 已提交观察列表；可按角色过滤，默认跳过已撤回。
    pub fn observations(
        &self,
        actor_id: Option<&str>,
        include_retracted: bool,
    ) -> Vec<Observation> {
        self.state
            .current
            .observations
            .values()
            .filter(|observation| {
                actor_id.is_none_or(|wanted| observation.actor_id == wanted.trim())
                    && (include_retracted || observation.status == ObservationStatus::Active)
            })
            .cloned()
            .collect()
    }

    /// 按 ID 读取已提交观察。
    pub fn get_observation(&self, observation_id: &str) -> Option<&Observation> {
        self.state.current.observations.get(observation_id.trim())
    }

    // ------------------------------------------------------------------
    // Episode 的事实性撤回 / 更正与摘要级联
    // ------------------------------------------------------------------

    fn cascade_summary_invalidation(
        &self,
        next: &mut GameStateFile,
        episode_id: &str,
        reason: &str,
        turn: u64,
        now: i64,
    ) {
        let mut affected = self.effective_summaries();
        let pending = next.pending.as_mut().expect("已确认打开回合");
        affected.extend(pending.summary_upserts.clone());
        for summary in affected.values_mut() {
            if summary.status == StorySummaryStatus::Active
                && summary.episode_ids.iter().any(|id| id == episode_id)
            {
                let previous = self
                    .effective_summary_history(&summary.summary_id)
                    .is_empty()
                    .then(|| summary.clone());
                summary.status = StorySummaryStatus::Invalidated;
                summary.invalidation_reason = Some(format!(
                    "证据 Episode `{episode_id}` 已撤回 / 更正：{reason}"
                ));
                summary.superseded_by = None;
                summary.updated_turn = turn;
                summary.updated_game_time = now;
                pending
                    .summary_upserts
                    .insert(summary.summary_id.clone(), summary.clone());
                pending
                    .summary_revisions
                    .entry(summary.summary_id.clone())
                    .or_default()
                    .extend(
                        previous
                            .into_iter()
                            .map(|old| StorySummaryRevision {
                                recorded_turn: old.updated_turn,
                                recorded_game_time: old.updated_game_time,
                                summary: old,
                            })
                            .chain(std::iter::once(StorySummaryRevision {
                                summary: summary.clone(),
                                recorded_turn: turn,
                                recorded_game_time: now,
                            })),
                    );
            }
        }
    }

    /// 撤回一条 Episode（保留审计记录，不再参与召回），并自动失效仍引用它的 Active 摘要。
    pub fn retract_episode(&mut self, episode_id: &str, reason: &str) -> Result<EpisodeCorrection> {
        self.apply_episode_correction(episode_id, None, reason)
    }

    /// 用一条新 Episode 更正旧事件。旧事件不再召回；新事件在本回合稍后 observe / commit。
    pub fn correct_episode(
        &mut self,
        episode_id: &str,
        replacement: EpisodeRequest,
        reason: &str,
    ) -> Result<EpisodeCorrection> {
        self.pending_turn_for_mutation()?;
        let id = episode_id.trim();
        let reason = reason.trim();
        if id.is_empty() || reason.is_empty() {
            return Err(MemoryError::InvalidInput(
                "撤回 / 更正 episode_id 与 reason 必须为非空字符串".into(),
            ));
        }
        // 先匹配已生效的更正，再做 replacement 的 prepare。prepare 会拒绝
        // 本回合已缓冲 / Hub 已存在的 Episode ID，导致成功更正的正常重试
        // 永远到不了下面的幂等成功分支。
        let effective = self.effective_episode_corrections();
        if let Some(existing) = effective.get(id) {
            let Some(replacement_id) = existing.superseded_by.as_deref() else {
                return Err(MemoryError::InvalidInput(format!(
                    "Episode `{id}` 已被撤回 / 更正，不能再次改成不同结果"
                )));
            };
            let supplied_id = replacement.episode_id.as_deref().map(str::trim);
            if existing.reason != reason
                || supplied_id.is_some_and(|supplied| supplied != replacement_id)
            {
                return Err(MemoryError::InvalidInput(format!(
                    "Episode `{id}` 已被撤回 / 更正，不能再次改成不同结果"
                )));
            }
            let mut incoming = replacement.clone();
            incoming.episode_id = Some(replacement_id.to_string());
            let incoming = incoming.normalized_for_equality()?;
            let stored = self
                .state
                .pending
                .as_ref()
                .and_then(|pending| {
                    pending
                        .memory_ops
                        .iter()
                        .find_map(|operation| match operation {
                            PendingMemoryOp::RecordEpisode { request }
                                if request.episode_id.as_deref() == Some(replacement_id) =>
                            {
                                Some(request.clone())
                            }
                            _ => None,
                        })
                })
                .or_else(|| {
                    self.hub
                        .get_episode(replacement_id)
                        .map(|episode| episode.request_snapshot())
                })
                .ok_or_else(|| {
                    MemoryError::Corrupt(format!(
                        "Episode `{id}` 的更正指向不存在的替代事件 `{replacement_id}`"
                    ))
                })?
                .normalized_for_equality()?;
            if incoming != stored {
                return Err(MemoryError::InvalidInput(format!(
                    "Episode `{id}` 已有不同的更正替换内容，不能再次改成不同结果"
                )));
            }
            return Ok(existing.clone());
        }
        let replacement = self.prepare_episode_request(replacement)?;
        let replacement_id = replacement
            .episode_id
            .clone()
            .ok_or_else(|| MemoryError::Corrupt("准备更正 Episode 后缺少 ID".into()))?;
        if replacement_id == episode_id.trim() {
            return Err(MemoryError::InvalidInput(
                "更正后的 Episode ID 不能与被更正事件相同；请用修订接口或新 ID".into(),
            ));
        }
        let correction =
            self.apply_episode_correction(episode_id, Some((replacement_id, replacement)), reason)?;
        Ok(correction)
    }

    fn apply_episode_correction(
        &mut self,
        episode_id: &str,
        replacement: Option<(String, EpisodeRequest)>,
        reason: &str,
    ) -> Result<EpisodeCorrection> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let id = episode_id.trim();
        let reason = reason.trim();
        if id.is_empty() || reason.is_empty() {
            return Err(MemoryError::InvalidInput(
                "撤回 / 更正 episode_id 与 reason 必须为非空字符串".into(),
            ));
        }
        self.require_pending_episode(id)?;
        let effective = self.effective_episode_corrections();
        if let Some(existing) = effective.get(id) {
            if existing.reason == reason
                && existing.superseded_by == replacement.as_ref().map(|item| item.0.clone())
            {
                return Ok(existing.clone());
            }
            return Err(MemoryError::InvalidInput(format!(
                "Episode `{id}` 已被撤回 / 更正，不能再次改成不同结果"
            )));
        }
        let superseded_by = replacement.as_ref().map(|item| item.0.clone());
        let correction = EpisodeCorrection {
            episode_id: id.to_string(),
            superseded_by,
            reason: reason.to_string(),
            turn: pending.turn_id,
            game_time: pending.game_time,
        };
        let mut cascaded_observations: Vec<Observation> = self
            .effective_observations()
            .into_values()
            .filter(|observation| {
                observation.episode_id == id && observation.status == ObservationStatus::Active
            })
            .collect();
        for observation in &mut cascaded_observations {
            observation.status = ObservationStatus::Retracted;
            observation.updated_turn = pending.turn_id;
            observation.retracted_turn = Some(pending.turn_id);
            observation.retraction_reason = Some(format!("Episode 已撤回 / 更正：{reason}"));
        }
        let mut next = self.state.clone();
        {
            let next_pending = next.pending.as_mut().expect("已确认打开回合");
            if let Some((_, request)) = replacement {
                next_pending
                    .memory_ops
                    .push(PendingMemoryOp::RecordEpisode { request });
            }
            next_pending
                .episode_corrections
                .insert(id.to_string(), correction.clone());
            for observation in cascaded_observations {
                next_pending
                    .observation_upserts
                    .insert(observation.observation_id.clone(), observation);
            }
        }
        self.cascade_summary_invalidation(
            &mut next,
            id,
            reason,
            pending.turn_id,
            pending.game_time,
        );
        self.write_state(&next)?;
        self.state = next;
        Ok(correction)
    }

    /// 已提交的 Episode 撤回 / 更正记录。
    pub fn episode_corrections(&self) -> Vec<EpisodeCorrection> {
        self.state
            .current
            .episode_corrections
            .values()
            .cloned()
            .collect()
    }

    /// 按 Episode ID 读取已提交的撤回 / 更正记录。
    pub fn get_episode_correction(&self, episode_id: &str) -> Option<&EpisodeCorrection> {
        self.state
            .current
            .episode_corrections
            .get(episode_id.trim())
    }

    // ------------------------------------------------------------------
    // 可追溯、可修订、可失效的章节 / 任务摘要
    // ------------------------------------------------------------------

    fn normalize_summary_request(&self, request: StorySummaryRequest) -> Result<NormalizedSummary> {
        let title = request.title.trim().to_string();
        let summary = request.summary.trim().to_string();
        let scope = request.scope.trim().to_string();
        if title.is_empty() || summary.is_empty() || scope.is_empty() {
            return Err(MemoryError::InvalidInput(
                "摘要 title / summary / scope 必须为非空字符串".into(),
            ));
        }
        if !self.scope_known(&scope) {
            return Err(MemoryError::InvalidInput(format!(
                "scope `{scope}` 不属于任何已注册角色的可访问作用域"
            )));
        }
        if !(1..=5).contains(&request.importance) {
            return Err(MemoryError::InvalidInput(
                "摘要 importance 必须在 1~5 之间".into(),
            ));
        }
        if matches!((request.valid_from, request.valid_until), (Some(from), Some(until)) if from > until)
        {
            return Err(MemoryError::InvalidInput(
                "摘要 valid_from 不能晚于 valid_until".into(),
            ));
        }
        if request.episode_ids.is_empty() {
            return Err(MemoryError::InvalidInput(
                "叙事摘要至少需要引用一条 Episode 证据".into(),
            ));
        }
        let mut episode_ids = Vec::new();
        let mut seen = BTreeSet::new();
        for raw in request.episode_ids {
            let id = raw.trim();
            if id.is_empty() {
                return Err(MemoryError::InvalidInput(
                    "摘要 episode_ids 不能包含空字符串".into(),
                ));
            }
            if !seen.insert(id.to_string()) {
                return Err(MemoryError::InvalidInput(format!(
                    "摘要 episode_ids 重复引用 `{id}`"
                )));
            }
            self.require_pending_episode(id)?;
            episode_ids.push(id.to_string());
        }
        let mut tags = Vec::new();
        let mut seen_tags = BTreeSet::new();
        for raw in request.tags {
            let tag = raw.trim();
            if tag.is_empty() {
                return Err(MemoryError::InvalidInput(
                    "摘要 tags 不能包含空字符串".into(),
                ));
            }
            let canonical = text::canonical_text(tag);
            if seen_tags.insert(canonical) {
                tags.push(tag.to_string());
            }
        }
        let mut visible_to = Vec::new();
        let mut seen_visible = BTreeSet::new();
        let requested_visible: Vec<&str> = if request.visible_to.is_empty() {
            self.state
                .current
                .actors
                .values()
                .filter(|actor| Self::actor_has_scope(actor, &scope))
                .map(|actor| actor.actor_id.as_str())
                .collect()
        } else {
            request
                .visible_to
                .iter()
                .map(|value| value.trim())
                .collect()
        };
        for actor_id in requested_visible {
            if actor_id.is_empty() {
                return Err(MemoryError::InvalidInput(
                    "摘要 visible_to 不能包含空字符串".into(),
                ));
            }
            let actor = self.state.current.actors.get(actor_id).ok_or_else(|| {
                MemoryError::NotFound(format!("摘要读者角色 `{actor_id}` 不存在"))
            })?;
            if !Self::actor_has_scope(actor, &scope) {
                return Err(MemoryError::InvalidInput(format!(
                    "摘要读者 `{actor_id}` 不能访问 scope `{scope}`"
                )));
            }
            if seen_visible.insert(actor_id.to_string()) {
                visible_to.push(actor_id.to_string());
            }
        }
        let observations = self.effective_observations();
        let corrections = self.effective_episode_corrections();
        for episode_id in &episode_ids {
            if corrections.contains_key(episode_id) {
                return Err(MemoryError::InvalidInput(format!(
                    "摘要不能引用已撤回 / 更正的 Episode `{episode_id}`"
                )));
            }
            let episode_scope = self
                .effective_episode_scope(episode_id)
                .ok_or_else(|| MemoryError::NotFound(format!("Episode `{episode_id}` 不存在")))?;
            for actor_id in &visible_to {
                let actor = self
                    .state
                    .current
                    .actors
                    .get(actor_id)
                    .expect("摘要读者已校验为注册角色");
                let can_see_scope = Self::actor_has_scope(actor, &episode_scope);
                let observed = best_observation(&observations, actor_id, episode_id).is_some();
                if !can_see_scope && !observed {
                    return Err(MemoryError::InvalidInput(format!(
                        "摘要读者 `{actor_id}` 既不能访问证据 `{episode_id}` 的 scope，也没有该事件的 Active 观察；请缩小 visible_to 或为该角色观察 / 拆分证据"
                    )));
                }
            }
        }
        Ok(NormalizedSummary {
            title,
            summary,
            scope,
            episode_ids,
            tags,
            visible_to,
        })
    }

    fn find_summary(&self, summary_id: &str) -> Option<&StorySummary> {
        self.state
            .pending
            .as_ref()
            .and_then(|pending| pending.summary_upserts.get(summary_id))
            .or_else(|| self.state.current.summaries.get(summary_id))
    }

    pub(super) fn effective_summary_history(&self, summary_id: &str) -> Vec<StorySummaryRevision> {
        let mut history = self
            .state
            .current
            .summary_revisions
            .get(summary_id)
            .cloned()
            .unwrap_or_default();
        if let Some(pending) = &self.state.pending {
            if let Some(revisions) = pending.summary_revisions.get(summary_id) {
                history.extend(revisions.clone());
            }
        }
        history
    }

    /// 一条摘要的全部历史修订快照（旧到新）。v0.4 旧摘要在首次再修订时先补录旧版。
    pub fn story_summary_history(&self, summary_id: &str) -> Vec<StorySummaryRevision> {
        let summary_id = summary_id.trim();
        let mut history = self
            .state
            .current
            .summary_revisions
            .get(summary_id)
            .cloned()
            .unwrap_or_default();
        if let Some(current) = self.state.current.summaries.get(summary_id) {
            if current.status == StorySummaryStatus::Invalidated {
                let represented = history.last().is_some_and(|revision| {
                    revision.summary.status == StorySummaryStatus::Invalidated
                        && revision.summary.invalidation_reason == current.invalidation_reason
                        && revision.summary.superseded_by == current.superseded_by
                        && revision.summary.updated_turn == current.updated_turn
                        && revision.summary.updated_game_time == current.updated_game_time
                });
                if !represented {
                    // v0.5 / v0.4 旧摘要失效时还没有写历史：读取时补出当前失效版本。
                    // 无历史的更旧数据无法还原已撤销的 Active 状态元数据，但正文与证据仍完整保留。
                    history.push(StorySummaryRevision {
                        summary: current.clone(),
                        recorded_turn: current.updated_turn,
                        recorded_game_time: current.updated_game_time,
                    });
                }
            }
        }
        history
    }

    /// 缓冲新建或修订一条章节 / 任务摘要；证据必须是已提交或本回合更早缓冲的 Episode。
    ///
    /// 指定已存在且 Active 的 ID 会替换摘要正文 / 证据并增加 `revision`；已失效的摘要
    /// 不能复活，请新建摘要并让旧摘要 `superseded_by` 指向它。
    pub fn set_story_summary(&mut self, request: StorySummaryRequest) -> Result<StorySummary> {
        let pending = self.pending_turn_for_mutation()?;
        let turn = pending.turn_id;
        let now = pending.game_time;
        let existing = request
            .summary_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .and_then(|id| self.find_summary(id).cloned());
        if let Some(existing) = &existing {
            if existing.status != StorySummaryStatus::Active {
                return Err(MemoryError::InvalidInput(format!(
                    "摘要 `{}` 已失效，不能复用 ID 复活；请创建新摘要",
                    existing.summary_id
                )));
            }
        }
        let requested_id = request
            .summary_id
            .as_deref()
            .map(str::trim)
            .map(str::to_string);
        if requested_id.as_deref() == Some("") {
            return Err(MemoryError::InvalidInput(
                "summary_id 不能为空字符串".into(),
            ));
        }
        let kind = request.kind;
        let importance = request.importance;
        let valid_from = request.valid_from;
        let valid_until = request.valid_until;
        let NormalizedSummary {
            title,
            summary,
            scope,
            episode_ids,
            tags,
            visible_to,
        } = self.normalize_summary_request(request)?;
        let revision = match &existing {
            Some(item) => item.revision.checked_add(1).ok_or_else(|| {
                MemoryError::InvalidInput(format!(
                    "摘要 `{}` 的修订号已达到 u32 上限，不能再修订",
                    item.summary_id
                ))
            })?,
            None => 1,
        };
        let summary_id = match (existing.as_ref(), requested_id.as_deref()) {
            (Some(existing), _) => existing.summary_id.clone(),
            (None, Some(id)) => {
                if self.state.current.summaries.contains_key(id) {
                    return Err(MemoryError::InvalidInput(format!(
                        "摘要 `{id}` 已存在且不是可修订的 Active 缓冲项"
                    )));
                }
                id.to_string()
            }
            (None, None) => {
                let current = &self.state.current.summaries;
                let buffered = &pending.summary_upserts;
                self.next_auto_id("ss", "summary", |candidate| {
                    current.contains_key(candidate) || buffered.contains_key(candidate)
                })
            }
        };
        let story = StorySummary {
            summary_id: summary_id.clone(),
            kind,
            title,
            summary,
            scope,
            episode_ids,
            importance,
            tags,
            valid_from,
            valid_until,
            status: StorySummaryStatus::Active,
            superseded_by: None,
            invalidation_reason: None,
            revision,
            created_turn: existing.as_ref().map_or(turn, |item| item.created_turn),
            updated_turn: turn,
            created_game_time: existing.as_ref().map_or(now, |item| item.created_game_time),
            updated_game_time: now,
            visible_to,
        };
        let mut new_revisions = Vec::new();
        if let Some(existing) = &existing {
            if self.effective_summary_history(&summary_id).is_empty() {
                new_revisions.push(StorySummaryRevision {
                    summary: existing.clone(),
                    recorded_turn: existing.updated_turn,
                    recorded_game_time: existing.updated_game_time,
                });
            }
            new_revisions.push(StorySummaryRevision {
                summary: story.clone(),
                recorded_turn: turn,
                recorded_game_time: now,
            });
        } else {
            new_revisions.push(StorySummaryRevision {
                summary: story.clone(),
                recorded_turn: turn,
                recorded_game_time: now,
            });
        }
        let mut next = self.state.clone();
        let pending = next.pending.as_mut().expect("已确认打开回合");
        pending
            .summary_upserts
            .insert(summary_id.clone(), story.clone());
        pending
            .summary_revisions
            .entry(summary_id)
            .or_default()
            .extend(new_revisions);
        self.write_state(&next)?;
        self.state = next;
        Ok(story)
    }

    /// 显式让一条摘要失效；可指定替代它的新摘要 ID。重复失效幂等。
    pub fn invalidate_story_summary(
        &mut self,
        summary_id: &str,
        reason: &str,
        superseded_by: Option<&str>,
    ) -> Result<StorySummary> {
        let pending = self.pending_turn_for_mutation()?;
        let id = summary_id.trim();
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(MemoryError::InvalidInput(
                "摘要失效原因必须为非空字符串".into(),
            ));
        }
        let mut summary = self
            .state
            .pending
            .as_ref()
            .and_then(|pending| pending.summary_upserts.get(id))
            .cloned()
            .or_else(|| self.find_summary(id).cloned())
            .ok_or_else(|| MemoryError::NotFound(format!("摘要 `{id}` 不存在")))?;
        let requested_replacement = match superseded_by.map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "superseded_by 不能是空字符串；没有替代请传 None".into(),
                ));
            }
            Some(replacement) if replacement == id => {
                return Err(MemoryError::InvalidInput("摘要不能由自己替代".into()));
            }
            Some(replacement) => Some(replacement.to_string()),
            None => None,
        };
        if summary.status == StorySummaryStatus::Invalidated {
            if summary.invalidation_reason.as_deref() == Some(reason)
                && summary.superseded_by == requested_replacement
            {
                return Ok(summary);
            }
            return Err(MemoryError::InvalidInput(format!(
                "摘要 `{id}` 已失效；不能再次改成不同原因或替代结果"
            )));
        }
        if let Some(replacement) = requested_replacement.as_deref() {
            let target = self
                .state
                .pending
                .as_ref()
                .and_then(|pending| pending.summary_upserts.get(replacement))
                .or_else(|| self.find_summary(replacement))
                .ok_or_else(|| MemoryError::NotFound(format!("替代摘要 `{replacement}` 不存在")))?;
            if target.status != StorySummaryStatus::Active {
                return Err(MemoryError::InvalidInput(
                    "superseded_by 必须指向仍为 Active 的摘要".into(),
                ));
            }
        }
        let replacement = requested_replacement;
        let previous = self
            .effective_summary_history(id)
            .is_empty()
            .then(|| summary.clone());
        summary.status = StorySummaryStatus::Invalidated;
        summary.invalidation_reason = Some(reason.to_string());
        summary.superseded_by = replacement;
        summary.updated_turn = pending.turn_id;
        summary.updated_game_time = pending.game_time;
        let mut next = self.state.clone();
        let next_pending = next.pending.as_mut().expect("已确认打开回合");
        next_pending
            .summary_upserts
            .insert(id.to_string(), summary.clone());
        next_pending
            .summary_revisions
            .entry(id.to_string())
            .or_default()
            .extend(
                previous
                    .into_iter()
                    .map(|old| StorySummaryRevision {
                        recorded_turn: old.updated_turn,
                        recorded_game_time: old.updated_game_time,
                        summary: old,
                    })
                    .chain(std::iter::once(StorySummaryRevision {
                        summary: summary.clone(),
                        recorded_turn: pending.turn_id,
                        recorded_game_time: pending.game_time,
                    })),
            );
        self.write_state(&next)?;
        self.state = next;
        Ok(summary)
    }

    /// 已提交摘要列表（可按种类过滤）；默认跳过已失效项。
    pub fn story_summaries(
        &self,
        kind: Option<StorySummaryKind>,
        include_invalidated: bool,
    ) -> Vec<StorySummary> {
        self.state
            .current
            .summaries
            .values()
            .filter(|summary| {
                kind.is_none_or(|wanted| summary.kind == wanted)
                    && (include_invalidated || summary.status == StorySummaryStatus::Active)
            })
            .cloned()
            .collect()
    }

    /// 按 ID 读取已提交摘要。
    pub fn get_story_summary(&self, summary_id: &str) -> Option<&StorySummary> {
        self.state.current.summaries.get(summary_id.trim())
    }

    // ------------------------------------------------------------------
    // 按角色使用强度、触发式召回与到期提醒
    // ------------------------------------------------------------------

    /// 已提交的角色记忆使用记录；可按角色过滤。
    pub fn memory_usage(&self, actor_id: Option<&str>) -> Vec<MemoryUsage> {
        self.state
            .current
            .memory_usage
            .values()
            .filter(|usage| actor_id.is_none_or(|wanted| usage.actor_id == wanted.trim()))
            .cloned()
            .collect()
    }

    /// 已提交的触发召回幂等回执。
    pub fn trigger_receipts(&self) -> Vec<TriggerReceipt> {
        self.state
            .current
            .trigger_receipts
            .values()
            .cloned()
            .collect()
    }

    /// 记录宿主对一条已被召回记忆的实际使用判断；必须先有对应使用记录。
    pub fn record_memory_feedback(
        &mut self,
        actor_id: &str,
        source: RecallSource,
        memory_id: &str,
        feedback: MemoryFeedback,
    ) -> Result<MemoryUsage> {
        self.ensure_no_pending_load()?;
        self.ensure_host_payload_applied()?;
        self.ensure_pending_not_frozen()?;
        let actor_id = actor_id.trim();
        if !self.state.current.actors.contains_key(actor_id) {
            return Err(MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")));
        }
        let memory_id = memory_id.trim();
        if memory_id.is_empty() {
            return Err(MemoryError::InvalidInput(
                "反馈的 memory_id 必须为非空字符串".into(),
            ));
        }
        let key = usage_key(actor_id, source, memory_id);
        let mut usage = self.effective_usage_for_actor(actor_id);
        let Some(entry) = usage.get_mut(&key) else {
            return Err(MemoryError::NotFound(format!(
                "没有可反馈的记忆使用记录 `{memory_id}`；请先 trigger_recall"
            )));
        };
        match feedback {
            MemoryFeedback::Used => {
                entry.used_count = entry.used_count.saturating_add(1);
            }
            MemoryFeedback::Ignored => {
                entry.ignored_count = entry.ignored_count.saturating_add(1);
            }
        }
        let update = entry.clone();
        let mut next = self.state.clone();
        if let Some(pending) = next.pending.as_mut() {
            pending.usage_upserts.insert(key, update.clone());
        } else {
            next.current.memory_usage.insert(key, update.clone());
        }
        self.write_state(&next)?;
        self.state = next;
        Ok(update)
    }

    /// 让指定角色明确遗忘一条记忆：共享存储保留，但该角色不再召回 / 加权。
    pub fn forget_memory_for_actor(
        &mut self,
        actor_id: &str,
        source: RecallSource,
        memory_id: &str,
        reason: &str,
    ) -> Result<ActorMemorySuppression> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let actor_id = actor_id.trim();
        if !self.state.current.actors.contains_key(actor_id) {
            return Err(MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")));
        }
        let memory_id = memory_id.trim();
        let reason = reason.trim();
        if memory_id.is_empty() || reason.is_empty() {
            return Err(MemoryError::InvalidInput(
                "遗忘的 memory_id 与 reason 必须为非空字符串".into(),
            ));
        }
        let key = usage_key(actor_id, source, memory_id);
        let effective = self.effective_suppressions_for_actor(actor_id);
        if let Some(existing) = effective.get(&key) {
            return Ok(existing.clone());
        }
        let suppression = ActorMemorySuppression {
            actor_id: actor_id.to_string(),
            source,
            memory_id: memory_id.to_string(),
            reason: reason.to_string(),
            turn: pending.turn_id,
            game_time: pending.game_time,
        };
        let mut next = self.state.clone();
        let pending_next = next.pending.as_mut().expect("已确认打开回合");
        pending_next.actor_suppression_deletes.remove(&key);
        pending_next
            .actor_suppressions
            .insert(key, suppression.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(suppression)
    }

    /// 恢复之前被明确遗忘的记忆；返回是否确有屏蔽记录被移除。
    pub fn restore_memory_for_actor(
        &mut self,
        actor_id: &str,
        source: RecallSource,
        memory_id: &str,
    ) -> Result<bool> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let actor_id = actor_id.trim();
        let memory_id = memory_id.trim();
        let key = usage_key(actor_id, source, memory_id);
        let effective = self.effective_suppressions_for_actor(actor_id);
        if !effective.contains_key(&key) {
            return Ok(false);
        }
        let mut next = self.state.clone();
        let pending_next = next.pending.as_mut().expect("已确认打开回合");
        pending_next.actor_suppressions.remove(&key);
        pending_next.actor_suppression_deletes.insert(key);
        self.write_state(&next)?;
        self.state = next;
        let _ = pending;
        Ok(true)
    }

    /// 已提交的角色级遗忘 / 屏蔽记录；可按角色过滤。
    pub fn actor_suppressions(&self, actor_id: Option<&str>) -> Vec<ActorMemorySuppression> {
        self.state
            .current
            .actor_suppressions
            .values()
            .filter(|item| actor_id.is_none_or(|wanted| item.actor_id == wanted.trim()))
            .cloned()
            .collect()
    }

    /// 预览由使用记录触发的按角色遗忘候选；只读，不改状态。
    /// 只返回已有触发使用记录的记忆，保持旧返回类型兼容；要查看启用冷启动后的
    /// 从未召回观察候选，请用 `preview_actor_forgetting_candidates`。
    pub fn preview_actor_forgetting(
        &self,
        actor_id: &str,
        policy: &ActorForgettingPolicy,
    ) -> Result<Vec<MemoryUsage>> {
        let candidates = self.preview_actor_forgetting_candidates(actor_id, policy)?;
        let usage = self.effective_usage_for_actor(actor_id);
        Ok(candidates
            .into_iter()
            .filter(|candidate| candidate.strength.is_some())
            .filter_map(|candidate| {
                usage
                    .get(&usage_key(
                        &candidate.actor_id,
                        candidate.source,
                        &candidate.memory_id,
                    ))
                    .cloned()
            })
            .collect())
    }

    /// 预览所有会命中的候选：包含有使用记录的低强度旧记忆，以及策略显式启用时
    /// `unrecalled_min_age_turns` 覆盖到的、从未触发 Episode 召回的 Active 观察。
    pub fn preview_actor_forgetting_candidates(
        &self,
        actor_id: &str,
        policy: &ActorForgettingPolicy,
    ) -> Result<Vec<ActorForgettingCandidate>> {
        let actor_id = actor_id.trim();
        if !self.state.current.actors.contains_key(actor_id) {
            return Err(MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")));
        }
        if !policy.max_strength.is_finite() || policy.max_strength < 0.0 {
            return Err(MemoryError::InvalidInput(
                "遗忘策略 max_strength 必须是非负有限数字".into(),
            ));
        }
        let turn = self.effective_turn();
        let suppressions = self.effective_suppressions_for_actor(actor_id);
        let usages = self.effective_usage_for_actor(actor_id);
        let mut candidates: Vec<ActorForgettingCandidate> = usages
            .values()
            .filter(|usage| {
                usage.actor_id == actor_id
                    && policy.sources.contains(&usage.source)
                    && turn.saturating_sub(usage.last_recalled_turn) >= policy.min_age_turns
                    && usage.strength(turn) <= policy.max_strength
                    && !suppressions.contains_key(&usage_key(
                        actor_id,
                        usage.source,
                        &usage.memory_id,
                    ))
            })
            .map(|usage| ActorForgettingCandidate {
                actor_id: usage.actor_id.clone(),
                source: usage.source,
                memory_id: usage.memory_id.clone(),
                last_recalled_turn: Some(usage.last_recalled_turn),
                age_turns: turn.saturating_sub(usage.last_recalled_turn),
                strength: Some(usage.strength(turn)),
            })
            .collect();
        if policy.sources.contains(&RecallSource::Episode) {
            if let Some(min_age) = policy.unrecalled_min_age_turns {
                let observations = self.effective_observations_for_actor(actor_id);
                let mut oldest_observation: BTreeMap<String, u64> = BTreeMap::new();
                for observation in observations.values().filter(|item| {
                    item.actor_id == actor_id && item.status == ObservationStatus::Active
                }) {
                    oldest_observation
                        .entry(observation.episode_id.clone())
                        .and_modify(|oldest| *oldest = (*oldest).min(observation.created_turn))
                        .or_insert(observation.created_turn);
                }
                for (episode_id, created_turn) in oldest_observation {
                    let key = usage_key(actor_id, RecallSource::Episode, &episode_id);
                    let age_turns = turn.saturating_sub(created_turn);
                    if !usages.contains_key(&key)
                        && !suppressions.contains_key(&key)
                        && age_turns >= min_age
                    {
                        candidates.push(ActorForgettingCandidate {
                            actor_id: actor_id.to_string(),
                            source: RecallSource::Episode,
                            memory_id: episode_id,
                            last_recalled_turn: None,
                            age_turns,
                            strength: None,
                        });
                    }
                }
            }
        }
        candidates.sort_by(|left, right| {
            left.strength
                .unwrap_or(-1.0)
                .total_cmp(&right.strength.unwrap_or(-1.0))
                .then_with(|| left.source.cmp(&right.source))
                .then_with(|| left.memory_id.cmp(&right.memory_id))
        });
        Ok(candidates)
    }

    /// 应用角色遗忘策略；在当前 pending 回合把这些低强度旧记忆（以及启用冷启动时从未召回的旧观察）
    /// 标为遗忘，commit 后生效。
    pub fn apply_actor_forgetting(
        &mut self,
        actor_id: &str,
        policy: &ActorForgettingPolicy,
    ) -> Result<Vec<ActorMemorySuppression>> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let candidates = self.preview_actor_forgetting_candidates(actor_id, policy)?;
        let mut suppressions = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let reason = match candidate.strength {
                Some(strength) => format!(
                    "actor forgetting policy: strength {:.3} <= {:.3}, age >= {} turns",
                    strength, policy.max_strength, policy.min_age_turns
                ),
                None => format!(
                    "actor forgetting policy: unrecalled observation age {} >= {} turns",
                    candidate.age_turns,
                    policy.unrecalled_min_age_turns.unwrap_or_default()
                ),
            };
            suppressions.push(ActorMemorySuppression {
                actor_id: candidate.actor_id,
                source: candidate.source,
                memory_id: candidate.memory_id,
                reason,
                turn: pending.turn_id,
                game_time: pending.game_time,
            });
        }
        if suppressions.is_empty() {
            return Ok(suppressions);
        }
        let mut next = self.state.clone();
        let next_pending = next.pending.as_mut().expect("已确认打开回合");
        for suppression in &suppressions {
            let key = usage_key(
                &suppression.actor_id,
                suppression.source,
                &suppression.memory_id,
            );
            next_pending.actor_suppression_deletes.remove(&key);
            next_pending
                .actor_suppressions
                .insert(key, suppression.clone());
        }
        self.write_state(&next)?;
        self.state = next;
        Ok(suppressions)
    }

    /// 只读审计：把游戏层常见“静默不一致”返回给作者 / 调试工具，不自动改数据。
    pub fn audit_game_memory(&self) -> GameAuditReport {
        let mut issues = Vec::new();
        let now = self.effective_game_time();
        let observations = self.effective_observations();
        let corrections = self.effective_episode_corrections();
        let summaries = self.effective_summaries();
        let commitments = self.effective_commitments();
        let world_facts: Vec<String> = self
            .hub
            .list_knowledge(None)
            .into_iter()
            .filter(|doc| doc.holder.is_none() && text::canonical_text(&doc.scope) == "world")
            .map(|doc| doc.doc_id)
            .collect();
        if !world_facts.is_empty() {
            issues.push(GameAuditIssue {
                code: "world_facts_not_character_beliefs".into(),
                message: "world scope 的 holder=None 知识只在显式 World 模式召回；Character 模式需要 remember_belief 建立逐角色信念，否则角色不会把它当作自己的知识。".into(),
                memory_ids: world_facts,
            });
        }
        for observation in observations.values().filter(|item| {
            item.status == ObservationStatus::Active
                && (corrections.contains_key(&item.episode_id)
                    || self.effective_episode_scope(&item.episode_id).is_none())
        }) {
            issues.push(GameAuditIssue {
                code: "orphaned_active_observation".into(),
                message: "Active 观察指向已撤回 / 更正或不存在的事件；请撤回旧观察并为更正后的事件重新观察。".into(),
                memory_ids: vec![
                    observation.observation_id.clone(),
                    observation.episode_id.clone(),
                ],
            });
        }
        let mut inactive_retell_sources = Vec::new();
        for observation in observations
            .values()
            .filter(|item| item.status == ObservationStatus::Active)
        {
            let Some(parent_id) = &observation.derived_from_observation_id else {
                continue;
            };
            let mut cursor = Some(parent_id.clone());
            let mut visited = BTreeSet::new();
            let mut unavailable = None;
            while let Some(id) = cursor {
                if !visited.insert(id.clone()) {
                    unavailable = Some(id);
                    break;
                }
                match observations.get(&id) {
                    Some(source) if source.status == ObservationStatus::Active => {
                        cursor = source.derived_from_observation_id.clone();
                    }
                    _ => {
                        unavailable = Some(id);
                        break;
                    }
                }
            }
            if let Some(unavailable_id) = unavailable {
                inactive_retell_sources.push((observation.observation_id.clone(), unavailable_id));
            }
        }
        for (observation_id, unavailable_id) in inactive_retell_sources {
            issues.push(GameAuditIssue {
                code: "derived_observation_source_inactive".into(),
                message: "Active 转述观察的来源链包含已撤回 / 缺失 / 成环的祖先；请撤回该转述（幂等 retract_observation 会同时处理仍 Active 的后代）。".into(),
                memory_ids: vec![observation_id, unavailable_id],
            });
        }
        for summary in summaries.values().filter(|item| {
            item.status == StorySummaryStatus::Active
                && (item
                    .episode_ids
                    .iter()
                    .any(|id| corrections.contains_key(id))
                    || item.visible_to.is_empty())
        }) {
            let message = if summary
                .episode_ids
                .iter()
                .any(|id| corrections.contains_key(id))
            {
                "Active 摘要仍引用已撤回 / 更正的事件；请改写摘要或显式失效。"
            } else {
                "Active 摘要是 v0.4 旧格式（visible_to 为空）：Character 模式不会召回，请修订摘要并明确读者。"
            };
            issues.push(GameAuditIssue {
                code: "stale_or_invisible_summary".into(),
                message: message.into(),
                memory_ids: vec![summary.summary_id.clone()],
            });
        }
        for summary in summaries.values().filter(|item| {
            item.status == StorySummaryStatus::Active
                && !item.visible_to.is_empty()
                && !item
                    .episode_ids
                    .iter()
                    .any(|id| corrections.contains_key(id))
        }) {
            let mut blocked_readers = Vec::new();
            for reader_id in &summary.visible_to {
                let Some(reader) = self.state.current.actors.get(reader_id) else {
                    blocked_readers.push(reader_id.clone());
                    continue;
                };
                let evidence_visible = summary.episode_ids.iter().all(|episode_id| {
                    self.effective_episode_scope(episode_id)
                        .is_some_and(|scope| {
                            Self::actor_has_scope(reader, &scope)
                                || best_observation(&observations, reader_id, episode_id).is_some()
                        })
                });
                if !Self::actor_has_scope(reader, &summary.scope) || !evidence_visible {
                    blocked_readers.push(reader_id.clone());
                }
            }
            if !blocked_readers.is_empty() {
                let mut ids = vec![summary.summary_id.clone()];
                ids.extend(blocked_readers);
                issues.push(GameAuditIssue {
                    code: "summary_evidence_unavailable_to_reader".into(),
                    message: "Active 摘要列出的部分读者无法访问摘要 scope 或全部证据（例如观察已撤回 / scope 已收回）；Character 召回会跳过整条摘要，请补观察 / 调整 visible_to 或修订摘要。".into(),
                    memory_ids: ids,
                });
            }
        }
        for commitment in commitments.values().filter(|item| {
            item.status == CommitmentStatus::Open && item.due_at.is_some_and(|due| due < now)
        }) {
            issues.push(GameAuditIssue {
                code: "overdue_open_commitment".into(),
                message: "承诺已过期仍是 Open；请用 settle_commitment 写入证据化结果，或由 maintain 标记 Expired。".into(),
                memory_ids: vec![commitment.commitment_id.clone()],
            });
        }
        let mut missing_evidence_events = Vec::new();
        let mut stale_settlement_events = Vec::new();
        for event in self.state.current.commitment_events.iter().chain(
            self.state
                .pending
                .as_ref()
                .into_iter()
                .flat_map(|pending| pending.commitment_events.iter()),
        ) {
            if matches!(
                event.to_status,
                CommitmentStatus::Fulfilled | CommitmentStatus::Broken
            ) && event.evidence_episode_ids.is_empty()
            {
                missing_evidence_events.push(event.event_id.clone());
            }
            if matches!(
                event.to_status,
                CommitmentStatus::Fulfilled | CommitmentStatus::Broken
            ) && event
                .evidence_episode_ids
                .iter()
                .any(|id| corrections.contains_key(id))
            {
                stale_settlement_events.push(event.event_id.clone());
            }
        }
        if !missing_evidence_events.is_empty() {
            issues.push(GameAuditIssue {
                code: "settled_without_evidence".into(),
                message: "历史承诺以 Fulfilled / Broken 结算却没有 Episode 证据（可能来自 v0.4 API）；请保留为历史限制，新的结算用 settle_commitment。".into(),
                memory_ids: missing_evidence_events,
            });
        }
        if !stale_settlement_events.is_empty() {
            issues.push(GameAuditIssue {
                code: "settlement_evidence_corrected".into(),
                message: "承诺的 Fulfilled / Broken 结算引用了之后被撤回 / 更正的事件；请复核并重新决定结果（不要静默当作仍有证据）。".into(),
                memory_ids: stale_settlement_events,
            });
        }
        let mut corrected_relationship_events = Vec::new();
        for event in self.state.current.relationship_events.iter().chain(
            self.state
                .pending
                .as_ref()
                .into_iter()
                .flat_map(|pending| pending.relationship_events.iter()),
        ) {
            if event
                .episode_id
                .as_ref()
                .is_some_and(|episode_id| corrections.contains_key(episode_id))
            {
                corrected_relationship_events.push(event.event_id.clone());
            }
        }
        if !corrected_relationship_events.is_empty() {
            issues.push(GameAuditIssue {
                code: "relationship_evidence_corrected".into(),
                message: "关系变化历史仍引用之后被撤回 / 更正的事件证据；请复核并重新记录关系，不要继续把旧事件当作有效依据。".into(),
                memory_ids: corrected_relationship_events,
            });
        }
        for correction in corrections.values() {
            if let Some(replacement) = &correction.superseded_by {
                let exists = self.effective_episode_scope(replacement).is_some();
                if !exists {
                    issues.push(GameAuditIssue {
                        code: "correction_replacement_missing".into(),
                        message:
                            "Episode 更正记录指向不存在的替代事件；请重录替代事件或撤回该更正。"
                                .into(),
                        memory_ids: vec![correction.episode_id.clone(), replacement.clone()],
                    });
                }
            }
        }
        GameAuditReport { issues }
    }

    /// 该角色可见、仍为 Open 且在 `due_at <= 当前时间 + window` 内的承诺。
    ///
    /// `window` 可为 0（只含已到期 / 此刻到期）；负数拒绝。使用最后已提交时间，不后台调度。
    pub fn due_commitments(&self, actor_id: &str, window: i64) -> Result<Vec<Commitment>> {
        self.due_commitments_for(actor_id, window, RecallMode::Character)
    }

    fn due_commitments_for(
        &self,
        actor_id: &str,
        window: i64,
        mode: RecallMode,
    ) -> Result<Vec<Commitment>> {
        if window < 0 {
            return Err(MemoryError::InvalidInput(
                "到期提醒窗口 due_window 不能为负数".into(),
            ));
        }
        let actor_id = actor_id.trim();
        let actor = self
            .state
            .current
            .actors
            .get(actor_id)
            .ok_or_else(|| MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")))?;
        let horizon = self.effective_game_time().saturating_add(window);
        let effective_commitments =
            self.effective_commitments_for_actor(&actor.actor_id, mode == RecallMode::Character);
        let suppressions = self.effective_suppressions_for_actor(&actor.actor_id);
        let mut due: Vec<Commitment> = effective_commitments
            .into_iter()
            .filter(|commitment| {
                commitment.status == CommitmentStatus::Open
                    && !suppressions.contains_key(&usage_key(
                        &actor.actor_id,
                        RecallSource::Commitment,
                        &commitment.commitment_id,
                    ))
                    && commitment.due_at.is_some_and(|due_at| due_at <= horizon)
            })
            .collect();
        due.sort_by(|left, right| {
            left.due_at
                .cmp(&right.due_at)
                .then_with(|| left.commitment_id.cmp(&right.commitment_id))
        });
        Ok(due)
    }

    /// 可见 Open 承诺中在窗口内到期的未完成 / 受阻步骤提醒（步骤 due_at 独立于承诺 due_at）。
    pub fn due_commitment_steps(
        &self,
        actor_id: &str,
        window: i64,
    ) -> Result<Vec<CommitmentStepReminder>> {
        self.due_commitment_steps_for(actor_id, window, RecallMode::Character)
    }

    fn due_commitment_steps_for(
        &self,
        actor_id: &str,
        window: i64,
        mode: RecallMode,
    ) -> Result<Vec<CommitmentStepReminder>> {
        if window < 0 {
            return Err(MemoryError::InvalidInput(
                "步骤到期提醒窗口 due_window 不能为负数".into(),
            ));
        }
        let actor_id = actor_id.trim();
        let actor = self
            .state
            .current
            .actors
            .get(actor_id)
            .ok_or_else(|| MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")))?;
        let now = self.effective_game_time();
        let horizon = now.saturating_add(window);
        let effective_commitments =
            self.effective_commitments_for_actor(&actor.actor_id, mode == RecallMode::Character);
        let suppressions = self.effective_suppressions_for_actor(&actor.actor_id);
        let mut reminders = Vec::new();
        for commitment in &effective_commitments {
            if commitment.status != CommitmentStatus::Open
                || suppressions.contains_key(&usage_key(
                    &actor.actor_id,
                    RecallSource::Commitment,
                    &commitment.commitment_id,
                ))
            {
                continue;
            }
            for step in &commitment.steps {
                if matches!(
                    step.status,
                    CommitmentStepStatus::Pending | CommitmentStepStatus::Blocked
                ) && step.due_at.is_some_and(|due_at| due_at <= horizon)
                {
                    reminders.push(CommitmentStepReminder {
                        commitment_id: commitment.commitment_id.clone(),
                        step_id: step.step_id.clone(),
                        description: step.description.clone(),
                        optional: step.optional,
                        due_at: step.due_at.expect("已确认 due_at 存在"),
                        overdue: step.due_at.expect("已确认 due_at 存在") < now,
                    });
                }
            }
        }
        reminders.sort_by(|left, right| {
            left.due_at
                .cmp(&right.due_at)
                .then_with(|| left.commitment_id.cmp(&right.commitment_id))
                .then_with(|| left.step_id.cmp(&right.step_id))
        });
        Ok(reminders)
    }

    /// 触发式召回：按游戏事件补默认线索 / 意图，执行角色召回，并记录角色 × 记忆使用强度。
    ///
    /// 使用强度仅由本方法累计（`recall_for` 保持只读）；它在当前回合缓冲、随 `commit_turn`
    /// 提交，`discard_turn` 会回滚。没有未提交回合时直接写入已提交快照。重复触发会强化
    /// 排序，但 8 回合半衰期使久未想起的记忆逐渐回落。返回同时附带可见的到期承诺提醒。
    pub fn trigger_recall(&mut self, request: TriggerRecallRequest) -> Result<TriggeredRecall> {
        self.trigger_recall_inner(request, StateWriteMode::Immediate)
    }

    /// 批量执行多个角色 / 多次触发召回，整批只保留一份批前快照并只写盘一次。
    ///
    /// 大世界一轮有十几个 NPC 时，逐次 `trigger_recall` 会把整个 `game/state.json`
    /// 重写十几次；这里按输入顺序在当前回合上叠加，任一请求失败则恢复整批之前的
    /// 内存状态且不落盘。成功时一次原子写 + fsync 提交全部使用强度与触发回执。
    /// 超过 [`MAX_GAME_BATCH_REQUESTS`] 的批次直接拒绝，不分配批量结果。
    pub fn trigger_recalls(
        &mut self,
        requests: Vec<TriggerRecallRequest>,
    ) -> Result<Vec<TriggeredRecall>> {
        self.run_state_batch("trigger_recalls", requests.into_iter(), |game, request| {
            game.trigger_recall_inner(request, StateWriteMode::Deferred)
        })
    }

    fn trigger_recall_inner(
        &mut self,
        request: TriggerRecallRequest,
        write_mode: StateWriteMode,
    ) -> Result<TriggeredRecall> {
        self.ensure_no_pending_load()?;
        self.ensure_host_payload_applied()?;
        if request.due_window < 0 {
            return Err(MemoryError::InvalidInput(
                "到期提醒窗口 due_window 不能为负数".into(),
            ));
        }
        let actor_id = request.actor_id.trim().to_string();
        if !self.state.current.actors.contains_key(&actor_id) {
            return Err(MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")));
        }
        let trigger_id = match request.trigger_id.as_deref().map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "trigger_id 不能为空字符串；不使用幂等请传 None".into(),
                ));
            }
            Some(id) if id.len() > 256 => {
                return Err(MemoryError::InvalidInput(
                    "trigger_id 必须为 1~256 字节".into(),
                ));
            }
            Some(id) => Some(id.to_string()),
            None => None,
        };
        let cue = request.cue.as_deref().map(str::trim).map(str::to_string);
        // 幂等签名绑定调用方原始请求（规范化 actor / cue），不绑定解析后的当前场景，
        // 否则 SceneEnter 在场景改变后重放会被误判为同键异请求。
        let request_sha256 = util::sha256_hex(serde_json::to_vec(&(
            &actor_id,
            request.trigger,
            &cue,
            request.due_window,
            &request.options,
        ))?);
        let replay_receipt = match trigger_id.as_deref() {
            Some(id) => {
                if let Some(receipt) = self.effective_trigger_receipt(id) {
                    if receipt.actor_id != actor_id || receipt.request_sha256 != request_sha256 {
                        return Err(MemoryError::InvalidInput(format!(
                            "trigger_id `{id}` 已用于另一角色或不同召回请求；拒绝静默复用"
                        )));
                    }
                    Some(receipt.clone())
                } else {
                    None
                }
            }
            None => None,
        };
        let mut options = request.options;
        if let Some(cue) = cue {
            options.query = cue;
        }
        if options.observed_only && !options.include_observations {
            return Err(MemoryError::InvalidInput(
                "observed_only=true 与 include_observations=false 不能同时使用".into(),
            ));
        }
        if options.intent == RecallIntent::Auto {
            options.intent = match request.trigger {
                RecallTriggerKind::ActionFailure => RecallIntent::Reflection,
                RecallTriggerKind::CommitmentDue => RecallIntent::Planning,
                _ => RecallIntent::Dialogue,
            };
        }
        match request.trigger {
            RecallTriggerKind::MeetActor
            | RecallTriggerKind::DialogueCue
            | RecallTriggerKind::ActionFailure
                if options.query.is_empty() =>
            {
                return Err(MemoryError::InvalidInput(format!(
                    "触发 {:?} 需要非空 cue",
                    request.trigger
                )));
            }
            RecallTriggerKind::SceneEnter if options.query.is_empty() => {
                options.query = self
                    .state
                    .current
                    .scene
                    .as_ref()
                    .map(|scene| scene.location.clone().unwrap_or_else(|| scene.name.clone()))
                    .unwrap_or_default();
            }
            _ => {}
        }
        // 幂等重放不应因当前场景已切换而失败；回执只保证“无再次副作用”，
        // 重放结果按当前有效场景重新组装，不承诺与首次逐字段相同。
        if replay_receipt.is_some() {
            options.scene_id = None;
        }
        let bundle = self.recall_for(&actor_id, &options)?;
        let reminders = self.due_commitments_for(&actor_id, request.due_window, options.mode)?;
        let step_reminders =
            self.due_commitment_steps_for(&actor_id, request.due_window, options.mode)?;

        if replay_receipt.is_some() {
            return Ok(TriggeredRecall {
                trigger: request.trigger,
                bundle,
                reminders,
                step_reminders,
                usage_recorded: 0,
                trigger_id,
                replayed: true,
            });
        }

        // 无 trigger_id 或首次触发会写使用强度：pending 已开始提交时不能再改
        // 其中的 use 表 / 回执；上面的幂等重放只读，仍可返回原来的召回结果。
        self.ensure_pending_not_frozen()?;
        let mut usage = self.effective_usage_for_actor(&actor_id);
        let turn = self.effective_turn();
        let now = self.effective_game_time();
        let mut touched: BTreeSet<String> = BTreeSet::new();
        let mut bump = |source: RecallSource, memory_id: &str| {
            let key = usage_key(&actor_id, source, memory_id);
            let entry = usage.entry(key.clone()).or_insert_with(|| MemoryUsage {
                actor_id: actor_id.clone(),
                source,
                memory_id: memory_id.to_string(),
                recall_count: 0,
                last_recalled_turn: turn,
                last_recalled_game_time: now,
                used_count: 0,
                ignored_count: 0,
            });
            entry.recall_count = entry.recall_count.saturating_add(1);
            entry.last_recalled_turn = turn;
            entry.last_recalled_game_time = now;
            touched.insert(key);
        };
        for hit in &bundle.knowledge {
            bump(RecallSource::Knowledge, &hit.doc_id);
        }
        for hit in &bundle.episodes {
            bump(RecallSource::Episode, &hit.episode.episode_id);
        }
        for commitment in &bundle.commitments {
            bump(RecallSource::Commitment, &commitment.commitment_id);
        }
        for relationship in &bundle.relationships {
            bump(
                RecallSource::Relationship,
                &format!("{}->{}", relationship.from, relationship.to),
            );
        }
        for summary in &bundle.summaries {
            bump(RecallSource::Summary, &summary.summary_id);
        }
        let usage_recorded = touched.len();
        let updates: Vec<MemoryUsage> = touched
            .iter()
            .filter_map(|key| usage.get(key).cloned())
            .collect();
        let receipt = TriggerReceipt {
            trigger_id: trigger_id.clone().unwrap_or_default(),
            actor_id: actor_id.clone(),
            request_sha256,
            recalled_turn: turn,
            recalled_game_time: now,
        };
        if write_mode == StateWriteMode::Deferred {
            // 批量调用由外层保留整批前快照；这里只更新内存，最后统一写盘。
            Self::apply_trigger_usage(&mut self.state, updates, trigger_id.as_deref(), receipt);
            return Ok(TriggeredRecall {
                trigger: request.trigger,
                bundle,
                reminders,
                step_reminders,
                usage_recorded,
                trigger_id,
                replayed: false,
            });
        }
        let mut next = self.state.clone();
        Self::apply_trigger_usage(&mut next, updates, trigger_id.as_deref(), receipt);
        self.write_state(&next)?;
        self.state = next;
        Ok(TriggeredRecall {
            trigger: request.trigger,
            bundle,
            reminders,
            step_reminders,
            usage_recorded,
            trigger_id,
            replayed: false,
        })
    }

    fn apply_trigger_usage(
        state: &mut GameStateFile,
        updates: Vec<MemoryUsage>,
        trigger_id: Option<&str>,
        receipt: TriggerReceipt,
    ) {
        if let Some(pending) = state.pending.as_mut() {
            for update in updates {
                pending.usage_upserts.insert(
                    usage_key(&update.actor_id, update.source, &update.memory_id),
                    update,
                );
            }
            if let Some(id) = trigger_id {
                pending.trigger_receipts.insert(id.to_string(), receipt);
            }
        } else {
            for update in updates {
                state.current.memory_usage.insert(
                    usage_key(&update.actor_id, update.source, &update.memory_id),
                    update,
                );
            }
            if let Some(id) = trigger_id {
                state
                    .current
                    .trigger_receipts
                    .insert(id.to_string(), receipt);
            }
        }
    }

    // ------------------------------------------------------------------
    // 幂等事件入口 / 因果元数据
    // ------------------------------------------------------------------

    /// 以调用方去重键记录一条 Episode；同一键 + 同一正文幂等返回原回执，不新增事件。
    ///
    /// 同一键但正文 / 来源 / 父事件 / 序号不同会返回 `InvalidInput`。父事件必须已提交或
    /// 在本回合更早通过该入口 / `record_episode` 缓冲，形成明确因果链。
    pub fn ingest_event(&mut self, mut request: EventIngestRequest) -> Result<EventIngestResult> {
        let key = request.idempotency_key.trim().to_string();
        if key.is_empty() || key.len() > 512 {
            return Err(MemoryError::InvalidInput(
                "idempotency_key 必须为 1~512 字节的非空字符串".into(),
            ));
        }
        let raw_payload_sha256 = util::sha256_hex(serde_json::to_vec(&request.episode)?);
        let source_event_id = match request.source_event_id.as_deref().map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "source_event_id 不能为空字符串".into(),
                ));
            }
            Some(value) => Some(value.to_string()),
            None => None,
        };
        let mut parent_event_ids = Vec::new();
        let mut seen = BTreeSet::new();
        for raw in &request.parent_event_ids {
            let parent = raw.trim();
            if parent.is_empty() {
                return Err(MemoryError::InvalidInput(
                    "parent_event_ids 不能包含空字符串".into(),
                ));
            }
            if !seen.insert(parent.to_string()) {
                return Err(MemoryError::InvalidInput(format!(
                    "parent_event_ids 重复引用 `{parent}`"
                )));
            }
            parent_event_ids.push(parent.to_string());
        }
        let inline_causes: Vec<String> = request
            .episode
            .caused_by
            .iter()
            .map(|value| value.trim().to_string())
            .collect();
        let effective_causes = if parent_event_ids.is_empty() {
            inline_causes.clone()
        } else if inline_causes.is_empty() || inline_causes == parent_event_ids {
            parent_event_ids.clone()
        } else {
            return Err(MemoryError::InvalidInput(
                "Episode.caused_by 与 parent_event_ids 同时提供时必须完全一致；拒绝记录含糊的因果边"
                    .into(),
            ));
        };
        let mut canonical_episode = request.episode.clone();
        canonical_episode.caused_by = effective_causes.clone();
        let payload_sha256 = util::sha256_hex(serde_json::to_vec(&canonical_episode)?);
        // v0.8.1 只通过 parent_event_ids 传边，原始 Episode 不带 caused_by。升级后
        // 调用方改用推荐的内联字段时，应仍能重放同一有效正文；只额外接受“仅移除
        // 内联 causes 后”的旧哈希，并仍由下方的有效父列表相等比较约束语义。
        let mut legacy_episode = request.episode.clone();
        legacy_episode.caused_by.clear();
        let legacy_payload_sha256 = util::sha256_hex(serde_json::to_vec(&legacy_episode)?);
        let existing = self.effective_receipts();
        if let Some(receipt) = existing.get(&key) {
            let payload_matches = receipt.payload_sha256 == payload_sha256
                || receipt.payload_sha256 == raw_payload_sha256
                || receipt.payload_sha256 == legacy_payload_sha256;
            if !payload_matches
                || receipt.source_event_id != source_event_id
                || receipt.parent_event_ids != effective_causes
                || receipt.sequence != request.sequence
            {
                return Err(MemoryError::InvalidInput(format!(
                    "idempotency_key `{key}` 已用于另一条 Episode 正文或不同的来源 / 父事件 / 序号；拒绝静默复用"
                )));
            }
            return Ok(EventIngestResult {
                receipt: receipt.clone(),
                replayed: true,
            });
        }
        let pending = self.pending_turn_for_mutation()?.clone();
        let turn = pending.turn_id;
        let now = pending.game_time;
        for parent in &effective_causes {
            self.require_pending_episode(parent)?;
        }
        request.episode.caused_by = effective_causes.clone();
        let episode = self.prepare_episode_request(request.episode)?;
        let episode_id = episode
            .episode_id
            .clone()
            .ok_or_else(|| MemoryError::Corrupt("准备 Episode 后缺少 ID".into()))?;
        if effective_causes.iter().any(|parent| parent == &episode_id) {
            return Err(MemoryError::InvalidInput(
                "事件不能把自己列为因果父事件".into(),
            ));
        }
        let receipt = EventReceipt {
            idempotency_key: key.clone(),
            episode_id,
            source_event_id,
            parent_event_ids: effective_causes,
            sequence: request.sequence,
            payload_sha256,
            ingested_turn: turn,
            ingested_game_time: now,
        };
        let mut next = self.state.clone();
        let pending = next.pending.as_mut().expect("已确认打开回合");
        pending
            .memory_ops
            .push(PendingMemoryOp::RecordEpisode { request: episode });
        pending.event_receipts.insert(key, receipt.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(EventIngestResult {
            receipt,
            replayed: false,
        })
    }

    /// 已提交幂等事件回执列表。
    pub fn event_receipts(&self) -> Vec<EventReceipt> {
        self.state
            .current
            .event_receipts
            .values()
            .cloned()
            .collect()
    }

    /// 按 Episode ID 查找已提交因果回执。
    pub fn event_receipt_for_episode(&self, episode_id: &str) -> Option<&EventReceipt> {
        self.state
            .current
            .event_receipts
            .values()
            .find(|receipt| receipt.episode_id == episode_id.trim())
    }

    /// 旧版本把因果父 ID 只记在 EventReceipt；新 Episode 才内建 `caused_by`。
    /// 读取投影时对缺少内建边的旧事件回退到回执，绝不因升级把旧因果图读丢。
    pub(super) fn episode_causes_with_receipts(
        episode: &Episode,
        receipts: &BTreeMap<String, EventReceipt>,
    ) -> Vec<String> {
        if !episode.caused_by.is_empty() {
            return episode.caused_by.clone();
        }
        receipts
            .values()
            .find(|receipt| receipt.episode_id == episode.episode_id)
            .map(|receipt| receipt.parent_event_ids.clone())
            .unwrap_or_default()
    }

    /// 查询一条事件的直接前置与直接结果；包含已提交及本回合有效缓冲的事件。
    ///
    /// 这是对显式 `Episode.caused_by` 边的只读邻接查询，不解析摘要、不推断未声明原因，
    /// 也不做传递闭包。结果可能包含已归档、已撤回或已更正而保留的历史事件；因果记录
    /// 不是“这些原因都真实成立”的证明。`NotFound` 表示已提交和缓冲视图都没有该 ID。
    pub fn episode_causality(&self, episode_id: &str) -> Result<EpisodeCausality> {
        let episode_id = episode_id.trim();
        if episode_id.is_empty() {
            return Err(MemoryError::InvalidInput(
                "episode_id 必须为非空字符串".into(),
            ));
        }
        let receipts = self.effective_receipts();
        let pending_causes = self.state.pending.as_ref().and_then(|pending| {
            pending
                .memory_ops
                .iter()
                .rev()
                .find_map(|operation| match operation {
                    PendingMemoryOp::RecordEpisode { request }
                        if request.episode_id.as_deref() == Some(episode_id) =>
                    {
                        Some(request.caused_by.clone())
                    }
                    _ => None,
                })
        });
        let hub_episode = self.hub.get_episode(episode_id);
        if pending_causes.is_none() && hub_episode.is_none() {
            return Err(MemoryError::NotFound(format!(
                "Episode `{episode_id}` 不存在"
            )));
        }
        let causes =
            if let Some(causes) = pending_causes.as_ref().filter(|causes| !causes.is_empty()) {
                causes.clone()
            } else if pending_causes.is_some() {
                // 只有当前 pending 回执能补它的旧形状父边；已删除旧事件的已提交回执
                // 不能让同名的新 pending 事件继承不存在历史。
                self.state
                    .pending
                    .as_ref()
                    .and_then(|pending| {
                        pending
                            .event_receipts
                            .values()
                            .find(|receipt| receipt.episode_id == episode_id)
                    })
                    .map(|receipt| receipt.parent_event_ids.clone())
                    .unwrap_or_default()
            } else {
                Self::episode_causes_with_receipts(
                    hub_episode.expect("已确认已提交 Episode 存在"),
                    &self.state.current.event_receipts,
                )
            };
        let mut outcomes = BTreeSet::new();
        if let Some(pending) = &self.state.pending {
            for operation in &pending.memory_ops {
                if let PendingMemoryOp::RecordEpisode { request } = operation {
                    if request.caused_by.iter().any(|cause| cause == episode_id) {
                        if let Some(outcome_id) = request.episode_id.as_deref() {
                            if outcome_id != episode_id {
                                outcomes.insert(outcome_id.to_string());
                            }
                        }
                    }
                }
            }
        }
        // 旧版 pending 的父边只在回执里，尚未提交也必须能在当前因果视图中读到。
        for receipt in receipts.values() {
            if receipt
                .parent_event_ids
                .iter()
                .any(|cause| cause == episode_id)
                && receipt.episode_id != episode_id
            {
                outcomes.insert(receipt.episode_id.clone());
            }
        }
        for episode in self.hub.list_episodes(None) {
            // 旧事件可能没有内建边，但接收它的已提交回执仍保存了父事件。
            let causes =
                Self::episode_causes_with_receipts(&episode, &self.state.current.event_receipts);
            if causes.iter().any(|cause| cause == episode_id) && episode.episode_id != episode_id {
                outcomes.insert(episode.episode_id.clone());
            }
        }
        // 删除 Episode 不会删除历史回执；回执只能补现有事件 / 当前 pending 的边，
        // 不能把已经不存在的 Episode ID 重新列为结果。
        let pending_episode_ids: BTreeSet<&str> = self
            .state
            .pending
            .iter()
            .flat_map(|pending| pending.memory_ops.iter())
            .filter_map(|operation| match operation {
                PendingMemoryOp::RecordEpisode { request } => request.episode_id.as_deref(),
                PendingMemoryOp::Remember { .. } => None,
            })
            .collect();
        outcomes.retain(|outcome_id| {
            pending_episode_ids.contains(outcome_id.as_str())
                || self.hub.get_episode(outcome_id).is_some()
        });
        Ok(EpisodeCausality {
            episode_id: episode_id.to_string(),
            cause_episode_ids: causes,
            outcome_episode_ids: outcomes.into_iter().collect(),
        })
    }

    // ------------------------------------------------------------------
    // 承诺计划步骤与历史
    // ------------------------------------------------------------------

    /// 用证据结算一条承诺 / 计划（Fulfilled / Broken / Cancelled / Expired）。
    ///
    /// Fulfilled / Broken 至少需要一条已提交或本回合更早缓冲的 Episode 证据；
    /// 原因与证据同时写入历史，避免“关系 / 承诺变了但不知道为什么”。
    pub fn settle_commitment(
        &mut self,
        commitment_id: &str,
        status: CommitmentStatus,
        reason: &str,
        evidence_episode_ids: Vec<String>,
    ) -> Result<Commitment> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let id = commitment_id.trim();
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(MemoryError::InvalidInput(
                "承诺结算 reason 必须为非空字符串".into(),
            ));
        }
        if status == CommitmentStatus::Open {
            return Err(MemoryError::InvalidInput(
                "settle_commitment 不能把承诺结算为 Open".into(),
            ));
        }
        let mut evidence = Vec::new();
        let mut seen = BTreeSet::new();
        for raw in evidence_episode_ids {
            let episode_id = raw.trim();
            if episode_id.is_empty() {
                return Err(MemoryError::InvalidInput(
                    "承诺结算证据不能包含空字符串".into(),
                ));
            }
            if !seen.insert(episode_id.to_string()) {
                return Err(MemoryError::InvalidInput(format!(
                    "承诺结算证据重复引用 `{episode_id}`"
                )));
            }
            self.require_pending_episode(episode_id)?;
            if self
                .effective_episode_corrections()
                .contains_key(episode_id)
            {
                return Err(MemoryError::InvalidInput(format!(
                    "承诺结算不能引用已撤回 / 更正的 Episode `{episode_id}`"
                )));
            }
            evidence.push(episode_id.to_string());
        }
        if matches!(
            status,
            CommitmentStatus::Fulfilled | CommitmentStatus::Broken
        ) && evidence.is_empty()
        {
            return Err(MemoryError::InvalidInput(
                "Fulfilled / Broken 结算至少需要一条 Episode 证据".into(),
            ));
        }
        let mut commitment = self
            .find_commitment_in_pending(&pending, id)
            .ok_or_else(|| MemoryError::NotFound(format!("承诺 `{id}` 不存在")))?;
        if commitment.status == status {
            let same_reason = commitment.last_resolution_reason.as_deref() == Some(reason);
            let same_evidence = self
                .state
                .current
                .commitment_events
                .iter()
                .chain(pending.commitment_events.iter())
                .rev()
                .find(|event| {
                    event.commitment_id == id
                        && event.kind == CommitmentEventKind::StatusChanged
                        && event.to_status == status
                })
                .is_some_and(|event| {
                    let mut existing = event.evidence_episode_ids.clone();
                    let mut requested = evidence.clone();
                    existing.sort();
                    requested.sort();
                    existing == requested
                });
            if same_reason && same_evidence {
                return Ok(commitment);
            }
            return Err(MemoryError::InvalidInput(format!(
                "承诺 `{id}` 已完成相同结果结算，但本次原因 / 证据不同；已关闭承诺不能再次改写"
            )));
        }
        if commitment.status != CommitmentStatus::Open {
            return Err(MemoryError::InvalidInput(format!(
                "承诺 `{id}` 已处于 {:?}；请新建承诺而不是改写历史结算",
                commitment.status
            )));
        }
        let from_status = commitment.status;
        commitment.status = status;
        commitment.last_resolution_reason = Some(reason.to_string());
        commitment.updated_turn = pending.turn_id;
        let mut event = self.make_commitment_event(
            id,
            CommitmentEventKind::StatusChanged,
            Some(from_status),
            status,
            Some(reason.to_string()),
            Some(format!("settled:{reason}")),
            pending.turn_id,
            pending.game_time,
        );
        event.evidence_episode_ids = evidence;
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

    fn find_commitment_in_pending(
        &self,
        pending: &PendingTurn,
        commitment_id: &str,
    ) -> Option<Commitment> {
        pending
            .commitment_upserts
            .get(commitment_id)
            .or_else(|| self.state.current.commitments.get(commitment_id))
            .cloned()
    }

    /// 给一条仍为 Open 的承诺 / 计划追加一个有序步骤并写历史。
    pub fn add_commitment_step(
        &mut self,
        commitment_id: &str,
        request: CommitmentStepRequest,
    ) -> Result<Commitment> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let id = commitment_id.trim();
        let mut commitment = self
            .find_commitment_in_pending(&pending, id)
            .ok_or_else(|| MemoryError::NotFound(format!("承诺 `{id}` 不存在")))?;
        if commitment.status != CommitmentStatus::Open {
            return Err(MemoryError::InvalidInput(format!(
                "承诺 `{id}` 当前不是 Open，不能追加计划步骤"
            )));
        }
        let made_at = commitment.made_at_game_time;
        let mut normalized = self.normalize_commitment_steps(&pending, vec![request], made_at)?;
        let step = normalized.pop().expect("一个请求恰好生成一个步骤");
        if commitment
            .steps
            .iter()
            .any(|existing| existing.step_id == step.step_id)
        {
            return Err(MemoryError::InvalidInput(format!(
                "承诺 `{id}` 已存在步骤 `{}`",
                step.step_id
            )));
        }
        let detail = format!("add:{}:{}", step.step_id, step.description);
        commitment.steps.push(step);
        commitment.updated_turn = pending.turn_id;
        let event = self.make_commitment_event(
            id,
            CommitmentEventKind::StepChanged,
            Some(commitment.status),
            commitment.status,
            None,
            Some(detail),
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

    /// 更新一个计划步骤的状态，记录可选说明并追加承诺历史。
    pub fn update_commitment_step(
        &mut self,
        commitment_id: &str,
        step_id: &str,
        status: CommitmentStepStatus,
        note: Option<&str>,
    ) -> Result<Commitment> {
        let pending = self.pending_turn_for_mutation()?.clone();
        let id = commitment_id.trim();
        let step_id = step_id.trim();
        let mut commitment = self
            .find_commitment_in_pending(&pending, id)
            .ok_or_else(|| MemoryError::NotFound(format!("承诺 `{id}` 不存在")))?;
        if commitment.status != CommitmentStatus::Open {
            return Err(MemoryError::InvalidInput(format!(
                "承诺 `{id}` 当前不是 Open，不能更新计划步骤"
            )));
        }
        let note = match note.map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "步骤变更 note 不能是空字符串；不提供请传 None".into(),
                ));
            }
            value => value.map(str::to_string),
        };
        let Some(step) = commitment
            .steps
            .iter_mut()
            .find(|step| step.step_id == step_id)
        else {
            return Err(MemoryError::NotFound(format!(
                "承诺 `{id}` 没有步骤 `{step_id}`"
            )));
        };
        if step.status == status {
            return Ok(commitment);
        }
        let from_status = step.status;
        step.status = status;
        step.updated_turn = Some(pending.turn_id);
        step.note = note.clone();
        commitment.updated_turn = pending.turn_id;
        let detail = format!("step:{step_id}:{from_status:?}->{status:?}");
        let event = self.make_commitment_event(
            id,
            CommitmentEventKind::StepChanged,
            Some(commitment.status),
            commitment.status,
            note,
            Some(detail),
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

    // ------------------------------------------------------------------
    // 计划步骤辅助
    // ------------------------------------------------------------------

    /// 规范化新承诺携带的步骤并分配稳定 ID；只在准备创建承诺时调用。
    pub(super) fn normalize_commitment_steps(
        &self,
        pending: &PendingTurn,
        requests: Vec<CommitmentStepRequest>,
        made_at: i64,
    ) -> Result<Vec<CommitmentStep>> {
        let mut steps = Vec::with_capacity(requests.len());
        let mut seen = BTreeSet::new();
        for request in requests {
            let description = request.description.trim().to_string();
            if description.is_empty() {
                return Err(MemoryError::InvalidInput(
                    "计划步骤 description 不能为空".into(),
                ));
            }
            if request.due_at.is_some_and(|due| due < made_at) {
                return Err(MemoryError::InvalidInput(
                    "计划步骤 due_at 不能早于承诺 made_at".into(),
                ));
            }
            let condition = match request.condition.as_deref().map(str::trim) {
                Some("") => {
                    return Err(MemoryError::InvalidInput(
                        "计划步骤 condition 不能是空字符串".into(),
                    ));
                }
                value => value.map(str::to_string),
            };
            let step_id = match request.step_id.as_deref().map(str::trim) {
                Some("") => {
                    return Err(MemoryError::InvalidInput(
                        "计划步骤 step_id 不能为空字符串".into(),
                    ));
                }
                Some(id) => id.to_string(),
                None => self.next_auto_id("cs", "commitment_step", |candidate| {
                    pending
                        .commitment_upserts
                        .values()
                        .any(|item| item.steps.iter().any(|step| step.step_id == candidate))
                        || steps
                            .iter()
                            .any(|step: &CommitmentStep| step.step_id == candidate)
                }),
            };
            if !seen.insert(step_id.clone()) {
                return Err(MemoryError::InvalidInput(format!(
                    "同一承诺内计划步骤 ID `{step_id}` 重复"
                )));
            }
            steps.push(CommitmentStep {
                step_id,
                description,
                condition,
                optional: request.optional,
                due_at: request.due_at,
                status: CommitmentStepStatus::Pending,
                updated_turn: None,
                note: None,
            });
        }
        Ok(steps)
    }
}
