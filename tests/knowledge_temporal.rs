use std::fs;

use ai_game_for_memory::{
    util, KnowledgeUpdate, KnowledgeView, MemoryError, MemoryHub, RememberRequest, RememberStatus,
    SearchOptions,
};

fn hit_ids(hits: &[ai_game_for_memory::SearchHit]) -> Vec<&str> {
    let mut ids: Vec<&str> = hits.iter().map(|hit| hit.doc_id.as_str()).collect();
    ids.sort_unstable();
    ids
}

fn doc_ids(docs: &[ai_game_for_memory::KnowledgeDoc]) -> Vec<&str> {
    let mut ids: Vec<&str> = docs.iter().map(|doc| doc.doc_id.as_str()).collect();
    ids.sort_unstable();
    ids
}

fn search_at(
    hub: &MemoryHub,
    query: &str,
    as_of: Option<i64>,
) -> Vec<ai_game_for_memory::SearchHit> {
    let mut options = SearchOptions::default().top_k(20);
    if let Some(as_of) = as_of {
        options = options.as_of(as_of);
    }
    hub.search(query, &options).unwrap()
}

#[test]
fn validity_is_closed_inclusive_and_as_of_selects_only_active_knowledge() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let always = hub
        .remember(RememberRequest::new("The crown is in the vault", "lore"))
        .unwrap()
        .doc
        .unwrap();
    let old = hub
        .remember(
            RememberRequest::new("The bridge is intact", "state")
                .doc_id("bridge_old")
                .valid_from(0)
                .valid_until(10),
        )
        .unwrap();
    assert_eq!(old.status, RememberStatus::Created);
    let old = old.doc.unwrap();
    let new = hub
        .remember(
            RememberRequest::new("The bridge is intact", "state")
                .doc_id("bridge_new")
                .valid_from(11)
                .valid_until(20),
        )
        .unwrap();
    assert_eq!(
        new.status,
        RememberStatus::Created,
        "同一正文的不同有效期是不同时间槽，不应被判为重复"
    );
    let new = new.doc.unwrap();
    assert_ne!(old.doc_id, new.doc_id);

    assert!(old.is_valid_at(0) && old.is_valid_at(10));
    assert!(!old.is_valid_at(-1) && !old.is_valid_at(11));
    assert!(new.is_valid_at(11) && new.is_valid_at(20));
    assert!(!new.is_valid_at(10) && !new.is_valid_at(21));
    for (at, expected) in [
        (-1, Vec::new()),
        (0, vec!["bridge_old"]),
        (10, vec!["bridge_old"]),
        (11, vec!["bridge_new"]),
        (20, vec!["bridge_new"]),
        (21, Vec::new()),
    ] {
        let hits = search_at(&hub, "bridge intact", Some(at));
        assert_eq!(hit_ids(&hits), expected, "as_of={at}");
        let listed = hub
            .list_knowledge_in_view_at(Some("state"), &KnowledgeView::new(), at)
            .unwrap();
        assert_eq!(doc_ids(&listed), expected, "list as_of={at}");
    }
    let old_hit = search_at(&hub, "bridge intact", Some(5))
        .into_iter()
        .find(|hit| hit.doc_id == "bridge_old")
        .unwrap();
    assert_eq!(old_hit.valid_from, Some(0));
    assert_eq!(old_hit.valid_until, Some(10));
    let new_hit = search_at(&hub, "bridge intact", Some(15))
        .into_iter()
        .find(|hit| hit.doc_id == "bridge_new")
        .unwrap();
    assert_eq!(new_hit.valid_from, Some(11));
    assert_eq!(new_hit.valid_until, Some(20));

    assert_eq!(
        hit_ids(&search_at(&hub, "bridge intact", None)),
        vec!["bridge_new", "bridge_old"],
        "不设置 as_of 时保留全部历史 / 未来文档"
    );
    assert!(hit_ids(&search_at(&hub, "bridge intact", Some(i64::MIN))).is_empty());
    assert_eq!(
        hit_ids(&search_at(&hub, "crown vault", Some(-999))),
        vec![always.doc_id.as_str()],
        "没有有效期端点的旧语义文档在所有时间可见"
    );

    let before = hub.knowledge_stats();
    let error = hub
        .remember(
            RememberRequest::new("invalid reversed range", "state")
                .valid_from(20)
                .valid_until(10),
        )
        .unwrap_err();
    assert!(matches!(error, MemoryError::InvalidInput(_)));
    assert_eq!(hub.knowledge_stats(), before);
    hub.close().unwrap();
    drop(hub);

    // 旧格式缺字段 = 无界有效期；新字段也不破坏 JSON 读取。
    let always_path = dir
        .path()
        .join("knowledge")
        .join(format!("{}.json", util::hashed_stem(&always.doc_id, "doc")));
    let mut legacy: serde_json::Value =
        serde_json::from_slice(&fs::read(&always_path).unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("valid_from");
    legacy.as_object_mut().unwrap().remove("valid_until");
    fs::write(&always_path, serde_json::to_vec(&legacy).unwrap()).unwrap();

    let reopened = MemoryHub::open(dir.path()).unwrap();
    let loaded = reopened.get_knowledge(&always.doc_id).unwrap();
    assert_eq!(loaded.valid_from, None);
    assert_eq!(loaded.valid_until, None);
    assert!(loaded.is_valid_at(i64::MIN) && loaded.is_valid_at(i64::MAX));
    assert_eq!(
        reopened.get_knowledge("bridge_old").unwrap().valid_until,
        Some(10)
    );
    assert_eq!(
        hit_ids(&search_at(&reopened, "bridge", Some(15))),
        vec!["bridge_new"]
    );
}

#[test]
fn validity_overlap_controls_similarity_and_metadata_slots() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let east = hub
        .remember(
            RememberRequest::new("The key is in the east tower", "lore")
                .doc_id("east")
                .valid_from(0)
                .valid_until(10),
        )
        .unwrap();
    assert_eq!(east.status, RememberStatus::Created);
    let west = hub
        .remember(
            RememberRequest::new("The key is in the west tower", "lore")
                .doc_id("west")
                .valid_from(11)
                .valid_until(20),
        )
        .unwrap();
    assert_eq!(
        west.status,
        RememberStatus::Created,
        "有效期不相交的相似事实不应互撞"
    );
    let south = hub
        .remember(
            RememberRequest::new("The key is in the south tower", "lore")
                .doc_id("south")
                .valid_from(5)
                .valid_until(15),
        )
        .unwrap();
    assert_eq!(south.status, RememberStatus::NeedsConfirmation);
    assert!(hub.get_knowledge("south").is_none());
    assert_eq!(
        hit_ids(&search_at(&hub, "key tower", Some(7))),
        vec!["east"]
    );
    assert_eq!(
        hit_ids(&search_at(&hub, "key tower", Some(12))),
        vec!["west"]
    );
    let same_slot = hub
        .remember(
            RememberRequest::new("The key is in the east tower", "lore")
                .doc_id("east_again")
                .valid_from(0)
                .valid_until(10),
        )
        .unwrap();
    assert_eq!(same_slot.status, RememberStatus::Unchanged);
    assert_eq!(same_slot.doc.unwrap().doc_id, "east");

    let moon_a = hub
        .remember(
            RememberRequest::new("The moon is silver", "sky")
                .doc_id("moon_a")
                .valid_from(0)
                .valid_until(10),
        )
        .unwrap()
        .doc
        .unwrap();
    let moon_b = hub
        .remember(
            RememberRequest::new("The moon is silver", "sky")
                .doc_id("moon_b")
                .valid_from(11)
                .valid_until(20),
        )
        .unwrap()
        .doc
        .unwrap();
    assert_eq!(moon_b.revision, 1);
    let error = hub
        .update_knowledge_metadata(
            "moon_b",
            KnowledgeUpdate::new().valid_from(0).valid_until(10),
        )
        .unwrap_err();
    assert!(matches!(error, MemoryError::InvalidInput(_)));
    assert_eq!(hub.get_knowledge("moon_b"), Some(&moon_b));

    let moved = hub
        .update_knowledge_metadata("moon_b", KnowledgeUpdate::new().valid_from(5))
        .unwrap();
    assert_eq!(moved.valid_from, Some(5));
    assert_eq!(moved.valid_until, Some(20));
    assert_eq!(moved.revision, 2);
    let unbounded = hub
        .update_knowledge_metadata(
            "moon_b",
            KnowledgeUpdate::new()
                .clear_valid_from()
                .clear_valid_until(),
        )
        .unwrap();
    assert_eq!(unbounded.valid_from, None);
    assert_eq!(unbounded.valid_until, None);
    assert_eq!(unbounded.revision, 3);
    let error = hub
        .update_knowledge_metadata(
            "moon_a",
            KnowledgeUpdate::new()
                .clear_valid_from()
                .clear_valid_until(),
        )
        .unwrap_err();
    assert!(matches!(error, MemoryError::InvalidInput(_)));
    assert_eq!(
        hub.get_knowledge("moon_a"),
        Some(&moon_a),
        "目标时间槽已有同文时，清端点移入也必须失败且不改内存"
    );
    let error = hub
        .update_knowledge_metadata("moon_a", KnowledgeUpdate::new().valid_from(99))
        .unwrap_err();
    assert!(matches!(error, MemoryError::InvalidInput(_)));
    assert_eq!(hub.get_knowledge("moon_a"), Some(&moon_a));

    let d = hub
        .remember(
            RememberRequest::new("Alpha original", "slot")
                .doc_id("d")
                .valid_from(0)
                .valid_until(10),
        )
        .unwrap()
        .doc
        .unwrap();
    hub.remember(
        RememberRequest::new("Beta replacement", "slot")
            .doc_id("e")
            .valid_from(11)
            .valid_until(20),
    )
    .unwrap();
    let error = hub
        .remember(
            RememberRequest::new("Beta replacement", "slot")
                .doc_id("d")
                .valid_from(11)
                .valid_until(20)
                .confirm(true),
        )
        .unwrap_err();
    assert!(matches!(error, MemoryError::InvalidInput(_)));
    assert_eq!(hub.get_knowledge("d"), Some(&d));
    let moved = hub
        .remember(
            RememberRequest::new("Beta replacement", "slot")
                .doc_id("d")
                .valid_from(21)
                .valid_until(30)
                .confirm(true),
        )
        .unwrap();
    assert_eq!(moved.status, RememberStatus::Updated);
    assert_eq!(moved.doc.as_ref().unwrap().valid_from, Some(21));
    assert_eq!(moved.doc.as_ref().unwrap().revision, 2);
    assert_eq!(
        hit_ids(&search_at(&hub, "replacement", Some(25))),
        vec!["d"]
    );
}
