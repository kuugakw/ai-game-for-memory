//! 知识的游戏内有效期与历史查询：同一世界命题可以随剧情时间变化。

use ai_game_for_memory::{MemoryError, MemoryHub, RememberRequest, SearchOptions};

fn main() -> Result<(), MemoryError> {
    let dir = tempfile::tempdir()?;
    let mut hub = MemoryHub::open(dir.path())?;
    hub.remember(
        RememberRequest::new("The east gate is open", "world_facts")
            .doc_id("gate_open")
            .valid_from(0)
            .valid_until(10),
    )?;
    hub.remember(
        RememberRequest::new("The east gate is sealed", "world_facts")
            .doc_id("gate_sealed")
            .valid_from(11)
            .valid_until(20),
    )?;

    for game_time in [5, 15, 25] {
        let hits = hub.search(
            "east gate",
            &SearchOptions::default().top_k(10).as_of(game_time),
        )?;
        let summaries: Vec<&str> = hits.iter().map(|hit| hit.text.as_str()).collect();
        println!("game_time={game_time}: {summaries:?}");
        match game_time {
            5 => assert!(hits.iter().any(|hit| hit.doc_id == "gate_open")),
            15 => assert!(hits.iter().any(|hit| hit.doc_id == "gate_sealed")),
            _ => assert!(hits.is_empty()),
        }
    }
    println!(
        "不传 as_of 时保留全部历史 / 未来条目：{} 条",
        hub.search("east gate", &SearchOptions::default().top_k(10))?
            .len()
    );
    Ok(())
}
