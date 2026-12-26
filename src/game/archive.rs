//! 存档 / 读档与中断恢复编排。
//!
//! `GameArchive` 是对 `GameMemory` 的短生命周期独占借用：它编排 Hub checkpoint、自动保护槽、
//! 恢复意图与宿主负载确认门，但不拥有第二份状态、锁或磁盘格式。

use super::*;
use std::ops::{Deref, DerefMut};

/// 一次存档 / 读档 / 恢复流程的操作句柄；不实现 Drop，也不在析构时隐式提交。
pub(super) struct GameArchive<'a> {
    game: &'a mut GameMemory,
}

impl<'a> GameArchive<'a> {
    pub(super) fn new(game: &'a mut GameMemory) -> Self {
        Self { game }
    }

    // 保存：先建 Hub checkpoint，再把槽绑定和游戏快照一起写入 state.json。
    /// 保存一个游戏槽：为全部 MemoryHub 业务层建 checkpoint，并在同一槽内保存角色 / 关系 /
    /// 承诺 / 场景 / 回合快照。存在未提交回合时拒绝。
    pub(super) fn save_game(
        &mut self,
        save_id: &str,
        label: Option<&str>,
    ) -> Result<GameSaveReport> {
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
    pub(super) fn save_game_with_host_state(
        &mut self,
        save_id: &str,
        label: Option<&str>,
        host_state: HostStateRef,
    ) -> Result<GameSaveReport> {
        validate_host_state_ref(&host_state)?;
        self.save_game_internal(save_id, label, false, Some(host_state), None)
    }

    pub(super) fn save_game_internal(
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
    // 读档：先写恢复意图与安全槽，再替换 Hub，最后写回目标快照。
    /// 读取保存槽：先记录恢复意图，再恢复 MemoryHub checkpoint，最后原子写回游戏层快照。
    ///
    /// 读取前会把当前完整游戏状态自动保存为一个 `__safety_*` 槽；返回的 `safety_save_id`
    /// 可通过 `load_game` 整体回到读档前。中途退出时下次打开会按恢复意图重试；有未提交回合时拒绝。
    pub(super) fn load_game(&mut self, save_id: &str) -> Result<GameLoadReport> {
        self.load_game_internal(save_id, false)
    }

    pub(super) fn load_game_internal(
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

    pub(super) fn recover_pending_load(&mut self) -> Result<()> {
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
        self.store.refresh_limits_after_recovery()?;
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
}

impl Deref for GameArchive<'_> {
    type Target = GameMemory;

    fn deref(&self) -> &Self::Target {
        self.game
    }
}

impl DerefMut for GameArchive<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.game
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
