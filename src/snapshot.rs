//! 第三层记忆：精确状态快照（Snapshot）。
//!
//! - 快照是全量 JSON 状态 dump，按 `snapshot_id` 精确恢复，不做语义检索；
//! - 可额外保存上下文窗口原文（结构化 [`ContextState`]；也兼容读取原型写出的纯文本 `context`）；
//! - 快照名会脱敏后用于文件名，原始名称保留在内容里；
//! - 同一秒内创建同名快照自动追加序号，不覆盖已有文件；
//! - 通过“临时文件 + fsync + rename”原子写入。

use std::fs;
use std::path::{Path, PathBuf};

use jiff::civil::DateTime as CivilDateTime;
use jiff::tz::TimeZone;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::ContextState;
use crate::error::{MemoryError, Result};
use crate::util;

/// 快照中保存的上下文：新版是结构化状态，旧版原型是纯文本。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SnapshotContext {
    /// 结构化上下文状态（Rust 版）。
    State(ContextState),
    /// 旧版原型保存的原始上下文文本。
    LegacyText(String),
}

/// 一个完整快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// 快照 ID（也是文件名主干）。
    pub snapshot_id: String,
    /// 创建时传入的原始名称。
    pub name: String,
    /// 创建时间（RFC 3339）。
    pub timestamp: String,
    /// 全量状态对象。
    pub state: Value,
    /// 可选的上下文窗口。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<SnapshotContext>,
    /// 可选元数据。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// 快照的列表元信息。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SnapshotMeta {
    /// 快照 ID。
    pub snapshot_id: String,
    /// 快照文件路径。
    pub file_path: PathBuf,
    /// 原始名称。
    pub name: String,
    /// 创建时间。
    pub timestamp: String,
    /// `state` 顶层字段数。
    pub state_size: usize,
    /// 是否保存了上下文。
    pub has_context: bool,
}

/// 快照存储。
pub struct SnapshotStore {
    dir: PathBuf,
}

impl SnapshotStore {
    /// 打开（或创建）`<workspace>/snapshots/`。
    pub(crate) fn new(workspace: &Path) -> Result<Self> {
        let dir = workspace.join("snapshots");
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    /// 快照目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path_for(&self, snapshot_id: &str) -> PathBuf {
        self.dir.join(format!("{snapshot_id}.json"))
    }

    /// 返回所有快照文件名主干（字典序；真正的“新旧”由内嵌时间戳决定）。
    fn ids(&self) -> Result<Vec<String>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut ids: Vec<String> = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Some(stem) = path.file_stem() else {
                continue;
            };
            ids.push(stem.to_string_lossy().into_owned());
        }
        ids.sort();
        Ok(ids)
    }

    /// 创建一个快照。
    ///
    /// `state` 必须是 JSON 对象；`context` 由 `MemoryHub` 传入当前上下文状态。
    pub fn create(
        &mut self,
        name: &str,
        state: &Value,
        context: Option<SnapshotContext>,
        metadata: Option<Value>,
    ) -> Result<SnapshotMeta> {
        if name.trim().is_empty() {
            return Err(MemoryError::InvalidInput("name 必须为非空字符串".into()));
        }
        if !state.is_object() {
            return Err(MemoryError::InvalidInput(
                "state 必须是 JSON 对象（dict）".into(),
            ));
        }
        let now = util::now_local();
        let stem = util::safe_stem(name, "snapshot");
        let base_id = format!(
            "{stem}_{:04}{:02}{:02}_{:02}{:02}{:02}",
            now.year(),
            now.month(),
            now.day(),
            now.hour(),
            now.minute(),
            now.second()
        );
        let mut snapshot_id = base_id.clone();
        let mut suffix = 1u32;
        while self.path_for(&snapshot_id).try_exists()? {
            suffix += 1;
            snapshot_id = format!("{base_id}_{suffix}");
        }
        let timestamp = util::format_timestamp(now);
        let snapshot = Snapshot {
            snapshot_id: snapshot_id.clone(),
            name: name.to_string(),
            timestamp: timestamp.clone(),
            state: state.clone(),
            context,
            metadata,
        };
        let file_path = self.path_for(&snapshot_id);
        util::write_json_atomic(&file_path, &snapshot)?;
        Ok(SnapshotMeta {
            snapshot_id,
            file_path,
            name: snapshot.name.clone(),
            timestamp,
            state_size: state.as_object().map_or(0, |map| map.len()),
            has_context: snapshot.context.is_some(),
        })
    }

    fn read_by_id(&self, snapshot_id: &str) -> Result<Option<Snapshot>> {
        if !is_safe_snapshot_id(snapshot_id) {
            return Ok(None);
        }
        let path = self.path_for(snapshot_id);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        match serde_json::from_slice::<Snapshot>(&bytes) {
            Ok(snapshot) => Ok(Some(snapshot)),
            Err(err) => Err(MemoryError::Corrupt(format!(
                "解析快照 {} 失败: {err}",
                path.display()
            ))),
        }
    }

    /// 按精确 ID、名称（取最新）或 ID 前缀（取最新）解析 snapshot_id。
    fn resolve_id(&self, id_or_name: &str) -> Result<Option<String>> {
        if id_or_name.is_empty() {
            return Ok(None);
        }
        if is_safe_snapshot_id(id_or_name) && self.path_for(id_or_name).try_exists()? {
            return Ok(Some(id_or_name.to_string()));
        }
        let ids = self.ids()?;
        let name_stem = util::safe_stem(id_or_name, "snapshot");
        let mut by_name: Option<RecencyKey> = None;
        let mut by_prefix: Option<RecencyKey> = None;
        let mut blocked_name: Option<(RecencyKey, String)> = None;
        let mut blocked_prefix: Option<(RecencyKey, String)> = None;
        for id in &ids {
            let prefix_match = id.starts_with(id_or_name);
            let family_match =
                snapshot_id_info(id).is_some_and(|info| info.0 == name_stem.as_str());
            let snapshot = match self.read_by_id(id) {
                Ok(Some(snapshot)) => snapshot,
                Ok(None) => continue,
                Err(err) => {
                    // 损坏候选不能一概立即报错：较旧的同名坏文件不应阻断较新的有效快照。
                    // 用 ID 内嵌的时间/序号估算它的新旧，最后只在它可能更新时报告损坏。
                    if family_match || prefix_match {
                        let Some(key) = recency_key_from_id(id) else {
                            return Err(MemoryError::Corrupt(format!(
                                "快照 {id} 无法读取（{err}），且无法从 ID 判断新旧"
                            )));
                        };
                        if family_match && blocked_name.as_ref().is_none_or(|(best, _)| key > *best)
                        {
                            blocked_name = Some((key.clone(), err.to_string()));
                        }
                        if prefix_match
                            && blocked_prefix.as_ref().is_none_or(|(best, _)| key > *best)
                        {
                            blocked_prefix = Some((key, err.to_string()));
                        }
                    }
                    continue;
                }
            };
            let key = recency_key(&snapshot, id);
            if snapshot.name == id_or_name && by_name.as_ref().is_none_or(|best| key > *best) {
                by_name = Some(key.clone());
            }
            if prefix_match && by_prefix.as_ref().is_none_or(|best| key > *best) {
                by_prefix = Some(key);
            }
        }
        if let Some((seconds, nanos, ordinal, id)) = by_name {
            let best_key = (seconds, nanos, ordinal, id.clone());
            if let Some((blocked_key, message)) = blocked_name {
                if blocked_may_be_newer(&blocked_key, &best_key) {
                    return Err(MemoryError::Corrupt(message));
                }
            }
            return Ok(Some(id));
        }
        if let Some((seconds, nanos, ordinal, id)) = by_prefix {
            let best_key = (seconds, nanos, ordinal, id.clone());
            if let Some((blocked_key, message)) = blocked_prefix {
                if blocked_may_be_newer(&blocked_key, &best_key) {
                    return Err(MemoryError::Corrupt(message));
                }
            }
            return Ok(Some(id));
        }
        if let Some((_, message)) = blocked_prefix.or(blocked_name) {
            return Err(MemoryError::Corrupt(message));
        }
        Ok(None)
    }

    /// 按 ID / 名称读取完整快照；找不到返回 `Ok(None)`。
    pub fn load(&self, id_or_name: &str) -> Result<Option<Snapshot>> {
        match self.resolve_id(id_or_name)? {
            Some(id) => self.read_by_id(&id),
            None => Ok(None),
        }
    }

    /// 按 ID / 名称恢复快照中的状态对象；找不到返回 `Ok(None)`。
    pub fn restore_state(&self, id_or_name: &str) -> Result<Option<Value>> {
        Ok(self.load(id_or_name)?.map(|snapshot| snapshot.state))
    }

    /// 列出所有快照元信息（按内嵌创建时间从旧到新；损坏文件会被跳过，由 `doctor()` 报告）。
    pub fn list(&self) -> Result<Vec<SnapshotMeta>> {
        let mut loaded: Vec<(String, Snapshot)> = Vec::new();
        for id in self.ids()? {
            if let Ok(Some(snapshot)) = self.read_by_id(&id) {
                loaded.push((id, snapshot));
            }
        }
        // 以快照内嵌的 RFC3339 时间排序，而不是可能被复制 / checkout 改写的文件 mtime。
        loaded.sort_by(|(id_a, snapshot_a), (id_b, snapshot_b)| {
            recency_key(snapshot_a, id_a).cmp(&recency_key(snapshot_b, id_b))
        });
        let mut metas = Vec::with_capacity(loaded.len());
        for (id, snapshot) in loaded {
            metas.push(SnapshotMeta {
                snapshot_id: snapshot.snapshot_id,
                file_path: self.path_for(&id),
                name: snapshot.name,
                timestamp: snapshot.timestamp,
                state_size: snapshot.state.as_object().map_or(0, |map| map.len()),
                has_context: snapshot.context.is_some(),
            });
        }
        Ok(metas)
    }

    /// 按精确 snapshot_id 删除快照。
    pub fn delete(&mut self, snapshot_id: &str) -> Result<bool> {
        if !is_safe_snapshot_id(snapshot_id) {
            return Ok(false);
        }
        let path = self.path_for(snapshot_id);
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    /// 删除所有快照文件；返回删除的数量。
    pub fn clear_all(&mut self) -> Result<usize> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err.into()),
        };
        let mut removed = 0;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                match fs::remove_file(&path) {
                    Ok(()) => removed += 1,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
        }
        Ok(removed)
    }
}

/// 排序依次使用：绝对时刻的秒、绝对时刻的纳秒、同一名称族内的冲突序号、ID。
///
/// 文件名冲突序号只属于名称族内部，不能压过真实内嵌时间；否则同秒内较旧的 `_2`
/// 会排在毫秒更晚的无后缀快照之前，ID 前缀 / 全量列表都会选错“最新”。
type RecencyKey = (i64, u32, u32, String);

fn recency_key(snapshot: &Snapshot, id: &str) -> RecencyKey {
    let info = snapshot_id_info(id);
    let ordinal = info.as_ref().map_or(1, |info| info.2);
    if let Ok(time) = snapshot.timestamp.parse::<Timestamp>() {
        return (
            time.as_second(),
            time.subsec_nanosecond() as u32,
            ordinal,
            id.to_string(),
        );
    }
    if let Some(seconds) = info.as_ref().and_then(|info| local_wall_seconds(&info.1)) {
        // ID-only 候选没有小数秒 / 偏移。秒内取最大的纳秒占位，排到有效快照之后；
        // 宁可多报损坏，也不静默选到更旧的有效快照。
        return (seconds, u32::MAX, ordinal, id.to_string());
    }
    (i64::MIN, 0, ordinal, id.to_string())
}

fn local_wall_seconds(wall: &str) -> Option<i64> {
    local_wall_seconds_in(wall, &TimeZone::system())
}

fn local_wall_seconds_in(wall: &str, zone: &TimeZone) -> Option<i64> {
    if wall.len() != 14 || !wall.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = |range: std::ops::Range<usize>| wall[range].parse::<i32>().ok();
    let civil = CivilDateTime::new(
        i16::try_from(number(0..4)?).ok()?,
        i8::try_from(number(4..6)?).ok()?,
        i8::try_from(number(6..8)?).ok()?,
        i8::try_from(number(8..10)?).ok()?,
        i8::try_from(number(10..12)?).ok()?,
        i8::try_from(number(12..14)?).ok()?,
        0,
    )
    .ok()?;
    // ID-only 候选没有偏移；按时区解析。DST 回拨的重复本地时刻显式取
    // 较晚实例，不存在的时间（gap）返回 None，与迁移前的保守排序语义一致。
    // 它仅用于给损坏旧候选保守排序，不用于正常时间戳解析。
    let ambiguous = zone.to_ambiguous_zoned_datetime(civil);
    if matches!(ambiguous.offset(), jiff::tz::AmbiguousOffset::Gap { .. }) {
        return None;
    }
    ambiguous
        .later()
        .ok()
        .map(|time| time.timestamp().as_second())
}

/// 从 `stem_YYYYMMDD_HHMMSS[_N]` 形式的快照 ID 解析名称主干、本地时间与数值序号。
fn snapshot_id_info(id: &str) -> Option<(&str, String, u32)> {
    let parts: Vec<&str> = id.rsplit('_').take(4).collect();
    let is_date = |value: &str| value.len() == 8 && value.bytes().all(|byte| byte.is_ascii_digit());
    let is_time = |value: &str| value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_digit());
    if parts.len() >= 4
        && parts[0].bytes().all(|byte| byte.is_ascii_digit())
        && is_date(parts[2])
        && is_time(parts[1])
    {
        if let Ok(ordinal) = parts[0].parse::<u32>() {
            let consumed = parts[0].len() + parts[1].len() + parts[2].len() + 3;
            return Some((
                &id[..id.len() - consumed],
                format!("{}{}", parts[2], parts[1]),
                ordinal.max(1),
            ));
        }
    }
    if parts.len() >= 3 && is_date(parts[1]) && is_time(parts[0]) {
        let consumed = parts[0].len() + parts[1].len() + 2;
        return Some((
            &id[..id.len() - consumed],
            format!("{}{}", parts[1], parts[0]),
            1,
        ));
    }
    None
}

fn recency_key_from_id(id: &str) -> Option<RecencyKey> {
    let (_, wall_time, ordinal) = snapshot_id_info(id)?;
    // 与有效快照的 recency_key 使用同一排序空间：绝对秒 + 保守的秒内纳秒 + 名称冲突序号。
    Some((
        local_wall_seconds(&wall_time)?,
        u32::MAX,
        ordinal,
        id.to_string(),
    ))
}

/// 损坏候选只有 ID 的秒级本地钟面，没有内嵌小数秒。不同名称族的序号不能拿来证明
/// “更旧”；同一秒只能保守地视为可能更新。同一名称族内序号就是名称冲突创建次序，
/// 较低序号可确定为旧，避免较旧的同名坏文件阻断较新的有效快照。
fn blocked_may_be_newer(blocked: &RecencyKey, best: &RecencyKey) -> bool {
    if blocked.0 != best.0 {
        return blocked.0 > best.0;
    }
    let (Some(blocked_info), Some(best_info)) =
        (snapshot_id_info(&blocked.3), snapshot_id_info(&best.3))
    else {
        return true;
    };
    if blocked_info.0 == best_info.0 {
        blocked.2 > best.2
    } else {
        true
    }
}

fn is_safe_snapshot_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_snapshot_id_rejects_path_components() {
        assert!(is_safe_snapshot_id("before_delete_20261217_190000"));
        assert!(!is_safe_snapshot_id("../evil"));
        assert!(!is_safe_snapshot_id("a/b"));
        assert!(!is_safe_snapshot_id(""));
    }

    #[test]
    fn corrupt_id_wall_time_takes_later_dst_fold_and_rejects_gap() {
        let zone = TimeZone::get("America/New_York").expect("IANA tz database available");
        // 2026-11-01 01:30 在纽约发生两次；取回拨后的 EST（UTC-5）较晚实例 06:30Z。
        let expected: Timestamp = "2026-11-01T06:30:00Z".parse().unwrap();
        assert_eq!(
            local_wall_seconds_in("20261101013000", &zone),
            Some(expected.as_second())
        );
        // 2026-03-08 02:30 在春季跳时中不存在，必须返回 None。
        assert_eq!(local_wall_seconds_in("20260308023000", &zone), None);
    }
}
