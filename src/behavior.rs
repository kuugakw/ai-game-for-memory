//! 行为三态：`in_progress` / `done` / `retired`，以及状态切换审计日志。
//!
//! 行为模式是“可复用的做事方法”：例如 NPC 的某个应对策略、Agent 的某个处理流程。
//! 每个行为一个 JSON 文件；每次状态变化追加一行到 `workflow/transitions.log`。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MemoryError, Result};
use crate::model::BehaviorStatus;
use crate::util;

/// 一个行为模式记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Behavior {
    /// 唯一标识。
    pub behavior_id: String,
    /// 行为模式（步骤 / 规则）。
    pub pattern: String,
    /// 说明。
    #[serde(default)]
    pub description: String,
    /// 当前状态。
    pub status: BehaviorStatus,
    /// 创建时间。
    pub created_at: String,
    /// 最近更新时间。
    pub updated_at: String,
    /// 写前意图：状态已经改变但对应迁移日志尚未确认写入时保留。
    ///
    /// 正常情况下为 `None`；若进程在“状态落盘”和“追加迁移日志”之间中断，
    /// 下一次打开会在 [`BehaviorStore`] 中自动补齐日志并清除这个字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_transition: Option<BehaviorTransition>,
}

/// 一条可重放的行为状态迁移记录（同时用于迁移日志和 pending 标记）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BehaviorTransition {
    /// 迁移 ID；写入日志后用于恢复时判重。
    pub transition_id: String,
    /// 发生时间。
    pub timestamp: String,
    /// 行为 ID。
    pub behavior_id: String,
    /// 原状态。
    pub from: BehaviorStatus,
    /// 新状态。
    pub to: BehaviorStatus,
}

/// 行为三态存储。
pub struct BehaviorStore {
    behaviors_dir: PathBuf,
    transitions_log: PathBuf,
    behaviors: BTreeMap<String, Behavior>,
    blocked_ids: HashSet<String>,
}

impl BehaviorStore {
    /// 打开（或创建）`<workspace>/workflow/behaviors/` 并加载已有行为。
    pub(crate) fn new(workspace: &Path) -> Result<Self> {
        let workflow_dir = workspace.join("workflow");
        let behaviors_dir = workflow_dir.join("behaviors");
        fs::create_dir_all(&behaviors_dir)?;
        let mut store = Self {
            behaviors_dir,
            transitions_log: workflow_dir.join("transitions.log"),
            behaviors: BTreeMap::new(),
            blocked_ids: HashSet::new(),
        };
        store.load()?;
        Ok(store)
    }

    fn load(&mut self) -> Result<()> {
        self.behaviors.clear();
        self.blocked_ids.clear();
        let entries = match fs::read_dir(&self.behaviors_dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        for entry in entries {
            let path = entry?.path();
            if !util::has_json_extension(&path) {
                continue;
            }
            let bytes = fs::read(&path)?;
            let Ok(behavior) = serde_json::from_slice::<Behavior>(&bytes) else {
                continue;
            };
            if behavior.behavior_id.is_empty() {
                continue;
            }
            let behavior_id = behavior.behavior_id.clone();
            if self.file_path(&behavior_id) != path
                || self.behaviors.contains_key(&behavior_id)
                || self.blocked_ids.contains(&behavior_id)
            {
                // 文件名与内嵌 ID 绑定或重复 ID 时整组失败关闭，不让后读文件覆盖先读版本。
                self.blocked_ids.insert(behavior_id.clone());
                self.behaviors.remove(&behavior_id);
                continue;
            }
            self.behaviors.insert(behavior_id, behavior);
        }
        self.recover_pending()?;
        Ok(())
    }

    fn logged_transition_ids(&self) -> Result<HashSet<String>> {
        let bytes = match fs::read(&self.transitions_log) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
            Err(err) => return Err(err.into()),
        };
        let mut ids = HashSet::new();
        for line in bytes.split(|byte| *byte == b'\n') {
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
                continue;
            };
            if let Some(id) = value.get("transition_id").and_then(|value| value.as_str()) {
                ids.insert(id.to_string());
            }
        }
        Ok(ids)
    }

    fn append_transition(&self, transition: &BehaviorTransition) -> Result<()> {
        let line = serde_json::to_string(transition)?;
        util::append_json_lines(&self.transitions_log, &[line])
    }

    /// 重放上次中断留下的写前意图：日志缺失时补写，然后清除 pending 标记。
    fn recover_pending(&mut self) -> Result<()> {
        let pending_ids: Vec<String> = self
            .behaviors
            .values()
            .filter(|behavior| behavior.pending_transition.is_some())
            .map(|behavior| behavior.behavior_id.clone())
            .collect();
        if pending_ids.is_empty() {
            return Ok(());
        }
        let mut logged = self.logged_transition_ids()?;
        for behavior_id in pending_ids {
            let mut behavior = self
                .behaviors
                .get(&behavior_id)
                .cloned()
                .expect("pending 列表来自当前 map");
            let Some(transition) = behavior.pending_transition.clone() else {
                continue;
            };
            if transition.behavior_id != behavior.behavior_id || transition.to != behavior.status {
                return Err(MemoryError::Corrupt(format!(
                    "行为 {behavior_id} 的 pending_transition 与当前状态不一致"
                )));
            }
            if !logged.contains(&transition.transition_id) {
                self.append_transition(&transition)?;
                logged.insert(transition.transition_id.clone());
            }
            behavior.pending_transition = None;
            util::write_json_atomic(&self.file_path(&behavior_id), &behavior)?;
            self.behaviors.insert(behavior_id, behavior);
        }
        Ok(())
    }

    fn file_path(&self, behavior_id: &str) -> PathBuf {
        self.behaviors_dir.join(format!(
            "{}.json",
            util::hashed_stem(behavior_id, "behavior")
        ))
    }

    /// 提交一次行为变更。
    ///
    /// 状态变化时先把新状态连同 `pending_transition` 原子落盘，再追加带同一
    /// `transition_id` 的日志，最后清除 pending。普通 I/O 失败会尝试回滚旧状态；
    /// 进程在任一步中断则由 [`Self::recover_pending`] 在下次打开时补齐或清理。
    fn commit_change(
        &mut self,
        previous: Option<Behavior>,
        mut updated: Behavior,
        transition: Option<BehaviorTransition>,
    ) -> Result<Behavior> {
        let behavior_id = updated.behavior_id.clone();
        let path = self.file_path(&behavior_id);
        if self.blocked_ids.contains(&behavior_id) {
            return Err(MemoryError::Corrupt(format!(
                "行为文件 {} 与内嵌 behavior_id / 文件名身份不一致或存在重复，拒绝覆盖；请先备份后手动修复",
                path.display()
            )));
        }
        if previous.is_none() {
            let identity = util::path_identity(&path);
            let occupied_by_other = self.behaviors.keys().any(|id| {
                id != &behavior_id && util::path_identity(&self.file_path(id)) == identity
            });
            if occupied_by_other || fs::symlink_metadata(&path).is_ok() {
                return Err(MemoryError::Corrupt(format!(
                    "行为文件 {} 已存在或与其它 behavior_id 哈希碰撞，拒绝覆盖",
                    path.display()
                )));
            }
        }

        if let Some(transition) = transition {
            updated.pending_transition = Some(transition.clone());
            util::write_json_atomic(&path, &updated)?;
            if let Err(err) = self.append_transition(&transition) {
                // 尽量回到旧状态；若回滚也失败，返回组合错误，磁盘上的 pending 会在下次打开时恢复。
                return match &previous {
                    Some(existing) => match util::write_json_atomic(&path, existing) {
                        Ok(()) => Err(err),
                        Err(rollback_err) => Err(MemoryError::Io(std::io::Error::other(format!(
                            "追加迁移日志失败（{err}），且回滚行为状态失败（{rollback_err}）"
                        )))),
                    },
                    None => Err(err),
                };
            }
            // 日志已落盘，状态也已提交；清除 pending 是收尾工作。即使收尾写失败，
            // 下次打开会因日志中已有同一 transition_id 而只清除 pending，不会重复追加。
            updated.pending_transition = None;
            let _ = util::write_json_atomic(&path, &updated);
        } else {
            updated.pending_transition = None;
            util::write_json_atomic(&path, &updated)?;
        }

        self.behaviors.insert(behavior_id, updated.clone());
        Ok(updated)
    }

    /// 注册或更新一个行为模式。
    ///
    /// 已存在时更新 `pattern / description / status`；若状态发生变化会追加审计日志。
    pub fn register(
        &mut self,
        behavior_id: &str,
        pattern: &str,
        description: &str,
        status: BehaviorStatus,
    ) -> Result<Behavior> {
        if behavior_id.trim().is_empty() {
            return Err(MemoryError::InvalidInput(
                "behavior_id 必须为非空字符串".into(),
            ));
        }
        let now = util::now_timestamp();
        let previous = self.behaviors.get(behavior_id).cloned();
        let behavior = match &previous {
            Some(existing) => Behavior {
                behavior_id: existing.behavior_id.clone(),
                pattern: pattern.to_string(),
                description: description.to_string(),
                status,
                created_at: existing.created_at.clone(),
                updated_at: now.clone(),
                pending_transition: None,
            },
            None => Behavior {
                behavior_id: behavior_id.to_string(),
                pattern: pattern.to_string(),
                description: description.to_string(),
                status,
                created_at: now.clone(),
                updated_at: now,
                pending_transition: None,
            },
        };
        let transition = match &previous {
            Some(existing) if existing.status != status => Some(BehaviorTransition {
                transition_id: util::unique_hex(16),
                timestamp: behavior.updated_at.clone(),
                behavior_id: behavior_id.to_string(),
                from: existing.status,
                to: status,
            }),
            _ => None,
        };
        self.commit_change(previous, behavior, transition)
    }

    /// 更新行为状态；未知 ID 返回 `Ok(false)`。
    pub fn update_status(&mut self, behavior_id: &str, new_status: BehaviorStatus) -> Result<bool> {
        let Some(existing) = self.behaviors.get(behavior_id).cloned() else {
            return Ok(false);
        };
        if existing.status == new_status {
            return Ok(true);
        }
        let mut updated = existing.clone();
        updated.status = new_status;
        updated.updated_at = util::now_timestamp();
        let transition = BehaviorTransition {
            transition_id: util::unique_hex(16),
            timestamp: updated.updated_at.clone(),
            behavior_id: behavior_id.to_string(),
            from: existing.status,
            to: new_status,
        };
        self.commit_change(Some(existing), updated, Some(transition))?;
        Ok(true)
    }

    /// 标记为 `in_progress`。
    pub fn activate(&mut self, behavior_id: &str) -> Result<bool> {
        self.update_status(behavior_id, BehaviorStatus::InProgress)
    }

    /// 标记为 `done`。
    pub fn complete(&mut self, behavior_id: &str) -> Result<bool> {
        self.update_status(behavior_id, BehaviorStatus::Done)
    }

    /// 标记为 `retired`。
    pub fn retire(&mut self, behavior_id: &str) -> Result<bool> {
        self.update_status(behavior_id, BehaviorStatus::Retired)
    }

    /// 获取一个行为。
    pub fn get(&self, behavior_id: &str) -> Option<&Behavior> {
        self.behaviors.get(behavior_id)
    }

    /// 列出行为模式（可按状态过滤），按 ID 排序。
    pub fn list(&self, status: Option<BehaviorStatus>) -> Vec<Behavior> {
        self.behaviors
            .values()
            .filter(|behavior| status.is_none_or(|wanted| behavior.status == wanted))
            .cloned()
            .collect()
    }

    /// 删除所有行为文件与切换日志；返回删除的文件数。
    pub fn clear_all(&mut self) -> Result<usize> {
        let mut removed = 0;
        match fs::read_dir(&self.behaviors_dir) {
            Ok(entries) => {
                for entry in entries {
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(err) => {
                            let _ = self.load();
                            return Err(err.into());
                        }
                    };
                    let path = entry.path();
                    if util::has_json_extension(&path) {
                        match fs::remove_file(&path) {
                            Ok(()) => removed += 1,
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                            Err(err) => {
                                // 内存与剩余文件保持一致，不能把读取失败当成空目录清空。
                                let _ = self.load();
                                return Err(err.into());
                            }
                        }
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        match fs::remove_file(&self.transitions_log) {
            Ok(()) => removed += 1,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                let _ = self.load();
                return Err(err.into());
            }
        }
        self.behaviors.clear();
        self.blocked_ids.clear();
        Ok(removed)
    }

    /// 仅在磁盘数据已由外部事务移走后重置内存；不触碰文件。
    pub(crate) fn reset_after_clear(&mut self) {
        self.behaviors.clear();
        self.blocked_ids.clear();
    }
}
