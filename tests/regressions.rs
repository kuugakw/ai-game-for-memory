mod common;

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use ai_game_for_memory::{
    diagnose_workspace, BehaviorStatus, DecisionRequest, MemoryError, RememberRequest,
    RememberStatus, RiskLevel, SearchMode, SearchOptions, StageOptions,
};

use common::{open_hub, open_hub_with, temp_workspace};

#[test]
fn cleanup_keeps_staging_with_corrupt_lines() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    hub.stage_action("当前有效记录", StageOptions::default())
        .unwrap();
    let active = PathBuf::from(hub.stats().unwrap().active_staging_file.unwrap());

    // 故意放进非活动的旧文件：当前活动文件本来就被清理逻辑跳过，不能用来验证坏行保护。
    let path = dir
        .path()
        .join("staging")
        .join("staging_20200101T0000.jsonl");
    fs::write(&path, "this is not json\n").unwrap();

    let old = SystemTime::now() - Duration::from_secs(30 * 86_400);
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(old).unwrap();
    drop(file);

    let report = hub.full_cleanup().unwrap();
    assert_eq!(report.archival.archived, 1);
    assert_eq!(report.archival.failed, 1);
    assert_eq!(report.expired_staging_removed, 0);
    assert!(path.exists(), "含坏行的 staging 不能被过期清理删除");
    assert!(active.exists(), "当前活动文件仍保留");
    let doctor = hub.doctor().unwrap();
    assert!(!doctor.healthy);
    assert!(doctor
        .issues
        .iter()
        .any(|issue| issue.layer == "staging" && issue.line == Some(1)));
}

#[test]
fn truncated_utf8_tail_is_only_a_bad_line_and_staging_recovers() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    hub.stage_action("正常记录", StageOptions::default())
        .unwrap();
    let path = PathBuf::from(hub.stats().unwrap().active_staging_file.unwrap());
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(&[0xE4, 0xB8]).unwrap();
    drop(file);

    let scan = hub.scan_staging().unwrap();
    assert_eq!(scan.records.len(), 1);
    assert_eq!(scan.corrupt.len(), 1);
    assert_eq!(scan.corrupt[0].line, 2);
    assert!(!hub.doctor().unwrap().healthy);
    drop(hub);

    let mut reopened = open_hub(&dir);
    let next = reopened
        .stage_action("截断尾巴之后仍可追加", StageOptions::default())
        .unwrap();
    assert_eq!(next.entry_index, 2);
    let scan = reopened.scan_staging().unwrap();
    assert_eq!(scan.records.len(), 2);
    assert_eq!(scan.corrupt.len(), 1);
    assert!(scan
        .records
        .iter()
        .any(|record| record.content == "截断尾巴之后仍可追加"));
}

#[test]
fn context_and_stage_rollback_when_context_cannot_be_saved() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    let context_path = dir.path().join("context_state.json");
    fs::create_dir(&context_path).unwrap();

    assert!(hub.add_to_context("不会落盘的条目", "user").is_err());
    assert_eq!(hub.context_info().entry_count, 0);
    assert_eq!(hub.context_text(), "");

    assert!(hub
        .stage_action("不会留下幽灵流水", StageOptions::default())
        .is_err());
    assert_eq!(hub.read_all_staging().unwrap().len(), 0);
    assert_eq!(hub.context_info().entry_count, 0);

    fs::remove_dir(&context_path).unwrap();
    let record = hub
        .stage_action("第一条真正成功的记录", StageOptions::default())
        .unwrap();
    assert_eq!(record.entry_index, 0);
    assert_eq!(hub.read_all_staging().unwrap().len(), 1);
    assert_eq!(hub.context_info().entry_count, 1);

    // clear 保存失败也不能先把内存清空。
    fs::remove_file(&context_path).unwrap();
    fs::create_dir(&context_path).unwrap();
    assert!(hub.clear_context(Some(false)).is_err());
    assert_eq!(hub.context_info().entry_count, 1);
    fs::remove_dir(&context_path).unwrap();
    assert!(hub.clear_context(Some(false)).unwrap() > 0);
    assert_eq!(hub.context_info().entry_count, 0);
}

#[test]
fn clear_context_rolls_back_auto_snapshot_when_clear_cannot_be_saved() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    hub.add_to_context("保留这条上下文", "user").unwrap();
    let context_path = dir.path().join("context_state.json");
    fs::remove_file(&context_path).unwrap();
    fs::create_dir(&context_path).unwrap();

    assert!(hub.clear_context(Some(true)).is_err());
    assert_eq!(hub.context_info().entry_count, 1);
    assert!(
        hub.list_snapshots().unwrap().is_empty(),
        "清空失败时不应留下自动快照"
    );

    fs::remove_dir(&context_path).unwrap();
    assert!(hub.clear_context(Some(true)).unwrap() > 0);
    assert_eq!(hub.context_info().entry_count, 0);
    assert_eq!(hub.list_snapshots().unwrap().len(), 1);
}

#[test]
fn duplicate_staging_lines_in_same_scan_are_archived_once() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    hub.stage_action("重复行测试", StageOptions::default())
        .unwrap();
    let path = PathBuf::from(hub.stats().unwrap().active_staging_file.unwrap());
    let line = fs::read_to_string(&path).unwrap();
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(line.as_bytes()).unwrap();
    drop(file);
    assert_eq!(hub.scan_staging().unwrap().records.len(), 2);

    let stats = hub.process_archival(None).unwrap();
    assert_eq!(stats.archived, 1);
    assert_eq!(stats.skipped, 1);
    assert_eq!(hub.get_archived_count(None).unwrap(), 1);
}

#[test]
fn decision_ids_use_64_bit_tokens_and_do_not_repeat() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    let first = hub
        .review_decision(DecisionRequest::new("低风险操作一", RiskLevel::Low))
        .unwrap();
    let second = hub
        .review_decision(DecisionRequest::new("低风险操作二", RiskLevel::Low))
        .unwrap();
    assert_eq!(
        first.decision_id.strip_prefix("decision_").unwrap().len(),
        16
    );
    assert_ne!(first.decision_id, second.decision_id);
    assert!(first
        .decision_id
        .chars()
        .skip("decision_".len())
        .all(|ch| ch.is_ascii_hexdigit()));
}

#[test]
fn knowledge_remove_failure_keeps_memory_and_disk_consistent() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    let doc = hub
        .remember(RememberRequest::new("alpha fact for removal", "facts"))
        .unwrap()
        .doc
        .unwrap();

    let knowledge_dir = dir.path().join("knowledge");
    let stored = fs::read_dir(&knowledge_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .next()
        .unwrap();
    let backup = dir.path().join("facts.backup");
    fs::rename(&stored, &backup).unwrap();
    fs::create_dir(&stored).unwrap();

    assert!(hub.remove_knowledge(&doc.doc_id).is_err());
    assert!(hub.get_knowledge(&doc.doc_id).is_some());
    assert_eq!(hub.list_knowledge(None).len(), 1);
    assert!(!hub
        .search("alpha", &SearchOptions::default())
        .unwrap()
        .is_empty());

    fs::remove_dir(&stored).unwrap();
    fs::rename(&backup, &stored).unwrap();
    drop(hub);
    let reopened = open_hub(&dir);
    assert!(reopened.get_knowledge(&doc.doc_id).is_some());
}

#[test]
fn behavior_transition_log_failure_rolls_back_status() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    hub.register_behavior("greet", "wave", "", BehaviorStatus::InProgress)
        .unwrap();
    let log = dir.path().join("workflow").join("transitions.log");
    fs::create_dir(&log).unwrap();

    assert!(hub.complete_behavior("greet").is_err());
    assert_eq!(
        hub.get_behavior("greet").unwrap().status,
        BehaviorStatus::InProgress
    );
    drop(hub);
    let mut reopened = open_hub(&dir);
    assert_eq!(
        reopened.get_behavior("greet").unwrap().status,
        BehaviorStatus::InProgress
    );

    fs::remove_dir(&log).unwrap();
    assert!(reopened.complete_behavior("greet").unwrap());
    let records: Vec<serde_json::Value> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["from"], "in_progress");
    assert_eq!(records[0]["to"], "done");
}

#[test]
fn pending_behavior_transition_is_recovered_without_duplicate_log_entries() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    hub.register_behavior("greet", "wave", "", BehaviorStatus::InProgress)
        .unwrap();
    drop(hub);
    let behaviors_dir = dir.path().join("workflow").join("behaviors");
    let log_path = dir.path().join("workflow").join("transitions.log");
    let behavior_path = fs::read_dir(&behaviors_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .next()
        .unwrap();

    // 模拟崩溃窗口一：新状态和 pending 已落盘，日志还没有写。
    let mut behavior: serde_json::Value =
        serde_json::from_slice(&fs::read(&behavior_path).unwrap()).unwrap();
    behavior["status"] = serde_json::json!("done");
    behavior["pending_transition"] = serde_json::json!({
        "transition_id": "tx-recover-missing-log",
        "timestamp": "2026-12-17T21:00:00.000+08:00",
        "behavior_id": "greet",
        "from": "in_progress",
        "to": "done"
    });
    fs::write(
        &behavior_path,
        serde_json::to_vec_pretty(&behavior).unwrap(),
    )
    .unwrap();

    let hub = open_hub(&dir);
    let recovered = hub.get_behavior("greet").unwrap();
    assert_eq!(recovered.status, BehaviorStatus::Done);
    assert!(recovered.pending_transition.is_none());
    let records: Vec<serde_json::Value> = fs::read_to_string(&log_path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["transition_id"], "tx-recover-missing-log");
    drop(hub);

    // 模拟崩溃窗口二：日志已写，但 pending 标记还没来得及清除。
    let mut behavior: serde_json::Value =
        serde_json::from_slice(&fs::read(&behavior_path).unwrap()).unwrap();
    behavior["status"] = serde_json::json!("retired");
    behavior["pending_transition"] = serde_json::json!({
        "transition_id": "tx-recover-log-present",
        "timestamp": "2026-12-17T21:00:01.000+08:00",
        "behavior_id": "greet",
        "from": "done",
        "to": "retired"
    });
    fs::write(
        &behavior_path,
        serde_json::to_vec_pretty(&behavior).unwrap(),
    )
    .unwrap();
    let transition = serde_json::json!({
        "transition_id": "tx-recover-log-present",
        "timestamp": "2026-12-17T21:00:01.000+08:00",
        "behavior_id": "greet",
        "from": "done",
        "to": "retired"
    });
    let mut log = fs::OpenOptions::new().append(true).open(&log_path).unwrap();
    writeln!(log, "{}", serde_json::to_string(&transition).unwrap()).unwrap();
    drop(log);

    let hub = open_hub(&dir);
    let recovered = hub.get_behavior("greet").unwrap();
    assert_eq!(recovered.status, BehaviorStatus::Retired);
    assert!(recovered.pending_transition.is_none());
    assert_eq!(fs::read_to_string(&log_path).unwrap().lines().count(), 2);
}

#[test]
fn conflict_threshold_zero_keeps_exact_dedup_but_disables_similar_block() {
    let dir = temp_workspace();
    let mut hub = open_hub_with(&dir, |config| config.with_conflict_threshold(0.0));
    let first = hub
        .remember(RememberRequest::new("玩家的 HP 上限是 100", "world_facts"))
        .unwrap();
    assert_eq!(first.status, RememberStatus::Created);
    let id = first.doc.unwrap().doc_id;

    let again = hub
        .remember(RememberRequest::new("玩家的 HP 上限是 100", "world_facts"))
        .unwrap();
    assert_eq!(again.status, RememberStatus::Unchanged);
    assert_eq!(again.doc.unwrap().doc_id, id);
    assert_eq!(hub.list_knowledge(None).len(), 1);

    let similar = hub
        .remember(RememberRequest::new("玩家的 HP 上限是 200", "world_facts"))
        .unwrap();
    assert_eq!(similar.status, RememberStatus::Created);
    assert_eq!(hub.list_knowledge(None).len(), 2);
}

#[test]
fn external_query_vectors_are_validated_and_must_match_dimensions() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    hub.remember(RememberRequest::new("alpha semantic fact", "facts").vector(vec![1.0, 0.0]))
        .unwrap();
    assert!(matches!(
        hub.remember(
            RememberRequest::new("beta semantic fact", "facts").vector(vec![1.0, 0.0, 0.0])
        ),
        Err(MemoryError::InvalidInput(_))
    ));
    assert_eq!(hub.list_knowledge(None).len(), 1);

    assert!(matches!(
        hub.search("alpha", &SearchOptions::default().query_vector(vec![])),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        hub.search(
            "alpha",
            &SearchOptions::default().query_vector(vec![f32::NAN, 1.0])
        ),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        hub.search(
            "alpha",
            &SearchOptions::default().query_vector(vec![1.0, 0.0, 100.0])
        ),
        Err(MemoryError::InvalidInput(_))
    ));

    let hits = hub
        .search(
            "alpha",
            &SearchOptions::default()
                .mode(SearchMode::Vector)
                .query_vector(vec![1.0, 0.0]),
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].vector_score > 0.999);
}

#[test]
fn zero_hybrid_vector_weight_emits_no_zero_score_vector_hits() {
    let dir = temp_workspace();
    let mut hub = open_hub_with(&dir, |config| config.with_hybrid_vector_weight(0.0));
    hub.remember(RememberRequest::new("alpha semantic fact", "facts").vector(vec![1.0, 0.0]))
        .unwrap();
    let hits = hub
        .search(
            "unrelatedquery",
            &SearchOptions::default().query_vector(vec![1.0, 0.0]),
        )
        .unwrap();
    assert!(hits.is_empty(), "weight=0 时不应返回纯向量命中: {hits:?}");
}

#[test]
fn tiny_eviction_ratio_still_respects_context_limit() {
    let dir = temp_workspace();
    let mut hub = open_hub_with(&dir, |config| {
        config
            .with_context_max_tokens(24)
            .with_context_eviction_ratio(1e-17)
    });
    for index in 0..20 {
        hub.add_to_context(&format!("message {index}"), "test")
            .unwrap();
        assert!(
            hub.context_info().current_tokens <= hub.context_info().max_tokens,
            "上下文超过上限: {:?}",
            hub.context_info()
        );
    }
}

#[test]
fn snapshot_latest_uses_embedded_time_not_file_mtime() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    let first = hub
        .create_snapshot("cp", Some(serde_json::json!({"n": 1})), false, None)
        .unwrap();
    let second = hub
        .create_snapshot("cp", Some(serde_json::json!({"n": 2})), false, None)
        .unwrap();
    let file = fs::OpenOptions::new()
        .write(true)
        .open(&first.file_path)
        .unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    drop(file);

    assert_eq!(
        hub.restore_snapshot("cp").unwrap(),
        Some(serde_json::json!({"n": 2}))
    );
    let listed = hub.list_snapshots().unwrap();
    assert_eq!(listed.last().unwrap().snapshot_id, second.snapshot_id);
}

#[test]
fn snapshot_recency_keeps_milliseconds_and_timezone_instant() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    let earlier = hub
        .create_snapshot("zeta", Some(serde_json::json!({"n": 1})), false, None)
        .unwrap();
    let later = hub
        .create_snapshot("alpha", Some(serde_json::json!({"n": 2})), false, None)
        .unwrap();

    // 同一 UTC 秒内，zeta 的本地钟面反而更大（+08）；旧实现截断到秒并按 ID 字典序，
    // 会把后创建的 alpha 排到前面。排序必须用带偏移的绝对时刻与毫秒精度。
    for (meta, timestamp) in [
        (&earlier, "2026-12-20T08:30:00.100+08:00"),
        (&later, "2026-12-20T00:30:00.900+00:00"),
    ] {
        let mut snapshot: serde_json::Value =
            serde_json::from_slice(&fs::read(&meta.file_path).unwrap()).unwrap();
        snapshot["timestamp"] = serde_json::json!(timestamp);
        fs::write(&meta.file_path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    }

    let listed = hub.list_snapshots().unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|meta| meta.snapshot_id.as_str())
            .collect::<Vec<_>>(),
        [earlier.snapshot_id.as_str(), later.snapshot_id.as_str()]
    );
    assert_eq!(listed.last().unwrap().snapshot_id, later.snapshot_id);
    assert_eq!(
        hub.load_snapshot("alpha").unwrap().unwrap().snapshot_id,
        later.snapshot_id
    );
}

#[test]
fn corrupt_newest_named_snapshot_is_an_error_not_an_old_fallback() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    let _old = hub
        .create_snapshot("cp", Some(serde_json::json!({"n": 1})), false, None)
        .unwrap();
    let newest = hub
        .create_snapshot("cp", Some(serde_json::json!({"n": 2})), false, None)
        .unwrap();
    fs::write(&newest.file_path, b"{broken").unwrap();
    assert!(matches!(
        hub.restore_snapshot("cp"),
        Err(MemoryError::Corrupt(_))
    ));
}

#[test]
fn corrupt_older_named_snapshot_does_not_block_the_newer_valid_one() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    let old = hub
        .create_snapshot("cp", Some(serde_json::json!({"n": 1})), false, None)
        .unwrap();
    let new = hub
        .create_snapshot("cp", Some(serde_json::json!({"n": 2})), false, None)
        .unwrap();
    fs::write(&old.file_path, b"{broken").unwrap();
    assert_eq!(
        hub.restore_snapshot("cp").unwrap(),
        Some(serde_json::json!({"n": 2}))
    );
    let listed = hub.list_snapshots().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].snapshot_id, new.snapshot_id);
}

#[test]
fn corrupt_snapshot_with_matching_prefix_does_not_block_exact_name() {
    let dir = temp_workspace();
    let mut hub = open_hub(&dir);
    let good = hub
        .create_snapshot("cp", Some(serde_json::json!({"ok": true})), false, None)
        .unwrap();
    let other = hub
        .create_snapshot(
            "cp boss",
            Some(serde_json::json!({"ok": false})),
            false,
            None,
        )
        .unwrap();
    fs::write(&other.file_path, b"{broken").unwrap();
    assert_eq!(
        hub.restore_snapshot("cp").unwrap(),
        Some(serde_json::json!({"ok": true}))
    );
    assert!(matches!(
        hub.restore_snapshot("cp boss"),
        Err(MemoryError::Corrupt(_))
    ));
    assert_eq!(
        hub.load_snapshot("cp").unwrap().unwrap().snapshot_id,
        good.snapshot_id
    );
}

#[test]
fn snippet_locates_fullwidth_and_combining_matches_using_full_normalization() {
    let fullwidth = format!("{}ＡＢＣ{}", "前".repeat(200), "后".repeat(200));
    let tokens = ai_game_for_memory::text::tokenize("abc");
    let snippet = ai_game_for_memory::text::snippet(&fullwidth, &tokens, 160);
    assert!(snippet.contains("ＡＢＣ"));

    let combining = format!("{}e\u{0301}{}", "前".repeat(200), "后".repeat(200));
    let tokens = ai_game_for_memory::text::tokenize("é");
    let snippet = ai_game_for_memory::text::snippet(&combining, &tokens, 160);
    assert!(snippet.contains("e\u{0301}"));
}

#[test]
fn diagnose_workspace_is_read_only_and_reports_root_and_directory_failures() {
    let dir = temp_workspace();
    let missing = dir.path().join("missing-workspace");
    let report = diagnose_workspace(&missing);
    assert!(!report.healthy);
    assert!(!missing.exists(), "doctor 不得创建 workspace");
    assert!(report.issues.iter().any(|issue| issue.layer == "workspace"));

    let mut hub = open_hub(&dir);
    hub.stage_action("正常记录", StageOptions::default())
        .unwrap();
    drop(hub);
    fs::write(dir.path().join("context_state.json"), b"{not-json").unwrap();
    let report = diagnose_workspace(dir.path());
    assert!(!report.healthy);
    assert!(report
        .issues
        .iter()
        .any(|issue| { issue.layer == "context" && issue.path == "context_state.json" }));
    assert!(matches!(
        ai_game_for_memory::MemoryHub::open(dir.path()),
        Err(MemoryError::Corrupt(_))
    ));

    let stage_dir = dir.path().join("staging");
    fs::remove_dir_all(&stage_dir).unwrap();
    fs::write(&stage_dir, b"not a directory").unwrap();
    fs::write(dir.path().join("context_state.json"), b"{}").unwrap();
    let report = diagnose_workspace(dir.path());
    assert!(!report.healthy);
    assert!(report.issues.iter().any(|issue| issue.layer == "staging"));
}

#[test]
fn malformed_meta_version_is_rejected() {
    let dir = temp_workspace();
    let hub = open_hub(&dir);
    drop(hub);
    let meta_path = dir.path().join("meta.json");
    let mut meta: serde_json::Value =
        serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    meta["schema_version"] = serde_json::json!("2");
    fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
    assert!(matches!(
        ai_game_for_memory::MemoryHub::open(dir.path()),
        Err(MemoryError::Corrupt(_))
    ));
}
