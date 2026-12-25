//! 纯工具函数：时间戳、去重 ID、token 估算、文件名脱敏、原子写入。

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use jiff::ZonedDateTime;
use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{MemoryError, Result};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 当前本地时间。
///
/// 新版本用维护中的 `jiff` 取代不再维护的 `chrono`。系统时区拿不到时由 jiff
/// 回退为固定偏移；返回值仍带完整绝对时刻。
pub fn now_local() -> ZonedDateTime {
    ZonedDateTime::now()
}

/// 把时间格式化为 RFC 3339 字符串（UTC 绝对时刻；本地时区只用于生成人类本地日期字段）。
pub fn format_timestamp(dt: ZonedDateTime) -> String {
    dt.timestamp().to_string()
}

/// 当前时间的 RFC 3339 字符串。
pub fn now_timestamp() -> String {
    format_timestamp(now_local())
}

/// 小写十六进制 SHA-256。
pub fn sha256_hex(input: impl AsRef<[u8]>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_ref());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 取一个基于时间、进程号与计数器的唯一十六进制串（`len` 个字符）。
///
/// 仅用于批次号、决策 ID 等审计标识，不用于安全令牌。
pub fn unique_hex(len: usize) -> String {
    let counter = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seed = format!("{nanos}:{}:{counter}", std::process::id());
    let hash = sha256_hex(seed);
    hash[..len.min(hash.len())].to_string()
}

/// 生成去重 ID：`sha256(source_file + "\n" + entry_index + "\n")` 的前 40 位。
///
/// `source_file` 必须是相对 workspace 的稳定路径（如 `staging/staging_20261217T1900.jsonl`），
/// 这样整个数据目录搬家后 dedup_id 不变，归档不会重复。
pub fn dedup_id(source_file: &str, entry_index: u64) -> String {
    let raw = format!("{source_file}\n{entry_index}\n");
    sha256_hex(raw)[..40].to_string()
}

/// 粗略估算文本 token 数：中文约 1.5 字符/token，其他约 4 字符/token。
///
/// 只用于上下文窗口的相对控制，不要求精确，也不是任何模型的真实 tokenizer。
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut chinese = 0usize;
    let mut other = 0usize;
    for ch in text.chars() {
        if ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            chinese += 1;
        } else {
            other += 1;
        }
    }
    let raw = chinese as f64 / 1.5 + other as f64 / 4.0;
    (raw as usize).max(1)
}

/// 把任意标识符转换为稳定、安全、可跨平台的文件名主干。
///
/// 只保留 ASCII 字母、数字、`_`、`-`；发生替换时追加原始字符串的 8 位哈希，
/// 避免不同的 ID 落到同一个文件名。对于不超长的简单 ID（例如 `save_1`）原样返回。
/// 超长输入会截断并追加哈希；结果最多 223 字节，给快照时间 / 冲突序号 / `.json`
/// 后缀留出单路径组件（常见文件系统 255 字节）以内的余量。这里只约束单个文件名，
/// 不保证完整路径永远低于旧 Windows `MAX_PATH`。
pub fn safe_stem(name: &str, fallback: &str) -> String {
    const MAX_SAFE_STEM_BYTES: usize = 223;
    let safe = sanitize_stem(name);
    if !safe.is_empty()
        && safe == name
        && safe.len() <= MAX_SAFE_STEM_BYTES
        && !is_windows_reserved_stem(&safe)
    {
        return safe.to_string();
    }
    hashed_with_limit(&safe, name, fallback, MAX_SAFE_STEM_BYTES)
}

/// 为需要按 ID 稳定寻址的文件生成带哈希后缀的文件名主干（不含扩展名）。
///
/// 总是追加 8 位哈希：即使 ID 大小写不同（`Foo` / `foo`），在 Windows 这类
/// 大小写不敏感的文件系统上也不会互相覆盖。安全前缀最多保留 241 字节，结果最多
/// 250 字节，加 `.json` 后不超过常见文件系统 255 字节单组件上限。
pub fn hashed_stem(id: &str, fallback: &str) -> String {
    const MAX_HASHED_STEM_BYTES: usize = 250;
    let safe = sanitize_stem(id);
    hashed_with_limit(&safe, id, fallback, MAX_HASHED_STEM_BYTES)
}

fn sanitize_stem(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_string()
}

/// Windows 将这些名字（大小写不敏感，带任意扩展名时也算）解析为设备而不是普通文件。
/// `safe_stem` 只返回 ASCII 主干，因此这里比较规范化后的完整主干即可。
fn is_windows_reserved_stem(value: &str) -> bool {
    let upper = value.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && bytes[3].is_ascii_digit()
        && bytes[3] != b'0'
}

fn hashed_with_limit(safe: &str, original: &str, fallback: &str, max_bytes: usize) -> String {
    let digest = &sha256_hex(original)[..8];
    let suffix = format!("_{digest}");
    let budget = max_bytes.saturating_sub(suffix.len());
    let mut base = if safe.is_empty() {
        sanitize_stem(fallback)
    } else {
        safe.to_string()
    };
    if base.len() > budget {
        base.truncate(budget);
        base = base.trim_end_matches('_').to_string();
    }
    if base.is_empty() {
        base.push_str("item");
    }
    format!("{base}{suffix}")
}

/// 用于拒绝覆盖的路径身份：Windows / 默认 macOS 文件系统大小写不敏感。
pub(crate) fn path_identity(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if cfg!(any(windows, target_os = "macos")) {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

/// `.json` 扩展名比较（Windows 默认大小写不敏感）。
pub(crate) fn has_json_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
}

/// 读取 JSON 文件；文件不存在时返回 `Ok(None)`。
pub fn read_json_file<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(Some(value)),
        Err(err) => Err(MemoryError::Corrupt(format!(
            "解析 {} 失败: {err}",
            path.display()
        ))),
    }
}

/// 判断目录项是否存在（不跟随符号链接）；只有 NotFound 才返回 `false`。
///
/// 不能把 `symlink_metadata(...).is_ok()` 当作存在性检查：权限 / 共享冲突等
/// 元数据错误也会变成 `false`，随后原子改名可能覆盖已有记录。
pub(crate) fn path_entry_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

/// 原子写入：写临时文件 → `sync_all` → 改名覆盖目标文件。
///
/// 进程在中途崩溃时，目标文件要么是旧内容、要么是新内容，不会看到半截 JSON。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let mut last_err: Option<std::io::Error> = None;
    for _ in 0..8 {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        // 临时名不拼接目标文件名：否则接近文件系统上限的长目标名在原子写临时文件阶段
        // 仍会 ENAMETOOLONG。PID + 进程内单调计数器足以在目标目录中区分并发写入。
        let tmp = parent.join(format!(".agfm-tmp-{}-{counter}", std::process::id()));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                last_err = Some(err);
                continue;
            }
            Err(err) => return Err(err.into()),
        };
        let result = (|| -> std::io::Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        drop(file);
        if let Err(err) = result {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
        match fs::rename(&tmp, path) {
            Ok(()) => {
                sync_parent_dir(parent);
                return Ok(());
            }
            Err(err) => {
                let _ = fs::remove_file(&tmp);
                last_err = Some(err);
            }
        }
    }
    Err(last_err
        .unwrap_or_else(|| std::io::Error::other("原子写入失败"))
        .into())
}

/// 原子写入格式化后的 JSON。
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    write_atomic(path, &bytes)
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) {
    // 目录 fsync 只在 Unix 上可用；失败不影响已完成的 rename。
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) {}

/// 如果 JSONL 文件末尾没有换行符（上次写入中途崩溃），补一个 `\n`。
///
/// 否则追加模式会把下一条记录直接接在半行后面，导致两条都解析失败。
pub fn repair_trailing_newline(path: &Path) -> Result<()> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    if meta.len() == 0 {
        return Ok(());
    }
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    if last[0] != b'\n' {
        file.seek(SeekFrom::End(0))?;
        file.write_all(b"\n")?;
        file.flush()?;
    }
    Ok(())
}

/// 向 JSONL 文件追加若干条已经序列化好的单行 JSON。
pub fn append_json_lines(path: &Path, lines: &[String]) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    repair_trailing_newline(path)?;
    let mut buffer = String::new();
    for line in lines {
        buffer.push_str(line);
        buffer.push('\n');
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let start_len = file.metadata()?.len();
    if let Err(err) = file.write_all(buffer.as_bytes()).and_then(|_| file.flush()) {
        // 追加失败时截断本次已经写入的字节，避免留下半行 / 重复前缀让后续重试读到坏数据。
        return match file.set_len(start_len) {
            Ok(()) => {
                let _ = file.sync_all();
                Err(err.into())
            }
            Err(rollback_err) => Err(std::io::Error::new(
                err.kind(),
                format!("追加 {path:?} 失败（{err}），且回滚到原长度失败（{rollback_err}）"),
            )
            .into()),
        };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_id_is_stable_and_40_hex_chars() {
        let id = dedup_id("staging/staging_20260101T0000.jsonl", 0);
        assert_eq!(id.len(), 40);
        assert!(id.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_eq!(id, dedup_id("staging/staging_20260101T0000.jsonl", 0));
        assert_ne!(id, dedup_id("staging/staging_20260101T0000.jsonl", 1));
    }

    #[test]
    fn dedup_id_matches_python_prototype_algorithm() {
        // 与原型 utils.dedup_id 的算法一致：sha256("staging/a.jsonl\n2\n")[:40]
        let expected = &sha256_hex("staging/a.jsonl\n2\n")[..40];
        assert_eq!(dedup_id("staging/a.jsonl", 2), expected);
    }

    #[test]
    fn sha256_matches_standard_known_answer_vectors() {
        assert_eq!(
            sha256_hex(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn estimate_tokens_handles_empty_chinese_and_ascii() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("超时"), 1);
        assert_eq!(estimate_tokens("超时处理"), 2);
        assert_eq!(estimate_tokens("timeout"), 1);
        assert_eq!(estimate_tokens("abcdefgh"), 2);
        assert!(estimate_tokens("你好，世界") >= 2);
    }

    #[test]
    fn safe_stem_keeps_plain_ids_and_hashes_modified_ones() {
        assert_eq!(safe_stem("save_1", "x"), "save_1");
        let a = safe_stem("a/b", "x");
        let b = safe_stem("a:b", "x");
        assert_ne!(a, b);
        assert!(a.starts_with("a_b_"));
        assert!(safe_stem("///", "item").starts_with("item_"));
        assert_eq!(
            safe_stem("../../../etc/passwd", "x"),
            safe_stem("../../../etc/passwd", "x")
        );
        assert!(!safe_stem("../x", "s").contains('/'));
        assert!(!safe_stem("../x", "s").contains(".."));
    }

    #[test]
    fn hashed_stem_distinguishes_case() {
        assert_ne!(hashed_stem("Foo", "doc"), hashed_stem("foo", "doc"));
        assert!(!hashed_stem("a/b", "doc").contains('/'));
        assert!(hashed_stem("k_1", "doc").starts_with("k_1_"));
    }

    #[test]
    fn safe_stem_hashes_windows_device_names_including_case_variants() {
        for reserved in [
            "CON", "con", "PRN", "AUX", "NUL", "COM1", "com9", "LPT1", "lpt9",
        ] {
            let stem = safe_stem(reserved, "item");
            assert_ne!(stem, reserved);
            assert!(stem.contains('_'));
            assert!(stem.ends_with(&sha256_hex(reserved)[..8]));
        }
        assert_eq!(safe_stem("COM0", "item"), "COM0");
        assert_eq!(safe_stem("LPT", "item"), "LPT");
    }

    #[test]
    fn stems_are_bounded_and_long_ascii_ids_stay_distinct() {
        let long = "a".repeat(250);
        let safe = safe_stem(&long, "snapshot");
        assert!(safe.len() <= 223);
        assert!(safe.ends_with(&sha256_hex(&long)[..8]));
        assert_eq!(safe, safe_stem(&long, "snapshot"));
        assert!(safe.contains("_"));
        assert_ne!(
            safe_stem(&"a".repeat(250), "snapshot"),
            safe_stem(&"a".repeat(249), "snapshot")
        );
        let hashed = hashed_stem(&long, "doc");
        assert!(hashed.len() <= 250);
        assert!(hashed.len() + ".json".len() <= 255);
        assert!(hashed.ends_with(&sha256_hex(&long)[..8]));
        let fallback_only = hashed_stem("", &"f".repeat(300));
        assert!(fallback_only.len() <= 250);
        assert!(hashed_stem(&"f".repeat(300), "doc").len() <= 250);
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        write_atomic(&path, b"{\"v\":1}").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"v\":1}");
        write_atomic(&path, b"{\"v\":2}").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"v\":2}");
        let files: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn repair_trailing_newline_fixes_partial_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.jsonl");
        fs::write(&path, b"{\"a\":1}\n{\"b\":").unwrap();
        repair_trailing_newline(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{\"a\":1}\n{\"b\":\n");
        // 已经以换行结尾的文件不应被修改
        let before = fs::read(&path).unwrap();
        repair_trailing_newline(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn append_json_lines_repairs_tail_before_appending() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.jsonl");
        fs::write(&path, b"{\"a\":1}\n{\"broke\":").unwrap();
        append_json_lines(&path, &["{\"c\":3}".to_string()]).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2], "{\"c\":3}");
    }

    #[test]
    fn unique_hex_has_requested_length_and_changes() {
        let a = unique_hex(8);
        let b = unique_hex(8);
        assert_eq!(a.len(), 8);
        assert_ne!(a, b);
    }
}
