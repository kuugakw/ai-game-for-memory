//! 游戏事件记忆（Episode）的最小示例：记录承诺与目击、按游戏时间回查、巩固为知识证据。

use ai_game_for_memory::{
    EpisodeRequest, EpisodeSearchOptions, MemoryError, MemoryHub, RememberRequest,
};

fn main() -> Result<(), MemoryError> {
    let dir = tempfile::tempdir()?;
    let mut hub = MemoryHub::open(dir.path())?;
    let scope = "save:slot-1/npc:ellie";

    let promise = hub.record_episode(
        EpisodeRequest::new(120, "老约翰在酒馆答应今晚把仓库钥匙交给 Ellie")
            .episode_id("evt_tavern_promise")
            .kind("promise")
            .scope(scope)
            .participants(["老约翰", "Ellie"])
            .location("酒馆")
            .importance(5)
            .tag("主线")
            .source("dialogue-turn-42"),
    )?;
    hub.record_episode(
        EpisodeRequest::new(300, "守卫在西门发现一串新脚印")
            .episode_id("evt_west_gate")
            .kind("observation")
            .scope(scope)
            .participant("守卫")
            .location("西门")
            .importance(2),
    )?;

    let hits = hub.search_episodes(
        "酒馆 仓库钥匙 答应",
        &EpisodeSearchOptions::default()
            .scope(scope)
            .participant("Ellie")
            .min_importance(4)
            .game_time_range(100, 200),
    )?;
    assert_eq!(hits[0].episode.episode_id, promise.episode_id);
    println!(
        "命中事件（游戏时间 {}，重要度 {}）：{}",
        hits[0].episode.game_time, hits[0].episode.importance, hits[0].snippet
    );

    let fact = hub.remember_from_episode(
        &promise.episode_id,
        RememberRequest::new("老约翰答应把仓库钥匙交给 Ellie", "world_facts")
            .source("dialogue-consolidation"),
    )?;
    let doc = fact.doc.expect("巩固结果应返回知识文档");
    assert!(doc
        .evidence
        .iter()
        .any(|evidence| evidence.kind == "episode" && evidence.reference == promise.episode_id));
    println!(
        "已巩固为知识：{}（evidence 引用事件 {}）",
        doc.text, promise.episode_id
    );

    let recent = hub.search_episodes("", &EpisodeSearchOptions::default().scope(scope))?;
    println!(
        "{} 作用域内最近的事件：{}",
        scope,
        recent
            .iter()
            .map(|hit| hit.episode.summary.as_str())
            .collect::<Vec<_>>()
            .join("；")
    );
    Ok(())
}
