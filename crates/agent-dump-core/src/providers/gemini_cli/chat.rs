use crate::compat::value::{integer, text};
use crate::providers::kimi::title;
use crate::providers::serde_stream::{KeySeed, OptStrSeed, ignore_other};
use crate::session::timestamp::Timestamp;
use crate::session::{Message, Part, TextPart};
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub struct Chat {
    #[cfg_attr(not(test), allow(dead_code))]
    pub id: String,
    #[cfg_attr(not(test), allow(dead_code))]
    pub title: Option<String>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub created: Timestamp,
    #[cfg_attr(not(test), allow(dead_code))]
    pub updated: Timestamp,
    #[cfg_attr(not(test), allow(dead_code))]
    pub model: Option<String>,
    pub messages: Vec<Message>,
    pub input: i64,
    pub output: i64,
}

pub struct ChatMeta {
    pub id: String,
    pub title: Option<String>,
    pub created: Timestamp,
    pub updated: Timestamp,
    pub model: Option<String>,
    pub message_count: usize,
}

fn first_non_empty_line(contents: &str) -> Option<(&str, &str)> {
    let mut offset = 0;
    for segment in contents.split_inclusive('\n') {
        let trimmed = segment.trim_matches([' ', '\t', '\r', '\n']);
        offset += segment.len();
        if !trimmed.is_empty() {
            return Some((trimmed, &contents[offset..]));
        }
    }
    None
}

fn looks_like_json_object(trimmed: &str) -> bool {
    trimmed.starts_with('{') && trimmed.ends_with('}')
}

/// Detects pretty-printed whole-document `.json` vs `.jsonl` from the first
/// non-empty line, avoiding O(lines) failed parses on pretty-printed files.
fn replay_lines_or_doc<T>(
    contents: &str,
    state: &mut T,
    mut parse_line: impl FnMut(&str, &mut T) -> bool,
    mut parse_doc: impl FnMut(&str, &mut T) -> bool,
    has_session_id: impl Fn(&T) -> bool,
    reset: impl Fn(&mut T),
) {
    let Some((first_line, rest)) = first_non_empty_line(contents) else {
        return;
    };
    let first_parsed =
        looks_like_json_object(first_line) && parse_line(first_line, state);
    if first_parsed {
        for line in rest.lines() {
            let trimmed = line.trim_matches([' ', '\t', '\r', '\n']);
            if looks_like_json_object(trimmed) {
                let _ = parse_line(trimmed, state);
            }
        }
        if !has_session_id(state) {
            reset(state);
            let _ = parse_doc(contents, state);
        }
    } else if !parse_doc(contents, state) {
        reset(state);
        for line in rest.lines() {
            let trimmed = line.trim_matches([' ', '\t', '\r', '\n']);
            if looks_like_json_object(trimmed) {
                let _ = parse_line(trimmed, state);
            }
        }
    }
}

#[derive(Default)]
struct Conversation {
    metadata: Map<String, Value>,
    order: Vec<String>,
    messages: HashMap<String, Value>,
}

impl Conversation {
    fn load(contents: &str) -> Self {
        let mut conversation = Self::default();
        replay_lines_or_doc(
            contents,
            &mut conversation,
            |line, conv| {
                if let Ok(Value::Object(record)) = serde_json::from_str(line) {
                    conv.apply(record);
                    true
                } else {
                    false
                }
            },
            |doc, conv| {
                if let Ok(Value::Object(record)) = serde_json::from_str(doc) {
                    conv.merge(record, false);
                    true
                } else {
                    false
                }
            },
            |conv| conv.metadata.contains_key("sessionId"),
            |conv| *conv = Self::default(),
        );
        conversation
    }

    // Mirrors Gemini CLI's JSONL replay, where a rewind also drops its target.
    fn apply(&mut self, mut record: Map<String, Value>) {
        if let Some(Value::String(target)) = record.get("$rewindTo") {
            let start =
                self.order.iter().position(|id| id == target).unwrap_or(0);
            for id in self.order.drain(start..) {
                self.messages.remove(&id);
            }
        } else if let Some(Value::Object(patch)) = record.get("$patch") {
            self.patch(patch);
            for update in list(patch, "updates") {
                if let Some(update) = update.as_object() {
                    self.patch(update);
                }
            }
            for id in list(patch, "removeIds") {
                if let Some(id) = id.as_str()
                    && self.messages.remove(id).is_some()
                {
                    self.order.retain(|existing| existing != id);
                }
            }
            if let Some(ids) = patch.get("orderIds").and_then(Value::as_array) {
                let mut ordered = Vec::new();
                for id in ids.iter().filter_map(Value::as_str) {
                    if self.messages.contains_key(id) && !ordered.contains(&id)
                    {
                        ordered.push(id);
                    }
                }
                self.order.retain(|id| !ordered.contains(&id.as_str()));
                self.order.extend(ordered.into_iter().map(str::to_owned));
            }
        } else if record.get("id").is_some_and(Value::is_string) {
            self.insert(Value::Object(record));
        } else if let Some(Value::Object(set)) = record.remove("$set") {
            self.merge(set, true);
        } else if record.get("sessionId").is_some_and(Value::is_string)
            && record.get("projectHash").is_some_and(Value::is_string)
        {
            self.merge(record, false);
        }
    }

    fn patch(&mut self, patch: &Map<String, Value>) {
        let Some(message) = patch
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| self.messages.get_mut(id))
        else {
            return;
        };
        if let Some(content) = patch.get("content") {
            message["content"] = content.clone();
        }
        if message["type"] != "gemini" {
            return;
        }
        let Some(calls) =
            message.get_mut("toolCalls").and_then(Value::as_array_mut)
        else {
            return;
        };
        for update in list(patch, "toolCalls") {
            if let Some(result) = update.get("result")
                && let Some(call) = calls
                    .iter_mut()
                    .find(|call| call.is_object() && call["id"] == update["id"])
            {
                call["result"] = result.clone();
            }
        }
    }

    fn insert(&mut self, message: Value) {
        let Some(id) = message["id"].as_str().map(str::to_owned) else {
            return;
        };
        if self.messages.insert(id.clone(), message).is_none() {
            self.order.push(id);
        }
    }

    fn merge(&mut self, mut record: Map<String, Value>, replace: bool) {
        if let Some(Value::Array(messages)) = record.remove("messages") {
            if replace {
                self.order.clear();
                self.messages.clear();
            }
            for message in messages {
                self.insert(message);
            }
        }
        self.metadata.extend(record);
    }
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn list<'a>(map: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    map.get(key).map(array).unwrap_or_default()
}

fn time(value: &Value) -> Option<Timestamp> {
    crate::session::parse_timestamp(value.as_str()?)
}

fn parts(content: &Value) -> &[Value] {
    match content {
        Value::Array(items) => items,
        Value::Null => &[],
        _ => std::slice::from_ref(content),
    }
}

fn part_text(part: &Value) -> Option<&str> {
    part.as_str().or_else(|| part["text"].as_str())
}

fn push_text(parts: &mut Vec<Part>, reasoning: bool, value: &str, time: i64) {
    match (parts.last_mut(), reasoning) {
        (Some(Part::Reasoning(part)), true)
        | (Some(Part::Text(part)), false) => part.text.push_str(value),
        _ => {
            let part = TextPart {
                text: value.into(),
                time_created: time,
            };
            parts.push(if reasoning {
                Part::Reasoning(part)
            } else {
                Part::Text(part)
            });
        }
    }
}

// Some versions copy a whole parallel functionResponse turn into each call's
// result.
fn response(
    call: &Value,
    id: Option<&str>,
    name: &str,
    later: &HashMap<&str, &Value>,
) -> Option<Value> {
    if let Some(output) = call["result"].as_str() {
        return Some(json!({ "output": output }));
    }
    parts(&call["result"])
        .iter()
        .find_map(|part| {
            let response = part.get("functionResponse")?;
            match response["id"].as_str() {
                Some(other) => Some(other) == id,
                None => response["name"].as_str() == Some(name),
            }
            .then(|| response["response"].clone())
        })
        .or_else(|| later.get(id?).map(|response| (*response).clone()))
}

fn tool(call: &Value, time: i64, later: &HashMap<&str, &Value>) -> Part {
    let id = call["id"].as_str().filter(|id| !id.is_empty());
    let name = match text(&call["name"]).trim() {
        "" => "tool",
        name => name,
    };
    let response = response(call, id, name, later);
    let error = response
        .as_ref()
        .map(|response| &response["error"])
        .filter(|error| !error.is_null())
        .cloned();
    let status = match call["status"].as_str() {
        Some("success") => "completed",
        Some("error" | "cancelled") => "error",
        Some(_) => "running",
        None if error.is_some() => "error",
        None if response.is_some() => "completed",
        None => "unknown",
    };
    let output = response
        .filter(|_| error.is_none())
        .map(|response| response.get("output").cloned().unwrap_or(response));
    let input = call
        .get("args")
        .filter(|args| !args.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));
    Part::tool(
        name,
        id.unwrap_or_default(),
        json!({"status": status, "input": input, "output": output, "error": error}),
        time,
    )
}

fn user(
    raw: &Value,
    id: String,
    time: i64,
    prompt: &mut Option<String>,
) -> Option<Message> {
    let shown = match &raw["displayContent"] {
        Value::Null => &raw["content"],
        display => display,
    };
    let value: String = parts(shown).iter().filter_map(part_text).collect();
    let start = value.trim_start();
    if prompt.is_none()
        && !start.starts_with("<session_context>")
        && !start.starts_with("<hook_context>")
    {
        *prompt = crate::providers::kimi::user_title(&value);
    }
    (!value.trim().is_empty())
        .then(|| Message::new(id, "user", time, vec![Part::text(value, time)]))
}

fn assistant(
    raw: &Value,
    id: String,
    time: i64,
    later: &HashMap<&str, &Value>,
) -> Option<Message> {
    let content = parts(&raw["content"]);
    let mut message_parts = Vec::new();
    if !content.iter().any(|part| part["thought"] == true) {
        let thoughts: Vec<_> = array(&raw["thoughts"])
            .iter()
            .map(|thought| {
                let subject = text(&thought["subject"]);
                let description = text(&thought["description"]);
                if subject.trim().is_empty() {
                    description.to_owned()
                } else {
                    format!("**{subject}** {description}")
                }
            })
            .collect();
        if !thoughts.is_empty() {
            push_text(&mut message_parts, true, &thoughts.join("\n\n"), time);
        }
    }
    let records: Vec<&Value> = array(&raw["toolCalls"]).iter().collect();
    let mut recorded = HashSet::new();
    for part in content {
        if let Some(call) = part.get("functionCall") {
            let record = call["id"].as_str().and_then(|id| {
                records
                    .iter()
                    .position(|record| record["id"].as_str() == Some(id))
            });
            if let Some(index) = record {
                recorded.insert(index);
            }
            let call = record.map_or(call, |index| records[index]);
            message_parts.push(tool(call, time, later));
        } else if let Some(value) = part_text(part) {
            push_text(&mut message_parts, part["thought"] == true, value, time);
        }
    }
    for (index, record) in records.iter().enumerate() {
        if !recorded.contains(&index) {
            message_parts.push(tool(record, time, later));
        }
    }
    let mut message = Message::new(id, "assistant", time, message_parts);
    message.agent = Some("gemini-cli".into());
    message.model = raw["model"]
        .as_str()
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(Into::into);
    let used = if let Some(usage) = raw["tokens"].as_object() {
        let count = |key| usage.get(key).map_or(0, integer).max(0);
        // Gemini's input count includes cached tokens; thoughts and tool-use
        // prompts are counted separately.
        let input = count("input").saturating_add(count("tool"));
        let (output, cached, thoughts) =
            (count("output"), count("cached"), count("thoughts"));
        message.tokens.insert("input".into(), input.into());
        message.tokens.insert("output".into(), output.into());
        if thoughts > 0 {
            message.tokens.insert("reasoning".into(), thoughts.into());
        }
        if cached > 0 {
            message
                .tokens
                .insert("cache".into(), json!({ "read": cached }));
        }
        input > 0 || output > 0 || thoughts > 0 || cached > 0
    } else {
        false
    };
    (used || !message.parts.is_empty()).then_some(message)
}

pub fn read(path: &Path) -> crate::Result<Option<Chat>> {
    let bytes = crate::storage::source_io::read(path)?;
    parse(&String::from_utf8_lossy(&bytes), || {
        Timestamp::try_from(path.metadata()?.modified()?)
    })
}

fn parse(
    contents: &str,
    modified: impl FnOnce() -> crate::Result<Timestamp>,
) -> crate::Result<Option<Chat>> {
    let conversation = Conversation::load(contents);
    let meta = &conversation.metadata;
    let Some(id) = meta
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return Ok(None);
    };
    let ordered: Vec<&Value> = conversation
        .order
        .iter()
        .filter_map(|id| conversation.messages.get(id))
        .collect();
    let created = match meta.get("startTime").and_then(time).or_else(|| {
        ordered
            .iter()
            .find_map(|message| time(&message["timestamp"]))
    }) {
        Some(created) => created,
        None => modified()?,
    };
    let mut updated = meta
        .get("lastUpdated")
        .and_then(time)
        .unwrap_or(created)
        .max(created);
    let mut later = HashMap::new();
    for message in ordered.iter().filter(|message| message["type"] == "user") {
        for part in parts(&message["content"]) {
            let response = &part["functionResponse"];
            if let Some(id) = response["id"].as_str() {
                later.entry(id).or_insert_with(|| &response["response"]);
            }
        }
    }
    let mut messages = Vec::new();
    let mut prompt = None;
    for raw in ordered {
        let recorded = time(&raw["timestamp"]);
        let at = recorded.unwrap_or(created);
        updated = updated.max(at);
        let id = text(&raw["id"]).to_owned();
        let millis = at.as_millisecond();
        let message = match text(&raw["type"]) {
            "user" => user(raw, id, millis, &mut prompt),
            "gemini" => assistant(raw, id, millis, &later),
            _ => None,
        };
        if let Some(mut message) = message {
            message.inferred_time = recorded.is_none();
            messages.push(message);
        }
    }
    crate::providers::text::clean_messages(&mut messages);
    if messages.is_empty() {
        return Ok(None);
    }
    let (mut input, mut output) = (0_i64, 0_i64);
    for message in &messages {
        let count = |key| message.tokens.get(key).map_or(0, integer);
        input = input.saturating_add(count("input"));
        output = output
            .saturating_add(count("output"))
            .saturating_add(count("reasoning"));
    }
    let model = messages
        .iter()
        .find_map(|message| message.model.as_ref()?.as_str())
        .map(str::to_owned);
    Ok(Some(Chat {
        id: id.to_owned(),
        title: meta
            .get("summary")
            .and_then(Value::as_str)
            .and_then(crate::providers::text::strip_t3_title)
            .and_then(|summary| title(&summary))
            .or(prompt),
        created,
        updated,
        model,
        messages,
        input,
        output,
    }))
}

pub fn scan_meta(path: &Path) -> crate::Result<Option<ChatMeta>> {
    let bytes = crate::storage::source_io::read(path)?;
    scan_meta_str(&String::from_utf8_lossy(&bytes), || {
        Timestamp::try_from(path.metadata()?.modified()?)
    })
}

fn scan_meta_str(
    contents: &str,
    modified: impl FnOnce() -> crate::Result<Timestamp>,
) -> crate::Result<Option<ChatMeta>> {
    let conversation = MetaConversation::load(contents);
    conversation.finalize(modified)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MsgType {
    User,
    Gemini,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContentMode {
    UserOnly,
    GeminiOnly,
    Both,
}

#[derive(Default)]
struct MetaContent {
    user_text: String,
    has_inline_thought: bool,
    has_function_call: bool,
    gemini_text_survives: bool,
}

struct MetaMessage {
    msg_type: MsgType,
    timestamp: Option<Timestamp>,
    model: Option<String>,
    content: MetaContent,
    display_content: Option<MetaContent>,
    has_tool_calls: bool,
    thoughts_survives: bool,
    tokens_used: bool,
}

#[derive(Default)]
struct MetaPatch {
    id: Option<String>,
    content: Option<MetaContent>,
    updates: Vec<(String, MetaContent)>,
    remove_ids: Vec<String>,
    order_ids: Option<Vec<String>>,
}

#[derive(Default)]
enum FieldUpdate<T> {
    #[default]
    Unset,
    Set(Option<T>),
}

#[derive(Default)]
struct MetaMerge {
    has_session_id: bool,
    session_id: Option<String>,
    has_project_hash: bool,
    start_time: FieldUpdate<Timestamp>,
    last_updated: FieldUpdate<Timestamp>,
    summary: FieldUpdate<String>,
    messages: Option<Vec<(String, MetaMessage)>>,
}

struct MetaLine {
    rewind_to: Option<String>,
    patch: Option<MetaPatch>,
    id: Option<String>,
    message: MetaMessage,
    set: Option<MetaMerge>,
    merge: MetaMerge,
}

#[derive(Default)]
struct MetaConversation {
    has_session_id_key: bool,
    session_id: Option<String>,
    start_time: Option<Timestamp>,
    last_updated: Option<Timestamp>,
    summary: Option<String>,
    order: Vec<String>,
    messages: HashMap<String, MetaMessage>,
}

impl MetaConversation {
    fn load(contents: &str) -> Self {
        let mut conversation = Self::default();
        replay_lines_or_doc(
            contents,
            &mut conversation,
            |line, conv| {
                if let Some(record) = deserialize_seed(line, MetaLineSeed) {
                    conv.apply(record);
                    true
                } else {
                    false
                }
            },
            |doc, conv| {
                if let Some(record) = deserialize_seed(doc, MetaDocSeed) {
                    conv.merge(record, false);
                    true
                } else {
                    false
                }
            },
            |conv| conv.has_session_id_key,
            |conv| *conv = Self::default(),
        );
        conversation
    }

    fn apply(&mut self, record: MetaLine) {
        if let Some(target) = record.rewind_to {
            let start =
                self.order.iter().position(|id| id == &target).unwrap_or(0);
            for id in self.order.drain(start..) {
                self.messages.remove(&id);
            }
        } else if let Some(patch) = record.patch {
            if let (Some(id), Some(content)) = (patch.id, patch.content) {
                self.patch_content(&id, content);
            }
            for (id, content) in patch.updates {
                self.patch_content(&id, content);
            }
            for id in patch.remove_ids {
                if self.messages.remove(&id).is_some() {
                    self.order.retain(|existing| existing != &id);
                }
            }
            if let Some(ids) = patch.order_ids {
                let mut ordered = Vec::new();
                for id in ids {
                    if self.messages.contains_key(&id) && !ordered.contains(&id)
                    {
                        ordered.push(id);
                    }
                }
                self.order.retain(|id| !ordered.contains(id));
                self.order.extend(ordered);
            }
        } else if let Some(id) = record.id {
            self.insert(id, record.message);
        } else if let Some(set) = record.set {
            self.merge(set, true);
        } else if record.merge.session_id.is_some()
            && record.merge.has_project_hash
        {
            self.merge(record.merge, false);
        }
    }

    fn patch_content(&mut self, id: &str, mut content: MetaContent) {
        let Some(message) = self.messages.get_mut(id) else {
            return;
        };
        if message.msg_type != MsgType::User {
            content.user_text = String::new();
        }
        message.content = content;
    }

    fn insert(&mut self, id: String, message: MetaMessage) {
        if self.messages.insert(id.clone(), message).is_none() {
            self.order.push(id);
        }
    }

    fn merge(&mut self, record: MetaMerge, replace: bool) {
        if let Some(messages) = record.messages {
            if replace {
                self.order.clear();
                self.messages.clear();
            }
            for (id, message) in messages {
                self.insert(id, message);
            }
        }
        if record.has_session_id {
            self.has_session_id_key = true;
            self.session_id = record.session_id;
        }
        if let FieldUpdate::Set(start_time) = record.start_time {
            self.start_time = start_time;
        }
        if let FieldUpdate::Set(last_updated) = record.last_updated {
            self.last_updated = last_updated;
        }
        if let FieldUpdate::Set(summary) = record.summary {
            self.summary = summary;
        }
    }

    fn finalize(
        self,
        modified: impl FnOnce() -> crate::Result<Timestamp>,
    ) -> crate::Result<Option<ChatMeta>> {
        let Some(id) = self.session_id.filter(|id| !id.is_empty()) else {
            return Ok(None);
        };
        let ordered: Vec<&MetaMessage> = self
            .order
            .iter()
            .filter_map(|id| self.messages.get(id))
            .collect();
        let created = match self
            .start_time
            .or_else(|| ordered.iter().find_map(|msg| msg.timestamp))
        {
            Some(created) => created,
            None => modified()?,
        };
        let mut updated = self.last_updated.unwrap_or(created).max(created);
        let mut prompt: Option<String> = None;
        let mut model: Option<String> = None;
        let mut message_count = 0_usize;

        for msg in ordered {
            let at = msg.timestamp.unwrap_or(created);
            updated = updated.max(at);
            match msg.msg_type {
                MsgType::User => {
                    let value = msg
                        .display_content
                        .as_ref()
                        .map_or(msg.content.user_text.as_str(), |dc| {
                            dc.user_text.as_str()
                        });
                    let start = value.trim_start();
                    if prompt.is_none()
                        && !start.starts_with("<session_context>")
                        && !start.starts_with("<hook_context>")
                    {
                        prompt = crate::providers::kimi::user_title(value);
                    }
                    if !value.trim().is_empty()
                        && !crate::providers::text::clean_user(value).is_empty()
                    {
                        message_count += 1;
                    }
                }
                MsgType::Gemini => {
                    let survives = msg.tokens_used
                        || msg.has_tool_calls
                        || msg.content.has_function_call
                        || msg.content.gemini_text_survives
                        || (!msg.content.has_inline_thought
                            && msg.thoughts_survives);
                    if survives {
                        message_count += 1;
                        if model.is_none()
                            && let Some(ref m) = msg.model
                        {
                            model = Some(m.clone());
                        }
                    }
                }
                MsgType::Other => {}
            }
        }

        if message_count == 0 {
            return Ok(None);
        }

        let title = self
            .summary
            .as_deref()
            .and_then(crate::providers::text::strip_t3_title)
            .and_then(|summary| title(&summary))
            .or(prompt);

        Ok(Some(ChatMeta {
            id,
            title,
            created,
            updated,
            model,
            message_count,
        }))
    }
}

fn deserialize_seed<'de, S: DeserializeSeed<'de>>(
    input: &'de str,
    seed: S,
) -> Option<S::Value> {
    let mut de = serde_json::Deserializer::from_str(input);
    let value = seed.deserialize(&mut de).ok()?;
    de.end().ok()?;
    Some(value)
}

fn parse_msg_type(value: Option<&str>) -> MsgType {
    match value {
        Some("user") => MsgType::User,
        Some("gemini") => MsgType::Gemini,
        _ => MsgType::Other,
    }
}

struct IsTrueSeed;

impl<'de> DeserializeSeed<'de> for IsTrueSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = bool;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(v)
            }

            ignore_other!(false, int, str, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Matches compat::value::integer_or truncation semantics"
)]
fn parse_positive_number(raw: &str) -> bool {
    raw.parse::<i64>()
        .or_else(|_| raw.parse::<f64>().map(|v| v as i64))
        .is_ok_and(|n| n > 0)
}

struct PosIntSeed;

impl<'de> DeserializeSeed<'de> for PosIntSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = bool;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(v > 0)
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(v > 0)
            }

            #[allow(
                clippy::cast_possible_truncation,
                reason = "Matches compat::value::integer_or truncation semantics"
            )]
            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok((v as i64) > 0)
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(v.trim().parse::<i64>().is_ok_and(|n| n > 0))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(false)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(false)
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(false)
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(false)
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut positive = false;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    if key == "$serde_json::private::Number" {
                        if let Some(raw) = map.next_value_seed(OptStrSeed)? {
                            positive = parse_positive_number(&raw);
                        }
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(positive)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct TokensUsedSeed;

impl<'de> DeserializeSeed<'de> for TokensUsedSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = bool;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a tokens object or any JSON value")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut used = false;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "input" | "tool" | "output" | "cached" | "thoughts" => {
                            if map.next_value_seed(PosIntSeed)? {
                                used = true;
                            }
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(used)
            }

            ignore_other!(false, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct HasAnyElementSeed;

impl<'de> DeserializeSeed<'de> for HasAnyElementSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = bool;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a JSON array or any value")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut any = false;
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    any = true;
                }
                Ok(any)
            }

            ignore_other!(false, int, bool, str, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct ThoughtEntrySeed;

impl<'de> DeserializeSeed<'de> for ThoughtEntrySeed {
    type Value = (Option<String>, Option<String>);

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = (Option<String>, Option<String>);

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a thought object or any JSON value")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut subject = None;
                let mut description = None;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "subject" => {
                            subject = map
                                .next_value_seed(OptStrSeed)?
                                .map(std::borrow::Cow::into_owned);
                        }
                        "description" => {
                            description = map
                                .next_value_seed(OptStrSeed)?
                                .map(std::borrow::Cow::into_owned);
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok((subject, description))
            }

            ignore_other!((None, None), int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct ThoughtsSurvivesSeed;

impl<'de> DeserializeSeed<'de> for ThoughtsSurvivesSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = bool;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a thoughts array or any JSON value")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut joined = String::new();
                let mut count = 0_usize;
                while let Some((subject, description)) =
                    seq.next_element_seed(ThoughtEntrySeed)?
                {
                    if count > 0 {
                        joined.push_str("\n\n");
                    }
                    count += 1;
                    let subject = subject.as_deref().unwrap_or("");
                    let description = description.as_deref().unwrap_or("");
                    if !subject.trim().is_empty() {
                        joined.push_str("**");
                        joined.push_str(subject);
                        joined.push_str("** ");
                    }
                    joined.push_str(description);
                }
                Ok(count > 0
                    && !crate::providers::text::clean(&joined).is_empty())
            }

            ignore_other!(false, int, bool, str, map);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct ContentPart {
    text: Option<String>,
    is_thought: bool,
    has_function_call: bool,
}

struct ContentPartSeed;

impl<'de> DeserializeSeed<'de> for ContentPartSeed {
    type Value = ContentPart;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ContentPart;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a content part")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(ContentPart {
                    text: Some(v.to_owned()),
                    ..ContentPart::default()
                })
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(ContentPart {
                    text: Some(v),
                    ..ContentPart::default()
                })
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut part = ContentPart::default();
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "text" => {
                            part.text = map
                                .next_value_seed(OptStrSeed)?
                                .map(std::borrow::Cow::into_owned);
                        }
                        "thought" => {
                            part.is_thought =
                                map.next_value_seed(IsTrueSeed)?;
                        }
                        "functionCall" => {
                            let _ = map.next_value::<IgnoredAny>()?;
                            part.has_function_call = true;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(part)
            }

            ignore_other!(ContentPart::default(), int, bool, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct ContentSeed {
    mode: ContentMode,
}

impl<'de> DeserializeSeed<'de> for ContentSeed {
    type Value = Option<MetaContent>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V {
            mode: ContentMode,
        }
        impl<'de> Visitor<'de> for V {
            type Value = Option<MetaContent>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("content value")
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Some(MetaContent::default()))
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Some(MetaContent::default()))
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Some(MetaContent::default()))
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Some(MetaContent::default()))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                let mut content = MetaContent::default();
                if self.mode != ContentMode::GeminiOnly {
                    content.user_text.push_str(v);
                }
                if self.mode != ContentMode::UserOnly {
                    content.gemini_text_survives =
                        !crate::providers::text::clean(v).is_empty();
                }
                Ok(Some(content))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                let mut content = MetaContent::default();
                if self.mode != ContentMode::UserOnly {
                    content.gemini_text_survives =
                        !crate::providers::text::clean(&v).is_empty();
                }
                if self.mode != ContentMode::GeminiOnly {
                    content.user_text = v;
                }
                Ok(Some(content))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut part = ContentPart::default();
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "text" => {
                            part.text = map
                                .next_value_seed(OptStrSeed)?
                                .map(std::borrow::Cow::into_owned);
                        }
                        "thought" => {
                            part.is_thought =
                                map.next_value_seed(IsTrueSeed)?;
                        }
                        "functionCall" => {
                            let _ = map.next_value::<IgnoredAny>()?;
                            part.has_function_call = true;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                let mut content = MetaContent::default();
                if self.mode != ContentMode::UserOnly {
                    content.has_inline_thought = part.is_thought;
                    content.has_function_call = part.has_function_call;
                    if !part.has_function_call
                        && let Some(ref t) = part.text
                    {
                        content.gemini_text_survives =
                            !crate::providers::text::clean(t).is_empty();
                    }
                }
                if self.mode != ContentMode::GeminiOnly
                    && let Some(t) = part.text
                {
                    content.user_text = t;
                }
                Ok(Some(content))
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut content = MetaContent::default();
                let mut run_kind: Option<bool> = None;
                let mut run_buf = String::new();
                let flush_run = |buf: &mut String, survives: &mut bool| {
                    if !*survives
                        && !buf.is_empty()
                        && !crate::providers::text::clean(buf).is_empty()
                    {
                        *survives = true;
                    }
                    buf.clear();
                };
                while let Some(part) = seq.next_element_seed(ContentPartSeed)? {
                    if self.mode != ContentMode::GeminiOnly
                        && let Some(ref t) = part.text
                    {
                        content.user_text.push_str(t);
                    }
                    if self.mode != ContentMode::UserOnly {
                        if part.is_thought {
                            content.has_inline_thought = true;
                        }
                        if part.has_function_call {
                            content.has_function_call = true;
                            flush_run(
                                &mut run_buf,
                                &mut content.gemini_text_survives,
                            );
                            run_kind = None;
                        } else if let Some(ref t) = part.text
                            && !content.gemini_text_survives
                            && !content.has_function_call
                        {
                            if run_kind != Some(part.is_thought) {
                                flush_run(
                                    &mut run_buf,
                                    &mut content.gemini_text_survives,
                                );
                                run_kind = Some(part.is_thought);
                            }
                            run_buf.push_str(t);
                        }
                    }
                }
                if self.mode != ContentMode::UserOnly {
                    flush_run(&mut run_buf, &mut content.gemini_text_survives);
                }
                Ok(Some(content))
            }
        }
        deserializer.deserialize_any(V { mode: self.mode })
    }
}

struct StrVecSeed;

impl<'de> DeserializeSeed<'de> for StrVecSeed {
    type Value = Option<Vec<String>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<Vec<String>>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("an array of strings or any JSON value")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element_seed(OptStrSeed)? {
                    if let Some(s) = item {
                        items.push(s.into_owned());
                    }
                }
                Ok(Some(items))
            }

            ignore_other!(None, int, bool, str, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct PatchUpdateSeed;

impl<'de> DeserializeSeed<'de> for PatchUpdateSeed {
    type Value = Option<(String, MetaContent)>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<(String, MetaContent)>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a patch update object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut id = None;
                let mut content = None;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "id" => {
                            id = map
                                .next_value_seed(OptStrSeed)?
                                .map(std::borrow::Cow::into_owned);
                        }
                        "content" => {
                            content = Some(
                                map.next_value_seed(ContentSeed {
                                    mode: ContentMode::Both,
                                })?
                                .unwrap_or_default(),
                            );
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(id.zip(content))
            }

            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct PatchUpdatesSeed;

impl<'de> DeserializeSeed<'de> for PatchUpdatesSeed {
    type Value = Vec<(String, MetaContent)>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Vec<(String, MetaContent)>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("an array of patch updates")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut updates = Vec::new();
                while let Some(entry) =
                    seq.next_element_seed(PatchUpdateSeed)?
                {
                    if let Some(update) = entry {
                        updates.push(update);
                    }
                }
                Ok(updates)
            }

            ignore_other!(Vec::new(), int, bool, str, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct OptPatchSeed;

impl<'de> DeserializeSeed<'de> for OptPatchSeed {
    type Value = Option<MetaPatch>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<MetaPatch>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a $patch object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut patch = MetaPatch::default();
                let mut is_number = false;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "$serde_json::private::Number" => {
                            let _ = map.next_value::<IgnoredAny>()?;
                            is_number = true;
                        }
                        "id" => {
                            patch.id = map
                                .next_value_seed(OptStrSeed)?
                                .map(std::borrow::Cow::into_owned);
                        }
                        "content" => {
                            patch.content = Some(
                                map.next_value_seed(ContentSeed {
                                    mode: ContentMode::Both,
                                })?
                                .unwrap_or_default(),
                            );
                        }
                        "updates" => {
                            patch.updates =
                                map.next_value_seed(PatchUpdatesSeed)?;
                        }
                        "removeIds" => {
                            patch.remove_ids = map
                                .next_value_seed(StrVecSeed)?
                                .unwrap_or_default();
                        }
                        "orderIds" => {
                            patch.order_ids =
                                map.next_value_seed(StrVecSeed)?;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok((!is_number).then_some(patch))
            }

            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct MetaMessageEntrySeed;

impl<'de> DeserializeSeed<'de> for MetaMessageEntrySeed {
    type Value = Option<(String, MetaMessage)>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<(String, MetaMessage)>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a message object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut id = None;
                let mut msg_type: Option<MsgType> = None;
                let mut timestamp = None;
                let mut model = None;
                let mut content = MetaContent::default();
                let mut display_content = None;
                let mut has_tool_calls = false;
                let mut thoughts_survives = false;
                let mut tokens_used = false;

                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "id" => {
                            id = map
                                .next_value_seed(OptStrSeed)?
                                .map(std::borrow::Cow::into_owned);
                        }
                        "type" => {
                            let raw = map.next_value_seed(OptStrSeed)?;
                            msg_type = Some(parse_msg_type(raw.as_deref()));
                        }
                        "timestamp" => {
                            timestamp =
                                map.next_value_seed(OptStrSeed)?.and_then(
                                    |s| crate::session::parse_timestamp(&s),
                                );
                        }
                        "model" => {
                            model = map
                                .next_value_seed(OptStrSeed)?
                                .map(|s| s.trim().to_owned())
                                .filter(|s| !s.is_empty());
                        }
                        "content" => match msg_type {
                            Some(MsgType::Other) => {
                                let _ = map.next_value::<IgnoredAny>()?;
                            }
                            Some(MsgType::User) => {
                                content = map
                                    .next_value_seed(ContentSeed {
                                        mode: ContentMode::UserOnly,
                                    })?
                                    .unwrap_or_default();
                            }
                            Some(MsgType::Gemini) => {
                                content = map
                                    .next_value_seed(ContentSeed {
                                        mode: ContentMode::GeminiOnly,
                                    })?
                                    .unwrap_or_default();
                            }
                            None => {
                                content = map
                                    .next_value_seed(ContentSeed {
                                        mode: ContentMode::Both,
                                    })?
                                    .unwrap_or_default();
                            }
                        },
                        "displayContent" => match msg_type {
                            Some(MsgType::Gemini | MsgType::Other) => {
                                let _ = map.next_value::<IgnoredAny>()?;
                            }
                            Some(MsgType::User) | None => {
                                display_content =
                                    map.next_value_seed(ContentSeed {
                                        mode: ContentMode::UserOnly,
                                    })?;
                            }
                        },
                        "toolCalls" => {
                            has_tool_calls =
                                map.next_value_seed(HasAnyElementSeed)?;
                        }
                        "thoughts" => {
                            thoughts_survives =
                                map.next_value_seed(ThoughtsSurvivesSeed)?;
                        }
                        "tokens" => {
                            tokens_used =
                                map.next_value_seed(TokensUsedSeed)?;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }

                let Some(id) = id else {
                    return Ok(None);
                };
                let resolved_type = msg_type.unwrap_or(MsgType::Other);
                if resolved_type != MsgType::User {
                    content.user_text = String::new();
                    display_content = None;
                } else if display_content.is_some() {
                    content.user_text = String::new();
                }
                Ok(Some((
                    id,
                    MetaMessage {
                        msg_type: resolved_type,
                        timestamp,
                        model,
                        content,
                        display_content,
                        has_tool_calls,
                        thoughts_survives,
                        tokens_used,
                    },
                )))
            }

            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct OptMessagesSeed;

impl<'de> DeserializeSeed<'de> for OptMessagesSeed {
    type Value = Option<Vec<(String, MetaMessage)>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<Vec<(String, MetaMessage)>>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a messages array")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut messages = Vec::new();
                while let Some(entry) =
                    seq.next_element_seed(MetaMessageEntrySeed)?
                {
                    if let Some(msg) = entry {
                        messages.push(msg);
                    }
                }
                Ok(Some(messages))
            }

            ignore_other!(None, int, bool, str, map);
        }
        deserializer.deserialize_any(V)
    }
}

fn read_merge_map<'de, A: MapAccess<'de>>(
    mut map: A,
) -> Result<Option<MetaMerge>, A::Error> {
    let mut merge = MetaMerge::default();
    let mut is_number = false;
    while let Some(key) = map.next_key_seed(KeySeed)? {
        match key.as_ref() {
            "$serde_json::private::Number" => {
                let _ = map.next_value::<IgnoredAny>()?;
                is_number = true;
            }
            "sessionId" => {
                merge.has_session_id = true;
                merge.session_id = map
                    .next_value_seed(OptStrSeed)?
                    .map(std::borrow::Cow::into_owned);
            }
            "projectHash" => {
                merge.has_project_hash =
                    map.next_value_seed(OptStrSeed)?.is_some();
            }
            "startTime" => {
                merge.start_time = FieldUpdate::Set(
                    map.next_value_seed(OptStrSeed)?
                        .and_then(|s| crate::session::parse_timestamp(&s)),
                );
            }
            "lastUpdated" => {
                merge.last_updated = FieldUpdate::Set(
                    map.next_value_seed(OptStrSeed)?
                        .and_then(|s| crate::session::parse_timestamp(&s)),
                );
            }
            "summary" => {
                merge.summary = FieldUpdate::Set(
                    map.next_value_seed(OptStrSeed)?
                        .map(std::borrow::Cow::into_owned),
                );
            }
            "messages" => {
                merge.messages = map.next_value_seed(OptMessagesSeed)?;
            }
            _ => {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
    }
    Ok((!is_number).then_some(merge))
}

struct OptMergeSeed;

impl<'de> DeserializeSeed<'de> for OptMergeSeed {
    type Value = Option<MetaMerge>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<MetaMerge>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a metadata object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                read_merge_map(map)
            }

            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct MetaDocSeed;

impl<'de> DeserializeSeed<'de> for MetaDocSeed {
    type Value = MetaMerge;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = MetaMerge;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                Ok(read_merge_map(map)?.unwrap_or_default())
            }
        }
        deserializer.deserialize_map(V)
    }
}

struct MetaLineSeed;

impl<'de> DeserializeSeed<'de> for MetaLineSeed {
    type Value = MetaLine;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = MetaLine;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut rewind_to = None;
                let mut patch = None;
                let mut set = None;
                let mut id = None;
                let mut msg_type: Option<MsgType> = None;
                let mut timestamp = None;
                let mut model = None;
                let mut content = MetaContent::default();
                let mut display_content = None;
                let mut has_tool_calls = false;
                let mut thoughts_survives = false;
                let mut tokens_used = false;
                let mut merge = MetaMerge::default();

                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "$rewindTo" => {
                            rewind_to = map
                                .next_value_seed(OptStrSeed)?
                                .map(std::borrow::Cow::into_owned);
                        }
                        "$patch" => {
                            patch = map.next_value_seed(OptPatchSeed)?;
                        }
                        "$set" => {
                            set = map.next_value_seed(OptMergeSeed)?;
                        }
                        "id" => {
                            id = map
                                .next_value_seed(OptStrSeed)?
                                .map(std::borrow::Cow::into_owned);
                        }
                        "type" => {
                            let raw = map.next_value_seed(OptStrSeed)?;
                            msg_type = Some(parse_msg_type(raw.as_deref()));
                        }
                        "timestamp" => {
                            timestamp =
                                map.next_value_seed(OptStrSeed)?.and_then(
                                    |s| crate::session::parse_timestamp(&s),
                                );
                        }
                        "model" => {
                            model = map
                                .next_value_seed(OptStrSeed)?
                                .map(|s| s.trim().to_owned())
                                .filter(|s| !s.is_empty());
                        }
                        "content" => match msg_type {
                            Some(MsgType::Other) => {
                                let _ = map.next_value::<IgnoredAny>()?;
                            }
                            Some(MsgType::User) => {
                                content = map
                                    .next_value_seed(ContentSeed {
                                        mode: ContentMode::UserOnly,
                                    })?
                                    .unwrap_or_default();
                            }
                            Some(MsgType::Gemini) => {
                                content = map
                                    .next_value_seed(ContentSeed {
                                        mode: ContentMode::GeminiOnly,
                                    })?
                                    .unwrap_or_default();
                            }
                            None => {
                                content = map
                                    .next_value_seed(ContentSeed {
                                        mode: ContentMode::Both,
                                    })?
                                    .unwrap_or_default();
                            }
                        },
                        "displayContent" => match msg_type {
                            Some(MsgType::Gemini | MsgType::Other) => {
                                let _ = map.next_value::<IgnoredAny>()?;
                            }
                            Some(MsgType::User) | None => {
                                display_content =
                                    map.next_value_seed(ContentSeed {
                                        mode: ContentMode::UserOnly,
                                    })?;
                            }
                        },
                        "toolCalls" => {
                            has_tool_calls =
                                map.next_value_seed(HasAnyElementSeed)?;
                        }
                        "thoughts" => {
                            thoughts_survives =
                                map.next_value_seed(ThoughtsSurvivesSeed)?;
                        }
                        "tokens" => {
                            tokens_used =
                                map.next_value_seed(TokensUsedSeed)?;
                        }
                        "sessionId" => {
                            merge.has_session_id = true;
                            merge.session_id = map
                                .next_value_seed(OptStrSeed)?
                                .map(std::borrow::Cow::into_owned);
                        }
                        "projectHash" => {
                            merge.has_project_hash =
                                map.next_value_seed(OptStrSeed)?.is_some();
                        }
                        "startTime" => {
                            merge.start_time = FieldUpdate::Set(
                                map.next_value_seed(OptStrSeed)?.and_then(
                                    |s| crate::session::parse_timestamp(&s),
                                ),
                            );
                        }
                        "lastUpdated" => {
                            merge.last_updated = FieldUpdate::Set(
                                map.next_value_seed(OptStrSeed)?.and_then(
                                    |s| crate::session::parse_timestamp(&s),
                                ),
                            );
                        }
                        "summary" => {
                            merge.summary = FieldUpdate::Set(
                                map.next_value_seed(OptStrSeed)?
                                    .map(std::borrow::Cow::into_owned),
                            );
                        }
                        "messages" => {
                            merge.messages =
                                map.next_value_seed(OptMessagesSeed)?;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }

                let resolved_type = msg_type.unwrap_or(MsgType::Other);
                if resolved_type != MsgType::User {
                    content.user_text = String::new();
                    display_content = None;
                } else if display_content.is_some() {
                    content.user_text = String::new();
                }

                Ok(MetaLine {
                    rewind_to,
                    patch,
                    id,
                    message: MetaMessage {
                        msg_type: resolved_type,
                        timestamp,
                        model,
                        content,
                        display_content,
                        has_tool_calls,
                        thoughts_survives,
                        tokens_used,
                    },
                    set,
                    merge,
                })
            }
        }
        deserializer.deserialize_map(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fallback_time() -> Timestamp {
        crate::session::parse_timestamp("2026-01-15T12:00:00.000Z").unwrap()
    }

    fn assert_parity(contents: &str) {
        let full = parse(contents, || Ok(fallback_time())).unwrap();
        let meta = scan_meta_str(contents, || Ok(fallback_time())).unwrap();
        match (full, meta) {
            (None, None) => {}
            (Some(chat), Some(meta)) => {
                assert_eq!(meta.id, chat.id, "id mismatch");
                assert_eq!(meta.title, chat.title, "title mismatch");
                assert_eq!(meta.created, chat.created, "created mismatch");
                assert_eq!(meta.updated, chat.updated, "updated mismatch");
                assert_eq!(meta.model, chat.model, "model mismatch");
                assert_eq!(
                    meta.message_count,
                    chat.messages.len(),
                    "message_count mismatch for: {contents}"
                );
            }
            (full, meta) => panic!(
                "presence mismatch: full={}, meta={}",
                full.is_some(),
                meta.is_some()
            ),
        }
    }

    fn jsonl(records: &[Value]) -> String {
        records
            .iter()
            .map(|r| serde_json::to_string(r).unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn parity_jsonl_replay_patches_rewind_and_set() {
        let content = jsonl(&[
            json!({
                "sessionId": "sess-1",
                "projectHash": "abc",
                "startTime": "2026-01-15T12:00:00.000Z",
                "lastUpdated": "2026-01-15T12:00:00.000Z"
            }),
            json!({
                "id": "u0",
                "timestamp": "2026-01-15T12:00:01.000Z",
                "type": "user",
                "content": "<session_context>ignored for title</session_context>"
            }),
            json!({
                "id": "u1",
                "timestamp": "2026-01-15T12:00:02.000Z",
                "type": "user",
                "content": "<hook_context>also ignored for title</hook_context>"
            }),
            json!({
                "id": "u2",
                "timestamp": "2026-01-15T12:00:03.000Z",
                "type": "user",
                "content": "raw fallback",
                "displayContent": [{"text": "<t3_code_instructions>inst</t3_code_instructions>\n<user_request>\nReal prompt\n</user_request>"}]
            }),
            json!({
                "id": "g1",
                "timestamp": "2026-01-15T12:00:04.000Z",
                "type": "gemini",
                "model": "gemini-2.5-pro",
                "content": "",
                "thoughts": [{"subject": "Plan", "description": "Read files"}],
                "toolCalls": [{"id": "t1", "name": "read_file", "args": {"path": "a.rs"}, "status": "success", "result": "huge"}]
            }),
            json!({
                "id": "g2",
                "timestamp": "2026-01-15T12:00:05.000Z",
                "type": "gemini",
                "model": "gemini-2.5-flash",
                "content": "will be patched away"
            }),
            json!({
                "$patch": {
                    "id": "g2",
                    "content": "<system-reminder>only hidden</system-reminder>",
                    "updates": [
                        {"id": "u0", "content": "<session_context>still hidden</session_context>"}
                    ],
                    "removeIds": ["u1"],
                    "orderIds": ["u2", "g1", "u0"]
                }
            }),
            json!({
                "id": "g3",
                "timestamp": "2026-01-15T12:00:06.000Z",
                "type": "gemini",
                "content": "dropped by rewind"
            }),
            json!({"$rewindTo": "g3"}),
            json!({
                "$set": {
                    "lastUpdated": "2026-01-15T12:05:00.000Z"
                }
            }),
        ]);
        assert_parity(&content);
        let meta = scan_meta_str(&content, || Ok(fallback_time()))
            .unwrap()
            .unwrap();
        assert_eq!(meta.title.as_deref(), Some("Real prompt"));
        assert_eq!(meta.model.as_deref(), Some("gemini-2.5-pro"));
        assert_eq!(meta.message_count, 3);
    }

    #[test]
    fn parity_pretty_and_minified_json_with_and_without_project_hash() {
        let doc = json!({
            "sessionId": "sess-json",
            "startTime": "2026-01-15T12:00:00.000Z",
            "lastUpdated": "2026-01-15T12:01:00.000Z",
            "summary": "<t3_code_instructions>x</t3_code_instructions>\n<user_request>\nSummary title\n</user_request>",
            "messages": [
                {
                    "content": [{"text": "hello"}],
                    "type": "user",
                    "id": "u1",
                    "timestamp": "2026-01-15T12:00:10.000Z"
                },
                {
                    "id": "g1",
                    "type": "gemini",
                    "model": "  gemini-2.5-pro  ",
                    "content": [{"functionCall": {"id": "c1", "name": "ls", "args": {"a": 1}}}],
                    "timestamp": "2026-01-15T12:00:20.000Z"
                },
                {
                    "id": "u2",
                    "type": "user",
                    "content": [{"functionResponse": {"id": "c1", "name": "ls", "response": {"output": "lots of data"}}}],
                    "timestamp": "2026-01-15T12:00:30.000Z"
                }
            ]
        });
        let pretty = serde_json::to_string_pretty(&doc).unwrap();
        let minified = serde_json::to_string(&doc).unwrap();
        assert_parity(&pretty);
        assert_parity(&minified);

        let mut with_hash = doc;
        with_hash["projectHash"] = json!("hash123");
        assert_parity(&serde_json::to_string_pretty(&with_hash).unwrap());
        assert_parity(&serde_json::to_string(&with_hash).unwrap());
    }

    #[test]
    fn parity_retention_edge_cases() {
        let cases = [
            // Missing sessionId -> None
            jsonl(&[json!({"id": "u1", "type": "user", "content": "hi"})]),
            // Only empty-after-clean messages -> None
            jsonl(&[
                json!({"sessionId": "s-empty", "projectHash": "h"}),
                json!({"id": "u1", "type": "user", "content": "<system-reminder>hidden</system-reminder>"}),
                json!({"id": "g1", "type": "gemini", "model": "m1", "content": "<system-reminder>hidden</system-reminder>"}),
            ]),
            // Positive-only tokens keeps assistant message even with empty content
            jsonl(&[
                json!({"sessionId": "s-tok", "projectHash": "h"}),
                json!({"id": "g0", "type": "gemini", "model": "dropped-model", "content": "", "tokens": {"input": 0, "output": 0}}),
                json!({"id": "g1", "type": "gemini", "model": "kept-model", "content": "", "tokens": {"thoughts": "3"}}),
                json!({"id": "g2", "type": "gemini", "model": "later-model", "content": "", "tokens": {"cached": 1.5}}),
            ]),
            // Inline thought: true suppresses thoughts fallback even if empty
            jsonl(&[
                json!({"sessionId": "s-thought", "projectHash": "h"}),
                json!({
                    "id": "g1",
                    "type": "gemini",
                    "model": "suppressed-model",
                    "content": [{"thought": true, "text": "<system-reminder>x</system-reminder>"}],
                    "thoughts": [{"subject": "Fallback", "description": "Would keep if used"}]
                }),
                json!({
                    "id": "g2",
                    "type": "gemini",
                    "model": "fallback-model",
                    "content": [{"text": "   "}],
                    "thoughts": [{"subject": "Fallback", "description": "Keeps message"}]
                }),
            ]),
            // Non-null empty displayContent overrides non-empty content
            jsonl(&[
                json!({"sessionId": "s-dc", "projectHash": "h"}),
                json!({"id": "u1", "type": "user", "content": "visible", "displayContent": ""}),
                json!({"id": "u2", "type": "user", "content": "visible2", "displayContent": null}),
            ]),
            // Patch content to null clears content
            jsonl(&[
                json!({"sessionId": "s-null-patch", "projectHash": "h"}),
                json!({"id": "u1", "type": "user", "content": "hello"}),
                json!({"$patch": {"id": "u1", "content": null}}),
            ]),
            // $set replaces messages
            jsonl(&[
                json!({"sessionId": "s-set", "projectHash": "h"}),
                json!({"id": "u1", "type": "user", "content": "old"}),
                json!({
                    "$set": {
                        "messages": [
                            {"id": "u2", "type": "user", "content": "new"}
                        ]
                    }
                }),
            ]),
            // Corrupt first line in JSONL falls back to line-by-line replay
            format!(
                "corrupt first line\n{}",
                jsonl(&[
                    json!({"sessionId": "s-corrupt", "projectHash": "h"}),
                    json!({"id": "u1", "type": "user", "content": "survived"}),
                ])
            ),
        ];

        for case in &cases {
            assert_parity(case);
        }
    }

    #[test]
    fn pretty_printed_json_performs_zero_failed_line_parses() {
        let mut messages = Vec::new();
        for i in 0..50 {
            messages.push(json!({
                "id": format!("u{i}"),
                "type": "user",
                "timestamp": "2026-01-15T12:00:00.000Z",
                "content": format!("Question {i}")
            }));
            messages.push(json!({
                "id": format!("g{i}"),
                "type": "gemini",
                "timestamp": "2026-01-15T12:00:01.000Z",
                "model": "gemini-2.5-pro",
                "content": format!("Answer {i}"),
                "toolCalls": [{"id": format!("t{i}"), "name": "read_file", "args": {"path": "a.rs"}, "result": "payload"}]
            }));
        }
        let doc = json!({
            "sessionId": "pretty-1",
            "projectHash": "hash",
            "startTime": "2026-01-15T12:00:00.000Z",
            "lastUpdated": "2026-01-15T12:05:00.000Z",
            "messages": messages
        });
        let pretty = serde_json::to_string_pretty(&doc).unwrap();
        assert!(pretty.lines().count() > 500);

        let mut line_attempts = 0_usize;
        let mut doc_attempts = 0_usize;
        let mut conv = MetaConversation::default();
        replay_lines_or_doc(
            &pretty,
            &mut conv,
            |line, state| {
                line_attempts += 1;
                if let Some(record) = deserialize_seed(line, MetaLineSeed) {
                    state.apply(record);
                    true
                } else {
                    false
                }
            },
            |raw, state| {
                doc_attempts += 1;
                if let Some(record) = deserialize_seed(raw, MetaDocSeed) {
                    state.merge(record, false);
                    true
                } else {
                    false
                }
            },
            |state| state.has_session_id_key,
            |state| *state = MetaConversation::default(),
        );
        assert_eq!(line_attempts, 0);
        assert_eq!(doc_attempts, 1);
        let meta = conv.finalize(|| Ok(fallback_time())).unwrap().unwrap();
        assert_eq!(meta.id, "pretty-1");
        assert_eq!(meta.message_count, 100);
        assert_eq!(meta.model.as_deref(), Some("gemini-2.5-pro"));
    }
}
