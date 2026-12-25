use std::process::{Command, Output};

use ai_game_for_memory::{Config, EpisodeRequest, MemoryHub};
use serde_json::Value;

fn agfm(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agfm"))
        .args(args)
        .output()
        .expect("run agfm")
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "stdout is not JSON: {err}\nstdout={}\nstderr={}",
            stdout_text(output),
            stderr_text(output)
        )
    })
}

#[test]
fn cli_end_to_end_flow() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path().to_string_lossy().into_owned();
    let w = w.as_str();

    // stage
    let out = agfm(&["-w", w, "stage", "action", "进入酒馆", "--source", "game"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert!(stdout_text(&out).contains("已写入流水"));

    // log (没有 --json)
    let out = agfm(&["-w", w, "log"]);
    assert!(out.status.success());
    assert!(stdout_text(&out).contains("进入酒馆"));

    // archive
    let out = agfm(&["-w", w, "archive"]);
    assert!(out.status.success());
    assert!(stdout_text(&out).contains("archived=1"));

    // remember
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "remember",
        "酒馆老板叫老约翰",
        "--category",
        "world_facts",
        "--source",
        "dialogue",
        "--tag",
        "npc",
        "--doc-id",
        "owner",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let created = stdout_json(&out);
    assert_eq!(created["status"], "created");
    assert_eq!(created["doc"]["doc_id"], "owner");
    assert_eq!(created["doc"]["provenance"], "model");
    assert_eq!(created["doc"]["verified"], false);
    assert_eq!(created["doc"]["source"], "dialogue");
    assert_eq!(created["doc"]["tags"][0], "npc");

    // recall
    let out = agfm(&["-w", w, "--json", "recall", "酒馆老板", "--top-k", "3"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let hits = stdout_json(&out);
    assert!(!hits.as_array().unwrap().is_empty());
    assert_eq!(hits[0]["doc_id"], "owner");
    assert!(hits[0]["score"].as_f64().unwrap() > 0.0);
    assert!(hits[0]["snippet"].as_str().unwrap().contains("酒馆老板"));

    // same doc_id with new text needs confirmation
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "remember",
        "酒馆老板叫小约翰",
        "--category",
        "world_facts",
        "--doc-id",
        "owner",
    ]);
    assert_eq!(out.status.code(), Some(3));
    let blocked = stdout_json(&out);
    assert_eq!(blocked["status"], "needs_confirmation");
    assert_eq!(blocked["conflict_reason"], "existing_doc_id");
    assert_eq!(blocked["doc"]["text"], "酒馆老板叫老约翰");

    // confirm overwrite
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "remember",
        "酒馆老板叫小约翰",
        "--category",
        "world_facts",
        "--doc-id",
        "owner",
        "--confirm",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let updated = stdout_json(&out);
    assert_eq!(updated["status"], "updated");
    assert_eq!(updated["doc"]["text"], "酒馆老板叫小约翰");
    assert_eq!(updated["doc"]["revision"], 2);

    // confirm knowledge
    let out = agfm(&["-w", w, "--json", "knowledge", "confirm", "owner"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let confirmed = stdout_json(&out);
    assert_eq!(confirmed["verified"], true);
    assert_eq!(confirmed["provenance"], "user");
    assert_eq!(confirmed["source"], "user-confirmed");
    assert_eq!(confirmed["revision"], 3);

    let out = agfm(&["-w", w, "--json", "knowledge", "list"]);
    assert!(out.status.success());
    assert_eq!(stdout_json(&out).as_array().unwrap().len(), 1);

    // snapshot create / list / restore
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "snapshot",
        "create",
        "checkpoint",
        "--state",
        "{\"hp\":42}",
        "--include-context",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let meta = stdout_json(&out);
    let snapshot_id = meta["snapshot_id"].as_str().unwrap().to_string();
    assert_eq!(meta["has_context"], true);

    let out = agfm(&["-w", w, "--json", "snapshot", "list"]);
    assert_eq!(stdout_json(&out).as_array().unwrap().len(), 1);

    let out = agfm(&["-w", w, "--json", "snapshot", "restore", &snapshot_id]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert_eq!(stdout_json(&out), serde_json::json!({"hp": 42}));

    // context add / clear
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "context",
        "add",
        "新的上下文",
        "--source",
        "user",
    ]);
    assert!(out.status.success());
    let added = stdout_json(&out);
    assert_eq!(added["added"], true);
    assert!(added["context"]["current_tokens"].as_u64().unwrap() > 0);
    let out = agfm(&["-w", w, "--json", "context", "clear"]);
    assert!(out.status.success());
    let cleared = stdout_json(&out);
    assert!(cleared["tokens_cleared"].as_u64().unwrap() > 0);
    assert_eq!(cleared["snapshot_created"], true);

    // stats
    let out = agfm(&["-w", w, "--json", "stats"]);
    assert!(out.status.success());
    let stats = stdout_json(&out);
    assert_eq!(stats["staging_records"], 1);
    assert_eq!(stats["archived_by_category"]["action_logs"], 1);
    assert_eq!(stats["knowledge_docs"], 1);
    assert_eq!(stats["snapshots"], 2);
    assert_eq!(stats["context"]["current_tokens"], 0);

    // doctor
    let out = agfm(&["-w", w, "doctor"]);
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        stdout_text(&out),
        stderr_text(&out)
    );
    assert!(stdout_text(&out).contains("健康"));

    // clear-all requires --yes
    let out = agfm(&["-w", w, "clear-all"]);
    assert_eq!(out.status.code(), Some(2));
    let out = agfm(&["-w", w, "--json", "stats"]);
    assert_eq!(stdout_json(&out)["knowledge_docs"], 1);

    let out = agfm(&["-w", w, "--json", "clear-all", "--yes"]);
    assert!(out.status.success());
    assert!(stdout_json(&out)["deleted_files"].as_u64().unwrap() > 0);
    let out = agfm(&["-w", w, "--json", "stats"]);
    let stats = stdout_json(&out);
    assert_eq!(stats["knowledge_docs"], 0);
    assert_eq!(stats["staging_records"], 0);
    assert_eq!(stats["snapshots"], 0);
}

#[test]
fn cli_decide_behavior_and_context() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path().to_string_lossy().into_owned();
    let w = w.as_str();

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "decide",
        "删除所有存档",
        "--risk",
        "high",
    ]);
    assert_eq!(out.status.code(), Some(3), "stderr={}", stderr_text(&out));
    let review = stdout_json(&out);
    assert_eq!(review["outcome"], "needs_more_info");
    assert_eq!(review["audit"]["gate"], "missing_sides");

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "decide",
        "删除所有存档",
        "--risk",
        "high",
        "--thesis",
        "释放空间",
        "--antithesis",
        "可能丢失进度",
        "--irreversible",
        "true",
    ]);
    assert_eq!(out.status.code(), Some(4));
    let review = stdout_json(&out);
    assert_eq!(review["outcome"], "rejected");
    assert_eq!(review["approved"], false);
    assert_eq!(review["audit"]["gate"], "irreversible");

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "decide",
        "删除所有存档",
        "--risk",
        "high",
        "--thesis",
        "释放空间",
        "--antithesis",
        "可能丢失进度",
        "--irreversible",
        "false",
        "--recoverable-via",
        "从快照回滚",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let review = stdout_json(&out);
    assert_eq!(review["outcome"], "approved");
    assert_eq!(review["approved"], true);
    assert_eq!(review["audit"]["gate"], "recoverable");
    assert!(review["reason"].as_str().unwrap().contains("从快照回滚"));

    // human-readable decide output
    let out = agfm(&["-w", w, "decide", "低风险调整", "--risk", "low"]);
    assert!(out.status.success());
    assert!(stdout_text(&out).contains("结论: approved"));

    // behavior
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "behavior",
        "register",
        "greet",
        "--pattern",
        "挥手 → 询问来意",
        "--description",
        "NPC 初见",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert_eq!(stdout_json(&out)["status"], "in_progress");

    let out = agfm(&["-w", w, "--json", "behavior", "complete", "greet"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let done = stdout_json(&out);
    assert_eq!(done["behavior_id"], "greet");
    assert_eq!(done["status"], "done");

    let out = agfm(&["-w", w, "--json", "behavior", "list", "--status", "done"]);
    let list = stdout_json(&out);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["pattern"], "挥手 → 询问来意");

    // context
    let out = agfm(&["-w", w, "context", "add", "你好", "--source", "user"]);
    assert!(out.status.success());
    assert!(stdout_text(&out).contains("已加入上下文"));
    let out = agfm(&["-w", w, "--json", "context", "info"]);
    let info = stdout_json(&out);
    assert!(info["current_tokens"].as_u64().unwrap() > 0);
    assert_eq!(info["entry_count"], 1);
    let out = agfm(&["-w", w, "context", "show"]);
    assert!(out.status.success());
    assert!(stdout_text(&out).contains("[user] 你好"));

    let out = agfm(&["-w", w, "--json", "context", "clear"]);
    assert!(out.status.success());
    assert_eq!(stdout_json(&out)["snapshot_created"], true);
    let out = agfm(&["-w", w, "--json", "snapshot", "list"]);
    let snaps = stdout_json(&out);
    assert_eq!(snaps.as_array().unwrap().len(), 1);
    assert_eq!(snaps[0]["name"], "before_context_clear");
}

#[test]
fn cli_reports_errors_with_nonzero_exit_codes() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path().to_string_lossy().into_owned();
    let w = w.as_str();

    // clap 参数错误
    let out = agfm(&["-w", w, "recall", "x", "--mode", "invalid"]);
    assert_eq!(out.status.code(), Some(2));

    // 业务错误
    let out = agfm(&["-w", w, "remember", "", "--category", "lore"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr_text(&out).contains("错误"));

    let out = agfm(&["-w", w, "snapshot", "restore", "no_such_snapshot"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr_text(&out).contains("找不到快照"));

    let out = agfm(&["-w", w, "behavior", "complete", "nope"]);
    assert_eq!(out.status.code(), Some(1));

    let out = agfm(&["-w", w, "knowledge", "get", "nope"]);
    assert_eq!(out.status.code(), Some(1));

    // 未初始化 workspace 的 stats 也能工作（空统计）
    let out = agfm(&["-w", w, "--json", "stats"]);
    assert!(out.status.success());
    assert_eq!(stdout_json(&out)["knowledge_docs"], 0);
}

#[test]
fn cli_doctor_is_read_only_and_machine_readable() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("new-workspace");
    let w = workspace.to_string_lossy().into_owned();

    let out = agfm(&["-w", &w, "--json", "doctor"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(!workspace.exists(), "doctor 不得创建 workspace");
    let report = stdout_json(&out);
    assert_eq!(report["healthy"], false);
    assert!(report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| issue["layer"] == "workspace"));

    let out = agfm(&["-w", &w, "--json", "stats"]);
    assert!(out.status.success());
    std::fs::write(workspace.join("context_state.json"), b"{not-json").unwrap();
    let out = agfm(&["-w", &w, "--json", "doctor"]);
    assert_eq!(out.status.code(), Some(2), "stderr={}", stderr_text(&out));
    let report = stdout_json(&out);
    assert_eq!(report["healthy"], false);
    assert!(report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| issue["layer"] == "context"));
    // doctor 不修复、不代替 MemoryHub 的打开校验。
    assert_eq!(
        std::fs::read(workspace.join("context_state.json")).unwrap(),
        b"{not-json"
    );
}

#[test]
fn cli_json_errors_and_negative_outcomes_are_machine_readable() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path().to_string_lossy().into_owned();

    let out = agfm(&["-w", &w, "--json", "clear-all"]);
    assert_eq!(out.status.code(), Some(2));
    let refused = stdout_json(&out);
    assert_eq!(refused["refused"], true);
    assert_eq!(refused["error"], "confirmation_required");

    let out = agfm(&["-w", &w, "--json", "snapshot", "restore", "missing"]);
    assert_eq!(out.status.code(), Some(1));
    let error = stdout_json(&out);
    assert_eq!(error["ok"], false);
    assert!(error["error"].as_str().unwrap().contains("找不到快照"));

    let out = agfm(&[
        "-w",
        &w,
        "--json",
        "remember",
        "事实一",
        "--category",
        "facts",
        "--doc-id",
        "fact",
    ]);
    assert!(out.status.success());
    let out = agfm(&[
        "-w",
        &w,
        "--json",
        "remember",
        "事实二",
        "--category",
        "facts",
        "--doc-id",
        "fact",
    ]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(stdout_json(&out)["status"], "needs_confirmation");
}

#[test]
fn cli_knowledge_update_sets_and_clears_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path().to_string_lossy().into_owned();
    let out = agfm(&[
        "-w",
        &w,
        "--json",
        "remember",
        "A permanent world fact",
        "--category",
        "old",
        "--doc-id",
        "fact-1",
        "--confidence",
        "0.4",
        "--tag",
        "oldtag",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert_eq!(stdout_json(&out)["doc"]["revision"], 1);

    let out = agfm(&[
        "-w",
        &w,
        "--json",
        "knowledge",
        "update",
        "fact-1",
        "--category",
        "new",
        "--source",
        "manual",
        "--provenance",
        "user",
        "--verified",
        "true",
        "--confidence",
        "0.9",
        "--tag",
        "alpha",
        "--tag",
        "beta",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let doc = stdout_json(&out);
    assert_eq!(doc["doc_id"], "fact-1");
    assert_eq!(doc["text"], "A permanent world fact");
    assert_eq!(doc["category"], "new");
    assert_eq!(doc["source"], "manual");
    assert_eq!(doc["provenance"], "user");
    assert_eq!(doc["verified"], true);
    assert_eq!(doc["confidence"], 0.9);
    assert_eq!(doc["tags"], serde_json::json!(["alpha", "beta"]));
    assert_eq!(doc["revision"], 2);

    let out = agfm(&[
        "-w",
        &w,
        "--json",
        "knowledge",
        "update",
        "fact-1",
        "--clear-confidence",
        "--clear-tags",
        "--verified",
        "false",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let doc = stdout_json(&out);
    assert!(doc.get("confidence").is_none());
    assert!(doc.get("tags").is_none());
    assert_eq!(doc["verified"], false);
    assert_eq!(doc["revision"], 3);

    // 互斥参数由 clap 拒绝，且不应写入任何半成品。
    let out = agfm(&[
        "-w",
        &w,
        "knowledge",
        "update",
        "fact-1",
        "--confidence",
        "0.2",
        "--clear-confidence",
    ]);
    assert_eq!(out.status.code(), Some(2));
    let out = agfm(&["-w", &w, "--json", "knowledge", "get", "fact-1"]);
    assert!(out.status.success());
    assert_eq!(stdout_json(&out)["revision"], 3);
}

#[test]
fn cli_scope_holder_flags_form_fact_and_belief_views() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path().to_string_lossy().into_owned();
    let w = w.as_str();
    let text = "The key is hidden in the east tower.";

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "remember",
        text,
        "--category",
        "lore",
        "--doc-id",
        "world-key",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let world = stdout_json(&out);
    assert_eq!(world["doc"]["scope"], "world");
    assert!(world["doc"].get("holder").is_none());

    for (id, holder) in [("alice-key", "Alice"), ("bob-key", "Bob")] {
        let out = agfm(&[
            "-w",
            w,
            "--json",
            "remember",
            text,
            "--category",
            "lore",
            "--scope",
            "save:slot-1",
            "--holder",
            holder,
            "--doc-id",
            id,
        ]);
        assert!(out.status.success(), "stderr={}", stderr_text(&out));
        let created = stdout_json(&out);
        assert_eq!(created["status"], "created");
        assert_eq!(created["doc"]["scope"], "save:slot-1");
        assert_eq!(created["doc"]["holder"], holder);
    }

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "recall",
        "key east tower",
        "--scope",
        "world",
        "--facts",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let hits = stdout_json(&out);
    let ids: Vec<&str> = hits
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["doc_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["world-key"]);
    assert_eq!(hits[0]["scope"], "world");

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "recall",
        "key east tower",
        "--scope",
        "world",
        "--scope",
        "save:slot-1",
        "--facts",
        "--holder",
        "alice",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let hits = stdout_json(&out);
    let mut ids: Vec<&str> = hits
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["doc_id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["alice-key", "world-key"]);
    assert!(hits
        .as_array()
        .unwrap()
        .iter()
        .any(|hit| hit["holder"] == "Alice"));

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "knowledge",
        "list",
        "--scope",
        "save:slot-1",
        "--holder",
        "Bob",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let docs = stdout_json(&out);
    assert_eq!(docs.as_array().unwrap().len(), 1);
    assert_eq!(docs[0]["doc_id"], "bob-key");
    assert_eq!(docs[0]["holder"], "Bob");

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "knowledge",
        "update",
        "bob-key",
        "--clear-holder",
        "--scope",
        "alice-memory",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let doc = stdout_json(&out);
    assert!(doc.get("holder").is_none());
    assert_eq!(doc["scope"], "alice-memory");
    assert_eq!(doc["revision"], 2);

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "recall",
        "key east tower",
        "--scope",
        "alice-memory",
        "--facts",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let hits = stdout_json(&out);
    assert_eq!(hits.as_array().unwrap().len(), 1);
    assert_eq!(hits[0]["doc_id"], "bob-key");
    assert_eq!(hits[0]["scope"], "alice-memory");
}

#[test]
fn cli_memory_checkpoints_restore_full_state_and_fork_branches() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path().to_string_lossy().into_owned();
    let w = w.as_str();
    for (id, text) in [
        ("before", "alpha fact at checkpoint"),
        ("after", "beta fact after checkpoint"),
    ] {
        let out = agfm(&[
            "-w",
            w,
            "--json",
            "remember",
            text,
            "--category",
            "lore",
            "--doc-id",
            id,
        ]);
        if id == "before" {
            assert!(out.status.success(), "stderr={}", stderr_text(&out));
            let out = agfm(&[
                "-w",
                w,
                "--json",
                "checkpoint",
                "create",
                "base",
                "--message",
                "完整记忆基线",
            ]);
            assert!(out.status.success(), "stderr={}", stderr_text(&out));
            let created = stdout_json(&out);
            assert_eq!(created["name"], "base");
            assert_eq!(created["branch"], "main");
            assert_eq!(created["sequence"], 1);
            assert!(created["file_count"].as_u64().unwrap() >= 1);
        } else {
            assert!(out.status.success(), "stderr={}", stderr_text(&out));
        }
    }

    let out = agfm(&["-w", w, "--json", "checkpoint", "list"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let checkpoints = stdout_json(&out);
    assert_eq!(checkpoints.as_array().unwrap().len(), 1);
    assert_eq!(checkpoints[0]["name"], "base");

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "checkpoint",
        "restore",
        "base",
        "--branch",
        "what-if",
        "--no-save",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let report = stdout_json(&out);
    assert_eq!(report["previous_branch"], "main");
    assert_eq!(report["branch"], "what-if");
    assert!(report["safety_checkpoint"].is_null());
    assert_eq!(report["checkpoint_id"], checkpoints[0]["checkpoint_id"]);

    let out = agfm(&["-w", w, "--json", "recall", "alpha"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let hits = stdout_json(&out);
    assert_eq!(hits.as_array().unwrap().len(), 1);
    assert_eq!(hits[0]["doc_id"], "before");
    let out = agfm(&["-w", w, "--json", "recall", "beta"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert!(stdout_json(&out).as_array().unwrap().is_empty());

    let out = agfm(&["-w", w, "--json", "checkpoint", "branches"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let branches = stdout_json(&out);
    assert_eq!(branches["active_branch"], "what-if");
    let records = branches["branches"].as_array().unwrap();
    assert_eq!(records.len(), 2);
    assert!(records
        .iter()
        .any(|branch| branch["name"] == "main" && branch["active"] == false));
    assert!(records.iter().any(|branch| {
        branch["name"] == "what-if"
            && branch["active"] == true
            && branch["forked_from_checkpoint_id"] == checkpoints[0]["checkpoint_id"]
    }));
}

#[test]
fn cli_temporal_validity_filters_recall_and_lists_as_of() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path().to_string_lossy().into_owned();
    let w = w.as_str();
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "remember",
        "ancient gate open",
        "--category",
        "lore",
        "--doc-id",
        "old",
        "--valid-from",
        "0",
        "--valid-until",
        "10",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let old = stdout_json(&out);
    assert_eq!(old["doc"]["valid_from"], 0);
    assert_eq!(old["doc"]["valid_until"], 10);
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "remember",
        "modern gate sealed",
        "--category",
        "lore",
        "--doc-id",
        "new",
        "--valid-from",
        "11",
        "--valid-until",
        "20",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));

    let recall = |at: &str| {
        let out = agfm(&["-w", w, "--json", "recall", "gate", "--as-of", at]);
        assert!(out.status.success(), "stderr={}", stderr_text(&out));
        stdout_json(&out)
    };
    assert_eq!(recall("10")[0]["doc_id"], "old");
    assert_eq!(recall("11")[0]["doc_id"], "new");
    assert!(recall("21").as_array().unwrap().is_empty());

    let out = agfm(&["-w", w, "--json", "recall", "gate"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert_eq!(stdout_json(&out).as_array().unwrap().len(), 2);
    let out = agfm(&["-w", w, "--json", "knowledge", "list", "--as-of", "5"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let listed = stdout_json(&out);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["doc_id"], "old");

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "knowledge",
        "update",
        "new",
        "--clear-valid-from",
        "--valid-until",
        "30",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let updated = stdout_json(&out);
    assert!(updated.get("valid_from").is_none());
    assert_eq!(updated["valid_until"], 30);
    assert_eq!(updated["revision"], 2);
    assert_eq!(recall("25")[0]["doc_id"], "new");
    assert!(recall("31").as_array().unwrap().is_empty());

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "knowledge",
        "update",
        "old",
        "--valid-from",
        "20",
    ]);
    assert!(!out.status.success());
    let out = agfm(&["-w", w, "--json", "knowledge", "get", "old"]);
    assert!(out.status.success());
    let unchanged = stdout_json(&out);
    assert_eq!(unchanged["valid_from"], 0);
    assert_eq!(unchanged["valid_until"], 10);
    assert_eq!(unchanged["revision"], 1);
}

#[test]
fn cli_lifecycle_archives_softly_and_reinforcement_reactivates() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path().to_string_lossy().into_owned();
    let w = w.as_str();
    for (id, text, importance, pinned) in [
        ("low", "dormant lantern clue", "1", false),
        ("high", "ancient crown ceremony", "5", false),
        ("pin", "pinned fragile memory", "1", true),
    ] {
        let mut args = vec![
            "-w",
            w,
            "--json",
            "remember",
            text,
            "--category",
            "lore",
            "--doc-id",
            id,
            "--valid-from",
            "0",
            "--valid-until",
            "100",
            "--importance",
            importance,
        ];
        if pinned {
            args.push("--pinned");
        }
        let out = agfm(&args);
        assert!(out.status.success(), "stderr={}", stderr_text(&out));
        let created = stdout_json(&out);
        assert_eq!(
            created["doc"]["importance"],
            importance.parse::<u64>().unwrap()
        );
        assert_eq!(created["doc"]["status"], "active");
        if pinned {
            assert_eq!(created["doc"]["pinned"], true);
        } else {
            assert!(created["doc"].get("pinned").is_none());
        }
    }
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "lifecycle",
        "10",
        "--stale-after",
        "10",
        "--archive-at-or-below",
        "1",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let report = stdout_json(&out);
    assert_eq!(report["game_time"], 10);
    assert_eq!(report["archived_knowledge"].as_array().unwrap().len(), 1);
    assert_eq!(report["archived_knowledge"][0]["id"], "low");
    assert_eq!(report["archived_knowledge"][0]["reason"], "decayed");
    assert_eq!(report["archived_knowledge"][0]["effective_importance"], 1);
    assert_eq!(report["skipped_pinned_knowledge"], 1);
    assert_eq!(report["active_knowledge"], 2);

    let out = agfm(&["-w", w, "--json", "recall", "dormant lantern"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert!(stdout_json(&out).as_array().unwrap().is_empty());
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "recall",
        "dormant lantern",
        "--include-archived",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let hits = stdout_json(&out);
    assert_eq!(hits[0]["doc_id"], "low");
    assert_eq!(hits[0]["status"], "archived");
    assert_eq!(hits[0]["importance"], 1);

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "knowledge",
        "reinforce",
        "low",
        "--game-time",
        "10",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let reinforced = stdout_json(&out);
    assert_eq!(reinforced["status"], "active");
    assert_eq!(reinforced["importance"], 2);
    assert_eq!(reinforced["reinforcement_count"], 1);
    assert_eq!(reinforced["last_reinforced_at"], 10);
    let out = agfm(&["-w", w, "--json", "recall", "dormant lantern"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert_eq!(stdout_json(&out)[0]["doc_id"], "low");

    let out = agfm(&["-w", w, "--json", "knowledge", "update", "low", "--archive"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert_eq!(stdout_json(&out)["status"], "archived");
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "knowledge",
        "update",
        "low",
        "--activate",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert_eq!(stdout_json(&out)["status"], "active");

    let before = agfm(&["-w", w, "--json", "knowledge", "list"]);
    assert!(before.status.success());
    let before = stdout_json(&before);
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "remember",
        "invalid importance fact",
        "--importance",
        "0",
    ]);
    assert!(!out.status.success());
    let after = stdout_json(&agfm(&["-w", w, "--json", "knowledge", "list"]));
    assert_eq!(before, after);
}

#[test]
fn cli_graph_concepts_relations_and_multi_hop_association() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path().to_string_lossy().into_owned();
    let w = w.as_str();
    for args in [
        vec![
            "-w",
            w,
            "--json",
            "graph",
            "concept",
            "add",
            "alice",
            "Alice",
            "--alias",
            "the courier",
        ],
        vec![
            "-w",
            w,
            "--json",
            "graph",
            "concept",
            "add",
            "key",
            "Silver Key",
        ],
        vec![
            "-w",
            w,
            "--json",
            "graph",
            "concept",
            "add",
            "tower",
            "Eastern Tower",
        ],
    ] {
        let out = agfm(&args);
        assert!(out.status.success(), "stderr={}", stderr_text(&out));
    }
    let out = agfm(&["-w", w, "--json", "graph", "concepts"]);
    assert!(out.status.success());
    assert_eq!(stdout_json(&out).as_array().unwrap().len(), 3);
    let out = agfm(&[
        "-w", w, "--json", "graph", "relate", "alice", "key", "holds", "--weight", "0.9",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let holds = stdout_json(&out);
    assert_eq!(holds["from"], "alice");
    assert_eq!(holds["to"], "key");
    assert_eq!(holds["kind"], "holds");
    assert_eq!(holds["weight"], 0.9);
    let out = agfm(&[
        "-w", w, "--json", "graph", "relate", "key", "tower", "unlocks", "--weight", "0.8",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert!(
        !agfm(&["-w", w, "graph", "relate", "alice", "alice", "knows",])
            .status
            .success()
    );

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "remember",
        "Alice holds the silver key",
        "--category",
        "lore",
        "--doc-id",
        "plan",
        "--concept",
        "alice",
        "--concept",
        "key",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert_eq!(stdout_json(&out)["doc"]["concepts"][0], "alice");
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "remember",
        "Blue banners hang from the tower",
        "--category",
        "lore",
        "--doc-id",
        "banners",
        "--concept",
        "tower",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "graph",
        "associate",
        "who is the courier",
        "--max-hops",
        "2",
        "--as-of",
        "10",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let result = stdout_json(&out);
    assert_eq!(result["seed_concepts"], serde_json::json!(["alice"]));
    assert_eq!(result["concepts"][0]["concept"]["concept_id"], "alice");
    assert_eq!(result["concepts"][1]["concept"]["concept_id"], "key");
    assert_eq!(result["concepts"][2]["concept"]["concept_id"], "tower");
    assert_eq!(result["concepts"][2]["hops"], 2);
    assert_eq!(
        result["concepts"][2]["path"],
        serde_json::json!(["alice", "key", "tower"])
    );
    let knowledge_ids: Vec<&str> = result["knowledge"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["doc"]["doc_id"].as_str().unwrap())
        .collect();
    assert_eq!(knowledge_ids, vec!["plan", "banners"]);

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "graph",
        "associate",
        "courier",
        "--relation-kind",
        "unlocks",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let filtered = stdout_json(&out);
    assert_eq!(filtered["concepts"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["knowledge"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["knowledge"][0]["doc"]["doc_id"], "plan");

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "knowledge",
        "update",
        "plan",
        "--clear-concepts",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert!(stdout_json(&out).get("concepts").is_none());
    let out = agfm(&[
        "-w",
        w,
        "--json",
        "graph",
        "associate",
        "courier",
        "--top-k",
        "10",
    ]);
    let after_clear = stdout_json(&out);
    assert_eq!(after_clear["knowledge"].as_array().unwrap().len(), 1);
    assert_eq!(after_clear["knowledge"][0]["doc"]["doc_id"], "banners");

    let out = agfm(&[
        "-w",
        w,
        "--json",
        "graph",
        "unrelate",
        holds["relation_id"].as_str().unwrap(),
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let out = agfm(&["-w", w, "--json", "graph", "relations"]);
    assert_eq!(stdout_json(&out).as_array().unwrap().len(), 1);
    let out = agfm(&["-w", w, "--json", "graph", "concept", "remove", "key"]);
    assert!(out.status.success());
    let out = agfm(&["-w", w, "--json", "graph", "relations"]);
    assert!(stdout_json(&out).as_array().unwrap().is_empty());
}

#[test]
fn cli_consolidate_is_idempotent_and_signals_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        hub.record_episode(
            EpisodeRequest::new(10, "Alice promised to return the silver key at sunset")
                .episode_id("ep_hi")
                .kind("promise")
                .importance(5),
        )
        .unwrap();
        hub.record_episode(
            EpisodeRequest::new(11, "Bob mentioned that the weather was warm")
                .episode_id("ep_low")
                .kind("promise")
                .importance(3),
        )
        .unwrap();
        hub.close().unwrap();
    }
    let w = dir.path().to_string_lossy().into_owned();
    let w = w.as_str();
    let args = [
        "-w",
        w,
        "--json",
        "consolidate",
        "episode_summary",
        "--min-importance",
        "4",
        "--episode-kind",
        "promise",
        "--from-game-time",
        "0",
        "--to-game-time",
        "100",
    ];
    let out = agfm(&args);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let report = stdout_json(&out);
    assert_eq!(report["scanned_episodes"], 2);
    assert_eq!(report["skipped_by_policy"], 1);
    assert_eq!(report["created"], 1);
    assert_eq!(report["needs_confirmation"], 0);
    assert_eq!(report["items"][0]["episode_id"], "ep_hi");
    assert_eq!(report["items"][0]["outcome"], "created");
    let doc_id = report["items"][0]["doc_id"].as_str().unwrap().to_string();

    let out = agfm(&["-w", w, "--json", "knowledge", "get", &doc_id]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let doc = stdout_json(&out);
    assert_eq!(doc["category"], "episode_summary");
    assert_eq!(doc["scope"], "world");
    assert_eq!(doc["importance"], 5);
    assert_eq!(doc["source"], "episode:ep_hi");
    assert_eq!(doc["evidence"][0]["kind"], "episode");
    assert_eq!(doc["evidence"][0]["reference"], "ep_hi");
    let out = agfm(&["-w", w, "--json", "recall", "silver key sunset"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert_eq!(stdout_json(&out)[0]["doc_id"], doc_id);

    let out = agfm(&args);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let repeat = stdout_json(&out);
    assert_eq!(repeat["already_linked"], 1);
    assert_eq!(repeat["created"], 0);
    assert!(repeat["items"].as_array().unwrap().is_empty());

    {
        let mut hub = MemoryHub::open(dir.path()).unwrap();
        hub.record_episode(
            EpisodeRequest::new(
                12,
                "Alice promised to return the silver key at sunset today",
            )
            .episode_id("ep_conflict")
            .kind("promise")
            .importance(5),
        )
        .unwrap();
        hub.close().unwrap();
    }
    let out = agfm(&args);
    assert_eq!(out.status.code(), Some(3), "stderr={}", stderr_text(&out));
    let conflict = stdout_json(&out);
    assert_eq!(conflict["needs_confirmation"], 1);
    assert_eq!(conflict["created"], 0);
    assert_eq!(conflict["items"][0]["episode_id"], "ep_conflict");
    assert_eq!(conflict["items"][0]["outcome"], "needs_confirmation");
    assert!(conflict["items"][0]["conflict_reason"].is_string());
    let out = agfm(&["-w", w, "--json", "knowledge", "get", &doc_id]);
    let unchanged = stdout_json(&out);
    assert_eq!(
        unchanged["text"],
        "Alice promised to return the silver key at sunset"
    );
    assert_eq!(unchanged["evidence"].as_array().unwrap().len(), 1);
}

#[test]
fn cli_context_add_distinguishes_empty_text_from_budget_eviction() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut hub =
            MemoryHub::with_config(Config::new(dir.path()).with_context_max_tokens(70_000))
                .unwrap();
        assert!(hub
            .add_to_context_with_importance(&"oversized critical detail ".repeat(40_000), "seed", 5)
            .unwrap());
        assert!(hub.context_info().current_tokens > 60_000);
        hub.close().unwrap();
    }
    let w = dir.path().to_str().unwrap();
    let out = agfm(&[
        "-w",
        w,
        "context",
        "add",
        "tiny low item",
        "--source",
        "new",
    ]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    let human = stdout_text(&out);
    assert!(
        human.contains("立即淘汰") && !human.contains("文本为空"),
        "unexpected human output: {human}"
    );

    let out = agfm(&["-w", w, "context", "add", "", "--source", "user"]);
    assert!(out.status.success(), "stderr={}", stderr_text(&out));
    assert!(
        stdout_text(&out).contains("文本为空"),
        "empty input should retain its distinct message"
    );
}
