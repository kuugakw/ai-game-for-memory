//! Episode 的事实性撤回 / 更正，以及引用它的 Active 摘要失效级联。
//!
//! 作为 `cognition` 的子模块，复用父模块的有效视图与回合写保护；只修改本回合
//! pending 状态并经受保护的状态写入口持久化，不复制 Episode 或直接写 Hub。

use super::*;

impl GameMemory {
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
}
