//! 引擎无关的安全 Rust 句柄：用可序列化命令驱动一个 [`GameMemory`]。
//!
//! 这是嵌入层，不是新存储层。引擎循环只需持有 [`EngineMemory`]，通过
//! [`EngineMemory::execute_json`] 收发 JSON（例如由宿主的 C# / C++ / GDScript
//! 桥接层转交），或直接调用类型化的 [`EngineMemory::execute`]。所有失败都返回
//! 稳定错误码，不把 Rust panic 或内部错误类型暴露到协议。
//!
//! 命令覆盖一个可运行的记忆闭环：注册角色、开回合、写入知识 / Episode、
//! 幂等事件、召回、提交 / 丢弃，以及宿主字节与记忆的原子存档握手。它没有替代
//! `GameMemory` 的完整 API；复杂场景可直接使用 [`EngineMemory::game`] 只读访问
//! 或原生 Rust API。本模块不提供 C ABI，宿主可用任意语言绑定调用其 JSON 协议。

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::episode::EpisodeRequest;
use crate::error::MemoryError;
use crate::game::{
    ActorProfile, EpisodeCausality, EventIngestRequest, EventIngestResult, GameInfo,
    GameLoadReport, GameMemory, GameSaveReport, HostStateRef, RecallBundle, RecallMode,
    RecallOptions, TurnCommitReport,
};
use crate::knowledge::RememberRequest;

/// 当前 JSON 线协议版本。请求必须显式携带 `protocol_version`；不兼容版本在反序列化
/// 业务命令前拒绝，响应信封也总回报本版本。类型化 [`EngineMemory::execute`] 不需要版本字段。
pub const ENGINE_PROTOCOL_VERSION: u32 = 1;

/// 引擎边界返回的稳定错误；`code` 适合程序分支，`message` 只供日志 / 人读。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineError {
    /// 稳定的机器可读错误码。
    pub code: String,
    /// 人类可读的诊断信息，不保证跨版本稳定。
    pub message: String,
}

impl EngineError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for EngineError {}

impl From<MemoryError> for EngineError {
    fn from(error: MemoryError) -> Self {
        let code = match &error {
            MemoryError::Io(_) => "io",
            MemoryError::Json(_) => "json",
            MemoryError::Config(_) => "config",
            MemoryError::InvalidInput(_) => "invalid_input",
            MemoryError::Locked(_) => "locked",
            MemoryError::NotFound(_) => "not_found",
            MemoryError::Corrupt(_) => "corrupt",
            MemoryError::UnsupportedFormat(_) => "unsupported_format",
        };
        Self::new(code, error.to_string())
    }
}

fn default_max_knowledge() -> usize {
    5
}

fn default_max_episodes() -> usize {
    5
}

/// JSON 召回请求；只暴露引擎闭环需要的安全子集，数值非法会由底层拒绝。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineRecallRequest {
    /// 查询文本。
    pub query: String,
    /// 可空的认知边界；缺省 Character，不意外扩大可见性。
    #[serde(default)]
    pub mode: Option<RecallMode>,
    /// 最多知识数。
    #[serde(default = "default_max_knowledge")]
    pub max_knowledge: usize,
    /// 最多 Episode 数。
    #[serde(default = "default_max_episodes")]
    pub max_episodes: usize,
    /// 是否纳入已关闭 / 归档项。
    #[serde(default)]
    pub include_closed: bool,
    /// 可选的精确嵌套信念视角链（外 → 内）；不会绕过角色可见性。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub belief_perspective: Option<Vec<String>>,
}

impl EngineRecallRequest {
    /// 创建一个 Character 模式的普通查询。
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            mode: None,
            max_knowledge: default_max_knowledge(),
            max_episodes: default_max_episodes(),
            include_closed: false,
            belief_perspective: None,
        }
    }
}

/// 一条引擎命令；JSON 使用内部标签 `op` 与 snake_case 名称。
#[allow(clippy::large_enum_variant)] // 命令逐条执行、不批量常驻；保留自然的请求值 API。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EngineCommand {
    /// 注册角色，使用默认 world / actor 私有 scope。
    RegisterActor {
        /// 规范角色 ID。
        actor_id: String,
        /// 显示名称。
        display_name: String,
    },
    /// 打开一个回合；缓冲写入在提交前不会被召回。
    BeginTurn {
        /// 游戏内时间。
        game_time: i64,
    },
    /// 缓冲知识 / 信念请求（支持嵌套 perspective 与 uncertainty）。
    Remember {
        /// 完整知识请求。
        request: RememberRequest,
    },
    /// 缓冲一条 Episode（支持类型化角色和直接因果）。
    RecordEpisode {
        /// 完整事件请求。
        request: EpisodeRequest,
    },
    /// 通过幂等键接收一条事件。
    IngestEvent {
        /// 完整幂等事件请求。
        request: EventIngestRequest,
    },
    /// 按角色可见性召回。
    Recall {
        /// 被召回角色。
        actor_id: String,
        /// 召回查询与上限。
        request: EngineRecallRequest,
    },
    /// 提交当前回合。
    CommitTurn,
    /// 丢弃当前尚未开始提交的回合。
    DiscardTurn,
    /// 直接前置 / 结果查询。
    EpisodeCausality {
        /// Episode ID。
        episode_id: String,
    },
    /// 把宿主负载与记忆快照原子发布到一个保存槽。
    Save {
        /// 保存槽 ID。
        save_id: String,
        /// 可选标签。
        #[serde(default)]
        label: Option<String>,
        /// 宿主状态 ID。
        state_id: String,
        /// 宿主状态修订号。
        revision: u64,
        /// 不透明宿主字节，JSON 中以字节数组传递。
        host_payload: Vec<u8>,
    },
    /// 读取托管保存槽；返回宿主字节并设置持久待应用栅栏。
    Load {
        /// 保存槽 ID。
        save_id: String,
    },
    /// 重取待宿主应用的同一份已核验字节。
    PendingHostPayload,
    /// 宿主幂等应用字节后解除栅栏；必须回传自己应用的完整引用，防止迟到的
    /// 旧确认误清新一次加载的栅栏。
    AcknowledgeHostApplied {
        /// 宿主实际应用的 `HostStateRef`（state_id / revision / digest）。
        expected: HostStateRef,
    },
    /// 查询只读状态与待应用引用。
    Status,
}

/// 待宿主应用的字节与引用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnginePendingHost {
    /// 宿主保存时应核对的引用。
    pub reference: HostStateRef,
    /// 已核验的原始字节。
    pub payload: Vec<u8>,
}

/// 一条命令的结果；JSON 使用内部标签 `kind`。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EngineReply {
    /// 角色已注册。
    Actor {
        /// 新角色资料。
        actor: ActorProfile,
    },
    /// 回合已打开。
    TurnOpened {
        /// 回合号。
        turn: u64,
        /// 回合游戏时间。
        game_time: i64,
    },
    /// 知识已缓冲。
    KnowledgeBuffered {
        /// 游戏层分配的文档 ID。
        doc_id: String,
    },
    /// Episode 已缓冲。
    EpisodeBuffered {
        /// 事件 ID。
        episode_id: String,
    },
    /// 幂等事件已接收或安全重放。
    EventIngested {
        /// 回执与是否重放。
        result: EventIngestResult,
    },
    /// 角色可见召回结果。
    Recalled {
        /// 完整但受认知边界约束的结果。
        bundle: RecallBundle,
    },
    /// 回合已提交。
    TurnCommitted {
        /// 逐项提交报告。
        report: TurnCommitReport,
    },
    /// 回合已丢弃（或本来就没有）。
    TurnDiscarded {
        /// 是否实际丢弃了一个回合。
        discarded: bool,
    },
    /// 直接因果邻接。
    Causality {
        /// 前置与结果 ID。
        causality: EpisodeCausality,
    },
    /// 原子存档包已保存。
    Saved {
        /// 存档报告与宿主引用。
        report: GameSaveReport,
    },
    /// 原子存档包已加载；宿主仍需应用并确认。
    Loaded {
        /// 记忆加载报告。
        game: GameLoadReport,
        /// 需要应用的不透明宿主字节。
        host_payload: Vec<u8>,
        /// 当前持久待应用引用。
        pending_host_apply: Option<HostStateRef>,
    },
    /// 待应用字节；没有栅栏时 `pending` 为 None。
    PendingHost {
        /// 待应用引用与原字节。
        pending: Option<EnginePendingHost>,
    },
    /// 宿主确认已完成（幂等）。
    HostAcknowledged {
        /// 调用前是否存在待应用项。
        had_pending: bool,
    },
    /// 当前状态。
    Status {
        /// 公开游戏状态摘要。
        info: GameInfo,
        /// 当前待应用引用（若有）。
        pending_host_apply: Option<HostStateRef>,
    },
}

/// JSON 协议的统一响应包；成功与失败都可直接反序列化为结构化字段。
#[derive(Debug, Clone, Serialize)]
pub struct EngineEnvelope {
    /// 本响应使用的线协议版本。
    pub protocol_version: u32,
    /// 是否成功。
    pub ok: bool,
    /// 成功结果；失败时缺省。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<EngineReply>,
    /// 失败错误；成功时缺省。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<EngineError>,
}

/// 一个引擎循环持有的安全句柄；互斥锁 / 线程调度由宿主负责。
pub struct EngineMemory {
    game: GameMemory,
}

impl EngineMemory {
    /// 打开或创建工作区；同一路径同时只能有一个持有者。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, EngineError> {
        Ok(Self {
            game: GameMemory::open(path).map_err(EngineError::from)?,
        })
    }

    /// 只读访问底层游戏记忆。
    pub fn game(&self) -> &GameMemory {
        &self.game
    }

    /// 执行一条类型化命令。
    pub fn execute(&mut self, command: EngineCommand) -> Result<EngineReply, EngineError> {
        let reply = match command {
            EngineCommand::RegisterActor {
                actor_id,
                display_name,
            } => EngineReply::Actor {
                actor: self.game.register_actor(actor_id, display_name)?,
            },
            EngineCommand::BeginTurn { game_time } => {
                let turn = self.game.begin_turn(game_time)?;
                EngineReply::TurnOpened { turn, game_time }
            }
            EngineCommand::Remember { request } => EngineReply::KnowledgeBuffered {
                doc_id: self.game.remember(request)?,
            },
            EngineCommand::RecordEpisode { request } => EngineReply::EpisodeBuffered {
                episode_id: self.game.record_episode(request)?,
            },
            EngineCommand::IngestEvent { request } => EngineReply::EventIngested {
                result: self.game.ingest_event(request)?,
            },
            EngineCommand::Recall { actor_id, request } => {
                let mut options = match request.mode {
                    Some(mode) => RecallOptions::new(request.query).mode(mode),
                    None => RecallOptions::new(request.query),
                };
                options = options
                    .max_knowledge(request.max_knowledge)
                    .max_episodes(request.max_episodes)
                    .include_closed(request.include_closed);
                if let Some(perspective) = request.belief_perspective {
                    options = options.belief_perspective(perspective);
                }
                EngineReply::Recalled {
                    bundle: self.game.recall_for(&actor_id, &options)?,
                }
            }
            EngineCommand::CommitTurn => EngineReply::TurnCommitted {
                report: self.game.commit_turn()?,
            },
            EngineCommand::DiscardTurn => EngineReply::TurnDiscarded {
                discarded: self.game.discard_turn()?,
            },
            EngineCommand::EpisodeCausality { episode_id } => EngineReply::Causality {
                causality: self.game.episode_causality(&episode_id)?,
            },
            EngineCommand::Save {
                save_id,
                label,
                state_id,
                revision,
                host_payload,
            } => EngineReply::Saved {
                report: self.game.save_game_bundle(
                    &save_id,
                    label.as_deref(),
                    &state_id,
                    revision,
                    &host_payload,
                )?,
            },
            EngineCommand::Load { save_id } => {
                let report = self.game.load_game_bundle(&save_id)?;
                EngineReply::Loaded {
                    game: report.game,
                    host_payload: report.host_payload,
                    pending_host_apply: self.game.pending_host_apply().cloned(),
                }
            }
            EngineCommand::PendingHostPayload => EngineReply::PendingHost {
                pending: self
                    .game
                    .pending_host_payload()?
                    .map(|(reference, payload)| EnginePendingHost { reference, payload }),
            },
            EngineCommand::AcknowledgeHostApplied { expected } => {
                let pending = self.game.pending_host_apply();
                if pending.is_some_and(|actual| actual != &expected) {
                    return Err(EngineError::new(
                        "invalid_input",
                        "待应用的宿主引用已经变化；过期确认不能解除新的恢复栅栏",
                    ));
                }
                let had_pending = pending.is_some();
                self.game.acknowledge_host_applied()?;
                EngineReply::HostAcknowledged { had_pending }
            }
            EngineCommand::Status => EngineReply::Status {
                info: self.game.info(),
                pending_host_apply: self.game.pending_host_apply().cloned(),
            },
        };
        Ok(reply)
    }

    /// 把类型化命令编码为当前版本的线格式，供桥接层发送。
    pub fn encode_command(command: &EngineCommand) -> Result<String, EngineError> {
        let mut value = serde_json::to_value(command)
            .map_err(|error| EngineError::new("serialization", error.to_string()))?;
        value
            .as_object_mut()
            .ok_or_else(|| EngineError::new("serialization", "command must encode as an object"))?
            .insert(
                "protocol_version".into(),
                Value::from(ENGINE_PROTOCOL_VERSION),
            );
        serde_json::to_string(&value)
            .map_err(|error| EngineError::new("serialization", error.to_string()))
    }

    /// 执行一条 JSON 命令并返回 JSON 响应；缺少 / 不兼容 `protocol_version`、坏 JSON
    /// 或未知命令都转为统一错误包，不 panic、不退出进程。宿主必须检查顶层 `ok`
    /// 后再读 `result` / `error`，并核对响应版本。
    pub fn execute_json(&mut self, input: &str) -> String {
        let parsed = match serde_json::from_str::<Value>(input) {
            Ok(value) => match value.get("protocol_version") {
                None => Err(EngineError::new(
                    "invalid_command",
                    "protocol_version is required",
                )),
                Some(version) if version.as_u64() == Some(u64::from(ENGINE_PROTOCOL_VERSION)) => {
                    serde_json::from_value::<EngineCommand>(value).map_err(|error| {
                        EngineError::new("invalid_command", error.to_string())
                    })
                }
                Some(_) => Err(EngineError::new(
                    "unsupported_protocol_version",
                    format!(
                        "protocol_version must be {ENGINE_PROTOCOL_VERSION}; refusing incompatible request"
                    ),
                )),
            },
            Err(error) => Err(EngineError::new("invalid_command", error.to_string())),
        };
        let envelope = match parsed {
            Ok(command) => match self.execute(command) {
                Ok(result) => EngineEnvelope {
                    protocol_version: ENGINE_PROTOCOL_VERSION,
                    ok: true,
                    result: Some(result),
                    error: None,
                },
                Err(error) => EngineEnvelope {
                    protocol_version: ENGINE_PROTOCOL_VERSION,
                    ok: false,
                    result: None,
                    error: Some(error),
                },
            },
            Err(error) => EngineEnvelope {
                protocol_version: ENGINE_PROTOCOL_VERSION,
                ok: false,
                result: None,
                error: Some(error),
            },
        };
        serde_json::to_string(&envelope).unwrap_or_else(|_| {
            r#"{"protocol_version":1,"ok":false,"error":{"code":"serialization","message":"response serialization failed"}}"#
                .to_string()
        })
    }

    /// 校验一条 JSON 响应的信封并只返回成功 `result`；错误信封返回其
    /// `EngineError`，伪造的 `{ok:true}` / 无 `result` 等返回 `invalid_response`。
    pub fn parse_envelope(json: &str) -> Result<Value, EngineError> {
        let value: Value = serde_json::from_str(json)
            .map_err(|error| EngineError::new("invalid_response", error.to_string()))?;
        let object = value
            .as_object()
            .ok_or_else(|| EngineError::new("invalid_response", "response must be an object"))?;
        match object.get("protocol_version").and_then(Value::as_u64) {
            Some(version) if version == u64::from(ENGINE_PROTOCOL_VERSION) => {}
            Some(_) => {
                return Err(EngineError::new(
                    "unsupported_protocol_version",
                    format!("response protocol_version must be {ENGINE_PROTOCOL_VERSION}"),
                ))
            }
            None => {
                return Err(EngineError::new(
                    "invalid_response",
                    "response lacks numeric protocol_version",
                ))
            }
        }
        match object.get("ok").and_then(Value::as_bool) {
            Some(true)
                if object.get("result").is_some()
                    && object.get("error").is_none_or(Value::is_null) =>
            {
                Ok(object["result"].clone())
            }
            Some(false) if object.get("result").is_none_or(Value::is_null) => object
                .get("error")
                .cloned()
                .and_then(|error| serde_json::from_value(error).ok())
                .ok_or_else(|| {
                    EngineError::new("invalid_response", "error envelope lacks a valid error")
                }),
            _ => Err(EngineError::new(
                "invalid_response",
                "envelope must be ok=true with result or ok=false with error",
            )),
        }
    }
}
