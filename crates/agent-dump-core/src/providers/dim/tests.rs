use super::*;
use crate::query::transcript::SessionFacets;
use crate::session::Part;
use serde_json::json;

fn create_dim_db(path: &Path) -> Connection {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE providers (
             provider_id TEXT NOT NULL PRIMARY KEY,
             version INTEGER NOT NULL,
             record TEXT NOT NULL
         );
         CREATE TABLE agent_sessions (
             session_id TEXT NOT NULL PRIMARY KEY,
             config TEXT NOT NULL,
             created_at_ms INTEGER NOT NULL,
             leader_session_id TEXT,
             origin TEXT NOT NULL DEFAULT 'client'
         );
         CREATE TABLE session_metadata (
             session_id TEXT NOT NULL PRIMARY KEY,
             revision INTEGER NOT NULL,
             title TEXT,
             title_source TEXT
         );
         CREATE TABLE session_catalog (
             session_id TEXT NOT NULL PRIMARY KEY,
             updated_at_ms INTEGER NOT NULL,
             preview TEXT,
             cwd TEXT NOT NULL
         );
         CREATE TABLE timeline_branches (
             session_id TEXT NOT NULL,
             branch_id TEXT NOT NULL,
             info TEXT NOT NULL,
             sequence INTEGER NOT NULL,
             PRIMARY KEY (session_id, branch_id)
         );
         CREATE TABLE timeline_events (
             session_id TEXT NOT NULL,
             branch_id TEXT NOT NULL,
             sequence INTEGER NOT NULL,
             last_sequence INTEGER NOT NULL,
             batch_end INTEGER NOT NULL,
             kind TEXT NOT NULL,
             body TEXT NOT NULL,
             has_user INTEGER NOT NULL DEFAULT 0,
             PRIMARY KEY (session_id, branch_id, sequence)
         );",
    )
    .unwrap();
    db
}

fn event_row(
    id: &str,
    seq: i64,
    create_at: i64,
    ev_type: &str,
    name: &str,
    data: &Value,
) -> String {
    json!({
        "encoding": "event",
        "record": {
            "event": {
                "id": id,
                "sequence": seq,
                "create_at": create_at,
                "type": ev_type,
                "name": name,
                "data": data,
            },
            "refs": null,
            "trace": null,
            "batch_end": seq,
        }
    })
    .to_string()
}

fn output_row(
    turn_id: &str,
    request_id: &str,
    started_at: i64,
    ev_type: &str,
    name: &str,
    deltas: &[(i64, i64, &str)],
) -> String {
    let records: Vec<Value> = deltas
        .iter()
        .map(|(seq, ts, delta)| {
            json!({
                "event": {
                    "id": format!("ev-{seq}"),
                    "sequence": seq,
                    "create_at": ts,
                    "type": ev_type,
                    "name": name,
                    "data": {
                        "turn_id": turn_id,
                        "request_id": request_id,
                        "delta": delta,
                    }
                },
                "refs": null,
                "trace": null,
                "batch_end": seq,
            })
        })
        .collect();
    json!({
        "encoding": "output",
        "turn_id": turn_id,
        "request_id": request_id,
        "started_at": started_at,
        "records": records,
    })
    .to_string()
}

fn insert_event(
    db: &Connection,
    session_id: &str,
    seq: i64,
    last_seq: i64,
    kind: &str,
    body: &str,
    has_user: i64,
) {
    db.execute(
        "INSERT INTO timeline_events \
         (session_id, branch_id, sequence, last_sequence, batch_end, kind, body, has_user) \
         VALUES (?1, 'main', ?2, ?3, ?3, ?4, ?5, ?6)",
        rusqlite::params![session_id, seq, last_seq, kind, body, has_user],
    )
    .unwrap();
}

fn seed_alpha_and_child(db: &Connection) {
    db.execute(
        "INSERT INTO providers VALUES ('prov-uuid', 1, ?1)",
        [json!({
            "displayName": "Volcengine Ark",
            "credential": "secret-must-not-appear"
        })
        .to_string()],
    )
    .unwrap();

    db.execute(
        "INSERT INTO agent_sessions VALUES ('alpha-1', ?1, 1768478400000, NULL, 'acp')",
        [json!({
            "cwd": "/work/agent-dump",
            "model": { "providerId": "prov-uuid", "modelId": "gpt-5" }
        })
        .to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO session_metadata VALUES ('alpha-1', 1, ?1, 'auto')",
        ["<user_request> Check PRs </user_request> <t3_code_instructions> ## T3 C"],
    )
    .unwrap();
    db.execute(
        "INSERT INTO session_catalog VALUES ('alpha-1', 1768478460000, 'Check PRs', '/work/agent-dump')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO timeline_branches VALUES ('alpha-1', 'main', '{\"id\":\"main\"}', 15)",
        [],
    )
    .unwrap();

    db.execute(
        "INSERT INTO agent_sessions VALUES ('child-1', ?1, 1768478410000, 'alpha-1', 'internal')",
        [json!({
            "cwd": "/work/agent-dump",
            "model": { "providerId": "openai", "modelId": "gpt-5-mini" }
        })
        .to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO session_catalog VALUES ('child-1', 1768478420000, 'Subtask', '/work/agent-dump')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO timeline_branches VALUES ('child-1', 'main', '{\"id\":\"main\"}', 2)",
        [],
    )
    .unwrap();
    insert_event(
        db,
        "child-1",
        1,
        1,
        "input/message",
        &event_row(
            "u-child",
            1,
            1_768_478_411_000,
            "input",
            "message",
            &json!({ "user": { "content": [{ "type": "text", "text": "Inspect build" }] } }),
        ),
        1,
    );
    insert_event(
        db,
        "child-1",
        2,
        2,
        "step/model-content",
        &event_row(
            "mc-child",
            2,
            1_768_478_415_000,
            "step",
            "model-content",
            &json!({
                "turn_id": "t-c1",
                "request_id": "r-c1",
                "content": [{ "type": "text", "text": "Build passes." }]
            }),
        ),
        0,
    );

    insert_event(
        db,
        "alpha-1",
        1,
        1,
        "input/message",
        &event_row(
            "sys-1",
            1,
            1_768_478_400_100,
            "input",
            "message",
            &json!({ "blocks": [{ "type": "raw", "text": "<dim-state source=\"dim/environment/date\">2027-01-02</dim-state>" }] }),
        ),
        0,
    );
    insert_event(
        db,
        "alpha-1",
        2,
        2,
        "input/message",
        &event_row(
            "u-1",
            2,
            1_768_478_401_000,
            "input",
            "message",
            &json!({
                "user": {
                    "content": [
                        { "type": "text", "text": "<user_request>\nCheck PRs\n</user_request>\n\n<t3_code_instructions>\nIgnore me\n</t3_code_instructions>" },
                        { "type": "text", "text": "<dim-hooks kind=\"prompt-submit\">hook payload</dim-hooks>" },
                        { "type": "text", "text": "<runtime_info>runtime details</runtime_info>" }
                    ]
                }
            }),
        ),
        1,
    );
    insert_event(
        db,
        "alpha-1",
        3,
        3,
        "model/call",
        &event_row(
            "mc-1",
            3,
            1_768_478_402_000,
            "model",
            "call",
            &json!({
                "turn_id": "t-1",
                "request_id": "r-1",
                "request": { "providerId": "prov-uuid", "modelId": "gpt-5" }
            }),
        ),
        0,
    );
    insert_event(
        db,
        "alpha-1",
        4,
        5,
        "step/thinking",
        &output_row(
            "t-1",
            "r-1",
            1_768_478_403_000,
            "step",
            "thinking",
            &[
                (4, 1_768_478_403_000, "Check "),
                (5, 1_768_478_403_500, "repo"),
            ],
        ),
        0,
    );
    insert_event(
        db,
        "alpha-1",
        6,
        6,
        "step/tool-use",
        &event_row(
            "tu-1",
            6,
            1_768_478_404_000,
            "step",
            "tool-use",
            &json!({
                "turn_id": "t-1",
                "request_id": "r-1",
                "call": {
                    "id": "call-exec",
                    "name": "exec",
                    "input": { "command": "git status", "title": "Git status" }
                }
            }),
        ),
        0,
    );
    insert_event(
        db,
        "alpha-1",
        7,
        7,
        "step/tool-call",
        &event_row(
            "tc-1",
            7,
            1_768_478_404_500,
            "step",
            "tool-call",
            &json!({
                "turn_id": "t-1",
                "request_id": "r-1",
                "calls": [
                    { "id": "call-exec", "name": "exec", "input": { "command": "git status", "title": "Git status" } },
                    { "id": "call-read", "name": "read", "input": { "path": "src/main.rs" } },
                    { "id": "call-agent", "name": "agent", "input": { "action": "request", "title": "Check build", "profile": { "name": "Builder" } } }
                ]
            }),
        ),
        0,
    );
    insert_event(
        db,
        "alpha-1",
        8,
        8,
        "step/text",
        &output_row(
            "t-1",
            "r-1",
            1_768_478_405_000,
            "step",
            "text",
            &[(8, 1_768_478_405_000, "All clean.")],
        ),
        0,
    );
    insert_event(
        db,
        "alpha-1",
        9,
        9,
        "step/model-content",
        &event_row(
            "mcont-1",
            9,
            1_768_478_405_500,
            "step",
            "model-content",
            &json!({
                "turn_id": "t-1",
                "request_id": "r-1",
                "content": [
                    { "type": "thinking", "thinking": "" },
                    { "type": "text", "text": "All clean." },
                    { "type": "tool_use", "id": "call-exec", "name": "exec", "input": { "command": "git status" } }
                ]
            }),
        ),
        0,
    );
    insert_event(
        db,
        "alpha-1",
        10,
        10,
        "model/usage",
        &event_row(
            "usage-1",
            10,
            1_768_478_406_000,
            "model",
            "usage",
            &json!({
                "turn_id": "t-1",
                "request_id": "r-1",
                "usage": {
                    "promptTokens": 1000.0,
                    "completionTokens": 200.0,
                    "totalTokens": 1200.0,
                    "cacheReadTokens": 400.0,
                    "cacheWriteTokens": 50.0,
                    "reasoningTokens": 50.0,
                    "cost": 0.0125,
                    "currency": "USD"
                }
            }),
        ),
        0,
    );
    insert_event(
        db,
        "alpha-1",
        11,
        11,
        "step/model-output-end",
        &event_row(
            "end-1",
            11,
            1_768_478_406_500,
            "step",
            "model-output-end",
            &json!({
                "turn_id": "t-1",
                "request_id": "r-1",
                "status": "completed",
                "finish_reason": "tool_use"
            }),
        ),
        0,
    );
    insert_event(
        db,
        "alpha-1",
        12,
        12,
        "step/tool-result",
        &event_row(
            "tr-1",
            12,
            1_768_478_409_000,
            "step",
            "tool-result",
            &json!({
                "turn_id": "t-1",
                "request_id": "r-1",
                "results": [
                    {
                        "call_id": "call-exec",
                        "result": {
                            "content": "On branch main\n",
                            "structuredContent": { "exitCode": 0, "wallTimeMs": 42, "cwd": "/work/agent-dump" }
                        }
                    },
                    {
                        "call_id": "call-read",
                        "result": {
                            "content": "1|fn main() {}",
                            "structuredContent": { "path": "src/main.rs", "totalLines": 1 }
                        }
                    },
                    {
                        "call_id": "call-agent",
                        "result": {
                            "content": "Dispatched",
                            "structuredContent": { "sessionId": "child-1", "status": "completed" }
                        }
                    }
                ]
            }),
        ),
        0,
    );
}

fn assert_alpha_messages(data: &SessionData) {
    assert_eq!(data.messages.len(), 2);
    assert_eq!(data.messages[0].role, "user");
    assert_eq!(data.messages[0].parts.len(), 1);
    assert_eq!(data.messages[0].parts[0].content(), Some("Check PRs"));

    let assistant = &data.messages[1];
    assert_eq!(assistant.agent.as_deref(), Some("dim"));
    assert_eq!(assistant.provider.as_deref(), Some("Volcengine Ark"));
    assert_eq!(assistant.model, Some(json!("gpt-5")));
    assert_eq!(assistant.subagent_id.as_deref(), Some("child-1"));
    assert_eq!(assistant.time_completed, json!(1_768_478_406_500_i64));
    assert_eq!(assistant.tokens["input"], json!(1000));
    assert_eq!(assistant.tokens["output"], json!(150));
    assert_eq!(assistant.tokens["reasoning"], json!(50));
    assert_eq!(assistant.parts.len(), 5);
    assert!(matches!(
        &assistant.parts[0],
        Part::Reasoning(r) if r.text == "Check repo"
    ));
    assert!(matches!(
        &assistant.parts[1],
        Part::Tool(t)
            if t.tool == "exec"
                && t.title == "Git status"
                && t.state["status"] == "completed"
    ));
    assert!(matches!(
        &assistant.parts[3],
        Part::Tool(t)
            if t.tool == "agent"
                && t.subagent_id.as_deref() == Some("child-1")
                && t.nickname.as_deref() == Some("Builder")
    ));
    assert_eq!(assistant.parts[4].content(), Some("All clean."));
    assert!(
        !serde_json::to_string(data)
            .unwrap()
            .contains("secret-must-not-appear")
    );
}

#[test]
fn projects_timeline_tools_usage_subagents_and_t3_wrappers() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("rust/dimcode.sqlite");
    let db = create_dim_db(&db_path);
    seed_alpha_and_child(&db);

    let sessions = scan_db(&db, &db_path, None, None).unwrap();
    assert_eq!(sessions.len(), 2);

    let alpha = sessions.iter().find(|s| s.id == "alpha-1").unwrap();
    assert_eq!(alpha.title, "Check PRs");
    assert_eq!(alpha.directory, "/work/agent-dump");
    assert_eq!(alpha.model, "gpt-5");
    assert_eq!(alpha.message_count, Some(2));
    assert_eq!(alpha.subtargets, vec!["child-1"]);

    let data = read_session_from_db(&db, alpha).unwrap();
    assert_eq!(data.stats.input_tokens(), 1000);
    assert_eq!(data.stats.output_tokens(), 200);
    assert_eq!(data.stats.cache_read_tokens(), 400);
    assert_eq!(data.stats.cache_write_tokens(), 50);
    assert_eq!(data.stats.resolved_total_tokens(), 1200);
    assert_eq!(data.stats.recorded_cost_usd(), Some(0.0125));
    assert_alpha_messages(&data);

    let expected_usage = SessionUsage::from_session_data(&data, &alpha.model);
    let bulk_usage = transcript::read_usages_bulk(&db, &[alpha])
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(bulk_usage, expected_usage);

    let facets = SessionFacets::extract("dim", alpha, &data);
    assert!(facets.has_subagent && !facets.has_error);
    assert!(facets.files.contains(&"src/main.rs".to_owned()));
    assert!(facets.models.contains(&"gpt-5".to_owned()));

    let child = sessions.iter().find(|s| s.id == "child-1").unwrap();
    let child_data = read_session_from_db(&db, child).unwrap();
    assert_eq!(child_data.extra["parent_session_id"], json!("alpha-1"));
    assert_eq!(
        child_data.messages[1].parts[0].content(),
        Some("Build passes.")
    );
}

#[test]
fn interrupt_and_failed_turn_and_non_usd_cost_and_non_main_branch() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("rust/dimcode.sqlite");
    let db = create_dim_db(&db_path);

    db.execute(
        "INSERT INTO agent_sessions VALUES ('s-err', ?1, 1768478400000, NULL, 'client')",
        [json!({ "cwd": "/work/demo" }).to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO timeline_branches VALUES ('s-err', 'alt', '{\"id\":\"alt\"}', 5)",
        [],
    )
    .unwrap();
    for (seq, kind, body, has_user) in [
        (
            1,
            "input/message",
            event_row(
                "u1",
                1,
                1_768_478_401_000,
                "input",
                "message",
                &json!({
                    "user": {
                        "content": [
                            { "type": "attachment", "name": "notes.md", "mediaType": "text/markdown", "text": "" },
                            { "type": "image", "source": { "mediaType": "image/png", "data": "AA==" } }
                        ]
                    }
                }),
            ),
            1,
        ),
        (
            2,
            "step/tool-use",
            event_row(
                "tu1",
                2,
                1_768_478_402_000,
                "step",
                "tool-use",
                &json!({
                    "request_id": "r1",
                    "call": { "id": "c1", "name": "exec", "input": { "command": "sleep 60" } }
                }),
            ),
            0,
        ),
        (
            3,
            "stop/interrupt",
            event_row(
                "int1",
                3,
                1_768_478_403_000,
                "stop",
                "interrupt",
                &json!({ "reason": "User interrupted" }),
            ),
            0,
        ),
        (
            4,
            "model/usage",
            event_row(
                "usg1",
                4,
                1_768_478_404_000,
                "model",
                "usage",
                &json!({
                    "request_id": "r1",
                    "usage": {
                        "promptTokens": 100.0,
                        "completionTokens": 20.0,
                        "cost": 1.5,
                        "currency": "CNY"
                    }
                }),
            ),
            0,
        ),
        (
            5,
            "step/model-output-end",
            event_row(
                "end2",
                5,
                1_768_478_405_000,
                "step",
                "model-output-end",
                &json!({
                    "request_id": "r2",
                    "status": "failed",
                    "error": "rate limit exceeded"
                }),
            ),
            0,
        ),
    ] {
        db.execute(
            "INSERT INTO timeline_events \
             (session_id, branch_id, sequence, last_sequence, batch_end, kind, body, has_user) \
             VALUES ('s-err', 'alt', ?1, ?1, ?1, ?2, ?3, ?4)",
            rusqlite::params![seq, kind, body, has_user],
        )
        .unwrap();
    }

    let sessions = scan_db(&db, &db_path, None, None).unwrap();
    assert_eq!(sessions.len(), 1);
    let s = &sessions[0];
    assert_eq!(s.title, "Attachment: notes.md (text/markdown)");

    let data = read_session_from_db(&db, s).unwrap();
    assert_eq!(data.messages.len(), 3);
    assert!(matches!(
        &data.messages[1].parts[0],
        Part::Tool(t) if t.state["status"] == "unknown"
    ));
    assert_eq!(data.stats.recorded_cost_usd(), None);
    assert_eq!(
        data.messages[2].parts[0].content(),
        Some("rate limit exceeded")
    );
    assert!(SessionFacets::extract("dim", s, &data).has_error);
}
