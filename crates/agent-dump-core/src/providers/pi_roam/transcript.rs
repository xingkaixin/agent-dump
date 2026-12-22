use crate::compat::value::{field, text};
use crate::providers::pi::transcript::{
    apply_pi_usage, parse_codemode_args, pi_content_parts, pi_stats,
};
use crate::providers::sqlite::connection::has_table;
use crate::session::timestamp::Timestamp;
use crate::session::{
    Message, Part, Stats, ToolPart, epoch_seconds, parse_timestamp,
};
use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub(super) const CONVERSATIONS_TABLE: &str = "pi.harness.durable:conversations";
pub(super) const ENTRIES_TABLE: &str = "pi.harness.durable:entries";

const INPUT_ENTRY: &str = "pi.harness.input";
const USER_ENTRY: &str = "pi.user";
const ASSISTANT_ENTRY: &str = "pi.assistant";
const TOOL_RESULT_ENTRY: &str = "pi.tool-result";
const COMPACTION_ENTRY: &str = "pi.compaction";
const RESET_ENTRY: &str = "pi.reset";
const SYSTEM_ENTRY: &str = "pi.system";
const CHAT_ENTRY: &str = "pi.sessions.chat";
const REQUEST_ENTRY: &str = "pi.things.request";
const REPLY_ENTRY: &str = "pi.things.reply";
const CODEMODE_TOOL: &str = "codemode";
const SUBAGENT_TOOL_PREFIX: &str = "pi__subagents__tools__";

// packages/durable/src/harness/compaction.ts wraps compaction summaries for the model.
const SUMMARY_PREFIX: &str = "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";
const SUMMARY_SUFFIX: &str = "\n</summary>";

#[derive(Clone, Debug)]
pub(super) struct ConversationMeta {
    pub id: i64,
    pub parent_conversation_id: Option<i64>,
    pub parent_at: Option<i64>,
    pub owner_conversation_id: i64,
}

#[derive(Clone, Debug, Default)]
pub(super) struct SubagentLinks {
    pub session_id: String,
    pub current_conversation: i64,
    pub conv_to_name: HashMap<String, String>,
    pub name_to_conv: HashMap<String, String>,
}

impl SubagentLinks {
    pub fn child_id(&self, conv_key: &str) -> Option<String> {
        let conv_id = conv_key.trim().parse::<i64>().ok()?;
        (conv_id > 0 && conv_id != self.current_conversation)
            .then(|| format!("{}.{conv_id}", self.session_id))
    }

    pub fn resolve_tool(
        &self,
        tool_name: &str,
        args: &Value,
        subject: Option<&Value>,
        details: Option<&Value>,
    ) -> Option<(String, Option<String>)> {
        let action = tool_name.strip_prefix(SUBAGENT_TOOL_PREFIX)?;
        if !matches!(action, "spawn" | "send" | "answer" | "update" | "stop") {
            return None;
        }
        let arg_name = args
            .get("name")
            .or_else(|| args.get("to"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != "main");
        let conv_key = conversation_field(subject)
            .or_else(|| conversation_field(details))
            .or_else(|| {
                arg_name
                    .and_then(|name| self.name_to_conv.get(name))
                    .map(String::as_str)
            })?;
        let child_id = self.child_id(conv_key)?;
        let nickname = arg_name
            .map(str::to_owned)
            .or_else(|| self.conv_to_name.get(conv_key).cloned())
            .filter(|name| !name.is_empty());
        Some((child_id, nickname))
    }
}

pub(super) struct ParsedTranscript {
    pub messages: Vec<Message>,
    pub stats: Stats,
    pub first_prompt: Option<String>,
    pub first_model: Option<String>,
    pub first_time: Option<i64>,
    pub last_time: Option<i64>,
}

pub(super) fn timestamp_ms(value: &Value) -> Option<i64> {
    if let Some(ms) = value.as_i64() {
        return (ms > 0).then_some(ms);
    }
    if let Some(ms) = value.as_f64().filter(|v| v.is_finite() && *v > 0.0) {
        return epoch_seconds(ms / 1000.0).map(Timestamp::as_millisecond);
    }
    parse_timestamp(value.as_str()?.trim()).map(Timestamp::as_millisecond)
}

pub(super) fn load_conversations(
    connection: &Connection,
) -> crate::Result<HashMap<i64, ConversationMeta>> {
    if !has_table(connection, CONVERSATIONS_TABLE)? {
        return Ok(HashMap::new());
    }
    let sql = format!(
        "SELECT id, owner_conversation_id, record FROM \"{CONVERSATIONS_TABLE}\" ORDER BY id"
    );
    let mut stmt = connection.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut out = HashMap::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let owner_conversation_id: i64 = row.get(1)?;
        let raw: String = row.get(2)?;
        let record: Value =
            crate::compat::json::from_str(&raw).unwrap_or(Value::Null);
        let parent = &record["parent"];
        let parent_conversation_id = parent["conversationId"].as_i64();
        let parent_at = parent["at"].as_i64();
        out.insert(
            id,
            ConversationMeta {
                id,
                parent_conversation_id,
                parent_at,
                owner_conversation_id,
            },
        );
    }
    Ok(out)
}

pub(super) fn load_entries(
    connection: &Connection,
    conversation_id: i64,
    include_ancestors: bool,
    conversations: &HashMap<i64, ConversationMeta>,
) -> crate::Result<Vec<(i64, Value)>> {
    if !has_table(connection, ENTRIES_TABLE)? {
        return Ok(Vec::new());
    }
    let segments = if include_ancestors {
        let mut chain = Vec::new();
        let mut cur = conversation_id;
        let mut upper: Option<i64> = None;
        let mut seen = HashSet::new();
        while seen.insert(cur) {
            chain.push((cur, upper));
            let Some(meta) = conversations.get(&cur) else {
                break;
            };
            let (Some(parent_id), Some(at)) =
                (meta.parent_conversation_id, meta.parent_at)
            else {
                break;
            };
            upper = Some(upper.map_or(at, |prev| prev.min(at)));
            cur = parent_id;
        }
        chain.reverse();
        chain
    } else {
        vec![(conversation_id, None)]
    };

    let sql_all = format!(
        "SELECT id, record FROM \"{ENTRIES_TABLE}\" WHERE conversation_id = ? ORDER BY id ASC"
    );
    let sql_bounded = format!(
        "SELECT id, record FROM \"{ENTRIES_TABLE}\" WHERE conversation_id = ? AND id <= ? ORDER BY id ASC"
    );
    let mut stmt_all = connection.prepare(&sql_all)?;
    let mut stmt_bounded = connection.prepare(&sql_bounded)?;
    let mut entries = Vec::new();

    for (seg_conv, seg_upper) in segments {
        let mut rows = match seg_upper {
            Some(upper) => stmt_bounded.query(params![seg_conv, upper])?,
            None => stmt_all.query(params![seg_conv])?,
        };
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let raw: String = row.get(1)?;
            let record: Value = crate::compat::json::from_str(&raw)?;
            entries.push((id, record));
        }
    }
    Ok(entries)
}

pub(super) fn parse(
    entries: &[(i64, Value)],
    links: &SubagentLinks,
) -> crate::Result<ParsedTranscript> {
    let mut messages: Vec<Message> = Vec::new();
    let mut calls: HashMap<String, (usize, usize)> = HashMap::new();
    let mut first_prompt: Option<String> = None;
    let mut first_time: Option<i64> = None;
    let mut last_time: Option<i64> = None;

    for (entry_id, record) in entries {
        let kind = text(&record["kind"]);
        let time = entry_timestamp(record, kind);
        if time > 0 {
            first_time = Some(first_time.map_or(time, |prev| prev.min(time)));
            last_time = Some(last_time.map_or(time, |prev| prev.max(time)));
        }

        match kind {
            SYSTEM_ENTRY | REQUEST_ENTRY => {}
            INPUT_ENTRY => {
                if let Some(msg) =
                    decode_harness_input(*entry_id, record, time, links)
                {
                    if first_prompt.is_none()
                        && matches!(
                            text(&record["data"]["author"]["kind"]),
                            "person" | "conversation" | ""
                        )
                    {
                        first_prompt = message_title(&msg);
                    }
                    messages.push(msg);
                }
            }
            USER_ENTRY => {
                let Some(source) = first_model_message(record) else {
                    continue;
                };
                let parts = pi_content_parts(&source["content"], time);
                if parts.is_empty() {
                    continue;
                }
                let mut msg =
                    Message::new(entry_id.to_string(), "user", time, parts);
                stamp_entry(&mut msg, *entry_id, kind);
                if first_prompt.is_none() {
                    first_prompt = message_title(&msg);
                }
                messages.push(msg);
            }
            CHAT_ENTRY => {
                let said = field(&record["data"], "said");
                if said.trim().is_empty() {
                    continue;
                }
                let mut msg = Message::new(
                    entry_id.to_string(),
                    "user",
                    time,
                    vec![Part::text(said, time)],
                );
                stamp_entry(&mut msg, *entry_id, kind);
                if first_prompt.is_none() {
                    first_prompt = message_title(&msg);
                }
                messages.push(msg);
            }
            COMPACTION_ENTRY => {
                if let Some(summary) = compaction_text(record) {
                    let mut msg = Message::new(
                        entry_id.to_string(),
                        "compaction",
                        time,
                        vec![Part::text(summary, time)],
                    );
                    stamp_entry(&mut msg, *entry_id, kind);
                    messages.push(msg);
                }
            }
            RESET_ENTRY => {
                if let Some(note) = model_plain_text(record) {
                    let mut msg = Message::new(
                        entry_id.to_string(),
                        "branch_summary",
                        time,
                        vec![Part::text(note, time)],
                    );
                    stamp_entry(&mut msg, *entry_id, kind);
                    messages.push(msg);
                }
            }
            ASSISTANT_ENTRY => {
                if let Some(msg) =
                    decode_assistant(*entry_id, record, time, links)
                {
                    let msg_idx = messages.len();
                    for (part_idx, part) in msg.parts.iter().enumerate() {
                        if let Part::Tool(tool) = part {
                            calls.insert(
                                tool.call_id.clone(),
                                (msg_idx, part_idx),
                            );
                        }
                    }
                    messages.push(msg);
                }
            }
            TOOL_RESULT_ENTRY => {
                apply_tool_result(
                    *entry_id,
                    record,
                    time,
                    links,
                    &mut messages,
                    &mut calls,
                )?;
            }
            _ => {
                if let Some(msg) =
                    decode_other_entry(*entry_id, kind, record, time)
                {
                    if first_prompt.is_none() && msg.role == "user" {
                        first_prompt = message_title(&msg);
                    }
                    messages.push(msg);
                }
            }
        }
    }

    for message in &mut messages {
        if message.role == "assistant" {
            let children: HashSet<&str> = message
                .parts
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
    }

    crate::providers::text::clean_messages(&mut messages);
    let first_model = messages.iter().find_map(|msg| {
        msg.model
            .as_ref()
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
    });
    let stats = pi_stats(&messages)?;

    Ok(ParsedTranscript {
        messages,
        stats,
        first_prompt,
        first_model,
        first_time,
        last_time,
    })
}

fn first_model_message(record: &Value) -> Option<&Value> {
    record["model"]
        .as_array()?
        .first()
        .filter(|v| v.is_object())
}

fn entry_timestamp(record: &Value, kind: &str) -> i64 {
    if kind == CHAT_ENTRY
        && let Some(ms) = timestamp_ms(&record["data"]["sentAt"])
    {
        return ms;
    }
    first_model_message(record)
        .and_then(|msg| timestamp_ms(&msg["timestamp"]))
        .unwrap_or(0)
}

fn stamp_entry(message: &mut Message, entry_id: i64, kind: &str) {
    message.entry_id = Some(entry_id.to_string());
    message.entry_type = Some(Value::String(kind.to_owned()));
}

fn said_parts(content: &Value, data: &Value) -> Value {
    let Some(items) = content.as_array() else {
        return content.clone();
    };
    let start = usize::from(data.get("chat").is_some_and(Value::is_object)) + 1;
    let expansions: usize = data["mentions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|mention| mention["blocks"].as_u64())
        .filter_map(|blocks| usize::try_from(blocks).ok())
        .sum();
    let end = items.len().saturating_sub(expansions);
    if start >= end {
        return Value::Array(Vec::new());
    }
    Value::Array(items[start..end].to_vec())
}

fn decode_harness_input(
    entry_id: i64,
    record: &Value,
    time: i64,
    links: &SubagentLinks,
) -> Option<Message> {
    let source = first_model_message(record)?;
    let data = &record["data"];
    let content = said_parts(&source["content"], data);
    let parts = pi_content_parts(&content, time);
    if parts.is_empty() {
        return None;
    }
    let mut msg = Message::new(entry_id.to_string(), "user", time, parts);
    stamp_entry(&mut msg, entry_id, INPUT_ENTRY);

    let author = &data["author"];
    if author.is_object() {
        let author_kind = text(&author["kind"]);
        if author_kind == "subagent" {
            let conv_key = text(&author["conversation"]).trim();
            msg.subagent_id = links.child_id(conv_key);
            let name = text(&author["name"]).trim();
            if !name.is_empty() {
                msg.nickname = Some(name.to_owned());
            }
        }
        if author_kind != "person" && !author_kind.is_empty() {
            let mut meta = Map::new();
            meta.insert("author".into(), author.clone());
            msg.metadata = Some(meta);
        }
    }
    Some(msg)
}

fn decode_assistant(
    entry_id: i64,
    record: &Value,
    time: i64,
    links: &SubagentLinks,
) -> Option<Message> {
    let source = first_model_message(record)?;
    let mut parts = pi_content_parts(&source["content"], time);
    for part in &mut parts {
        if let Part::Tool(tool) = part
            && let Some(args) = tool.state.get("arguments")
            && let Some((child_id, nickname)) =
                links.resolve_tool(&tool.tool, args, None, None)
        {
            tool.subagent_id = Some(child_id);
            if tool.nickname.is_none() {
                tool.nickname = nickname;
            }
        }
    }

    let stop_error = source["stopReason"] == "error";
    let error_message = stop_error
        .then(|| {
            source
                .get("errorMessage")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .flatten();
    if let Some(error_text) = error_message {
        parts.push(Part::text(error_text.to_owned(), time));
    }

    let has_usage = source["usage"].is_object();
    if parts.is_empty() && !has_usage {
        return None;
    }
    let tool_only = !parts.is_empty()
        && parts.iter().all(|part| matches!(part, Part::Tool(_)));
    let mut msg = Message::new(entry_id.to_string(), "assistant", time, parts);
    stamp_entry(&mut msg, entry_id, ASSISTANT_ENTRY);
    msg.agent = Some("pi-roam".into());
    msg.mode = tool_only.then(|| "tool".into());
    msg.model = source["model"].is_string().then(|| source["model"].clone());
    msg.provider = source["provider"].as_str().map(str::to_owned);
    if stop_error {
        let mut metadata = Map::new();
        metadata.insert("stopReason".into(), Value::String("error".into()));
        metadata.insert(
            "error".into(),
            error_message.map_or(Value::Bool(true), |text| {
                Value::String(text.to_owned())
            }),
        );
        msg.metadata = Some(metadata);
    }
    if has_usage {
        apply_pi_usage(&mut msg, &source["usage"]);
    }
    Some(msg)
}

fn apply_tool_result(
    entry_id: i64,
    record: &Value,
    time: i64,
    links: &SubagentLinks,
    messages: &mut Vec<Message>,
    calls: &mut HashMap<String, (usize, usize)>,
) -> crate::Result<()> {
    let Some(source) = first_model_message(record) else {
        return Ok(());
    };
    let tool_name = {
        let raw = text(&source["toolName"]).trim();
        if raw.is_empty() { "tool" } else { raw }
    };
    let call_id = {
        let raw = text(&source["toolCallId"]).trim();
        if raw.is_empty() {
            entry_id.to_string()
        } else {
            raw.to_owned()
        }
    };

    let diagnostics = record["data"]["diagnostics"].as_array();
    let has_diagnostics = diagnostics.is_some_and(|items| !items.is_empty());
    // Durable appends rendered diagnostics as the last content item of pi.tool-result.
    let raw_content = &source["content"];
    let sliced_content;
    let effective_content = if has_diagnostics
        && let Some(items) = raw_content.as_array()
        && !items.is_empty()
    {
        sliced_content = Value::Array(items[..items.len() - 1].to_vec());
        &sliced_content
    } else {
        raw_content
    };
    let output_parts = pi_content_parts(effective_content, time);
    let output_empty = output_parts.is_empty();
    let output = serde_json::to_value(output_parts)?;

    let last_diag_code = diagnostics
        .and_then(|items| items.last())
        .and_then(|item| item["code"].as_str());
    let (status_str, is_error) = match last_diag_code {
        Some("interrupted") => ("error", true),
        Some("aborted" | "abandoned") => ("unknown", false),
        _ if source["isError"] == true => ("error", true),
        _ => ("completed", false),
    };

    let error_value = if is_error {
        let diag_error = diagnostics.and_then(|items| {
            let joined = items
                .iter()
                .filter(|item| item["severity"] == "error")
                .filter_map(|item| item["message"].as_str())
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            (!joined.is_empty()).then_some(Value::String(joined))
        });
        source
            .get("error")
            .or_else(|| source.get("errorMessage"))
            .or_else(|| {
                output_empty
                    .then(|| source["details"].get("error"))
                    .flatten()
            })
            .filter(|value| {
                !value.is_null()
                    && value.as_str().is_none_or(|text| !text.trim().is_empty())
            })
            .cloned()
            .or(diag_error)
    } else {
        None
    };

    if let Some((msg_idx, part_idx)) = calls.remove(&call_id)
        && let Some(Part::Tool(call)) =
            messages[msg_idx].parts.get_mut(part_idx)
    {
        let parent_tool = call.tool.clone();
        call.state.insert("output".into(), output);
        call.state
            .insert("status".into(), Value::String(status_str.into()));
        if let Some(error) = error_value {
            call.state.insert("error".into(), error);
        }
        if let Some(details) =
            source.get("details").filter(|value| !value.is_null())
        {
            call.state.insert("metadata".into(), details.clone());
        }
        if let Some(args) = call.state.get("arguments")
            && let Some((child_id, nickname)) = links.resolve_tool(
                &call.tool,
                args,
                None,
                source.get("details"),
            )
        {
            call.subagent_id = Some(child_id);
            if call.nickname.is_none() {
                call.nickname = nickname;
            }
        }
        let expanded =
            expand_codemode_calls(source, &parent_tool, &call_id, time, links);
        if !expanded.is_empty() {
            let added = expanded.len();
            let insert_at = part_idx + 1;
            messages[msg_idx]
                .parts
                .splice(insert_at..insert_at, expanded);
            for (other_msg, other_part) in calls.values_mut() {
                if *other_msg == msg_idx && *other_part > part_idx {
                    *other_part += added;
                }
            }
        }
        return Ok(());
    }

    let mut part =
        make_tool(tool_name.to_owned(), call_id, json!({}), output, time);
    part.state
        .insert("status".into(), Value::String(status_str.into()));
    if let Some(error) = error_value {
        part.state.insert("error".into(), error);
    }
    if let Some(details) =
        source.get("details").filter(|value| !value.is_null())
    {
        part.state.insert("metadata".into(), details.clone());
    }
    if let Some((child_id, nickname)) =
        links.resolve_tool(tool_name, &Value::Null, None, source.get("details"))
    {
        part.subagent_id = Some(child_id);
        part.nickname = nickname;
    }
    let mut msg = Message::new(
        entry_id.to_string(),
        "tool",
        time,
        vec![Part::Tool(part)],
    );
    stamp_entry(&mut msg, entry_id, TOOL_RESULT_ENTRY);
    msg.mode = Some("tool".into());
    messages.push(msg);
    Ok(())
}

fn expand_codemode_calls(
    source: &Value,
    parent_tool: &str,
    parent_call_id: &str,
    time: i64,
    links: &SubagentLinks,
) -> Vec<Part> {
    let is_codemode = parent_tool.eq_ignore_ascii_case(CODEMODE_TOOL)
        || source["toolName"].as_str().is_some_and(|name| {
            name.trim().eq_ignore_ascii_case(CODEMODE_TOOL)
        });
    if !is_codemode {
        return Vec::new();
    }
    let Some(detail_calls) = source["details"]["calls"].as_array() else {
        return Vec::new();
    };
    let mut parts = Vec::with_capacity(detail_calls.len());
    for (idx, detail) in detail_calls.iter().enumerate() {
        let name = text(&detail["name"]).trim();
        if name.is_empty() {
            continue;
        }
        let call_id = match detail.get("id") {
            Some(Value::String(id)) if !id.trim().is_empty() => {
                id.trim().to_owned()
            }
            Some(Value::Number(id)) => {
                if parent_call_id.is_empty() {
                    format!("c{id}")
                } else {
                    format!("{parent_call_id}/c{id}")
                }
            }
            _ => {
                if parent_call_id.is_empty() {
                    format!("codemode/{}", idx + 1)
                } else {
                    format!("{parent_call_id}/{}", idx + 1)
                }
            }
        };
        let arguments = match detail.get("args") {
            Some(Value::String(raw)) => parse_codemode_args(raw),
            Some(other) if !other.is_null() => other.clone(),
            _ => json!({}),
        };
        let error = detail
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| Value::String(text.to_owned()));
        let state_status = match detail.get("status").and_then(Value::as_str) {
            Some("ok" | "completed") => "completed",
            Some("error" | "failed") => "error",
            Some("cancelled" | "running" | "unfinished" | "unknown") => {
                "unknown"
            }
            _ if error.is_some() => "error",
            _ => "completed",
        };
        let mut metadata = Map::new();
        for key in ["durationMs", "subject"] {
            if let Some(value) = detail.get(key).filter(|v| !v.is_null()) {
                metadata.insert(key.into(), value.clone());
            }
        }
        let mut part = make_tool(
            name.to_owned(),
            call_id,
            arguments.clone(),
            Value::Null,
            time,
        );
        part.state.insert("status".into(), state_status.into());
        if let Some(error) = error {
            part.state.insert("error".into(), error);
        }
        if !metadata.is_empty() {
            part.state
                .insert("metadata".into(), Value::Object(metadata));
        }
        if let Some((child_id, nickname)) =
            links.resolve_tool(name, &arguments, detail.get("subject"), None)
        {
            part.subagent_id = Some(child_id);
            part.nickname = nickname;
        }
        parts.push(Part::Tool(part));
    }
    parts
}

fn decode_other_entry(
    entry_id: i64,
    kind: &str,
    record: &Value,
    time: i64,
) -> Option<Message> {
    let data = &record["data"];
    if data["harness"] == "drawn" {
        let source = first_model_message(record)?;
        let content = match source["content"].as_array() {
            Some(items) if items.len() > 1 => Value::Array(items[1..].to_vec()),
            _ => source["content"].clone(),
        };
        let parts = pi_content_parts(&content, time);
        if parts.is_empty() {
            return None;
        }
        let role = if text(&data["author"]["kind"]) == "person" {
            "user"
        } else {
            "custom"
        };
        let mut msg = Message::new(entry_id.to_string(), role, time, parts);
        stamp_entry(&mut msg, entry_id, kind);
        return Some(msg);
    }
    if kind == REPLY_ENTRY
        && let Some(answer) = data["answer"]["text"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
    {
        let mut msg = Message::new(
            entry_id.to_string(),
            "custom",
            time,
            vec![Part::text(answer.to_owned(), time)],
        );
        stamp_entry(&mut msg, entry_id, kind);
        return Some(msg);
    }
    let source = first_model_message(record)?;
    let parts = pi_content_parts(&source["content"], time);
    if parts.is_empty() {
        return None;
    }
    let mut msg = Message::new(entry_id.to_string(), "custom", time, parts);
    stamp_entry(&mut msg, entry_id, kind);
    Some(msg)
}

fn compaction_text(record: &Value) -> Option<String> {
    let raw = model_plain_text(record)?;
    let unwrapped = raw
        .strip_prefix(SUMMARY_PREFIX)
        .and_then(|rest| rest.strip_suffix(SUMMARY_SUFFIX))
        .unwrap_or(&raw)
        .trim();
    (!unwrapped.is_empty()).then(|| unwrapped.to_owned())
}

fn model_plain_text(record: &Value) -> Option<String> {
    let source = first_model_message(record)?;
    let text = match &source["content"] {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter(|item| item["type"] == "text")
            .filter_map(|item| item["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => return None,
    };
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn conversation_field(value: Option<&Value>) -> Option<&str> {
    value?
        .get("conversation")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn message_title(message: &Message) -> Option<String> {
    message.parts.iter().find_map(|part| match part {
        Part::Text(part) => super::normalize_line(&part.text),
        _ => None,
    })
}

fn make_tool(
    name: String,
    call_id: String,
    arguments: Value,
    output: Value,
    time: i64,
) -> Box<ToolPart> {
    let arguments = if arguments.is_null() {
        json!({})
    } else {
        arguments
    };
    Box::new(ToolPart {
        subagent_type: None,
        tool: name.clone(),
        call_id,
        title: name,
        state: Map::from_iter([
            ("arguments".into(), arguments),
            ("output".into(), output),
        ]),
        time_created: time,
        nickname: None,
        subagent_id: None,
    })
}
