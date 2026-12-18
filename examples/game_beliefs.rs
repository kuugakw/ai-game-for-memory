//! 作用域与角色信念的最小示例：世界真相和 NPC 的误信可以同时存在。

use ai_game_for_memory::{KnowledgeView, MemoryError, MemoryHub, RememberRequest, SearchOptions};

fn main() -> Result<(), MemoryError> {
    let dir = tempfile::tempdir()?;
    let mut hub = MemoryHub::open(dir.path())?;
    let truth = "仓库钥匙藏在东塔";
    let scope = "save:slot-1";

    let world = hub
        .remember(RememberRequest::new(truth, "lore"))
        .unwrap()
        .doc
        .expect("新建知识应返回文档");
    let alice = hub
        .remember(
            RememberRequest::new(truth, "lore")
                .scope(scope)
                .holder("alice"),
        )
        .unwrap()
        .doc
        .expect("Alice 的信念应独立保存");
    let bob = hub
        .remember(
            RememberRequest::new("仓库钥匙藏在西塔", "lore")
                .scope(scope)
                .holder("bob"),
        )
        .unwrap()
        .doc
        .expect("Bob 的误信应独立保存");
    assert_ne!(world.doc_id, alice.doc_id);
    assert_ne!(alice.doc_id, bob.doc_id);

    // Alice 可见：世界事实 + Alice 自己的信念；不应读到 Bob 的误信。
    let alice_view = KnowledgeView::new()
        .scopes(["world", scope])
        .facts()
        .holder("alice");
    let hits = hub.search(
        "仓库钥匙",
        &SearchOptions::default().top_k(10).view(alice_view.clone()),
    )?;
    let ids: Vec<&str> = hits.iter().map(|hit| hit.doc_id.as_str()).collect();
    assert!(ids.contains(&world.doc_id.as_str()));
    assert!(ids.contains(&alice.doc_id.as_str()));
    assert!(!ids.contains(&bob.doc_id.as_str()));

    for hit in &hits {
        println!(
            "[{} / {} / {}] {}",
            hit.category,
            hit.scope,
            hit.holder.as_deref().unwrap_or("事实"),
            hit.text
        );
    }
    println!(
        "Alice 视角可读 {} 条；Bob 的私有信念不在其中。",
        hub.list_knowledge_in_view(Some("lore"), &alice_view)?.len()
    );
    Ok(())
}
