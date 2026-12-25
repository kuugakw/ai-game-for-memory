//! 有上界的上下文窗口。
//!
//! - `current_tokens` 是所有条目 token 估算之和，永远不超过 `max_tokens`（恢复超大历史快照除外，见 [`ContextWindow::restore_state`]）；
//! - 超限时按 `context_eviction_ratio` 淘汰低重要度优先 / 同重要度最旧的条目；
//! - 单条内容超过整个窗口时截断并追加 `…[truncated]` 标记；
//! - 上下文状态以 JSON 原子写入 `<workspace>/context_state.json`，进程重启后可恢复。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{MemoryError, Result};
use crate::lifecycle::{
    validate_importance, DEFAULT_MEMORY_IMPORTANCE, MAX_MEMORY_IMPORTANCE, MIN_MEMORY_IMPORTANCE,
};
use crate::util;

/// 单条内容被截断时追加的标记。
pub const TRUNCATION_MARKER: &str = "…[truncated]";

/// 上下文窗口里的一条内容。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextEntry {
    /// 写入时间（RFC 3339）。
    pub timestamp: String,
    /// 来源标识。
    #[serde(default)]
    pub source: String,
    /// 已格式化的内容，形如 `[source] text`。
    pub text: String,
    /// 该条目的 token 估算（含换行符）。
    #[serde(default)]
    pub tokens: usize,
    /// 保留优先级 `1..=5`，默认 3；只影响淘汰顺序，不改变 token 计数或条目顺序。
    #[serde(default = "default_entry_importance")]
    pub importance: u8,
}

fn default_entry_importance() -> u8 {
    DEFAULT_MEMORY_IMPORTANCE
}

/// 可序列化的上下文窗口状态（也用于快照里的 `context` 字段）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextState {
    /// 状态格式版本。
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 当前窗口条目（从旧到新）。
    #[serde(default)]
    pub entries: Vec<ContextEntry>,
    /// token 估算总和。
    #[serde(default)]
    pub current_tokens: usize,
    /// 最近一次保存时间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

fn default_schema_version() -> u32 {
    1
}

impl Default for ContextState {
    fn default() -> Self {
        Self {
            schema_version: 1,
            entries: Vec::new(),
            current_tokens: 0,
            timestamp: None,
        }
    }
}

/// 上下文窗口的摘要信息。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ContextInfo {
    /// 当前 token 估算总和。
    pub current_tokens: usize,
    /// token 上限。
    pub max_tokens: usize,
    /// 用量比例（四舍五入到 4 位小数）。
    pub usage_ratio: f64,
    /// 当前条目数量。
    pub entry_count: usize,
    /// workspace 路径。
    pub workspace: String,
}

/// 有上界的上下文窗口。
pub struct ContextWindow {
    path: PathBuf,
    workspace: PathBuf,
    max_tokens: usize,
    eviction_ratio: f64,
    state: ContextState,
}

impl ContextWindow {
    /// 打开 `<workspace>/context_state.json`；文件不存在时从空窗口开始。
    pub(crate) fn open(workspace: &Path, max_tokens: usize, eviction_ratio: f64) -> Result<Self> {
        if max_tokens == 0 {
            return Err(MemoryError::Config("context_max_tokens 必须大于 0".into()));
        }
        if !(eviction_ratio.is_finite() && eviction_ratio > 0.0 && eviction_ratio <= 1.0) {
            return Err(MemoryError::Config(
                "context_eviction_ratio 必须在 (0.0, 1.0] 范围内".into(),
            ));
        }
        let path = workspace.join("context_state.json");
        let mut window = Self {
            path,
            workspace: workspace.to_path_buf(),
            max_tokens,
            eviction_ratio,
            state: ContextState::default(),
        };
        match fs::read(&window.path) {
            Ok(bytes) => {
                let state = parse_state_bytes(&bytes).map_err(|err| {
                    MemoryError::Corrupt(format!("解析 {} 失败: {err}", window.path.display()))
                })?;
                window.state = normalize_state(state);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        Ok(window)
    }

    /// 当前窗口状态（可存入快照）。
    pub fn state(&self) -> ContextState {
        self.state.clone()
    }

    /// 当前 token 估算总数。
    pub fn current_tokens(&self) -> usize {
        self.state.current_tokens
    }

    /// token 上限。
    pub fn max_tokens(&self) -> usize {
        self.max_tokens
    }

    /// 条目数量。
    pub fn entry_count(&self) -> usize {
        self.state.entries.len()
    }

    /// 摘要信息。
    pub fn info(&self) -> ContextInfo {
        let ratio = self.state.current_tokens as f64 / self.max_tokens.max(1) as f64;
        ContextInfo {
            current_tokens: self.state.current_tokens,
            max_tokens: self.max_tokens,
            usage_ratio: (ratio * 10_000.0).round() / 10_000.0,
            entry_count: self.state.entries.len(),
            workspace: self.workspace.to_string_lossy().into_owned(),
        }
    }

    /// 当前窗口渲染成一段文本（每条一行，末尾带换行）。
    pub fn render(&self) -> String {
        let mut out = String::new();
        for entry in &self.state.entries {
            out.push_str(&entry.text);
            out.push('\n');
        }
        out
    }

    fn save(&mut self) -> Result<()> {
        self.state.timestamp = Some(util::now_timestamp());
        util::write_json_atomic(&self.path, &self.state)
    }

    /// 保存当前状态；写盘失败时把内存恢复到调用前的状态。
    fn commit(&mut self, previous: ContextState) -> Result<()> {
        if let Err(err) = self.save() {
            self.state = previous;
            return Err(err);
        }
        Ok(())
    }

    fn recount(&mut self) {
        self.state.current_tokens = self.state.entries.iter().map(|entry| entry.tokens).sum();
    }

    /// 按比例淘汰条目：先选低重要度，再在同重要度内选最旧；没有可淘汰的条目时返回 `false`。
    fn evict_once(&mut self) -> bool {
        let len = self.state.entries.len();
        if len == 0 {
            self.state.current_tokens = 0;
            return false;
        }
        let keep = ((len as f64) * (1.0 - self.eviction_ratio)).floor() as usize;
        let mut keep = keep.max(1).min(len);
        // 极小但合法的 ratio 可能被 f64 舍入成“一个都不淘汰”。
        // 只要有多条，就至少淘汰一条，保证 add 最终能把窗口压回上限。
        if len > 1 && keep >= len {
            keep = len - 1;
        }
        if keep >= len {
            return false;
        }
        let remove = len - keep;
        let mut by_priority: Vec<usize> = (0..len).collect();
        by_priority.sort_by_key(|&index| (self.state.entries[index].importance, index));
        let mut removing: Vec<usize> = by_priority[..remove].to_vec();
        removing.sort_unstable_by(|left, right| right.cmp(left));
        for index in removing {
            self.state.entries.remove(index);
        }
        self.recount();
        true
    }

    /// 把恢复 / 重开后遗留的超限窗口按当前上限规范化；单条超大条目按当前上限截断。
    fn normalize_oversized(&mut self) {
        while self.state.current_tokens > self.max_tokens && self.state.entries.len() > 1 {
            if !self.evict_once() {
                break;
            }
        }
        if self.state.current_tokens > self.max_tokens && self.state.entries.len() == 1 {
            let entry = &mut self.state.entries[0];
            let fitted = fit_entry(&entry.text, self.max_tokens);
            entry.tokens = entry_tokens(&fitted);
            entry.text = fitted;
            self.recount();
        }
    }

    /// 往上下文窗口追加一条内容；`text` 为空返回 `Ok(false)`。
    pub fn add(&mut self, text: &str, source: &str) -> Result<bool> {
        self.add_with_importance(text, source, DEFAULT_MEMORY_IMPORTANCE)
    }

    /// 以指定重要度追加一条上下文内容；低重要度条目会先于高重要度条目被淘汰。
    pub fn add_with_importance(
        &mut self,
        text: &str,
        source: &str,
        importance: u8,
    ) -> Result<bool> {
        validate_importance(importance)?;
        if text.is_empty() {
            return Ok(false);
        }
        let previous = self.state.clone();
        self.normalize_oversized();
        let normalized = self.state.clone();
        let formatted = format!("[{source}] {text}");
        let fitted = fit_entry(&formatted, self.max_tokens);
        let tokens = entry_tokens(&fitted);
        let timestamp = util::now_timestamp();

        while self.state.current_tokens + tokens > self.max_tokens && !self.state.entries.is_empty()
        {
            if !self.evict_once() {
                break;
            }
        }
        self.state.entries.push(ContextEntry {
            timestamp: timestamp.clone(),
            source: source.to_string(),
            text: fitted.clone(),
            tokens,
            importance,
        });
        self.state.current_tokens += tokens;
        while self.state.current_tokens > self.max_tokens && self.state.entries.len() > 1 {
            if !self.evict_once() {
                break;
            }
        }
        let retained = self.state.entries.last().is_some_and(|entry| {
            entry.timestamp == timestamp
                && entry.source == source
                && entry.importance == importance
                && entry.text == fitted
        });
        if !retained {
            // 新条目在这次批淘汰中因优先级最低被丢弃：不留下为它清除旧条目的副作用。
            self.state = normalized;
            self.commit(previous)?;
            return Ok(false);
        }
        self.commit(previous)?;
        Ok(true)
    }

    /// 清空窗口（不创建快照——快照编排在 `MemoryHub::clear_context`）；返回被清掉的 token 数。
    pub fn clear(&mut self) -> Result<usize> {
        let previous = self.state.clone();
        let cleared = self.state.current_tokens;
        self.state.entries.clear();
        self.state.current_tokens = 0;
        self.commit(previous)?;
        Ok(cleared)
    }

    /// 仅在磁盘数据已由外部事务移走后重置内存；不触碰文件。
    pub(crate) fn reset_after_clear(&mut self) {
        self.state = ContextState::default();
    }

    /// 精确恢复一个上下文状态。
    ///
    /// 恢复会原样替换现有条目（即使超过当前 `max_tokens`，也先完整恢复；
    /// 下一次 [`Self::add`] 时会按当前上限淘汰）。每次条目的 `tokens`
    /// 都会按正文重新估算，避免信任过期 / 不一致的计数。
    pub fn restore_state(&mut self, state: ContextState) -> Result<()> {
        let previous = self.state.clone();
        self.state = normalize_state(state);
        self.commit(previous)
    }

    /// 用 Python 原型保存的原始上下文文本恢复窗口。
    pub fn restore_legacy_text(&mut self, text: &str) -> Result<()> {
        self.restore_state(state_from_legacy_text(text))
    }
}

/// 解析 `context_state.json` 或快照里的上下文状态。
///
/// 既支持当前结构化格式，也支持 Python 原型写出的 `context_window` 纯文本格式。
/// 该函数不访问文件系统，供 `ContextWindow::open` 与只读 `doctor` 共用。
pub(crate) fn parse_state_bytes(bytes: &[u8]) -> Result<ContextState> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|err| MemoryError::Corrupt(format!("不是合法 JSON: {err}")))?;
    if value.get("entries").is_some() {
        serde_json::from_value::<ContextState>(value)
            .map_err(|err| MemoryError::Corrupt(format!("不是合法的上下文状态: {err}")))
    } else if let Some(legacy) = value.get("context_window").and_then(Value::as_str) {
        Ok(state_from_legacy_text(legacy))
    } else {
        Err(MemoryError::Corrupt("不是可识别的上下文状态".into()))
    }
}

fn entry_tokens(text: &str) -> usize {
    util::estimate_tokens(&format!("{text}\n"))
}

fn normalize_state(mut state: ContextState) -> ContextState {
    state.schema_version = 1;
    for entry in &mut state.entries {
        entry.tokens = entry_tokens(&entry.text);
        entry.importance = entry
            .importance
            .clamp(MIN_MEMORY_IMPORTANCE, MAX_MEMORY_IMPORTANCE);
    }
    state.current_tokens = state.entries.iter().map(|entry| entry.tokens).sum();
    state
}

fn state_from_legacy_text(text: &str) -> ContextState {
    let timestamp = util::now_timestamp();
    let entries = text
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| ContextEntry {
            timestamp: timestamp.clone(),
            source: String::new(),
            text: line.to_string(),
            tokens: entry_tokens(line),
            importance: DEFAULT_MEMORY_IMPORTANCE,
        })
        .collect::<Vec<_>>();
    let current_tokens = entries.iter().map(|entry| entry.tokens).sum();
    ContextState {
        schema_version: 1,
        entries,
        current_tokens,
        timestamp: None,
    }
}

/// 把单条内容裁到不超过 token 上限；必要时追加截断标记。
fn fit_entry(entry: &str, max_tokens: usize) -> String {
    if entry_tokens(entry) <= max_tokens {
        return entry.to_string();
    }
    let chars: Vec<char> = entry.chars().collect();
    let prefix = |n: usize| -> String { chars[..n].iter().collect() };
    let fits = |n: usize, suffix: &str| -> bool {
        let mut candidate = prefix(n);
        candidate.push_str(suffix);
        entry_tokens(&candidate) <= max_tokens
    };
    let suffix = if fits(0, TRUNCATION_MARKER) {
        TRUNCATION_MARKER
    } else {
        // 窗口小到连标记都放不下：按字符硬截断，仍然严格守住上界
        ""
    };
    let mut low = 0usize;
    let mut high = chars.len();
    while low < high {
        let mid = (low + high + 1) / 2;
        if fits(mid, suffix) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let mut out = prefix(low);
    out.push_str(suffix);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_entry_truncates_with_marker_and_respects_limit() {
        let text = "a".repeat(100);
        let fitted = fit_entry(&text, 10);
        assert!(fitted.ends_with(TRUNCATION_MARKER));
        assert!(entry_tokens(&fitted) <= 10);
        assert!(fitted.len() < text.len());
    }

    #[test]
    fn fit_entry_hard_truncates_when_marker_does_not_fit() {
        let text = "a".repeat(100);
        let fitted = fit_entry(&text, 2);
        assert!(!fitted.contains(TRUNCATION_MARKER));
        assert!(entry_tokens(&fitted) <= 2);
    }

    #[test]
    fn fit_entry_keeps_short_text_unchanged() {
        assert_eq!(fit_entry("hello", 100), "hello");
    }

    #[test]
    fn legacy_text_roundtrips_lines() {
        let state = state_from_legacy_text("one\ntwo\n\nthree\n");
        assert_eq!(state.entries.len(), 3);
        assert_eq!(state.entries[0].text, "one");
        assert_eq!(
            state.current_tokens,
            state.entries.iter().map(|e| e.tokens).sum::<usize>()
        );
    }
}
