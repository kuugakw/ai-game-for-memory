//! 第一层记忆：临时流水（Staging）。
//!
//! - 每条动作 / 截图摘要 / 决策 / 错误 / 推理 / 状态原样追加到按小时滚动的 JSONL；
//! - 写入时只做粗分类，不做语义判断；
//! - 每行独立 JSON，写入后 `flush`；读取时跳过坏行并由 `doctor()` 报告；
//! - 重新打开文件时若文件末尾是上次崩溃留下的半行，会先补一个换行符；
//! - 重启后从已有文件恢复 `entry_index`，新记录的 `dedup_id` 不会与旧记录冲突。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use jiff::ZonedDateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{MemoryError, Result};
use crate::model::{CoarseType, RiskLevel, VerifyStatus};
use crate::util;

/// 写入一条流水时的可选参数。
///
/// 用 builder 方法覆盖默认值；`verify_status` / `risk_level` 为 `None` 时
/// 由 `MemoryHub::stage_*` 按流水类型选择默认值（错误默认为 `fail` / `medium`，
/// 其余为 `pending` / `low`）。
#[derive(Debug, Clone, Default)]
pub struct StageOptions {
    /// 来源标识，如 `gui`、`dialogue`、`npc_ai`。
    pub source: String,
    /// 验证状态；`None` 使用该类型默认值。
    pub verify_status: Option<VerifyStatus>,
    /// 风险等级；`None` 使用该类型默认值。
    pub risk_level: Option<RiskLevel>,
    /// 任意附加元数据（可省略）。
    pub metadata: Option<Value>,
    /// 同步加入上下文的保留优先级 `1..=5`；默认 3，仅影响上下文淘汰顺序。
    pub context_importance: Option<u8>,
}

impl StageOptions {
    /// 设置来源。
    pub fn source(mut self, source: impl Into<String>) -> Self {
        self.source = source.into();
        self
    }

    /// 设置验证状态。
    pub fn verify_status(mut self, value: VerifyStatus) -> Self {
        self.verify_status = Some(value);
        self
    }

    /// 设置风险等级。
    pub fn risk_level(mut self, value: RiskLevel) -> Self {
        self.risk_level = Some(value);
        self
    }

    /// 设置附加元数据。
    pub fn metadata(mut self, value: Value) -> Self {
        self.metadata = Some(value);
        self
    }

    /// 设置同步进入上下文时的保留优先级（`1..=5`）。
    pub fn context_importance(mut self, importance: u8) -> Self {
        self.context_importance = Some(importance);
        self
    }
}

/// 一条临时流水记录。字段名与磁盘格式保持稳定，便于人工审阅。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StagingRecord {
    /// 去重 ID：相对来源文件路径 + 序号哈希。
    pub dedup_id: String,
    /// 相对 workspace 的来源文件名，如 `staging/staging_20261217T1900.jsonl`。
    pub source_file: String,
    /// 在来源文件中的序号（从 0 开始）。
    pub entry_index: u64,
    /// 带本地时区偏移的 RFC 3339 时间戳。
    pub timestamp: String,
    /// 粗分类。
    pub coarse_type: CoarseType,
    /// 内容正文。
    pub content: String,
    /// 来源标识。
    pub source: String,
    /// 验证状态。
    pub verify_status: VerifyStatus,
    /// 风险等级。
    pub risk_level: RiskLevel,
    /// 内容 token 估算值。
    pub token_estimate: usize,
    /// 可选附加元数据。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// 无法解析的一行。
#[derive(Debug, Clone, Serialize)]
pub struct CorruptLine {
    /// 所在文件。
    pub path: PathBuf,
    /// 行号（从 1 开始）。
    pub line: usize,
    /// 解析错误信息。
    pub error: String,
}

/// 一次扫描全部流水的结果。
#[derive(Debug, Clone, Default)]
pub struct StagingScan {
    /// 成功解析的记录，按文件名、行序排列。
    pub records: Vec<StagingRecord>,
    /// 被跳过的坏行。
    pub corrupt: Vec<CorruptLine>,
}

/// 当前正在写入的文件信息。
#[derive(Debug, Clone, Serialize)]
pub struct CurrentFileInfo {
    /// 当前文件路径（未写入过则为空字符串）。
    pub file_path: String,
    /// 当前小时键（未写入过则为空字符串）。
    pub hour_key: String,
    /// 该文件已写入的条目数。
    pub entry_count: u64,
}

struct OpenFile {
    hour_key: String,
    path: PathBuf,
    file: File,
    next_index: u64,
    source_key: String,
}

#[derive(Debug)]
struct LastAppend {
    path: PathBuf,
    entry_index: u64,
    start_len: u64,
}

/// 临时流水管理器。
pub struct StagingLog {
    workspace: PathBuf,
    staging_dir: PathBuf,
    roll_hours: u32,
    current: Option<OpenFile>,
    counted_lines: HashMap<PathBuf, u64>,
    last_append: Option<LastAppend>,
}

impl StagingLog {
    /// 打开（或创建）`<workspace>/staging/`。
    pub(crate) fn new(workspace: &Path, roll_hours: u32) -> Result<Self> {
        if !(1..=24).contains(&roll_hours) {
            return Err(MemoryError::Config(
                "staging_roll_hours 必须是 1~24 之间的整数".into(),
            ));
        }
        let staging_dir = workspace.join("staging");
        fs::create_dir_all(&staging_dir)?;
        Ok(Self {
            workspace: workspace.to_path_buf(),
            staging_dir,
            roll_hours,
            current: None,
            counted_lines: HashMap::new(),
            last_append: None,
        })
    }

    /// 流水目录。
    pub fn staging_dir(&self) -> &Path {
        &self.staging_dir
    }

    /// 当前正在写入的文件路径；未写入过返回 `None`。
    pub fn current_file_path(&self) -> Option<&Path> {
        self.current.as_ref().map(|open| open.path.as_path())
    }

    /// 当前正在写入的文件信息。
    pub fn current_file_info(&self) -> CurrentFileInfo {
        match &self.current {
            Some(open) => CurrentFileInfo {
                file_path: open.path.to_string_lossy().into_owned(),
                hour_key: open.hour_key.clone(),
                entry_count: open.next_index,
            },
            None => CurrentFileInfo {
                file_path: String::new(),
                hour_key: String::new(),
                entry_count: 0,
            },
        }
    }

    /// 某时刻所属的小时键，如 `20261217T1900`。
    fn hour_key_at(dt: &ZonedDateTime, roll_hours: u32) -> String {
        let hour = (u32::try_from(dt.hour()).unwrap_or(0) / roll_hours) * roll_hours;
        format!(
            "{:04}{:02}{:02}T{:02}00",
            dt.year(),
            dt.month(),
            dt.day(),
            hour
        )
    }

    fn file_path_for(&self, hour_key: &str) -> PathBuf {
        self.staging_dir.join(format!("staging_{hour_key}.jsonl"))
    }

    fn ensure_open(&mut self, now: &ZonedDateTime) -> Result<()> {
        let hour_key = Self::hour_key_at(now, self.roll_hours);
        if let Some(open) = &self.current {
            if open.hour_key == hour_key {
                return Ok(());
            }
        }
        // 跨过滚动边界：先刷盘并关闭旧文件；刷盘失败不能静默开始写新文件
        self.close()?;

        let path = self.file_path_for(&hour_key);
        fs::create_dir_all(&self.staging_dir)?;
        util::repair_trailing_newline(&path)?;

        let next_index = if let Some(count) = self.counted_lines.get(&path) {
            *count
        } else {
            let count = count_non_empty_lines(&path)?;
            self.counted_lines.insert(path.clone(), count);
            count
        };
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let source_key = format!(
            "staging/{}",
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        );
        self.current = Some(OpenFile {
            hour_key,
            path,
            file,
            next_index,
            source_key,
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn append_at(
        &mut self,
        now: ZonedDateTime,
        content: &str,
        coarse_type: CoarseType,
        source: &str,
        verify_status: VerifyStatus,
        risk_level: RiskLevel,
        metadata: Option<&Value>,
    ) -> Result<StagingRecord> {
        if content.is_empty() {
            return Err(MemoryError::InvalidInput("content 必须为非空字符串".into()));
        }
        self.ensure_open(&now)?;
        let (index, source_key, path, start_len) = {
            let open = self.current.as_ref().expect("ensure_open 之后一定存在");
            (
                open.next_index,
                open.source_key.clone(),
                open.path.clone(),
                open.file.metadata()?.len(),
            )
        };
        let dedup = util::dedup_id(&source_key, index);
        let record = StagingRecord {
            dedup_id: dedup,
            source_file: source_key,
            entry_index: index,
            timestamp: util::format_timestamp(now),
            coarse_type,
            content: content.to_string(),
            source: source.to_string(),
            verify_status,
            risk_level,
            token_estimate: util::estimate_tokens(content),
            metadata: metadata.cloned(),
        };
        let mut line = serde_json::to_string(&record)?;
        line.push('\n');
        let write_result = {
            let open = self.current.as_mut().expect("ensure_open 之后一定存在");
            open.file
                .write_all(line.as_bytes())
                .and_then(|_| open.file.flush())
        };
        if let Err(err) = write_result {
            // 失败后不能再沿用一个可能已经写了半行的句柄；关闭并丢弃行数缓存，
            // 下次 append 会重新补换行并从字节行数恢复序号。
            let _ = self.close();
            self.counted_lines.remove(&path);
            return Err(MemoryError::Io(std::io::Error::new(
                err.kind(),
                format!("写入临时流水失败 {}: {err}", path.display()),
            )));
        }
        // 只有写入成功才推进序号；失败时下一次追加不会跳过序号造成 dedup 空洞。
        self.current
            .as_mut()
            .expect("ensure_open 之后一定存在")
            .next_index = index + 1;
        if let Some(count) = self.counted_lines.get_mut(&path) {
            *count = index + 1;
        }
        self.last_append = Some(LastAppend {
            path,
            entry_index: index,
            start_len,
        });
        Ok(record)
    }

    /// 撤回刚刚成功追加的最后一行（用于 `MemoryHub::stage` 的跨文件补偿）。
    pub(crate) fn rollback_last(&mut self) -> Result<()> {
        let Some(last) = self.last_append.take() else {
            return Err(MemoryError::InvalidInput("没有可回滚的临时流水追加".into()));
        };
        if let Err(err) = self.close() {
            self.last_append = Some(last);
            return Err(err);
        }
        let file = OpenOptions::new().write(true).open(&last.path)?;
        file.set_len(last.start_len)?;
        // set_len 已经成功后，无论 sync_all 是否成功，物理行数都回到了 entry_index；
        // 先更新缓存，避免继续使用同一实例时跳过序号并在重启后生成重复 dedup_id。
        self.counted_lines
            .insert(last.path.clone(), last.entry_index);
        file.sync_all()?;
        Ok(())
    }

    /// 追加一条流水记录到当前小时的临时文件。
    pub fn append(
        &mut self,
        content: &str,
        coarse_type: CoarseType,
        source: &str,
        verify_status: VerifyStatus,
        risk_level: RiskLevel,
        metadata: Option<Value>,
    ) -> Result<StagingRecord> {
        self.append_at(
            util::now_local(),
            content,
            coarse_type,
            source,
            verify_status,
            risk_level,
            metadata.as_ref(),
        )
    }

    /// 扫描全部流水文件，返回成功解析的记录以及被跳过的坏行。
    pub fn scan(&self) -> Result<StagingScan> {
        let mut scan = StagingScan::default();
        let entries = match fs::read_dir(&self.staging_dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(scan),
            Err(err) => return Err(err.into()),
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .collect();
        files.sort();
        for path in files {
            // 按字节切行：一行里被截断的 UTF-8 只影响这一行，不应让整个文件不可读。
            let bytes = fs::read(&path)?;
            for (line_index, line) in bytes.split(|byte| *byte == b'\n').enumerate() {
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                match serde_json::from_slice::<StagingRecord>(line) {
                    Ok(record) => scan.records.push(record),
                    Err(err) => scan.corrupt.push(CorruptLine {
                        path: path.clone(),
                        line: line_index + 1,
                        error: err.to_string(),
                    }),
                }
            }
        }
        Ok(scan)
    }

    /// 读取所有小时的流水记录（跳过坏行；坏行详情用 [`Self::scan`] 获取）。
    pub fn read_all(&self) -> Result<Vec<StagingRecord>> {
        Ok(self.scan()?.records)
    }

    /// 刷新并关闭当前文件句柄（实例仍可继续使用，下次写入会重新打开）。
    ///
    /// 底层 `flush` 失败会作为 [`MemoryError::Io`] 返回；失败时句柄已被丢弃，下次
    /// `append` / `close` 会从磁盘重新打开或直接视为已关闭，不会把错误报告成成功。
    pub fn close(&mut self) -> Result<()> {
        self.close_with(|file| file.flush())
    }

    fn close_with<F>(&mut self, flush: F) -> Result<()>
    where
        F: FnOnce(&mut File) -> std::io::Result<()>,
    {
        let mut flush_error = None;
        if let Some(mut open) = self.current.take() {
            if let Err(err) = flush(&mut open.file) {
                flush_error = Some(MemoryError::Io(std::io::Error::new(
                    err.kind(),
                    format!("刷新临时流水失败 {}: {err}", open.path.display()),
                )));
            }
        }
        if flush_error.is_none() {
            self.last_append = None;
        }
        flush_error.map_or(Ok(()), Err)
    }

    /// 仅在磁盘数据已由外部事务移走后重置内存；不触碰文件。
    pub(crate) fn reset_after_clear(&mut self) {
        let _ = self.close();
        self.counted_lines.clear();
    }

    /// 删除所有临时流水文件并重置内存状态；返回删除的文件数。
    pub fn clear_all(&mut self) -> Result<usize> {
        self.close()?;
        self.counted_lines.clear();
        let entries = match fs::read_dir(&self.staging_dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err.into()),
        };
        let mut removed = 0;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                match fs::remove_file(&path) {
                    Ok(()) => removed += 1,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
        }
        Ok(removed)
    }

    /// 用于 `doctor`：检查当前文件是否可写、目录是否存在。
    pub fn workspace_root(&self) -> &Path {
        &self.workspace
    }
}

fn count_non_empty_lines(path: &Path) -> Result<u64> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err.into()),
    };
    Ok(bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
        .count() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::DateTime;
    use jiff::tz::TimeZone;

    fn at(year: i32, month: u32, day: u32, hour: u32) -> ZonedDateTime {
        DateTime::new(
            i16::try_from(year).expect("year"),
            i8::try_from(month).expect("month"),
            i8::try_from(day).expect("day"),
            i8::try_from(hour).expect("hour"),
            30,
            0,
            0,
        )
        .expect("civil datetime")
        .to_zoned_datetime(TimeZone::UTC)
        .expect("UTC zoned datetime")
    }

    #[test]
    fn hour_key_aligns_to_roll_window() {
        let dt = at(2026, 12, 17, 19);
        assert_eq!(StagingLog::hour_key_at(&dt, 1), "20261217T1900");
        assert_eq!(StagingLog::hour_key_at(&dt, 6), "20261217T1800");
        assert_eq!(StagingLog::hour_key_at(&dt, 24), "20261217T0000");
    }

    #[test]
    fn append_at_rolls_files_and_dedup_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = StagingLog::new(dir.path(), 1).unwrap();
        let first = log
            .append_at(
                at(2026, 12, 17, 10),
                "进入房间",
                CoarseType::Action,
                "game",
                VerifyStatus::Pending,
                RiskLevel::Low,
                None,
            )
            .unwrap();
        let second = log
            .append_at(
                at(2026, 12, 17, 10),
                "看见宝箱",
                CoarseType::Screenshot,
                "game",
                VerifyStatus::Pending,
                RiskLevel::Low,
                None,
            )
            .unwrap();
        assert_eq!(first.entry_index, 0);
        assert_eq!(second.entry_index, 1);
        assert_eq!(first.source_file, "staging/staging_20261217T1000.jsonl");
        assert_eq!(
            first.dedup_id,
            util::dedup_id("staging/staging_20261217T1000.jsonl", 0)
        );
        let third = log
            .append_at(
                at(2026, 12, 17, 11),
                "离开房间",
                CoarseType::Action,
                "game",
                VerifyStatus::Pending,
                RiskLevel::Low,
                None,
            )
            .unwrap();
        assert_eq!(third.entry_index, 0);
        assert_eq!(third.source_file, "staging/staging_20261217T1100.jsonl");
        let records = log.read_all().unwrap();
        assert_eq!(records.len(), 3);
    }

    #[test]
    fn reopen_recovers_index_and_dedup() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut log = StagingLog::new(dir.path(), 1).unwrap();
            log.append_at(
                at(2026, 12, 17, 10),
                "one",
                CoarseType::Action,
                "",
                VerifyStatus::Pending,
                RiskLevel::Low,
                None,
            )
            .unwrap();
            log.close().unwrap();
        }
        let mut log = StagingLog::new(dir.path(), 1).unwrap();
        // 同一个小时键（本地时间）重新打开同一个文件
        let now = util::now_local();
        let key = StagingLog::hour_key_at(&now, 1);
        let path = dir
            .path()
            .join("staging")
            .join(format!("staging_{key}.jsonl"));
        // 预置一条当前小时的记录，验证 reopen 后序号从已有条数继续
        let content = format!(
            "{{\"dedup_id\":\"x\",\"source_file\":\"staging/{}\",\"entry_index\":0,\"timestamp\":\"t\",\"coarse_type\":\"action\",\"content\":\"seed\",\"source\":\"\",\"verify_status\":\"pending\",\"risk_level\":\"low\",\"token_estimate\":1}}\n",
            path.file_name().unwrap().to_string_lossy()
        );
        util::append_json_lines(&path, &[content.trim_end().to_string()]).unwrap();
        let record = log
            .append(
                "two",
                CoarseType::Action,
                "",
                VerifyStatus::Pending,
                RiskLevel::Low,
                None,
            )
            .unwrap();
        assert_eq!(record.entry_index, 1);
        assert_eq!(record.dedup_id, util::dedup_id(&record.source_file, 1));
    }

    #[test]
    fn partial_tail_is_repaired_before_append() {
        let dir = tempfile::tempdir().unwrap();
        let now = util::now_local();
        let key = StagingLog::hour_key_at(&now, 1);
        let path = dir
            .path()
            .join("staging")
            .join(format!("staging_{key}.jsonl"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{\"broken\": ").unwrap();
        let mut log = StagingLog::new(dir.path(), 1).unwrap();
        log.append(
            "fresh",
            CoarseType::Action,
            "",
            VerifyStatus::Pending,
            RiskLevel::Low,
            None,
        )
        .unwrap();
        let scan = log.scan().unwrap();
        assert_eq!(scan.records.len(), 1);
        assert_eq!(scan.records[0].content, "fresh");
        assert_eq!(scan.corrupt.len(), 1);
        assert_eq!(scan.corrupt[0].line, 1);
    }

    #[test]
    fn empty_content_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = StagingLog::new(dir.path(), 1).unwrap();
        let err = log
            .append(
                "",
                CoarseType::Action,
                "",
                VerifyStatus::Pending,
                RiskLevel::Low,
                None,
            )
            .unwrap_err();
        assert!(matches!(err, MemoryError::InvalidInput(_)));
    }

    #[test]
    fn close_surfaces_flush_failure_and_discards_the_failed_handle() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = StagingLog::new(dir.path(), 1).unwrap();
        log.append(
            "before close",
            CoarseType::Action,
            "",
            VerifyStatus::Pending,
            RiskLevel::Low,
            None,
        )
        .unwrap();
        let err = log
            .close_with(|_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "injected flush failure",
                ))
            })
            .unwrap_err();
        assert!(matches!(&err, MemoryError::Io(io) if io.to_string().contains("刷新临时流水失败")));
        assert!(log.current_file_path().is_none());
        // 句柄已丢弃，重试 close 是幂等成功；后续写入会重新打开文件。
        log.close().unwrap();
        log.append(
            "after close",
            CoarseType::Action,
            "",
            VerifyStatus::Pending,
            RiskLevel::Low,
            None,
        )
        .unwrap();
        assert_eq!(log.read_all().unwrap().len(), 2);
    }
}
