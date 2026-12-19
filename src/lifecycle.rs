//! 记忆生命周期：重要度、强化、衰减与不破坏性归档的共享类型。
//!
//! 这里不自动调度时间：宿主在游戏推进到某个 `game_time` 时显式调用生命周期清理。
//! 归档只改状态、不删除 JSON；`reinforce_*` 可重新激活并强化。

use serde::{Deserialize, Serialize};

use crate::error::{MemoryError, Result};

/// 重要度的最小值。
pub const MIN_MEMORY_IMPORTANCE: u8 = 1;
/// 重要度的最大值。
pub const MAX_MEMORY_IMPORTANCE: u8 = 5;
/// 缺省重要度，与 Episode 的既有默认值一致。
pub const DEFAULT_MEMORY_IMPORTANCE: u8 = 3;

/// 生命周期状态；归档不等于删除。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleStatus {
    /// 正常参与默认检索。
    #[default]
    Active,
    /// 软归档：文件与完整内容保留，默认检索跳过。
    Archived,
}

/// 校验重要度在 `1..=5`。
pub fn validate_importance(importance: u8) -> Result<()> {
    if (MIN_MEMORY_IMPORTANCE..=MAX_MEMORY_IMPORTANCE).contains(&importance) {
        Ok(())
    } else {
        Err(MemoryError::InvalidInput(format!(
            "importance 必须在 {MIN_MEMORY_IMPORTANCE}..={MAX_MEMORY_IMPORTANCE} 范围内"
        )))
    }
}

/// 宿主显式提供的衰减 / 归档策略。
///
/// - `stale_after`：距上次强化（没有强化则距已知起点）多少个游戏时间单位后开始每过一个周期衰减 1 级；
///   必须大于 0。
/// - `archive_at_or_below`：衰减后的有效重要度不高于此值时归档；`0` 关闭“因衰减而归档”。
/// - `archive_expired`：到 `game_time` 已过知识有效期上界的条目是否归档。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecyclePolicy {
    /// 衰减一个等级所需的游戏时间刻度数。
    pub stale_after: i64,
    /// 衰减后的有效重要度不高于该值时归档；0 表示不因衰减归档。
    pub archive_at_or_below: u8,
    /// 是否归档已经过期（`valid_until < game_time`）的知识。
    pub archive_expired: bool,
}

impl LifecyclePolicy {
    /// 创建默认策略：每 `stale_after` 个刻度衰减一级，衰减到 1 级才归档，过期知识归档。
    pub fn new(stale_after: i64) -> Self {
        Self {
            stale_after,
            archive_at_or_below: 1,
            archive_expired: true,
        }
    }

    /// 设置“衰减后的有效重要度 ≤ 此值”时归档；0 关闭衰减归档。
    pub fn archive_at_or_below(mut self, importance: u8) -> Self {
        self.archive_at_or_below = importance;
        self
    }

    /// 设置是否归档已过期知识。
    pub fn archive_expired(mut self, archive: bool) -> Self {
        self.archive_expired = archive;
        self
    }

    /// 校验策略参数。
    pub fn validate(&self) -> Result<()> {
        if self.stale_after <= 0 {
            return Err(MemoryError::InvalidInput(
                "lifecycle stale_after 必须大于 0".into(),
            ));
        }
        if self.archive_at_or_below > MAX_MEMORY_IMPORTANCE {
            return Err(MemoryError::InvalidInput(format!(
                "archive_at_or_below 必须在 0..={MAX_MEMORY_IMPORTANCE} 范围内"
            )));
        }
        Ok(())
    }
}

/// 为什么被软归档。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleArchiveReason {
    /// `valid_until` 已早于本次游戏时间。
    Expired,
    /// 长期未强化，衰减后的有效重要度触达归档阈值。
    Decayed,
}

/// 报告中的一条归档记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleArchivedItem {
    /// 知识 `doc_id` 或 `episode_id`。
    pub id: String,
    /// 归档原因。
    pub reason: LifecycleArchiveReason,
    /// 按本次游戏时间计算的有效重要度（不写回原字段）。
    pub effective_importance: u8,
    /// 距强化锚点已经历的完整衰减周期数。
    pub decay_steps: u32,
}

/// `MemoryHub::apply_memory_lifecycle` 的汇总报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleReport {
    /// 本次评估使用的游戏内时间。
    pub game_time: i64,
    /// 本次从 Active 归档的知识。
    pub archived_knowledge: Vec<LifecycleArchivedItem>,
    /// 本次从 Active 归档的 Episode。
    pub archived_episodes: Vec<LifecycleArchivedItem>,
    /// 因 pinned 跳过自动归档的知识数量。
    pub skipped_pinned_knowledge: usize,
    /// 因 pinned 跳过自动归档的 Episode 数量。
    pub skipped_pinned_episodes: usize,
    /// 清理后仍为 Active 的知识数量。
    pub active_knowledge: usize,
    /// 清理后仍为 Active 的 Episode 数量。
    pub active_episodes: usize,
}

/// 计算距强化锚点的完整衰减周期数；锚点为 None 表示没有起点，不衰减。
pub(crate) fn decay_steps(anchor: Option<i64>, game_time: i64, stale_after: i64) -> u32 {
    let Some(anchor) = anchor else {
        return 0;
    };
    if stale_after <= 0 || game_time <= anchor {
        return 0;
    }
    let elapsed = (game_time as i128) - (anchor as i128);
    let steps = elapsed / (stale_after as i128);
    steps.clamp(0, u32::MAX as i128) as u32
}

/// 每个衰减周期降低一级，最低保持 1 级；只是计算值，不改写原始重要度。
pub(crate) fn decayed_importance(importance: u8, steps: u32) -> u8 {
    importance
        .saturating_sub(steps.min(u8::MAX as u32) as u8)
        .max(MIN_MEMORY_IMPORTANCE)
}
