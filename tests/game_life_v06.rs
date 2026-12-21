use ai_game_for_memory::{
    ActorForgettingPolicy, Attitude, AttitudeDelta, GameMemory, MemoryError, MemoryFeedback,
    RecallOptions, RecallSource, RecallTriggerKind, RelationshipChannel, RelationshipContext,
    RelationshipEventKind, RelationshipRequest, RememberRequest, TriggerRecallRequest,
};

fn open_game(dir: &tempfile::TempDir) -> GameMemory {
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.register_actor("carol", "Carol").unwrap();
    game
}

#[test]
fn private_and_public_attitudes_are_separate_and_history_is_channeled() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.set_relationship_with_context(
        RelationshipRequest::new("alice", "bob").attitude(Attitude::new(0.2, 0.1, 0.0)),
        RelationshipContext::new().reason("私下有一点信任"),
    )
    .unwrap();
    let public = game
        .set_public_relationship_with_context(
            RelationshipRequest::new("alice", "bob").attitude(Attitude::new(0.6, 0.4, 0.1)),
            RelationshipContext::new().reason("公开场合握手"),
        )
        .unwrap();
    assert_eq!(public.public_attitude, Some(Attitude::new(0.6, 0.4, 0.1)));
    assert!((public.attitude.trust - 0.2).abs() < 1e-6);
    let adjusted = game
        .adjust_public_relationship_with_context(
            "alice",
            "bob",
            AttitudeDelta::new(0.1, 0.0, 0.0),
            RelationshipContext::new().reason("公开称赞"),
        )
        .unwrap();
    assert!((adjusted.public_attitude.unwrap().trust - 0.7).abs() < 1e-6);
    let private = game
        .adjust_relationship_with_context(
            "alice",
            "bob",
            AttitudeDelta::new(-0.1, 0.0, 0.0),
            RelationshipContext::new().reason("私下争执"),
        )
        .unwrap();
    assert!((private.attitude.trust - 0.1).abs() < 1e-6);
    assert!((private.public_attitude.unwrap().trust - 0.7).abs() < 1e-6);
    game.commit_turn().unwrap();

    let history = game.relationship_history(Some("alice"), Some("bob"));
    assert_eq!(history.len(), 4);
    assert_eq!(history[0].channel, RelationshipChannel::Private);
    assert_eq!(history[1].channel, RelationshipChannel::Public);
    assert_eq!(history[2].kind, RelationshipEventKind::Adjusted);
    assert_eq!(history[2].channel, RelationshipChannel::Public);
    assert_eq!(history[3].channel, RelationshipChannel::Private);
    let bundle = game
        .recall_for(
            "alice",
            &RecallOptions::new("bob").max_knowledge(0).max_episodes(0),
        )
        .unwrap();
    let relationship = bundle
        .relationships
        .iter()
        .find(|item| item.to == "bob")
        .unwrap();
    assert!(relationship.public_attitude.is_some());
    let prompt = bundle.render_prompt(2_000);
    assert!(prompt.text.contains("公开立场"));

    game.begin_turn(11).unwrap();
    assert!(game
        .remove_public_relationship_with_context(
            "alice",
            "bob",
            RelationshipContext::new().reason("收回公开表态"),
        )
        .unwrap());
    assert!(!game
        .remove_public_relationship_with_context("alice", "bob", RelationshipContext::new(),)
        .unwrap());
    game.commit_turn().unwrap();
    drop(game);
    let game = GameMemory::open(dir.path()).unwrap();
    let relationship = &game.relationships(Some("alice"))[0];
    assert!(relationship.public_attitude.is_none());
    assert!((relationship.attitude.trust - 0.1).abs() < 1e-6);
    assert_eq!(
        game.relationship_history(Some("alice"), Some("bob"))
            .last()
            .unwrap()
            .channel,
        RelationshipChannel::Public
    );
    // 全量移除一个同时有私下 / 公开态度的关系，必须同时留下两个通道的 Removed。
    drop(game);
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.begin_turn(12).unwrap();
    game.set_relationship_with_context(
        RelationshipRequest::new("alice", "bob").attitude(Attitude::new(0.2, 0.0, 0.0)),
        RelationshipContext::new(),
    )
    .unwrap();
    game.set_public_relationship_with_context(
        RelationshipRequest::new("alice", "bob").attitude(Attitude::new(0.5, 0.0, 0.0)),
        RelationshipContext::new(),
    )
    .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(13).unwrap();
    game.remove_relationship_with_context(
        "alice",
        "bob",
        RelationshipContext::new().reason("关系完全破裂"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    let history = game.relationship_history(Some("alice"), Some("bob"));
    assert_eq!(
        history[history.len() - 2].channel,
        RelationshipChannel::Private
    );
    assert_eq!(
        history[history.len() - 2].kind,
        RelationshipEventKind::Removed
    );
    assert_eq!(
        history[history.len() - 1].channel,
        RelationshipChannel::Public
    );
    assert_eq!(
        history[history.len() - 1].kind,
        RelationshipEventKind::Removed
    );
    // 只设置公开立场再从全量删除走，不能伪造一条私下 Removed。
    game.begin_turn(14).unwrap();
    game.set_public_relationship_with_context(
        RelationshipRequest::new("bob", "carol").attitude(Attitude::new(0.3, 0.0, 0.0)),
        RelationshipContext::new(),
    )
    .unwrap();
    game.remove_relationship_with_context(
        "bob",
        "carol",
        RelationshipContext::new().reason("收回表态"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    let carol_history = game.relationship_history(Some("bob"), Some("carol"));
    assert_eq!(carol_history.len(), 2);
    assert!(carol_history
        .iter()
        .all(|event| event.channel == RelationshipChannel::Public));
}

#[test]
fn factions_and_reputation_are_persisted_and_character_scoped_in_recall() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    let guild = game
        .register_faction("guild", "港务公会", ["alice", "bob"])
        .unwrap();
    assert_eq!(guild.members, vec!["alice", "bob"]);
    assert!(game
        .register_faction("guild", "重复", Vec::<String>::new())
        .is_err());
    assert!(game.register_faction("ghost", "幽灵", ["nobody"]).is_err());
    game.begin_turn(10).unwrap();
    let rep = game
        .adjust_faction_reputation("alice", "guild", 0.7, "公会守住了码头")
        .unwrap();
    assert!((rep.value - 0.7).abs() < 1e-6);
    game.adjust_faction_reputation("bob", "guild", -0.4, "公会收税太重")
        .unwrap();
    game.commit_turn().unwrap();
    drop(game);
    let game = GameMemory::open(dir.path()).unwrap();
    assert_eq!(game.factions(Some("alice")).len(), 1);
    assert_eq!(game.factions(Some("carol")).len(), 0);
    assert_eq!(
        game.faction_reputations(Some("alice"), Some("guild")).len(),
        1
    );
    assert_eq!(game.faction_reputations(None, None).len(), 2);
    let bundle = game
        .recall_for(
            "alice",
            &RecallOptions::new("unused")
                .max_knowledge(0)
                .max_episodes(0)
                .max_commitments(0)
                .max_summaries(0),
        )
        .unwrap();
    assert_eq!(bundle.factions.len(), 1);
    assert_eq!(bundle.faction_reputations.len(), 1);
    assert_eq!(bundle.faction_reputations[0].actor_id, "alice");
    let prompt = bundle.render_prompt(1_500);
    assert!(prompt.text.contains("阵营声望"));
}

#[test]
fn location_graph_supports_shortest_paths_nearby_queries_and_validation() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    for (id, name) in [
        ("dock", "码头"),
        ("market", "集市"),
        ("tower", "钟楼"),
        ("isolated", "孤岛"),
        ("z_near", "近处"),
        ("a_far", "远地"),
    ] {
        game.register_location(id, name).unwrap();
    }
    game.link_locations("dock", "market", 5).unwrap();
    game.link_locations("market", "tower", 3).unwrap();
    game.link_locations("dock", "z_near", 1).unwrap();
    game.link_locations("dock", "a_far", 2).unwrap();
    assert_eq!(
        game.shortest_location_distance("dock", "tower").unwrap(),
        Some(8)
    );
    assert_eq!(
        game.shortest_location_distance("dock", "isolated").unwrap(),
        None
    );
    let nearby = game.nearby_locations("dock", 5).unwrap();
    assert_eq!(nearby[0], ("z_near".to_string(), 1));
    assert_eq!(nearby[1], ("a_far".to_string(), 2));
    assert!(nearby.contains(&("market".to_string(), 5)));
    assert_eq!(
        game.nearby_locations("dock", 8).unwrap(),
        vec![
            ("z_near".to_string(), 1),
            ("a_far".to_string(), 2),
            ("market".to_string(), 5),
            ("tower".to_string(), 8)
        ]
    );
    assert!(game.link_locations("dock", "dock", 0).is_err());
    assert!(game.link_locations("dock", "market", -1).is_err());
    assert!(game.register_location("dock", "覆盖").is_err());
    drop(game);
    let game = GameMemory::open(dir.path()).unwrap();
    assert_eq!(
        game.shortest_location_distance("dock", "tower").unwrap(),
        Some(8)
    );
    assert_eq!(game.locations().len(), 6);
}

#[test]
fn automatic_actor_forgetting_uses_usage_age_strength_and_requires_commit() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(10).unwrap();
    game.remember_belief(
        "alice",
        RememberRequest::new("ancient token", "belief").doc_id("doc_old"),
    )
    .unwrap();
    game.remember_belief(
        "alice",
        RememberRequest::new("fresh keepsake", "belief").doc_id("doc_keep"),
    )
    .unwrap();
    game.commit_turn().unwrap();

    let old_req = TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
        .cue("ancient")
        .options(RecallOptions::new("ancient"));
    game.trigger_recall(old_req).unwrap();
    let keep_req = TriggerRecallRequest::new("alice", RecallTriggerKind::Manual)
        .cue("keepsake")
        .options(RecallOptions::new("keepsake"));
    game.trigger_recall(keep_req).unwrap();
    for _ in 0..2 {
        game.record_memory_feedback(
            "alice",
            RecallSource::Knowledge,
            "doc_keep",
            MemoryFeedback::Used,
        )
        .unwrap();
    }
    for time in [20, 30, 40] {
        game.begin_turn(time).unwrap();
        game.commit_turn().unwrap();
    }
    game.begin_turn(50).unwrap();
    let policy = ActorForgettingPolicy::new(0.6, 3).sources([RecallSource::Knowledge]);
    let preview = game.preview_actor_forgetting("alice", &policy).unwrap();
    assert_eq!(preview.len(), 1);
    assert_eq!(preview[0].memory_id, "doc_old");
    let applied = game.apply_actor_forgetting("alice", &policy).unwrap();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].memory_id, "doc_old");
    // pending 已生效：旧记忆隐藏，强记忆保留；discard 后能回滚。
    assert!(game
        .recall_for("alice", &RecallOptions::new("ancient"))
        .unwrap()
        .knowledge
        .is_empty());
    assert_eq!(
        game.recall_for("alice", &RecallOptions::new("keepsake"))
            .unwrap()
            .knowledge
            .len(),
        1
    );
    game.discard_turn().unwrap();
    assert_eq!(
        game.recall_for("alice", &RecallOptions::new("ancient"))
            .unwrap()
            .knowledge
            .len(),
        1
    );
    game.begin_turn(50).unwrap();
    game.apply_actor_forgetting("alice", &policy).unwrap();
    game.commit_turn().unwrap();
    assert_eq!(game.actor_suppressions(Some("alice")).len(), 1);
    assert!(game
        .recall_for("alice", &RecallOptions::new("ancient"))
        .unwrap()
        .knowledge
        .is_empty());
    assert!(matches!(
        game.preview_actor_forgetting("nobody", &policy),
        Err(MemoryError::NotFound(_))
    ));
}
