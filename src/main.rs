//! `agfm` — AI Game for Memory 的命令行入口。
#![forbid(unsafe_code)]

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serde::Serialize;
use serde_json::{json, Value};

use ai_game_for_memory::{
    ArchiveCategory, AssociationOptions, BehaviorStatus, CoarseType, ConceptRequest,
    ConsolidationPolicy, DecisionRequest, KnowledgeUpdate, KnowledgeView, LifecyclePolicy,
    MemoryError, MemoryHub, MemoryRestoreOptions, Provenance, RelationRequest, RememberRequest,
    RememberStatus, RiskLevel, SearchMode, SearchOptions, StageOptions, VerifyStatus,
};

#[derive(Parser, Debug)]
#[command(
    name = "agfm",
    version,
    about = "AI Game for Memory — 本地优先、可审查的分层记忆引擎 CLI",
    long_about = "把游戏 / 本地 AI 的记忆存成可读的 JSON 与 JSONL。\n数据目录默认是 ./ai_game_for_memory_data，可用 -w / --workspace 或环境变量 AGFM_WORKSPACE 指定。"
)]
struct Cli {
    /// workspace 数据目录
    #[arg(
        short = 'w',
        long,
        global = true,
        env = "AGFM_WORKSPACE",
        default_value = "ai_game_for_memory_data"
    )]
    workspace: PathBuf,

    /// 以 JSON 输出到 stdout
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// 写入一条临时流水（同时进入上下文窗口）
    Stage {
        /// 粗分类
        kind: CoarseType,
        /// 流水内容
        content: String,
        /// 来源标识，如 gui / dialogue / npc_ai
        #[arg(long, default_value = "")]
        source: String,
        /// 风险等级
        #[arg(long)]
        risk: Option<RiskLevel>,
        /// 验证状态
        #[arg(long)]
        verify: Option<VerifyStatus>,
        /// 附加元数据 JSON（或 @文件）
        #[arg(long)]
        metadata: Option<String>,
        /// 同步进入上下文的保留优先级 1~5（默认 3；低重要度先淘汰）
        #[arg(long)]
        context_importance: Option<u8>,
    },
    /// 查看临时流水（只显示最新的 N 条，按时间顺序输出）
    Log {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// 把临时流水归档到分类文件（幂等，可重复调用）
    Archive {
        /// 只写入指定分类（默认按粗分类自动路由）
        #[arg(long)]
        category: Option<ArchiveCategory>,
    },
    /// 精确状态快照
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCommand,
    },
    /// 全量记忆检查点与时间线分支（与只恢复上下文的 snapshot 不同）
    Checkpoint {
        #[command(subcommand)]
        command: CheckpointCommand,
    },
    /// 显式执行一次重要度生命周期清理（软归档过期 / 衰减知识，不删除）
    Lifecycle {
        /// 本次评估使用的游戏内时间
        game_time: i64,
        /// 距上次强化多少游戏时间刻度衰减一级（必须 > 0）
        #[arg(long)]
        stale_after: i64,
        /// 衰减后的有效重要度不高于此值时归档；0 关闭衰减归档
        #[arg(long, default_value_t = 1)]
        archive_at_or_below: u8,
        /// 不归档已过有效期的知识（默认会归档）
        #[arg(long)]
        keep_expired: bool,
    },
    /// 按显式策略把重要 Episode 批量巩固为知识（不自动确认冲突）
    Consolidate {
        /// 写入知识的分类
        category: String,
        /// 最低 Episode 重要度 1~5（默认 4）
        #[arg(long, default_value_t = 4)]
        min_importance: u8,
        /// 固定知识作用域；不设则沿用每条 Episode 的 scope
        #[arg(long)]
        scope: Option<String>,
        /// 只巩固这些 Episode kind，可重复；空表示全部
        #[arg(long = "episode-kind", value_name = "KIND")]
        episode_kinds: Vec<String>,
        /// 游戏时间下界（含）
        #[arg(long)]
        from_game_time: Option<i64>,
        /// 游戏时间上界（含）
        #[arg(long)]
        to_game_time: Option<i64>,
        /// 本次最多尝试多少条尚未关联的 Episode（默认 20）
        #[arg(long, default_value_t = 20)]
        max_items: usize,
        /// 也巩固已软归档的 Episode
        #[arg(long)]
        include_archived: bool,
    },
    /// 概念关系图：概念节点、有类型关系与多跳知识联想
    Graph {
        #[command(subcommand)]
        command: GraphCommand,
    },
    /// 写入一条知识（默认是未确认的模型自述，相似内容会要求确认）
    Remember {
        /// 知识正文
        text: String,
        /// 分类
        #[arg(long, default_value = "general")]
        category: String,
        /// 作用域分区（默认 world）
        #[arg(long, default_value = "world")]
        scope: String,
        /// 信念持有者；不传表示客观事实
        #[arg(long)]
        holder: Option<String>,
        /// 有效期开始（含，游戏内整数时间）
        #[arg(long)]
        valid_from: Option<i64>,
        /// 有效期结束（含，游戏内整数时间）
        #[arg(long)]
        valid_until: Option<i64>,
        /// 重要度 1~5（默认 3）
        #[arg(long, default_value_t = 3)]
        importance: u8,
        /// 固定住，跳过自动生命周期归档
        #[arg(long)]
        pinned: bool,
        /// 初始强化时间锚点（游戏内时间；不设时用 valid-from，均无则不衰减）
        #[arg(long)]
        last_reinforced_at: Option<i64>,
        /// 显式 doc_id
        #[arg(long)]
        doc_id: Option<String>,
        /// 关联概念 ID，可重复
        #[arg(long = "concept", value_name = "CONCEPT_ID")]
        concepts: Vec<String>,
        /// 来源标识
        #[arg(long)]
        source: Option<String>,
        /// 来源可信层级（默认 model）
        #[arg(long)]
        provenance: Option<Provenance>,
        /// 标记为已确认（宿主确认过的事实）
        #[arg(long)]
        verified: bool,
        /// 置信度 0~1
        #[arg(long)]
        confidence: Option<f64>,
        /// 标签，可重复
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// 确认覆盖 / 更新冲突报告里的已有条目
        #[arg(long)]
        confirm: bool,
    },
    /// 检索知识（默认 hybrid：BM25 + 本地哈希向量 RRF 融合）
    Recall {
        /// 查询文本
        query: String,
        /// 返回条数
        #[arg(long)]
        top_k: Option<usize>,
        /// 只在指定分类内检索
        #[arg(long)]
        category: Option<String>,
        /// 只在指定作用域内检索，可重复（多个作用域是并集）
        #[arg(long = "scope", value_name = "SCOPE")]
        scopes: Vec<String>,
        /// 包含客观事实（与 --holder 连用可构建“事实 + 该角色信念”的视角）
        #[arg(long)]
        facts: bool,
        /// 包含指定角色的信念，可重复
        #[arg(long = "holder", value_name = "HOLDER")]
        holders: Vec<String>,
        /// 检索模式
        #[arg(long, default_value = "hybrid")]
        mode: SearchMode,
        /// 只返回该游戏时间点有效的知识（有效期两端含）
        #[arg(long)]
        as_of: Option<i64>,
        /// 也返回已软归档知识
        #[arg(long)]
        include_archived: bool,
    },
    /// 查看 / 确认 / 删除知识
    Knowledge {
        #[command(subcommand)]
        command: KnowledgeCommand,
    },
    /// 正反合决策审查（结构闸门：不可逆拒绝；可逆须给出恢复路径）
    Decide {
        /// 决策内容
        decision: String,
        /// 风险等级
        #[arg(long)]
        risk: RiskLevel,
        /// 正面理由（支持做）
        #[arg(long)]
        thesis: Option<String>,
        /// 反面理由（反对 / 风险）
        #[arg(long)]
        antithesis: Option<String>,
        /// 操作是否不可逆：true / false
        #[arg(long, value_name = "true|false")]
        irreversible: Option<bool>,
        /// 若可逆：如何回滚 / 恢复
        #[arg(long)]
        recoverable_via: Option<String>,
    },
    /// 行为三态（in_progress / done / retired）
    Behavior {
        #[command(subcommand)]
        command: BehaviorCommand,
    },
    /// 有上界的上下文窗口
    Context {
        #[command(subcommand)]
        command: ContextCommand,
    },
    /// 归档 + 清理过期临时流水 + 统计
    Cleanup,
    /// 打印总览统计
    Stats,
    /// 数据体检（发现坏行 / 坏文件时退出码为 2）
    Doctor,
    /// 清空全部业务数据（必须显式加 --yes）
    ClearAll {
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
enum SnapshotCommand {
    /// 创建快照
    Create {
        /// 快照名称
        name: String,
        /// 状态 JSON 对象（或 @文件）
        #[arg(long)]
        state: Option<String>,
        /// 同时保存当前上下文窗口
        #[arg(long)]
        include_context: bool,
        /// 元数据 JSON（或 @文件）
        #[arg(long)]
        metadata: Option<String>,
    },
    /// 列出快照
    List,
    /// 恢复快照（精确 ID、名称或 ID 前缀），打印 state 并同时恢复上下文
    Restore {
        /// 快照 ID / 名称 / 前缀
        target: String,
    },
    /// 按精确 snapshot_id 删除快照
    Delete { snapshot_id: String },
}

#[derive(Subcommand, Debug)]
enum CheckpointCommand {
    /// 列出全量记忆检查点
    List,
    /// 保存当前全部业务记忆层
    Create {
        /// 检查点名称；可重复，查找同名时取最新
        name: String,
        /// 备注
        #[arg(long)]
        message: Option<String>,
    },
    /// 恢复全部业务记忆层，并重建内存索引
    Restore {
        /// 检查点 ID，或精确名称（取最新）
        target: String,
        /// 从目标状态创建并切换到新分支（不指定则回到目标所属分支）
        #[arg(long)]
        branch: Option<String>,
        /// 不自动保存恢复前的当前状态
        #[arg(long)]
        no_save: bool,
    },
    /// 列出时间线分支及其头检查点
    Branches,
    /// 删除未被分支头或父链引用的精确检查点 ID
    Delete { checkpoint_id: String },
}

#[derive(Subcommand, Debug)]
enum GraphCommand {
    /// 概念节点操作
    Concept {
        #[command(subcommand)]
        command: ConceptCommand,
    },
    /// 列出全部概念
    Concepts,
    /// 列出全部关系
    Relations,
    /// 新增关系，或更新同一 (from, kind, to) 的权重 / 备注
    Relate {
        from: String,
        to: String,
        kind: String,
        /// 关联强度 (0, 1]
        #[arg(long, default_value_t = 1.0)]
        weight: f64,
        /// 备注
        #[arg(long)]
        note: Option<String>,
    },
    /// 按精确 relation_id 删除关系
    Unrelate { relation_id: String },
    /// 从文本 / 显式种子做多跳概念联想，并返回被概念关联的知识
    Associate {
        /// 匹配概念名 / 别名 / 描述的文本
        query: String,
        /// 最大跳数 1~8
        #[arg(long, default_value_t = 2)]
        max_hops: usize,
        /// 最多返回多少条关联知识
        #[arg(long, default_value_t = 10)]
        top_k: usize,
        /// 每跳衰减因子 (0, 1]
        #[arg(long, default_value_t = 0.5)]
        hop_decay: f64,
        /// 路径分数剪枝下限 [0, 1]
        #[arg(long, default_value_t = 0.05)]
        min_score: f64,
        /// 只沿这些关系类型遍历，可重复
        #[arg(long = "relation-kind", value_name = "KIND")]
        relation_kinds: Vec<String>,
        /// 显式种子概念 ID，可重复
        #[arg(long = "seed", value_name = "CONCEPT_ID")]
        seeds: Vec<String>,
        /// 只返回该游戏时间点有效的知识
        #[arg(long)]
        as_of: Option<i64>,
        /// 包含已软归档知识
        #[arg(long)]
        include_archived: bool,
        /// 限定关联知识的作用域，可重复
        #[arg(long = "scope", value_name = "SCOPE")]
        scopes: Vec<String>,
        /// 关联知识只包含客观事实
        #[arg(long)]
        facts: bool,
        /// 关联知识包含指定角色的信念，可重复
        #[arg(long = "holder", value_name = "HOLDER")]
        holders: Vec<String>,
    },
}

#[derive(Subcommand, Debug)]
enum ConceptCommand {
    /// 创建或完整替换一个概念
    Add {
        concept_id: String,
        name: String,
        /// 别名，可重复
        #[arg(long = "alias", value_name = "ALIAS")]
        aliases: Vec<String>,
        /// 描述（参与种子匹配）
        #[arg(long)]
        description: Option<String>,
    },
    /// 删除概念并级联删除相关关系
    Remove { concept_id: String },
}

#[derive(Subcommand, Debug)]
enum KnowledgeCommand {
    /// 列出知识
    List {
        #[arg(long)]
        category: Option<String>,
        /// 只在指定作用域内列出，可重复
        #[arg(long = "scope", value_name = "SCOPE")]
        scopes: Vec<String>,
        /// 包含客观事实
        #[arg(long)]
        facts: bool,
        /// 包含指定角色的信念，可重复
        #[arg(long = "holder", value_name = "HOLDER")]
        holders: Vec<String>,
        /// 只列出该游戏时间点有效的知识
        #[arg(long)]
        as_of: Option<i64>,
    },
    /// 查看一条知识
    Get { doc_id: String },
    /// 确认一条知识（verified=true，provenance=user）
    Confirm { doc_id: String },
    /// 再次使用 / 接触一条知识：重要度 +1，刷新衰减锚点，已归档则重新激活
    Reinforce {
        doc_id: String,
        /// 本次强化发生的游戏内时间（不能早于原锚点）
        #[arg(long)]
        game_time: i64,
    },
    /// 更新已有知识的元数据（不改正文；未传字段保持原值）
    Update {
        doc_id: String,
        /// 新分类
        #[arg(long)]
        category: Option<String>,
        /// 新作用域
        #[arg(long)]
        scope: Option<String>,
        /// 把条目改为指定角色持有的信念
        #[arg(long)]
        holder: Option<String>,
        /// 清除持有者，把条目变为客观事实
        #[arg(long, conflicts_with = "holder")]
        clear_holder: bool,
        /// 新有效期开始（含，游戏内整数时间）
        #[arg(long)]
        valid_from: Option<i64>,
        /// 新有效期结束（含，游戏内整数时间）
        #[arg(long)]
        valid_until: Option<i64>,
        /// 清除有效期下界
        #[arg(long, conflicts_with = "valid_from")]
        clear_valid_from: bool,
        /// 清除有效期上界
        #[arg(long, conflicts_with = "valid_until")]
        clear_valid_until: bool,
        /// 新重要度 1~5
        #[arg(long)]
        importance: Option<u8>,
        /// 更新固定状态：true / false
        #[arg(long, value_name = "true|false")]
        pinned: Option<bool>,
        /// 手动软归档（不删除，默认检索跳过）
        #[arg(long, conflicts_with = "activate")]
        archive: bool,
        /// 手动重新激活已软归档知识
        #[arg(long, conflicts_with = "archive")]
        activate: bool,
        /// 新来源标识
        #[arg(long)]
        source: Option<String>,
        /// 新来源可信层级
        #[arg(long)]
        provenance: Option<Provenance>,
        /// 新确认状态：true / false
        #[arg(long, value_name = "true|false")]
        verified: Option<bool>,
        /// 新置信度 0~1
        #[arg(long)]
        confidence: Option<f64>,
        /// 清空置信度
        #[arg(long, conflicts_with = "confidence")]
        clear_confidence: bool,
        /// 新标签，可重复；传入时完整替换旧标签
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// 清空标签
        #[arg(long, conflicts_with = "tags")]
        clear_tags: bool,
        /// 完整替换关联概念 ID，可重复
        #[arg(long = "concept", value_name = "CONCEPT_ID")]
        concepts: Vec<String>,
        /// 清空关联概念引用（不删除概念节点）
        #[arg(long, conflicts_with = "concepts")]
        clear_concepts: bool,
    },
    /// 删除一条知识
    Remove { doc_id: String },
}

#[derive(Subcommand, Debug)]
enum BehaviorCommand {
    /// 注册或更新行为模式
    Register {
        behavior_id: String,
        /// 行为模式（步骤 / 规则）
        #[arg(long)]
        pattern: String,
        /// 说明
        #[arg(long, default_value = "")]
        description: String,
        /// 初始状态
        #[arg(long, default_value = "in_progress")]
        status: BehaviorStatus,
    },
    /// 列出行为模式
    List {
        #[arg(long)]
        status: Option<BehaviorStatus>,
    },
    /// 查看一个行为模式
    Get { behavior_id: String },
    /// 标记为 in_progress
    Activate { behavior_id: String },
    /// 标记为 done
    Complete { behavior_id: String },
    /// 标记为 retired
    Retire { behavior_id: String },
}

#[derive(Subcommand, Debug)]
enum ContextCommand {
    /// 往上下文窗口追加一条内容
    Add {
        text: String,
        #[arg(long, default_value = "")]
        source: String,
    },
    /// 查看窗口用量
    Info,
    /// 打印当前窗口文本
    Show,
    /// 清空上下文（默认会先自动创建快照）
    Clear {
        /// 不创建清除前快照
        #[arg(long)]
        no_snapshot: bool,
    },
}

type CliResult = Result<i32, Box<dyn std::error::Error>>;

/// 已执行完成，但数据不健康或用户尚未确认（doctor 不健康 / archive 有失败 / clear-all 缺 --yes）。
const EXIT_ATTENTION: i32 = 2;
/// 需要调用方补充确认或信息：remember 的 needs_confirmation / decide 的 needs_more_info。
const EXIT_NEEDS_ACTION: i32 = 3;
/// 决策被明确拒绝。
const EXIT_REJECTED: i32 = 4;

fn main() {
    let cli = Cli::parse();
    let as_json = cli.json;
    match run(cli) {
        Ok(code) => {
            if code != 0 {
                std::process::exit(code);
            }
        }
        Err(err) => {
            if as_json {
                let payload = json!({"ok": false, "error": err.to_string()});
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                );
            } else {
                eprintln!("错误: {err}");
            }
            std::process::exit(1);
        }
    }
}

fn emit_json<T: Serialize>(value: &T) -> CliResult {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(0)
}

fn parse_json_input(raw: Option<&str>) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    match raw {
        None => Ok(None),
        Some(text) if text.starts_with('@') => {
            let path = &text[1..];
            let content = std::fs::read_to_string(path)?;
            Ok(Some(serde_json::from_str(&content)?))
        }
        Some(text) => Ok(Some(serde_json::from_str(text)?)),
    }
}

fn trust_label(verified: bool, provenance: Provenance) -> String {
    if verified {
        "已验证".to_string()
    } else {
        format!("未验证 · {provenance}")
    }
}

fn outcome_label(outcome: ai_game_for_memory::ReviewOutcome) -> &'static str {
    match outcome {
        ai_game_for_memory::ReviewOutcome::Approved => "已批准",
        ai_game_for_memory::ReviewOutcome::Rejected => "已拒绝",
        ai_game_for_memory::ReviewOutcome::NeedsMoreInfo => "需要更多信息",
    }
}

fn report_behavior_status(
    hub: &MemoryHub,
    as_json: bool,
    behavior_id: &str,
    verb: &str,
    ok: bool,
) -> CliResult {
    if !ok {
        return Err(Box::new(MemoryError::NotFound(format!(
            "行为模式不存在: {behavior_id}"
        ))));
    }
    if as_json {
        let behavior = hub.get_behavior(behavior_id);
        return emit_json(&json!({
            "behavior_id": behavior_id,
            "status": behavior.map(|item| item.status),
        }));
    }
    println!("行为 {behavior_id} {verb}");
    Ok(0)
}

fn run(cli: Cli) -> CliResult {
    let Cli {
        workspace,
        json: as_json,
        command,
    } = cli;

    // doctor 必须在构造 MemoryHub 之前分派：否则不存在的 workspace 会被创建，
    // 而损坏的 meta/context 会让 open 直接失败，诊断报告反而无法产生。
    if matches!(&command, Command::Doctor) {
        let report = ai_game_for_memory::diagnose_workspace(&workspace);
        if as_json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else if report.healthy {
            println!(
                "健康：已检查 {} 个文件，没有发现问题。",
                report.checked_files
            );
        } else {
            println!(
                "发现 {} 个问题（已检查 {} 个文件）：",
                report.issues.len(),
                report.checked_files
            );
            for issue in &report.issues {
                match issue.line {
                    Some(line) => println!(
                        "- [{}] {}:{}  {}",
                        issue.layer, issue.path, line, issue.message
                    ),
                    None => println!("- [{}] {}  {}", issue.layer, issue.path, issue.message),
                }
            }
        }
        return Ok(if report.healthy { 0 } else { EXIT_ATTENTION });
    }

    let mut hub = match MemoryHub::open(&workspace) {
        Ok(hub) => hub,
        Err(err) => return Err(Box::new(err)),
    };

    match command {
        Command::Stage {
            kind,
            content,
            source,
            risk,
            verify,
            metadata,
            context_importance,
        } => {
            let metadata = parse_json_input(metadata.as_deref())?;
            let mut opts = StageOptions::default().source(source);
            if let Some(risk) = risk {
                opts = opts.risk_level(risk);
            }
            if let Some(verify) = verify {
                opts = opts.verify_status(verify);
            }
            if let Some(metadata) = metadata {
                opts = opts.metadata(metadata);
            }
            if let Some(context_importance) = context_importance {
                opts = opts.context_importance(context_importance);
            }
            let record = hub.stage(kind, &content, opts)?;
            if as_json {
                return emit_json(&record);
            }
            println!(
                "已写入流水 {} [{}] entry_index={} risk={} verify={} file={}",
                record.dedup_id,
                record.coarse_type,
                record.entry_index,
                record.risk_level,
                record.verify_status,
                record.source_file
            );
            Ok(0)
        }
        Command::Log { limit } => {
            let records = hub.read_all_staging()?;
            let start = records.len().saturating_sub(limit);
            let slice = &records[start..];
            if as_json {
                return emit_json(&slice);
            }
            if slice.is_empty() {
                println!("（没有临时流水）");
                return Ok(0);
            }
            for record in slice {
                println!(
                    "{} [{}] {}  (source={}, risk={}, verify={})",
                    record.timestamp,
                    record.coarse_type,
                    record.content.replace('\n', " ⏎ "),
                    record.source,
                    record.risk_level,
                    record.verify_status
                );
            }
            Ok(0)
        }
        Command::Archive { category } => {
            let stats = hub.process_archival(category)?;
            let code = if stats.failed > 0 { EXIT_ATTENTION } else { 0 };
            if as_json {
                println!("{}", serde_json::to_string_pretty(&stats)?);
                return Ok(code);
            }
            println!(
                "归档完成：archived={} skipped={} failed={}",
                stats.archived, stats.skipped, stats.failed
            );
            Ok(code)
        }
        Command::Snapshot { command } => match command {
            SnapshotCommand::Create {
                name,
                state,
                include_context,
                metadata,
            } => {
                let state = parse_json_input(state.as_deref())?;
                let metadata = parse_json_input(metadata.as_deref())?;
                let meta = hub.create_snapshot(&name, state, include_context, metadata)?;
                if as_json {
                    return emit_json(&meta);
                }
                println!(
                    "已创建快照 {}\n文件: {}\n顶层字段数: {}，包含上下文: {}",
                    meta.snapshot_id,
                    meta.file_path.display(),
                    meta.state_size,
                    meta.has_context
                );
                Ok(0)
            }
            SnapshotCommand::List => {
                let metas = hub.list_snapshots()?;
                if as_json {
                    return emit_json(&metas);
                }
                if metas.is_empty() {
                    println!("（没有快照）");
                    return Ok(0);
                }
                for meta in metas {
                    println!(
                        "{}  {}  name={}  state_size={}  has_context={}",
                        meta.snapshot_id,
                        meta.timestamp,
                        meta.name,
                        meta.state_size,
                        meta.has_context
                    );
                }
                Ok(0)
            }
            SnapshotCommand::Restore { target } => match hub.restore_snapshot(&target)? {
                Some(state) => {
                    if as_json {
                        return emit_json(&state);
                    }
                    println!("已恢复快照 {target}");
                    println!("{}", serde_json::to_string_pretty(&state)?);
                    Ok(0)
                }
                None => Err(Box::new(MemoryError::NotFound(format!(
                    "找不到快照: {target}"
                )))),
            },
            SnapshotCommand::Delete { snapshot_id } => {
                let removed = hub.delete_snapshot(&snapshot_id)?;
                if !removed {
                    return Err(Box::new(MemoryError::NotFound(format!(
                        "找不到快照: {snapshot_id}"
                    ))));
                }
                if as_json {
                    return emit_json(&json!({"deleted": true, "snapshot_id": snapshot_id}));
                }
                println!("已删除快照 {snapshot_id}");
                Ok(0)
            }
        },
        Command::Checkpoint { command } => match command {
            CheckpointCommand::List => {
                let checkpoints = hub.list_memory_checkpoints();
                if as_json {
                    return emit_json(&checkpoints);
                }
                if checkpoints.is_empty() {
                    println!("（没有全量记忆检查点）");
                    return Ok(0);
                }
                for checkpoint in checkpoints {
                    println!(
                        "{}  branch={}  seq={}  name={}  files={}  bytes={}",
                        checkpoint.checkpoint_id,
                        checkpoint.branch,
                        checkpoint.sequence,
                        checkpoint.name,
                        checkpoint.file_count,
                        checkpoint.total_bytes
                    );
                }
                Ok(0)
            }
            CheckpointCommand::Create { name, message } => {
                let checkpoint = hub.create_memory_checkpoint(&name, message.as_deref())?;
                if as_json {
                    return emit_json(&checkpoint);
                }
                println!(
                    "已创建全量记忆检查点 {}：{}（分支 {}，{} 个文件，{} 字节）",
                    checkpoint.checkpoint_id,
                    checkpoint.name,
                    checkpoint.branch,
                    checkpoint.file_count,
                    checkpoint.total_bytes
                );
                Ok(0)
            }
            CheckpointCommand::Restore {
                target,
                branch,
                no_save,
            } => {
                let mut options = MemoryRestoreOptions::new().save_current(!no_save);
                if let Some(branch) = branch {
                    options = options.branch(branch);
                }
                let report = hub.restore_memory_checkpoint(&target, options)?;
                if as_json {
                    return emit_json(&report);
                }
                println!(
                    "已从检查点 {} 恢复 {} 个业务文件（{} 字节）",
                    report.checkpoint_id, report.files_restored, report.bytes_restored
                );
                println!("分支：{} → {}", report.previous_branch, report.branch);
                if let Some(safety) = report.safety_checkpoint {
                    println!(
                        "恢复前状态已保存为 {}（{}）",
                        safety.checkpoint_id, safety.name
                    );
                }
                Ok(0)
            }
            CheckpointCommand::Branches => {
                let active_branch = hub.current_memory_branch().to_string();
                let branches = hub.list_memory_branches();
                if as_json {
                    return emit_json(&json!({
                        "active_branch": active_branch,
                        "branches": branches,
                    }));
                }
                for branch in branches {
                    println!(
                        "{}  {}  head={}  forked_from={:?}",
                        branch.name,
                        if branch.active { "（当前）" } else { "" },
                        branch.head_checkpoint_id.as_deref().unwrap_or("（无）"),
                        branch.forked_from_checkpoint_id.as_deref()
                    );
                }
                Ok(0)
            }
            CheckpointCommand::Delete { checkpoint_id } => {
                let removed = hub.delete_memory_checkpoint(&checkpoint_id)?;
                if !removed {
                    return Err(Box::new(MemoryError::NotFound(format!(
                        "找不到记忆检查点: {checkpoint_id}"
                    ))));
                }
                if as_json {
                    return emit_json(&json!({
                        "deleted": true,
                        "checkpoint_id": checkpoint_id,
                    }));
                }
                println!("已删除记忆检查点 {checkpoint_id}");
                Ok(0)
            }
        },
        Command::Lifecycle {
            game_time,
            stale_after,
            archive_at_or_below,
            keep_expired,
        } => {
            let policy = LifecyclePolicy::new(stale_after)
                .archive_at_or_below(archive_at_or_below)
                .archive_expired(!keep_expired);
            let report = hub.apply_memory_lifecycle(game_time, policy)?;
            if as_json {
                return emit_json(&report);
            }
            println!(
                "生命周期清理（game_time={game_time}）：归档知识 {} 条，归档 Episode {} 条，活跃知识 {} 条，活跃 Episode {} 条；跳过 pinned：知识 {} / Episode {}",
                report.archived_knowledge.len(),
                report.archived_episodes.len(),
                report.active_knowledge,
                report.active_episodes,
                report.skipped_pinned_knowledge,
                report.skipped_pinned_episodes
            );
            for item in report.archived_knowledge {
                println!(
                    "知识 {}：{:?}，有效重要度 {}，衰减周期 {}",
                    item.id, item.reason, item.effective_importance, item.decay_steps
                );
            }
            for item in report.archived_episodes {
                println!(
                    "Episode {}：{:?}，有效重要度 {}，衰减周期 {}",
                    item.id, item.reason, item.effective_importance, item.decay_steps
                );
            }
            Ok(0)
        }
        Command::Consolidate {
            category,
            min_importance,
            scope,
            episode_kinds,
            from_game_time,
            to_game_time,
            max_items,
            include_archived,
        } => {
            let mut policy = ConsolidationPolicy::new(category)
                .min_importance(min_importance)
                .max_items(max_items)
                .include_archived(include_archived);
            if let Some(scope) = scope {
                policy = policy.scope(scope);
            }
            if !episode_kinds.is_empty() {
                policy = policy.episode_kinds(episode_kinds);
            }
            policy.from_game_time = from_game_time;
            policy.to_game_time = to_game_time;
            let report = hub.consolidate_episodes(&policy)?;
            let code = if report.needs_confirmation > 0 {
                EXIT_NEEDS_ACTION
            } else {
                0
            };
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(code);
            }
            println!(
                "巩固扫描 {} 条 Episode：新建 {}，关联既有 {}，更新 {}，需确认 {}，已关联 {}，策略跳过 {}，归档跳过 {}，限额延后 {}",
                report.scanned_episodes,
                report.created,
                report.linked_existing,
                report.updated,
                report.needs_confirmation,
                report.already_linked,
                report.skipped_by_policy,
                report.skipped_archived,
                report.deferred_by_limit
            );
            for item in report.items {
                println!(
                    "Episode {}：{} → {}",
                    item.episode_id,
                    item.outcome.as_str(),
                    item.doc_id.as_deref().unwrap_or("（无知识写入）")
                );
            }
            Ok(code)
        }
        Command::Graph { command } => match command {
            GraphCommand::Concept { command } => match command {
                ConceptCommand::Add {
                    concept_id,
                    name,
                    aliases,
                    description,
                } => {
                    let mut request = ConceptRequest::new(concept_id, name).aliases(aliases);
                    if let Some(description) = description {
                        request = request.description(description);
                    }
                    let concept = hub.upsert_concept(request)?;
                    if as_json {
                        return emit_json(&concept);
                    }
                    println!(
                        "已保存概念 {}：{}（别名 {:?}）",
                        concept.concept_id, concept.name, concept.aliases
                    );
                    Ok(0)
                }
                ConceptCommand::Remove { concept_id } => {
                    if !hub.remove_concept(&concept_id)? {
                        return Err(Box::new(MemoryError::NotFound(format!(
                            "概念不存在: {concept_id}"
                        ))));
                    }
                    if as_json {
                        return emit_json(&json!({
                            "deleted": true,
                            "concept_id": concept_id,
                        }));
                    }
                    println!("已删除概念 {concept_id}（相关关系已级联删除）");
                    Ok(0)
                }
            },
            GraphCommand::Concepts => {
                let concepts = hub.list_concepts();
                if as_json {
                    return emit_json(&concepts);
                }
                if concepts.is_empty() {
                    println!("（没有概念）");
                }
                for concept in concepts {
                    println!(
                        "{}  name={}  aliases={:?}",
                        concept.concept_id, concept.name, concept.aliases
                    );
                }
                Ok(0)
            }
            GraphCommand::Relations => {
                let relations = hub.list_relations();
                if as_json {
                    return emit_json(&relations);
                }
                if relations.is_empty() {
                    println!("（没有概念关系）");
                }
                for relation in relations {
                    println!(
                        "{}  {} -[{} {:.3}]-> {}",
                        relation.relation_id,
                        relation.from,
                        relation.kind,
                        relation.weight,
                        relation.to
                    );
                }
                Ok(0)
            }
            GraphCommand::Relate {
                from,
                to,
                kind,
                weight,
                note,
            } => {
                let mut request = RelationRequest::new(from, to, kind).weight(weight);
                if let Some(note) = note {
                    request = request.note(note);
                }
                let relation = hub.relate_concepts(request)?;
                if as_json {
                    return emit_json(&relation);
                }
                println!(
                    "已保存关系 {}：{} -[{} {:.3}]-> {}",
                    relation.relation_id,
                    relation.from,
                    relation.kind,
                    relation.weight,
                    relation.to
                );
                Ok(0)
            }
            GraphCommand::Unrelate { relation_id } => {
                if !hub.unrelate(&relation_id)? {
                    return Err(Box::new(MemoryError::NotFound(format!(
                        "关系不存在: {relation_id}"
                    ))));
                }
                if as_json {
                    return emit_json(&json!({
                        "deleted": true,
                        "relation_id": relation_id,
                    }));
                }
                println!("已删除关系 {relation_id}");
                Ok(0)
            }
            GraphCommand::Associate {
                query,
                max_hops,
                top_k,
                hop_decay,
                min_score,
                relation_kinds,
                seeds,
                as_of,
                include_archived,
                scopes,
                facts,
                holders,
            } => {
                let mut options = AssociationOptions::new()
                    .max_hops(max_hops)
                    .top_k(top_k)
                    .hop_decay(hop_decay)
                    .min_score(min_score)
                    .relation_kinds(relation_kinds)
                    .seeds(seeds)
                    .include_archived(include_archived);
                if let Some(as_of) = as_of {
                    options = options.as_of(as_of);
                }
                if !scopes.is_empty() || facts || !holders.is_empty() {
                    let mut view = KnowledgeView::new();
                    if !scopes.is_empty() {
                        view = view.scopes(scopes);
                    }
                    if facts {
                        view = view.facts();
                    }
                    for holder in holders {
                        view = view.holder(holder);
                    }
                    options = options.view(view);
                }
                let result = hub.associate(&query, &options)?;
                if as_json {
                    return emit_json(&result);
                }
                println!("种子概念：{:?}", result.seed_concepts);
                for hit in result.concepts {
                    println!(
                        "概念 {}  score={:.4}  hops={}  path={}",
                        hit.concept.concept_id,
                        hit.score,
                        hit.hops,
                        hit.path.join(" → ")
                    );
                }
                for item in result.knowledge {
                    println!(
                        "关联知识 {}  score={:.4}  concepts={:?}  :: {}",
                        item.doc.doc_id,
                        item.score,
                        item.matched_concepts,
                        item.doc.text.replace('\n', " ⏎ ")
                    );
                }
                Ok(0)
            }
        },
        Command::Remember {
            text,
            category,
            scope,
            holder,
            valid_from,
            valid_until,
            importance,
            pinned,
            last_reinforced_at,
            doc_id,
            concepts,
            source,
            provenance,
            verified,
            confidence,
            tags,
            confirm,
        } => {
            let mut request = RememberRequest::new(text, category)
                .verified(verified)
                .scope(scope)
                .importance(importance)
                .pinned(pinned)
                .confirm(confirm);
            if let Some(holder) = holder {
                request = request.holder(holder);
            }
            if let Some(valid_from) = valid_from {
                request = request.valid_from(valid_from);
            }
            if let Some(valid_until) = valid_until {
                request = request.valid_until(valid_until);
            }
            if let Some(last_reinforced_at) = last_reinforced_at {
                request = request.last_reinforced_at(last_reinforced_at);
            }
            if let Some(doc_id) = doc_id {
                request = request.doc_id(doc_id);
            }
            if let Some(source) = source {
                request = request.source(source);
            }
            if let Some(provenance) = provenance {
                request = request.provenance(provenance);
            }
            if let Some(confidence) = confidence {
                request = request.confidence(confidence);
            }
            for tag in tags {
                request = request.tag(tag);
            }
            for concept in concepts {
                request = request.concept(concept);
            }
            let result = hub.remember(request)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(if result.status == RememberStatus::NeedsConfirmation {
                    EXIT_NEEDS_ACTION
                } else {
                    0
                });
            }
            let doc = result.doc.as_ref();
            match result.status {
                ai_game_for_memory::RememberStatus::Created => {
                    let doc = doc.expect("created 一定带 doc");
                    println!(
                        "已写入知识 {} [{}] revision={} {}",
                        doc.doc_id,
                        doc.category,
                        doc.revision,
                        trust_label(doc.verified, doc.provenance)
                    );
                }
                ai_game_for_memory::RememberStatus::Updated => {
                    let doc = doc.expect("updated 一定带 doc");
                    println!(
                        "已更新知识 {} [{}] revision={} {}",
                        doc.doc_id,
                        doc.category,
                        doc.revision,
                        trust_label(doc.verified, doc.provenance)
                    );
                }
                ai_game_for_memory::RememberStatus::Unchanged => {
                    let doc = doc.expect("unchanged 一定带 doc");
                    println!("内容已存在，未改动：{}", doc.doc_id);
                }
                ai_game_for_memory::RememberStatus::NeedsConfirmation => {
                    let doc = doc.expect("needs_confirmation 一定带已有 doc");
                    let reason = match result.conflict_reason {
                        Some(ai_game_for_memory::ConflictReason::ExistingDocId) => {
                            "doc_id 已存在且内容不同"
                        }
                        Some(ai_game_for_memory::ConflictReason::SimilarText) => {
                            "同分类存在高度相似的条目"
                        }
                        None => "冲突",
                    };
                    println!("需要确认：{}", reason);
                    println!("已有条目：{}", doc.doc_id);
                    println!("相似度：{:.4}", result.similarity.unwrap_or(0.0));
                    println!("已有正文：{}", doc.text);
                    println!("本次未写入。确认覆盖 / 更新请加 --confirm 重试。");
                }
            }
            Ok(if result.status == RememberStatus::NeedsConfirmation {
                EXIT_NEEDS_ACTION
            } else {
                0
            })
        }
        Command::Recall {
            query,
            top_k,
            category,
            scopes,
            facts,
            holders,
            mode,
            as_of,
            include_archived,
        } => {
            let mut options = SearchOptions::default().mode(mode);
            if let Some(top_k) = top_k {
                options = options.top_k(top_k);
            }
            if let Some(category) = category {
                options = options.category(category);
            }
            if let Some(as_of) = as_of {
                options = options.as_of(as_of);
            }
            if include_archived {
                options = options.include_archived(true);
            }
            let has_view = !scopes.is_empty() || facts || !holders.is_empty();
            if has_view {
                let mut view = KnowledgeView::new();
                if !scopes.is_empty() {
                    view = view.scopes(scopes);
                }
                if facts {
                    view = view.facts();
                }
                for holder in holders {
                    view = view.holder(holder);
                }
                options = options.view(view);
            }
            let hits = hub.search(&query, &options)?;
            if as_json {
                return emit_json(&hits);
            }
            if hits.is_empty() {
                println!("没有命中。");
                return Ok(0);
            }
            for (index, hit) in hits.iter().enumerate() {
                println!(
                    "{}. [{:.4}] {} · [{}] · {}",
                    index + 1,
                    hit.score,
                    hit.doc_id,
                    hit.category,
                    trust_label(hit.verified, hit.provenance)
                );
                println!("   {}", hit.snippet.replace('\n', " ⏎ "));
            }
            Ok(0)
        }
        Command::Knowledge { command } => match command {
            KnowledgeCommand::List {
                category,
                scopes,
                facts,
                holders,
                as_of,
            } => {
                let has_view = !scopes.is_empty() || facts || !holders.is_empty();
                let mut view = KnowledgeView::new();
                if !scopes.is_empty() {
                    view = view.scopes(scopes);
                }
                if facts {
                    view = view.facts();
                }
                for holder in holders {
                    view = view.holder(holder);
                }
                let docs = if let Some(as_of) = as_of {
                    hub.list_knowledge_in_view_at(category.as_deref(), &view, as_of)?
                } else if has_view {
                    hub.list_knowledge_in_view(category.as_deref(), &view)?
                } else {
                    hub.list_knowledge(category.as_deref())
                };
                if as_json {
                    return emit_json(&docs);
                }
                if docs.is_empty() {
                    println!("（没有知识）");
                    return Ok(0);
                }
                for doc in docs {
                    println!(
                        "{} [{}] {} rev={} :: {}",
                        doc.doc_id,
                        doc.category,
                        trust_label(doc.verified, doc.provenance),
                        doc.revision,
                        doc.text.replace('\n', " ⏎ ")
                    );
                }
                Ok(0)
            }
            KnowledgeCommand::Get { doc_id } => match hub.get_knowledge(&doc_id) {
                Some(doc) => {
                    if as_json {
                        return emit_json(doc);
                    }
                    println!("{}", serde_json::to_string_pretty(doc)?);
                    Ok(0)
                }
                None => Err(Box::new(MemoryError::NotFound(format!(
                    "知识条目不存在: {doc_id}"
                )))),
            },
            KnowledgeCommand::Confirm { doc_id } => {
                let doc = hub.confirm_knowledge(&doc_id)?;
                if as_json {
                    return emit_json(&doc);
                }
                println!(
                    "知识 {}：verified={}，provenance={}，source={}，revision={}",
                    doc.doc_id, doc.verified, doc.provenance, doc.source, doc.revision
                );
                Ok(0)
            }
            KnowledgeCommand::Reinforce { doc_id, game_time } => {
                let doc = hub.reinforce_knowledge(&doc_id, game_time)?;
                if as_json {
                    return emit_json(&doc);
                }
                println!(
                    "已强化知识 {}：importance={}，reinforcement_count={}，status={:?}，revision={}",
                    doc.doc_id,
                    doc.importance,
                    doc.reinforcement_count,
                    doc.status,
                    doc.revision
                );
                Ok(0)
            }
            KnowledgeCommand::Update {
                doc_id,
                category,
                scope,
                holder,
                clear_holder,
                valid_from,
                valid_until,
                clear_valid_from,
                clear_valid_until,
                importance,
                pinned,
                archive,
                activate,
                source,
                provenance,
                verified,
                confidence,
                clear_confidence,
                tags,
                clear_tags,
                concepts,
                clear_concepts,
            } => {
                let mut update = KnowledgeUpdate::new();
                if let Some(category) = category {
                    update = update.category(category);
                }
                if let Some(scope) = scope {
                    update = update.scope(scope);
                }
                if clear_holder {
                    update = update.clear_holder();
                } else if let Some(holder) = holder {
                    update = update.holder(holder);
                }
                if let Some(valid_from) = valid_from {
                    update = update.valid_from(valid_from);
                }
                if let Some(valid_until) = valid_until {
                    update = update.valid_until(valid_until);
                }
                if clear_valid_from {
                    update = update.clear_valid_from();
                }
                if clear_valid_until {
                    update = update.clear_valid_until();
                }
                if let Some(importance) = importance {
                    update = update.importance(importance);
                }
                if let Some(pinned) = pinned {
                    update = update.pinned(pinned);
                }
                if archive {
                    update = update.archive();
                } else if activate {
                    update = update.activate();
                }
                if let Some(source) = source {
                    update = update.source(source);
                }
                if let Some(provenance) = provenance {
                    update = update.provenance(provenance);
                }
                if let Some(verified) = verified {
                    update = update.verified(verified);
                }
                if let Some(confidence) = confidence {
                    update = update.confidence(confidence);
                }
                if clear_confidence {
                    update = update.clear_confidence();
                }
                if clear_tags {
                    update = update.tags(Vec::<String>::new());
                } else if !tags.is_empty() {
                    update = update.tags(tags);
                }
                if clear_concepts {
                    update = update.clear_concepts();
                } else if !concepts.is_empty() {
                    update = update.concepts(concepts);
                }
                let doc = hub.update_knowledge_metadata(&doc_id, update)?;
                if as_json {
                    return emit_json(&doc);
                }
                println!(
                    "已更新知识 {}：category={}，verified={}，provenance={}，revision={}",
                    doc.doc_id, doc.category, doc.verified, doc.provenance, doc.revision
                );
                Ok(0)
            }
            KnowledgeCommand::Remove { doc_id } => {
                let removed = hub.remove_knowledge(&doc_id)?;
                if !removed {
                    return Err(Box::new(MemoryError::NotFound(format!(
                        "知识条目不存在: {doc_id}"
                    ))));
                }
                if as_json {
                    return emit_json(&json!({"deleted": true, "doc_id": doc_id}));
                }
                println!("已删除知识 {doc_id}");
                Ok(0)
            }
        },
        Command::Decide {
            decision,
            risk,
            thesis,
            antithesis,
            irreversible,
            recoverable_via,
        } => {
            let mut request = DecisionRequest::new(decision, risk);
            if let Some(thesis) = thesis {
                request = request.thesis(thesis);
            }
            if let Some(antithesis) = antithesis {
                request = request.antithesis(antithesis);
            }
            if let Some(irreversible) = irreversible {
                request = request.irreversible(irreversible);
            }
            if let Some(recoverable_via) = recoverable_via {
                request = request.recoverable_via(recoverable_via);
            }
            let review = hub.review_decision(request)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&review)?);
                return Ok(match review.outcome {
                    ai_game_for_memory::ReviewOutcome::Approved => 0,
                    ai_game_for_memory::ReviewOutcome::NeedsMoreInfo => EXIT_NEEDS_ACTION,
                    ai_game_for_memory::ReviewOutcome::Rejected => EXIT_REJECTED,
                });
            }
            println!(
                "结论: {}（{}）",
                review.outcome,
                outcome_label(review.outcome)
            );
            println!("decision_id: {}", review.decision_id);
            println!("是否进入审查: {}", review.reviewed);
            println!("是否批准: {}", review.approved);
            println!("说明: {}", review.reason);
            println!(
                "审计（不参与判定）: gate={} thesis_weight={:.4} antithesis_weight={:.4} risk_adjusted_score={:.4}",
                review.audit.gate.as_str(),
                review.audit.thesis_weight,
                review.audit.antithesis_weight,
                review.audit.risk_adjusted_score
            );
            Ok(match review.outcome {
                ai_game_for_memory::ReviewOutcome::Approved => 0,
                ai_game_for_memory::ReviewOutcome::NeedsMoreInfo => EXIT_NEEDS_ACTION,
                ai_game_for_memory::ReviewOutcome::Rejected => EXIT_REJECTED,
            })
        }
        Command::Behavior { command } => match command {
            BehaviorCommand::Register {
                behavior_id,
                pattern,
                description,
                status,
            } => {
                let behavior =
                    hub.register_behavior(&behavior_id, &pattern, &description, status)?;
                if as_json {
                    return emit_json(&behavior);
                }
                println!(
                    "已注册行为 {}，状态 {}",
                    behavior.behavior_id, behavior.status
                );
                Ok(0)
            }
            BehaviorCommand::List { status } => {
                let behaviors = hub.list_behaviors(status);
                if as_json {
                    return emit_json(&behaviors);
                }
                if behaviors.is_empty() {
                    println!("（没有行为模式）");
                    return Ok(0);
                }
                for behavior in behaviors {
                    println!(
                        "{} [{}] {} :: {}",
                        behavior.behavior_id,
                        behavior.status,
                        behavior.pattern,
                        behavior.description
                    );
                }
                Ok(0)
            }
            BehaviorCommand::Get { behavior_id } => match hub.get_behavior(&behavior_id) {
                Some(behavior) => {
                    if as_json {
                        return emit_json(behavior);
                    }
                    println!("{}", serde_json::to_string_pretty(behavior)?);
                    Ok(0)
                }
                None => Err(Box::new(MemoryError::NotFound(format!(
                    "行为模式不存在: {behavior_id}"
                )))),
            },
            BehaviorCommand::Activate { behavior_id } => {
                let ok = hub.activate_behavior(&behavior_id)?;
                report_behavior_status(&hub, as_json, &behavior_id, "已激活（in_progress）", ok)
            }
            BehaviorCommand::Complete { behavior_id } => {
                let ok = hub.complete_behavior(&behavior_id)?;
                report_behavior_status(&hub, as_json, &behavior_id, "已完成（done）", ok)
            }
            BehaviorCommand::Retire { behavior_id } => {
                let ok = hub.retire_behavior(&behavior_id)?;
                report_behavior_status(&hub, as_json, &behavior_id, "已退场（retired）", ok)
            }
        },
        Command::Context { command } => match command {
            ContextCommand::Add { text, source } => {
                let added = hub.add_to_context(&text, &source)?;
                if as_json {
                    return emit_json(&json!({"added": added, "context": hub.context_info()}));
                }
                if added {
                    println!("已加入上下文。");
                } else if text.is_empty() {
                    println!("文本为空，未写入。");
                } else {
                    println!("新条目因上下文预算与优先级被立即淘汰，未保留。");
                }
                let info = hub.context_info();
                println!(
                    "上下文: {}/{} tokens（{} 条）",
                    info.current_tokens, info.max_tokens, info.entry_count
                );
                Ok(0)
            }
            ContextCommand::Info => {
                let info = hub.context_info();
                if as_json {
                    return emit_json(&info);
                }
                println!(
                    "上下文: {}/{} tokens（{:.2}%，{} 条）",
                    info.current_tokens,
                    info.max_tokens,
                    info.usage_ratio * 100.0,
                    info.entry_count
                );
                Ok(0)
            }
            ContextCommand::Show => {
                let text = hub.context_text();
                if as_json {
                    return emit_json(&json!({"text": text}));
                }
                print!("{text}");
                Ok(0)
            }
            ContextCommand::Clear { no_snapshot } => {
                let snapshot_created = !no_snapshot && hub.config().snapshot_on_context_clear;
                let cleared = hub.clear_context(if no_snapshot { Some(false) } else { None })?;
                if as_json {
                    return emit_json(&json!({
                        "tokens_cleared": cleared,
                        "snapshot_created": snapshot_created
                    }));
                }
                println!(
                    "已清空上下文（清除 {cleared} tokens，{}）",
                    if snapshot_created {
                        "已创建清除前快照"
                    } else {
                        "未创建快照"
                    }
                );
                Ok(0)
            }
        },
        Command::Cleanup => {
            let report = hub.full_cleanup()?;
            let code = if report.archival.failed > 0 {
                EXIT_ATTENTION
            } else {
                0
            };
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(code);
            }
            println!(
                "归档: archived={} skipped={} failed={}",
                report.archival.archived, report.archival.skipped, report.archival.failed
            );
            println!("清理过期流水文件: {}", report.expired_staging_removed);
            println!("归档分类: {:?}", report.archival_categories);
            println!("知识分类统计: {:?}", report.knowledge_category_stats);
            println!("事件记忆: {}", report.episodes);
            println!("全量记忆检查点: {}", report.memory_checkpoints);
            println!("概念 / 关系: {} / {}", report.concepts, report.relations);
            println!(
                "上下文: {}/{} tokens；快照数: {}",
                report.context_info.current_tokens,
                report.context_info.max_tokens,
                report.snapshots
            );
            Ok(code)
        }
        Command::Stats => {
            let stats = hub.stats()?;
            if as_json {
                return emit_json(&stats);
            }
            println!("workspace: {}", stats.workspace);
            println!("临时流水: {}", stats.staging_records);
            println!("归档分类: {:?}", stats.archived_by_category);
            println!("快照: {}", stats.snapshots);
            println!(
                "知识文档: {} {:?}",
                stats.knowledge_docs, stats.knowledge_by_category
            );
            println!("事件记忆: {} {:?}", stats.episodes, stats.episodes_by_scope);
            println!(
                "全量记忆检查点: {}；时间线分支: {}（当前 {}）",
                stats.memory_checkpoints, stats.memory_branches, stats.memory_branch
            );
            println!("概念 / 关系: {} / {}", stats.concepts, stats.relations);
            println!("行为模式: {}", stats.behaviors);
            println!(
                "上下文: {}/{} tokens（{} 条）",
                stats.context.current_tokens, stats.context.max_tokens, stats.context.entry_count
            );
            if let Some(file) = stats.active_staging_file {
                println!("当前流水文件: {file}");
            }
            Ok(0)
        }
        Command::Doctor => unreachable!("doctor is handled before opening MemoryHub"),
        Command::ClearAll { yes } => {
            if !yes {
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "refused": true,
                            "error": "confirmation_required",
                            "message": "clear-all 会删除 workspace 里全部记忆数据；确认请加 --yes",
                            "required_flag": "--yes"
                        }))?
                    );
                } else {
                    eprintln!("clear-all 会删除 workspace 里全部记忆数据；确认请加 --yes");
                }
                return Ok(EXIT_ATTENTION);
            }
            let removed = hub.clear_all()?;
            if as_json {
                return emit_json(&json!({"deleted_files": removed}));
            }
            println!("已清空全部记忆数据（删除 {removed} 个文件）。");
            Ok(0)
        }
    }
}
