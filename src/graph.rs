//! 面向游戏知识的关系图：概念节点、有类型 / 权重的边与多跳联想。
//!
//! 概念是独立实体，知识卡片用 `concepts: Vec<String>` 引用概念。关系有方向与类型，
//! 但联想遍历按关联强度双向走边；路径分数随跳数衰减，结果带最佳路径供宿主解释。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MemoryError, Result};
use crate::knowledge::{KnowledgeDoc, KnowledgeView};
use crate::text;
use crate::util;

const GRAPH_DIR: &str = "relations";
const GRAPH_FILE: &str = "graph.json";
const GRAPH_FORMAT: &str = "agfm-knowledge-graph";
const GRAPH_VERSION: u32 = 1;

/// 图谱中的概念节点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Concept {
    /// 稳定 ID；关系端点引用它。
    pub concept_id: String,
    /// 主名称。
    pub name: String,
    /// 别名，用于种子匹配。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// 可选描述，只参与种子匹配，不作为全文知识检索。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 首次创建时间（RFC 3339）。
    pub created_at: String,
    /// 最近更新时间（RFC 3339）。
    pub updated_at: String,
}

/// 创建或完整替换一个概念的请求；同一 `concept_id` 再次提交会保留 `created_at`。
#[derive(Debug, Clone)]
pub struct ConceptRequest {
    /// 稳定概念 ID。
    pub concept_id: String,
    /// 主名称。
    pub name: String,
    /// 别名。
    pub aliases: Vec<String>,
    /// 可选描述。
    pub description: Option<String>,
}

impl ConceptRequest {
    /// 创建最小概念请求。
    pub fn new(concept_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            concept_id: concept_id.into(),
            name: name.into(),
            aliases: Vec::new(),
            description: None,
        }
    }

    /// 追加一个别名。
    pub fn alias(mut self, alias: impl Into<String>) -> Self {
        self.aliases.push(alias.into());
        self
    }

    /// 追加多个别名。
    pub fn aliases<I, S>(mut self, aliases: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.aliases.extend(aliases.into_iter().map(Into::into));
        self
    }

    /// 设置描述。
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// 一条有类型、有方向、有权重的概念关系。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Relation {
    /// 由 `(from, kind, to)` 派生的稳定 ID；同三元组再次提交是更新。
    pub relation_id: String,
    /// 起点概念 ID。
    pub from: String,
    /// 终点概念 ID。
    pub to: String,
    /// 关系类型，例如 `holder_of`、`unlocks`、`located_in`、`rival_of`。
    pub kind: String,
    /// 关联强度 `(0, 1]`，参与多跳路径分数。
    pub weight: f64,
    /// 可选备注。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// 首次创建时间（RFC 3339）。
    pub created_at: String,
    /// 最近更新时间（RFC 3339）。
    pub updated_at: String,
}

/// 创建或更新关系的请求。
#[derive(Debug, Clone)]
pub struct RelationRequest {
    /// 起点概念 ID。
    pub from: String,
    /// 终点概念 ID。
    pub to: String,
    /// 关系类型。
    pub kind: String,
    /// 关联强度 `(0, 1]`，默认 1.0。
    pub weight: f64,
    /// 可选备注。
    pub note: Option<String>,
}

impl RelationRequest {
    /// 以默认权重 1.0 创建关系请求。
    pub fn new(from: impl Into<String>, to: impl Into<String>, kind: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            kind: kind.into(),
            weight: 1.0,
            note: None,
        }
    }

    /// 设置关联强度 `(0, 1]`。
    pub fn weight(mut self, weight: f64) -> Self {
        self.weight = weight;
        self
    }

    /// 设置备注。
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

/// 多跳联想参数。
#[derive(Debug, Clone)]
pub struct AssociationOptions {
    /// 最大跳数，默认 2，允许 `1..=8`。
    pub max_hops: usize,
    /// 关联知识返回条数，默认 10，必须 > 0。
    pub top_k: usize,
    /// 每跳的额外衰减因子 `(0, 1]`，默认 0.5；路径分数 = 种子分 × Π(边权 × hop_decay)。
    pub hop_decay: f64,
    /// 低于该路径分数的中间 / 结果概念被剪枝，默认 0.05，范围 `[0, 1]`。
    pub min_score: f64,
    /// 只允许这些关系类型参与遍历；空集合表示全部。
    pub relation_kinds: Vec<String>,
    /// 显式种子概念 ID；不存在会返回 `NotFound`。可与文本种子同时使用。
    pub seeds: Vec<String>,
    /// 可选知识视角过滤，只筛最终关联知识，不限制概念图遍历。
    pub view: Option<KnowledgeView>,
    /// 只返回该游戏时间点有效的知识（两端含）。
    pub as_of: Option<i64>,
    /// 是否也返回 Archived 知识，默认 false。
    pub include_archived: bool,
}

impl Default for AssociationOptions {
    fn default() -> Self {
        Self {
            max_hops: 2,
            top_k: 10,
            hop_decay: 0.5,
            min_score: 0.05,
            relation_kinds: Vec::new(),
            seeds: Vec::new(),
            view: None,
            as_of: None,
            include_archived: false,
        }
    }
}

impl AssociationOptions {
    /// 默认参数。
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置最大跳数 `1..=8`。
    pub fn max_hops(mut self, max_hops: usize) -> Self {
        self.max_hops = max_hops;
        self
    }

    /// 设置关联知识条数。
    pub fn top_k(mut self, top_k: usize) -> Self {
        self.top_k = top_k;
        self
    }

    /// 设置每跳衰减因子。
    pub fn hop_decay(mut self, hop_decay: f64) -> Self {
        self.hop_decay = hop_decay;
        self
    }

    /// 设置路径分数剪枝下限。
    pub fn min_score(mut self, min_score: f64) -> Self {
        self.min_score = min_score;
        self
    }

    /// 加入一个允许的关系类型。
    pub fn relation_kind(mut self, kind: impl Into<String>) -> Self {
        self.relation_kinds.push(kind.into());
        self
    }

    /// 加入多个允许的关系类型。
    pub fn relation_kinds<I, S>(mut self, kinds: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.relation_kinds
            .extend(kinds.into_iter().map(Into::into));
        self
    }

    /// 加入一个显式种子概念 ID。
    pub fn seed(mut self, concept_id: impl Into<String>) -> Self {
        self.seeds.push(concept_id.into());
        self
    }

    /// 加入多个显式种子概念 ID。
    pub fn seeds<I, S>(mut self, seeds: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.seeds.extend(seeds.into_iter().map(Into::into));
        self
    }

    /// 设置关联知识视角过滤（概念图本身不按视角隐藏）。
    pub fn view(mut self, view: KnowledgeView) -> Self {
        self.view = Some(view);
        self
    }

    /// 限定关联知识的有效期时间点。
    pub fn as_of(mut self, game_time: i64) -> Self {
        self.as_of = Some(game_time);
        self
    }

    /// 是否包含 Archived 知识。
    pub fn include_archived(mut self, include: bool) -> Self {
        self.include_archived = include;
        self
    }

    fn validate(&self) -> Result<()> {
        if !(1..=8).contains(&self.max_hops) {
            return Err(MemoryError::InvalidInput(
                "max_hops 必须在 1..=8 范围内".into(),
            ));
        }
        if self.top_k == 0 {
            return Err(MemoryError::InvalidInput("top_k 必须大于 0".into()));
        }
        if !(self.hop_decay.is_finite() && self.hop_decay > 0.0 && self.hop_decay <= 1.0) {
            return Err(MemoryError::InvalidInput(
                "hop_decay 必须在 (0.0, 1.0] 范围内".into(),
            ));
        }
        if !(self.min_score.is_finite() && (0.0..=1.0).contains(&self.min_score)) {
            return Err(MemoryError::InvalidInput(
                "min_score 必须在 [0.0, 1.0] 范围内".into(),
            ));
        }
        if self
            .relation_kinds
            .iter()
            .any(|kind| kind.trim().is_empty())
        {
            return Err(MemoryError::InvalidInput(
                "relation_kinds 不能包含空字符串".into(),
            ));
        }
        if self.seeds.iter().any(|seed| seed.trim().is_empty()) {
            return Err(MemoryError::InvalidInput("seeds 不能包含空概念 ID".into()));
        }
        if let Some(view) = &self.view {
            view.validate()?;
        }
        Ok(())
    }
}

/// 一个到达的概念及其最佳路径。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConceptHit {
    /// 完整概念节点。
    pub concept: Concept,
    /// 最佳路径分数（种子为 1.0，逐跳乘以边权与 `hop_decay`）。
    pub score: f64,
    /// 跳数；种子为 0。
    pub hops: usize,
    /// 从种子到该概念的最佳概念 ID 路径（含两端）。
    pub path: Vec<String>,
}

/// 只包含概念图遍历的结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GraphAssociation {
    /// 原始查询文本。
    pub query: String,
    /// 匹配到的 / 显式给定的种子概念 ID。
    pub seed_concepts: Vec<String>,
    /// 到达的概念，按分数降序、ID 升序。
    pub concepts: Vec<ConceptHit>,
}

/// 一条被概念关联到的知识文档。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AssociatedKnowledge {
    /// 完整知识文档，保留作用域、有效期、生命周期与可信度字段。
    pub doc: KnowledgeDoc,
    /// 该文档引用的已到达概念中的最高分数。
    pub score: f64,
    /// 命中的概念 ID，按分数降序、ID 升序。
    pub matched_concepts: Vec<String>,
}

/// `MemoryHub::associate` 的完整可解释结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AssociationResult {
    /// 原始查询文本。
    pub query: String,
    /// 匹配到的 / 显式给定的种子概念 ID。
    pub seed_concepts: Vec<String>,
    /// 到达的概念路径，按分数降序。
    pub concepts: Vec<ConceptHit>,
    /// 引用已到达概念且通过知识视角 / 有效性 / 归档过滤的知识，按分数降序，最多 `top_k`。
    pub knowledge: Vec<AssociatedKnowledge>,
}

/// 一张 `relations/graph.json` 文件：概念与关系都是原子写入的人类可读 JSON。
#[derive(Debug, Serialize, Deserialize)]
struct GraphFile {
    format: String,
    version: u32,
    concepts: BTreeMap<String, Concept>,
    relations: BTreeMap<String, Relation>,
}

/// 概念 / 关系图存储。
pub struct GraphStore {
    dir: PathBuf,
    path: PathBuf,
    concepts: BTreeMap<String, Concept>,
    relations: BTreeMap<String, Relation>,
}

impl GraphStore {
    pub(crate) fn new(workspace: &Path) -> Result<Self> {
        let dir = workspace.join(GRAPH_DIR);
        fs::create_dir_all(&dir)?;
        let path = dir.join(GRAPH_FILE);
        let mut store = Self {
            dir,
            path,
            concepts: BTreeMap::new(),
            relations: BTreeMap::new(),
        };
        match fs::read(&store.path) {
            Ok(bytes) => {
                let graph: GraphFile = serde_json::from_slice(&bytes).map_err(|err| {
                    MemoryError::Corrupt(format!("解析 {} 失败: {err}", store.path.display()))
                })?;
                if graph.format != GRAPH_FORMAT || graph.version != GRAPH_VERSION {
                    return Err(MemoryError::Corrupt(format!(
                        "{} 不是受支持的知识关系图",
                        store.path.display()
                    )));
                }
                for (id, concept) in &graph.concepts {
                    validate_concept_entry(id, concept)?;
                }
                for (key, relation) in &graph.relations {
                    validate_relation_entry(key, relation, &graph.concepts)?;
                }
                store.concepts = graph.concepts;
                store.relations = graph.relations;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        Ok(store)
    }

    /// 图谱目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn write_state(
        &self,
        concepts: &BTreeMap<String, Concept>,
        relations: &BTreeMap<String, Relation>,
    ) -> Result<()> {
        util::write_json_atomic(
            &self.path,
            &GraphFile {
                format: GRAPH_FORMAT.to_string(),
                version: GRAPH_VERSION,
                concepts: concepts.clone(),
                relations: relations.clone(),
            },
        )
    }

    /// 创建或完整替换一个概念；保留旧 `created_at`，写盘成功后才替换内存。
    pub fn upsert_concept(&mut self, request: ConceptRequest) -> Result<Concept> {
        let concept_id = required_trimmed(&request.concept_id, "concept_id")?;
        let name = required_trimmed(&request.name, "name")?;
        let aliases = normalized_aliases(request.aliases);
        let description = normalized_optional(request.description);
        let now = util::now_timestamp();
        let created_at = self
            .concepts
            .get(&concept_id)
            .map_or_else(|| now.clone(), |existing| existing.created_at.clone());
        let concept = Concept {
            concept_id: concept_id.clone(),
            name,
            aliases,
            description,
            created_at,
            updated_at: now,
        };
        let mut concepts = self.concepts.clone();
        concepts.insert(concept_id, concept.clone());
        self.write_state(&concepts, &self.relations)?;
        self.concepts = concepts;
        Ok(concept)
    }

    /// 删除概念并级联删除所有引用它的关系（知识卡片上的字符串引用保持不变、变为不可达）。
    pub fn remove_concept(&mut self, concept_id: &str) -> Result<bool> {
        let concept_id = concept_id.trim();
        if !self.concepts.contains_key(concept_id) {
            return Ok(false);
        }
        let mut concepts = self.concepts.clone();
        concepts.remove(concept_id);
        let relations: BTreeMap<String, Relation> = self
            .relations
            .iter()
            .filter(|(_, relation)| relation.from != concept_id && relation.to != concept_id)
            .map(|(id, relation)| (id.clone(), relation.clone()))
            .collect();
        self.write_state(&concepts, &relations)?;
        self.concepts = concepts;
        self.relations = relations;
        Ok(true)
    }

    /// 按 ID 获取概念。
    pub fn get_concept(&self, concept_id: &str) -> Option<&Concept> {
        self.concepts.get(concept_id.trim())
    }

    /// 全部概念，按 ID 排序。
    pub fn list_concepts(&self) -> Vec<Concept> {
        self.concepts.values().cloned().collect()
    }

    /// 新增关系，或更新同一 `(from, kind, to)` 三元组的权重 / 备注。
    pub fn relate(&mut self, request: RelationRequest) -> Result<Relation> {
        let from = required_trimmed(&request.from, "from")?;
        let to = required_trimmed(&request.to, "to")?;
        let kind = required_trimmed(&request.kind, "kind")?;
        validate_relation(&from, &to, &kind, request.weight)?;
        if !self.concepts.contains_key(&from) {
            return Err(MemoryError::NotFound(format!("关系起点概念不存在: {from}")));
        }
        if !self.concepts.contains_key(&to) {
            return Err(MemoryError::NotFound(format!("关系终点概念不存在: {to}")));
        }
        let relation_id = relation_id(&from, &kind, &to);
        let now = util::now_timestamp();
        let created_at = self
            .relations
            .get(&relation_id)
            .map_or_else(|| now.clone(), |existing| existing.created_at.clone());
        let relation = Relation {
            relation_id: relation_id.clone(),
            from,
            to,
            kind,
            weight: request.weight,
            note: normalized_optional(request.note),
            created_at,
            updated_at: now,
        };
        let mut relations = self.relations.clone();
        relations.insert(relation_id, relation.clone());
        self.write_state(&self.concepts, &relations)?;
        self.relations = relations;
        Ok(relation)
    }

    /// 按精确 relation_id 删除关系。
    pub fn unrelate(&mut self, relation_id: &str) -> Result<bool> {
        let relation_id = relation_id.trim();
        if !self.relations.contains_key(relation_id) {
            return Ok(false);
        }
        let mut relations = self.relations.clone();
        relations.remove(relation_id);
        self.write_state(&self.concepts, &relations)?;
        self.relations = relations;
        Ok(true)
    }

    /// 全部关系，按 relation_id 排序。
    pub fn list_relations(&self) -> Vec<Relation> {
        self.relations.values().cloned().collect()
    }

    /// 从文本查询或显式种子出发，沿关系最多走 `max_hops` 跳。只返回概念路径。
    pub fn associate(&self, query: &str, options: &AssociationOptions) -> Result<GraphAssociation> {
        options.validate()?;
        let query = query.trim();
        let allowed_kinds: HashSet<String> = options
            .relation_kinds
            .iter()
            .map(|kind| text::canonical_text(kind))
            .collect();
        let neighbor_relations: Vec<&Relation> = self
            .relations
            .values()
            .filter(|relation| {
                allowed_kinds.is_empty()
                    || allowed_kinds.contains(&text::canonical_text(&relation.kind))
            })
            .collect();

        let mut reached: HashMap<String, Reach> = HashMap::new();
        let mut seeds = HashSet::new();
        let query_canonical = text::canonical_text(query);
        let query_tokens: HashSet<String> = text::tokenize(query).into_iter().collect();
        for concept in self.concepts.values() {
            let score = seed_match_score(concept, &query_canonical, &query_tokens);
            if let Some(score) = score {
                seeds.insert(concept.concept_id.clone());
                reached.insert(
                    concept.concept_id.clone(),
                    Reach {
                        score,
                        hops: 0,
                        path: vec![concept.concept_id.clone()],
                    },
                );
            }
        }
        for seed in &options.seeds {
            let seed = seed.trim().to_string();
            if !self.concepts.contains_key(&seed) {
                return Err(MemoryError::NotFound(format!("种子概念不存在: {seed}")));
            }
            seeds.insert(seed.clone());
            let replace = reached
                .get(&seed)
                .is_none_or(|existing| existing.score < 1.0);
            if replace {
                reached.insert(
                    seed.clone(),
                    Reach {
                        score: 1.0,
                        hops: 0,
                        path: vec![seed],
                    },
                );
            }
        }

        let mut frontier: Vec<(String, f64, Vec<String>)> = reached
            .iter()
            .filter(|(_, reach)| reach.hops == 0)
            .map(|(id, reach)| (id.clone(), reach.score, reach.path.clone()))
            .collect();
        frontier.sort_by(|left, right| left.0.cmp(&right.0));
        for _ in 0..options.max_hops {
            if frontier.is_empty() {
                break;
            }
            let mut next = Vec::new();
            for (current, current_score, path) in &frontier {
                for relation in &neighbor_relations {
                    let neighbor = if relation.from == *current {
                        &relation.to
                    } else if relation.to == *current {
                        &relation.from
                    } else {
                        continue;
                    };
                    let score = current_score * relation.weight * options.hop_decay;
                    if score + 1e-12 < options.min_score || score <= 0.0 {
                        continue;
                    }
                    let better = reached
                        .get(neighbor)
                        .is_none_or(|existing| score > existing.score + 1e-12);
                    if !better {
                        continue;
                    }
                    let mut next_path = path.clone();
                    next_path.push(neighbor.clone());
                    let reach = Reach {
                        score,
                        hops: path.len(),
                        path: next_path.clone(),
                    };
                    reached.insert(neighbor.clone(), reach);
                    next.push((neighbor.clone(), score, next_path));
                }
            }
            frontier = next;
        }

        let mut seed_concepts: Vec<String> = seeds.into_iter().collect();
        seed_concepts.sort();
        let mut concepts: Vec<ConceptHit> = reached
            .into_iter()
            .filter_map(|(id, reach)| {
                self.concepts.get(&id).cloned().map(|concept| ConceptHit {
                    concept,
                    score: round_score(reach.score),
                    hops: reach.hops,
                    path: reach.path,
                })
            })
            .collect();
        concepts.sort_by(|left, right| {
            right
                .score
                .total_cmp(&left.score)
                .then_with(|| left.concept.concept_id.cmp(&right.concept.concept_id))
        });
        Ok(GraphAssociation {
            query: query.to_string(),
            seed_concepts,
            concepts,
        })
    }

    pub(crate) fn reset_after_clear(&mut self) {
        self.concepts.clear();
        self.relations.clear();
        let _ = fs::create_dir_all(&self.dir);
    }
}

struct Reach {
    score: f64,
    hops: usize,
    path: Vec<String>,
}

fn required_trimmed(value: &str, field: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        Err(MemoryError::InvalidInput(format!(
            "{field} 必须为非空字符串"
        )))
    } else {
        Ok(value.to_string())
    }
}

fn normalized_optional(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn normalized_aliases(aliases: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for alias in aliases {
        let alias = alias.trim();
        if !alias.is_empty() && seen.insert(text::canonical_text(alias)) {
            normalized.push(alias.to_string());
        }
    }
    normalized
}

fn validate_relation(from: &str, to: &str, kind: &str, weight: f64) -> Result<()> {
    if from.trim().is_empty() || to.trim().is_empty() {
        return Err(MemoryError::InvalidInput(
            "关系端点必须为非空概念 ID".into(),
        ));
    }
    if from.trim() == to.trim() {
        return Err(MemoryError::InvalidInput("概念不能与自身建立关系".into()));
    }
    if kind.trim().is_empty() {
        return Err(MemoryError::InvalidInput(
            "关系 kind 必须为非空字符串".into(),
        ));
    }
    if !(weight.is_finite() && weight > 0.0 && weight <= 1.0) {
        return Err(MemoryError::InvalidInput(
            "关系 weight 必须在 (0.0, 1.0] 范围内".into(),
        ));
    }
    Ok(())
}

fn relation_id(from: &str, kind: &str, to: &str) -> String {
    let digest = util::sha256_hex(format!("{from}\n{kind}\n{to}"));
    format!("rel_{}", &digest[..24])
}

fn validate_concept_entry(key: &str, concept: &Concept) -> Result<()> {
    if key.trim().is_empty()
        || key != key.trim()
        || key != concept.concept_id
        || concept.name.trim().is_empty()
    {
        return Err(MemoryError::Corrupt(format!(
            "知识概念 `{key}` 的键 / 内嵌 concept_id / 名称不一致或为空"
        )));
    }
    Ok(())
}

fn validate_relation_entry(
    key: &str,
    relation: &Relation,
    concepts: &BTreeMap<String, Concept>,
) -> Result<()> {
    let canonical_id = relation_id(&relation.from, &relation.kind, &relation.to);
    if relation.from.trim() != relation.from
        || relation.to.trim() != relation.to
        || relation.kind.trim() != relation.kind
        || key != relation.relation_id
        || key != canonical_id
    {
        return Err(MemoryError::Corrupt(format!(
            "知识关系 `{key}` 的键 / 内嵌 relation_id / (from, kind, to) 派生 ID 不一致"
        )));
    }
    validate_relation(
        &relation.from,
        &relation.to,
        &relation.kind,
        relation.weight,
    )
    .map_err(|err| MemoryError::Corrupt(format!("知识关系 `{key}` 无效: {err}")))?;
    if !concepts.contains_key(&relation.from) || !concepts.contains_key(&relation.to) {
        return Err(MemoryError::Corrupt(format!(
            "关系 {key} 引用了不存在的概念"
        )));
    }
    Ok(())
}

fn seed_match_score(
    concept: &Concept,
    query_canonical: &str,
    query_tokens: &HashSet<String>,
) -> Option<f64> {
    if query_canonical.is_empty() {
        return None;
    }
    let terms = std::iter::once(&concept.name)
        .chain(std::iter::once(&concept.concept_id))
        .chain(concept.aliases.iter())
        .chain(concept.description.iter());
    let mut best: Option<f64> = None;
    for term in terms {
        let term_canonical = text::canonical_text(term);
        let term_tokens: HashSet<String> = text::tokenize(term).into_iter().collect();
        let score = if query_canonical == term_canonical {
            Some(1.0)
        } else if term_canonical.chars().count() >= 2 && query_canonical.contains(&term_canonical) {
            Some(0.9)
        } else if !query_tokens.is_empty()
            && !term_tokens.is_empty()
            && query_tokens.iter().all(|token| term_tokens.contains(token))
        {
            Some(0.75)
        } else {
            None
        };
        if let Some(score) = score {
            best = Some(best.map_or(score, |current: f64| current.max(score)));
        }
    }
    best
}

fn round_score(score: f64) -> f64 {
    (score * 10_000.0).round() / 10_000.0
}

/// 只读检查 `relations/graph.json`；返回（读取文件数，问题列表）。
pub(crate) fn diagnose(root: &Path) -> (usize, Vec<(PathBuf, String)>) {
    let path = root.join(GRAPH_DIR).join(GRAPH_FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return (0, Vec::new()),
        Err(err) => return (1, vec![(path, format!("无法读取知识关系图: {err}"))]),
    };
    let mut issues = Vec::new();
    let graph = match serde_json::from_slice::<GraphFile>(&bytes) {
        Ok(graph) => graph,
        Err(err) => {
            issues.push((path, format!("无法解析知识关系图: {err}")));
            return (1, issues);
        }
    };
    if graph.format != GRAPH_FORMAT || graph.version != GRAPH_VERSION {
        issues.push((path.clone(), "知识关系图格式或版本不匹配".to_string()));
    }
    for (id, concept) in &graph.concepts {
        if let Err(problem) = validate_concept_entry(id, concept) {
            issues.push((path.clone(), problem.to_string()));
        }
    }
    for (key, relation) in &graph.relations {
        if let Err(problem) = validate_relation_entry(key, relation, &graph.concepts) {
            issues.push((path.clone(), problem.to_string()));
        }
    }
    (1, issues)
}
