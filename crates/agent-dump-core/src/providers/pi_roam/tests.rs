use super::*;
use crate::providers::contract::{Provider, Window};
use crate::query::transcript::SessionFacets;
use crate::session::Part;
use rusqlite::Connection;
use serde_json::json;

const ROOT_WS: &str = "01a29b91-ffa2-719b-938b-29d0dfe92149";
const PROJECT_WS: &str = "01a29b99-4815-719b-938b-2df078288e58";
const MAIN_ID: &str = "01a29b99-ccff-719b-938b-2e95f1cdd531";
const EMPTY_ID: &str = "01a29b95-1121-719b-938b-2b73a2c8dd22";

fn create_server_db(path: &Path) -> Connection {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE "pi.sessions.store:pi.sessions.agents" (
            "agentThing" TEXT NOT NULL PRIMARY KEY,
            "session" TEXT NOT NULL,
            "createdAt" INTEGER NOT NULL,
            "model" TEXT NOT NULL,
            "location" TEXT NOT NULL,
            "lastMessageAt" INTEGER NOT NULL,
            "answeredAt" INTEGER NOT NULL,
            "standIn" TEXT NOT NULL DEFAULT '',
            "main" TEXT NOT NULL DEFAULT '1'
        );
        CREATE TABLE "pi.sessions.store:pi.sessions.conversations" (
            "agentThing" TEXT NOT NULL,
            "conversation" TEXT NOT NULL,
            "name" TEXT NOT NULL,
            "model" TEXT NOT NULL,
            "location" TEXT NOT NULL,
            "lastActivityAt" INTEGER NOT NULL,
            "archived" INTEGER NOT NULL DEFAULT 0,
            "subagent" INTEGER NOT NULL DEFAULT 0,
            "forked" INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY ("agentThing", "conversation")
        );
        CREATE TABLE "pi.sessions.store:pi.sessions.settings" (
            "agentThing" TEXT NOT NULL,
            "conversation" TEXT NOT NULL,
            "name" TEXT NOT NULL DEFAULT '',
            "forkedAt" INTEGER,
            PRIMARY KEY ("agentThing", "conversation")
        );
        CREATE TABLE "pi.things.store:pi.things.workspaces" (
            "workspace" TEXT NOT NULL PRIMARY KEY,
            "kind" TEXT NOT NULL,
            "name" TEXT NOT NULL,
            "parent" TEXT NOT NULL,
            "madeAt" INTEGER NOT NULL,
            "touchedAt" INTEGER NOT NULL,
            "archived" INTEGER NOT NULL DEFAULT 0
        );
        "#,
    )
    .unwrap();
    conn
}

fn create_worker_db(path: &Path) -> Connection {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE "pi.harness.durable:conversations" (
            "id" INTEGER NOT NULL PRIMARY KEY,
            "owner_conversation_id" INTEGER NOT NULL,
            "owner_task_id" INTEGER NOT NULL,
            "record" TEXT NOT NULL
        );
        CREATE TABLE "pi.harness.durable:entries" (
            "id" INTEGER NOT NULL PRIMARY KEY,
            "conversation_id" INTEGER NOT NULL,
            "commit_seq" INTEGER NOT NULL,
            "record" TEXT NOT NULL
        );
        "#,
    )
    .unwrap();
    conn
}

fn insert_entry(worker: &Connection, id: i64, conv: i64, record: &Value) {
    worker
        .execute(
            r#"INSERT INTO "pi.harness.durable:entries" VALUES (?1, ?2, ?1, ?3)"#,
            rusqlite::params![id, conv, record.to_string()],
        )
        .unwrap();
}

fn fixed_provider(root: &Path) -> PiRoam {
    let owner = root.parent().unwrap_or(root).to_path_buf();
    let sessions = root.to_path_buf();
    PiRoam {
        roots: SourceRoots::located(
            move || {
                Ok(Located {
                    owner: owner.clone(),
                    sessions: sessions.clone(),
                    label: "test",
                })
            },
            root.join("missing-fallback"),
        ),
    }
}

fn discover_all(provider: &mut PiRoam) -> Discovery {
    let mut noop = |_| Ok(());
    provider.discover(Window::All, &mut noop).unwrap()
}

fn read_session(provider: &PiRoam, session: &Session) -> SessionData {
    let mut noop = |_| Ok(());
    provider.read(session, false, &mut noop).unwrap()
}

fn seed_rich_instance(instance: &Path) {
    let server = create_server_db(&instance.join("server/store.sqlite"));
    server
        .execute(
            r#"INSERT INTO "pi.things.store:pi.things.workspaces"
               VALUES (?1, 'pi.things.pi', 'Root', '', 1700000000000, 1700000000000, 0)"#,
            [ROOT_WS],
        )
        .unwrap();
    server
        .execute(
            r#"INSERT INTO "pi.things.store:pi.things.workspaces"
               VALUES (?1, 'pi.coding.project', 'bot', ?2, 1700000001000, 1700000001000, 0)"#,
            [PROJECT_WS, ROOT_WS],
        )
        .unwrap();
    server
        .execute(
            r#"INSERT INTO "pi.things.store:pi.things.workspaces"
               VALUES (?1, 'pi.sessions.session', 'Gomoku build', ?2, 1700000010000, 1700000090000, 0)"#,
            [MAIN_ID, PROJECT_WS],
        )
        .unwrap();
    server
        .execute(
            r#"INSERT INTO "pi.things.store:pi.things.workspaces"
               VALUES (?1, 'pi.sessions.session', 'My first session', ?2, 1700000005000, 1700000005000, 0)"#,
            [EMPTY_ID, ROOT_WS],
        )
        .unwrap();
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.agents"
               VALUES ('agent-main', ?1, 1700000010000,
                       '{"provider":"p1","model":"gpt-6.3-astra","thinking":"medium"}',
                       '{"machine":"m1","folder":"/workspace/bot"}',
                       1700000090000, 1700000090000, '', '1')"#,
            [MAIN_ID],
        )
        .unwrap();
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.agents"
               VALUES ('agent-empty', ?1, 1700000005000,
                       '{"provider":"p1","model":"gpt-6.3-astra","thinking":"medium"}',
                       '{"machine":"m1","folder":"/workspace/scratch"}',
                       0, 0, 'My first session', '1')"#,
            [EMPTY_ID],
        )
        .unwrap();
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.conversations"
               VALUES ('agent-main', '1', 'main', 'null', 'null', 1700000090000, 0, 0, 0)"#,
            [],
        )
        .unwrap();
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.conversations"
               VALUES ('agent-main', '2', 'Reviewer', '{"provider":"p1","model":"claude-sonnet-4","thinking":"low"}',
                       '{"machine":"m1","folder":"/workspace/bot"}', 1700000060000, 0, 1, 0)"#,
            [],
        )
        .unwrap();
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.conversations"
               VALUES ('agent-main', '3', 'ForkedHelper', 'null', 'null', 1700000075000, 1, 1, 1)"#,
            [],
        )
        .unwrap();
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.settings"
               VALUES ('agent-main', '3', 'ForkedHelper', 12)"#,
            [],
        )
        .unwrap();

    let empty_worker = create_worker_db(
        &instance.join("workers").join(EMPTY_ID).join("store.sqlite"),
    );
    empty_worker
        .execute(
            r#"INSERT INTO "pi.harness.durable:conversations" VALUES (1, 0, 0, '{"id":1}')"#,
            [],
        )
        .unwrap();

    let worker = create_worker_db(
        &instance.join("workers").join(MAIN_ID).join("store.sqlite"),
    );
    worker
        .execute(
            r#"INSERT INTO "pi.harness.durable:conversations" VALUES (1, 0, 0, '{"id":1}')"#,
            [],
        )
        .unwrap();
    worker
        .execute(
            r#"INSERT INTO "pi.harness.durable:conversations"
               VALUES (2, 1, 100, '{"id":2,"owner":{"conversationId":1,"taskId":100}}')"#,
            [],
        )
        .unwrap();
    worker
        .execute(
            r#"INSERT INTO "pi.harness.durable:conversations"
               VALUES (3, 1, 101, '{"id":3,"parent":{"conversationId":1,"at":12},"owner":{"conversationId":1,"taskId":101}}')"#,
            [],
        )
        .unwrap();

    seed_rich_main_entries(&worker);
    seed_rich_subagent_entries(&worker);
}

fn seed_rich_main_entries(worker: &Connection) {
    insert_entry(
        worker,
        8,
        1,
        &json!({
            "id": 8,
            "conversationId": 1,
            "kind": "pi.harness.input",
            "data": {
                "author": {"kind": "person", "person": "p-kevin", "name": "Kevin"},
                "chat": {"messages": 2},
                "mentions": [{"type": "file", "subject": {"path": "a.rs"}, "label": "a.rs", "at": 0, "end": 5, "blocks": 1, "outcome": "expanded"}]
            },
            "model": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "<sender kind=\"person\" name=\"Kevin\"/>"},
                    {"type": "text", "text": "<chat-digest>prior chat</chat-digest>"},
                    {"type": "text", "text": "@a.rs Build Gomoku widget"},
                    {"type": "text", "text": "EXPANDED FILE BODY SHOULD BE STRIPPED"}
                ],
                "timestamp": 1_700_000_011_000_i64
            }]
        }),
    );
    insert_entry(
        worker,
        9,
        1,
        &json!({
            "id": 9,
            "conversationId": 1,
            "kind": "pi.system",
            "model": [{"role": "system", "content": "", "timestamp": 1_700_000_011_500_i64}]
        }),
    );
    insert_entry(
        worker,
        12,
        1,
        &json!({
            "id": 12,
            "conversationId": 1,
            "kind": "pi.assistant",
            "model": [{
                "role": "assistant",
                "provider": "openai",
                "model": "gpt-6.3-astra",
                "stopReason": "toolUse",
                "timestamp": 1_700_000_020_000_i64,
                "usage": {
                    "input": 1000,
                    "output": 200,
                    "cacheRead": 500,
                    "cacheWrite": 0,
                    "reasoning": 50,
                    "totalTokens": 1700,
                    "cost": {"total": 0.05}
                },
                "content": [
                    {"type": "thinking", "thinking": "Plan widget and spawn helpers"},
                    {"type": "toolCall", "id": "call-cm-1", "name": "codemode", "arguments": {"code": "spawn()"}}
                ]
            }]
        }),
    );
    insert_entry(
        worker,
        15,
        1,
        &json!({
            "id": 15,
            "conversationId": 1,
            "kind": "pi.tool-result",
            "data": {
                "diagnostics": [{"code": "info", "severity": "info", "message": "diagnostic tail"}]
            },
            "model": [{
                "role": "toolResult",
                "toolCallId": "call-cm-1",
                "toolName": "codemode",
                "isError": false,
                "durationMs": 120,
                "timestamp": 1_700_000_025_000_i64,
                "content": [
                    {"type": "text", "text": "Script completed"},
                    {"type": "text", "text": "RENDERED DIAGNOSTICS TAIL"}
                ],
                "details": {
                    "calls": [
                        {
                            "id": 1,
                            "name": "pi__subagents__tools__spawn",
                            "args": "{\"name\":\"Reviewer\",\"task\":\"Review code\"}",
                            "status": "ok",
                            "durationMs": 40,
                            "subject": {"conversation": "2"}
                        },
                        {
                            "id": 2,
                            "name": "pi__subagents__tools__spawn",
                            "args": "{\"name\":\"ForkedHelper\",\"task\":\"Check fork\"}",
                            "status": "ok",
                            "durationMs": 30,
                            "subject": {"conversation": "3"}
                        }
                    ]
                }
            }]
        }),
    );
    insert_entry(
        worker,
        18,
        1,
        &json!({
            "id": 18,
            "conversationId": 1,
            "kind": "pi.harness.input",
            "data": {
                "author": {"kind": "subagent", "conversation": "2", "name": "Reviewer", "outcome": "answered"}
            },
            "model": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "<sender kind=\"subagent\" name=\"Reviewer\"/>"},
                    {"type": "text", "text": "Review passed cleanly."}
                ],
                "timestamp": 1_700_000_061_000_i64
            }]
        }),
    );
    insert_entry(
        worker,
        20,
        1,
        &json!({
            "id": 20,
            "conversationId": 1,
            "kind": "pi.html-widgets.send",
            "data": {
                "harness": "drawn",
                "author": {"kind": "person", "person": "p-kevin", "name": "Kevin"},
                "drawn": {"widget": "w1", "name": "Gomoku", "version": 1, "json": "{\"move\":\"H8\"}"}
            },
            "model": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "<sender kind=\"person\" name=\"Kevin\"/>"},
                    {"type": "text", "text": "<widget-send name=\"Gomoku\">{\"move\":\"H8\"}</widget-send>"}
                ],
                "timestamp": 1_700_000_070_000_i64
            }]
        }),
    );
    insert_entry(
        worker,
        22,
        1,
        &json!({
            "id": 22,
            "conversationId": 1,
            "kind": "pi.compaction",
            "head": 22,
            "data": {"reason": "manual"},
            "model": [{
                "role": "user",
                "content": "The conversation history before this point was compacted into the following summary:\n\n<summary>\nBuilt Gomoku widget and reviewed it.\n</summary>",
                "timestamp": 1_700_000_080_000_i64
            }]
        }),
    );
    insert_entry(
        worker,
        25,
        1,
        &json!({
            "id": 25,
            "conversationId": 1,
            "kind": "pi.assistant",
            "model": [{
                "role": "assistant",
                "provider": "openai",
                "model": "gpt-6.3-astra",
                "stopReason": "toolUse",
                "timestamp": 1_700_000_085_000_i64,
                "content": [
                    {"type": "toolCall", "id": "call-send-1", "name": "pi__subagents__tools__send", "arguments": {"to": "Reviewer", "message": "One more check"}}
                ]
            }]
        }),
    );
    insert_entry(
        worker,
        26,
        1,
        &json!({
            "id": 26,
            "conversationId": 1,
            "kind": "pi.tool-result",
            "data": {"diagnostics": []},
            "model": [{
                "role": "toolResult",
                "toolCallId": "call-send-1",
                "toolName": "pi__subagents__tools__send",
                "isError": false,
                "details": {"conversation": "2"},
                "content": [{"type": "text", "text": "{\"sent\":true}"}],
                "timestamp": 1_700_000_086_000_i64
            }]
        }),
    );
}

fn seed_rich_subagent_entries(worker: &Connection) {
    insert_entry(
        worker,
        30,
        2,
        &json!({
            "id": 30,
            "conversationId": 2,
            "kind": "pi.harness.input",
            "data": {"author": {"kind": "conversation", "conversation": "1", "name": "main", "main": true}},
            "model": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "<sender kind=\"conversation\" name=\"main\"/>"},
                    {"type": "text", "text": "Review code"}
                ],
                "timestamp": 1_700_000_030_000_i64
            }]
        }),
    );
    insert_entry(
        worker,
        31,
        2,
        &json!({
            "id": 31,
            "conversationId": 2,
            "kind": "pi.assistant",
            "model": [{
                "role": "assistant",
                "provider": "anthropic",
                "model": "claude-sonnet-4",
                "stopReason": "stop",
                "timestamp": 1_700_000_060_000_i64,
                "usage": {
                    "input": 300,
                    "output": 100,
                    "cacheRead": 0,
                    "cacheWrite": 0,
                    "reasoning": 0,
                    "totalTokens": 400,
                    "cost": {"total": 0.01}
                },
                "content": [{"type": "text", "text": "Looks good!"}]
            }]
        }),
    );
    insert_entry(
        worker,
        40,
        3,
        &json!({
            "id": 40,
            "conversationId": 3,
            "kind": "pi.harness.input",
            "data": {"author": {"kind": "conversation", "conversation": "1", "name": "main", "main": true}},
            "model": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "<sender kind=\"conversation\" name=\"main\"/>"},
                    {"type": "text", "text": "Check fork"}
                ],
                "timestamp": 1_700_000_070_000_i64
            }]
        }),
    );
    insert_entry(
        worker,
        41,
        3,
        &json!({
            "id": 41,
            "conversationId": 3,
            "kind": "pi.assistant",
            "model": [{
                "role": "assistant",
                "provider": "openai",
                "model": "gpt-6.3-astra",
                "stopReason": "stop",
                "timestamp": 1_700_000_075_000_i64,
                "usage": {
                    "input": 200,
                    "output": 40,
                    "cacheRead": 0,
                    "cacheWrite": 0,
                    "reasoning": 0,
                    "totalTokens": 240,
                    "cost": {"total": 0.005}
                },
                "content": [{"type": "text", "text": "Fork verified"}]
            }]
        }),
    );
}

#[test]
fn discovers_sessions_filters_empty_and_computes_usage() {
    let dir = tempfile::tempdir().unwrap();
    seed_rich_instance(&dir.path().join("default"));

    let mut provider = fixed_provider(dir.path());
    let discovery = discover_all(&mut provider);
    assert!(discovery.available);
    assert!(discovery.failures.is_empty());

    let by_id: HashMap<&str, &Session> = discovery
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();
    assert_eq!(by_id.len(), 3);
    assert!(!by_id.contains_key(EMPTY_ID));

    let main_session = by_id[MAIN_ID];
    assert_eq!(main_session.title, "Gomoku build");
    assert_eq!(main_session.directory, "/workspace/bot");
    assert_eq!(main_session.project.as_deref(), Some("bot"));
    assert_eq!(main_session.model, "gpt-6.3-astra");
    assert_eq!(
        main_session.subtargets,
        vec![format!("{MAIN_ID}.2"), format!("{MAIN_ID}.3")]
    );
    assert_eq!(main_session.message_count, Some(6));

    let main_data = read_session(&provider, main_session);
    assert_eq!(main_data.messages.len(), 6);
    assert_eq!(main_data.stats.total_input_tokens, 1500.into());
    assert_eq!(main_data.stats.total_output_tokens, 200.into());
    assert_eq!(main_data.stats.total_cache_read_tokens, 500);
    assert_eq!(main_data.stats.total_tokens, Some(1700.into()));
    assert_eq!(main_data.stats.total_cost.as_f64(), Some(0.05));
    assert!(matches!(
        &main_data.messages[0].parts[..],
        [Part::Text(t)] if t.text == "@a.rs Build Gomoku widget"
    ));
    assert_eq!(main_data.messages[3].role, "user");
    assert_eq!(main_data.messages[4].role, "compaction");
    assert!(matches!(
        &main_data.messages[4].parts[..],
        [Part::Text(t)] if t.text == "Built Gomoku widget and reviewed it."
    ));
}

#[test]
fn links_codemode_nested_spawns_direct_calls_and_subagent_reports() {
    let dir = tempfile::tempdir().unwrap();
    seed_rich_instance(&dir.path().join("default"));

    let mut provider = fixed_provider(dir.path());
    let discovery = discover_all(&mut provider);
    let main_session =
        discovery.sessions.iter().find(|s| s.id == MAIN_ID).unwrap();
    let main_data = read_session(&provider, main_session);

    let spawn_msg = &main_data.messages[1];
    assert_eq!(spawn_msg.subagent_id, None);
    assert_eq!(spawn_msg.parts.len(), 4);
    let Part::Tool(cm_tool) = &spawn_msg.parts[1] else {
        panic!("expected codemode tool");
    };
    let cm_output = cm_tool.state["output"].as_array().unwrap();
    assert_eq!(cm_output.len(), 1);
    assert_eq!(cm_output[0]["text"], "Script completed");

    let Part::Tool(nested1) = &spawn_msg.parts[2] else {
        panic!("expected nested spawn 1");
    };
    assert_eq!(nested1.call_id, "call-cm-1/c1");
    assert_eq!(
        nested1.subagent_id.as_deref(),
        Some(format!("{MAIN_ID}.2").as_str())
    );
    assert_eq!(nested1.nickname.as_deref(), Some("Reviewer"));

    let Part::Tool(nested2) = &spawn_msg.parts[3] else {
        panic!("expected nested spawn 2");
    };
    assert_eq!(nested2.call_id, "call-cm-1/c2");
    assert_eq!(
        nested2.subagent_id.as_deref(),
        Some(format!("{MAIN_ID}.3").as_str())
    );
    assert_eq!(nested2.nickname.as_deref(), Some("ForkedHelper"));

    assert_eq!(
        main_data.messages[2].subagent_id.as_deref(),
        Some(format!("{MAIN_ID}.2").as_str())
    );
    assert_eq!(main_data.messages[2].nickname.as_deref(), Some("Reviewer"));
    assert_eq!(
        main_data.messages[5].subagent_id.as_deref(),
        Some(format!("{MAIN_ID}.2").as_str())
    );
    assert!(
        SessionFacets::extract("pi-roam", main_session, &main_data)
            .has_subagent
    );
}

#[test]
fn reads_fresh_and_forked_subagent_sessions_without_parent_duplication() {
    let dir = tempfile::tempdir().unwrap();
    seed_rich_instance(&dir.path().join("default"));

    let mut provider = fixed_provider(dir.path());
    let discovery = discover_all(&mut provider);
    let by_id: HashMap<&str, &Session> = discovery
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();

    let child2_id = format!("{MAIN_ID}.2");
    let child2 = by_id[child2_id.as_str()];
    assert_eq!(child2.title, "Reviewer");
    assert_eq!(child2.model, "claude-sonnet-4");
    assert_eq!(child2.project.as_deref(), Some("bot"));
    assert_eq!(child2.message_count, Some(2));
    let child2_data = read_session(&provider, child2);
    assert_eq!(child2_data.extra["parent_session_id"], MAIN_ID);
    assert_eq!(child2_data.stats.total_tokens, Some(400.into()));
    assert_eq!(child2_data.stats.total_cost.as_f64(), Some(0.01));

    let child3_id = format!("{MAIN_ID}.3");
    let child3 = by_id[child3_id.as_str()];
    assert_eq!(child3.title, "ForkedHelper");
    assert_eq!(child3.message_count, Some(2));
    assert_eq!(child3.source_metadata["forked"], true);
    assert_eq!(child3.source_metadata["forked_at"], 12);
    assert_eq!(child3.source_metadata["archived"], true);
    let child3_data = read_session(&provider, child3);
    assert_eq!(child3_data.extra["parent_session_id"], MAIN_ID);
    assert_eq!(child3_data.messages.len(), 2);
    assert_eq!(child3_data.stats.total_tokens, Some(240.into()));

    let mut noop = |_| Ok(());
    let found = provider.find(&child2_id, &mut noop).unwrap();
    assert_eq!(
        found.session.as_ref().map(|s| s.id.as_str()),
        Some(child2_id.as_str())
    );
    assert!(
        provider
            .find("../escape", &mut noop)
            .unwrap()
            .session
            .is_none()
    );
}

#[test]
fn main_conversation_walks_fork_ancestry_when_main_switched() {
    let dir = tempfile::tempdir().unwrap();
    let instance = dir.path().join("default");
    let server = create_server_db(&instance.join("server/store.sqlite"));
    let sid = "01a29b99-1111-719b-938b-000000000001";
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.agents"
               VALUES ('a1', ?1, 1700000000000, 'null', 'null', 1700000020000, 1700000020000, '', '2')"#,
            [sid],
        )
        .unwrap();
    drop(server);

    let worker = create_worker_db(
        &instance.join("workers").join(sid).join("store.sqlite"),
    );
    worker
        .execute(
            r#"INSERT INTO "pi.harness.durable:conversations" VALUES (1, 0, 0, '{"id":1}')"#,
            [],
        )
        .unwrap();
    worker
        .execute(
            r#"INSERT INTO "pi.harness.durable:conversations"
               VALUES (2, 0, 0, '{"id":2,"parent":{"conversationId":1,"at":2}}')"#,
            [],
        )
        .unwrap();
    insert_entry(
        &worker,
        1,
        1,
        &json!({"id": 1, "conversationId": 1, "kind": "pi.user", "model": [{"role": "user", "content": "ancestor prompt", "timestamp": 1_700_000_001_000_i64}]}),
    );
    insert_entry(
        &worker,
        2,
        1,
        &json!({"id": 2, "conversationId": 1, "kind": "pi.assistant", "model": [{"role": "assistant", "content": [{"type": "text", "text": "ancestor reply"}], "timestamp": 1_700_000_002_000_i64}]}),
    );
    insert_entry(
        &worker,
        3,
        1,
        &json!({"id": 3, "conversationId": 1, "kind": "pi.user", "model": [{"role": "user", "content": "abandoned branch prompt", "timestamp": 1_700_000_003_000_i64}]}),
    );
    insert_entry(
        &worker,
        4,
        2,
        &json!({"id": 4, "conversationId": 2, "kind": "pi.user", "model": [{"role": "user", "content": "branched follow-up", "timestamp": 1_700_000_004_000_i64}]}),
    );
    drop(worker);

    let mut provider = fixed_provider(dir.path());
    let discovery = discover_all(&mut provider);
    assert_eq!(discovery.sessions.len(), 1);
    let data = read_session(&provider, &discovery.sessions[0]);
    let texts: Vec<&str> = data
        .messages
        .iter()
        .filter_map(|m| m.parts.first().and_then(Part::content))
        .collect();
    assert_eq!(
        texts,
        vec!["ancestor prompt", "ancestor reply", "branched follow-up"]
    );
}
