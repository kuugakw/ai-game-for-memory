//! 全量记忆检查点与时间线分支。
//!
//! 与只保存上下文的 `SnapshotStore` 不同，这里复制全部业务记忆层的文件：临时流水、归档、
//! 上下文快照、知识、Episode、行为 / 决策工作流与当前上下文。检查点不可变；恢复时先复制并
//! 校验完整性，再通过可恢复事务替换全部业务路径，最后重建所有内存 Store。
//!
//! 分支是检查点的轻量指针：每个检查点记录创建时所在分支与父检查点；恢复旧检查点可回退，
//! 也可用新分支名从该状态继续，原分支的后续检查点仍保留。这里不是 Git：没有合并或增量去重。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MemoryError, Result};
use crate::util;

/// 组成“完整记忆”的业务路径；不包含 `checkpoints/`、事务目录、锁和 `meta.json`。
pub(crate) const MEMORY_DATA_TARGETS: [&str; 10] = [
    "staging",
    "archival",
    "snapshots",
    "knowledge",
    "episodes",
    "relations",
    "workflow/behaviors",
    "workflow/reviews",
    "workflow/transitions.log",
    "context_state.json",
];

const CHECKPOINTS_DIR: &str = "checkpoints";
const REGISTRY_FILE: &str = "registry.json";
const MANIFEST_FILE: &str = "manifest.json";
const DATA_DIR: &str = "data";
const RESTORE_TX_ROOT: &str = ".agfm-restore-tx";
const REGISTRY_BACKUP: &str = "registry-before.json";
const CHECKPOINT_FORMAT: &str = "agfm-memory-checkpoint";
const CHECKPOINT_VERSION: u32 = 1;
const REGISTRY_FORMAT: &str = "agfm-memory-checkpoints";
const REGISTRY_VERSION: u32 = 1;
const RESTORE_TX_FORMAT: &str = "agfm-memory-restore-transaction";
const RESTORE_TX_VERSION: u32 = 1;
const DEFAULT_BRANCH: &str = "main";
const CREATING_PREFIX: &str = ".creating-";

/// 一个已保存的全量记忆检查点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryCheckpoint {
    /// 唯一 ID，形如 `ckpt_00000001_<16hex>`。
    pub checkpoint_id: String,
    /// 宿主提供的名称（可重复；按名称查找取最新序号）。
    pub name: String,
    /// 创建此检查点时所在的分支。
    pub branch: String,
    /// 创建时此分支的上一检查点；分支首个检查点为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_checkpoint_id: Option<String>,
    /// 创建序号，从 1 递增；用于按名称查找最新检查点。
    pub sequence: u64,
    /// 实际保存时间（RFC 3339）。
    pub created_at: String,
    /// 可选备注。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// 快照内业务文件总数。
    pub file_count: usize,
    /// 快照内业务文件字节总数。
    pub total_bytes: u64,
}

/// 一个记忆时间线分支头。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemoryBranch {
    /// 分支名。
    pub name: String,
    /// 是否为当前活动分支。
    pub active: bool,
    /// 当前指向的最新检查点；尚未创建检查点时为 `None`。
    pub head_checkpoint_id: Option<String>,
    /// 分叉起点检查点；主分支为 `None`。
    pub forked_from_checkpoint_id: Option<String>,
    /// 分支创建时间（RFC 3339）。
    pub created_at: String,
}

/// 恢复全量检查点的选项。
#[derive(Debug, Clone)]
pub struct MemoryRestoreOptions {
    /// `None`：回到目标检查点所在分支并把该分支头设到目标；
    /// `Some(name)`：从目标状态创建并切换到一个尚不存在的新分支。
    pub branch: Option<String>,
    /// 是否在恢复前自动保存当前状态（默认 true）；失败或中断时它是显式备份。
    pub save_current: bool,
}

impl Default for MemoryRestoreOptions {
    fn default() -> Self {
        Self {
            branch: None,
            save_current: true,
        }
    }
}

impl MemoryRestoreOptions {
    /// 默认恢复：回退到目标分支 / 检查点，并在恢复前保存当前状态。
    pub fn new() -> Self {
        Self::default()
    }

    /// 切到 / 创建指定分支；目标分支名必须尚不存在。
    pub fn branch(mut self, branch: impl Into<String>) -> Self {
        self.branch = Some(branch.into());
        self
    }

    /// 设置是否自动保存当前状态；关闭后需要调用方自行确保持久备份。
    pub fn save_current(mut self, save: bool) -> Self {
        self.save_current = save;
        self
    }
}

/// `MemoryHub::restore_memory_checkpoint` 的结果。
#[derive(Debug, Clone, Serialize)]
pub struct MemoryRestoreReport {
    /// 被恢复的检查点 ID。
    pub checkpoint_id: String,
    /// 恢复前所在分支。
    pub previous_branch: String,
    /// 恢复后所在分支。
    pub branch: String,
    /// 自动保存的恢复前状态；关闭 `save_current` 时为 `None`。
    pub safety_checkpoint: Option<MemoryCheckpoint>,
    /// 恢复的业务文件数。
    pub files_restored: usize,
    /// 恢复的业务字节数。
    pub bytes_restored: u64,
}

/// 检查点内一个文件的大小与 SHA-256。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CheckpointFile {
    /// 相对 workspace 的路径；只允许 [`MEMORY_DATA_TARGETS`] 之下的普通相对路径。
    /// 非 UTF-8 路径会在 `path` 中保留 lossy 展示文本，真实路径由下面两个平台字段无损保存。
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_bytes: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_wide: Option<Vec<u16>>,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CheckpointManifest {
    pub format: String,
    pub version: u32,
    pub checkpoint: MemoryCheckpoint,
    pub files: Vec<CheckpointFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BranchRecord {
    pub head_checkpoint_id: Option<String>,
    pub forked_from_checkpoint_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CheckpointRegistry {
    pub format: String,
    pub version: u32,
    pub active_branch: String,
    pub next_sequence: u64,
    pub branches: BTreeMap<String, BranchRecord>,
}

fn validate_registry(registry: &CheckpointRegistry, path: &Path) -> Result<()> {
    if registry.format != REGISTRY_FORMAT || registry.version != REGISTRY_VERSION {
        return Err(MemoryError::Corrupt(format!(
            "{} 不是受支持的检查点分支注册表",
            path.display()
        )));
    }
    if !registry.branches.contains_key(&registry.active_branch) {
        return Err(MemoryError::Corrupt(format!(
            "{} 的 active_branch `{}` 不存在",
            path.display(),
            registry.active_branch
        )));
    }
    Ok(())
}

/// 检查点元数据、不可变 manifest 与实际文件的存储。
pub struct MemoryCheckpointStore {
    root: PathBuf,
    checkpoints: BTreeMap<String, CheckpointManifest>,
    registry: CheckpointRegistry,
}

impl MemoryCheckpointStore {
    pub(crate) fn new(workspace: &Path) -> Result<Self> {
        let root = workspace.join(CHECKPOINTS_DIR);
        fs::create_dir_all(&root)?;
        let mut checkpoints = BTreeMap::new();
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if file_name.starts_with(CREATING_PREFIX) {
                // 只可能是上次创建在 rename 前中断留下的临时目录。
                let _ = fs::remove_dir_all(&path);
                continue;
            }
            if !entry.file_type()?.is_dir() || file_name == "registry" {
                continue;
            }
            let manifest_path = path.join(MANIFEST_FILE);
            let bytes = match fs::read(&manifest_path) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };
            let Ok(manifest) = serde_json::from_slice::<CheckpointManifest>(&bytes) else {
                continue;
            };
            if manifest.format != CHECKPOINT_FORMAT
                || manifest.version != CHECKPOINT_VERSION
                || manifest.checkpoint.checkpoint_id != file_name
            {
                continue;
            }
            checkpoints.insert(file_name, manifest);
        }

        let registry = Self::load_registry(&root, &checkpoints)?;
        Ok(Self {
            root,
            checkpoints,
            registry,
        })
    }

    fn default_registry() -> CheckpointRegistry {
        let mut branches = BTreeMap::new();
        branches.insert(
            DEFAULT_BRANCH.to_string(),
            BranchRecord {
                head_checkpoint_id: None,
                forked_from_checkpoint_id: None,
                created_at: util::now_timestamp(),
            },
        );
        CheckpointRegistry {
            format: REGISTRY_FORMAT.to_string(),
            version: REGISTRY_VERSION,
            active_branch: DEFAULT_BRANCH.to_string(),
            next_sequence: 1,
            branches,
        }
    }

    fn load_registry(
        root: &Path,
        checkpoints: &BTreeMap<String, CheckpointManifest>,
    ) -> Result<CheckpointRegistry> {
        let path = root.join(REGISTRY_FILE);
        let mut registry = match fs::read(&path) {
            Ok(bytes) => {
                let registry: CheckpointRegistry =
                    serde_json::from_slice(&bytes).map_err(|err| {
                        MemoryError::Corrupt(format!("解析 {} 失败: {err}", path.display()))
                    })?;
                validate_registry(&registry, &path)?;
                registry
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut registry = Self::default_registry();
                if let Some((id, _)) = checkpoints
                    .iter()
                    .max_by_key(|(id, manifest)| (manifest.checkpoint.sequence, id.as_str()))
                {
                    // rename 后写 registry 前中断：检查点仍可按 ID 找回，并保守重建 main 头。
                    registry
                        .branches
                        .get_mut(DEFAULT_BRANCH)
                        .expect("默认分支存在")
                        .head_checkpoint_id = Some(id.clone());
                }
                registry
            }
            Err(err) => return Err(err.into()),
        };
        let max_sequence = checkpoints
            .values()
            .map(|manifest| manifest.checkpoint.sequence)
            .max()
            .unwrap_or(0);
        registry.next_sequence = registry.next_sequence.max(max_sequence.saturating_add(1));
        Ok(registry)
    }

    /// 检查点根目录。
    pub fn dir(&self) -> &Path {
        &self.root
    }

    /// 当前活动分支。
    pub fn active_branch(&self) -> &str {
        &self.registry.active_branch
    }

    /// 全部有效检查点，按创建序号升序。
    pub fn list(&self) -> Vec<MemoryCheckpoint> {
        let mut checkpoints: Vec<MemoryCheckpoint> = self
            .checkpoints
            .values()
            .map(|manifest| manifest.checkpoint.clone())
            .collect();
        checkpoints.sort_by(|a, b| {
            a.sequence
                .cmp(&b.sequence)
                .then_with(|| a.checkpoint_id.cmp(&b.checkpoint_id))
        });
        checkpoints
    }

    /// 按精确检查点 ID 或精确名称（取最新）查找。
    pub fn get(&self, id_or_name: &str) -> Option<MemoryCheckpoint> {
        let trimmed = id_or_name.trim();
        self.checkpoints
            .get(trimmed)
            .map(|manifest| manifest.checkpoint.clone())
            .or_else(|| {
                self.checkpoints
                    .values()
                    .filter(|manifest| manifest.checkpoint.name == trimmed)
                    .max_by(|a, b| {
                        a.checkpoint
                            .sequence
                            .cmp(&b.checkpoint.sequence)
                            .then_with(|| {
                                a.checkpoint.checkpoint_id.cmp(&b.checkpoint.checkpoint_id)
                            })
                    })
                    .map(|manifest| manifest.checkpoint.clone())
            })
    }

    /// 所有分支头，按名称排序。
    pub fn branches(&self) -> Vec<MemoryBranch> {
        self.registry
            .branches
            .iter()
            .map(|(name, record)| MemoryBranch {
                name: name.clone(),
                active: name == &self.registry.active_branch,
                head_checkpoint_id: record.head_checkpoint_id.clone(),
                forked_from_checkpoint_id: record.forked_from_checkpoint_id.clone(),
                created_at: record.created_at.clone(),
            })
            .collect()
    }

    /// 检查点数量。
    pub fn len(&self) -> usize {
        self.checkpoints.len()
    }

    /// 是否尚无检查点。
    pub fn is_empty(&self) -> bool {
        self.checkpoints.is_empty()
    }

    pub(crate) fn manifest(&self, checkpoint_id: &str) -> Option<&CheckpointManifest> {
        self.checkpoints.get(checkpoint_id)
    }

    fn registry_path(&self) -> PathBuf {
        self.root.join(REGISTRY_FILE)
    }

    fn write_registry(&self, registry: &CheckpointRegistry) -> Result<()> {
        util::write_json_atomic(&self.registry_path(), registry)
    }

    pub(crate) fn replace_registry(&mut self, registry: CheckpointRegistry) {
        self.registry = registry;
    }

    pub(crate) fn plan_restore(
        &self,
        target: &MemoryCheckpoint,
        new_branch: Option<&str>,
    ) -> Result<CheckpointRegistry> {
        let mut registry = self.registry.clone();
        match new_branch {
            None => {
                let branch = registry.branches.get_mut(&target.branch).ok_or_else(|| {
                    MemoryError::Corrupt(format!(
                        "检查点 {} 所属分支 `{}` 不在注册表中",
                        target.checkpoint_id, target.branch
                    ))
                })?;
                branch.head_checkpoint_id = Some(target.checkpoint_id.clone());
                registry.active_branch = target.branch.clone();
            }
            Some(name) => {
                let name = validate_branch_name(name)?;
                if registry.branches.contains_key(&name) {
                    return Err(MemoryError::InvalidInput(format!(
                        "分支 `{name}` 已存在；切换到已有分支请不指定 branch，只按目标所属分支恢复；创建新分支请换一个名称"
                    )));
                }
                registry.branches.insert(
                    name.clone(),
                    BranchRecord {
                        head_checkpoint_id: Some(target.checkpoint_id.clone()),
                        forked_from_checkpoint_id: Some(target.checkpoint_id.clone()),
                        created_at: util::now_timestamp(),
                    },
                );
                registry.active_branch = name;
            }
        }
        Ok(registry)
    }

    pub(crate) fn create(
        &mut self,
        workspace: &Path,
        name: &str,
        message: Option<&str>,
    ) -> Result<MemoryCheckpoint> {
        let name = name.trim();
        if name.is_empty() {
            return Err(MemoryError::InvalidInput(
                "检查点 name 必须为非空字符串".into(),
            ));
        }
        let message = message.map(str::trim).filter(|text| !text.is_empty());
        let active_branch = self.registry.active_branch.clone();
        if !self.registry.branches.contains_key(&active_branch) {
            return Err(MemoryError::Corrupt(format!(
                "活动分支 `{active_branch}` 不存在"
            )));
        }
        let max_sequence = self
            .checkpoints
            .values()
            .map(|manifest| manifest.checkpoint.sequence)
            .max()
            .unwrap_or(0);
        let mut sequence = self.registry.next_sequence.max(max_sequence + 1);
        let (checkpoint_id, temp_dir, final_dir) = loop {
            let id = format!("ckpt_{sequence:08}_{}", util::unique_hex(8));
            let temp = self.root.join(format!("{CREATING_PREFIX}{id}"));
            let final_dir = self.root.join(&id);
            if !self.checkpoints.contains_key(&id)
                && !final_dir.try_exists()?
                && !temp.try_exists()?
            {
                break (id, temp, final_dir);
            }
            sequence = sequence
                .checked_add(1)
                .ok_or_else(|| MemoryError::Corrupt("检查点序号已耗尽".into()))?;
        };
        let now = util::now_timestamp();
        let parent_checkpoint_id = self
            .registry
            .branches
            .get(&active_branch)
            .and_then(|branch| branch.head_checkpoint_id.clone())
            .filter(|head| self.checkpoints.contains_key(head));

        let result = (|| -> Result<(MemoryCheckpoint, CheckpointManifest)> {
            fs::create_dir_all(temp_dir.join(DATA_DIR))?;
            let files = copy_live_state(workspace, &temp_dir.join(DATA_DIR))?;
            let total_bytes = files.iter().map(|file| file.size).sum();
            let checkpoint = MemoryCheckpoint {
                checkpoint_id: checkpoint_id.clone(),
                name: name.to_string(),
                branch: active_branch.clone(),
                parent_checkpoint_id,
                sequence,
                created_at: now,
                message: message.map(str::to_string),
                file_count: files.len(),
                total_bytes,
            };
            let manifest = CheckpointManifest {
                format: CHECKPOINT_FORMAT.to_string(),
                version: CHECKPOINT_VERSION,
                checkpoint: checkpoint.clone(),
                files,
            };
            util::write_json_atomic(&temp_dir.join(MANIFEST_FILE), &manifest)?;
            fs::rename(&temp_dir, &final_dir)?;
            Ok((checkpoint, manifest))
        })();
        let (checkpoint, manifest) = match result {
            Ok(value) => value,
            Err(err) => {
                let _ = fs::remove_dir_all(&temp_dir);
                return Err(err);
            }
        };

        let mut registry = self.registry.clone();
        registry.next_sequence = sequence
            .checked_add(1)
            .ok_or_else(|| MemoryError::Corrupt("检查点序号已耗尽".into()))?;
        registry
            .branches
            .get_mut(&active_branch)
            .expect("活动分支已在创建前校验")
            .head_checkpoint_id = Some(checkpoint_id.clone());
        if let Err(err) = self.write_registry(&registry) {
            let _ = fs::remove_dir_all(&final_dir);
            return Err(err);
        }
        self.registry = registry;
        self.checkpoints.insert(checkpoint_id, manifest);
        Ok(checkpoint)
    }

    /// 只删除未被分支头或其它检查点父链引用的精确 ID。
    pub(crate) fn delete(&mut self, checkpoint_id: &str) -> Result<bool> {
        let id = checkpoint_id.trim();
        if !self.checkpoints.contains_key(id) {
            return Ok(false);
        }
        if self
            .registry
            .branches
            .values()
            .any(|branch| branch.head_checkpoint_id.as_deref() == Some(id))
        {
            return Err(MemoryError::InvalidInput(format!(
                "检查点 `{id}` 仍是某个分支的头，不能删除；先恢复 / 切换到其它检查点"
            )));
        }
        if self
            .checkpoints
            .values()
            .any(|manifest| manifest.checkpoint.parent_checkpoint_id.as_deref() == Some(id))
        {
            return Err(MemoryError::InvalidInput(format!(
                "检查点 `{id}` 仍是其它检查点的父节点，不能删除"
            )));
        }
        let path = self.root.join(id);
        match fs::remove_dir_all(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        self.checkpoints.remove(id);
        Ok(true)
    }

    pub(crate) fn reset_after_clear(&mut self) {
        self.checkpoints.clear();
        self.registry = Self::default_registry();
        let _ = fs::create_dir_all(&self.root);
    }

    pub(crate) fn write_planned_registry(&self, registry: &CheckpointRegistry) -> Result<()> {
        self.write_registry(registry)
    }
}

fn validate_branch_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(MemoryError::InvalidInput("branch 必须为非空字符串".into()));
    }
    Ok(name.to_string())
}

/// 将一个工作区的全部业务数据复制进检查点 data 目录，返回按路径排序的文件摘要。
fn copy_live_state(workspace: &Path, destination: &Path) -> Result<Vec<CheckpointFile>> {
    let mut files = Vec::new();
    fs::create_dir_all(destination)?;
    for target in MEMORY_DATA_TARGETS {
        let source = workspace.join(target);
        match fs::symlink_metadata(&source) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(MemoryError::Corrupt(format!(
                        "{} 是符号链接；拒绝复制到全量记忆检查点",
                        source.display()
                    )));
                }
                copy_path(
                    &source,
                    &destination.join(target),
                    Path::new(target),
                    &mut files,
                )?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn copy_path(
    source: &Path,
    destination: &Path,
    relative: &Path,
    files: &mut Vec<CheckpointFile>,
) -> Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        return Err(MemoryError::Corrupt(format!(
            "{} 是符号链接；拒绝复制到全量记忆检查点",
            source.display()
        )));
    }
    if metadata.is_dir() {
        fs::create_dir_all(destination)?;
        let mut entries: Vec<_> = fs::read_dir(source)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let child_relative = relative.join(entry.file_name());
            copy_path(
                &entry.path(),
                &destination.join(entry.file_name()),
                &child_relative,
                files,
            )?;
        }
        return Ok(());
    }
    if !metadata.is_file() {
        return Err(MemoryError::Corrupt(format!(
            "{} 不是普通文件或目录，不能写入全量记忆检查点",
            source.display()
        )));
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = fs::read(source)?;
    util::write_atomic(destination, &bytes)?;
    let relative_text = relative
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/");
    let (path_bytes, path_wide) = encoded_manifest_path(relative);
    files.push(CheckpointFile {
        path: relative_text,
        path_bytes,
        path_wide,
        size: bytes.len() as u64,
        sha256: util::sha256_hex(&bytes),
    });
    Ok(())
}

fn checked_relative_os_path(path: &Path) -> Option<PathBuf> {
    if path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            _ => return None,
        }
    }
    if MEMORY_DATA_TARGETS.iter().any(|target| {
        let target = Path::new(target);
        normalized == target || normalized.starts_with(target)
    }) {
        Some(normalized)
    } else {
        None
    }
}

/// 仅在路径没有合法 Unicode 表示时保存原生编码：Unix 用字节，Windows 用 UTF-16 code units。
/// 正常 UTF-8 路径仍只写旧 `path` 字段，已有 v0.7 manifest 完全兼容。
fn encoded_manifest_path(path: &Path) -> (Option<Vec<u8>>, Option<Vec<u16>>) {
    if path.to_str().is_some() {
        return (None, None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        (Some(path.as_os_str().as_bytes().to_vec()), None)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        (None, Some(path.as_os_str().encode_wide().collect()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        (None, None)
    }
}

fn manifest_file_relative(file: &CheckpointFile) -> Option<PathBuf> {
    let decoded = match (&file.path_bytes, &file.path_wide) {
        (Some(bytes), None) => decode_unix_path(bytes),
        (None, Some(wide)) => decode_windows_path(wide),
        (None, None) => Some(PathBuf::from(&file.path)),
        (Some(_), Some(_)) => None,
    }?;
    checked_relative_os_path(&decoded)
}

#[cfg(unix)]
fn decode_unix_path(bytes: &[u8]) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;
    Some(PathBuf::from(OsString::from_vec(bytes.to_vec())))
}

#[cfg(not(unix))]
fn decode_unix_path(_bytes: &[u8]) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn decode_windows_path(wide: &[u16]) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt as _;
    Some(PathBuf::from(OsString::from_wide(wide)))
}

#[cfg(not(windows))]
fn decode_windows_path(_wide: &[u16]) -> Option<PathBuf> {
    None
}

fn remove_path(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RestoreTxState {
    Preparing,
    Committed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RestoreTxManifest {
    format: String,
    version: u32,
    state: RestoreTxState,
    checkpoint_id: String,
    had_original: Vec<bool>,
    had_registry_file: bool,
}

pub(crate) struct RestoreTransaction {
    tx_dir: PathBuf,
    manifest_path: PathBuf,
    manifest: RestoreTxManifest,
    rollback_failed: bool,
}

impl RestoreTransaction {
    fn prepare(
        workspace: &Path,
        checkpoint_id: &str,
        files: &[CheckpointFile],
        source_data: &Path,
    ) -> Result<Self> {
        let root = workspace.join(RESTORE_TX_ROOT);
        fs::create_dir_all(&root)?;
        let tx_dir = root.join(util::unique_hex(16));
        fs::create_dir_all(tx_dir.join("backup"))?;
        fs::create_dir_all(tx_dir.join("incoming"))?;
        let result = (|| -> Result<Self> {
            let mut had_original = Vec::with_capacity(MEMORY_DATA_TARGETS.len());
            for target in MEMORY_DATA_TARGETS {
                let path = workspace.join(target);
                match fs::symlink_metadata(&path) {
                    Ok(_) => had_original.push(true),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => had_original.push(false),
                    Err(err) => return Err(err.into()),
                }
            }
            let registry_path = workspace.join(CHECKPOINTS_DIR).join(REGISTRY_FILE);
            let had_registry_file = match fs::symlink_metadata(&registry_path) {
                Ok(metadata) if metadata.is_file() => {
                    let bytes = fs::read(&registry_path)?;
                    // 回滚会用这份原始字节覆盖正式注册表；必须像其它原子状态一样
                    // fsync，不能只用 fs::copy 留在页缓存里等待掉电丢失。
                    util::write_atomic(&tx_dir.join(REGISTRY_BACKUP), &bytes)?;
                    true
                }
                Ok(_) => {
                    return Err(MemoryError::Corrupt(format!(
                        "{} 不是普通文件",
                        registry_path.display()
                    )))
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => false,
                Err(err) => return Err(err.into()),
            };
            let manifest = RestoreTxManifest {
                format: RESTORE_TX_FORMAT.to_string(),
                version: RESTORE_TX_VERSION,
                state: RestoreTxState::Preparing,
                checkpoint_id: checkpoint_id.to_string(),
                had_original,
                had_registry_file,
            };
            let manifest_path = tx_dir.join("manifest.json");
            util::write_json_atomic(&manifest_path, &manifest)?;
            let incoming = tx_dir.join("incoming");
            let mut seen = HashSet::new();
            for file in files {
                let relative = manifest_file_relative(file).ok_or_else(|| {
                    MemoryError::Corrupt(format!("检查点含非法相对路径 `{}`", file.path))
                })?;
                if !seen.insert(relative.clone()) {
                    return Err(MemoryError::Corrupt(format!(
                        "检查点含重复文件路径 `{}`",
                        file.path
                    )));
                }
                let source = source_data.join(&relative);
                let bytes = fs::read(&source).map_err(|err| {
                    MemoryError::Corrupt(format!("读取检查点文件 {} 失败: {err}", source.display()))
                })?;
                if bytes.len() as u64 != file.size || util::sha256_hex(&bytes) != file.sha256 {
                    return Err(MemoryError::Corrupt(format!(
                        "检查点文件 {} 的大小或 SHA-256 不匹配，拒绝恢复",
                        source.display()
                    )));
                }
                let destination = incoming.join(&relative);
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                }
                util::write_atomic(&destination, &bytes)?;
            }
            Ok(Self {
                tx_dir: tx_dir.clone(),
                manifest_path,
                manifest,
                rollback_failed: false,
            })
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&tx_dir);
            let _ = fs::remove_dir(&root);
        }
        result
    }

    /// 移动当前数据到备份，再安装已校验的 incoming；任一步失败会立即回滚并清理。
    fn install(&mut self, workspace: &Path) -> Result<()> {
        let backup = self.tx_dir.join("backup");
        for (index, target) in MEMORY_DATA_TARGETS.iter().enumerate() {
            if !self.manifest.had_original[index] {
                continue;
            }
            let source = workspace.join(target);
            let destination = backup.join(format!("b{index}"));
            if let Err(err) = fs::rename(&source, &destination) {
                return self.fail_after_rollback(workspace, err.into());
            }
        }
        let incoming = self.tx_dir.join("incoming");
        for target in MEMORY_DATA_TARGETS {
            let source = incoming.join(target);
            match fs::symlink_metadata(&source) {
                Ok(_) => {
                    let destination = workspace.join(target);
                    if let Some(parent) = destination.parent() {
                        if let Err(err) = fs::create_dir_all(parent) {
                            return self.fail_after_rollback(workspace, err.into());
                        }
                    }
                    if let Err(err) = fs::rename(&source, &destination) {
                        return self.fail_after_rollback(workspace, err.into());
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return self.fail_after_rollback(workspace, err.into()),
            }
        }
        Ok(())
    }

    fn fail_after_rollback(&mut self, workspace: &Path, primary: MemoryError) -> Result<()> {
        let message = format!("安装恢复状态失败：{primary}");
        match self.rollback(workspace) {
            Ok(()) => Err(MemoryError::Io(io::Error::other(message))),
            Err(err) => Err(MemoryError::Io(io::Error::other(format!(
                "{message}；回滚也失败：{err}"
            )))),
        }
    }

    fn rollback(&mut self, workspace: &Path) -> Result<()> {
        let result = rollback_tx_dir(workspace, &self.tx_dir, &self.manifest);
        self.rollback_failed = result.is_err();
        result
    }

    fn commit(&mut self) -> Result<()> {
        self.manifest.state = RestoreTxState::Committed;
        util::write_json_atomic(&self.manifest_path, &self.manifest)
    }

    fn cleanup(&self) {
        let _ = fs::remove_dir_all(&self.tx_dir);
        let _ = fs::remove_dir(workspace_tx_root(&self.tx_dir));
    }

    /// 只以实际回滚结果为准；事务目录清理失败不改变“数据已经恢复”的事实。
    pub(crate) fn rollback_failed(&self) -> bool {
        self.rollback_failed
    }
}

fn workspace_tx_root(tx_dir: &Path) -> PathBuf {
    tx_dir
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .to_path_buf()
}

fn rollback_tx_dir(workspace: &Path, tx_dir: &Path, manifest: &RestoreTxManifest) -> Result<()> {
    let mut first_error: Option<io::Error> = None;
    let backup = tx_dir.join("backup");
    for (index, target) in MEMORY_DATA_TARGETS.iter().enumerate() {
        let live = workspace.join(target);
        let saved = backup.join(format!("b{index}"));
        let result = if manifest.had_original[index] {
            match fs::symlink_metadata(&saved) {
                Ok(_) => remove_path(&live).and_then(|()| {
                    if let Some(parent) = live.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::rename(&saved, &live)
                }),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            }
        } else {
            remove_path(&live)
        };
        if let Err(err) = result {
            if first_error.is_none() {
                first_error = Some(err);
            }
        }
    }

    let registry_path = workspace.join(CHECKPOINTS_DIR).join(REGISTRY_FILE);
    let registry_result = if manifest.had_registry_file {
        let saved = tx_dir.join(REGISTRY_BACKUP);
        match fs::read(&saved) {
            Ok(bytes) => {
                let valid = serde_json::from_slice::<CheckpointRegistry>(&bytes)
                    .map_err(|err| err.to_string())
                    .and_then(|registry| {
                        validate_registry(&registry, &saved).map_err(|err| err.to_string())
                    });
                match valid {
                    Ok(()) => util::write_atomic(&registry_path, &bytes).map_err(|err| match err {
                        MemoryError::Io(io) => io,
                        other => io::Error::other(other.to_string()),
                    }),
                    Err(reason) => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("registry 回滚备份已损坏，拒绝覆盖正式注册表：{reason}"),
                    )),
                }
            }
            Err(err) => Err(err),
        }
    } else {
        match fs::remove_file(&registry_path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    };
    if let Err(err) = registry_result {
        if first_error.is_none() {
            first_error = Some(err);
        }
    }
    if let Some(err) = first_error {
        return Err(MemoryError::Io(err));
    }
    // 数据与 registry 已恢复，但若事务目录没删干净，下一次 open 仍会看到
    // Preparing 事务并可能删掉之后的新写入。把清理失败作为回滚失败交给
    // 调用方隔离实例，是保守且不会丢数据的处理。
    match fs::remove_dir_all(tx_dir) {
        Ok(()) => {
            let _ = fs::remove_dir(workspace.join(RESTORE_TX_ROOT));
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(MemoryError::Io(err)),
    }
}

/// 打开 workspace 前恢复中断的全量恢复事务：已提交保留新状态；未提交则恢复旧状态与旧注册表。
pub(crate) fn recover_restore_transactions(workspace: &Path) -> Result<()> {
    let root = workspace.join(RESTORE_TX_ROOT);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    let mut dirs = Vec::new();
    for entry in entries {
        let entry = entry?;
        // 对事务目录类型查询失败必须拒绝 open，不能像 Path::is_dir() 那样
        // 把权限 / 共享冲突误当成非目录并留下延迟回滚的 Preparing 事务。
        if entry.file_type()?.is_dir() {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    for tx_dir in dirs {
        let manifest_path = tx_dir.join("manifest.json");
        let bytes = match fs::read(&manifest_path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                match fs::remove_dir_all(&tx_dir) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
                continue;
            }
            Err(err) => return Err(err.into()),
        };
        let manifest: RestoreTxManifest = serde_json::from_slice(&bytes).map_err(|err| {
            MemoryError::Corrupt(format!(
                "解析恢复事务 {} 失败: {err}",
                manifest_path.display()
            ))
        })?;
        if manifest.format != RESTORE_TX_FORMAT
            || manifest.version != RESTORE_TX_VERSION
            || manifest.had_original.len() != MEMORY_DATA_TARGETS.len()
        {
            return Err(MemoryError::Corrupt(format!(
                "{} 不是受支持的全量恢复事务",
                manifest_path.display()
            )));
        }
        match manifest.state {
            RestoreTxState::Preparing => rollback_tx_dir(workspace, &tx_dir, &manifest)?,
            RestoreTxState::Committed => match fs::remove_dir_all(&tx_dir) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            },
        }
    }
    let _ = fs::remove_dir(&root);
    Ok(())
}

/// 供 `restore_memory_checkpoint` 使用的恢复事务入口。
pub(crate) fn prepare_restore_transaction(
    workspace: &Path,
    checkpoint_id: &str,
    manifest: &CheckpointManifest,
) -> Result<RestoreTransaction> {
    let source_data = workspace
        .join(CHECKPOINTS_DIR)
        .join(checkpoint_id)
        .join(DATA_DIR);
    RestoreTransaction::prepare(workspace, checkpoint_id, &manifest.files, &source_data)
}

impl RestoreTransaction {
    pub(crate) fn install_restored_state(&mut self, workspace: &Path) -> Result<()> {
        self.install(workspace)
    }

    pub(crate) fn mark_committed(&mut self) -> Result<()> {
        self.commit()
    }

    pub(crate) fn rollback_restored_state(&mut self, workspace: &Path) -> Result<()> {
        self.rollback(workspace)
    }

    pub(crate) fn cleanup_after_commit(&self) {
        self.cleanup();
    }
}

/// 只读诊断检查点注册表、manifest 与文件摘要；返回（读取文件数，问题列表）。
pub(crate) fn diagnose(root: &Path) -> (usize, Vec<(PathBuf, String)>) {
    let base = root.join(CHECKPOINTS_DIR);
    let metadata = match fs::symlink_metadata(&base) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return (0, Vec::new()),
        Err(err) => return (0, vec![(base, format!("无法访问 checkpoints 路径: {err}"))]),
    };
    let mut issues = Vec::new();
    let mut checked = 0usize;
    if !metadata.is_dir() {
        issues.push((base, "checkpoints 路径不是目录".to_string()));
        return (0, issues);
    }
    let entries = match fs::read_dir(&base) {
        Ok(entries) => entries,
        Err(err) => {
            issues.push((base, format!("无法读取 checkpoints 目录: {err}")));
            return (0, issues);
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                issues.push((base.clone(), format!("读取检查点目录项失败: {err}")));
                continue;
            }
        };
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == REGISTRY_FILE {
            checked += 1;
            match fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<CheckpointRegistry>(&bytes).ok())
            {
                Some(registry)
                    if registry.format == REGISTRY_FORMAT
                        && registry.version == REGISTRY_VERSION
                        && registry.branches.contains_key(&registry.active_branch) =>
                {
                    for branch in registry.branches.values() {
                        if let Some(head) = &branch.head_checkpoint_id {
                            if !base.join(head).join(MANIFEST_FILE).is_file() {
                                issues.push((
                                    path.clone(),
                                    format!("分支头 `{head}` 的检查点不存在"),
                                ));
                            }
                        }
                    }
                }
                _ => issues.push((path, "无法解析或校验检查点分支注册表".to_string())),
            }
            continue;
        }
        if name.starts_with(CREATING_PREFIX) {
            issues.push((path, "未完成的检查点临时目录".to_string()));
            continue;
        }
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let manifest_path = path.join(MANIFEST_FILE);
        checked += 1;
        let manifest = match fs::read(&manifest_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CheckpointManifest>(&bytes).ok())
        {
            Some(manifest) => manifest,
            None => {
                issues.push((manifest_path, "无法解析检查点 manifest".to_string()));
                continue;
            }
        };
        if manifest.format != CHECKPOINT_FORMAT
            || manifest.version != CHECKPOINT_VERSION
            || manifest.checkpoint.checkpoint_id != name
        {
            issues.push((
                manifest_path,
                "检查点 manifest 标识或版本不匹配".to_string(),
            ));
            continue;
        }
        let data = path.join(DATA_DIR);
        for file in manifest.files {
            let safe_path = manifest_file_relative(&file).map(|relative| data.join(relative));
            let Some(file_path) = safe_path else {
                issues.push((
                    manifest_path.clone(),
                    format!("非法文件路径 `{}`", file.path),
                ));
                continue;
            };
            checked += 1;
            match fs::read(&file_path) {
                Ok(bytes)
                    if bytes.len() as u64 == file.size
                        && util::sha256_hex(&bytes) == file.sha256 => {}
                Ok(_) => issues.push((file_path, "检查点文件大小或 SHA-256 不匹配".to_string())),
                Err(err) => issues.push((file_path, format!("无法读取检查点文件: {err}"))),
            }
        }
    }
    (checked, issues)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(root: &Path, relative: &str, bytes: &[u8]) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn prepared_restore(
        workspace: &Path,
    ) -> (MemoryCheckpoint, CheckpointManifest, RestoreTransaction) {
        write_file(workspace, "staging/live.jsonl", b"old staged\n");
        write_file(workspace, "knowledge/k1.json", b"old knowledge");
        write_file(workspace, "context_state.json", b"old context");
        let mut store = MemoryCheckpointStore::new(workspace).unwrap();
        let checkpoint = store.create(workspace, "base", None).unwrap();
        let manifest = store.manifest(&checkpoint.checkpoint_id).unwrap().clone();

        write_file(workspace, "staging/live.jsonl", b"new staged\n");
        write_file(workspace, "knowledge/k1.json", b"new knowledge");
        write_file(workspace, "context_state.json", b"new context");
        let mut transaction =
            prepare_restore_transaction(workspace, &checkpoint.checkpoint_id, &manifest).unwrap();
        transaction.install_restored_state(workspace).unwrap();
        assert_eq!(
            fs::read(workspace.join("staging/live.jsonl")).unwrap(),
            b"old staged\n"
        );
        (checkpoint, manifest, transaction)
    }

    #[test]
    fn interrupted_preparing_restore_rolls_back_live_data_and_registry() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path();
        let (checkpoint, _manifest, transaction) = prepared_restore(workspace);
        let store = MemoryCheckpointStore::new(workspace).unwrap();
        let planned = store.plan_restore(&checkpoint, Some("what-if")).unwrap();
        store.write_planned_registry(&planned).unwrap();
        assert_eq!(
            MemoryCheckpointStore::new(workspace)
                .unwrap()
                .active_branch(),
            "what-if"
        );
        // 模拟在提交标记之前崩溃：内存对象直接丢弃，不调用 commit / cleanup。
        drop(transaction);
        recover_restore_transactions(workspace).unwrap();

        assert_eq!(
            fs::read(workspace.join("staging/live.jsonl")).unwrap(),
            b"new staged\n"
        );
        assert_eq!(
            fs::read(workspace.join("knowledge/k1.json")).unwrap(),
            b"new knowledge"
        );
        assert_eq!(
            fs::read(workspace.join("context_state.json")).unwrap(),
            b"new context"
        );
        let store = MemoryCheckpointStore::new(workspace).unwrap();
        assert_eq!(store.active_branch(), "main");
        assert!(!store
            .branches()
            .iter()
            .any(|branch| branch.name == "what-if"));
        assert_eq!(store.len(), 1);
        assert!(!workspace.join(RESTORE_TX_ROOT).exists());
    }

    #[test]
    fn committed_restore_survives_reopen_and_cleans_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path();
        let (checkpoint, _manifest, mut transaction) = prepared_restore(workspace);
        let store = MemoryCheckpointStore::new(workspace).unwrap();
        let planned = store.plan_restore(&checkpoint, Some("what-if")).unwrap();
        store.write_planned_registry(&planned).unwrap();
        transaction.mark_committed().unwrap();
        drop(transaction);
        recover_restore_transactions(workspace).unwrap();

        assert_eq!(
            fs::read(workspace.join("staging/live.jsonl")).unwrap(),
            b"old staged\n"
        );
        assert_eq!(
            fs::read(workspace.join("knowledge/k1.json")).unwrap(),
            b"old knowledge"
        );
        let store = MemoryCheckpointStore::new(workspace).unwrap();
        assert_eq!(store.active_branch(), "what-if");
        let branch = store
            .branches()
            .into_iter()
            .find(|branch| branch.name == "what-if")
            .unwrap();
        assert_eq!(
            branch.head_checkpoint_id.as_deref(),
            Some(checkpoint.checkpoint_id.as_str())
        );
        assert_eq!(store.len(), 1);
        assert!(!workspace.join(RESTORE_TX_ROOT).exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn manifest_roundtrips_non_utf8_relative_paths_losslessly() {
        #[cfg(unix)]
        let leaf = {
            use std::ffi::OsString;
            use std::os::unix::ffi::OsStringExt as _;
            OsString::from_vec(vec![b'b', b'a', b'd', b'_', 0xff])
        };
        #[cfg(windows)]
        let leaf = {
            use std::ffi::OsString;
            use std::os::windows::ffi::OsStringExt as _;
            OsString::from_wide(&[0x0062, 0x0061, 0x0064, 0x005f, 0xD800])
        };
        let relative = Path::new("snapshots").join(leaf);
        assert!(relative.to_str().is_none());
        let dir = tempfile::tempdir().unwrap();
        let full = dir.path().join(&relative);
        write_file(dir.path(), "snapshots/placeholder.json", b"{}");
        fs::write(&full, b"non-utf8-payload").unwrap();
        let mut store = MemoryCheckpointStore::new(dir.path()).unwrap();
        let checkpoint = store.create(dir.path(), "non-utf8", None).unwrap();
        let manifest = store.manifest(&checkpoint.checkpoint_id).unwrap();
        let file = manifest
            .files
            .iter()
            .find(|file| file.path_bytes.is_some() || file.path_wide.is_some())
            .expect("non-UTF8 path must carry native encoding");
        assert_eq!(manifest_file_relative(file), Some(relative.clone()));
        let data = dir
            .path()
            .join("checkpoints")
            .join(&checkpoint.checkpoint_id)
            .join("data");
        assert_eq!(
            fs::read(data.join(manifest_file_relative(file).unwrap())).unwrap(),
            b"non-utf8-payload"
        );
        let manifest_for_restore = manifest.clone();
        drop(store);
        // 不只验证 manifest 能解码：走真实恢复事务安装回 live，再核对原文件名与字节。
        let mut transaction = prepare_restore_transaction(
            dir.path(),
            &checkpoint.checkpoint_id,
            &manifest_for_restore,
        )
        .unwrap();
        transaction.install_restored_state(dir.path()).unwrap();
        transaction.mark_committed().unwrap();
        transaction.cleanup_after_commit();
        assert_eq!(
            fs::read(dir.path().join(&relative)).unwrap(),
            b"non-utf8-payload"
        );
        drop(dir);
    }
}
