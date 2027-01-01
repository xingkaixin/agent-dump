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
        PRAGMA synchronous = OFF;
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
        PRAGMA synchronous = OFF;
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
    fixed_provider_with_cache(root, TestCache::Disabled)
}

fn fixed_provider_with_cache(root: &Path, cache: TestCache) -> PiRoam {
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
        cache_override: Some(cache),
        worker_opens: AtomicUsize::new(0),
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

fn set_mtime(path: &Path, time: std::time::SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

fn system_time_ms(time: std::time::SystemTime) -> i64 {
    i64::try_from(
        time.duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn seed_simple_worker(
    instance: &Path,
    sid: &str,
    prompt: &str,
    ts_ms: i64,
    wal_mode: bool,
) -> PathBuf {
    let path = instance.join("workers").join(sid).join("store.sqlite");
    let worker = create_worker_db(&path);
    if wal_mode {
        worker.pragma_update(None, "journal_mode", "WAL").unwrap();
        worker.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    }
    worker
        .execute(
            r#"INSERT INTO "pi.harness.durable:conversations" VALUES (1, 0, 0, '{"id":1}')"#,
            [],
        )
        .unwrap();
    insert_entry(
        &worker,
        1,
        1,
        &json!({
            "id": 1,
            "conversationId": 1,
            "kind": "pi.user",
            "model": [{"role": "user", "content": prompt, "timestamp": ts_ms}]
        }),
    );
    insert_entry(
        &worker,
        2,
        1,
        &json!({
            "id": 2,
            "conversationId": 1,
            "kind": "pi.assistant",
            "model": [{
                "role": "assistant",
                "model": "gpt-6.3-astra",
                "content": [{"type": "text", "text": "ok"}],
                "timestamp": ts_ms + 1_000
            }]
        }),
    );
    drop(worker);
    path
}

fn seed_server_session(
    server: &Connection,
    agent_thing: &str,
    sid: &str,
    title: &str,
    parent_ws: &str,
    created_ms: i64,
    updated_ms: i64,
) {
    server
        .execute(
            r#"INSERT INTO "pi.things.store:pi.things.workspaces"
               VALUES (?1, 'pi.sessions.session', ?2, ?3, ?4, ?5, 0)"#,
            rusqlite::params![sid, title, parent_ws, created_ms, updated_ms],
        )
        .unwrap();
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.agents"
               VALUES (?1, ?2, ?3, '{"model":"gpt-6.3-astra"}',
                       '{"folder":"/workspace/demo"}', ?4, ?4, '', '1')"#,
            rusqlite::params![agent_thing, sid, created_ms, updated_ms],
        )
        .unwrap();
}

#[test]
fn cutoff_pruning_skips_old_workers_and_preserves_recent_subagents_and_wal() {
    let dir = tempfile::tempdir().unwrap();
    let instance = dir.path().join("default");
    let now = std::time::SystemTime::now();
    let old_time = now - std::time::Duration::from_secs(60 * 86_400);
    let recent_time = now - std::time::Duration::from_secs(86_400);
    let old_ms = system_time_ms(old_time);
    let recent_ms = system_time_ms(recent_time);

    let server = create_server_db(&instance.join("server/store.sqlite"));
    server
        .execute(
            r#"INSERT INTO "pi.things.store:pi.things.workspaces"
               VALUES (?1, 'pi.things.pi', 'Root', '', ?2, ?2, 0)"#,
            rusqlite::params![ROOT_WS, old_ms],
        )
        .unwrap();

    // 1. Old corrupt worker must be pruned before opening under 7-day windows.
    let old_corrupt_id = "01a29b99-0001-719b-938b-000000000001";
    seed_server_session(
        &server,
        "a-old-corrupt",
        old_corrupt_id,
        "Old Corrupt",
        ROOT_WS,
        old_ms,
        old_ms,
    );
    let old_corrupt_path = instance
        .join("workers")
        .join(old_corrupt_id)
        .join("store.sqlite");
    std::fs::create_dir_all(old_corrupt_path.parent().unwrap()).unwrap();
    std::fs::write(&old_corrupt_path, b"corrupt sqlite bytes").unwrap();
    set_mtime(&old_corrupt_path, old_time);

    // 2. Old parent session with a recent subagent: must NOT be pruned.
    let parent_sub_id = "01a29b99-0002-719b-938b-000000000002";
    seed_server_session(
        &server,
        "a-parent-sub",
        parent_sub_id,
        "Old Parent",
        ROOT_WS,
        old_ms,
        old_ms,
    );
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.conversations"
               VALUES ('a-parent-sub', '2', 'FreshHelper', 'null', 'null', ?1, 0, 1, 0)"#,
            [recent_ms],
        )
        .unwrap();
    let parent_sub_path = seed_simple_worker(
        &instance,
        parent_sub_id,
        "old prompt",
        old_ms,
        false,
    );
    {
        let worker = Connection::open(&parent_sub_path).unwrap();
        worker
            .execute(
                r#"INSERT INTO "pi.harness.durable:conversations"
                   VALUES (2, 1, 10, '{"id":2,"owner":{"conversationId":1,"taskId":10}}')"#,
                [],
            )
            .unwrap();
        insert_entry(
            &worker,
            10,
            2,
            &json!({
                "id": 10,
                "conversationId": 2,
                "kind": "pi.user",
                "model": [{"role": "user", "content": "recent subagent prompt", "timestamp": recent_ms}]
            }),
        );
    }
    set_mtime(&parent_sub_path, recent_time);

    // 3. Stale DB mtime with recent server updated_at / created_at.
    let stale_mtime_upd_id = "01a29b99-0003-719b-938b-000000000003";
    seed_server_session(
        &server,
        "a-stale-upd",
        stale_mtime_upd_id,
        "Server Updated",
        ROOT_WS,
        old_ms,
        recent_ms,
    );
    let stale_upd_path = seed_simple_worker(
        &instance,
        stale_mtime_upd_id,
        "stale file updated in server",
        old_ms,
        false,
    );
    set_mtime(&stale_upd_path, old_time);

    let stale_mtime_created_id = "01a29b99-0004-719b-938b-000000000004";
    seed_server_session(
        &server,
        "a-stale-created",
        stale_mtime_created_id,
        "Server Created",
        ROOT_WS,
        recent_ms,
        recent_ms,
    );
    let stale_created_path = seed_simple_worker(
        &instance,
        stale_mtime_created_id,
        "stale file created in server",
        old_ms,
        false,
    );
    set_mtime(&stale_created_path, old_time);

    // 4. Old store.sqlite mtime with recent non-empty store.sqlite-wal.
    let wal_recent_id = "01a29b99-0005-719b-938b-000000000005";
    let wal_db_path = seed_simple_worker(
        &instance,
        wal_recent_id,
        "wal prompt",
        old_ms,
        true,
    );
    let wal_conn = Connection::open(&wal_db_path).unwrap();
    wal_conn
        .pragma_update(None, "wal_autocheckpoint", 0)
        .unwrap();
    insert_entry(
        &wal_conn,
        3,
        1,
        &json!({
            "id": 3,
            "conversationId": 1,
            "kind": "pi.user",
            "model": [{"role": "user", "content": "recent wal write", "timestamp": recent_ms}]
        }),
    );
    // Keep a reader open while setting mtimes so SQLite does not checkpoint on close.
    let wal_sidecar = wal_db_path.with_file_name("store.sqlite-wal");
    assert!(wal_sidecar.is_file() && wal_sidecar.metadata().unwrap().len() > 0);
    set_mtime(&wal_db_path, old_time);
    set_mtime(&wal_sidecar, recent_time);
    drop(server);

    let mut provider = fixed_provider(dir.path());
    let mut noop = |_| Ok(());
    let updated = provider.discover(Window::Updated(7), &mut noop).unwrap();
    assert!(
        updated.failures.is_empty(),
        "old corrupt worker should have been pruned before opening"
    );
    let updated_ids: BTreeSet<&str> =
        updated.sessions.iter().map(|s| s.id.as_str()).collect();
    let expected_updated: BTreeSet<String> = [
        format!("{parent_sub_id}.2"),
        stale_mtime_upd_id.to_owned(),
        stale_mtime_created_id.to_owned(),
        wal_recent_id.to_owned(),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        updated_ids
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>(),
        expected_updated
    );
    assert_eq!(provider.worker_opens.load(Ordering::Relaxed), 4);

    let created = provider.discover(Window::Created(7), &mut noop).unwrap();
    assert!(created.failures.is_empty());
    let created_ids: BTreeSet<String> =
        created.sessions.iter().map(|s| s.id.clone()).collect();
    let expected_created: BTreeSet<String> = [
        format!("{parent_sub_id}.2"),
        stale_mtime_created_id.to_owned(),
    ]
    .into_iter()
    .collect();
    assert_eq!(created_ids, expected_created);
    assert_eq!(provider.worker_opens.load(Ordering::Relaxed), 8);

    // Window::All opens every worker including the old corrupt one.
    let all = provider.discover(Window::All, &mut noop).unwrap();
    assert_eq!(all.failures.len(), 1);
    assert!(all.failures[0].source.contains(old_corrupt_id));
    drop(wal_conn);
}

#[test]
fn discovery_cache_hits_and_selectively_invalidates_on_worker_or_server_edit() {
    let dir = tempfile::tempdir().unwrap();
    let instance = dir.path().join("default");
    let cache_path = dir.path().join("cache/discovery-cache.db");
    let now = std::time::SystemTime::now();
    let recent_ms = system_time_ms(now - std::time::Duration::from_secs(3_600));
    let old_ms =
        system_time_ms(now - std::time::Duration::from_secs(30 * 86_400));

    let server_path = instance.join("server/store.sqlite");
    let server = create_server_db(&server_path);
    server
        .execute(
            r#"INSERT INTO "pi.things.store:pi.things.workspaces"
               VALUES (?1, 'pi.things.pi', 'Root', '', ?2, ?2, 0)"#,
            rusqlite::params![ROOT_WS, old_ms],
        )
        .unwrap();

    let s1 = "01a29b99-1001-719b-938b-000000000001";
    let s2 = "01a29b99-1002-719b-938b-000000000002";
    let s3 = "01a29b99-1003-719b-938b-000000000003";
    seed_server_session(
        &server,
        "a1",
        s1,
        "Session One",
        ROOT_WS,
        old_ms,
        recent_ms,
    );
    seed_server_session(
        &server,
        "a2",
        s2,
        "Session Two",
        ROOT_WS,
        recent_ms,
        recent_ms,
    );
    seed_server_session(
        &server,
        "a3",
        s3,
        "Session Three",
        ROOT_WS,
        recent_ms,
        recent_ms,
    );
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.conversations"
               VALUES ('a1', '2', 'HelperA', 'null', 'null', ?1, 0, 1, 0)"#,
            [old_ms],
        )
        .unwrap();
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.conversations"
               VALUES ('a1', '3', 'HelperB', 'null', 'null', ?1, 0, 1, 0)"#,
            [recent_ms],
        )
        .unwrap();
    drop(server);

    let s1_path = seed_simple_worker(&instance, s1, "p1", old_ms, false);
    {
        let w1 = Connection::open(&s1_path).unwrap();
        for (cid, ts) in [(2, old_ms), (3, recent_ms)] {
            w1.execute(
                r#"INSERT INTO "pi.harness.durable:conversations"
                   VALUES (?1, 1, ?2, ?3)"#,
                rusqlite::params![
                    cid,
                    cid * 10,
                    json!({"id": cid, "owner": {"conversationId": 1, "taskId": cid * 10}})
                        .to_string()
                ],
            )
            .unwrap();
            insert_entry(
                &w1,
                cid * 100,
                cid,
                &json!({
                    "id": cid * 100,
                    "conversationId": cid,
                    "kind": "pi.user",
                    "model": [{"role": "user", "content": format!("sub {cid}"), "timestamp": ts}]
                }),
            );
        }
    }
    let s2_path = seed_simple_worker(&instance, s2, "p2", recent_ms, false);
    let _s3_path = seed_simple_worker(&instance, s3, "p3", recent_ms, false);
    let empty_worker = create_worker_db(
        &instance.join("workers").join(EMPTY_ID).join("store.sqlite"),
    );
    empty_worker
        .execute(
            r#"INSERT INTO "pi.harness.durable:conversations" VALUES (1, 0, 0, '{"id":1}')"#,
            [],
        )
        .unwrap();
    drop(empty_worker);

    let mut provider =
        fixed_provider_with_cache(dir.path(), TestCache::At(cache_path));
    let mut noop = |_| Ok(());

    // First run with Window::Updated(7) caches full worker sessions (including older child .2).
    let windowed = provider.discover(Window::Updated(7), &mut noop).unwrap();
    assert_eq!(windowed.sessions.len(), 4); // s1, s1.3, s2, s3 (s1.2 is 30d old)
    assert_eq!(provider.worker_opens.load(Ordering::Relaxed), 4);

    // Expanding to Window::All hits cache for all 3 non-empty workers and exposes s1.2.
    let warm_all = provider.discover(Window::All, &mut noop).unwrap();
    assert_eq!(warm_all.sessions.len(), 5);
    assert!(warm_all.sessions.iter().any(|s| s.id == format!("{s1}.2")));
    // Only EMPTY_ID (never cached) is opened on warm run.
    assert_eq!(provider.worker_opens.load(Ordering::Relaxed), 5);

    // Repeat Window::All returns identical sessions with zero non-empty opens.
    let warm_all_2 = provider.discover(Window::All, &mut noop).unwrap();
    assert_eq!(warm_all_2.sessions, warm_all.sessions);
    assert_eq!(provider.worker_opens.load(Ordering::Relaxed), 6);

    // Edit ONLY s2 worker DB: only s2 (+ empty) should reopen.
    {
        let w2 = Connection::open(&s2_path).unwrap();
        insert_entry(
            &w2,
            3,
            1,
            &json!({
                "id": 3,
                "conversationId": 1,
                "kind": "pi.user",
                "model": [{"role": "user", "content": "follow-up", "timestamp": recent_ms + 5_000}]
            }),
        );
    }
    set_mtime(&s2_path, now + std::time::Duration::from_secs(2));
    let after_worker_edit = provider.discover(Window::All, &mut noop).unwrap();
    assert_eq!(provider.worker_opens.load(Ordering::Relaxed), 8);
    let s2_session = after_worker_edit
        .sessions
        .iter()
        .find(|s| s.id == s2)
        .unwrap();
    assert_eq!(s2_session.message_count, Some(3));

    // Edit ONLY s1 row in server/store.sqlite: only s1 (+ empty) should reopen.
    {
        let srv = Connection::open(&server_path).unwrap();
        srv.execute(
            r#"UPDATE "pi.things.store:pi.things.workspaces"
               SET name = 'Renamed Session One' WHERE workspace = ?1"#,
            [s1],
        )
        .unwrap();
    }
    let after_server_edit = provider.discover(Window::All, &mut noop).unwrap();
    assert_eq!(provider.worker_opens.load(Ordering::Relaxed), 10);
    let s1_session = after_server_edit
        .sessions
        .iter()
        .find(|s| s.id == s1)
        .unwrap();
    assert_eq!(s1_session.title, "Renamed Session One");

    // Corrupt server/store.sqlite skips caching so recovery restores server metadata.
    let backup = std::fs::read(&server_path).unwrap();
    std::fs::write(&server_path, b"corrupt server db").unwrap();
    let degraded = provider.discover(Window::All, &mut noop).unwrap();
    assert_eq!(degraded.failures.len(), 1);
    assert_eq!(provider.worker_opens.load(Ordering::Relaxed), 14);
    std::fs::write(&server_path, backup).unwrap();
    let recovered = provider.discover(Window::All, &mut noop).unwrap();
    assert!(recovered.failures.is_empty());
    assert_eq!(
        recovered
            .sessions
            .iter()
            .find(|s| s.id == s1)
            .unwrap()
            .title,
        "Renamed Session One"
    );
}

#[test]
fn single_pass_multi_subagent_entry_loading_and_summary_parity() {
    let dir = tempfile::tempdir().unwrap();
    let worker_path = dir.path().join("store.sqlite");
    let worker = create_worker_db(&worker_path);
    worker
        .execute(
            r#"INSERT INTO "pi.harness.durable:conversations" VALUES (1, 0, 0, '{"id":1}')"#,
            [],
        )
        .unwrap();
    seed_rich_main_entries(&worker);
    // Add extra edge cases on main: chat, reset, unmatched tool-result,
    // system-reminder-only user message, usage-only assistant, reply entry.
    insert_entry(
        &worker,
        27,
        1,
        &json!({
            "id": 27,
            "conversationId": 1,
            "kind": "pi.sessions.chat",
            "data": {"said": "Chat follow-up", "sentAt": 1_700_000_087_000_i64}
        }),
    );
    insert_entry(
        &worker,
        28,
        1,
        &json!({
            "id": 28,
            "conversationId": 1,
            "kind": "pi.reset",
            "model": [{"role": "user", "content": [{"type": "text", "text": "Branch reset"}], "timestamp": 1_700_000_088_000_i64}]
        }),
    );
    insert_entry(
        &worker,
        29,
        1,
        &json!({
            "id": 29,
            "conversationId": 1,
            "kind": "pi.tool-result",
            "model": [{"role": "toolResult", "toolCallId": "orphan-call", "toolName": "bash", "content": [{"type": "text", "text": "orphan"}], "timestamp": 1_700_000_089_000_i64}]
        }),
    );
    insert_entry(
        &worker,
        30,
        1,
        &json!({
            "id": 30,
            "conversationId": 1,
            "kind": "pi.user",
            "model": [{"role": "user", "content": "<system-reminder>stripped</system-reminder>", "timestamp": 1_700_000_090_000_i64}]
        }),
    );
    insert_entry(
        &worker,
        31,
        1,
        &json!({
            "id": 31,
            "conversationId": 1,
            "kind": "pi.assistant",
            "model": [{
                "role": "assistant",
                "model": "usage-only-model",
                "content": [{"type": "text", "text": "<system-reminder>empty</system-reminder>"}],
                "usage": {"input": 10, "output": 5, "totalTokens": 15},
                "timestamp": 1_700_000_091_000_i64
            }]
        }),
    );
    insert_entry(
        &worker,
        32,
        1,
        &json!({
            "id": 32,
            "conversationId": 1,
            "kind": "pi.things.reply",
            "data": {"answer": {"text": "Approved"}},
            "model": [{"role": "user", "content": "", "timestamp": 1_700_000_092_000_i64}]
        }),
    );

    let mut child_ids = Vec::new();
    for conv_id in 2..=13 {
        child_ids.push(conv_id);
        worker
            .execute(
                r#"INSERT INTO "pi.harness.durable:conversations"
                   VALUES (?1, 1, ?2, ?3)"#,
                rusqlite::params![
                    conv_id,
                    conv_id * 10,
                    json!({"id": conv_id, "owner": {"conversationId": 1, "taskId": conv_id * 10}})
                        .to_string()
                ],
            )
            .unwrap();
        insert_entry(
            &worker,
            100 + conv_id * 2,
            conv_id,
            &json!({
                "id": 100 + conv_id * 2,
                "conversationId": conv_id,
                "kind": "pi.harness.input",
                "data": {"author": {"kind": "conversation", "conversation": "1", "name": "main"}},
                "model": [{
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "<sender/>"},
                        {"type": "text", "text": format!("Subagent task {conv_id}")}
                    ],
                    "timestamp": 1_700_000_100_000_i64 + conv_id * 1_000
                }]
            }),
        );
        insert_entry(
            &worker,
            100 + conv_id * 2 + 1,
            conv_id,
            &json!({
                "id": 100 + conv_id * 2 + 1,
                "conversationId": conv_id,
                "kind": "pi.assistant",
                "model": [{
                    "role": "assistant",
                    "model": format!("model-{conv_id}"),
                    "content": [{"type": "text", "text": format!("Done {conv_id}")}],
                    "timestamp": 1_700_000_200_000_i64 + conv_id * 1_000
                }]
            }),
        );
    }
    drop(worker);

    let mut conn = connect(&worker_path).unwrap();
    let durable_convs = load_conversations(&conn).unwrap();
    let entry_scans = std::sync::Arc::new(AtomicUsize::new(0));
    let scans_ref = entry_scans.clone();
    conn.trace_v2(
        rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
        Some(move |event: rusqlite::trace::TraceEvent<'_>| {
            if let rusqlite::trace::TraceEvent::Stmt(_, sql) = event
                && sql.contains("pi.harness.durable:entries")
            {
                scans_ref.fetch_add(1, Ordering::Relaxed);
            }
        }),
    )
    .unwrap();

    let summaries =
        summarize_conversations(&conn, &child_ids, Some(1), &durable_convs)
            .unwrap();
    assert_eq!(
        entry_scans.load(Ordering::Relaxed),
        1,
        "13 conversations must scan pi.harness.durable:entries in a single pass"
    );
    conn.trace_v2(
        rusqlite::trace::TraceEventCodes::empty(),
        None::<fn(rusqlite::trace::TraceEvent<'_>)>,
    )
    .unwrap();

    let links = SubagentLinks::default();
    for conv_id in std::iter::once(1).chain(child_ids) {
        let entries =
            load_entries(&conn, conv_id, conv_id == 1, &durable_convs).unwrap();
        let parsed = parse(&entries, &links).unwrap();
        let summary = &summaries[&conv_id];
        assert_eq!(summary.message_count, parsed.messages.len());
        let expected_model = parsed.messages.iter().find_map(|msg| {
            msg.model
                .as_ref()
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
        });
        assert_eq!(summary.first_model, expected_model);
    }
    assert_eq!(
        summaries[&1].first_prompt.as_deref(),
        Some("@a.rs Build Gomoku widget")
    );
    assert_eq!(summaries[&1].first_time, Some(1_700_000_011_000));
    assert_eq!(summaries[&1].last_time, Some(1_700_000_092_000));
}

#[test]
fn targeted_find_queries_only_target_session_and_subagent() {
    let dir = tempfile::tempdir().unwrap();
    let instance = dir.path().join("default");
    let server_path = instance.join("server/store.sqlite");
    let server = create_server_db(&server_path);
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
               VALUES (?1, 'pi.coding.project', 'target-proj', ?2, 1700000001000, 1700000001000, 0)"#,
            [PROJECT_WS, ROOT_WS],
        )
        .unwrap();

    for i in 0..20 {
        let sid = format!("01a29b99-20{i:02}-719b-938b-0000000000{i:02}");
        let parent = if i == 5 { PROJECT_WS } else { ROOT_WS };
        seed_server_session(
            &server,
            &format!("agent-{i}"),
            &sid,
            &format!("Session {i}"),
            parent,
            1_700_000_010_000 + i * 1_000,
            1_700_000_020_000 + i * 1_000,
        );
        let worker_path = seed_simple_worker(
            &instance,
            &sid,
            &format!("prompt {i}"),
            1_700_000_010_000 + i * 1_000,
            false,
        );
        if i == 5 {
            let worker = Connection::open(&worker_path).unwrap();
            for conv_id in 2..=4 {
                server
                    .execute(
                        r#"INSERT INTO "pi.sessions.store:pi.sessions.conversations"
                           VALUES ('agent-5', ?1, ?2, 'null', 'null', 1700000050000, 0, 1, 0)"#,
                        rusqlite::params![
                            conv_id.to_string(),
                            format!("WorkerSub{conv_id}")
                        ],
                    )
                    .unwrap();
                worker
                    .execute(
                        r#"INSERT INTO "pi.harness.durable:conversations"
                           VALUES (?1, 1, ?2, ?3)"#,
                        rusqlite::params![
                            conv_id,
                            conv_id * 10,
                            json!({"id": conv_id, "owner": {"conversationId": 1, "taskId": conv_id * 10}})
                                .to_string()
                        ],
                    )
                    .unwrap();
                insert_entry(
                    &worker,
                    20 + conv_id,
                    conv_id,
                    &json!({
                        "id": 20 + conv_id,
                        "conversationId": conv_id,
                        "kind": "pi.user",
                        "model": [{"role": "user", "content": format!("sub {conv_id}"), "timestamp": 1_700_000_050_000_i64}]
                    }),
                );
            }
        }
    }
    drop(server);

    let target_sid = "01a29b99-2005-719b-938b-000000000005";
    let targeted_catalog =
        load_server_catalog_for_session(&server_path, target_sid).unwrap();
    assert_eq!(targeted_catalog.agents.len(), 1);
    assert_eq!(targeted_catalog.workspaces.len(), 3);
    assert_eq!(
        project_name(&targeted_catalog.workspaces, target_sid).as_deref(),
        Some("target-proj")
    );

    let mut provider = fixed_provider(dir.path());
    let mut noop = |_| Ok(());
    let main_found = provider.find(target_sid, &mut noop).unwrap();
    let main = main_found.session.unwrap();
    assert_eq!(main.id, target_sid);
    assert_eq!(main.project.as_deref(), Some("target-proj"));
    assert_eq!(
        main.subtargets,
        vec![
            format!("{target_sid}.2"),
            format!("{target_sid}.3"),
            format!("{target_sid}.4"),
        ]
    );

    let sub_id = format!("{target_sid}.3");
    let sub_found = provider.find(&sub_id, &mut noop).unwrap();
    let sub = sub_found.session.unwrap();
    assert_eq!(sub.id, sub_id);
    assert_eq!(sub.title, "WorkerSub3");
    assert_eq!(sub.project.as_deref(), Some("target-proj"));

    // Main conversation ID is not a subagent target; unknown conv IDs return None.
    assert!(
        provider
            .find(&format!("{target_sid}.1"), &mut noop)
            .unwrap()
            .session
            .is_none()
    );
    assert!(
        provider
            .find(&format!("{target_sid}.999"), &mut noop)
            .unwrap()
            .session
            .is_none()
    );
}

#[test]
fn corrupt_worker_isolation_and_deterministic_failure_order() {
    let dir = tempfile::tempdir().unwrap();
    let instance = dir.path().join("default");
    let cache_path = dir.path().join("cache/discovery-cache.db");
    let ts_ms = 1_700_000_010_000_i64;

    // 68 workers exercises the parallel probe (>=64) and parallel inspect paths.
    for i in 0..68 {
        let sid = format!("01a29b99-30{i:02}-719b-938b-0000000000{i:02}");
        seed_simple_worker(
            &instance,
            &sid,
            &format!("healthy {i}"),
            ts_ms + i * 1_000,
            false,
        );
    }
    for bad_id in ["01a29b99-0000-bad-a", "01a29b99-9999-bad-z"] {
        let bad_path =
            instance.join("workers").join(bad_id).join("store.sqlite");
        std::fs::create_dir_all(bad_path.parent().unwrap()).unwrap();
        std::fs::write(&bad_path, b"truncated sqlite header").unwrap();
    }

    let mut provider =
        fixed_provider_with_cache(dir.path(), TestCache::At(cache_path));
    let mut noop = |_| Ok(());

    let cold = provider.discover(Window::All, &mut noop).unwrap();
    assert_eq!(cold.sessions.len(), 68);
    assert_eq!(cold.failures.len(), 2);
    assert!(cold.failures[0].source.contains("01a29b99-0000-bad-a"));
    assert!(cold.failures[1].source.contains("01a29b99-9999-bad-z"));
    assert_eq!(provider.worker_opens.load(Ordering::Relaxed), 70);

    // Warm run hits cache for all 68 healthy workers and still reports both corrupt ones.
    let warm = provider.discover(Window::All, &mut noop).unwrap();
    assert_eq!(warm.sessions, cold.sessions);
    assert_eq!(warm.failures.len(), 2);
    assert!(warm.failures[0].source.contains("01a29b99-0000-bad-a"));
    assert!(warm.failures[1].source.contains("01a29b99-9999-bad-z"));
    assert_eq!(provider.worker_opens.load(Ordering::Relaxed), 72);
}

#[test]
fn change_sources_excludes_shared_server_db_for_selective_signal_invalidation()
{
    use crate::session::cache::SessionSignal;

    let dir = tempfile::tempdir().unwrap();
    let instance = dir.path().join("default");
    let server_path = instance.join("server/store.sqlite");
    let server = create_server_db(&server_path);
    server
        .execute(
            r#"INSERT INTO "pi.things.store:pi.things.workspaces"
               VALUES (?1, 'pi.things.pi', 'Root', '', 1700000000000, 1700000000000, 0)"#,
            [ROOT_WS],
        )
        .unwrap();

    let s1 = "01a29b99-4001-719b-938b-000000000001";
    let s2 = "01a29b99-4002-719b-938b-000000000002";
    seed_server_session(
        &server,
        "a1",
        s1,
        "Alpha",
        ROOT_WS,
        1_700_000_010_000,
        1_700_000_010_000,
    );
    seed_server_session(
        &server,
        "a2",
        s2,
        "Beta",
        ROOT_WS,
        1_700_000_020_000,
        1_700_000_020_000,
    );
    drop(server);
    seed_simple_worker(&instance, s1, "alpha", 1_700_000_010_000, false);
    seed_simple_worker(&instance, s2, "beta", 1_700_000_020_000, false);

    let mut provider = fixed_provider(dir.path());
    let before = discover_all(&mut provider);
    let before_s1 = before.sessions.iter().find(|s| s.id == s1).unwrap();
    let before_s2 = before.sessions.iter().find(|s| s.id == s2).unwrap();

    let sources = provider.change_sources(before_s1);
    assert!(sources.contains(&before_s1.source_path));
    assert!(!sources.contains(&server_path));

    let sig_s1_before = SessionSignal::new(&provider, before_s1).signature();
    let sig_s2_before = SessionSignal::new(&provider, before_s2).signature();

    {
        let srv = Connection::open(&server_path).unwrap();
        srv.execute(
            r#"UPDATE "pi.things.store:pi.things.workspaces"
               SET name = 'Alpha Renamed' WHERE workspace = ?1"#,
            [s1],
        )
        .unwrap();
    }

    let after = discover_all(&mut provider);
    let after_s1 = after.sessions.iter().find(|s| s.id == s1).unwrap();
    let after_s2 = after.sessions.iter().find(|s| s.id == s2).unwrap();

    let sig_s1_after = SessionSignal::new(&provider, after_s1).signature();
    let sig_s2_after = SessionSignal::new(&provider, after_s2).signature();
    assert_ne!(sig_s1_before, sig_s1_after);
    assert_eq!(sig_s2_before, sig_s2_after);
}

#[cfg(unix)]
#[test]
fn cache_guard_paths_canonicalize_instance_dir_past_parent_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let real_parent = dir.path().join("real-parent");
    let real_instance = real_parent.join("pi-roam/default");
    std::fs::create_dir_all(real_instance.join("workers")).unwrap();
    let linked_parent = dir.path().join("linked-parent");
    std::os::unix::fs::symlink(&real_parent, &linked_parent).unwrap();

    let instance = PiInstance {
        name: "default".into(),
        dir: linked_parent.join("pi-roam/default"),
    };
    let guards = cache_guard_paths(&[instance]);
    let canonical_instance = std::fs::canonicalize(&real_instance).unwrap();
    assert_eq!(
        guards,
        vec![
            canonical_instance.join("workers"),
            canonical_instance.join("workers/store.sqlite"),
        ]
    );
}

#[test]
fn excludes_estimated_costs_marked_total_from_provider_false() {
    use crate::session::usage::SessionUsage;

    let dir = tempfile::tempdir().unwrap();
    let instance = dir.path().join("default");
    let sid = "01a29b99-2222-719b-938b-000000000002";
    let server = create_server_db(&instance.join("server/store.sqlite"));
    server
        .execute(
            r#"INSERT INTO "pi.sessions.store:pi.sessions.agents"
               VALUES ('a1', ?1, 1700000000000, 'null', 'null', 1700000020000, 1700000020000, '', '1')"#,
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
    insert_entry(
        &worker,
        1,
        1,
        &json!({
            "id": 1, "conversationId": 1, "kind": "pi.user",
            "model": [{"role": "user", "content": "Compare costs", "timestamp": 1_700_000_001_000_i64}]
        }),
    );
    insert_entry(
        &worker,
        2,
        1,
        &json!({
            "id": 2, "conversationId": 1, "kind": "pi.assistant",
            "model": [{
                "role": "assistant", "provider": "openai", "model": "model-est",
                "stopReason": "stop", "timestamp": 1_700_000_002_000_i64,
                "usage": {
                    "input": 200, "output": 50, "cacheRead": 0, "cacheWrite": 0,
                    "totalTokens": 250,
                    "cost": {"total": 0.12, "totalFromProvider": false}
                },
                "content": [{"type": "text", "text": "Estimated reply"}]
            }]
        }),
    );
    drop(worker);

    let mut provider = fixed_provider(dir.path());
    let discovery = discover_all(&mut provider);
    assert_eq!(discovery.sessions.len(), 1);
    let session = &discovery.sessions[0];
    let data = read_session(&provider, session);
    assert!(!data.messages[1].cost.is_f64());
    assert!(!data.stats.has_recorded_cost);
    assert_eq!(
        SessionUsage::from_session_data(&data, &session.model)
            .totals
            .recorded_cost_usd,
        None
    );
}
