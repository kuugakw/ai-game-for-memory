//! 单个游戏回合的提交事务。
//!
//! 这里独占提交步骤的顺序：持久化提交门、按 pending 顺序写 Hub、投影附加账本、最后
//! 原子写回游戏状态。`GameMemory` 只保留回合缓冲 API 与方法入口；本模块不改变
//! “Hub 可重放、游戏状态最后落盘”的跨文件恢复语义。

use super::*;
use std::ops::{Deref, DerefMut};

/// 对 `GameMemory` 的独占、短生命周期借用以执行一次提交或提交前投影。
///
/// 它没有独立的磁盘状态或锁；所有权仍属于 `GameMemory`。把提交流程放在这里是为了让
/// “哪些步骤属于一个回合事务、按什么顺序做”不再散落在游戏层主模块。
pub(super) struct TurnTransaction<'a> {
    game: &'a mut GameMemory,
}

impl<'a> TurnTransaction<'a> {
    pub(super) fn new(game: &'a mut GameMemory) -> Self {
        Self { game }
    }

    pub(super) fn commit(mut self) -> Result<TurnCommitReport> {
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
            self.state
                .pending
                .as_mut()
                .expect("已确认 pending 存在")
                .commit_started = true;
            if let Err(err) = self.write_current_state() {
                self.state
                    .pending
                    .as_mut()
                    .expect("已确认 pending 仍存在")
                    .commit_started = false;
                return Err(err);
            }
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

        // 提交门已经持久化；暂时取出 pending 后再克隆，避免为最终快照复制整份
        // 待应用数据。Hub 写入或最终落盘失败时把未经消费的原 pending 放回内存，
        // 与磁盘上 commit_started 的状态保持一致。
        let live_pending = self.state.pending.take().expect("已确认 pending 仍存在");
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
        // 附加账本一次取走；核心回合字段仍在 pending 中供报告与清理使用。
        let applied = pending.continuity.clone();
        next.current.commitments.extend(pending.commitment_upserts);
        for key in &applied.relationship_deletes {
            next.current.relationships.remove(key);
        }
        next.current
            .relationships
            .extend(pending.relationship_upserts);
        next.current.continuity.apply_pending(applied);
        next.current.turn = pending.turn_id;
        next.current.game_time = pending.game_time;
        if let Err(err) = self.write_state(&next) {
            self.state.pending = Some(live_pending);
            return Err(err);
        }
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
}

impl Deref for TurnTransaction<'_> {
    type Target = GameMemory;

    fn deref(&self) -> &Self::Target {
        self.game
    }
}

impl DerefMut for TurnTransaction<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.game
    }
}
