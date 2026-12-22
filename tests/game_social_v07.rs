use std::fs;

use ai_game_for_memory::{
    EpisodeRequest, GameMemory, ObservationChannel, ObservationRequest, RecallOptions,
    RetellObservationRequest, StorySummaryKind, StorySummaryRequest, StorySummaryStatus,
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

    game.begin_turn(12).unwrap();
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
