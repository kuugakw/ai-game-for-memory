use ai_game_for_memory::{
    Config, KnowledgeUpdate, KnowledgeView, MemoryError, MemoryHub, RememberRequest,
    RememberStatus, SearchOptions,
};

const ALICE_SCOPE: &str = "save:slot-1";

fn hit_ids(hits: &[ai_game_for_memory::SearchHit]) -> Vec<&str> {
    let mut ids: Vec<&str> = hits.iter().map(|hit| hit.doc_id.as_str()).collect();
    ids.sort_unstable();
    ids
}

#[test]
fn legacy_world_documents_load_and_scoped_beliefs_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let document_path;
    let legacy_id;
    {
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        let legacy = hub
            .remember(RememberRequest::new(
                "The key is hidden in the east tower.",
                "lore",
            ))
            .unwrap()
            .doc
            .unwrap();
        assert_eq!(legacy.scope, "world");
        assert_eq!(legacy.holder, None);
        assert!(!legacy.is_belief());
        legacy_id = legacy.doc_id.clone();
        document_path = hub.workspace().join("knowledge").join(format!(
            "{}.json",
            ai_game_for_memory::util::hashed_stem(&legacy.doc_id, "doc")
        ));
        hub.close().unwrap();
    }

    // 模拟 0.1.2 写出的旧卡片：没有 scope / holder 两个字段。
    let mut old_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&document_path).unwrap()).unwrap();
    old_json.as_object_mut().unwrap().remove("scope");
    old_json.as_object_mut().unwrap().remove("holder");
    std::fs::write(&document_path, serde_json::to_vec(&old_json).unwrap()).unwrap();

    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let legacy = hub.get_knowledge(&legacy_id).unwrap();
    assert_eq!(legacy.scope, "world");
    assert_eq!(legacy.holder, None);
    assert_eq!(
        hub.search("east tower", &SearchOptions::default())
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        hub.remember(RememberRequest::new(
            "The key is hidden in the east tower.",
            "lore"
        ))
        .unwrap()
        .status,
        RememberStatus::Unchanged,
        "旧 world 事实升级后仍应参与旧视角的去重"
    );

    let belief = hub
        .remember(
            RememberRequest::new("The key is hidden in the east tower.", "lore")
                .scope(ALICE_SCOPE)
                .holder("Alice"),
        )
        .unwrap();
    assert_eq!(belief.status, RememberStatus::Created);
    let belief = belief.doc.unwrap();
    assert_ne!(belief.doc_id, legacy_id);
    assert_eq!(belief.scope, ALICE_SCOPE);
    assert_eq!(belief.holder.as_deref(), Some("Alice"));
    assert!(belief.is_belief());

    let hits = hub
        .search(
            "east tower",
            &SearchOptions::default().view(
                KnowledgeView::new()
                    .scopes(["world", ALICE_SCOPE])
                    .facts()
                    .holder("ALICE"),
            ),
        )
        .unwrap();
    let mut expected = vec![belief.doc_id.as_str(), legacy_id.as_str()];
    expected.sort_unstable();
    assert_eq!(hit_ids(&hits), expected);
    let belief_hit = hits.iter().find(|hit| hit.doc_id == belief.doc_id).unwrap();
    assert_eq!(belief_hit.scope, ALICE_SCOPE);
    assert_eq!(belief_hit.holder.as_deref(), Some("Alice"));
    let legacy_hit = hits.iter().find(|hit| hit.doc_id == legacy_id).unwrap();
    assert_eq!(legacy_hit.scope, "world");
    assert_eq!(legacy_hit.holder, None);
    hub.close().unwrap();
    drop(hub);

    let reopened = MemoryHub::open(dir.path()).unwrap();
    let stored = reopened.get_knowledge(&belief.doc_id).unwrap();
    assert_eq!(stored.scope, ALICE_SCOPE);
    assert_eq!(stored.holder.as_deref(), Some("Alice"));
    assert_eq!(reopened.get_knowledge(&legacy_id).unwrap().scope, "world");
}

#[test]
fn facts_and_each_holders_beliefs_are_separate_conflict_domains() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let world = hub
        .remember(RememberRequest::new(
            "The key is hidden in the east tower.",
            "lore",
        ))
        .unwrap()
        .doc
        .unwrap();
    let alice = hub
        .remember(
            RememberRequest::new("The key is hidden in the east tower.", "lore")
                .scope(ALICE_SCOPE)
                .holder("Alice"),
        )
        .unwrap()
        .doc
        .unwrap();
    assert!(
        hub.remember(
            RememberRequest::new("The key is hidden in the west tower.", "lore")
                .scope(ALICE_SCOPE)
                .holder("alice"),
        )
        .unwrap()
        .status
            == RememberStatus::NeedsConfirmation
    );

    let alice_wrong = hub
        .remember(
            RememberRequest::new("The key is hidden in the west tower.", "lore")
                .scope(ALICE_SCOPE)
                .holder("alice")
                .confirm(true),
        )
        .unwrap();
    assert_eq!(alice_wrong.status, RememberStatus::Updated);
    assert_eq!(alice_wrong.doc.as_ref().unwrap().doc_id, alice.doc_id);
    assert_eq!(alice_wrong.doc.as_ref().unwrap().revision, 2);
    assert_eq!(
        hub.get_knowledge(&world.doc_id).unwrap().text,
        "The key is hidden in the east tower.",
        "Alice 的误信更新不能改到客观事实"
    );

    // 不同持有者相信同一句错误命题，是各自的独立信念，不相似冲突也不去重。
    let bob = hub
        .remember(
            RememberRequest::new("The key is hidden in the west tower.", "lore")
                .scope(ALICE_SCOPE)
                .holder("Bob"),
        )
        .unwrap();
    assert_eq!(bob.status, RememberStatus::Created);
    let bob = bob.doc.unwrap();
    assert_ne!(bob.doc_id, alice.doc_id);

    let worlds_only =
        SearchOptions::default().view(KnowledgeView::new().scopes(["WORLD", ALICE_SCOPE]).facts());
    assert_eq!(
        hit_ids(&hub.search("key hidden tower", &worlds_only).unwrap()),
        vec![world.doc_id.as_str()]
    );
    let alice_view = SearchOptions::default().view(
        KnowledgeView::new()
            .scopes(["world", ALICE_SCOPE])
            .facts()
            .holder("alice"),
    );
    assert_eq!(
        hit_ids(&hub.search("key hidden tower", &alice_view).unwrap()),
        {
            let mut ids = vec![world.doc_id.as_str(), alice.doc_id.as_str()];
            ids.sort_unstable();
            ids
        }
    );
    let bob_only =
        SearchOptions::default().view(KnowledgeView::new().scopes([ALICE_SCOPE]).holder("BOB"));
    let bob_hits = hub.search("west tower", &bob_only).unwrap();
    assert_eq!(hit_ids(&bob_hits), vec![bob.doc_id.as_str()]);
    assert_eq!(bob_hits[0].holder.as_deref(), Some("Bob"));

    let alice_listed = hub
        .list_knowledge_in_view(
            Some("lore"),
            &KnowledgeView::new()
                .scopes(["world", ALICE_SCOPE])
                .facts()
                .holder("alice"),
        )
        .unwrap();
    let mut listed: Vec<&str> = alice_listed.iter().map(|doc| doc.doc_id.as_str()).collect();
    listed.sort_unstable();
    assert_eq!(
        listed,
        hit_ids(&hub.search("key hidden tower", &alice_view).unwrap())
    );
    assert!(!listed.contains(&bob.doc_id.as_str()));

    // 未设置视角保持旧行为：全局检索仍能看到所有卡片。
    let all = hub
        .search("key hidden tower", &SearchOptions::default())
        .unwrap();
    assert_eq!(all.len(), 3);
}

#[test]
fn zero_threshold_dedup_is_per_perspective_and_validation_is_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub =
        MemoryHub::with_config(Config::new(dir.path()).with_conflict_threshold(0.0)).unwrap();
    let alice = hub
        .remember(
            RememberRequest::new("The moon is silver", "sky")
                .scope(ALICE_SCOPE)
                .holder("Alice"),
        )
        .unwrap();
    assert_eq!(alice.status, RememberStatus::Created);
    let same = hub
        .remember(
            RememberRequest::new("the  MOON is silver", "sky")
                .scope(" SAVE:SLOT-1 ")
                .holder("alice"),
        )
        .unwrap();
    assert_eq!(same.status, RememberStatus::Unchanged);
    assert_eq!(same.doc.as_ref().unwrap().doc_id, alice.doc.unwrap().doc_id);
    assert_eq!(
        hub.remember(RememberRequest::new("The moon is silver", "sky"))
            .unwrap()
            .status,
        RememberStatus::Created
    );
    assert_eq!(
        hub.remember(
            RememberRequest::new("The moon is silver", "sky")
                .scope(ALICE_SCOPE)
                .holder("Bob")
        )
        .unwrap()
        .status,
        RememberStatus::Created
    );
    assert_eq!(hub.stats().unwrap().knowledge_docs, 3);

    for request in [
        RememberRequest::new("valid text", "sky").scope(" "),
        RememberRequest::new("valid text", "sky").holder(" "),
    ] {
        assert!(matches!(
            hub.remember(request),
            Err(MemoryError::InvalidInput(_))
        ));
    }
    assert_eq!(hub.stats().unwrap().knowledge_docs, 3);
    let invalid_views = [
        KnowledgeView::new().scope(" "),
        KnowledgeView::new().holder(" "),
    ];
    for view in invalid_views {
        assert!(matches!(
            hub.search("moon", &SearchOptions::default().view(view.clone())),
            Err(MemoryError::InvalidInput(_))
        ));
        assert!(matches!(
            hub.list_knowledge_in_view(None, &view),
            Err(MemoryError::InvalidInput(_))
        ));
    }
}

#[test]
fn explicit_overwrite_and_metadata_update_cannot_merge_duplicate_perspectives() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let a = hub
        .remember(RememberRequest::new("The moon is silver", "sky").doc_id("a"))
        .unwrap()
        .doc
        .unwrap();
    let b = hub
        .remember(RememberRequest::new("The sun is gold", "sky").doc_id("b"))
        .unwrap()
        .doc
        .unwrap();

    // 审计回归：显式 ID + confirm 不能绕过“目标视角内规范化同文唯一”。
    let err = hub
        .remember(
            RememberRequest::new("The sun is gold", "sky")
                .doc_id("a")
                .confirm(true),
        )
        .unwrap_err();
    assert!(matches!(err, MemoryError::InvalidInput(_)), "{err:?}");
    assert_eq!(hub.get_knowledge("a"), Some(&a));

    let scoped = hub
        .remember(
            RememberRequest::new("The moon is silver", "sky")
                .doc_id("scoped")
                .scope(ALICE_SCOPE),
        )
        .unwrap()
        .doc
        .unwrap();
    assert_eq!(scoped.scope, ALICE_SCOPE, "同文可存在于不同作用域");

    for update in [
        KnowledgeUpdate::new().scope("world"),
        KnowledgeUpdate::new().scope("  "),
        KnowledgeUpdate::new().holder(" "),
    ] {
        assert!(matches!(
            hub.update_knowledge_metadata("scoped", update),
            Err(MemoryError::InvalidInput(_))
        ));
        assert_eq!(hub.get_knowledge("scoped"), Some(&scoped));
    }

    let holder = hub
        .update_knowledge_metadata("scoped", KnowledgeUpdate::new().holder("Alice"))
        .unwrap();
    assert_eq!(holder.holder.as_deref(), Some("Alice"));
    assert_eq!(holder.revision, 2);
    let bob = hub
        .update_knowledge_metadata("scoped", KnowledgeUpdate::new().holder("Bob"))
        .unwrap();
    assert_eq!(bob.holder.as_deref(), Some("Bob"));
    assert_eq!(bob.revision, 3);
    let cleared = hub
        .update_knowledge_metadata("scoped", KnowledgeUpdate::new().clear_holder())
        .unwrap();
    assert_eq!(cleared.holder, None);
    assert_eq!(cleared.revision, 4);
    let noop = hub
        .update_knowledge_metadata("scoped", KnowledgeUpdate::new().clear_holder())
        .unwrap();
    assert_eq!(noop.revision, 4);
    let err = hub
        .update_knowledge_metadata("scoped", KnowledgeUpdate::new().scope(" world "))
        .unwrap_err();
    assert!(matches!(err, MemoryError::InvalidInput(_)), "{err:?}");
    assert_eq!(hub.get_knowledge("scoped").unwrap().scope, ALICE_SCOPE);

    // 同时改作用域、持有者、分类：按最终视角检查同文冲突。
    let moved = hub
        .update_knowledge_metadata(
            "b",
            KnowledgeUpdate::new()
                .scope(ALICE_SCOPE)
                .holder("Alice")
                .category("predictions"),
        )
        .unwrap();
    assert_eq!(moved.scope, ALICE_SCOPE);
    assert_eq!(moved.holder.as_deref(), Some("Alice"));
    assert_eq!(moved.category, "predictions");
    assert_eq!(moved.revision, 2);
    assert_eq!(
        hub.get_knowledge("b").unwrap().text,
        "The sun is gold",
        "更新视角不改正文"
    );
    assert_eq!(hub.get_knowledge("b").unwrap().doc_id, b.doc_id);

    // 显式 confirm 覆盖时，请求里的 scope / holder 是目标视角；不复用旧值。
    let draft = hub
        .remember(
            RememberRequest::new("Old draft", "drafts")
                .doc_id("draft")
                .scope("npc:alice")
                .holder("Alice"),
        )
        .unwrap();
    assert_eq!(draft.status, RememberStatus::Created);
    let overwritten = hub
        .remember(
            RememberRequest::new("A new objective fact", "sky")
                .doc_id("draft")
                .scope("world")
                .confirm(true),
        )
        .unwrap();
    assert_eq!(overwritten.status, RememberStatus::Updated);
    let doc = overwritten.doc.unwrap();
    assert_eq!(doc.scope, "world");
    assert_eq!(doc.holder, None);
    assert_eq!(doc.revision, 2);
    assert!(hub
        .search(
            "objective fact",
            &SearchOptions::default().view(KnowledgeView::new().scope("world").facts())
        )
        .unwrap()
        .iter()
        .any(|hit| hit.doc_id == "draft"));
}
