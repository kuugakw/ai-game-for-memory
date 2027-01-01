#![cfg(feature = "core-shadow")]

use std::fs;

use ai_game_for_memory::{GameMemory, MemoryError, RememberRequest};

fn open_game(dir: &tempfile::TempDir) -> GameMemory {
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game
}

#[test]
fn shadow_sync_mirrors_only_simple_world_facts_and_search_never_creates_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    assert!(matches!(
        game.search_core_shadow_world_facts("citadel", 3),
        Err(MemoryError::NotFound(_))
    ));
    let shadow_dir = game.workspace().join("game").join("core-shadow");
    assert!(!shadow_dir.exists());

    game.begin_turn(10).unwrap();
    game.remember(
        RememberRequest::new("the silver citadel is guarded at dawn", "world_facts")
            .doc_id("world_citadel"),
    )
    .unwrap();
    game.remember(
        RememberRequest::new("citadel belief held only by Alice", "belief")
            .doc_id("alice_citadel")
            .holder("alice"),
    )
    .unwrap();
    game.remember(
        RememberRequest::new("citadel is open only before noon", "world_facts")
            .doc_id("timed_citadel")
            .valid_from(1)
            .valid_until(24),
    )
    .unwrap();
    game.remember_private(
        "alice",
        RememberRequest::new("citadel private note", "private").doc_id("private_citadel"),
    )
    .unwrap();
    game.commit_turn().unwrap();
    let state_path = game.workspace().join("game").join("state.json");
    let before = fs::read(&state_path).unwrap();

    let report = game.sync_core_shadow_world_facts().unwrap();
    assert_eq!(report.scanned, 4);
    assert_eq!(report.eligible, 1);
    assert_eq!(report.created, 1);
    assert_eq!(report.updated, 0);
    assert_eq!(report.unchanged, 0);
    assert_eq!(report.removed, 0);
    assert_eq!(report.skipped_unsupported, 3);
    assert!(report.skipped_id_conflicts.is_empty());
    assert_eq!(fs::read(&state_path).unwrap(), before);
    assert!(shadow_dir.join("meta.json").is_file());

    let hits = game
        .search_core_shadow_world_facts("silver citadel", 10)
        .unwrap();
    assert_eq!(
        hits.iter()
            .map(|hit| hit.doc_id.as_str())
            .collect::<Vec<_>>(),
        vec!["world_citadel"]
    );
    assert!(hits[0].score > 0.0);
    assert!(!hits[0].snippet.is_empty());

    let repeated = game.sync_core_shadow_world_facts().unwrap();
    assert_eq!(repeated.created, 0);
    assert_eq!(repeated.updated, 0);
    assert_eq!(repeated.unchanged, 1);
    assert!(repeated.skipped_id_conflicts.is_empty());
    assert_eq!(
        game.search_core_shadow_world_facts("citadel", 10)
            .unwrap()
            .iter()
            .map(|hit| hit.doc_id.as_str())
            .collect::<Vec<_>>(),
        vec!["world_citadel"]
    );

    game.begin_turn(11).unwrap();
    game.remember(
        RememberRequest::new("the bronze citadel is guarded at dusk", "world_facts")
            .doc_id("world_citadel")
            .confirm(true),
    )
    .unwrap();
    game.commit_turn().unwrap();
    let updated = game.sync_core_shadow_world_facts().unwrap();
    assert_eq!(updated.created, 0);
    assert_eq!(updated.updated, 1);
    assert_eq!(updated.unchanged, 0);
    assert_eq!(
        game.search_core_shadow_world_facts("bronze", 10)
            .unwrap()
            .iter()
            .map(|hit| hit.doc_id.as_str())
            .collect::<Vec<_>>(),
        vec!["world_citadel"]
    );
}

#[test]
fn shadow_refuses_pending_writes_and_an_existing_legacy_target_without_touching_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(1).unwrap();
    assert!(matches!(
        game.sync_core_shadow_world_facts(),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(!game.workspace().join("game").join("core-shadow").exists());
    game.discard_turn().unwrap();

    let shadow_dir = game.workspace().join("game").join("core-shadow");
    fs::create_dir_all(&shadow_dir).unwrap();
    let meta = r#"{"format":"ai-game-for-memory","schema_version":3}"#;
    fs::write(shadow_dir.join("meta.json"), meta).unwrap();
    assert!(matches!(
        game.sync_core_shadow_world_facts(),
        Err(MemoryError::UnsupportedFormat(_))
    ));
    assert_eq!(
        fs::read_to_string(shadow_dir.join("meta.json")).unwrap(),
        meta
    );
    assert!(!shadow_dir.join("access").exists());
    assert!(!shadow_dir.join("graph").exists());
}

#[test]
fn shadow_search_fails_closed_while_a_turn_is_pending() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.begin_turn(1).unwrap();
    game.remember(RememberRequest::new("a moonlit tower", "world_facts").doc_id("world_tower"))
        .unwrap();
    game.commit_turn().unwrap();
    assert_eq!(game.sync_core_shadow_world_facts().unwrap().created, 1);
    game.begin_turn(2).unwrap();
    assert!(matches!(
        game.search_core_shadow_world_facts("moonlit", 3),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        game.sync_core_shadow_world_facts(),
        Err(MemoryError::InvalidInput(_))
    ));
    game.discard_turn().unwrap();
    assert_eq!(
        game.search_core_shadow_world_facts("moonlit", 3)
            .unwrap()
            .len(),
        1
    );
}
