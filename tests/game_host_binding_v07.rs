use std::fs;

use ai_game_for_memory::{GameMemory, HostStateRef, MemoryError};
use serde_json::{json, Value};

fn open_game(dir: &tempfile::TempDir) -> GameMemory {
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.begin_turn(10).unwrap();
    game.commit_turn().unwrap();
    game
}

#[test]
fn host_state_reference_round_trips_through_save_load_and_old_slots_default_none() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    let host = HostStateRef::new("host-save-a", 7).digest("host-defined-checksum");
    let saved = game
        .save_game_with_host_state("slot-one", Some("绑定宿主状态"), host.clone())
        .unwrap();
    assert_eq!(saved.host_state.as_ref(), Some(&host));
    assert_eq!(
        game.get_save("slot-one").unwrap().host_state.as_ref(),
        Some(&host)
    );
    drop(game);

    let mut game = GameMemory::open(dir.path()).unwrap();
    assert_eq!(
        game.get_save("slot-one").unwrap().host_state.as_ref(),
        Some(&host)
    );
    game.begin_turn(20).unwrap();
    game.commit_turn().unwrap();
    let loaded = game.load_game("slot-one").unwrap();
    assert_eq!(loaded.host_state.as_ref(), Some(&host));
    assert_eq!(loaded.turn, 1);
    let safety = game
        .get_save(loaded.safety_save_id.as_deref().unwrap())
        .unwrap();
    assert!(safety.is_safety);
    // 自动保护槽只保证记忆回滚，不代表一个宿主状态绑定。
    assert!(safety.host_state.is_none());

    // 覆盖同一槽但不再携带绑定时，旧 host_state 必须清掉而不是沿用。
    let plain = game.save_game("slot-one", Some("不绑定")).unwrap();
    assert!(plain.host_state.is_none());
    assert!(game.get_save("slot-one").unwrap().host_state.is_none());
    drop(game);

    let path = dir.path().join("game").join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    // 模拟 v0.6 旧数据：移除新增字段仍可打开。
    state["saves"]["slot-one"]["info"]
        .as_object_mut()
        .unwrap()
        .remove("host_state");
    state["version"] = json!(3);
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    let game = GameMemory::open(dir.path()).unwrap();
    assert!(game.get_save("slot-one").unwrap().host_state.is_none());
    let migrated: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(migrated["version"], json!(4));
}

#[test]
fn host_state_reference_rejects_invalid_input_and_tampered_persisted_value() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    for invalid in [
        HostStateRef::new("", 1),
        HostStateRef::new(" padded", 1),
        HostStateRef::new("ok", 1).digest(""),
        HostStateRef::new("ok", 1).digest(" padded "),
    ] {
        assert!(matches!(
            game.save_game_with_host_state("bad-host", None, invalid),
            Err(MemoryError::InvalidInput(_))
        ));
    }
    assert!(game.get_save("bad-host").is_none());
    assert!(matches!(
        game.save_game_with_host_state("__safety_forged", None, HostStateRef::new("ok", 1)),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(game.get_save("__safety_forged").is_none());
    drop(game);
    let mut game = GameMemory::open(dir.path()).unwrap();
    assert!(game.get_save("__safety_forged").is_none());
    game.save_game_with_host_state("bound", None, HostStateRef::new("host-b", 0))
        .unwrap();
    drop(game);
    let path = dir.path().join("game").join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["saves"]["bound"]["info"]["host_state"] = json!({
        "state_id": "",
        "revision": 0
    });
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    assert!(matches!(
        GameMemory::open(dir.path()),
        Err(MemoryError::Corrupt(message)) if message.contains("保存槽") && message.contains("host_state")
    ));
}

#[test]
fn safety_slot_rejects_persisted_host_state_even_when_reference_shape_is_valid() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = open_game(&dir);
    game.save_game_with_host_state("bound", None, HostStateRef::new("host-a", 7))
        .unwrap();
    let loaded = game.load_game("bound").unwrap();
    let safety_id = loaded.safety_save_id.unwrap();
    drop(game);
    let path = dir.path().join("game").join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["saves"][safety_id]["info"]["host_state"] = json!({"state_id": "host-a", "revision": 7});
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    assert!(matches!(
        GameMemory::open(dir.path()),
        Err(MemoryError::Corrupt(message)) if message.contains("自动保护槽") && message.contains("host_state")
    ));
}
