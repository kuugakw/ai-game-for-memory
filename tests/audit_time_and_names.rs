use std::fs;
use std::path::Path;

use ai_game_for_memory::{
    BehaviorStatus, EpisodeRequest, EpisodeSearchOptions, MemoryHub, RememberRequest, SnapshotMeta,
};
use serde_json::{json, Value};

fn rewrite_json(path: &Path, edit: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    edit(&mut value);
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
}

fn rewrite_snapshot(meta: &SnapshotMeta, new_id: &str, timestamp: &str) {
    let mut value: Value = serde_json::from_slice(&fs::read(&meta.file_path).unwrap()).unwrap();
    value["snapshot_id"] = json!(new_id);
    value["timestamp"] = json!(timestamp);
    let next = meta
        .file_path
        .parent()
        .unwrap()
        .join(format!("{new_id}.json"));
    fs::write(&next, serde_json::to_vec(&value).unwrap()).unwrap();
    if next != meta.file_path {
        fs::remove_file(&meta.file_path).unwrap();
    }
}

#[test]
fn snapshot_prefix_and_list_rank_absolute_time_before_name_conflict_ordinal() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let a = hub
        .create_snapshot("snap-a", Some(json!({"which": "A"})), false, None)
        .unwrap();
    let b = hub
        .create_snapshot("snap-b", Some(json!({"which": "B"})), false, None)
        .unwrap();
    let a_id = "snap-a_20261219_120000";
    let b_id = "snap-b_20261219_120000_2";
    // A 的实际时刻更晚（.900 > .100），但 B 的 ID 带名称冲突序号 _2。
    rewrite_snapshot(&a, a_id, "2026-12-19T12:00:00.900+00:00");
    rewrite_snapshot(&b, b_id, "2026-12-19T12:00:00.100+00:00");

    let listed = hub.list_snapshots().unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|meta| meta.snapshot_id.as_str())
            .collect::<Vec<_>>(),
        vec![b_id, a_id],
        "从旧到新必须按实际时刻：较早的 B 在前，较晚的 A 在后"
    );
    assert_eq!(listed.last().unwrap().snapshot_id, a_id);
    assert_eq!(
        hub.load_snapshot("snap-").unwrap().unwrap().state["which"],
        "A",
        "ID 前缀取最新必须选中毫秒更晚的 A，而不是带 _2 的 B"
    );
}

#[test]
fn episode_sorting_uses_absolute_time_across_utc_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let a = hub
        .record_episode(
            EpisodeRequest::new(5, "同时发生的两件事")
                .episode_id("evt_a")
                .importance(3),
        )
        .unwrap();
    let b = hub
        .record_episode(
            EpisodeRequest::new(5, "同时发生的两件事")
                .episode_id("evt_b")
                .importance(3),
        )
        .unwrap();
    for (episode, recorded_at) in [
        (&a, "2026-12-20T08:30:00.100+08:00"),
        (&b, "2026-12-20T00:30:00.900+00:00"),
    ] {
        let path = hub.workspace().join("episodes").join(format!(
            "{}.json",
            ai_game_for_memory::util::hashed_stem(&episode.episode_id, "episode")
        ));
        rewrite_json(&path, |value| value["recorded_at"] = json!(recorded_at));
    }
    hub.close().unwrap();
    drop(hub);

    let hub = MemoryHub::open(dir.path()).unwrap();
    let listed = hub.list_episodes(None);
    assert_eq!(
        listed
            .iter()
            .map(|episode| episode.episode_id.as_str())
            .collect::<Vec<_>>(),
        vec!["evt_a", "evt_b"],
        "A 是更早的绝对时刻（00:30:00.100Z），尽管它的字面偏移是 +08:00"
    );
    let recent = hub
        .search_episodes("", &EpisodeSearchOptions::default())
        .unwrap();
    assert_eq!(
        recent
            .iter()
            .map(|hit| hit.episode.episode_id.as_str())
            .collect::<Vec<_>>(),
        vec!["evt_b", "evt_a"],
        "空查询近期优先必须把较晚的 B 排在前面"
    );
    let lexical = hub
        .search_episodes("同时发生", &EpisodeSearchOptions::default().top_k(10))
        .unwrap();
    assert_eq!(
        lexical
            .iter()
            .map(|hit| hit.episode.episode_id.as_str())
            .collect::<Vec<_>>(),
        vec!["evt_b", "evt_a"],
        "同分检索的保存时间倒序也必须按绝对时刻"
    );
}

#[test]
fn long_snapshot_names_and_explicit_ids_persist_with_bounded_file_names() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let long = "a".repeat(250);

    let snapshot = hub
        .create_snapshot(&long, Some(json!({"ok": true})), false, None)
        .unwrap();
    assert!(snapshot.file_path.exists());
    assert!(
        snapshot
            .file_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .len()
            <= 255
    );
    assert_eq!(
        hub.load_snapshot(&long).unwrap().unwrap().snapshot_id,
        snapshot.snapshot_id
    );

    let doc_id = "d".repeat(250);
    hub.remember(RememberRequest::new("long id knowledge", "lore").doc_id(&doc_id))
        .unwrap();
    assert!(hub.get_knowledge(&doc_id).is_some());

    let episode_id = "e".repeat(250);
    hub.record_episode(EpisodeRequest::new(1, "long id episode").episode_id(&episode_id))
        .unwrap();
    assert!(hub.get_episode(&episode_id).is_some());

    let behavior_id = "b".repeat(250);
    hub.register_behavior(
        &behavior_id,
        "pattern",
        "description",
        BehaviorStatus::InProgress,
    )
    .unwrap();
    assert!(hub.get_behavior(&behavior_id).is_some());

    for layer in ["knowledge", "episodes", "workflow/behaviors"] {
        let mut stack = vec![hub.workspace().join(layer)];
        while let Some(path) = stack.pop() {
            for entry in fs::read_dir(&path).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    stack.push(entry.path());
                } else {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    assert!(
                        name.len() <= 255,
                        "{} 的组件过长: {name}",
                        entry.path().display()
                    );
                }
            }
        }
    }
}
