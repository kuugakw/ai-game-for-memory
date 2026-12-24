use ai_game_for_memory::{
    EpisodeRequest, GameMemory, ObservationChannel, ObservationRequest, RecallOptions,
    RecallTriggerKind, RememberRequest, TriggerRecallRequest, MAX_GAME_BATCH_REQUESTS,
};

fn open_with_beliefs(dir: &tempfile::TempDir, actor_count: usize) -> (GameMemory, Vec<String>) {
    let mut game = GameMemory::open(dir.path()).unwrap();
    let actors: Vec<String> = (0..actor_count).map(|i| format!("npc_{i:02}")).collect();
    for actor in &actors {
        game.register_actor(actor, actor).unwrap();
    }
    game.begin_turn(1).unwrap();
    for (index, actor) in actors.iter().enumerate() {
        game.remember(
            RememberRequest::new(
                format!("npc {index} remembers the shared market secret"),
                GameMemory::private_scope(actor),
            )
            .holder(actor)
            .doc_id(format!("belief_{index:02}")),
        )
        .unwrap();
    }
    game.commit_turn().unwrap();
    game.begin_turn(10).unwrap();
    (game, actors)
}

fn requests(actors: &[String], prefix: &str) -> Vec<TriggerRecallRequest> {
    actors
        .iter()
        .map(|actor| {
            TriggerRecallRequest::new(actor, RecallTriggerKind::Manual)
                .cue("market secret")
                .id(format!("{prefix}_{actor}"))
                .options(RecallOptions::new("market secret"))
        })
        .collect()
}

#[test]
fn one_and_twelve_npc_batches_keep_each_actor_usage_isolated_and_persisted() {
    for actor_count in [1usize, 12] {
        let dir = tempfile::tempdir().unwrap();
        let (mut game, actors) = open_with_beliefs(&dir, actor_count);
        let batch = requests(&actors, "batch");
        let results = game.trigger_recalls(batch.clone()).unwrap();
        assert_eq!(results.len(), actor_count);
        assert!(results.iter().all(|result| !result.replayed));
        assert!(results.iter().all(|result| result.usage_recorded > 0));
        assert!(results
            .iter()
            .all(|result| !result.bundle.knowledge.is_empty()));
        game.commit_turn().unwrap();

        // 同批同键重放不重复增加召回次数，也不换角色。
        game.begin_turn(11).unwrap();
        let replayed = game.trigger_recalls(batch.clone()).unwrap();
        assert_eq!(replayed.len(), actor_count);
        assert!(replayed.iter().all(|result| result.replayed));
        assert!(replayed.iter().all(|result| result.usage_recorded == 0));
        game.commit_turn().unwrap();

        let before_reopen: Vec<_> = game.memory_usage(None);
        assert!(!before_reopen.is_empty());
        for actor in &actors {
            let own = game.memory_usage(Some(actor));
            assert!(!own.is_empty());
            assert!(own.iter().all(|usage| &usage.actor_id == actor));
            assert!(own.iter().all(|usage| usage.recall_count == 1));
        }
        let receipts = game.trigger_receipts();
        assert_eq!(receipts.len(), actor_count);

        drop(game);
        let reopened = GameMemory::open(dir.path()).unwrap();
        assert_eq!(reopened.memory_usage(None), before_reopen);
        assert_eq!(reopened.trigger_receipts(), receipts);
    }
}

#[test]
fn trigger_batch_failure_restores_memory_and_leaves_state_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let (mut game, actors) = open_with_beliefs(&dir, 2);
    let state_path = dir.path().join("game").join("state.json");
    let before_disk = std::fs::read(&state_path).unwrap();
    let mut batch = requests(&actors, "must_not_leak");
    batch.push(
        TriggerRecallRequest::new("missing_npc", RecallTriggerKind::Manual)
            .cue("market secret")
            .id("missing_trigger"),
    );
    let err = game.trigger_recalls(batch).unwrap_err();
    assert!(err.to_string().contains("missing_npc"));
    assert_eq!(std::fs::read(&state_path).unwrap(), before_disk);

    // 第一项在失败批次里没有留下使用次数或触发回执，因此这次必须真的执行。
    let retry = game
        .trigger_recalls(requests(&actors[..1], "must_not_leak"))
        .unwrap();
    assert_eq!(retry.len(), 1);
    assert!(!retry[0].replayed);
    assert!(retry[0].usage_recorded > 0);
    game.commit_turn().unwrap();
    assert!(game
        .trigger_receipts()
        .iter()
        .any(|receipt| receipt.trigger_id == format!("must_not_leak_{}", actors[0])));
    assert!(!game
        .memory_usage(None)
        .iter()
        .any(|usage| usage.actor_id == actors[1]));
}

#[test]
fn oversized_trigger_batch_is_rejected_before_any_write() {
    let dir = tempfile::tempdir().unwrap();
    let (mut game, actors) = open_with_beliefs(&dir, 1);
    let state_path = dir.path().join("game").join("state.json");
    let before_disk = std::fs::read(&state_path).unwrap();
    let too_many: Vec<_> = (0..=MAX_GAME_BATCH_REQUESTS)
        .map(|index| {
            TriggerRecallRequest::new(&actors[0], RecallTriggerKind::Manual)
                .cue("market secret")
                .id(format!("oversized_{index}"))
                .options(RecallOptions::new("market secret"))
        })
        .collect();
    let err = game.trigger_recalls(too_many).unwrap_err();
    assert!(err.to_string().contains("最多"));
    assert_eq!(std::fs::read(&state_path).unwrap(), before_disk);
    assert!(game.trigger_receipts().is_empty());
    assert!(game.memory_usage(None).is_empty());
    assert!(game.trigger_recalls(Vec::new()).unwrap().is_empty());
    let too_many_observations: Vec<_> = (0..=MAX_GAME_BATCH_REQUESTS)
        .map(|index| {
            ObservationRequest::new(&actors[0], "evt_missing", ObservationChannel::Witnessed)
                .id(format!("oversized_observation_{index}"))
        })
        .collect();
    let err = game.observe_many(too_many_observations).unwrap_err();
    assert!(err.to_string().contains("最多"));
    assert_eq!(std::fs::read(&state_path).unwrap(), before_disk);
}

#[test]
fn one_and_twelve_npc_observation_batches_persist_all_or_none() {
    for actor_count in [1usize, 12] {
        let dir = tempfile::tempdir().unwrap();
        let mut game = GameMemory::open(dir.path()).unwrap();
        let actors: Vec<String> = (0..actor_count).map(|i| format!("npc_{i:02}")).collect();
        for actor in &actors {
            game.register_actor(actor, actor).unwrap();
        }
        game.begin_turn(1).unwrap();
        game.record_episode(
            EpisodeRequest::new(1, "the shared market event")
                .episode_id("evt_shared")
                .scope("world"),
        )
        .unwrap();
        let requests: Vec<_> = actors
            .iter()
            .enumerate()
            .map(|(index, actor)| {
                let request = if index == 0 {
                    ObservationRequest::new(actor, "evt_shared", ObservationChannel::Witnessed)
                } else {
                    ObservationRequest::new(actor, "evt_shared", ObservationChannel::Heard)
                        .source_actor(&actors[0])
                };
                request.id(format!("obs_{index:02}"))
            })
            .collect();
        let observations = game.observe_many(requests.clone()).unwrap();
        assert_eq!(observations.len(), actor_count);
        assert_eq!(game.observe_many(Vec::new()).unwrap().len(), 0);
        game.commit_turn().unwrap();

        for actor in &actors {
            let bundle = game
                .recall_for(actor, &RecallOptions::new("market event"))
                .unwrap();
            assert!(bundle
                .episodes
                .iter()
                .any(|hit| hit.episode.episode_id == "evt_shared"));
        }
        drop(game);
        let reopened = GameMemory::open(dir.path()).unwrap();
        assert_eq!(reopened.audit_game_memory().issues, vec![]);
        assert!(reopened
            .recall_for(
                &actors[actor_count - 1],
                &RecallOptions::new("market event")
            )
            .unwrap()
            .episodes
            .iter()
            .any(|hit| hit.episode.episode_id == "evt_shared"));
    }
}

#[test]
fn observation_batch_error_rolls_back_pending_and_does_not_write_disk() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.begin_turn(1).unwrap();
    game.record_episode(
        EpisodeRequest::new(1, "the shared market event")
            .episode_id("evt_shared")
            .scope("world"),
    )
    .unwrap();
    let state_path = dir.path().join("game").join("state.json");
    let before_disk = std::fs::read(&state_path).unwrap();
    let batch = vec![
        ObservationRequest::new("alice", "evt_shared", ObservationChannel::Witnessed)
            .id("obs_alice"),
        ObservationRequest::new("missing_npc", "evt_shared", ObservationChannel::Heard)
            .id("obs_missing"),
    ];
    let err = game.observe_many(batch).unwrap_err();
    assert!(err.to_string().contains("missing_npc"));
    assert_eq!(std::fs::read(&state_path).unwrap(), before_disk);

    // 失败批次不能留下 obs_alice，否则这里会被判成重复 Active 观察。
    game.observe(
        ObservationRequest::new("alice", "evt_shared", ObservationChannel::Witnessed)
            .id("obs_alice"),
    )
    .unwrap();
    assert!(game
        .observe(
            ObservationRequest::new("alice", "evt_shared", ObservationChannel::Witnessed)
                .id("obs_duplicate")
        )
        .is_err());
    game.commit_turn().unwrap();
    assert!(game
        .recall_for("alice", &RecallOptions::new("market event"))
        .unwrap()
        .episodes
        .iter()
        .any(|hit| hit.episode.episode_id == "evt_shared"));
}

#[test]
fn duplicate_trigger_id_within_one_batch_is_idempotent_and_conflicts_roll_back() {
    let dir = tempfile::tempdir().unwrap();
    let (mut game, actors) = open_with_beliefs(&dir, 2);
    let first = requests(&actors[..1], "intra_batch").remove(0);
    let results = game
        .trigger_recalls(vec![first.clone(), first.clone()])
        .unwrap();
    assert_eq!(results.len(), 2);
    assert!(!results[0].replayed);
    assert!(results[0].usage_recorded > 0);
    assert!(results[1].replayed);
    assert_eq!(results[1].usage_recorded, 0);

    let valid_but_must_rollback = TriggerRecallRequest::new(&actors[1], RecallTriggerKind::Manual)
        .cue("market secret")
        .id("valid_before_conflict")
        .options(RecallOptions::new("market secret"));
    let conflict = TriggerRecallRequest::new(&actors[0], RecallTriggerKind::Manual)
        .cue("different cue")
        .id(format!("intra_batch_{}", actors[0]))
        .options(RecallOptions::new("different cue"));
    let state_path = dir.path().join("game/state.json");
    let before_disk = std::fs::read(&state_path).unwrap();
    assert!(matches!(
        game.trigger_recalls(vec![valid_but_must_rollback, conflict]),
        Err(ai_game_for_memory::MemoryError::InvalidInput(message))
            if message.contains("已用于另一角色或不同召回请求")
    ));
    assert_eq!(std::fs::read(&state_path).unwrap(), before_disk);
    game.commit_turn().unwrap();
    assert_eq!(game.memory_usage(Some(&actors[0])).len(), 1);
    assert!(game.memory_usage(Some(&actors[1])).is_empty());
    assert_eq!(game.trigger_receipts().len(), 1);
}

#[test]
fn trigger_batch_and_sequential_paths_persist_the_same_state() {
    let dir_batch = tempfile::tempdir().unwrap();
    let (mut batch_game, actors) = open_with_beliefs(&dir_batch, 4);
    let batch_requests = requests(&actors, "same_state");
    let batch_results = batch_game.trigger_recalls(batch_requests.clone()).unwrap();

    let dir_sequential = tempfile::tempdir().unwrap();
    let (mut sequential_game, sequential_actors) = open_with_beliefs(&dir_sequential, 4);
    assert_eq!(actors, sequential_actors);
    let sequential_results: Vec<_> = batch_requests
        .into_iter()
        .map(|request| sequential_game.trigger_recall(request).unwrap())
        .collect();
    assert_eq!(
        serde_json::to_value(&batch_results).unwrap(),
        serde_json::to_value(&sequential_results).unwrap()
    );
    let mut batch_state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir_batch.path().join("game/state.json")).unwrap())
            .unwrap();
    let mut sequential_state: serde_json::Value = serde_json::from_slice(
        &std::fs::read(dir_sequential.path().join("game/state.json")).unwrap(),
    )
    .unwrap();
    // 两个独立 begin_turn 的墙钟 started_at 不同；其余持久状态必须逐字段相同。
    batch_state["pending"]["started_at"] = serde_json::Value::Null;
    sequential_state["pending"]["started_at"] = serde_json::Value::Null;
    assert_eq!(batch_state, sequential_state);
}
