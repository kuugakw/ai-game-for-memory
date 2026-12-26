use std::fs;

use ai_game_for_memory::{GameMemory, MemoryError, MemoryHub};

#[test]
fn ordinary_memory_hub_refuses_a_game_owned_workspace_without_changing_it() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut game = GameMemory::open(dir.path()).unwrap();
        game.register_actor("alice", "Alice").unwrap();
    }
    let state_path = dir.path().join("game").join("state.json");
    assert!(
        state_path.is_file(),
        "register_actor must have created game state"
    );
    let before = fs::read(&state_path).unwrap();

    let error = match MemoryHub::open(dir.path()) {
        Ok(_) => panic!(
            "ordinary MemoryHub must not adopt a game-owned workspace (state_exists={})",
            state_path.is_file()
        ),
        Err(error) => error,
    };
    match error {
        MemoryError::Config(message) => {
            assert!(message.contains("game/state.json"));
            assert!(message.contains("GameMemory"));
        }
        other => panic!("expected Config rejection, got {other:?}"),
    }
    assert_eq!(fs::read(&state_path).unwrap(), before);

    let reopened = GameMemory::open(dir.path()).unwrap();
    assert_eq!(reopened.actor("alice").unwrap().display_name, "Alice");
}
