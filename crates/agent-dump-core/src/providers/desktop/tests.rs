use super::*;
use crate::output::diagnostics::Diagnostic;

fn fixture(kind: Kind) -> (tempfile::TempDir, Desktop, Session, &'static str) {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("source.sqlite");
    let connection = Connection::open(&database).unwrap();
    let (sql, id, table) = match kind {
        Kind::DeepChat => (
            "CREATE TABLE new_sessions (id TEXT, title TEXT, created_at INTEGER,
              updated_at INTEGER, project_dir TEXT, agent_id TEXT,
              parent_session_id TEXT, session_kind TEXT, is_draft INTEGER);
             CREATE TABLE deepchat_sessions (id TEXT, model_id TEXT, provider_id TEXT);
             CREATE TABLE deepchat_messages (id TEXT, session_id TEXT,
               order_seq INTEGER, role TEXT, content TEXT, status TEXT,
               metadata TEXT, created_at INTEGER, updated_at INTEGER);
             INSERT INTO new_sessions VALUES ('kept', 'Kept', 1768478400000,
               1768478400000, '/project', NULL, NULL, 'conversation', 0);
             INSERT INTO deepchat_messages VALUES ('kept-user', 'kept', 1,
               'user', '{\"text\":\"Prompt\"}', 'sent', '{}', 1768478400000,
               1768478400000);",
            "kept",
            "new_sessions",
        ),
        Kind::Cherry => (
            "CREATE TABLE topic (id TEXT, name TEXT, created_at INTEGER,
              updated_at INTEGER, active_node_id TEXT, deleted_at INTEGER);
             CREATE TABLE message (id TEXT);
             CREATE TABLE agent_workspace (id TEXT, path TEXT);
             CREATE TABLE agent_session (id TEXT, name TEXT, created_at INTEGER,
               updated_at INTEGER, workspace_id TEXT);
             CREATE TABLE agent_session_message (id TEXT, session_id TEXT,
               role TEXT, data TEXT, model_id TEXT, message_snapshot TEXT,
               created_at INTEGER);
             INSERT INTO agent_session VALUES ('kept', 'Kept', 1768478400000, 1768478400000, NULL);
             INSERT INTO agent_session_message VALUES ('kept-user', 'kept',
               'user', '{\"parts\":[{\"type\":\"text\",\"text\":\"Prompt\"}]}',
               NULL, NULL, 1768478400000);",
            "session-kept",
            "agent_session",
        ),
        Kind::MiniMax => (
            "CREATE TABLE local_runtime_sessions (session_id TEXT,
              columnar_version INTEGER, runtime TEXT, visibility TEXT,
              session_kind TEXT, archived INTEGER, title TEXT,
              workspace_dir TEXT, parent_session_id TEXT, created_at_ms INTEGER,
              updated_at_ms INTEGER, extra_data_json TEXT);
             CREATE TABLE local_runtime_message_rows (id INTEGER,
               session_id TEXT, msg_id TEXT, role TEXT, turn_id TEXT,
               source TEXT, created_at_ms INTEGER, data_json TEXT);
             CREATE TABLE local_runtime_messages (session_id TEXT, display_messages_json TEXT);
             CREATE TABLE local_runtime_message_row_migrations (session_id TEXT);
             INSERT INTO local_runtime_sessions VALUES ('kept', 3, 'pi-agent',
               'visible', 'conversation', 0, 'Kept', '/project', NULL,
               1768478400000, 1768478400000, '{}');
             INSERT INTO local_runtime_message_rows VALUES (1, 'kept',
               'kept-user', 'user', 'turn', 'agent', 1768478400000,
               '{\"msg_id\":\"kept-user\",\"role\":\"user\",
               \"msg_content\":\"Prompt\"}');",
            "kept",
            "local_runtime_sessions",
        ),
    };
    connection.execute_batch(sql).unwrap();
    drop(connection);
    let mut provider = Desktop {
        kind,
        search_roots: Box::new({
            let database = database.clone();
            move || Ok(vec![("Synthetic source", database.clone())])
        }),
        database,
        readers: crate::providers::sqlite::connection::Readers::default(),
    };
    let session = provider.find(id, &mut |_| Ok(())).unwrap().session.unwrap();
    (directory, provider, session, table)
}

#[test]
fn session_removed_after_lookup_is_not_exported_as_empty_content() {
    for kind in [Kind::DeepChat, Kind::Cherry, Kind::MiniMax] {
        let (_directory, provider, session, table) = fixture(kind);
        Connection::open(&session.source_path)
            .unwrap()
            .execute_batch(&format!("DELETE FROM {table}"))
            .unwrap();
        let before = std::fs::read(&session.source_path).unwrap();
        let error = provider
            .read(&session, false, &mut |_| Ok(()))
            .err()
            .unwrap();
        let diagnostic =
            Diagnostic::read_failed(error.as_ref(), Vec::new(), false)
                .render(false);
        assert!(diagnostic.contains(&format!(
            "  - missing path: {}\n  - session id: {}\n",
            session.source_path.display(),
            session.id
        )));
        assert_eq!(std::fs::read(&session.source_path).unwrap(), before);
    }
}

#[test]
fn minimax_turn_usage_is_counted_once() {
    let (_directory, mut provider, _, _) = fixture(Kind::MiniMax);
    Connection::open(&provider.database)
        .unwrap()
        .execute_batch(
            r#"CREATE TABLE local_runtime_token_usage (id INTEGER,
              session_id TEXT, turn_id TEXT, model TEXT, ts INTEGER,
              input_tokens INTEGER, output_tokens INTEGER,
              reasoning_tokens INTEGER, cache_read_tokens INTEGER,
              cache_write_tokens INTEGER, cost_usd REAL);
            INSERT INTO local_runtime_message_rows VALUES
              (2, 'kept', 'a1', 'assistant', 'turn', 'agent', 2,
                '{"msg_id":"a1","role":"assistant","msg_content":"Draft"}'),
              (3, 'kept', 'a2', 'assistant', 'turn', 'agent', 3,
                '{"msg_id":"a2","role":"assistant","msg_content":"Done",
                "usage":{"input_tokens":99}}'),
              (4, 'kept', 'a3', 'assistant', 'multi', 'agent', 4,
                '{"msg_id":"a3","role":"assistant","msg_content":"Mixed"}');
            INSERT INTO local_runtime_token_usage VALUES
              (1, 'kept', 'turn', 'm', 10, 100, 20, 5, 40, 10, 0.025),
              (2, 'kept', 'turn', 'm', 11, 50, 10, 0, 0, 0, NULL),
              (3, 'kept', 'multi', 'a', 12, 1, 1, 0, 0, 0, 0),
              (4, 'kept', 'multi', 'b', 13, 1, 1, 0, 0, 0, 0);"#,
        )
        .unwrap();
    let data = read_json(&mut provider, "kept");
    let messages = data["messages"].as_array().unwrap();
    assert!(messages[1]["tokens"].as_object().unwrap().is_empty());
    assert_eq!(
        messages[2]["tokens"],
        serde_json::json!({
            "input": 150,
            "output": 30,
            "reasoning": 5,
            "cache": {"read": 40, "write": 10}
        })
    );
    assert!(messages[3]["tokens"].as_object().unwrap().is_empty());
    assert_eq!(
        (
            &data["stats"]["total_input_tokens"],
            &data["stats"]["total_output_tokens"],
            &data["stats"]["total_cost"]
        ),
        (&152.into(), &32.into(), &0.025.into())
    );
}

fn read_json(provider: &mut Desktop, id: &str) -> serde_json::Value {
    let session = provider.find(id, &mut |_| Ok(())).unwrap().session.unwrap();
    serde_json::to_value(
        provider.read(&session, false, &mut |_| Ok(())).unwrap(),
    )
    .unwrap()
}

#[test]
fn deepchat_usage_rows_replace_message_metadata_usage() {
    let (_directory, mut provider, _, _) = fixture(Kind::DeepChat);
    Connection::open(&provider.database)
        .unwrap()
        .execute_batch(
            r#"CREATE TABLE deepchat_assistant_blocks (message_id TEXT,
              block_index INTEGER, block_type TEXT, status TEXT,
              text_content TEXT, tool_call_id TEXT, tool_name TEXT,
              tool_params TEXT, tool_response TEXT, action_type TEXT,
              image_mime_type TEXT, extra_json TEXT, updated_at INTEGER);
            CREATE TABLE deepchat_usage_stats (usage_id TEXT, session_id TEXT,
              message_id TEXT, model_id TEXT, provider_id TEXT,
              input_tokens INTEGER, output_tokens INTEGER, total_tokens INTEGER,
              cached_input_tokens INTEGER, cache_write_input_tokens INTEGER,
              created_at INTEGER);
            INSERT INTO new_sessions VALUES ('main', 'Main', 1, 1, '/p', NULL, NULL, NULL, 0);
            INSERT INTO deepchat_messages VALUES
              ('u', 'main', 1, 'user', '"Prompt"', 'sent', '{}', 1, 1),
              ('a', 'main', 2, 'assistant', '[]', 'sent', '{"model":"meta",
                "inputTokens":9,"outputTokens":9}', 1, 1),
              ('b', 'main', 3, 'assistant', '"plain answer"', 'sent',
                '{"model":"meta","inputTokens":10,"outputTokens":2}', 1, 1);
            INSERT INTO deepchat_assistant_blocks (message_id, block_index,
              block_type, status, text_content, updated_at) VALUES
              ('a', 0, 'content', 'success', 'Answer', 1);
            INSERT INTO deepchat_usage_stats VALUES
              ('1', 'main', 'a', 'usage', 'usage-provider', 100, 20, 130, 150, 5, 1),
              ('2', 'main', NULL, NULL, NULL, 7, 3, NULL, 0, 0, 1);"#,
        )
        .unwrap();
    let data = read_json(&mut provider, "main");
    assert_eq!(
        data["messages"][1]["tokens"],
        serde_json::json!({"input": 100, "output": 20, "cache": {"read": 100, "write": 0}})
    );
    assert_eq!(
        (
            &data["stats"]["total_input_tokens"],
            &data["stats"]["total_output_tokens"]
        ),
        (&117.into(), &25.into())
    );
}

#[test]
fn deepchat_tool_response_decodes_json_with_plain_text_fallback() {
    let (_directory, mut provider, _, _) = fixture(Kind::DeepChat);
    let child_result = serde_json::json!({
        "schemaVersion": 1,
        "kind": "child_agent_result",
        "payload": {
            "format": "json",
            "value": {"delegation": {"childSessionId": "child-1"}}
        }
    });
    let error_json = serde_json::json!({
        "error": "Permission denied",
        "code": "EACCES"
    });
    let connection = Connection::open(&provider.database).unwrap();
    connection
        .execute_batch(
            r#"CREATE TABLE deepchat_assistant_blocks (message_id TEXT,
              block_index INTEGER, block_type TEXT, status TEXT,
              text_content TEXT, tool_call_id TEXT, tool_name TEXT,
              tool_params TEXT, tool_response TEXT, action_type TEXT,
              image_mime_type TEXT, extra_json TEXT, updated_at INTEGER);
            INSERT INTO new_sessions VALUES
              ('tools', 'Tools', 1, 1, '/p', NULL, NULL, NULL, 0);
            INSERT INTO deepchat_messages VALUES
              ('tu', 'tools', 1, 'user', '"Prompt"', 'sent', '{}', 1, 1),
              ('ta', 'tools', 2, 'assistant', '[]', 'sent', '{}', 2, 2);"#,
        )
        .unwrap();
    let rows = [
        (
            0i64,
            "success",
            None,
            "c1",
            "deepchat_subagents",
            r#"{"operation":"inspect"}"#,
            Some(child_result.to_string()),
        ),
        (
            1,
            "error",
            None,
            "c2",
            "read",
            r#"{"path":"secret.txt"}"#,
            Some(error_json.to_string()),
        ),
        (2, "error", Some("Fallback error"), "c3", "bash", "{}", None),
        (
            3,
            "success",
            None,
            "c4",
            "read",
            r#"{"path":"note.txt"}"#,
            Some("plain output".into()),
        ),
    ];
    for (idx, status, text, id, name, params, response) in rows {
        connection
            .execute(
                "INSERT INTO deepchat_assistant_blocks (message_id, \
                 block_index, block_type, status, text_content, tool_call_id, \
                 tool_name, tool_params, tool_response, updated_at) \
                 VALUES ('ta', ?, 'tool_call', ?, ?, ?, ?, ?, ?, 3)",
                rusqlite::params![
                    idx, status, text, id, name, params, response
                ],
            )
            .unwrap();
    }
    drop(connection);
    let data = read_json(&mut provider, "tools");
    let parts = data["messages"][1]["parts"].as_array().unwrap();
    assert_eq!(parts[0]["state"]["output"], child_result);
    assert!(parts[0]["state"].get("error").is_none());
    assert_eq!(parts[1]["state"]["status"], "error");
    assert_eq!(parts[1]["state"]["output"], error_json);
    assert_eq!(parts[1]["state"]["error"], error_json);
    assert_eq!(parts[2]["state"]["status"], "error");
    assert!(parts[2]["state"]["output"].is_null());
    assert_eq!(parts[2]["state"]["error"], "Fallback error");
    assert_eq!(parts[3]["state"]["output"], "plain output");
}

#[test]
fn deepchat_handles_imgcache_attachments_subagent_spawns_and_error_blocks() {
    let (_directory, mut provider, _, _) = fixture(Kind::DeepChat);
    let spawn_direct = serde_json::json!({
        "schemaVersion": 1,
        "kind": "child_agent_result",
        "payload": {
            "format": "json",
            "value": {"delegation": {"id": "del-1", "childSessionId": "child-1"}}
        }
    });
    let spawn_from_table = serde_json::json!({
        "schemaVersion": 1,
        "kind": "child_agent_result",
        "payload": {
            "format": "json",
            "value": {"delegation": {"id": "del-2"}}
        }
    });
    let wait_resp = serde_json::json!({
        "schemaVersion": 1,
        "kind": "child_agent_result",
        "payload": {
            "format": "json",
            "value": {"delegation": {"id": "del-1", "childSessionId": "child-1"}}
        }
    });
    let connection = Connection::open(&provider.database).unwrap();
    connection
        .execute_batch(
            r#"CREATE TABLE deepchat_assistant_blocks (message_id TEXT,
              block_index INTEGER, block_type TEXT, status TEXT,
              text_content TEXT, tool_call_id TEXT, tool_name TEXT,
              tool_params TEXT, tool_response TEXT, action_type TEXT,
              image_mime_type TEXT, extra_json TEXT, updated_at INTEGER);
            CREATE TABLE live_delegations (delegation_id TEXT PRIMARY KEY,
              parent_session_id TEXT, child_session_id TEXT);
            INSERT INTO new_sessions VALUES
              ('hygiene', 'Hygiene', 1, 1, '/p', NULL, NULL, NULL, 0),
              ('child-1', 'Child 1', 2, 2, '/p', NULL, 'hygiene', NULL, 0),
              ('child-2', 'Child 2', 3, 3, '/p', NULL, NULL, NULL, 0);
            INSERT INTO live_delegations VALUES
              ('del-1', 'hygiene', 'child-1'),
              ('del-2', 'hygiene', 'child-2');
            INSERT INTO deepchat_messages VALUES
              ('u1', 'hygiene', 1, 'user', '"Go"', 'sent', '{}', 1, 1),
              ('a-single', 'hygiene', 2, 'assistant', '[]', 'sent', '{}', 2, 2),
              ('a-parallel', 'hygiene', 3, 'assistant', '[]', 'sent', '{}', 3, 3),
              ('a-img', 'hygiene', 4, 'assistant', '[]', 'sent', '{}', 4, 4),
              ('a-err-text', 'hygiene', 5, 'assistant', '[]', 'sent', '{}', 5, 5),
              ('a-err-extra', 'hygiene', 6, 'assistant', '[]', 'sent', '{}', 6, 6),
              ('a-err-empty', 'hygiene', 7, 'assistant', '[]', 'sent', '{}', 7, 7),
              ('c2-u', 'child-2', 1, 'user', '"Sub"', 'sent', '{}', 3, 3);"#,
        )
        .unwrap();

    let insert_block = |msg: &str,
                        idx: i64,
                        kind: &str,
                        status: &str,
                        text: Option<&str>,
                        call_id: Option<&str>,
                        tool_name: Option<&str>,
                        params: Option<&str>,
                        response: Option<&str>,
                        mime: Option<&str>,
                        extra: Option<&str>| {
        connection
            .execute(
                "INSERT INTO deepchat_assistant_blocks VALUES \
                 (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, ?11, 10)",
                rusqlite::params![
                    msg, idx, kind, status, text, call_id, tool_name, params,
                    response, mime, extra
                ],
            )
            .unwrap();
    };

    // Single spawn + wait (non-spawn wait must not link).
    insert_block(
        "a-single",
        0,
        "tool_call",
        "success",
        None,
        Some("c-spawn-1"),
        Some("deepchat_subagents"),
        Some(r#"{"operation":"spawn"}"#),
        Some(&spawn_direct.to_string()),
        None,
        None,
    );
    insert_block(
        "a-single",
        1,
        "tool_call",
        "success",
        None,
        Some("c-wait"),
        Some("deepchat_subagents"),
        Some(r#"{"operation":"wait"}"#),
        Some(&wait_resp.to_string()),
        None,
        None,
    );

    // Parallel spawns: both tool parts get subagent_id, message.subagent_id stays None.
    insert_block(
        "a-parallel",
        0,
        "tool_call",
        "success",
        None,
        Some("c-p1"),
        Some("deepchat_subagents"),
        Some(r#"{"operation":"spawn"}"#),
        Some(&spawn_direct.to_string()),
        None,
        None,
    );
    insert_block(
        "a-parallel",
        1,
        "tool_call",
        "success",
        None,
        Some("c-p2"),
        Some("deepchat_subagents"),
        Some(r#"{"operation":"spawn"}"#),
        Some(&spawn_from_table.to_string()),
        None,
        None,
    );

    // Image blocks: imgcache -> Attachment text (+ caption), inline base64 & data URI -> ImagePart.
    insert_block(
        "a-img",
        0,
        "image",
        "success",
        Some("Preview caption"),
        None,
        None,
        None,
        None,
        Some("image/png"),
        Some(r#"{"imageData":"imgcache://img_123.png"}"#),
    );
    insert_block(
        "a-img",
        1,
        "image",
        "success",
        None,
        None,
        None,
        None,
        None,
        Some("image/png"),
        Some(r#"{"imageData":"iVBORw0KGgo="}"#),
    );
    insert_block(
        "a-img",
        2,
        "image",
        "success",
        None,
        None,
        None,
        None,
        None,
        Some("image/jpeg"),
        Some(r#"{"imageData":"data:image/jpeg;base64,/9j/4AAQ"}"#),
    );

    // Error blocks: text_content, empty text with extra_json, and completely empty.
    insert_block(
        "a-err-text",
        0,
        "error",
        "error",
        Some("No permission to access model"),
        None,
        None,
        None,
        None,
        None,
        Some(r#"{"timestamp":100}"#),
    );
    insert_block(
        "a-err-extra",
        0,
        "error",
        "error",
        Some(""),
        None,
        None,
        None,
        None,
        None,
        Some(r#"{"timestamp":101,"message":"Rate limit exceeded"}"#),
    );
    insert_block(
        "a-err-empty",
        0,
        "error",
        "error",
        None,
        None,
        None,
        None,
        None,
        None,
        Some(r#"{"timestamp":102}"#),
    );
    drop(connection);

    let session = provider
        .find("hygiene", &mut |_| Ok(()))
        .unwrap()
        .session
        .unwrap();
    let raw_data = provider.read(&session, false, &mut |_| Ok(())).unwrap();
    let facets = crate::query::transcript::SessionFacets::extract(
        "deepchat", &session, &raw_data,
    );
    assert!(facets.has_subagent);
    assert!(facets.has_error);

    let data = serde_json::to_value(&raw_data).unwrap();
    let messages = data["messages"].as_array().unwrap();

    // Single spawn message
    assert_eq!(messages[1]["subagent_id"], "child-1");
    assert_eq!(messages[1]["parts"][0]["subagent_id"], "child-1");
    assert!(messages[1]["parts"][1].get("subagent_id").is_none());

    // Parallel spawn message
    assert!(messages[2].get("subagent_id").is_none());
    assert_eq!(messages[2]["parts"][0]["subagent_id"], "child-1");
    assert_eq!(messages[2]["parts"][1]["subagent_id"], "child-2");

    // Image blocks
    let img_parts = messages[3]["parts"].as_array().unwrap();
    assert_eq!(img_parts.len(), 4);
    assert_eq!(img_parts[0]["type"], "text");
    assert_eq!(img_parts[0]["text"], "Attachment: imgcache://img_123.png");
    assert_eq!(img_parts[1]["type"], "text");
    assert_eq!(img_parts[1]["text"], "Preview caption");
    assert_eq!(img_parts[2]["type"], "image");
    assert_eq!(img_parts[2]["data"], "iVBORw0KGgo=");
    assert_eq!(img_parts[3]["type"], "image");
    assert_eq!(img_parts[3]["data"], "/9j/4AAQ");

    // Error blocks
    assert_eq!(
        messages[4]["parts"][0]["text"],
        "[Error] No permission to access model"
    );
    assert_eq!(
        messages[4]["metadata"]["error"],
        "No permission to access model"
    );
    assert_eq!(
        messages[5]["parts"][0]["text"],
        "[Error] Rate limit exceeded"
    );
    assert_eq!(messages[5]["metadata"]["error"], "Rate limit exceeded");
    assert_eq!(messages[6]["parts"][0]["text"], "[Error] Unknown error");
    assert_eq!(messages[6]["metadata"]["error"], "Unknown error");

    // Child session inherits parent_session_id from live_delegations when absent in new_sessions
    let child2 = read_json(&mut provider, "child-2");
    assert_eq!(child2["parent_session_id"], "hygiene");
}

fn cherry_provider(database: PathBuf) -> Desktop {
    Desktop {
        kind: Kind::Cherry,
        search_roots: Box::new({
            let database = database.clone();
            move || Ok(vec![("Synthetic source", database.clone())])
        }),
        database,
        readers: crate::providers::sqlite::connection::Readers::default(),
    }
}

fn create_cherry_schema(connection: &Connection, with_optional_columns: bool) {
    let topic_activity = if with_optional_columns {
        ", last_activity_at INTEGER"
    } else {
        ""
    };
    let session_extras = if with_optional_columns {
        ", deleted_at INTEGER, last_activity_at INTEGER"
    } else {
        ""
    };
    let message_deleted = if with_optional_columns {
        ", deleted_at INTEGER"
    } else {
        ""
    };
    connection
        .execute_batch(&format!(
            "CREATE TABLE topic (
                id TEXT PRIMARY KEY, name TEXT, active_node_id TEXT,
                created_at INTEGER, updated_at INTEGER, deleted_at INTEGER
                {topic_activity}
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY, topic_id TEXT, parent_id TEXT, role TEXT,
                data TEXT NOT NULL, status TEXT, model_id TEXT,
                message_snapshot TEXT, stats TEXT,
                created_at INTEGER, updated_at INTEGER, deleted_at INTEGER
            );
            CREATE INDEX message_topic_idx ON message(topic_id);
            CREATE TABLE agent_workspace (id TEXT PRIMARY KEY, path TEXT);
            CREATE TABLE agent_session (
                id TEXT PRIMARY KEY, name TEXT, workspace_id TEXT,
                created_at INTEGER, updated_at INTEGER
                {session_extras}
            );
            CREATE TABLE agent_session_message (
                id TEXT PRIMARY KEY, session_id TEXT, role TEXT,
                data TEXT NOT NULL, status TEXT, model_id TEXT,
                message_snapshot TEXT, stats TEXT,
                created_at INTEGER, updated_at INTEGER
                {message_deleted}
            );
            CREATE INDEX agent_message_session_idx
                ON agent_session_message(session_id, created_at, id);"
        ))
        .unwrap();
}

#[test]
fn cherry_updated_window_pushes_down_and_matches_post_filtered_all() {
    let now_ms = Timestamp::now().as_millisecond();
    let day_ms = 86_400_000_i64;
    let old = now_ms - 30 * day_ms;
    let recent = now_ms - 2 * day_ms;
    let stale_activity = now_ms - 15 * day_ms;

    // 1. Database with optional last_activity_at and deleted_at columns.
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("cherry.sqlite");
    let conn = Connection::open(&db).unwrap();
    create_cherry_schema(&conn, true);
    conn.execute_batch(&format!(
        "INSERT INTO agent_workspace VALUES ('ws', '/workspace');
        INSERT INTO topic VALUES
          ('t-active', 'Active Topic', 't-active-u', {old}, {old}, NULL, {recent}),
          ('t-fallback', 'Fallback Topic', 't-fallback-u', {old}, {recent}, NULL, NULL),
          ('t-stale', 'Stale Topic', 't-stale-u', {old}, {recent}, NULL, {stale_activity}),
          ('t-old', 'Old Topic', 't-old-u', {old}, {old}, NULL, {old});
        INSERT INTO message VALUES
          ('t-active-r', 't-active', NULL, 'root', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('t-active-u', 't-active', 't-active-r', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('t-fallback-r', 't-fallback', NULL, 'root', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('t-fallback-u', 't-fallback', 't-fallback-r', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('t-stale-r', 't-stale', NULL, 'root', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('t-stale-u', 't-stale', 't-stale-r', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('t-old-r', 't-old', NULL, 'root', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('t-old-u', 't-old', 't-old-r', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL);
        INSERT INTO agent_session VALUES
          ('s-active', 'Active Agent', 'ws', {old}, {old}, NULL, {recent}),
          ('s-fallback', 'Fallback Agent', 'ws', {old}, {recent}, NULL, NULL),
          ('s-stale', 'Stale Agent', 'ws', {old}, {recent}, NULL, {stale_activity}),
          ('s-deleted', 'Deleted Agent', 'ws', {recent}, {recent}, {recent}, {recent});
        INSERT INTO agent_session_message VALUES
          ('s-active-u', 's-active', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('s-fallback-u', 's-fallback', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('s-stale-u', 's-stale', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('s-deleted-u', 's-deleted', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {recent}, {recent}, NULL);"
    ))
    .unwrap();
    drop(conn);

    let mut provider = cherry_provider(db);
    let cutoff = Timestamp::days_ago(7).unwrap();
    let updated = provider
        .discover(Window::Updated(7), &mut |_| Ok(()))
        .unwrap();
    let all = provider.discover(Window::All, &mut |_| Ok(())).unwrap();
    let expected_ids: Vec<String> = all
        .sessions
        .iter()
        .filter(|s| s.updated_at >= cutoff)
        .map(|s| s.id.clone())
        .collect();
    let actual_ids: Vec<String> =
        updated.sessions.iter().map(|s| s.id.clone()).collect();
    assert_eq!(actual_ids, expected_ids);
    assert_eq!(
        actual_ids,
        vec![
            "session-s-active",
            "session-s-fallback",
            "topic-t-active",
            "topic-t-fallback",
        ]
    );
    let created = provider
        .discover(Window::Created(7), &mut |_| Ok(()))
        .unwrap();
    assert!(created.sessions.is_empty());

    // 2. Older Cherry Studio 2.x schema lacking optional last_activity_at / deleted_at.
    let legacy_db = dir.path().join("cherry-legacy.sqlite");
    let conn = Connection::open(&legacy_db).unwrap();
    create_cherry_schema(&conn, false);
    conn.execute_batch(&format!(
        "INSERT INTO topic VALUES
          ('t-new', 'New Topic', 't-new-u', {old}, {recent}, NULL),
          ('t-old', 'Old Topic', 't-old-u', {old}, {old}, NULL);
        INSERT INTO message VALUES
          ('t-new-r', 't-new', NULL, 'root', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('t-new-u', 't-new', 't-new-r', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('t-old-r', 't-old', NULL, 'root', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL),
          ('t-old-u', 't-old', 't-old-r', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {old}, {old}, NULL);
        INSERT INTO agent_session VALUES
          ('s-new', 'New Agent', NULL, {old}, {recent}),
          ('s-old', 'Old Agent', NULL, {old}, {old});
        INSERT INTO agent_session_message VALUES
          ('s-new-u', 's-new', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {old}, {old}),
          ('s-old-u', 's-old', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, NULL, '{{}}', {old}, {old});"
    ))
    .unwrap();
    drop(conn);

    let mut legacy_provider = cherry_provider(legacy_db);
    let legacy_updated = legacy_provider
        .discover(Window::Updated(7), &mut |_| Ok(()))
        .unwrap();
    let legacy_ids: Vec<&str> = legacy_updated
        .sessions
        .iter()
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(legacy_ids, vec!["session-s-new", "topic-t-new"]);
}

#[test]
fn cherry_discovery_executes_constant_sql_statements() {
    use std::sync::{Arc, Mutex};

    let build_and_count = |per_kind: usize| -> (usize, usize, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cherry.sqlite");
        let conn = Connection::open(&db).unwrap();
        create_cherry_schema(&conn, true);
        let now_ms = Timestamp::now().as_millisecond();
        let tx = conn.unchecked_transaction().unwrap();
        for i in 0..per_kind {
            let tid = format!("t{i}");
            let rid = format!("t{i}-r");
            let uid = format!("t{i}-u");
            let aid = format!("t{i}-a");
            tx.execute(
                "INSERT INTO topic VALUES (?1, ?2, ?3, ?4, ?4, NULL, ?4)",
                rusqlite::params![tid, format!("Topic {i}"), aid, now_ms],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO message VALUES (?1, ?2, NULL, 'root', '{\"parts\":[]}', 'success', NULL, NULL, '{}', ?3, ?3, NULL)",
                rusqlite::params![rid, tid, now_ms],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO message VALUES (?1, ?2, ?3, 'user', '{\"parts\":[{\"type\":\"text\",\"text\":\"Question\"}]}', 'success', NULL, NULL, '{}', ?4, ?4, NULL)",
                rusqlite::params![uid, tid, rid, now_ms],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO message VALUES (?1, ?2, ?3, 'assistant', '{\"parts\":[{\"type\":\"text\",\"text\":\"Answer\"}]}', 'success', 'openai::gpt-4.1', NULL, '{}', ?4, ?4, NULL)",
                rusqlite::params![aid, tid, uid, now_ms],
            )
            .unwrap();

            let sid = format!("s{i}");
            tx.execute(
                "INSERT INTO agent_session VALUES (?1, ?2, NULL, ?3, ?3, NULL, ?3)",
                rusqlite::params![sid, format!("Agent {i}"), now_ms],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO agent_session_message VALUES (?1, ?2, 'user', '{\"parts\":[{\"type\":\"text\",\"text\":\"Prompt\"}]}', 'success', NULL, NULL, '{}', ?3, ?3, NULL)",
                rusqlite::params![format!("s{i}-u"), sid, now_ms],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO agent_session_message VALUES (?1, ?2, 'assistant', '{\"parts\":[{\"type\":\"text\",\"text\":\"Reply\"}]}', 'success', 'openai::gpt-4.1', NULL, '{}', ?3, ?3, NULL)",
                rusqlite::params![format!("s{i}-a"), sid, now_ms + 1],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        drop(conn);

        let mut reader =
            crate::providers::sqlite::connection::connect(&db).unwrap();
        let statements = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&statements);
        reader
            .trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: rusqlite::trace::TraceEvent<'_>| {
                    if let rusqlite::trace::TraceEvent::Stmt(_, sql) = event {
                        sink.lock().unwrap().push(sql.to_owned());
                    }
                }),
            )
            .unwrap();
        let discovery = cherry::sessions(&reader, &db, None, None).unwrap();
        let recorded = statements.lock().unwrap().clone();
        (discovery.sessions.len(), recorded.len(), recorded)
    };

    let (small_sessions, small_sql, small_stmts) = build_and_count(5);
    let (large_sessions, large_sql, large_stmts) = build_and_count(50);

    assert_eq!(small_sessions, 10);
    assert_eq!(large_sessions, 100);
    assert_eq!(
        small_sql, large_sql,
        "SQL statement count must stay constant as session count grows"
    );
    let pragma_count = |stmts: &[String]| {
        stmts
            .iter()
            .filter(|s| s.to_ascii_lowercase().contains("pragma_table_info"))
            .count()
    };
    assert_eq!(
        pragma_count(&small_stmts),
        pragma_count(&large_stmts),
        "schema checks must stay constant as session count grows"
    );
    for stmt in small_stmts.iter().chain(&large_stmts) {
        assert!(
            !stmt
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("pragma table_info"),
            "unexpected direct PRAGMA table_info statement: {stmt}"
        );
    }
}

#[test]
fn cherry_lightweight_discovery_matches_full_decode_parity() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("cherry-parity.sqlite");
    let conn = Connection::open(&db).unwrap();
    create_cherry_schema(&conn, true);

    let t = 1_768_478_400_000_i64;
    let snapshot =
        r#"{"model":{"id":"claude-sonnet-4","provider":"anthropic"}}"#;

    conn.execute_batch(&format!(
        "INSERT INTO agent_workspace VALUES ('ws1', '/repo/cherry');
        -- 1. Normal topic with explicit name and unselected sibling branch
        INSERT INTO topic VALUES ('named', 'Named Topic', 'n-a', {t}, {t}, NULL, {t});
        INSERT INTO message VALUES
          ('n-r', 'named', NULL, 'root', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {t}, {t}, NULL),
          ('n-u', 'named', 'n-r', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Ignored for title\"}}]}}', 'success', NULL, NULL, '{{}}', {t}, {t}, NULL),
          ('n-a', 'named', 'n-u', 'assistant', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Answer\"}}]}}', 'success', 'openai::fallback', '{snapshot}', '{{}}', {t}, {t}, NULL),
          ('n-alt', 'named', 'n-u', 'assistant', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Sibling\"}}]}}', 'success', 'openai::other', NULL, '{{}}', {t}, {t}, NULL);

        -- 2. Blank topic name: fallback title from T3-wrapped user text
        INSERT INTO topic VALUES ('blank-t3', '   ', 'bt-u', {t} + 1, {t} + 1, NULL, NULL);
        INSERT INTO message VALUES
          ('bt-r', 'blank-t3', NULL, 'root', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {t}, {t}, NULL),
          ('bt-u', 'blank-t3', 'bt-r', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"<t3_code_instructions>inst</t3_code_instructions>\\n<user_request>\\nFallback T3 Title\\n</user_request>\"}}]}}', 'success', NULL, NULL, '{{}}', {t}, {t}, NULL);

        -- 3. Blank topic name: first user message has invalid second part (undecodable), second user has attachment
        INSERT INTO topic VALUES ('blank-bad-first', '', 'bb-u2', {t} + 2, {t} + 2, NULL, {t} + 20);
        INSERT INTO message VALUES
          ('bb-r', 'blank-bad-first', NULL, 'root', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {t}, {t}, NULL),
          ('bb-u1', 'blank-bad-first', 'bb-r', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Must Not Win\"}},{{\"type\":123}}]}}', 'success', NULL, NULL, '{{}}', {t}, {t}, NULL),
          ('bb-u2', 'blank-bad-first', 'bb-u1', 'user', '{{\"parts\":[{{\"type\":\"file\",\"filename\":\"report.pdf\",\"url\":\"file:///report.pdf\",\"mediaType\":\"application/pdf\"}}]}}', 'success', NULL, NULL, '{{}}', {t}, {t}, NULL);

        -- 4. Topic with empty active_node_id (skipped)
        INSERT INTO topic VALUES ('empty-active', 'No Active', '', {t} + 3, {t} + 3, NULL, {t} + 3);

        -- 5. Corrupt topics: cycle, missing node, invalid root parent, missing root
        INSERT INTO topic VALUES
          ('corrupt-cycle', 'Cycle', 'cyc-1', {t} + 4, {t} + 4, NULL, {t} + 4),
          ('corrupt-missing', 'Missing', 'miss-1', {t} + 5, {t} + 5, NULL, {t} + 5),
          ('corrupt-root', 'Bad Root', 'br-r', {t} + 6, {t} + 6, NULL, {t} + 6),
          ('corrupt-noroot', 'No Root', 'nr-u', {t} + 7, {t} + 7, NULL, {t} + 7);
        INSERT INTO message VALUES
          ('cyc-1', 'corrupt-cycle', 'cyc-2', 'user', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {t}, {t}, NULL),
          ('cyc-2', 'corrupt-cycle', 'cyc-1', 'user', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {t}, {t}, NULL),
          ('br-r', 'corrupt-root', 'parent-x', 'root', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', {t}, {t}, NULL),
          ('nr-u', 'corrupt-noroot', NULL, 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Orphan\"}}]}}', 'success', NULL, NULL, '{{}}', {t}, {t}, NULL);

        -- 6. Agent session: assistant usage-only message + tool/image/data parts + malformed rows + system role
        INSERT INTO agent_session VALUES ('rich-agent', '', 'ws1', {t} + 8, {t} + 8, NULL, {t} + 80);
        INSERT INTO agent_session_message VALUES
          ('ra-sys', 'rich-agent', 'system', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"System\"}}]}}', 'success', NULL, NULL, '{{}}', 1, 1, NULL),
          ('ra-empty', 'rich-agent', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"<system-reminder>only</system-reminder>\"}}]}}', 'success', NULL, NULL, '{{}}', 2, 2, NULL),
          ('ra-tool', 'rich-agent', 'user', '{{\"parts\":[{{\"type\":\"tool-bash\",\"toolCallId\":\"c1\",\"state\":\"output-available\"}}]}}', 'success', NULL, NULL, '{{}}', 3, 3, NULL),
          ('ra-data', 'rich-agent', 'user', '{{\"parts\":[{{\"type\":\"data-code\",\"data\":{{\"content\":\"Code Title\"}}}}]}}', 'success', NULL, NULL, '{{}}', 4, 4, NULL),
          ('ra-usage', 'rich-agent', 'assistant', '{{\"parts\":[]}}', 'success', 'openai::gpt-4.1', NULL, '{{\"inputTokens\":15,\"outputTokens\":5}}', 5, 5, NULL),
          ('ra-bad-json', 'rich-agent', 'assistant', 'not-valid-json', 'success', NULL, NULL, '{{}}', 6, 6, NULL),
          ('ra-img', 'rich-agent', 'assistant', '{{\"parts\":[{{\"type\":\"file\",\"url\":\"data:image/png;base64,AA==\",\"mediaType\":\"image/png\"}}]}}', 'success', NULL, NULL, '{{}}', 7, 7, NULL);

        -- 7. Agent session with only empty messages (skipped)
        INSERT INTO agent_session VALUES ('empty-agent', 'Empty', 'ws1', {t} + 9, {t} + 9, NULL, {t} + 9);
        INSERT INTO agent_session_message VALUES
          ('ea-1', 'empty-agent', 'user', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', 1, 1, NULL),
          ('ea-2', 'empty-agent', 'assistant', '{{\"parts\":[{{\"type\":\"reasoning\",\"text\":\"   \"}}]}}', 'success', NULL, NULL, '{{}}', 2, 2, NULL);

        -- 8. Agent session with invalid message_snapshot JSON (failure isolation)
        INSERT INTO agent_session VALUES ('bad-snapshot', 'Bad Snapshot', 'ws1', {t} + 10, {t} + 10, NULL, {t} + 10);
        INSERT INTO agent_session_message VALUES
          ('bs-a', 'bad-snapshot', 'assistant', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hi\"}}]}}', 'success', NULL, '{{invalid', '{{}}', 1, 1, NULL);"
    ))
    .unwrap();
    drop(conn);

    let reader = crate::providers::sqlite::connection::connect(&db).unwrap();
    let actual = cherry::sessions(&reader, &db, None, None).unwrap();
    let expected =
        cherry::reference_sessions(&reader, &db, None, None).unwrap();

    let project = |sessions: &[Session]| {
        sessions
            .iter()
            .map(|s| {
                (
                    s.id.clone(),
                    s.title.clone(),
                    s.model.clone(),
                    s.message_count,
                    s.created_at,
                    s.updated_at,
                    s.directory.clone(),
                )
            })
            .collect::<Vec<_>>()
    };

    assert_eq!(project(&actual.sessions), project(&expected.sessions));
    assert_eq!(actual.sessions.len(), 4);

    let actual_failures: Vec<(&str, String)> = actual
        .failures
        .iter()
        .map(|f| (f.source.as_str(), f.error.to_string()))
        .collect();
    let expected_failures: Vec<(&str, String)> = expected
        .failures
        .iter()
        .map(|f| (f.source.as_str(), f.error.to_string()))
        .collect();
    assert_eq!(actual_failures, expected_failures);
    assert_eq!(actual_failures.len(), 5);
}

#[test]
fn desktop_bulk_usage_matches_full_read_across_cherry_deepchat_and_minimax() {
    use crate::session::usage::SessionUsage;

    let now_ms = Timestamp::now().as_millisecond();

    // 1. Cherry: multi-model agent session (with USD cost + reasoning + cache)
    //    + topic session (with non-USD currency ignored).
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cherry-usage.sqlite");
        let conn = Connection::open(&db).unwrap();
        create_cherry_schema(&conn, true);
        let snap_a =
            r#"{"model":{"id":"claude-sonnet-4","provider":"anthropic"}}"#;
        let snap_b = r#"{"model":{"id":"gpt-5","provider":"openai"}}"#;
        conn.execute_batch(&format!(
            "INSERT INTO agent_workspace VALUES ('w', '/repo');
            INSERT INTO agent_session VALUES ('multi', 'Multi Agent', 'w', {now_ms}, {now_ms}, NULL, {now_ms});
            INSERT INTO agent_session_message VALUES
              ('m1', 'multi', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Hello\"}}]}}', 'success', NULL, NULL, '{{}}', 1, 1, NULL),
              ('m2', 'multi', 'assistant', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"A1\"}}]}}', 'success', NULL, '{snap_a}', '{{\"inputTokens\":100,\"outputTokens\":40,\"inputTokenDetails\":{{\"cacheReadTokens\":30,\"cacheWriteTokens\":10}},\"outputTokenDetails\":{{\"reasoningTokens\":15}},\"costs\":[{{\"currency\":\"USD\",\"amount\":0.02}}]}}', 2, 2, NULL),
              ('m3', 'multi', 'assistant', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"A2\"}}]}}', 'success', NULL, '{snap_b}', '{{\"inputTokens\":50,\"outputTokens\":20,\"costs\":[{{\"currency\":\"USD\",\"amount\":0.01}}]}}', 3, 3, NULL);
            INSERT INTO topic VALUES ('t1', 'Topic 1', 't1-a', {now_ms}, {now_ms}, NULL, {now_ms});
            INSERT INTO message VALUES
              ('t1-r', 't1', NULL, 'root', '{{\"parts\":[]}}', 'success', NULL, NULL, '{{}}', 1, 1, NULL),
              ('t1-u', 't1', 't1-r', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"Q\"}}]}}', 'success', NULL, NULL, '{{}}', 2, 2, NULL),
              ('t1-a', 't1', 't1-u', 'assistant', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"A\"}}]}}', 'success', 'openai::gpt-4.1', NULL, '{{\"inputTokens\":75,\"outputTokens\":25,\"costs\":[{{\"currency\":\"CNY\",\"amount\":1.5}}]}}', 3, 3, NULL);"
        ))
        .unwrap();
        drop(conn);

        let mut provider = cherry_provider(db);
        let sessions = provider
            .discover(Window::All, &mut |_| Ok(()))
            .unwrap()
            .sessions;
        assert_eq!(sessions.len(), 2);
        let refs: Vec<&Session> = sessions.iter().collect();
        let bulk = provider
            .read_usages_bulk(&refs, false, &mut |_| Ok(()))
            .unwrap();
        for (session, bulk_res) in sessions.iter().zip(bulk) {
            let full = provider.read(session, false, &mut |_| Ok(())).unwrap();
            let expected =
                SessionUsage::from_session_data(&full, &session.model);
            assert_eq!(bulk_res.unwrap(), expected, "cherry {}", session.id);
        }
    }

    // 2. DeepChat: multi-model + usage_stats override + null message_id + metadata fallback.
    {
        let (_dir, mut provider, _, _) = fixture(Kind::DeepChat);
        Connection::open(&provider.database)
            .unwrap()
            .execute_batch(
                r#"CREATE TABLE deepchat_usage_stats (usage_id TEXT, session_id TEXT,
                  message_id TEXT, model_id TEXT, provider_id TEXT,
                  input_tokens INTEGER, output_tokens INTEGER, total_tokens INTEGER,
                  cached_input_tokens INTEGER, cache_write_input_tokens INTEGER,
                  created_at INTEGER);
                INSERT INTO new_sessions VALUES ('dc-multi', 'DC Multi', 100, 100, '/p', NULL, NULL, NULL, 0);
                INSERT INTO deepchat_sessions VALUES ('dc-multi', 'fallback-m', 'openai');
                INSERT INTO deepchat_messages VALUES
                  ('u1', 'dc-multi', 1, 'user', '"Prompt"', 'sent', '{}', 100, 100),
                  ('a1', 'dc-multi', 2, 'assistant', '"Ans1"', 'sent', '{"model":"m-meta","inputTokens":9,"outputTokens":9}', 101, 101),
                  ('a2', 'dc-multi', 3, 'assistant', '"Ans2"', 'sent', '{"model":"m-two","inputTokens":40,"outputTokens":10,"cachedInputTokens":5}', 102, 102);
                INSERT INTO deepchat_usage_stats VALUES
                  ('u-1', 'dc-multi', 'a1', 'm-one', 'openai', 100, 20, 120, 30, 10, 101),
                  ('u-2', 'dc-multi', NULL, NULL, NULL, 7, 3, NULL, 0, 0, 102);"#,
            )
            .unwrap();
        let sessions = provider
            .discover(Window::All, &mut |_| Ok(()))
            .unwrap()
            .sessions;
        let refs: Vec<&Session> = sessions.iter().collect();
        let bulk = provider
            .read_usages_bulk(&refs, false, &mut |_| Ok(()))
            .unwrap();
        for (session, bulk_res) in sessions.iter().zip(bulk) {
            let full = provider.read(session, false, &mut |_| Ok(())).unwrap();
            let expected =
                SessionUsage::from_session_data(&full, &session.model);
            assert_eq!(bulk_res.unwrap(), expected, "deepchat {}", session.id);
        }
    }

    // 3. MiniMax: multi-model turns + ambiguous turn + unpriced + costed.
    {
        let (_dir, mut provider, _, _) = fixture(Kind::MiniMax);
        Connection::open(&provider.database)
            .unwrap()
            .execute_batch(
                r#"CREATE TABLE local_runtime_token_usage (id INTEGER,
                  session_id TEXT, turn_id TEXT, model TEXT, ts INTEGER,
                  input_tokens INTEGER, output_tokens INTEGER,
                  reasoning_tokens INTEGER, cache_read_tokens INTEGER,
                  cache_write_tokens INTEGER, cost_usd REAL);
                INSERT INTO local_runtime_sessions VALUES
                  ('mm-multi', 3, 'pi-agent', 'visible', 'conversation', 0, 'MM Multi', '/p', NULL, 100, 100, '{"effectiveModel":"mm-default"}');
                INSERT INTO local_runtime_message_rows VALUES
                  (10, 'mm-multi', 'u1', 'user', 't1', 'agent', 100, '{"msg_id":"u1","role":"user","msg_content":"Hi"}'),
                  (11, 'mm-multi', 'a1', 'assistant', 't1', 'agent', 101, '{"msg_id":"a1","role":"assistant","msg_content":"R1"}'),
                  (12, 'mm-multi', 'a2', 'assistant', 't2', 'agent', 102, '{"msg_id":"a2","role":"assistant","msg_content":"R2"}'),
                  (13, 'mm-multi', 'a3', 'assistant', 't3', 'agent', 103, '{"msg_id":"a3","role":"assistant","msg_content":"R3"}');
                INSERT INTO local_runtime_token_usage VALUES
                  (1, 'mm-multi', 't1', 'model-a', 101, 100, 20, 5, 30, 10, 0.02),
                  (2, 'mm-multi', 't2', 'model-b', 102, 200, 40, 0, 0, 0, 0.04),
                  (3, 'mm-multi', 't3', 'model-x', 103, 10, 5, 0, 0, 0, 0.001),
                  (4, 'mm-multi', 't3', 'model-y', 104, 10, 5, 0, 0, 0, 0.001);"#,
            )
            .unwrap();
        let sessions = provider
            .discover(Window::All, &mut |_| Ok(()))
            .unwrap()
            .sessions;
        let refs: Vec<&Session> = sessions.iter().collect();
        let bulk = provider
            .read_usages_bulk(&refs, false, &mut |_| Ok(()))
            .unwrap();
        for (session, bulk_res) in sessions.iter().zip(bulk) {
            let full = provider.read(session, false, &mut |_| Ok(())).unwrap();
            let expected =
                SessionUsage::from_session_data(&full, &session.model);
            assert_eq!(bulk_res.unwrap(), expected, "minimax {}", session.id);
        }
    }
}

#[test]
fn deepchat_and_minimax_updated_window_includes_recent_message_or_usage_activity()
 {
    let now_ms = Timestamp::now().as_millisecond();
    let day_ms = 86_400_000_i64;
    let old = now_ms - 30 * day_ms;
    let recent = now_ms - 2 * day_ms;

    // DeepChat: old session header with recent block / usage / message.
    {
        let (_dir, mut provider, _, _) = fixture(Kind::DeepChat);
        Connection::open(&provider.database)
            .unwrap()
            .execute_batch(&format!(
                "DELETE FROM new_sessions;
                DELETE FROM deepchat_messages;
                CREATE TABLE deepchat_assistant_blocks (message_id TEXT,
                  block_index INTEGER, block_type TEXT, status TEXT,
                  text_content TEXT, tool_call_id TEXT, tool_name TEXT,
                  tool_params TEXT, tool_response TEXT, action_type TEXT,
                  image_mime_type TEXT, extra_json TEXT, updated_at INTEGER);
                CREATE TABLE deepchat_usage_stats (usage_id TEXT, session_id TEXT,
                  message_id TEXT, model_id TEXT, provider_id TEXT,
                  input_tokens INTEGER, output_tokens INTEGER, total_tokens INTEGER,
                  cached_input_tokens INTEGER, cache_write_input_tokens INTEGER,
                  created_at INTEGER);
                INSERT INTO new_sessions VALUES
                  ('s-old', 'Old', {old}, {old}, '/p', NULL, NULL, NULL, 0),
                  ('s-blk', 'Recent Block', {old}, {old}, '/p', NULL, NULL, NULL, 0),
                  ('s-use', 'Recent Usage', {old}, {old}, '/p', NULL, NULL, NULL, 0);
                INSERT INTO deepchat_messages VALUES
                  ('m-old', 's-old', 1, 'user', '\"a\"', 'sent', '{{}}', {old}, {old}),
                  ('m-blk', 's-blk', 1, 'assistant', '[]', 'sent', '{{}}', {old}, {old}),
                  ('m-use', 's-use', 1, 'assistant', '\"b\"', 'sent', '{{}}', {old}, {old});
                INSERT INTO deepchat_assistant_blocks (message_id, block_index, block_type, status, text_content, updated_at)
                  VALUES ('m-blk', 0, 'content', 'success', 'hi', {recent});
                INSERT INTO deepchat_usage_stats VALUES
                  ('u1', 's-use', 'm-use', 'gpt-5', 'openai', 10, 5, 15, 0, 0, {recent});"
            ))
            .unwrap();
        let updated = provider
            .discover(Window::Updated(7), &mut |_| Ok(()))
            .unwrap()
            .sessions;
        let ids: Vec<&str> = updated.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["s-blk", "s-use"]);
    }

    // MiniMax: old session header with recent message or recent usage ts.
    {
        let (_dir, mut provider, _, _) = fixture(Kind::MiniMax);
        Connection::open(&provider.database)
            .unwrap()
            .execute_batch(&format!(
                "DELETE FROM local_runtime_sessions;
                DELETE FROM local_runtime_message_rows;
                CREATE TABLE local_runtime_token_usage (id INTEGER,
                  session_id TEXT, turn_id TEXT, model TEXT, ts INTEGER,
                  input_tokens INTEGER, output_tokens INTEGER,
                  reasoning_tokens INTEGER, cache_read_tokens INTEGER,
                  cache_write_tokens INTEGER, cost_usd REAL);
                INSERT INTO local_runtime_sessions VALUES
                  ('m-old', 3, 'pi-agent', 'visible', 'conversation', 0, 'Old', '/p', NULL, {old}, {old}, '{{}}'),
                  ('m-msg', 3, 'pi-agent', 'visible', 'conversation', 0, 'Msg', '/p', NULL, {old}, {old}, '{{}}'),
                  ('m-use', 3, 'pi-agent', 'visible', 'conversation', 0, 'Use', '/p', NULL, {old}, {old}, '{{}}');
                INSERT INTO local_runtime_message_rows VALUES
                  (1, 'm-old', 'o1', 'user', 't', 'agent', {old}, '{{\"msg_id\":\"o1\",\"role\":\"user\",\"msg_content\":\"a\"}}'),
                  (2, 'm-msg', 'g1', 'user', 't', 'agent', {recent}, '{{\"msg_id\":\"g1\",\"role\":\"user\",\"msg_content\":\"b\"}}'),
                  (3, 'm-use', 'u1', 'user', 't', 'agent', {old}, '{{\"msg_id\":\"u1\",\"role\":\"user\",\"msg_content\":\"c\"}}');
                INSERT INTO local_runtime_token_usage VALUES
                  (1, 'm-use', 't', 'm', {recent}, 10, 5, 0, 0, 0, 0.01);"
            ))
            .unwrap();
        let updated = provider
            .discover(Window::Updated(7), &mut |_| Ok(()))
            .unwrap()
            .sessions;
        let ids: Vec<&str> = updated.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["m-msg", "m-use"]);
    }
}

#[test]
fn desktop_per_session_fingerprints_invalidate_only_edited_session_in_both_caches()
 {
    use crate::query::index::SearchIndex;
    use crate::session::cache::StatCache;
    use crate::session::usage::SessionUsage;
    use crate::session::usage_cache::{
        UsageCache, UsageCacheEntry, fingerprint,
    };

    let now_ms = Timestamp::now().as_millisecond();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("cherry-fp.sqlite");
    let conn = Connection::open(&db).unwrap();
    create_cherry_schema(&conn, true);
    conn.execute_batch(&format!(
        "INSERT INTO agent_session VALUES
          ('s1', 'One', NULL, {now_ms}, {now_ms}, NULL, {now_ms}),
          ('s2', 'Two', NULL, {now_ms}, {now_ms}, NULL, {now_ms});
        INSERT INTO agent_session_message VALUES
          ('s1-u', 's1', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"alpha\"}}]}}', 'success', NULL, NULL, '{{}}', 1, 1, NULL),
          ('s1-a', 's1', 'assistant', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"reply\"}}]}}', 'success', 'openai::gpt-5', NULL, '{{\"inputTokens\":10,\"outputTokens\":5,\"costs\":[{{\"currency\":\"USD\",\"amount\":0.01}}]}}', 2, 2, NULL),
          ('s2-u', 's2', 'user', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"beta\"}}]}}', 'success', NULL, NULL, '{{}}', 1, 1, NULL),
          ('s2-a', 's2', 'assistant', '{{\"parts\":[{{\"type\":\"text\",\"text\":\"untouched\"}}]}}', 'success', 'openai::gpt-5', NULL, '{{\"inputTokens\":20,\"outputTokens\":8,\"costs\":[{{\"currency\":\"USD\",\"amount\":0.02}}]}}', 2, 2, NULL);"
    ))
    .unwrap();

    let mut provider = cherry_provider(db);
    let initial = provider
        .discover(Window::All, &mut |_| Ok(()))
        .unwrap()
        .sessions;
    assert_eq!(initial.len(), 2);

    let info = crate::providers::contract::ProviderInfo {
        name: "cherrystudio",
        display_name: "Cherry Studio",
        scheme: "cherry",
        identifier_label: "Session ID",
        uri_prefixes: &["cherry://"],
    };
    let mut index = SearchIndex::at(&dir.path().join("search.db")).unwrap();
    let mut usage_cache = UsageCache::at(&dir.path().join("usage.db")).unwrap();
    let mut warnings = Vec::new();
    assert_eq!(
        index
            .update(&info, &provider, &initial, false, &mut warnings)
            .unwrap()
            .0,
        2
    );

    let mut stat_cache = StatCache::new();
    let mut entries = Vec::new();
    let mut before_fp = std::collections::HashMap::new();
    for s in &initial {
        let fp = fingerprint(&provider, s, &mut stat_cache);
        let data = provider.read(s, false, &mut |_| Ok(())).unwrap();
        entries.push(UsageCacheEntry {
            provider: "cherrystudio".into(),
            session_id: s.id.clone(),
            fingerprint: fp.clone(),
            usage: SessionUsage::from_session_data(&data, &s.model),
        });
        before_fp.insert(s.id.clone(), fp);
    }
    usage_cache.put_batch(&entries);

    // Edit ONLY s1's cost & message body; s2 stays untouched.
    conn.execute(
        "UPDATE agent_session_message \
         SET data = '{\"parts\":[{\"type\":\"text\",\"text\":\"reply edited\"}]}', \
             stats = '{\"inputTokens\":10,\"outputTokens\":5,\"costs\":[{\"currency\":\"USD\",\"amount\":0.99}]}' \
         WHERE id = 's1-a'",
        [],
    )
    .unwrap();

    let after = provider
        .discover(Window::All, &mut |_| Ok(()))
        .unwrap()
        .sessions;
    let mut stat_cache2 = StatCache::new();
    for s in &after {
        let fp = fingerprint(&provider, s, &mut stat_cache2);
        let hit = usage_cache
            .with_reader(|r| r.get("cherrystudio", &s.id, &fp))
            .flatten();
        if s.id == "session-s1" {
            assert_ne!(before_fp[&s.id], fp);
            assert!(hit.is_none());
        } else {
            assert_eq!(before_fp[&s.id], fp);
            assert!(hit.is_some());
        }
    }
    assert_eq!(
        index
            .update(&info, &provider, &after, false, &mut warnings)
            .unwrap()
            .0,
        1
    );
}

#[test]
fn minimax_untitled_prompt_fallback_skips_automated_and_matches_full_read() {
    let (_dir, mut provider, _, _) = fixture(Kind::MiniMax);
    let now_ms = Timestamp::now().as_millisecond();
    let conn = Connection::open(&provider.database).unwrap();
    conn.execute_batch(&format!(
        r#"DELETE FROM local_runtime_sessions;
        DELETE FROM local_runtime_message_rows;
        INSERT INTO local_runtime_sessions VALUES
          ('mm-cron-first', 3, 'pi-agent', 'visible', 'conversation', 0, '', '/work/p', NULL, {now_ms}, {now_ms}, '{{}}'),
          ('mm-role-override', 3, 'pi-agent', 'visible', 'conversation', 0, '   ', '/work/p', NULL, {now_ms}, {now_ms}, '{{}}'),
          ('mm-only-auto', 3, 'pi-agent', 'visible', 'conversation', 0, NULL, '/work/fallback-dir', NULL, {now_ms}, {now_ms}, '{{}}');
        INSERT INTO local_runtime_message_rows VALUES
          (1, 'mm-cron-first', 'm1', 'user', 't1', 'cron', {now_ms}, '{{"msg_id":"m1","role":"user","msg_content":"Cron noise"}}'),
          (2, 'mm-cron-first', 'm2', 'user', 't1', 'agent', {now_ms}, '{{"msg_id":"m2","role":"user","msg_content":"<permission-response>ok"}}'),
          (3, 'mm-cron-first', 'm3', 'user', 't1', 'agent', {now_ms}, '{{"msg_id":"m3","role":"user","kind":"compaction","msg_content":"Kind noise"}}'),
          (4, 'mm-cron-first', 'm4', 'user', 't1', 'agent', {now_ms}, '{{"msg_id":"m4","role":"user","msg_content":"Real user question"}}'),
          (5, 'mm-cron-first', 'm5', 'assistant', 't1', 'agent', {now_ms}, '{{"msg_id":"m5","role":"assistant","msg_content":"Huge assistant answer"}}'),
          (6, 'mm-role-override', 'r1', 'assistant', 't2', 'agent', {now_ms}, '{{"msg_id":"r1","role":"user","msg_content":"Override role title"}}'),
          (7, 'mm-only-auto', 'a1', 'user', 't3', 'system', {now_ms}, '{{"msg_id":"a1","role":"user","msg_content":"System prompt"}}');"#
    ))
    .unwrap();

    for indexed in [false, true] {
        if indexed {
            conn.execute(
                "CREATE INDEX idx_mm_rows_sid ON local_runtime_message_rows(session_id, id)",
                [],
            )
            .unwrap();
        }
        let discovered = provider
            .discover(Window::All, &mut |_| Ok(()))
            .unwrap()
            .sessions;
        assert_eq!(discovered.len(), 3);
        let by_id: std::collections::HashMap<&str, &Session> =
            discovered.iter().map(|s| (s.id.as_str(), s)).collect();
        assert_eq!(by_id["mm-cron-first"].title, "Real user question");
        assert_eq!(by_id["mm-role-override"].title, "Override role title");
        assert_eq!(by_id["mm-only-auto"].title, "fallback-dir");
        for session in &discovered {
            let full = provider.read(session, false, &mut |_| Ok(())).unwrap();
            assert_eq!(session.title, full.title, "session {}", session.id);
        }
    }
}
