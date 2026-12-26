//! 游戏状态不变量校验。
//!
//! 纯函数：只读取已构造状态 / 请求并返回校验错误，不写盘、不取锁、不改缓冲。
//! `GameStateStore`、回合投影、领域写入和存档入口共用同一套规则，避免各入口产生
//! 自己版本的“合法状态”。

use super::*;

pub(super) fn validate_attitude(attitude: &Attitude) -> Result<()> {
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

pub(super) fn validate_snapshot(snapshot: &GameSnapshot) -> Result<()> {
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

pub(super) fn validate_host_state_ref(reference: &HostStateRef) -> Result<()> {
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

pub(super) fn validate_state(state: &GameStateFile) -> Result<()> {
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
    if let Some(intent) = &state.pending_maintenance {
        if state.pending.is_some()
            || state.pending_load.is_some()
            || state.pending_host_apply.is_some()
        {
            return Err(MemoryError::Corrupt(
                "pending_maintenance 不能与未提交回合 / 恢复意图 / 待宿主应用同时存在".into(),
            ));
        }
        if intent.turn != state.current.turn || intent.game_time != state.current.game_time {
            return Err(MemoryError::Corrupt(
                "pending_maintenance 的回合 / 游戏时间与当前快照不一致".into(),
            ));
        }
        intent.policy.lifecycle.validate().map_err(|err| {
            MemoryError::Corrupt(format!("pending_maintenance 的生命周期策略不合法：{err}"))
        })?;
        if let Some(policy) = &intent.policy.consolidation {
            policy.validate().map_err(|err| {
                MemoryError::Corrupt(format!("pending_maintenance 的巩固策略不合法：{err}"))
            })?;
        }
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
