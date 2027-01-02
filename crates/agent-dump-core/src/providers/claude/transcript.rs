use crate::compat::value::{field, string, text, truthy};
use crate::providers::contract::{DiagnosticSink, RecoverableDiagnostic};
use crate::providers::serde_stream::{KeySeed, OptStrSeed, ignore_other};
use crate::providers::text::{clean, clean_messages};
use crate::session::assembly::{AssistantFold, backfill};
use crate::session::usage::SessionUsage;
use crate::session::{
    ImagePart, Message, Part, Session, SessionData, Stats, TextPart, ToolPart,
    parse_timestamp,
};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::sync::Arc;

#[derive(Default)]
pub struct Decoder {
    agent: &'static str,
    messages: Vec<Message>,
    pending: HashMap<String, (usize, usize)>,
    assistant_calls: HashMap<String, Vec<String>>,
    requests: HashMap<String, usize>,
    children: Arc<HashMap<String, String>>,
    current: Option<usize>,
    assistant_fold: AssistantFold,
    latest_text: Option<usize>,
}

fn output_parts(content: &Value, timestamp: i64) -> Vec<Part> {
    let text_part = |value: String| {
        let value = clean(&value);
        (!value.is_empty()).then(|| Part::text(value, timestamp))
    };
    match content {
        Value::Null => vec![],
        Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                Value::Object(_)
                    if item["type"] == "image" && !item["source"].is_null() =>
                {
                    image(&item["source"], timestamp)
                }
                Value::Object(_) => text_part(
                    item.get("text")
                        .or_else(|| item.get("content"))
                        .map(string)
                        .unwrap_or_default(),
                ),
                Value::String(value) => text_part(value.clone()),
                _ => None,
            })
            .collect(),
        _ => text_part(string(content)).into_iter().collect(),
    }
}

fn image(source: &Value, timestamp: i64) -> Option<Part> {
    let data = text(&source["data"]);
    let mime_type = text(&source["media_type"]);
    (!data.is_empty() && mime_type.starts_with("image/")).then(|| {
        Part::Image(ImagePart {
            mime_type: Some(mime_type.into()),
            data: data.into(),
            time_created: timestamp,
        })
    })
}

fn user_parts(content: &Value, timestamp: i64) -> Vec<Part> {
    match content {
        Value::String(_) => output_parts(content, timestamp),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                let text = match item {
                    Value::Object(_) if item["type"] != "tool_result" => {
                        field(item, "text")
                    }
                    Value::String(value) => value.clone(),
                    _ => return None,
                };
                (!text.trim().is_empty()).then(|| Part::text(text, timestamp))
            })
            .collect(),
        _ => vec![],
    }
}

fn valid_model(source: &Value) -> Option<&Value> {
    let model = source.get("model")?;
    if !truthy(model) {
        return None;
    }
    if model.as_str().is_some_and(super::is_synthetic_model) {
        return None;
    }
    Some(model)
}

fn apply_model(message: &mut Message, source: &Value) {
    if let Some(model) = valid_model(source)
        && message.model.as_ref().is_none_or(|value| !truthy(value))
    {
        message.model = Some(model.clone());
    }
}

fn has_positive_usage(usage: &Map<String, Value>) -> bool {
    usage.values().any(super::has_positive_usage_value)
}

fn has_visible_assistant_content(content: &Value) -> bool {
    content.as_array().into_iter().flatten().any(|item| {
        match text(&item["type"]) {
            "text" => !clean(&field(item, "text")).is_empty(),
            "thinking" => !clean(&field(item, "thinking")).is_empty(),
            "tool_use" => true,
            _ => false,
        }
    })
}

impl Decoder {
    pub fn new(
        agent: &'static str,
        children: Arc<HashMap<String, String>>,
    ) -> Self {
        Self {
            agent,
            children,
            ..Self::default()
        }
    }

    pub const fn reset(&mut self) {
        self.current = None;
        self.latest_text = None;
    }

    fn push(
        &mut self,
        id: &str,
        source: &Value,
        timestamp: i64,
        part: Part,
    ) -> usize {
        let tool = matches!(part, Part::Tool(_));
        let text = matches!(part, Part::Text(_));
        let mut parts = vec![part];
        let target = if tool {
            let target = self.latest_text.or(self.current);
            if let Some(index) = target {
                self.messages[index].parts.append(&mut parts);
            }
            target
        } else {
            self.assistant_fold.fold(
                &mut self.messages,
                self.current,
                &mut parts,
                !text,
            )
        };
        let index = target.unwrap_or_else(|| {
            let mut message =
                Message::new(id.to_owned(), "assistant", timestamp, parts);
            message.agent = Some(self.agent.into());
            if tool {
                message.mode = Some("tool".into());
            }
            self.messages.push(message);
            self.messages.len() - 1
        });
        apply_model(&mut self.messages[index], source);
        self.current = Some(index);
        if text {
            self.latest_text = Some(index);
        }
        index
    }

    fn assistant(&mut self, record: &Value, source: &Value, timestamp: i64) {
        let id = field(record, "uuid");
        let key = Some(text(&record["requestId"]).trim())
            .filter(|key| !key.is_empty())
            .unwrap_or_else(|| text(&record["uuid"]).trim())
            .to_owned();
        let synthetic = source["model"]
            .as_str()
            .is_some_and(super::is_synthetic_model);
        let usage = source["usage"].as_object().filter(|_| !key.is_empty());
        let positive_usage = usage.is_some_and(has_positive_usage);
        if synthetic
            && !positive_usage
            && !has_visible_assistant_content(&source["content"])
        {
            return;
        }
        let mut usage_index =
            usage.and_then(|_| self.requests.get(&key).copied());
        if usage.is_some() && usage_index.is_none() {
            self.reset();
        }
        let mut calls = Vec::new();
        for item in source["content"].as_array().into_iter().flatten() {
            let (part, call_id) = match text(&item["type"]) {
                "text" | "thinking" => {
                    let reasoning = item["type"] == "thinking";
                    let body = clean(&field(
                        item,
                        if reasoning { "thinking" } else { "text" },
                    ));
                    if body.is_empty() {
                        continue;
                    }
                    let part = if reasoning {
                        Part::Reasoning(TextPart {
                            text: body,
                            time_created: timestamp,
                        })
                    } else {
                        Part::text(body, timestamp)
                    };
                    (part, String::new())
                }
                "tool_use" => {
                    let name = field(item, "name");
                    let raw_id = field(item, "id");
                    let call_id = raw_id.trim().to_owned();
                    let input =
                        item.get("input").cloned().unwrap_or_else(|| json!({}));
                    let part = Part::Tool(Box::new(ToolPart {
                        subagent_type: None,
                        tool: name.clone(),
                        call_id: raw_id,
                        title: format!("Tool: {name}"),
                        state: json!({
                            "status": "running",
                            "input": input,
                            "output": null,
                        })
                        .as_object()
                        .unwrap()
                        .clone(),
                        time_created: timestamp,
                        nickname: None,
                        subagent_id: self.children.get(&call_id).cloned(),
                    }));
                    (part, call_id)
                }
                _ => continue,
            };
            let index = self.push(&id, source, timestamp, part);
            usage_index.get_or_insert(index);
            if !call_id.is_empty() {
                let message = &mut self.messages[index];
                self.pending
                    .insert(call_id.clone(), (index, message.parts.len() - 1));
                calls.push(call_id);
            }
        }
        if !calls.is_empty() {
            self.assistant_calls.insert(id.clone(), calls);
        }
        if let Some(usage) = usage {
            let index = usage_index.unwrap_or_else(|| {
                let mut message =
                    Message::new(id, "assistant", timestamp, Vec::new());
                message.agent = Some(self.agent.into());
                self.messages.push(message);
                self.current = Some(self.messages.len() - 1);
                self.messages.len() - 1
            });
            self.requests.insert(key, index);
            let message = &mut self.messages[index];
            message.tokens.clone_from(usage);
            if let Some(model) = valid_model(source) {
                message.model = Some(model.clone());
            }
        }
    }

    fn fallback(
        &mut self,
        id: String,
        timestamp: i64,
        parts: Vec<Part>,
        call_id: Option<String>,
    ) {
        if !parts.is_empty() {
            let mut message = Message::new(id, "tool", timestamp, parts);
            message.tool_call_id = call_id;
            self.messages.push(message);
        }
    }

    fn user(
        &mut self,
        record: &Value,
        source: &Value,
        timestamp: i64,
    ) -> crate::Result<()> {
        let empty = Value::String(String::new());
        let content = source.get("content").unwrap_or(&empty);
        let visible = user_parts(content, timestamp);
        if let Some(items) = content.as_array() {
            let mut updates = Map::new();
            let result = &record["toolUseResult"];
            if let Some(success) = result["success"].as_bool() {
                updates.insert(
                    "status".into(),
                    if success { "completed" } else { "error" }.into(),
                );
            }
            if truthy(&result["commandName"]) {
                updates.insert(
                    "metadata".into(),
                    json!({"commandName": result["commandName"]}),
                );
            }
            for item in
                items.iter().filter(|item| item["type"] == "tool_result")
            {
                let mut call_id = field(item, "tool_use_id").trim().to_owned();
                if call_id.is_empty() {
                    let uuid = field(record, "sourceToolAssistantUUID")
                        .trim()
                        .to_owned();
                    if let Some(calls) = self
                        .assistant_calls
                        .get(&uuid)
                        .filter(|calls| calls.len() == 1)
                    {
                        call_id.clone_from(&calls[0]);
                    }
                }
                let parts = output_parts(&item["content"], timestamp);
                let mut updates = updates.clone();
                if item["is_error"] == true {
                    updates.insert("status".into(), "error".into());
                }
                if let Some(tool) = backfill(
                    &mut self.messages,
                    &self.pending,
                    &call_id,
                    &parts,
                    Some(updates),
                )? {
                    if !parts.is_empty() && tool.state["status"] == "running" {
                        tool.state.insert("status".into(), "completed".into());
                    }
                } else {
                    self.fallback(
                        field(record, "uuid"),
                        timestamp,
                        parts,
                        (!call_id.is_empty()).then_some(call_id),
                    );
                }
            }
        }
        if !visible.is_empty() {
            self.messages.push(Message::new(
                field(record, "uuid"),
                "user",
                timestamp,
                visible,
            ));
        }
        self.reset();
        Ok(())
    }

    fn record(&mut self, record: &Value) -> crate::Result<()> {
        if record["isMeta"] == true {
            return Ok(());
        }
        if !matches!(
            text(&record["type"]),
            "assistant" | "user" | "tool_result"
        ) {
            return Ok(());
        }
        let empty = json!({});
        let source = record.get("message").unwrap_or(&empty);
        if !source.is_object() {
            return Err(format!(
                "'{}' object has no attribute 'get'",
                crate::compat::value::type_name(source)
            )
            .into());
        }
        let timestamp = parse_timestamp(text(&record["timestamp"]))
            .map_or(0, crate::session::timestamp::Timestamp::as_millisecond);
        match text(&record["type"]) {
            "assistant" => self.assistant(record, source, timestamp),
            "user" => self.user(record, source, timestamp)?,
            "tool_result" => {
                self.fallback(
                    field(record, "uuid"),
                    timestamp,
                    output_parts(&source["content"], timestamp),
                    None,
                );
                self.reset();
            }
            _ => (),
        }
        Ok(())
    }

    pub fn convert(
        &mut self,
        record: &Value,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<()> {
        if let Err(error) = self.record(record) {
            diagnostics(RecoverableDiagnostic::MessageConvertFailed(
                error.to_string(),
            ))?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> Vec<Message> {
        for message in &mut self.messages {
            if message.role != "assistant" {
                continue;
            }
            let children: HashSet<&str> = message
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::Tool(tool) => tool.subagent_id.as_deref(),
                    _ => None,
                })
                .collect();
            message.subagent_id = (children.len() == 1)
                .then(|| children.into_iter().next().map(str::to_owned))
                .flatten();
        }
        clean_messages(&mut self.messages);
        self.messages
    }
}

fn add_usage_object(
    stats: &mut Stats,
    usage: &Map<String, Value>,
) -> crate::Result<()> {
    let field = |key: &str| usage.get(key).unwrap_or(&Value::Null);
    stats.add_tokens(field("input_tokens"), field("output_tokens"))?;
    let cache_read = field("cache_read_input_tokens");
    stats.add_tokens(cache_read, &Value::Null)?;
    stats.total_cache_read_tokens = stats
        .total_cache_read_tokens
        .saturating_add(crate::session::usage::value_to_u64(cache_read));

    if let Some(cache_write) = usage
        .get("cache_creation_input_tokens")
        .filter(|value| value.is_number())
    {
        stats.add_tokens(cache_write, &Value::Null)?;
        stats.total_cache_write_tokens = stats
            .total_cache_write_tokens
            .saturating_add(crate::session::usage::value_to_u64(cache_write));
    } else if let Some(creation) =
        usage.get("cache_creation").and_then(Value::as_object)
    {
        for key in ["ephemeral_5m_input_tokens", "ephemeral_1h_input_tokens"] {
            if let Some(value) = creation.get(key) {
                stats.add_tokens(value, &Value::Null)?;
                stats.total_cache_write_tokens = stats
                    .total_cache_write_tokens
                    .saturating_add(crate::session::usage::value_to_u64(value));
            }
        }
    }
    Ok(())
}

pub fn read(
    session: &Session,
    agent: &'static str,
    children: Arc<HashMap<String, String>>,
    diagnostics: &mut DiagnosticSink<'_>,
) -> crate::Result<SessionData> {
    let mut decoder = Decoder::new(agent, children);
    crate::providers::jsonl::scan(
        &session.source_path,
        diagnostics,
        |record, diagnostics| decoder.convert(&record, diagnostics),
    )?;
    let messages = decoder.finish();
    let mut stats = Stats {
        message_count: messages.len(),
        ..Stats::default()
    };
    for message in &messages {
        add_usage_object(&mut stats, &message.tokens)?;
        if let Some(iterations) =
            message.tokens.get("iterations").and_then(Value::as_array)
        {
            for iteration in iterations {
                let Some(obj) = iteration.as_object() else {
                    continue;
                };
                // Non-advisor iterations (e.g. `type == "message"`) are already
                // included in the top-level usage counts.
                if obj.get("type").and_then(Value::as_str)
                    == Some("advisor_message")
                {
                    add_usage_object(&mut stats, obj)?;
                }
            }
        }
    }
    Ok(session.payload(messages, stats))
}

enum UsageMessage {
    Missing,
    NonObject(&'static str),
    Object {
        model: Option<Value>,
        usage: Option<Map<String, Value>>,
    },
}

struct UsageRecord<'a> {
    kind: Option<Cow<'a, str>>,
    is_meta: bool,
    uuid: Option<Cow<'a, str>>,
    request_id: Option<Cow<'a, str>>,
    message: UsageMessage,
}

struct BoolTrueSeed;

impl<'de> serde::de::DeserializeSeed<'de> for BoolTrueSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<bool, D::Error> {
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

struct OptMapSeed;

impl<'de> serde::de::DeserializeSeed<'de> for OptMapSeed {
    type Value = Option<Map<String, Value>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<Map<String, Value>>;
            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = Map::new();
                while let Some((k, mut v)) =
                    map.next_entry::<String, Value>()?
                {
                    crate::compat::json::normalize(&mut v);
                    out.insert(k, v);
                }
                Ok(Some(out))
            }
            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct UsageMessageSeed;

impl<'de> serde::de::DeserializeSeed<'de> for UsageMessageSeed {
    type Value = UsageMessage;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = UsageMessage;
            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a message object")
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(UsageMessage::NonObject("bool"))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(UsageMessage::NonObject("int"))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(UsageMessage::NonObject("int"))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(UsageMessage::NonObject("float"))
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(UsageMessage::NonObject("str"))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(UsageMessage::NonObject("NoneType"))
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(UsageMessage::NonObject("NoneType"))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(UsageMessage::NonObject("list"))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut model = None;
                let mut usage = None;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "model" => {
                            let mut v: Value = map.next_value()?;
                            crate::compat::json::normalize(&mut v);
                            model = Some(v);
                        }
                        "usage" => {
                            usage = map.next_value_seed(OptMapSeed)?;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(UsageMessage::Object { model, usage })
            }
        }
        deserializer.deserialize_any(V)
    }
}

fn parse_usage_record(bytes: &[u8]) -> Option<UsageRecord<'_>> {
    struct V;
    impl<'de> serde::de::Visitor<'de> for V {
        type Value = UsageRecord<'de>;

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
            let mut out = UsageRecord {
                kind: None,
                is_meta: false,
                uuid: None,
                request_id: None,
                message: UsageMessage::Missing,
            };
            while let Some(key) = map.next_key_seed(KeySeed)? {
                match key.as_ref() {
                    "type" => out.kind = map.next_value_seed(OptStrSeed)?,
                    "isMeta" => {
                        out.is_meta = map.next_value_seed(BoolTrueSeed)?;
                    }
                    "uuid" => out.uuid = map.next_value_seed(OptStrSeed)?,
                    "requestId" => {
                        out.request_id = map.next_value_seed(OptStrSeed)?;
                    }
                    "message" => {
                        out.message = map.next_value_seed(UsageMessageSeed)?;
                    }
                    _ => {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
            }
            Ok(out)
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

fn usage_record_from_value(record: &Value) -> UsageRecord<'static> {
    let opt = |v: &Value| v.as_str().map(|s| Cow::Owned(s.to_owned()));
    let message = match record.get("message") {
        None => UsageMessage::Missing,
        Some(Value::Object(obj)) => UsageMessage::Object {
            model: obj.get("model").cloned(),
            usage: obj.get("usage").and_then(Value::as_object).cloned(),
        },
        Some(other) => {
            UsageMessage::NonObject(crate::compat::value::type_name(other))
        }
    };
    UsageRecord {
        kind: opt(&record["type"]),
        is_meta: record["isMeta"] == true,
        uuid: opt(&record["uuid"]),
        request_id: opt(&record["requestId"]),
        message,
    }
}

fn valid_model_opt(model: Option<&Value>) -> Option<&Value> {
    let model = model?;
    if !truthy(model) {
        return None;
    }
    if model.as_str().is_some_and(super::is_synthetic_model) {
        return None;
    }
    Some(model)
}

fn finalize_usage(
    session: &Session,
    messages: Vec<Message>,
) -> crate::Result<SessionUsage> {
    let mut stats = Stats {
        message_count: session.message_count.unwrap_or(messages.len()),
        ..Stats::default()
    };
    for message in &messages {
        add_usage_object(&mut stats, &message.tokens)?;
        if let Some(iterations) =
            message.tokens.get("iterations").and_then(Value::as_array)
        {
            for iteration in iterations {
                let Some(obj) = iteration.as_object() else {
                    continue;
                };
                if obj.get("type").and_then(Value::as_str)
                    == Some("advisor_message")
                {
                    add_usage_object(&mut stats, obj)?;
                }
            }
        }
    }
    Ok(SessionUsage::from_session_data(
        &session.payload(messages, stats),
        &session.model,
    ))
}

#[allow(clippy::cognitive_complexity)]
pub fn read_usage(
    session: &Session,
    diagnostics: &mut DiagnosticSink<'_>,
) -> crate::Result<SessionUsage> {
    let path = &session.source_path;
    let mut reader = std::io::BufReader::with_capacity(
        64 * 1024,
        crate::storage::source_io::open(path)?,
    );
    let mut line = Vec::new();
    let mut number = 0usize;
    let mut skipped = Vec::new();
    let mut skipped_count = 0usize;

    let mut messages: Vec<Message> = Vec::new();
    let mut requests: HashMap<String, usize> = HashMap::new();
    let mut current: Option<usize> = None;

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
        let need_reset_tracking = current.is_some_and(|idx| {
            messages[idx].model.as_ref().is_none_or(|m| !truthy(m))
        });
        if !need_reset_tracking
            && !crate::compat::json::contains_bytes(trimmed, b"\"assistant\"")
            && !crate::compat::json::contains_bytes(trimmed, b"\"usage\"")
        {
            continue;
        }
        let record = if let Some(fast) = parse_usage_record(trimmed) {
            fast
        } else if let Some(value) = crate::compat::json::from_slice_opt(trimmed)
            .filter(Value::is_object)
        {
            usage_record_from_value(&value)
        } else {
            if terminated {
                skipped_count += 1;
                if skipped.len() < 5 {
                    skipped.push(number);
                }
            }
            continue;
        };
        if record.is_meta {
            continue;
        }
        let kind = record.kind.as_deref().unwrap_or("");
        if !matches!(kind, "assistant" | "user" | "tool_result") {
            continue;
        }
        let (model_val, usage_map) = match record.message {
            UsageMessage::Missing => (None, None),
            UsageMessage::NonObject(name) => {
                diagnostics(RecoverableDiagnostic::MessageConvertFailed(
                    format!("'{name}' object has no attribute 'get'"),
                ))?;
                continue;
            }
            UsageMessage::Object { model, usage } => (model, usage),
        };
        if kind != "assistant" {
            current = None;
            continue;
        }
        let key = record
            .request_id
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .or_else(|| {
                record
                    .uuid
                    .as_deref()
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
            })
            .unwrap_or("");
        let synthetic = model_val
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(super::is_synthetic_model);
        let usage = usage_map.filter(|_| !key.is_empty());
        let positive_usage = usage.as_ref().is_some_and(has_positive_usage);
        if synthetic && !positive_usage {
            let visible = crate::compat::json::from_slice_opt(trimmed)
                .is_some_and(|v| {
                    has_visible_assistant_content(&v["message"]["content"])
                });
            if !visible {
                continue;
            }
        }
        let usage_index =
            usage.as_ref().and_then(|_| requests.get(key).copied());
        if usage.is_some() && usage_index.is_none() {
            current = None;
        }
        if let Some(usage) = usage {
            let index = usage_index.unwrap_or_else(|| {
                let idx = messages.len();
                messages.push(Message::new(
                    String::new(),
                    "assistant",
                    0,
                    Vec::new(),
                ));
                current = Some(idx);
                idx
            });
            requests.insert(key.to_owned(), index);
            let message = &mut messages[index];
            message.tokens = usage;
            if let Some(model) = valid_model_opt(model_val.as_ref()) {
                message.model = Some(model.clone());
            }
        } else if let Some(idx) = current
            && messages[idx].model.as_ref().is_none_or(|m| !truthy(m))
            && let Some(model) = valid_model_opt(model_val.as_ref())
            && crate::compat::json::from_slice_opt(trimmed).is_some_and(|v| {
                has_visible_assistant_content(&v["message"]["content"])
            })
        {
            messages[idx].model = Some(model.clone());
        }
    }

    if skipped_count > 0 {
        diagnostics(RecoverableDiagnostic::JsonlRecordsSkipped {
            path: path.to_owned(),
            count: skipped_count,
            lines: skipped,
        })?;
    }

    finalize_usage(session, messages)
}
