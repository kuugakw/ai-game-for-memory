use ai_game_for_memory::{
    Attitude, CommitmentKind, CommitmentRequest, CommitmentStatus, EpisodeRequest, GameMemory,
    MemoryError, MemoryFeedback, ObservationChannel, ObservationRequest, ObservationStatus,
    RecallMode, RecallOptions, RecallSource, RecallTriggerKind, RememberRequest, SceneRequest,
    StorySummaryKind, StorySummaryRequest, StorySummaryStatus, TriggerRecallRequest,
};

fn open_game(dir: &tempfile::TempDir) -> GameMemory {
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game
}

#[test]
fn character_mode_is_default_and_only_uses_role_beliefs_episodes_commitments_and_audiences() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.remember(RememberRequest::new("星门钥匙是银色的", "fact").doc_id("world_key"))
        .unwrap();
    game.remember_belief(
        "alice",
        RememberRequest::new("星门钥匙是银色的", "belief").doc_id("alice_key"),
    )
    .unwrap();
    game.record_episode(EpisodeRequest::new(10, "广场上的钟声响了").episode_id("evt_public"))
        .unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "午夜钟声来自秘密地道")
            .episode_id("evt_private")
            .scope(GameMemory::private_scope("bob")),
    )
    .unwrap();
    game.observe(
        ObservationRequest::new("alice", "evt_private", ObservationChannel::Heard)
            .source_actor("bob")
            .id("obs_private"),
    )
    .unwrap();
    game.add_commitment(
        CommitmentRequest::new("bob", CommitmentKind::Plan, "鲍勃的秘密计划").id("cm_hidden"),
    )
    .unwrap();
    game.add_commitment(
        CommitmentRequest::new("bob", CommitmentKind::Plan, "爱丽丝知道的计划")
            .id("cm_known")
            .known_to(["alice"]),
    )
    .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Quest,
            "只给爱丽丝的摘要",
            "摘要正文：午夜钟声",
            ["evt_private"],
        )
        .id("ss_alice_only")
        .scope("world")
        .visible_to(["alice"]),
    )
    .unwrap();
    game.commit_turn().unwrap();

    let beliefs = game
        .recall_for("alice", &RecallOptions::new("星门钥匙"))
        .unwrap();
    assert_eq!(beliefs.knowledge.len(), 1);
    assert_eq!(beliefs.knowledge[0].doc_id, "alice_key");
    let world = game
        .recall_for("alice", &RecallOptions::world("星门钥匙"))
        .unwrap();
    assert!(world.knowledge.iter().any(|hit| hit.doc_id == "world_key"));

    // 默认 Character：只召回观察过的事件，不因 world scope 看见未观察事件。
    let observed = game
        .recall_for("alice", &RecallOptions::new("午夜钟声"))
        .unwrap();
    assert_eq!(observed.episodes.len(), 1);
    assert_eq!(observed.episodes[0].episode.episode_id, "evt_private");
    let unobserved = game
        .recall_for("alice", &RecallOptions::new("广场"))
        .unwrap();
    assert!(unobserved.episodes.is_empty());
    let scope_view = game
        .recall_for("alice", &RecallOptions::world("广场"))
        .unwrap();
    assert_eq!(scope_view.episodes.len(), 1);

    // 承诺只给 owner / counterparty / known_to；其余 world scope 承诺不泄漏。
    let plans = game
        .recall_for("alice", &RecallOptions::new("计划"))
        .unwrap();
    assert_eq!(plans.commitments.len(), 1);
    assert_eq!(plans.commitments[0].commitment_id, "cm_known");
    let hidden_plan = game
        .recall_for("alice", &RecallOptions::new("鲍勃的秘密计划"))
        .unwrap();
    assert!(!hidden_plan
        .commitments
        .iter()
        .any(|item| item.commitment_id == "cm_hidden"));

    // 摘要 visible_to 约束读者；世界 scope 不再自动赋予角色可见性。
    let alice_summary = game
        .recall_for("alice", &RecallOptions::new("只给爱丽丝"))
        .unwrap();
    assert_eq!(alice_summary.summaries.len(), 1);
    let bob_summary = game
        .recall_for("bob", &RecallOptions::new("只给爱丽丝"))
        .unwrap();
    assert!(bob_summary.summaries.is_empty());
    assert_eq!(RecallMode::default(), RecallMode::Character);
}

#[test]
fn private_evidence_cannot_leak_and_summary_revisions_keep_old_text() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "只有鲍勃看到的秘密")
            .episode_id("evt_secret")
            .scope(GameMemory::private_scope("bob")),
    )
    .unwrap();
    let leak = game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "摘要",
            "摘要正文",
            ["evt_secret"],
        )
        .visible_to(["alice", "bob"]),
    );
    assert!(matches!(
        leak,
        Err(MemoryError::InvalidInput(message)) if message.contains("没有该事件的 Active 观察")
    ));
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "摘要第一版",
            "第一版正文：门在东边",
            ["evt_secret"],
        )
        .id("ss_history")
        .visible_to(["bob"]),
    )
    .unwrap();
    game.commit_turn().unwrap();
    assert_eq!(
        game.story_summaries(None, false)[0].visible_to,
        vec!["bob".to_string()]
    );
    game.begin_turn(11).unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "摘要第二版",
            "第二版正文：门在西边",
            ["evt_secret"],
        )
        .id("ss_history")
        .visible_to(["bob"]),
    )
    .unwrap();
    game.commit_turn().unwrap();
    let history = game.story_summary_history("ss_history");
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].summary.revision, 1);
    assert_eq!(history[0].summary.summary, "第一版正文：门在东边");
    assert_eq!(history[1].summary.revision, 2);
    assert_eq!(history[1].summary.summary, "第二版正文：门在西边");
    assert_eq!(
        game.recall_for("bob", &RecallOptions::new("门在"))
            .unwrap()
            .summaries[0]
            .summary,
        "第二版正文：门在西边"
    );
    assert!(game
        .recall_for("alice", &RecallOptions::new("门在"))
        .unwrap()
        .summaries
        .is_empty());
}

#[test]
fn episode_correction_hides_old_event_cascades_summaries_and_can_be_reobserved() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "旧事件：红门在左边").episode_id("evt_old"))
        .unwrap();
    game.observe(
        ObservationRequest::new("alice", "evt_old", ObservationChannel::Witnessed).id("obs_old"),
    )
    .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "红门章节",
            "旧摘要引用红门",
            ["evt_old"],
        )
        .id("ss_old")
        .visible_to(["alice", "bob"]),
    )
    .unwrap();
    game.commit_turn().unwrap();

    game.begin_turn(20).unwrap();
    let correction = game
        .correct_episode(
            "evt_old",
            EpisodeRequest::new(20, "更正事件：红门在右边").episode_id("evt_new"),
            "现场记录方向写反了",
        )
        .unwrap();
    assert_eq!(correction.superseded_by.as_deref(), Some("evt_new"));
    assert!(matches!(
        game.retract_episode("evt_old", "另一个结果"),
        Err(MemoryError::InvalidInput(_))
    ));
    game.observe(
        ObservationRequest::new("alice", "evt_new", ObservationChannel::Witnessed).id("obs_new"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    let old_summary = game.story_summaries(None, true);
    assert_eq!(old_summary[0].status, StorySummaryStatus::Invalidated);
    assert!(old_summary[0]
        .invalidation_reason
        .as_deref()
        .unwrap()
        .contains("方向写反"));

    assert_eq!(
        game.get_episode_correction("evt_old")
            .unwrap()
            .superseded_by
            .as_deref(),
        Some("evt_new")
    );
    assert!(!game
        .recall_for("alice", &RecallOptions::world("红门在左边"))
        .unwrap()
        .episodes
        .iter()
        .any(|hit| hit.episode.episode_id == "evt_old"));
    let recalled = game
        .recall_for("alice", &RecallOptions::new("红门在右边"))
        .unwrap();
    assert_eq!(recalled.episodes.len(), 1);
    assert_eq!(recalled.episodes[0].episode.episode_id, "evt_new");
    assert!(recalled.summaries.is_empty());
    assert_eq!(
        game.get_observation("obs_old").unwrap().status,
        ObservationStatus::Retracted
    );
    assert!(game
        .audit_game_memory()
        .issues
        .iter()
        .all(|issue| issue.code != "orphaned_active_observation"));

    // 已有“更正并保留替代事件”的结果；同原因的纯撤回是不同结果，必须冲突，
    // 不能被误判为幂等而保留替代事件。
    game.begin_turn(21).unwrap();
    assert!(matches!(
        game.retract_episode("evt_old", "现场记录方向写反了"),
        Err(ai_game_for_memory::MemoryError::InvalidInput(message))
            if message.contains("不能再次改成不同结果")
    ));
    game.discard_turn().unwrap();
}

#[test]
fn trigger_idempotency_feedback_and_pending_rollback_are_real() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    let doc = game
        .remember_belief(
            "alice",
            RememberRequest::new("星光会指引北方", "belief").doc_id("alice_starlight"),
        )
        .unwrap();
    game.commit_turn().unwrap();
    let request = TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
        .cue("星光")
        .options(RecallOptions::new("星光"))
        .id("trigger-one");
    let first = game.trigger_recall(request.clone()).unwrap();
    assert!(!first.replayed);
    assert_eq!(first.trigger_id.as_deref(), Some("trigger-one"));
    assert!(first.usage_recorded >= 1);
    assert_eq!(first.bundle.knowledge[0].doc_id, doc);
    let usage = game
        .memory_usage(Some("alice"))
        .into_iter()
        .find(|item| item.source == RecallSource::Knowledge && item.memory_id == doc)
        .unwrap();
    assert_eq!(usage.recall_count, 1);
    let strength_before = usage.strength(game.info().turn);

    let replay = game.trigger_recall(request.clone()).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.usage_recorded, 0);
    assert_eq!(game.trigger_receipts().len(), 1);
    let usage_replay = game
        .memory_usage(Some("alice"))
        .into_iter()
        .find(|item| item.memory_id == doc)
        .unwrap();
    assert_eq!(usage_replay.recall_count, 1);

    let mut conflicting = request.clone();
    conflicting.options = RecallOptions::new("另一条线索");
    assert!(matches!(
        game.trigger_recall(conflicting),
        Err(MemoryError::InvalidInput(message)) if message.contains("trigger_id")
    ));
    let used = game
        .record_memory_feedback("alice", RecallSource::Knowledge, &doc, MemoryFeedback::Used)
        .unwrap();
    assert_eq!(used.used_count, 1);
    let ignored = game
        .record_memory_feedback(
            "alice",
            RecallSource::Knowledge,
            &doc,
            MemoryFeedback::Ignored,
        )
        .unwrap();
    assert_eq!(ignored.ignored_count, 1);
    assert!(ignored.strength(game.info().turn) > strength_before);
    assert!(matches!(
        game.record_memory_feedback("bob", RecallSource::Knowledge, &doc, MemoryFeedback::Used),
        Err(MemoryError::NotFound(_))
    ));

    game.begin_turn(11).unwrap();
    let pending = game
        .trigger_recall(
            TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
                .cue("星光")
                .options(RecallOptions::new("星光"))
                .id("trigger-pending"),
        )
        .unwrap();
    assert_eq!(pending.usage_recorded, 1);
    assert_eq!(game.memory_usage(Some("alice"))[0].recall_count, 1);
    game.discard_turn().unwrap();
    assert_eq!(game.trigger_receipts().len(), 1);
    assert_eq!(
        game.memory_usage(Some("alice"))
            .into_iter()
            .find(|item| item.memory_id == doc)
            .unwrap()
            .recall_count,
        1
    );
}

#[test]
fn evidence_based_commitment_settlement_and_known_to_audience() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "爱丽丝把钥匙交给鲍勃").episode_id("evt_handover"))
        .unwrap();
    game.add_commitment(
        CommitmentRequest::new("alice", CommitmentKind::Promise, "把钥匙交给鲍勃")
            .id("cm_handover")
            .counterparty("bob"),
    )
    .unwrap();
    game.add_commitment(
        CommitmentRequest::new("alice", CommitmentKind::Plan, "旧版无证据结算")
            .id("cm_legacy_settle"),
    )
    .unwrap();
    game.commit_turn().unwrap();

    game.begin_turn(11).unwrap();
    assert!(matches!(
        game.settle_commitment(
            "cm_handover",
            CommitmentStatus::Fulfilled,
            "没有证据",
            Vec::new(),
        ),
        Err(MemoryError::InvalidInput(message)) if message.contains("至少需要一条")
    ));
    let settled = game
        .settle_commitment(
            "cm_handover",
            CommitmentStatus::Broken,
            "爱丽丝把钥匙留下了",
            vec!["evt_handover".into()],
        )
        .unwrap();
    assert_eq!(settled.status, CommitmentStatus::Broken);
    assert_eq!(
        settled.last_resolution_reason.as_deref(),
        Some("爱丽丝把钥匙留下了")
    );
    // 旧 API 仍可写入但不带证据；审计应提示这类历史结算。
    game.set_commitment_status_with_reason(
        "cm_legacy_settle",
        CommitmentStatus::Broken,
        Some("旧版结算"),
    )
    .unwrap();
    assert!(game
        .audit_game_memory()
        .issues
        .iter()
        .any(|issue| issue.code == "settled_without_evidence"));
    game.commit_turn().unwrap();
    let events = game.commitment_history(Some("cm_handover"));
    let last = events.last().unwrap();
    assert_eq!(last.evidence_episode_ids, vec!["evt_handover"]);
    assert_eq!(last.reason.as_deref(), Some("爱丽丝把钥匙留下了"));
    let recalled = game
        .recall_for("bob", &RecallOptions::new("钥匙").include_closed(true))
        .unwrap();
    let broken = recalled
        .commitments
        .iter()
        .find(|item| item.commitment_id == "cm_handover")
        .unwrap();
    assert_eq!(broken.status, CommitmentStatus::Broken);
    assert_eq!(
        broken.last_resolution_reason.as_deref(),
        Some("爱丽丝把钥匙留下了")
    );
    game.begin_turn(12).unwrap();
    game.retract_episode("evt_handover", "交付录像被证明是伪造的")
        .unwrap();
    game.commit_turn().unwrap();
    assert!(game
        .audit_game_memory()
        .issues
        .iter()
        .any(|issue| issue.code == "settlement_evidence_corrected"));
}

#[test]
fn actor_specific_forgetting_hides_only_that_roles_view_and_can_be_restored() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.remember_belief(
        "alice",
        RememberRequest::new("刺客躲在钟楼", "belief").doc_id("alice_threat"),
    )
    .unwrap();
    game.remember_belief(
        "bob",
        RememberRequest::new("刺客躲在钟楼", "belief").doc_id("bob_threat"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(11).unwrap();
    game.forget_memory_for_actor(
        "alice",
        RecallSource::Knowledge,
        "alice_threat",
        "玩家选择忘记这条线索",
    )
    .unwrap();
    assert!(game
        .recall_for("alice", &RecallOptions::new("刺客"))
        .unwrap()
        .knowledge
        .is_empty());
    assert_eq!(
        game.recall_for("bob", &RecallOptions::new("刺客"))
            .unwrap()
            .knowledge
            .len(),
        1
    );
    game.commit_turn().unwrap();
    assert_eq!(game.actor_suppressions(Some("alice")).len(), 1);
    game.begin_turn(12).unwrap();
    assert!(game
        .restore_memory_for_actor("alice", RecallSource::Knowledge, "alice_threat")
        .unwrap());
    assert_eq!(
        game.recall_for("alice", &RecallOptions::new("刺客"))
            .unwrap()
            .knowledge
            .len(),
        1
    );
    game.commit_turn().unwrap();
    assert!(game.actor_suppressions(Some("alice")).is_empty());

    // 未受抑制的 Attitude 只用于确认新 API 默认值没有改变既有关系结构。
    let attitude = Attitude::default();
    assert_eq!(attitude.trust, 0.0);
}

#[test]
fn v05_new_collections_survive_reopen_and_save_load_together() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.remember_belief(
        "alice",
        RememberRequest::new("号角会在黎明响起", "belief").doc_id("doc_horn"),
    )
    .unwrap();
    game.record_episode(EpisodeRequest::new(10, "旧号角记录").episode_id("evt_horn_old"))
        .unwrap();
    game.record_episode(EpisodeRequest::new(10, "需要撤回的杂音").episode_id("evt_noise"))
        .unwrap();
    game.observe(
        ObservationRequest::new("alice", "evt_horn_old", ObservationChannel::Witnessed)
            .id("obs_horn_old"),
    )
    .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "号角第一版",
            "号角正文第一版",
            ["evt_horn_old"],
        )
        .id("ss_horn")
        .visible_to(["alice"]),
    )
    .unwrap();
    game.add_commitment(
        CommitmentRequest::new("alice", CommitmentKind::Promise, "黎明吹号角").id("cm_horn"),
    )
    .unwrap();
    game.commit_turn().unwrap();

    game.begin_turn(11).unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "号角第二版",
            "号角正文第二版",
            ["evt_horn_old"],
        )
        .id("ss_horn")
        .visible_to(["alice"]),
    )
    .unwrap();
    game.settle_commitment(
        "cm_horn",
        CommitmentStatus::Broken,
        "号角被偷",
        vec!["evt_horn_old".into()],
    )
    .unwrap();
    game.trigger_recall(
        TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
            .cue("号角")
            .options(RecallOptions::new("号角"))
            .id("trig-horn"),
    )
    .unwrap();
    game.record_memory_feedback(
        "alice",
        RecallSource::Knowledge,
        "doc_horn",
        MemoryFeedback::Used,
    )
    .unwrap();
    game.forget_memory_for_actor("alice", RecallSource::Knowledge, "doc_horn", "角色选择遗忘")
        .unwrap();
    game.commit_turn().unwrap();

    game.begin_turn(12).unwrap();
    game.retract_episode("evt_noise", "误收的杂音").unwrap();
    game.commit_turn().unwrap();
    game.save_game("slot-v05", Some("v0.5 collections"))
        .unwrap();

    drop(game);
    let mut game = GameMemory::open(dir.path()).unwrap();
    assert_eq!(game.story_summary_history("ss_horn").len(), 2);
    assert_eq!(game.episode_corrections()[0].episode_id, "evt_noise");
    assert_eq!(game.trigger_receipts().len(), 1);
    assert_eq!(game.actor_suppressions(Some("alice")).len(), 1);
    let usage = game.memory_usage(Some("alice"));
    assert!(usage.iter().any(|item| item.used_count == 1));
    assert!(game
        .recall_for("alice", &RecallOptions::new("号角"))
        .unwrap()
        .knowledge
        .is_empty());
    let replay = game
        .trigger_recall(
            TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
                .cue("号角")
                .options(RecallOptions::new("号角"))
                .id("trig-horn"),
        )
        .unwrap();
    assert!(replay.replayed);

    game.begin_turn(13).unwrap();
    game.restore_memory_for_actor("alice", RecallSource::Knowledge, "doc_horn")
        .unwrap();
    game.commit_turn().unwrap();
    assert!(!game
        .recall_for("alice", &RecallOptions::new("号角"))
        .unwrap()
        .knowledge
        .is_empty());
    game.load_game("slot-v05").unwrap();
    assert_eq!(game.story_summary_history("ss_horn").len(), 2);
    assert_eq!(game.trigger_receipts().len(), 1);
    assert_eq!(game.actor_suppressions(Some("alice")).len(), 1);
    assert!(game
        .commitments(None)
        .iter()
        .any(|item| item.commitment_id == "cm_horn" && item.status == CommitmentStatus::Broken));
    assert!(game
        .recall_for("alice", &RecallOptions::new("号角"))
        .unwrap()
        .knowledge
        .is_empty());
}

#[test]
fn revoked_scope_and_retracted_observation_stop_summary_access_without_corrupting_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.grant_scope("alice", "group:g").unwrap();
    game.grant_scope("bob", "group:g").unwrap();
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "队伍会议决定走北门")
            .episode_id("evt_group")
            .scope("group:g"),
    )
    .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "北门章节",
            "队伍会议摘要",
            ["evt_group"],
        )
        .id("ss_group")
        .scope("group:g")
        .visible_to(["alice", "bob"]),
    )
    .unwrap();
    game.commit_turn().unwrap();
    assert_eq!(
        game.recall_for("bob", &RecallOptions::new("北门"))
            .unwrap()
            .summaries
            .len(),
        1
    );
    game.revoke_scope("bob", "group:g").unwrap();
    assert!(game
        .recall_for("bob", &RecallOptions::new("北门"))
        .unwrap()
        .summaries
        .is_empty());
    drop(game);
    let mut game = GameMemory::open(dir.path()).unwrap();
    assert_eq!(
        game.recall_for("alice", &RecallOptions::new("北门"))
            .unwrap()
            .summaries
            .len(),
        1
    );

    // 摘要依赖 Alice 对 Bob 私有事件的 Active 观察作为证据访问权；撤回观察后不得继续读到。
    game.begin_turn(11).unwrap();
    game.record_episode(
        EpisodeRequest::new(11, "只有 Bob 知道的密室口令")
            .episode_id("evt_bob_room")
            .scope(GameMemory::private_scope("bob")),
    )
    .unwrap();
    game.observe(
        ObservationRequest::new("alice", "evt_bob_room", ObservationChannel::Heard)
            .source_actor("bob")
            .id("obs_bob_room"),
    )
    .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "私语章节",
            "密室口令摘要",
            ["evt_bob_room"],
        )
        .id("ss_observed_only")
        .visible_to(["alice"]),
    )
    .unwrap();
    game.commit_turn().unwrap();
    assert_eq!(
        game.recall_for("alice", &RecallOptions::new("密室口令"))
            .unwrap()
            .summaries
            .len(),
        1
    );
    game.begin_turn(12).unwrap();
    game.retract_observation("obs_bob_room", Some("Bob 否认自己说过"))
        .unwrap();
    game.commit_turn().unwrap();
    assert!(game
        .recall_for("alice", &RecallOptions::new("密室口令"))
        .unwrap()
        .summaries
        .is_empty());
}

#[test]
fn trigger_replay_survives_scene_switch_and_pending_audit_does_not_false_positive() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.set_scene(SceneRequest::new("room_one", "一号房间"))
        .unwrap();
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "一号房间里的线索").episode_id("evt_room"))
        .unwrap();
    game.observe(
        ObservationRequest::new("alice", "evt_room", ObservationChannel::Witnessed).id("obs_room"),
    )
    .unwrap();
    assert!(game
        .audit_game_memory()
        .issues
        .iter()
        .all(|issue| issue.code != "orphaned_active_observation"));
    game.commit_turn().unwrap();
    let request = TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
        .cue("线索")
        .options(RecallOptions::new("线索").scene("room_one"))
        .id("trigger-room");
    let first = game.trigger_recall(request.clone()).unwrap();
    assert!(!first.replayed);
    game.set_scene(SceneRequest::new("room_two", "二号房间"))
        .unwrap();
    let replay = game.trigger_recall(request).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.usage_recorded, 0);
    assert_eq!(replay.trigger_id.as_deref(), Some("trigger-room"));
}
