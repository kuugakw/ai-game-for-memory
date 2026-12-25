use std::fs;

use ai_game_for_memory::{
    Config, ContextState, EpisodeRequest, EpisodeSearchOptions, KnowledgeUpdate,
    LifecycleArchiveReason, LifecyclePolicy, LifecycleStatus, MemoryError, MemoryHub,
    RememberRequest, SearchOptions, StageOptions,
};

fn context_state(dir: &std::path::Path) -> ContextState {
    serde_json::from_slice(&fs::read(dir.join("context_state.json")).unwrap()).unwrap()
}

#[test]
fn context_eviction_prefers_low_importance_over_newer_and_high_over_old() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::with_config(
        Config::new(dir.path())
            .with_context_max_tokens(24)
            .with_context_eviction_ratio(0.5),
    )
    .unwrap();
    hub.add_to_context_with_importance("LOW marker beta", "test", 1)
        .unwrap();
    hub.stage_action(
        "critical staged marker gamma",
        StageOptions::default().context_importance(5),
    )
    .unwrap();
    for index in 0..30 {
        hub.add_to_context_with_importance(
            &format!("medium filler message number {index}"),
            "test",
            3,
        )
        .unwrap();
    }
    let state = context_state(dir.path());
    let rendered = state
        .entries
        .iter()
        .map(|entry| entry.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered.contains("critical staged marker gamma"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("LOW marker beta"),
        "更高优先级条目必须能淘汰更旧 / 更新但低重要度条目：{rendered}"
    );
    assert!(state.current_tokens <= 24);
    assert_eq!(
        state.current_tokens,
        state
            .entries
            .iter()
            .map(|entry| entry.tokens)
            .sum::<usize>()
    );
    assert!(state
        .entries
        .iter()
        .all(|entry| (1..=5).contains(&entry.importance)));

    let staging_before = hub.read_all_staging().unwrap().len();
    let context_before = context_state(dir.path());
    let error = hub
        .stage_action(
            "invalid importance must not stage",
            StageOptions::default().context_importance(0),
        )
        .unwrap_err();
    assert!(matches!(error, MemoryError::InvalidInput(_)));
    assert_eq!(hub.read_all_staging().unwrap().len(), staging_before);
    assert_eq!(context_state(dir.path()), context_before);
    assert!(matches!(
        hub.add_to_context_with_importance("bad", "test", 6),
        Err(MemoryError::InvalidInput(_))
    ));
}

#[test]
fn knowledge_decay_archives_softly_and_reinforcement_resets_the_clock() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.remember(
        RememberRequest::new("Dormant lantern clue", "lore")
            .doc_id("low")
            .importance(1)
            .valid_from(0),
    )
    .unwrap();
    hub.remember(
        RememberRequest::new("Ancient high value lore", "lore")
            .doc_id("high")
            .importance(5)
            .valid_from(0),
    )
    .unwrap();
    hub.remember(
        RememberRequest::new("Pinned fragile memory", "lore")
            .doc_id("pin")
            .importance(1)
            .valid_from(0),
    )
    .unwrap();
    let pinned = hub
        .update_knowledge_metadata("pin", KnowledgeUpdate::new().pinned(true))
        .unwrap();
    assert_eq!(pinned.revision, 2);
    let error = hub
        .update_knowledge_metadata("pin", KnowledgeUpdate::new().importance(0))
        .unwrap_err();
    assert!(matches!(error, MemoryError::InvalidInput(_)));
    assert_eq!(hub.get_knowledge("pin").unwrap().importance, 1);

    let policy = LifecyclePolicy::new(10);
    let early = hub.apply_memory_lifecycle(9, policy).unwrap();
    assert!(early.archived_knowledge.is_empty());
    assert_eq!(early.skipped_pinned_knowledge, 1);
    assert_eq!(early.active_knowledge, 3);

    let report = hub.apply_memory_lifecycle(10, policy).unwrap();
    assert_eq!(report.game_time, 10);
    assert_eq!(report.active_knowledge, 2);
    assert_eq!(report.skipped_pinned_knowledge, 1);
    assert_eq!(report.archived_knowledge.len(), 1);
    let archived = &report.archived_knowledge[0];
    assert_eq!(archived.id, "low");
    assert_eq!(archived.reason, LifecycleArchiveReason::Decayed);
    assert_eq!(archived.effective_importance, 1);
    assert_eq!(archived.decay_steps, 1);
    let low = hub.get_knowledge("low").unwrap();
    assert_eq!(low.status, LifecycleStatus::Archived);
    assert_eq!(low.importance, 1, "衰减是计算值，不写回原始重要度");
    assert_eq!(low.revision, 2);
    assert_eq!(low.changes.last().unwrap().reason, "lifecycle_decayed");
    assert_eq!(
        hub.get_knowledge("high").unwrap().status,
        LifecycleStatus::Active
    );
    assert_eq!(
        hub.get_knowledge("pin").unwrap().status,
        LifecycleStatus::Active
    );
    assert!(hub
        .search("Dormant", &SearchOptions::default())
        .unwrap()
        .is_empty());
    let archived_hits = hub
        .search("Dormant", &SearchOptions::default().include_archived(true))
        .unwrap();
    assert_eq!(archived_hits.len(), 1);
    assert_eq!(archived_hits[0].status, LifecycleStatus::Archived);
    assert_eq!(
        hub.list_knowledge(None).len(),
        3,
        "归档不删除，列表仍可体检"
    );

    let reinforced = hub.reinforce_knowledge("low", 10).unwrap();
    assert_eq!(reinforced.status, LifecycleStatus::Active);
    assert_eq!(reinforced.importance, 2);
    assert_eq!(reinforced.reinforcement_count, 1);
    assert_eq!(reinforced.last_reinforced_at, Some(10));
    assert_eq!(reinforced.revision, 3);
    assert_eq!(reinforced.changes.last().unwrap().reason, "reinforced");
    assert_eq!(
        hub.search("Dormant", &SearchOptions::default())
            .unwrap()
            .len(),
        1
    );
    assert!(matches!(
        hub.reinforce_knowledge("low", 9),
        Err(MemoryError::InvalidInput(_))
    ));

    let second = hub.apply_memory_lifecycle(30, policy).unwrap();
    let low_item = second
        .archived_knowledge
        .iter()
        .find(|item| item.id == "low")
        .unwrap();
    assert_eq!(
        low_item.decay_steps, 2,
        "重新强化的时间锚点是 10，不是创建时间 0"
    );
    assert_eq!(low_item.effective_importance, 1);
    let final_low = hub.get_knowledge("low").unwrap();
    assert_eq!(final_low.status, LifecycleStatus::Archived);
    assert_eq!(final_low.importance, 2);
    assert_eq!(final_low.reinforcement_count, 1);
    assert_eq!(final_low.last_reinforced_at, Some(10));

    let third = hub.apply_memory_lifecycle(100, policy).unwrap();
    assert_eq!(
        hub.get_knowledge("high").unwrap().status,
        LifecycleStatus::Archived
    );
    assert!(third
        .archived_knowledge
        .iter()
        .any(|item| item.id == "high" && item.effective_importance == 1));
    assert_eq!(
        hub.get_knowledge("pin").unwrap().status,
        LifecycleStatus::Active,
        "pinned 永不被自动生命周期归档"
    );
    assert_eq!(third.skipped_pinned_knowledge, 1);

    hub.close().unwrap();
    drop(hub);
    let mut reopened = MemoryHub::open(dir.path()).unwrap();
    let stored = reopened.get_knowledge("low").unwrap();
    assert_eq!(stored.status, LifecycleStatus::Archived);
    assert_eq!(stored.reinforcement_count, 1);
    assert_eq!(stored.last_reinforced_at, Some(10));
    assert!(reopened
        .search("Dormant", &SearchOptions::default())
        .unwrap()
        .is_empty());
    let reactivated = reopened.reinforce_knowledge("low", 100).unwrap();
    assert_eq!(reactivated.status, LifecycleStatus::Active);
    assert_eq!(reactivated.importance, 3);
    assert_eq!(reactivated.reinforcement_count, 2);

    let manual = reopened
        .update_knowledge_metadata("pin", KnowledgeUpdate::new().archive())
        .unwrap();
    assert_eq!(manual.status, LifecycleStatus::Archived);
    assert_eq!(manual.revision, 3);
    let manual = reopened
        .update_knowledge_metadata("pin", KnowledgeUpdate::new().activate())
        .unwrap();
    assert_eq!(manual.status, LifecycleStatus::Active);
    assert_eq!(manual.revision, 4);
}

#[test]
fn episode_decay_and_reinforcement_are_persistent_and_respect_pinning() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    for (id, summary, importance, pinned) in [
        ("ep_low", "ancient lantern promise", 1u8, false),
        ("ep_high", "ancient crown ceremony", 5, false),
        ("ep_pin", "ancient vows remembered", 1, true),
    ] {
        hub.record_episode(
            EpisodeRequest::new(0, summary)
                .episode_id(id)
                .importance(importance)
                .pinned(pinned),
        )
        .unwrap();
    }
    let policy = LifecyclePolicy::new(10);
    let report = hub.apply_memory_lifecycle(10, policy).unwrap();
    assert_eq!(report.archived_episodes.len(), 1);
    assert_eq!(report.archived_episodes[0].id, "ep_low");
    assert_eq!(
        report.archived_episodes[0].reason,
        LifecycleArchiveReason::Decayed
    );
    assert_eq!(report.skipped_pinned_episodes, 1);
    assert_eq!(report.active_episodes, 2);
    assert_eq!(
        hub.get_episode("ep_low").unwrap().status,
        LifecycleStatus::Archived
    );
    assert_eq!(
        hub.get_episode("ep_high").unwrap().status,
        LifecycleStatus::Active
    );
    assert_eq!(
        hub.get_episode("ep_pin").unwrap().status,
        LifecycleStatus::Active
    );
    assert!(hub
        .search_episodes("lantern", &EpisodeSearchOptions::default())
        .unwrap()
        .is_empty());
    let archived = hub
        .search_episodes(
            "lantern",
            &EpisodeSearchOptions::default().include_archived(true),
        )
        .unwrap();
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].episode.status, LifecycleStatus::Archived);
    assert_eq!(hub.list_episodes(None).len(), 3, "软归档不删除 Episode");

    let reinforced = hub.reinforce_episode("ep_low", 10).unwrap();
    assert_eq!(reinforced.status, LifecycleStatus::Active);
    assert_eq!(reinforced.importance, 2);
    assert_eq!(reinforced.reinforcement_count, 1);
    assert_eq!(reinforced.last_reinforced_at, Some(10));
    assert_eq!(
        hub.search_episodes("lantern", &EpisodeSearchOptions::default())
            .unwrap()
            .len(),
        1
    );
    assert!(matches!(
        hub.reinforce_episode("ep_low", 9),
        Err(MemoryError::InvalidInput(_))
    ));

    let second = hub.apply_memory_lifecycle(20, policy).unwrap();
    assert!(second
        .archived_episodes
        .iter()
        .any(|item| item.id == "ep_low" && item.decay_steps == 1));
    assert_eq!(
        hub.get_episode("ep_low").unwrap().status,
        LifecycleStatus::Archived
    );
    assert_eq!(
        hub.get_episode("ep_high").unwrap().status,
        LifecycleStatus::Active
    );
    hub.close().unwrap();
    drop(hub);

    let mut reopened = MemoryHub::open(dir.path()).unwrap();
    let stored = reopened.get_episode("ep_low").unwrap();
    assert_eq!(stored.status, LifecycleStatus::Archived);
    assert_eq!(stored.reinforcement_count, 1);
    assert_eq!(stored.last_reinforced_at, Some(10));
    assert_eq!(stored.importance, 2);
    let active = reopened.reinforce_episode("ep_low", 20).unwrap();
    assert_eq!(active.status, LifecycleStatus::Active);
    assert_eq!(active.importance, 3);
    assert_eq!(active.reinforcement_count, 2);
}

#[test]
fn expiry_archives_only_when_policy_says_so_and_invalid_policy_is_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    for (id, text, until, importance, pinned) in [
        ("expired", "bridge collapses noon", 10i64, 5u8, false),
        ("expired_pin", "ceremony crowns monarch", 10, 5, true),
        ("still_valid", "weather mountain forecast", 100, 3, false),
    ] {
        hub.remember(
            RememberRequest::new(text, "lore")
                .doc_id(id)
                .valid_from(0)
                .valid_until(until)
                .importance(importance)
                .pinned(pinned),
        )
        .unwrap();
    }

    let keep_expired = LifecyclePolicy::new(1000)
        .archive_at_or_below(0)
        .archive_expired(false);
    let report = hub.apply_memory_lifecycle(11, keep_expired).unwrap();
    assert!(report.archived_knowledge.is_empty());
    assert_eq!(report.active_knowledge, 3);
    assert_eq!(
        hub.get_knowledge("expired").unwrap().status,
        LifecycleStatus::Active
    );
    assert!(hub
        .search("bridge", &SearchOptions::default().as_of(11))
        .unwrap()
        .is_empty());

    for invalid in [
        LifecyclePolicy::new(0),
        LifecyclePolicy::new(10).archive_at_or_below(6),
    ] {
        let error = hub.apply_memory_lifecycle(11, invalid).unwrap_err();
        assert!(matches!(error, MemoryError::InvalidInput(_)));
        assert_eq!(
            hub.get_knowledge("expired").unwrap().status,
            LifecycleStatus::Active
        );
        assert_eq!(
            hub.get_knowledge("expired_pin").unwrap().status,
            LifecycleStatus::Active
        );
    }

    let archive_expired = LifecyclePolicy::new(1000)
        .archive_at_or_below(0)
        .archive_expired(true);
    let report = hub.apply_memory_lifecycle(11, archive_expired).unwrap();
    assert_eq!(report.archived_knowledge.len(), 1);
    let item = &report.archived_knowledge[0];
    assert_eq!(item.id, "expired");
    assert_eq!(item.reason, LifecycleArchiveReason::Expired);
    assert_eq!(item.effective_importance, 5);
    assert_eq!(item.decay_steps, 0);
    assert_eq!(report.skipped_pinned_knowledge, 1);
    assert_eq!(report.active_knowledge, 2);
    assert_eq!(
        hub.get_knowledge("expired_pin").unwrap().status,
        LifecycleStatus::Active
    );
    assert_eq!(
        hub.get_knowledge("still_valid").unwrap().status,
        LifecycleStatus::Active
    );
    assert!(hub
        .search("bridge", &SearchOptions::default())
        .unwrap()
        .iter()
        .all(|hit| { hit.doc_id != "expired" }));
    let archived = hub
        .search("bridge", &SearchOptions::default().include_archived(true))
        .unwrap();
    assert!(archived.iter().any(|hit| {
        hit.doc_id == "expired"
            && hit.status == LifecycleStatus::Archived
            && hit.valid_until == Some(10)
    }));
    assert_eq!(hub.get_knowledge("expired").unwrap().revision, 2);
    assert!(hub.get_knowledge("expired").is_some(), "过期只是软归档");
}

#[test]
fn moving_valid_from_moves_the_fallback_decay_anchor_until_real_reinforcement() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    let created = hub
        .remember(
            RememberRequest::new("The future oath binds the gate", "lore")
                .doc_id("future_oath")
                .importance(1)
                .valid_from(0),
        )
        .unwrap()
        .doc
        .unwrap();
    assert_eq!(created.last_reinforced_at, None);
    assert_eq!(created.lifecycle_anchor(), Some(0));

    let moved = hub
        .update_knowledge_metadata("future_oath", KnowledgeUpdate::new().valid_from(100))
        .unwrap();
    assert_eq!(moved.last_reinforced_at, None);
    assert_eq!(moved.lifecycle_anchor(), Some(100));
    let policy = LifecyclePolicy::new(10).archive_at_or_below(1);
    let at_start = hub.apply_memory_lifecycle(100, policy).unwrap();
    assert!(
        at_start.archived_knowledge.is_empty(),
        "valid_from=100 must not cause decay before it takes effect"
    );
    assert_eq!(
        hub.get_knowledge("future_oath").unwrap().status,
        LifecycleStatus::Active
    );
    let after_interval = hub.apply_memory_lifecycle(110, policy).unwrap();
    assert_eq!(after_interval.archived_knowledge.len(), 1);
    assert_eq!(after_interval.archived_knowledge[0].decay_steps, 1);

    // 真实强化仍拥有更高优先级，不会被之后的 valid_from 修正改写。
    hub.reinforce_knowledge("future_oath", 110).unwrap();
    let reinforced = hub
        .update_knowledge_metadata("future_oath", KnowledgeUpdate::new().valid_from(500))
        .unwrap();
    assert_eq!(reinforced.last_reinforced_at, Some(110));
    assert_eq!(reinforced.lifecycle_anchor(), Some(110));
}
