//! 知识层：一条一条可检索、可审查的知识，以及本地检索引擎。
//!
//! 相比 Python 原型，这一层吸收 dsh-ai-for-memory 插件踩过的坑：
//! - **来源与确认是一等字段**：模型写入默认 `provenance = model`、`verified = false`，检索时降权；
//! - **写入冲突闸门**：用已有 `doc_id` 改写、或与已有条目高度相似但不完全相同，都需要 `confirm = true`
//!   才覆盖；被拦下的写入不会改动磁盘；确认覆盖会记录 `changes` 与 `revision`；
//! - **JSON 是唯一事实来源**：每个 `doc_id` 一个 JSON 文件；BM25 索引在内存中由文档构建/增量维护；
//! - **hybrid 用 RRF 排名融合**，不再把 BM25 与余弦分数做无意义的线性混合；
//! - **已确认知识优先**：最终分数乘以可解释的 trust 权重。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MemoryError, Result};
use crate::lifecycle::{
    decay_steps, decayed_importance, validate_importance, LifecycleArchiveReason,
    LifecycleArchivedItem, LifecyclePolicy, LifecycleStatus,
};
use crate::model::{Provenance, SearchMode};
use crate::text;
use crate::util;

const RRF_K: f64 = 10.0;
// 与 dsh-ai-for-memory 的短记忆 / 归档片段实测默认值对齐：低 b 避免长记忆仅因长度被惩罚。
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.2;
/// 检索结果摘要片段的字符上限。
pub const SNIPPET_MAX_CHARS: usize = 160;
/// 未显式指定作用域时使用的通用作用域名。
pub const DEFAULT_KNOWLEDGE_SCOPE: &str = "world";
/// 嵌套信念视角链的最大长度（含最外层）；避免无界递归归属标签。
pub const MAX_BELIEF_NESTING: usize = 8;

/// 一条知识的外部证据引用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    /// 证据类型，如 `web`、`context`、`dialogue`、`file`。
    pub kind: String,
    /// 引用 / 定位信息。
    #[serde(default)]
    pub reference: String,
    /// 可选时间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

impl Evidence {
    /// 创建一条证据引用。
    pub fn new(kind: impl Into<String>, reference: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            reference: reference.into(),
            at: None,
        }
    }
}

/// 一条知识的改写 / 确认历史。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeChange {
    /// 发生时间。
    pub at: String,
    /// 原因，如 `overwrite_confirmed`、`similar_text_confirmed`、`verified`。
    pub reason: String,
    /// 改写前的正文（确认 / 覆盖时记录）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_text: Option<String>,
}

/// 宿主声明的有序信念语气。它只是与排序无关的离散标签，不是校准概率或统计置信区间。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeliefUncertainty {
    /// 仅作为可能性保留，证据很弱。
    Speculative,
    /// 有相互冲突或不足的信息。
    Uncertain,
    /// 倾向相信，但仍非确定。
    Probable,
    /// 强相信；仍不等于由宿主确认的客观事实。
    Confident,
}

/// 一条知识文档（JSON 文件名由 `doc_id` 的脱敏主干 + 哈希构成）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeDoc {
    /// 唯一标识。
    pub doc_id: String,
    /// 正文。
    pub text: String,
    /// 分类（宿主自定义，如 `world_facts`、`dialogue`、`errors_fixes`）。
    pub category: String,
    /// 作用域分区（如 `world`、`save:slot-1`）；旧文档缺省为 `world`。
    #[serde(default = "default_knowledge_scope")]
    pub scope: String,
    /// 信念持有者；`None` 表示客观事实，`Some("alice")` 表示 Alice 相信这条命题。
    ///
    /// 这是认知归属而不是读取权限；权限仍由宿主控制。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    /// 嵌套信念视角链（外 → 内）；空表示单层 `holder` 或客观事实。
    ///
    /// 例如 `["alice", "bob"]` 表示“这张卡属于 Alice 的视角，Alice 认为 Bob 相信正文”。
    /// `holder` 始终是最外层持有者；内层不会因为被提及就获得读取权。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub perspective: Vec<String>,
    /// 最外层持有者对整张卡（包括其中的嵌套归属）的离散语气；不换算成概率。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertainty: Option<BeliefUncertainty>,
    /// 有效期开始（含），使用宿主定义的游戏内整数时间；`None` 表示无下界。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<i64>,
    /// 有效期结束（含），与 `valid_from` 同一时间尺度；`None` 表示无上界。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<i64>,
    /// 重要度 `1..=5`，默认 3；只用于生命周期策略 / 可解释报告，不改变既有 BM25 排名。
    #[serde(default = "default_knowledge_importance")]
    pub importance: u8,
    /// 是否禁止自动生命周期归档；显式 remove / clear 不受影响。
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned: bool,
    /// 生命周期状态；归档保留文件和内容，默认检索会跳过，`include_archived(true)` 可查。
    #[serde(default)]
    pub status: LifecycleStatus,
    /// 显式强化次数。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub reinforcement_count: u32,
    /// 最近一次强化 / 创建时的游戏时间锚点；用于计算衰减，不参与全文索引。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reinforced_at: Option<i64>,
    /// 来源标识；缺失时归为 `unknown`。
    #[serde(default = "default_source")]
    pub source: String,
    /// 来源可信层级，默认 `model`。
    #[serde(default)]
    pub provenance: Provenance,
    /// 是否已由用户 / 宿主确认。
    #[serde(default)]
    pub verified: bool,
    /// 可选置信度 `[0, 1]`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    /// 标签（也参与检索）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// 关联的概念 ID（供 `MemoryHub::associate` 做多跳知识联想）；未知概念引用被忽略。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub concepts: Vec<String>,
    /// 证据链。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    /// 修订号，从 1 开始；每次覆盖或确认都会 +1。
    #[serde(default)]
    pub revision: u32,
    /// 创建时间（RFC 3339）。
    pub created_at: String,
    /// 最近更新时间（RFC 3339）。
    pub updated_at: String,
    /// 改写 / 确认历史。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<KnowledgeChange>,
    /// 可选外部 embedding；缺省时用本地哈希向量检索。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector: Option<Vec<f32>>,
}

fn default_source() -> String {
    "unknown".to_string()
}

fn default_knowledge_scope() -> String {
    DEFAULT_KNOWLEDGE_SCOPE.to_string()
}

fn default_knowledge_importance() -> u8 {
    crate::lifecycle::DEFAULT_MEMORY_IMPORTANCE
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

impl KnowledgeDoc {
    /// 这条知识是否是某个持有者的信念（而不是客观事实）。
    pub fn is_belief(&self) -> bool {
        self.holder.is_some()
    }

    /// 当前是否是正常参与默认检索的 Active 知识。
    pub fn is_active(&self) -> bool {
        self.status == LifecycleStatus::Active
    }

    /// 衰减计算的起点：最近强化时间；没有则用 `valid_from`；都没有则没有自动衰减。
    pub fn lifecycle_anchor(&self) -> Option<i64> {
        self.last_reinforced_at.or(self.valid_from)
    }

    /// 在给定游戏时间与衰减周期下的有效重要度；原 `importance` 不被修改。
    pub fn effective_importance_at(&self, game_time: i64, stale_after: i64) -> u8 {
        decayed_importance(
            self.importance,
            decay_steps(self.lifecycle_anchor(), game_time, stale_after),
        )
    }

    /// 在宿主给出的游戏时间 `game_time` 上，这条知识是否处于有效期内（两端均含）。
    pub fn is_valid_at(&self, game_time: i64) -> bool {
        self.valid_from.is_none_or(|from| from <= game_time)
            && self.valid_until.is_none_or(|until| game_time <= until)
    }

    /// 此条目的有效期是否与 `[from, until]` 有交集；`None` 端表示无界。
    pub fn overlaps_validity(&self, from: Option<i64>, until: Option<i64>) -> bool {
        !matches!((self.valid_until, from), (Some(end), Some(start)) if end < start)
            && !matches!((until, self.valid_from), (Some(end), Some(start)) if end < start)
    }

    /// 检索时使用的可信度权重（1.0 为最高）。
    ///
    /// 已确认 = 1.0；未确认时 `user > authored > model`。
    pub fn trust_weight(&self) -> f64 {
        if self.verified {
            1.0
        } else {
            match self.provenance {
                Provenance::User => 0.95,
                Provenance::Authored => 0.85,
                Provenance::Model => 0.7,
            }
        }
    }
}

/// 写入一条知识的请求。
///
/// [`RememberRequest::new`] 的默认值是“模型自述”：`provenance = model`、`verified = false`。
/// 宿主应用确认过的事实时请显式调用 `.verified(true).provenance(Provenance::User)`，
/// 或之后用 `MemoryHub::confirm_knowledge(doc_id)`。
///
/// 注意：同一视角、同一有效期已有规范化后完全相同的正文时，`remember` 返回 `Unchanged`，只保留已有文档，
/// 不会应用本请求里的 `verified / provenance / source / tags / evidence` 等元数据修改。
/// 已有条目的元数据请用 [`KnowledgeStore::update_metadata`] / [`KnowledgeUpdate`] 更新；
/// 只升级确认状态也可以用 `confirm_knowledge`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RememberRequest {
    /// 可选的显式 `doc_id`；不传则按正文生成 `k_<hash>`。
    pub doc_id: Option<String>,
    /// 正文（不能为空）。
    pub text: String,
    /// 分类（不能为空）。
    pub category: String,
    /// 作用域分区；默认 `world`。
    pub scope: String,
    /// 信念持有者；默认 `None`（客观事实）。
    pub holder: Option<String>,
    /// 嵌套信念视角链（外 → 内）；单层等价于仅设 `holder`，空表示事实。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub perspective: Vec<String>,
    /// 离散语气标签；不改写 `confidence`，不参与 BM25 / trust 权重计算。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertainty: Option<BeliefUncertainty>,
    /// 有效期开始（含，游戏内整数时间）；默认无下界。
    pub valid_from: Option<i64>,
    /// 有效期结束（含，游戏内整数时间）；默认无上界。
    pub valid_until: Option<i64>,
    /// 重要度 `1..=5`，默认 3。
    pub importance: u8,
    /// 是否固定住、跳过自动生命周期归档，默认 false。
    pub pinned: bool,
    /// 可选的初始强化时间锚点；不设时采用 `valid_from`，两者都无则不会自动衰减。
    pub last_reinforced_at: Option<i64>,
    /// 来源标识；空字符串会被归一为 `unknown`。
    pub source: String,
    /// 来源可信层级。
    pub provenance: Provenance,
    /// 是否已确认。
    pub verified: bool,
    /// 可选置信度 `[0, 1]`。
    pub confidence: Option<f64>,
    /// 标签。
    pub tags: Vec<String>,
    /// 关联的概念 ID；概念节点由 [`crate::graph::GraphStore`] / `MemoryHub::upsert_concept` 单独维护。
    pub concepts: Vec<String>,
    /// 证据链。
    pub evidence: Vec<Evidence>,
    /// 可选外部 embedding；提供后该文档的向量通道只与传入 `query_vector` 的查询比较。
    pub vector: Option<Vec<f32>>,
    /// 是否确认覆盖 / 更新已有条目。
    pub confirm: bool,
}

impl RememberRequest {
    /// 创建一个默认“模型自述、未确认”的写入请求。
    pub fn new(text: impl Into<String>, category: impl Into<String>) -> Self {
        Self {
            doc_id: None,
            text: text.into(),
            category: category.into(),
            scope: DEFAULT_KNOWLEDGE_SCOPE.to_string(),
            holder: None,
            perspective: Vec::new(),
            uncertainty: None,
            valid_from: None,
            valid_until: None,
            importance: crate::lifecycle::DEFAULT_MEMORY_IMPORTANCE,
            pinned: false,
            last_reinforced_at: None,
            source: "unknown".to_string(),
            provenance: Provenance::Model,
            verified: false,
            confidence: None,
            tags: Vec::new(),
            concepts: Vec::new(),
            evidence: Vec::new(),
            vector: None,
            confirm: false,
        }
    }

    /// 指定显式 `doc_id`。
    pub fn doc_id(mut self, doc_id: impl Into<String>) -> Self {
        self.doc_id = Some(doc_id.into());
        self
    }

    /// 设置作用域分区。
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = scope.into();
        self
    }

    /// 将这条知识设为某位角色持有的信念；不调用时是客观事实。
    pub fn holder(mut self, holder: impl Into<String>) -> Self {
        self.holder = Some(holder.into());
        self
    }

    /// 设置外 → 内的嵌套信念视角链；最外层自动成为 `holder`，不会给内层角色读取权。
    pub fn perspective<I, S>(mut self, holders: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.perspective = holders.into_iter().map(Into::into).collect();
        self
    }

    /// 设置最外层持有者面对整张卡时的离散语气；不会创建或修改数值 `confidence`。
    pub fn uncertainty(mut self, uncertainty: BeliefUncertainty) -> Self {
        self.uncertainty = Some(uncertainty);
        self
    }

    /// 规范化嵌套视角并同步最外层 `holder`；游戏层在持久化缓冲前调用。
    #[cfg(feature = "game")]
    pub(crate) fn normalize_belief_metadata(&mut self) -> Result<()> {
        let mut holder = self.holder.take().map(|value| value.trim().to_string());
        let perspective = normalize_perspective(&self.perspective, &mut holder)?;
        self.holder = holder;
        self.perspective = perspective;
        Ok(())
    }

    /// 设置有效期开始（含）。
    pub fn valid_from(mut self, game_time: i64) -> Self {
        self.valid_from = Some(game_time);
        self
    }

    /// 设置有效期结束（含）。
    pub fn valid_until(mut self, game_time: i64) -> Self {
        self.valid_until = Some(game_time);
        self
    }

    /// 设置重要度（`1..=5`）。
    pub fn importance(mut self, importance: u8) -> Self {
        self.importance = importance;
        self
    }

    /// 固定住这条知识，使自动生命周期清理跳过它。
    pub fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = pinned;
        self
    }

    /// 设置初始强化时间锚点（游戏内时间），用于后续衰减。
    pub fn last_reinforced_at(mut self, game_time: i64) -> Self {
        self.last_reinforced_at = Some(game_time);
        self
    }

    /// 设置来源标识。
    pub fn source(mut self, source: impl Into<String>) -> Self {
        self.source = source.into();
        self
    }

    /// 设置来源可信层级。
    pub fn provenance(mut self, provenance: Provenance) -> Self {
        self.provenance = provenance;
        self
    }

    /// 设置是否已确认。
    pub fn verified(mut self, verified: bool) -> Self {
        self.verified = verified;
        self
    }

    /// 设置置信度。
    pub fn confidence(mut self, confidence: f64) -> Self {
        self.confidence = Some(confidence);
        self
    }

    /// 追加一个标签。
    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.tags.push(tag.into());
        self
    }

    /// 关联一个概念 ID。
    pub fn concept(mut self, concept_id: impl Into<String>) -> Self {
        self.concepts.push(concept_id.into());
        self
    }

    /// 关联多个概念 ID。
    pub fn concepts<I, S>(mut self, concepts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.concepts.extend(concepts.into_iter().map(Into::into));
        self
    }

    /// 追加一条证据引用。
    pub fn evidence(mut self, evidence: Evidence) -> Self {
        self.evidence.push(evidence);
        self
    }

    /// 传入外部 embedding。
    pub fn vector(mut self, vector: Vec<f32>) -> Self {
        self.vector = Some(vector);
        self
    }

    /// 设置是否确认覆盖冲突中报告的已有条目。
    pub fn confirm(mut self, confirm: bool) -> Self {
        self.confirm = confirm;
        self
    }
}

/// 对已有知识条目的元数据更新；字段为 `None` 表示保持原值。
///
/// 这是 [`KnowledgeStore::remember`] 返回 `unchanged` 之后的显式更新通道：
/// 正文、`doc_id`、`created_at` 和原 revision 不变；实际有变化时 `revision + 1`，
/// 追加一条 `metadata_updated` 的 [`KnowledgeChange`]，并重建分类 / 标签 / 向量索引。
///
/// 可选值需要区分“保持不变”和“清空”：
/// - `confidence: None` 保持原值；`Some(None)` 清空；使用 [`Self::clear_confidence`]。
/// - `vector: None` 保持原值；`Some(None)` 清空；使用 [`Self::clear_vector`]。
/// - `holder: None` 保持原值；`Some(Some("alice"))` 设为 Alice 的信念；`Some(None)` 清空为
///   客观事实，使用 [`Self::holder`] / [`Self::clear_holder`]。
/// - `valid_from / valid_until: None` 保持原值；`Some(Some(t))` 设置端点；`Some(None)` 清空，
///   分别使用 [`Self::valid_from`] / [`Self::clear_valid_from`] 等。
/// - `importance / pinned / status` 为 `None` 时保持原值；1..=5 的重要度会被校验，状态可用
///   [`Self::archive`] / [`Self::activate`] 手动切换（软归档不删除）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KnowledgeUpdate {
    /// 新分类；必须非空，且不能把同文条目移入已有同文条目的分类。
    pub category: Option<String>,
    /// 新作用域；必须非空，且不能因此与同视角已有同文条目重复。
    pub scope: Option<String>,
    /// 信念持有者更新；`Some(None)` 清空（变为客观事实）。
    pub holder: Option<Option<String>>,
    /// 完整替换嵌套信念视角链；空向量归一为单层 holder / 事实。
    pub perspective: Option<Vec<String>>,
    /// 离散语气更新；`Some(None)` 清空，不改变数值置信度。
    pub uncertainty: Option<Option<BeliefUncertainty>>,
    /// 有效期开始更新；`Some(None)` 清空下界。
    pub valid_from: Option<Option<i64>>,
    /// 有效期结束更新；`Some(None)` 清空上界。
    pub valid_until: Option<Option<i64>>,
    /// 重要度更新（`1..=5`）。
    pub importance: Option<u8>,
    /// 是否固定住以跳过自动生命周期归档。
    pub pinned: Option<bool>,
    /// 手动软归档 / 重新激活；不删除内容。
    pub status: Option<LifecycleStatus>,
    /// 新来源标识；空字符串会归一为 `unknown`。
    pub source: Option<String>,
    /// 新来源可信层级。
    pub provenance: Option<Provenance>,
    /// 新确认状态。
    pub verified: Option<bool>,
    /// 置信度更新；`Some(None)` 清空已有置信度。
    pub confidence: Option<Option<f64>>,
    /// 完整替换标签列表；`Some(vec![])` 清空。
    pub tags: Option<Vec<String>>,
    /// 完整替换关联概念列表；`Some(vec![])` 清空。
    pub concepts: Option<Vec<String>>,
    /// 完整替换证据链；`Some(vec![])` 清空。
    pub evidence: Option<Vec<Evidence>>,
    /// 外部向量更新；`Some(None)` 清空已有向量。
    pub vector: Option<Option<Vec<f32>>>,
}

impl KnowledgeUpdate {
    /// 创建一个所有字段保持不变的更新。
    pub fn new() -> Self {
        Self::default()
    }

    /// 更新分类。
    pub fn category(mut self, category: impl Into<String>) -> Self {
        self.category = Some(category.into());
        self
    }

    /// 更新作用域分区。
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    /// 把条目改为某位角色持有的信念。
    pub fn holder(mut self, holder: impl Into<String>) -> Self {
        self.holder = Some(Some(holder.into()));
        self
    }

    /// 清除持有者，把条目变为客观事实。
    pub fn clear_holder(mut self) -> Self {
        self.holder = Some(None);
        self
    }

    /// 完整替换视角链（外 → 内）；最外层会成为 holder，单层等价于普通 holder。
    pub fn perspective<I, S>(mut self, holders: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.perspective = Some(holders.into_iter().map(Into::into).collect());
        self
    }

    /// 更新离散语气标签；不会写入或缩放 `confidence`。
    pub fn uncertainty(mut self, uncertainty: BeliefUncertainty) -> Self {
        self.uncertainty = Some(Some(uncertainty));
        self
    }

    /// 清空离散语气标签。
    pub fn clear_uncertainty(mut self) -> Self {
        self.uncertainty = Some(None);
        self
    }

    /// 设置有效期开始（含）。
    pub fn valid_from(mut self, game_time: i64) -> Self {
        self.valid_from = Some(Some(game_time));
        self
    }

    /// 清除有效期开始（变为无下界）。
    pub fn clear_valid_from(mut self) -> Self {
        self.valid_from = Some(None);
        self
    }

    /// 设置有效期结束（含）。
    pub fn valid_until(mut self, game_time: i64) -> Self {
        self.valid_until = Some(Some(game_time));
        self
    }

    /// 清除有效期结束（变为无上界）。
    pub fn clear_valid_until(mut self) -> Self {
        self.valid_until = Some(None);
        self
    }

    /// 设置重要度（`1..=5`）。
    pub fn importance(mut self, importance: u8) -> Self {
        self.importance = Some(importance);
        self
    }

    /// 设置是否固定住（自动生命周期归档跳过）。
    pub fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = Some(pinned);
        self
    }

    /// 手动软归档：保留文件和内容，默认检索跳过。
    pub fn archive(mut self) -> Self {
        self.status = Some(LifecycleStatus::Archived);
        self
    }

    /// 手动重新激活已软归档知识。
    pub fn activate(mut self) -> Self {
        self.status = Some(LifecycleStatus::Active);
        self
    }

    /// 更新来源标识。
    pub fn source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// 更新来源可信层级。
    pub fn provenance(mut self, provenance: Provenance) -> Self {
        self.provenance = Some(provenance);
        self
    }

    /// 更新确认状态。
    pub fn verified(mut self, verified: bool) -> Self {
        self.verified = Some(verified);
        self
    }

    /// 设置置信度（必须在 `[0, 1]` 内且有限）。
    pub fn confidence(mut self, confidence: f64) -> Self {
        self.confidence = Some(Some(confidence));
        self
    }

    /// 清空已有置信度。
    pub fn clear_confidence(mut self) -> Self {
        self.confidence = Some(None);
        self
    }

    /// 完整替换标签；空集合会清空。
    pub fn tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tags = Some(tags.into_iter().map(Into::into).collect());
        self
    }

    /// 完整替换关联概念列表。
    pub fn concepts<I, S>(mut self, concepts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.concepts = Some(concepts.into_iter().map(Into::into).collect());
        self
    }

    /// 清空关联概念引用（不删除概念节点）。
    pub fn clear_concepts(mut self) -> Self {
        self.concepts = Some(Vec::new());
        self
    }

    /// 完整替换证据链；空集合会清空。
    pub fn evidence(mut self, evidence: Vec<Evidence>) -> Self {
        self.evidence = Some(evidence);
        self
    }

    /// 设置外部向量（必须非空、有限，且与知识库现有外部向量同维）。
    pub fn vector(mut self, vector: Vec<f32>) -> Self {
        self.vector = Some(Some(vector));
        self
    }

    /// 清空已有外部向量，恢复本地哈希向量检索。
    pub fn clear_vector(mut self) -> Self {
        self.vector = Some(None);
        self
    }
}

/// [`RememberResult`] 的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RememberStatus {
    /// 新建了一条知识。
    Created,
    /// 已确认覆盖 / 更新了已有知识。
    Updated,
    /// 与已有条目完全相同，未做改动。
    Unchanged,
    /// 检测到冲突，需要调用方 `confirm = true` 后再试；本次没有写入。
    NeedsConfirmation,
}

impl RememberStatus {
    /// 序列化 / CLI 使用的规范字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
            Self::NeedsConfirmation => "needs_confirmation",
        }
    }
}

impl std::fmt::Display for RememberStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 需要确认的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictReason {
    /// 显式指定的 `doc_id` 已存在且内容不同。
    ExistingDocId,
    /// 同一分类里存在高度相似但文本不同的条目。
    SimilarText,
}

/// [`KnowledgeStore::remember`] 的返回值。
#[derive(Debug, Clone, Serialize)]
pub struct RememberResult {
    /// 结果状态。
    pub status: RememberStatus,
    /// 写入后的新文档，或冲突 / 未变更时磁盘上已有的文档。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<KnowledgeDoc>,
    /// 相似度（`0.0..=1.0`），仅在需要确认或检测冲突时有意义。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f64>,
    /// 需要确认的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_reason: Option<ConflictReason>,
}

impl RememberResult {
    /// 是否完成了写入（新建 / 更新）。
    pub fn is_written(&self) -> bool {
        matches!(
            self.status,
            RememberStatus::Created | RememberStatus::Updated
        )
    }
}

/// 知识读取视角：允许的作用域集合与持有者集合的并集。
///
/// 这是**查询范围选择**，不是访问控制。库没有调用者身份；宿主必须为 NPC 只选择其可见
/// 的作用域和持有者。`scopes` 为空表示不过滤作用域，`holders` 为空表示事实与所有持有者
/// 的信念都参与。`Some(None)` 作为持有者过滤项表示“客观事实”（`holder == None`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnowledgeView {
    /// 允许的作用域；空集合不限制。比较使用 NFKC、小写与压缩空白后的形式。
    pub scopes: Vec<String>,
    /// 允许的持有者；`None` 项表示客观事实，`Some("alice")` 表示 Alice 的信念。
    pub holders: Vec<Option<String>>,
    /// 可选的精确信念视角链（外 → 内）；空不限制。命中任一链才保留，和 holders 同时生效。
    pub perspectives: Vec<Vec<String>>,
}

impl KnowledgeView {
    /// 不限制作用域和持有者（与未设置视角相同）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一个允许的作用域。
    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scopes.push(scope.into());
        self
    }

    /// 追加多个允许的作用域。
    pub fn scopes<I, S>(mut self, scopes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.scopes.extend(scopes.into_iter().map(Into::into));
        self
    }

    /// 允许客观事实（`holder == None`）。重复调用只保留一个资格项。
    pub fn facts(mut self) -> Self {
        if !self.holders.contains(&None) {
            self.holders.push(None);
        }
        self
    }

    /// 追加一条精确的嵌套视角链；单层链 `["alice"]` 只匹配 Alice 的直接信念，
    /// 不匹配 `["alice", "bob"]`。最外层仍受 `holders` 限制，不会扩宽可见性。
    pub fn perspective<I, S>(mut self, holders: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.perspectives
            .push(holders.into_iter().map(Into::into).collect());
        self
    }

    /// 允许某位角色持有的信念。与 `.facts()` 连用可表示“事实 + 该角色的信念”。
    pub fn holder(mut self, holder: impl Into<String>) -> Self {
        self.holders.push(Some(holder.into()));
        self
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.scopes.iter().any(|scope| scope.trim().is_empty()) {
            return Err(MemoryError::InvalidInput(
                "视角的 scope 必须为非空字符串".into(),
            ));
        }
        if self.holders.iter().any(|holder| {
            holder
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
        }) {
            return Err(MemoryError::InvalidInput(
                "视角的 holder 必须为非空字符串".into(),
            ));
        }
        if self.perspectives.iter().any(|perspective| {
            perspective.is_empty()
                || perspective.len() > MAX_BELIEF_NESTING
                || perspective.iter().any(|holder| holder.trim().is_empty())
        }) {
            return Err(MemoryError::InvalidInput(format!(
                "视角的 perspective 必须为 1..={MAX_BELIEF_NESTING} 个非空角色 ID"
            )));
        }
        Ok(())
    }

    /// 一条文档是否属于此视角的候选集。
    pub fn matches(&self, doc: &KnowledgeDoc) -> bool {
        let scope_allowed = self.scopes.is_empty()
            || self
                .scopes
                .iter()
                .any(|scope| same_identifier(scope, &doc.scope));
        if !scope_allowed {
            return false;
        }
        (self.holders.is_empty()
            || self
                .holders
                .iter()
                .any(|wanted| match (wanted, &doc.holder) {
                    (None, None) => true,
                    (Some(left), Some(right)) => same_identifier(left, right),
                    _ => false,
                }))
            && (self.perspectives.is_empty()
                || self.perspectives.iter().any(|wanted| {
                    let actual: Vec<&str> = if doc.perspective.is_empty() {
                        doc.holder.iter().map(String::as_str).collect()
                    } else {
                        doc.perspective.iter().map(String::as_str).collect()
                    };
                    wanted.len() == actual.len()
                        && wanted
                            .iter()
                            .zip(actual)
                            .all(|(left, right)| same_identifier(left, right))
                }))
    }
}

/// 知识检索选项。
#[derive(Debug, Clone)]
pub struct SearchOptions {
    /// 返回条数；`None` 使用配置的 `rag_top_k`。
    pub top_k: Option<usize>,
    /// 只在某个分类内检索。
    pub category: Option<String>,
    /// 检索模式，默认 `hybrid`。
    pub mode: SearchMode,
    /// 外部查询向量；只有带外部向量的文档会参与向量通道。
    pub query_vector: Option<Vec<f32>>,
    /// 可选读取视角；`None` 不限制作用域 / 持有者，保持旧调用的全局检索行为。
    pub view: Option<KnowledgeView>,
    /// 可选游戏内时间点；设置后只让该时刻处于有效期内的文档参与检索。
    pub as_of: Option<i64>,
    /// 是否也返回已软归档知识；默认 false，只返回 Active。
    pub include_archived: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            top_k: None,
            category: None,
            mode: SearchMode::Hybrid,
            query_vector: None,
            view: None,
            as_of: None,
            include_archived: false,
        }
    }
}

impl SearchOptions {
    /// 设置返回条数。
    pub fn top_k(mut self, top_k: usize) -> Self {
        self.top_k = Some(top_k);
        self
    }

    /// 设置分类过滤。
    pub fn category(mut self, category: impl Into<String>) -> Self {
        self.category = Some(category.into());
        self
    }

    /// 设置检索模式。
    pub fn mode(mut self, mode: SearchMode) -> Self {
        self.mode = mode;
        self
    }

    /// 设置外部查询向量。
    pub fn query_vector(mut self, vector: Vec<f32>) -> Self {
        self.query_vector = Some(vector);
        self
    }

    /// 限定读取视角（作用域与事实 / 信念持有者）；这是过滤而不是权限。
    pub fn view(mut self, view: KnowledgeView) -> Self {
        self.view = Some(view);
        self
    }

    /// 只检索在给定游戏时间点上有效的知识（两端含）。不调用时包含全部历史 / 未来文档。
    pub fn as_of(mut self, game_time: i64) -> Self {
        self.as_of = Some(game_time);
        self
    }

    /// 是否包含已软归档知识；默认不包含。
    pub fn include_archived(mut self, include: bool) -> Self {
        self.include_archived = include;
        self
    }
}

/// 一条检索命中。
#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    /// 文档 ID。
    pub doc_id: String,
    /// 最终得分（已乘 trust 权重；同一查询内可比，跨查询不可比）。
    pub score: f64,
    /// BM25 原始得分。
    pub bm25_score: f64,
    /// 余弦相似度原始得分。
    pub vector_score: f64,
    /// BM25 通道内排名（1 起）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bm25_rank: Option<usize>,
    /// 向量通道内排名（1 起）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector_rank: Option<usize>,
    /// 分类。
    pub category: String,
    /// 作用域分区。
    pub scope: String,
    /// 信念持有者；`None` 表示客观事实。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    /// 外 → 内嵌套信念视角链；空表示单层 holder 或事实。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub perspective: Vec<String>,
    /// 最外层持有者的离散语气；与数值 confidence / trust 权重独立。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncertainty: Option<BeliefUncertainty>,
    /// 有效期开始（含）；`None` 表示无下界。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<i64>,
    /// 有效期结束（含）；`None` 表示无上界。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<i64>,
    /// 重要度。
    pub importance: u8,
    /// 是否固定住。
    pub pinned: bool,
    /// 当前生命周期状态。
    pub status: LifecycleStatus,
    /// 关联概念 ID。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub concepts: Vec<String>,
    /// 围绕命中词的摘要片段。
    pub snippet: String,
    /// 完整正文。
    pub text: String,
    /// 是否已确认。
    pub verified: bool,
    /// 来源可信层级。
    pub provenance: Provenance,
    /// 应用到最终得分上的 trust 权重。
    pub trust_weight: f64,
}

struct DocIndex {
    tf: HashMap<String, u32>,
    len: usize,
    vector: Vec<f32>,
    has_external_vector: bool,
    /// 仅正文的规范化分词集合，供写入时的 Jaccard 冲突检测复用。
    text_terms: HashSet<String>,
    /// 仅正文的规范化文本，供同视角同文检查复用。
    canonical_text: String,
}

/// 同视角判定使用的规范化槽位键。`category` 与旧比较一样保持原样，其余标识按
/// `text::canonical_text` 等价比较；`perspective` 为空时以 `holder` 作为单层链。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PerspectiveKey {
    category: String,
    scope: String,
    chain: Vec<String>,
}

impl PerspectiveKey {
    fn from_parts(
        category: &str,
        scope: &str,
        holder: Option<&str>,
        perspective: &[String],
    ) -> Self {
        let chain = if perspective.is_empty() {
            holder.into_iter().map(text::canonical_text).collect()
        } else {
            perspective
                .iter()
                .map(|value| text::canonical_text(value))
                .collect()
        };
        Self {
            category: category.to_string(),
            scope: text::canonical_text(scope),
            chain,
        }
    }

    fn of_doc(doc: &KnowledgeDoc) -> Self {
        Self::from_parts(
            &doc.category,
            &doc.scope,
            doc.holder.as_deref(),
            &doc.perspective,
        )
    }
}

/// 知识存储 + 检索引擎。
pub struct KnowledgeStore {
    dir: PathBuf,
    top_k: usize,
    conflict_threshold: f64,
    hybrid_vector_weight: f64,
    docs: BTreeMap<String, KnowledgeDoc>,
    index: HashMap<String, DocIndex>,
    perspective_buckets: HashMap<PerspectiveKey, BTreeSet<String>>,
    protected_paths: HashSet<String>,
}

impl KnowledgeStore {
    /// 打开（或创建）`<workspace>/knowledge/` 并加载全部文档、重建内存索引。
    pub(crate) fn new(
        workspace: &Path,
        top_k: usize,
        conflict_threshold: f64,
        hybrid_vector_weight: f64,
    ) -> Result<Self> {
        if top_k == 0 {
            return Err(MemoryError::Config("rag_top_k 必须大于 0".into()));
        }
        if !(conflict_threshold.is_finite() && (0.0..=1.0).contains(&conflict_threshold)) {
            return Err(MemoryError::Config(
                "conflict_threshold 必须在 [0.0, 1.0] 范围内".into(),
            ));
        }
        if !(hybrid_vector_weight.is_finite() && (0.0..=1.0).contains(&hybrid_vector_weight)) {
            return Err(MemoryError::Config(
                "hybrid_vector_weight 必须在 [0.0, 1.0] 范围内".into(),
            ));
        }
        let dir = workspace.join("knowledge");
        fs::create_dir_all(&dir)?;
        let mut store = Self {
            dir,
            top_k,
            conflict_threshold,
            hybrid_vector_weight,
            docs: BTreeMap::new(),
            index: HashMap::new(),
            perspective_buckets: HashMap::new(),
            protected_paths: HashSet::new(),
        };
        store.load()?;
        Ok(store)
    }

    /// 原子更新内存文档、检索索引和视角桶；调用方负责先成功落盘。
    fn install_doc(&mut self, doc: KnowledgeDoc) {
        let doc_id = doc.doc_id.clone();
        let new_key = PerspectiveKey::of_doc(&doc);
        if let Some(previous) = self.docs.get(&doc_id) {
            let old_key = PerspectiveKey::of_doc(previous);
            if old_key != new_key {
                let mut remove_empty = false;
                if let Some(bucket) = self.perspective_buckets.get_mut(&old_key) {
                    bucket.remove(&doc_id);
                    remove_empty = bucket.is_empty();
                }
                if remove_empty {
                    self.perspective_buckets.remove(&old_key);
                }
            }
        }
        self.index.insert(doc_id.clone(), build_index(&doc));
        self.perspective_buckets
            .entry(new_key)
            .or_default()
            .insert(doc_id.clone());
        self.docs.insert(doc_id, doc);
    }

    fn remove_indexed_doc(&mut self, doc_id: &str) -> Option<KnowledgeDoc> {
        let removed = self.docs.remove(doc_id)?;
        self.index.remove(doc_id);
        let key = PerspectiveKey::of_doc(&removed);
        let mut remove_empty = false;
        if let Some(bucket) = self.perspective_buckets.get_mut(&key) {
            bucket.remove(doc_id);
            remove_empty = bucket.is_empty();
        }
        if remove_empty {
            self.perspective_buckets.remove(&key);
        }
        Some(removed)
    }

    fn perspective_docs<'a>(
        &'a self,
        key: &PerspectiveKey,
    ) -> impl Iterator<Item = &'a KnowledgeDoc> + 'a {
        self.perspective_buckets
            .get(key)
            .into_iter()
            .flat_map(|bucket| bucket.iter())
            .filter_map(|doc_id| self.docs.get(doc_id))
    }

    /// 知识目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn doc_path(&self, doc_id: &str) -> PathBuf {
        self.dir
            .join(format!("{}.json", util::hashed_stem(doc_id, "doc")))
    }

    fn load(&mut self) -> Result<()> {
        self.docs.clear();
        self.index.clear();
        self.perspective_buckets.clear();
        self.protected_paths.clear();
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| util::has_json_extension(path))
            .collect();
        paths.sort();
        for path in paths {
            let bytes = fs::read(&path)?;
            // 单篇损坏不影响其它知识；doctor() 会报告具体的坏文件
            let Ok(doc) = serde_json::from_slice::<KnowledgeDoc>(&bytes) else {
                self.protected_paths.insert(util::path_identity(&path));
                continue;
            };
            if !valid_loaded_belief_metadata(&doc)
                || doc.doc_id.is_empty()
                || self.doc_path(&doc.doc_id) != path
                || self.docs.contains_key(&doc.doc_id)
            {
                // 文件名与内嵌 doc_id 不匹配或重复时，不能把它当作可安全覆盖的正常文档。
                self.protected_paths.insert(util::path_identity(&path));
                continue;
            }
            self.install_doc(doc);
        }
        Ok(())
    }

    fn upsert_doc(&mut self, doc: KnowledgeDoc) -> Result<()> {
        let path = self.doc_path(&doc.doc_id);
        let identity = util::path_identity(&path);
        let occupied_by_other = self
            .docs
            .keys()
            .any(|id| id != &doc.doc_id && util::path_identity(&self.doc_path(id)) == identity);
        let occupied_on_disk =
            !self.docs.contains_key(&doc.doc_id) && util::path_entry_exists(&path)?;
        if self.protected_paths.contains(&identity) || occupied_by_other || occupied_on_disk {
            return Err(MemoryError::Corrupt(format!(
                "知识文件 {} 已被其它文档占用或无法作为正常文档加载（JSON 损坏、doc_id / 文件名不匹配或重复、文件名哈希碰撞）；拒绝覆盖，请先体检并备份后手动修复或清理",
                path.display()
            )));
        }
        util::write_json_atomic(&path, &doc)?;
        self.install_doc(doc);
        Ok(())
    }

    fn validate_request(&self, req: &RememberRequest) -> Result<()> {
        if req.text.trim().is_empty() {
            return Err(MemoryError::InvalidInput("text 不能为空".into()));
        }
        if req.category.trim().is_empty() {
            return Err(MemoryError::InvalidInput(
                "category 必须为非空字符串".into(),
            ));
        }
        if req.scope.trim().is_empty() {
            return Err(MemoryError::InvalidInput("scope 必须为非空字符串".into()));
        }
        if req
            .holder
            .as_deref()
            .is_some_and(|holder| holder.trim().is_empty())
        {
            return Err(MemoryError::InvalidInput(
                "holder 必须为非空字符串；客观事实不要设置 holder".into(),
            ));
        }
        let mut holder = req.holder.clone();
        normalize_perspective(&req.perspective, &mut holder)?;
        validate_validity(req.valid_from, req.valid_until)?;
        validate_importance(req.importance)?;
        if let Some(id) = &req.doc_id {
            if id.trim().is_empty() {
                return Err(MemoryError::InvalidInput("doc_id 必须为非空字符串".into()));
            }
        }
        if let Some(confidence) = req.confidence {
            if !(confidence.is_finite() && (0.0..=1.0).contains(&confidence)) {
                return Err(MemoryError::InvalidInput(
                    "confidence 必须在 [0.0, 1.0] 范围内".into(),
                ));
            }
        }
        if let Some(vector) = &req.vector {
            validate_vector(vector, "vector")?;
        }
        Ok(())
    }

    /// 游戏回合缓冲前的完整只读预检：普通字段与外部向量空间。
    #[cfg(feature = "game")]
    pub(crate) fn validate_remember_for_game(&self, req: &RememberRequest) -> Result<()> {
        self.validate_request(req)?;
        if let Some(vector) = req.vector.as_deref() {
            let target = req
                .doc_id
                .as_deref()
                .filter(|doc_id| self.docs.contains_key(*doc_id));
            self.validate_vector_dimension_except(vector, target)?;
        }
        if let Some(id) = req.doc_id.as_deref() {
            let canonical = text::canonical_text(req.text.trim());
            if let Some(existing) = self.docs.get(id) {
                if req.confirm && text::canonical_text(&existing.text) != canonical {
                    let category = req.category.trim();
                    let scope = req.scope.trim();
                    let holder = req.holder.as_deref().map(str::trim);
                    let key = PerspectiveKey::from_parts(category, scope, holder, &req.perspective);
                    if let Some(other) = self.perspective_docs(&key).find(|other| {
                        other.doc_id != existing.doc_id
                            && same_validity(other, req.valid_from, req.valid_until)
                            && self
                                .index
                                .get(&other.doc_id)
                                .is_some_and(|index| index.canonical_text == canonical)
                    }) {
                        return Err(MemoryError::InvalidInput(format!(
                            "目标视角已有同文条目 {}，不能把 {} 覆盖后移入同一视角",
                            other.doc_id, existing.doc_id
                        )));
                    }
                }
            } else {
                let path = self.doc_path(id);
                let identity = util::path_identity(&path);
                let occupied_by_other = self.docs.keys().any(|other_id| {
                    other_id != id && util::path_identity(&self.doc_path(other_id)) == identity
                });
                let occupied_on_disk = util::path_entry_exists(&path)?;
                if self.protected_paths.contains(&identity) || occupied_by_other || occupied_on_disk
                {
                    return Err(MemoryError::Corrupt(format!(
                        "知识文件 {} 已被占用、受保护或与其它 doc_id 哈希碰撞，拒绝缓冲写入",
                        path.display()
                    )));
                }
            }
        }
        Ok(())
    }

    /// 写入一条知识（带冲突闸门）。
    ///
    /// 规则：
    /// 1. 显式 `doc_id` 指向已有条目且文本不同：未 `confirm` 返回 `needs_confirmation`
    ///    （`existing_doc_id`）；`confirm = true` 覆盖该条目，`revision + 1` 并记录旧正文；
    /// 2. `doc_id` 是新的、但同视角且**有效期重叠**存在 Jaccard 相似度 ≥ `conflict_threshold` 的条目：
    ///    - 文本规范化后完全相同且有效期端点也相同 → `unchanged`；
    ///    - 未 `confirm` → 返回 `needs_confirmation`（`similar_text`）；
    ///    - `confirm = true`：没有显式新 `doc_id` 时，把高度相似的已有条目视为更新目标覆盖之；
    ///      若显式指定了一个新的 `doc_id`，则按调用方意图新建一条独立文档；
    /// 3. 无冲突 → 新建。
    ///
    /// “同视角”指分类精确相同，且 `scope` / `holder` 规范化后相同：世界事实与某角色相信同一句
    /// 命题是两条独立知识，不同角色各自相信同一命题也不会互相去重或冲突。作用域与持有者比较忽略
    /// NFKC / 大小写 / 额外空白；`holder = None`（事实）与 `Some(..)`（信念）永不混为一条。
    /// 有效期两端均含（`None` 为无界）：不同有效期区间可并存同一正文以表达历史 / 未来事实，
    /// 相似冲突只比较有效期有交集的条目；相同标题的不同有效期不算重复。
    /// 确认覆盖会按请求写回其它元数据，但已有 `evidence` 会保留并与本次证据去重合并；
    /// 清空证据请用 `update_metadata(..., KnowledgeUpdate::new().evidence(vec![]))`。
    pub fn remember(&mut self, req: RememberRequest) -> Result<RememberResult> {
        self.validate_request(&req)?;
        let now = util::now_timestamp();
        let text = req.text.trim().to_string();
        let category = req.category.trim().to_string();
        let scope = req.scope.trim().to_string();
        let mut holder = req.holder.as_deref().map(str::trim).map(str::to_string);
        let perspective = normalize_perspective(&req.perspective, &mut holder)?;
        let valid_from = req.valid_from;
        let valid_until = req.valid_until;
        let source = normalize_source(&req.source);

        // 1) 显式 doc_id 已存在
        if let Some(id) = req.doc_id.as_deref() {
            if let Some(existing) = self.docs.get(id).cloned() {
                if text::canonical_text(&existing.text) == text::canonical_text(&text) {
                    return Ok(RememberResult {
                        status: RememberStatus::Unchanged,
                        doc: Some(existing),
                        similarity: Some(1.0),
                        conflict_reason: None,
                    });
                }
                let similarity =
                    text::jaccard(&text::token_set(&existing.text), &text::token_set(&text));
                if !req.confirm {
                    return Ok(RememberResult {
                        status: RememberStatus::NeedsConfirmation,
                        doc: Some(existing),
                        similarity: Some(round4(similarity)),
                        conflict_reason: Some(ConflictReason::ExistingDocId),
                    });
                }
                let canonical = text::canonical_text(&text);
                let key =
                    PerspectiveKey::from_parts(&category, &scope, holder.as_deref(), &perspective);
                if let Some(other) = self.perspective_docs(&key).find(|doc| {
                    doc.doc_id != existing.doc_id
                        && same_validity(doc, valid_from, valid_until)
                        && self
                            .index
                            .get(&doc.doc_id)
                            .is_some_and(|index| index.canonical_text == canonical)
                }) {
                    return Err(MemoryError::InvalidInput(format!(
                        "目标视角已有同文条目 {}，不能把 {} 覆盖后移入同一视角",
                        other.doc_id, existing.doc_id
                    )));
                }
                let updated = updated_doc(
                    &existing,
                    &req,
                    &text,
                    &category,
                    &scope,
                    holder.as_deref(),
                    &perspective,
                    valid_from,
                    valid_until,
                    &source,
                    &now,
                    "overwrite_confirmed",
                );
                if let Some(vector) = req.vector.as_deref() {
                    self.validate_vector_dimension_except(vector, Some(&existing.doc_id))?;
                }
                self.upsert_doc(updated.clone())?;
                return Ok(RememberResult {
                    status: RememberStatus::Updated,
                    doc: Some(updated),
                    similarity: Some(round4(similarity)),
                    conflict_reason: Some(ConflictReason::ExistingDocId),
                });
            }
        }

        // 同视角的规范化完全相同条目与阈值无关：即使 conflict_threshold=0
        // 关闭了“相似文本”拦截，重复写入同一句事实仍应幂等。
        let canonical = text::canonical_text(&text);
        let key = PerspectiveKey::from_parts(&category, &scope, holder.as_deref(), &perspective);
        if let Some(existing) = self.perspective_docs(&key).find(|doc| {
            same_validity(doc, valid_from, valid_until)
                && self
                    .index
                    .get(&doc.doc_id)
                    .is_some_and(|index| index.canonical_text == canonical)
        }) {
            return Ok(RememberResult {
                status: RememberStatus::Unchanged,
                doc: Some(existing.clone()),
                similarity: Some(1.0),
                conflict_reason: None,
            });
        }

        // 2) 同视角相似文本检测
        if self.conflict_threshold > 0.0 {
            let new_set = text::token_set(&text);
            let mut best: Option<(String, f64)> = None;
            for doc in self.perspective_docs(&key) {
                if !doc.overlaps_validity(valid_from, valid_until) {
                    continue;
                }
                let Some(index) = self.index.get(&doc.doc_id) else {
                    continue;
                };
                let similarity = jaccard_with_index(&new_set, index);
                if similarity >= self.conflict_threshold
                    && best
                        .as_ref()
                        .is_none_or(|(_, best_sim)| similarity > *best_sim)
                {
                    best = Some((doc.doc_id.clone(), similarity));
                }
            }
            if let Some((existing_id, similarity)) = best {
                let existing = self
                    .docs
                    .get(&existing_id)
                    .cloned()
                    .expect("相似检测来源一定存在");
                if !req.confirm {
                    return Ok(RememberResult {
                        status: RememberStatus::NeedsConfirmation,
                        doc: Some(existing),
                        similarity: Some(round4(similarity)),
                        conflict_reason: Some(ConflictReason::SimilarText),
                    });
                }
                // 显式给了新的 doc_id：按调用方意图新建独立条目
                if req.doc_id.is_none() {
                    let updated = updated_doc(
                        &existing,
                        &req,
                        &text,
                        &category,
                        &scope,
                        holder.as_deref(),
                        &perspective,
                        valid_from,
                        valid_until,
                        &source,
                        &now,
                        "similar_text_confirmed",
                    );
                    if let Some(vector) = req.vector.as_deref() {
                        self.validate_vector_dimension_except(vector, Some(&existing.doc_id))?;
                    }
                    self.upsert_doc(updated.clone())?;
                    return Ok(RememberResult {
                        status: RememberStatus::Updated,
                        doc: Some(updated),
                        similarity: Some(round4(similarity)),
                        conflict_reason: Some(ConflictReason::SimilarText),
                    });
                }
            }
        }

        // 3) 新建
        if let Some(vector) = req.vector.as_deref() {
            self.validate_vector_dimension(vector)?;
        }
        let doc_id = match &req.doc_id {
            Some(id) => id.clone(),
            None => self.generate_doc_id(
                &category,
                &scope,
                holder.as_deref(),
                &perspective,
                valid_from,
                valid_until,
                &text,
            ),
        };
        let doc = KnowledgeDoc {
            doc_id,
            text,
            category,
            scope,
            holder,
            perspective,
            uncertainty: req.uncertainty,
            valid_from,
            valid_until,
            importance: req.importance,
            pinned: req.pinned,
            status: LifecycleStatus::Active,
            reinforcement_count: 0,
            // `valid_from` 是有效期起点，不是一次真实强化；不把它复制成
            // last_reinforced_at，否则之后修正 valid_from 时衰减时钟仍停在
            // 旧值。lifecycle_anchor() 会在未真实强化时动态回退到 valid_from。
            last_reinforced_at: req.last_reinforced_at,
            source,
            provenance: req.provenance,
            verified: req.verified,
            confidence: req.confidence,
            tags: clean_tags(req.tags.clone()),
            concepts: clean_tags(req.concepts.clone()),
            evidence: req.evidence.clone(),
            revision: 1,
            created_at: now.clone(),
            updated_at: now,
            changes: Vec::new(),
            vector: req.vector.clone(),
        };
        self.upsert_doc(doc.clone())?;
        Ok(RememberResult {
            status: RememberStatus::Created,
            doc: Some(doc),
            similarity: None,
            conflict_reason: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn generate_doc_id(
        &self,
        category: &str,
        scope: &str,
        holder: Option<&str>,
        perspective: &[String],
        valid_from: Option<i64>,
        valid_until: Option<i64>,
        text: &str,
    ) -> String {
        let canonical = text::canonical_text(text);
        let has_validity = valid_from.is_some() || valid_until.is_some();
        // 保持旧 world/事实/无有效期文档的确定性 ID 不变；带视角或有效期的条目把它们纳入种子。
        let mut seed = if scope == DEFAULT_KNOWLEDGE_SCOPE && holder.is_none() && !has_validity {
            format!("{category}\n{canonical}")
        } else {
            let holder_key = holder
                .map(|holder| format!("holder:{holder}"))
                .unwrap_or_else(|| "fact".to_string());
            let perspective_key = if perspective.is_empty() {
                String::new()
            } else {
                format!("\nperspective:{}", perspective.join("\u{001f}"))
            };
            format!("{scope}\n{holder_key}{perspective_key}\n{category}\n{canonical}")
        };
        if has_validity {
            seed.push_str(&format!(
                "\nvalid_from={valid_from:?};valid_until={valid_until:?}"
            ));
        }
        let digest = util::sha256_hex(seed);
        let base = format!("k_{}", &digest[..12]);
        let mut candidate = base.clone();
        let mut counter = 1u32;
        while self.docs.contains_key(&candidate) {
            counter += 1;
            candidate = format!("{base}_{counter}");
        }
        candidate
    }

    /// 一个知识库只使用一个外部向量空间：新写入向量的维度必须与已有外部向量一致。
    fn validate_vector_dimension(&self, vector: &[f32]) -> Result<()> {
        self.validate_vector_dimension_except(vector, None)
    }

    fn validate_vector_dimension_except(
        &self,
        vector: &[f32],
        except_doc_id: Option<&str>,
    ) -> Result<()> {
        for doc in self.docs.values() {
            if except_doc_id == Some(doc.doc_id.as_str()) {
                continue;
            }
            if let Some(existing) = &doc.vector {
                if existing.len() != vector.len() {
                    return Err(MemoryError::InvalidInput(format!(
                        "vector 维度 {} 与已有文档 {} 的外部向量维度 {} 不一致；同一 workspace 只能使用一个向量空间",
                        vector.len(),
                        doc.doc_id,
                        existing.len()
                    )));
                }
            }
        }
        Ok(())
    }

    /// 确认一条知识：`verified = true`、`provenance = user`、`source = user-confirmed`。
    pub fn confirm(&mut self, doc_id: &str) -> Result<KnowledgeDoc> {
        let existing = self
            .docs
            .get(doc_id)
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("知识条目不存在: {doc_id}")))?;
        if existing.verified && existing.provenance == Provenance::User {
            return Ok(existing);
        }
        let now = util::now_timestamp();
        let mut doc = existing;
        doc.verified = true;
        doc.provenance = Provenance::User;
        doc.source = "user-confirmed".to_string();
        doc.revision = doc.revision.saturating_add(1);
        doc.updated_at = now.clone();
        doc.changes.push(KnowledgeChange {
            at: now,
            reason: "verified".to_string(),
            previous_text: None,
        });
        self.upsert_doc(doc.clone())?;
        Ok(doc)
    }

    /// 更新一条已有知识的元数据，不改正文、`doc_id` 与创建时间。
    ///
    /// 这是 `remember` 返回 `unchanged` 时的显式更新入口。字段语义见 [`KnowledgeUpdate`]。
    /// 没有实际变化时原样返回且不增加 revision；有变化时原子落盘、追加
    /// `metadata_updated` 审计记录并重建索引。移动视角 / 有效期后不能与既有条目同槽同文，
    /// 也不能与有效期重叠的既有近似文本绕过相似闸门。无效输入或磁盘写失败时内存状态不变。
    pub fn update_metadata(
        &mut self,
        doc_id: &str,
        update: KnowledgeUpdate,
    ) -> Result<KnowledgeDoc> {
        let existing = self
            .docs
            .get(doc_id)
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("知识条目不存在: {doc_id}")))?;
        let mut doc = existing.clone();
        let mut changed = false;
        let mut perspective_changed = false;
        let mut validity_changed = false;

        if let Some(category) = update.category {
            let category = category.trim();
            if category.is_empty() {
                return Err(MemoryError::InvalidInput(
                    "category 必须为非空字符串".into(),
                ));
            }
            if category != existing.category {
                doc.category = category.to_string();
                changed = true;
                perspective_changed = true;
            }
        }
        if let Some(scope) = update.scope {
            let scope = scope.trim();
            if scope.is_empty() {
                return Err(MemoryError::InvalidInput("scope 必须为非空字符串".into()));
            }
            if scope != doc.scope {
                doc.scope = scope.to_string();
                changed = true;
                perspective_changed = true;
            }
        }
        if let Some(holder) = update.holder {
            let holder = match holder {
                Some(holder) => {
                    let holder = holder.trim();
                    if holder.is_empty() {
                        return Err(MemoryError::InvalidInput(
                            "holder 必须为非空字符串；要清空请使用 clear_holder".into(),
                        ));
                    }
                    Some(holder.to_string())
                }
                None => None,
            };
            if holder != doc.holder {
                doc.holder = holder;
                // 旧调用只认识 holder；修改它时把任何嵌套链收敛为新的单层视角，
                // 不能留下“holder=carol 但 perspective=[alice,bob]”的不一致。
                doc.perspective.clear();
                changed = true;
                perspective_changed = true;
            }
        }
        if let Some(perspective) = update.perspective {
            let mut holder = doc.holder.clone();
            let perspective = normalize_perspective(&perspective, &mut holder)?;
            if holder != doc.holder || perspective != doc.perspective {
                doc.holder = holder;
                doc.perspective = perspective;
                changed = true;
                perspective_changed = true;
            }
        }
        if let Some(valid_from) = update.valid_from {
            if valid_from != doc.valid_from {
                doc.valid_from = valid_from;
                changed = true;
                validity_changed = true;
            }
        }
        if let Some(valid_until) = update.valid_until {
            if valid_until != doc.valid_until {
                doc.valid_until = valid_until;
                changed = true;
                validity_changed = true;
            }
        }
        if validity_changed {
            validate_validity(doc.valid_from, doc.valid_until)?;
        }
        if let Some(importance) = update.importance {
            validate_importance(importance)?;
            if importance != doc.importance {
                doc.importance = importance;
                changed = true;
            }
        }
        if let Some(pinned) = update.pinned {
            if pinned != doc.pinned {
                doc.pinned = pinned;
                changed = true;
            }
        }
        if let Some(status) = update.status {
            if status != doc.status {
                doc.status = status;
                changed = true;
            }
        }
        if perspective_changed || validity_changed {
            let canonical = text::canonical_text(&existing.text);
            let key = PerspectiveKey::from_parts(
                &doc.category,
                &doc.scope,
                doc.holder.as_deref(),
                &doc.perspective,
            );
            if let Some(other) = self.perspective_docs(&key).find(|other| {
                other.doc_id != existing.doc_id
                    && same_validity(other, doc.valid_from, doc.valid_until)
                    && self
                        .index
                        .get(&other.doc_id)
                        .is_some_and(|index| index.canonical_text == canonical)
            }) {
                return Err(MemoryError::InvalidInput(format!(
                    "目标视角 / 有效期（category={} / scope={} / holder={} / valid_from={:?} / valid_until={:?}）已有同文条目 {}，不能把 {} 移入同一槽位",
                    doc.category,
                    doc.scope,
                    doc.holder.as_deref().unwrap_or("fact"),
                    doc.valid_from,
                    doc.valid_until,
                    other.doc_id,
                    existing.doc_id
                )));
            }
            if self.conflict_threshold > 0.0 {
                let tokens = text::token_set(&existing.text);
                if let Some((other_id, similarity)) = self
                    .perspective_docs(&key)
                    .filter_map(|other| {
                        let index = self.index.get(&other.doc_id)?;
                        (other.doc_id != existing.doc_id
                            && other.overlaps_validity(doc.valid_from, doc.valid_until)
                            // 同文可借助不同有效期端点表达不同时代的同一命题；
                            // 已有测试允许仅移动有效期让同文重叠。这里只拦近似改写。
                            && index.canonical_text != canonical)
                            .then(|| (other.doc_id.as_str(), jaccard_with_index(&tokens, index)))
                    })
                    .filter(|(_, similarity)| *similarity >= self.conflict_threshold)
                    .max_by(|left, right| {
                        left.1.total_cmp(&right.1).then_with(|| right.0.cmp(left.0))
                    })
                {
                    return Err(MemoryError::InvalidInput(format!(
                        "目标视角 / 有效期与既有知识 {other_id} 相似（Jaccard {similarity:.3} ≥ 阈值 {:.3}）；元数据移动不能绕过相似冲突确认，请先显式合并或删除另一条",
                        self.conflict_threshold
                    )));
                }
            }
        }
        if let Some(source) = update.source {
            let source = normalize_source(&source);
            if source != doc.source {
                doc.source = source;
                changed = true;
            }
        }
        if let Some(provenance) = update.provenance {
            if provenance != doc.provenance {
                doc.provenance = provenance;
                changed = true;
            }
        }
        if let Some(verified) = update.verified {
            if verified != doc.verified {
                doc.verified = verified;
                changed = true;
            }
        }
        if let Some(confidence) = update.confidence {
            if let Some(value) = confidence {
                if !(value.is_finite() && (0.0..=1.0).contains(&value)) {
                    return Err(MemoryError::InvalidInput(
                        "confidence 必须在 [0.0, 1.0] 范围内".into(),
                    ));
                }
            }
            if confidence != doc.confidence {
                doc.confidence = confidence;
                changed = true;
            }
        }
        if let Some(uncertainty) = update.uncertainty {
            if uncertainty != doc.uncertainty {
                doc.uncertainty = uncertainty;
                changed = true;
            }
        }
        if let Some(tags) = update.tags {
            let tags = clean_tags(tags);
            if tags != doc.tags {
                doc.tags = tags;
                changed = true;
            }
        }
        if let Some(concepts) = update.concepts {
            let concepts = clean_tags(concepts);
            if concepts != doc.concepts {
                doc.concepts = concepts;
                changed = true;
            }
        }
        if let Some(evidence) = update.evidence {
            if evidence != doc.evidence {
                doc.evidence = evidence;
                changed = true;
            }
        }
        if let Some(vector) = update.vector {
            if let Some(vector) = &vector {
                validate_vector(vector, "vector")?;
                self.validate_vector_dimension_except(vector, Some(doc_id))?;
            }
            if vector != doc.vector {
                doc.vector = vector;
                changed = true;
            }
        }

        if !changed {
            return Ok(existing);
        }
        let now = util::now_timestamp();
        doc.revision = existing.revision.saturating_add(1);
        doc.updated_at = now.clone();
        doc.changes.push(KnowledgeChange {
            at: now,
            reason: "metadata_updated".to_string(),
            previous_text: None,
        });
        self.upsert_doc(doc.clone())?;
        Ok(doc)
    }

    /// 再次接触 / 使用一条知识：重要度升一级（最高 5）、记录强化次数与游戏时间锚点；
    /// 已软归档的条目会重新激活。时间锚点不能逆着游戏时间回退。
    pub fn reinforce(&mut self, doc_id: &str, game_time: i64) -> Result<KnowledgeDoc> {
        let existing = self
            .docs
            .get(doc_id)
            .cloned()
            .ok_or_else(|| MemoryError::NotFound(format!("知识条目不存在: {doc_id}")))?;
        if let Some(anchor) = existing.lifecycle_anchor() {
            if game_time < anchor {
                return Err(MemoryError::InvalidInput(format!(
                    "强化时间 {game_time} 不能早于知识 {doc_id} 的锚点 {anchor}"
                )));
            }
        }
        let now = util::now_timestamp();
        let mut doc = existing;
        doc.importance = doc
            .importance
            .saturating_add(1)
            .min(crate::lifecycle::MAX_MEMORY_IMPORTANCE);
        doc.reinforcement_count = doc.reinforcement_count.saturating_add(1);
        doc.last_reinforced_at = Some(game_time);
        doc.status = LifecycleStatus::Active;
        doc.revision = doc.revision.saturating_add(1);
        doc.updated_at = now.clone();
        doc.changes.push(KnowledgeChange {
            at: now,
            reason: "reinforced".to_string(),
            previous_text: None,
        });
        self.upsert_doc(doc.clone())?;
        Ok(doc)
    }

    /// 按显式游戏时间策略软归档过期的 Active 知识，或长期未强化且衰减到阈值的 Active 知识。
    ///
    /// 只改 `status`、`revision` 与 `changes`；不删除文件、不改正文、不回写衰减后的有效重要度。
    /// pinned 条目由 Hub 报告跳过数量；这里也直接跳过。每个文档单独原子写盘。
    pub fn apply_lifecycle(
        &mut self,
        game_time: i64,
        policy: &LifecyclePolicy,
    ) -> Result<Vec<LifecycleArchivedItem>> {
        policy.validate()?;
        let mut targets = Vec::new();
        for doc in self.docs.values() {
            if doc.status != LifecycleStatus::Active || doc.pinned {
                continue;
            }
            let steps = decay_steps(doc.lifecycle_anchor(), game_time, policy.stale_after);
            let effective = decayed_importance(doc.importance, steps);
            let reason = if policy.archive_expired
                && doc.valid_until.is_some_and(|until| until < game_time)
            {
                LifecycleArchiveReason::Expired
            } else if policy.archive_at_or_below > 0
                && steps > 0
                && effective <= policy.archive_at_or_below
            {
                LifecycleArchiveReason::Decayed
            } else {
                continue;
            };
            targets.push((
                doc.clone(),
                LifecycleArchivedItem {
                    id: doc.doc_id.clone(),
                    reason,
                    effective_importance: effective,
                    decay_steps: steps,
                },
            ));
        }
        let now = util::now_timestamp();
        let mut archived = Vec::with_capacity(targets.len());
        for (mut doc, item) in targets {
            doc.status = LifecycleStatus::Archived;
            doc.revision = doc.revision.saturating_add(1);
            doc.updated_at = now.clone();
            doc.changes.push(KnowledgeChange {
                at: now.clone(),
                reason: match item.reason {
                    LifecycleArchiveReason::Expired => "lifecycle_expired",
                    LifecycleArchiveReason::Decayed => "lifecycle_decayed",
                }
                .to_string(),
                previous_text: None,
            });
            self.upsert_doc(doc)?;
            archived.push(item);
        }
        Ok(archived)
    }

    /// 删除一条知识；返回是否确实删除了。
    pub fn remove(&mut self, doc_id: &str) -> Result<bool> {
        if !self.docs.contains_key(doc_id) {
            return Ok(false);
        }
        let path = self.doc_path(doc_id);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        self.remove_indexed_doc(doc_id);
        Ok(true)
    }

    /// 按 ID 获取一条知识。
    pub fn get(&self, doc_id: &str) -> Option<&KnowledgeDoc> {
        self.docs.get(doc_id)
    }

    /// 列出全部知识（可按分类过滤），按 `doc_id` 排序。
    pub fn list(&self, category: Option<&str>) -> Vec<KnowledgeDoc> {
        self.docs
            .values()
            .filter(|doc| category.is_none_or(|wanted| doc.category == wanted))
            .cloned()
            .collect()
    }

    /// 列出某读取视角内的知识（可按分类过滤）；作用域与持有者联合过滤。
    pub fn list_in_view(
        &self,
        category: Option<&str>,
        view: &KnowledgeView,
    ) -> Result<Vec<KnowledgeDoc>> {
        view.validate()?;
        Ok(self
            .docs
            .values()
            .filter(|doc| category.is_none_or(|wanted| doc.category == wanted) && view.matches(doc))
            .cloned()
            .collect())
    }

    /// 列出某读取视角内、在给定游戏时间点有效的知识；有效期两端均含。
    pub fn list_in_view_at(
        &self,
        category: Option<&str>,
        view: &KnowledgeView,
        game_time: i64,
    ) -> Result<Vec<KnowledgeDoc>> {
        view.validate()?;
        Ok(self
            .docs
            .values()
            .filter(|doc| {
                category.is_none_or(|wanted| doc.category == wanted)
                    && view.matches(doc)
                    && doc.status == LifecycleStatus::Active
                    && doc.is_valid_at(game_time)
            })
            .cloned()
            .collect())
    }

    /// 各分类的文档数量。
    pub fn category_stats(&self) -> BTreeMap<String, usize> {
        let mut stats = BTreeMap::new();
        for doc in self.docs.values() {
            *stats.entry(doc.category.clone()).or_insert(0) += 1;
        }
        stats
    }

    /// 删除全部知识文件；返回删除的条目数。
    pub fn clear_all(&mut self) -> Result<usize> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.docs.clear();
                self.index.clear();
                self.perspective_buckets.clear();
                self.protected_paths.clear();
                return Ok(0);
            }
            Err(err) => return Err(err.into()),
        };
        let mut paths = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                paths.push(path);
            }
        }
        let mut removed = 0;
        for path in paths {
            match fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    // 已删除一部分时从磁盘重建内存视图，避免“内存全空、磁盘还有文件”。
                    let _ = self.load();
                    return Err(err.into());
                }
            }
        }
        self.docs.clear();
        self.index.clear();
        self.perspective_buckets.clear();
        self.protected_paths.clear();
        Ok(removed)
    }

    /// 仅在磁盘数据已由外部事务移走后重置内存；不触碰文件。
    pub(crate) fn reset_after_clear(&mut self) {
        self.docs.clear();
        self.index.clear();
        self.perspective_buckets.clear();
        self.protected_paths.clear();
    }

    /// 检索知识。
    pub fn search(&self, query: &str, options: &SearchOptions) -> Result<Vec<SearchHit>> {
        let top_k = options.top_k.unwrap_or(self.top_k);
        if top_k == 0 {
            return Err(MemoryError::InvalidInput("top_k 必须大于 0".into()));
        }
        if let Some(view) = &options.view {
            view.validate()?;
        }
        if let Some(vector) = options.query_vector.as_deref() {
            validate_vector(vector, "query_vector")?;
            self.validate_vector_dimension(vector)?;
        }
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let query_tokens = text::tokenize(query);
        if query_tokens.is_empty() {
            return Ok(Vec::new());
        }
        if options.mode == SearchMode::Bm25 && self.docs.is_empty() {
            return Ok(Vec::new());
        }
        let candidates: Vec<&String> = self
            .docs
            .iter()
            .filter(|(_, doc)| {
                options
                    .category
                    .as_deref()
                    .is_none_or(|wanted| doc.category == wanted)
                    && options.view.as_ref().is_none_or(|view| view.matches(doc))
                    && options
                        .as_of
                        .is_none_or(|game_time| doc.is_valid_at(game_time))
                    && (options.include_archived || doc.status == LifecycleStatus::Active)
            })
            .map(|(id, _)| id)
            .collect();
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        // 语料级统计；分类过滤只限制候选，不改变 IDF（稳定排序）
        let total_docs = self.docs.len() as f64;
        let total_len: usize = self.index.values().map(|index| index.len).sum();
        let avg_len = if self.index.is_empty() {
            1.0
        } else {
            total_len as f64 / self.index.len() as f64
        };
        let mut query_df: HashMap<&str, usize> = HashMap::new();
        for token in &query_tokens {
            query_df.entry(token.as_str()).or_insert_with(|| {
                self.index
                    .values()
                    .filter(|index| index.tf.contains_key(token))
                    .count()
            });
        }

        let query_token_set: HashSet<&str> = query_tokens.iter().map(String::as_str).collect();
        let query_external = options.query_vector.as_deref();
        let hashed_query = if query_external.is_none() && options.mode != SearchMode::Bm25 {
            Some(text::hashed_vector(&query_tokens, text::VECTOR_DIM))
        } else {
            None
        };

        struct Row<'a> {
            doc: &'a KnowledgeDoc,
            bm25: f64,
            vector: f64,
        }
        struct FinalRow<'a> {
            doc: &'a KnowledgeDoc,
            score: f64,
            bm25: f64,
            vector: f64,
            bm25_rank: Option<usize>,
            vector_rank: Option<usize>,
        }
        fn select_top(mut rows: Vec<FinalRow<'_>>, top_k: usize) -> Vec<FinalRow<'_>> {
            let compare = |left: &FinalRow<'_>, right: &FinalRow<'_>| {
                right
                    .score
                    .total_cmp(&left.score)
                    .then_with(|| left.doc.doc_id.cmp(&right.doc.doc_id))
            };
            if rows.len() > top_k {
                rows.select_nth_unstable_by(top_k, compare);
                rows.truncate(top_k);
            }
            rows.sort_unstable_by(compare);
            rows
        }
        let mut rows: Vec<Row<'_>> = Vec::with_capacity(candidates.len());
        for id in &candidates {
            let Some(index) = self.index.get(*id) else {
                continue;
            };
            let doc = &self.docs[*id];

            // BM25
            let mut bm25 = 0.0f64;
            if index.len > 0 {
                let length_factor = index.len as f64 / avg_len;
                for token in &query_tokens {
                    let Some(&tf) = index.tf.get(token) else {
                        continue;
                    };
                    let df = *query_df.get(token.as_str()).unwrap_or(&0) as f64;
                    let idf = (total_docs / (df + 1.0)).max(1.0).ln() + 1.0;
                    let tf_factor = (tf as f64 * (BM25_K1 + 1.0))
                        / (tf as f64 + BM25_K1 * (1.0 - BM25_B + BM25_B * length_factor));
                    bm25 += idf * tf_factor;
                }
            }

            // 向量通道
            let mut vector = 0.0f64;
            if options.mode != SearchMode::Bm25 {
                if let Some(qv) = query_external {
                    if index.has_external_vector {
                        if qv.len() != index.vector.len() {
                            return Err(MemoryError::InvalidInput(format!(
                                "query_vector 维度 {} 与文档 {} 的向量维度 {} 不一致",
                                qv.len(),
                                doc.doc_id,
                                index.vector.len()
                            )));
                        }
                        vector = text::cosine(qv, &index.vector);
                    }
                } else if let Some(hq) = &hashed_query {
                    if !index.has_external_vector
                        && index
                            .tf
                            .keys()
                            .any(|token| query_token_set.contains(token.as_str()))
                    {
                        vector = text::cosine(hq, &index.vector);
                    }
                }
            }
            rows.push(Row { doc, bm25, vector });
        }

        match options.mode {
            SearchMode::Bm25 => {
                let mut ranked: Vec<&Row<'_>> = rows.iter().filter(|row| row.bm25 > 0.0).collect();
                ranked.sort_by(|a, b| {
                    b.bm25
                        .total_cmp(&a.bm25)
                        .then_with(|| a.doc.doc_id.cmp(&b.doc.doc_id))
                });
                let selected = select_top(
                    ranked
                        .into_iter()
                        .enumerate()
                        .map(|(index, row)| FinalRow {
                            doc: row.doc,
                            score: row.bm25 * row.doc.trust_weight(),
                            bm25: row.bm25,
                            vector: row.vector,
                            bm25_rank: Some(index + 1),
                            vector_rank: None,
                        })
                        .collect(),
                    top_k,
                );
                Ok(selected
                    .into_iter()
                    .map(|row| {
                        self.build_hit(
                            row.doc,
                            row.score,
                            row.bm25,
                            row.vector,
                            row.bm25_rank,
                            row.vector_rank,
                            &query_tokens,
                        )
                    })
                    .collect())
            }
            SearchMode::Vector => {
                let mut ranked: Vec<&Row<'_>> =
                    rows.iter().filter(|row| row.vector > 0.0).collect();
                ranked.sort_by(|a, b| {
                    b.vector
                        .total_cmp(&a.vector)
                        .then_with(|| a.doc.doc_id.cmp(&b.doc.doc_id))
                });
                let selected = select_top(
                    ranked
                        .into_iter()
                        .enumerate()
                        .map(|(index, row)| FinalRow {
                            doc: row.doc,
                            score: row.vector * row.doc.trust_weight(),
                            bm25: row.bm25,
                            vector: row.vector,
                            bm25_rank: None,
                            vector_rank: Some(index + 1),
                        })
                        .collect(),
                    top_k,
                );
                Ok(selected
                    .into_iter()
                    .map(|row| {
                        self.build_hit(
                            row.doc,
                            row.score,
                            row.bm25,
                            row.vector,
                            row.bm25_rank,
                            row.vector_rank,
                            &query_tokens,
                        )
                    })
                    .collect())
            }
            SearchMode::Hybrid => {
                let mut bm25_ranked: Vec<&Row<'_>> =
                    rows.iter().filter(|row| row.bm25 > 0.0).collect();
                bm25_ranked.sort_by(|a, b| {
                    b.bm25
                        .total_cmp(&a.bm25)
                        .then_with(|| a.doc.doc_id.cmp(&b.doc.doc_id))
                });
                // 权重为 0 表示 hybrid 不启用向量通道；否则纯向量命中会以 score=0 泄漏出来。
                let mut vector_ranked: Vec<&Row<'_>> = if self.hybrid_vector_weight > 0.0 {
                    rows.iter().filter(|row| row.vector > 0.0).collect()
                } else {
                    Vec::new()
                };
                vector_ranked.sort_by(|a, b| {
                    b.vector
                        .total_cmp(&a.vector)
                        .then_with(|| a.doc.doc_id.cmp(&b.doc.doc_id))
                });
                let mut bm25_ranks: HashMap<&str, usize> = HashMap::new();
                for (index, row) in bm25_ranked.iter().enumerate() {
                    bm25_ranks.insert(row.doc.doc_id.as_str(), index + 1);
                }
                let mut vector_ranks: HashMap<&str, usize> = HashMap::new();
                for (index, row) in vector_ranked.iter().enumerate() {
                    vector_ranks.insert(row.doc.doc_id.as_str(), index + 1);
                }
                let mut scored = Vec::with_capacity(rows.len());
                for row in &rows {
                    let bm25_rank = bm25_ranks.get(row.doc.doc_id.as_str()).copied();
                    let vector_rank = vector_ranks.get(row.doc.doc_id.as_str()).copied();
                    if bm25_rank.is_none() && vector_rank.is_none() {
                        continue;
                    }
                    let mut fused = 0.0;
                    if let Some(rank) = bm25_rank {
                        fused += 1.0 / (RRF_K + rank as f64);
                    }
                    if let Some(rank) = vector_rank {
                        fused += self.hybrid_vector_weight / (RRF_K + rank as f64);
                    }
                    scored.push(FinalRow {
                        doc: row.doc,
                        score: fused * row.doc.trust_weight(),
                        bm25: row.bm25,
                        vector: row.vector,
                        bm25_rank,
                        vector_rank,
                    });
                }
                Ok(select_top(scored, top_k)
                    .into_iter()
                    .map(|row| {
                        self.build_hit(
                            row.doc,
                            row.score,
                            row.bm25,
                            row.vector,
                            row.bm25_rank,
                            row.vector_rank,
                            &query_tokens,
                        )
                    })
                    .collect())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_hit(
        &self,
        doc: &KnowledgeDoc,
        score: f64,
        bm25_score: f64,
        vector_score: f64,
        bm25_rank: Option<usize>,
        vector_rank: Option<usize>,
        query_tokens: &[String],
    ) -> SearchHit {
        SearchHit {
            doc_id: doc.doc_id.clone(),
            score,
            bm25_score,
            vector_score,
            bm25_rank,
            vector_rank,
            category: doc.category.clone(),
            scope: doc.scope.clone(),
            holder: doc.holder.clone(),
            perspective: doc.perspective.clone(),
            uncertainty: doc.uncertainty,
            valid_from: doc.valid_from,
            valid_until: doc.valid_until,
            importance: doc.importance,
            pinned: doc.pinned,
            status: doc.status,
            concepts: doc.concepts.clone(),
            snippet: text::snippet(&doc.text, query_tokens, SNIPPET_MAX_CHARS),
            text: doc.text.clone(),
            verified: doc.verified,
            provenance: doc.provenance,
            trust_weight: doc.trust_weight(),
        }
    }
}

fn normalize_source(source: &str) -> String {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

fn validate_vector(vector: &[f32], field: &str) -> Result<()> {
    if vector.is_empty() || vector.iter().any(|value| !value.is_finite()) {
        return Err(MemoryError::InvalidInput(format!(
            "{field} 必须是非空的有限数字列表"
        )));
    }
    Ok(())
}

fn clean_tags(tags: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

fn validate_validity(valid_from: Option<i64>, valid_until: Option<i64>) -> Result<()> {
    if matches!((valid_from, valid_until), (Some(from), Some(until)) if from > until) {
        return Err(MemoryError::InvalidInput(
            "valid_from 不能晚于 valid_until（两端均为游戏内闭区间）".into(),
        ));
    }
    Ok(())
}

fn same_identifier(left: &str, right: &str) -> bool {
    text::canonical_text(left) == text::canonical_text(right)
}

fn normalize_perspective(
    perspective: &[String],
    holder: &mut Option<String>,
) -> Result<Vec<String>> {
    if perspective.len() > MAX_BELIEF_NESTING {
        return Err(MemoryError::InvalidInput(format!(
            "perspective 最多 {MAX_BELIEF_NESTING} 层"
        )));
    }
    let mut chain = Vec::with_capacity(perspective.len());
    for value in perspective {
        let value = value.trim();
        if value.is_empty() {
            return Err(MemoryError::InvalidInput(
                "perspective 不能包含空角色 ID".into(),
            ));
        }
        chain.push(value.to_string());
    }
    if chain.is_empty() {
        if holder
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        {
            return Err(MemoryError::InvalidInput(
                "holder 必须为非空字符串；客观事实不要设置 holder".into(),
            ));
        }
        return Ok(Vec::new());
    }
    match holder.as_deref() {
        Some(value) if !same_identifier(value, &chain[0]) => {
            return Err(MemoryError::InvalidInput(
                "perspective 的最外层必须等于 holder".into(),
            ))
        }
        Some(value) => chain[0] = value.trim().to_string(),
        None => *holder = Some(chain[0].clone()),
    }
    // 单层视角与旧 holder 完全等价，保持空 perspective 以维持旧 ID / 哈希。
    if chain.len() <= 1 {
        chain.clear();
    }
    Ok(chain)
}

fn valid_loaded_belief_metadata(doc: &KnowledgeDoc) -> bool {
    if doc
        .holder
        .as_deref()
        .is_some_and(|holder| holder.trim().is_empty() || holder.trim() != holder)
    {
        return false;
    }
    if doc.perspective.is_empty() {
        return true;
    }
    // 非空 perspective 必须是规范化多层链；单层应规范回 holder-only，不能靠手工
    // JSON 造出“holder=Bob 但被 Alice→Bob 视角持有”的越权卡片。
    let Some(holder) = doc.holder.as_deref() else {
        return false;
    };
    doc.perspective.len() >= 2
        && doc.perspective.len() <= MAX_BELIEF_NESTING
        && doc
            .perspective
            .iter()
            .all(|value| !value.trim().is_empty() && value.trim() == value)
        && same_identifier(holder, &doc.perspective[0])
}

fn same_validity(doc: &KnowledgeDoc, valid_from: Option<i64>, valid_until: Option<i64>) -> bool {
    doc.valid_from == valid_from && doc.valid_until == valid_until
}

#[allow(clippy::too_many_arguments)]
fn updated_doc(
    existing: &KnowledgeDoc,
    req: &RememberRequest,
    text: &str,
    category: &str,
    scope: &str,
    holder: Option<&str>,
    perspective: &[String],
    valid_from: Option<i64>,
    valid_until: Option<i64>,
    source: &str,
    now: &str,
    reason: &str,
) -> KnowledgeDoc {
    let mut doc = existing.clone();
    doc.text = text.to_string();
    doc.category = category.to_string();
    doc.scope = scope.to_string();
    doc.holder = holder.map(str::to_string);
    doc.perspective = perspective.to_vec();
    doc.uncertainty = req.uncertainty;
    doc.valid_from = valid_from;
    doc.valid_until = valid_until;
    doc.importance = req.importance;
    doc.pinned = req.pinned;
    doc.status = LifecycleStatus::Active;
    doc.reinforcement_count = 0;
    doc.last_reinforced_at = req.last_reinforced_at;
    doc.source = source.to_string();
    doc.provenance = req.provenance;
    doc.verified = req.verified;
    doc.confidence = req.confidence;
    doc.tags = clean_tags(req.tags.clone());
    doc.concepts = clean_tags(req.concepts.clone());
    // 确认改写正文不应抹掉历史证据：证据链也是 Episode 巩固的持久幂等标记。
    // 需要显式清空时走 KnowledgeUpdate::evidence(vec![])。
    doc.evidence = existing.evidence.clone();
    for item in &req.evidence {
        if !doc.evidence.contains(item) {
            doc.evidence.push(item.clone());
        }
    }
    doc.vector = req.vector.clone();
    doc.revision = existing.revision.saturating_add(1);
    doc.updated_at = now.to_string();
    doc.changes.push(KnowledgeChange {
        at: now.to_string(),
        reason: reason.to_string(),
        previous_text: Some(existing.text.clone()),
    });
    doc
}

fn build_index(doc: &KnowledgeDoc) -> DocIndex {
    let mut tokens = text::tokenize(&doc.text);
    let text_terms: HashSet<String> = tokens.iter().cloned().collect();
    let canonical_text = text::canonical_text(&doc.text);
    for tag in &doc.tags {
        tokens.extend(text::tokenize(tag));
    }
    tokens.extend(text::tokenize(&doc.category));
    let tf = text::token_frequencies(&tokens);
    let len = tokens.len();
    let (vector, has_external_vector) = match &doc.vector {
        Some(vector) if !vector.is_empty() => (vector.clone(), true),
        _ => (text::hashed_vector(&tokens, text::VECTOR_DIM), false),
    };
    DocIndex {
        tf,
        len,
        vector,
        has_external_vector,
        text_terms,
        canonical_text,
    }
}

fn jaccard_with_index(terms: &HashSet<String>, index: &DocIndex) -> f64 {
    let intersection = if terms.len() <= index.text_terms.len() {
        terms
            .iter()
            .filter(|term| index.text_terms.contains(term.as_str()))
            .count()
    } else {
        index
            .text_terms
            .iter()
            .filter(|term| terms.contains(term.as_str()))
            .count()
    };
    let union = terms.len() + index.text_terms.len() - intersection;
    if union == 0 {
        0.0
    } else {
        intersection as f64 / union as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(id: &str, text: &str, verified: bool, provenance: Provenance) -> KnowledgeDoc {
        KnowledgeDoc {
            doc_id: id.to_string(),
            text: text.to_string(),
            category: "c".to_string(),
            scope: DEFAULT_KNOWLEDGE_SCOPE.to_string(),
            holder: None,
            perspective: vec![],
            uncertainty: None,
            valid_from: None,
            valid_until: None,
            importance: crate::lifecycle::DEFAULT_MEMORY_IMPORTANCE,
            pinned: false,
            status: LifecycleStatus::Active,
            reinforcement_count: 0,
            last_reinforced_at: None,
            source: "unknown".to_string(),
            provenance,
            verified,
            confidence: None,
            tags: vec![],
            concepts: vec![],
            evidence: vec![],
            revision: 1,
            created_at: "t".to_string(),
            updated_at: "t".to_string(),
            changes: vec![],
            vector: None,
        }
    }

    fn assert_index_consistent(store: &KnowledgeStore) {
        assert_eq!(store.docs.len(), store.index.len());
        let mut expected: HashMap<PerspectiveKey, BTreeSet<String>> = HashMap::new();
        for (doc_id, doc) in &store.docs {
            assert!(store.index.contains_key(doc_id));
            expected
                .entry(PerspectiveKey::of_doc(doc))
                .or_default()
                .insert(doc_id.clone());
        }
        assert_eq!(store.perspective_buckets, expected);
    }

    #[test]
    fn trust_weight_prefers_verified_and_penalizes_model() {
        let verified = doc("a", "x", true, Provenance::Model);
        let model = doc("b", "x", false, Provenance::Model);
        let user = doc("c", "x", false, Provenance::User);
        let authored = doc("d", "x", false, Provenance::Authored);
        assert_eq!(verified.trust_weight(), 1.0);
        assert_eq!(model.trust_weight(), 0.7);
        assert!(user.trust_weight() > model.trust_weight());
        assert!(authored.trust_weight() > model.trust_weight());
        assert!(user.trust_weight() < 1.0);
    }

    #[test]
    fn tags_and_category_are_indexed() {
        let mut d = doc("a", "qwerty", true, Provenance::Authored);
        d.tags = vec!["uniquetag".to_string()];
        d.category = "specialcat".to_string();
        let index = build_index(&d);
        assert!(index.tf.contains_key("uniquetag"));
        assert!(index.tf.contains_key("specialcat"));
    }

    #[test]
    fn cached_conflict_terms_match_fresh_text_only_jaccard() {
        let mut indexed = doc(
            "a",
            "Ａｌｐｈａ beta beta 龙 龙 火",
            true,
            Provenance::Authored,
        );
        indexed.tags = vec!["sharedtag".to_string()];
        indexed.category = "sharedcat".to_string();
        let index = build_index(&indexed);
        let candidate = "alpha BETA gamma 龙";
        let expected = text::jaccard(&text::token_set(&indexed.text), &text::token_set(candidate));
        let actual = jaccard_with_index(&text::token_set(candidate), &index);
        assert_eq!(actual.to_bits(), expected.to_bits());
        assert_eq!(index.canonical_text, text::canonical_text(&indexed.text));
        assert!(!index.text_terms.contains("sharedtag"));
        assert!(!index.text_terms.contains("sharedcat"));

        let empty = doc("b", " \n\t", true, Provenance::Authored);
        assert_eq!(
            jaccard_with_index(&HashSet::new(), &build_index(&empty)),
            0.0
        );
    }

    #[test]
    fn perspective_buckets_follow_canonical_lookup_moves_removes_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = KnowledgeStore::new(dir.path(), 10, 0.99, 0.5).unwrap();
        let first = store
            .remember(
                RememberRequest::new("red lantern signal", "cat")
                    .scope("ScopeA")
                    .holder("Alice"),
            )
            .unwrap()
            .doc
            .unwrap()
            .doc_id;
        let second = store
            .remember(
                RememberRequest::new("amber compass calibration", "cat")
                    .scope("ScopeA")
                    .holder("Bob"),
            )
            .unwrap()
            .doc
            .unwrap()
            .doc_id;
        assert_ne!(first, second);
        assert_index_consistent(&store);

        let duplicate = store
            .remember(
                RememberRequest::new("RED LANTERN SIGNAL", "cat")
                    .scope("scopea")
                    .holder("alice"),
            )
            .unwrap();
        assert_eq!(duplicate.status, RememberStatus::Unchanged);
        assert_eq!(duplicate.doc.unwrap().doc_id, first);
        assert_eq!(store.docs.len(), 2);

        let moved = store
            .update_metadata(&first, KnowledgeUpdate::new().holder("Carol"))
            .unwrap();
        assert_eq!(moved.holder.as_deref(), Some("Carol"));
        assert_index_consistent(&store);

        let mut reopened = KnowledgeStore::new(dir.path(), 10, 0.99, 0.5).unwrap();
        assert_index_consistent(&reopened);
        assert_eq!(reopened.docs.len(), 2);
        let moved_duplicate = reopened
            .remember(
                RememberRequest::new("red lantern signal", "cat")
                    .scope("scopea")
                    .holder("carol"),
            )
            .unwrap();
        assert_eq!(moved_duplicate.status, RememberStatus::Unchanged);
        assert_eq!(moved_duplicate.doc.unwrap().doc_id, first);

        assert!(reopened.remove(&first).unwrap());
        assert_index_consistent(&reopened);
        assert_eq!(reopened.clear_all().unwrap(), 1);
        assert_index_consistent(&reopened);
        assert!(reopened.perspective_buckets.is_empty());
    }
}
