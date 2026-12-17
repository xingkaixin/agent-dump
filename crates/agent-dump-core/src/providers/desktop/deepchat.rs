use crate::compat::value::{integer, parse_json, string, text};
use crate::providers::desktop::{Kind, has_tables, timestamp};
use crate::providers::error::ProviderError;
use crate::providers::sqlite::connection::{
    each_row, has_column, has_table, rows,
};
use crate::session::timestamp::Timestamp;
use crate::session::{
    ImagePart, Message, Part, PlanPart, Session, SessionData, Stats, TextPart,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub fn sessions(
    connection: &Connection,
    path: &Path,
    id: Option<&str>,
    cutoff: Option<i64>,
) -> crate::Result<Vec<Session>> {
    if !has_tables(
        connection,
        &["new_sessions", "deepchat_sessions", "deepchat_messages"],
    )? {
        return Err(ProviderError::capability(
            [
                "This database does not contain the supported DeepChat session tables.",
                "数据库不包含受支持的 DeepChat 会话表。",
            ],
            [
                "Use the current app_db/agent.db database. Legacy chat.db is not supported.",
                "请使用当前版本的 app_db/agent.db 数据库，\
                暂不支持旧版 chat.db。",
            ],
            vec![crate::storage::source_io::path_text(path)],
        )
        .into());
    }
    let has_blocks = has_table(connection, "deepchat_assistant_blocks")?;
    let has_usage = has_table(connection, "deepchat_usage_stats")?;
    let mut parents = load_parents(connection)?;
    let (_, delegation_parents) = load_live_delegations(connection)?;
    for (child, parent) in delegation_parents {
        parents.entry(child).or_insert(parent);
    }

    let mut ctes = Vec::new();
    let (msg_filter, blk_filter, use_filter) = if id.is_some() {
        (
            " WHERE session_id = ?1",
            " WHERE m.session_id = ?1",
            " WHERE session_id = ?1",
        )
    } else if cutoff.is_some() {
        ctes.push(
            "target AS (SELECT id FROM new_sessions WHERE is_draft = 0 AND \
            created_at >= ?2)"
                .to_owned(),
        );
        (
            " WHERE session_id IN (SELECT id FROM target)",
            " WHERE m.session_id IN (SELECT id FROM target)",
            " WHERE session_id IN (SELECT id FROM target)",
        )
    } else {
        ("", "", "")
    };
    ctes.push(format!(
        "msg_agg AS (SELECT session_id, COUNT(*) AS message_count, \
        MAX(updated_at) AS msg_time FROM deepchat_messages{msg_filter} \
        GROUP BY session_id)"
    ));
    let mut joins = String::from("JOIN msg_agg m ON m.session_id = s.id");
    let mut activity_parts = vec!["SELECT m.msg_time AS t"];
    if has_blocks {
        ctes.push(format!(
            "blk_agg AS (SELECT m.session_id, MAX(b.updated_at) AS blk_time \
            FROM deepchat_assistant_blocks b JOIN deepchat_messages m ON m.id \
            = b.message_id{blk_filter} GROUP BY m.session_id)"
        ));
        joins.push_str(" LEFT JOIN blk_agg b ON b.session_id = s.id");
        activity_parts.push("SELECT b.blk_time");
    }
    if has_usage {
        ctes.push(format!(
            "use_agg AS (SELECT session_id, MAX(created_at) AS use_time FROM \
            deepchat_usage_stats{use_filter} GROUP BY session_id)"
        ));
        joins.push_str(" LEFT JOIN use_agg u ON u.session_id = s.id");
        activity_parts.push("SELECT u.use_time");
    }
    let activity = if activity_parts.len() == 1 {
        "m.msg_time".to_owned()
    } else {
        format!(
            "(SELECT MAX(t) FROM ({}))",
            activity_parts.join(" UNION ALL ")
        )
    };
    rows(
        connection,
        &format!(
            "WITH {} SELECT s.*, d.model_id, d.provider_id, m.message_count, \
            {activity} AS activity FROM new_sessions s LEFT JOIN \
            deepchat_sessions d ON d.id = s.id {joins} WHERE s.is_draft = 0 \
            AND (?1 IS NULL OR s.id = ?1) AND (?2 IS NULL OR s.created_at >= \
            ?2) ORDER BY s.created_at DESC, s.id",
            ctes.join(", ")
        ),
        &[&id, &cutoff],
    )?
    .into_iter()
    .filter(|row| {
        integer(&row["message_count"]) > 0 && rooted(&parents, text(&row["id"]))
    })
    .map(|row| {
        let updated = [&row["updated_at"], &row["activity"]]
            .into_iter()
            .filter_map(timestamp)
            .max()
            .unwrap_or(Timestamp::UNIX_EPOCH);
        let mut session = Session::new(
            string(&row["id"]),
            title(&row["title"]),
            path.to_owned(),
            timestamp(&row["created_at"]).unwrap_or(Timestamp::UNIX_EPOCH),
            updated,
        );
        session.directory = text(&row["project_dir"]).into();
        session.model = text(&row["model_id"]).trim().into();
        session.message_count = row["message_count"]
            .as_u64()
            .and_then(|v| usize::try_from(v).ok());
        session.source_metadata = row;
        Ok(session)
    })
    .collect()
}

fn load_parents(
    connection: &Connection,
) -> crate::Result<HashMap<String, String>> {
    let mut parents = HashMap::new();
    if !has_column(connection, "new_sessions", "parent_session_id")? {
        return Ok(parents);
    }
    each_row(
        connection,
        "SELECT id, parent_session_id FROM new_sessions WHERE is_draft = 0",
        &[],
        |row| {
            if !row["parent_session_id"].is_null() {
                parents.insert(
                    string(&row["id"]),
                    string(&row["parent_session_id"]),
                );
            }
            Ok(())
        },
    )?;
    Ok(parents)
}

fn load_live_delegations(
    connection: &Connection,
) -> crate::Result<(HashMap<String, String>, HashMap<String, String>)> {
    let mut delegations = HashMap::new();
    let mut parents = HashMap::new();
    if !has_table(connection, "live_delegations")? {
        return Ok((delegations, parents));
    }
    each_row(
        connection,
        "SELECT d.delegation_id, d.parent_session_id, d.child_session_id \
         FROM live_delegations d JOIN new_sessions s ON s.id = \
         d.parent_session_id WHERE s.is_draft = 0 AND d.child_session_id IS \
         NOT NULL AND d.child_session_id <> '' ORDER BY d.parent_session_id, \
         d.delegation_id",
        &[],
        |row| {
            if let (Some(did), Some(pid), Some(cid)) = (
                name(&row["delegation_id"]),
                name(&row["parent_session_id"]),
                name(&row["child_session_id"]),
            ) {
                delegations.insert(did, cid.clone());
                parents.entry(cid).or_insert(pid);
            }
            Ok(())
        },
    )?;
    Ok((delegations, parents))
}

fn rooted(parents: &HashMap<String, String>, id: &str) -> bool {
    let mut seen = HashSet::new();
    let mut node = id;
    while let Some(parent) = parents.get(node) {
        if !seen.insert(node) {
            return false;
        }
        node = parent;
    }
    true
}

fn title(value: &Value) -> String {
    crate::providers::text::clean(text(value))
        .lines()
        .find_map(crate::providers::title::normalize_title)
        .unwrap_or_else(|| "Untitled Session".into())
}

pub fn read(
    connection: &Connection,
    session: &Session,
) -> crate::Result<SessionData> {
    if rows(
        connection,
        "SELECT 1 FROM new_sessions WHERE id = ?",
        &[&session.id],
    )?
    .is_empty()
    {
        return Err(Kind::DeepChat
            .missing_source(&session.source_path, Some(&session.id), Vec::new())
            .into());
    }
    let users = details(
        connection,
        "deepchat_user_messages",
        "message_id",
        &session.id,
    )?;
    let blocks = details(
        connection,
        "deepchat_assistant_blocks",
        "block_index",
        &session.id,
    )?;
    let files = details(
        connection,
        "deepchat_user_message_files",
        "ordinal",
        &session.id,
    )?;
    let links = details(
        connection,
        "deepchat_user_message_links",
        "ordinal",
        &session.id,
    )?;
    let mut ledger = Ledger::default();
    if has_table(connection, "deepchat_usage_stats")? {
        for row in rows(
            connection,
            "SELECT message_id, model_id AS model, provider_id AS provider, \
            input_tokens AS inputTokens, output_tokens AS outputTokens, \
            total_tokens AS totalTokens, cached_input_tokens AS \
            cachedInputTokens, cache_write_input_tokens AS \
            cacheWriteInputTokens FROM deepchat_usage_stats WHERE session_id \
            = ? ORDER BY usage_id",
            &[&session.id],
        )? {
            ledger.add(&row);
        }
    }
    let (delegations, delegation_parents) = load_live_delegations(connection)?;
    let header = &session.source_metadata;
    let mut messages = Vec::new();
    for row in rows(
        connection,
        "SELECT * FROM deepchat_messages WHERE session_id = ? ORDER BY order_seq, id",
        &[&session.id],
    )? {
        let id = text(&row["id"]);
        let mut metadata = object(&row["metadata"]);
        let mut message = decode(
            &row,
            &metadata,
            users.get(id).map_or(&[], Vec::as_slice),
            blocks.get(id).map_or(&[], Vec::as_slice),
            files.get(id).map_or(&[], Vec::as_slice),
            links.get(id).map_or(&[], Vec::as_slice),
            &delegations,
        );
        if row["role"] == "assistant" && !ledger.messages.contains_key(id) {
            metadata["message_id"] = row["id"].clone();
            ledger.add(&metadata);
        }
        let usage = ledger.messages.get(id);
        let [input, output, read, write] = usage.map_or([0; 4], |u| u.tokens);
        message.tokens.clone_from(
            json!({
                "input": input,
                "output": output,
                "cache": {"read": read, "write": write}
            })
            .as_object()
            .unwrap(),
        );
        let fallback = if row["role"] == "assistant" {
            header
        } else {
            &Value::Null
        };
        message.model = usage
            .and_then(|u| u.model.clone())
            .or_else(|| name(&metadata["model"]))
            .or_else(|| name(&fallback["model_id"]))
            .map(Value::String);
        message.provider = usage
            .and_then(|u| u.provider.clone())
            .or_else(|| name(&metadata["provider"]))
            .or_else(|| name(&fallback["provider_id"]));
        messages.push(message);
    }
    crate::providers::text::clean_messages(&mut messages);
    let stats = Stats {
        total_cost: serde_json::Number::from_f64(0.0).unwrap(),
        total_input_tokens: ledger.input.into(),
        total_output_tokens: ledger.output.into(),
        message_count: messages.len(),
        ..Default::default()
    };
    let mut data = session.payload(messages, stats);
    data.directory = header["project_dir"].clone();
    data.extra
        .insert("model".into(), header["model_id"].clone());
    let parent_session_id = if name(&header["parent_session_id"]).is_some() {
        header["parent_session_id"].clone()
    } else if let Some(parent) = delegation_parents.get(&session.id) {
        Value::String(parent.clone())
    } else {
        header["parent_session_id"].clone()
    };
    data.extra
        .insert("parent_session_id".into(), parent_session_id);
    Ok(data)
}

fn name(value: &Value) -> Option<String> {
    value.as_str().filter(|v| !v.is_empty()).map(str::to_owned)
}

#[derive(Default)]
struct Usage {
    model: Option<String>,
    provider: Option<String>,
    tokens: [i64; 4],
}

#[derive(Default)]
struct Ledger {
    messages: HashMap<String, Usage>,
    input: i64,
    output: i64,
}

impl Ledger {
    fn add(&mut self, row: &Value) {
        let tokens = tokens(row);
        if tokens.is_none() && !row["totalTokens"].is_number() {
            return;
        }
        let tokens = tokens.unwrap_or_default();
        let [input, output, ..] = tokens;
        self.input = self.input.saturating_add(input);
        self.output = self.output.saturating_add(output);
        let Some(id) = name(&row["message_id"]) else {
            return;
        };
        let usage = self.messages.entry(id).or_default();
        usage.model = name(&row["model"]);
        usage.provider = name(&row["provider"]);
        for (sum, value) in usage.tokens.iter_mut().zip(tokens) {
            *sum = sum.saturating_add(value);
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Token counts are integral; out-of-range values saturate"
)]
fn count(value: &Value) -> i64 {
    value.as_f64().unwrap_or(0.0) as i64
}

fn tokens(row: &Value) -> Option<[i64; 4]> {
    if !row["inputTokens"].is_number() && !row["outputTokens"].is_number() {
        return None;
    }
    let raw = count(&row["inputTokens"]);
    let input = raw.max(0);
    let read = count(&row["cachedInputTokens"]).max(0);
    let write = count(&row["cacheWriteInputTokens"]).max(0);
    Some([
        input,
        count(&row["outputTokens"]).max(0),
        read.min(input),
        write.min(raw.saturating_sub(read).max(0)),
    ])
}

fn details(
    connection: &Connection,
    table: &str,
    order: &str,
    id: &str,
) -> crate::Result<HashMap<String, Vec<Value>>> {
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    if has_table(connection, table)? {
        let columns = if table == "deepchat_user_message_files" {
            "detail.message_id, detail.name, detail.path, detail.mime_type, detail.size"
        } else {
            "detail.*"
        };
        for row in rows(
            connection,
            &format!(
                "SELECT {columns} FROM {table} detail JOIN deepchat_messages \
                m ON m.id = detail.message_id WHERE m.session_id = ? ORDER \
                BY detail.message_id, detail.{order}"
            ),
            &[&id],
        )? {
            grouped
                .entry(string(&row["message_id"]))
                .or_default()
                .push(row);
        }
    }
    Ok(grouped)
}

fn object(raw: &Value) -> Value {
    let parsed = parse_json(raw);
    if parsed.is_object() {
        parsed
    } else {
        json!({})
    }
}

fn decode(
    row: &Value,
    metadata: &Value,
    users: &[Value],
    blocks: &[Value],
    files: &[Value],
    links: &[Value],
    delegations: &HashMap<String, String>,
) -> Message {
    let time = integer(&row["created_at"]);
    let role = text(&row["role"]);
    let mut message = Message::new(
        string(&row["id"]),
        if metadata["messageType"] == "compaction" {
            "compaction"
        } else {
            role
        },
        time,
        Vec::new(),
    );
    message.metadata = metadata.as_object().cloned();
    message.extra.insert("status".into(), row["status"].clone());
    if role == "user" {
        let content = parse_json(&row["content"]);
        let raw = if content.is_object() {
            content
        } else {
            json!({"text": text(&content)})
        };
        let body =
            text(users.first().map_or(&raw["text"], |user| &user["text"]));
        let mut labels = vec![body.to_owned()];
        for item in raw["inlineItems"].as_array().into_iter().flatten() {
            if item["type"] != "session" {
                continue;
            }
            let Some(id) = item["sessionId"].as_str() else {
                continue;
            };
            labels.push(match name(&item["title"]) {
                Some(title) => format!("Session: {title} ({id})"),
                None => format!("Session: {id}"),
            });
        }
        let attachments: Vec<&Value> = if users.is_empty() {
            raw["files"].as_array().map_or(&[][..], Vec::as_slice)
        } else {
            files
        }
        .iter()
        .filter(|item| item.is_object())
        .collect();
        labels.extend(attachments.iter().filter_map(|item| {
            name(&item["path"])
                .or_else(|| name(&item["name"]))
                .map(|label| format!("Attachment: {label}"))
        }));
        let links = if users.is_empty() {
            raw.get("links").cloned().unwrap_or(json!([]))
        } else {
            links.iter().map(|link| link["url"].clone()).collect()
        };
        labels.extend(links.as_array().into_iter().flatten().filter_map(name));
        message.parts = labels
            .into_iter()
            .filter(|label| !label.is_empty())
            .map(|label| Part::text(label, time))
            .collect();
        message.extra.insert("links".into(), links);
        message.extra.insert(
            "attachments".into(),
            attachments
                .iter()
                .map(|item| {
                    let mime_type =
                        [&item["mime_type"], &item["mimeType"], &item["type"]]
                            .into_iter()
                            .find(|v| crate::compat::value::truthy(v))
                            .unwrap_or_else(|| &item["type"]);
                    json!({
                        "name": item["name"],
                        "path": item["path"],
                        "mime_type": mime_type,
                        "size": item["size"]
                    })
                })
                .collect(),
        );
        return message;
    }
    let content = if blocks.is_empty() {
        parse_json(&row["content"])
    } else {
        blocks.iter().map(structured_block).collect()
    };
    let mut block_errors = Vec::new();
    let mut parts = Vec::new();
    match &content {
        Value::Array(blocks) => {
            for block in blocks {
                decode_block(
                    block,
                    time,
                    delegations,
                    &mut parts,
                    &mut block_errors,
                );
            }
        }
        Value::String(body) if !body.is_empty() => {
            parts.push(Part::text(body.clone(), time));
        }
        _ => {}
    }
    if !block_errors.is_empty() {
        let meta = message.metadata.get_or_insert_with(serde_json::Map::new);
        let has_existing_error = meta.get("error").is_some_and(|v| match v {
            Value::Null => false,
            Value::Bool(flag) => *flag,
            Value::String(s) => !s.trim().is_empty(),
            Value::Array(items) => !items.is_empty(),
            Value::Object(map) => !map.is_empty(),
            Value::Number(_) => true,
        });
        if !has_existing_error {
            meta.insert("error".into(), Value::String(block_errors.join("\n")));
        }
    }
    if message.role == "assistant" {
        let children: HashSet<&str> = parts
            .iter()
            .filter_map(|part| match part {
                Part::Tool(tool) => tool.subagent_id.as_deref(),
                _ => None,
            })
            .collect();
        if children.len() == 1 {
            message.subagent_id =
                children.into_iter().next().map(str::to_owned);
        }
    }
    message.parts = parts;
    message
}

fn structured_block(row: &Value) -> Value {
    let extra = object(&row["extra_json"]);
    let mut tool = object(&extra["toolCallExtra"]);
    for (source, target) in [
        ("tool_call_id", "id"),
        ("tool_name", "name"),
        ("tool_params", "params"),
        ("tool_response", "response"),
    ] {
        tool[target] = row[source].clone();
    }
    json!({
        "type": row["block_type"],
        "content": row["text_content"],
        "status": row["status"],
        "timestamp": extra
            .get("timestamp")
            .unwrap_or_else(|| &row["updated_at"]),
        "tool_call": tool,
        "image_data": {
            "data": extra["imageData"],
            "mimeType": row["image_mime_type"]
        },
        "action_type": row["action_type"],
        "extra": extra["extra"],
        "raw_extra": extra
    })
}

fn decode_json(value: &Value) -> Value {
    value
        .as_str()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .unwrap_or_else(|| value.clone())
}

fn delegation_child_id(
    output: &Value,
    delegations: &HashMap<String, String>,
) -> Option<String> {
    let delegation = &output["payload"]["value"]["delegation"];
    if let Some(child_id) = delegation["childSessionId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(child_id.to_owned());
    }
    let delegation_id = delegation["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    delegations.get(delegation_id).cloned()
}

fn is_non_inline_uri(raw: &str) -> bool {
    let Some((scheme, _)) = raw.split_once(':') else {
        return false;
    };
    !scheme.is_empty()
        && !scheme.eq_ignore_ascii_case("data")
        && scheme.as_bytes()[0].is_ascii_alphabetic()
        && scheme.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
        })
}

fn inline_data_uri(raw: &str) -> Option<(Option<&str>, &str)> {
    let rest = raw
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("data:"))
        .map(|_| &raw[5..])?;
    let (header, b64) = rest.split_once(";base64,")?;
    let b64 = b64.trim();
    if b64.is_empty() {
        return None;
    }
    let mime = header
        .split(';')
        .next()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    Some((mime, b64))
}

fn value_error_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Object(map) => {
            for key in ["error", "message", "detail", "reason", "code"] {
                if let Some(val) = map.get(key)
                    && let Some(text) = value_error_text(val)
                {
                    return Some(text);
                }
            }
            let remaining: serde_json::Map<String, Value> = map
                .iter()
                .filter(|(k, v)| k.as_str() != "timestamp" && !v.is_null())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            (!remaining.is_empty())
                .then(|| serde_json::to_string(&remaining).unwrap_or_default())
                .filter(|s| !s.is_empty())
        }
        Value::Array(items) if !items.is_empty() => {
            serde_json::to_string(items).ok()
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn error_detail(block: &Value, body: &str) -> String {
    let trimmed = body.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    for candidate in [&block["error"], &block["extra"], &block["raw_extra"]] {
        if let Some(detail) = value_error_text(candidate) {
            return detail;
        }
    }
    "Unknown error".into()
}

fn decode_block(
    block: &Value,
    fallback: i64,
    delegations: &HashMap<String, String>,
    parts: &mut Vec<Part>,
    block_errors: &mut Vec<String>,
) {
    let time = crate::compat::value::integer_or(&block["timestamp"], fallback);
    let body = text(&block["content"]);
    match text(&block["type"]) {
        "tool_call" => {
            let tool = object(&block["tool_call"]);
            let status = match text(&block["status"]) {
                "success" | "granted" => "completed",
                "error" | "denied" => "error",
                "pending" => "pending",
                "loading" => "running",
                _ => "unknown",
            };
            let tool_name = text(&tool["name"]);
            let input = parse_json(&tool["params"]);
            let output = decode_json(&tool["response"]);
            let subagent_id = (tool_name == "deepchat_subagents"
                && input["operation"].as_str() == Some("spawn"))
            .then(|| delegation_child_id(&output, delegations))
            .flatten();
            let mut state = json!({
                "status": status,
                "input": input,
                "output": output
            });
            if status == "error" {
                if !state["output"].is_null() {
                    state["error"] = state["output"].clone();
                } else if !body.is_empty() {
                    state["error"] = body.into();
                }
            }
            if !tool["mcpResult"].is_null() {
                state["mcp_result"] = tool["mcpResult"].clone();
            }
            let mut part =
                Part::tool(tool_name, text(&tool["id"]), state, time);
            if let Part::Tool(ref mut tool_part) = part {
                tool_part.subagent_id = subagent_id;
            }
            parts.push(part);
            return;
        }
        "plan" => {
            parts.push(Part::Plan(PlanPart {
                input: body.into(),
                output: block["extra"].clone(),
                approval_status: text(&block["status"]).into(),
                time_created: time,
            }));
            return;
        }
        "image" => {
            let image = object(&block["image_data"]);
            let raw = name(&image["data"])
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            let mime = name(&image["mimeType"]);
            if let Some(raw) = raw {
                if let Some((data_mime, b64)) = inline_data_uri(&raw) {
                    if let Some(mime) =
                        mime.or_else(|| data_mime.map(str::to_owned))
                    {
                        parts.push(Part::Image(ImagePart {
                            mime_type: Some(mime),
                            data: b64.into(),
                            time_created: time,
                        }));
                    }
                } else if is_non_inline_uri(&raw) {
                    parts.push(Part::text(format!("Attachment: {raw}"), time));
                } else if !raw
                    .get(..5)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
                    && let Some(mime) = mime
                {
                    parts.push(Part::Image(ImagePart {
                        mime_type: Some(mime),
                        data: raw.into(),
                        time_created: time,
                    }));
                }
            }
            if !body.is_empty() {
                parts.push(Part::text(body.into(), time));
            }
            return;
        }
        "error" => {
            let detail = error_detail(block, body);
            let rendered = if detail.starts_with("[Error]") {
                detail.clone()
            } else {
                format!("[Error] {detail}")
            };
            block_errors.push(detail);
            parts.push(Part::text(rendered, time));
            return;
        }
        _ => {}
    }
    if body.is_empty() {
        return;
    }
    parts.push(if block["type"] == "reasoning_content" {
        Part::Reasoning(TextPart {
            text: body.into(),
            time_created: time,
        })
    } else {
        Part::text(body.into(), time)
    });
}
