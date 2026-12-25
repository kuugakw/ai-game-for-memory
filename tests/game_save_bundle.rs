use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use ai_game_for_memory::{
    EpisodeRequest, GameMemory, HostStateRef, LifecyclePolicy, MaintenancePolicy, MemoryError,
    RememberRequest,
};
use sha2::{Digest, Sha256};

fn digest_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(&mut out, "{byte:02x}").unwrap();
    }
    out
}

fn payload_dir(dir: &Path) -> PathBuf {
    dir.join("game").join("host_payloads")
}

fn payload_path(dir: &Path, payload: &[u8]) -> PathBuf {
    payload_dir(dir).join(format!("{}.bin", digest_hex(payload)))
}

fn record_and_commit(game: &mut GameMemory, game_time: i64, id: &str, summary: &str) {
    game.begin_turn(game_time).unwrap();
    game.record_episode(EpisodeRequest::new(game_time, summary).episode_id(id))
        .unwrap();
    game.commit_turn().unwrap();
}

fn stored_knowledge_bytes(dir: &Path) -> Vec<u8> {
    let path = fs::read_dir(dir.join("knowledge"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .unwrap();
    fs::read(path).unwrap()
}

#[test]
fn bundle_round_trip_restores_memory_and_exact_binary_payload() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    record_and_commit(&mut game, 10, "ev_before", "before the save");
    let payload = vec![0, 159, 146, 150, 255, b'\n', 0];
    let digest = digest_hex(&payload);
    let report = game
        .save_game_bundle("slot_a", Some("bundled save"), "host-slot", 7, &payload)
        .unwrap();
    let reference = report.host_state.clone().unwrap();
    assert_eq!(reference.state_id, "host-slot");
    assert_eq!(reference.revision, 7);
    assert_eq!(reference.digest.as_deref(), Some(digest.as_str()));
    assert_eq!(
        fs::read(payload_path(dir.path(), &payload)).unwrap(),
        payload
    );

    record_and_commit(&mut game, 20, "ev_after", "after the save");
    assert_eq!(game.info().turn, 2);
    assert!(matches!(
        game.load_game("slot_a"),
        Err(MemoryError::InvalidInput(_))
    ));
    let loaded = game.load_game_bundle("slot_a").unwrap();
    assert_eq!(loaded.game.save_id, "slot_a");
    assert_eq!(loaded.game.turn, 1);
    assert_eq!(loaded.game.host_state.as_ref(), Some(&reference));
    assert_eq!(loaded.host_payload, payload);
    assert_eq!(game.info().turn, 1);
    assert_eq!(game.info().actor_count, 1);
    assert_eq!(game.pending_host_apply(), Some(&reference));
    assert_eq!(
        game.pending_host_payload().unwrap(),
        Some((reference.clone(), payload.clone()))
    );
    assert!(matches!(
        game.begin_turn(15),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        game.save_game("blocked", None),
        Err(MemoryError::InvalidInput(_))
    ));
    game.acknowledge_host_applied().unwrap();
    assert!(game.pending_host_apply().is_none());
    game.acknowledge_host_applied().unwrap();

    // 零字节也是合法的不透明宿主状态，不能被当成“没有负载”。
    let empty = game
        .save_game_bundle("slot_empty", None, "empty-host", 0, &[])
        .unwrap();
    let empty_reference = empty.host_state.clone().unwrap();
    assert_eq!(
        empty_reference.digest.as_deref(),
        Some(digest_hex(&[]).as_str())
    );
    let empty_loaded = game.load_game_bundle("slot_empty").unwrap();
    assert!(empty_loaded.host_payload.is_empty());
    assert_eq!(game.pending_host_apply(), Some(&empty_reference));
    drop(game);
    // 模拟宿主收到字节后来不及确认 / 应用就退出；待应用意图必须跨重开保留并阻止分歧。
    let mut reopened = GameMemory::open(dir.path()).unwrap();
    assert_eq!(reopened.pending_host_apply(), Some(&empty_reference));
    assert_eq!(
        reopened.pending_host_payload().unwrap(),
        Some((empty_reference.clone(), Vec::new()))
    );
    assert!(matches!(
        reopened.save_game("still_blocked", None),
        Err(MemoryError::InvalidInput(_))
    ));
    reopened.acknowledge_host_applied().unwrap();
    assert!(reopened.pending_host_apply().is_none());
    assert_eq!(reopened.host_payload(&reference).unwrap(), Some(payload));
    assert_eq!(
        reopened.host_payload(&empty_reference).unwrap(),
        Some(Vec::new())
    );
}

#[test]
fn corrupt_or_missing_bundle_payload_is_rejected_before_memory_restore() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    record_and_commit(&mut game, 10, "ev_saved", "saved state");
    let payload = b"host state that must stay intact".to_vec();
    let saved = game
        .save_game_bundle("slot", None, "host", 1, &payload)
        .unwrap();
    let reference = saved.host_state.unwrap();
    record_and_commit(&mut game, 20, "ev_current", "current state");
    assert_eq!(game.info().turn, 2);
    let path = payload_path(dir.path(), &payload);

    let mut tampered = payload.clone();
    tampered[0] ^= 0xff;
    fs::write(&path, &tampered).unwrap();
    assert!(matches!(
        game.host_payload(&reference),
        Err(MemoryError::Corrupt(_))
    ));
    assert!(matches!(
        game.load_game_bundle("slot"),
        Err(MemoryError::Corrupt(_))
    ));
    assert_eq!(game.info().turn, 2);
    assert!(game.take_recovery_report().is_none());
    assert_eq!(game.info().pending_turn, None);
    assert_eq!(
        game.list_saves().len(),
        1,
        "failed preflight must not create a safety slot"
    );

    fs::remove_file(&path).unwrap();
    assert!(matches!(
        game.host_payload(&reference),
        Err(MemoryError::Corrupt(_))
    ));
    assert!(matches!(
        game.load_game_bundle("slot"),
        Err(MemoryError::Corrupt(_))
    ));
    assert_eq!(game.info().turn, 2);

    fs::write(&path, &payload).unwrap();
    let loaded = game.load_game_bundle("slot").unwrap();
    assert_eq!(loaded.game.turn, 1);
    assert_eq!(loaded.host_payload, payload);
}

#[test]
fn bundle_overwrite_prunes_only_unreferenced_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let old_payload = b"old host generation".to_vec();
    let new_payload = b"new host generation".to_vec();
    let orphan_payload = b"written before a simulated crash".to_vec();
    let old_reference;
    {
        let mut game = GameMemory::open(dir.path()).unwrap();
        old_reference = game
            .save_game_bundle("slot", None, "host", 1, &old_payload)
            .unwrap()
            .host_state
            .unwrap();
        let new_reference = game
            .save_game_bundle("slot", None, "host", 2, &new_payload)
            .unwrap()
            .host_state
            .unwrap();
        game.save_game_bundle("copy", None, "host-copy", 2, &new_payload)
            .unwrap();
        assert!(payload_path(dir.path(), &old_payload).is_file());
        assert!(payload_path(dir.path(), &new_payload).is_file());

        // 两个保存槽共享同一内容寻址文件；即使只覆盖一个槽也不能误删它。
        drop(game);
        let reopened = GameMemory::open(dir.path()).unwrap();
        assert!(!payload_path(dir.path(), &old_payload).exists());
        assert_eq!(reopened.host_payload(&old_reference).unwrap(), None);
        assert_eq!(
            reopened.host_payload(&new_reference).unwrap(),
            Some(new_payload.clone())
        );
        assert_eq!(reopened.list_saves().len(), 2);

        // 模拟负载已 fsync、但存档槽指针尚未提交时进程退出。
        fs::create_dir_all(payload_dir(dir.path())).unwrap();
        fs::write(payload_path(dir.path(), &orphan_payload), &orphan_payload).unwrap();
        fs::write(payload_dir(dir.path()).join("keep.txt"), b"not ours").unwrap();
        fs::write(
            payload_dir(dir.path()).join(".agfm-tmp-99999-1"),
            b"partial",
        )
        .unwrap();
        fs::write(payload_dir(dir.path()).join(".agfm-tmp-not-ours"), b"keep").unwrap();
        drop(reopened);
        let mut reopened = GameMemory::open(dir.path()).unwrap();
        assert!(!payload_path(dir.path(), &orphan_payload).exists());
        assert!(!payload_dir(dir.path()).join(".agfm-tmp-99999-1").exists());
        assert!(payload_dir(dir.path()).join(".agfm-tmp-not-ours").exists());
        assert_eq!(
            fs::read(payload_dir(dir.path()).join("keep.txt")).unwrap(),
            b"not ours"
        );
        let loaded = reopened.load_game_bundle("slot").unwrap();
        assert_eq!(loaded.host_payload, new_payload);
    }
}

#[test]
fn bundle_rejects_invalid_writes_and_external_slots_without_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    assert!(matches!(
        game.save_game_bundle("", None, "host", 0, b"x"),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        game.save_game_bundle("__safety_not_allowed", None, "host", 0, b"x"),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        game.save_game_bundle("slot", None, " host", 0, b"x"),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(
        !payload_dir(dir.path()).exists(),
        "invalid requests must not stage payloads"
    );

    game.begin_turn(10).unwrap();
    game.record_episode(EpisodeRequest::new(10, "still pending").episode_id("ev_pending"))
        .unwrap();
    assert!(matches!(
        game.save_game_bundle("slot", None, "host", 0, b"x"),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(!payload_dir(dir.path()).exists());
    game.discard_turn().unwrap();

    game.save_game("plain", None).unwrap();
    assert!(matches!(
        game.load_game_bundle("plain"),
        Err(MemoryError::InvalidInput(_))
    ));
    let external_payload = b"hello";
    let external = HostStateRef::new("external", 9).digest(digest_hex(external_payload));
    fs::create_dir_all(payload_dir(dir.path())).unwrap();
    fs::write(payload_path(dir.path(), external_payload), external_payload).unwrap();
    game.save_game_with_host_state("external", None, external.clone())
        .unwrap();
    assert_eq!(game.host_payload(&external).unwrap(), None);
    assert!(matches!(
        game.load_game_bundle("external"),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(game.take_recovery_report().is_none());
    assert_eq!(
        game.get_save("external").unwrap().host_state,
        Some(external.clone())
    );
    let legacy = game.load_game("external").unwrap();
    assert_eq!(legacy.host_state, Some(external));
}

#[test]
fn pending_host_apply_blocks_direct_hub_mutations_before_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let mut game = GameMemory::open(dir.path()).unwrap();
    game.register_actor("alice", "Alice").unwrap();
    game.begin_turn(10).unwrap();
    game.remember(
        RememberRequest::new("The bridge hides a secret", "world")
            .doc_id("bridge")
            .importance(1),
    )
    .unwrap();
    game.commit_turn().unwrap();
    game.save_game_bundle("slot", None, "host", 1, b"host state")
        .unwrap();
    game.load_game_bundle("slot").unwrap();
    assert!(game.pending_host_apply().is_some());
    let before = stored_knowledge_bytes(dir.path());

    // maintain 过去会先写 MemoryHub 生命周期，再在最终 state 写入时才被门禁拒绝。
    let policy = MaintenancePolicy::new(LifecyclePolicy::new(1).archive_at_or_below(1));
    let maintenance = game.maintain(&policy);
    assert!(
        matches!(&maintenance, Err(MemoryError::InvalidInput(_))),
        "unexpected maintain result: {maintenance:?}; pending_after={:?}",
        game.pending_host_apply()
    );
    // host_confirm_knowledge 过去直接写 Hub，完全不经过 state 写入门禁。
    assert!(matches!(
        game.host_confirm_knowledge("bridge"),
        Err(MemoryError::InvalidInput(_))
    ));
    assert_eq!(
        stored_knowledge_bytes(dir.path()),
        before,
        "rejected operations must not change any committed knowledge file"
    );
    assert!(game.pending_host_apply().is_some());
    assert_eq!(
        game.recall_for("alice", &ai_game_for_memory::RecallOptions::world("bridge"))
            .unwrap()
            .knowledge
            .len(),
        1
    );

    game.acknowledge_host_applied().unwrap();
    let confirmed = game.host_confirm_knowledge("bridge").unwrap();
    assert!(confirmed.verified);
    game.maintain(&policy).unwrap();
}
