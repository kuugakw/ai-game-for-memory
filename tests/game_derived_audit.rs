use ai_game_for_memory::{EpisodeRequest, Evidence, GameAuditReport, GameMemory, RememberRequest};

fn issue_codes_for(report: &GameAuditReport, doc_id: &str, source_id: &str) -> Vec<String> {
    report
        .issues
        .iter()
        .filter(|issue| {
            issue.memory_ids.len() == 2
                && issue.memory_ids[0] == doc_id
                && issue.memory_ids[1] == source_id
        })
        .map(|issue| issue.code.clone())
        .collect()
}

#[test]
fn audit_reports_inactive_and_missing_episode_evidence_including_pending_knowledge() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();

    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "the gate was opened at noon").episode_id("evt_source"),
    )
    .unwrap();
    game.remember(
        RememberRequest::new("the gate opens at noon", "world_facts")
            .doc_id("fact_supported")
            .evidence(Evidence::new("episode", "evt_source"))
            // 非 Episode 引用不参与这套派生证据检查。
            .evidence(Evidence::new("dialogue", "missing_dialogue")),
    )
    .unwrap();
    game.commit_turn().unwrap();

    let report = game.audit_game_memory();
    assert!(issue_codes_for(&report, "fact_supported", "evt_source").is_empty());
    assert!(issue_codes_for(&report, "fact_supported", "missing_dialogue").is_empty());

    game.begin_turn(11).unwrap();
    game.retract_episode("evt_source", "the gate was closed all afternoon")
        .unwrap();
    game.commit_turn().unwrap();
    let report = game.audit_game_memory();
    assert_eq!(
        issue_codes_for(&report, "fact_supported", "evt_source"),
        vec!["derived_knowledge_source_inactive"]
    );

    game.begin_turn(12).unwrap();
    game.remember(
        RememberRequest::new("an unverifiable account", "world_facts")
            .doc_id("fact_missing")
            .evidence(Evidence::new("episode", "evt_never_recorded")),
    )
    .unwrap();
    game.commit_turn().unwrap();
    let report = game.audit_game_memory();
    assert_eq!(
        issue_codes_for(&report, "fact_missing", "evt_never_recorded"),
        vec!["derived_knowledge_source_missing"]
    );

    // 提交前也检查缓冲知识，方便宿主在不可逆写入前撤回或修订。
    game.begin_turn(13).unwrap();
    game.record_episode(
        EpisodeRequest::new(13, "a still-buffered source event").episode_id("evt_pending"),
    )
    .unwrap();
    game.remember(
        RememberRequest::new("a claim backed by a pending event", "world_facts")
            .doc_id("fact_pending")
            .evidence(Evidence::new("episode", "evt_pending")),
    )
    .unwrap();
    assert!(issue_codes_for(&game.audit_game_memory(), "fact_pending", "evt_pending").is_empty());
    game.retract_episode("evt_pending", "pending source withdrawn")
        .unwrap();
    assert_eq!(
        issue_codes_for(&game.audit_game_memory(), "fact_pending", "evt_pending"),
        vec!["derived_knowledge_source_inactive"]
    );
    game.discard_turn().unwrap();
}
