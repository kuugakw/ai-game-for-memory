use ai_game_for_memory::{
    Episode, EpisodeRequest, EpisodeRole, EpisodeSearchOptions, EventIngestRequest, GameMemory,
    MemoryError, MemoryHub, RecallOptions,
};
use std::fs;
use std::path::{Path, PathBuf};

fn open_game(dir: &std::path::Path) -> GameMemory {
    let mut game = GameMemory::open(dir).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game
}

fn find_episode_file(root: &Path, episode_id: &str) -> PathBuf {
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap().filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                let value: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap_or_default();
                if value["episode_id"] == episode_id {
                    return path;
                }
            }
        }
    }
    panic!("episode file for `{episode_id}` was not found");
}

#[test]
fn typed_participant_roles_round_trip_and_filter_without_text_parsing() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(dir.path());
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "Alice poisoned Bob's tea")
            .episode_id("ev_poison")
            .role("alice", EpisodeRole::Actor)
            .role("bob", EpisodeRole::Patient),
    )
    .unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "Bob received an antidote")
            .episode_id("ev_antidote")
            .role("bob", EpisodeRole::Beneficiary),
    )
    .unwrap();
    game.commit_turn().unwrap();
    drop(game);

    let hub = MemoryHub::open(dir.path()).unwrap();
    let poison = hub.get_episode("ev_poison").unwrap();
    assert_eq!(poison.participants, vec!["alice", "bob"]);
    assert_eq!(
        poison.participant_roles,
        vec![
            ai_game_for_memory::EpisodeParticipantRole::new("alice", EpisodeRole::Actor),
            ai_game_for_memory::EpisodeParticipantRole::new("bob", EpisodeRole::Patient),
        ]
    );
    assert!(poison.caused_by.is_empty());

    let options = EpisodeSearchOptions::default();
    let actors = hub
        .search_episodes("", &options.clone().role("alice", EpisodeRole::Actor))
        .unwrap();
    assert_eq!(actors.len(), 1);
    assert_eq!(actors[0].episode.episode_id, "ev_poison");
    let patients = hub
        .search_episodes(
            "",
            &options
                .clone()
                .participant("bob")
                .role("bob", EpisodeRole::Patient),
        )
        .unwrap();
    assert_eq!(patients.len(), 1);
    assert_eq!(patients[0].episode.episode_id, "ev_poison");
    assert!(hub
        .search_episodes("", &options.clone().role("bob", EpisodeRole::Actor))
        .unwrap()
        .is_empty());
    assert!(hub
        .search_episodes("", &options.clone().role("alice", EpisodeRole::Witness))
        .unwrap()
        .is_empty());
    let beneficiaries = hub
        .search_episodes("", &options.role("bob", EpisodeRole::Beneficiary))
        .unwrap();
    assert_eq!(beneficiaries.len(), 1);
    assert_eq!(beneficiaries[0].episode.episode_id, "ev_antidote");

    // 旧 Episode JSON 不含新字段时按空集合读取，不要求重写历史事件。
    let legacy: Episode = serde_json::from_value(serde_json::json!({
        "episode_id": "ev_legacy",
        "game_time": 1,
        "summary": "An event written before structured roles existed",
        "recorded_at": "2026-01-01T00:00:00Z"
    }))
    .unwrap();
    assert!(legacy.participant_roles.is_empty());
    assert!(legacy.caused_by.is_empty());

    // 旧 EpisodeRequest JSON 也必须可反序列化，而且空新字段不应被重新序列化，
    // 否则同一个旧请求的幂等 payload_sha256 会在升级后无故改变。
    let old_request: EpisodeRequest = serde_json::from_value(serde_json::json!({
        "episode_id": "ev_old_request",
        "game_time": 10,
        "summary": "An old request",
        "kind": "event",
        "scope": "world",
        "participants": [],
        "location": null,
        "importance": 3,
        "pinned": false,
        "tags": [],
        "source": null,
        "details": null
    }))
    .unwrap();
    let encoded = serde_json::to_value(&old_request).unwrap();
    assert!(encoded.get("participant_roles").is_none());
    assert!(encoded.get("caused_by").is_none());
}

#[test]
fn direct_cause_graph_is_validated_queryable_and_reopenable() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(dir.path());
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "A fire breaks out in the granary")
            .episode_id("ev_fire")
            .role("alice", EpisodeRole::Actor)
            .role("bob", EpisodeRole::Patient),
    )
    .unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "The fire causes a riot")
            .episode_id("ev_riot")
            .role("bob", EpisodeRole::Actor)
            .caused_by("ev_fire"),
    )
    .unwrap();
    let pending = game.episode_causality("ev_fire").unwrap();
    assert!(pending.cause_episode_ids.is_empty());
    assert_eq!(pending.outcome_episode_ids, vec!["ev_riot"]);
    let riot = game.episode_causality("ev_riot").unwrap();
    assert_eq!(riot.cause_episode_ids, vec!["ev_fire"]);
    assert!(riot.outcome_episode_ids.is_empty());
    game.commit_turn().unwrap();

    let recalled = game
        .recall_for("alice", &RecallOptions::world("riot"))
        .unwrap();
    let hit = recalled
        .episodes
        .iter()
        .find(|hit| hit.episode.episode_id == "ev_riot")
        .unwrap();
    assert_eq!(hit.episode.caused_by, vec!["ev_fire"]);
    assert_eq!(hit.episode.participant_roles[0].role, EpisodeRole::Actor);

    game.begin_turn(20).unwrap();
    let before = game.pending_turn_info().unwrap();
    for invalid in [
        EpisodeRequest::new(20, "Self caused")
            .episode_id("ev_self")
            .caused_by("ev_self"),
        EpisodeRequest::new(20, "Duplicate edge")
            .episode_id("ev_dup")
            .caused_by("ev_fire")
            .caused_by("ev_fire"),
    ] {
        assert!(matches!(
            game.record_episode(invalid),
            Err(MemoryError::InvalidInput(_))
        ));
    }
    assert!(matches!(
        game.record_episode(
            EpisodeRequest::new(20, "Unknown cause")
                .episode_id("ev_missing")
                .caused_by("ev_never_happened")
        ),
        Err(MemoryError::NotFound(_))
    ));
    assert_eq!(
        game.pending_turn_info().unwrap(),
        before,
        "rejected causal writes must not change the pending turn"
    );
    game.discard_turn().unwrap();

    drop(game);
    let game = GameMemory::open(dir.path()).unwrap();
    assert_eq!(
        game.episode_causality("ev_fire")
            .unwrap()
            .outcome_episode_ids,
        vec!["ev_riot"]
    );
    assert_eq!(
        game.episode_causality("ev_riot").unwrap().cause_episode_ids,
        vec!["ev_fire"]
    );
    assert!(matches!(
        game.episode_causality(""),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        game.episode_causality("ev_never_happened"),
        Err(MemoryError::NotFound(_))
    ));
}

#[test]
fn idempotent_ingest_keeps_inline_and_legacy_cause_views_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(dir.path());
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "A fire breaks out")
            .episode_id("ev_fire")
            .role("alice", EpisodeRole::Actor),
    )
    .unwrap();
    game.commit_turn().unwrap();

    game.begin_turn(20).unwrap();
    let inline = EventIngestRequest::new(
        "evt-inline",
        EpisodeRequest::new(20, "Smoke forces the market to close")
            .episode_id("ev_inline")
            .role("bob", EpisodeRole::Patient)
            .caused_by("ev_fire"),
    );
    let first = game.ingest_event(inline.clone()).unwrap();
    assert!(!first.replayed);
    assert_eq!(first.receipt.parent_event_ids, vec!["ev_fire"]);
    let replay = game.ingest_event(inline.clone()).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.receipt, first.receipt);
    assert!(matches!(
        game.ingest_event(EventIngestRequest::new(
            "evt-inline",
            EpisodeRequest::new(20, "Different body under the same key")
                .episode_id("ev_inline_different")
                .caused_by("ev_fire"),
        )),
        Err(MemoryError::InvalidInput(_))
    ));

    let legacy = EventIngestRequest::new(
        "evt-legacy",
        EpisodeRequest::new(20, "Townspeople gather at the square").episode_id("ev_legacy"),
    )
    .caused_by("ev_fire");
    let legacy_result = game.ingest_event(legacy).unwrap();
    assert_eq!(legacy_result.receipt.parent_event_ids, vec!["ev_fire"]);
    // 同一有效正文从旧 parent 形状升级为新内联形状（以及反向）仍必须重放。
    let legacy_as_inline = game
        .ingest_event(EventIngestRequest::new(
            "evt-legacy",
            EpisodeRequest::new(20, "Townspeople gather at the square")
                .episode_id("ev_legacy")
                .caused_by("ev_fire"),
        ))
        .unwrap();
    assert!(legacy_as_inline.replayed);
    assert_eq!(legacy_as_inline.receipt, legacy_result.receipt);
    let inline_as_parent_only = game
        .ingest_event(
            EventIngestRequest::new(
                "evt-inline",
                EpisodeRequest::new(20, "Smoke forces the market to close")
                    .episode_id("ev_inline")
                    .role("bob", EpisodeRole::Patient),
            )
            .caused_by("ev_fire"),
        )
        .unwrap();
    assert!(inline_as_parent_only.replayed);
    assert_eq!(inline_as_parent_only.receipt, first.receipt);
    assert_eq!(
        game.episode_causality("ev_fire")
            .unwrap()
            .outcome_episode_ids,
        vec!["ev_inline", "ev_legacy"]
    );

    assert!(matches!(
        game.ingest_event(
            EventIngestRequest::new(
                "evt-conflict",
                EpisodeRequest::new(20, "Ambiguous parent").caused_by("ev_fire"),
            )
            .caused_by("ev_inline")
        ),
        Err(MemoryError::InvalidInput(_))
    ));
    let both = EventIngestRequest::new(
        "evt-both",
        EpisodeRequest::new(20, "A supplier raises prices")
            .episode_id("ev_prices")
            .caused_by("ev_inline"),
    )
    .caused_by("ev_inline");
    let both_result = game.ingest_event(both).unwrap();
    assert_eq!(both_result.receipt.parent_event_ids, vec!["ev_inline"]);
    game.commit_turn().unwrap();
    assert_eq!(game.event_receipts().len(), 3);
    drop(game);

    let hub = MemoryHub::open(dir.path()).unwrap();
    assert_eq!(
        hub.get_episode("ev_inline").unwrap().caused_by,
        vec!["ev_fire"]
    );
    let legacy_episode = hub.get_episode("ev_legacy").unwrap();
    assert_eq!(legacy_episode.caused_by, vec!["ev_fire"]);
    assert!(legacy_episode.participant_roles.is_empty());
    assert_eq!(
        hub.get_episode("ev_prices").unwrap().caused_by,
        vec!["ev_inline"]
    );
}

#[test]
fn legacy_receipt_only_causes_remain_visible_without_rewriting_old_events() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(dir.path());
    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "The old mill collapses")
            .episode_id("ev_old_root")
            .role("alice", EpisodeRole::Actor),
    )
    .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(20).unwrap();
    let receipt = game
        .ingest_event(
            EventIngestRequest::new(
                "legacy-edge",
                EpisodeRequest::new(20, "The child loses its home")
                    .episode_id("ev_old_child")
                    .role("bob", EpisodeRole::Patient),
            )
            .caused_by("ev_old_root"),
        )
        .unwrap();
    assert_eq!(receipt.receipt.parent_event_ids, vec!["ev_old_root"]);
    game.commit_turn().unwrap();
    drop(game);

    // 模拟 v0.8.1 写出的真实旧文件：Episode 没有 caused_by，回执保存父事件。
    // 不能靠“打开时迁移改写”掩盖兼容性，读取投影必须自己保留这条边。
    let path = find_episode_file(&dir.path().join("episodes"), "ev_old_child");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(value.as_object_mut().unwrap().remove("caused_by").is_some());
    fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    let before = fs::read(&path).unwrap();

    let game = GameMemory::open(dir.path()).unwrap();
    let causality = game.episode_causality("ev_old_root").unwrap();
    assert_eq!(causality.outcome_episode_ids, vec!["ev_old_child"]);
    assert_eq!(
        game.episode_causality("ev_old_child")
            .unwrap()
            .cause_episode_ids,
        vec!["ev_old_root"]
    );
    let recalled = game
        .recall_for("bob", &RecallOptions::world("child"))
        .unwrap();
    let hit = recalled
        .episodes
        .iter()
        .find(|hit| hit.episode.episode_id == "ev_old_child")
        .unwrap();
    assert_eq!(hit.episode.caused_by, vec!["ev_old_root"]);
    drop(game);
    assert_eq!(
        fs::read(&path).unwrap(),
        before,
        "legacy file stays untouched"
    );

    let mut hub = MemoryHub::open(dir.path()).unwrap();
    assert!(hub
        .get_episode("ev_old_child")
        .unwrap()
        .caused_by
        .is_empty());
    assert!(hub.remove_episode("ev_old_child").unwrap());
    drop(hub);
    // 删除 Episode 不清除幂等回执；回执也不能把已不存在的 ID 复活成可查询结果。
    let game = GameMemory::open(dir.path()).unwrap();
    assert!(matches!(
        game.episode_causality("ev_old_child"),
        Err(MemoryError::NotFound(_))
    ));
    assert!(game
        .episode_causality("ev_old_root")
        .unwrap()
        .outcome_episode_ids
        .is_empty());
}

#[test]
fn legacy_pending_request_without_new_fields_opens_and_projects_receipt_edges() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(dir.path());
    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "The old mill collapses").episode_id("ev_root"))
        .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(20).unwrap();
    game.ingest_event(
        EventIngestRequest::new(
            "legacy-pending",
            EpisodeRequest::new(20, "The child loses its home").episode_id("ev_pending_child"),
        )
        .caused_by("ev_root"),
    )
    .unwrap();
    drop(game);

    // 模拟 v0.8.1 pending.state：EpisodeRequest 没有新字段，但父边仍在回执。
    // 升级后必须打开成功，提交前也必须读得到因果边。
    let state_path = dir.path().join("game").join("state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    let operation = state["pending"]["memory_ops"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|operation| operation["request"]["episode_id"] == "ev_pending_child")
        .unwrap();
    let request = operation["request"].as_object_mut().unwrap();
    assert!(request.remove("caused_by").is_some());
    assert!(request.remove("participant_roles").is_none());
    fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();

    let mut game = GameMemory::open(dir.path()).unwrap();
    assert_eq!(game.info().pending_turn, Some(2));
    let root_pending = game.episode_causality("ev_root").unwrap();
    assert_eq!(root_pending.outcome_episode_ids, vec!["ev_pending_child"]);
    let child_pending = game.episode_causality("ev_pending_child").unwrap();
    assert_eq!(child_pending.cause_episode_ids, vec!["ev_root"]);
    game.commit_turn().unwrap();

    let root = game.episode_causality("ev_root").unwrap();
    assert_eq!(root.outcome_episode_ids, vec!["ev_pending_child"]);
    assert_eq!(
        game.episode_causality("ev_pending_child")
            .unwrap()
            .cause_episode_ids,
        vec!["ev_root"]
    );
    drop(game);
    let hub = MemoryHub::open(dir.path()).unwrap();
    assert!(hub
        .get_episode("ev_pending_child")
        .unwrap()
        .caused_by
        .is_empty());
    let meta: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["schema_version"], 3);
}
