use ai_game_for_memory::{
    Config, ConsolidationOutcome, ConsolidationPolicy, EpisodeRequest, LifecyclePolicy,
    LifecycleStatus, MemoryError, MemoryHub, RememberRequest,
};

fn record(
    hub: &mut MemoryHub,
    id: &str,
    game_time: i64,
    kind: &str,
    importance: u8,
    summary: &str,
) {
    hub.record_episode(
        EpisodeRequest::new(game_time, summary)
            .episode_id(id)
            .kind(kind)
            .importance(importance),
    )
    .unwrap();
}

#[test]
fn policy_filters_consolidates_and_retries_idempotently_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    hub.record_episode(
        EpisodeRequest::new(10, "Alice promised to return the silver key at sunset")
            .episode_id("ep_match")
            .kind("promise")
            .importance(5)
            .tag("alice")
            .tag("promise"),
    )
    .unwrap();
    // 同文 Episode 会复用同一条知识并累积证据，不是重复创建。
    hub.record_episode(
        EpisodeRequest::new(20, "Alice promised to return the silver key at sunset")
            .episode_id("ep_echo")
            .kind("promise")
            .importance(5),
    )
    .unwrap();
    record(
        &mut hub,
        "ep_low",
        11,
        "promise",
        3,
        "Bob mentioned the weather was warm",
    );
    record(
        &mut hub,
        "ep_kind",
        12,
        "observation",
        5,
        "A bird flew over the old gate",
    );
    record(
        &mut hub,
        "ep_future",
        200,
        "promise",
        5,
        "A future promise about a bridge",
    );

    for invalid in [
        ConsolidationPolicy::new(" "),
        ConsolidationPolicy::new("episode_summary").min_importance(0),
        ConsolidationPolicy::new("episode_summary").min_importance(6),
        ConsolidationPolicy::new("episode_summary").scope(" "),
        ConsolidationPolicy::new("episode_summary").episode_kind(" "),
        ConsolidationPolicy::new("episode_summary").game_time_range(20, 10),
        ConsolidationPolicy::new("episode_summary").max_items(0),
    ] {
        assert!(matches!(
            hub.consolidate_episodes(&invalid),
            Err(MemoryError::InvalidInput(_))
        ));
    }
    assert!(hub.list_knowledge(None).is_empty());

    let policy = ConsolidationPolicy::new("episode_summary")
        .min_importance(4)
        .episode_kind("promise")
        .game_time_range(0, 100)
        .max_items(10);
    let report = hub.consolidate_episodes(&policy).unwrap();
    assert_eq!(report.scanned_episodes, 5);
    assert_eq!(report.skipped_by_policy, 3);
    assert_eq!(report.skipped_archived, 0);
    assert_eq!(report.items.len(), 2);
    assert_eq!(report.created, 1);
    assert_eq!(report.linked_existing, 1);
    assert_eq!(report.updated, 0);
    assert_eq!(report.needs_confirmation, 0);
    assert_eq!(report.already_linked, 0);
    assert_eq!(report.deferred_by_limit, 0);
    assert_eq!(report.items[0].episode_id, "ep_match");
    assert_eq!(report.items[0].outcome, ConsolidationOutcome::Created);
    assert_eq!(report.items[1].episode_id, "ep_echo");
    assert_eq!(
        report.items[1].outcome,
        ConsolidationOutcome::LinkedExisting
    );
    let doc_id = report.items[0].doc_id.clone().unwrap();
    assert_eq!(report.items[1].doc_id.as_deref(), Some(doc_id.as_str()));
    let doc = hub.get_knowledge(&doc_id).unwrap();
    assert_eq!(
        doc.text,
        "Alice promised to return the silver key at sunset"
    );
    assert_eq!(doc.category, "episode_summary");
    assert_eq!(doc.scope, "world");
    assert_eq!(doc.importance, 5);
    assert_eq!(doc.source, "episode:ep_match");
    assert!(doc.tags.contains(&"alice".to_string()));
    assert!(doc.tags.contains(&"promise".to_string()));
    assert_eq!(doc.status, LifecycleStatus::Active);
    let evidence_refs: Vec<&str> = doc
        .evidence
        .iter()
        .filter(|evidence| evidence.kind == "episode")
        .map(|evidence| evidence.reference.as_str())
        .collect();
    assert_eq!(evidence_refs, vec!["ep_match", "ep_echo"]);
    assert!(!hub
        .search("silver key sunset", &Default::default())
        .unwrap()
        .is_empty());
    let revision = doc.revision;

    let repeat = hub.consolidate_episodes(&policy).unwrap();
    assert_eq!(repeat.scanned_episodes, 5);
    assert_eq!(repeat.already_linked, 2);
    assert_eq!(repeat.skipped_by_policy, 3);
    assert!(repeat.items.is_empty());
    assert_eq!(repeat.created, 0);
    assert_eq!(hub.list_knowledge(None).len(), 1);
    assert_eq!(hub.get_knowledge(&doc_id).unwrap().revision, revision);

    hub.close().unwrap();
    drop(hub);
    let mut reopened = MemoryHub::open(dir.path()).unwrap();
    let after_restart = reopened.consolidate_episodes(&policy).unwrap();
    assert_eq!(after_restart.already_linked, 2);
    assert!(after_restart.items.is_empty());
    assert_eq!(reopened.list_knowledge(None).len(), 1);
    let stored = reopened.get_knowledge(&doc_id).unwrap();
    assert_eq!(stored.evidence.len(), 2);
    assert_eq!(stored.revision, revision);
}

#[test]
fn similar_episode_requires_host_confirmation_and_never_silently_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub =
        MemoryHub::with_config(Config::new(dir.path()).with_conflict_threshold(0.5)).unwrap();
    hub.remember(
        RememberRequest::new("Alice will meet Bob at noon", "episode_summary")
            .doc_id("existing")
            .verified(true),
    )
    .unwrap();
    hub.record_episode(
        EpisodeRequest::new(5, "Alice will meet Bob at noon today")
            .episode_id("ep_ambiguous")
            .kind("promise")
            .importance(5),
    )
    .unwrap();
    let policy = ConsolidationPolicy::new("episode_summary").min_importance(4);
    for _ in 0..2 {
        let report = hub.consolidate_episodes(&policy).unwrap();
        assert_eq!(report.created, 0);
        assert_eq!(report.needs_confirmation, 1);
        assert_eq!(report.items.len(), 1);
        assert_eq!(
            report.items[0].outcome,
            ConsolidationOutcome::NeedsConfirmation
        );
        assert!(report.items[0].similarity.is_some());
        assert!(report.items[0].conflict_reason.is_some());
        assert_eq!(report.already_linked, 0);
        let existing = hub.get_knowledge("existing").unwrap();
        assert_eq!(existing.text, "Alice will meet Bob at noon");
        assert_eq!(existing.revision, 1);
        assert!(existing.evidence.is_empty());
        assert!(hub.search("today", &Default::default()).unwrap().is_empty());
        assert_eq!(hub.list_knowledge(None).len(), 1);
    }

    // 宿主明确确认时才更新既有知识；之后自动巩固只看到已关联，不再次写入。
    let episode = hub.get_episode("ep_ambiguous").unwrap().clone();
    let confirmed = hub
        .remember_from_episode(
            "ep_ambiguous",
            RememberRequest::new(episode.summary, "episode_summary").confirm(true),
        )
        .unwrap();
    assert_eq!(
        confirmed.status,
        ai_game_for_memory::RememberStatus::Updated
    );
    let final_doc = confirmed.doc.unwrap();
    assert_eq!(final_doc.text, "Alice will meet Bob at noon today");
    assert!(final_doc
        .evidence
        .iter()
        .any(|evidence| evidence.kind == "episode" && evidence.reference == "ep_ambiguous"));
    let after_confirmation = hub.consolidate_episodes(&policy).unwrap();
    assert_eq!(after_confirmation.already_linked, 1);
    assert!(after_confirmation.items.is_empty());
    assert_eq!(after_confirmation.needs_confirmation, 0);
    assert_eq!(hub.list_knowledge(None).len(), 1);
}

#[test]
fn max_items_makes_batches_progress_and_archived_is_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    for (id, time, summary) in [
        ("ep_first", 0, "First lantern promise"),
        ("ep_second", 1, "Second bridge promise"),
        ("ep_third", 2, "Third tower promise"),
    ] {
        record(&mut hub, id, time, "promise", 5, summary);
    }
    let policy = ConsolidationPolicy::new("episode_summary").max_items(1);
    let first = hub.consolidate_episodes(&policy).unwrap();
    assert_eq!(first.created, 1);
    assert_eq!(first.deferred_by_limit, 2);
    assert_eq!(first.items[0].episode_id, "ep_first");
    let second = hub.consolidate_episodes(&policy).unwrap();
    assert_eq!(second.created, 1);
    assert_eq!(second.already_linked, 1);
    assert_eq!(second.deferred_by_limit, 1);
    assert_eq!(second.items[0].episode_id, "ep_second");
    let third = hub.consolidate_episodes(&policy).unwrap();
    assert_eq!(third.created, 1);
    assert_eq!(third.already_linked, 2);
    assert_eq!(third.deferred_by_limit, 0);
    assert_eq!(third.items[0].episode_id, "ep_third");
    let done = hub.consolidate_episodes(&policy).unwrap();
    assert_eq!(done.already_linked, 3);
    assert!(done.items.is_empty());
    assert_eq!(hub.list_knowledge(None).len(), 3);

    let archive_dir = tempfile::tempdir().unwrap();
    let mut archived_hub = MemoryHub::open(archive_dir.path()).unwrap();
    record(
        &mut archived_hub,
        "ep_old_archived",
        0,
        "promise",
        5,
        "Old tower promise",
    );
    record(
        &mut archived_hub,
        "ep_current",
        10,
        "promise",
        5,
        "Current lantern promise",
    );
    let lifecycle = archived_hub
        .apply_memory_lifecycle(10, LifecyclePolicy::new(10).archive_at_or_below(4))
        .unwrap();
    assert_eq!(lifecycle.archived_episodes.len(), 1);
    assert_eq!(lifecycle.archived_episodes[0].id, "ep_old_archived");
    assert_eq!(
        archived_hub.get_episode("ep_old_archived").unwrap().status,
        LifecycleStatus::Archived
    );
    let default_policy = ConsolidationPolicy::new("episode_summary");
    let report = archived_hub.consolidate_episodes(&default_policy).unwrap();
    assert_eq!(report.skipped_archived, 1);
    assert_eq!(report.created, 1);
    assert_eq!(report.items[0].episode_id, "ep_current");
    let report = archived_hub
        .consolidate_episodes(&default_policy.clone().include_archived(true))
        .unwrap();
    assert_eq!(report.skipped_archived, 0);
    assert_eq!(report.already_linked, 1);
    assert_eq!(report.created, 1);
    assert_eq!(report.items[0].episode_id, "ep_old_archived");
    assert_eq!(archived_hub.list_knowledge(None).len(), 2);
}

#[test]
fn consolidated_knowledge_inherits_the_episode_decay_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = MemoryHub::open(dir.path()).unwrap();
    record(
        &mut hub,
        "ep_anchor",
        0,
        "event",
        5,
        "An old oath anchors the northern gate",
    );
    let report = hub
        .consolidate_episodes(&ConsolidationPolicy::new("episode_summary").min_importance(5))
        .unwrap();
    assert_eq!(report.created, 1);
    let doc_id = report.items[0].doc_id.as_deref().unwrap();
    let doc = hub.get_knowledge(doc_id).unwrap();
    assert_eq!(doc.last_reinforced_at, Some(0));
    assert_eq!(doc.lifecycle_anchor(), Some(0));

    let lifecycle = hub
        .apply_memory_lifecycle(50, LifecyclePolicy::new(10).archive_at_or_below(1))
        .unwrap();
    assert!(lifecycle
        .archived_knowledge
        .iter()
        .any(|item| item.id == doc_id && item.decay_steps == 5));
    assert_eq!(
        hub.get_knowledge(doc_id).unwrap().status,
        LifecycleStatus::Archived
    );
}
