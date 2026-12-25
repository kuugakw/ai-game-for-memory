use std::fs;

use ai_game_for_memory::{
    ActorForgettingPolicy, AttitudeDelta, CommitmentKind, CommitmentRequest, CommitmentStatus,
    EpisodeRequest, GameMemory, ObservationChannel, ObservationRequest, ObservationStatus,
    RecallOptions, RecallSource, RelationshipChannel, RelationshipContext, RelationshipEventKind,
    RelationshipRequest, RetellObservationRequest, StorySummaryKind, StorySummaryRequest,
    StorySummaryStatus,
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
fn retell_builds_provenance_chain_decays_confidence_and_shows_hop_in_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "钟楼下面藏着北门的钥匙")
            .episode_id("evt_hidden")
            .scope(GameMemory::private_scope("bob")),
    )
    .unwrap();
    let direct = game
        .observe(
            ObservationRequest::new("bob", "evt_hidden", ObservationChannel::Witnessed)
                .id("obs_bob"),
        )
        .unwrap();
    assert_eq!(direct.hop_count, 0);
    assert_eq!(direct.origin_actor_id.as_deref(), Some("bob"));
    assert!(direct.derived_from_observation_id.is_none());
    let first = game
        .retell_observation(RetellObservationRequest::new("obs_bob", "alice").id("obs_alice"))
        .unwrap();
    assert_eq!(first.hop_count, 1);
    assert_eq!(first.origin_actor_id.as_deref(), Some("bob"));
    assert_eq!(first.source_actor_id.as_deref(), Some("bob"));
    assert_eq!(
        first.derived_from_observation_id.as_deref(),
        Some("obs_bob")
    );
    assert!((first.confidence - 0.8).abs() < 1e-6);
    let second = game
        .retell_observation(
            RetellObservationRequest::new("obs_alice", "carol")
                .id("obs_carol")
                .source_note("在酒馆听 Alice 说的"),
        )
        .unwrap();
    assert_eq!(second.hop_count, 2);
    assert_eq!(second.origin_actor_id.as_deref(), Some("bob"));
    assert_eq!(second.source_actor_id.as_deref(), Some("alice"));
    assert!((second.confidence - 0.64).abs() < 1e-6);
    let ids: Vec<String> = game
        .observation_chain("obs_carol")
        .unwrap()
        .into_iter()
        .map(|item| item.observation_id)
        .collect();
    assert_eq!(ids, vec!["obs_bob", "obs_alice", "obs_carol"]);
    assert!(matches!(
        game.retell_observation(RetellObservationRequest::new("obs_alice", "carol")),
        Err(ai_game_for_memory::MemoryError::InvalidInput(message))
            if message.contains("Active 观察")
    ));
    game.commit_turn().unwrap();
    drop(game);
    let mut game = GameMemory::open(dir.path()).unwrap();

    let bundle = game
        .recall_for("carol", &RecallOptions::new("北门的钥匙"))
        .unwrap();
    assert_eq!(bundle.episodes.len(), 1);
    let observation = &bundle.observations["evt_hidden"];
    assert_eq!(observation.observation_id, "obs_carol");
    let prompt = bundle.render_prompt(2_000);
    assert!(prompt.text.contains("转述第 2 手"));
    assert!(prompt.text.contains("根源 bob"));

    game.begin_turn(11).unwrap();
    game.retract_observation("obs_alice", Some("Alice 承认自己没听清"))
        .unwrap();
    assert!(matches!(
        game.retell_observation(RetellObservationRequest::new("obs_alice", "bob")),
        Err(ai_game_for_memory::MemoryError::InvalidInput(message))
            if message.contains("已撤回")
    ));
    game.discard_turn().unwrap();
}

#[test]
fn summary_history_records_invalidation_and_correction_cascade() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "旧章节证据").episode_id("evt_chapter"))
        .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "章节",
            "原始正文",
            ["evt_chapter"],
        )
        .id("ss_chapter")
        .visible_to(["alice"]),
    )
    .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(11).unwrap();
    game.invalidate_story_summary("ss_chapter", "作者重写章节", None)
        .unwrap();
    game.commit_turn().unwrap();
    let history = game.story_summary_history("ss_chapter");
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].summary.status, StorySummaryStatus::Active);
    assert_eq!(history[1].summary.status, StorySummaryStatus::Invalidated);
    assert_eq!(history[1].summary.revision, 1);
    assert_eq!(
        history[1].summary.invalidation_reason.as_deref(),
        Some("作者重写章节")
    );

    game.begin_turn(13).unwrap();
    game.record_episode(EpisodeRequest::new(12, "会被撤回的章节证据").episode_id("evt_retracted"))
        .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "撤回章节",
            "引用会被撤回的证据",
            ["evt_retracted"],
        )
        .id("ss_retracted")
        .visible_to(["alice"]),
    )
    .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(13).unwrap();
    game.retract_episode("evt_retracted", "证据记录错误")
        .unwrap();
    game.commit_turn().unwrap();
    let history = game.story_summary_history("ss_retracted");
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].summary.status, StorySummaryStatus::Active);
    assert_eq!(history[1].summary.status, StorySummaryStatus::Invalidated);
    assert!(history[1]
        .summary
        .invalidation_reason
        .as_deref()
        .unwrap()
        .contains("证据记录错误"));
}

#[test]
fn legacy_summary_invalidation_backfills_its_active_version() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "旧版本摘要证据").episode_id("evt_legacy"))
        .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "旧摘要",
            "旧摘要正文",
            ["evt_legacy"],
        )
        .id("ss_legacy")
        .visible_to(["alice"]),
    )
    .unwrap();
    game.commit_turn().unwrap();
    drop(game);
    let path = dir.path().join("game").join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["current"]["summary_revisions"] = serde_json::json!({});
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    assert!(game.story_summary_history("ss_legacy").is_empty());
    game.begin_turn(11).unwrap();
    game.invalidate_story_summary("ss_legacy", "旧摘要已过时", None)
        .unwrap();
    game.commit_turn().unwrap();
    let history = game.story_summary_history("ss_legacy");
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].summary.status, StorySummaryStatus::Active);
    assert_eq!(history[0].summary.summary, "旧摘要正文");
    assert_eq!(history[1].summary.status, StorySummaryStatus::Invalidated);
}

#[test]
fn already_invalidated_legacy_summary_gets_missing_final_snapshot_on_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "升级前已失效摘要的证据").episode_id("evt_old_invalid"),
    )
    .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "升级前摘要",
            "升级前正文",
            ["evt_old_invalid"],
        )
        .id("ss_old_invalid")
        .visible_to(["alice"]),
    )
    .unwrap();
    game.commit_turn().unwrap();
    // 模拟 v0.5 数据：正文已有 Active r1 快照，但失效发生在 v0.7 之前，没有失效快照。
    game.begin_turn(11).unwrap();
    game.invalidate_story_summary("ss_old_invalid", "升级前已失效", None)
        .unwrap();
    game.commit_turn().unwrap();
    drop(game);
    let path = dir.path().join("game").join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let active = state["current"]["summary_revisions"]["ss_old_invalid"][0].clone();
    state["current"]["summary_revisions"]["ss_old_invalid"] = json!([active]);
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    let game = GameMemory::open(dir.path()).unwrap();
    let history = game.story_summary_history("ss_old_invalid");
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].summary.status, StorySummaryStatus::Active);
    assert_eq!(history[1].summary.status, StorySummaryStatus::Invalidated);
    assert_eq!(history[1].summary.summary, "升级前正文");
    assert_eq!(
        history[1].summary.invalidation_reason.as_deref(),
        Some("升级前已失效")
    );
}

#[test]
fn validation_rejects_forged_direct_origin_and_active_observation_on_corrected_event() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "来源校验事件").episode_id("evt_origin"))
        .unwrap();
    game.observe(
        ObservationRequest::new("bob", "evt_origin", ObservationChannel::Witnessed)
            .id("obs_origin"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    drop(game);
    let path = dir.path().join("game").join("state.json");
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut forged = original.clone();
    forged["current"]["observations"]["obs_origin"]["origin_actor_id"] = json!("carol");
    fs::write(&path, serde_json::to_vec_pretty(&forged).unwrap()).unwrap();
    assert!(matches!(
        GameMemory::open(dir.path()),
        Err(ai_game_for_memory::MemoryError::Corrupt(message))
            if message.contains("直接观察")
    ));
    fs::write(&path, serde_json::to_vec_pretty(&original).unwrap()).unwrap();

    // 正常撤回后若把旧观察手工改回 Active，重开校验必须发现它指向已更正事件。
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.begin_turn(11).unwrap();
    game.retract_episode("evt_origin", "事件记录错误").unwrap();
    game.commit_turn().unwrap();
    drop(game);
    let mut stale = serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    stale["current"]["observations"]["obs_origin"]["status"] = json!("active");
    stale["current"]["observations"]["obs_origin"]["retracted_turn"] = Value::Null;
    stale["current"]["observations"]["obs_origin"]["retraction_reason"] = Value::Null;
    fs::write(&path, serde_json::to_vec_pretty(&stale).unwrap()).unwrap();
    assert!(matches!(
        GameMemory::open(dir.path()),
        Err(ai_game_for_memory::MemoryError::Corrupt(message))
            if message.contains("已撤回 / 更正")
    ));
}

#[test]
fn retracting_rumor_source_cascades_descendants_and_repairs_legacy_active_child() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "码头的秘密货箱").episode_id("evt_rumor"))
        .unwrap();
    game.observe(
        ObservationRequest::new("bob", "evt_rumor", ObservationChannel::Witnessed).id("obs_b"),
    )
    .unwrap();
    game.retell_observation(RetellObservationRequest::new("obs_b", "alice").id("obs_a"))
        .unwrap();
    game.retell_observation(RetellObservationRequest::new("obs_a", "carol").id("obs_c"))
        .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(11).unwrap();
    let root = game
        .retract_observation("obs_b", Some("Bob 承认自己只是猜测"))
        .unwrap();
    assert_eq!(
        root.retraction_reason.as_deref(),
        Some("Bob 承认自己只是猜测")
    );
    game.commit_turn().unwrap();
    for observation in game.observations(None, true) {
        assert_eq!(observation.status, ObservationStatus::Retracted);
        if observation.observation_id != "obs_b" {
            assert!(observation
                .retraction_reason
                .as_deref()
                .unwrap()
                .contains("来源观察 `obs_b` 已撤回"));
        }
    }
    // 再次撤回已撤回的根是幂等成功，不改变链。
    game.begin_turn(12).unwrap();
    game.retract_observation("obs_b", None).unwrap();
    game.commit_turn().unwrap();
    assert!(game
        .recall_for("carol", &RecallOptions::new("秘密货箱"))
        .unwrap()
        .episodes
        .is_empty());
    drop(game);

    // 模拟旧 v0.7 状态：根已撤回，但直接父 obs_a 与末端 obs_c 仍有遗留 Active。
    // 这样 retell / 审计不能只检查直接父节点，必须沿链看到根 obs_b 已撤回。
    let path = dir.path().join("game").join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["current"]["observations"]["obs_a"]["status"] = json!("active");
    state["current"]["observations"]["obs_a"]["retracted_turn"] = Value::Null;
    state["current"]["observations"]["obs_a"]["retraction_reason"] = Value::Null;
    state["current"]["observations"]["obs_c"]["status"] = json!("active");
    state["current"]["observations"]["obs_c"]["retracted_turn"] = Value::Null;
    state["current"]["observations"]["obs_c"]["retraction_reason"] = Value::Null;
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    let audit = game.audit_game_memory();
    assert!(audit.issues.iter().any(|issue| {
        issue.code == "derived_observation_source_inactive"
            && issue.memory_ids.contains(&"obs_c".to_string())
            && issue.memory_ids.contains(&"obs_b".to_string())
    }));
    // 审计提示不等于可以继续使用：遗留的 Active 后代在祖先链断开时必须 fail-closed。
    assert!(game
        .recall_for("carol", &RecallOptions::new("秘密货箱"))
        .unwrap()
        .episodes
        .is_empty());
    assert!(game
        .recall_for(
            "carol",
            &RecallOptions::world("秘密货箱").observed_only(true)
        )
        .unwrap()
        .episodes
        .is_empty());
    game.register_actor("dave", "Dave").unwrap();
    game.begin_turn(13).unwrap();
    assert!(matches!(
        game.retell_observation(
            RetellObservationRequest::new("obs_c", "dave").id("obs_d")
        ),
        Err(ai_game_for_memory::MemoryError::InvalidInput(message))
            if message.contains("祖先") && message.contains("已撤回")
    ));
    assert!(game.get_observation("obs_d").is_none());
    let repaired = game
        .retract_observation("obs_b", Some("重试时的新原因不应覆盖已记录历史"))
        .unwrap();
    assert_eq!(
        repaired.retraction_reason.as_deref(),
        Some("Bob 承认自己只是猜测")
    );
    game.commit_turn().unwrap();
    let carol = game
        .observations(Some("carol"), true)
        .into_iter()
        .find(|item| item.observation_id == "obs_c")
        .unwrap();
    assert_eq!(carol.status, ObservationStatus::Retracted);
    assert!(carol
        .retraction_reason
        .as_deref()
        .unwrap()
        .contains("来源观察 `obs_b` 已撤回"));
    assert!(carol
        .retraction_reason
        .as_deref()
        .unwrap()
        .contains("Bob 承认自己只是猜测"));
    assert!(!carol
        .retraction_reason
        .as_deref()
        .unwrap()
        .contains("重试时的新原因"));
}

#[test]
fn audit_flags_summary_reader_that_lost_visible_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "只给 Alice 看的秘密")
            .episode_id("evt_reader")
            .scope(GameMemory::private_scope("alice")),
    )
    .unwrap();
    game.observe(
        ObservationRequest::new("bob", "evt_reader", ObservationChannel::Heard)
            .source_actor("alice")
            .id("obs_reader_bob"),
    )
    .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "读者校验",
            "Alice 和 Bob 都知道的秘密",
            ["evt_reader"],
        )
        .id("ss_reader")
        .visible_to(["alice", "bob"]),
    )
    .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(11).unwrap();
    game.retract_observation("obs_reader_bob", Some("Bob 听错了"))
        .unwrap();
    let audit = game.audit_game_memory();
    let issue = audit
        .issues
        .iter()
        .find(|issue| issue.code == "summary_evidence_unavailable_to_reader")
        .expect("summary reader should be flagged");
    assert!(issue.memory_ids.contains(&"ss_reader".to_string()));
    assert!(issue.memory_ids.contains(&"bob".to_string()));
    assert!(!issue.memory_ids.contains(&"alice".to_string()));
    let bob_summaries = game
        .recall_for("bob", &RecallOptions::new("秘密"))
        .unwrap()
        .summaries;
    assert!(bob_summaries.is_empty());
}

#[test]
fn cold_start_actor_forgetting_is_opt_in_only_for_old_unrecalled_observations() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "从未再被想起的旧事").episode_id("evt_cold"))
        .unwrap();
    game.observe(
        ObservationRequest::new("alice", "evt_cold", ObservationChannel::Witnessed).id("obs_cold"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    for time in [20, 30, 40] {
        game.begin_turn(time).unwrap();
        game.commit_turn().unwrap();
    }
    game.begin_turn(50).unwrap();
    let policy = ActorForgettingPolicy::new(0.6, 3).sources([RecallSource::Episode]);
    assert!(game
        .preview_actor_forgetting_candidates("alice", &policy)
        .unwrap()
        .is_empty());
    assert!(game
        .apply_actor_forgetting("alice", &policy)
        .unwrap()
        .is_empty());
    let cold = policy.clone().unrecalled_min_age_turns(3);
    let candidates = game
        .preview_actor_forgetting_candidates("alice", &cold)
        .unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].memory_id, "evt_cold");
    assert_eq!(candidates[0].source, RecallSource::Episode);
    assert_eq!(candidates[0].age_turns, 4);
    assert_eq!(candidates[0].last_recalled_turn, None);
    assert_eq!(candidates[0].strength, None);
    // 旧的使用记录预览保持兼容：不把冷启动候选混进 MemoryUsage 列表。
    assert!(game
        .preview_actor_forgetting("alice", &cold)
        .unwrap()
        .is_empty());
    let applied = game.apply_actor_forgetting("alice", &cold).unwrap();
    assert_eq!(applied.len(), 1);
    assert!(applied[0]
        .reason
        .contains("unrecalled observation age 4 >= 3"));
    assert!(game
        .recall_for("alice", &RecallOptions::new("旧事"))
        .unwrap()
        .episodes
        .is_empty());
    game.discard_turn().unwrap();
    assert_eq!(
        game.recall_for("alice", &RecallOptions::new("旧事"))
            .unwrap()
            .episodes
            .len(),
        1
    );
    game.begin_turn(50).unwrap();
    game.apply_actor_forgetting("alice", &cold).unwrap();
    game.commit_turn().unwrap();
    assert_eq!(game.actor_suppressions(Some("alice")).len(), 1);
    assert!(game
        .recall_for("alice", &RecallOptions::new("旧事"))
        .unwrap()
        .episodes
        .is_empty());
}

#[test]
fn retracted_or_corrected_episode_cannot_be_observed_again_before_or_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "later retracted").episode_id("ev_retract"))
        .unwrap();
    game.record_episode(EpisodeRequest::new(10, "later corrected").episode_id("ev_correct"))
        .unwrap();
    game.observe(
        ObservationRequest::new("alice", "ev_retract", ObservationChannel::Witnessed)
            .id("obs_retract"),
    )
    .unwrap();
    game.observe(
        ObservationRequest::new("alice", "ev_correct", ObservationChannel::Witnessed)
            .id("obs_correct"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    drop(game);

    let mut game = GameMemory::open(dir.path()).unwrap();
    game.begin_turn(20).unwrap();
    game.retract_episode("ev_retract", "bad record").unwrap();
    game.correct_episode(
        "ev_correct",
        EpisodeRequest::new(20, "corrected").episode_id("ev_replacement"),
        "replace record",
    )
    .unwrap();
    for (episode_id, observation_id) in [
        ("ev_retract", "obs_retract_again"),
        ("ev_correct", "obs_correct_again"),
    ] {
        assert!(matches!(
            game.observe(
                ObservationRequest::new("alice", episode_id, ObservationChannel::Inferred)
                    .id(observation_id)
            ),
            Err(ai_game_for_memory::MemoryError::InvalidInput(message))
                if message.contains("不能重新观察旧内容")
        ));
        assert!(game.get_observation(observation_id).is_none());
    }
    game.observe(
        ObservationRequest::new("alice", "ev_replacement", ObservationChannel::Witnessed)
            .id("obs_replacement"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    drop(game);

    let mut game = GameMemory::open(dir.path()).unwrap();
    assert_eq!(
        game.get_observation("obs_replacement").unwrap().status,
        ObservationStatus::Active
    );
    assert_eq!(
        game.get_observation("obs_retract").unwrap().status,
        ObservationStatus::Retracted
    );
    game.begin_turn(30).unwrap();
    assert!(matches!(
        game.observe(
            ObservationRequest::new("alice", "ev_retract", ObservationChannel::Inferred)
                .id("obs_retract_later")
        ),
        Err(ai_game_for_memory::MemoryError::InvalidInput(_))
    ));
}

#[test]
fn relationship_changes_reject_corrected_evidence_and_audit_existing_stale_events() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "trust evidence").episode_id("ev_trust"))
        .unwrap();
    game.record_episode(EpisodeRequest::new(10, "corrected evidence").episode_id("ev_later"))
        .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(20).unwrap();
    game.set_relationship_with_context(
        RelationshipRequest::new("alice", "bob"),
        RelationshipContext::new()
            .reason("trust")
            .episode("ev_trust"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(30).unwrap();
    game.retract_episode("ev_trust", "misremembered").unwrap();
    game.correct_episode(
        "ev_later",
        EpisodeRequest::new(30, "replacement evidence").episode_id("ev_later_v2"),
        "corrected",
    )
    .unwrap();
    assert!(game
        .audit_game_memory()
        .issues
        .iter()
        .any(|issue| issue.code == "relationship_evidence_corrected"));
    for episode_id in ["ev_trust", "ev_later"] {
        assert!(matches!(
            game.set_relationship_with_context(
                RelationshipRequest::new("bob", "alice"),
                RelationshipContext::new()
                    .reason("should fail")
                    .episode(episode_id)
            ),
            Err(ai_game_for_memory::MemoryError::InvalidInput(message))
                if message.contains("不能引用已撤回 / 更正")
        ));
    }
    game.commit_turn().unwrap();
    let audit = game.audit_game_memory();
    assert!(audit.issues.iter().any(|issue| {
        issue.code == "relationship_evidence_corrected"
            && issue.memory_ids.len() == 1
            && issue.memory_ids[0].starts_with("rh_")
    }));
}

#[test]
fn plain_retraction_after_correction_with_same_reason_is_a_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "original").episode_id("ev_original"))
        .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(20).unwrap();
    let corrected = game
        .correct_episode(
            "ev_original",
            EpisodeRequest::new(20, "replacement").episode_id("ev_new"),
            "same reason",
        )
        .unwrap();
    assert_eq!(corrected.superseded_by.as_deref(), Some("ev_new"));
    assert!(matches!(
        game.retract_episode("ev_original", "same reason"),
        Err(ai_game_for_memory::MemoryError::InvalidInput(message))
            if message.contains("不能再次改成不同结果")
    ));
    game.commit_turn().unwrap();
    assert_eq!(
        game.episode_corrections()[0].superseded_by.as_deref(),
        Some("ev_new")
    );
}

#[test]
fn invalidating_an_already_invalidated_summary_checks_the_full_result() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "original source").episode_id("ev_summary"))
        .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "Old",
            "old summary",
            ["ev_summary"],
        )
        .id("ss_old"),
    )
    .unwrap();
    game.set_story_summary(
        StorySummaryRequest::new(
            StorySummaryKind::Chapter,
            "New",
            "new summary",
            ["ev_summary"],
        )
        .id("ss_new"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(20).unwrap();
    game.invalidate_story_summary("ss_old", "first reason", None)
        .unwrap();
    let exact_replay = game
        .invalidate_story_summary("ss_old", "first reason", None)
        .unwrap();
    assert_eq!(
        exact_replay.invalidation_reason.as_deref(),
        Some("first reason")
    );
    assert!(exact_replay.superseded_by.is_none());
    let different = game.invalidate_story_summary("ss_old", "different reason", None);
    assert!(
        matches!(
            &different,
            Err(ai_game_for_memory::MemoryError::InvalidInput(message))
                if message.contains("不能再次改成不同")
        ),
        "{different:?}"
    );
    assert!(matches!(
        game.invalidate_story_summary("ss_old", "first reason", Some("ss_new")),
        Err(ai_game_for_memory::MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        game.invalidate_story_summary("ss_old", "first reason", Some("missing")),
        Err(ai_game_for_memory::MemoryError::InvalidInput(_))
    ));
    game.commit_turn().unwrap();
    let persisted = game.get_story_summary("ss_old").unwrap();
    assert_eq!(
        persisted.invalidation_reason.as_deref(),
        Some("first reason")
    );
    assert!(persisted.superseded_by.is_none());
}

#[test]
fn settled_commitment_only_replays_idempotently_when_reason_and_evidence_match() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "first proof").episode_id("ev_proof_1"))
        .unwrap();
    game.add_commitment(
        CommitmentRequest::new("alice", CommitmentKind::Plan, "finish the task").id("cm_once"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(20).unwrap();
    game.settle_commitment(
        "cm_once",
        CommitmentStatus::Fulfilled,
        "done",
        vec!["ev_proof_1".into()],
    )
    .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(30).unwrap();
    game.record_episode(EpisodeRequest::new(30, "second proof").episode_id("ev_proof_2"))
        .unwrap();
    let replayed = game
        .settle_commitment(
            "cm_once",
            CommitmentStatus::Fulfilled,
            "done",
            vec!["ev_proof_1".into()],
        )
        .unwrap();
    assert_eq!(replayed.last_resolution_reason.as_deref(), Some("done"));
    assert!(matches!(
        game.settle_commitment(
            "cm_once",
            CommitmentStatus::Fulfilled,
            "done elsewhere",
            vec!["ev_proof_1".into()],
        ),
        Err(ai_game_for_memory::MemoryError::InvalidInput(message))
            if message.contains("原因 / 证据不同")
    ));
    assert!(matches!(
        game.settle_commitment(
            "cm_once",
            CommitmentStatus::Fulfilled,
            "done",
            vec!["ev_proof_2".into()],
        ),
        Err(ai_game_for_memory::MemoryError::InvalidInput(_))
    ));
    game.commit_turn().unwrap();
    let settled = game
        .commitments(None)
        .into_iter()
        .find(|c| c.commitment_id == "cm_once")
        .unwrap();
    assert_eq!(settled.last_resolution_reason.as_deref(), Some("done"));
    let settlement = game
        .commitment_history(Some("cm_once"))
        .into_iter()
        .find(|event| event.to_status == CommitmentStatus::Fulfilled)
        .unwrap();
    assert_eq!(
        settlement.evidence_episode_ids,
        vec!["ev_proof_1".to_string()]
    );
}

#[test]
fn location_distance_overflow_is_an_error_not_silent_unreachability() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    for (id, name) in [("a", "A"), ("b", "B"), ("c", "C")] {
        game.register_location(id, name).unwrap();
    }
    game.link_locations("a", "b", i64::MAX).unwrap();
    game.link_locations("b", "c", 1).unwrap();
    assert_eq!(
        game.shortest_location_distance("a", "b").unwrap(),
        Some(i64::MAX)
    );
    assert!(matches!(
        game.shortest_location_distance("a", "c"),
        Err(ai_game_for_memory::MemoryError::InvalidInput(message))
            if message.contains("超出 i64 范围")
    ));
    // 半径之外的溢出节点只应被排除，不能让整个 nearby 查询失败。
    assert!(game.nearby_locations("a", 0).unwrap().is_empty());
    assert_eq!(
        game.nearby_locations("a", i64::MAX).unwrap(),
        vec![("b".to_string(), i64::MAX)]
    );
}

#[test]
fn identical_correct_episode_retry_is_idempotent_with_explicit_and_generated_ids() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "original").episode_id("ev_original"))
        .unwrap();
    let replacement = EpisodeRequest::new(10, "corrected").episode_id("ev_replacement");
    let first = game
        .correct_episode("ev_original", replacement.clone(), "fix record")
        .unwrap();
    assert_eq!(first.superseded_by.as_deref(), Some("ev_replacement"));
    assert_eq!(game.pending_turn_info().unwrap().memory_operations, 2);
    let persisted: Value =
        serde_json::from_slice(&fs::read(game.workspace().join("game/state.json")).unwrap())
            .unwrap();
    assert!(
        persisted["pending"]["episode_corrections"]["ev_original"].is_object(),
        "pending correction was not persisted: {persisted}"
    );
    let mut changed_importance = replacement.clone();
    changed_importance.importance = 5;
    assert!(matches!(
        game.correct_episode("ev_original", changed_importance, "fix record"),
        Err(ai_game_for_memory::MemoryError::InvalidInput(message))
            if message.contains("不同的更正替换内容")
    ));
    assert_eq!(game.pending_turn_info().unwrap().memory_operations, 2);
    let retried = game
        .correct_episode("ev_original", replacement.clone(), "fix record")
        .unwrap();
    assert_eq!(retried, first);
    assert_eq!(game.pending_turn_info().unwrap().memory_operations, 2);
    let committed = game.commit_turn().unwrap();
    assert_eq!(committed.memory.len(), 2);

    game.begin_turn(20).unwrap();
    let after_commit = game
        .correct_episode("ev_original", replacement, "fix record")
        .unwrap();
    assert_eq!(after_commit, first);
    assert_eq!(game.pending_turn_info().unwrap().memory_operations, 0);

    let auto_dir = tempfile::tempdir().unwrap();
    let mut auto = open_game(&auto_dir);
    auto.begin_turn(10).unwrap();
    auto.record_episode(EpisodeRequest::new(10, "original auto").episode_id("ev_auto_original"))
        .unwrap();
    let automatic = EpisodeRequest::new(10, "corrected auto");
    let first_auto = auto
        .correct_episode("ev_auto_original", automatic.clone(), "auto fix")
        .unwrap();
    let generated = first_auto.superseded_by.clone().unwrap();
    assert!(generated.starts_with("ep_"));
    assert_eq!(
        auto.correct_episode("ev_auto_original", automatic.clone(), "auto fix")
            .unwrap(),
        first_auto
    );
    assert_eq!(auto.pending_turn_info().unwrap().memory_operations, 2);
    let committed_auto = auto.commit_turn().unwrap();
    assert_eq!(committed_auto.memory.len(), 2);
    auto.begin_turn(20).unwrap();
    assert_eq!(
        auto.correct_episode("ev_auto_original", automatic, "auto fix")
            .unwrap(),
        first_auto
    );
}

#[test]
fn public_only_placeholder_first_private_change_has_no_private_before() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.set_public_relationship_with_context(
        RelationshipRequest::new("alice", "bob").trust(0.8),
        RelationshipContext::new().reason("public stance"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    let placeholder = game
        .relationships(Some("alice"))
        .into_iter()
        .find(|relationship| relationship.to == "bob")
        .unwrap();
    assert!(!placeholder.private_explicit);
    assert_eq!(placeholder.attitude, Default::default());

    game.begin_turn(20).unwrap();
    game.set_relationship_with_context(
        RelationshipRequest::new("alice", "bob").trust(0.2),
        RelationshipContext::new().reason("first private stance"),
    )
    .unwrap();
    game.set_public_relationship_with_context(
        RelationshipRequest::new("alice", "carol").trust(0.4),
        RelationshipContext::new().reason("public carol"),
    )
    .unwrap();
    game.adjust_relationship_with_context(
        "alice",
        "carol",
        AttitudeDelta::new(0.1, 0.0, 0.0),
        RelationshipContext::new().reason("first private adjustment"),
    )
    .unwrap();
    game.commit_turn().unwrap();

    let history = game.relationship_history(Some("alice"), None);
    let bob_private = history
        .iter()
        .find(|event| {
            event.to == "bob"
                && event.channel == RelationshipChannel::Private
                && event.kind == RelationshipEventKind::Set
        })
        .unwrap();
    assert!(bob_private.before.is_none());
    assert_eq!(bob_private.after.unwrap().trust, 0.2);
    let carol_private = history
        .iter()
        .find(|event| {
            event.to == "carol"
                && event.channel == RelationshipChannel::Private
                && event.kind == RelationshipEventKind::Adjusted
        })
        .unwrap();
    assert!(carol_private.before.is_none());
    assert_eq!(carol_private.after.unwrap().trust, 0.1);
}
