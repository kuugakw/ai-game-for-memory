mod common;

use std::fs;

use ai_game_for_memory::{
    BehaviorStatus, Config, DecisionRequest, MemoryError, RememberRequest, RiskLevel,
    SearchOptions, StageOptions,
};

use common::{open_hub, temp_workspace};

#[test]
fn workspace_is_exclusively_locked_and_released_on_drop() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    match ai_game_for_memory::MemoryHub::open(dir.path()) {
        Err(MemoryError::Locked(_)) => {}
        Ok(_) => panic!("第二个实例不应能打开同一个 workspace"),
        Err(other) => panic!("expected Locked, got {other:?}"),
    }
    // 第一次打开不受失败的第二次尝试影响
    hub.stage_action("仍然可用", StageOptions::default())
        .unwrap();

    drop(hub);
    let reopened = open_hub(&dir);
    assert_eq!(reopened.read_all_staging().unwrap().len(), 1);
}

#[test]
fn invalid_config_is_rejected_and_does_not_hold_lock() {
    let dir = temp_workspace();
    let config = Config::new(dir.path()).with_rag_top_k(0);
    match ai_game_for_memory::MemoryHub::with_config(config) {
        Err(MemoryError::Config(_)) => {}
        Ok(_) => panic!("expected config error"),
        Err(other) => panic!("expected Config error, got {other:?}"),
    }
    let bad = Config::new(dir.path()).with_context_max_tokens(0);
    assert!(matches!(
        ai_game_for_memory::MemoryHub::with_config(bad),
        Err(MemoryError::Config(_))
    ));
    // 失败的打开不应留下锁
    let _hub = open_hub(&dir);
}

#[test]
fn meta_file_is_created_and_newer_schema_is_rejected() {
    let dir = temp_workspace();
    {
        let _hub = open_hub(&dir);
    }
    let meta_path = dir.path().join("meta.json");
    assert!(meta_path.exists());
    let meta: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&meta_path).unwrap()).unwrap();
    assert_eq!(meta["format"], "ai-game-for-memory");
    assert_eq!(meta["schema_version"], 3);

    let mut newer = meta.clone();
    newer["schema_version"] = serde_json::json!(999);
    fs::write(&meta_path, serde_json::to_vec(&newer).unwrap()).unwrap();
    match ai_game_for_memory::MemoryHub::open(dir.path()) {
        Err(MemoryError::UnsupportedFormat(_)) => {}
        Ok(_) => panic!("不应打开更高版本的格式"),
        Err(other) => panic!("expected UnsupportedFormat, got {other:?}"),
    }

    // 旧版 meta 可在新二进制中打开；成功后升级标记，阻止仍不识别 Episode 的旧写入者。
    let mut older = meta;
    older["schema_version"] = serde_json::json!(1);
    fs::write(&meta_path, serde_json::to_vec(&older).unwrap()).unwrap();
    {
        let _hub = open_hub(&dir);
        let upgraded: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&meta_path).unwrap()).unwrap();
        assert_eq!(upgraded["schema_version"], 3);
        assert_eq!(upgraded["format"], "ai-game-for-memory");
    }
}

#[test]
fn stats_aggregate_every_layer() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    let fresh = hub.stats().unwrap();
    assert_eq!(fresh.staging_records, 0);
    assert_eq!(fresh.snapshots, 0);
    assert_eq!(fresh.knowledge_docs, 0);
    assert_eq!(fresh.behaviors, 0);
    assert!(fresh.archived_by_category.is_empty());
    assert_eq!(fresh.context.entry_count, 0);
    assert!(fresh.active_staging_file.is_none());

    hub.stage_action("动作一", StageOptions::default()).unwrap();
    hub.stage_error("错误一", StageOptions::default()).unwrap();
    hub.process_archival(None).unwrap();
    hub.remember(RememberRequest::new("世界事实一", "world_facts"))
        .unwrap();
    hub.remember(RememberRequest::new("NPC 事实一", "npc_facts"))
        .unwrap();
    hub.create_snapshot("s1", Some(serde_json::json!({"a": 1})), false, None)
        .unwrap();
    hub.register_behavior("b1", "p", "d", BehaviorStatus::InProgress)
        .unwrap();

    let stats = hub.stats().unwrap();
    assert_eq!(stats.staging_records, 2);
    assert_eq!(stats.archived_by_category.get("action_logs"), Some(&1));
    assert_eq!(stats.archived_by_category.get("errors_fixes"), Some(&1));
    assert_eq!(stats.snapshots, 1);
    assert_eq!(stats.knowledge_docs, 2);
    assert_eq!(stats.knowledge_by_category.get("world_facts"), Some(&1));
    assert_eq!(stats.knowledge_by_category.get("npc_facts"), Some(&1));
    assert_eq!(stats.behaviors, 1);
    assert_eq!(stats.context.entry_count, 2);
    assert!(stats.context.current_tokens > 0);
    assert!(stats.active_staging_file.is_some());
    assert_eq!(stats.workspace, dir.path().to_string_lossy());
}

#[test]
fn clear_all_wipes_business_data_but_keeps_hub_usable() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    hub.stage_action("动作", StageOptions::default()).unwrap();
    hub.process_archival(None).unwrap();
    let doc = hub
        .remember(RememberRequest::new("会被清空的知识", "lore"))
        .unwrap()
        .doc
        .unwrap();
    hub.create_snapshot("s", Some(serde_json::json!({"a": 1})), false, None)
        .unwrap();
    hub.register_behavior("b", "p", "d", BehaviorStatus::Done)
        .unwrap();
    hub.add_to_context("会被清空的上下文", "user").unwrap();
    hub.complete_behavior("b").unwrap();
    hub.review_decision(DecisionRequest::new("低风险操作", RiskLevel::Low))
        .unwrap();

    let removed = hub.clear_all().unwrap();
    assert!(removed > 0);
    let stats = hub.stats().unwrap();
    assert_eq!(stats.staging_records, 0);
    assert!(stats.archived_by_category.is_empty());
    assert_eq!(stats.snapshots, 0);
    assert_eq!(stats.knowledge_docs, 0);
    assert_eq!(stats.behaviors, 0);
    assert_eq!(stats.context.current_tokens, 0);
    assert_eq!(stats.context.entry_count, 0);
    assert!(hub.get_knowledge(&doc.doc_id).is_none());
    assert!(hub.list_behaviors(None).is_empty());
    assert!(hub.read_all_staging().unwrap().is_empty());
    assert!(dir.path().join("meta.json").exists(), "meta 保留");

    // 清空后仍然可以继续使用
    hub.stage_action("清空后的新动作", StageOptions::default())
        .unwrap();
    let result = hub
        .remember(RememberRequest::new("清空后的新知识", "lore"))
        .unwrap();
    assert!(result.is_written());
    assert_eq!(hub.stats().unwrap().staging_records, 1);
}

#[test]
fn doctor_reports_healthy_then_finds_corruption() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    let report = hub.doctor().unwrap();
    assert!(report.healthy);
    assert!(report.issues.is_empty());
    assert!(report.checked_files >= 1); // 新 workspace 至少有 meta.json

    hub.stage_action("正常记录", StageOptions::default())
        .unwrap();
    hub.process_archival(None).unwrap();
    let doc = hub
        .remember(RememberRequest::new("正常知识", "lore"))
        .unwrap()
        .doc
        .unwrap();
    hub.create_snapshot(
        "正常快照",
        Some(serde_json::json!({"ok": true})),
        false,
        None,
    )
    .unwrap();
    hub.register_behavior("ok", "p", "d", BehaviorStatus::InProgress)
        .unwrap();
    hub.review_decision(DecisionRequest::new("低风险操作", RiskLevel::Low))
        .unwrap();
    hub.complete_behavior("ok").unwrap();
    let report = hub.doctor().unwrap();
    assert!(report.healthy, "issues: {:?}", report.issues);
    assert!(report.checked_files >= 8);

    // 破坏一篇知识文件（文件名由 doc_id 哈希得出，这里直接在 knowledge 目录找一个 .json 覆盖）
    let knowledge_dir = dir.path().join("knowledge");
    let victim = fs::read_dir(&knowledge_dir)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    fs::write(&victim, b"{ this is not valid json").unwrap();
    let report = hub.doctor().unwrap();
    assert!(!report.healthy);
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.layer == "knowledge" && issue.path.starts_with("knowledge")));
    // 健康打开时的内存状态不受影响；损坏的是磁盘上的文件
    assert!(hub.get_knowledge(&doc.doc_id).is_some());

    // 破坏快照 JSON
    let snapshots_dir = dir.path().join("snapshots");
    let snap = fs::read_dir(&snapshots_dir)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .next()
        .unwrap();
    fs::write(&snap, b"not json").unwrap();
    let report = hub.doctor().unwrap();
    assert!(report.issues.iter().any(|issue| issue.layer == "snapshots"));
}

#[test]
fn reopen_restores_all_layers() {
    let dir = temp_workspace();
    let expected = {
        let mut hub = open_hub(&dir);
        hub.stage_action("重启前的动作", StageOptions::default())
            .unwrap();
        hub.process_archival(None).unwrap();
        let doc = hub
            .remember(RememberRequest::new("重启前的知识：月亮是银色的", "lore"))
            .unwrap()
            .doc
            .unwrap();
        hub.create_snapshot(
            "before_restart",
            Some(serde_json::json!({"step": 7})),
            false,
            None,
        )
        .unwrap();
        hub.register_behavior("persist_me", "p", "d", BehaviorStatus::InProgress)
            .unwrap();
        hub.review_decision(DecisionRequest::new("重启前的决策", RiskLevel::Low))
            .unwrap();
        (doc.doc_id.clone(), hub.context_info().current_tokens)
    };
    let hub = open_hub(&dir);
    assert_eq!(hub.read_all_staging().unwrap().len(), 1);
    assert_eq!(hub.get_archived_count(None).unwrap(), 1);
    assert_eq!(
        hub.get_knowledge(&expected.0).unwrap().text,
        "重启前的知识：月亮是银色的"
    );
    let hits = hub.search("银色月亮", &SearchOptions::default()).unwrap();
    assert_eq!(hits[0].doc_id, expected.0);
    assert_eq!(hub.list_snapshots().unwrap().len(), 1);
    assert!(hub.get_behavior("persist_me").is_some());
    assert_eq!(hub.context_info().current_tokens, expected.1);
    assert_eq!(
        fs::read_dir(dir.path().join("workflow/reviews"))
            .unwrap()
            .count(),
        1
    );
    assert!(hub.doctor().unwrap().healthy);
}

#[test]
fn standalone_doctor_reports_busy_while_hub_active_and_scans_after_close() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    hub.stage_action("写入中的流水", StageOptions::default())
        .unwrap();

    let busy = ai_game_for_memory::diagnose_workspace(dir.path());
    assert!(!busy.healthy);
    assert!(busy.busy);
    assert_eq!(busy.checked_files, 0);
    assert_eq!(busy.issues.len(), 1);
    assert_eq!(busy.issues[0].layer, "workspace");
    assert!(busy.issues[0].message.contains("活跃写者"));

    // 已持有锁的 MemoryHub 自己诊断时不需要再抢共享锁，仍可完整扫描。
    let internal = hub.doctor().unwrap();
    assert!(internal.healthy);
    assert!(!internal.busy);
    assert!(internal.checked_files > 0);

    hub.close().unwrap();
    drop(hub);
    let after = ai_game_for_memory::diagnose_workspace(dir.path());
    assert!(after.healthy, "issues: {:?}", after.issues);
    assert!(!after.busy);
    assert!(after.checked_files > 0);
}
