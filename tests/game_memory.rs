use std::fs;

use ai_game_for_memory::{
    AttitudeDelta, CommitmentKind, CommitmentRequest, CommitmentStatus, Config,
    ConsolidationPolicy, EpisodeRequest, GameMemory, LifecyclePolicy, MaintenancePolicy,
    RecallIntent, RecallOptions, RelationshipRequest, RememberRequest, SceneRequest,
    TurnMemoryOutcome,
};

const COLLIDING_A: &str = "p___///__/_////_/////////////////q";
const COLLIDING_B: &str = "p__//_/___//_///_////////////////q";

fn knowledge_ids(bundle: &ai_game_for_memory::RecallBundle) -> Vec<&str> {
    bundle
        .knowledge
        .iter()
        .map(|hit| hit.doc_id.as_str())
        .collect()
}

fn episode_ids(bundle: &ai_game_for_memory::RecallBundle) -> Vec<&str> {
    bundle
        .episodes
        .iter()
        .map(|hit| hit.episode.episode_id.as_str())
        .collect()
}

#[test]
fn actor_scopes_and_beliefs_are_enforced_in_recall_and_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice the courier").unwrap();
    game.register_actor("bob", "Bob the blacksmith").unwrap();

    game.begin_turn(10).unwrap();
    assert_eq!(
        game.remember(RememberRequest::new("The east gate opens at dawn", "world").doc_id("gate"))
            .unwrap(),
        "gate"
    );
    game.remember_private(
        "alice",
        RememberRequest::new(
            "Alice hides the silver key in the east tower",
            "private_lore",
        ),
    )
    .unwrap();
    game.remember(
        RememberRequest::new("The duke is a traitor", "rumor")
            .doc_id("alice_belief")
            .holder("alice"),
    )
    .unwrap();
    game.remember(
        RememberRequest::new("The duke is loyal to the crown", "rumor")
            .doc_id("bob_belief")
            .holder("bob"),
    )
    .unwrap();
    game.add_commitment(
        CommitmentRequest::new(
            "alice",
            CommitmentKind::Promise,
            "Return the silver key to the guild",
        )
        .due_at(20),
    )
    .unwrap();
    game.set_relationship(
        RelationshipRequest::new("alice", "bob")
            .trust(0.8)
            .affinity(0.6)
            .fear(0.2),
    )
    .unwrap();
    game.commit_turn().unwrap();

    let alice_key = game
        .recall_for("alice", &RecallOptions::world("silver key"))
        .unwrap();
    assert!(!knowledge_ids(&alice_key).contains(&"alice_belief"));
    assert!(alice_key.knowledge.iter().any(|hit| {
        hit.text == "Alice hides the silver key in the east tower" && hit.scope == "actor:alice"
    }));
    assert!(alice_key.knowledge.iter().any(|hit| !hit.verified));
    assert!(alice_key
        .explanations
        .iter()
        .any(|item| item.id == alice_key.knowledge[0].doc_id));
    assert!(!alice_key
        .render_prompt(512)
        .text
        .contains("The east gate opens at dawn"));

    let bob_key = game
        .recall_for("bob", &RecallOptions::world("silver key"))
        .unwrap();
    assert!(bob_key
        .knowledge
        .iter()
        .all(|hit| !hit.text.contains("silver key")));
    assert!(!bob_key
        .render_prompt(512)
        .text
        .contains("Alice hides the silver key"));

    let alice_belief = game
        .recall_for("alice", &RecallOptions::world("duke"))
        .unwrap();
    assert_eq!(knowledge_ids(&alice_belief), vec!["alice_belief"]);
    let alice_prompt = alice_belief.render_prompt(512);
    assert!(alice_prompt.text.contains("The duke is a traitor"));
    assert!(alice_prompt.text.contains("alice 的信念"));
    assert!(!alice_prompt.text.contains("Bob is a blacksmith"));

    let bob_belief = game
        .recall_for("bob", &RecallOptions::world("duke"))
        .unwrap();
    assert_eq!(knowledge_ids(&bob_belief), vec!["bob_belief"]);
    assert!(!bob_belief
        .render_prompt(512)
        .text
        .contains("The duke is a traitor"));

    let planning = game
        .recall_for(
            "alice",
            &RecallOptions::world("silver key").intent(RecallIntent::Planning),
        )
        .unwrap();
    assert_eq!(planning.commitments.len(), 1);
    assert_eq!(planning.relationships.len(), 1);
    let full = planning.render_prompt(512);
    assert!(full.text.contains("Return the silver key to the guild"));
    assert!(full.text.contains("信任 +0.80"));
    assert!(full.text.contains("记忆规则"));
    let total = planning.knowledge.len()
        + planning.episodes.len()
        + planning.commitments.len()
        + planning.relationships.len();
    assert_eq!(full.included_ids.len() + full.omitted_ids.len(), total);
    assert!(full.estimated_tokens <= 512);

    let tiny = planning.render_prompt(64);
    assert!(tiny.estimated_tokens <= 64);
    assert!(tiny.included_ids.len() < total);
    assert_eq!(tiny.included_ids.len() + tiny.omitted_ids.len(), total);
}

#[test]
fn extra_scopes_can_be_granted_and_revoked_for_shared_episodes() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.register_actor("carol", "Carol").unwrap();
    game.grant_scope("alice", "group:party").unwrap();
    game.grant_scope("bob", "group:party").unwrap();
    game.begin_turn(3).unwrap();
    game.record_episode(
        EpisodeRequest::new(3, "They planned a heist in the cellar")
            .episode_id("ep_heist")
            .scope("group:party")
            .participants(["alice", "bob"])
            .location("cellar"),
    )
    .unwrap();
    game.commit_turn().unwrap();

    let alice = game
        .recall_for("alice", &RecallOptions::world("heist"))
        .unwrap();
    assert_eq!(episode_ids(&alice), vec!["ep_heist"]);
    let bob = game
        .recall_for("bob", &RecallOptions::world("heist"))
        .unwrap();
    assert_eq!(episode_ids(&bob), vec!["ep_heist"]);
    assert!(bob
        .explanations
        .iter()
        .any(|item| item.reason.contains("亲历")));
    let carol = game
        .recall_for("carol", &RecallOptions::world("heist"))
        .unwrap();
    assert!(carol.episodes.is_empty());

    game.revoke_scope("bob", "group:party").unwrap();
    assert!(game
        .recall_for("bob", &RecallOptions::world("heist"))
        .unwrap()
        .episodes
        .is_empty());
}

#[test]
fn pending_turn_survives_restart_and_discard_leaves_hub_untouched() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
        assert_eq!(game.begin_turn(5).unwrap(), 1);
        assert_eq!(
            game.record_episode(
                EpisodeRequest::new(5, "Alice promised to return the silver key")
                    .episode_id("ep_pending")
            )
            .unwrap(),
            "ep_pending"
        );
        let doc = game
            .remember(RememberRequest::new("Alice found the silver key", "lore"))
            .unwrap();
        let commitment = game
            .add_commitment(CommitmentRequest::new(
                "alice",
                CommitmentKind::Promise,
                "Return the silver key to the guild",
            ))
            .unwrap();
        assert_eq!(commitment.status, CommitmentStatus::Open);
        let info = game.pending_turn_info().unwrap();
        assert_eq!(info.memory_operations, 2);
        assert_eq!(info.commitment_changes, 1);
        assert!(!info.commit_started);
        assert!(game.commitments(None).is_empty());
        assert!(game
            .recall_for("alice", &RecallOptions::world("silver key"))
            .unwrap()
            .knowledge
            .is_empty());
        assert!(game
            .recall_for("alice", &RecallOptions::world("silver key"))
            .unwrap()
            .episodes
            .is_empty());
        assert!(!doc.is_empty());
    }

    let mut game = GameMemory::open(dir.path()).unwrap();
    assert_eq!(game.info().turn, 0);
    assert_eq!(game.pending_turn_info().unwrap().memory_operations, 2);
    let report = game.commit_turn().unwrap();
    assert_eq!(report.turn, 1);
    assert_eq!(report.game_time, 5);
    assert_eq!(report.memory.len(), 2);
    assert!(report
        .memory
        .iter()
        .any(|item| item.outcome == TurnMemoryOutcome::EpisodeRecorded));
    assert!(report
        .memory
        .iter()
        .any(|item| item.outcome == TurnMemoryOutcome::Created));
    assert_eq!(report.commitments_applied, 1);
    assert!(game.pending_turn_info().is_none());
    assert_eq!(game.info().turn, 1);
    assert_eq!(game.commitments(Some(CommitmentStatus::Open)).len(), 1);

    drop(game);
    let mut game = GameMemory::open(dir.path()).unwrap();
    let bob_bundle = game
        .recall_for("alice", &RecallOptions::world("silver key"))
        .unwrap();
    assert_eq!(knowledge_ids(&bob_bundle).len(), 1);
    assert_eq!(episode_ids(&bob_bundle), vec!["ep_pending"]);

    assert_eq!(game.begin_turn(6).unwrap(), 2);
    game.record_episode(
        EpisodeRequest::new(6, "Discard this alternate outcome").episode_id("ep_discard"),
    )
    .unwrap();
    assert!(game.discard_turn().unwrap());
    assert!(game.pending_turn_info().is_none());
    assert_eq!(game.info().turn, 1);
    assert!(game
        .recall_for("alice", &RecallOptions::world("alternate outcome"))
        .unwrap()
        .episodes
        .is_empty());
}

#[test]
fn game_save_and_load_bind_hub_memory_with_game_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.set_scene(
        SceneRequest::new("tavern", "The Gilded Flagon")
            .location("Raven Tavern")
            .participants(["alice", "bob"]),
    )
    .unwrap();

    game.begin_turn(10).unwrap();
    game.record_episode(
        EpisodeRequest::new(10, "Before save: the bridge collapsed in an ambush")
            .episode_id("ep_before"),
    )
    .unwrap();
    game.remember(RememberRequest::new("The bridge is broken", "world").doc_id("fact_before"))
        .unwrap();
    let commitment = game
        .add_commitment(
            CommitmentRequest::new(
                "alice",
                CommitmentKind::Promise,
                "Alice will meet Bob at the bridge",
            )
            .id("cm_bridge")
            .counterparty("bob")
            .due_at(20),
        )
        .unwrap();
    game.set_relationship(
        RelationshipRequest::new("alice", "bob")
            .trust(0.8)
            .affinity(0.6)
            .fear(0.2),
    )
    .unwrap();
    game.commit_turn().unwrap();
    let saved = game
        .save_game("slot_one", Some("Before the bridge"))
        .unwrap();
    assert_eq!(saved.turn, 1);
    assert_eq!(saved.game_time, 10);
    assert_eq!(
        game.get_save("slot_one").unwrap().checkpoint_id,
        saved.checkpoint_id
    );

    game.begin_turn(20).unwrap();
    game.record_episode(
        EpisodeRequest::new(20, "After save: the bridge was repaired").episode_id("ep_after"),
    )
    .unwrap();
    game.remember(RememberRequest::new("The bridge is repaired", "world").doc_id("fact_after"))
        .unwrap();
    game.set_commitment_status("cm_bridge", CommitmentStatus::Fulfilled)
        .unwrap();
    game.adjust_relationship("alice", "bob", AttitudeDelta::new(-1.0, -0.5, 0.2))
        .unwrap();
    game.commit_turn().unwrap();
    assert_eq!(game.info().turn, 2);
    assert_eq!(game.commitments(Some(CommitmentStatus::Fulfilled)).len(), 1);
    assert!(game
        .recall_for("alice", &RecallOptions::world("bridge"))
        .unwrap()
        .episodes
        .iter()
        .any(|hit| hit.episode.episode_id == "ep_after"));

    let loaded = game.load_game("slot_one").unwrap();
    assert_eq!(loaded.turn, 1);
    assert_eq!(loaded.game_time, 10);
    assert_eq!(loaded.save_id, "slot_one");
    assert!(loaded.safety_checkpoint.is_some());
    let safety_save_id = loaded.safety_save_id.clone().unwrap();
    assert_eq!(game.info().turn, 1);
    assert_eq!(game.info().game_time, 10);
    assert_eq!(game.info().active_save_id.as_deref(), Some("slot_one"));
    assert_eq!(game.current_scene().unwrap().scene_id, "tavern");
    let restored = game
        .recall_for("alice", &RecallOptions::world("bridge"))
        .unwrap();
    assert!(restored
        .episodes
        .iter()
        .any(|hit| hit.episode.episode_id == "ep_before"));
    assert!(restored
        .episodes
        .iter()
        .all(|hit| hit.episode.episode_id != "ep_after"));
    let docs = knowledge_ids(&restored);
    assert!(docs.contains(&"fact_before"));
    assert!(!docs.contains(&"fact_after"));
    assert!(game
        .commitments(Some(CommitmentStatus::Open))
        .iter()
        .any(|item| item.commitment_id == commitment.commitment_id));
    let relation = &game.relationships(Some("alice"))[0];
    assert!((relation.attitude.trust - 0.8).abs() < 1e-6);
    assert!((relation.attitude.affinity - 0.6).abs() < 1e-6);
    assert_eq!(game.list_saves().len(), 1);
    assert_eq!(game.list_all_saves().len(), 2);
    assert!(game.list_all_saves().iter().any(|slot| slot.is_safety));

    // 自动保护槽能通过同一游戏 API 整体回到读档前，而不是只给出一个不可用的 Hub ID。
    let safety_loaded = game.load_game(&safety_save_id).unwrap();
    assert_eq!(safety_loaded.turn, 2);
    assert_eq!(safety_loaded.game_time, 20);
    assert!(game
        .recall_for("alice", &RecallOptions::world("repaired"))
        .unwrap()
        .episodes
        .iter()
        .any(|hit| hit.episode.episode_id == "ep_after"));
    game.load_game("slot_one").unwrap();
    assert_eq!(game.info().turn, 1);

    drop(game);
    let reopened = GameMemory::open(dir.path()).unwrap();
    assert_eq!(reopened.info().turn, 1);
    assert_eq!(reopened.current_scene().unwrap().scene_id, "tavern");
    assert!(reopened
        .recall_for("alice", &RecallOptions::world("repaired"))
        .unwrap()
        .episodes
        .is_empty());
}

#[test]
fn maintenance_expires_due_promises_and_can_consolidate_episode() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.begin_turn(5).unwrap();
    game.record_episode(
        EpisodeRequest::new(5, "Alice promised Bob the silver key")
            .episode_id("ep_promise")
            .kind("promise")
            .importance(5),
    )
    .unwrap();
    let promise = game
        .add_commitment(
            CommitmentRequest::new(
                "alice",
                CommitmentKind::Promise,
                "Return the silver key to Bob",
            )
            .counterparty("bob")
            .due_at(8),
        )
        .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(10).unwrap();
    game.commit_turn().unwrap();

    let policy = MaintenancePolicy::new(LifecyclePolicy::new(100))
        .with_consolidation(ConsolidationPolicy::new("episode_summary").min_importance(5));
    let report = game.maintain(&policy).unwrap();
    assert_eq!(report.turn, 2);
    assert_eq!(report.game_time, 10);
    assert_eq!(report.expired_commitments, 1);
    assert_eq!(report.consolidation.as_ref().unwrap().created, 1);
    let closed = game.get_commitment(&promise.commitment_id).unwrap();
    assert_eq!(closed.status, CommitmentStatus::Expired);
    assert_eq!(game.info().open_commitment_count, 0);

    let bundle = game
        .recall_for(
            "bob",
            &RecallOptions::world("silver key").intent(RecallIntent::Planning),
        )
        .unwrap();
    assert!(bundle.commitments.is_empty());
    assert!(bundle
        .knowledge
        .iter()
        .any(|hit| hit.text == "Alice promised Bob the silver key"));
}

#[test]
fn invalid_game_writes_are_rejected_before_they_can_partially_commit() {
    let dir = tempfile::tempdir().unwrap();
    let mut game =
        GameMemory::with_config(Config::new(dir.path()).with_conflict_threshold(0.5)).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    assert!(game.begin_turn(10).is_ok());
    assert!(game
        .remember_private("missing", RememberRequest::new("x", "lore"))
        .is_err());
    assert!(game
        .record_episode(EpisodeRequest::new(10, "x").scope("nobody"))
        .is_err());
    assert!(game
        .remember(RememberRequest::new("x", "lore").vector(vec![f32::NAN]))
        .is_err());
    assert!(game
        .set_relationship(RelationshipRequest::new("alice", "bob").trust(1.5))
        .is_err());
    assert!(game
        .add_commitment(
            CommitmentRequest::new("alice", CommitmentKind::Plan, "invalid due").due_at(1)
        )
        .is_err());

    let doc = game
        .remember(RememberRequest::new("The guard opens the north gate", "lore").doc_id("north"))
        .unwrap();
    assert_eq!(doc, "north");
    assert!(game
        .remember(RememberRequest::new("The guard opens the south gate", "lore").doc_id("south"))
        .is_ok());
    let report = game.commit_turn().unwrap();
    assert_eq!(report.memory[0].outcome, TurnMemoryOutcome::Created);
    assert_eq!(
        report.memory[1].outcome,
        TurnMemoryOutcome::NeedsConfirmation
    );
    assert!(game
        .recall_for("alice", &RecallOptions::world("south gate"))
        .unwrap()
        .knowledge
        .iter()
        .all(|hit| !hit.text.contains("south gate")));
}

#[test]
fn unverified_statements_are_not_called_facts_and_confirmation_is_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.begin_turn(1).unwrap();
    game.remember(
        RememberRequest::new("The northern gate is guarded", "rumor").doc_id("gate_rumor"),
    )
    .unwrap();
    game.remember(
        RememberRequest::new("Alice suspects the steward", "belief")
            .doc_id("alice_suspects")
            .holder("alice"),
    )
    .unwrap();
    game.commit_turn().unwrap();

    let before = game
        .recall_for("bob", &RecallOptions::world("northern gate"))
        .unwrap()
        .render_prompt(512);
    assert!(before.text.contains("未确认陈述（不等于客观事实）"));
    assert!(!before.text.contains("已确认的客观事实"));
    let explanation = game
        .recall_for("bob", &RecallOptions::world("northern gate"))
        .unwrap()
        .explanations
        .into_iter()
        .find(|item| item.id == "gate_rumor")
        .unwrap();
    assert!(explanation.reason.contains("未确认陈述"));

    let confirmed = game.host_confirm_knowledge("gate_rumor").unwrap();
    assert!(confirmed.verified);
    let after = game
        .recall_for("bob", &RecallOptions::world("northern gate"))
        .unwrap()
        .render_prompt(512);
    assert!(after.text.contains("已确认的客观事实"));
    assert!(!after.text.contains("未确认陈述（不等于客观事实）"));

    // 这是可信宿主确认“卡片被审查过”，不是 NPC 给自己背书；信念仍按可能不可靠渲染。
    assert!(game.host_confirm_knowledge("alice_suspects").is_ok());
    let belief_prompt = game
        .recall_for("alice", &RecallOptions::world("steward"))
        .unwrap()
        .render_prompt(512);
    assert!(belief_prompt.text.contains("alice 的信念（可能不可靠）"));
    assert!(!belief_prompt.text.contains("已确认的客观事实"));
    drop(game);
    let mut reopened = GameMemory::open(dir.path()).unwrap();
    assert!(
        reopened
            .recall_for("bob", &RecallOptions::world("northern gate"))
            .unwrap()
            .knowledge
            .iter()
            .find(|hit| hit.doc_id == "gate_rumor")
            .unwrap()
            .verified
    );
    reopened.begin_turn(2).unwrap();
    assert!(reopened.host_confirm_knowledge("gate_rumor").is_err());
}

#[test]
fn actor_ids_are_canonical_unique_and_private_scopes_cannot_be_granted() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    assert!(game.register_actor("ALICE", "Impostor").is_err());
    assert!(game.grant_scope("alice", "actor:bob").is_err());
    assert!(game.grant_scope("alice", "group:Party").is_ok());
    let alice = game.actor("alice").unwrap();
    assert!(alice.accessible_scopes.contains("group:party"));
    assert_eq!(GameMemory::private_scope("alice"), "actor:alice");
    assert!(game.grant_scope("bob", "actor:bob").is_err());
}

#[test]
fn pending_vector_dimensions_are_checked_before_any_hub_write() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.begin_turn(1).unwrap();
    game.remember(
        RememberRequest::new("A two dimensional fact", "lore")
            .doc_id("vec_two")
            .vector(vec![1.0, 0.0]),
    )
    .unwrap();
    assert!(matches!(
        game.remember(
            RememberRequest::new("A three dimensional fact", "lore")
                .doc_id("vec_three")
                .vector(vec![1.0, 0.0, 0.0]),
        ),
        Err(ai_game_for_memory::MemoryError::InvalidInput(_))
    ));
    let report = game.commit_turn().unwrap();
    assert_eq!(report.memory.len(), 1);
    assert_eq!(report.memory[0].id, "vec_two");
}

#[test]
fn holder_must_access_scope_and_relationships_can_be_removed() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.begin_turn(1).unwrap();
    assert!(game
        .remember_private(
            "bob",
            RememberRequest::new("Alice suspects Bob", "belief").holder("alice"),
        )
        .is_err());
    game.set_relationship(RelationshipRequest::new("alice", "bob").trust(0.5))
        .unwrap();
    assert!(game.remove_relationship("alice", "bob").unwrap());
    assert!(!game.remove_relationship("alice", "bob").unwrap());
    // 管理操作不属于 pending；回合未提交时不能修改角色 / scope / 场景。
    assert!(game.register_actor("carol", "Carol").is_err());
    assert!(game.grant_scope("bob", "group:party").is_err());
    assert!(game.set_scene(SceneRequest::new("room", "Room")).is_err());
    let report = game.commit_turn().unwrap();
    assert_eq!(report.relationships_applied, 0);
    assert!(game.relationships(Some("alice")).is_empty());
    assert!(game.actor("carol").is_none());
    // 下一回合可以重新建立，再移除；只有真实存在时返回 true。
    game.begin_turn(2).unwrap();
    game.set_relationship(RelationshipRequest::new("alice", "bob").trust(0.7))
        .unwrap();
    let report = game.commit_turn().unwrap();
    assert_eq!(report.relationships_applied, 1);
    game.begin_turn(3).unwrap();
    assert!(game.remove_relationship("alice", "bob").unwrap());
    let report = game.commit_turn().unwrap();
    assert_eq!(report.relationships_applied, 1);
    assert!(game.relationships(None).is_empty());
}

#[test]
fn failed_load_clears_intent_and_keeps_game_memory_usable() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.begin_turn(10).unwrap();
    game.remember(RememberRequest::new("The west bridge is safe", "world").doc_id("west_bridge"))
        .unwrap();
    game.commit_turn().unwrap();
    let saved = game.save_game("corrupt_me", None).unwrap();
    fs::remove_dir_all(
        dir.path()
            .join("checkpoints")
            .join(&saved.checkpoint_id)
            .join("data"),
    )
    .unwrap();

    let _err = game.load_game("corrupt_me").unwrap_err();
    // 错误同步返回且 Hub 已回滚：恢复意图被清除，旧实例继续可用。
    assert_eq!(game.info().turn, 1);
    assert_eq!(game.info().active_save_id, None);
    assert_eq!(
        game.recall_for("alice", &RecallOptions::world("west bridge"))
            .unwrap()
            .knowledge
            .len(),
        1
    );
    game.begin_turn(20).unwrap();
    game.remember(RememberRequest::new("A new usable fact", "world").doc_id("new_fact"))
        .unwrap();
    game.commit_turn().unwrap();
    assert_eq!(game.info().turn, 2);
    game.save_game("after_failure", None).unwrap();
}

#[test]
fn open_commitment_can_be_renegotiated_with_stable_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.begin_turn(5).unwrap();
    let promise = game
        .add_commitment(
            CommitmentRequest::new("alice", CommitmentKind::Promise, "Meet at dawn")
                .id("cm_meet")
                .counterparty("bob")
                .due_at(6),
        )
        .unwrap();
    let updated = game
        .update_commitment(
            &promise.commitment_id,
            &ai_game_for_memory::CommitmentUpdate::new()
                .summary("Meet at noon instead")
                .due_at(12),
        )
        .unwrap();
    assert_eq!(updated.commitment_id, "cm_meet");
    assert_eq!(updated.due_at, Some(12));
    assert_eq!(updated.summary, "Meet at noon instead");
    game.commit_turn().unwrap();
    let committed = game.get_commitment("cm_meet").unwrap();
    assert_eq!(committed.due_at, Some(12));
    assert_eq!(committed.updated_turn, 1);
    game.begin_turn(13).unwrap();
    assert!(game
        .update_commitment(
            "cm_meet",
            &ai_game_for_memory::CommitmentUpdate::new().due_at(4),
        )
        .is_err());
    assert!(game
        .set_commitment_status("cm_meet", CommitmentStatus::Fulfilled)
        .is_ok());
}

#[test]
fn future_episode_is_rejected_before_it_can_hide_behind_game_time() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.begin_turn(10).unwrap();
    assert!(matches!(
        game.record_episode(EpisodeRequest::new(100, "This has not happened yet")),
        Err(ai_game_for_memory::MemoryError::InvalidInput(_))
    ));
    game.record_episode(EpisodeRequest::new(9, "This happened before the turn"))
        .unwrap();
    let report = game.commit_turn().unwrap();
    assert_eq!(report.memory.len(), 1);
    assert!(game
        .recall_for("alice", &RecallOptions::world("happened before"))
        .unwrap()
        .episodes
        .iter()
        .any(|hit| hit.episode.summary == "This happened before the turn"));
}

#[test]
fn buffer_rejects_confirm_overwrite_that_would_duplicate_target_perspective() {
    let dir = tempfile::tempdir().unwrap();
    let mut game =
        GameMemory::with_config(Config::new(dir.path()).with_conflict_threshold(0.0)).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.begin_turn(1).unwrap();
    game.remember(RememberRequest::new("alpha original", "lore").doc_id("tower_north"))
        .unwrap();
    game.remember(RememberRequest::new("beta replacement", "lore").doc_id("tower_south"))
        .unwrap();
    game.commit_turn().unwrap();

    game.begin_turn(2).unwrap();
    // 若直接 confirm 把 north 覆盖为 south 的正文，会与同视角同槽的 south 冲突。
    // Hub 的该错误必须在缓冲阶段被拒绝，不能让 commit_started 卡死。
    assert!(matches!(
        game.remember(
            RememberRequest::new("beta replacement", "lore")
                .doc_id("tower_north")
                .confirm(true)
        ),
        Err(ai_game_for_memory::MemoryError::InvalidInput(_))
    ));
    assert_eq!(game.pending_turn_info().unwrap().memory_operations, 0);
    assert!(game.discard_turn().unwrap());
    assert_eq!(
        game.recall_for("alice", &RecallOptions::world("alpha"))
            .unwrap()
            .knowledge
            .iter()
            .find(|hit| hit.doc_id == "tower_north")
            .unwrap()
            .text,
        "alpha original"
    );
}

#[test]
fn scene_and_participation_boost_can_win_after_global_reranking() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.set_scene(
        SceneRequest::new("grotto", "Blue Grotto")
            .location("blue grotto")
            .participants(["alice", "bob"]),
    )
    .unwrap();
    game.begin_turn(10).unwrap();
    for index in 0..8u8 {
        let request = EpisodeRequest::new(i64::from(index), "The lantern glows in the cavern")
            .episode_id(format!("ep_{index}"))
            .location("blue grotto")
            .participants(if index == 0 {
                vec!["bob", "alice"]
            } else {
                vec!["bob"]
            });
        game.record_episode(request).unwrap();
    }
    game.commit_turn().unwrap();

    let bundle = game
        .recall_for(
            "alice",
            &RecallOptions::world("lantern glows").max_episodes(1),
        )
        .unwrap();
    assert_eq!(bundle.episodes.len(), 1);
    assert_eq!(
        bundle.episodes[0].episode.episode_id, "ep_0",
        "亲历 +10% 的目标不能被 per-scope 的原始名次预截断"
    );
    assert!(bundle
        .explanations
        .iter()
        .any(|item| item.id == "ep_0" && item.reason.contains("亲历")));
}

#[test]
fn colliding_ids_across_a_pending_turn_are_rejected_before_commit() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.begin_turn(1).unwrap();
    game.remember(RememberRequest::new("first document", "one").doc_id(COLLIDING_A))
        .unwrap();
    assert!(matches!(
        game.remember(RememberRequest::new("second document", "two").doc_id(COLLIDING_B)),
        Err(ai_game_for_memory::MemoryError::Corrupt(_))
    ));
    assert_eq!(game.pending_turn_info().unwrap().memory_operations, 1);
    game.commit_turn().unwrap();

    game.begin_turn(2).unwrap();
    game.record_episode(EpisodeRequest::new(2, "first episode").episode_id(COLLIDING_A))
        .unwrap();
    assert!(matches!(
        game.record_episode(EpisodeRequest::new(2, "second episode").episode_id(COLLIDING_B)),
        Err(ai_game_for_memory::MemoryError::Corrupt(_))
    ));
    assert_eq!(game.pending_turn_info().unwrap().memory_operations, 1);
    game.discard_turn().unwrap();
}

#[test]
fn sequential_confirm_projection_is_validated_before_commit_started() {
    let dir = tempfile::tempdir().unwrap();
    let mut game =
        GameMemory::with_config(Config::new(dir.path()).with_conflict_threshold(0.0)).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.begin_turn(1).unwrap();
    game.remember(RememberRequest::new("original X", "lore").doc_id("x"))
        .unwrap();
    game.remember(RememberRequest::new("original Y", "lore").doc_id("y"))
        .unwrap();
    game.commit_turn().unwrap();

    game.begin_turn(2).unwrap();
    game.remember(
        RememberRequest::new("same target text", "lore")
            .doc_id("x")
            .confirm(true),
    )
    .unwrap();
    game.remember(
        RememberRequest::new("same target text", "lore")
            .doc_id("y")
            .confirm(true),
    )
    .unwrap();
    assert!(matches!(
        game.commit_turn(),
        Err(ai_game_for_memory::MemoryError::InvalidInput(_))
    ));
    // 预检发生在任何 Hub 写入和 commit_started 之前，所以还能安全丢弃。
    assert!(!game.pending_turn_info().unwrap().commit_started);
    assert!(game.discard_turn().unwrap());
    let bundle = game
        .recall_for("alice", &RecallOptions::world("original"))
        .unwrap();
    assert_eq!(bundle.knowledge.len(), 2);
    assert!(bundle.knowledge.iter().any(|hit| hit.text == "original X"));
    assert!(bundle.knowledge.iter().any(|hit| hit.text == "original Y"));
}

#[test]
fn adjust_after_remove_starts_from_neutral_attitude() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.register_actor("bob", "Bob").unwrap();
    game.begin_turn(1).unwrap();
    game.set_relationship(RelationshipRequest::new("alice", "bob").trust(-0.8))
        .unwrap();
    game.commit_turn().unwrap();
    game.begin_turn(2).unwrap();
    assert!(game.remove_relationship("alice", "bob").unwrap());
    let adjusted = game
        .adjust_relationship("alice", "bob", AttitudeDelta::new(0.5, 0.0, 0.0))
        .unwrap();
    assert!((adjusted.attitude.trust - 0.5).abs() < 1e-6);
    game.commit_turn().unwrap();
    let relationship = &game.relationships(Some("alice"))[0];
    assert!((relationship.attitude.trust - 0.5).abs() < 1e-6);
}
