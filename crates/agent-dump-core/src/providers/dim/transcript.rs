use crate::providers::contract::{MessageUsageSample, build_session_usage};
use crate::providers::sqlite::connection::has_table;
use crate::providers::{text, title};
use crate::session::usage::{SessionUsage, UsageTotals};
use crate::session::{ImagePart, Message, Part, Session, Stats, ToolPart};
use rusqlite::{Connection, ToSql};
use serde_json::{Map, Number, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const DIM_RUNTIME_MARKERS: &[&str] = &[
    "dim-agent-approval",
    "dim-agent-approval-ended",
    "dim-agent-message",
    "dim-agent-report",
    "dim-branch-activity",
    "dim-branch-ended",
    "dim-branch-idle",
    "dim-branch-line",
    "dim-branch-lines",
    "dim-branch-message",
    "dim-branch-parent",
    "dim-digest",
    "dim-event",
    "dim-event-guide",
    "dim-goal",
    "dim-hooks",
    "dim-notification",
    "dim-rule",
    "dim-scheduler",
    "dim-shell-input",
    "dim-skill",
    "dim-state",
    "dim-summary",
    "dim-thread",
    "dim-workflow",
];

pub(super) const RELEVANT_EVENT_KINDS_SQL: &str = "\
    'input/message', 'turn/start', 'turn/end', \
    'step/model-start', 'model/call', 'step/thinking', 'step/text', \
    'step/model-content', 'step/tool-use', 'step/tool-call', \
    'step/tool-result', 'step/provider-tool', 'step/model-output-end', \
    'model/usage', 'stop/interrupt'";

const USAGE_EVENT_KINDS_SQL: &str = "'model/call', 'model/usage'";

pub(super) struct SessionRow {
    pub session_id: String,
    pub config: String,
    pub created_at_ms: i64,
    pub leader_session_id: Option<String>,
    pub title: Option<String>,
    pub title_source: Option<String>,
    pub updated_at_ms: Option<i64>,
    pub cwd: Option<String>,
}

pub(super) struct ProjectedSession {
    pub title: String,
    pub directory: String,
    pub model: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub parent_session_id: Option<String>,
    pub subtargets: Vec<String>,
    pub messages: Vec<Message>,
    pub stats: Stats,
}

#[derive(Clone, Default)]
struct UsageEntry {
    prompt: u64,
    non_reasoning_output: u64,
    reasoning: u64,
    output_total: u64,
    cache_read: u64,
    cache_write: u64,
    total: u64,
    cost_usd: Option<f64>,
}

struct AssistantBuilder {
    index: usize,
    has_streamed_text: bool,
    has_streamed_thinking: bool,
    seen_call_ids: HashSet<String>,
    subagent_ids: BTreeSet<String>,
    usage: Option<UsageEntry>,
}

fn is_dim_runtime_context(index: usize, raw: &str) -> bool {
    if index == 0 {
        return false;
    }
    let Some(open) = raw.strip_prefix('<') else {
        return false;
    };
    DIM_RUNTIME_MARKERS.iter().any(|marker| {
        open.strip_prefix(marker).is_some_and(|rest| {
            rest.starts_with('>') || rest.starts_with(char::is_whitespace)
        })
    })
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let lower = haystack.to_ascii_lowercase();
    lower.find(needle)
}

fn clean_dim_auto_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = text::strip_t3_wrappers(trimmed);
    // Dim truncates auto-generated titles to ~80 chars, which can cut an ACP T3 wrapper mid-tag.
    let cut = find_ascii_case_insensitive(&stripped, "<t3_code_instructions")
        .into_iter()
        .chain(find_ascii_case_insensitive(&stripped, "<runtime_info"))
        .min();
    let without_truncated_tail = match cut {
        Some(index) => &stripped[..index],
        None => stripped.as_str(),
    };
    let without_open = without_truncated_tail
        .trim()
        .strip_prefix("<user_request>")
        .unwrap_or(without_truncated_tail);
    let without_close = without_open
        .trim()
        .strip_suffix("</user_request>")
        .unwrap_or(without_open);
    text::strip_t3_title(without_close)
        .and_then(|value| title::normalize_title(&value))
}

fn first_line_title(raw: Option<&str>) -> Option<String> {
    raw.and_then(|value| {
        value
            .lines()
            .find(|line| !line.trim().is_empty())
            .and_then(title::normalize_title)
    })
}

fn resolve_title(
    row_title: Option<&str>,
    title_source: Option<&str>,
    first_user_text: Option<&str>,
    directory: &str,
) -> String {
    let first_user = first_line_title(first_user_text);
    let dir_fallback = title::basename(directory);
    let chosen = match (row_title, title_source) {
        (Some(raw), Some("manual")) => {
            title::normalize_title(&text::clean(raw))
                .or(first_user)
                .or(dir_fallback)
        }
        (Some(raw), _) => {
            let cleaned_auto = clean_dim_auto_title(raw);
            let lower = raw.to_ascii_lowercase();
            let prefer_first_user = lower.contains("<user_request>")
                || lower.contains("<t3_code_instructions");
            if prefer_first_user {
                first_user.or(cleaned_auto).or(dir_fallback)
            } else {
                cleaned_auto.or(first_user).or(dir_fallback)
            }
        }
        (None, _) => first_user.or(dir_fallback),
    };
    chosen.unwrap_or_else(|| "Untitled Session".into())
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Finite non-negative token counts are range-checked before rounding to u64"
)]
fn opt_token_u64(value: &Value) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    if let Some(n) = value.as_i64() {
        return u64::try_from(n).ok();
    }
    value
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n.round() as u64)
}

fn token_u64(value: &Value) -> u64 {
    opt_token_u64(value).unwrap_or(0)
}

fn optional_positive_f64(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite() && *n > 0.0)
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Epoch millisecond floats fit cleanly within i64"
)]
fn event_time_ms(event: &Value, fallback: i64) -> i64 {
    let raw = &event["create_at"];
    if let Some(ms) = raw.as_i64() {
        return ms;
    }
    if let Some(ms) = raw.as_f64().filter(|n| n.is_finite() && *n >= 0.0) {
        return ms.round() as i64;
    }
    fallback
}

pub(super) fn load_provider_names(
    connection: &Connection,
) -> crate::Result<HashMap<String, String>> {
    let mut names = HashMap::new();
    if !has_table(connection, "providers")? {
        return Ok(names);
    }
    let mut stmt =
        connection.prepare("SELECT provider_id, record FROM providers")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let provider_id: String = row.get(0)?;
        let record: String = row.get(1)?;
        if let Ok(parsed) = serde_json::from_str::<Value>(&record)
            && let Some(display) = parsed["displayName"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            names.insert(provider_id, display.to_owned());
        }
    }
    Ok(names)
}

fn resolve_provider(
    provider_id: &str,
    providers: &HashMap<String, String>,
) -> Option<String> {
    let trimmed = provider_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    providers
        .get(trimmed)
        .cloned()
        .or_else(|| Some(trimmed.to_owned()))
}

pub(super) fn primary_branches(
    connection: &Connection,
    selected: Option<&HashSet<String>>,
) -> crate::Result<HashMap<String, String>> {
    let mut branches = HashMap::new();
    if !has_table(connection, "timeline_branches")? {
        return Ok(branches);
    }
    let mut stmt = connection.prepare(
        "SELECT session_id, branch_id FROM timeline_branches \
         ORDER BY session_id, CASE WHEN branch_id = 'main' THEN 0 ELSE 1 END, branch_id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let session_id: String = row.get(0)?;
        if selected.is_some_and(|ids| !ids.contains(&session_id)) {
            continue;
        }
        let branch_id: String = row.get(1)?;
        branches.entry(session_id).or_insert(branch_id);
    }
    Ok(branches)
}

pub(super) fn decode_row_events(body: &str) -> Vec<Value> {
    let Ok(parsed) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    match parsed["encoding"].as_str() {
        Some("event") => parsed
            .get("record")
            .and_then(|record| record.get("event"))
            .cloned()
            .into_iter()
            .collect(),
        Some("output") => parsed["records"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|record| record.get("event").cloned())
            .collect(),
        _ => Vec::new(),
    }
}

fn extract_tool_content(content: &Value) -> Value {
    match content {
        Value::String(raw) => Value::String(text::clean(raw)),
        Value::Array(blocks) => {
            let mut out = Vec::with_capacity(blocks.len());
            let mut all_text = true;
            for block in blocks {
                match block["type"].as_str() {
                    Some("text") => {
                        let cleaned =
                            text::clean(block["text"].as_str().unwrap_or(""));
                        if !cleaned.is_empty() {
                            out.push(
                                json!({ "type": "text", "text": cleaned }),
                            );
                        }
                    }
                    Some("image") => {
                        all_text = false;
                        let source = &block["source"];
                        let mut img = Map::new();
                        img.insert("type".into(), json!("image"));
                        if let Some(mime) = source["mediaType"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                        {
                            img.insert("mimeType".into(), json!(mime));
                        }
                        if let Some(url) =
                            source["url"].as_str().filter(|s| !s.is_empty())
                        {
                            img.insert("url".into(), json!(url));
                        }
                        if let Some(data) =
                            source["data"].as_str().filter(|s| !s.is_empty())
                        {
                            img.insert("data".into(), json!(data));
                        }
                        out.push(Value::Object(img));
                    }
                    _ => {
                        all_text = false;
                        out.push(block.clone());
                    }
                }
            }
            if all_text {
                let joined = out
                    .iter()
                    .filter_map(|item| item["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                Value::String(joined)
            } else {
                Value::Array(out)
            }
        }
        other => other.clone(),
    }
}

fn build_tool_metadata(result: &Value) -> Option<Value> {
    let mut meta = match result.get("structuredContent") {
        Some(Value::Object(map)) => map.clone(),
        Some(other) if !other.is_null() => {
            let mut map = Map::new();
            map.insert("structuredContent".into(), other.clone());
            map
        }
        _ => Map::new(),
    };
    if let Some(effects) = result.get("effects").filter(|v| !v.is_null()) {
        meta.entry("effects".to_owned())
            .or_insert_with(|| effects.clone());
    }
    if let Some(bg) = result.get("backgroundTask").filter(|v| !v.is_null()) {
        meta.entry("backgroundTask".to_owned())
            .or_insert_with(|| bg.clone());
    }
    (!meta.is_empty()).then_some(Value::Object(meta))
}

fn make_tool_part(id: &str, name: &str, input: &Value, time: i64) -> Part {
    let tool_name = name.trim();
    let tool_name = if tool_name.is_empty() {
        "tool"
    } else {
        tool_name
    };
    let input_val = if input.is_null() {
        json!({})
    } else {
        input.clone()
    };
    let tool_title = input_val
        .get("title")
        .and_then(Value::as_str)
        .map(text::clean)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| tool_name.to_owned());
    let mut state = Map::new();
    state.insert("status".into(), json!("running"));
    state.insert("input".into(), input_val);
    Part::Tool(Box::new(ToolPart {
        subagent_type: None,
        tool: tool_name.to_owned(),
        call_id: id.to_owned(),
        title: tool_title,
        state,
        time_created: time,
        nickname: None,
        subagent_id: None,
    }))
}

fn append_reasoning(message: &mut Message, delta: &str, time: i64) {
    if delta.is_empty() {
        return;
    }
    if let Some(Part::Reasoning(part)) = message.parts.last_mut() {
        part.text.push_str(delta);
    } else {
        message
            .parts
            .push(Part::Reasoning(crate::session::TextPart {
                text: delta.to_owned(),
                time_created: time,
            }));
    }
}

fn append_text(message: &mut Message, delta: &str, time: i64) {
    if delta.is_empty() {
        return;
    }
    if let Some(Part::Text(part)) = message.parts.last_mut() {
        part.text.push_str(delta);
    } else {
        message.parts.push(Part::text(delta.to_owned(), time));
    }
}

fn parse_usage_entry(usage: &Value) -> Option<UsageEntry> {
    if !usage.is_object() {
        return None;
    }
    let prompt = token_u64(&usage["promptTokens"]);
    let completion = token_u64(&usage["completionTokens"]);
    let cache_read = token_u64(&usage["cacheReadTokens"]);
    let cache_write = token_u64(&usage["cacheWriteTokens"]);
    let reasoning = token_u64(&usage["reasoningTokens"]);
    let total = opt_token_u64(&usage["totalTokens"])
        .unwrap_or_else(|| prompt.saturating_add(completion));
    let cost_usd = usage["currency"]
        .as_str()
        .is_none_or(|c| c.eq_ignore_ascii_case("USD"))
        .then(|| optional_positive_f64(&usage["cost"]))
        .flatten();
    if prompt == 0
        && completion == 0
        && total == 0
        && cache_read == 0
        && cache_write == 0
        && reasoning == 0
        && cost_usd.is_none()
    {
        return None;
    }
    // Dim's Aimux reports completionTokens inclusive of reasoningTokens, while
    // agent-dump's usage normalization sums `output` + `reasoning`.
    let non_reasoning_output = completion.saturating_sub(reasoning);
    let output_total = non_reasoning_output.saturating_add(reasoning);
    Some(UsageEntry {
        prompt,
        non_reasoning_output,
        reasoning,
        output_total,
        cache_read,
        cache_write,
        total,
        cost_usd,
    })
}

fn apply_usage_to_message(message: &mut Message, entry: &UsageEntry) {
    let mut tokens = Map::new();
    tokens.insert("input".into(), json!(entry.prompt));
    tokens.insert("output".into(), json!(entry.non_reasoning_output));
    if entry.reasoning > 0 {
        tokens.insert("reasoning".into(), json!(entry.reasoning));
    }
    if entry.cache_read > 0 || entry.cache_write > 0 {
        tokens.insert(
            "cache".into(),
            json!({
                "read": entry.cache_read,
                "write": entry.cache_write,
            }),
        );
    }
    if entry.total > 0 {
        tokens.insert("total".into(), json!(entry.total));
    }
    message.tokens = tokens;
    if let Some(cost) = entry.cost_usd
        && let Some(number) = Number::from_f64(cost)
    {
        message.cost = number;
    } else {
        message.cost = 0.into();
    }
}

struct SessionProjector<'a> {
    row: &'a SessionRow,
    providers: &'a HashMap<String, String>,
    default_model: Option<String>,
    default_provider: Option<String>,
    directory: String,
    messages: Vec<Message>,
    requests: HashMap<String, AssistantBuilder>,
    calls: HashMap<String, (usize, usize)>,
    updated: i64,
    first_user_text: Option<String>,
    subtargets: BTreeSet<String>,
}

impl<'a> SessionProjector<'a> {
    fn new(
        row: &'a SessionRow,
        providers: &'a HashMap<String, String>,
    ) -> Self {
        let config: Value =
            serde_json::from_str(&row.config).unwrap_or(Value::Null);
        let default_model = config["model"]["modelId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let default_provider = config["model"]["providerId"]
            .as_str()
            .and_then(|id| resolve_provider(id, providers));
        let directory = row
            .cwd
            .as_deref()
            .or_else(|| config["cwd"].as_str())
            .unwrap_or("")
            .to_owned();
        let updated = row.updated_at_ms.unwrap_or(0).max(row.created_at_ms);
        Self {
            row,
            providers,
            default_model,
            default_provider,
            directory,
            messages: Vec::new(),
            requests: HashMap::new(),
            calls: HashMap::new(),
            updated,
            first_user_text: None,
            subtargets: BTreeSet::new(),
        }
    }

    fn ensure_assistant(
        &mut self,
        request_id: &str,
        event_id: &str,
        time: i64,
    ) -> usize {
        if let Some(existing) = self.requests.get(request_id) {
            return existing.index;
        }
        let msg_id = if !request_id.is_empty() {
            format!("req:{request_id}")
        } else if !event_id.is_empty() {
            event_id.to_owned()
        } else {
            format!("assistant:{}", self.messages.len())
        };
        let mut msg = Message::new(msg_id, "assistant", time, Vec::new());
        msg.agent = Some("dim".into());
        msg.model = self.default_model.clone().map(Value::String);
        msg.provider.clone_from(&self.default_provider);
        let index = self.messages.len();
        self.messages.push(msg);
        self.requests.insert(
            request_id.to_owned(),
            AssistantBuilder {
                index,
                has_streamed_text: false,
                has_streamed_thinking: false,
                seen_call_ids: HashSet::new(),
                subagent_ids: BTreeSet::new(),
                usage: None,
            },
        );
        index
    }

    fn record_tool_call(
        &mut self,
        request_id: &str,
        index: usize,
        call_id: &str,
        name: &str,
        input: &Value,
        time: i64,
    ) {
        if name.trim().is_empty() {
            return;
        }
        let builder = self.requests.get_mut(request_id).unwrap();
        if !call_id.is_empty()
            && !builder.seen_call_ids.insert(call_id.to_owned())
        {
            return;
        }
        let part_index = self.messages[index].parts.len();
        self.messages[index]
            .parts
            .push(make_tool_part(call_id, name, input, time));
        if !call_id.is_empty() {
            self.calls.insert(call_id.to_owned(), (index, part_index));
        }
    }

    fn apply_user_message(&mut self, ev_id: &str, time: i64, data: &Value) {
        let Some(user) = data.get("user").filter(|v| v.is_object()) else {
            return;
        };
        let mut parts = Vec::new();
        for (index, block) in
            user["content"].as_array().into_iter().flatten().enumerate()
        {
            match block["type"].as_str() {
                Some("text") => {
                    let raw = block["text"].as_str().unwrap_or("");
                    if is_dim_runtime_context(index, raw) {
                        continue;
                    }
                    let cleaned = text::clean_user(raw);
                    if !cleaned.is_empty() {
                        if self.first_user_text.is_none() {
                            self.first_user_text = Some(cleaned.clone());
                        }
                        parts.push(Part::text(cleaned, time));
                    }
                }
                Some("attachment") => {
                    let raw = block["text"].as_str().unwrap_or("");
                    let cleaned = text::clean(raw);
                    let content = if !cleaned.is_empty() {
                        cleaned
                    } else if let Some(name) =
                        block["name"].as_str().filter(|s| !s.is_empty())
                    {
                        let mime = block["mediaType"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(|m| format!(" ({m})"))
                            .unwrap_or_default();
                        format!("Attachment: {name}{mime}")
                    } else {
                        continue;
                    };
                    if self.first_user_text.is_none() {
                        self.first_user_text = Some(content.clone());
                    }
                    parts.push(Part::text(content, time));
                }
                Some("image") => {
                    let source = &block["source"];
                    let mime_type = source["mediaType"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let img_data = source["data"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            source["url"].as_str().filter(|s| !s.is_empty())
                        })
                        .map_or(Value::Null, |s| Value::String(s.to_owned()));
                    parts.push(Part::Image(ImagePart {
                        mime_type,
                        data: img_data,
                        time_created: time,
                    }));
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            let msg_id = if ev_id.is_empty() {
                format!("user:{}", self.messages.len())
            } else {
                ev_id.to_owned()
            };
            self.messages
                .push(Message::new(msg_id, "user", time, parts));
        }
    }

    fn apply_model_content(&mut self, ev_id: &str, time: i64, data: &Value) {
        let Some(request_id) =
            data["request_id"].as_str().filter(|s| !s.is_empty())
        else {
            return;
        };
        let index = self.ensure_assistant(request_id, ev_id, time);
        let (has_text, has_thinking) = {
            let builder = &self.requests[request_id];
            (builder.has_streamed_text, builder.has_streamed_thinking)
        };
        for block in data["content"].as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("thinking") if !has_thinking => {
                    let thought = block["thinking"].as_str().unwrap_or("");
                    if !thought.trim().is_empty() {
                        append_reasoning(
                            &mut self.messages[index],
                            thought,
                            time,
                        );
                    }
                }
                Some("text") if !has_text => {
                    let body = block["text"].as_str().unwrap_or("");
                    if !body.trim().is_empty() {
                        append_text(&mut self.messages[index], body, time);
                    }
                }
                Some("tool_use") => {
                    let call_id = block["id"].as_str().unwrap_or("");
                    let name = block["name"].as_str().unwrap_or("");
                    self.record_tool_call(
                        request_id,
                        index,
                        call_id,
                        name,
                        &block["input"],
                        time,
                    );
                }
                _ => {}
            }
        }
    }

    fn apply_tool_result(&mut self, data: &Value) {
        let request_id = data["request_id"].as_str().unwrap_or("");
        for item in data["results"].as_array().into_iter().flatten() {
            let Some(call_id) =
                item["call_id"].as_str().filter(|s| !s.is_empty())
            else {
                continue;
            };
            let result = &item["result"];
            let is_error = result["isError"].as_bool() == Some(true);
            let output = extract_tool_content(&result["content"]);
            let metadata = build_tool_metadata(result);
            let mut child_session = None;
            if let Some(&(msg_idx, part_idx)) = self.calls.get(call_id)
                && let Some(Part::Tool(tool)) = self
                    .messages
                    .get_mut(msg_idx)
                    .and_then(|m| m.parts.get_mut(part_idx))
            {
                if tool.tool.eq_ignore_ascii_case("agent") {
                    child_session = metadata
                        .as_ref()
                        .and_then(|meta| {
                            meta.get("sessionId")
                                .or_else(|| meta.get("memberSessionId"))
                                .and_then(Value::as_str)
                        })
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != self.row.session_id)
                        .map(str::to_owned);
                    if let Some(child_id) = &child_session {
                        tool.subagent_id = Some(child_id.clone());
                    }
                    if tool.nickname.is_none()
                        && let Some(agent_name) = tool
                            .state
                            .get("input")
                            .and_then(|input| {
                                input["profile"]["name"]
                                    .as_str()
                                    .or_else(|| input["agentId"].as_str())
                            })
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        tool.nickname = Some(agent_name.to_owned());
                    }
                }
                tool.state.insert(
                    "status".into(),
                    json!(if is_error { "error" } else { "completed" }),
                );
                tool.state.insert(
                    if is_error { "error" } else { "output" }.into(),
                    output,
                );
                if let Some(meta) = metadata {
                    tool.state.insert("metadata".into(), meta);
                }
            }
            if let Some(child_id) = child_session {
                self.subtargets.insert(child_id.clone());
                if let Some(builder) = self.requests.get_mut(request_id) {
                    builder.subagent_ids.insert(child_id);
                }
            }
        }
    }

    fn apply_model_output_end(&mut self, ev_id: &str, time: i64, data: &Value) {
        let Some(request_id) =
            data["request_id"].as_str().filter(|s| !s.is_empty())
        else {
            return;
        };
        let is_failed = data["status"].as_str() == Some("failed");
        let error = is_failed
            .then(|| {
                data["error"]
                    .as_str()
                    .map(text::clean)
                    .filter(|s| !s.is_empty())
            })
            .flatten();
        let index = if let Some(builder) = self.requests.get(request_id) {
            Some(builder.index)
        } else if is_failed {
            Some(self.ensure_assistant(request_id, ev_id, time))
        } else {
            None
        };
        if let Some(index) = index {
            let msg = &mut self.messages[index];
            msg.time_completed = Value::from(time);
            if is_failed {
                msg.metadata.get_or_insert_with(Map::new).insert(
                    "error".into(),
                    Value::String(
                        error.clone().unwrap_or_else(|| "failed".into()),
                    ),
                );
                if msg.parts.is_empty()
                    && let Some(err_text) = error
                {
                    msg.parts.push(Part::text(err_text, time));
                }
            }
        }
    }

    fn apply_step_event(
        &mut self,
        ev_name: &str,
        ev_id: &str,
        time: i64,
        data: &Value,
    ) {
        match ev_name {
            "model-start" => {
                if let Some(request_id) =
                    data["request_id"].as_str().filter(|s| !s.is_empty())
                {
                    self.ensure_assistant(request_id, ev_id, time);
                }
            }
            "thinking" | "text" => {
                let Some(request_id) =
                    data["request_id"].as_str().filter(|s| !s.is_empty())
                else {
                    return;
                };
                let delta = data["delta"].as_str().unwrap_or("");
                if delta.is_empty() {
                    return;
                }
                let index = self.ensure_assistant(request_id, ev_id, time);
                if ev_name == "thinking" {
                    append_reasoning(&mut self.messages[index], delta, time);
                    self.requests
                        .get_mut(request_id)
                        .unwrap()
                        .has_streamed_thinking = true;
                } else {
                    append_text(&mut self.messages[index], delta, time);
                    self.requests
                        .get_mut(request_id)
                        .unwrap()
                        .has_streamed_text = true;
                }
            }
            "tool-use" => {
                let Some(request_id) =
                    data["request_id"].as_str().filter(|s| !s.is_empty())
                else {
                    return;
                };
                let call = &data["call"];
                let call_id = call["id"].as_str().unwrap_or("");
                let name = call["name"].as_str().unwrap_or("");
                if !name.trim().is_empty() {
                    let index = self.ensure_assistant(request_id, ev_id, time);
                    self.record_tool_call(
                        request_id,
                        index,
                        call_id,
                        name,
                        &call["input"],
                        time,
                    );
                }
            }
            "tool-call" => {
                let Some(request_id) =
                    data["request_id"].as_str().filter(|s| !s.is_empty())
                else {
                    return;
                };
                let index = self.ensure_assistant(request_id, ev_id, time);
                for call in data["calls"].as_array().into_iter().flatten() {
                    let call_id = call["id"].as_str().unwrap_or("");
                    let name = call["name"].as_str().unwrap_or("");
                    self.record_tool_call(
                        request_id,
                        index,
                        call_id,
                        name,
                        &call["input"],
                        time,
                    );
                }
            }
            "model-content" => self.apply_model_content(ev_id, time, data),
            "provider-tool" => {
                let Some(request_id) =
                    data["request_id"].as_str().filter(|s| !s.is_empty())
                else {
                    return;
                };
                let call = &data["call"];
                let call_id = call["id"].as_str().unwrap_or("");
                let name = call["name"].as_str().unwrap_or("provider_tool");
                let index = self.ensure_assistant(request_id, ev_id, time);
                let mut part =
                    make_tool_part(call_id, name, &call["input"], time);
                if let Part::Tool(tool) = &mut part {
                    let is_error = call["isError"].as_bool() == Some(true);
                    let output = call.get("output").map(extract_tool_content);
                    tool.state.insert(
                        "status".into(),
                        json!(if is_error { "error" } else { "completed" }),
                    );
                    if let Some(output) = output {
                        tool.state.insert(
                            if is_error { "error" } else { "output" }.into(),
                            output,
                        );
                    }
                }
                self.messages[index].parts.push(part);
            }
            "tool-result" => self.apply_tool_result(data),
            "model-output-end" => {
                self.apply_model_output_end(ev_id, time, data);
            }
            _ => {}
        }
    }

    fn apply_event(&mut self, event: &Value) {
        let ev_type = event["type"].as_str().unwrap_or("");
        let ev_name = event["name"].as_str().unwrap_or("");
        let ev_id = event["id"].as_str().unwrap_or("");
        let time = event_time_ms(event, self.row.created_at_ms);
        self.updated = self.updated.max(time);
        let data = &event["data"];

        match (ev_type, ev_name) {
            ("input", "message") => self.apply_user_message(ev_id, time, data),
            ("model", "call") => {
                let Some(request_id) =
                    data["request_id"].as_str().filter(|s| !s.is_empty())
                else {
                    return;
                };
                let index = self.ensure_assistant(request_id, ev_id, time);
                let msg = &mut self.messages[index];
                if let Some(model_id) = data["request"]["modelId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    msg.model = Some(Value::String(model_id.to_owned()));
                }
                if let Some(provider_id) =
                    data["request"]["providerId"].as_str()
                {
                    msg.provider =
                        resolve_provider(provider_id, self.providers);
                }
            }
            ("model", "usage") => {
                let Some(request_id) =
                    data["request_id"].as_str().filter(|s| !s.is_empty())
                else {
                    return;
                };
                let Some(entry) = parse_usage_entry(&data["usage"]) else {
                    return;
                };
                let index = self.ensure_assistant(request_id, ev_id, time);
                apply_usage_to_message(&mut self.messages[index], &entry);
                if let Some(builder) = self.requests.get_mut(request_id) {
                    builder.usage = Some(entry);
                }
            }
            ("step", name) => self.apply_step_event(name, ev_id, time, data),
            ("stop", "interrupt") => {
                for message in &mut self.messages {
                    for part in &mut message.parts {
                        if let Part::Tool(tool) = part
                            && tool.state.get("status").and_then(Value::as_str)
                                == Some("running")
                        {
                            tool.state
                                .insert("status".into(), json!("unknown"));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn finish(mut self) -> Option<ProjectedSession> {
        for builder in self.requests.values() {
            if builder.subagent_ids.len() == 1 {
                self.messages[builder.index].subagent_id =
                    builder.subagent_ids.iter().next().cloned();
            }
        }

        // Track per-message usage before cleanup so stats sum only retained messages.
        let mut usage_by_msg_index: Vec<Option<UsageEntry>> =
            vec![None; self.messages.len()];
        for builder in self.requests.values() {
            if let Some(entry) = &builder.usage {
                usage_by_msg_index[builder.index] = Some(entry.clone());
            }
        }

        let retained = text::clean_messages_retained(&mut self.messages);
        if self.messages.is_empty() {
            return None;
        }

        let (stats, resolved_model) = finalize_stats_and_model(
            &self.messages,
            usage_by_msg_index,
            retained,
            self.default_model,
        );
        let resolved_title = resolve_title(
            self.row.title.as_deref(),
            self.row.title_source.as_deref(),
            self.first_user_text.as_deref(),
            &self.directory,
        );
        let parent_session_id = self
            .row
            .leader_session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty() && *id != self.row.session_id)
            .map(str::to_owned);

        Some(ProjectedSession {
            title: resolved_title,
            directory: self.directory,
            model: resolved_model,
            created_at_ms: self.row.created_at_ms,
            updated_at_ms: self.updated,
            parent_session_id,
            subtargets: self.subtargets.into_iter().collect(),
            messages: self.messages,
            stats,
        })
    }
}

fn finalize_stats_and_model(
    messages: &[Message],
    usage_by_msg_index: Vec<Option<UsageEntry>>,
    retained: Vec<bool>,
    default_model: Option<String>,
) -> (Stats, String) {
    let mut total_input = 0_u64;
    let mut total_output = 0_u64;
    let mut total_tokens = 0_u64;
    let mut total_cache_read = 0_u64;
    let mut total_cache_write = 0_u64;
    let mut total_cost = 0.0_f64;
    let mut has_recorded_cost = false;
    let mut model_usage: BTreeMap<String, u64> = BTreeMap::new();
    let mut first_assistant_model: Option<String> = None;

    let mut retained_iter = retained.into_iter();
    let mut retained_msg_idx = 0usize;
    for usage_slot in usage_by_msg_index {
        if !retained_iter.next().unwrap_or(false) {
            continue;
        }
        let msg = &messages[retained_msg_idx];
        retained_msg_idx += 1;
        let msg_model = msg
            .model
            .as_ref()
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if msg.role == "assistant"
            && first_assistant_model.is_none()
            && let Some(model) = msg_model
        {
            first_assistant_model = Some(model.to_owned());
        }
        if let Some(entry) = usage_slot {
            total_input = total_input.saturating_add(entry.prompt);
            total_output = total_output.saturating_add(entry.output_total);
            total_tokens = total_tokens.saturating_add(entry.total);
            total_cache_read =
                total_cache_read.saturating_add(entry.cache_read);
            total_cache_write =
                total_cache_write.saturating_add(entry.cache_write);
            if let Some(cost) = entry.cost_usd {
                total_cost += cost;
                has_recorded_cost = true;
            }
            if let Some(model) = msg_model {
                let weight = entry.prompt.saturating_add(entry.output_total);
                if weight > 0 {
                    *model_usage.entry(model.to_owned()).or_insert(0) += weight;
                }
            }
        }
    }

    let resolved_model = model_usage
        .into_iter()
        .max_by(|(m1, w1), (m2, w2)| w1.cmp(w2).then_with(|| m2.cmp(m1)))
        .map(|(m, _)| m)
        .or(first_assistant_model)
        .or(default_model)
        .unwrap_or_default();

    let stats = Stats {
        message_count: messages.len(),
        total_input_tokens: total_input.into(),
        total_output_tokens: total_output.into(),
        total_tokens: (total_tokens > 0 || total_input > 0 || total_output > 0)
            .then(|| total_tokens.into()),
        total_cache_read_tokens: total_cache_read,
        total_cache_write_tokens: total_cache_write,
        total_cost: if has_recorded_cost {
            Number::from_f64(total_cost).unwrap_or_else(|| 0.into())
        } else {
            0.into()
        },
        has_recorded_cost,
        ..Stats::default()
    };

    (stats, resolved_model)
}

pub(super) fn project_session(
    row: &SessionRow,
    events: &[Value],
    providers: &HashMap<String, String>,
) -> Option<ProjectedSession> {
    let mut projector = SessionProjector::new(row, providers);
    for event in events {
        projector.apply_event(event);
    }
    projector.finish()
}

pub(super) fn read_usages_bulk(
    connection: &Connection,
    sessions: &[&Session],
) -> crate::Result<Vec<crate::Result<SessionUsage>>> {
    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    if !has_table(connection, "agent_sessions")?
        || !has_table(connection, "timeline_events")?
    {
        return Ok(sessions
            .iter()
            .map(|session| {
                Ok(build_session_usage(
                    UsageTotals {
                        messages: session.message_count.unwrap_or(0),
                        ..UsageTotals::default()
                    },
                    &[],
                    &session.model,
                ))
            })
            .collect());
    }

    let mut unique_ids: Vec<&str> =
        sessions.iter().map(|s| s.id.as_str()).collect();
    unique_ids.sort_unstable();
    unique_ids.dedup();
    let selected_set: HashSet<String> =
        unique_ids.iter().map(|&id| id.to_owned()).collect();

    let branches = primary_branches(connection, Some(&selected_set))?;
    let mut default_models: HashMap<String, Option<String>> =
        HashMap::with_capacity(unique_ids.len());
    let mut events_by_session: HashMap<String, Vec<Value>> =
        HashMap::with_capacity(unique_ids.len());

    for chunk in unique_ids.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();

        {
            let sql = format!(
                "SELECT session_id, config FROM agent_sessions \
                 WHERE session_id IN ({placeholders})"
            );
            let mut stmt = connection.prepare(&sql)?;
            let mut rows = stmt.query(params.as_slice())?;
            while let Some(row) = rows.next()? {
                let sid: String = row.get(0)?;
                let config: String = row.get(1)?;
                let model =
                    serde_json::from_str::<Value>(&config).ok().and_then(|v| {
                        v["model"]["modelId"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    });
                default_models.insert(sid, model);
            }
        }

        {
            let sql = format!(
                "SELECT session_id, branch_id, body FROM timeline_events \
                 WHERE session_id IN ({placeholders}) \
                   AND kind IN ({USAGE_EVENT_KINDS_SQL}) \
                 ORDER BY session_id, sequence"
            );
            let mut stmt = connection.prepare(&sql)?;
            let mut rows = stmt.query(params.as_slice())?;
            while let Some(row) = rows.next()? {
                let sid: String = row.get(0)?;
                let branch_id: String = row.get(1)?;
                let expected =
                    branches.get(&sid).map_or("main", String::as_str);
                if branch_id != expected {
                    continue;
                }
                let body: String = row.get(2)?;
                events_by_session
                    .entry(sid)
                    .or_default()
                    .extend(decode_row_events(&body));
            }
        }
    }

    let mut by_id: HashMap<&str, SessionUsage> =
        HashMap::with_capacity(unique_ids.len());
    for session in sessions {
        if by_id.contains_key(session.id.as_str()) {
            continue;
        }
        let default_model = default_models.get(&session.id).cloned().flatten();
        let events = events_by_session
            .get(&session.id)
            .map_or(&[][..], Vec::as_slice);
        let usage = compute_usage_from_events(
            events,
            default_model.as_deref(),
            &session.model,
            session.message_count.unwrap_or(0),
        );
        by_id.insert(session.id.as_str(), usage);
    }

    Ok(sessions
        .iter()
        .map(|session| Ok(by_id[session.id.as_str()].clone()))
        .collect())
}

fn compute_usage_from_events(
    events: &[Value],
    default_model: Option<&str>,
    fallback_model: &str,
    message_count: usize,
) -> SessionUsage {
    let mut order: Vec<String> = Vec::new();
    let mut models: HashMap<String, Option<String>> = HashMap::new();
    let mut usages: HashMap<String, UsageEntry> = HashMap::new();

    for event in events {
        let ev_type = event["type"].as_str().unwrap_or("");
        let ev_name = event["name"].as_str().unwrap_or("");
        let data = &event["data"];
        let Some(request_id) =
            data["request_id"].as_str().filter(|s| !s.is_empty())
        else {
            continue;
        };
        match (ev_type, ev_name) {
            ("model", "call") => {
                if !models.contains_key(request_id) {
                    order.push(request_id.to_owned());
                    models.insert(
                        request_id.to_owned(),
                        default_model.map(str::to_owned),
                    );
                }
                if let Some(model_id) = data["request"]["modelId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    models.insert(
                        request_id.to_owned(),
                        Some(model_id.to_owned()),
                    );
                }
            }
            ("model", "usage") => {
                let Some(entry) = parse_usage_entry(&data["usage"]) else {
                    continue;
                };
                if !models.contains_key(request_id) {
                    order.push(request_id.to_owned());
                    models.insert(
                        request_id.to_owned(),
                        default_model.map(str::to_owned),
                    );
                }
                usages.insert(request_id.to_owned(), entry);
            }
            _ => {}
        }
    }

    let mut totals = UsageTotals {
        messages: message_count,
        ..UsageTotals::default()
    };
    let mut samples = Vec::with_capacity(usages.len());
    for request_id in order {
        let Some(entry) = usages.remove(&request_id) else {
            continue;
        };
        let model = models.get(&request_id).cloned().flatten();
        totals.input_tokens = totals.input_tokens.saturating_add(entry.prompt);
        totals.output_tokens =
            totals.output_tokens.saturating_add(entry.output_total);
        totals.cache_read_tokens =
            totals.cache_read_tokens.saturating_add(entry.cache_read);
        totals.cache_write_tokens =
            totals.cache_write_tokens.saturating_add(entry.cache_write);
        totals.total_tokens = totals.total_tokens.saturating_add(entry.total);
        if let Some(cost) = entry.cost_usd {
            *totals.recorded_cost_usd.get_or_insert(0.0) += cost;
        }
        samples.push(MessageUsageSample {
            model,
            input_tokens: entry.prompt,
            output_tokens: entry.output_total,
            cache_read_tokens: entry.cache_read,
            cache_write_tokens: entry.cache_write,
            total_tokens: entry.total,
            cost_usd: entry.cost_usd,
        });
    }
    if totals.total_tokens == 0 {
        totals.total_tokens =
            totals.input_tokens.saturating_add(totals.output_tokens);
    }

    build_session_usage(totals, &samples, fallback_model)
}
