//! 数据体检：只读扫描 workspace 里的全部 JSON / JSONL 文件，报告损坏的行或文件。
//!
//! 诊断入口 [`diagnose_workspace`] 不构造 `MemoryHub`、不取独占锁、不创建目录或文件，
//! 因而在 `meta.json` / `context_state.json` 已损坏时仍然能给出报告。
//! 锁文件已存在且可见时，活跃写者只会得到 `busy = true` 的“未扫描”报告，不会把正在追加的
//! 尾行误报为损坏。锁文件不存在时仍保持只读、不创建文件；与首次 `open` 的窄竞态见
//! [`diagnose_workspace`] 的边界说明。
//! 引擎读取时会跳过坏行以保证可用性；这里的诊断则把这些“被跳过的东西”明确列出来。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::behavior::Behavior;
use crate::context;
use crate::decision::DecisionReview;
use crate::episode::Episode;
use crate::error::Result;
use crate::hub::{FORMAT_NAME, SCHEMA_VERSION};
use crate::knowledge::KnowledgeDoc;
use crate::lock::{try_shared_for_diagnostics, DiagnosticLock};
use crate::snapshot::Snapshot;
use crate::staging::StagingRecord;

/// 一条体检问题。
#[derive(Debug, Clone, Serialize)]
pub struct HealthIssue {
    /// 所属层 / 类别，如 `staging`、`archival`、`knowledge`。
    pub layer: String,
    /// 相对 workspace 的文件路径；workspace 本身不存在时为 `.`。
    pub path: String,
    /// 出错行号（JSONL 才有，从 1 开始）。
    pub line: Option<usize>,
    /// 错误描述。
    pub message: String,
}

/// 体检报告。
#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    /// 是否没有任何问题。
    pub healthy: bool,
    /// workspace 正被活跃写者占用，本次没有扫描；不是数据损坏。
    pub busy: bool,
    /// 实际读取检查的文件数。
    pub checked_files: usize,
    /// 发现的问题列表。
    pub issues: Vec<HealthIssue>,
}

fn relative(root: &Path, path: &Path) -> String {
    let stripped = path.strip_prefix(root).unwrap_or(path);
    if stripped.as_os_str().is_empty() {
        ".".to_string()
    } else {
        stripped.to_string_lossy().into_owned()
    }
}

fn push_issue(
    issues: &mut Vec<HealthIssue>,
    root: &Path,
    layer: &str,
    path: &Path,
    line: Option<usize>,
    message: String,
) {
    issues.push(HealthIssue {
        layer: layer.to_string(),
        path: relative(root, path),
        line,
        message,
    });
}

/// 枚举一个目录中的指定扩展名文件。
///
/// 目录不存在（例如尚未产生任何数据）视为空；其他读取错误与单个目录项读取错误
/// 都会进入 issues，不能被静默当成健康。
fn list_files(
    root: &Path,
    dir: &Path,
    extension: &str,
    layer: &str,
    issues: &mut Vec<HealthIssue>,
) -> Vec<PathBuf> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            push_issue(
                issues,
                root,
                layer,
                dir,
                None,
                format!("无法读取目录: {err}"),
            );
            return Vec::new();
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                push_issue(
                    issues,
                    root,
                    layer,
                    dir,
                    None,
                    format!("无法读取目录项: {err}"),
                );
                continue;
            }
        };
        let path = entry.path();
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
        {
            paths.push(path);
        }
    }
    paths.sort();
    paths
}

fn check_json_file<T: DeserializeOwned>(
    root: &Path,
    path: &Path,
    layer: &str,
    checked: &mut usize,
    issues: &mut Vec<HealthIssue>,
) {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            *checked += 1;
            push_issue(issues, root, layer, path, None, err.to_string());
            return;
        }
    };
    *checked += 1;
    if let Err(err) = serde_json::from_slice::<T>(&bytes) {
        push_issue(issues, root, layer, path, None, err.to_string());
    }
}

#[allow(clippy::too_many_arguments)]
fn check_bound_json_files<T: DeserializeOwned>(
    root: &Path,
    dir: &Path,
    paths: &[PathBuf],
    fallback: &str,
    layer: &str,
    id_of: impl Fn(&T) -> String,
    checked: &mut usize,
    issues: &mut Vec<HealthIssue>,
) {
    let mut seen = HashSet::new();
    for path in paths {
        *checked += 1;
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) => {
                push_issue(issues, root, layer, path, None, err.to_string());
                continue;
            }
        };
        let value = match serde_json::from_slice::<T>(&bytes) {
            Ok(value) => value,
            Err(err) => {
                push_issue(issues, root, layer, path, None, err.to_string());
                continue;
            }
        };
        let id = id_of(&value);
        if id.trim().is_empty() {
            push_issue(
                issues,
                root,
                layer,
                path,
                None,
                format!("{} 内嵌 ID 为空", layer),
            );
            continue;
        }
        let expected = dir.join(format!("{}.json", crate::util::hashed_stem(&id, fallback)));
        if *path != expected {
            push_issue(
                issues,
                root,
                layer,
                path,
                None,
                format!(
                    "内嵌 ID `{id}` 与文件名不匹配（期望 {}）；存储加载会拒绝它",
                    expected.strip_prefix(root).unwrap_or(&expected).display()
                ),
            );
        }
        if !seen.insert(id.clone()) {
            push_issue(
                issues,
                root,
                layer,
                path,
                None,
                format!("重复的 {layer} ID `{id}`；同 ID 的多个文件会造成歧义"),
            );
        }
    }
}

fn check_transactions(root: &Path, checked: &mut usize, issues: &mut Vec<HealthIssue>) {
    for dir_name in [".agfm-clear-tx", ".agfm-restore-tx"] {
        let tx_root = root.join(dir_name);
        let entries = match fs::read_dir(&tx_root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                push_issue(
                    issues,
                    root,
                    "transactions",
                    &tx_root,
                    None,
                    format!("无法读取事务目录: {err}"),
                );
                continue;
            }
        };
        for entry in entries {
            match entry {
                Ok(entry) => {
                    let path = entry.path();
                    if !path.is_dir() {
                        continue;
                    }
                    *checked += 1;
                    let manifest_path = path.join("manifest.json");
                    let message = match fs::read(&manifest_path)
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                        .and_then(|value| {
                            value
                                .get("state")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        }) {
                        Some(state) => format!(
                            "发现尚未恢复 / 清理的事务（state={state}）；请备份并用当前版本重新打开 workspace 完成恢复，doctor 不会修改它"
                        ),
                        None => "发现事务目录但 manifest.json 缺失或无法解析；请保留备份并人工检查".to_string(),
                    };
                    push_issue(issues, root, "transactions", &path, None, message);
                }
                Err(err) => push_issue(
                    issues,
                    root,
                    "transactions",
                    &tx_root,
                    None,
                    format!("无法读取事务目录项: {err}"),
                ),
            }
        }
    }
}

fn check_jsonl_file<T: DeserializeOwned>(
    root: &Path,
    path: &Path,
    layer: &str,
    checked: &mut usize,
    issues: &mut Vec<HealthIssue>,
) {
    *checked += 1;
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            push_issue(issues, root, layer, path, None, err.to_string());
            return;
        }
    };
    // 按字节切行：非法 UTF-8 的行本身被报告为坏行，不会遮住同文件里的其它行。
    for (index, line) in bytes.split(|byte| *byte == b'\n').enumerate() {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if let Err(err) = serde_json::from_slice::<T>(line) {
            push_issue(issues, root, layer, path, Some(index + 1), err.to_string());
        }
    }
}

fn check_archive_file(
    root: &Path,
    path: &Path,
    checked: &mut usize,
    issues: &mut Vec<HealthIssue>,
) {
    *checked += 1;
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            push_issue(issues, root, "archival", path, None, err.to_string());
            return;
        }
    };
    for (index, line) in bytes.split(|byte| *byte == b'\n').enumerate() {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let value = match serde_json::from_slice::<Value>(line) {
            Ok(value) => value,
            Err(err) => {
                push_issue(
                    issues,
                    root,
                    "archival",
                    path,
                    Some(index + 1),
                    err.to_string(),
                );
                continue;
            }
        };
        let record_type = value.get("type").and_then(Value::as_str);
        match record_type {
            Some("START_MARKER") | Some("ARCHIVE_ENTRY") => {
                if record_type == Some("ARCHIVE_ENTRY") {
                    let has_id = value
                        .get("dedup_id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| !id.is_empty());
                    if !has_id {
                        push_issue(
                            issues,
                            root,
                            "archival",
                            path,
                            Some(index + 1),
                            "ARCHIVE_ENTRY 缺少 dedup_id".to_string(),
                        );
                    }
                }
            }
            _ => push_issue(
                issues,
                root,
                "archival",
                path,
                Some(index + 1),
                "未知的归档记录类型".to_string(),
            ),
        }
    }
}

fn check_meta_file(root: &Path, path: &Path, checked: &mut usize, issues: &mut Vec<HealthIssue>) {
    *checked += 1;
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            push_issue(issues, root, "meta", path, None, err.to_string());
            return;
        }
    };
    let value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(err) => {
            push_issue(issues, root, "meta", path, None, err.to_string());
            return;
        }
    };
    if !value.is_object() {
        push_issue(
            issues,
            root,
            "meta",
            path,
            None,
            "meta.json 必须是 JSON 对象".to_string(),
        );
        return;
    }
    if value.get("format").and_then(Value::as_str) != Some(FORMAT_NAME) {
        push_issue(
            issues,
            root,
            "meta",
            path,
            None,
            format!("meta.json 的 format 不是 {FORMAT_NAME}"),
        );
    }
    match value.get("schema_version").and_then(Value::as_u64) {
        None => push_issue(
            issues,
            root,
            "meta",
            path,
            None,
            "meta.json 缺少合法的整数 schema_version".to_string(),
        ),
        Some(version) if version > SCHEMA_VERSION => push_issue(
            issues,
            root,
            "meta",
            path,
            None,
            format!("schema_version={version} 高于当前支持的 {SCHEMA_VERSION}"),
        ),
        Some(_) => {}
    }
}

fn check_context_file(
    root: &Path,
    path: &Path,
    checked: &mut usize,
    issues: &mut Vec<HealthIssue>,
) {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            *checked += 1;
            push_issue(issues, root, "context", path, None, err.to_string());
            return;
        }
    };
    *checked += 1;
    if let Err(err) = context::parse_state_bytes(&bytes) {
        push_issue(issues, root, "context", path, None, err.to_string());
    }
}

fn busy_report() -> DoctorReport {
    DoctorReport {
        healthy: false,
        busy: true,
        checked_files: 0,
        issues: vec![HealthIssue {
            layer: "workspace".to_string(),
            path: ".".to_string(),
            line: None,
            message: "workspace 正被活跃写者占用，本次未扫描；请在写者关闭后重试".to_string(),
        }],
    }
}

/// 独立、只读地诊断一个 workspace。
///
/// 不要求 workspace 已初始化，不获取独占锁，不创建目录或文件，也不修改文件内容。
/// 它会尝试取得已存在锁文件的共享锁，使扫描期间写者不能同时写入；若已有活跃写者，
/// 返回 `busy = true`、`checked_files = 0` 的未扫描报告，而不是误报正在写入的尾行为损坏。
/// 锁文件不存在时不创建它（保持只读），因此与并发首次 `open` 的窄窗口没有共同锁；
/// 该窗口可能看到追加中的尾行，写者稳定后应重新诊断。
/// 不存在、不是目录、元数据不合法、任一数据目录不可读都会作为 issue 报告。
pub fn diagnose_workspace(workspace: impl AsRef<Path>) -> DoctorReport {
    let root = workspace.as_ref();
    let _guard = match try_shared_for_diagnostics(root) {
        Ok(DiagnosticLock::WriterActive) => return busy_report(),
        Ok(DiagnosticLock::Acquired(file)) => Some(file),
        Ok(DiagnosticLock::NoLockFile) => None,
        Err(err) => {
            return DoctorReport {
                healthy: false,
                busy: false,
                checked_files: 0,
                issues: vec![HealthIssue {
                    layer: "workspace".to_string(),
                    path: ".".to_string(),
                    line: None,
                    message: format!("无法探测 workspace 锁，未执行扫描: {err}"),
                }],
            };
        }
    };
    diagnose_workspace_unlocked(root)
}

fn diagnose_workspace_unlocked(workspace: impl AsRef<Path>) -> DoctorReport {
    let root = workspace.as_ref();
    let mut issues = Vec::new();
    let mut checked = 0usize;

    match fs::metadata(root) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            push_issue(
                &mut issues,
                root,
                "workspace",
                root,
                None,
                "workspace 路径不是目录".to_string(),
            );
            return DoctorReport {
                healthy: false,
                busy: false,
                checked_files: checked,
                issues,
            };
        }
        Err(err) => {
            push_issue(
                &mut issues,
                root,
                "workspace",
                root,
                None,
                format!("无法读取 workspace: {err}"),
            );
            return DoctorReport {
                healthy: false,
                busy: false,
                checked_files: checked,
                issues,
            };
        }
    }

    let meta_path = root.join("meta.json");
    match fs::metadata(&meta_path) {
        Ok(_) => check_meta_file(root, &meta_path, &mut checked, &mut issues),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            push_issue(
                &mut issues,
                root,
                "meta",
                &meta_path,
                None,
                "缺少 meta.json".to_string(),
            );
        }
        Err(err) => {
            checked += 1;
            push_issue(
                &mut issues,
                root,
                "meta",
                &meta_path,
                None,
                format!("无法访问 meta.json: {err}"),
            );
        }
    }
    check_context_file(
        root,
        &root.join("context_state.json"),
        &mut checked,
        &mut issues,
    );

    for path in list_files(root, &root.join("staging"), "jsonl", "staging", &mut issues) {
        check_jsonl_file::<StagingRecord>(root, &path, "staging", &mut checked, &mut issues);
    }
    for path in list_files(
        root,
        &root.join("archival"),
        "jsonl",
        "archival",
        &mut issues,
    ) {
        check_archive_file(root, &path, &mut checked, &mut issues);
    }
    for path in list_files(
        root,
        &root.join("snapshots"),
        "json",
        "snapshots",
        &mut issues,
    ) {
        check_json_file::<Snapshot>(root, &path, "snapshots", &mut checked, &mut issues);
    }
    let knowledge_dir = root.join("knowledge");
    let knowledge_paths = list_files(root, &knowledge_dir, "json", "knowledge", &mut issues);
    check_bound_json_files::<KnowledgeDoc>(
        root,
        &knowledge_dir,
        &knowledge_paths,
        "doc",
        "knowledge",
        |doc| doc.doc_id.clone(),
        &mut checked,
        &mut issues,
    );
    let episodes_dir = root.join("episodes");
    let episode_paths = list_files(root, &episodes_dir, "json", "episodes", &mut issues);
    check_bound_json_files::<Episode>(
        root,
        &episodes_dir,
        &episode_paths,
        "episode",
        "episodes",
        |episode| episode.episode_id.clone(),
        &mut checked,
        &mut issues,
    );
    let behaviors_dir = root.join("workflow").join("behaviors");
    let behavior_paths = list_files(root, &behaviors_dir, "json", "behaviors", &mut issues);
    check_bound_json_files::<Behavior>(
        root,
        &behaviors_dir,
        &behavior_paths,
        "behavior",
        "behaviors",
        |behavior| behavior.behavior_id.clone(),
        &mut checked,
        &mut issues,
    );
    for path in list_files(
        root,
        &root.join("workflow").join("reviews"),
        "json",
        "reviews",
        &mut issues,
    ) {
        check_json_file::<DecisionReview>(root, &path, "reviews", &mut checked, &mut issues);
    }
    let transitions = root.join("workflow").join("transitions.log");
    match fs::metadata(&transitions) {
        Ok(_) => {
            check_jsonl_file::<Value>(root, &transitions, "behaviors", &mut checked, &mut issues);
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            checked += 1;
            push_issue(
                &mut issues,
                root,
                "behaviors",
                &transitions,
                None,
                format!("无法访问 transitions.log: {err}"),
            );
        }
    }
    check_transactions(root, &mut checked, &mut issues);
    let (checkpoint_checked, checkpoint_issues) = crate::checkpoint::diagnose(root);
    checked += checkpoint_checked;
    for (path, message) in checkpoint_issues {
        push_issue(
            &mut issues,
            root,
            "memory_checkpoints",
            &path,
            None,
            message,
        );
    }
    let (graph_checked, graph_issues) = crate::graph::diagnose(root);
    checked += graph_checked;
    for (path, message) in graph_issues {
        push_issue(&mut issues, root, "relations", &path, None, message);
    }

    DoctorReport {
        healthy: issues.is_empty(),
        busy: false,
        checked_files: checked,
        issues,
    }
}

/// `MemoryHub::doctor()` 的实现；转调只读诊断入口。
pub(crate) fn check(workspace: &Path) -> Result<DoctorReport> {
    Ok(diagnose_workspace_unlocked(workspace))
}
