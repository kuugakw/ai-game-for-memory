//! 轻量、可执行的架构契约：不替代评审，但让入口依赖方向与总览图不再悄悄漂移。

use std::fs;
use std::path::Path;

fn source(path: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}

#[test]
fn engine_handle_depends_only_on_public_game_facade_not_storage_internals() {
    let engine = source("src/engine.rs");
    assert!(!engine.contains("crate::hub"));
    assert!(!engine.contains("MemoryHub"));
    assert!(!engine.contains("crate::game::bundle"));
    assert!(!engine.contains("game.hub"));
    assert!(engine.contains("game: GameMemory"));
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
}

#[test]
fn architecture_overview_names_the_real_entry_layers_and_current_storage_versions() {
    let design = source("docs/DESIGN.md");
    for required in [
        "| `src/engine.rs` |",
        "| `src/game/mod.rs` |",
        "| `src/game/continuity.rs` |",
        "| `src/game/bundle.rs` |",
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
