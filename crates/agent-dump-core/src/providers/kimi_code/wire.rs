use crate::compat::value::{integer, pretty_json, text};
use crate::providers::kimi::timestamp;
use crate::providers::kimi::transcript::{arguments, content_text, tool_title};
use crate::providers::kimi::wire::Usage;
use crate::providers::serde_stream::{KeySeed, OptStrSeed, ignore_other};
use crate::session::assembly::backfill;
use crate::session::timestamp::Timestamp;
use crate::session::{ImagePart, Message, Part, PlanPart, TextPart, ToolPart};
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::Path;

#[derive(Default)]
pub struct Meta {
    pub message_count: usize,
    pub prompt: Option<String>,
    pub model: Option<String>,
}

#[derive(Default)]
pub struct Transcript {
    pub messages: Vec<Message>,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub input: i64,
    pub output: i64,
    provider: Option<String>,
    current: Option<usize>,
    pending: HashMap<String, (usize, usize)>,
    ignored: HashSet<String>,
}

fn tool_name(name: &str) -> &str {
    match name {
        "Read" => "read",
        "Write" => "write",
        "Edit" => "edit",
        "Bash" => "bash",
        "TodoList" => "todo",
        "AskUserQuestion" => "ask",
        "EnterPlanMode" => "plan mode",
        "ExitPlanMode" => "plan approved",
        _ => tool_title(name),
    }
}

fn tool(name: &str, id: &str, input: Option<Value>, time: i64) -> Part {
    Part::Tool(Box::new(ToolPart {
        subagent_type: None,
        tool: name.into(),
        call_id: id.into(),
        title: tool_name(name).into(),
        state: Map::from_iter([
            ("status".into(), "running".into()),
            ("input".into(), input.unwrap_or(Value::Null)),
            ("output".into(), Value::Null),
        ]),
        time_created: time,
        nickname: None,
        subagent_id: None,
    }))
}

fn clean(value: &Value) -> Option<String> {
    let cleaned = crate::providers::text::clean(text(value));
    (!cleaned.is_empty()).then_some(cleaned)
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn nonempty(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn image(value: &Value, time: i64) -> Option<Part> {
    let source = &value["source"];
    let kind = |expected| source["kind"] == expected;
    let url = string(&value["url"])
        .or_else(|| string(&value["imageUrl"]["url"]))
        .or_else(|| kind("url").then(|| string(&source["url"])).flatten());
    let data = string(&value["data"])
        .or_else(|| kind("base64").then(|| string(&source["data"])).flatten());
    let mime_type = string(&value["mime_type"])
        .or_else(|| string(&value["media_type"]))
        .or_else(|| {
            kind("base64")
                .then(|| string(&source["media_type"]))
                .flatten()
        })
        .unwrap_or_else(|| "application/octet-stream".into());
    // ImagePart has no URL field, so a URL image keeps its URL in `data`.
    let data = url
        .filter(|url| !url.is_empty())
        .or_else(|| data.filter(|data| !data.is_empty()))?;
    Some(Part::Image(ImagePart {
        mime_type: Some(mime_type),
        data: data.into(),
        time_created: time,
    }))
}

fn content_parts(content: &Value, time: i64) -> Vec<Part> {
    let items = content
        .as_array()
        .map_or_else(|| std::slice::from_ref(content), Vec::as_slice);
    items
        .iter()
        .filter_map(|item| {
            if item.is_string() {
                return clean(item).map(|body| Part::text(body, time));
            }
            match text(&item["type"]) {
                "text" => {
                    clean(&item["text"]).map(|body| Part::text(body, time))
                }
                "think" => clean(&item["think"]).map(|body| {
                    Part::Reasoning(TextPart {
                        text: body,
                        time_created: time,
                    })
                }),
                "plan" => clean(&item["text"]).map(|body| {
                    Part::Plan(PlanPart {
                        input: body,
                        output: Value::Null,
                        approval_status: if item["approved"] == false {
                            "fail"
                        } else {
                            "success"
                        }
                        .into(),
                        time_created: time,
                    })
                }),
                "image" => image(item, time),
                "image_url" => nonempty(&item["imageUrl"]["url"])
                    .or_else(|| nonempty(&item["url"]))
                    .map(|url| {
                        Part::Image(ImagePart {
                            mime_type: None,
                            data: url.into(),
                            time_created: time,
                        })
                    }),
                _ => None,
            }
        })
        .collect()
}

fn output_parts(output: &Value, time: i64) -> Vec<Part> {
    if output.is_array() || output.is_string() || output["type"] == "text" {
        content_parts(output, time)
    } else if output.is_null() {
        Vec::new()
    } else {
        content_parts(&pretty_json(output).into(), time)
    }
}

fn output_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .or_else(|| item["text"].as_str())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => content["text"].as_str().unwrap_or_default().to_owned(),
    }
}

impl Transcript {
    fn append(&mut self, id: String, role: &str, time: i64, parts: Vec<Part>) {
        let index = self.messages.len();
        for (position, part) in parts.iter().enumerate() {
            if let Part::Tool(tool) = part {
                self.pending.insert(tool.call_id.clone(), (index, position));
            }
        }
        let mut message = Message::new(id, role, time, parts);
        if role == "assistant" {
            message.agent = Some("kimi-code".into());
            message.model = self.model.clone().map(Value::String);
            message.provider.clone_from(&self.provider);
            message.mode = message
                .parts
                .iter()
                .all(|part| matches!(part, Part::Tool(_)))
                .then(|| "tool".into());
            self.current = Some(index);
        } else if role != "tool" {
            self.current = None;
        }
        self.messages.push(message);
    }

    fn part(&mut self, id: String, time: i64, part: Part) {
        let Some(index) = self.current else {
            self.append(id, "assistant", time, vec![part]);
            return;
        };
        let message = &mut self.messages[index];
        if let Part::Tool(tool) = &part {
            self.pending
                .insert(tool.call_id.clone(), (index, message.parts.len()));
            message.mode = Some("tool".into());
        }
        message.parts.push(part);
        if message.model.is_none() {
            message.model = self.model.clone().map(Value::String);
        }
        if message.provider.is_none() {
            message.provider.clone_from(&self.provider);
        }
    }

    fn result(
        &mut self,
        id: String,
        time: i64,
        call: &str,
        parts: Vec<Part>,
        updates: Map<String, Value>,
    ) -> crate::Result<()> {
        if backfill(
            &mut self.messages,
            &self.pending,
            call,
            &parts,
            Some(updates),
        )?
        .is_none()
            && !parts.is_empty()
        {
            let mut message = Message::new(id, "tool", time, parts);
            message.tool_call_id = (!call.is_empty()).then(|| call.into());
            self.messages.push(message);
        }
        Ok(())
    }

    fn usage(&mut self, record: &Value) {
        let usage = &record["usage"];
        if !usage.is_object() {
            return;
        }
        let cache_read = integer(&usage["inputCacheRead"]);
        let cache_write = integer(&usage["inputCacheCreation"]);
        let usage = Usage {
            input: integer(&usage["inputOther"])
                .saturating_add(cache_read)
                .saturating_add(cache_write),
            output: integer(&usage["output"]),
            cache_read,
            cache_write,
        };
        self.input = self.input.saturating_add(usage.input);
        self.output = self.output.saturating_add(usage.output);
        let model = string(&record["model"]).or_else(|| self.model.clone());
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
        if message.model.is_none() {
            message.model = model.map(Value::String);
        }
        usage.add_to(&mut message.tokens);
    }

    fn calls(&mut self, calls: &Value, time: i64) -> Vec<Part> {
        let mut parts = Vec::new();
        for call in calls.as_array().into_iter().flatten() {
            let function = Some(&call["function"])
                .filter(|function| function.is_object())
                .unwrap_or(call);
            let name = text(&function["name"]).trim();
            let id = text(&call["id"]).trim();
            if name.is_empty() || id.is_empty() {
                continue;
            }
            if name == "SetTodoList" {
                self.ignored.insert(id.into());
                continue;
            }
            let input = function
                .get("arguments")
                .filter(|value| !value.is_null())
                .or_else(|| call.get("arguments"))
                .map(arguments);
            parts.push(tool(name, id, input, time));
        }
        parts
    }

    fn message(
        &mut self,
        id: String,
        time: i64,
        message: &Value,
    ) -> crate::Result<()> {
        let raw_role = text(&message["role"]);
        let is_injection = raw_role == "user"
            && text(&message["origin"]["kind"]) == "injection";
        if raw_role == "user" && !is_injection && self.prompt.is_none() {
            self.prompt = crate::providers::kimi::user_title(&content_text(
                &message["content"],
            ));
        }
        if raw_role == "tool" {
            let call = text(&message["toolCallId"]).trim();
            if self.ignored.contains(call) {
                return Ok(());
            }
            let parts = output_parts(&message["content"], time);
            let status = if output_text(&message["content"])
                .trim_start()
                .starts_with("<system>ERROR:")
            {
                "error"
            } else {
                "completed"
            };
            let updates = Map::from_iter([("status".into(), status.into())]);
            return self.result(id, time, call, parts, updates);
        }
        if raw_role != "user" && raw_role != "assistant" {
            return Ok(());
        }
        let role = if is_injection { "system" } else { raw_role };
        let mut parts = content_parts(&message["content"], time);
        if role == "assistant" {
            parts.extend(self.calls(&message["toolCalls"], time));
        }
        if !parts.is_empty() {
            self.append(id, role, time, parts);
        }
        Ok(())
    }

    fn event(
        &mut self,
        id: String,
        time: i64,
        event: &Value,
    ) -> crate::Result<()> {
        match text(&event["type"]) {
            "step.begin" => self.current = None,
            "content.part" => {
                for part in content_parts(&event["part"], time) {
                    self.part(id.clone(), time, part);
                }
            }
            "tool.call" => {
                let name = text(&event["name"]).trim();
                let call = text(&event["toolCallId"]).trim();
                if name.is_empty() || call.is_empty() {
                    return Ok(());
                }
                if name == "SetTodoList" {
                    self.ignored.insert(call.into());
                    return Ok(());
                }
                let part = tool(name, call, event.get("args").cloned(), time);
                self.part(id, time, part);
            }
            "tool.result" => {
                let call = text(&event["toolCallId"]).trim();
                if call.is_empty() || self.ignored.contains(call) {
                    return Ok(());
                }
                let result = &event["result"];
                let parts = output_parts(&result["output"], time);
                let status = if result["isError"] == true {
                    "error"
                } else {
                    "completed"
                };
                let mut updates =
                    Map::from_iter([("status".into(), status.into())]);
                if let Some(note) = nonempty(&result["note"]) {
                    updates.insert(
                        "metadata".into(),
                        serde_json::json!({"note": note}),
                    );
                }
                self.result(id, time, call, parts, updates)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn record(&mut self, seq: usize, record: &Value) -> crate::Result<()> {
        let time =
            timestamp(&record["time"]).map_or(0, Timestamp::as_millisecond);
        let id = format!("wire-{seq}");
        match text(&record["type"]) {
            "llm.request" => {
                if let Some(model) = string(&record["model"]) {
                    self.model = Some(model);
                }
                if let Some(provider) = string(&record["provider"]) {
                    self.provider = Some(provider);
                }
            }
            "config.update" => {
                if let Some(model) = string(&record["modelAlias"]) {
                    self.model = Some(model);
                }
            }
            "usage.record" => self.usage(record),
            "context.append_message" => {
                self.message(id, time, &record["message"])?;
            }
            "context.append_loop_event" => {
                self.event(id, time, &record["event"])?;
            }
            "context.apply_compaction" => {
                if let Some(summary) = clean(&record["summary"]) {
                    let parts = vec![Part::text(summary, time)];
                    self.append(id, "compaction", time, parts);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn read(
    path: &Path,
    diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
) -> crate::Result<Transcript> {
    let mut transcript = Transcript::default();
    crate::providers::jsonl::scan_numbered(
        path,
        diagnostics,
        |seq, record, _| transcript.record(seq, &record),
    )?;
    Ok(transcript)
}

fn clean_nonempty_str(value: &str) -> bool {
    if value.contains('<') {
        !crate::providers::text::clean(value).is_empty()
    } else {
        !value.trim().is_empty()
    }
}

struct NonEmptyStrSeed;
impl<'de> DeserializeSeed<'de> for NonEmptyStrSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<bool, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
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

struct CleanNonEmptySeed;
impl<'de> DeserializeSeed<'de> for CleanNonEmptySeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<bool, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = bool;
            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }
            fn visit_str<E>(self, v: &str) -> Result<bool, E> {
                Ok(clean_nonempty_str(v))
            }
            ignore_other!(false, int, bool, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct ImageSourceMeta {
    kind: Option<String>,
    has_url: bool,
    has_data: bool,
}

struct ImageSourceSeed;
impl<'de> DeserializeSeed<'de> for ImageSourceSeed {
    type Value = ImageSourceMeta;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ImageSourceMeta;
            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = ImageSourceMeta::default();
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "kind" => {
                            out.kind = map
                                .next_value_seed(OptStrSeed)?
                                .map(Cow::into_owned);
                        }
                        "url" => {
                            out.has_url =
                                map.next_value_seed(NonEmptyStrSeed)?;
                        }
                        "data" => {
                            out.has_data =
                                map.next_value_seed(NonEmptyStrSeed)?;
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
            ignore_other!(ImageSourceMeta::default(), int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct UrlFieldSeed;
impl<'de> DeserializeSeed<'de> for UrlFieldSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<bool, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = bool;
            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<bool, A::Error> {
                let mut has_url = false;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    if key.as_ref() == "url" {
                        has_url = map.next_value_seed(NonEmptyStrSeed)?;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(has_url)
            }
            ignore_other!(false, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct ContentScan {
    has_part: bool,
    user_text: String,
    is_output_fallback: bool,
}

struct ContentItemSeed {
    collect_user_text: bool,
    output_mode: bool,
}

impl<'de> DeserializeSeed<'de> for ContentItemSeed {
    type Value = ContentScan;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V {
            collect_user_text: bool,
            output_mode: bool,
        }
        impl<'de> Visitor<'de> for V {
            type Value = ContentScan;
            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(ContentScan {
                    has_part: clean_nonempty_str(v),
                    user_text: if self.collect_user_text {
                        v.to_owned()
                    } else {
                        String::new()
                    },
                    is_output_fallback: false,
                })
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(ContentScan {
                    has_part: self.output_mode,
                    user_text: String::new(),
                    is_output_fallback: self.output_mode,
                })
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(ContentScan {
                    has_part: self.output_mode,
                    user_text: String::new(),
                    is_output_fallback: self.output_mode,
                })
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(ContentScan {
                    has_part: self.output_mode,
                    user_text: String::new(),
                    is_output_fallback: self.output_mode,
                })
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(ContentScan {
                    has_part: self.output_mode,
                    user_text: String::new(),
                    is_output_fallback: self.output_mode,
                })
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(ContentScan::default())
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(ContentScan::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = ContentScan::default();
                let mut first = true;
                while let Some(item) =
                    seq.next_element_seed(ContentItemSeed {
                        collect_user_text: self.collect_user_text,
                        output_mode: false,
                    })?
                {
                    out.has_part |= item.has_part;
                    if self.collect_user_text {
                        if !first {
                            out.user_text.push(' ');
                        }
                        first = false;
                        out.user_text.push_str(&item.user_text);
                    }
                }
                Ok(out)
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut kind: Option<String> = None;
                let mut text_val: Option<String> = None;
                let mut text_clean = false;
                let mut content_val: Option<String> = None;
                let mut think_clean = false;
                let mut has_url = false;
                let mut has_image_url = false;
                let mut has_data = false;
                let mut source = ImageSourceMeta::default();
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "type" => {
                            kind = map
                                .next_value_seed(OptStrSeed)?
                                .map(Cow::into_owned);
                        }
                        "text" => {
                            if self.collect_user_text {
                                text_val = map
                                    .next_value_seed(OptStrSeed)?
                                    .map(Cow::into_owned);
                                text_clean = text_val
                                    .as_deref()
                                    .is_some_and(clean_nonempty_str);
                            } else {
                                text_clean =
                                    map.next_value_seed(CleanNonEmptySeed)?;
                            }
                        }
                        "content" if self.collect_user_text => {
                            content_val = map
                                .next_value_seed(OptStrSeed)?
                                .map(Cow::into_owned);
                        }
                        "think" => {
                            think_clean =
                                map.next_value_seed(CleanNonEmptySeed)?;
                        }
                        "url" => {
                            has_url = map.next_value_seed(NonEmptyStrSeed)?;
                        }
                        "imageUrl" => {
                            has_image_url =
                                map.next_value_seed(UrlFieldSeed)?;
                        }
                        "data" => {
                            has_data = map.next_value_seed(NonEmptyStrSeed)?;
                        }
                        "source" => {
                            source = map.next_value_seed(ImageSourceSeed)?;
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                let kind_str = kind.as_deref().unwrap_or("");
                let has_part = if self.output_mode && kind_str != "text" {
                    true
                } else {
                    match kind_str {
                        "text" | "plan" => text_clean,
                        "think" => think_clean,
                        "image" => {
                            let url_ok = has_url
                                || has_image_url
                                || (source.kind.as_deref() == Some("url")
                                    && source.has_url);
                            let data_ok = has_data
                                || (source.kind.as_deref() == Some("base64")
                                    && source.has_data);
                            url_ok || data_ok
                        }
                        "image_url" => has_image_url || has_url,
                        _ => false,
                    }
                };
                let user_text = if self.collect_user_text {
                    text_val.or(content_val).unwrap_or_default()
                } else {
                    String::new()
                };
                Ok(ContentScan {
                    has_part,
                    user_text,
                    is_output_fallback: self.output_mode && kind_str != "text",
                })
            }
        }
        deserializer.deserialize_any(V {
            collect_user_text: self.collect_user_text,
            output_mode: self.output_mode,
        })
    }
}

struct ToolCallMeta {
    id: String,
    name: String,
}

struct ToolCallsSeed;
impl<'de> DeserializeSeed<'de> for ToolCallsSeed {
    type Value = Vec<ToolCallMeta>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct ItemSeed;
        impl<'de> DeserializeSeed<'de> for ItemSeed {
            type Value = Option<ToolCallMeta>;
            fn deserialize<D: serde::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = Option<ToolCallMeta>;
                    fn expecting(
                        &self,
                        formatter: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        formatter.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Self::Value, A::Error> {
                        let mut id = String::new();
                        let mut top_name = String::new();
                        let mut fn_name: Option<String> = None;
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            match key.as_ref() {
                                "id" => {
                                    if let Some(v) =
                                        map.next_value_seed(OptStrSeed)?
                                    {
                                        v.trim().clone_into(&mut id);
                                    }
                                }
                                "name" => {
                                    if let Some(v) =
                                        map.next_value_seed(OptStrSeed)?
                                    {
                                        v.trim().clone_into(&mut top_name);
                                    }
                                }
                                "function" => {
                                    fn_name =
                                        map.next_value_seed(FunctionNameSeed)?;
                                }
                                _ => {
                                    map.next_value::<IgnoredAny>()?;
                                }
                            }
                        }
                        let name = fn_name.unwrap_or(top_name);
                        Ok((!name.is_empty() && !id.is_empty())
                            .then_some(ToolCallMeta { id, name }))
                    }
                    ignore_other!(None, int, bool, str, seq);
                }
                deserializer.deserialize_any(V)
            }
        }
        struct FunctionNameSeed;
        impl<'de> DeserializeSeed<'de> for FunctionNameSeed {
            type Value = Option<String>;
            fn deserialize<D: serde::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = Option<String>;
                    fn expecting(
                        &self,
                        formatter: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        formatter.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Self::Value, A::Error> {
                        let mut name = String::new();
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            if key.as_ref() == "name" {
                                if let Some(v) =
                                    map.next_value_seed(OptStrSeed)?
                                {
                                    v.trim().clone_into(&mut name);
                                }
                            } else {
                                map.next_value::<IgnoredAny>()?;
                            }
                        }
                        Ok(Some(name))
                    }
                    ignore_other!(None, int, bool, str, seq);
                }
                deserializer.deserialize_any(V)
            }
        }
        struct SeqV;
        impl<'de> Visitor<'de> for SeqV {
            type Value = Vec<ToolCallMeta>;
            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut calls = Vec::new();
                while let Some(item) = seq.next_element_seed(ItemSeed)? {
                    if let Some(call) = item {
                        calls.push(call);
                    }
                }
                Ok(calls)
            }
            ignore_other!(Vec::new(), int, bool, str, map);
        }
        deserializer.deserialize_any(SeqV)
    }
}

struct OriginKindSeed;
impl<'de> DeserializeSeed<'de> for OriginKindSeed {
    type Value = Option<String>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<String>;
            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut kind = None;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    if key.as_ref() == "kind" {
                        kind = map
                            .next_value_seed(OptStrSeed)?
                            .map(Cow::into_owned);
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(kind)
            }
            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct MetaMessage {
    role: String,
    origin_kind: Option<String>,
    tool_call_id: String,
    content: ContentScan,
    tool_calls: Vec<ToolCallMeta>,
}

struct MetaMessageSeed {
    need_prompt: bool,
}

impl<'de> DeserializeSeed<'de> for MetaMessageSeed {
    type Value = MetaMessage;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V {
            need_prompt: bool,
        }
        impl<'de> Visitor<'de> for V {
            type Value = MetaMessage;
            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = MetaMessage::default();
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "role" => {
                            if let Some(v) = map.next_value_seed(OptStrSeed)? {
                                out.role = v.into_owned();
                            }
                        }
                        "origin" => {
                            out.origin_kind =
                                map.next_value_seed(OriginKindSeed)?;
                        }
                        "toolCallId" => {
                            if let Some(v) = map.next_value_seed(OptStrSeed)? {
                                v.trim().clone_into(&mut out.tool_call_id);
                            }
                        }
                        "content" => {
                            let is_tool = out.role == "tool";
                            let collect_user = self.need_prompt
                                && (out.role.is_empty() || out.role == "user");
                            out.content =
                                map.next_value_seed(ContentItemSeed {
                                    collect_user_text: collect_user,
                                    output_mode: is_tool,
                                })?;
                        }
                        "toolCalls" => {
                            out.tool_calls =
                                map.next_value_seed(ToolCallsSeed)?;
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
            ignore_other!(MetaMessage::default(), int, bool, str, seq);
        }
        deserializer.deserialize_any(V {
            need_prompt: self.need_prompt,
        })
    }
}

struct ResultOutputSeed;
impl<'de> DeserializeSeed<'de> for ResultOutputSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<bool, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = bool;
            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<bool, A::Error> {
                let mut has_output = false;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    if key.as_ref() == "output" {
                        has_output = map
                            .next_value_seed(ContentItemSeed {
                                collect_user_text: false,
                                output_mode: true,
                            })?
                            .has_part;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(has_output)
            }
            ignore_other!(false, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct MetaEvent {
    kind: String,
    name: String,
    tool_call_id: String,
    part_nonempty: bool,
    result_nonempty: bool,
}

struct MetaEventSeed<'a> {
    pending: &'a HashSet<String>,
    ignored: &'a HashSet<String>,
}

impl<'de> DeserializeSeed<'de> for MetaEventSeed<'_> {
    type Value = MetaEvent;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V<'a> {
            pending: &'a HashSet<String>,
            ignored: &'a HashSet<String>,
        }
        impl<'de> Visitor<'de> for V<'_> {
            type Value = MetaEvent;
            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = MetaEvent::default();
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "type" => {
                            if let Some(v) = map.next_value_seed(OptStrSeed)? {
                                out.kind = v.into_owned();
                            }
                        }
                        "name" => {
                            if let Some(v) = map.next_value_seed(OptStrSeed)? {
                                v.trim().clone_into(&mut out.name);
                            }
                        }
                        "toolCallId" => {
                            if let Some(v) = map.next_value_seed(OptStrSeed)? {
                                v.trim().clone_into(&mut out.tool_call_id);
                            }
                        }
                        "part" => {
                            out.part_nonempty = map
                                .next_value_seed(ContentItemSeed {
                                    collect_user_text: false,
                                    output_mode: false,
                                })?
                                .has_part;
                        }
                        "result" => {
                            if !out.tool_call_id.is_empty()
                                && (self.pending.contains(&out.tool_call_id)
                                    || self.ignored.contains(&out.tool_call_id))
                            {
                                map.next_value::<IgnoredAny>()?;
                            } else {
                                out.result_nonempty =
                                    map.next_value_seed(ResultOutputSeed)?;
                            }
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
            ignore_other!(MetaEvent::default(), int, bool, str, seq);
        }
        deserializer.deserialize_any(V {
            pending: self.pending,
            ignored: self.ignored,
        })
    }
}

#[derive(Default)]
struct MetaRecord {
    kind: String,
    model: Option<String>,
    model_alias: Option<String>,
    summary_nonempty: bool,
    message: Option<MetaMessage>,
    event: Option<MetaEvent>,
}

struct MetaRecordSeed<'a> {
    need_prompt: bool,
    pending: &'a HashSet<String>,
    ignored: &'a HashSet<String>,
}

impl<'de> DeserializeSeed<'de> for MetaRecordSeed<'_> {
    type Value = MetaRecord;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V<'a> {
            need_prompt: bool,
            pending: &'a HashSet<String>,
            ignored: &'a HashSet<String>,
        }
        impl<'de> Visitor<'de> for V<'_> {
            type Value = MetaRecord;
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
                let mut out = MetaRecord::default();
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "type" => {
                            if let Some(v) = map.next_value_seed(OptStrSeed)? {
                                out.kind = v.into_owned();
                            }
                        }
                        "model" => {
                            out.model = map
                                .next_value_seed(OptStrSeed)?
                                .map(Cow::into_owned);
                        }
                        "modelAlias" => {
                            out.model_alias = map
                                .next_value_seed(OptStrSeed)?
                                .map(Cow::into_owned);
                        }
                        "summary" => {
                            out.summary_nonempty =
                                map.next_value_seed(CleanNonEmptySeed)?;
                        }
                        "message" => {
                            out.message =
                                Some(map.next_value_seed(MetaMessageSeed {
                                    need_prompt: self.need_prompt,
                                })?);
                        }
                        "event" => {
                            out.event =
                                Some(map.next_value_seed(MetaEventSeed {
                                    pending: self.pending,
                                    ignored: self.ignored,
                                })?);
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
        }
        deserializer.deserialize_map(V {
            need_prompt: self.need_prompt,
            pending: self.pending,
            ignored: self.ignored,
        })
    }
}

#[derive(Default)]
struct MetaScanner {
    message_count: usize,
    prompt: Option<String>,
    model: Option<String>,
    has_current: bool,
    pending: HashSet<String>,
    ignored: HashSet<String>,
}

impl MetaScanner {
    fn apply(&mut self, record: MetaRecord) {
        match record.kind.as_str() {
            "llm.request" => {
                if let Some(model) = record.model {
                    self.model = Some(model);
                }
            }
            "config.update" => {
                if let Some(model) = record.model_alias {
                    self.model = Some(model);
                }
            }
            "context.apply_compaction" => {
                if record.summary_nonempty {
                    self.message_count += 1;
                    self.has_current = false;
                }
            }
            "context.append_message" => {
                let Some(message) = record.message else {
                    return;
                };
                match message.role.as_str() {
                    "user" => {
                        let is_injection =
                            message.origin_kind.as_deref() == Some("injection");
                        if !is_injection && self.prompt.is_none() {
                            self.prompt = crate::providers::kimi::user_title(
                                &message.content.user_text,
                            );
                        }
                        if message.content.has_part {
                            self.message_count += 1;
                            self.has_current = false;
                        }
                    }
                    "assistant" => {
                        let mut has_part = message.content.has_part;
                        for call in message.tool_calls {
                            if call.name == "SetTodoList" {
                                self.ignored.insert(call.id);
                            } else {
                                self.pending.insert(call.id);
                                has_part = true;
                            }
                        }
                        if has_part {
                            self.message_count += 1;
                            self.has_current = true;
                        }
                    }
                    "tool" => {
                        let call = message.tool_call_id.as_str();
                        if self.ignored.contains(call) {
                            return;
                        }
                        let matched =
                            !call.is_empty() && self.pending.contains(call);
                        if !matched
                            && (message.content.has_part
                                || message.content.is_output_fallback)
                        {
                            self.message_count += 1;
                        }
                    }
                    _ => {}
                }
            }
            "context.append_loop_event" => {
                let Some(event) = record.event else {
                    return;
                };
                match event.kind.as_str() {
                    "step.begin" => self.has_current = false,
                    "content.part" => {
                        if event.part_nonempty && !self.has_current {
                            self.message_count += 1;
                            self.has_current = true;
                        }
                    }
                    "tool.call" => {
                        if event.name.is_empty()
                            || event.tool_call_id.is_empty()
                        {
                            return;
                        }
                        if event.name == "SetTodoList" {
                            self.ignored.insert(event.tool_call_id);
                            return;
                        }
                        self.pending.insert(event.tool_call_id);
                        if !self.has_current {
                            self.message_count += 1;
                            self.has_current = true;
                        }
                    }
                    "tool.result" => {
                        let call = event.tool_call_id.as_str();
                        if call.is_empty() || self.ignored.contains(call) {
                            return;
                        }
                        if !self.pending.contains(call) && event.result_nonempty
                        {
                            self.message_count += 1;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn apply_value(&mut self, record: &Value) {
        match text(&record["type"]) {
            "llm.request" => {
                if let Some(model) = string(&record["model"]) {
                    self.model = Some(model);
                }
            }
            "config.update" => {
                if let Some(model) = string(&record["modelAlias"]) {
                    self.model = Some(model);
                }
            }
            "context.apply_compaction" => {
                if clean(&record["summary"]).is_some() {
                    self.message_count += 1;
                    self.has_current = false;
                }
            }
            "context.append_message" => {
                let message = &record["message"];
                let role = text(&message["role"]);
                let is_injection = role == "user"
                    && text(&message["origin"]["kind"]) == "injection";
                if role == "user" && !is_injection && self.prompt.is_none() {
                    self.prompt = crate::providers::kimi::user_title(
                        &content_text(&message["content"]),
                    );
                }
                if role == "tool" {
                    let call = text(&message["toolCallId"]).trim();
                    if self.ignored.contains(call) {
                        return;
                    }
                    let matched =
                        !call.is_empty() && self.pending.contains(call);
                    if !matched
                        && !output_parts(&message["content"], 0).is_empty()
                    {
                        self.message_count += 1;
                    }
                    return;
                }
                if role != "user" && role != "assistant" {
                    return;
                }
                let mut has_part =
                    !content_parts(&message["content"], 0).is_empty();
                if role == "assistant" {
                    for call in
                        message["toolCalls"].as_array().into_iter().flatten()
                    {
                        let function = Some(&call["function"])
                            .filter(|f| f.is_object())
                            .unwrap_or(call);
                        let name = text(&function["name"]).trim();
                        let id = text(&call["id"]).trim();
                        if name.is_empty() || id.is_empty() {
                            continue;
                        }
                        if name == "SetTodoList" {
                            self.ignored.insert(id.into());
                        } else {
                            self.pending.insert(id.into());
                            has_part = true;
                        }
                    }
                }
                if has_part {
                    self.message_count += 1;
                    self.has_current = role == "assistant";
                }
            }
            "context.append_loop_event" => {
                let event = &record["event"];
                match text(&event["type"]) {
                    "step.begin" => self.has_current = false,
                    "content.part" => {
                        if !content_parts(&event["part"], 0).is_empty()
                            && !self.has_current
                        {
                            self.message_count += 1;
                            self.has_current = true;
                        }
                    }
                    "tool.call" => {
                        let name = text(&event["name"]).trim();
                        let call = text(&event["toolCallId"]).trim();
                        if name.is_empty() || call.is_empty() {
                            return;
                        }
                        if name == "SetTodoList" {
                            self.ignored.insert(call.into());
                            return;
                        }
                        self.pending.insert(call.into());
                        if !self.has_current {
                            self.message_count += 1;
                            self.has_current = true;
                        }
                    }
                    "tool.result" => {
                        let call = text(&event["toolCallId"]).trim();
                        if call.is_empty() || self.ignored.contains(call) {
                            return;
                        }
                        if !self.pending.contains(call)
                            && !output_parts(&event["result"]["output"], 0)
                                .is_empty()
                        {
                            self.message_count += 1;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Streams `wire.jsonl` without building a `Value` DOM or retaining message
/// payloads, returning the exact `(message_count, prompt, model)` produced by
/// `read`.
pub fn scan_meta(path: &Path) -> crate::Result<Meta> {
    let mut reader = std::io::BufReader::with_capacity(
        64 * 1024,
        crate::storage::source_io::open(path)?,
    );
    let mut line = Vec::new();
    let mut scanner = MetaScanner::default();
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
        if let Ok(text) = std::str::from_utf8(&line) {
            let trimmed = text.trim_start_matches([' ', '\t', '\n', '\r']);
            if trimmed.starts_with('{') {
                let mut de = serde_json::Deserializer::from_str(trimmed);
                let parsed = MetaRecordSeed {
                    need_prompt: scanner.prompt.is_none(),
                    pending: &scanner.pending,
                    ignored: &scanner.ignored,
                }
                .deserialize(&mut de);
                if let Ok(record) = parsed
                    && de.end().is_ok()
                {
                    // If `content` appeared before `role: "tool"`, fall back to
                    // Value so `output_mode` is applied identically.
                    let role_after_tool_content =
                        record.message.as_ref().is_some_and(|m| {
                            m.role == "tool" && !m.content.has_part
                        });
                    if !role_after_tool_content {
                        scanner.apply(record);
                        continue;
                    }
                }
            }
        }
        if let Ok(value) = crate::compat::json::from_slice(&line)
            && value.is_object()
        {
            scanner.apply_value(&value);
        }
    }
    Ok(Meta {
        message_count: scanner.message_count,
        prompt: scanner.prompt,
        model: scanner.model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compatibility_results_recognize_system_errors_without_content_fallback()
    {
        let cases = [
            (
                "ReadFile",
                json!([{ "type": "text", "text": "<system>ERROR: missing" }]),
                "error",
            ),
            ("Shell", json!("  <system>ERROR: timeout"), "error"),
            (
                "StrReplaceFile",
                json!({ "type": "text", "text": "<system>ERROR: obj" }),
                "error",
            ),
            (
                "Shell",
                json!([{ "type": "text", "text": "Example containing ERROR: ok" }]),
                "completed",
            ),
            (
                "ReadFile",
                json!([{ "content": "<system>ERROR: ignored" }]),
                "completed",
            ),
        ];
        let mut transcript = Transcript::default();
        for (index, (name, output, _)) in cases.iter().enumerate() {
            let call_id = format!("{name}:{index}");
            transcript
                .record(
                    index * 2,
                    &json!({
                        "type": "context.append_message",
                        "time": 1000,
                        "message": {
                            "role": "assistant",
                            "content": [],
                            "toolCalls": [{
                                "id": call_id,
                                "function": { "name": name, "arguments": "{}" }
                            }],
                        },
                    }),
                )
                .unwrap();
            transcript
                .record(
                    index * 2 + 1,
                    &json!({
                        "type": "context.append_message",
                        "time": 1001,
                        "message": {
                            "role": "tool",
                            "toolCallId": call_id,
                            "content": output,
                        },
                    }),
                )
                .unwrap();
        }
        let statuses: Vec<_> = transcript
            .messages
            .iter()
            .flat_map(|message| &message.parts)
            .filter_map(|part| match part {
                Part::Tool(tool) => Some(tool.state["status"].clone()),
                _ => None,
            })
            .collect();
        let expected: Vec<Value> =
            cases.iter().map(|(_, _, status)| json!(status)).collect();
        assert_eq!(statuses, expected);
    }

    #[test]
    fn scan_meta_matches_full_read_across_events_tools_and_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let wire = dir.path().join("wire.jsonl");
        let lines = [
            json!({"type": "llm.request", "model": "kimi-k2", "provider": "moonshot"}),
            json!({
                "type": "context.append_message",
                "time": 1000,
                "message": {"role": "user", "content": "<system-reminder>x</system-reminder>\nBuild feature"}
            }),
            json!({
                "type": "context.append_loop_event",
                "time": 1001,
                "event": {"type": "content.part", "part": {"type": "think", "think": "Plan"}}
            }),
            json!({
                "type": "context.append_loop_event",
                "time": 1002,
                "event": {"type": "tool.call", "name": "Bash", "toolCallId": "c1", "args": {"cmd": "ls"}}
            }),
            json!({
                "type": "context.append_loop_event",
                "time": 1003,
                "event": {"type": "tool.result", "toolCallId": "c1", "result": {"output": "ok", "isError": false}}
            }),
            json!({
                "type": "context.append_loop_event",
                "time": 1004,
                "event": {"type": "tool.result", "toolCallId": "orphan-c", "result": {"output": {"k": 1}}}
            }),
            json!({
                "type": "context.append_loop_event",
                "time": 1005,
                "event": {"type": "step.begin"}
            }),
            json!({
                "type": "context.append_message",
                "time": 1006,
                "message": {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Done"}],
                    "toolCalls": [{"id": "t-ign", "function": {"name": "SetTodoList", "arguments": "{}"}}]
                }
            }),
            json!({
                "type": "context.append_message",
                "time": 1007,
                "message": {"content": {"obj": true}, "role": "tool", "toolCallId": "orphan-msg"}
            }),
            json!({"type": "config.update", "modelAlias": "kimi-k2.5"}),
            json!({"type": "context.apply_compaction", "time": 1008, "summary": "Summary"}),
        ];
        let body = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&wire, body).unwrap();

        let full = read(&wire, &mut |_| Ok(())).unwrap();
        let meta = scan_meta(&wire).unwrap();
        assert_eq!(meta.message_count, full.messages.len());
        assert_eq!(meta.prompt, full.prompt);
        assert_eq!(meta.model, full.model);
    }

    #[test]
    fn injection_maps_to_system_skips_prompt_and_matches_scan_meta() {
        let dir = tempfile::tempdir().unwrap();
        let wire = dir.path().join("wire.jsonl");
        let raw_lines = [
            r#"{"type":"llm.request","model":"kimi-k2.5","provider":"moonshot"}"#,
            r#"{"type":"context.append_message","time":1000,"message":{"origin":{"kind":"injection","source":"date"},"content":"Current date: 2026-04-01","role":"user"}}"#,
            r#"{"type":"context.append_message","time":1001,"message":{"content":[{"type":"text","text":"Permission mode: auto"}],"role":"user","origin":{"kind":"injection"}}}"#,
            r#"{"type":"context.append_message","time":1002,"message":{"role":"user","origin":{"kind":"injection"},"content":"<system-reminder>hidden</system-reminder>"}}"#,
            r#"{"type":"context.append_loop_event","time":1003,"event":{"type":"content.part","part":{"type":"text","text":"First reply"}}}"#,
            r#"{"type":"context.append_message","time":1004,"message":{"role":"user","content":"Reminder mid-turn","origin":{"kind":"injection"}}}"#,
            r#"{"type":"context.append_loop_event","time":1005,"event":{"type":"content.part","part":{"type":"text","text":"Second reply"}}}"#,
            r#"{"type":"context.append_message","time":1006,"message":{"content":"Real user question","role":"user","origin":{"kind":"user"}}}"#,
            r#"{"type":"context.append_message","time":1007,"message":{"role":"user","origin":"injection","content":"Follow up"}}"#,
        ];
        std::fs::write(&wire, raw_lines.join("\n")).unwrap();

        let full = read(&wire, &mut |_| Ok(())).unwrap();
        let meta = scan_meta(&wire).unwrap();

        let roles: Vec<&str> =
            full.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(
            roles,
            vec![
                "system",
                "system",
                "assistant",
                "system",
                "assistant",
                "user",
                "user",
            ]
        );
        assert_eq!(full.prompt.as_deref(), Some("Real user question"));
        assert_eq!(meta.message_count, full.messages.len());
        assert_eq!(meta.prompt, full.prompt);
        assert_eq!(meta.model, full.model);

        let mut fallback = MetaScanner::default();
        for line in raw_lines {
            let value: Value = serde_json::from_str(line).unwrap();
            fallback.apply_value(&value);
        }
        assert_eq!(fallback.message_count, full.messages.len());
        assert_eq!(fallback.prompt, full.prompt);
        assert_eq!(fallback.model, full.model);
    }
}
