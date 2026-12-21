//! v0.4 游戏认知层切片：观察来源 → 触发召回 → 章节摘要 → 关系历史 → 计划提醒 → 幂等事件 → 存档。

use ai_game_for_memory::{
    CommitmentKind, CommitmentRequest, CommitmentStepRequest, CommitmentStepStatus, EpisodeRequest,
    EventIngestRequest, GameMemory, MemoryError, ObservationChannel, ObservationRequest,
    RecallOptions, RecallTriggerKind, RelationshipContext, RelationshipRequest, StorySummaryKind,
    StorySummaryRequest, TriggerRecallRequest,
};

fn main() -> Result<(), MemoryError> {
    let dir = tempfile::tempdir()?;
    let mut game = GameMemory::open(dir.path())?;
    game.register_actor("alice", "Alice · 信使")?;
    game.register_actor("bob", "Bob · 酒馆老板")?;

    game.begin_turn(10)?;
    game.record_episode(
        EpisodeRequest::new(10, "Alice 在钟楼暗格里找到银钥匙")
            .episode_id("ep_found_key")
            .participants(["alice"])
            .importance(5),
    )?;
    // Bob 不在场：同一个事件只存一次，但 Bob 只知道 Alice 告诉他的版本。
    game.observe(
        ObservationRequest::new("bob", "ep_found_key", ObservationChannel::Heard)
            .id("obs_bob_heard_key")
            .source_actor("alice")
            .source_note("Alice 在酒馆亲口说的")
            .confidence(0.65),
    )?;
    let summary = game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "第一章：钟楼里的钥匙",
            "Alice 找到了银钥匙，并把这个消息告诉了 Bob。",
            ["ep_found_key"],
        )
        .id("chapter_1")
        .importance(4),
    )?;
    let commitment = game.add_commitment(
        CommitmentRequest::new("alice", CommitmentKind::Promise, "天亮前把钥匙带给 Bob")
            .id("cm_deliver_key")
            .counterparty("bob")
            .due_at(15)
            .step(
                CommitmentStepRequest::new("确认钟楼大门已锁")
                    .id("check_tower")
                    .due_at(12),
            )
            .step(
                CommitmentStepRequest::new("把钥匙交给 Bob")
                    .id("hand_over_key")
                    .due_at(15),
            ),
    )?;
    game.update_commitment_step(
        &commitment.commitment_id,
        "check_tower",
        CommitmentStepStatus::Done,
        Some("Alice 离开前已锁门"),
    )?;
    let relationship = game.set_relationship_with_context(
        RelationshipRequest::new("bob", "alice")
            .trust(0.7)
            .affinity(0.3),
        RelationshipContext::new()
            .reason("Alice 主动分享钥匙的消息")
            .episode("ep_found_key"),
    )?;
    // 同一上游事件被重发时返回原回执，不重复记录 Episode；父事件和序号进入因果链。
    let event = EventIngestRequest::new(
        "upstream-key-found-v1",
        EpisodeRequest::new(10, "钟楼在钥匙被取出后响了三声")
            .episode_id("ep_bells")
            .importance(3),
    )
    .source_event_id("upstream/key-found")
    .caused_by("ep_found_key")
    .sequence(2);
    let first = game.ingest_event(event.clone())?;
    assert!(!first.replayed);
    let replay = game.ingest_event(event)?;
    assert!(replay.replayed);
    game.commit_turn()?;

    // 进入“交钥匙”规划时刻：默认 Planning，并同时给出承诺与未完成步骤提醒。
    let triggered = game.trigger_recall(
        TriggerRecallRequest::new("alice", RecallTriggerKind::CommitmentDue).due_window(5),
    )?;
    assert!(triggered
        .reminders
        .iter()
        .any(|item| item.commitment_id == "cm_deliver_key"));
    assert!(triggered
        .step_reminders
        .iter()
        .any(|item| item.step_id == "hand_over_key"));
    assert!(!triggered
        .step_reminders
        .iter()
        .any(|item| item.step_id == "check_tower"));
    println!("{}", triggered.bundle.render_prompt(1_800).text);

    // Bob 用观察专用召回看到“听说”的版本，而不是因为共享 world scope 变成全知。
    let bob = game.recall_for(
        "bob",
        &RecallOptions::new("银钥匙")
            .observed_only(true)
            .max_summaries(1),
    )?;
    assert_eq!(bob.episodes[0].episode.episode_id, "ep_found_key");
    let observed = bob.observations.get("ep_found_key").expect("Bob 的观察");
    assert_eq!(observed.source_actor_id.as_deref(), Some("alice"));
    println!(
        "\n=== Bob 的受限认知 ===\n{}",
        bob.render_prompt(1_200).text
    );

    game.save_game("before_delivery", Some("交钥匙前"))?;
    game.begin_turn(12)?;
    game.retract_observation("obs_bob_heard_key", Some("Alice 承认自己拿错了钥匙"))?;
    game.invalidate_story_summary(&summary.summary_id, "钥匙身份被更正", None)?;
    game.remove_relationship_with_context(
        "bob",
        "alice",
        RelationshipContext::new().reason("发现 Alice 说谎"),
    )?;
    game.commit_turn()?;
    assert!(game
        .recall_for("bob", &RecallOptions::new("银钥匙").observed_only(true))?
        .episodes
        .is_empty());
    assert_eq!(
        game.relationship_history(Some("bob"), Some("alice")).len(),
        2
    );

    game.load_game("before_delivery")?;
    assert_eq!(game.get_story_summary("chapter_1").unwrap().revision, 1);
    assert_eq!(
        game.observations(Some("bob"), false)[0].observation_id,
        "obs_bob_heard_key"
    );
    assert_eq!(game.event_receipts().len(), 1);
    println!(
        "\n读档恢复：章节摘要仍有效、Bob 仍相信听到的版本、关系仍存在（最近原因：{}）。",
        game.relationships(Some("bob"))
            .first()
            .and_then(|item| item.last_reason.as_deref())
            .unwrap_or("无")
    );
    assert_eq!(
        relationship.last_reason.as_deref(),
        Some("Alice 主动分享钥匙的消息")
    );
    Ok(())
}
