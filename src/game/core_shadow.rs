//! 可选的独立 `agfm-core` 影子库原型。
//!
//! 这不是 `GameMemory` 的存储替身，也不参与 Character / World 召回、回合、存档或恢复。
//! 它只把可以完整、保守映射的简单世界事实复制到自己的新工作区，供宿主的审计检索验证
//! 独立内核接入。带 holder / perspective / uncertainty / 游戏有效期 / 外部向量或已归档的
//! 文档不进入影子库；旧工作区也绝不会交给 `agfm-core` 打开。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::GameMemory;
use crate::error::{MemoryError, Result};
use crate::knowledge::KnowledgeDoc;
use crate::lifecycle::LifecycleStatus;

const SHADOW_DIR: &str = "core-shadow";
const MANIFEST_FILE: &str = "core-shadow-manifest.json";
const MANIFEST_VERSION: u32 = 1;
const SHADOW_NAMESPACE: &str = "game_shadow_world";
const CORE_FORMAT: &str = "agfm-core";
const CORE_SCHEMA_VERSION: u64 = 7;

/// 一次游戏事实到独立内核影子库的同步结果。
///
/// 同步是可重试的派生复制，不是游戏回合提交。失败可能已写完部分影子文档；清单只在整次
/// 成功结束时更新，下一次同步会按文档 ID 与正文重新收敛。未支持的旧文档只计数、不导入。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreShadowSyncReport {
    /// 扫描的已提交知识总数；存在 pending 时同步会直接拒绝。
    pub scanned: usize,
    /// 可以无损进入该最小切片的文档数。
    pub eligible: usize,
    /// 本轮新建的影子文档数。
    pub created: usize,
    /// 本轮覆盖更新的影子文档数。
    pub updated: usize,
    /// 影子库已有相同内容、本轮未改动的文档数。
    pub unchanged: usize,
    /// 因源文档不再属于支持子集而移除的旧影子文档数。
    pub removed: usize,
    /// 未导入的文档数：视角、有效期、向量、归档等任一字段超出最小映射子集。
    pub skipped_unsupported: usize,
    /// `agfm-core` 因正文重复而保留别的 doc_id、或要求额外确认的文档 ID；这些文档未计入镜像集合。
    pub skipped_id_conflicts: Vec<String>,
}

/// 影子库的词面检索命中。只用于宿主审计／调试验证，不能直接作为角色可见证据。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoreShadowHit {
    /// 与游戏知识相同的文档 ID。
    pub doc_id: String,
    /// 内核本次 BM25 的最终分数；只在同一查询内可比。
    pub score: f64,
    /// 内核生成的命中片段。
    pub snippet: String,
    /// 文档的已验证标记。
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ShadowManifest {
    version: u32,
    namespace: String,
    mirrored_doc_ids: BTreeSet<String>,
}

impl Default for ShadowManifest {
    fn default() -> Self {
        Self {
            version: MANIFEST_VERSION,
            namespace: SHADOW_NAMESPACE.to_string(),
            mirrored_doc_ids: BTreeSet::new(),
        }
    }
}

fn map_core_error(error: agfm_core::MemoryError) -> MemoryError {
    match error {
        agfm_core::MemoryError::Io(error) => MemoryError::Io(error),
        agfm_core::MemoryError::Json(error) => MemoryError::Json(error),
        agfm_core::MemoryError::Config(message)
        | agfm_core::MemoryError::PermissionDenied(message)
        | agfm_core::MemoryError::QuotaExceeded(message) => {
            MemoryError::Config(format!("agfm-core shadow: {message}"))
        }
        agfm_core::MemoryError::InvalidInput(message) => {
            MemoryError::InvalidInput(format!("agfm-core shadow: {message}"))
        }
        agfm_core::MemoryError::Locked(path) => MemoryError::Locked(path),
        agfm_core::MemoryError::NotFound(message) => MemoryError::NotFound(message),
        agfm_core::MemoryError::Corrupt(message) => MemoryError::Corrupt(message),
        agfm_core::MemoryError::UnsupportedFormat(message) => {
            MemoryError::UnsupportedFormat(message)
        }
    }
}

fn shadow_paths(game: &GameMemory) -> (PathBuf, PathBuf) {
    let game_dir = game.workspace().join("game");
    (game_dir.join(SHADOW_DIR), game_dir.join(MANIFEST_FILE))
}

fn ensure_no_game_write_in_flight(game: &GameMemory) -> Result<()> {
    if game.state.pending.is_some()
        || game.state.pending_load.is_some()
        || game.state.pending_host_apply.is_some()
        || game.state.pending_maintenance.is_some()
    {
        return Err(MemoryError::InvalidInput(
            "游戏层有未提交回合、恢复／维护意图或待宿主确认负载；不能建立或读取派生的 core-shadow"
                .into(),
        ));
    }
    Ok(())
}

/// 在任何 `agfm-core` 打开动作之前确认目标只属于这个影子原型。
fn validate_shadow_target(game: &GameMemory) -> Result<(PathBuf, PathBuf)> {
    let (directory, manifest) = shadow_paths(game);
    let canonical_root = game.workspace().canonicalize()?;
    let expected_parent = canonical_root.join("game");
    if game.workspace().join("game").canonicalize()? != expected_parent {
        return Err(MemoryError::InvalidInput(
            "game 目录经链接解析后不在当前工作区；拒绝建立或打开 core-shadow".into(),
        ));
    }
    if !directory.exists() {
        return Ok((directory, manifest));
    }
    let metadata = fs::symlink_metadata(&directory)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(MemoryError::InvalidInput(format!(
            "core-shadow 目标不是真实目录: {}",
            directory.display()
        )));
    }
    // 规范化后必须仍精确落在这个工作区的 game/core-shadow，不能借链接逃到旧工作区。
    let expected = expected_parent.join(SHADOW_DIR);
    if directory.canonicalize()? != expected {
        return Err(MemoryError::InvalidInput(
            "core-shadow 目标经链接解析后不在当前工作区的专用目录".into(),
        ));
    }
    if directory.join("game").join("state.json").exists() || directory.join("relations").exists() {
        return Err(MemoryError::InvalidInput(
            "core-shadow 目标含旧游戏／关系目录；拒绝交给 agfm-core 升级".into(),
        ));
    }
    let meta_path = directory.join("meta.json");
    if meta_path.exists() {
        let meta: serde_json::Value = serde_json::from_slice(&fs::read(&meta_path)?)?;
        let format = meta.get("format").and_then(serde_json::Value::as_str);
        let schema = meta
            .get("schema_version")
            .and_then(serde_json::Value::as_u64);
        if format != Some(CORE_FORMAT) || schema != Some(CORE_SCHEMA_VERSION) {
            return Err(MemoryError::UnsupportedFormat(format!(
                "core-shadow 只能打开专用 agfm-core schema {CORE_SCHEMA_VERSION} 目录；实际 format={format:?}, schema={schema:?}"
            )));
        }
    } else if fs::read_dir(&directory)?.next().is_some() {
        return Err(MemoryError::InvalidInput(
            "core-shadow 目录非空却没有 agfm-core meta；拒绝把未知内容当新影子库打开".into(),
        ));
    }
    Ok((directory, manifest))
}

fn open_shadow(game: &GameMemory, must_exist: bool) -> Result<agfm_core::MemoryHub> {
    let (directory, _) = validate_shadow_target(game)?;
    if must_exist && !directory.join("meta.json").exists() {
        return Err(MemoryError::NotFound(
            "core-shadow 尚未建立；请先在无 pending 时调用 sync_core_shadow_world_facts".into(),
        ));
    }
    agfm_core::MemoryHub::with_config(agfm_core::Config::new(directory)).map_err(map_core_error)
}

fn read_manifest(path: &Path) -> Result<ShadowManifest> {
    let Some(bytes) = fs::read(path).map(Some).or_else(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(error)
        }
    })?
    else {
        return Ok(ShadowManifest::default());
    };
    let manifest: ShadowManifest = serde_json::from_slice(&bytes)?;
    if manifest.version != MANIFEST_VERSION || manifest.namespace != SHADOW_NAMESPACE {
        return Err(MemoryError::UnsupportedFormat(
            "core-shadow 清单的版本或命名空间不受支持".into(),
        ));
    }
    Ok(manifest)
}

fn write_manifest(path: &Path, manifest: &ShadowManifest) -> Result<()> {
    crate::util::write_atomic(path, &serde_json::to_vec_pretty(manifest)?)
}

/// 只有不携带任何游戏视角、时间边界或外部向量语义的 Active 世界事实可以进入本切片。
fn is_eligible(doc: &KnowledgeDoc) -> bool {
    doc.status == LifecycleStatus::Active
        && doc.holder.is_none()
        && doc.perspective.is_empty()
        && doc.uncertainty.is_none()
        && doc.valid_from.is_none()
        && doc.valid_until.is_none()
        && doc.vector.is_none()
        && crate::text::canonical_text(&doc.scope) == "world"
}

fn core_provenance(value: &crate::model::Provenance) -> agfm_core::Provenance {
    match value {
        crate::model::Provenance::Model => agfm_core::Provenance::Model,
        crate::model::Provenance::User => agfm_core::Provenance::User,
        crate::model::Provenance::Authored => agfm_core::Provenance::Authored,
    }
}

fn core_request(doc: &KnowledgeDoc) -> agfm_core::RememberRequest {
    let mut request = agfm_core::RememberRequest::new(doc.text.clone(), doc.category.clone());
    request.doc_id = Some(doc.doc_id.clone());
    request.namespace = SHADOW_NAMESPACE.to_string();
    request.source = doc.source.clone();
    request.provenance = core_provenance(&doc.provenance);
    request.verified = doc.verified;
    request.confidence = doc.confidence;
    request.tags = doc.tags.clone();
    request.concepts = doc.concepts.clone();
    request.evidence = doc
        .evidence
        .iter()
        .map(|item| agfm_core::Evidence {
            kind: item.kind.clone(),
            reference: item.reference.clone(),
            at: item.at.clone(),
        })
        .collect();
    request.importance = doc.importance;
    request.pinned = doc.pinned;
    request.last_reinforced_at = doc.last_reinforced_at;
    // 影子由源文档覆盖维护；重复调用相同或更新后的正文都应收敛，而不是产生新 ID。
    request.confirm = true;
    request
}

fn ensure_namespace(hub: &mut agfm_core::MemoryHub) -> Result<()> {
    if !hub
        .list_namespaces()
        .iter()
        .any(|namespace| namespace.name == SHADOW_NAMESPACE)
    {
        hub.create_namespace(SHADOW_NAMESPACE)
            .map_err(map_core_error)?;
    }
    Ok(())
}

/// 把已提交的知识快照同步到独立影子库。pending 被冻结拒绝；它不是实时双写。
pub(super) fn sync(game: &mut GameMemory) -> Result<CoreShadowSyncReport> {
    ensure_no_game_write_in_flight(game)?;
    let (directory, manifest_path) = validate_shadow_target(game)?;
    let documents = game.hub.list_knowledge(None);
    let mut previous = read_manifest(&manifest_path)?;
    let mut hub = agfm_core::MemoryHub::with_config(agfm_core::Config::new(directory))
        .map_err(map_core_error)?;
    ensure_namespace(&mut hub)?;

    let mut desired = BTreeMap::new();
    for doc in &documents {
        if is_eligible(doc) {
            desired.insert(doc.doc_id.clone(), doc);
        }
    }

    let mut report = CoreShadowSyncReport {
        scanned: documents.len(),
        eligible: desired.len(),
        skipped_unsupported: documents.len() - desired.len(),
        ..Default::default()
    };
    for stale in previous
        .mirrored_doc_ids
        .iter()
        .filter(|id| !desired.contains_key(*id))
        .cloned()
        .collect::<Vec<_>>()
    {
        if hub.remove_knowledge(&stale).map_err(map_core_error)? {
            report.removed += 1;
        }
    }

    let mut mirrored_doc_ids = BTreeSet::new();
    for (doc_id, doc) in desired {
        let result = hub.remember(core_request(doc)).map_err(map_core_error)?;
        let same_id = result
            .doc
            .as_ref()
            .is_some_and(|stored| stored.doc_id == doc_id);
        if !same_id {
            report.skipped_id_conflicts.push(doc_id);
            continue;
        }
        match result.status {
            agfm_core::RememberStatus::Created => report.created += 1,
            agfm_core::RememberStatus::Updated => report.updated += 1,
            agfm_core::RememberStatus::Unchanged => report.unchanged += 1,
            agfm_core::RememberStatus::NeedsConfirmation => {
                report.skipped_id_conflicts.push(doc_id);
                continue;
            }
        }
        mirrored_doc_ids.insert(doc_id);
    }
    previous.mirrored_doc_ids = mirrored_doc_ids;
    write_manifest(&manifest_path, &previous)?;
    Ok(report)
}

/// 在独立影子库中做宿主审计用 BM25 查询；不是角色视图，不修改游戏召回。
pub(super) fn search(game: &GameMemory, query: &str, top_k: usize) -> Result<Vec<CoreShadowHit>> {
    ensure_no_game_write_in_flight(game)?;
    if query.trim().is_empty() {
        return Err(MemoryError::InvalidInput(
            "core-shadow 查询必须为非空字符串".into(),
        ));
    }
    if top_k == 0 {
        return Err(MemoryError::InvalidInput(
            "core-shadow 查询 top_k 必须大于 0".into(),
        ));
    }
    let hub = open_shadow(game, true)?;
    let options = agfm_core::SearchOptions::default()
        .mode(agfm_core::SearchMode::Bm25)
        .namespace(SHADOW_NAMESPACE)
        .top_k(top_k);
    let hits = hub.search(query, &options).map_err(map_core_error)?;
    Ok(hits
        .into_iter()
        .map(|hit| CoreShadowHit {
            doc_id: hit.doc_id,
            score: hit.score,
            snippet: hit.snippet,
            verified: hit.verified,
        })
        .collect())
}
