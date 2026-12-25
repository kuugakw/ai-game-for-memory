use std::fs;

use ai_game_for_memory::{
    diagnose_workspace, AssociationOptions, ConceptRequest, Config, KnowledgeUpdate, KnowledgeView,
    LifecycleStatus, MemoryError, MemoryHub, RelationRequest, RememberRequest, RememberStatus,
};

fn approx(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn concepts_and_relations_persist_validate_and_cascade() {
    let dir = tempfile::tempdir().unwrap();
    let alice_created;
    {
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        let alice = hub
            .upsert_concept(
                ConceptRequest::new("alice", "Alice")
                    .alias("The Courier")
                    .alias("the courier")
                    .description("  A courier in the eastern kingdom  "),
            )
            .unwrap();
        alice_created = alice.created_at.clone();
        assert_eq!(alice.aliases.len(), 1, "规范同一别名只保留一个");
        assert_eq!(alice.aliases[0], "The Courier");
        assert_eq!(
            alice.description.as_deref(),
            Some("A courier in the eastern kingdom")
        );
        hub.upsert_concept(ConceptRequest::new("key", "Silver Key"))
            .unwrap();
        hub.upsert_concept(ConceptRequest::new("tower", "Eastern Tower"))
            .unwrap();
        let updated = hub
            .upsert_concept(
                ConceptRequest::new(" alice ", "Alice the Courier")
                    .alias("Ace")
                    .description("   "),
            )
            .unwrap();
        assert_eq!(updated.concept_id, "alice");
        assert_eq!(updated.name, "Alice the Courier");
        assert_eq!(updated.aliases, vec!["Ace"]);
        assert_eq!(updated.description, None);
        assert_eq!(updated.created_at, alice_created);
        assert_eq!(hub.list_concepts().len(), 3);

        let holds = hub
            .relate_concepts(
                RelationRequest::new("alice", "key", "holds")
                    .weight(0.9)
                    .note("  found in the tower  "),
            )
            .unwrap();
        assert!(holds.relation_id.starts_with("rel_"));
        assert_eq!(holds.note.as_deref(), Some("found in the tower"));
        let updated_relation = hub
            .relate_concepts(RelationRequest::new("alice", "key", "holds").weight(0.4))
            .unwrap();
        assert_eq!(updated_relation.relation_id, holds.relation_id);
        assert_eq!(updated_relation.weight, 0.4);
        assert_eq!(updated_relation.note, None);
        assert_eq!(updated_relation.created_at, holds.created_at);
        assert_eq!(hub.list_relations().len(), 1);
        let unlocks = hub
            .relate_concepts(RelationRequest::new("key", "tower", "unlocks").weight(0.8))
            .unwrap();

        for (request, expected_not_found) in [
            (RelationRequest::new("missing", "key", "holds"), true),
            (RelationRequest::new("alice", "missing", "holds"), true),
            (RelationRequest::new("alice", "alice", "knows"), false),
        ] {
            let error = hub.relate_concepts(request).unwrap_err();
            if expected_not_found {
                assert!(matches!(error, MemoryError::NotFound(_)), "{error:?}");
            } else {
                assert!(matches!(error, MemoryError::InvalidInput(_)), "{error:?}");
            }
        }
        for invalid in [
            RelationRequest::new("alice", "key", " "),
            RelationRequest::new("alice", "key", "holds").weight(0.0),
            RelationRequest::new("alice", "key", "holds").weight(f64::NAN),
            RelationRequest::new("alice", "key", "holds").weight(1.01),
        ] {
            assert!(matches!(
                hub.relate_concepts(invalid),
                Err(MemoryError::InvalidInput(_))
            ));
        }
        assert!(matches!(
            hub.upsert_concept(ConceptRequest::new(" ", "No Id")),
            Err(MemoryError::InvalidInput(_))
        ));
        assert!(matches!(
            hub.upsert_concept(ConceptRequest::new("empty_name", " ")),
            Err(MemoryError::InvalidInput(_))
        ));
        assert_eq!(hub.list_relations().len(), 2);
        assert!(!hub.unrelate("rel_missing").unwrap());

        // 知识卡片引用概念；元数据更新可替换 / 清空引用，搜索命中带回概念。
        let doc = hub
            .remember(
                RememberRequest::new("Alice holds the silver key", "lore")
                    .doc_id("alice_key")
                    .concept("alice")
                    .concept("key")
                    .concept("alice"),
            )
            .unwrap()
            .doc
            .unwrap();
        assert_eq!(doc.concepts, vec!["alice", "key"]);
        let hit = hub.search("Alice silver", &Default::default()).unwrap();
        assert_eq!(hit[0].concepts, vec!["alice", "key"]);
        let replaced = hub
            .update_knowledge_metadata("alice_key", KnowledgeUpdate::new().concepts(["key"]))
            .unwrap();
        assert_eq!(replaced.concepts, vec!["key"]);
        let cleared = hub
            .update_knowledge_metadata("alice_key", KnowledgeUpdate::new().clear_concepts())
            .unwrap();
        assert!(cleared.concepts.is_empty());
        let restored = hub
            .update_knowledge_metadata(
                "alice_key",
                KnowledgeUpdate::new().concepts(["alice", "key"]),
            )
            .unwrap();
        assert_eq!(restored.concepts, vec!["alice", "key"]);
        assert!(hub.doctor().unwrap().healthy);

        assert!(hub.remove_concept("alice").unwrap());
        assert!(!hub.remove_concept("alice").unwrap());
        assert!(hub.get_concept("alice").is_none());
        let relations = hub.list_relations();
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].relation_id, unlocks.relation_id);
        assert!(
            hub.get_knowledge("alice_key").is_some(),
            "概念删除不改写知识正文"
        );
        hub.close().unwrap();
    }
    let mut reopened = MemoryHub::open(dir.path()).unwrap();
    assert!(reopened.get_concept("alice").is_none());
    assert_eq!(reopened.get_concept("key").unwrap().name, "Silver Key");
    assert_eq!(reopened.list_relations().len(), 1);
    assert_eq!(
        reopened.get_knowledge("alice_key").unwrap().concepts,
        vec!["alice", "key"],
        "被删概念的字符串引用仍保留，但不再可达"
    );
    let cleared = reopened.clear_all().unwrap();
    assert!(cleared >= 2);
    assert!(reopened.list_concepts().is_empty());
    assert!(reopened.list_relations().is_empty());
    assert!(dir.path().join("relations").is_dir());
}

#[test]
fn multi_hop_association_is_bounded_explainable_and_filters_knowledge() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub =
        MemoryHub::with_config(Config::new(dir.path()).with_conflict_threshold(0.0)).unwrap();
    for request in [
        ConceptRequest::new("alice", "Alice").alias("the courier"),
        ConceptRequest::new("key", "Silver Key").alias("silver key"),
        ConceptRequest::new("tower", "Eastern Tower"),
        ConceptRequest::new("bishop", "Bishop"),
    ] {
        hub.upsert_concept(request).unwrap();
    }
    for request in [
        RelationRequest::new("alice", "key", "holds").weight(0.9),
        RelationRequest::new("key", "tower", "unlocks").weight(0.8),
        RelationRequest::new("bishop", "tower", "guards").weight(0.9),
    ] {
        hub.relate_concepts(request).unwrap();
    }
    for (id, text, concepts) in [
        ("plan", "Alice keeps the silver key", vec!["alice", "key"]),
        (
            "door",
            "The eastern tower door needs a key",
            vec!["key", "tower"],
        ),
        ("banners", "Blue banners hang from the tower", vec!["tower"]),
        ("diary", "The bishop keeps a private diary", vec!["bishop"]),
        ("secret_plan", "A hidden plan in the vault", vec!["key"]),
    ] {
        let mut request = RememberRequest::new(text, "lore").doc_id(id);
        if id == "secret_plan" {
            request = request.scope("save:secret");
        }
        hub.remember(request.concepts(concepts)).unwrap();
    }
    let archived = hub
        .remember(
            RememberRequest::new("An old key rumor", "lore")
                .doc_id("archived_key")
                .importance(1)
                .valid_from(0)
                .concept("key"),
        )
        .unwrap();
    assert_eq!(archived.status, RememberStatus::Created);
    let expired = hub
        .remember(
            RememberRequest::new("An expired key warning", "lore")
                .doc_id("expired_key")
                .valid_from(0)
                .valid_until(9)
                .concept("key"),
        )
        .unwrap();
    assert_eq!(expired.status, RememberStatus::Created);
    let archived_doc = hub
        .update_knowledge_metadata("archived_key", KnowledgeUpdate::new().archive())
        .unwrap();
    assert_eq!(archived_doc.status, LifecycleStatus::Archived);

    let options = AssociationOptions::new().as_of(10).top_k(10);
    let result = hub.associate("who is the courier", &options).unwrap();
    assert_eq!(result.query, "who is the courier");
    assert_eq!(result.seed_concepts, vec!["alice"]);
    let concept_ids: Vec<&str> = result
        .concepts
        .iter()
        .map(|hit| hit.concept.concept_id.as_str())
        .collect();
    assert_eq!(concept_ids, vec!["alice", "key", "tower"]);
    approx(result.concepts[0].score, 0.9);
    approx(result.concepts[1].score, 0.405);
    approx(result.concepts[2].score, 0.162);
    assert_eq!(result.concepts[0].hops, 0);
    assert_eq!(result.concepts[0].path, vec!["alice"]);
    assert_eq!(result.concepts[1].hops, 1);
    assert_eq!(result.concepts[1].path, vec!["alice", "key"]);
    assert_eq!(result.concepts[2].hops, 2);
    assert_eq!(result.concepts[2].path, vec!["alice", "key", "tower"]);
    let knowledge_ids: Vec<&str> = result
        .knowledge
        .iter()
        .map(|item| item.doc.doc_id.as_str())
        .collect();
    assert_eq!(
        knowledge_ids,
        vec!["plan", "door", "secret_plan", "banners"],
        "expired / archived / 未到达 bishop 的知识应被排除"
    );
    approx(result.knowledge[0].score, 0.9);
    assert_eq!(result.knowledge[0].matched_concepts, vec!["alice", "key"]);
    approx(result.knowledge[1].score, 0.405);
    assert_eq!(result.knowledge[1].matched_concepts, vec!["key", "tower"]);
    approx(result.knowledge[2].score, 0.405);
    assert_eq!(result.knowledge[2].matched_concepts, vec!["key"]);
    approx(result.knowledge[3].score, 0.162);

    let one_hop = hub
        .associate("courier", &options.clone().max_hops(1))
        .unwrap();
    assert!(!one_hop
        .knowledge
        .iter()
        .any(|item| item.doc.doc_id == "banners"));
    assert_eq!(one_hop.concepts.len(), 2);

    let only_unlocks = hub
        .associate("courier", &options.clone().relation_kind("unlocks"))
        .unwrap();
    assert_eq!(only_unlocks.seed_concepts, vec!["alice"]);
    assert_eq!(
        only_unlocks
            .concepts
            .iter()
            .map(|hit| hit.concept.concept_id.as_str())
            .collect::<Vec<_>>(),
        vec!["alice"]
    );
    assert_eq!(
        only_unlocks
            .knowledge
            .iter()
            .map(|item| item.doc.doc_id.as_str())
            .collect::<Vec<_>>(),
        vec!["plan"]
    );

    let high_score = hub
        .associate("courier", &options.clone().min_score(0.3))
        .unwrap();
    assert_eq!(
        high_score
            .concepts
            .iter()
            .map(|hit| hit.concept.concept_id.as_str())
            .collect::<Vec<_>>(),
        vec!["alice", "key"]
    );
    assert!(high_score
        .knowledge
        .iter()
        .all(|item| item.doc.doc_id != "banners"));

    // 显式种子 + 过滤 guards，反向从 tower 到达 bishop。
    let reverse = hub
        .associate(
            "",
            &AssociationOptions::new()
                .seed("tower")
                .relation_kind("guards")
                .max_hops(1)
                .as_of(10),
        )
        .unwrap();
    assert_eq!(reverse.seed_concepts, vec!["tower"]);
    assert_eq!(
        reverse
            .concepts
            .iter()
            .map(|hit| hit.concept.concept_id.as_str())
            .collect::<Vec<_>>(),
        vec!["tower", "bishop"]
    );
    approx(reverse.concepts[1].score, 0.45);
    assert_eq!(reverse.concepts[1].path, vec!["tower", "bishop"]);
    assert_eq!(
        reverse
            .knowledge
            .iter()
            .map(|item| item.doc.doc_id.as_str())
            .collect::<Vec<_>>(),
        vec!["banners", "door", "diary"]
    );

    let world_view = KnowledgeView::new().scope("world").facts();
    let scoped = hub
        .associate("courier", &options.clone().view(world_view))
        .unwrap();
    assert!(scoped
        .knowledge
        .iter()
        .all(|item| item.doc.doc_id != "secret_plan"));
    assert!(scoped
        .knowledge
        .iter()
        .any(|item| item.doc.doc_id == "plan"));

    let with_archived = hub
        .associate("courier", &options.clone().include_archived(true))
        .unwrap();
    assert!(with_archived
        .knowledge
        .iter()
        .any(|item| item.doc.doc_id == "archived_key"));
    assert!(with_archived
        .knowledge
        .iter()
        .all(|item| item.doc.doc_id != "expired_key"));

    let limited = hub.associate("courier", &options.clone().top_k(1)).unwrap();
    assert_eq!(limited.knowledge.len(), 1);
    assert_eq!(limited.knowledge[0].doc.doc_id, "plan");
    assert_eq!(hub.associate("", &options).unwrap().seed_concepts.len(), 0);

    for invalid in [
        AssociationOptions::new().max_hops(0),
        AssociationOptions::new().max_hops(9),
        AssociationOptions::new().top_k(0),
        AssociationOptions::new().hop_decay(0.0),
        AssociationOptions::new().hop_decay(1.1),
        AssociationOptions::new().min_score(1.1),
        AssociationOptions::new().relation_kind(" "),
        AssociationOptions::new().seed(" "),
    ] {
        assert!(matches!(
            hub.associate("anything", &invalid),
            Err(MemoryError::InvalidInput(_))
        ));
    }
    assert!(matches!(
        hub.associate("", &AssociationOptions::new().seed("missing")),
        Err(MemoryError::NotFound(_))
    ));
}

#[test]
fn corrupt_graph_is_reported_by_doctor_and_blocks_typed_load() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        hub.upsert_concept(ConceptRequest::new("alice", "Alice"))
            .unwrap();
        hub.upsert_concept(ConceptRequest::new("key", "Key"))
            .unwrap();
        hub.relate_concepts(RelationRequest::new("alice", "key", "holds"))
            .unwrap();
        assert!(hub.doctor().unwrap().healthy);
        hub.close().unwrap();
    }
    fs::write(dir.path().join("relations").join("graph.json"), b"{broken").unwrap();
    let report = diagnose_workspace(dir.path());
    assert!(!report.healthy);
    assert!(report.issues.iter().any(|issue| issue.layer == "relations"));
    assert!(matches!(
        MemoryHub::open(dir.path()),
        Err(MemoryError::Corrupt(_))
    ));
}

#[test]
fn graph_entry_keys_must_match_embedded_and_derived_ids() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        hub.upsert_concept(ConceptRequest::new("alice", "Alice"))
            .unwrap();
        hub.upsert_concept(ConceptRequest::new("key", "Key"))
            .unwrap();
        hub.relate_concepts(RelationRequest::new("alice", "key", "holds"))
            .unwrap();
        hub.close().unwrap();
    }
    let path = dir.path().join("relations").join("graph.json");
    let original = fs::read_to_string(&path).unwrap();

    // JSON map key 必须等于内嵌 concept_id，否则列表展示 actual、按 actual
    // 查询 / 删除却找不到，还可能再插入一份同内嵌 ID 的节点。
    let mut graph: serde_json::Value = serde_json::from_str(&original).unwrap();
    let concepts = graph["concepts"].as_object_mut().unwrap();
    let alice = concepts.remove("alice").unwrap();
    concepts.insert("alias".into(), alice);
    fs::write(&path, serde_json::to_vec_pretty(&graph).unwrap()).unwrap();
    let report = diagnose_workspace(dir.path());
    assert!(!report.healthy);
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.layer == "relations" && issue.message.contains("知识概念")));
    assert!(matches!(
        MemoryHub::open(dir.path()),
        Err(MemoryError::Corrupt(_))
    ));

    // map key 等于内嵌 relation_id 但仍不是 (from, kind, to) 的派生结果，
    // 同样会让历史 / 删除 API 与列表显示不一致。
    fs::write(&path, original.as_bytes()).unwrap();
    let mut graph: serde_json::Value = serde_json::from_str(&original).unwrap();
    let relations = graph["relations"].as_object_mut().unwrap();
    let original_id = relations.keys().next().unwrap().clone();
    let mut relation = relations.remove(&original_id).unwrap();
    relation["relation_id"] = "rel_tampered".into();
    relations.insert("rel_tampered".into(), relation);
    fs::write(&path, serde_json::to_vec_pretty(&graph).unwrap()).unwrap();
    let report = diagnose_workspace(dir.path());
    assert!(!report.healthy);
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.layer == "relations" && issue.message.contains("派生 ID")));
    assert!(matches!(
        MemoryHub::open(dir.path()),
        Err(MemoryError::Corrupt(_))
    ));
}
