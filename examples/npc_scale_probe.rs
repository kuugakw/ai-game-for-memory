//! Small reproducible NPC fan-in probe (not a statistical benchmark).
//!
//! Run with: `cargo run --release --example npc_scale_probe -- 1 12 32`
//! Set `AGFM_SCALE_MODE=batch` to compare `trigger_recalls` with the sequential path.
//! Each actor owns one event, observes every event, has 12 private beliefs,
//! and has one outgoing relationship to every other actor. This stresses the
//! actor-indexed maps used by Character recall without changing public semantics.

use std::hint::black_box;
use std::time::Instant;

use ai_game_for_memory::{
    EpisodeRequest, GameMemory, ObservationChannel, ObservationRequest, RecallOptions,
    RecallTriggerKind, RelationshipRequest, RememberRequest, TriggerRecallRequest,
};

fn probe(actor_count: usize, recall_rounds: usize, trigger_rounds: usize) {
    let batch = std::env::var("AGFM_SCALE_MODE").is_ok_and(|mode| mode == "batch");
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let mut game = GameMemory::open(dir.path()).unwrap();
    let actors: Vec<String> = (0..actor_count).map(|i| format!("npc_{i:02}")).collect();
    for (i, actor) in actors.iter().enumerate() {
        game.register_actor(actor, format!("NPC {i}")).unwrap();
    }

    // Every NPC witnesses every event: observations grow with actors^2.
    for (turn, owner) in actors.iter().enumerate() {
        game.begin_turn(turn as i64 + 1).unwrap();
        let episode_id = format!("evt_{turn:02}");
        game.record_episode(
            EpisodeRequest::new(turn as i64 + 1, format!("shared market rumour {turn}"))
                .episode_id(&episode_id)
                .scope(GameMemory::private_scope(owner))
                .participant(owner),
        )
        .unwrap();
        let observations: Vec<_> = actors
            .iter()
            .enumerate()
            .map(|(observer_index, observer)| {
                if observer == owner {
                    ObservationRequest::new(observer, &episode_id, ObservationChannel::Witnessed)
                } else {
                    ObservationRequest::new(observer, &episode_id, ObservationChannel::Heard)
                        .source_actor(owner)
                }
                .id(format!("obs_{turn:02}_{observer_index:02}"))
            })
            .collect();
        if batch {
            game.observe_many(observations).unwrap();
        } else {
            for request in observations {
                game.observe(request).unwrap();
            }
        }
        game.commit_turn().unwrap();
    }

    // Private beliefs give the knowledge search a per-NPC holder partition.
    game.begin_turn(1000).unwrap();
    for (actor_index, actor) in actors.iter().enumerate() {
        let scope = GameMemory::private_scope(actor);
        for item in 0..12 {
            let doc_id = format!("belief_{actor_index:02}_{item:02}");
            game.remember(
                RememberRequest::new(format!("shared belief {actor_index} {item}"), scope.clone())
                    .holder(actor)
                    .doc_id(doc_id),
            )
            .unwrap();
        }
    }
    game.commit_turn().unwrap();

    // Dense directed social state is a deliberate worst case for actor_count >= 12.
    for (turn, owner) in actors.iter().enumerate() {
        game.begin_turn(2000 + turn as i64).unwrap();
        for target in &actors {
            if target != owner {
                game.set_relationship_with_context(
                    RelationshipRequest::new(owner, target),
                    ai_game_for_memory::RelationshipContext::new().reason("alliance"),
                )
                .unwrap();
            }
        }
        game.commit_turn().unwrap();
    }
    let setup_ms = started.elapsed().as_secs_f64() * 1000.0;
    let state_path = dir.path().join("game").join("state.json");
    let state_bytes = std::fs::metadata(&state_path).unwrap().len();

    // Warm caches and code pages, but do not mutate state.
    for actor in &actors {
        black_box(
            game.recall_for(actor, &RecallOptions::new("shared"))
                .unwrap(),
        );
    }
    let recall_started = Instant::now();
    let mut bundle_count = 0usize;
    for _ in 0..recall_rounds {
        for actor in &actors {
            let bundle = game
                .recall_for(actor, &RecallOptions::new("shared"))
                .unwrap();
            bundle_count += bundle.knowledge.len() + bundle.episodes.len();
            black_box(bundle);
        }
    }
    let recall_ms = recall_started.elapsed().as_secs_f64() * 1000.0;

    let mut buffer_ms = 0.0;
    let mut commit_ms = 0.0;
    for round in 0..trigger_rounds {
        game.begin_turn(10_000 + round as i64).unwrap();
        let started = Instant::now();
        let requests: Vec<_> = actors
            .iter()
            .map(|actor| {
                TriggerRecallRequest::new(actor, RecallTriggerKind::Manual)
                    .cue("shared")
                    .id(format!("probe_{round}_{actor}"))
                    .options(RecallOptions::new("shared"))
            })
            .collect();
        if batch {
            let results = game.trigger_recalls(requests).unwrap();
            assert_eq!(results.len(), actor_count);
        } else {
            for request in requests {
                game.trigger_recall(request).unwrap();
            }
        }
        buffer_ms += started.elapsed().as_secs_f64() * 1000.0;
        let started = Instant::now();
        game.commit_turn().unwrap();
        commit_ms += started.elapsed().as_secs_f64() * 1000.0;
    }

    let save_started = Instant::now();
    game.save_game("probe_slot", Some("npc scale probe"))
        .unwrap();
    let save_ms = save_started.elapsed().as_secs_f64() * 1000.0;
    let final_bytes = std::fs::metadata(&state_path).unwrap().len();
    println!(
        "mode={} npc={actor_count} state_bytes={state_bytes} final_state_bytes={final_bytes} setup_ms={setup_ms:.2} recall_rounds={recall_rounds} recall_ms={recall_ms:.2} recall_per_actor_us={:.1} returned_items={bundle_count} trigger_rounds={trigger_rounds} buffer_ms={buffer_ms:.2} buffer_per_actor_us={:.1} commit_ms={commit_ms:.2} commit_per_turn_us={:.1} save_ms={save_ms:.2}",
        if batch { "batch" } else { "sequential" },
        recall_ms * 1000.0 / (recall_rounds * actor_count).max(1) as f64,
        buffer_ms * 1000.0 / (trigger_rounds * actor_count).max(1) as f64,
        commit_ms * 1000.0 / trigger_rounds.max(1) as f64,
    );
}

fn main() {
    let counts: Vec<usize> = std::env::args()
        .skip(1)
        .map(|value| value.parse().expect("actor count"))
        .collect();
    let counts = if counts.is_empty() {
        vec![1, 12, 32]
    } else {
        counts
    };
    for count in counts {
        probe(count, 8, 3);
    }
}
