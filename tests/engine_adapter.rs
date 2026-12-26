use ai_game_for_memory::{
    BeliefUncertainty, EngineCommand, EngineMemory, EngineRecallRequest, EpisodeRequest,
    EventIngestRequest, HostStateRef, RememberRequest,
};
use serde_json::{json, Value};

fn call(engine: &mut EngineMemory, command: &EngineCommand) -> Value {
    let input = EngineMemory::encode_command(command).unwrap();
    let output = engine.execute_json(&input);
    EngineMemory::parse_envelope(&output)
        .unwrap_or_else(|error| panic!("unexpected error: {error}"))
}

fn wire(command: &EngineCommand) -> String {
    EngineMemory::encode_command(command).unwrap()
}

fn call_raw(engine: &mut EngineMemory, input: &str) -> Value {
    serde_json::from_str(&engine.execute_json(input)).unwrap()
}

#[test]
fn json_handle_runs_game_loop_and_atomic_host_restore_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = EngineMemory::open(dir.path()).unwrap();
    assert_eq!(
        EngineMemory::parse_envelope("{}").unwrap_err().code,
        "invalid_response"
    );
    assert_eq!(
        EngineMemory::parse_envelope("null").unwrap_err().code,
        "invalid_response"
    );
    let future_response = serde_json::json!({
        "protocol_version": ai_game_for_memory::ENGINE_PROTOCOL_VERSION + 1,
        "ok": true,
        "result": {}
    });
    assert_eq!(
        EngineMemory::parse_envelope(&future_response.to_string())
            .unwrap_err()
            .code,
        "unsupported_protocol_version"
    );
    let no_version = call_raw(&mut engine, r#"{"op":"status"}"#);
    assert_eq!(no_version["protocol_version"], 1);
    assert_eq!(no_version["ok"], false);
    assert_eq!(no_version["error"]["code"], "invalid_command");
    let future_request = call_raw(&mut engine, r#"{"protocol_version":2,"op":"status"}"#);
    assert_eq!(future_request["protocol_version"], 1);
    assert_eq!(future_request["ok"], false);
    assert_eq!(
        future_request["error"]["code"],
        "unsupported_protocol_version"
    );
    let current = call_raw(&mut engine, r#"{"protocol_version":1,"op":"status"}"#);
    assert_eq!(
        current["protocol_version"],
        ai_game_for_memory::ENGINE_PROTOCOL_VERSION
    );
    assert_eq!(current["ok"], true);
    let actor = call(
        &mut engine,
        &EngineCommand::RegisterActor {
            actor_id: "alice".into(),
            display_name: "Alice".into(),
        },
    );
    assert_eq!(actor["kind"], "actor");
    assert_eq!(actor["actor"]["actor_id"], "alice");
    let opened = call(&mut engine, &EngineCommand::BeginTurn { game_time: 10 });
    assert_eq!(
        opened,
        json!({"kind":"turn_opened","turn":1,"game_time":10})
    );

    let nested = RememberRequest::new("The moon gate is open", "belief")
        .doc_id("alice_believes_bob")
        .scope("world")
        .holder("alice")
        .perspective(["alice", "bob"])
        .uncertainty(BeliefUncertainty::Probable)
        .confidence(0.35);
    let remembered = call(&mut engine, &EngineCommand::Remember { request: nested });
    assert_eq!(remembered["kind"], "knowledge_buffered");
    assert_eq!(remembered["doc_id"], "alice_believes_bob");
    call(
        &mut engine,
        &EngineCommand::RecordEpisode {
            request: EpisodeRequest::new(10, "Alice prepares the moon gate")
                .episode_id("ev_prepare")
                .role("alice", ai_game_for_memory::EpisodeRole::Actor),
        },
    );
    call(
        &mut engine,
        &EngineCommand::RecordEpisode {
            request: EpisodeRequest::new(10, "Alice opens the moon gate")
                .episode_id("ev_gate")
                .caused_by("ev_prepare"),
        },
    );
    let ingest = EventIngestRequest::new(
        "engine-ingest-key",
        EpisodeRequest::new(10, "Smoke covers the moon gate")
            .episode_id("ev_smoke")
            .caused_by("ev_gate"),
    );
    let first = call(
        &mut engine,
        &EngineCommand::IngestEvent {
            request: ingest.clone(),
        },
    );
    assert_eq!(first["kind"], "event_ingested");
    assert_eq!(first["result"]["replayed"], false);
    assert_eq!(
        first["result"]["receipt"]["parent_event_ids"],
        json!(["ev_gate"])
    );
    let replay = call(&mut engine, &EngineCommand::IngestEvent { request: ingest });
    assert_eq!(replay["result"]["replayed"], true);
    assert_eq!(replay["result"]["receipt"], first["result"]["receipt"]);

    // pending 写入不能被召回；提交后才对角色可见。
    let recall = EngineCommand::Recall {
        actor_id: "alice".into(),
        request: EngineRecallRequest::new("moon"),
    };
    let before = call(&mut engine, &recall);
    assert_eq!(before["kind"], "recalled");
    assert_eq!(before["bundle"]["knowledge"].as_array().unwrap().len(), 0);
    let committed = call(&mut engine, &EngineCommand::CommitTurn);
    assert_eq!(committed["kind"], "turn_committed");
    assert_eq!(committed["report"]["memory"].as_array().unwrap().len(), 4);
    let after = call(&mut engine, &recall);
    let knowledge = after["bundle"]["knowledge"].as_array().unwrap();
    assert_eq!(knowledge.len(), 1);
    assert_eq!(knowledge[0]["doc_id"], "alice_believes_bob");
    assert_eq!(knowledge[0]["perspective"], json!(["alice", "bob"]));
    assert_eq!(knowledge[0]["uncertainty"], "probable");

    let causality = call(
        &mut engine,
        &EngineCommand::EpisodeCausality {
            episode_id: "ev_prepare".into(),
        },
    );
    assert_eq!(
        causality["causality"]["outcome_episode_ids"],
        json!(["ev_gate"])
    );
    let gate = call(
        &mut engine,
        &EngineCommand::EpisodeCausality {
            episode_id: "ev_gate".into(),
        },
    );
    assert_eq!(
        gate["causality"]["cause_episode_ids"],
        json!(["ev_prepare"])
    );
    assert_eq!(
        gate["causality"]["outcome_episode_ids"],
        json!(["ev_smoke"])
    );
    let status = call(&mut engine, &EngineCommand::Status);
    assert_eq!(status["info"]["turn"], 1);
    assert_eq!(status["info"]["pending_turn"], Value::Null);
    drop(engine);

    let mut engine = EngineMemory::open(dir.path()).unwrap();
    let persisted = call(
        &mut engine,
        &EngineCommand::Recall {
            actor_id: "alice".into(),
            request: EngineRecallRequest::new("moon"),
        },
    );
    assert_eq!(
        persisted["bundle"]["knowledge"][0]["doc_id"],
        "alice_believes_bob"
    );

    let host_bytes = vec![0_u8, 1, 2, 127, 128, 253, 254, 255];
    let saved = call(
        &mut engine,
        &EngineCommand::Save {
            save_id: "slot_engine".into(),
            label: Some("engine snapshot".into()),
            state_id: "world-runtime".into(),
            revision: 7,
            host_payload: host_bytes.clone(),
        },
    );
    assert_eq!(saved["kind"], "saved");
    assert_eq!(saved["report"]["host_state"]["state_id"], "world-runtime");
    assert_eq!(saved["report"]["host_state"]["revision"], 7);
    let digest = saved["report"]["host_state"]["digest"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(digest.len(), 64);

    // 保存后继续推进；读档必须回到旧记忆与旧宿主状态，并挡住并行推进。
    call(&mut engine, &EngineCommand::BeginTurn { game_time: 20 });
    call(
        &mut engine,
        &EngineCommand::Remember {
            request: RememberRequest::new("This future world changed", "belief")
                .doc_id("future_change")
                .scope("world")
                .holder("alice"),
        },
    );
    call(&mut engine, &EngineCommand::CommitTurn);
    let loaded = call(
        &mut engine,
        &EngineCommand::Load {
            save_id: "slot_engine".into(),
        },
    );
    assert_eq!(loaded["kind"], "loaded");
    assert_eq!(loaded["game"]["save_id"], "slot_engine");
    assert_eq!(loaded["host_payload"], json!(host_bytes));
    assert_eq!(
        loaded["pending_host_apply"]["digest"].as_str(),
        Some(digest.as_str())
    );
    let expected: HostStateRef =
        serde_json::from_value(loaded["pending_host_apply"].clone()).unwrap();
    drop(engine);

    // 重开模拟引擎在宿主应用前崩溃：持久栅栏、原字节和核验引用都还在。
    let mut engine = EngineMemory::open(dir.path()).unwrap();
    let blocked = call_raw(
        &mut engine,
        &wire(&EngineCommand::BeginTurn { game_time: 30 }),
    );
    assert_eq!(blocked["ok"], false);
    assert_eq!(blocked["error"]["code"], "invalid_input");
    assert!(blocked.get("result").is_none());
    let pending = call(&mut engine, &EngineCommand::PendingHostPayload);
    assert_eq!(pending["kind"], "pending_host");
    assert_eq!(pending["pending"]["payload"], json!(host_bytes));
    assert_eq!(pending["pending"]["reference"]["digest"], digest);
    let ack = call(
        &mut engine,
        &EngineCommand::AcknowledgeHostApplied {
            expected: expected.clone(),
        },
    );
    assert_eq!(ack, json!({"kind":"host_acknowledged","had_pending":true}));
    let idempotent = call(
        &mut engine,
        &EngineCommand::AcknowledgeHostApplied { expected },
    );
    assert_eq!(
        idempotent,
        json!({"kind":"host_acknowledged","had_pending":false})
    );

    let restored = call(
        &mut engine,
        &EngineCommand::Recall {
            actor_id: "alice".into(),
            request: EngineRecallRequest::new("changed"),
        },
    );
    assert_eq!(restored["bundle"]["knowledge"].as_array().unwrap().len(), 0);
    let old = call(
        &mut engine,
        &EngineCommand::Recall {
            actor_id: "alice".into(),
            request: EngineRecallRequest::new("moon"),
        },
    );
    assert_eq!(
        old["bundle"]["knowledge"][0]["doc_id"],
        "alice_believes_bob"
    );
    let status = call(&mut engine, &EngineCommand::Status);
    assert_eq!(status["info"]["turn"], 1);
    assert_eq!(status["info"]["game_time"], 10);
    assert_eq!(status["pending_host_apply"], Value::Null);
}

#[test]
fn stale_acknowledgement_cannot_clear_the_next_restore_generation() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = EngineMemory::open(dir.path()).unwrap();
    call(
        &mut engine,
        &EngineCommand::RegisterActor {
            actor_id: "alice".into(),
            display_name: "Alice".into(),
        },
    );
    call(&mut engine, &EngineCommand::BeginTurn { game_time: 1 });
    call(
        &mut engine,
        &EngineCommand::Remember {
            request: RememberRequest::new("generation one", "belief")
                .doc_id("gen_one")
                .scope("world")
                .holder("alice"),
        },
    );
    call(&mut engine, &EngineCommand::CommitTurn);
    call(
        &mut engine,
        &EngineCommand::Save {
            save_id: "a".into(),
            label: None,
            state_id: "world".into(),
            revision: 1,
            host_payload: vec![1],
        },
    );
    call(&mut engine, &EngineCommand::BeginTurn { game_time: 2 });
    call(
        &mut engine,
        &EngineCommand::Remember {
            request: RememberRequest::new("generation two", "belief")
                .doc_id("gen_two")
                .scope("world")
                .holder("alice"),
        },
    );
    call(&mut engine, &EngineCommand::CommitTurn);
    call(
        &mut engine,
        &EngineCommand::Save {
            save_id: "b".into(),
            label: None,
            state_id: "world".into(),
            revision: 2,
            host_payload: vec![2],
        },
    );

    let loaded_a = call(
        &mut engine,
        &EngineCommand::Load {
            save_id: "a".into(),
        },
    );
    let expected_a: HostStateRef =
        serde_json::from_value(loaded_a["pending_host_apply"].clone()).unwrap();
    call(
        &mut engine,
        &EngineCommand::AcknowledgeHostApplied {
            expected: expected_a.clone(),
        },
    );
    call(&mut engine, &EngineCommand::BeginTurn { game_time: 3 });
    call(
        &mut engine,
        &EngineCommand::Remember {
            request: RememberRequest::new("generation three", "belief")
                .doc_id("gen_three")
                .scope("world")
                .holder("alice"),
        },
    );
    call(&mut engine, &EngineCommand::CommitTurn);
    let loaded_b = call(
        &mut engine,
        &EngineCommand::Load {
            save_id: "b".into(),
        },
    );
    let expected_b: HostStateRef =
        serde_json::from_value(loaded_b["pending_host_apply"].clone()).unwrap();
    assert_ne!(expected_a, expected_b);

    // 迟到 / 重放的 A 确认不能解除 B 的栅栏。
    let stale = call_raw(
        &mut engine,
        &wire(&EngineCommand::AcknowledgeHostApplied {
            expected: expected_a.clone(),
        }),
    );
    assert_eq!(stale["ok"], false);
    assert_eq!(stale["error"]["code"], "invalid_input");
    let pending = call(&mut engine, &EngineCommand::PendingHostPayload);
    assert_eq!(pending["pending"]["payload"], json!([2]));
    let blocked = call_raw(
        &mut engine,
        &wire(&EngineCommand::BeginTurn { game_time: 4 }),
    );
    assert_eq!(blocked["ok"], false);
    assert_eq!(blocked["error"]["code"], "invalid_input");

    call(
        &mut engine,
        &EngineCommand::AcknowledgeHostApplied {
            expected: expected_b,
        },
    );
    let absent = call(
        &mut engine,
        &EngineCommand::AcknowledgeHostApplied {
            expected: expected_a,
        },
    );
    assert_eq!(
        absent,
        json!({"kind":"host_acknowledged","had_pending":false})
    );
    assert_eq!(
        call(&mut engine, &EngineCommand::Status)["pending_host_apply"],
        Value::Null
    );
}

#[test]
fn json_protocol_returns_stable_errors_without_partial_state_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = EngineMemory::open(dir.path()).unwrap();
    for malformed in [
        "not json",
        "{",
        r#"{"protocol_version":1,"op":"teleport"}"#,
        r#"{"protocol_version":1,"op":"begin_turn"}"#,
    ] {
        let envelope = call_raw(&mut engine, malformed);
        assert_eq!(envelope["ok"], false);
        assert_eq!(envelope["error"]["code"], "invalid_command");
        assert!(envelope.get("result").is_none());
    }
    let locked_validation = call_raw(
        &mut engine,
        r#"{"protocol_version":1,"op":"register_actor","actor_id":"Alice","display_name":"Alice"}"#,
    );
    assert_eq!(locked_validation["ok"], false);
    assert_eq!(locked_validation["error"]["code"], "invalid_input");
    assert_eq!(
        call(&mut engine, &EngineCommand::Status)["info"]["actor_count"],
        0
    );
    call(
        &mut engine,
        &EngineCommand::RegisterActor {
            actor_id: "alice".into(),
            display_name: "Alice".into(),
        },
    );
    let invalid_chain = EngineCommand::Recall {
        actor_id: "alice".into(),
        request: {
            let mut request = EngineRecallRequest::new("");
            request.max_knowledge = 0;
            request.belief_perspective = Some(vec!["alice".into(), "".into()]);
            request
        },
    };
    let invalid = call_raw(&mut engine, &wire(&invalid_chain));
    assert_eq!(invalid["ok"], false);
    assert_eq!(invalid["error"]["code"], "invalid_input");

    call(&mut engine, &EngineCommand::BeginTurn { game_time: 5 });
    let duplicate = call_raw(
        &mut engine,
        r#"{"protocol_version":1,"op":"begin_turn","game_time":6}"#,
    );
    assert_eq!(duplicate["error"]["code"], "invalid_input");
    let recall = EngineCommand::Recall {
        actor_id: "nobody".into(),
        request: EngineRecallRequest::new("anything"),
    };
    let unknown_actor = call_raw(&mut engine, &wire(&recall));
    assert_eq!(unknown_actor["ok"], false);
    assert_eq!(unknown_actor["error"]["code"], "not_found");
    assert_eq!(
        call(&mut engine, &EngineCommand::Status)["info"]["pending_turn"],
        1
    );
    assert_eq!(
        call(&mut engine, &EngineCommand::DiscardTurn),
        json!({"kind":"turn_discarded","discarded":true})
    );
    assert_eq!(
        call(&mut engine, &EngineCommand::DiscardTurn),
        json!({"kind":"turn_discarded","discarded":false})
    );
}

#[test]
fn engine_handle_owns_the_workspace_lock_and_releases_it_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let engine = EngineMemory::open(dir.path()).unwrap();
    assert!(dir.path().join("game").exists());
    let error = EngineMemory::open(dir.path()).err().unwrap();
    assert_eq!(error.code, "locked");
    assert!(error.to_string().contains("[locked]"));
    drop(engine);
    let mut reopened = EngineMemory::open(dir.path()).unwrap();
    assert_eq!(
        call(&mut reopened, &EngineCommand::Status)["info"]["turn"],
        0
    );
}
