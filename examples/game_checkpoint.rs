//! 全量记忆存档与时间线分支：恢复知识、Episode、上下文等全部业务层，而不只是上下文。

use ai_game_for_memory::{
    EpisodeRequest, MemoryError, MemoryHub, MemoryRestoreOptions, RememberRequest,
};

fn main() -> Result<(), MemoryError> {
    let dir = tempfile::tempdir()?;
    let mut hub = MemoryHub::open(dir.path())?;
    let truth = hub
        .remember(RememberRequest::new("冰盾只能用火破除", "lore").doc_id("truth"))?
        .doc
        .expect("写入后应有知识文档");
    hub.record_episode(
        EpisodeRequest::new(100, "小队在首领门口发现冰霜符文")
            .episode_id("evt_frost_rune")
            .location("首领门口")
            .importance(5),
    )?;
    let checkpoint = hub.create_memory_checkpoint("before_boss", Some("首领战前完整记忆"))?;

    hub.remember(RememberRequest::new("队伍被陷阱击败", "world_facts").scope("timeline:lost"))?;
    hub.record_episode(
        EpisodeRequest::new(101, "小队团灭")
            .episode_id("evt_wipe")
            .location("首领房间"),
    )?;

    // 默认先自动保存“团灭后”的当前状态，再从 before_boss 开一个 what-if 分支。
    let report = hub.restore_memory_checkpoint(
        &checkpoint.checkpoint_id,
        MemoryRestoreOptions::new().branch("what-if"),
    )?;
    assert_eq!(report.branch, "what-if");
    assert!(report.safety_checkpoint.is_some());
    assert!(hub.get_knowledge(&truth.doc_id).is_some());
    assert!(hub.get_episode("evt_frost_rune").is_some());
    assert!(hub.get_episode("evt_wipe").is_none());
    assert!(hub.search("陷阱", &Default::default())?.is_empty());

    hub.remember(
        RememberRequest::new("这次先用水系法术熄灭火把，再偷袭", "lore")
            .scope("what-if")
            .doc_id("new_plan"),
    )?;
    let branch_checkpoint = hub.create_memory_checkpoint("what-if-plan", None)?;
    println!(
        "恢复成功：{}，what-if 新检查点 {}",
        report.checkpoint_id, branch_checkpoint.checkpoint_id
    );
    for branch in hub.list_memory_branches() {
        println!(
            "分支 {} {}：head={:?}",
            branch.name,
            if branch.active { "（当前）" } else { "" },
            branch.head_checkpoint_id
        );
    }
    assert_ne!(branch_checkpoint.branch, "main");
    Ok(())
}
