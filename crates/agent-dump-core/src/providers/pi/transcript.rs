use crate::compat::value::{add_integer, field, integer_number, text, truthy};
use crate::providers::contract::RecoverableDiagnostic;
use crate::providers::pi::{Kind, Titles, datetime};
use crate::session::{
    ImagePart, Message, Part, Session, SessionData, Stats, TextPart, ToolPart,
};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

struct PrunedUsage {
    input: serde_json::Number,
    output: serde_json::Number,
    cache_read: u64,
    cache_write: u64,
    total: serde_json::Number,
    cost: Option<f64>,
}

impl PrunedUsage {
    fn new() -> Self {
        Self {
            input: 0.into(),
            output: 0.into(),
            cache_read: 0,
            cache_write: 0,
            total: 0.into(),
            cost: None,
        }
    }

    fn record(&mut self, raw_usage: &Value) {
        let parsed = parse_usage(raw_usage, Kind::Pi);
        add_integer(&mut self.input, &Value::Number(parsed.input));
        add_integer(&mut self.output, &Value::Number(parsed.visible_output));
        add_integer(&mut self.output, &Value::Number(parsed.reasoning));
        self.cache_read = self
            .cache_read
            .saturating_add(parsed.cache_read.as_u64().unwrap_or(0));
        self.cache_write = self
            .cache_write
            .saturating_add(parsed.cache_write.as_u64().unwrap_or(0));
        add_integer(&mut self.total, &Value::Number(parsed.total));
        if let Some(cost) = parsed.cost {
            *self.cost.get_or_insert(0.0) += cost;
        }
    }
}

pub struct Transcript {
    pub header: Option<Value>,
    pub title: Option<String>,
    pub messages: Vec<Message>,
    pruned_usage: PrunedUsage,
}

pub(super) fn leading_session_header(
    records: &[Value],
    kind: Kind,
) -> Option<&Value> {
    let record = if kind.is_pi() {
        records.first()?
    } else {
        records.iter().find(|record| {
            !(record.is_object() && text(&record["type"]) == "title")
        })?
    };
    (record.is_object() && text(&record["type"]) == "session").then_some(record)
}

impl Transcript {
    pub fn new(
        records: Vec<Value>,
        kind: Kind,
        mut failed: impl FnMut(crate::Error) -> crate::Result<()>,
    ) -> crate::Result<Self> {
        let mut header = None;
        let mut titles = Titles::default();
        let mut entries = Vec::new();
        let mut seen_non_title = false;
        for (sequence, record) in (1_usize..).zip(records) {
            if !record.is_object() {
                seen_non_title = true;
                continue;
            }
            match text(&record["type"]) {
                "session" => {
                    if header.is_none() && !seen_non_title {
                        header = Some(record);
                    }
                    seen_non_title = true;
                }
                "title" => {
                    if kind.is_pi() {
                        seen_non_title = true;
                    }
                    titles.add(&record);
                }
                _ => {
                    seen_non_title = true;
                    entries.push((sequence, record));
                }
            }
        }
        if header.is_none() {
            return Ok(Self {
                header: None,
                title: None,
                messages: Vec::new(),
                pruned_usage: PrunedUsage::new(),
            });
        }
        let branch = active_branch(entries);
        let context_edits = if kind.is_pi() {
            context_edits_from_records(branch.iter().map(|(_, record)| record))
        } else {
            HashMap::new()
        };
        let mut messages = Vec::new();
        let mut calls = HashMap::new();
        let mut pruned_calls = HashSet::new();
        let mut pruned_usage = PrunedUsage::new();
        for (sequence, record) in branch {
            let replacement =
                entry_id(&record).and_then(|id| context_edits.get(id));
            if replacement.is_some_and(Value::is_null) {
                if record["type"] == "message"
                    && record["message"]["role"] == "assistant"
                {
                    pruned_calls
                        .extend(tool_call_ids(&record["message"]["content"]));
                    if record["message"]["usage"].is_object() {
                        pruned_usage.record(&record["message"]["usage"]);
                    }
                }
                continue;
            }
            if replacement.is_some()
                && record["type"] == "message"
                && record["message"]["role"] == "assistant"
            {
                let effective = effective_content(
                    &record["message"]["content"],
                    replacement,
                );
                let surviving: HashSet<String> =
                    tool_call_ids(effective).into_iter().collect();
                for call_id in tool_call_ids(&record["message"]["content"]) {
                    if !surviving.contains(&call_id) {
                        pruned_calls.insert(call_id);
                    }
                }
            }
            titles.add_with_replacement(&record, replacement);
            if let Err(error) = append(
                &mut messages,
                &mut calls,
                &pruned_calls,
                &mut pruned_usage,
                &record,
                replacement,
                sequence,
                kind,
            ) {
                failed(error)?;
            }
        }
        crate::providers::text::clean_messages(&mut messages);
        let title = titles.resolve(header.as_ref().unwrap_or(&Value::Null));
        Ok(Self {
            header,
            title,
            messages,
            pruned_usage,
        })
    }
}

pub fn read(
    session: &Session,
    kind: Kind,
    diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
) -> crate::Result<SessionData> {
    let mut records = Vec::new();
    crate::providers::jsonl::scan(
        &session.source_path,
        diagnostics,
        |record, _| {
            records.push(record);
            Ok(())
        },
    )?;
    let transcript = Transcript::new(records, kind, |error| {
        diagnostics(RecoverableDiagnostic::PiRecordConvertFailed {
            provider: kind.display_name(),
            error: error.to_string(),
        })
    })?;
    let header = transcript.header.unwrap_or_default();
    let mut directory = session.source_metadata["cwd"].clone();
    if !truthy(&directory) {
        directory = header.get("cwd").cloned().unwrap_or_else(|| "".into());
    }
    let mut version = session.version.clone();
    if !truthy(&version) {
        version = header["version"].clone();
    }
    let stats = stats(&transcript.messages, &transcript.pruned_usage)?;
    let mut data = session.payload(transcript.messages, stats);
    data.title = transcript.title.unwrap_or_else(|| session.title.clone());
    data.directory = directory;
    data.version = version;
    Ok(data)
}

pub(super) fn entry_id(entry: &Value) -> Option<&str> {
    entry["id"].as_str().filter(|id| !id.is_empty())
}

pub(super) fn effective_content<'a>(
    original: &'a Value,
    replacement: Option<&'a Value>,
) -> &'a Value {
    match replacement {
        Some(value) if !value.is_null() => {
            value.get("content").unwrap_or(value)
        }
        _ => original,
    }
}

pub(super) fn usage_is_positive(raw: &Value) -> bool {
    if !raw.is_object() {
        return false;
    }
    let mut message = Message::new(
        String::new(),
        "assistant",
        0,
        vec![Part::text(String::new(), 0)],
    );
    usage(&mut message, raw, Kind::Pi);
    let mut messages = vec![message];
    crate::providers::text::clean_messages(&mut messages);
    !messages.is_empty()
}

pub(super) fn replacement_survives(
    replacement: &Value,
    has_usage: bool,
) -> bool {
    let content = effective_content(&Value::Null, Some(replacement));
    let parts = content_parts(content, 0);
    if parts.is_empty() {
        return false;
    }
    if has_usage {
        return true;
    }
    let mut messages = vec![Message::new(String::new(), "assistant", 0, parts)];
    crate::providers::text::clean_messages(&mut messages);
    !messages.is_empty()
}

pub(super) fn context_edits_from_records<'a>(
    records: impl IntoIterator<Item = &'a Value>,
) -> HashMap<String, Value> {
    let mut edits = HashMap::new();
    for record in records {
        if record["type"] == "context_edit"
            && let Some(target) = record["targetId"]
                .as_str()
                .map(str::trim)
                .filter(|target| !target.is_empty())
            && let Some(replacement) = record.get("replacement")
        {
            edits.insert(target.to_owned(), replacement.clone());
        }
    }
    edits
}

fn tool_call_ids(content: &Value) -> Vec<String> {
    let Some(items) = content.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|item| item["type"] == "toolCall")
        .filter_map(|item| {
            let id = field(item, "id").trim().to_owned();
            (!id.is_empty()).then_some(id)
        })
        .collect()
}

/// Walks `parentId` links back from the last identified entry. Legacy
/// files without entry ids keep every entry in file order.
fn active_branch(mut entries: Vec<(usize, Value)>) -> Vec<(usize, Value)> {
    let Some(leaf) = entries
        .iter()
        .rposition(|(_, entry)| entry_id(entry).is_some())
    else {
        return entries;
    };
    let branch = {
        let index: HashMap<&str, usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(position, (_, entry))| {
                Some((entry_id(entry)?, position))
            })
            .collect();
        let mut branch = vec![leaf];
        let mut seen = HashSet::from([leaf]);
        while let Some(&parent) = branch
            .last()
            .and_then(|current| entries[*current].1["parentId"].as_str())
            .and_then(|parent| index.get(parent))
        {
            if !seen.insert(parent) {
                break;
            }
            branch.push(parent);
        }
        branch
    };
    branch
        .into_iter()
        .rev()
        .map(|position| std::mem::take(&mut entries[position]))
        .collect()
}

#[allow(
    clippy::too_many_arguments,
    reason = "Tracks per-branch tool call merging and pruned state in one pass"
)]
fn append(
    messages: &mut Vec<Message>,
    calls: &mut HashMap<String, (usize, usize)>,
    pruned_calls: &HashSet<String>,
    pruned_usage: &mut PrunedUsage,
    record: &Value,
    replacement: Option<&Value>,
    sequence: usize,
    kind: Kind,
) -> crate::Result<()> {
    let is_tool_result = record["type"] == "message"
        && field(&record["message"], "role").trim() == "toolResult";
    if kind.is_pi()
        && is_tool_result
        && let Some(call_id) = record["message"]["toolCallId"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        && pruned_calls.contains(call_id)
    {
        return Ok(());
    }
    let Some(message) = convert(record, replacement, sequence, kind)? else {
        if kind.is_pi()
            && record["type"] == "message"
            && record["message"]["role"] == "assistant"
            && record["message"]["usage"].is_object()
        {
            pruned_usage.record(&record["message"]["usage"]);
        }
        return Ok(());
    };
    if is_tool_result
        && let [Part::Tool(result)] = message.parts.as_slice()
        && let Some((index, position)) = calls.remove(&result.call_id)
        && let Some(Part::Tool(call)) = messages[index].parts.get_mut(position)
    {
        let parent_tool = call.tool.clone();
        for (key, value) in &result.state {
            if key != "arguments" {
                call.state.insert(key.clone(), value.clone());
            }
        }
        if kind.is_pi() {
            let expanded = codemode_nested_parts(
                &record["message"],
                &parent_tool,
                &result.call_id,
                result.time_created,
            );
            if !expanded.is_empty() {
                let added = expanded.len();
                let insert_at = position + 1;
                messages[index].parts.splice(insert_at..insert_at, expanded);
                // Keep later sibling toolCall indices aligned after splicing.
                for (msg_idx, part_idx) in calls.values_mut() {
                    if *msg_idx == index && *part_idx > position {
                        *part_idx += added;
                    }
                }
            }
        }
        return Ok(());
    }
    if message.role != "tool" {
        for (position, part) in message.parts.iter().enumerate() {
            if let Part::Tool(tool) = part {
                calls.insert(tool.call_id.clone(), (messages.len(), position));
            }
        }
    }
    messages.push(message);
    Ok(())
}

pub fn pi_stats(messages: &[Message]) -> crate::Result<Stats> {
    stats(messages, &PrunedUsage::new())
}

pub fn apply_pi_usage(message: &mut Message, raw_usage: &Value) {
    usage(message, raw_usage, Kind::Pi);
}

fn stats(messages: &[Message], pruned: &PrunedUsage) -> crate::Result<Stats> {
    let mut stats = Stats {
        message_count: messages.len(),
        ..Stats::default()
    };
    let mut total_tokens = serde_json::Number::from(0);
    let mut total_cost = None;
    let mut cache_read = pruned.cache_read;
    let mut cache_write = pruned.cache_write;
    for message in messages {
        let tokens = |key| message.tokens.get(key).unwrap_or(&Value::Null);
        stats.add_tokens(tokens("input"), tokens("output"))?;
        add_integer(&mut stats.total_output_tokens, tokens("reasoning"));
        add_integer(&mut total_tokens, tokens("total"));
        if let Some(cache) = message.tokens.get("cache") {
            cache_read =
                cache_read.saturating_add(cache["read"].as_u64().unwrap_or(0));
            cache_write = cache_write
                .saturating_add(cache["write"].as_u64().unwrap_or(0));
        }
        if message.cost.is_f64() {
            *total_cost.get_or_insert(0.0) +=
                message.cost.as_f64().unwrap_or_default();
        }
    }
    add_integer(
        &mut stats.total_input_tokens,
        &Value::Number(pruned.input.clone()),
    );
    add_integer(
        &mut stats.total_output_tokens,
        &Value::Number(pruned.output.clone()),
    );
    add_integer(&mut total_tokens, &Value::Number(pruned.total.clone()));
    if let Some(cost) = pruned.cost {
        *total_cost.get_or_insert(0.0) += cost;
    }
    stats.total_tokens = Some(total_tokens);
    stats.total_cache_read_tokens = cache_read;
    stats.total_cache_write_tokens = cache_write;
    if let Some(cost) = total_cost {
        stats.total_cost = crate::compat::json::float(cost);
        stats.has_recorded_cost = true;
    }
    Ok(stats)
}

struct ParsedUsage {
    input: serde_json::Number,
    visible_output: serde_json::Number,
    reasoning: serde_json::Number,
    cache_read: serde_json::Number,
    cache_write: serde_json::Number,
    total: serde_json::Number,
    cost: Option<f64>,
}

fn non_negative(number: serde_json::Number) -> serde_json::Number {
    if number.as_i64().is_some_and(|value| value < 0)
        || number.to_string().starts_with('-')
    {
        0.into()
    } else {
        number
    }
}

fn is_positive_number(number: &serde_json::Number) -> bool {
    if let Some(value) = number.as_i64() {
        return value > 0;
    }
    let text = number.to_string();
    !text.starts_with('-') && text != "0"
}

fn saturating_sub_number(
    left: &serde_json::Number,
    right: &serde_json::Number,
) -> serde_json::Number {
    if let Some((l, r)) = left.as_i64().zip(right.as_i64()) {
        return l.saturating_sub(r).max(0).into();
    }
    let left: num_bigint::BigInt = left.to_string().parse().unwrap_or_default();
    let right: num_bigint::BigInt =
        right.to_string().parse().unwrap_or_default();
    let diff = left - right;
    if diff <= num_bigint::BigInt::ZERO {
        0.into()
    } else {
        diff.to_string().parse().unwrap_or_else(|_| 0.into())
    }
}

fn parse_cost_number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| {
            value
                .as_str()
                .and_then(|text| text.trim().parse::<f64>().ok())
        })
        .filter(|cost| cost.is_finite())
}

fn parse_usage(usage: &Value, kind: Kind) -> ParsedUsage {
    let mut input = integer_number(&usage["input"]);
    add_integer(&mut input, &usage["cacheRead"]);
    add_integer(&mut input, &usage["cacheWrite"]);
    let (input, visible_output, reasoning, cache_read, cache_write, total) =
        if kind.is_pi() {
            // Pi can record negative uncached input when cacheRead exceeds
            // prompt tokens; clamp after combining so total input matches.
            let input = non_negative(input);
            let raw_output = non_negative(integer_number(&usage["output"]));
            let reasoning = non_negative(integer_number(&usage["reasoning"]));
            // Pi's usage.output already includes usage.reasoning; split them
            // on message.tokens while stats sums output + reasoning.
            let visible_output = saturating_sub_number(&raw_output, &reasoning);
            let cache_read = non_negative(integer_number(&usage["cacheRead"]));
            let cache_write =
                non_negative(integer_number(&usage["cacheWrite"]));
            let total = if usage
                .get("totalTokens")
                .is_some_and(|v| !v.is_null())
            {
                non_negative(integer_number(&usage["totalTokens"]))
            } else {
                let mut sum = input.clone();
                add_integer(&mut sum, &Value::Number(visible_output.clone()));
                add_integer(&mut sum, &Value::Number(reasoning.clone()));
                sum
            };
            (
                input,
                visible_output,
                reasoning,
                cache_read,
                cache_write,
                total,
            )
        } else {
            (
                input,
                integer_number(&usage["output"]),
                0.into(),
                integer_number(&usage["cacheRead"]),
                integer_number(&usage["cacheWrite"]),
                integer_number(&usage["totalTokens"]),
            )
        };
    let cost = usage["cost"].as_object().and_then(|cost_obj| {
        match cost_obj.get("totalFromProvider") {
            Some(Value::Bool(false)) => None,
            Some(Value::Bool(true)) => cost_obj
                .get("total")
                .and_then(parse_cost_number)
                .filter(|cost| *cost >= 0.0)
                .map(|cost| if cost == 0.0 { 0.0 } else { cost }),
            _ => {
                let parsed = cost_obj
                    .get("total")
                    .and_then(parse_cost_number)
                    .unwrap_or(0.0);
                Some(if kind.is_pi() {
                    parsed.max(0.0)
                } else {
                    parsed
                })
            }
        }
    });
    ParsedUsage {
        input,
        visible_output,
        reasoning,
        cache_read,
        cache_write,
        total,
        cost,
    }
}

fn usage(message: &mut Message, raw_usage: &Value, kind: Kind) {
    let parsed = parse_usage(raw_usage, kind);
    let mut tokens = Map::from_iter([
        ("input".into(), parsed.input.into()),
        ("output".into(), parsed.visible_output.into()),
        (
            "cache".into(),
            json!({
                "read": parsed.cache_read,
                "write": parsed.cache_write,
            }),
        ),
        ("total".into(), parsed.total.into()),
    ]);
    if is_positive_number(&parsed.reasoning) {
        tokens.insert("reasoning".into(), parsed.reasoning.into());
    }
    message.tokens = tokens;
    if let Some(cost) = parsed.cost {
        message.cost = crate::compat::json::float(cost);
    }
}

fn timestamp_ms(value: &Value) -> crate::Result<Option<i64>> {
    if let Some(text) = value.as_str()
        && let Ok(pieces) =
            jiff::fmt::temporal::DateTimeParser::new().parse_pieces(text.trim())
    {
        if pieces.date().year() < 1 {
            return Ok(None);
        }
        if let Some(offset) = pieces.to_numeric_offset() {
            let local = pieces
                .date()
                .to_datetime(pieces.time().unwrap_or(jiff::civil::Time::MIN));
            // Python's astimezone rejects UTC dates outside years 1..=9999.
            if local
                .checked_sub(jiff::SignedDuration::from_secs(i64::from(
                    offset.seconds(),
                )))
                .map_or(true, |utc| utc.year() < 1)
            {
                return Err("date value out of range".into());
            }
        }
    }
    Ok(datetime(value)
        .map(crate::session::timestamp::Timestamp::as_millisecond))
}

fn convert(
    record: &Value,
    replacement: Option<&Value>,
    sequence: usize,
    kind: Kind,
) -> crate::Result<Option<Message>> {
    let raw_id = field(record, "id").trim().to_owned();
    let id = if raw_id.is_empty() {
        format!("{}-{sequence}", kind.agent())
    } else {
        raw_id.clone()
    };
    let timestamp = timestamp_ms(&record["timestamp"])?.unwrap_or(0);
    let message = match text(&record["type"]) {
        "message" if record["message"].is_object() => {
            agent_message(&record["message"], replacement, id, timestamp, kind)?
        }
        "compaction" | "branch_summary" => {
            let summary = field(record, "summary").trim().to_owned();
            (!summary.is_empty()).then(|| {
                Message::new(
                    id,
                    text(&record["type"]),
                    timestamp,
                    vec![Part::text(summary, timestamp)],
                )
            })
        }
        "custom_message" if record["display"] == true => {
            let parts = content_parts(
                effective_content(&record["content"], replacement),
                timestamp,
            );
            (!parts.is_empty())
                .then(|| Message::new(id, "custom", timestamp, parts))
        }
        _ => None,
    };
    Ok(message.map(|mut message| {
        message.entry_type = Some(record["type"].clone());
        message.entry_id = (!raw_id.is_empty()).then_some(raw_id);
        if record["parentId"].is_null() || record["parentId"].is_string() {
            message.parent_id = Some(record["parentId"].clone());
        }
        message
    }))
}

fn agent_message(
    source: &Value,
    replacement: Option<&Value>,
    id: String,
    entry_time: i64,
    kind: Kind,
) -> crate::Result<Option<Message>> {
    let role = field(source, "role");
    let role = role.trim();
    let time = timestamp_ms(&source["timestamp"])?
        .filter(|time| *time != 0)
        .unwrap_or(entry_time);
    if role == "bashExecution" {
        let command = field(source, "command").trim().to_owned();
        let output = field(source, "output");
        if command.is_empty() && output.trim().is_empty() {
            return Ok(None);
        }
        let output = if output.trim().is_empty() {
            Vec::new()
        } else {
            vec![Part::text(output, time)]
        };
        let exit_code = &source["exitCode"];
        let failed = source["cancelled"] == true
            || !(exit_code.is_null() || exit_code.as_f64() == Some(0.0));
        let metadata = ["exitCode", "cancelled", "truncated", "fullOutputPath"]
            .into_iter()
            .filter_map(|key| Some((key.to_owned(), source.get(key)?.clone())))
            .collect();
        let mut part = tool(
            "bash".into(),
            id.clone(),
            json!({"command": command}),
            serde_json::to_value(output)?,
            time,
        );
        part.state.insert("status".into(), status(failed));
        part.state
            .insert("metadata".into(), Value::Object(metadata));
        let mut message =
            Message::new(id, "tool", time, vec![Part::Tool(part)]);
        message.mode = Some("tool".into());
        return Ok(Some(message));
    }
    if role == "toolResult" {
        let name = source
            .get("toolName")
            .map_or_else(|| "tool".into(), crate::compat::value::string);
        let name = if name.trim().is_empty() {
            "tool"
        } else {
            name.trim()
        };
        let call_id = field(source, "toolCallId");
        let call_id = if call_id.trim().is_empty() {
            id.clone()
        } else {
            call_id.trim().into()
        };
        let result_content = effective_content(&source["content"], replacement);
        let output_parts = content_parts(result_content, time);
        let output_empty = output_parts.is_empty();
        let output = serde_json::to_value(output_parts)?;
        let is_error = source["isError"] == true;
        let mut part = tool(name.into(), call_id, json!({}), output, time);
        part.state.insert("status".into(), status(is_error));
        if kind.is_pi()
            && is_error
            && let Some(error) = source
                .get("error")
                .or_else(|| source.get("errorMessage"))
                .or_else(|| {
                    output_empty
                        .then(|| source["details"].get("error"))
                        .flatten()
                })
                .filter(|value| {
                    !value.is_null()
                        && value
                            .as_str()
                            .is_none_or(|text| !text.trim().is_empty())
                })
        {
            part.state.insert("error".into(), error.clone());
        }
        if let Some(details) =
            source.get("details").filter(|details| !details.is_null())
        {
            part.state.insert("metadata".into(), details.clone());
        }
        let mut message =
            Message::new(id, "tool", time, vec![Part::Tool(part)]);
        message.mode = Some("tool".into());
        return Ok(Some(message));
    }
    if role == "custom" && source["display"] != true {
        return Ok(None);
    }
    let (role, mut parts) = match role {
        "branchSummary" | "compactionSummary" => {
            let summary = field(source, "summary").trim().to_owned();
            let parts = if summary.is_empty() {
                Vec::new()
            } else {
                vec![Part::text(summary, time)]
            };
            (
                if role == "branchSummary" {
                    "branch_summary"
                } else {
                    "compaction"
                },
                parts,
            )
        }
        _ => (
            role,
            content_parts(
                effective_content(&source["content"], replacement),
                time,
            ),
        ),
    };
    let unpruned_stop_error = kind.is_pi()
        && role == "assistant"
        && replacement.is_none()
        && source["stopReason"] == "error";
    let error_message = unpruned_stop_error
        .then(|| {
            source
                .get("errorMessage")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
        })
        .flatten();
    if let Some(error_text) = error_message {
        parts.push(Part::text(error_text.to_owned(), time));
    }
    if parts.is_empty() {
        return Ok(None);
    }
    let tool_only = parts.iter().all(|part| matches!(part, Part::Tool(_)));
    let mut message = Message::new(id, role, time, parts);
    message.agent = (message.role == "assistant").then(|| kind.agent().into());
    message.mode = tool_only.then(|| "tool".into());
    message.model =
        source["model"].is_string().then(|| source["model"].clone());
    message.provider = source["provider"].as_str().map(str::to_owned);
    if unpruned_stop_error {
        let mut metadata = Map::new();
        metadata.insert("stopReason".into(), Value::String("error".into()));
        metadata.insert(
            "error".into(),
            error_message.map_or(Value::Bool(true), |text| {
                Value::String(text.to_owned())
            }),
        );
        message.metadata = Some(metadata);
    }
    if source["usage"].is_object() {
        usage(&mut message, &source["usage"], kind);
    }
    Ok(Some(message))
}

pub fn parse_codemode_args(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return value;
    }
    if let Some(partial) = parse_truncated_json_object(trimmed) {
        return Value::Object(partial);
    }
    Value::String(raw.to_owned())
}

// details.calls truncates long JSON args strings; recover complete leading
// fields (such as path) when nestedCalls omitted arguments over its byte cap.
fn parse_truncated_json_object(raw: &str) -> Option<Map<String, Value>> {
    let mut rest = raw.strip_prefix('{')?.trim_start();
    let mut map = Map::new();
    while !rest.is_empty() && !rest.starts_with('}') {
        let mut key_de =
            serde_json::Deserializer::from_str(rest).into_iter::<String>();
        let Ok(key) = key_de.next()? else {
            break;
        };
        rest = rest[key_de.byte_offset()..].trim_start();
        let Some(after_colon) = rest.strip_prefix(':') else {
            break;
        };
        rest = after_colon.trim_start();
        let mut val_de =
            serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        let Ok(val) = val_de.next()? else {
            break;
        };
        let tail = rest[val_de.byte_offset()..].trim_start();
        let complete = matches!(
            val,
            Value::String(_) | Value::Array(_) | Value::Object(_)
        ) || tail.starts_with(',')
            || tail.starts_with('}');
        if !complete {
            break;
        }
        map.insert(key, val);
        if let Some(after_comma) = tail.strip_prefix(',') {
            rest = after_comma.trim_start();
        } else {
            break;
        }
    }
    (!map.is_empty()).then_some(map)
}

fn nested_tool_part(
    nested: Option<&Value>,
    detail: Option<&Value>,
    parent_call_id: &str,
    index: usize,
    time: i64,
) -> Option<Part> {
    let pick = |key: &str| {
        nested
            .and_then(|value| value.get(key))
            .filter(|value| !value.is_null())
            .or_else(|| {
                detail
                    .and_then(|value| value.get(key))
                    .filter(|value| !value.is_null())
            })
    };
    let name = pick("name").and_then(Value::as_str).unwrap_or("").trim();
    if name.is_empty() {
        return None;
    }
    let call_id = pick("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map_or_else(
            || {
                if parent_call_id.is_empty() {
                    format!("codemode/{}", index + 1)
                } else {
                    format!("{parent_call_id}/{}", index + 1)
                }
            },
            str::to_owned,
        );
    let arguments = if let Some(args) = pick("arguments") {
        args.clone()
    } else if let Some(args) = pick("args") {
        match args {
            Value::String(raw) => parse_codemode_args(raw),
            other => other.clone(),
        }
    } else {
        json!({})
    };
    let error = pick("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| Value::String(text.to_owned()));
    let state_status = match pick("status").and_then(Value::as_str) {
        Some("ok" | "completed") => "completed",
        Some("error" | "failed") => "error",
        Some("unfinished" | "cancelled" | "unknown") => "unknown",
        _ if error.is_some() => "error",
        _ => "completed",
    };
    let mut metadata = Map::new();
    for key in ["durationMs", "cost", "argumentsBytes"] {
        if let Some(value) = pick(key) {
            metadata.insert(key.into(), value.clone());
        }
    }
    let mut part = tool(name.into(), call_id, arguments, Value::Null, time);
    part.state.insert("status".into(), state_status.into());
    if let Some(error) = error {
        part.state.insert("error".into(), error);
    }
    if !metadata.is_empty() {
        part.state
            .insert("metadata".into(), Value::Object(metadata));
    }
    Some(Part::Tool(part))
}

fn codemode_nested_parts(
    source: &Value,
    parent_tool: &str,
    parent_call_id: &str,
    time: i64,
) -> Vec<Part> {
    let is_codemode = parent_tool.eq_ignore_ascii_case("codemode")
        || source["toolName"]
            .as_str()
            .is_some_and(|name| name.trim().eq_ignore_ascii_case("codemode"));
    if !is_codemode {
        return Vec::new();
    }
    let nested_calls = source["nestedCalls"]["calls"].as_array();
    let detail_calls = source["details"]["calls"].as_array();
    if nested_calls.is_none_or(Vec::is_empty)
        && detail_calls.is_none_or(Vec::is_empty)
    {
        return Vec::new();
    }
    let nested_slice = nested_calls.map_or(&[][..], Vec::as_slice);
    let mut nested_by_id = HashMap::<&str, usize>::new();
    for (idx, item) in nested_slice.iter().enumerate() {
        if let Some(id) =
            item["id"].as_str().map(str::trim).filter(|s| !s.is_empty())
        {
            nested_by_id.entry(id).or_insert(idx);
        }
    }
    let mut consumed = vec![false; nested_slice.len()];
    let mut parts = Vec::new();
    if let Some(details) = detail_calls {
        for (idx, detail) in details.iter().enumerate() {
            let detail_id = detail["id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let nested_idx = match detail_id {
                Some(id) => {
                    nested_by_id.get(id).copied().filter(|&n| !consumed[n])
                }
                None => (idx < nested_slice.len()
                    && !consumed[idx]
                    && nested_slice[idx]["name"].as_str()
                        == detail["name"].as_str())
                .then_some(idx),
            };
            let nested = nested_idx.map(|n| {
                consumed[n] = true;
                &nested_slice[n]
            });
            if let Some(part) = nested_tool_part(
                nested,
                Some(detail),
                parent_call_id,
                parts.len(),
                time,
            ) {
                parts.push(part);
            }
        }
    }
    for (idx, nested) in nested_slice.iter().enumerate() {
        if consumed[idx] {
            continue;
        }
        if let Some(part) = nested_tool_part(
            Some(nested),
            None,
            parent_call_id,
            parts.len(),
            time,
        ) {
            parts.push(part);
        }
    }
    parts
}

pub fn pi_content_parts(content: &Value, time: i64) -> Vec<Part> {
    content_parts(content, time)
}

fn content_parts(content: &Value, time: i64) -> Vec<Part> {
    if let Some(text) = content.as_str() {
        return if text.trim().is_empty() {
            Vec::new()
        } else {
            vec![Part::text(text.into(), time)]
        };
    }
    let Some(items) = content.as_array() else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    for item in items {
        if let Some(text) = item.as_str() {
            if !text.trim().is_empty() {
                parts.push(Part::text(text.into(), time));
            }
            continue;
        }
        match text(&item["type"]) {
            "text" | "thinking" => {
                let reasoning = item["type"] == "thinking";
                let text =
                    field(item, if reasoning { "thinking" } else { "text" })
                        .trim()
                        .to_owned();
                if !text.is_empty() {
                    parts.push(if reasoning {
                        Part::Reasoning(TextPart {
                            text,
                            time_created: time,
                        })
                    } else {
                        Part::text(text, time)
                    });
                }
            }
            "toolCall" => {
                let name = field(item, "name").trim().to_owned();
                let call_id = field(item, "id").trim().to_owned();
                if !name.is_empty() && !call_id.is_empty() {
                    parts.push(Part::Tool(tool(
                        name,
                        call_id,
                        item["arguments"].clone(),
                        Value::Null,
                        time,
                    )));
                }
            }
            "image" => {
                let mime_type = field(item, "mimeType").trim().to_owned();
                parts.push(Part::Image(ImagePart {
                    mime_type: (!mime_type.is_empty()).then_some(mime_type),
                    data: item["data"].clone(),
                    time_created: time,
                }));
            }
            _ => {}
        }
    }
    parts
}

fn status(failed: bool) -> Value {
    if failed { "error" } else { "completed" }.into()
}

fn tool(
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
