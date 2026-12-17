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
