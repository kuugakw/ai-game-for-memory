//! 显式批量 Episode → 知识巩固：策略、结果与可解释报告。
//!
//! 这不是后台模型摘要：正文就是选中的 Episode 摘要，走既有冲突闸门与证据链；
//! 冲突只报告 `needs_confirmation`，永远不自动确认覆盖。

use serde::{Deserialize, Serialize};

use crate::error::{MemoryError, Result};
use crate::knowledge::{ConflictReason, RememberStatus};
use crate::lifecycle::validate_importance;

/// 哪些 Episode 值得自动沉淀为知识的显式策略。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsolidationPolicy {
    /// 最低剧情重要度 `1..=5`，默认 4。
    pub min_importance: u8,
    /// 写入知识的分类（非空），由宿主指定。
    pub category: String,
    /// 可选固定知识作用域；`None` 使用每条 Episode 自己的 `scope`。
    pub scope: Option<String>,
    /// 只巩固这些 Episode `kind`；空集合表示所有类型。
    pub episode_kinds: Vec<String>,
    /// 游戏时间下界（含）。
    pub from_game_time: Option<i64>,
    /// 游戏时间上界（含）。
    pub to_game_time: Option<i64>,
    /// 本次最多尝试多少条尚未关联的 Episode；必须 > 0，默认 20。
    pub max_items: usize,
    /// 是否也巩固已软归档的 Episode；默认 false。
    pub include_archived: bool,
}

impl ConsolidationPolicy {
    /// 指定知识分类，其余取安全默认：重要度 ≥4、所有 kind、所有时间、最多 20 次尝试、
    /// 跳过 Archived Episode。
    pub fn new(category: impl Into<String>) -> Self {
        Self {
            min_importance: 4,
            category: category.into(),
            scope: None,
            episode_kinds: Vec::new(),
            from_game_time: None,
            to_game_time: None,
            max_items: 20,
            include_archived: false,
        }
    }

    /// 设置最低重要度。
    pub fn min_importance(mut self, min_importance: u8) -> Self {
        self.min_importance = min_importance;
        self
    }

    /// 固定所有产出知识的作用域；不设时沿用各 Episode 的 scope。
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    /// 加入一个允许的 Episode kind。
    pub fn episode_kind(mut self, kind: impl Into<String>) -> Self {
        self.episode_kinds.push(kind.into());
        self
    }

    /// 加入多个允许的 Episode kind。
    pub fn episode_kinds<I, S>(mut self, kinds: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.episode_kinds.extend(kinds.into_iter().map(Into::into));
        self
    }

    /// 设置 Episode 游戏时间闭区间。
    pub fn game_time_range(mut self, from: i64, to: i64) -> Self {
        self.from_game_time = Some(from);
        self.to_game_time = Some(to);
        self
    }

    /// 设置本次最多尝试条数。
    pub fn max_items(mut self, max_items: usize) -> Self {
        self.max_items = max_items;
        self
    }

    /// 是否也巩固 Archived Episode。
    pub fn include_archived(mut self, include: bool) -> Self {
        self.include_archived = include;
        self
    }

    /// 校验策略参数；失败不会写入任何条目。
    pub fn validate(&self) -> Result<()> {
        validate_importance(self.min_importance)?;
        if self.category.trim().is_empty() {
            return Err(MemoryError::InvalidInput(
                "consolidation category 必须为非空字符串".into(),
            ));
        }
        if self
            .scope
            .as_deref()
            .is_some_and(|scope| scope.trim().is_empty())
        {
            return Err(MemoryError::InvalidInput(
                "consolidation scope 不能是空字符串".into(),
            ));
        }
        if self.episode_kinds.iter().any(|kind| kind.trim().is_empty()) {
            return Err(MemoryError::InvalidInput(
                "episode_kinds 不能包含空字符串".into(),
            ));
        }
        if let (Some(from), Some(to)) = (self.from_game_time, self.to_game_time) {
            if from > to {
                return Err(MemoryError::InvalidInput(
                    "consolidation game_time 区间上界不能小于下界".into(),
                ));
            }
        }
        if self.max_items == 0 {
            return Err(MemoryError::InvalidInput(
                "consolidation max_items 必须大于 0".into(),
            ));
        }
        Ok(())
    }
}

/// 一次巩固尝试的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsolidationOutcome {
    /// 新建了一条知识。
    Created,
    /// 已有同文知识，本次补上该 Episode 的证据引用。
    LinkedExisting,
    /// 已有知识被更新并关联证据（保留给既有 remember 语义；自动策略不传 confirm）。
    Updated,
    /// 命中相似 / 数值冲突，需要宿主确认；没有自动覆盖或添加证据。
    NeedsConfirmation,
}

impl ConsolidationOutcome {
    /// 规范小写字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::LinkedExisting => "linked_existing",
            Self::Updated => "updated",
            Self::NeedsConfirmation => "needs_confirmation",
        }
    }
}

/// 一条被尝试巩固的 Episode 的结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsolidationItem {
    /// 被尝试的 Episode。
    pub episode_id: String,
    /// 结果。
    pub outcome: ConsolidationOutcome,
    /// 新建 / 关联的知识 ID；冲突时为既有冲突知识（若 remember 提供）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_id: Option<String>,
    /// 冲突相似度（若适用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f64>,
    /// 冲突原因（若适用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_reason: Option<ConflictReason>,
}

/// 一次批量巩固的汇总报告。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsolidationReport {
    /// 当前全部 Episode 扫描数（含不满足策略的）。
    pub scanned_episodes: usize,
    /// 因 Archived 且未开启 include_archived 被跳过的数量。
    pub skipped_archived: usize,
    /// 因重要度 / kind / 游戏时间不匹配被跳过的数量。
    pub skipped_by_policy: usize,
    /// 满足策略但已经有任意知识以 `kind=episode` 证据引用它的数量（不占本次尝试额度）。
    pub already_linked: usize,
    /// 满足策略且未关联，但超过本次 max_items 的候选数量。
    pub deferred_by_limit: usize,
    /// 新建数量。
    pub created: usize,
    /// 关联既有数量。
    pub linked_existing: usize,
    /// 更新既有数量（通常为 0；自动巩固不确认覆盖）。
    pub updated: usize,
    /// 需要宿主确认的数量。
    pub needs_confirmation: usize,
    /// 本次实际尝试的逐条结果，按 Episode 的游戏时间 / 记录时间 / ID 顺序。
    pub items: Vec<ConsolidationItem>,
}

impl ConsolidationItem {
    pub(crate) fn from_remember(
        episode_id: String,
        status: RememberStatus,
        doc_id: Option<String>,
        similarity: Option<f64>,
        conflict_reason: Option<ConflictReason>,
    ) -> Self {
        let outcome = match status {
            RememberStatus::Created => ConsolidationOutcome::Created,
            RememberStatus::Unchanged => ConsolidationOutcome::LinkedExisting,
            RememberStatus::Updated => ConsolidationOutcome::Updated,
            RememberStatus::NeedsConfirmation => ConsolidationOutcome::NeedsConfirmation,
        };
        Self {
            episode_id,
            outcome,
            doc_id,
            similarity,
            conflict_reason,
        }
    }
}
