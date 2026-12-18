use ai_game_for_memory::{
    EpisodeRequest, EpisodeSearchOptions, Evidence, MemoryError, MemoryHub, RememberRequest,
    RememberStatus,
};
use serde_json::json;

const ELLIE_SCOPE: &str = "save:slot-1/npc:ellie";

#[test]
fn episode_round_trip_filters_and_persistent_search() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();

    let promise = hub
        .record_episode(
            EpisodeRequest::new(120, "老约翰在酒馆答应今晚把仓库钥匙交给 Ellie")
                .episode_id("evt_tavern_promise")
                .kind("promise")
                .scope(ELLIE_SCOPE)
                .participants(["老约翰", "Ellie"])
                .location("酒馆")
                .importance(5)
                .tag("主线")
                .source("dialogue-turn-42")
                .details(json!({"item": "仓库钥匙", "promise": true})),
        )
        .unwrap();
    assert_eq!(promise.summary, "老约翰在酒馆答应今晚把仓库钥匙交给 Ellie");
    assert_eq!(promise.details.as_ref().unwrap()["item"], "仓库钥匙");
    assert!(!promise.recorded_at.is_empty());

    let patrol = hub
        .record_episode(
            EpisodeRequest::new(300, "守卫在西门发现一串新脚印")
                .episode_id("evt_west_gate")
                .kind("observation")
                .scope(ELLIE_SCOPE)
                .participant("守卫")
                .location("西门")
                .importance(2),
        )
        .unwrap();

    // 同一事件文本在不同作用域是独立记录，不能被 Ellie 的检索看到。
    let private = hub
        .record_episode(
            EpisodeRequest::new(121, "老约翰在酒馆答应把仓库钥匙交给 Ellie")
                .episode_id("evt_mallory_rumor")
                .kind("promise")
                .scope("save:slot-1/npc:mallory")
                .participants(["老约翰", "Ellie"])
                .location("酒馆")
                .importance(5),
        )
        .unwrap();
    assert_eq!(hub.episode_count(), 3);
    assert_eq!(
        hub.episode_stats().get(ELLIE_SCOPE),
        Some(&2),
        "统计按原始作用域分组"
    );

    let hits = hub
        .search_episodes(
            "老约翰 酒馆 仓库钥匙",
            &EpisodeSearchOptions::default().scope(ELLIE_SCOPE),
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].episode.episode_id, "evt_tavern_promise");
    assert!(hits[0].score > 0.0);
    assert_eq!(hits[0].snippet, promise.summary);

    let by_participants = hub
        .search_episodes(
            "",
            &EpisodeSearchOptions::default()
                .scope("  SAVE:Slot-1/NPC:Ellie ")
                .participants(["ELLIE", "老约翰"]),
        )
        .unwrap();
    assert_eq!(by_participants.len(), 1);
    assert_eq!(by_participants[0].episode.episode_id, promise.episode_id);

    let filtered = hub
        .search_episodes(
            "",
            &EpisodeSearchOptions::default()
                .scope(ELLIE_SCOPE)
                .location("酒馆")
                .kind("PROMISE")
                .min_importance(4)
                .game_time_range(100, 120),
        )
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].episode.episode_id, promise.episode_id);
    assert_eq!(filtered[0].score, 0.0);

    let newest = hub
        .search_episodes("", &EpisodeSearchOptions::default().scope(ELLIE_SCOPE))
        .unwrap();
    assert_eq!(newest.len(), 2);
    assert_eq!(newest[0].episode.episode_id, patrol.episode_id);
    assert_eq!(newest[1].episode.episode_id, promise.episode_id);
    let limited = hub
        .search_episodes(
            "",
            &EpisodeSearchOptions::default().scope(ELLIE_SCOPE).top_k(1),
        )
        .unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].episode.episode_id, patrol.episode_id);

    let listed = hub.list_episodes(Some("save:slot-1/NPC:ELLIE"));
    assert_eq!(
        listed
            .iter()
            .map(|episode| episode.episode_id.as_str())
            .collect::<Vec<_>>(),
        ["evt_tavern_promise", "evt_west_gate"]
    );
    assert_eq!(
        hub.list_episodes(Some("save:slot-1/npc:mallory"))[0].episode_id,
        private.episode_id
    );

    hub.close().unwrap();
    drop(hub);
    let reopened = MemoryHub::open(dir.path()).unwrap();
    assert_eq!(reopened.episode_count(), 3);
    let persisted = reopened.get_episode("evt_tavern_promise").unwrap();
    assert_eq!(persisted.details.as_ref().unwrap()["promise"], true);
    assert_eq!(persisted.importance, 5);
    assert_eq!(persisted.source.as_deref(), Some("dialogue-turn-42"));
    let hits = reopened
        .search_episodes(
            "今晚 仓库钥匙",
            &EpisodeSearchOptions::default().scope(ELLIE_SCOPE),
        )
        .unwrap();
    assert_eq!(hits[0].episode.episode_id, promise.episode_id);
}

#[test]
fn episode_validation_is_transactional_and_ids_never_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let original = hub
        .record_episode(
            EpisodeRequest::new(1, "原始事件")
                .episode_id("evt_fixed")
                .participant("Alice")
                .tag("Original"),
        )
        .unwrap();

    let invalid_requests = [
        EpisodeRequest::new(2, "   "),
        EpisodeRequest::new(2, "x").kind(" "),
        EpisodeRequest::new(2, "x").scope(""),
        EpisodeRequest::new(2, "x").importance(0),
        EpisodeRequest::new(2, "x").importance(6),
        EpisodeRequest::new(2, "x").participant(" "),
        EpisodeRequest::new(2, "x").tag(" "),
    ];
    for request in invalid_requests {
        assert!(matches!(
            hub.record_episode(request),
            Err(MemoryError::InvalidInput(_))
        ));
    }
    let duplicate = hub
        .record_episode(EpisodeRequest::new(99, "尝试覆盖").episode_id("evt_fixed"))
        .unwrap_err();
    assert!(matches!(duplicate, MemoryError::InvalidInput(_)));
    assert_eq!(hub.episode_count(), 1);
    assert_eq!(hub.get_episode("evt_fixed").unwrap(), &original);

    assert!(matches!(
        hub.search_episodes("", &EpisodeSearchOptions::default().top_k(0)),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        hub.search_episodes("", &EpisodeSearchOptions::default().game_time_range(10, 9)),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        hub.search_episodes("", &EpisodeSearchOptions::default().min_importance(0)),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(matches!(
        hub.search_episodes("", &EpisodeSearchOptions::default().participant("   ")),
        Err(MemoryError::InvalidInput(_))
    ));
    assert!(hub
        .search_episodes("!!! ...", &EpisodeSearchOptions::default())
        .unwrap()
        .is_empty());

    // 列表和空查询浏览按游戏时间递增，不依赖生成的随机 ID 字典序。
    let later = hub
        .record_episode(EpisodeRequest::new(5, "后发生的事件").participant("Alice"))
        .unwrap();
    let all = hub.list_episodes(None);
    assert_eq!(all[0].episode_id, "evt_fixed");
    assert_eq!(all[1].episode_id, later.episode_id);
    assert_eq!(
        hub.get_episode(&later.episode_id)
            .unwrap()
            .participants
            .as_slice(),
        ["Alice"]
    );
    assert!(later.episode_id.starts_with("ep_"));
    assert_eq!(later.episode_id.len(), 19);
}

#[test]
fn corrupt_episode_is_reported_and_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let episode = hub
        .record_episode(EpisodeRequest::new(7, "会被保留的坏文件").episode_id("evt_corrupt"))
        .unwrap();
    hub.record_episode(EpisodeRequest::new(8, "仍然可读的邻居").episode_id("evt_good"))
        .unwrap();
    let path = hub.workspace().join("episodes").join(format!(
        "{}.json",
        ai_game_for_memory::util::hashed_stem(&episode.episode_id, "episode")
    ));
    drop(hub);

    let damaged = b"{\"episode_id\": \"evt_corrupt\", truncated";
    std::fs::write(&path, damaged).unwrap();
    let mut reopened = MemoryHub::open(dir.path()).unwrap();
    assert!(reopened.get_episode("evt_corrupt").is_none());
    assert_eq!(reopened.episode_count(), 1);
    assert!(reopened.get_episode("evt_good").is_some());
    let report = reopened.doctor().unwrap();
    assert!(!report.healthy);
    assert!(report
        .issues
        .iter()
        .any(|issue| issue.layer == "episodes" && issue.path.ends_with(".json")));

    let error = reopened
        .record_episode(EpisodeRequest::new(9, "新正文").episode_id("evt_corrupt"))
        .unwrap_err();
    assert!(matches!(error, MemoryError::Corrupt(_)));
    assert_eq!(std::fs::read(&path).unwrap(), damaged);
    assert_eq!(reopened.episode_count(), 1);
    assert!(reopened.remove_episode("evt_corrupt").unwrap());
    assert!(!path.exists());
    assert!(!reopened.remove_episode("evt_corrupt").unwrap());
    assert!(reopened.doctor().unwrap().healthy);
}

#[test]
fn removing_and_clearing_episodes_keeps_index_and_disk_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let scope = "save:slot-2";
    let path;
    {
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        let one = hub
            .record_episode(
                EpisodeRequest::new(1, "第一条事件")
                    .episode_id("evt_one")
                    .scope(scope),
            )
            .unwrap();
        path = hub.workspace().join("episodes").join(format!(
            "{}.json",
            ai_game_for_memory::util::hashed_stem(&one.episode_id, "episode")
        ));
        hub.record_episode(
            EpisodeRequest::new(2, "第二条事件")
                .episode_id("evt_two")
                .scope(scope),
        )
        .unwrap();

        assert!(hub.remove_episode("evt_one").unwrap());
        assert!(!hub.remove_episode("evt_one").unwrap());
        assert!(hub.get_episode("evt_one").is_none());
        assert!(!path.exists());
        assert_eq!(hub.episode_count(), 1);
        let hits = hub
            .search_episodes("第一条", &EpisodeSearchOptions::default())
            .unwrap();
        assert!(hits.iter().all(|hit| hit.episode.episode_id != "evt_one"));

        hub.close().unwrap();
    }
    {
        let reopened = MemoryHub::open(dir.path()).unwrap();
        assert_eq!(reopened.episode_count(), 1);
        assert!(reopened.get_episode("evt_one").is_none());
    }

    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.record_episode(EpisodeRequest::new(3, "第三条事件").scope(scope))
        .unwrap();
    hub.add_to_context("清空事务的上下文", "test").unwrap();
    assert_eq!(hub.stats().unwrap().episodes, 2);
    assert_eq!(hub.episode_stats().get(scope), Some(&2));
    let removed_files = hub.clear_all().unwrap();
    assert!(
        removed_files >= 3,
        "两条事件与 context_state.json 都计入删除"
    );
    assert_eq!(hub.episode_count(), 0);
    assert!(hub.episode_stats().is_empty());
    assert!(hub.list_episodes(None).is_empty());
    assert!(hub
        .search_episodes("", &EpisodeSearchOptions::default())
        .unwrap()
        .is_empty());
    assert!(dir.path().join("episodes").is_dir());
    assert!(std::fs::read_dir(dir.path().join("episodes"))
        .unwrap()
        .next()
        .is_none());
    drop(hub);
    let reopened = MemoryHub::open(dir.path()).unwrap();
    assert_eq!(reopened.episode_count(), 0);
}

#[test]
fn episodes_consolidate_into_knowledge_with_accumulated_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let first = hub
        .record_episode(
            EpisodeRequest::new(10, "酒馆里老约翰答应给 Ellie 钥匙").episode_id("evt_promise"),
        )
        .unwrap();
    let second = hub
        .record_episode(EpisodeRequest::new(11, "Ellie 记下老约翰的承诺").episode_id("evt_ack"))
        .unwrap();

    let request = RememberRequest::new("老约翰答应把仓库钥匙交给 Ellie", "world_facts")
        .doc_id("k_promise")
        .source("dialogue")
        .evidence(Evidence::new("dialogue", "turn-42"));
    let first_result = hub
        .remember_from_episode(&first.episode_id, request.clone())
        .unwrap();
    assert_eq!(first_result.status, RememberStatus::Created);
    let doc = first_result.doc.unwrap();
    assert_eq!(doc.revision, 1);
    assert!(!doc.verified);
    assert_eq!(doc.evidence.len(), 2);
    assert!(doc
        .evidence
        .iter()
        .any(|evidence| evidence.kind == "dialogue" && evidence.reference == "turn-42"));
    let linked = doc
        .evidence
        .iter()
        .find(|evidence| evidence.kind == "episode" && evidence.reference == "evt_promise")
        .unwrap();
    assert_eq!(linked.at.as_deref(), Some(first.recorded_at.as_str()));

    // 同样正文由第二个事件再次巩固：remember 仍返回 Unchanged，但证据链要补齐。
    let second_result = hub
        .remember_from_episode(&second.episode_id, request)
        .unwrap();
    assert_eq!(second_result.status, RememberStatus::Unchanged);
    let doc = second_result.doc.unwrap();
    assert_eq!(doc.revision, 2);
    assert_eq!(doc.evidence.len(), 3, "原证据保留，两个事件各一条");
    for id in ["evt_promise", "evt_ack"] {
        assert!(doc
            .evidence
            .iter()
            .any(|evidence| evidence.kind == "episode" && evidence.reference == id));
    }

    let repeated = hub
        .remember_from_episode(
            &second.episode_id,
            RememberRequest::new("老约翰答应把仓库钥匙交给 Ellie", "world_facts"),
        )
        .unwrap();
    assert_eq!(repeated.status, RememberStatus::Unchanged);
    let doc = repeated.doc.unwrap();
    assert_eq!(doc.revision, 2, "证据已存在时不重复升版本");
    assert_eq!(doc.evidence.len(), 3);
    assert!(hub.get_knowledge("k_promise").is_some());

    let missing = hub
        .remember_from_episode(
            "evt_missing",
            RememberRequest::new("不存在的事件", "world_facts"),
        )
        .unwrap_err();
    assert!(matches!(missing, MemoryError::NotFound(_)));
    assert_eq!(hub.knowledge_stats().get("world_facts"), Some(&1));
}
