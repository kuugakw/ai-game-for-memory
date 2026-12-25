//! 游戏视角的纵向切片：角色可见性 → 场景召回 → 模型上下文 → 回合提交 → 存档 / 读档回滚。

use ai_game_for_memory::{
    AttitudeDelta, CommitmentKind, CommitmentRequest, EpisodeRequest, GameMemory, MemoryError,
    ObservationChannel, ObservationRequest, RecallIntent, RecallOptions, RememberRequest,
    SceneRequest,
};

fn main() -> Result<(), MemoryError> {
    let dir = tempfile::tempdir()?;
    let mut game = GameMemory::open(dir.path())?;
    game.register_actor("alice", "Alice · 信使")?;
    game.register_actor("bob", "Bob · 酒馆老板")?;
    game.set_scene(
        SceneRequest::new("gilded_flagon", "金杯酒馆")
            .location("码头区")
            .participants(["alice", "bob"]),
    )?;

    // 一个回合内的写入先缓冲；保存点之后才能一起成为“已经发生”的游戏记忆。
    game.begin_turn(10)?;
    game.remember(
        RememberRequest::new("冰霜护盾只能被火焰破除", "world_lore").doc_id("frost_truth"),
    )?;
    // v0.5 默认是角色认知：Alice 对世界事实的看法是一条 holder=Alice 的信念卡。
    game.remember_belief(
        "alice",
        RememberRequest::new("冰霜护盾只能被火焰破除", "belief").doc_id("alice_frost"),
    )?;
    game.remember_belief(
        "alice",
        RememberRequest::new("Alice 把银色地窖钥匙藏在东塔的钟后", "belief")
            .doc_id("alice_key_hiding"),
    )?;
    game.record_episode(
        EpisodeRequest::new(10, "Bob 委托 Alice 在天亮前找回银色地窖钥匙")
            .episode_id("ep_key_offer")
            .scope("world")
            .participants(["alice", "bob"])
            .location("码头区")
            .importance(5),
    )?;
    game.observe(
        ObservationRequest::new("alice", "ep_key_offer", ObservationChannel::Witnessed)
            .id("obs_key_offer"),
    )?;
    game.add_commitment(
        CommitmentRequest::new(
            "alice",
            CommitmentKind::Promise,
            "天亮前把银色地窖钥匙带回给 Bob",
        )
        .id("cm_key_promise")
        .counterparty("bob")
        .due_at(12),
    )?;
    game.adjust_relationship("alice", "bob", AttitudeDelta::new(0.3, 0.2, 0.0))?;
    game.commit_turn()?;

    // Alice 是当事人，能看到承诺与自己的秘密；她的提示块不会混入别的角色看不到的设定。
    let bundle = game.recall_for(
        "alice",
        &RecallOptions::new("银色钥匙 冰霜护盾")
            .intent(RecallIntent::Planning)
            .max_relationships(2),
    )?;
    let prompt = bundle.render_prompt(600);
    println!("=== Alice 可用的模型上下文 ===");
    println!("{}", prompt.text);
    assert!(prompt.text.contains("Alice 把银色地窖钥匙藏在东塔的钟后"));
    assert!(prompt.text.contains("天亮前把银色地窖钥匙带回给 Bob"));
    assert!(prompt.text.contains("信任 +0.30"));

    // 把完整记忆、角色 / 关系 / 承诺快照与宿主状态放进同一个可原子发布的存档包。
    // 真实宿主可以传入序列化后的游戏世界；这里用一小段不透明字节作演示。
    let host_payload = br#"{"scene":"east_tower","player_alive":true,"game_time":10}"#;
    let saved = game.save_game_bundle(
        "before_dawn",
        Some("天亮前（含宿主状态）"),
        "host-before-dawn",
        1,
        host_payload,
    )?;
    println!(
        "\n已存档 {}：turn={} time={} checkpoint={} host_digest={}",
        saved.save_id,
        saved.turn,
        saved.game_time,
        saved.checkpoint_id,
        saved
            .host_state
            .as_ref()
            .unwrap()
            .digest
            .as_deref()
            .unwrap()
    );

    // 一条没有被存档的坏结局时间线。
    game.begin_turn(20)?;
    game.record_episode(
        EpisodeRequest::new(20, "Alice 没能带回钥匙，Bob 失去了地窖").episode_id("ep_dark_end"),
    )?;
    game.remember(
        RememberRequest::new("Alice 已经死亡，钥匙被强盗夺走", "outcome").doc_id("dark_end"),
    )?;
    game.commit_turn()?;
    assert_eq!(
        game.recall_for("alice", &RecallOptions::world("钥匙"))?
            .episodes
            .iter()
            .filter(|hit| hit.episode.episode_id == "ep_dark_end")
            .count(),
        1
    );

    // 先核验摘要再恢复记忆，并归还宿主原本保存的完整字节；宿主随后应用这些字节。
    let loaded_bundle = game.load_game_bundle("before_dawn")?;
    let loaded = loaded_bundle.game;
    assert_eq!(loaded_bundle.host_payload, host_payload);
    assert_eq!(loaded.turn, 1);
    assert_eq!(loaded.game_time, 10);
    let after_load = game.recall_for("alice", &RecallOptions::new("钥匙"))?;
    assert_eq!(after_load.episodes[0].episode.episode_id, "ep_key_offer");
    assert_eq!(after_load.commitments[0].commitment_id, "cm_key_promise");
    assert_eq!(game.info().turn, 1);
    // 真实宿主在这里应用 host_payload；确认成功后，记忆才继续接受新的回合写入。
    game.acknowledge_host_applied()?;
    println!(
        "\n读档 {} 成功：回到 turn={} time={}，坏结局时间线已被丢弃。",
        loaded.save_id,
        game.info().turn,
        game.info().game_time
    );
    Ok(())
}
