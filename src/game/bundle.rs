//! 可选的自包含存档包：把宿主状态作为不透明字节与 GameMemory 快照原子发布。
//!
//! 负载不打进 `game/state.json`，而是先内容寻址写盘并 fsync；存档槽随后用一次
//! 原子状态替换提交。因此可见的保存槽永远同时引用完整记忆与非空（可为零字节）
//! 宿主负载；在指针提交前退出只会留下下次 open 可回收的孤儿文件。

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use crate::error::{MemoryError, Result};
use crate::util;

use super::{GameBundleLoadReport, GameMemory, GameSaveReport, HostStateRef};

const HOST_PAYLOAD_DIR: &str = "host_payloads";
const HOST_PAYLOAD_SUFFIX: &str = ".bin";
const SHA256_HEX_LEN: usize = 64;

pub(super) fn is_managed_digest(digest: &str) -> bool {
    digest.len() == SHA256_HEX_LEN
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_atomic_temp_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(".agfm-tmp-") else {
        return false;
    };
    let Some((pid, counter)) = rest.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && !counter.is_empty()
        && pid.bytes().all(|byte| byte.is_ascii_digit())
        && counter.bytes().all(|byte| byte.is_ascii_digit())
}

impl GameMemory {
    fn host_payload_dir(&self) -> PathBuf {
        self.workspace().join("game").join(HOST_PAYLOAD_DIR)
    }

    fn host_payload_path(&self, digest: &str) -> PathBuf {
        self.host_payload_dir()
            .join(format!("{digest}{HOST_PAYLOAD_SUFFIX}"))
    }

    /// 读取某个托管宿主状态引用的原始字节；不是 `save_game_bundle` 槽的引用返回 `None`。
    ///
    /// 是否托管由保存槽的私有来源标记决定，不靠 `digest` 的格式猜测，所以旧
    /// `save_game_with_host_state` 即使使用 64 位 SHA-256 摘要也不会被误认。当前任一
    /// 托管槽引用的负载缺失或内容与摘要不符时返回 `Corrupt`；已被后续普通保存覆盖、
    /// 不再引用的旧引用返回 `None`。
    pub fn host_payload(&self, reference: &HostStateRef) -> Result<Option<Vec<u8>>> {
        let Some(digest) = reference.digest.as_deref() else {
            return Ok(None);
        };
        let managed = self
            .state
            .saves
            .values()
            .any(|slot| slot.host_payload_digest.as_deref() == Some(digest));
        if !managed {
            return Ok(None);
        }
        let path = self.host_payload_path(digest);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(MemoryError::Corrupt(format!(
                    "已登记的托管宿主负载 {} 缺失",
                    path.display()
                )))
            }
            Err(err) => return Err(err.into()),
        };
        if util::sha256_hex(&bytes) != digest {
            return Err(MemoryError::Corrupt(format!(
                "托管宿主负载 {} 的内容与 SHA-256 不一致",
                path.display()
            )));
        }
        Ok(Some(bytes))
    }

    /// 记忆已读档、等待宿主应用并确认的负载引用；没有待确认项时为 `None`。
    ///
    /// `load_game_bundle` 成功或中断读档在 `open` 中恢复完成后设置，直到
    /// [`Self::acknowledge_host_applied`] 成功才清除。存在待确认项时，其他会改变游戏
    /// 状态 / 存档 / 回合的 API 返回 `InvalidInput`，防止宿主和记忆各自前进到不同版本。
    pub fn pending_host_apply(&self) -> Option<&HostStateRef> {
        self.state.pending_host_apply.as_ref()
    }

    /// 读取待宿主应用、已核验 SHA-256 的负载；用于宿主重启后完成未结束的恢复。
    pub fn pending_host_payload(&self) -> Result<Option<(HostStateRef, Vec<u8>)>> {
        let Some(reference) = self.state.pending_host_apply.as_ref() else {
            return Ok(None);
        };
        let payload = self
            .host_payload(reference)?
            .ok_or_else(|| MemoryError::Corrupt("待应用的宿主负载已不在当前托管槽引用中".into()))?;
        Ok(Some((reference.clone(), payload)))
    }

    /// 宿主已经幂等应用其完整状态后，清除持久化的待应用标记；没有标记时幂等成功。
    pub fn acknowledge_host_applied(&mut self) -> Result<()> {
        if self.state.pending_host_apply.is_none() {
            return Ok(());
        }
        self.hub.ensure_usable()?;
        let mut next = self.state.clone();
        next.pending_host_apply = None;
        self.write_state(&next)?;
        self.state = next;
        Ok(())
    }

    fn ensure_host_payload(&self, digest: &str, payload: &[u8]) -> Result<()> {
        let dir = self.host_payload_dir();
        fs::create_dir_all(&dir)?;
        let path = self.host_payload_path(digest);
        match fs::read(&path) {
            Ok(existing) => {
                if existing == payload {
                    Ok(())
                } else {
                    Err(MemoryError::Corrupt(format!(
                        "托管宿主负载 {} 已存在但内容不同；拒绝覆盖可能是唯一副本的文件",
                        path.display()
                    )))
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                util::write_atomic(&path, payload)
            }
            Err(err) => Err(err.into()),
        }
    }

    /// 原子保存完整游戏包：宿主状态以不透明字节存入同一个工作区，并绑定到新保存槽。
    ///
    /// 负载先按 SHA-256 内容寻址、落盘并 fsync，随后 MemoryHub checkpoint 与
    /// `game/state.json` 的存档槽指针原子提交。可见保存槽要么仍是旧版本，要么同时
    /// 指向完整记忆及完整宿主字节；崩溃留下的未引用负载在下次 `open` 回收。
    ///
    /// 返回的 `host_state.digest` 是库计算的负载 SHA-256。负载不计入
    /// `MAX_GAME_STATE_BYTES`，不压缩、不加密，且仍由可信宿主控制大小与内容。
    /// 本方法保证存档发布 / 读取前核验的一致性；宿主把返回字节应用到自己的运行时
    /// 或外部存档文件不是库能替它完成的事务，应使用幂等应用或自己的临时文件替换。
    pub fn save_game_bundle(
        &mut self,
        save_id: &str,
        label: Option<&str>,
        state_id: &str,
        revision: u64,
        payload: &[u8],
    ) -> Result<GameSaveReport> {
        let save_id = save_id.trim();
        if save_id.is_empty() {
            return Err(MemoryError::InvalidInput("save_id 必须为非空字符串".into()));
        }
        if save_id.starts_with("__safety_") {
            return Err(MemoryError::InvalidInput(
                "save_id 前缀 `__safety_` 为自动保护槽保留；普通保存不能使用".into(),
            ));
        }
        if self.state.pending.is_some() {
            return Err(MemoryError::InvalidInput(
                "有未提交回合，不能存档；请先 commit_turn / discard_turn".into(),
            ));
        }
        if self.state.pending_load.is_some() {
            self.recover_pending_load()?;
        }
        if self.state.pending_host_apply.is_some() {
            return Err(MemoryError::InvalidInput(
                "上一个原子存档包的宿主负载尚未确认应用；请先完成宿主恢复并调用 acknowledge_host_applied".into(),
            ));
        }
        self.hub.ensure_usable()?;
        let reference = HostStateRef::new(state_id, revision).digest(util::sha256_hex(payload));
        super::validate_host_state_ref(&reference)?;
        let digest = reference
            .digest
            .clone()
            .expect("SHA-256 digest was just set");
        self.ensure_host_payload(&digest, payload)?;
        self.save_game_internal(save_id, label, false, Some(reference), Some(&digest))
    }

    /// 读取原子存档包：先核验宿主负载，再恢复记忆；核验失败不改任何记忆状态。
    ///
    /// 返回时 `game` 已恢复并包含 `host_state`，`host_payload` 与保存时的原始字节相同。
    /// 成功时持久化 `pending_host_apply`，在宿主应用并
    /// [`Self::acknowledge_host_applied`] 之前不允许其他游戏状态变更。若进程中断，
    /// 下次 open 恢复记忆后会得到同一待应用项，用 [`Self::pending_host_payload`] 重取
    /// 字节，完成宿主恢复后再确认。
    pub fn load_game_bundle(&mut self, save_id: &str) -> Result<GameBundleLoadReport> {
        if self.state.pending.is_some() {
            return Err(MemoryError::InvalidInput(
                "有未提交回合，不能读档；请先 commit_turn / discard_turn".into(),
            ));
        }
        if self.state.pending_load.is_some() {
            self.recover_pending_load()?;
        }
        if self.state.pending_host_apply.is_some() {
            return Err(MemoryError::InvalidInput(
                "上一个原子存档包的宿主负载尚未确认应用；请先完成宿主恢复并调用 acknowledge_host_applied".into(),
            ));
        }
        let save_id = save_id.trim();
        let slot = self
            .state
            .saves
            .get(save_id)
            .ok_or_else(|| MemoryError::NotFound(format!("保存槽 `{save_id}` 不存在")))?;
        if slot.host_payload_digest.is_none() {
            return Err(MemoryError::InvalidInput(format!(
                "保存槽 `{save_id}` 不是由 save_game_bundle 创建，不能按原子存档包读取"
            )));
        }
        let reference = slot.info.host_state.clone().ok_or_else(|| {
            MemoryError::Corrupt(format!("保存槽 `{save_id}` 的托管负载缺少宿主引用"))
        })?;
        if slot.host_payload_digest.as_deref() != reference.digest.as_deref() {
            return Err(MemoryError::Corrupt(format!(
                "保存槽 `{save_id}` 的托管负载摘要与宿主引用不一致"
            )));
        }
        let payload = self.host_payload(&reference)?.ok_or_else(|| {
            MemoryError::Corrupt(format!("保存槽 `{save_id}` 的托管宿主负载不再被引用"))
        })?;
        let game = self.load_game_internal(save_id, true)?;
        if game.host_state.as_ref() != Some(&reference) {
            return Err(MemoryError::Corrupt(format!(
                "保存槽 `{save_id}` 的宿主引用在读档后发生变化"
            )));
        }
        Ok(GameBundleLoadReport {
            game,
            host_payload: payload,
        })
    }

    /// 删除没有被任何保存槽引用的内容寻址宿主负载，返回删除文件数。
    ///
    /// `GameMemory::open` 会在恢复完读档意图后尽力调用一次，瞬时占用等清理失败不会
    /// 阻止打开。只删除本模块生成的 64 位小写十六进制名 `.bin` 孤儿与本库原子写的
    /// `.agfm-tmp-<pid>-<counter>` 临时普通文件，不碰符号链接、未知文件或仍被引用的内容。
    pub fn prune_orphan_host_payloads(&mut self) -> Result<usize> {
        self.hub.ensure_usable()?;
        let dir = self.host_payload_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err.into()),
        };
        let referenced: HashSet<String> = self
            .state
            .saves
            .values()
            .filter_map(|slot| slot.host_payload_digest.clone())
            .collect();
        let mut removed = 0;
        for entry in entries {
            let entry = entry?;
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if is_atomic_temp_name(name) {
                if !entry.file_type()?.is_file() {
                    continue;
                }
                match fs::remove_file(entry.path()) {
                    Ok(()) => removed += 1,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
                continue;
            }
            let Some(digest) = name.strip_suffix(HOST_PAYLOAD_SUFFIX) else {
                continue;
            };
            if !is_managed_digest(digest) || referenced.contains(digest) {
                continue;
            }
            if !entry.file_type()?.is_file() {
                continue;
            }
            match fs::remove_file(entry.path()) {
                Ok(()) => removed += 1,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(removed)
    }
}
