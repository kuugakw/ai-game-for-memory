//! 工作区独占锁。
//!
//! 同一个 workspace 只允许一个写者。`MemoryHub` 打开时取得操作系统级
//! 文件锁并持有到实例被 drop；第二个实例（同进程或跨进程）会得到
//! [`MemoryError::Locked`]。进程崩溃时由操作系统自动释放。

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use fs4::{FileExt, TryLockError};

use crate::error::{MemoryError, Result};

/// 持有 workspace 独占锁的守卫对象。
#[derive(Debug)]
pub(crate) struct WorkspaceLock {
    file: File,
    path: PathBuf,
}

/// 只读诊断对 workspace 锁的探测结果。
pub(crate) enum DiagnosticLock {
    /// 已取得共享锁；存活期间新写者不能打开 workspace。
    Acquired(File),
    /// 锁文件不存在：尚无人初始化 / 打开过这个 workspace，也没有活跃写者。
    NoLockFile,
    /// 已有写者持有独占锁。
    WriterActive,
}

/// 尝试为只读诊断取得共享锁；不创建锁文件，也不修改文件内容。
pub(crate) fn try_shared_for_diagnostics(workspace: &Path) -> Result<DiagnosticLock> {
    let path = workspace.join(".agfm.lock");
    // 共享锁只探测写者，不需要写权限；只读目录 / 只读锁文件也应可诊断。
    let file = match OpenOptions::new().read(true).open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DiagnosticLock::NoLockFile);
        }
        Err(err) => return Err(err.into()),
    };
    match FileExt::try_lock_shared(&file) {
        Ok(()) => Ok(DiagnosticLock::Acquired(file)),
        Err(TryLockError::WouldBlock) => Ok(DiagnosticLock::WriterActive),
        Err(TryLockError::Error(err)) => Err(err.into()),
    }
}

impl WorkspaceLock {
    /// 尝试获取 `<workspace>/.agfm.lock` 的独占锁。
    pub fn acquire(workspace: &Path) -> Result<Self> {
        fs::create_dir_all(workspace)?;
        let path = workspace.join(".agfm.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)?;
        match FileExt::try_lock(&file) {
            Ok(()) => Ok(Self { file, path }),
            Err(TryLockError::WouldBlock) => Err(MemoryError::Locked(workspace.to_path_buf())),
            Err(TryLockError::Error(err)) => Err(err.into()),
        }
    }
}

impl Drop for WorkspaceLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
        // 锁文件本身保留：删除它会引入“两个进程各自创建新 inode 并都拿到锁”的竞态。
        let _ = &self.path;
    }
}
