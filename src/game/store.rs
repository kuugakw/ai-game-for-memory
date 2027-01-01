//! `game/state.json` 的状态仓库：拥有当前状态、路径、兼容预算与一次性恢复报告。
//!
//! Hub 隔离门仍由 `GameMemory` 在调用前检查；本模块只负责游戏状态本身的预算、序列化与
//! 原子落盘。它不拥有 Hub 锁或 checkpoint，也不把两个文件变成一个事务。

use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::Path;

use super::*;

pub struct GameStateStore {
    pub(super) state: GameStateFile,
    pub(super) state_path: PathBuf,
    pub(super) recovery_report: Option<GameLoadReport>,
    /// 最近一次自动完成的中断维护报告；只存在内存，取出后清空。
    pub(super) maintenance_recovery_report: Option<MaintenanceReport>,
    /// 当前实例允许写出的状态上限。默认是 [`MAX_GAME_STATE_BYTES`]；为兼容
    /// v0.7 已合法写出的超大状态，打开时只会抬到该旧文件的实际大小，之后不得再增长。
    pub(super) state_write_limit: usize,
    /// 当前实例允许的 pending 条目上限；同样允许旧文件保持原有规模并逐步缩小。
    pub(super) pending_mutation_limit: usize,
    /// 复用的 pretty JSON 缓冲区。保留容量但不保留已写内容，避免每次整状态写盘都重新
    /// 分配并扩容；它不参与相等性、序列化或持久化状态。
    encode_buffer: Vec<u8>,
}

impl GameStateStore {
    /// 在工作区下打开或建立 `game/state.json`；返回仓库以及是否必须写回当前版本。
    pub(super) fn open(workspace: &Path) -> Result<(Self, bool)> {
        let dir = workspace.join("game");
        fs::create_dir_all(&dir)?;
        let state_path = dir.join("state.json");
        let (state, original_version) = match util::read_json_file::<GameStateFile>(&state_path)? {
            Some(mut state) => {
                validate_state(&state)?;
                let original_version = state.version;
                state.version = GAME_VERSION;
                (state, Some(original_version))
            }
            None => (GameStateFile::new(), None),
        };
        let encoded = Self::encode_state(&state)?;
        let state_write_limit = encoded.len().max(MAX_GAME_STATE_BYTES);
        let pending_mutation_limit = pending_mutation_count(&state).max(MAX_PENDING_GAME_MUTATIONS);
        Ok((
            Self {
                state,
                state_path,
                recovery_report: None,
                maintenance_recovery_report: None,
                state_write_limit,
                pending_mutation_limit,
                encode_buffer: encoded,
            },
            original_version != Some(GAME_VERSION),
        ))
    }

    pub(super) fn encode_state(state: &GameStateFile) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        Self::encode_state_into(state, &mut bytes)?;
        Ok(bytes)
    }

    fn encode_state_into(state: &GameStateFile, bytes: &mut Vec<u8>) -> Result<()> {
        bytes.clear();
        serde_json::to_writer_pretty(&mut *bytes, state)?;
        bytes.push(b'\n');
        Ok(())
    }

    /// 写状态并执行本实例预算。默认预算即公开常量；旧版已超限文件仅获准保持 / 缩小，
    /// 不允许继续增长，因此不会在 open 后失去 discard / commit 的自救路径。
    pub(super) fn write_state(&mut self, state: &GameStateFile) -> Result<()> {
        self.ensure_maintenance_transition_allowed(state)?;
        if self.state.pending_host_apply.is_some() && state.pending_host_apply.is_some() {
            return Err(MemoryError::InvalidInput(
                "原子存档包的宿主负载尚未确认应用；请先完成宿主恢复并调用 acknowledge_host_applied"
                    .into(),
            ));
        }
        let mutations = pending_mutation_count(state);
        if mutations > self.pending_mutation_limit {
            return Err(MemoryError::InvalidInput(format!(
                "未提交回合的变化条目数 {mutations} 超过上限 {}；请先 commit_turn / discard_turn 后拆分回合",
                self.pending_mutation_limit
            )));
        }
        Self::encode_state_into(state, &mut self.encode_buffer)?;
        let encoded_len = self.encode_buffer.len();
        if encoded_len > self.state_write_limit {
            return Err(MemoryError::InvalidInput(format!(
                "游戏状态大小 {} 字节超过上限 {} 字节；请缩减单条正文 / 集合或拆分存档",
                encoded_len, self.state_write_limit
            )));
        }
        let written = util::write_atomic(&self.state_path, &self.encode_buffer);
        self.encode_buffer.clear();
        written?;
        // 每次成功写回后按实际状态收紧；旧超限文件只能逐步缩小，不能先减后增，
        // 也不能在 commit / discard 后继续使用旧的大额度。
        self.state_write_limit = encoded_len.max(MAX_GAME_STATE_BYTES);
        self.pending_mutation_limit = mutations.max(MAX_PENDING_GAME_MUTATIONS);
        Ok(())
    }

    /// 原地持久化当前状态，供 `commit_started` 这种可逆的小标记使用。
    /// 成功前不改写除序列化缓冲区外的任何内存；调用方在失败时只回退该标记。
    pub(super) fn write_current_state(&mut self) -> Result<()> {
        self.ensure_maintenance_transition_allowed(&self.state)?;
        if self.state.pending_host_apply.is_some() {
            return Err(MemoryError::InvalidInput(
                "原子存档包的宿主负载尚未确认应用；请先完成宿主恢复并调用 acknowledge_host_applied"
                    .into(),
            ));
        }
        let mutations = pending_mutation_count(&self.state);
        if mutations > self.pending_mutation_limit {
            return Err(MemoryError::InvalidInput(format!(
                "未提交回合的变化条目数 {mutations} 超过上限 {}；请先 commit_turn / discard_turn 后拆分回合",
                self.pending_mutation_limit
            )));
        }
        let result = (|| {
            Self::encode_state_into(&self.state, &mut self.encode_buffer)?;
            let encoded_len = self.encode_buffer.len();
            if encoded_len > self.state_write_limit {
                return Err(MemoryError::InvalidInput(format!(
                    "游戏状态大小 {} 字节超过上限 {} 字节；请缩减单条正文 / 集合或拆分存档",
                    encoded_len, self.state_write_limit
                )));
            }
            util::write_atomic(&self.state_path, &self.encode_buffer)?;
            Ok((encoded_len, mutations))
        })();
        self.encode_buffer.clear();
        let (encoded_len, mutations) = result?;
        self.state_write_limit = encoded_len.max(MAX_GAME_STATE_BYTES);
        self.pending_mutation_limit = mutations.max(MAX_PENDING_GAME_MUTATIONS);
        Ok(())
    }

    /// 仅用于首次创建、旧 GAME_VERSION 升级与中断恢复收尾：这些写不增长新的用户输入，
    /// 必须能在新预算之外完成，否则旧 workspace 会卡在无法 open 的状态。
    pub(super) fn write_state_unchecked(&self, state: &GameStateFile) -> Result<()> {
        self.ensure_maintenance_transition_allowed(state)?;
        util::write_atomic(&self.state_path, &Self::encode_state(state)?)
    }

    fn ensure_maintenance_transition_allowed(&self, state: &GameStateFile) -> Result<()> {
        if self.state.pending_maintenance.is_some() && state.pending_maintenance.is_some() {
            return Err(MemoryError::InvalidInput(
                "存在未完成的维护恢复；请重试 maintain 或重新打开 GameMemory，不能继续写入旧快照"
                    .into(),
            ));
        }
        Ok(())
    }

    /// 中断恢复可能恢复到比原 state.json 更大的既有快照；以实际恢复结果重新设定上限。
    pub(super) fn refresh_limits_after_recovery(&mut self) -> Result<()> {
        Self::encode_state_into(&self.state, &mut self.encode_buffer)?;
        self.state_write_limit = self.encode_buffer.len().max(MAX_GAME_STATE_BYTES);
        self.encode_buffer.clear();
        self.pending_mutation_limit = MAX_PENDING_GAME_MUTATIONS;
        Ok(())
    }
}

impl Deref for GameMemory {
    type Target = GameStateStore;

    fn deref(&self) -> &Self::Target {
        &self.store
    }
}

impl DerefMut for GameMemory {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.store
    }
}
