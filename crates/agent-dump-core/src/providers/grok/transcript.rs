use crate::compat::value::text;
use crate::providers::kimi::title;
use crate::providers::serde_stream::{KeySeed, OptStrSeed, ignore_other};
use crate::session::{
    ImagePart, Message, Part, PlanPart, Stats, TextPart, ToolPart,
};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const XAI: &str = "_x.ai/session/update";
// JavaScript's Number.MAX_SAFE_INTEGER, the bound CodeSesh applies to counts.
const SAFE: i64 = 9_007_199_254_740_991;

pub struct Transcript {
    pub messages: Vec<Message>,
    pub stats: Stats,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub subtargets: Vec<String>,
}

pub(super) struct Event<'a> {
    pub(super) xai: bool,
    params: &'a Value,
    pub(super) update: &'a Value,
    time: i64,
    inferred: bool,
}

struct Usage {
    tokens: Tokens,
    total: i64,
    cost: Option<f64>,
    models: Vec<String>,
}

#[derive(Default)]
struct Tokens {
    input: i64,
    output: i64,
    reasoning: i64,
    cache_read: i64,
    cache_write: i64,
}

impl Tokens {
    fn add_to(&self, tokens: &mut Map<String, Value>) {
        let put = |map: &mut Map<String, Value>, key: &str, value| {
            let total = map.get(key).and_then(Value::as_i64).unwrap_or(0);
            map.insert(key.into(), add(total, value).into());
        };
        put(tokens, "input", self.input);
        put(tokens, "output", self.output);
        if self.reasoning > 0 {
            put(tokens, "reasoning", self.reasoning);
        }
        if self.cache_read > 0 || self.cache_write > 0 {
            let cache = tokens
                .entry("cache")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(cache) = cache.as_object_mut() {
                put(cache, "read", self.cache_read);
                put(cache, "write", self.cache_write);
            }
        }
    }
}

fn add(a: i64, b: i64) -> i64 {
    a.saturating_add(b).min(SAFE)
}

fn string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Only integral values within the safe integer range are accepted"
)]
fn safe(value: &Value, limit: i64) -> Option<i64> {
    value
        .as_f64()
        .filter(|n| *n >= 0.0 && n.fract() == 0.0)
        .map(|n| n as i64)
        .filter(|n| *n <= limit)
}

fn count(value: &Value) -> i64 {
    safe(value, SAFE).unwrap_or(0)
}

fn prompt_index(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .filter(|n| n.unsigned_abs() <= SAFE.unsigned_abs())
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "Seconds are range-checked to fit safely in integer milliseconds"
)]
fn timestamp_seconds_ms(value: &Value) -> Option<i64> {
    let seconds = value.as_f64()?;
    if !seconds.is_finite() || seconds < 0.0 || seconds > (SAFE / 1000) as f64 {
        return None;
    }
    Some((seconds * 1000.0).round_ties_even() as i64)
}

pub(super) fn unpack(record: &Value, fallback: i64) -> Option<Event<'_>> {
    let params = record
        .get("params")
        .filter(|params| params.is_object())
        .unwrap_or(record);
    let update = params.get("update").filter(|update| update.is_object())?;
    let time = safe(&params["_meta"]["agentTimestampMs"], SAFE)
        .or_else(|| safe(&record["timestamp_us"], SAFE).map(|us| us / 1000))
        .or_else(|| timestamp_seconds_ms(&record["timestamp"]));
    Some(Event {
        xai: record["method"] == XAI,
        params,
        update,
        time: time.unwrap_or(fallback),
        inferred: time.is_none(),
    })
}

fn block_text(value: &Value) -> &str {
    if value["type"] == "text" {
        text(&value["text"])
    } else {
        text(&value["resource"]["text"])
    }
}

fn visible(value: &str) -> bool {
    !crate::providers::text::clean(value).is_empty()
}

fn part(value: &Value, time: i64) -> Option<Part> {
    if value["type"] == "image" {
        let nonempty = |value: &Value| {
            value
                .as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let url = nonempty(&value["uri"]).or_else(|| nonempty(&value["url"]));
        let mime_type = value["mimeType"]
            .as_str()
            .or_else(|| value["mime_type"].as_str())
            .map(str::to_owned);
        // ImagePart has no URL field, so a URL image keeps its URL in `data`.
        let data = nonempty(&value["data"])
            .filter(|_| mime_type.as_ref().is_some_and(|mime| !mime.is_empty()))
            .or(url);
        if let Some(data) = data {
            return Some(Part::Image(ImagePart {
                mime_type,
                data: data.into(),
                time_created: time,
            }));
        }
    }
    let body = block_text(value);
    visible(body).then(|| Part::text(body.into(), time))
}

fn plan(update: &Value, time: i64) -> Option<Part> {
    let entries = update["entries"]
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let body = crate::providers::text::clean(text(&entry["content"]));
            (!body.is_empty()).then(|| (body, entry["status"] == "completed"))
        })
        .collect::<Vec<_>>();
    if entries.is_empty() {
        return None;
    }
    Some(Part::Plan(PlanPart {
        input: entries
            .iter()
            .map(|(body, done)| {
                format!("- [{}] {body}", if *done { "x" } else { " " })
            })
            .collect::<Vec<_>>()
            .join("\n"),
        output: Value::Null,
        approval_status: if entries.iter().all(|(_, done)| *done) {
            "success"
        } else {
            "fail"
        }
        .into(),
        time_created: time,
    }))
}

#[allow(
    clippy::cast_precision_loss,
    reason = "Ticks are bounded by the safe integer range"
)]
fn usage(update: &Value) -> Option<Usage> {
    let usage = update.get("usage").filter(|usage| usage.is_object())?;
    let input = count(&usage["inputTokens"]);
    let output = count(&usage["outputTokens"]);
    let total = count(&usage["totalTokens"]);
    let ticks = count(&usage["costUsdTicks"]);
    let cost = (usage["usageIsIncomplete"] != true
        && usage["costIsPartial"] != true
        && ticks > 0)
        .then(|| ticks as f64 / 10_000_000_000.0);
    let models = usage["modelUsage"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, model)| {
            count(&model["totalTokens"]) > 0
                || add(
                    count(&model["inputTokens"]),
                    count(&model["outputTokens"]),
                ) > 0
        })
        .map(|(name, _)| name.clone())
        .collect();
    Some(Usage {
        tokens: Tokens {
            input,
            output,
            reasoning: count(&usage["reasoningTokens"]),
            cache_read: count(&usage["cachedReadTokens"]),
            cache_write: count(&usage["cacheCreationTokens"]),
        },
        total: if total > 0 { total } else { add(input, output) },
        cost,
        models,
    })
}

pub(super) fn canonical(records: &[Value], fallback: i64) -> Vec<usize> {
    let mut surviving = Vec::new();
    let mut starts = Vec::new();
    let mut has_seen = false;
    let mut in_run = false;
    let mut current = None;
    for (index, record) in records.iter().enumerate() {
        let Some(event) = unpack(record, fallback) else {
            in_run = false;
            current = None;
            surviving.push(index);
            continue;
        };
        let kind = text(&event.update["sessionUpdate"]);
        if event.xai
            && kind == "rewind_marker"
            && let Some(target) = event.update["target_prompt_index"]
                .as_u64()
                .filter(|n| *n <= SAFE.unsigned_abs())
                .and_then(|n| usize::try_from(n).ok())
        {
            surviving.truncate(
                starts.get(target).copied().unwrap_or(surviving.len()),
            );
            starts.truncate(target);
            in_run = false;
            current = None;
            continue;
        }
        if !event.xai
            && kind == "user_message_chunk"
            && event.update["_meta"]["hostTurn"] != true
        {
            let prompt = event.update["_meta"]["promptIndex"]
                .as_i64()
                .filter(|n| (0..=SAFE).contains(n));
            if prompt.is_some() {
                has_seen = true;
            }
            let counted = !has_seen || prompt.is_some();
            let new = !in_run
                || ((has_seen || prompt.is_some()) && prompt != current);
            in_run = true;
            if new {
                current = prompt;
                if counted {
                    starts.push(surviving.len());
                }
            }
        } else {
            in_run = false;
            current = None;
        }
        surviving.push(index);
    }
    surviving
}

fn status(value: &Value) -> Option<&'static str> {
    match text(value).to_lowercase().as_str() {
        "completed" => Some("completed"),
        "failed" => Some("error"),
        "in_progress" | "pending" => Some("running"),
        _ => None,
    }
}

fn tool_title(name: &str) -> &str {
    match name {
        "get_command_or_subagent_output" => "task",
        "list_dir" => "list",
        "read_file" => "read",
        "run_terminal_command" => "bash",
        "search_replace" => "edit",
        "todo_write" => "todo",
        "web_fetch" => "web fetch",
        "web_search" => "web search",
        "x_search" => "x search",
        _ => name,
    }
}

fn search_title_tool_name(raw: &str) -> Option<&'static str> {
    let head = raw.split_once(": ").map_or(raw, |(prefix, _)| prefix);
    let normalized = head
        .trim()
        .trim_end_matches(':')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .to_lowercase();
    match normalized.as_str() {
        "x_search" => Some("x_search"),
        "web_search" => Some("web_search"),
        _ => None,
    }
}

fn variant_tool_name(value: &Value) -> Option<&'static str> {
    match string(value)?.as_str() {
        "XSearch" => Some("x_search"),
        "WebSearch" => Some("web_search"),
        _ => None,
    }
}

fn tool_name(update: &Value) -> String {
    if let Some(name) = string(&update["_meta"]["x.ai/tool"]["name"]) {
        return name;
    }
    if let Some(name) = variant_tool_name(&update["rawInput"]["variant"]) {
        return name.into();
    }
    match string(&update["title"]) {
        Some(raw) => search_title_tool_name(&raw).map_or(raw, str::to_owned),
        None => "tool".into(),
    }
}

fn backend_search_query(raw_output: &Value) -> Option<String> {
    if let Some(query) = string(&raw_output["action"]["query"]) {
        return Some(query);
    }
    let raw_input = raw_output["input"].as_str()?;
    let parsed: Value = serde_json::from_str(raw_input).ok()?;
    string(&parsed["query"])
}

fn search_title_prefix(tool: &str) -> Option<&'static str> {
    match tool {
        "web_search" => Some("Web search"),
        "x_search" => Some("X search"),
        _ => None,
    }
}

fn informative_tool_title(raw: &str, tool: &str) -> Option<String> {
    let stripped = if raw.contains(": ") {
        raw.trim()
    } else {
        raw.trim().trim_end_matches(':').trim()
    };
    if stripped.is_empty() {
        return None;
    }
    let normalized = stripped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .to_lowercase();
    let base = tool_title(tool)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .to_lowercase();
    if normalized == tool.to_lowercase() || normalized == base {
        return None;
    }
    Some(stripped.to_owned())
}

fn is_spawn_subagent_tool(tool: &ToolPart) -> bool {
    tool.tool == "spawn_subagent"
        || tool
            .state
            .get("input")
            .and_then(|input| input["variant"].as_str())
            == Some("Task")
}

fn extract_subagent_id_from_output(output: &Value) -> Option<String> {
    let body = match output {
        Value::String(s) => s.as_str(),
        Value::Object(map) => map.get("text").and_then(Value::as_str)?,
        _ => return None,
    };
    body.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("subagent_id:")?;
        let id = rest.trim();
        (!id.is_empty()).then(|| id.to_owned())
    })
}

fn output(update: &Value) -> Option<Value> {
    if let Some(output) = update.get("rawOutput").filter(|v| !v.is_null()) {
        return Some(output.clone());
    }
    let content = update["content"].as_array()?;
    let texts = content
        .iter()
        .map(|item| {
            block_text(if item["type"] == "content" {
                &item["content"]
            } else {
                item
            })
        })
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>();
    Some(if texts.is_empty() {
        Value::Array(content.clone())
    } else {
        texts.join("\n").into()
    })
}

fn tool(update: &Value, call: String, time: i64) -> (Part, bool) {
    let native = &update["_meta"]["x.ai/tool"];
    let has_native_name = string(&native["name"]).is_some();
    let name = tool_name(update);
    let display_title = if has_native_name {
        tool_title(&name).into()
    } else {
        string(&update["title"])
            .and_then(|raw| informative_tool_title(&raw, &name))
            .unwrap_or_else(|| tool_title(&name).into())
    };
    let mut metadata = Map::new();
    if let Some(kind) = native
        .get("kind")
        .filter(|kind| kind.is_string())
        .or_else(|| update.get("kind").filter(|kind| kind.is_string()))
    {
        metadata.insert("kind".into(), kind.clone());
    }
    if let Some(locations) = update.get("locations") {
        metadata.insert("locations".into(), locations.clone());
    }
    (
        Part::Tool(Box::new(ToolPart {
            subagent_type: None,
            title: display_title,
            tool: name,
            call_id: call,
            state: Map::from_iter([
                (
                    "status".into(),
                    status(&update["status"]).unwrap_or("running").into(),
                ),
                (
                    "input".into(),
                    update.get("rawInput").cloned().unwrap_or_default(),
                ),
                ("output".into(), Value::Null),
                ("metadata".into(), metadata.into()),
            ]),
            time_created: time,
            nickname: None,
            subagent_id: None,
        })),
        has_native_name,
    )
}

struct SpawnEvent {
    message_index: Option<usize>,
    child_id: String,
    subagent_type: Option<String>,
    description: Option<String>,
    tool_call_id: Option<String>,
}

#[derive(Default)]
struct Builder {
    session_id: String,
    messages: Vec<Message>,
    model: Option<String>,
    mode: Option<String>,
    active: Option<usize>,
    user_prompt: Option<i64>,
    assistant_prompt: Option<String>,
    latest_plan: Option<(usize, usize)>,
    tools: HashMap<String, (usize, usize)>,
    native_tools: HashSet<String>,
    subtargets: Vec<String>,
    spawns: Vec<SpawnEvent>,
}

impl Builder {
    fn message(&mut self, role: &str, id: String, event: &Event) -> usize {
        let mut message = Message::new(id, role, event.time, Vec::new());
        message.inferred_time = event.inferred;
        if role == "assistant" {
            message.agent = Some("grok".into());
            message.provider = Some("xai".into());
            message.model = self.model.clone().map(Value::String);
            message.mode.clone_from(&self.mode);
        }
        self.messages.push(message);
        self.messages.len() - 1
    }

    fn active(&self, role: &str) -> Option<usize> {
        self.active
            .filter(|index| self.messages[*index].role == role)
    }

    fn xai(&mut self, kind: &str, update: &Value) {
        match kind {
            "model_changed" | "model_auto_switched" => {
                let key = if kind == "model_changed" {
                    "model_id"
                } else {
                    "new_model_id"
                };
                if let Some(model) = string(&update[key]) {
                    self.model = Some(model);
                }
            }
            "subagent_spawned" => {
                let Some(child_id) = string(&update["child_session_id"])
                    .or_else(|| string(&update["subagent_id"]))
                else {
                    return;
                };
                if child_id != self.session_id
                    && !self.subtargets.contains(&child_id)
                {
                    self.subtargets.push(child_id.clone());
                }
                self.spawns.push(SpawnEvent {
                    message_index: self.active("assistant"),
                    child_id,
                    subagent_type: string(&update["subagent_type"]),
                    description: string(&update["description"]),
                    tool_call_id: string(&update["tool_call_id"])
                        .or_else(|| string(&update["toolCallId"])),
                });
            }
            "turn_completed" => self.turn(update),
            _ => {}
        }
    }

    fn turn(&mut self, update: &Value) {
        let Some(usage) = usage(update) else {
            return;
        };
        let model = match usage.models.as_slice() {
            [model] => Some(model.clone()),
            _ => self.model.clone(),
        };
        let assistant = |message: &Message| message.role == "assistant";
        let Some(index) = self
            .messages
            .iter()
            .rposition(|message| {
                assistant(message) && message.tokens.is_empty()
            })
            .or_else(|| {
                self.messages.iter().rposition(|message| {
                    assistant(message)
                        && message.model.as_ref().and_then(Value::as_str)
                            == model.as_deref()
                })
            })
        else {
            return;
        };
        let message = &mut self.messages[index];
        if message.tokens.is_empty() {
            if message.model.is_none() {
                message.model = model.map(Value::String);
            }
            if let Some(cost) = usage.cost {
                message.cost = crate::compat::json::float(cost);
            }
        } else if let Some(cost) = usage.cost {
            message.cost = crate::compat::json::float(
                message.cost.as_f64().unwrap_or_default() + cost,
            );
        }
        usage.tokens.add_to(&mut message.tokens);
    }

    fn tool_update(&mut self, update: &Value) {
        let Some(&(index, position)) = string(&update["toolCallId"])
            .and_then(|call| self.tools.get(&call))
        else {
            return;
        };
        let Part::Tool(tool) = &mut self.messages[index].parts[position] else {
            return;
        };
        let was_backend = tool
            .state
            .get("input")
            .is_some_and(|v| v["backend"] == true);
        if let Some(input) = update.get("rawInput") {
            tool.state.insert("input".into(), input.clone());
        }
        if !self.native_tools.contains(&tool.call_id)
            && let Some(variant_name) =
                variant_tool_name(&update["rawInput"]["variant"])
        {
            let old_default = tool_title(&tool.tool).to_owned();
            tool.tool = variant_name.into();
            if tool.title == old_default {
                tool.title = tool_title(&tool.tool).into();
            }
        }
        let is_backend = was_backend
            || matches!(tool.tool.as_str(), "x_search" | "web_search")
            || tool
                .state
                .get("input")
                .is_some_and(|v| v["backend"] == true);
        if is_backend {
            let updated_title = string(&update["title"])
                .and_then(|raw_title| {
                    informative_tool_title(&raw_title, &tool.tool)
                })
                .or_else(|| {
                    let prefix = search_title_prefix(&tool.tool)?;
                    let query = backend_search_query(&update["rawOutput"])?;
                    Some(format!("{prefix}: {query}"))
                });
            if let Some(updated_title) = updated_title {
                tool.title = updated_title;
            }
        }
        let status = status(&update["status"]);
        if let Some(status) = status {
            tool.state.insert("status".into(), status.into());
        }
        if let Some(output) = output(update) {
            if tool.subagent_id.is_none()
                && is_spawn_subagent_tool(tool)
                && let Some(subagent_id) =
                    extract_subagent_id_from_output(&output)
            {
                tool.subagent_id = Some(subagent_id);
            }
            let key = if status == Some("error") {
                "error"
            } else {
                "output"
            };
            tool.state.insert(key.into(), output);
        }
        let metadata = tool
            .state
            .entry("metadata")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(metadata) = metadata.as_object_mut() {
            for key in ["kind", "locations"] {
                if let Some(value) = update.get(key) {
                    metadata.insert(key.into(), value.clone());
                }
            }
        }
    }

    fn attach_subagents(&mut self) {
        let mut message_children: Vec<Vec<String>> =
            vec![Vec::new(); self.messages.len()];
        let mut linked = vec![false; self.spawns.len()];

        for (spawn_idx, spawn) in self.spawns.iter().enumerate() {
            if let Some(mi) = spawn.message_index
                && !message_children[mi].contains(&spawn.child_id)
            {
                message_children[mi].push(spawn.child_id.clone());
            }
            if let Some(call_id) = &spawn.tool_call_id
                && let Some(&(mi, pi)) = self.tools.get(call_id)
                && let Part::Tool(tool) = &mut self.messages[mi].parts[pi]
            {
                if tool.subagent_id.is_none() {
                    tool.subagent_id = Some(spawn.child_id.clone());
                }
                if tool.subagent_type.is_none() {
                    tool.subagent_type.clone_from(&spawn.subagent_type);
                }
                linked[spawn_idx] = true;
                continue;
            }
            if let Some(mi) = spawn.message_index
                && let Some(Part::Tool(tool)) =
                    self.messages[mi].parts.iter_mut().find(|part| match part {
                        Part::Tool(tool) => {
                            tool.subagent_id.as_deref()
                                == Some(spawn.child_id.as_str())
                        }
                        _ => false,
                    })
            {
                if tool.subagent_type.is_none() {
                    tool.subagent_type.clone_from(&spawn.subagent_type);
                }
                linked[spawn_idx] = true;
            }
        }

        // Parallel `spawn_subagent` calls can emit `subagent_spawned` out of
        // call order, so match by description before falling back to order.
        for (spawn_idx, spawn) in self.spawns.iter().enumerate() {
            if linked[spawn_idx] {
                continue;
            }
            let (Some(mi), Some(desc)) =
                (spawn.message_index, spawn.description.as_deref())
            else {
                continue;
            };
            if let Some(Part::Tool(tool)) =
                self.messages[mi].parts.iter_mut().find(|part| match part {
                    Part::Tool(tool) => {
                        tool.subagent_id.is_none()
                            && is_spawn_subagent_tool(tool)
                            && tool
                                .state
                                .get("input")
                                .and_then(|input| string(&input["description"]))
                                .as_deref()
                                == Some(desc)
                    }
                    _ => false,
                })
            {
                tool.subagent_id = Some(spawn.child_id.clone());
                if tool.subagent_type.is_none() {
                    tool.subagent_type.clone_from(&spawn.subagent_type);
                }
                linked[spawn_idx] = true;
            }
        }

        for (spawn_idx, spawn) in self.spawns.iter().enumerate() {
            if linked[spawn_idx] {
                continue;
            }
            let Some(mi) = spawn.message_index else {
                continue;
            };
            if let Some(Part::Tool(tool)) =
                self.messages[mi].parts.iter_mut().find(|part| match part {
                    Part::Tool(tool) => {
                        tool.subagent_id.is_none()
                            && is_spawn_subagent_tool(tool)
                    }
                    _ => false,
                })
            {
                tool.subagent_id = Some(spawn.child_id.clone());
                if tool.subagent_type.is_none() {
                    tool.subagent_type.clone_from(&spawn.subagent_type);
                }
            }
        }

        for (message, children) in
            self.messages.iter_mut().zip(message_children)
        {
            if children.len() == 1 && message.subagent_id.is_none() {
                message.subagent_id = children.into_iter().next();
            }
        }
    }

    fn user(&mut self, session: &str, event: &Event) {
        let update = event.update;
        if update["_meta"]["hostTurn"] == true {
            return;
        }
        let Some(part) = part(&update["content"], event.time) else {
            return;
        };
        let prompt = prompt_index(&update["_meta"]["promptIndex"]);
        let index = self
            .active("user")
            .filter(|_| {
                prompt.is_none()
                    || self.user_prompt.is_none()
                    || prompt == self.user_prompt
            })
            .unwrap_or_else(|| {
                let id = string(&event.params["_meta"]["eventId"])
                    .unwrap_or_else(|| {
                        format!("{session}-user-{}", event.time)
                    });
                self.message("user", id, event)
            });
        let parts = &mut self.messages[index].parts;
        match (parts.last_mut(), part) {
            (Some(Part::Text(last)), Part::Text(part)) => {
                last.text.push_str(&part.text);
            }
            (_, part) => parts.push(part),
        }
        self.active = Some(index);
        self.user_prompt = prompt;
        self.assistant_prompt = None;
        self.latest_plan = None;
    }

    fn assistant(&mut self, session: &str, kind: &str, event: &Event) {
        let update = event.update;
        let (part, native_tool) = match kind {
            "agent_message_chunk" | "agent_thought_chunk" => {
                let body = block_text(&update["content"]);
                if !visible(body) {
                    return;
                }
                let body = TextPart {
                    text: body.into(),
                    time_created: event.time,
                };
                (
                    if kind == "agent_message_chunk" {
                        Part::Text(body)
                    } else {
                        Part::Reasoning(body)
                    },
                    false,
                )
            }
            "plan" => match plan(update, event.time) {
                Some(part) => (part, false),
                None => return,
            },
            "tool_call" => match string(&update["toolCallId"]) {
                Some(call) => tool(update, call, event.time),
                None => return,
            },
            _ => return,
        };
        let meta = &event.params["_meta"];
        let prompt = string(&meta["promptId"]);
        let reuse = self.active("assistant").filter(|_| {
            !(prompt.is_some()
                && self.assistant_prompt.is_some()
                && prompt != self.assistant_prompt)
        });
        let index = reuse.unwrap_or_else(|| {
            self.latest_plan = None;
            let id = prompt
                .clone()
                .or_else(|| string(&meta["eventId"]))
                .unwrap_or_else(|| {
                    format!("{session}-assistant-{}", event.time)
                });
            self.message("assistant", id, event)
        });
        self.assistant_prompt =
            prompt.or_else(|| reuse.and_then(|_| self.assistant_prompt.take()));
        self.active = Some(index);
        self.user_prompt = None;
        if matches!(part, Part::Plan(_)) {
            if let Some((plan, position)) = self.latest_plan {
                self.messages[plan].parts[position] = part;
                return;
            }
            self.latest_plan = Some((index, self.messages[index].parts.len()));
        }
        let message = &mut self.messages[index];
        match (message.parts.last_mut(), &part) {
            (Some(Part::Text(last)), Part::Text(part))
            | (Some(Part::Reasoning(last)), Part::Reasoning(part)) => {
                last.text.push_str(&part.text);
                return;
            }
            _ => {}
        }
        if let Part::Tool(tool) = &part {
            self.tools
                .insert(tool.call_id.clone(), (index, message.parts.len()));
            if native_tool {
                self.native_tools.insert(tool.call_id.clone());
            }
            message.mode = Some("tool".into());
        } else if message.mode.is_none() {
            message.mode.clone_from(&self.mode);
        }
        if message.model.is_none() {
            message.model = self.model.clone().map(Value::String);
        }
        message.parts.push(part);
    }
}

#[derive(Default)]
struct StatsAccumulator {
    tokens: Tokens,
    total: i64,
    cost: Option<f64>,
}

impl StatsAccumulator {
    fn visit_event(&mut self, event: &Event<'_>) {
        if !event.xai || event.update["sessionUpdate"] != "turn_completed" {
            return;
        }
        let Some(usage) = usage(event.update) else {
            return;
        };
        self.tokens.input = add(self.tokens.input, usage.tokens.input);
        self.tokens.output = add(self.tokens.output, usage.tokens.output);
        self.tokens.cache_read =
            add(self.tokens.cache_read, usage.tokens.cache_read);
        self.tokens.cache_write =
            add(self.tokens.cache_write, usage.tokens.cache_write);
        self.total = add(self.total, usage.total);
        if let Some(recorded) = usage.cost {
            *self.cost.get_or_insert(0.0) += recorded;
        }
    }

    fn finish(self, message_count: usize) -> Stats {
        let mut stats = Stats {
            message_count,
            total_input_tokens: self.tokens.input.into(),
            total_output_tokens: self.tokens.output.into(),
            total_tokens: Some(self.total.into()),
            total_cache_read_tokens: u64::try_from(self.tokens.cache_read)
                .unwrap_or(0),
            total_cache_write_tokens: u64::try_from(self.tokens.cache_write)
                .unwrap_or(0),
            has_recorded_cost: self.cost.is_some(),
            ..Stats::default()
        };
        if let Some(cost) = self.cost {
            stats.total_cost = crate::compat::json::float(cost);
        }
        for (key, value) in [
            ("total_cache_read_tokens", self.tokens.cache_read),
            ("total_cache_create_tokens", self.tokens.cache_write),
        ] {
            if value > 0 {
                stats.extra.insert(key.into(), value.into());
            }
        }
        stats
    }
}

fn stats(records: &[Value], fallback: i64, messages: &[Message]) -> Stats {
    let mut acc = StatsAccumulator::default();
    for record in records {
        if let Some(event) = unpack(record, fallback) {
            acc.visit_event(&event);
        }
    }
    acc.finish(messages.len())
}

pub struct Metadata {
    pub message_count: usize,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub subtargets: Vec<String>,
}

fn is_visible(value: &str) -> bool {
    if value.contains('<') {
        !crate::providers::text::clean(value).is_empty()
    } else {
        !value.trim().is_empty()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TagMatch {
    None,
    Prefix,
    Full,
}

const fn is_ascii_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn classify_open_tag(after_lt: &[u8], is_user: bool) -> TagMatch {
    const TAGS: &[&[u8]] = &[
        b"command-message",
        b"command-name",
        b"local-command-caveat",
        b"local-command-stdout",
        b"system-reminder",
        b"command-args",
    ];
    const USER_TAGS: &[&[u8]] =
        &[b"t3_code_instructions", b"runtime_info", b"user_request"];
    let rest = after_lt.strip_prefix(b"/").unwrap_or(after_lt);
    if rest.is_empty() {
        return TagMatch::Prefix;
    }
    let mut prefix = false;
    for &tag in TAGS
        .iter()
        .chain(if is_user { USER_TAGS } else { &[] }.iter())
    {
        if rest.len() > tag.len() {
            if rest[..tag.len()].eq_ignore_ascii_case(tag)
                && !is_ascii_word(rest[tag.len()])
            {
                return TagMatch::Full;
            }
        } else if rest.eq_ignore_ascii_case(&tag[..rest.len()]) {
            prefix = true;
        }
    }
    if prefix {
        TagMatch::Prefix
    } else {
        TagMatch::None
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ActiveStream {
    #[default]
    None,
    UserText,
    AgentText,
    AgentThought,
}

#[derive(Default)]
struct TagOverlap {
    stream: ActiveStream,
    user_prompt: Option<i64>,
    assistant_prompt: Option<String>,
    tail: String,
}

impl TagOverlap {
    fn reset(&mut self) {
        self.stream = ActiveStream::None;
        self.user_prompt = None;
        self.assistant_prompt = None;
        self.tail.clear();
    }

    fn select_user(&mut self, prompt_index: Option<i64>) {
        let same = self.stream == ActiveStream::UserText
            && (prompt_index.is_none()
                || self.user_prompt.is_none()
                || prompt_index == self.user_prompt);
        if !same {
            self.tail.clear();
        }
        self.stream = ActiveStream::UserText;
        self.user_prompt = prompt_index;
        self.assistant_prompt = None;
    }

    fn select_assistant(
        &mut self,
        stream: ActiveStream,
        prompt_id: Option<&str>,
    ) {
        let same = self.stream == stream
            && !(prompt_id.is_some()
                && self.assistant_prompt.is_some()
                && prompt_id != self.assistant_prompt.as_deref());
        if !same {
            self.tail.clear();
        }
        self.stream = stream;
        self.user_prompt = None;
        if let Some(pid) = prompt_id {
            self.assistant_prompt = Some(pid.to_owned());
        } else if !same {
            self.assistant_prompt = None;
        }
    }

    /// Checks whether `body` (together with any trailing `<...` prefix carried
    /// from the immediately preceding chunk in the same text part) forms one of
    /// `providers::text::clean`'s stripped tags (or user-side T3 wrapper tags).
    fn check(&mut self, body: &str, is_user: bool) -> bool {
        let bytes = body.as_bytes();
        if !self.tail.is_empty() {
            let tail_bytes = self.tail.as_bytes();
            let take = bytes.len().min(24);
            let mut combined = [0u8; 64];
            let tail_len = tail_bytes.len().min(32);
            combined[..tail_len].copy_from_slice(&tail_bytes[..tail_len]);
            combined[tail_len..tail_len + take].copy_from_slice(&bytes[..take]);
            let total = tail_len + take;
            match classify_open_tag(&combined[1..total], is_user) {
                TagMatch::Full => return true,
                TagMatch::Prefix => {
                    self.tail.push_str(body);
                    return false;
                }
                TagMatch::None => self.tail.clear(),
            }
        }
        for (idx, &byte) in bytes.iter().enumerate() {
            if byte != b'<' {
                continue;
            }
            match classify_open_tag(&bytes[idx + 1..], is_user) {
                TagMatch::Full => return true,
                TagMatch::Prefix => {
                    self.tail.clear();
                    self.tail.push_str(&body[idx..]);
                    return false;
                }
                TagMatch::None => {}
            }
        }
        false
    }
}

struct NonEmptyStrBoolSeed;

impl<'de> serde::de::DeserializeSeed<'de> for NonEmptyStrBoolSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = bool;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_str<E>(self, v: &str) -> Result<bool, E> {
                Ok(!v.is_empty())
            }

            ignore_other!(false, int, bool, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct BoolTrueSeed;

impl<'de> serde::de::DeserializeSeed<'de> for BoolTrueSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = bool;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_bool<E>(self, v: bool) -> Result<bool, E> {
                Ok(v)
            }

            ignore_other!(false, int, str, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct OptI64Seed;

impl<'de> serde::de::DeserializeSeed<'de> for OptI64Seed {
    type Value = Option<i64>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<i64>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(Some(v))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(i64::try_from(v).ok())
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut parsed = None;
                let mut entries = 0usize;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    entries += 1;
                    if entries == 1
                        && key.as_ref() == "$serde_json::private::Number"
                    {
                        if let Some(raw) = map.next_value_seed(OptStrSeed)? {
                            parsed = raw.parse::<i64>().ok();
                        }
                    } else {
                        parsed = None;
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(parsed)
            }

            ignore_other!(None, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct OptU64Seed;

impl<'de> serde::de::DeserializeSeed<'de> for OptU64Seed {
    type Value = Option<u64>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<u64>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(Some(v))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(u64::try_from(v).ok())
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut parsed = None;
                let mut entries = 0usize;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    entries += 1;
                    if entries == 1
                        && key.as_ref() == "$serde_json::private::Number"
                    {
                        if let Some(raw) = map.next_value_seed(OptStrSeed)? {
                            parsed = raw.parse::<u64>().ok();
                        }
                    } else {
                        parsed = None;
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(parsed)
            }

            ignore_other!(None, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct ScanContent<'a> {
    kind: Option<std::borrow::Cow<'a, str>>,
    text: Option<std::borrow::Cow<'a, str>>,
    resource_text: Option<std::borrow::Cow<'a, str>>,
    has_url: bool,
    has_mime: bool,
    has_data: bool,
}

impl ScanContent<'_> {
    fn block_text(&self) -> &str {
        if self.kind.as_deref() == Some("text") {
            self.text.as_deref().unwrap_or("")
        } else {
            self.resource_text.as_deref().unwrap_or("")
        }
    }

    fn is_image(&self) -> bool {
        self.kind.as_deref() == Some("image")
            && ((self.has_data && self.has_mime) || self.has_url)
    }
}

struct FieldStrSeed(&'static str);

impl<'de> serde::de::DeserializeSeed<'de> for FieldStrSeed {
    type Value = Option<std::borrow::Cow<'de, str>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V(&'static str);
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<std::borrow::Cow<'de, str>>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut value = None;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    if key.as_ref() == self.0 {
                        value = map.next_value_seed(OptStrSeed)?;
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(value)
            }

            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V(self.0))
    }
}

struct ScanContentSeed;

impl<'de> serde::de::DeserializeSeed<'de> for ScanContentSeed {
    type Value = ScanContent<'de>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = ScanContent<'de>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a content object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = ScanContent::default();
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "type" => out.kind = map.next_value_seed(OptStrSeed)?,
                        "text" => out.text = map.next_value_seed(OptStrSeed)?,
                        "resource" => {
                            out.resource_text =
                                map.next_value_seed(FieldStrSeed("text"))?;
                        }
                        "uri" | "url" => {
                            out.has_url |=
                                map.next_value_seed(NonEmptyStrBoolSeed)?;
                        }
                        "mimeType" | "mime_type" => {
                            out.has_mime |=
                                map.next_value_seed(NonEmptyStrBoolSeed)?;
                        }
                        "data" => {
                            out.has_data =
                                map.next_value_seed(NonEmptyStrBoolSeed)?;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }

            ignore_other!(ScanContent::default(), int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct PlanEntriesSeed;

impl<'de> serde::de::DeserializeSeed<'de> for PlanEntriesSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = bool;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("plan entries")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<bool, A::Error> {
                let mut any = false;
                while let Some(content) =
                    seq.next_element_seed(FieldStrSeed("content"))?
                {
                    any |= content.is_some_and(|s| is_visible(&s));
                }
                Ok(any)
            }

            ignore_other!(false, int, bool, str, map);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct ScanUpdateMeta {
    host_turn: bool,
    prompt_index: Option<i64>,
}

struct ScanUpdateMetaSeed;

impl<'de> serde::de::DeserializeSeed<'de> for ScanUpdateMetaSeed {
    type Value = ScanUpdateMeta;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = ScanUpdateMeta;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("update metadata")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = ScanUpdateMeta::default();
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "hostTurn" => {
                            out.host_turn =
                                map.next_value_seed(BoolTrueSeed)?;
                        }
                        "promptIndex" => {
                            out.prompt_index =
                                map.next_value_seed(OptI64Seed)?;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }

            ignore_other!(ScanUpdateMeta::default(), int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct ScanUpdate<'a> {
    kind: Option<std::borrow::Cow<'a, str>>,
    target_prompt_index: Option<u64>,
    model_id: Option<std::borrow::Cow<'a, str>>,
    new_model_id: Option<std::borrow::Cow<'a, str>>,
    child_session_id: Option<std::borrow::Cow<'a, str>>,
    subagent_id: Option<std::borrow::Cow<'a, str>>,
    tool_call_id: Option<std::borrow::Cow<'a, str>>,
    meta: ScanUpdateMeta,
    content: ScanContent<'a>,
    has_plan_entries: bool,
}

struct ScanUpdateSeed;

impl<'de> serde::de::DeserializeSeed<'de> for ScanUpdateSeed {
    type Value = Option<ScanUpdate<'de>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<ScanUpdate<'de>>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("an update object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = ScanUpdate::default();
                let mut is_number = false;
                let mut entries = 0usize;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    entries += 1;
                    if entries == 1
                        && key.as_ref() == "$serde_json::private::Number"
                    {
                        is_number = true;
                        map.next_value::<serde::de::IgnoredAny>()?;
                        continue;
                    }
                    is_number = false;
                    match key.as_ref() {
                        "sessionUpdate" => {
                            out.kind = map.next_value_seed(OptStrSeed)?;
                        }
                        "target_prompt_index" => {
                            out.target_prompt_index =
                                map.next_value_seed(OptU64Seed)?;
                        }
                        "model_id" => {
                            out.model_id = map.next_value_seed(OptStrSeed)?;
                        }
                        "new_model_id" => {
                            out.new_model_id =
                                map.next_value_seed(OptStrSeed)?;
                        }
                        "child_session_id" => {
                            out.child_session_id =
                                map.next_value_seed(OptStrSeed)?;
                        }
                        "subagent_id" => {
                            out.subagent_id =
                                map.next_value_seed(OptStrSeed)?;
                        }
                        "toolCallId" => {
                            out.tool_call_id =
                                map.next_value_seed(OptStrSeed)?;
                        }
                        "_meta" => {
                            out.meta =
                                map.next_value_seed(ScanUpdateMetaSeed)?;
                        }
                        "content"
                            if out.kind.as_deref().is_none_or(|k| {
                                matches!(
                                    k,
                                    "user_message_chunk"
                                        | "agent_message_chunk"
                                        | "agent_thought_chunk"
                                )
                            }) =>
                        {
                            out.content =
                                map.next_value_seed(ScanContentSeed)?;
                        }
                        "entries"
                            if out
                                .kind
                                .as_deref()
                                .is_none_or(|k| k == "plan") =>
                        {
                            out.has_plan_entries =
                                map.next_value_seed(PlanEntriesSeed)?;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok((!is_number).then_some(out))
            }

            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct ScanParams<'a> {
    prompt_id: Option<std::borrow::Cow<'a, str>>,
    update: Option<ScanUpdate<'a>>,
}

struct ScanParamsSeed;

impl<'de> serde::de::DeserializeSeed<'de> for ScanParamsSeed {
    type Value = Option<ScanParams<'de>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<ScanParams<'de>>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a params object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = ScanParams::default();
                let mut is_number = false;
                let mut entries = 0usize;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    entries += 1;
                    if entries == 1
                        && key.as_ref() == "$serde_json::private::Number"
                    {
                        is_number = true;
                        map.next_value::<serde::de::IgnoredAny>()?;
                        continue;
                    }
                    is_number = false;
                    match key.as_ref() {
                        "_meta" => {
                            out.prompt_id =
                                map.next_value_seed(FieldStrSeed("promptId"))?;
                        }
                        "update" => {
                            out.update = map.next_value_seed(ScanUpdateSeed)?;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok((!is_number).then_some(out))
            }

            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct ScanRecord<'a> {
    xai: bool,
    prompt_id: Option<std::borrow::Cow<'a, str>>,
    update: Option<ScanUpdate<'a>>,
}

fn parse_scan_record(bytes: &[u8]) -> Option<ScanRecord<'_>> {
    struct V;
    impl<'de> serde::de::Visitor<'de> for V {
        type Value = ScanRecord<'de>;

        fn expecting(
            &self,
            formatter: &mut std::fmt::Formatter<'_>,
        ) -> std::fmt::Result {
            formatter.write_str("a JSON object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut xai = false;
            let mut params: Option<ScanParams<'de>> = None;
            let mut top_prompt_id = None;
            let mut top_update = None;
            while let Some(key) = map.next_key_seed(KeySeed)? {
                match key.as_ref() {
                    "method" => {
                        xai = map
                            .next_value_seed(OptStrSeed)?
                            .is_some_and(|m| m.as_ref() == XAI);
                    }
                    "params" => {
                        params = map.next_value_seed(ScanParamsSeed)?;
                    }
                    "_meta" => {
                        top_prompt_id =
                            map.next_value_seed(FieldStrSeed("promptId"))?;
                    }
                    "update" => {
                        top_update = map.next_value_seed(ScanUpdateSeed)?;
                    }
                    _ => {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
            }
            let (prompt_id, update) = match params {
                Some(params) => (params.prompt_id, params.update),
                None => (top_prompt_id, top_update),
            };
            Ok(ScanRecord {
                xai,
                prompt_id,
                update,
            })
        }
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.trim_start_matches([' ', '\t', '\n', '\r']);
    if !text.starts_with('{') {
        return None;
    }
    let mut de = serde_json::Deserializer::from_str(text);
    let record = serde::Deserializer::deserialize_map(&mut de, V).ok()?;
    de.end().ok()?;
    Some(record)
}

fn scan_record_from_value(record: &Value) -> ScanRecord<'static> {
    let params = record
        .get("params")
        .filter(|params| params.is_object())
        .unwrap_or(record);
    let opt =
        |v: &Value| v.as_str().map(|s| std::borrow::Cow::Owned(s.to_owned()));
    let update = params.get("update").filter(|u| u.is_object()).map(|u| {
        let content = &u["content"];
        let scan_content = if content.is_object() {
            ScanContent {
                kind: opt(&content["type"]),
                text: opt(&content["text"]),
                resource_text: opt(&content["resource"]["text"]),
                has_url: content["uri"].as_str().is_some_and(|s| !s.is_empty())
                    || content["url"].as_str().is_some_and(|s| !s.is_empty()),
                has_mime: content["mimeType"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
                    || content["mime_type"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty()),
                has_data: content["data"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty()),
            }
        } else {
            ScanContent::default()
        };
        let has_plan_entries = u["entries"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| is_visible(text(&entry["content"])))
        });
        ScanUpdate {
            kind: opt(&u["sessionUpdate"]),
            target_prompt_index: u["target_prompt_index"].as_u64(),
            model_id: opt(&u["model_id"]),
            new_model_id: opt(&u["new_model_id"]),
            child_session_id: opt(&u["child_session_id"]),
            subagent_id: opt(&u["subagent_id"]),
            tool_call_id: opt(&u["toolCallId"]),
            meta: ScanUpdateMeta {
                host_turn: u["_meta"]["hostTurn"] == true,
                prompt_index: u["_meta"]["promptIndex"].as_i64(),
            },
            content: scan_content,
            has_plan_entries,
        }
    });
    ScanRecord {
        xai: record["method"] == XAI,
        prompt_id: opt(&params["_meta"]["promptId"]),
        update,
    }
}

fn trimmed_nonempty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

enum ScanEvent {
    Model(String),
    Subagent(String),
    User {
        prompt_index: Option<i64>,
        prompt_text: Option<String>,
    },
    Assistant {
        prompt_id: Option<String>,
    },
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PartVisibility {
    #[default]
    Buffering,
    Tagged,
    Guaranteed,
}

#[derive(Default)]
struct ScanState {
    need_prompt: bool,
    prompt_at: Option<usize>,
    events: Vec<ScanEvent>,
    stream: ActiveStream,
    prompt_index: Option<i64>,
    prompt_id: Option<String>,
    buf: String,
    visibility: PartVisibility,
    overlap: TagOverlap,
    had_empty_assistant: bool,
    saw_turn_completed: bool,
}

impl ScanState {
    fn is_same_user(&self, prompt_index: Option<i64>) -> bool {
        self.stream == ActiveStream::UserText
            && (prompt_index.is_none()
                || self.prompt_index.is_none()
                || prompt_index == self.prompt_index)
    }

    fn is_same_assistant(
        &self,
        stream: ActiveStream,
        prompt_id: Option<&str>,
    ) -> bool {
        self.stream == stream
            && !(prompt_id.is_some()
                && self.prompt_id.is_some()
                && prompt_id != self.prompt_id.as_deref())
    }

    fn flush_pending(&mut self) {
        let stream = std::mem::replace(&mut self.stream, ActiveStream::None);
        let prompt_index = self.prompt_index.take();
        let prompt_id = self.prompt_id.take();
        let visibility =
            std::mem::replace(&mut self.visibility, PartVisibility::Buffering);
        self.overlap.reset();
        match stream {
            ActiveStream::None => {}
            ActiveStream::UserText => {
                if visibility == PartVisibility::Guaranteed {
                    self.buf.clear();
                    self.events.push(ScanEvent::User {
                        prompt_index,
                        prompt_text: None,
                    });
                    return;
                }
                let cleaned = if visibility == PartVisibility::Tagged {
                    crate::providers::text::clean_user(&self.buf)
                } else {
                    self.buf.clone()
                };
                self.buf.clear();
                if cleaned.trim().is_empty() {
                    return;
                }
                let prompt_text =
                    if self.need_prompt && self.prompt_at.is_none() {
                        let found = title(&cleaned);
                        if found.is_some() {
                            self.prompt_at = Some(self.events.len());
                        }
                        found
                    } else {
                        None
                    };
                self.events.push(ScanEvent::User {
                    prompt_index,
                    prompt_text,
                });
            }
            ActiveStream::AgentText | ActiveStream::AgentThought => {
                if visibility == PartVisibility::Guaranteed {
                    self.buf.clear();
                    self.events.push(ScanEvent::Assistant { prompt_id });
                    return;
                }
                let visible_after_clean =
                    if visibility == PartVisibility::Tagged {
                        !crate::providers::text::clean(&self.buf).is_empty()
                    } else {
                        !self.buf.trim().is_empty()
                    };
                self.buf.clear();
                if visible_after_clean {
                    self.events.push(ScanEvent::Assistant { prompt_id });
                } else {
                    self.had_empty_assistant = true;
                }
            }
        }
    }

    fn push_user(&mut self, prompt_index: Option<i64>, body: &str) {
        if !self.is_same_user(prompt_index) {
            self.flush_pending();
            self.stream = ActiveStream::UserText;
        }
        self.prompt_index = prompt_index;
        self.overlap.select_user(prompt_index);
        let capture_prompt = self.need_prompt && self.prompt_at.is_none();
        if !capture_prompt && self.visibility == PartVisibility::Guaranteed {
            return;
        }
        if self.overlap.check(body, true) {
            self.visibility = PartVisibility::Tagged;
        }
        if !capture_prompt
            && self.visibility == PartVisibility::Buffering
            && self.overlap.tail.is_empty()
            && !body.contains('<')
            && !body.trim().is_empty()
        {
            self.visibility = PartVisibility::Guaranteed;
            self.buf.clear();
        } else {
            self.buf.push_str(body);
        }
    }

    fn push_assistant(
        &mut self,
        stream: ActiveStream,
        prompt_id: Option<String>,
        body: &str,
    ) {
        if self.is_same_assistant(stream, prompt_id.as_deref()) {
            if prompt_id.is_some() {
                self.prompt_id = prompt_id;
            }
        } else {
            self.flush_pending();
            self.stream = stream;
            self.prompt_id = prompt_id;
        }
        self.overlap
            .select_assistant(stream, self.prompt_id.as_deref());
        if self.visibility == PartVisibility::Guaranteed {
            return;
        }
        if self.overlap.check(body, false) {
            self.visibility = PartVisibility::Tagged;
        }
        if self.visibility == PartVisibility::Buffering
            && self.overlap.tail.is_empty()
            && !body.contains('<')
            && !body.trim().is_empty()
        {
            self.visibility = PartVisibility::Guaranteed;
            self.buf.clear();
        } else {
            self.buf.push_str(body);
        }
    }

    fn push_event(
        &mut self,
        record: &ScanRecord<'_>,
        update: &ScanUpdate<'_>,
        kind: &str,
    ) {
        if record.xai {
            match kind {
                "model_changed" => {
                    if let Some(model) =
                        trimmed_nonempty(update.model_id.as_deref())
                    {
                        self.events.push(ScanEvent::Model(model));
                    }
                }
                "model_auto_switched" => {
                    if let Some(model) =
                        trimmed_nonempty(update.new_model_id.as_deref())
                    {
                        self.events.push(ScanEvent::Model(model));
                    }
                }
                "subagent_spawned" => {
                    if let Some(child) =
                        trimmed_nonempty(update.child_session_id.as_deref())
                            .or_else(|| {
                                trimmed_nonempty(update.subagent_id.as_deref())
                            })
                    {
                        self.events.push(ScanEvent::Subagent(child));
                    }
                }
                "turn_completed" => {
                    self.saw_turn_completed = true;
                }
                _ => {}
            }
            return;
        }
        match kind {
            "user_message_chunk" if !update.meta.host_turn => {
                let prompt_index = update
                    .meta
                    .prompt_index
                    .filter(|n| n.unsigned_abs() <= SAFE.unsigned_abs());
                if update.content.is_image() {
                    self.flush_pending();
                    self.events.push(ScanEvent::User {
                        prompt_index,
                        prompt_text: None,
                    });
                } else {
                    let body = update.content.block_text();
                    if !is_visible(body) {
                        return;
                    }
                    self.push_user(prompt_index, body);
                }
            }
            "agent_message_chunk" | "agent_thought_chunk" => {
                let body = update.content.block_text();
                if !is_visible(body) {
                    return;
                }
                let prompt_id = trimmed_nonempty(record.prompt_id.as_deref());
                let stream = if kind == "agent_message_chunk" {
                    ActiveStream::AgentText
                } else {
                    ActiveStream::AgentThought
                };
                self.push_assistant(stream, prompt_id, body);
            }
            "plan" => {
                if update.has_plan_entries {
                    self.flush_pending();
                    self.events.push(ScanEvent::Assistant {
                        prompt_id: trimmed_nonempty(
                            record.prompt_id.as_deref(),
                        ),
                    });
                }
            }
            "tool_call" => {
                if trimmed_nonempty(update.tool_call_id.as_deref()).is_some() {
                    self.flush_pending();
                    self.events.push(ScanEvent::Assistant {
                        prompt_id: trimmed_nonempty(
                            record.prompt_id.as_deref(),
                        ),
                    });
                }
            }
            _ => {}
        }
    }
}

fn replay_scan_events(
    events: Vec<ScanEvent>,
    session_id: &str,
    mut model: Option<String>,
) -> Metadata {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Role {
        User,
        Assistant,
    }

    let mut message_count = 0usize;
    let mut prompt = None;
    let mut active = None;
    let mut user_prompt = None;
    let mut assistant_prompt: Option<String> = None;
    let mut subtargets = Vec::new();
    for event in events {
        match event {
            ScanEvent::Model(m) => model = Some(m),
            ScanEvent::Subagent(child) => {
                if child != session_id && !subtargets.contains(&child) {
                    subtargets.push(child);
                }
            }
            ScanEvent::User {
                prompt_index,
                prompt_text,
            } => {
                if prompt.is_none() {
                    prompt = prompt_text;
                }
                let reuse = active == Some(Role::User)
                    && (prompt_index.is_none()
                        || user_prompt.is_none()
                        || prompt_index == user_prompt);
                if !reuse {
                    message_count += 1;
                }
                active = Some(Role::User);
                user_prompt = prompt_index;
                assistant_prompt = None;
            }
            ScanEvent::Assistant { prompt_id } => {
                let reuse = active == Some(Role::Assistant)
                    && !(prompt_id.is_some()
                        && assistant_prompt.is_some()
                        && prompt_id != assistant_prompt);
                if !reuse {
                    message_count += 1;
                }
                assistant_prompt = prompt_id.or_else(|| {
                    reuse.then(|| assistant_prompt.take()).flatten()
                });
                active = Some(Role::Assistant);
                user_prompt = None;
            }
        }
    }
    Metadata {
        message_count,
        prompt,
        model,
        subtargets,
    }
}

/// Lightweight discovery scan for `updates.jsonl`: streams lines without
/// retaining `Value` DOMs or building tool/message payloads. Cleans any
/// tag-bearing active text part locally and only returns `Ok(None)` when an
/// all-tag assistant part could be rescued by `turn_completed` usage.
pub fn scan(
    path: &Path,
    session_id: &str,
    model: Option<String>,
    need_prompt: bool,
) -> crate::Result<Option<Metadata>> {
    use std::io::BufRead;

    let mut reader = std::io::BufReader::with_capacity(
        64 * 1024,
        crate::storage::source_io::open(path)?,
    );
    let mut line = Vec::new();
    let mut starts = Vec::new();
    let mut has_seen = false;
    let mut in_run = false;
    let mut current = None;
    let mut state = ScanState {
        need_prompt,
        ..ScanState::default()
    };

    loop {
        line.clear();
        if crate::storage::source_io::at(
            path,
            reader.read_until(b'\n', &mut line),
        )? == 0
        {
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let record = if let Some(fast) = parse_scan_record(&line) {
            fast
        } else if let Some(value) =
            crate::compat::json::from_slice_opt(&line).filter(Value::is_object)
        {
            scan_record_from_value(&value)
        } else {
            continue;
        };
        let Some(update) = record.update.as_ref() else {
            in_run = false;
            current = None;
            continue;
        };
        let kind = update.kind.as_deref().unwrap_or("");
        if record.xai
            && kind == "rewind_marker"
            && let Some(target) = update
                .target_prompt_index
                .filter(|n| *n <= SAFE.unsigned_abs())
                .and_then(|n| usize::try_from(n).ok())
        {
            state.flush_pending();
            let new_len =
                starts.get(target).copied().unwrap_or(state.events.len());
            state.events.truncate(new_len);
            starts.truncate(target);
            if state.prompt_at.is_some_and(|idx| idx >= new_len) {
                state.prompt_at = None;
            }
            in_run = false;
            current = None;
            continue;
        }
        if !record.xai && kind == "user_message_chunk" && !update.meta.host_turn
        {
            let prompt =
                update.meta.prompt_index.filter(|n| (0..=SAFE).contains(n));
            if prompt.is_some() {
                has_seen = true;
            }
            let counted = !has_seen || prompt.is_some();
            let new = !in_run
                || ((has_seen || prompt.is_some()) && prompt != current);
            in_run = true;
            if new {
                let prompt_index = update
                    .meta
                    .prompt_index
                    .filter(|n| n.unsigned_abs() <= SAFE.unsigned_abs());
                if !state.is_same_user(prompt_index) {
                    state.flush_pending();
                }
                current = prompt;
                if counted {
                    starts.push(state.events.len());
                }
            }
        } else {
            in_run = false;
            current = None;
        }
        state.push_event(&record, update, kind);
    }

    state.flush_pending();
    if state.had_empty_assistant && state.saw_turn_completed {
        return Ok(None);
    }

    Ok(Some(replay_scan_events(state.events, session_id, model)))
}

fn apply_builder_event(
    builder: &mut Builder,
    session: &str,
    event: &Event<'_>,
) {
    let kind = text(&event.update["sessionUpdate"]);
    if event.xai {
        builder.xai(kind, event.update);
        return;
    }
    match kind {
        "current_mode_update" => {
            builder.mode = string(&event.update["currentModeId"]);
        }
        "tool_call_update" => builder.tool_update(event.update),
        "user_message_chunk" => builder.user(session, event),
        _ => builder.assistant(session, kind, event),
    }
}

fn finalize_transcript(mut builder: Builder, stats: Stats) -> Transcript {
    builder.attach_subagents();
    let mut messages = builder.messages;
    crate::providers::text::clean_messages(&mut messages);
    let prompt = messages
        .iter()
        .filter(|message| message.role == "user")
        .flat_map(|message| &message.parts)
        .find_map(|part| match part {
            Part::Text(part) => title(&part.text),
            _ => None,
        });
    let mut stats = stats;
    stats.message_count = messages.len();
    Transcript {
        stats,
        messages,
        prompt,
        model: builder.model,
        subtargets: builder.subtargets,
    }
}

fn read_with_rewind(
    path: &Path,
    session: &str,
    fallback: i64,
    model: Option<String>,
    diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
) -> crate::Result<Transcript> {
    let mut records = Vec::new();
    crate::providers::jsonl::scan(path, diagnostics, |record, _| {
        records.push(record);
        Ok(())
    })?;
    let mut builder = Builder {
        session_id: session.to_owned(),
        model,
        ..Builder::default()
    };
    for index in canonical(&records, fallback) {
        let Some(event) = unpack(&records[index], fallback) else {
            continue;
        };
        apply_builder_event(&mut builder, session, &event);
    }
    let transcript = finalize_transcript(builder, Stats::default());
    let computed_stats = stats(&records, fallback, &transcript.messages);
    Ok(Transcript {
        stats: computed_stats,
        ..transcript
    })
}

pub fn read(
    path: &Path,
    session: &str,
    fallback: i64,
    model: Option<String>,
    diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
) -> crate::Result<Transcript> {
    // Stream records without retaining Vec<Value> unless a rewind_marker appears.
    let mut builder = Builder {
        session_id: session.to_owned(),
        model: model.clone(),
        ..Builder::default()
    };
    let mut stats_acc = StatsAccumulator::default();
    let mut buffered_diags = Vec::new();
    let mut saw_rewind = false;
    crate::providers::jsonl::scan(
        path,
        &mut |diag| {
            buffered_diags.push(diag);
            Ok(())
        },
        |record, _| {
            if saw_rewind {
                return Ok(());
            }
            let Some(event) = unpack(&record, fallback) else {
                return Ok(());
            };
            if event.xai
                && event.update["sessionUpdate"] == "rewind_marker"
                && event.update["target_prompt_index"]
                    .as_u64()
                    .filter(|n| *n <= SAFE.unsigned_abs())
                    .and_then(|n| usize::try_from(n).ok())
                    .is_some()
            {
                saw_rewind = true;
                return Ok(());
            }
            stats_acc.visit_event(&event);
            apply_builder_event(&mut builder, session, &event);
            Ok(())
        },
    )?;
    if saw_rewind {
        return read_with_rewind(path, session, fallback, model, diagnostics);
    }
    for diag in buffered_diags {
        diagnostics(diag)?;
    }
    Ok(finalize_transcript(builder, stats_acc.finish(0)))
}

pub fn read_usage(
    path: &Path,
    session: &crate::session::Session,
    initial_model: Option<String>,
    diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
) -> crate::Result<crate::session::usage::SessionUsage> {
    use std::io::BufRead;

    let fallback = session.created_at.as_millisecond();
    let mut reader = std::io::BufReader::with_capacity(
        64 * 1024,
        crate::storage::source_io::open(path)?,
    );
    let mut line = Vec::new();
    let mut stats_acc = StatsAccumulator::default();
    let mut distinct_models: HashSet<String> = HashSet::new();
    if let Some(m) = initial_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        distinct_models.insert(m.to_owned());
    }
    let session_model = session.model.trim();
    if !session_model.is_empty() {
        distinct_models.insert(session_model.to_owned());
    }
    let mut number = 0usize;
    let mut skipped = Vec::new();
    let mut skipped_count = 0usize;

    loop {
        line.clear();
        if crate::storage::source_io::at(
            path,
            reader.read_until(b'\n', &mut line),
        )? == 0
        {
            break;
        }
        number += 1;
        let start = line
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(line.len());
        if start == line.len() {
            continue;
        }
        let end = line
            .iter()
            .rposition(|b| !b.is_ascii_whitespace())
            .map_or(start, |idx| idx + 1);
        let trimmed = &line[start..end];
        let terminated = matches!(line.last(), Some(b'\n' | b'\r'));
        if trimmed.first() != Some(&b'{') || trimmed.last() != Some(&b'}') {
            if terminated {
                skipped_count += 1;
                if skipped.len() < 5 {
                    skipped.push(number);
                }
            }
            continue;
        }
        let want =
            crate::compat::json::contains_bytes(trimmed, b"turn_completed")
                || crate::compat::json::contains_bytes(
                    trimmed,
                    b"model_changed",
                )
                || crate::compat::json::contains_bytes(
                    trimmed,
                    b"model_auto_switched",
                );
        if !want {
            continue;
        }
        let Some(record) = crate::compat::json::from_slice_opt(trimmed)
            .filter(Value::is_object)
        else {
            if terminated {
                skipped_count += 1;
                if skipped.len() < 5 {
                    skipped.push(number);
                }
            }
            continue;
        };
        let Some(event) = unpack(&record, fallback) else {
            continue;
        };
        if !event.xai {
            continue;
        }
        match text(&event.update["sessionUpdate"]) {
            "turn_completed" => {
                stats_acc.visit_event(&event);
                if let Some(u) = usage(event.update)
                    && let [single] = u.models.as_slice()
                {
                    let trimmed = single.trim();
                    if !trimmed.is_empty() {
                        distinct_models.insert(trimmed.to_owned());
                    }
                }
            }
            "model_changed" => {
                if let Some(m) = string(&event.update["model_id"]) {
                    distinct_models.insert(m);
                }
            }
            "model_auto_switched" => {
                if let Some(m) = string(&event.update["new_model_id"]) {
                    distinct_models.insert(m);
                }
            }
            _ => {}
        }
    }

    let single_model_matches = distinct_models.len() <= 1
        && distinct_models
            .iter()
            .next()
            .is_none_or(|m| m == session_model);
    if !single_model_matches {
        // Multi-model sessions need per-assistant attribution from the transcript.
        let transcript =
            read(path, &session.id, fallback, initial_model, diagnostics)?;
        return Ok(crate::session::usage::SessionUsage::from_session_data(
            &session.payload(transcript.messages, transcript.stats),
            &session.model,
        ));
    }

    if skipped_count > 0 {
        diagnostics(
            crate::providers::contract::RecoverableDiagnostic::JsonlRecordsSkipped {
                path: path.to_owned(),
                count: skipped_count,
                lines: skipped,
            },
        )?;
    }
    let stats = stats_acc.finish(session.message_count.unwrap_or(0));
    Ok(crate::session::usage::SessionUsage::from_session_data(
        &session.payload(Vec::new(), stats),
        &session.model,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unpack_prefers_agent_ms_then_timestamp_us_then_seconds() {
        let cases = [
            (
                json!({
                    "method": "session/update",
                    "timestamp": 1_795_862_669_i64,
                    "timestamp_us": 1_795_862_669_999_999_i64,
                    "params": {
                        "update": {"sessionUpdate": "user_message_chunk"},
                        "_meta": {"agentTimestampMs": 1_795_862_669_123_i64}
                    }
                }),
                1_795_862_669_123_i64,
                false,
            ),
            (
                json!({
                    "method": "session/update",
                    "timestamp": 1_795_862_669_i64,
                    "timestamp_us": 1_795_862_669_416_517_i64,
                    "params": {"update": {"sessionUpdate": "user_message_chunk"}}
                }),
                1_795_862_669_416_i64,
                false,
            ),
            (
                json!({
                    "method": "session/update",
                    "timestamp": 1_768_478_400.123_f64,
                    "params": {"update": {"sessionUpdate": "user_message_chunk"}}
                }),
                1_768_478_400_123_i64,
                false,
            ),
            (
                json!({
                    "method": "session/update",
                    "timestamp": 1_795_862_669_i64,
                    "params": {"update": {"sessionUpdate": "user_message_chunk"}}
                }),
                1_795_862_669_000_i64,
                false,
            ),
            (
                json!({
                    "method": "session/update",
                    "params": {"update": {"sessionUpdate": "user_message_chunk"}}
                }),
                42_i64,
                true,
            ),
        ];
        for (record, expected_time, expected_inferred) in cases {
            let event = unpack(&record, 42).expect("valid event");
            assert_eq!(
                (event.time, event.inferred),
                (expected_time, expected_inferred)
            );
        }
    }

    #[test]
    fn non_search_tool_title_fallback_is_preserved_verbatim() {
        let update = json!({
            "title": "Run: npm test",
            "rawInput": {"command": "npm test"}
        });
        assert_eq!(tool_name(&update), "Run: npm test");
    }

    #[test]
    fn scan_streams_across_angle_bracket_chunks_and_bails_only_on_real_tags() {
        let dir = tempfile::tempdir().unwrap();
        let make_chunk = |kind: &str, text: &str, t: i64| {
            json!({
                "method": "session/update",
                "params": {
                    "update": {
                        "sessionUpdate": kind,
                        "content": {"type": "text", "text": text}
                    },
                    "_meta": {"agentTimestampMs": t, "promptId": "p1"}
                }
            })
        };

        // Benign chunks ending in `<`, `<s`, `<c` followed by non-stripped tags stay on streaming path.
        let benign = dir.path().join("benign.jsonl");
        let benign_lines = [
            make_chunk("user_message_chunk", "Check Vec<", 1),
            make_chunk("user_message_chunk", "String> and <", 2),
            make_chunk("user_message_chunk", "div>", 3),
            make_chunk("agent_message_chunk", "Use <", 4),
            make_chunk("agent_message_chunk", "span> and <s", 5),
            make_chunk("agent_message_chunk", "cript> and <c", 6),
            make_chunk("agent_message_chunk", "ode>ok</code>", 7),
        ];
        std::fs::write(
            &benign,
            benign_lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let meta = scan(&benign, "s1", None, true)
            .unwrap()
            .expect("benign angle brackets must stay on streaming fast path");
        let full = read(&benign, "s1", 0, None, &mut |_| Ok(())).unwrap();
        assert_eq!(meta.message_count, full.messages.len());

        // Split stripped tag across chunk boundary is cleaned locally on the streaming path.
        let split_tag = dir.path().join("split-tag.jsonl");
        let split_lines = [
            make_chunk("user_message_chunk", "Hi", 1),
            make_chunk("agent_message_chunk", "before <sys", 2),
            make_chunk(
                "agent_message_chunk",
                "tem-reminder>secret</system-reminder>",
                3,
            ),
        ];
        std::fs::write(
            &split_tag,
            split_lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let split_meta = scan(&split_tag, "s2", None, false)
            .unwrap()
            .expect("split tag should clean locally without full fallback");
        let split_full =
            read(&split_tag, "s2", 0, None, &mut |_| Ok(())).unwrap();
        assert_eq!(split_meta.message_count, split_full.messages.len());

        // Split user T3 wrapper tag across chunk boundary is also cleaned locally.
        let split_user = dir.path().join("split-user.jsonl");
        let split_user_lines = [
            make_chunk("user_message_chunk", "<t3_code_", 1),
            make_chunk(
                "user_message_chunk",
                "instructions>m</t3_code_instructions>real",
                2,
            ),
        ];
        std::fs::write(
            &split_user,
            split_user_lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let user_meta = scan(&split_user, "s3", None, true)
            .unwrap()
            .expect("split user wrapper should clean locally");
        let user_full =
            read(&split_user, "s3", 0, None, &mut |_| Ok(())).unwrap();
        assert_eq!(user_meta.message_count, user_full.messages.len());
        assert_eq!(user_meta.prompt, user_full.prompt);

        // Tag-only user prompt cleans to empty and is excluded identically to read().
        let tag_only = dir.path().join("tag-only.jsonl");
        let tag_only_lines = [
            make_chunk(
                "user_message_chunk",
                "<system-reminder>hidden</system-reminder>",
                1,
            ),
            make_chunk("agent_message_chunk", "Visible answer", 2),
        ];
        std::fs::write(
            &tag_only,
            tag_only_lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let only_meta = scan(&tag_only, "s4", None, true).unwrap().unwrap();
        let only_full =
            read(&tag_only, "s4", 0, None, &mut |_| Ok(())).unwrap();
        assert_eq!(only_meta.message_count, only_full.messages.len());
        assert_eq!(only_meta.prompt, only_full.prompt);
    }
}
