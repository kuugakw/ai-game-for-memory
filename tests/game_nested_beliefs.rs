use ai_game_for_memory::{
    BeliefUncertainty, GameMemory, KnowledgeDoc, KnowledgeUpdate, KnowledgeView, MemoryError,
    MemoryHub, RecallOptions, RememberRequest, RememberStatus, SearchOptions, MAX_BELIEF_NESTING,
};
use std::fs;
use std::path::{Path, PathBuf};

fn find_doc_file(root: &Path, doc_id: &str) -> PathBuf {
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
                if value["doc_id"] == doc_id {
                    return path;
                }
            }
        }
    }
    panic!("knowledge file for `{doc_id}` was not found");
}

fn open_game(dir: &std::path::Path) -> GameMemory {
    let mut game = GameMemory::open(dir).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.register_actor("carol", "Carol").unwrap();
    game
}

#[test]
fn perspective_chain_and_ordinal_uncertainty_round_trip_in_low_level_search() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let flat = hub
        .remember(
            RememberRequest::new("The moon gate is open", "belief")
                .doc_id("flat")
                .holder("alice")
                .confidence(0.7),
        )
        .unwrap()
        .doc
        .unwrap();
    assert!(flat.perspective.is_empty());
    assert_eq!(flat.holder.as_deref(), Some("alice"));

    let nested = hub
        .remember(
            RememberRequest::new("The moon gate is open", "belief")
                .doc_id("nested_ab")
                .perspective(["alice", "bob"])
                .uncertainty(BeliefUncertainty::Probable)
                .confidence(0.4),
        )
        .unwrap()
        .doc
        .unwrap();
    assert_eq!(nested.holder.as_deref(), Some("alice"));
    assert_eq!(nested.perspective, vec!["alice", "bob"]);
    assert_eq!(nested.uncertainty, Some(BeliefUncertainty::Probable));
    assert_eq!(nested.confidence, Some(0.4));

    let flattened = hub
        .remember(
            RememberRequest::new("The moon gate is locked", "belief")
                .doc_id("flat_by_chain")
                .perspective(["alice"]),
        )
        .unwrap()
        .doc
        .unwrap();
    assert_eq!(flattened.holder.as_deref(), Some("alice"));
    assert!(
        flattened.perspective.is_empty(),
        "single-layer perspective is the legacy holder, not a nested belief"
    );

    let exact = hub
        .search(
            "moon",
            &SearchOptions::default().view(
                KnowledgeView::new()
                    .holder("alice")
                    .perspective(["alice", "bob"]),
            ),
        )
        .unwrap();
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].doc_id, "nested_ab");
    assert_eq!(exact[0].perspective, vec!["alice", "bob"]);
    assert_eq!(exact[0].uncertainty, Some(BeliefUncertainty::Probable));
    assert!(exact[0].trust_weight > 0.0);

    assert!(hub
        .search(
            "moon",
            &SearchOptions::default().view(
                KnowledgeView::new()
                    .holder("bob")
                    .perspective(["alice", "bob"])
            )
        )
        .unwrap()
        .is_empty());
    drop(hub);

    let reopened = MemoryHub::open(dir.path()).unwrap();
    let stored = reopened.get_knowledge("nested_ab").unwrap();
    assert_eq!(stored.perspective, vec!["alice", "bob"]);
    assert_eq!(stored.uncertainty, Some(BeliefUncertainty::Probable));
    assert_eq!(stored.confidence, Some(0.4));

    let legacy_request = RememberRequest::new("legacy", "belief").holder("alice");
    let encoded = serde_json::to_value(&legacy_request).unwrap();
    assert!(encoded.get("perspective").is_none());
    assert!(encoded.get("uncertainty").is_none());
    let mut legacy_json = serde_json::to_value(stored).unwrap();
    legacy_json.as_object_mut().unwrap().remove("perspective");
    legacy_json.as_object_mut().unwrap().remove("uncertainty");
    let legacy_doc: KnowledgeDoc = serde_json::from_value(legacy_json).unwrap();
    assert!(legacy_doc.perspective.is_empty());
    assert_eq!(legacy_doc.uncertainty, None);

    drop(reopened);
    let path = find_doc_file(&dir.path().join("knowledge"), "nested_ab");
    let mut tampered: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    tampered["holder"] = serde_json::json!("bob");
    fs::write(&path, serde_json::to_vec_pretty(&tampered).unwrap()).unwrap();
    let guarded = MemoryHub::open(dir.path()).unwrap();
    assert!(
        guarded.get_knowledge("nested_ab").is_none(),
        "holder != perspective[0] must be quarantined, not loaded as Bob's belief"
    );
    assert!(guarded
        .search(
            "moon",
            &SearchOptions::default().view(
                KnowledgeView::new()
                    .holder("bob")
                    .perspective(["alice", "bob"])
            )
        )
        .unwrap()
        .is_empty());
}

#[test]
fn nested_belief_is_visible_only_from_its_outer_holder_and_can_be_narrowed() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(dir.path());
    game.begin_turn(10).unwrap();
    game.remember(
        RememberRequest::new("The moon is made of silver", "belief")
            .doc_id("alice_about_bob")
            .scope("world")
            .holder("alice")
            .perspective(["alice", "bob"])
            .uncertainty(BeliefUncertainty::Probable)
            .confidence(0.35),
    )
    .unwrap();
    game.remember(
        RememberRequest::new("The moon is a lantern", "belief")
            .doc_id("alice_about_carol")
            .scope("world")
            .holder("alice")
            .perspective(["alice", "carol"])
            .uncertainty(BeliefUncertainty::Uncertain),
    )
    .unwrap();
    game.commit_turn().unwrap();

    let alice = game
        .recall_for("alice", &RecallOptions::new("moon").max_knowledge(10))
        .unwrap();
    assert_eq!(alice.knowledge.len(), 2);
    let bob_belief = alice
        .knowledge
        .iter()
        .find(|hit| hit.doc_id == "alice_about_bob")
        .unwrap();
    assert_eq!(bob_belief.holder.as_deref(), Some("alice"));
    assert_eq!(bob_belief.perspective, vec!["alice", "bob"]);
    assert_eq!(bob_belief.uncertainty, Some(BeliefUncertainty::Probable));

    for observer in ["bob", "carol"] {
        assert!(game
            .recall_for(observer, &RecallOptions::world("moon").max_knowledge(10))
            .unwrap()
            .knowledge
            .is_empty());
    }
    let only_nested = game
        .recall_for(
            "alice",
            &RecallOptions::new("moon")
                .max_knowledge(10)
                .belief_perspective(["alice", "bob"]),
        )
        .unwrap();
    assert_eq!(only_nested.knowledge.len(), 1);
    assert_eq!(only_nested.knowledge[0].doc_id, "alice_about_bob");
    assert!(game
        .recall_for(
            "alice",
            &RecallOptions::new("moon")
                .max_knowledge(10)
                .belief_perspective(["alice", "bob", "carol"])
        )
        .unwrap()
        .knowledge
        .is_empty());
    assert!(matches!(
        game.recall_for(
            "alice",
            &RecallOptions::new("moon")
                .max_knowledge(10)
                .belief_perspective(["alice", ""])
        ),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        game.recall_for(
            "alice",
            &RecallOptions::new("")
                .max_knowledge(0)
                .belief_perspective(["alice", ""])
        ),
        Err(MemoryError::InvalidInput(_))
    ));

    drop(game);
    // 游戏工作区只能由 GameMemory 接管；持久化结果直接按磁盘契约读取。
    let stored: KnowledgeDoc = serde_json::from_slice(
        &fs::read(find_doc_file(
            &dir.path().join("knowledge"),
            "alice_about_bob",
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(stored.holder.as_deref(), Some("alice"));
    assert_eq!(stored.confidence, Some(0.35));
    assert_eq!(stored.uncertainty, Some(BeliefUncertainty::Probable));
}

#[test]
fn perspective_identity_update_and_input_validation_are_explicit() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let flat = hub
        .remember(
            RememberRequest::new("A silver light hangs over the tower", "belief")
                .doc_id("flat")
                .holder("alice"),
        )
        .unwrap()
        .doc
        .unwrap();
    assert_eq!(flat.perspective, Vec::<String>::new());
    let nested = hub
        .remember(
            RememberRequest::new("A silver light hangs over the tower", "belief")
                .doc_id("nested")
                .perspective(["alice", "bob"]),
        )
        .unwrap();
    assert_eq!(nested.status, RememberStatus::Created);
    let nested = nested.doc.unwrap();
    assert_ne!(nested.doc_id, flat.doc_id);

    assert!(matches!(
        hub.remember(
            RememberRequest::new("wrong outer holder", "belief")
                .holder("alice")
                .perspective(["bob", "carol"])
        ),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        hub.remember(
            RememberRequest::new("empty nested level", "belief").perspective(["alice", " "])
        ),
        Err(MemoryError::InvalidInput(_))
    ));
    let too_deep = vec!["alice"; MAX_BELIEF_NESTING + 1];
    assert!(matches!(
        hub.remember(RememberRequest::new("too deep", "belief").perspective(too_deep)),
        Err(MemoryError::InvalidInput(_))
    ));

    let updated = hub
        .update_knowledge_metadata(
            &nested.doc_id,
            KnowledgeUpdate::new()
                .perspective(["alice", "carol"])
                .uncertainty(BeliefUncertainty::Confident)
                .confidence(0.9),
        )
        .unwrap();
    assert_eq!(updated.perspective, vec!["alice", "carol"]);
    assert_eq!(updated.confidence, Some(0.9));
    assert_eq!(updated.uncertainty, Some(BeliefUncertainty::Confident));
    let flattened = hub
        .update_knowledge_metadata(&nested.doc_id, KnowledgeUpdate::new().clear_holder())
        .unwrap();
    assert_eq!(flattened.holder, None);
    assert!(flattened.perspective.is_empty());
}

#[test]
fn game_rejects_bad_nested_metadata_without_buffering_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(dir.path());
    game.begin_turn(10).unwrap();
    let before = game.pending_turn_info().unwrap();
    assert!(matches!(
        game.remember(
            RememberRequest::new("wrong outer holder", "belief")
                .holder("alice")
                .perspective(["bob", "carol"])
        ),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        game.remember(RememberRequest::new("empty inner", "belief").perspective(["alice", ""])),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        game.remember(RememberRequest::new("too deep", "belief").perspective(vec![
            "alice";
            MAX_BELIEF_NESTING
                + 1
        ])),
        Err(MemoryError::InvalidInput(_))
    ));
    assert_eq!(game.pending_turn_info().unwrap(), before);
    game.discard_turn().unwrap();
}

#[test]
fn confirmed_nested_perspective_migration_uses_the_full_chain_in_commit_projection() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(dir.path());
    game.begin_turn(10).unwrap();
    game.remember(
        RememberRequest::new("old alpha text", "belief")
            .doc_id("a")
            .scope("world")
            .holder("alice")
            .perspective(["alice", "bob"]),
    )
    .unwrap();
    game.remember(
        RememberRequest::new("shared new text", "belief")
            .doc_id("b")
            .scope("world")
            .holder("alice")
            .perspective(["alice", "bob"]),
    )
    .unwrap();
    game.commit_turn().unwrap();

    game.begin_turn(20).unwrap();
    // 目标 b 只在旧链 [alice,bob]；a 确认改写后迁到 [alice,carol]，因此不撞槽。
    game.remember(
        RememberRequest::new("shared new text", "belief")
            .doc_id("a")
            .scope("world")
            .holder("alice")
            .perspective(["alice", "carol"])
            .confirm(true),
    )
    .unwrap();
    game.commit_turn().unwrap();
    drop(game);

    let root = dir.path().join("knowledge");
    let a: KnowledgeDoc =
        serde_json::from_slice(&fs::read(find_doc_file(&root, "a")).unwrap()).unwrap();
    assert_eq!(a.text, "shared new text");
    assert_eq!(a.holder.as_deref(), Some("alice"));
    assert_eq!(a.perspective, vec!["alice", "carol"]);
    let b: KnowledgeDoc =
        serde_json::from_slice(&fs::read(find_doc_file(&root, "b")).unwrap()).unwrap();
    assert_eq!(b.text, "shared new text");
    assert_eq!(b.perspective, vec!["alice", "bob"]);
}
