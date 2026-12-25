//! 可重复的长回合记忆保留基准（确定性工作负载，不是通用性能保证）。
//!
//! 快速冒烟：`cargo run --release --example retention_benchmark -- 120 42`
//! 较长运行：`cargo run --release --example retention_benchmark -- 2000 42`
//!
//! 每个回合都提交与锚点无关的新知识文本、定期写入 Episode / 嵌套信念，并在
//! 检查点重开工作区。检查最早的高重要度信念、最早 Episode、最早嵌套归因是否仍
//! 经角色可见性过滤被召回；输出 JSON 指标，任何锚点丢失都会以错误退出。
//! 这是固定种子的功能保留 / 延迟观测，不是统计显著性、并发吞吐或校准概率评测。

use std::fs;
use std::path::Path;
use std::time::Instant;

use ai_game_for_memory::{
    BeliefUncertainty, EpisodeRequest, EpisodeRole, GameMemory, ObservationChannel,
    ObservationRequest, RecallOptions, RememberRequest,
};

const ANCHOR_KNOWLEDGE: &str = "cobalt_beacon_anchor";
const ANCHOR_NESTED: &str = "alice_believes_anchor";
const ANCHOR_EPISODE: &str = "ev_cobalt_bell_anchor";

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    fn text(&mut self, words: usize) -> String {
        (0..words)
            .map(|_| format!("w{}", self.next() % 1_000_000_000))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn workspace_bytes(path: &Path) -> u64 {
    let mut bytes = 0;
    let mut pending = vec![path.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if let Ok(metadata) = entry.metadata() {
                bytes += metadata.len();
            }
        }
    }
    bytes
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((sorted.len() - 1) as f64 * fraction).round() as usize;
    sorted[index]
}

fn check_anchors(
    game: &GameMemory,
    recall_ms: &mut Vec<f64>,
) -> Result<(bool, bool, bool), ai_game_for_memory::MemoryError> {
    let recall_started = Instant::now();
    let knowledge = game.recall_for(
        "alice",
        &RecallOptions::new("cobalt beacon lighthouse")
            .max_knowledge(10)
            .max_episodes(0),
    )?;
    let knowledge_hit = knowledge
        .knowledge
        .iter()
        .any(|hit| hit.doc_id == ANCHOR_KNOWLEDGE);
    let nested = game.recall_for(
        "alice",
        &RecallOptions::new("sealed dispatch northern archive charter")
            .max_knowledge(10)
            .max_episodes(0)
            .belief_perspective(["alice", "informant_anchor"]),
    )?;
    let nested_hit = nested
        .knowledge
        .iter()
        .any(|hit| hit.doc_id == ANCHOR_NESTED);
    // 锚点由 Alice Witnessed 观察，仍以默认 Character 模式召回 Episode，
    // 不把世界视图当作角色可见性测试。
    let episodes = game.recall_for(
        "alice",
        &RecallOptions::new("cobalt bell drowned harbor")
            .max_knowledge(5)
            .max_episodes(10),
    )?;
    let episode_hit = episodes
        .episodes
        .iter()
        .any(|hit| hit.episode.episode_id == ANCHOR_EPISODE);
    recall_ms.push(recall_started.elapsed().as_secs_f64() * 1000.0);
    Ok((knowledge_hit, nested_hit, episode_hit))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let rounds: usize = args.next().unwrap_or_else(|| "720".to_string()).parse()?;
    let seed: u64 = args.next().unwrap_or_else(|| "42".to_string()).parse()?;
    if rounds < 3 {
        return Err("rounds must be at least 3".into());
    }
    let dir = tempfile::tempdir()?;
    let started = Instant::now();
    let mut random = Random(seed);
    let mut reopen_ms = Vec::new();
    let mut recall_ms = Vec::new();

    let mut game = GameMemory::open(dir.path())?;
    game.register_actor("alice", "Alice · benchmark observer")?;
    game.begin_turn(1)?;
    game.remember(
        RememberRequest::new(
            "cobalt beacon shines beneath the oldest lighthouse even after the long winter",
            "belief",
        )
        .doc_id(ANCHOR_KNOWLEDGE)
        .scope("world")
        .holder("alice")
        .importance(5)
        .uncertainty(BeliefUncertainty::Confident),
    )?;
    game.remember(
        RememberRequest::new(
            "sealed dispatch says the northern archive still keeps the original charter",
            "attributed_belief",
        )
        .doc_id(ANCHOR_NESTED)
        .scope("world")
        .perspective(["alice", "informant_anchor"])
        .importance(5)
        .uncertainty(BeliefUncertainty::Speculative),
    )?;
    game.record_episode(
        EpisodeRequest::new(1, "cobalt bell rings once across the drowned harbor")
            .episode_id(ANCHOR_EPISODE)
            .role("alice", EpisodeRole::Witness)
            .importance(5),
    )?;
    game.observe(ObservationRequest::new(
        "alice",
        ANCHOR_EPISODE,
        ObservationChannel::Witnessed,
    ))?;
    game.commit_turn()?;

    let mut checks = 0_u64;
    let mut knowledge_hits = 0_u64;
    let mut nested_hits = 0_u64;
    let mut episode_hits = 0_u64;
    let mut nested_writes = 0_usize;
    let mut episode_writes = 1_usize;
    let check_every = rounds.div_ceil(10).max(1);
    // For every rounds >= 3 this is strictly before the final turn.
    let reopen_turn = (rounds / 2).max(2);

    for turn in 2..=rounds {
        game.begin_turn(turn as i64)?;
        game.remember(
            RememberRequest::new(random.text(7), "field_note")
                .doc_id(format!("note_{turn:06}"))
                .scope("world")
                .holder("alice"),
        )?;
        if turn % 3 == 0 {
            let episode_id = format!("ev_note_{turn:06}");
            game.record_episode(
                EpisodeRequest::new(turn as i64, random.text(6))
                    .episode_id(&episode_id)
                    .role("alice", EpisodeRole::Actor),
            )?;
            episode_writes += 1;
        }
        if turn % 5 == 0 {
            let informant = format!("informant_{}", turn % 7);
            let doc_id = format!("nested_note_{turn:06}");
            game.remember(
                RememberRequest::new(random.text(6), "attributed_belief")
                    .doc_id(&doc_id)
                    .scope("world")
                    .perspective(["alice", informant.as_str()])
                    .uncertainty(if turn % 10 == 0 {
                        BeliefUncertainty::Uncertain
                    } else {
                        BeliefUncertainty::Probable
                    }),
            )?;
            nested_writes += 1;
        }
        game.commit_turn()?;

        if turn % check_every == 0 && turn < rounds {
            checks += 1;
            let (knowledge_hit, nested_hit, episode_hit) = check_anchors(&game, &mut recall_ms)?;
            if knowledge_hit {
                knowledge_hits += 1;
            }
            if nested_hit {
                nested_hits += 1;
            }
            if episode_hit {
                episode_hits += 1;
            }
        }
        if turn == reopen_turn {
            drop(game);
            let reopened = Instant::now();
            game = GameMemory::open(dir.path())?;
            reopen_ms.push(reopened.elapsed().as_secs_f64() * 1000.0);
        }
    }

    // 最终锚点必须在真正关闭并重新打开最终状态之后检查。
    drop(game);
    let reopened = Instant::now();
    let game = GameMemory::open(dir.path())?;
    reopen_ms.push(reopened.elapsed().as_secs_f64() * 1000.0);
    checks += 1;
    let (knowledge_hit, nested_hit, episode_hit) = check_anchors(&game, &mut recall_ms)?;
    if knowledge_hit {
        knowledge_hits += 1;
    }
    if nested_hit {
        nested_hits += 1;
    }
    if episode_hit {
        episode_hits += 1;
    }

    let mut sorted_recall = recall_ms.clone();
    sorted_recall.sort_by(f64::total_cmp);
    let mut sorted_reopen = reopen_ms.clone();
    sorted_reopen.sort_by(f64::total_cmp);
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let passed = checks > 0
        && reopen_ms.len() >= 2
        && knowledge_hits == checks
        && nested_hits == checks
        && episode_hits == checks;
    let report = serde_json::json!({
        "benchmark": "deterministic_retention_v1",
        "seed": seed,
        "rounds_requested": rounds,
        "checks": checks,
        "knowledge_anchor_hits": knowledge_hits,
        "nested_anchor_hits": nested_hits,
        "episode_anchor_hits": episode_hits,
        "nested_documents_written": nested_writes,
        "episodes_written": episode_writes,
        "reopens": reopen_ms.len(),
        "elapsed_ms": elapsed_ms,
        "recall_sample_ms": {
            "p50": percentile(&sorted_recall, 0.50),
            "p95": percentile(&sorted_recall, 0.95),
            "max": sorted_recall.last().copied().unwrap_or(0.0),
        },
        "reopen_sample_ms": {
            "p50": percentile(&sorted_reopen, 0.50),
            "p95": percentile(&sorted_reopen, 0.95),
            "max": sorted_reopen.last().copied().unwrap_or(0.0),
        },
        "workspace_bytes": workspace_bytes(dir.path()),
        "passed": passed,
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    if !passed {
        return Err("one or more long-horizon anchors were not recalled".into());
    }
    Ok(())
}
