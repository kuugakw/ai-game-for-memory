use std::fs;

use ai_game_for_memory::{
    AttitudeDelta, CommitmentEventKind, CommitmentKind, CommitmentRequest, CommitmentStatus,
    CommitmentStepRequest, CommitmentStepStatus, EpisodeRequest, EventIngestRequest, GameMemory,
    MemoryError, ObservationChannel, ObservationRequest, ObservationStatus, RecallIntent,
    RecallOptions, RecallSource, RecallTriggerKind, RelationshipContext, RelationshipEventKind,
    RelationshipRequest, RememberRequest, StorySummaryKind, StorySummaryRequest,
    StorySummaryStatus, TriggerRecallRequest,
};
use serde_json::{json, Value};

fn open_game(dir: &tempfile::TempDir) -> GameMemory {
    let mut game = GameMemory::open(dir.path()).unwrap();
    if game.actor("alice").is_none() {
        game.register_actor("alice", "Alice").unwrap();
    }
    if game.actor("bob").is_none() {
        game.register_actor("bob", "Bob").unwrap();
    }
    if game.actor("carol").is_none() {
        game.register_actor("carol", "Carol").unwrap();
    }
    game
}

#[test]
fn observations_capture_source_observation_only_recall_and_retraction() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "Alice 在密室找到银色钥匙")
            .episode_id("evt_secret")
            .scope(GameMemory::private_scope("alice"))
            .importance(5),
    )
    .unwrap();

    // 观察也不是无校验的事实倾倒：来源、置信度、获知时间必须可信。
    assert!(game
        .observe(
            ObservationRequest::new("bob", "evt_secret", ObservationChannel::Heard)
                .source_actor("ghost")
        )
        .is_err());
    assert!(game
        .observe(
            ObservationRequest::new("bob", "evt_secret", ObservationChannel::Heard).confidence(1.5)
        )
        .is_err());
    assert!(game
        .observe(
            ObservationRequest::new("bob", "evt_secret", ObservationChannel::Heard).learned_at(9)
        )
        .is_err());

    let observation = game
        .observe(
            ObservationRequest::new("bob", "evt_secret", ObservationChannel::Heard)
                .id("obs_secret")
                .source_actor("alice")
                .source_note("酒馆传闻")
                .confidence(0.6),
        )
        .unwrap();
    assert_eq!(observation.channel, ObservationChannel::Heard);
    assert_eq!(observation.source_actor_id.as_deref(), Some("alice"));
    assert_eq!(observation.status, ObservationStatus::Active);
    game.commit_turn().unwrap();

    let only_observed = RecallOptions::world("银色钥匙").observed_only(true);
    let bob = game.recall_for("bob", &only_observed).unwrap();
    assert_eq!(
        bob.episodes
            .iter()
            .map(|hit| hit.episode.episode_id.as_str())
            .collect::<Vec<_>>(),
        vec!["evt_secret"]
    );
    let returned = bob.observations.get("evt_secret").unwrap();
    assert_eq!(returned.observation_id, "obs_secret");
    assert_eq!(returned.source_note.as_deref(), Some("酒馆传闻"));
    assert!(bob
        .explanations
        .iter()
        .any(|item| item.source == RecallSource::Episode
            && item.reason.contains("听说观察")
            && item.reason.contains("酒馆传闻")));
    let prompt = bob.render_prompt(5000);
    assert!(prompt
        .text
        .contains("听说（来自 alice，来源备注：酒馆传闻，置信度 0.60）"));

    // scope 级召回仍在；observed_only 只包含角色明确获知的事件。
    let alice = game.recall_for("alice", &only_observed).unwrap();
    assert!(alice.episodes.is_empty());
    let alice_scoped = game
        .recall_for("alice", &RecallOptions::world("银色钥匙"))
        .unwrap();
    assert_eq!(alice_scoped.episodes.len(), 1);
    let carol_scoped = game
        .recall_for("carol", &RecallOptions::world("银色钥匙"))
        .unwrap();
    assert!(carol_scoped.episodes.is_empty());
    // 默认召回合并 scope 与主动观察，不要求调用方显式开启。
    assert_eq!(
        game.recall_for("bob", &RecallOptions::world("银色钥匙"))
            .unwrap()
            .episodes[0]
            .episode
            .episode_id,
        "evt_secret"
    );
    assert_eq!(game.get_observation("obs_secret"), Some(returned));

    drop(game);
    let mut game = open_game(&dir);
    assert_eq!(game.get_observation("obs_secret"), Some(returned));
    game.begin_turn(11).unwrap();
    let retracted = game
        .retract_observation("obs_secret", Some("消息被证实是谎言"))
        .unwrap();
    assert_eq!(retracted.status, ObservationStatus::Retracted);
    assert_eq!(retracted.retracted_turn, Some(2));
    // 重复撤回幂等。
    assert_eq!(
        game.retract_observation("obs_secret", Some("另一理由"))
            .unwrap(),
        retracted
    );
    game.commit_turn().unwrap();

    assert!(game
        .recall_for("bob", &only_observed)
        .unwrap()
        .episodes
        .is_empty());
    assert!(game.observations(Some("bob"), false).is_empty());
    assert_eq!(game.observations(Some("bob"), true).len(), 1);
    assert!(!game
        .recall_for("bob", &only_observed)
        .unwrap()
        .render_prompt(5000)
        .text
        .contains("evt_secret"));
}

#[test]
fn trigger_recall_boosts_per_actor_usage_persists_and_rolls_back_with_turn() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(1).unwrap();
    game.remember(RememberRequest::new("aurora harbor signal", "lore").doc_id("doc_aurora"))
        .unwrap();
    game.remember(RememberRequest::new("basilisk harbor signal", "lore").doc_id("doc_basilisk"))
        .unwrap();
    game.commit_turn().unwrap();

    let common = |game: &GameMemory| {
        game.recall_for("alice", &RecallOptions::world("harbor"))
            .unwrap()
            .knowledge
            .iter()
            .map(|hit| hit.doc_id.clone())
            .collect::<Vec<_>>()
    };
    let baseline = common(&game);
    assert_eq!(baseline.len(), 2);
    let boosted = baseline[1].clone();
    let cue = if boosted == "doc_aurora" {
        "aurora"
    } else {
        "basilisk"
    };
    assert!(game
        .trigger_recall(TriggerRecallRequest::new("alice", RecallTriggerKind::MeetActor).cue(" "))
        .is_err());

    // 同一回合多次触发：强度按角色累计并进入 pending；discard 不留下痕迹。
    game.begin_turn(2).unwrap();
    for _ in 0..5 {
        let result = game
            .trigger_recall(
                TriggerRecallRequest::new("alice", RecallTriggerKind::DialogueCue)
                    .cue(cue)
                    .options(RecallOptions::world(cue)),
            )
            .unwrap();
        assert_eq!(result.usage_recorded, 1);
        assert_eq!(result.bundle.intent, RecallIntent::Dialogue);
    }
    let triggered = game
        .trigger_recall(
            TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
                .cue("harbor")
                .options(RecallOptions::world("harbor")),
        )
        .unwrap();
    assert_eq!(triggered.bundle.knowledge[0].doc_id, boosted);
    assert!(triggered
        .bundle
        .explanations
        .iter()
        .any(|item| item.id == boosted && item.reason.contains("角色使用强度")));
    assert!(
        !game.memory_usage(None).is_empty() || game.pending_turn_info().unwrap().usage_changes > 0
    );
    assert!(game.memory_usage(Some("alice")).is_empty());
    assert!(game.discard_turn().unwrap());
    assert!(game.memory_usage(None).is_empty());
    assert_eq!(common(&game), baseline, "discard 必须回滚本回合使用强度");

    game.begin_turn(3).unwrap();
    for _ in 0..5 {
        game.trigger_recall(
            TriggerRecallRequest::new("alice", RecallTriggerKind::DialogueCue)
                .cue(cue)
                .options(RecallOptions::world(cue)),
        )
        .unwrap();
    }
    game.trigger_recall(
        TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
            .cue("harbor")
            .options(RecallOptions::world("harbor")),
    )
    .unwrap();
    game.commit_turn().unwrap();
    let alice_usage = game.memory_usage(Some("alice"));
    assert_eq!(
        alice_usage
            .iter()
            .find(|usage| usage.memory_id == boosted)
            .unwrap()
            .recall_count,
        6
    );
    assert!(game.memory_usage(Some("bob")).is_empty());
    let bob_order = game
        .recall_for("bob", &RecallOptions::world("harbor"))
        .unwrap()
        .knowledge
        .iter()
        .map(|hit| hit.doc_id.clone())
        .collect::<Vec<_>>();
    assert_eq!(bob_order, baseline, "使用强度必须按角色隔离");

    drop(game);
    let mut game = open_game(&dir);
    assert_eq!(
        game.recall_for("alice", &RecallOptions::world("harbor"))
            .unwrap()
            .knowledge[0]
            .doc_id,
        boosted
    );
    // 没有未提交回合时触发召回直接写入已提交状态。
    let immediate = game
        .trigger_recall(
            TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
                .cue("harbor")
                .options(RecallOptions::world("harbor")),
        )
        .unwrap();
    assert_eq!(immediate.bundle.knowledge[0].doc_id, boosted);
    let after = game.memory_usage(Some("alice"));
    assert_eq!(
        after
            .iter()
            .find(|usage| usage.memory_id == boosted)
            .unwrap()
            .recall_count,
        7
    );
    assert!(!after.is_empty());
}

#[test]
fn story_summaries_are_traceable_revisable_invalidatable_and_time_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "找到钥匙")
            .episode_id("evt_key")
            .importance(4),
    )
    .unwrap();
    game.record_episode(EpisodeRequest::new(10, "发现地图").episode_id("evt_map"))
        .unwrap();
    let first = game
        .set_story_summary(
            StorySummaryRequest::new(
                StorySummaryKind::Chapter,
                "第一章：钥匙与地图",
                "两人找到了钥匙与地图",
                ["evt_key", "evt_map"],
            )
            .id("chapter_1")
            .tag("main")
            .importance(4),
        )
        .unwrap();
    assert_eq!(first.revision, 1);
    assert_eq!(first.status, StorySummaryStatus::Active);
    assert_eq!(first.episode_ids, ["evt_key", "evt_map"]);
    game.commit_turn().unwrap();

    let recalled = game
        .recall_for("alice", &RecallOptions::world("钥匙"))
        .unwrap();
    assert_eq!(recalled.summaries.len(), 1);
    assert_eq!(recalled.summaries[0].summary_id, "chapter_1");
    assert!(recalled
        .explanations
        .iter()
        .any(|item| item.source == RecallSource::Summary && item.id == "chapter_1"));
    let prompt = recalled.render_prompt(5000);
    assert!(prompt.text.contains("章节摘要:chapter_1"));
    assert!(prompt.text.contains("依据事件：evt_key、evt_map"));

    // 同 ID 修订增加 revision，仍只有一条摘要。
    game.begin_turn(11).unwrap();
    let revised = game
        .set_story_summary(
            StorySummaryRequest::new(
                StorySummaryKind::Chapter,
                "第一章：钥匙与地图（修订）",
                "两人只找到了地图，钥匙仍是传闻",
                ["evt_map"],
            )
            .id("chapter_1")
            .importance(4),
        )
        .unwrap();
    assert_eq!(revised.revision, 2);
    assert_eq!(revised.episode_ids, ["evt_map"]);
    game.commit_turn().unwrap();
    assert_eq!(game.story_summaries(None, false).len(), 1);
    assert_eq!(game.get_story_summary("chapter_1").unwrap().revision, 2);

    game.begin_turn(12).unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "第一章：更正",
            "后来确认钥匙只是传闻，地图是真的",
            ["evt_key", "evt_map"],
        )
        .id("chapter_1_v2"),
    )
    .unwrap();
    let invalid = game
        .invalidate_story_summary("chapter_1", "发现原摘要错误", Some("chapter_1_v2"))
        .unwrap();
    assert_eq!(invalid.status, StorySummaryStatus::Invalidated);
    assert_eq!(invalid.superseded_by.as_deref(), Some("chapter_1_v2"));
    // 失效摘要不能同 ID 复活。
    assert!(game
        .set_story_summary(
            StorySummaryRequest::new(StorySummaryKind::Chapter, "复活", "不允许", ["evt_key"],)
                .id("chapter_1")
        )
        .is_err());
    game.commit_turn().unwrap();
    let active = game.story_summaries(None, false);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].summary_id, "chapter_1_v2");
    let all = game.story_summaries(None, true);
    assert_eq!(all.len(), 2);
    assert!(all.iter().any(
        |item| item.summary_id == "chapter_1" && item.status == StorySummaryStatus::Invalidated
    ));
    assert!(!game
        .recall_for("alice", &RecallOptions::world("钥匙 更正"))
        .unwrap()
        .summaries
        .iter()
        .any(|item| item.summary_id == "chapter_1"));

    game.begin_turn(20).unwrap();
    // 缺证据 / 重复证据都不产生摘要。
    assert!(game
        .set_story_summary(StorySummaryRequest::new(
            StorySummaryKind::Quest,
            "无证据",
            "没有依据",
            ["missing"]
        ))
        .is_err());
    assert!(game
        .set_story_summary(StorySummaryRequest::new(
            StorySummaryKind::Quest,
            "重复证据",
            "重复引用",
            ["evt_key", "evt_key"]
        ))
        .is_err());
    let future = game
        .set_story_summary(
            StorySummaryRequest::new(
                StorySummaryKind::Quest,
                "未来的任务",
                "在二十五刻才会发生",
                ["evt_key"],
            )
            .id("future_quest")
            .valid_range(Some(25), None),
        )
        .unwrap();
    assert!(!future.is_effective(20));
    assert!(future.is_effective(25));
    game.commit_turn().unwrap();
    assert!(!game
        .recall_for("alice", &RecallOptions::world("未来"))
        .unwrap()
        .summaries
        .iter()
        .any(|item| item.summary_id == "future_quest"));

    drop(game);
    let mut game = open_game(&dir);
    game.begin_turn(25).unwrap();
    game.commit_turn().unwrap();
    assert!(game
        .recall_for("alice", &RecallOptions::world("未来"))
        .unwrap()
        .summaries
        .iter()
        .any(|item| item.summary_id == "future_quest"));
    assert_eq!(game.get_story_summary("chapter_1").unwrap().revision, 2);
    assert_eq!(game.story_summaries(None, true).len(), 3);
}

#[test]
fn relationship_history_and_commitment_plan_history_reminders_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "Bob 违背了约定").episode_id("evt_reason"))
        .unwrap();
    let plan = game
        .add_commitment(
            CommitmentRequest::new("alice", CommitmentKind::Promise, "把钥匙交给 Bob")
                .id("cm_promise")
                .counterparty("bob")
                .due_at(15)
                .step(
                    CommitmentStepRequest::new("找到钥匙")
                        .id("find_key")
                        .condition("拿到钥匙")
                        .due_at(12),
                )
                .step(
                    CommitmentStepRequest::new("交给 Bob")
                        .id("give_key")
                        .due_at(15),
                ),
        )
        .unwrap();
    assert_eq!(plan.steps.len(), 2);
    let with_done = game
        .update_commitment_step(
            "cm_promise",
            "find_key",
            CommitmentStepStatus::Done,
            Some("在仓库找到"),
        )
        .unwrap();
    assert_eq!(with_done.steps[0].status, CommitmentStepStatus::Done);
    assert_eq!(with_done.steps[0].note.as_deref(), Some("在仓库找到"));
    let with_optional = game
        .add_commitment_step(
            "cm_promise",
            CommitmentStepRequest::new("告知 Carol")
                .id("tell_carol")
                .optional(),
        )
        .unwrap();
    assert_eq!(with_optional.steps.len(), 3);

    let initial = RelationshipRequest::new("alice", "bob")
        .trust(0.6)
        .affinity(0.4)
        .fear(0.1);
    game.set_relationship_with_context(
        initial,
        RelationshipContext::new()
            .reason("第一次合作")
            .episode("evt_reason"),
    )
    .unwrap();
    let adjusted = game
        .adjust_relationship_with_context(
            "alice",
            "bob",
            AttitudeDelta::new(-0.7, -0.3, 0.2),
            RelationshipContext::new()
                .reason("被放鸽子")
                .episode("evt_reason"),
        )
        .unwrap();
    assert!((adjusted.attitude.trust - -0.1).abs() < 1e-6);
    assert_eq!(adjusted.last_reason.as_deref(), Some("被放鸽子"));
    game.commit_turn().unwrap();

    let history = game.relationship_history(Some("alice"), Some("bob"));
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].kind, RelationshipEventKind::Set);
    assert!(history[0].before.is_none());
    assert_eq!(history[1].kind, RelationshipEventKind::Adjusted);
    assert!((history[1].before.unwrap().trust - 0.6).abs() < 1e-6);
    assert!((history[1].after.unwrap().trust - -0.1).abs() < 1e-6);
    assert_eq!(history[1].reason.as_deref(), Some("被放鸽子"));
    assert_eq!(history[1].episode_id.as_deref(), Some("evt_reason"));
    let commitment_history = game.commitment_history(Some("cm_promise"));
    assert_eq!(
        commitment_history
            .iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>(),
        vec![
            CommitmentEventKind::Created,
            CommitmentEventKind::StepChanged,
            CommitmentEventKind::StepChanged
        ]
    );
    assert_eq!(commitment_history[1].reason.as_deref(), Some("在仓库找到"));
    assert!(commitment_history[1]
        .detail
        .as_deref()
        .unwrap()
        .contains("find_key"));
    assert!(game
        .recall_for("alice", &RecallOptions::world("钥匙"))
        .unwrap()
        .render_prompt(5000)
        .text
        .contains("最近原因：被放鸽子"));

    // 到期提醒只看该角色可见的 Open 承诺；窗口包含边界。
    let due = game.due_commitments("alice", 5).unwrap();
    assert_eq!(
        due.iter()
            .map(|item| item.commitment_id.as_str())
            .collect::<Vec<_>>(),
        vec!["cm_promise"]
    );
    assert_eq!(game.due_commitments("alice", 4).unwrap().len(), 0);
    let due_steps = game.due_commitment_steps("alice", 5).unwrap();
    assert_eq!(
        due_steps
            .iter()
            .map(|item| item.step_id.as_str())
            .collect::<Vec<_>>(),
        vec!["give_key"],
        "已完成步骤不再提醒，未到期窗口不提醒"
    );
    assert!(!due_steps[0].overdue);
    assert!(game.due_commitment_steps("alice", 4).unwrap().is_empty());
    game.begin_turn(10).unwrap();
    let triggered = game
        .trigger_recall(
            TriggerRecallRequest::new("alice", RecallTriggerKind::CommitmentDue).due_window(5),
        )
        .unwrap();
    assert_eq!(triggered.bundle.intent, RecallIntent::Planning);
    assert_eq!(triggered.reminders[0].commitment_id, "cm_promise");
    assert_eq!(triggered.step_reminders[0].step_id, "give_key");
    game.set_commitment_status_with_reason(
        "cm_promise",
        CommitmentStatus::Fulfilled,
        Some("按时交付"),
    )
    .unwrap();
    assert!(game
        .remove_relationship_with_context(
            "alice",
            "bob",
            RelationshipContext::new()
                .reason("骗局结束")
                .episode("evt_reason"),
        )
        .unwrap());
    let overdue = game
        .add_commitment(
            CommitmentRequest::new("alice", CommitmentKind::Obligation, "仍未偿还的债")
                .id("cm_overdue")
                .due_at(12),
        )
        .unwrap();
    assert_eq!(overdue.status, CommitmentStatus::Open);
    game.commit_turn().unwrap();

    let after_remove = game.relationship_history(Some("alice"), Some("bob"));
    assert_eq!(after_remove.len(), 3);
    assert_eq!(after_remove[2].kind, RelationshipEventKind::Removed);
    assert!(after_remove[2].after.is_none());
    assert!(game.relationships(Some("alice")).is_empty());
    assert_eq!(
        game.get_commitment("cm_promise").unwrap().status,
        CommitmentStatus::Fulfilled
    );
    let status_events: Vec<_> = game
        .commitment_history(Some("cm_promise"))
        .into_iter()
        .filter(|event| event.kind == CommitmentEventKind::StatusChanged)
        .collect();
    assert_eq!(status_events.len(), 1);
    assert_eq!(status_events[0].reason.as_deref(), Some("按时交付"));
    assert_eq!(status_events[0].to_status, CommitmentStatus::Fulfilled);

    game.begin_turn(13).unwrap();
    game.commit_turn().unwrap();
    let report = game
        .maintain(&ai_game_for_memory::MaintenancePolicy::new(
            ai_game_for_memory::LifecyclePolicy::new(100),
        ))
        .unwrap();
    assert_eq!(report.expired_commitments, 1);
    let expired = game
        .commitment_history(Some("cm_overdue"))
        .into_iter()
        .find(|event| event.kind == CommitmentEventKind::StatusChanged)
        .unwrap();
    assert_eq!(expired.to_status, CommitmentStatus::Expired);
    assert!(expired.reason.as_deref().unwrap().contains("due_at"));

    drop(game);
    let game = open_game(&dir);
    assert_eq!(
        game.relationship_history(Some("alice"), Some("bob")).len(),
        3
    );
    assert_eq!(game.commitment_history(Some("cm_promise")).len(), 4);
    assert_eq!(game.commitment_history(Some("cm_overdue")).len(), 2);
    assert_eq!(game.info().commitment_step_count, 3);
}

#[test]
fn idempotent_event_ingest_tracks_receipts_causes_and_sequence_ordering() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    let root_request = EventIngestRequest::new(
        "key-root",
        EpisodeRequest::new(10, "同一钟声在城墙响起")
            .episode_id("evt_a_root")
            .importance(3),
    )
    .source_event_id("upstream-100")
    .sequence(1);
    let root = game.ingest_event(root_request.clone()).unwrap();
    assert!(!root.replayed);
    assert_eq!(root.receipt.episode_id, "evt_a_root");
    assert_eq!(
        root.receipt.source_event_id.as_deref(),
        Some("upstream-100")
    );
    // 同一 pending 回合重放：返回同一回执且不新增 operation。
    let replay = game.ingest_event(root_request.clone()).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.receipt, root.receipt);
    assert_eq!(game.pending_turn_info().unwrap().memory_operations, 1);

    let mut conflicting = root_request.clone();
    conflicting.episode.summary = "同键却不同的正文".into();
    assert!(game.ingest_event(conflicting).is_err());
    assert!(game
        .ingest_event(
            EventIngestRequest::new(
                "key-bad-parent",
                EpisodeRequest::new(10, "无因之果").episode_id("evt_bad_parent"),
            )
            .caused_by("evt_missing")
        )
        .is_err());

    let child_request = EventIngestRequest::new(
        "key-child",
        EpisodeRequest::new(10, "同一钟声在城墙响起")
            .episode_id("evt_z_child")
            .importance(3),
    )
    .source_event_id("upstream-101")
    .caused_by("evt_a_root")
    .sequence(2);
    let child = game.ingest_event(child_request).unwrap();
    assert_eq!(child.receipt.parent_event_ids, ["evt_a_root"]);
    game.commit_turn().unwrap();
    assert_eq!(game.pending_turn_info(), None);
    assert_eq!(game.event_receipts().len(), 2);
    assert_eq!(
        game.event_receipt_for_episode("evt_z_child")
            .unwrap()
            .sequence,
        Some(2)
    );
    // 已提交回执的重放不需要新回合，不产生任何新 Episode。
    let late_replay = game.ingest_event(root_request).unwrap();
    assert!(late_replay.replayed);
    assert_eq!(late_replay.receipt, root.receipt);
    assert_eq!(game.event_receipts().len(), 2);

    // 同分 / 同游戏时间用因果序号降序（新的在前），而不是字母序（root 会先）。
    let recalled = game
        .recall_for("alice", &RecallOptions::world("钟声"))
        .unwrap();
    assert_eq!(
        recalled
            .episodes
            .iter()
            .map(|hit| hit.episode.episode_id.as_str())
            .collect::<Vec<_>>(),
        vec!["evt_z_child", "evt_a_root"]
    );

    drop(game);
    let mut game = open_game(&dir);
    assert_eq!(game.event_receipts().len(), 2);
    assert_eq!(
        game.event_receipt_for_episode("evt_a_root")
            .unwrap()
            .parent_event_ids
            .len(),
        0
    );
    let replay_after_restart = game
        .ingest_event(
            EventIngestRequest::new(
                "key-root",
                EpisodeRequest::new(10, "同一钟声在城墙响起")
                    .episode_id("evt_a_root")
                    .importance(3),
            )
            .source_event_id("upstream-100")
            .sequence(1),
        )
        .unwrap();
    assert!(replay_after_restart.replayed);
}

#[test]
fn v1_game_state_migrates_with_new_fields_defaulted() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(5).unwrap();
    game.record_episode(EpisodeRequest::new(5, "旧版本保存的事件").episode_id("evt_legacy"))
        .unwrap();
    game.add_commitment(
        CommitmentRequest::new("alice", CommitmentKind::Promise, "旧承诺")
            .id("cm_legacy")
            .due_at(9),
    )
    .unwrap();
    game.set_relationship(RelationshipRequest::new("alice", "bob").trust(0.5))
        .unwrap();
    game.commit_turn().unwrap();
    drop(game);

    let state_path = dir.path().join("game").join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["version"] = json!(1);
    for field in [
        "observations",
        "summaries",
        "relationship_events",
        "commitment_events",
        "memory_usage",
        "event_receipts",
    ] {
        state["current"].as_object_mut().unwrap().remove(field);
    }
    state["current"]["commitments"]["cm_legacy"]
        .as_object_mut()
        .unwrap()
        .remove("steps");
    state["current"]["relationships"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .for_each(|relationship| {
            relationship.as_object_mut().unwrap().remove("last_reason");
        });
    fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();

    let mut game = open_game(&dir);
    assert_eq!(game.get_commitment("cm_legacy").unwrap().steps.len(), 0);
    assert!(game.relationships(Some("alice"))[0].last_reason.is_none());
    assert!(game.event_receipts().is_empty());
    game.begin_turn(6).unwrap();
    game.observe(ObservationRequest::new(
        "bob",
        "evt_legacy",
        ObservationChannel::Witnessed,
    ))
    .unwrap();
    game.commit_turn().unwrap();
    assert_eq!(
        game.get_observation(&game.observations(None, false)[0].observation_id)
            .unwrap()
            .episode_id,
        "evt_legacy"
    );
    let migrated: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(migrated["version"], json!(4));
    assert!(migrated["current"].get("observations").is_some());
}

#[test]
fn save_and_load_restore_all_cognition_fields_together() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "Alice 把银钥匙藏进钟楼")
            .episode_id("evt_hide")
            .participants(["alice"]),
    )
    .unwrap();
    game.ingest_event(
        EventIngestRequest::new(
            "save-key-1",
            EpisodeRequest::new(10, "Bob 看见钟楼亮灯").episode_id("evt_light"),
        )
        .caused_by("evt_hide")
        .sequence(2),
    )
    .unwrap();
    game.observe(
        ObservationRequest::new("bob", "evt_hide", ObservationChannel::Witnessed).id("obs_hide"),
    )
    .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Quest,
            "钟楼的银钥匙",
            "Alice 藏起银钥匙，Bob 看见了",
            ["evt_hide", "evt_light"],
        )
        .id("ss_save"),
    )
    .unwrap();
    game.set_relationship_with_context(
        RelationshipRequest::new("alice", "bob").trust(0.8),
        RelationshipContext::new()
            .reason("一起藏钥匙")
            .episode("evt_hide"),
    )
    .unwrap();
    game.add_commitment(
        CommitmentRequest::new("alice", CommitmentKind::Plan, "今晚把钥匙交给 Bob")
            .id("cm_save")
            .due_at(20)
            .step(CommitmentStepRequest::new("确认钟楼没人").id("check_tower")),
    )
    .unwrap();
    game.commit_turn().unwrap();
    // 无 pending 时 trigger 直接写入已提交使用强度。
    game.trigger_recall(
        TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
            .cue("银钥匙")
            .options(
                RecallOptions::world("银钥匙")
                    .include_observations(true)
                    .observed_only(false),
            ),
    )
    .unwrap();

    let observations = game.observations(None, true);
    let summaries = game.story_summaries(None, true);
    let relationships = game.relationships(None);
    let relationship_events = game.relationship_history(None, None);
    let commitments = game.commitments(None);
    let commitment_events = game.commitment_history(None);
    let usage = game.memory_usage(None);
    let receipts = game.event_receipts();
    assert!(!usage.is_empty());
    assert_eq!(observations.len(), 1);
    assert_eq!(summaries.len(), 1);
    game.save_game("cognition_slot", Some("v0.4 cognition"))
        .unwrap();

    // 修改每一项，再整体读档回到保存时状态。
    game.begin_turn(11).unwrap();
    game.retract_observation("obs_hide", Some("后续更正"))
        .unwrap();
    game.invalidate_story_summary("ss_save", "后续更正", None)
        .unwrap();
    game.remove_relationship_with_context(
        "alice",
        "bob",
        RelationshipContext::new().reason("后续反目"),
    )
    .unwrap();
    game.update_commitment_step(
        "cm_save",
        "check_tower",
        CommitmentStepStatus::Done,
        Some("已经检查"),
    )
    .unwrap();
    game.set_commitment_status_with_reason(
        "cm_save",
        CommitmentStatus::Cancelled,
        Some("计划改变"),
    )
    .unwrap();
    game.ingest_event(
        EventIngestRequest::new(
            "save-key-2",
            EpisodeRequest::new(11, "后来又发生了一件事").episode_id("evt_later"),
        )
        .sequence(3),
    )
    .unwrap();
    game.trigger_recall(
        TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
            .cue("银钥匙")
            .options(RecallOptions::world("银钥匙")),
    )
    .unwrap();
    game.commit_turn().unwrap();
    assert_ne!(game.observations(None, true), observations);
    assert_ne!(game.story_summaries(None, true), summaries);
    assert_ne!(game.commitments(None), commitments);

    let loaded = game.load_game("cognition_slot").unwrap();
    assert_eq!(loaded.turn, 1);
    assert_eq!(loaded.game_time, 10);
    assert_eq!(game.observations(None, true), observations);
    assert_eq!(game.story_summaries(None, true), summaries);
    assert_eq!(game.relationships(None), relationships);
    assert_eq!(game.relationship_history(None, None), relationship_events);
    assert_eq!(game.commitments(None), commitments);
    assert_eq!(game.commitment_history(None), commitment_events);
    assert_eq!(game.memory_usage(None), usage);
    assert_eq!(game.event_receipts(), receipts);
    let info = game.info();
    assert_eq!(info.active_observation_count, 1);
    assert_eq!(info.active_summary_count, 1);
    assert_eq!(info.relationship_event_count, 1);
    assert_eq!(info.commitment_event_count, 1);
    assert_eq!(info.event_receipt_count, 1);
    assert_eq!(info.memory_usage_count, usage.len());
    assert_eq!(info.commitment_step_count, 1);
}

#[test]
fn game_layer_auto_ids_are_deterministic_for_identical_turn_inputs() {
    fn run(dir: &tempfile::TempDir) -> Vec<String> {
        let mut game = open_game(dir);
        game.begin_turn(5).unwrap();
        let episode = game
            .record_episode(EpisodeRequest::new(5, "同一次钟声").participants(["alice"]))
            .unwrap();
        let document = game
            .remember(RememberRequest::new("钟声来自北方", "lore"))
            .unwrap();
        let commitment = game
            .add_commitment(
                CommitmentRequest::new("alice", CommitmentKind::Plan, "去钟楼看看")
                    .step(CommitmentStepRequest::new("准备绳子")),
            )
            .unwrap();
        let observation = game
            .observe(ObservationRequest::new(
                "alice",
                &episode,
                ObservationChannel::Witnessed,
            ))
            .unwrap();
        let summary = game
            .set_story_summary(StorySummaryRequest::new(
                StorySummaryKind::Session,
                "钟声",
                "Alice 听到了钟声",
                [&episode],
            ))
            .unwrap();
        game.adjust_relationship("alice", "bob", AttitudeDelta::new(0.1, 0.0, 0.0))
            .unwrap();
        game.commit_turn().unwrap();
        vec![
            episode,
            document,
            commitment.commitment_id,
            commitment.steps[0].step_id.clone(),
            observation.observation_id,
            summary.summary_id,
            game.relationship_history(None, None)[0].event_id.clone(),
            game.commitment_history(None)[0].event_id.clone(),
        ]
    }
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    let first = run(&left);
    let second = run(&right);
    assert_eq!(first, second);
    assert!(first.iter().all(|id| id.len() >= 18 && id.contains('_')));
    // 新一次运行 / 新回合不会复用同一 ID。
    let mut again = open_game(&left);
    again.begin_turn(6).unwrap();
    let next_episode = again
        .record_episode(EpisodeRequest::new(6, "下一次钟声"))
        .unwrap();
    assert_ne!(next_episode, first[0]);
}

#[test]
fn corrupt_new_cognition_fields_are_rejected_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(5).unwrap();
    game.record_episode(EpisodeRequest::new(5, "可观察事件").episode_id("evt_validate"))
        .unwrap();
    game.observe(
        ObservationRequest::new("bob", "evt_validate", ObservationChannel::Witnessed)
            .id("obs_validate"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    drop(game);
    let path = dir.path().join("game").join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["current"]["observations"]["obs_validate"]["confidence"] = json!(7.0);
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    assert!(matches!(
        GameMemory::open(dir.path()),
        Err(MemoryError::Corrupt(message)) if message.contains("观察")
    ));
}
