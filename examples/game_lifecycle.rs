//! 重要度、强化与软归档：显式策略只归档，不删除玩家记忆。

use ai_game_for_memory::{LifecyclePolicy, MemoryError, MemoryHub, RememberRequest, SearchOptions};

fn main() -> Result<(), MemoryError> {
    let dir = tempfile::tempdir()?;
    let mut hub = MemoryHub::open(dir.path())?;
    for (id, text, importance, pinned) in [
        ("rumor", "The lantern rumor may be forgotten", 1u8, false),
        ("crown", "The ancient crown is the main quest", 5, false),
        ("promise", "A promise to a companion stays pinned", 1, true),
    ] {
        hub.remember(
            RememberRequest::new(text, "world_facts")
                .doc_id(id)
                .importance(importance)
                .pinned(pinned)
                .valid_from(0)
                .valid_until(100),
        )?;
    }

    // 每过 10 个游戏时间刻度，未强化的知识衰减 1 级；衰减到 1 级才软归档。
    let policy = LifecyclePolicy::new(10).archive_at_or_below(1);
    let report = hub.apply_memory_lifecycle(10, policy)?;
    println!(
        "归档知识 {:?}；跳过 pinned {} 条",
        report
            .archived_knowledge
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        report.skipped_pinned_knowledge
    );
    assert_eq!(report.archived_knowledge.len(), 1);
    assert!(hub.search("rumor", &SearchOptions::default())?.is_empty());
    assert_eq!(
        hub.search("rumor", &SearchOptions::default().include_archived(true))?[0].status,
        ai_game_for_memory::LifecycleStatus::Archived
    );

    // 再次被使用会强化并刷新锚点，已归档条目也可重新激活。
    let reinforced = hub.reinforce_knowledge("rumor", 10)?;
    assert!(reinforced.is_active());
    assert_eq!(reinforced.importance, 2);
    assert_eq!(reinforced.reinforcement_count, 1);
    assert!(!hub.search("rumor", &SearchOptions::default())?.is_empty());
    Ok(())
}
