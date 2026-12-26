//! 游戏连续性的附加账本：观察、摘要、历史、回执、遗忘与阵营地点。
//!
//! 这些字段不属于回合最小状态（角色、场景、时间、关系、承诺、记忆写入），
//! 以前平铺在 `GameSnapshot` / `PendingTurn` 中，使每个新认知能力都改到回合主流程。
//! 现在由本模块集中拥有；为兼容旧档，两组字段都 `#[serde(flatten)]`，磁盘形状不变。
//! 这是所有权边界的第一步，不把已提交账本与回合事务伪装成独立文件或独立锁。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::model::{
    ActorMemorySuppression, CommitmentEvent, EpisodeCorrection, EventReceipt, Faction,
    FactionReputation, LocationNode, MemoryUsage, Observation, RelationshipEvent, StorySummary,
    StorySummaryRevision, TriggerReceipt,
};
use super::PendingMemoryOp;

/// 已提交游戏快照中的附加账本。旧状态缺字段时全部默认为空。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GameContinuityState {
    #[serde(default)]
    pub(crate) observations: BTreeMap<String, Observation>,
    #[serde(default)]
    pub(crate) summaries: BTreeMap<String, StorySummary>,
    #[serde(default)]
    pub(crate) relationship_events: Vec<RelationshipEvent>,
    #[serde(default)]
    pub(crate) commitment_events: Vec<CommitmentEvent>,
    #[serde(default)]
    pub(crate) memory_usage: BTreeMap<String, MemoryUsage>,
    #[serde(default)]
    pub(crate) event_receipts: BTreeMap<String, EventReceipt>,
    /// 每个摘要 ID 的历史修订快照。
    #[serde(default)]
    pub(crate) summary_revisions: BTreeMap<String, Vec<StorySummaryRevision>>,
    /// Episode 的撤回 / 更正标记。
    #[serde(default)]
    pub(crate) episode_corrections: BTreeMap<String, EpisodeCorrection>,
    /// 触发召回幂等回执。
    #[serde(default)]
    pub(crate) trigger_receipts: BTreeMap<String, TriggerReceipt>,
    /// 角色级明确遗忘 / 屏蔽。
    #[serde(default)]
    pub(crate) actor_suppressions: BTreeMap<String, ActorMemorySuppression>,
    #[serde(default)]
    pub(crate) factions: BTreeMap<String, Faction>,
    #[serde(default)]
    pub(crate) faction_reputations: BTreeMap<String, FactionReputation>,
    #[serde(default)]
    pub(crate) locations: BTreeMap<String, LocationNode>,
}

impl GameContinuityState {
    /// 提交时由本模块独占合并规则；`PendingTurn` 核心状态不接管账本字段。
    pub(crate) fn apply_pending(&mut self, pending: PendingContinuity) {
        self.observations.extend(pending.observation_upserts);
        self.summaries.extend(pending.summary_upserts);
        self.relationship_events.extend(pending.relationship_events);
        self.commitment_events.extend(pending.commitment_events);
        self.memory_usage.extend(pending.usage_upserts);
        self.event_receipts.extend(pending.event_receipts);
        for (summary_id, revisions) in pending.summary_revisions {
            self.summary_revisions
                .entry(summary_id)
                .or_default()
                .extend(revisions);
        }
        self.episode_corrections.extend(pending.episode_corrections);
        self.trigger_receipts.extend(pending.trigger_receipts);
        for key in &pending.actor_suppression_deletes {
            self.actor_suppressions.remove(key);
        }
        self.actor_suppressions.extend(pending.actor_suppressions);
        self.faction_reputations
            .extend(pending.faction_reputation_upserts);
    }
}

/// 一个未提交回合的附加变更；由 `PendingTurn` 合并到已提交账本上。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct PendingContinuity {
    #[serde(default)]
    pub(crate) relationship_deletes: BTreeSet<String>,
    #[serde(default)]
    pub(crate) observation_upserts: BTreeMap<String, Observation>,
    #[serde(default)]
    pub(crate) summary_upserts: BTreeMap<String, StorySummary>,
    #[serde(default)]
    pub(crate) relationship_events: Vec<RelationshipEvent>,
    #[serde(default)]
    pub(crate) commitment_events: Vec<CommitmentEvent>,
    #[serde(default)]
    pub(crate) usage_upserts: BTreeMap<String, MemoryUsage>,
    #[serde(default)]
    pub(crate) event_receipts: BTreeMap<String, EventReceipt>,
    #[serde(default)]
    pub(crate) summary_revisions: BTreeMap<String, Vec<StorySummaryRevision>>,
    #[serde(default)]
    pub(crate) episode_corrections: BTreeMap<String, EpisodeCorrection>,
    #[serde(default)]
    pub(crate) trigger_receipts: BTreeMap<String, TriggerReceipt>,
    #[serde(default)]
    pub(crate) actor_suppressions: BTreeMap<String, ActorMemorySuppression>,
    #[serde(default)]
    pub(crate) actor_suppression_deletes: BTreeSet<String>,
    #[serde(default)]
    pub(crate) faction_reputation_upserts: BTreeMap<String, FactionReputation>,
}

/// 一个未提交回合。核心编排状态保留在本结构，附加账本由 `PendingContinuity` 拥有。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PendingTurn {
    pub(super) turn_id: u64,
    pub(super) game_time: i64,
    pub(super) started_at: String,
    pub(super) memory_ops: Vec<PendingMemoryOp>,
    pub(super) commitment_upserts: BTreeMap<String, super::Commitment>,
    pub(super) relationship_upserts: BTreeMap<String, super::Relationship>,
    #[serde(flatten)]
    pub(super) continuity: PendingContinuity,
    pub(super) commit_started: bool,
}

impl PendingTurn {
    pub(super) fn new(turn_id: u64, game_time: i64, started_at: String) -> Self {
        Self {
            turn_id,
            game_time,
            started_at,
            memory_ops: Vec::new(),
            commitment_upserts: BTreeMap::new(),
            relationship_upserts: BTreeMap::new(),
            continuity: PendingContinuity::default(),
            commit_started: false,
        }
    }
}

impl std::ops::Deref for PendingTurn {
    type Target = PendingContinuity;

    fn deref(&self) -> &Self::Target {
        &self.continuity
    }
}

impl std::ops::DerefMut for PendingTurn {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.continuity
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::model::GameSnapshot;
    use serde_json::json;

    #[test]
    fn continuity_is_an_internal_owner_but_disk_fields_remain_flat_and_legacy_compatible() {
        let mut snapshot = GameSnapshot::default();
        let taken = std::mem::take(&mut snapshot.observations);
        assert!(snapshot.continuity.observations.is_empty());
        snapshot.observations = taken;
        assert!(snapshot.observations.is_empty());
        let encoded = serde_json::to_value(&snapshot).unwrap();
        assert!(encoded.get("observations").is_some());
        assert!(encoded.get("continuity").is_none());

        let legacy = json!({
            "actors": {},
            "scene": null,
            "game_time": 12,
            "turn": 4,
            "commitments": {},
            "relationships": {}
        });
        let restored: GameSnapshot = serde_json::from_value(legacy).unwrap();
        assert_eq!(restored.game_time, 12);
        assert_eq!(restored.turn, 4);
        assert!(restored.observations.is_empty());
        assert!(restored.locations.is_empty());
    }

    #[test]
    fn pending_continuity_keeps_legacy_json_shape_and_defaults_missing_ledgers() {
        let pending = PendingTurn::new(7, 99, "now".into());
        let encoded = serde_json::to_value(&pending).unwrap();
        assert!(encoded.get("continuity").is_none());
        assert_eq!(encoded["observation_upserts"], json!({}));
        let legacy = json!({
            "turn_id": 3,
            "game_time": 8,
            "started_at": "then",
            "memory_ops": [],
            "commitment_upserts": {},
            "relationship_upserts": {},
            "commit_started": false
        });
        let restored: PendingTurn = serde_json::from_value(legacy).unwrap();
        assert_eq!(restored.turn_id, 3);
        assert!(restored.continuity.observation_upserts.is_empty());
        assert!(!restored.commit_started);
    }
}
