//! 角色认知、触发召回、叙事摘要、使用强度与幂等事件入口。

use super::*;

struct NormalizedSummary {
    title: String,
    summary: String,
    scope: String,
    episode_ids: Vec<String>,
    tags: Vec<String>,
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
        let mut commitments = self.state.current.commitments.clone();
        if let Some(pending) = &self.state.pending {
            commitments.extend(pending.commitment_upserts.clone());
        }
        commitments
    }

    pub(super) fn effective_relationships(&self) -> BTreeMap<String, Relationship> {
        let mut relationships = self.state.current.relationships.clone();
        if let Some(pending) = &self.state.pending {
            for key in &pending.relationship_deletes {
                relationships.remove(key);
            }
            relationships.extend(pending.relationship_upserts.clone());
        }
        relationships
    }

    pub(super) fn effective_usage(&self) -> BTreeMap<String, MemoryUsage> {
        let mut usage = self.state.current.memory_usage.clone();
        if let Some(pending) = &self.state.pending {
            usage.extend(pending.usage_upserts.clone());
        }
        usage
    }

    pub(super) fn effective_observations(&self) -> BTreeMap<String, Observation> {
        let mut observations = self.state.current.observations.clone();
        if let Some(pending) = &self.state.pending {
            observations.extend(pending.observation_upserts.clone());
        }
        observations
    }

    pub(super) fn effective_summaries(&self) -> BTreeMap<String, StorySummary> {
        let mut summaries = self.state.current.summaries.clone();
        if let Some(pending) = &self.state.pending {
            summaries.extend(pending.summary_upserts.clone());
        }
        summaries
    }

    pub(super) fn effective_receipts(&self) -> BTreeMap<String, EventReceipt> {
        let mut receipts = self.state.current.event_receipts.clone();
        if let Some(pending) = &self.state.pending {
            receipts.extend(pending.event_receipts.clone());
        }
        receipts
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
        let pending = self.pending_turn()?;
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
        if self.effective_observations().values().any(|observation| {
            observation.actor_id == actor_id
                && observation.episode_id == episode_id
                && observation.status == ObservationStatus::Active
        }) {
            return Err(MemoryError::InvalidInput(format!(
                "角色 `{actor_id}` 已有事件 `{episode_id}` 的 Active 观察；多个来源请合并进 source_note，或先撤回后重新观察"
            )));
        }
        let (_, episode_game_time) = self.require_pending_episode(&episode_id)?;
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
            actor_id,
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

    /// 撤回一条观察：默认召回不再使用，但记录仍保留；重复撤回幂等。
    pub fn retract_observation(
        &mut self,
        observation_id: &str,
        reason: Option<&str>,
    ) -> Result<Observation> {
        let pending = self.pending_turn()?;
        let id = observation_id.trim();
        let mut observation = pending
            .observation_upserts
            .get(id)
            .or_else(|| self.state.current.observations.get(id))
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("观察 `{id}` 不存在")))?;
        if observation.status == ObservationStatus::Retracted {
            return Ok(observation);
        }
        let reason = match reason.map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "撤回原因不能是空字符串；不提供请传 None".into(),
                ));
            }
            value => value.map(str::to_string),
        };
        observation.status = ObservationStatus::Retracted;
        observation.updated_turn = pending.turn_id;
        observation.retracted_turn = Some(pending.turn_id);
        observation.retraction_reason = reason;
        let mut next = self.state.clone();
        next.pending
            .as_mut()
            .expect("已确认打开回合")
            .observation_upserts
            .insert(id.to_string(), observation.clone());
        self.write_state(&next)?;
        self.state = next;
        Ok(observation)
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
        Ok(NormalizedSummary {
            title,
            summary,
            scope,
            episode_ids,
            tags,
        })
    }

    fn find_summary(&self, summary_id: &str) -> Option<&StorySummary> {
        self.state
            .pending
            .as_ref()
            .and_then(|pending| pending.summary_upserts.get(summary_id))
            .or_else(|| self.state.current.summaries.get(summary_id))
    }

    /// 缓冲新建或修订一条章节 / 任务摘要；证据必须是已提交或本回合更早缓冲的 Episode。
    ///
    /// 指定已存在且 Active 的 ID 会替换摘要正文 / 证据并增加 `revision`；已失效的摘要
    /// 不能复活，请新建摘要并让旧摘要 `superseded_by` 指向它。
    pub fn set_story_summary(&mut self, request: StorySummaryRequest) -> Result<StorySummary> {
        let pending = self.pending_turn()?;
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
        };
        let mut next = self.state.clone();
        next.pending
            .as_mut()
            .expect("已确认打开回合")
            .summary_upserts
            .insert(summary_id, story.clone());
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
        let pending = self.pending_turn()?;
        let id = summary_id.trim();
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(MemoryError::InvalidInput(
                "摘要失效原因必须为非空字符串".into(),
            ));
        }
        let mut summary = self
            .find_summary(id)
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("摘要 `{id}` 不存在")))?;
        if summary.status == StorySummaryStatus::Invalidated {
            return Ok(summary);
        }
        let replacement = match superseded_by.map(str::trim) {
            Some("") => {
                return Err(MemoryError::InvalidInput(
                    "superseded_by 不能是空字符串；没有替代请传 None".into(),
                ));
            }
            Some(replacement) if replacement == id => {
                return Err(MemoryError::InvalidInput("摘要不能由自己替代".into()));
            }
            Some(replacement) => {
                let target = self.find_summary(replacement).ok_or_else(|| {
                    MemoryError::NotFound(format!("替代摘要 `{replacement}` 不存在"))
                })?;
                if target.status != StorySummaryStatus::Active {
                    return Err(MemoryError::InvalidInput(
                        "superseded_by 必须指向仍为 Active 的摘要".into(),
                    ));
                }
                Some(replacement.to_string())
            }
            None => None,
        };
        summary.status = StorySummaryStatus::Invalidated;
        summary.invalidation_reason = Some(reason.to_string());
        summary.superseded_by = replacement;
        summary.updated_turn = pending.turn_id;
        summary.updated_game_time = pending.game_time;
        let mut next = self.state.clone();
        next.pending
            .as_mut()
            .expect("已确认打开回合")
            .summary_upserts
            .insert(id.to_string(), summary.clone());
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

    /// 该角色可见、仍为 Open 且在 `due_at <= 当前时间 + window` 内的承诺。
    ///
    /// `window` 可为 0（只含已到期 / 此刻到期）；负数拒绝。使用最后已提交时间，不后台调度。
    pub fn due_commitments(&self, actor_id: &str, window: i64) -> Result<Vec<Commitment>> {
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
        let effective_commitments = self.effective_commitments();
        let mut due: Vec<Commitment> = effective_commitments
            .values()
            .filter(|commitment| {
                commitment.status == CommitmentStatus::Open
                    && Self::actor_has_scope(actor, &commitment.scope)
                    && commitment.due_at.is_some_and(|due_at| due_at <= horizon)
            })
            .cloned()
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
        let effective_commitments = self.effective_commitments();
        let mut reminders = Vec::new();
        for commitment in effective_commitments.values() {
            if commitment.status != CommitmentStatus::Open
                || !Self::actor_has_scope(actor, &commitment.scope)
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
        if self.state.pending_load.is_some() {
            return Err(MemoryError::Corrupt(
                "存在未完成的读档恢复；请重新打开 GameMemory 或重试 load_game".into(),
            ));
        }
        if request.due_window < 0 {
            return Err(MemoryError::InvalidInput(
                "到期提醒窗口 due_window 不能为负数".into(),
            ));
        }
        let actor_id = request.actor_id.trim().to_string();
        if !self.state.current.actors.contains_key(&actor_id) {
            return Err(MemoryError::NotFound(format!("角色 `{actor_id}` 不存在")));
        }
        let mut options = request.options;
        if let Some(cue) = request.cue {
            options.query = cue.trim().to_string();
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
        let bundle = self.recall_for(&actor_id, &options)?;
        let reminders = self.due_commitments(&actor_id, request.due_window)?;
        let step_reminders = self.due_commitment_steps(&actor_id, request.due_window)?;

        let mut usage = self.effective_usage();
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
        let mut next = self.state.clone();
        if let Some(pending) = next.pending.as_mut() {
            for update in updates {
                pending.usage_upserts.insert(
                    usage_key(&update.actor_id, update.source, &update.memory_id),
                    update,
                );
            }
        } else {
            for update in updates {
                next.current.memory_usage.insert(
                    usage_key(&update.actor_id, update.source, &update.memory_id),
                    update,
                );
            }
        }
        self.write_state(&next)?;
        self.state = next;
        Ok(TriggeredRecall {
            trigger: request.trigger,
            bundle,
            reminders,
            step_reminders,
            usage_recorded,
        })
    }

    // ------------------------------------------------------------------
    // 幂等事件入口 / 因果元数据
    // ------------------------------------------------------------------

    /// 以调用方去重键记录一条 Episode；同一键 + 同一正文幂等返回原回执，不新增事件。
    ///
    /// 同一键但正文 / 来源 / 父事件 / 序号不同会返回 `InvalidInput`。父事件必须已提交或
    /// 在本回合更早通过该入口 / `record_episode` 缓冲，形成明确因果链。
    pub fn ingest_event(&mut self, request: EventIngestRequest) -> Result<EventIngestResult> {
        let key = request.idempotency_key.trim().to_string();
        if key.is_empty() || key.len() > 512 {
            return Err(MemoryError::InvalidInput(
                "idempotency_key 必须为 1~512 字节的非空字符串".into(),
            ));
        }
        let payload_sha256 = util::sha256_hex(serde_json::to_vec(&request.episode)?);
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
        let existing = self.effective_receipts();
        if let Some(receipt) = existing.get(&key) {
            if receipt.payload_sha256 != payload_sha256
                || receipt.source_event_id != source_event_id
                || receipt.parent_event_ids != parent_event_ids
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
        let pending = self.pending_turn()?.clone();
        let turn = pending.turn_id;
        let now = pending.game_time;
        for parent in &parent_event_ids {
            self.require_pending_episode(parent)?;
        }
        let episode = self.prepare_episode_request(request.episode)?;
        let episode_id = episode
            .episode_id
            .clone()
            .ok_or_else(|| MemoryError::Corrupt("准备 Episode 后缺少 ID".into()))?;
        if parent_event_ids.iter().any(|parent| parent == &episode_id) {
            return Err(MemoryError::InvalidInput(
                "事件不能把自己列为因果父事件".into(),
            ));
        }
        let receipt = EventReceipt {
            idempotency_key: key.clone(),
            episode_id,
            source_event_id,
            parent_event_ids,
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

    // ------------------------------------------------------------------
    // 承诺计划步骤与历史
    // ------------------------------------------------------------------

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
        let pending = self.pending_turn()?.clone();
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
        let pending = self.pending_turn()?.clone();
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
