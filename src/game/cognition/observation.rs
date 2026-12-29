//! 角色观察的写入、派生、撤回与查询。
//!
//! 作为 `cognition` 的子模块，复用父模块的有效观察视图与受保护状态写入口。
//! 观察只记录某角色何时、经何渠道知道某 Episode，不复制 Episode 或直接写 Hub。

use super::*;

impl GameMemory {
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
}
