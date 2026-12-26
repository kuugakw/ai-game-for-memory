//! 游戏社交领域编排：承诺、关系态度、派系声望、地点连接与对应历史。
//!
//! 这些方法只操作 `GameMemory` 的缓冲 / 提交可见状态，不拥有第二条持久化通道；
//! `GameMemory` 的状态仓库、Hub 隔离门与回合提交流程仍是唯一入口。

use super::*;

impl GameMemory {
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

    pub(super) fn next_commitment_event_id(&self, pending_events: &[CommitmentEvent]) -> String {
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
    pub(super) fn make_commitment_event(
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

    pub(super) fn effective_relationship(
        &self,
        pending: &PendingTurn,
        key: &str,
    ) -> Option<Relationship> {
        // 与 overlay / commit 投影一致：显式 upsert 胜同 key 的 delete。
        if let Some(relationship) = pending.relationship_upserts.get(key) {
            return Some(relationship.clone());
        }
        if pending.relationship_deletes.contains(key) {
            return None;
        }
        self.state.current.relationships.get(key).cloned()
    }

    pub(super) fn effective_faction_reputations_for_actor(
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
}
