use std::fs;

use ai_game_for_memory::{
    AssociationOptions, BehaviorStatus, ConceptRequest, Config, ConsolidationPolicy,
    EpisodeRequest, KnowledgeUpdate, KnowledgeView, MemoryError, MemoryHub, MemoryRestoreOptions,
    RelationRequest, RememberRequest, SearchMode, SearchOptions,
};

const COLLIDING_ID_A: &str = "p___///__/_////_/////////////////q";
const COLLIDING_ID_B: &str = "p__//_/___//_///_////////////////q";

#[test]
fn checkpoint_restore_refreshes_graph_and_rejects_stale_resurrection() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.upsert_concept(ConceptRequest::new("alice", "Alice"))
        .unwrap();
    hub.upsert_concept(ConceptRequest::new("key", "Silver Key"))
        .unwrap();
    hub.relate_concepts(RelationRequest::new("alice", "key", "holds"))
        .unwrap();
    let checkpoint = hub.create_memory_checkpoint("graph-before", None).unwrap();
    hub.upsert_concept(ConceptRequest::new("new", "Newcomer"))
        .unwrap();
    hub.remove_concept("key").unwrap();

    hub.restore_memory_checkpoint(
        &checkpoint.checkpoint_id,
        MemoryRestoreOptions::new().save_current(false),
    )
    .unwrap();
    assert!(hub.get_concept("new").is_none());
    assert_eq!(hub.list_concepts().len(), 2);
    assert_eq!(hub.list_relations().len(), 1);
    assert!(hub
        .associate("Alice", &AssociationOptions::default())
        .unwrap()
        .concepts
        .iter()
        .any(|hit| hit.concept.concept_id == "key"));

    // 恢复后的第一次图写入必须基于恢复后的内存图，不能把旧图复活写回磁盘。
    hub.upsert_concept(ConceptRequest::new("lantern", "Lantern"))
        .unwrap();
    hub.close().unwrap();
    drop(hub);
    let reopened = MemoryHub::open(dir.path()).unwrap();
    assert!(reopened.get_concept("new").is_none());
    assert!(reopened.get_concept("key").is_some());
    assert_eq!(reopened.list_concepts().len(), 3);
    assert_eq!(reopened.list_relations().len(), 1);
    assert!(reopened.doctor().unwrap().healthy);
}

#[test]
fn confirm_preserves_old_evidence_and_consolidation_converges() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub =
        MemoryHub::with_config(Config::new(dir.path()).with_conflict_threshold(0.5)).unwrap();
    for (id, summary) in [
        ("ep_one", "Alice will meet Bob at noon"),
        ("ep_two", "Alice will meet Bob at noon"),
        ("ep_three", "Alice will meet Bob at noon today"),
    ] {
        hub.record_episode(
            EpisodeRequest::new(1, summary)
                .episode_id(id)
                .kind("promise")
                .importance(5),
        )
        .unwrap();
    }
    let policy = ConsolidationPolicy::new("episode_summary").min_importance(4);
    let first = hub.consolidate_episodes(&policy).unwrap();
    assert_eq!(first.created, 1);
    assert_eq!(first.linked_existing, 1);
    assert_eq!(first.needs_confirmation, 1);
    let doc_id = first.items[0].doc_id.clone().unwrap();
    assert_eq!(hub.get_knowledge(&doc_id).unwrap().evidence.len(), 2);

    let episode = hub.get_episode("ep_three").unwrap().clone();
    let confirmed = hub
        .remember_from_episode(
            "ep_three",
            RememberRequest::new(episode.summary, "episode_summary").confirm(true),
        )
        .unwrap();
    assert_eq!(
        confirmed.status,
        ai_game_for_memory::RememberStatus::Updated
    );
    let refs: Vec<&str> = confirmed
        .doc
        .as_ref()
        .unwrap()
        .evidence
        .iter()
        .filter(|evidence| evidence.kind == "episode")
        .map(|evidence| evidence.reference.as_str())
        .collect();
    assert_eq!(refs, vec!["ep_one", "ep_two", "ep_three"]);

    let converged = hub.consolidate_episodes(&policy).unwrap();
    assert_eq!(converged.already_linked, 3);
    assert_eq!(converged.needs_confirmation, 0);
    assert!(converged.items.is_empty());
}

#[test]
fn hash_collisions_are_rejected_instead_of_overwriting_knowledge_or_behavior() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let first = hub
        .remember(RememberRequest::new("first document", "one").doc_id(COLLIDING_ID_A))
        .unwrap()
        .doc
        .unwrap();
    assert_eq!(first.doc_id, COLLIDING_ID_A);
    let collision = hub
        .remember(RememberRequest::new("second document", "two").doc_id(COLLIDING_ID_B))
        .unwrap_err();
    assert!(matches!(collision, MemoryError::Corrupt(_)));
    assert!(hub.get_knowledge(COLLIDING_ID_B).is_none());
    assert_eq!(hub.get_knowledge(COLLIDING_ID_A).unwrap().text, first.text);

    hub.register_behavior(
        COLLIDING_ID_A,
        "first pattern",
        "ok",
        BehaviorStatus::InProgress,
    )
    .unwrap();
    let collision = hub
        .register_behavior(
            COLLIDING_ID_B,
            "second pattern",
            "bad",
            BehaviorStatus::InProgress,
        )
        .unwrap_err();
    assert!(matches!(collision, MemoryError::Corrupt(_)));
    assert!(hub.get_behavior(COLLIDING_ID_B).is_none());

    hub.close().unwrap();
    drop(hub);
    let reopened = MemoryHub::open(dir.path()).unwrap();
    assert_eq!(reopened.list_knowledge(None).len(), 1);
    assert_eq!(
        reopened.get_knowledge(COLLIDING_ID_A).unwrap().text,
        first.text
    );
    assert_eq!(
        reopened.get_behavior(COLLIDING_ID_A).unwrap().pattern,
        "first pattern"
    );
    assert_eq!(reopened.get_behavior(COLLIDING_ID_B), None);
    assert!(reopened.doctor().unwrap().healthy);
}

#[test]
fn moving_validity_into_overlap_with_an_approximation_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub =
        MemoryHub::with_config(Config::new(dir.path()).with_conflict_threshold(0.5)).unwrap();
    hub.remember(
        RememberRequest::new("The key is in the east tower", "lore")
            .doc_id("east")
            .valid_from(0)
            .valid_until(10),
    )
    .unwrap();
    let west = hub
        .remember(
            RememberRequest::new("The key is in the west tower", "lore")
                .doc_id("west")
                .valid_from(11)
                .valid_until(20),
        )
        .unwrap()
        .doc
        .unwrap();
    let err = hub
        .update_knowledge_metadata("west", KnowledgeUpdate::new().valid_from(5))
        .unwrap_err();
    assert!(matches!(err, MemoryError::InvalidInput(_)));
    assert_eq!(hub.get_knowledge("west"), Some(&west));
    assert_eq!(west.revision, 1);
}

#[test]
fn oversized_restored_context_is_trimmed_and_rejected_add_reports_false() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut hub =
            MemoryHub::with_config(Config::new(dir.path()).with_context_max_tokens(2000)).unwrap();
        assert!(hub
            .add_to_context_with_importance(&"oversized critical detail ".repeat(200), "test", 5,)
            .unwrap());
    }
    let mut hub =
        MemoryHub::with_config(Config::new(dir.path()).with_context_max_tokens(10)).unwrap();
    assert!(hub.context_info().current_tokens > hub.context_info().max_tokens);
    let admitted = hub
        .add_to_context_with_importance("tiny low item", "new", 1)
        .unwrap();
    assert!(!admitted, "immediately evicted item must report false");
    let info = hub.context_info();
    assert!(info.current_tokens <= info.max_tokens);
    assert_eq!(info.entry_count, 1);
    assert!(!hub.context_text().contains("tiny low item"));
    assert!(hub.context_text().contains("oversized"));
}

#[test]
fn search_validates_all_options_even_for_empty_queries_and_bm25() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.remember(RememberRequest::new("alpha semantic fact", "facts").vector(vec![1.0, 0.0]))
        .unwrap();
    for options in [
        SearchOptions::default().top_k(0),
        SearchOptions::default().view(KnowledgeView::new().scope(" ")),
        SearchOptions::default().query_vector(vec![]),
    ] {
        assert!(matches!(
            hub.search("   ", &options),
            Err(MemoryError::InvalidInput(_))
        ));
    }
    assert!(matches!(
        hub.search(
            "alpha",
            &SearchOptions::default()
                .mode(SearchMode::Bm25)
                .query_vector(vec![1.0, 0.0, 0.0]),
        ),
        Err(MemoryError::InvalidInput(_))
    ));
}

#[test]
fn confirmed_overwrite_can_replace_its_own_external_vector_dimension() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.remember(
        RememberRequest::new("A vector fact", "lore")
            .doc_id("v")
            .vector(vec![1.0, 0.0]),
    )
    .unwrap();
    let updated = hub
        .remember(
            RememberRequest::new("A vector fact, revised", "lore")
                .doc_id("v")
                .vector(vec![1.0, 0.0, 0.0])
                .confirm(true),
        )
        .unwrap();
    assert_eq!(updated.status, ai_game_for_memory::RememberStatus::Updated);
    assert_eq!(updated.doc.unwrap().vector.unwrap().len(), 3);
    assert!(matches!(
        hub.remember(RememberRequest::new("A different fact", "lore").vector(vec![1.0, 0.0])),
        Err(MemoryError::InvalidInput(_))
    ));
}

#[test]
fn duplicate_episode_files_fail_closed_and_doctor_reports_binding_problems() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.record_episode(
        EpisodeRequest::new(1, "first version")
            .episode_id("dup")
            .kind("event"),
    )
    .unwrap();
    let knowledge = hub
        .remember(RememberRequest::new("bound knowledge", "lore").doc_id("bound"))
        .unwrap()
        .doc
        .unwrap();
    hub.close().unwrap();
    drop(hub);
    let episode_file = dir.path().join("episodes").join(format!(
        "{}.json",
        ai_game_for_memory::util::hashed_stem("dup", "episode")
    ));
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(&episode_file).unwrap()).unwrap();
    value["summary"] = serde_json::json!("second version from copy");
    fs::write(
        dir.path().join("episodes").join("zz_copy.json"),
        serde_json::to_vec(&value).unwrap(),
    )
    .unwrap();
    let knowledge_file = dir.path().join("knowledge").join(format!(
        "{}.json",
        ai_game_for_memory::util::hashed_stem(&knowledge.doc_id, "doc")
    ));
    fs::copy(
        &knowledge_file,
        dir.path().join("knowledge").join("backup.json"),
    )
    .unwrap();

    let report = ai_game_for_memory::diagnose_workspace(dir.path());
    assert!(!report.healthy);
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.layer == "knowledge" && issue.message.contains("不匹配")));
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.layer == "episodes" && issue.message.contains("不匹配")));

    let mut hub = MemoryHub::open(dir.path()).unwrap();
    assert_eq!(hub.episode_count(), 0);
    assert!(hub.get_episode("dup").is_none());
    assert!(matches!(
        hub.remove_episode("dup"),
        Err(MemoryError::Corrupt(_))
    ));
    assert_eq!(hub.get_knowledge(&knowledge.doc_id), Some(&knowledge));
    assert!(!hub.doctor().unwrap().healthy);
}

#[test]
fn doctor_reports_interrupted_transaction_directories_as_unhealthy() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.remember(RememberRequest::new("healthy base", "lore"))
        .unwrap();
    hub.close().unwrap();
    drop(hub);
    let tx = dir.path().join(".agfm-clear-tx").join("tx_pending");
    fs::create_dir_all(&tx).unwrap();
    fs::write(
        tx.join("manifest.json"),
        br#"{"format":"agfm-clear-transaction","version":1,"state":"preparing","entries":[],"created_at":"now"}"#,
    )
    .unwrap();
    let report = ai_game_for_memory::diagnose_workspace(dir.path());
    assert!(!report.healthy);
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.layer == "transactions" && issue.message.contains("preparing")));
}

#[test]
fn concept_id_participates_in_substring_and_token_seed_matching() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.upsert_concept(ConceptRequest::new("npc_alice", "Alice the Courier"))
        .unwrap();
    let by_id = hub
        .associate("talk to npc_alice", &AssociationOptions::default())
        .unwrap();
    assert_eq!(by_id.seed_concepts, vec!["npc_alice"]);
    let by_tokens = hub
        .associate("alice courier", &AssociationOptions::default())
        .unwrap();
    assert_eq!(by_tokens.seed_concepts, vec!["npc_alice"]);
}

#[test]
fn read_only_lock_file_does_not_block_read_only_doctor() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.remember(RememberRequest::new("readable knowledge", "lore"))
        .unwrap();
    hub.close().unwrap();
    drop(hub);
    let lock = dir.path().join(".agfm.lock");
    let original_permissions = fs::metadata(&lock).unwrap().permissions();
    let mut permissions = original_permissions.clone();
    permissions.set_readonly(true);
    fs::set_permissions(&lock, permissions).unwrap();
    let report = ai_game_for_memory::diagnose_workspace(dir.path());
    fs::set_permissions(&lock, original_permissions).unwrap();
    assert!(
        report.healthy,
        "read-only doctor unexpected issues: {:?}",
        report.issues
    );
}
