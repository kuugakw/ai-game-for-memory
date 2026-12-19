//! 概念关系图：Alice 持有银钥匙，银钥匙能打开东塔，于是“信使”能联想到东塔的知识。

use ai_game_for_memory::{
    AssociationOptions, ConceptRequest, MemoryError, MemoryHub, RelationRequest, RememberRequest,
};

fn main() -> Result<(), MemoryError> {
    let dir = tempfile::tempdir()?;
    let mut hub = MemoryHub::open(dir.path())?;
    for concept in [
        ConceptRequest::new("alice", "Alice").alias("the courier"),
        ConceptRequest::new("silver_key", "Silver Key").alias("silver key"),
        ConceptRequest::new("east_tower", "Eastern Tower"),
    ] {
        hub.upsert_concept(concept)?;
    }
    hub.relate_concepts(RelationRequest::new("alice", "silver_key", "holds").weight(0.9))?;
    hub.relate_concepts(RelationRequest::new("silver_key", "east_tower", "unlocks").weight(0.8))?;
    hub.remember(
        RememberRequest::new("Alice keeps the silver key for the eastern tower", "lore")
            .doc_id("plan")
            .concept("alice")
            .concept("silver_key"),
    )?;
    hub.remember(
        RememberRequest::new("Blue banners hang from the eastern tower", "lore")
            .doc_id("banners")
            .concept("east_tower"),
    )?;

    let result = hub.associate(
        "who is the courier?",
        &AssociationOptions::new().max_hops(2).top_k(10).as_of(10),
    )?;
    assert_eq!(result.seed_concepts, vec!["alice"]);
    println!("种子：{:?}", result.seed_concepts);
    for hit in &result.concepts {
        println!(
            "概念 {}  score={:.4}  hops={}  path={}",
            hit.concept.concept_id,
            hit.score,
            hit.hops,
            hit.path.join(" -> ")
        );
    }
    for item in &result.knowledge {
        println!(
            "关联知识 {}  score={:.4}  matched={:?}  {}",
            item.doc.doc_id, item.score, item.matched_concepts, item.doc.text
        );
    }
    assert!(result
        .knowledge
        .iter()
        .any(|item| item.doc.doc_id == "banners"));
    Ok(())
}
