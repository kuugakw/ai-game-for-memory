use std::fs;

use ai_game_for_memory::{
    util, ArchiveCategory, BehaviorStatus, DecisionRequest, EpisodeRequest, MemoryError, MemoryHub,
    MemoryRestoreOptions, RememberRequest, RiskLevel, StageOptions,
};
use serde_json::json;

fn review_file(dir: &std::path::Path, decision_id: &str) -> std::path::PathBuf {
    dir.join("workflow")
        .join("reviews")
        .join(format!("{}.json", util::safe_stem(decision_id, "decision")))
}

fn json_count(dir: &std::path::Path) -> usize {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                .count()
        })
        .unwrap_or(0)
}

#[test]
fn memory_checkpoint_restores_all_layers_and_reloads_memory() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.stage_action("进入首领房间", StageOptions::default())
        .unwrap();
    assert_eq!(hub.process_archival(None).unwrap().archived, 1);
    let fact = hub
        .remember(
            RememberRequest::new("首领的护盾怕冰", "world_facts")
                .doc_id("fact_before")
                .verified(true),
        )
        .unwrap()
        .doc
        .unwrap();
    let episode = hub
        .record_episode(
            EpisodeRequest::new(10, "在门口发现冰霜符文")
                .episode_id("episode_before")
                .location("首领房间"),
        )
        .unwrap();
    let behavior = hub
        .register_behavior(
            "use_ice",
            "先破盾，再输出",
            "首领战策略",
            BehaviorStatus::InProgress,
        )
        .unwrap();
    let review = hub
        .review_decision(
            DecisionRequest::new("打开冰封的大门", RiskLevel::High)
                .thesis("能找到首领")
                .antithesis("可能触发陷阱")
                .irreversible(false)
                .recoverable_via("读取 before_boss 存档"),
        )
        .unwrap();
    let snapshot = hub
        .create_snapshot(
            "before_boss",
            Some(json!({"hp": 100, "room": "boss"})),
            true,
            Some(json!({"by": "test"})),
        )
        .unwrap();
    hub.add_to_context("关键承诺：救出 Ellie", "dialogue")
        .unwrap();
    let context_before = hub.context_text();
    let before_stats = hub.stats().unwrap();
    assert_eq!(before_stats.knowledge_docs, 1);
    assert_eq!(before_stats.episodes, 1);
    let review_before_path = review_file(dir.path(), &review.decision_id);
    assert!(review_before_path.is_file());

    let checkpoint = hub
        .create_memory_checkpoint("boss_before", Some("首领战前的完整记忆"))
        .unwrap();
    assert_eq!(checkpoint.branch, "main");
    assert_eq!(checkpoint.parent_checkpoint_id, None);
    assert_eq!(checkpoint.sequence, 1);
    assert!(checkpoint.file_count >= 7);
    assert!(checkpoint.total_bytes > 0);
    assert_eq!(hub.current_memory_branch(), "main");
    assert_eq!(hub.list_memory_checkpoints(), vec![checkpoint.clone()]);

    // 在检查点之后改动每一层，形成一条“不该泄漏回来”的时间线。
    hub.stage_error("首领战失败", StageOptions::default())
        .unwrap();
    assert_eq!(hub.process_archival(None).unwrap().archived, 1);
    let after_fact = hub
        .remember(RememberRequest::new("首领已经被击败", "world_facts").doc_id("fact_after"))
        .unwrap()
        .doc
        .unwrap();
    assert!(hub.remove_knowledge(&fact.doc_id).unwrap());
    hub.record_episode(
        EpisodeRequest::new(20, "角色在首领房间倒下")
            .episode_id("episode_after")
            .location("首领房间"),
    )
    .unwrap();
    assert!(hub.remove_episode(&episode.episode_id).unwrap());
    assert!(hub.complete_behavior(&behavior.behavior_id).unwrap());
    let review_after = hub
        .review_decision(DecisionRequest::new("重试首领战", RiskLevel::Low))
        .unwrap();
    let review_after_path = review_file(dir.path(), &review_after.decision_id);
    assert!(review_after_path.is_file());
    assert!(hub.delete_snapshot(&snapshot.snapshot_id).unwrap());
    hub.add_to_context("检查点之后新增的上下文", "dialogue")
        .unwrap();
    assert!(hub.get_knowledge(&fact.doc_id).is_none());
    assert!(hub.get_knowledge(&after_fact.doc_id).is_some());
    assert!(hub.get_episode(&episode.episode_id).is_none());
    assert_eq!(
        hub.get_behavior(&behavior.behavior_id).unwrap().status,
        BehaviorStatus::Done
    );

    let report = hub
        .restore_memory_checkpoint(&checkpoint.checkpoint_id, MemoryRestoreOptions::default())
        .unwrap();
    assert_eq!(report.checkpoint_id, checkpoint.checkpoint_id);
    assert_eq!(report.previous_branch, "main");
    assert_eq!(report.branch, "main");
    assert_eq!(report.files_restored, checkpoint.file_count);
    assert_eq!(report.bytes_restored, checkpoint.total_bytes);
    let safety = report.safety_checkpoint.expect("默认应自动保护当前状态");
    assert_eq!(safety.name, "before-restore-boss_before");
    assert_eq!(safety.branch, "main");
    assert_eq!(
        safety.parent_checkpoint_id.as_deref(),
        Some(checkpoint.checkpoint_id.as_str())
    );
    assert_eq!(safety.sequence, 2);

    // 所有业务层回到检查点状态，索引也随新 Store 重建。
    let staging = hub.read_all_staging().unwrap();
    assert_eq!(staging.len(), 1);
    assert_eq!(staging[0].content, "进入首领房间");
    assert_eq!(
        hub.get_archived_count(Some(ArchiveCategory::ErrorsFixes))
            .unwrap(),
        0
    );
    assert_eq!(
        hub.get_archived_count(Some(ArchiveCategory::ActionLogs))
            .unwrap(),
        1
    );
    assert!(hub.get_knowledge(&fact.doc_id).is_some());
    assert!(hub.get_knowledge(&after_fact.doc_id).is_none());
    assert!(hub.search("击败", &Default::default()).unwrap().is_empty());
    assert!(hub.get_episode(&episode.episode_id).is_some());
    assert!(hub.get_episode("episode_after").is_none());
    assert_eq!(hub.episode_count(), 1);
    assert_eq!(
        hub.get_behavior(&behavior.behavior_id).unwrap().status,
        BehaviorStatus::InProgress
    );
    assert!(review_before_path.is_file());
    assert!(!review_after_path.exists());
    assert_eq!(json_count(&dir.path().join("workflow/reviews")), 1);
    assert!(hub.load_snapshot(&snapshot.snapshot_id).unwrap().is_some());
    assert_eq!(hub.list_snapshots().unwrap().len(), 1);
    assert_eq!(hub.context_text(), context_before);
    let restored_stats = hub.stats().unwrap();
    assert_eq!(restored_stats.knowledge_docs, before_stats.knowledge_docs);
    assert_eq!(restored_stats.episodes, before_stats.episodes);
    assert_eq!(restored_stats.snapshots, before_stats.snapshots);
    assert_eq!(restored_stats.memory_checkpoints, 2);
    assert_eq!(restored_stats.memory_branches, 1);
    assert_eq!(restored_stats.memory_branch, "main");
    let branches = hub.list_memory_branches();
    assert_eq!(branches.len(), 1);
    assert_eq!(
        branches[0].head_checkpoint_id.as_deref(),
        Some(checkpoint.checkpoint_id.as_str())
    );
    assert!(hub.get_memory_checkpoint(&safety.checkpoint_id).is_some());

    // 重启以后恢复出的磁盘状态和自动保护检查点仍可读取。
    hub.close().unwrap();
    drop(hub);
    let reopened = MemoryHub::open(dir.path()).unwrap();
    assert_eq!(reopened.current_memory_branch(), "main");
    assert!(reopened.get_knowledge(&fact.doc_id).is_some());
    assert!(reopened.get_episode(&episode.episode_id).is_some());
    assert!(reopened
        .load_snapshot(&snapshot.snapshot_id)
        .unwrap()
        .is_some());
    assert_eq!(reopened.context_text(), context_before);
    assert_eq!(reopened.list_memory_checkpoints().len(), 2);
    assert_eq!(
        reopened
            .get_memory_checkpoint(&safety.checkpoint_id)
            .unwrap()
            .file_count,
        safety.file_count
    );
}

#[test]
fn forks_retain_independent_timelines_and_branch_heads() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.remember(RememberRequest::new("世界事实 A", "lore").doc_id("a"))
        .unwrap();
    let base = hub.create_memory_checkpoint("base", None).unwrap();
    hub.remember(RememberRequest::new("主时间线事实 B", "lore").doc_id("b"))
        .unwrap();

    let fork = hub
        .restore_memory_checkpoint(
            "base",
            MemoryRestoreOptions::new()
                .branch("what-if")
                .save_current(false),
        )
        .unwrap();
    assert_eq!(fork.previous_branch, "main");
    assert_eq!(fork.branch, "what-if");
    assert!(fork.safety_checkpoint.is_none());
    assert!(hub.get_knowledge("a").is_some());
    assert!(
        hub.get_knowledge("b").is_none(),
        "分支起点不能带入主线的后续写入"
    );
    assert_eq!(hub.current_memory_branch(), "what-if");

    let branches = hub.list_memory_branches();
    let main_branch = branches
        .iter()
        .find(|branch| branch.name == "main")
        .unwrap();
    let fork_branch = branches
        .iter()
        .find(|branch| branch.name == "what-if")
        .unwrap();
    assert_eq!(
        main_branch.head_checkpoint_id.as_deref(),
        Some(base.checkpoint_id.as_str())
    );
    assert_eq!(
        fork_branch.head_checkpoint_id.as_deref(),
        Some(base.checkpoint_id.as_str())
    );
    assert_eq!(
        fork_branch.forked_from_checkpoint_id.as_deref(),
        Some(base.checkpoint_id.as_str())
    );

    hub.remember(RememberRequest::new("假想分支事实 C", "lore").doc_id("c"))
        .unwrap();
    let fork_change = hub
        .create_memory_checkpoint("fork-change", Some("only on what-if"))
        .unwrap();
    assert_eq!(fork_change.branch, "what-if");
    assert_eq!(
        fork_change.parent_checkpoint_id.as_deref(),
        Some(base.checkpoint_id.as_str())
    );
    assert_eq!(fork_change.sequence, 2);

    let back_main = hub
        .restore_memory_checkpoint(
            &base.checkpoint_id,
            MemoryRestoreOptions::new().save_current(false),
        )
        .unwrap();
    assert_eq!(back_main.previous_branch, "what-if");
    assert_eq!(back_main.branch, "main");
    assert!(hub.get_knowledge("a").is_some());
    assert!(hub.get_knowledge("c").is_none());

    hub.remember(RememberRequest::new("主线事实 D", "lore").doc_id("d"))
        .unwrap();
    let main_change = hub.create_memory_checkpoint("main-change", None).unwrap();
    assert_eq!(main_change.branch, "main");
    assert_eq!(
        main_change.parent_checkpoint_id.as_deref(),
        Some(base.checkpoint_id.as_str())
    );
    assert_eq!(main_change.sequence, 3);
    let original_main_head = hub
        .list_memory_branches()
        .into_iter()
        .find(|branch| branch.name == "main")
        .unwrap()
        .head_checkpoint_id;
    assert_eq!(
        original_main_head.as_deref(),
        Some(main_change.checkpoint_id.as_str())
    );

    let back_fork = hub
        .restore_memory_checkpoint(
            "fork-change",
            MemoryRestoreOptions::new().save_current(false),
        )
        .unwrap();
    assert_eq!(back_fork.previous_branch, "main");
    assert_eq!(back_fork.branch, "what-if");
    assert!(hub.get_knowledge("a").is_some());
    assert!(hub.get_knowledge("c").is_some());
    assert!(hub.get_knowledge("d").is_none());
    assert_eq!(hub.episode_count(), 0);

    hub.restore_memory_checkpoint(
        "main-change",
        MemoryRestoreOptions::new().save_current(false),
    )
    .unwrap();
    assert_eq!(hub.current_memory_branch(), "main");
    assert!(hub.get_knowledge("a").is_some());
    assert!(hub.get_knowledge("d").is_some());
    assert!(hub.get_knowledge("c").is_none());

    // 重写主线头后，被遗弃的较新检查点可删除；被引用为父或分支头的仍受保护。
    let abandoned = hub.create_memory_checkpoint("abandoned", None).unwrap();
    hub.restore_memory_checkpoint(
        &main_change.checkpoint_id,
        MemoryRestoreOptions::new().save_current(false),
    )
    .unwrap();
    assert!(matches!(
        hub.delete_memory_checkpoint(&main_change.checkpoint_id),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        hub.delete_memory_checkpoint(&base.checkpoint_id),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(hub
        .delete_memory_checkpoint(&abandoned.checkpoint_id)
        .unwrap());
    assert!(!hub
        .delete_memory_checkpoint(&abandoned.checkpoint_id)
        .unwrap());
    assert!(hub
        .get_memory_checkpoint(&abandoned.checkpoint_id)
        .is_none());
    let branches = hub.list_memory_branches();
    assert_eq!(
        branches
            .iter()
            .find(|branch| branch.name == "main")
            .unwrap()
            .head_checkpoint_id
            .as_deref(),
        Some(main_change.checkpoint_id.as_str())
    );
    assert_eq!(
        branches
            .iter()
            .find(|branch| branch.name == "what-if")
            .unwrap()
            .head_checkpoint_id
            .as_deref(),
        Some(fork_change.checkpoint_id.as_str())
    );
}

#[test]
fn corrupted_checkpoint_is_reported_and_never_partially_restored() {
    let dir = tempfile::tempdir().unwrap();
    let checkpoint_id;
    {
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        hub.remember(RememberRequest::new("不可丢失的事实", "lore").doc_id("keep"))
            .unwrap();
        let checkpoint = hub.create_memory_checkpoint("corrupt_me", None).unwrap();
        checkpoint_id = checkpoint.checkpoint_id;
        hub.close().unwrap();
    }
    let data_file = dir
        .path()
        .join("checkpoints")
        .join(&checkpoint_id)
        .join("data")
        .join("knowledge");
    let path = fs::read_dir(&data_file)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut bytes = fs::read(&path).unwrap();
    bytes[0] ^= 0xff;
    fs::write(&path, bytes).unwrap();

    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let doctor = hub.doctor().unwrap();
    assert!(!doctor.healthy);
    assert!(doctor
        .issues
        .iter()
        .any(|issue| issue.layer == "memory_checkpoints" && issue.message.contains("SHA-256")));
    let error = hub
        .restore_memory_checkpoint(
            &checkpoint_id,
            MemoryRestoreOptions::new().save_current(false),
        )
        .unwrap_err();
    assert!(matches!(error, MemoryError::Corrupt(_)), "{error:?}");
    assert!(hub.get_knowledge("keep").is_some());
    assert_eq!(hub.list_memory_checkpoints().len(), 1);
    assert!(!dir.path().join(".agfm-restore-tx").exists());
    assert!(hub.get_memory_checkpoint(&checkpoint_id).is_some());
}

#[test]
fn corrupt_checkpoint_manifest_does_not_block_the_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let checkpoint_id;
    {
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        hub.remember(RememberRequest::new("主数据必须仍可读取", "lore").doc_id("keep"))
            .unwrap();
        let checkpoint = hub.create_memory_checkpoint("bad_manifest", None).unwrap();
        checkpoint_id = checkpoint.checkpoint_id;
        hub.close().unwrap();
    }
    fs::write(
        dir.path()
            .join("checkpoints")
            .join(&checkpoint_id)
            .join("manifest.json"),
        b"{not json",
    )
    .unwrap();

    let mut hub = MemoryHub::open(dir.path()).unwrap();
    assert!(hub.get_knowledge("keep").is_some());
    assert!(hub.list_memory_checkpoints().is_empty());
    assert_eq!(hub.current_memory_branch(), "main");
    let report = hub.doctor().unwrap();
    assert!(!report.healthy);
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.layer == "memory_checkpoints"));
    // 损坏的检查点不应让整个 workspace 无法继续保存新状态。
    let replacement = hub
        .create_memory_checkpoint("new_clean_baseline", None)
        .unwrap();
    assert_eq!(replacement.branch, "main");
    assert_eq!(replacement.parent_checkpoint_id, None);
    assert_eq!(hub.list_memory_checkpoints(), vec![replacement]);
}

#[test]
fn clear_all_removes_checkpoints_and_resets_branch_registry() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.remember(RememberRequest::new("清空前的事实", "lore"))
        .unwrap();
    hub.create_memory_checkpoint("before_clear", None).unwrap();
    assert_eq!(hub.stats().unwrap().memory_checkpoints, 1);
    assert!(hub.clear_all().unwrap() >= 1);
    assert!(hub.list_memory_checkpoints().is_empty());
    assert_eq!(hub.current_memory_branch(), "main");
    let branches = hub.list_memory_branches();
    assert_eq!(branches.len(), 1);
    assert_eq!(branches[0].name, "main");
    assert_eq!(branches[0].head_checkpoint_id, None);
    let stats = hub.stats().unwrap();
    assert_eq!(stats.memory_checkpoints, 0);
    assert_eq!(stats.memory_branches, 1);
    assert_eq!(stats.memory_branch, "main");
    assert!(dir.path().join("checkpoints").is_dir());
    hub.close().unwrap();
    drop(hub);
    let reopened = MemoryHub::open(dir.path()).unwrap();
    assert!(reopened.list_memory_checkpoints().is_empty());
    assert_eq!(reopened.current_memory_branch(), "main");
    assert_eq!(reopened.knowledge_stats().len(), 0);
}

#[test]
fn restore_validates_target_and_new_branch_before_creating_safety_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let base = hub.create_memory_checkpoint("base", None).unwrap();
    assert!(matches!(
        hub.restore_memory_checkpoint("missing", MemoryRestoreOptions::default()),
        Err(MemoryError::NotFound(_))
    ));
    assert!(matches!(
        hub.restore_memory_checkpoint(
            &base.checkpoint_id,
            MemoryRestoreOptions::new().branch("main")
        ),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        hub.restore_memory_checkpoint(
            &base.checkpoint_id,
            MemoryRestoreOptions::new().branch("   ")
        ),
        Err(MemoryError::InvalidInput(_))
    ));
    assert_eq!(
        hub.list_memory_checkpoints().len(),
        1,
        "无效目标或分支不应先产生自动保护检查点"
    );
    assert_eq!(hub.current_memory_branch(), "main");
    assert_eq!(hub.get_memory_checkpoint(&base.checkpoint_id), Some(base));
}
