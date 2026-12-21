use std::fs;

use ai_game_for_memory::{
    CommitmentKind, CommitmentRequest, EpisodeRequest, EventIngestRequest, GameMemory, MemoryError,
    ObservationChannel, ObservationRequest, ObservationStatus, RecallOptions, RecallSource,
    RecallTriggerKind, RelationshipContext, RememberRequest, StorySummaryKind, StorySummaryRequest,
    TriggerRecallRequest,
};
use serde_json::{json, Value};

fn open_game(dir: &tempfile::TempDir) -> GameMemory {
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.register_actor("carol", "Carol").unwrap();
    game
}

#[test]
fn idempotency_replay_rejects_changed_source_parent_or_sequence_for_the_same_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    let base = EventIngestRequest::new(
        "event-key",
        EpisodeRequest::new(10, "同一个事件").episode_id("evt_idem_base"),
    )
    .source_event_id("upstream-1")
    .sequence(1);
    let original = game.ingest_event(base.clone()).unwrap();
    assert!(!original.replayed);

    let mut changed_source = base.clone();
    changed_source.source_event_id = Some("upstream-2".into());
    assert!(matches!(
        game.ingest_event(changed_source),
        Err(MemoryError::InvalidInput(message)) if message.contains("来源 / 父事件 / 序号")
    ));
    let mut changed_sequence = base.clone();
    changed_sequence.sequence = Some(2);
    assert!(matches!(
        game.ingest_event(changed_sequence),
        Err(MemoryError::InvalidInput(_))
    ));
    let mut changed_parent = base.clone();
    changed_parent.parent_event_ids.push("evt_unrelated".into());
    assert!(matches!(
        game.ingest_event(changed_parent),
        Err(MemoryError::InvalidInput(_))
    ));

    // 仅规范化空白后相同的元数据仍是同一个请求。
    let mut same_after_trim = base.clone();
    same_after_trim.source_event_id = Some(" upstream-1 ".into());
    let replay = game.ingest_event(same_after_trim).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.receipt, original.receipt);
    assert_eq!(game.pending_turn_info().unwrap().memory_operations, 1);
    game.commit_turn().unwrap();

    // 提交后仍然拒绝同键不同因果元数据，而不是返回旧回执。
    let mut changed_after_commit = base;
    changed_after_commit.source_event_id = Some("upstream-other".into());
    assert!(game.ingest_event(changed_after_commit).is_err());
    assert_eq!(game.event_receipts().len(), 1);
}

#[test]
fn observed_only_matches_participants_and_active_observations_are_unique() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "一盏灯熄灭了")
            .episode_id("evt_lamp")
            .scope(GameMemory::private_scope("bob"))
            .participant("carol"),
    )
    .unwrap();
    let first = game
        .observe(
            ObservationRequest::new("alice", "evt_lamp", ObservationChannel::Heard)
                .id("obs_first")
                .source_actor("bob"),
        )
        .unwrap();
    assert!(matches!(
        game.observe(ObservationRequest::new(
            "alice",
            "evt_lamp",
            ObservationChannel::Read
        )),
        Err(MemoryError::InvalidInput(message)) if message.contains("Active 观察")
    ));
    game.commit_turn().unwrap();

    // participants 也是 Episode 检索字段；observed_only 不能丢掉仅由参与者命中的事件。
    let participant_query = RecallOptions::world("carol").observed_only(true);
    let found = game.recall_for("alice", &participant_query).unwrap();
    assert_eq!(found.episodes.len(), 1);
    assert_eq!(found.episodes[0].episode.episode_id, "evt_lamp");
    assert_eq!(
        found.observations["evt_lamp"].observation_id,
        first.observation_id
    );

    // 撤回后可建立新的 Active 观察；旧的保留审计记录但不会再被选中。
    game.begin_turn(11).unwrap();
    game.retract_observation("obs_first", Some("听到的是误传"))
        .unwrap();
    let replacement = game
        .observe(
            ObservationRequest::new("alice", "evt_lamp", ObservationChannel::Read)
                .id("obs_second")
                .source_note("亲眼读到的值班记录"),
        )
        .unwrap();
    assert_eq!(replacement.status, ObservationStatus::Active);
    assert_eq!(
        game.observations(Some("alice"), false)[0].observation_id,
        "obs_first",
        "提交前读接口仍只返回已提交的旧观察"
    );
    assert_eq!(game.observations(Some("alice"), false).len(), 1);
    game.commit_turn().unwrap();
    let found = game.recall_for("alice", &participant_query).unwrap();
    assert_eq!(found.episodes.len(), 1);
    assert_eq!(found.observations["evt_lamp"].observation_id, "obs_second");
    assert_eq!(
        found.observations["evt_lamp"].channel,
        ObservationChannel::Read
    );
    assert_eq!(game.observations(Some("alice"), true).len(), 2);
}

#[test]
fn pending_recall_uses_effective_turn_time_commitments_relationships_and_usage_age() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.remember(RememberRequest::new("灯塔将在二十刻开启", "lore").doc_id("doc_lighthouse"))
        .unwrap();
    game.record_episode(EpisodeRequest::new(10, "灯塔亮了一次").episode_id("evt_lighthouse"))
        .unwrap();
    game.add_commitment(
        CommitmentRequest::new("alice", CommitmentKind::Plan, "在二十刻登上灯塔")
            .id("cm_due")
            .due_at(20),
    )
    .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Quest,
            "二十刻的灯塔",
            "灯塔将在二十刻开启",
            ["evt_lighthouse"],
        )
        .id("summary_due")
        .valid_range(Some(20), None),
    )
    .unwrap();
    game.commit_turn().unwrap();
    // 已提交回合 1 的一次使用；到 pending 回合 2 时应按年龄 1 衰减。
    game.trigger_recall(
        TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
            .cue("灯塔")
            .options(RecallOptions::world("灯塔")),
    )
    .unwrap();

    game.begin_turn(20).unwrap();
    game.add_commitment(
        CommitmentRequest::new("alice", CommitmentKind::Plan, "灯塔备选计划")
            .id("cm_new")
            .due_at(21),
    )
    .unwrap();
    game.adjust_relationship_with_context(
        "alice",
        "bob",
        ai_game_for_memory::AttitudeDelta::new(0.4, 0.2, 0.0),
        RelationshipContext::new()
            .reason("pending 关系原因")
            .episode("evt_lighthouse"),
    )
    .unwrap();

    let before = game
        .recall_for("alice", &RecallOptions::world("灯塔"))
        .unwrap();
    assert_eq!(before.game_time, 20);
    assert_eq!(before.intent, ai_game_for_memory::RecallIntent::Auto);
    assert!(before
        .summaries
        .iter()
        .any(|summary| summary.summary_id == "summary_due"));
    assert!(before
        .commitments
        .iter()
        .any(|commitment| commitment.commitment_id == "cm_new"));
    assert_eq!(
        before.relationships[0].last_reason.as_deref(),
        Some("pending 关系原因")
    );
    let before_reason = before
        .explanations
        .iter()
        .find(|item| item.source == RecallSource::Knowledge && item.id == "doc_lighthouse")
        .unwrap()
        .reason
        .clone();
    assert!(
        before_reason.contains("角色使用强度 0.636"),
        "{before_reason}"
    );

    let triggered = game
        .trigger_recall(
            TriggerRecallRequest::new("alice", RecallTriggerKind::CommitmentDue)
                .due_window(1)
                .options(RecallOptions::world("灯塔")),
        )
        .unwrap();
    assert_eq!(triggered.bundle.game_time, 20);
    assert!(triggered
        .reminders
        .iter()
        .any(|item| item.commitment_id == "cm_due"));
    assert!(triggered
        .reminders
        .iter()
        .any(|item| item.commitment_id == "cm_new"));
    let pending_after_trigger_reason = game
        .recall_for("alice", &RecallOptions::world("灯塔"))
        .unwrap()
        .explanations
        .into_iter()
        .find(|item| item.source == RecallSource::Knowledge && item.id == "doc_lighthouse")
        .unwrap()
        .reason;
    game.commit_turn().unwrap();

    let after = game
        .recall_for("alice", &RecallOptions::world("灯塔"))
        .unwrap();
    assert_eq!(after.game_time, 20);
    assert!(after
        .summaries
        .iter()
        .any(|summary| summary.summary_id == "summary_due"));
    assert_eq!(
        after.relationships[0].last_reason.as_deref(),
        Some("pending 关系原因")
    );
    let after_reason = after
        .explanations
        .iter()
        .find(|item| item.source == RecallSource::Knowledge && item.id == "doc_lighthouse")
        .unwrap()
        .reason
        .clone();
    assert_eq!(pending_after_trigger_reason, after_reason);
}

#[test]
fn corrupt_pending_cognition_payload_is_rejected_before_it_can_commit() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(5).unwrap();
    game.record_episode(EpisodeRequest::new(5, "待提交事件").episode_id("evt_pending"))
        .unwrap();
    game.observe(
        ObservationRequest::new("bob", "evt_pending", ObservationChannel::Witnessed)
            .id("obs_pending"),
    )
    .unwrap();
    drop(game);

    let path = dir.path().join("game").join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["pending"]["observation_upserts"]["obs_pending"]["confidence"] = json!(7.0);
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    assert!(matches!(
        GameMemory::open(dir.path()),
        Err(MemoryError::Corrupt(message)) if message.contains("pending")
    ));
}

#[test]
fn committed_summary_replacement_must_exist_and_revision_overflow_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(5).unwrap();
    game.record_episode(EpisodeRequest::new(5, "摘要证据").episode_id("evt_summary"))
        .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "章节",
            "章节正文",
            ["evt_summary"],
        )
        .id("summary_audit"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    drop(game);

    let path = dir.path().join("game").join("state.json");
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut ghost = original.clone();
    ghost["current"]["summaries"]["summary_audit"]["superseded_by"] = json!("ghost_summary");
    fs::write(&path, serde_json::to_vec_pretty(&ghost).unwrap()).unwrap();
    assert!(matches!(
        GameMemory::open(dir.path()),
        Err(MemoryError::Corrupt(message)) if message.contains("摘要")
    ));

    let mut overflow = original;
    overflow["current"]["summaries"]["summary_audit"]["revision"] = json!(u32::MAX);
    fs::write(&path, serde_json::to_vec_pretty(&overflow).unwrap()).unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.begin_turn(6).unwrap();
    assert!(matches!(
        game.set_story_summary(
            StorySummaryRequest::new(
                StorySummaryKind::Chapter,
                "章节修订",
                "章节正文修订",
                ["evt_summary"],
            )
            .id("summary_audit"),
        ),
        Err(MemoryError::InvalidInput(message)) if message.contains("u32 上限")
    ));
    assert!(game.discard_turn().unwrap());
}
