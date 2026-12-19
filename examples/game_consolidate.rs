//! 显式批量巩固：重要的承诺事件沉淀成带证据的知识，重复运行不重复创建。

use ai_game_for_memory::{ConsolidationPolicy, EpisodeRequest, MemoryError, MemoryHub};

fn main() -> Result<(), MemoryError> {
    let dir = tempfile::tempdir()?;
    let mut hub = MemoryHub::open(dir.path())?;
    hub.record_episode(
        EpisodeRequest::new(10, "Alice promised to return the silver key at sunset")
            .episode_id("ep_promise")
            .kind("promise")
            .importance(5)
            .tag("quest"),
    )?;
    hub.record_episode(
        EpisodeRequest::new(11, "The tavern keeper mentioned warm weather")
            .episode_id("ep_small_talk")
            .kind("dialogue")
            .importance(2),
    )?;

    let policy = ConsolidationPolicy::new("episode_summary")
        .min_importance(4)
        .episode_kind("promise")
        .max_items(10);
    let report = hub.consolidate_episodes(&policy)?;
    assert_eq!(report.created, 1);
    assert_eq!(report.skipped_by_policy, 1);
    let doc_id = report.items[0].doc_id.clone().unwrap();
    let doc = hub.get_knowledge(&doc_id).unwrap();
    assert_eq!(
        doc.text,
        "Alice promised to return the silver key at sunset"
    );
    assert_eq!(doc.category, "episode_summary");
    assert!(doc
        .evidence
        .iter()
        .any(|evidence| { evidence.kind == "episode" && evidence.reference == "ep_promise" }));
    println!(
        "新建知识 {doc_id}，证据来自 Episode ep_promise；低重要度/类型不匹配跳过 {} 条",
        report.skipped_by_policy
    );

    let repeat = hub.consolidate_episodes(&policy)?;
    assert_eq!(repeat.already_linked, 1);
    assert!(repeat.items.is_empty());
    let searched = hub.search("silver key sunset", &Default::default())?;
    assert_eq!(searched[0].doc_id, doc_id);
    assert!(!searched[0].verified, "默认不把模型记录直接当已确认事实");
    Ok(())
}
