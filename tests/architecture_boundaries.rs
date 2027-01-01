//! 轻量、可执行的架构契约：不替代评审，但让入口依赖方向与总览图不再悄悄漂移。

use std::fs;
use std::path::Path;

fn source(path: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}

#[test]
fn engine_handle_depends_only_on_public_game_facade_not_storage_internals() {
    let engine = source("bridge/src/lib.rs");
    assert!(!engine.contains("crate::hub"));
    assert!(!engine.contains("MemoryHub"));
    assert!(!engine.contains("crate::game::bundle"));
    assert!(!engine.contains("game.hub"));
    assert!(engine.contains("game: GameMemory"));
    let bridge_manifest = source("bridge/Cargo.toml");
    assert!(bridge_manifest.contains("name = \"agfm-engine-bridge\""));
    assert!(bridge_manifest.contains("ai-game-for-memory = { path = \"..\""));
    assert!(bridge_manifest.contains("publish = false"));
    let root_manifest = source("Cargo.toml");
    assert!(root_manifest.contains("members = [\"bridge\"]"));
    assert!(root_manifest.contains("default-members = [\".\", \"bridge\"]"));
    assert!(root_manifest.contains("exclude = [\"bridge\"]"));
    assert!(root_manifest.contains("[features]"));
    assert!(root_manifest.contains("default = [\"game\"]"));
    assert!(root_manifest.contains("game = []"));
    assert!(
        bridge_manifest.contains("features = [\"game\"]"),
        "the engine bridge requires the game facade explicitly"
    );
    let root_lib = source("src/lib.rs");
    assert!(root_lib.contains("#[cfg(feature = \"game\")]\npub mod game;"));
    assert!(root_lib.contains("#[cfg(feature = \"game\")]\npub use game::*;"));
}

#[test]
fn low_level_memory_layers_do_not_depend_upward_on_game_or_engine() {
    for path in [
        "src/knowledge.rs",
        "src/episode.rs",
        "src/graph.rs",
        "src/checkpoint.rs",
        "src/snapshot.rs",
        "src/staging.rs",
        "src/archival.rs",
        "src/decision.rs",
        "src/behavior.rs",
        "src/context.rs",
        "src/consolidation.rs",
        "src/lifecycle.rs",
        "src/config.rs",
        "src/doctor.rs",
        "src/model.rs",
        "src/util.rs",
        "src/text.rs",
        "src/lock.rs",
        "src/error.rs",
        "src/hub.rs",
    ] {
        let text = source(path);
        assert!(
            !text.contains("crate::game") && !text.contains("crate::engine"),
            "{path} must not point upward into GameMemory / EngineMemory"
        );
    }
    let game = source("src/game/mod.rs");
    assert!(!game.contains("crate::engine"));
    assert!(
        game.contains("hub: MemoryHub"),
        "Hub stays private inside GameMemory"
    );
    assert!(!game.contains("pub hub: MemoryHub"));
    assert!(game.contains("TurnTransaction::new(self).commit()"));
    let hub = source("src/hub.rs");
    assert!(
        hub.contains("pub(crate) fn with_config_for_game(config: Config)")
            && hub.contains("Self::with_config_inner(config, true)")
            && hub.contains("#[cfg(feature = \"game\")]\n    pub(crate) fn with_config_for_game"),
        "only the crate-internal game constructor may opt into an existing game workspace"
    );
    assert!(
        hub.contains("Self::with_config_inner(config, false)")
            && hub.contains("workspace.join(\"game\").join(\"state.json\").try_exists()?"),
        "public MemoryHub constructors must reject game-owned state at open"
    );
    assert!(game.contains("MemoryHub::with_config_for_game(config)?"));
    assert!(!game.contains("MemoryHub::with_config(config)?"));
    assert!(game.contains("pending_maintenance: Option<PendingMaintenance>"));
    assert!(game.contains("self.write_state(&next)?;\n        self.state = next;\n        self.store.maintenance_recovery_report = None;\n        self.finish_pending_maintenance()?"));
    assert!(game.contains("next.pending_maintenance = None;"));
    assert!(game.contains("pub fn take_maintenance_recovery_report"));
    assert!(
        !game.contains("fn preflight_pending_knowledge"),
        "turn commit ordering belongs to the transaction module"
    );
    let turn = source("src/game/turn.rs");
    assert!(turn.contains("pub(super) struct TurnTransaction"));
    assert!(turn.contains("fn preflight_pending_knowledge"));
    assert!(turn.contains("self.hub.remember"));
    assert!(
        turn.contains("self.write_state(&next)")
            && turn.contains("self.write_current_state()"),
        "commit still persists through GameMemory durability gates, including the in-place commit marker"
    );
    assert!(game.contains("store: GameStateStore"));
    assert!(!game.contains("pub store: GameStateStore"));
    assert!(game.contains("self.store.write_state(state)"));
    assert!(game.contains("self.store.write_current_state()"));
    assert!(
        !game.contains("fn encode_state"),
        "game-state serialization belongs to GameStateStore"
    );
    let store = source("src/game/store.rs");
    assert!(store.contains("pub struct GameStateStore"));
    assert!(store.contains("pub(super) fn write_state"));
    assert!(store.contains("pub(super) fn write_current_state"));
    assert!(store.contains("pub(super) fn refresh_limits_after_recovery"));
    assert!(store.contains(
        "self.state.pending_maintenance.is_some() && state.pending_maintenance.is_some()"
    ));
    assert!(store.contains("util::write_atomic(&self.state_path"));
    assert!(!store.contains("MemoryHub"));
    assert!(!game.contains("pub fn add_commitment"));
    let social = source("src/game/social.rs");
    assert!(social.contains("pub fn add_commitment"));
    assert!(social.contains("pub fn relationship_history"));
    assert!(social.contains("impl GameMemory"));
    assert!(
        !social.contains("self.hub") && !social.contains("util::write_atomic"),
        "social operations must use GameMemory's single state-write / Hub boundary"
    );
    assert!(game.contains("GameArchive::new(self).save_game(save_id, label)"));
    assert!(game.contains("GameArchive::new(self).load_game(save_id)"));
    let production = game
        .split("\n#[cfg(test)]\nmod tests {")
        .next()
        .expect("production source precedes tests");
    assert!(
        !production.contains("restore_memory_checkpoint"),
        "save/load/recovery orchestration belongs to GameArchive; only crash simulations may restore directly"
    );
    let archive = source("src/game/archive.rs");
    assert!(archive.contains("pub(super) struct GameArchive<'a>"));
    assert!(archive.contains("game: &'a mut GameMemory"));
    assert!(archive.contains("pub(super) fn recover_pending_load"));
    assert!(archive.contains("self.hub.restore_memory_checkpoint"));
    assert!(archive.contains("self.write_state(&intent)?"));
    assert!(archive.contains("intent.requires_host_apply"));
    assert!(archive.contains("fn hub_restore_outcome_unknown"));
    assert!(archive.contains("hub.poisoned_reason()"));
    assert!(
        !archive.contains("util::write_atomic"),
        "GameArchive must write through GameMemory's guarded state boundary"
    );
    assert!(!game.contains("fn validate_snapshot"));
    assert!(!game.contains("fn validate_state"));
    assert!(!game.contains("fn validate_attitude"));
    assert!(!game.contains("fn validate_host_state_ref"));
    assert!(!game.contains("fn hub_restore_outcome_unknown"));
    let validation = source("src/game/validation.rs");
    for validator in [
        "pub(super) fn validate_attitude",
        "pub(super) fn validate_snapshot",
        "pub(super) fn validate_host_state_ref",
        "pub(super) fn validate_state",
    ] {
        assert!(
            validation.contains(validator),
            "validation module lacks {validator}"
        );
    }
    assert!(
        !validation.contains("util::write_atomic")
            && !validation.contains("std::fs")
            && !validation.contains("MemoryHub"),
        "game-state validation must stay pure: no storage, lock or Hub ownership"
    );
    assert!(validation.contains("pending_maintenance 不能与未提交回合"));
    let prompt = source("src/game/prompt.rs");
    assert!(game.contains("mod prompt;"));
    assert!(!game.contains("impl RecallBundle"));
    assert!(!game.contains("fn truncate_to_estimated_tokens"));
    assert!(prompt.contains("impl RecallBundle"));
    assert!(prompt.contains("pub fn render_prompt"));
    assert!(prompt.contains("fn truncate_to_estimated_tokens"));
    assert!(
        !prompt.contains("write_state")
            && !prompt.contains("MemoryHub")
            && !prompt.contains("self.hub")
            && !prompt.contains("util::write_atomic"),
        "model prompt projection must consume recalled data without storage or state mutation"
    );
    let recall = source("src/game/recall.rs");
    assert!(game.contains("mod recall;"));
    assert!(!game.contains("pub fn recall_for"));
    assert!(!game.contains("fn score_episode_candidate"));
    assert!(recall.contains("pub fn recall_for(&self"));
    assert!(recall.contains("fn score_episode_candidate"));
    assert!(recall.contains("self.ensure_no_pending_load()?"));
    assert!(
        !recall.contains("write_state")
            && !recall.contains("self.hub.remember")
            && !recall.contains("record_episode(")
            && !recall.contains("util::write_atomic"),
        "recall projection must not persist state or commit memory writes"
    );
    let cognition = source("src/game/cognition.rs");
    let observation = source("src/game/cognition/observation.rs");
    assert!(cognition.contains("mod observation;"));
    assert!(cognition.contains("fn run_state_batch<I, T>"));
    for signature in [
        "pub fn observe(",
        "pub fn observe_many(",
        "fn observe_inner(",
        "pub fn retell_observation(",
        "pub fn observation_chain(",
        "pub fn retract_observation(",
        "pub fn observations(",
        "pub fn get_observation(",
    ] {
        assert!(
            observation.contains(signature),
            "observation module lacks {signature}"
        );
        assert!(
            !cognition.contains(signature),
            "cognition parent still owns {signature}"
        );
    }
    assert!(
        !observation.contains("fn run_state_batch")
            && observation.contains("self.run_state_batch(\"observe_many\"")
            && observation.contains("self.write_pending_change")
            && !observation.contains("self.hub")
            && !observation.contains("util::write_atomic"),
        "observation writes stay behind parent batch/state guards and never touch Hub or files directly"
    );
    let correction = source("src/game/cognition/correction.rs");
    assert!(cognition.contains("mod correction;"));
    assert!(cognition.contains("pub(super) fn effective_episode_corrections"));
    for signature in [
        "fn cascade_summary_invalidation(",
        "pub fn retract_episode(",
        "pub fn correct_episode(",
        "fn apply_episode_correction(",
        "pub fn episode_corrections(",
        "pub fn get_episode_correction(",
    ] {
        assert!(
            correction.contains(signature),
            "correction module lacks {signature}"
        );
        assert!(
            !cognition.contains(signature),
            "cognition parent still owns {signature}"
        );
    }
    assert!(
        correction.contains("self.effective_episode_corrections()")
            && correction.contains("self.pending_turn_for_mutation()?")
            && correction.contains("self.write_state")
            && correction.matches("self.hub").count() == 1
            && correction.contains(".get_episode(replacement_id)")
            && !correction.contains("self.hub.remember")
            && !correction.contains("self.hub.record_episode")
            && !correction.contains("util::write_atomic"),
        "episode corrections reuse guarded state writes; the sole direct Hub access must be the read-only retry comparison"
    );
}

#[test]
fn architecture_overview_names_the_real_entry_layers_and_current_storage_versions() {
    let design = source("docs/DESIGN.md");
    for required in [
        "| `bridge/src/lib.rs` |",
        "| `src/game/mod.rs` |",
        "| `src/game/turn.rs` |",
        "| `src/game/continuity.rs` |",
        "| `src/game/store.rs` |",
        "| `src/game/social.rs` |",
        "| `src/game/archive.rs` |",
        "| `src/game/validation.rs` |",
        "| `src/game/bundle.rs` |",
        "| `src/game/prompt.rs` |",
        "| `src/game/recall.rs` |",
        "| `src/game/cognition/observation.rs` |",
        "| `src/game/cognition/correction.rs` |",
        "`GAME_VERSION = 5`",
        "`SCHEMA_VERSION = 3`",
    ] {
        assert!(
            design.contains(required),
            "architecture overview lacks {required}"
        );
    }
    assert!(!design.contains("Hub 的 `SCHEMA_VERSION` 仍是 2"));
}
