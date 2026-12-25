use crate::compat::value::{integer, text};
use crate::providers::dsh::log::{
    self, Log, SAFE_INTEGER, is_integer, is_packed,
};
use crate::providers::serde_stream::{KeySeed, OptStrSeed, ignore_other};
use crate::providers::text::clean;
use crate::session::{ImagePart, Message, Part, TextPart, ToolPart};
use serde::Deserialize;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;

pub struct Meta {
    pub title: Option<String>,
    pub model: Option<String>,
    pub updated: i64,
    pub message_count: usize,
}

const UNAVAILABLE: &str = "Image attachment unavailable";

pub struct Transcript {
    pub messages: Vec<Message>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub title: Option<String>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub model: Option<String>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub updated: i64,
    pub input: i64,
    pub output: i64,
}

pub fn title(value: &str) -> Option<String> {
    clean(value)
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(crate::providers::title::normalize_title)
}

fn nonempty(value: &Value) -> Option<String> {
    Some(text(value))
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Token counts are whole numbers; negative or non-finite ones count as zero"
)]
fn positive(value: &Value) -> i64 {
    value
        .as_f64()
        .filter(|n| n.is_finite() && *n > 0.0)
        .map_or(0, |n| n as i64)
}

fn text_part(reasoning: bool, value: &str, time: i64) -> Option<Part> {
    let body = clean(value);
    if body.is_empty() {
        return None;
    }
    Some(if reasoning {
        Part::Reasoning(TextPart {
            text: body,
            time_created: time,
        })
    } else {
        Part::text(body, time)
    })
}

fn tool(id: &str, name: &str, arguments: &Value, time: i64) -> Part {
    let name = Some(name.trim()).filter(|name| !name.is_empty());
    let name = name.unwrap_or("tool");
    let input = match arguments {
        Value::String(raw) => {
            serde_json::from_str(raw).unwrap_or_else(|_| arguments.clone())
        }
        Value::Null => json!({}),
        _ => arguments.clone(),
    };
    Part::Tool(Box::new(ToolPart {
        subagent_type: None,
        tool: name.into(),
        call_id: id.into(),
        title: name.to_lowercase(),
        state: Map::from_iter([
            ("status".into(), "running".into()),
            ("input".into(), input),
            ("output".into(), Value::Null),
        ]),
        time_created: time,
        nickname: None,
        subagent_id: None,
    }))
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let block = chunk
            .iter()
            .zip([16, 8, 0])
            .fold(0_u32, |block, (byte, shift)| {
                block | u32::from(*byte) << shift
            });
        for index in 0..4 {
            if index <= chunk.len() {
                let sextet = (block >> (18 - 6 * index)) & 63;
                out.push(char::from(ALPHABET[sextet as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Loads an image from DSH's content-addressed store after checking that its
/// bytes still match the recorded digest and size.
fn image(block: &Value, time: i64, attachments: &Path) -> Option<Part> {
    let attachment = &block["attachment"];
    let mime = text(&attachment["mediaType"]);
    let digest = text(&attachment["attachmentId"])
        .strip_prefix("sha256:")
        .filter(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        })?;
    if !["image/png", "image/jpeg", "image/webp", "image/gif"].contains(&mime) {
        return None;
    }
    let path = attachments.join("objects").join(&digest[..2]).join(digest);
    let bytes = crate::storage::source_io::read(&path).ok()?;
    let mut actual = String::new();
    for byte in Sha256::digest(&bytes) {
        write!(actual, "{byte:02x}").ok()?;
    }
    let size = &attachment["bytes"];
    let resized =
        size.is_number() && size.as_u64() != u64::try_from(bytes.len()).ok();
    if actual != digest || resized {
        return None;
    }
    Some(Part::Image(ImagePart {
        mime_type: Some(mime.into()),
        data: base64(&bytes).into(),
        time_created: time,
    }))
}

/// `Some(true)` appends to the visible conversation and `Some(false)`
/// replaces a range of it; any other operation makes the log invalid.
fn appends(event: &Value) -> Option<bool> {
    let operation = &event["surfaceOp"];
    if operation == "append" {
        return Some(true);
    }
    let replaces = operation["op"] == "replace"
        && is_integer(&operation["start"])
        && is_integer(&operation["end"]);
    replaces.then_some(false)
}

/// Identifies a model step by its turn and step numbers, compared bit for bit.
fn step(data: &Value) -> Option<(u64, u64)> {
    let turn = data["turn"].as_f64()?;
    let step = data["step"].as_f64()?;
    Some((turn.to_bits(), step.to_bits()))
}

enum Block {
    Text {
        reasoning: bool,
        text: String,
    },
    Tool {
        id: String,
        name: String,
        arguments: Value,
    },
}

/// One streamed change to the block at an index of a model step.
enum Delta<'a> {
    Text {
        reasoning: bool,
        text: &'a str,
    },
    Tool {
        id: &'a str,
        name: &'a str,
        arguments: &'a str,
    },
    End(&'a Value),
}

fn apply(blocks: &mut Vec<(f64, Block)>, index: f64, delta: Delta<'_>) {
    let position = blocks
        .iter()
        .position(|(key, _)| key.to_bits() == index.to_bits());
    let old = position.map(|position| &mut blocks[position].1);
    let block = match (delta, old) {
        (
            Delta::Text { reasoning, text },
            Some(Block::Text {
                reasoning: same,
                text: previous,
            }),
        ) if *same == reasoning => {
            previous.push_str(text);
            return;
        }
        (Delta::Text { reasoning, text }, _) => Block::Text {
            reasoning,
            text: text.into(),
        },
        (
            Delta::Tool {
                id,
                name,
                arguments,
            },
            Some(Block::Tool {
                id: previous_id,
                name: previous_name,
                arguments: previous,
            }),
        ) => {
            *previous_id = id.into();
            if !name.is_empty() {
                *previous_name = name.into();
            }
            match previous {
                Value::String(previous) => previous.push_str(arguments),
                previous => *previous = arguments.into(),
            }
            return;
        }
        (
            Delta::Tool {
                id,
                name,
                arguments,
            },
            _,
        ) => Block::Tool {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        },
        (Delta::End(block), _) => match text(&block["type"]) {
            "tool-call" => Block::Tool {
                id: text(&block["id"]).into(),
                name: text(&block["name"]).into(),
                arguments: block["arguments"].clone(),
            },
            kind => Block::Text {
                reasoning: kind == "reasoning",
                text: text(&block["text"]).into(),
            },
        },
    };
    match position {
        Some(position) => blocks[position].1 = block,
        None => blocks.push((index, block)),
    }
}

struct Pending {
    step: (u64, u64),
    first: i64,
    last: i64,
    blocks: Vec<(f64, Block)>,
    usage: Value,
}

struct Projector<'a> {
    attachments: Option<&'a Path>,
    canonical: HashSet<String>,
    messages: Vec<Message>,
    current: Option<usize>,
    tools: HashMap<String, (usize, usize)>,
    pending: Option<Pending>,
    settled: HashSet<(u64, u64)>,
    provider: Option<String>,
    model: Option<String>,
    input: i64,
    output: i64,
    own_title: Option<String>,
    inherited_title: Option<String>,
    label: Option<String>,
    human: Option<String>,
    updated: i64,
}

impl Projector<'_> {
    fn content(&self, raw: &Value, time: i64) -> Vec<Part> {
        let mut parts = Vec::new();
        let mut dropped = false;
        for block in raw.as_array().into_iter().flatten() {
            match text(&block["type"]) {
                kind @ ("text" | "reasoning") => {
                    let body = text(&block["text"]);
                    parts.extend(text_part(kind == "reasoning", body, time));
                }
                "tool-call" if !self.canonical.contains(text(&block["id"])) => {
                    parts.push(tool(
                        text(&block["id"]),
                        text(&block["name"]),
                        &block["arguments"],
                        time,
                    ));
                }
                "image" => {
                    match self
                        .attachments
                        .and_then(|attachments| image(block, time, attachments))
                    {
                        Some(image) => parts.push(image),
                        None => dropped = true,
                    }
                }
                _ => {}
            }
        }
        if parts.is_empty() && dropped {
            parts.push(Part::text(UNAVAILABLE.into(), time));
        }
        parts
    }

    fn push(&mut self, message: Message) {
        let index = self.messages.len();
        self.current = (message.role == "assistant").then_some(index);
        for (position, part) in message.parts.iter().enumerate() {
            if let Part::Tool(tool) = part
                && !tool.call_id.is_empty()
            {
                self.tools.insert(tool.call_id.clone(), (index, position));
            }
        }
        self.messages.push(message);
    }

    fn assistant(
        &mut self,
        id: String,
        time: i64,
        parts: Vec<Part>,
        provider: Option<String>,
        model: Option<String>,
        usage: &Value,
    ) {
        let mut message = Message::new(id, "assistant", time, parts);
        message.agent = Some("dsh".into());
        message.provider = provider;
        message.model = model.map(Value::String);
        if usage.is_object() {
            let read = positive(&usage["cacheReadTokens"]);
            let write = positive(&usage["cacheWriteTokens"]);
            let input = positive(&usage["inputTokens"])
                .saturating_add(read)
                .saturating_add(write);
            let output = positive(&usage["outputTokens"]);
            let reasoning = positive(&usage["reasoningTokens"]).min(output);
            if let Value::Object(tokens) = json!({
                "input": input,
                "output": output - reasoning,
                "reasoning": reasoning,
                "cache": {"read": read, "write": write}
            }) {
                message.tokens = tokens;
            }
            self.input = self.input.saturating_add(input);
            self.output = self.output.saturating_add(output);
        }
        if !message.parts.is_empty() {
            self.push(message);
        }
    }

    fn flush(&mut self) {
        let Some(mut pending) = self.pending.take() else {
            return;
        };
        pending.blocks.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut parts = Vec::new();
        for (_, block) in &pending.blocks {
            match block {
                Block::Tool {
                    id,
                    name,
                    arguments,
                } => {
                    if !self.canonical.contains(id) {
                        parts.push(tool(id, name, arguments, pending.last));
                    }
                }
                Block::Text { reasoning, text } => {
                    parts.extend(text_part(*reasoning, text, pending.first));
                }
            }
        }
        if !parts.is_empty() {
            self.assistant(
                format!(
                    "dsh-step-{}-{}",
                    f64::from_bits(pending.step.0),
                    f64::from_bits(pending.step.1)
                ),
                pending.first,
                parts,
                self.provider.clone(),
                self.model.clone(),
                &pending.usage,
            );
        }
    }

    /// The pending step a chunk at `time` adds to, unless the step's final
    /// message has already settled it.
    fn open(&mut self, step: (u64, u64), time: i64) -> Option<&mut Pending> {
        if self.settled.contains(&step) {
            return None;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.step != step)
        {
            self.flush();
        }
        let pending = self.pending.get_or_insert_with(|| Pending {
            step,
            first: time,
            last: time,
            blocks: Vec::new(),
            usage: Value::Null,
        });
        pending.last = time;
        Some(pending)
    }

    fn chunk(&mut self, data: &Value, time: i64) {
        let Some(pending) = step(data).and_then(|step| self.open(step, time))
        else {
            return;
        };
        let chunk = &data["chunk"];
        let Some(index) = chunk["index"].as_f64() else {
            if chunk["type"] == "usage" {
                pending.usage = chunk["usage"].clone();
            }
            return;
        };
        let delta = match text(&chunk["type"]) {
            kind @ ("text-delta" | "reasoning-delta") => Delta::Text {
                reasoning: kind == "reasoning-delta",
                text: text(&chunk["text"]),
            },
            "tool-call-delta" => Delta::Tool {
                id: text(&chunk["id"]),
                name: text(&chunk["name"]),
                arguments: text(&chunk["argumentsDelta"]),
            },
            "block-end"
                if ["text", "reasoning", "tool-call"]
                    .contains(&text(&chunk["block"]["type"])) =>
            {
                Delta::End(&chunk["block"])
            }
            _ => return,
        };
        apply(&mut pending.blocks, index, delta);
    }

    /// Replays a packed run of streamed chunks as one chunk each.
    fn packed(&mut self, row: &Value, seed: i64) {
        let data = &row["data"];
        let (Some(step), Some(index)) = (step(data), data["index"].as_f64())
        else {
            return;
        };
        let tool = row["type"] == "tool-call-chunks";
        let reasoning = row["type"] == "reasoning-chunks";
        let members = data[if tool { "args" } else { "texts" }]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let mut time = integer(&row["time0"]);
        let sequence = integer(&row["seq0"])..;
        for ((position, member), seq) in
            members.iter().enumerate().zip(sequence)
        {
            if position > 0 {
                time = time.saturating_add(integer(&data["dt"][position - 1]));
            }
            if seq < seed {
                continue;
            }
            self.updated = self.updated.max(time);
            let delta = if tool {
                Delta::Tool {
                    id: text(&data["id"]),
                    name: text(&data["name"]),
                    arguments: text(member),
                }
            } else {
                Delta::Text {
                    reasoning,
                    text: text(member),
                }
            };
            if let Some(pending) = self.open(step, time) {
                apply(&mut pending.blocks, index, delta);
            }
        }
    }

    fn user(&mut self, event: &Value, own: bool) -> Option<()> {
        let data = &event["data"];
        let time = integer(&event["time"]);
        if !appends(event)? || !own || data["source"]["kind"] != "user" {
            return Some(());
        }
        let parts = self.content(&data["content"], time);
        if parts.is_empty() {
            return Some(());
        }
        let id = nonempty(&data["id"])
            .unwrap_or_else(|| format!("dsh-user-{}", integer(&event["seq"])));
        self.push(Message::new(id, "user", time, parts));
        if self.human.is_none() {
            self.human = data["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|block| block["type"] == "text")
                .map(|block| clean(text(&block["text"])))
                .find(|text| !text.is_empty());
        }
        Some(())
    }

    fn answer(&mut self, event: &Value, own: bool) -> Option<()> {
        let data = &event["data"];
        let visible = appends(event)?;
        if let Some(step) = step(data) {
            self.settled.insert(step);
            if self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.step == step)
            {
                self.pending = None;
            }
        }
        if !visible || !own {
            return Some(());
        }
        let message = &data["message"];
        let provider = nonempty(&message["source"]["provider"]);
        let model = nonempty(&message["source"]["model"]);
        if provider.is_some() {
            self.provider.clone_from(&provider);
        }
        if model.is_some() {
            self.model.clone_from(&model);
        }
        let time = integer(&event["time"]);
        let id = nonempty(&message["id"]).unwrap_or_else(|| {
            format!("dsh-assistant-{}", integer(&event["seq"]))
        });
        let parts = self.content(&message["content"], time);
        self.assistant(id, time, parts, provider, model, &data["usage"]);
        Some(())
    }

    fn call(&mut self, event: &Value) {
        let data = &event["data"];
        let time = integer(&event["time"]);
        let id = text(&data["callId"]);
        let part = tool(id, text(&data["name"]), &data["arguments"], time);
        if let Some(current) = self.current {
            let position = self.messages[current].parts.len();
            self.messages[current].parts.push(part);
            self.tools.insert(id.into(), (current, position));
        } else {
            let mut message =
                Message::new(id.into(), "assistant", time, vec![part]);
            message.agent = Some("dsh".into());
            self.push(message);
        }
    }

    fn result(&mut self, event: &Value, own: bool) -> Option<()> {
        if !appends(event)? || !own {
            return Some(());
        }
        let data = &event["data"];
        let message = &data["message"];
        let id = text(&message["source"]["callId"]);
        let [block] = message["content"].as_array()?.as_slice() else {
            return None;
        };
        if message["source"]["kind"] != "tool"
            || block["type"] != "tool-result"
            || text(&block["toolCallId"]) != id
        {
            return None;
        }
        let output = self.content(&block["content"], integer(&event["time"]));
        let Some((message, part)) = self.tools.remove(id) else {
            return Some(());
        };
        let Part::Tool(tool) = &mut self.messages[message].parts[part] else {
            return Some(());
        };
        let error = block["isError"] == true || data["error"].is_object();
        let state = &mut tool.state;
        state.insert("output".into(), serde_json::to_value(output).ok()?);
        state.insert(
            "status".into(),
            if error { "error" } else { "completed" }.into(),
        );
        if let Some(meta) = data.get("meta") {
            state.insert("metadata".into(), meta.clone());
        }
        Some(())
    }

    fn consume(&mut self, event: &Value, own: bool) -> Option<()> {
        let data = &event["data"];
        match text(&event["type"]) {
            "user/message" => self.user(event, own)?,
            "assistant/message" => self.answer(event, own)?,
            "tool/call" if own => self.call(event),
            "tool/result" => self.result(event, own)?,
            "assistant/chunk" if own => {
                self.chunk(data, integer(&event["time"]));
            }
            "request/context" => {
                if let Some(provider) = nonempty(&data["provider"]) {
                    self.provider = Some(provider);
                }
                if let Some(model) = nonempty(&data["model"]) {
                    self.model = Some(model);
                }
            }
            "session/title" => {
                if let Some(title) = title(text(&data["title"])) {
                    if own {
                        self.own_title = Some(title);
                    } else {
                        self.inherited_title = Some(title);
                    }
                }
            }
            "subagent/descriptor" if own && self.label.is_none() => {
                self.label = title(text(&data["label"]));
            }
            _ => {}
        }
        Some(())
    }
}

/// Events before this sequence number were copied from the parent session.
fn seed(log: &Log) -> i64 {
    let header = &log.header;
    if integer(&header["version"]) < 2 {
        integer(&header["seedLength"])
    } else if header["isSeeded"] == true {
        log.events
            .iter()
            .rfind(|event| {
                event["type"] == "session/end-seed"
                    && event["data"]["inherited"] == true
            })
            .map_or(0, |event| integer(&event["seq"]) + 1)
    } else {
        0
    }
}

/// Projects a log into messages, or `None` when its events are inconsistent.
/// Without `attachments`, images become unavailable placeholders.
pub fn project(log: &Log, attachments: Option<&Path>) -> Option<Transcript> {
    let mut canonical = HashSet::new();
    for event in &log.events {
        if event["type"] == "tool/call" {
            let id = text(&event["data"]["callId"]);
            if id.is_empty() || !canonical.insert(id.to_owned()) {
                return None;
            }
        }
    }
    let mut projector = Projector {
        attachments,
        canonical,
        messages: Vec::new(),
        current: None,
        tools: HashMap::new(),
        pending: None,
        settled: HashSet::new(),
        provider: None,
        model: None,
        input: 0,
        output: 0,
        own_title: None,
        inherited_title: None,
        label: None,
        human: None,
        updated: 0,
    };
    let seed = seed(log);
    for event in &log.events {
        if is_packed(event) {
            projector.packed(event, seed);
            continue;
        }
        let own = integer(&event["seq"]) >= seed;
        if own {
            projector.updated = projector.updated.max(integer(&event["time"]));
        }
        projector.consume(event, own)?;
    }
    projector.flush();
    let Projector {
        messages,
        model,
        input,
        output,
        own_title,
        inherited_title,
        label,
        human,
        updated,
        ..
    } = projector;
    Some(Transcript {
        messages,
        title: own_title.or(label).or(human).or(inherited_title),
        model,
        updated: if updated == 0 {
            integer(&log.header["createdAt"])
        } else {
            updated
        },
        input,
        output,
    })
}

#[derive(Clone, Copy)]
enum SurfaceOpKind {
    Invalid,
    Append,
    Replace,
}

enum MsgSlot {
    UserAlways,
    UserOnlyTools(Vec<String>),
    AssistantAlways,
    AssistantOnlyTools(Vec<String>),
    ToolCall,
    InvalidToolResult,
}

enum MetaBlock {
    Text { reasoning: bool, text: String },
    Tool { id: String },
}

struct MetaPending {
    step: (u64, u64),
    blocks: Vec<(f64, MetaBlock)>,
}

fn clean_nonempty_str(value: &str) -> bool {
    if value.contains('<') {
        !clean(value).is_empty()
    } else {
        !value.trim().is_empty()
    }
}

fn apply_meta_text(
    blocks: &mut Vec<(f64, MetaBlock)>,
    index: f64,
    reasoning: bool,
    piece: &str,
) {
    let pos = blocks
        .iter()
        .position(|(key, _)| key.to_bits() == index.to_bits());
    if let Some(pos) = pos {
        if let MetaBlock::Text {
            reasoning: same,
            text,
        } = &mut blocks[pos].1
            && *same == reasoning
        {
            text.push_str(piece);
            return;
        }
        blocks[pos].1 = MetaBlock::Text {
            reasoning,
            text: piece.to_owned(),
        };
    } else {
        blocks.push((
            index,
            MetaBlock::Text {
                reasoning,
                text: piece.to_owned(),
            },
        ));
    }
}

fn apply_meta_tool(blocks: &mut Vec<(f64, MetaBlock)>, index: f64, id: &str) {
    let pos = blocks
        .iter()
        .position(|(key, _)| key.to_bits() == index.to_bits());
    if let Some(pos) = pos {
        if let MetaBlock::Tool { id: prev_id } = &mut blocks[pos].1 {
            id.clone_into(prev_id);
            return;
        }
        blocks[pos].1 = MetaBlock::Tool { id: id.to_owned() };
    } else {
        blocks.push((index, MetaBlock::Tool { id: id.to_owned() }));
    }
}

struct SafeIntSeed;
impl<'de> DeserializeSeed<'de> for SafeIntSeed {
    type Value = Option<i64>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<i64>;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok((v.abs() <= SAFE_INTEGER).then_some(v))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(i64::try_from(v).ok().filter(|&n| n <= SAFE_INTEGER))
            }
            #[allow(
                clippy::cast_possible_truncation,
                reason = "Checked finite integral value within JS safe integer range"
            )]
            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok((v.is_finite()
                    && v.fract() == 0.0
                    && v.abs() <= 9_007_199_254_740_991.0)
                    .then_some(v as i64))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct OptF64Seed;
impl<'de> DeserializeSeed<'de> for OptF64Seed {
    type Value = Option<f64>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<f64>;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            #[allow(clippy::cast_precision_loss)]
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(Some(v as f64))
            }
            #[allow(clippy::cast_precision_loss)]
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(Some(v as f64))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(Some(v))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct BoolTrueSeed;
impl<'de> DeserializeSeed<'de> for BoolTrueSeed {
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
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, v: bool) -> Result<bool, E> {
                Ok(v)
            }
            ignore_other!(false, int, str, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct SurfaceOpSeed;
impl<'de> DeserializeSeed<'de> for SurfaceOpSeed {
    type Value = SurfaceOpKind;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = SurfaceOpKind;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(if v == "append" {
                    SurfaceOpKind::Append
                } else {
                    SurfaceOpKind::Invalid
                })
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut is_replace = false;
                let mut has_start = false;
                let mut has_end = false;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "op" => {
                            is_replace = map
                                .next_value_seed(OptStrSeed)?
                                .is_some_and(|v| v == "replace");
                        }
                        "start" => {
                            has_start =
                                map.next_value_seed(SafeIntSeed)?.is_some();
                        }
                        "end" => {
                            has_end =
                                map.next_value_seed(SafeIntSeed)?.is_some();
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(if is_replace && has_start && has_end {
                    SurfaceOpKind::Replace
                } else {
                    SurfaceOpKind::Invalid
                })
            }
            ignore_other!(SurfaceOpKind::Invalid, int, bool, seq);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct ContentBlocksScan {
    has_always_visible: bool,
    tool_ids: Vec<String>,
    first_text: Option<String>,
}

struct ContentBlocksSeed {
    capture_human: bool,
}

impl<'de> DeserializeSeed<'de> for ContentBlocksSeed {
    type Value = ContentBlocksScan;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct BlockSeed {
            capture_human: bool,
        }
        struct BlockOut {
            always_visible: bool,
            tool_id: Option<String>,
            human_text: Option<String>,
        }
        impl<'de> DeserializeSeed<'de> for BlockSeed {
            type Value = BlockOut;
            fn deserialize<D: serde::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<BlockOut, D::Error> {
                struct V {
                    capture_human: bool,
                }
                impl<'de> Visitor<'de> for V {
                    type Value = BlockOut;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<BlockOut, A::Error> {
                        let mut kind: Option<String> = None;
                        let mut text_val: Option<String> = None;
                        let mut text_clean = false;
                        let mut id_val: Option<String> = None;
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            match key.as_ref() {
                                "type" => {
                                    kind = map
                                        .next_value_seed(OptStrSeed)?
                                        .map(Cow::into_owned);
                                }
                                "text" => {
                                    if self.capture_human
                                        && (kind.is_none()
                                            || kind.as_deref() == Some("text"))
                                    {
                                        if let Some(s) =
                                            map.next_value_seed(OptStrSeed)?
                                        {
                                            let cleaned = clean(&s);
                                            text_clean = !cleaned.is_empty();
                                            if text_clean {
                                                text_val = Some(cleaned);
                                            }
                                        }
                                    } else if let Some(s) =
                                        map.next_value_seed(OptStrSeed)?
                                    {
                                        text_clean = clean_nonempty_str(&s);
                                    }
                                }
                                "id" => {
                                    id_val = map
                                        .next_value_seed(OptStrSeed)?
                                        .map(Cow::into_owned);
                                }
                                _ => {
                                    map.next_value::<IgnoredAny>()?;
                                }
                            }
                        }
                        match kind.as_deref().unwrap_or("") {
                            "text" => Ok(BlockOut {
                                always_visible: text_clean,
                                tool_id: None,
                                human_text: text_val,
                            }),
                            "reasoning" => Ok(BlockOut {
                                always_visible: text_clean,
                                tool_id: None,
                                human_text: None,
                            }),
                            "tool-call" => Ok(BlockOut {
                                always_visible: false,
                                tool_id: Some(id_val.unwrap_or_default()),
                                human_text: None,
                            }),
                            // Without attachments during discovery, any image
                            // block emits the unavailable placeholder part.
                            "image" => Ok(BlockOut {
                                always_visible: true,
                                tool_id: None,
                                human_text: None,
                            }),
                            _ => Ok(BlockOut {
                                always_visible: false,
                                tool_id: None,
                                human_text: None,
                            }),
                        }
                    }
                    ignore_other!(
                        BlockOut {
                            always_visible: false,
                            tool_id: None,
                            human_text: None,
                        },
                        int,
                        bool,
                        str,
                        seq
                    );
                }
                deserializer.deserialize_any(V {
                    capture_human: self.capture_human,
                })
            }
        }
        struct SeqV {
            capture_human: bool,
        }
        impl<'de> Visitor<'de> for SeqV {
            type Value = ContentBlocksScan;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<ContentBlocksScan, A::Error> {
                let mut out = ContentBlocksScan::default();
                while let Some(block) = seq.next_element_seed(BlockSeed {
                    capture_human: self.capture_human
                        && out.first_text.is_none(),
                })? {
                    out.has_always_visible |= block.always_visible;
                    if let Some(id) = block.tool_id {
                        out.tool_ids.push(id);
                    }
                    if out.first_text.is_none()
                        && let Some(text) = block.human_text
                    {
                        out.first_text = Some(text);
                    }
                }
                Ok(out)
            }
            ignore_other!(ContentBlocksScan::default(), int, bool, str, map);
        }
        deserializer.deserialize_any(SeqV {
            capture_human: self.capture_human,
        })
    }
}

struct StrListSeed {
    capture_strings: bool,
}

struct StrListOut {
    valid: bool,
    len: usize,
    items: Vec<String>,
}

impl<'de> DeserializeSeed<'de> for StrListSeed {
    type Value = StrListOut;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<StrListOut, D::Error> {
        struct ElemSeed {
            capture: bool,
        }
        impl<'de> DeserializeSeed<'de> for ElemSeed {
            type Value = Option<Option<String>>;
            fn deserialize<D: serde::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                struct V {
                    capture: bool,
                }
                impl<'de> Visitor<'de> for V {
                    type Value = Option<Option<String>>;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                        Ok(Some(self.capture.then(|| v.to_owned())))
                    }
                    ignore_other!(None, int, bool, seq, map);
                }
                deserializer.deserialize_any(V {
                    capture: self.capture,
                })
            }
        }
        struct SeqV {
            capture: bool,
        }
        impl<'de> Visitor<'de> for SeqV {
            type Value = StrListOut;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<StrListOut, A::Error> {
                let mut valid = true;
                let mut len = 0usize;
                let mut items = Vec::new();
                while let Some(elem) = seq.next_element_seed(ElemSeed {
                    capture: self.capture,
                })? {
                    len += 1;
                    match elem {
                        Some(Some(s)) => items.push(s),
                        Some(None) => {}
                        None => valid = false,
                    }
                }
                Ok(StrListOut {
                    valid: valid && len > 0,
                    len,
                    items,
                })
            }
            ignore_other!(
                StrListOut {
                    valid: false,
                    len: 0,
                    items: Vec::new(),
                },
                int,
                bool,
                str,
                map
            );
        }
        deserializer.deserialize_any(SeqV {
            capture: self.capture_strings,
        })
    }
}

struct IntListSeed;
struct IntListOut {
    valid: bool,
    items: Vec<i64>,
}

impl<'de> DeserializeSeed<'de> for IntListSeed {
    type Value = IntListOut;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<IntListOut, D::Error> {
        struct SeqV;
        impl<'de> Visitor<'de> for SeqV {
            type Value = IntListOut;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<IntListOut, A::Error> {
                let mut valid = true;
                let mut items = Vec::new();
                while let Some(elem) = seq.next_element_seed(SafeIntSeed)? {
                    match elem {
                        Some(n) => items.push(n),
                        None => valid = false,
                    }
                }
                Ok(IntListOut { valid, items })
            }
            ignore_other!(
                IntListOut {
                    valid: false,
                    items: Vec::new(),
                },
                int,
                bool,
                str,
                map
            );
        }
        deserializer.deserialize_any(SeqV)
    }
}

enum FastData {
    Packed {
        valid: bool,
        turn: Option<f64>,
        step: Option<f64>,
        index: Option<f64>,
        values_len: usize,
        texts: Vec<String>,
        dt: Vec<i64>,
        tool_id: Option<String>,
    },
    User {
        is_user_source: bool,
        content: ContentBlocksScan,
    },
    Assistant {
        step: Option<(u64, u64)>,
        model: Option<String>,
        content: ContentBlocksScan,
    },
    ToolCall {
        call_id: String,
    },
    ToolResult {
        valid_block: bool,
    },
    Chunk {
        step: Option<(u64, u64)>,
        index: Option<f64>,
        chunk_type: String,
        text: String,
        tool_id: String,
        end_block_type: String,
        end_block_text: String,
        end_block_id: String,
    },
    RequestContext {
        model: Option<String>,
    },
    Title {
        title: Option<String>,
    },
    Descriptor {
        label: Option<String>,
    },
    EndSeed {
        inherited: bool,
    },
    Other,
}

struct FastDataSeed<'a> {
    row_type: &'a str,
    capture_human: bool,
}

impl<'de> DeserializeSeed<'de> for FastDataSeed<'_> {
    type Value = FastData;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<FastData, D::Error> {
        match self.row_type {
            "text-chunks" | "reasoning-chunks" | "tool-call-chunks" => {
                struct V {
                    is_tool: bool,
                }
                impl<'de> Visitor<'de> for V {
                    type Value = FastData;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<FastData, A::Error> {
                        let mut turn = None;
                        let mut step = None;
                        let mut index = None;
                        let mut values: Option<StrListOut> = None;
                        let mut dt: Option<IntListOut> = None;
                        let mut id_str: Option<String> = None;
                        let mut name_valid = true;
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            match key.as_ref() {
                                "turn" => {
                                    turn = map.next_value_seed(OptF64Seed)?;
                                }
                                "step" => {
                                    step = map.next_value_seed(OptF64Seed)?;
                                }
                                "index" => {
                                    index = map.next_value_seed(OptF64Seed)?;
                                }
                                "args" if self.is_tool => {
                                    values = Some(map.next_value_seed(
                                        StrListSeed {
                                            capture_strings: false,
                                        },
                                    )?);
                                }
                                "texts" if !self.is_tool => {
                                    values = Some(map.next_value_seed(
                                        StrListSeed {
                                            capture_strings: true,
                                        },
                                    )?);
                                }
                                "dt" => {
                                    dt =
                                        Some(map.next_value_seed(IntListSeed)?);
                                }
                                "id" if self.is_tool => {
                                    id_str = map
                                        .next_value_seed(OptStrSeed)?
                                        .map(Cow::into_owned);
                                }
                                "name" if self.is_tool => {
                                    name_valid = map
                                        .next_value_seed(OptStrSeed)?
                                        .is_some();
                                }
                                _ => {
                                    map.next_value::<IgnoredAny>()?;
                                }
                            }
                        }
                        let (values_ok, values_len, texts) = match values {
                            Some(v) => (v.valid, v.len, v.items),
                            None => (false, 0, Vec::new()),
                        };
                        let (dt_ok, dt_items) = match dt {
                            Some(d) => (d.valid, d.items),
                            None => (false, Vec::new()),
                        };
                        let valid = turn.is_some()
                            && step.is_some()
                            && index.is_some()
                            && values_ok
                            && dt_ok
                            && dt_items.len() + 1 == values_len
                            && (!self.is_tool
                                || (id_str.is_some() && name_valid));
                        Ok(FastData::Packed {
                            valid,
                            turn,
                            step,
                            index,
                            values_len,
                            texts,
                            dt: dt_items,
                            tool_id: id_str,
                        })
                    }
                    ignore_other!(
                        FastData::Packed {
                            valid: false,
                            turn: None,
                            step: None,
                            index: None,
                            values_len: 0,
                            texts: Vec::new(),
                            dt: Vec::new(),
                            tool_id: None,
                        },
                        int,
                        bool,
                        str,
                        seq
                    );
                }
                deserializer.deserialize_any(V {
                    is_tool: self.row_type == "tool-call-chunks",
                })
            }
            "user/message" => {
                struct SourceKindSeed;
                impl<'de> DeserializeSeed<'de> for SourceKindSeed {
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
                                f: &mut std::fmt::Formatter<'_>,
                            ) -> std::fmt::Result {
                                f.write_str("any JSON value")
                            }
                            fn visit_map<A: MapAccess<'de>>(
                                self,
                                mut map: A,
                            ) -> Result<bool, A::Error>
                            {
                                let mut is_user = false;
                                while let Some(key) =
                                    map.next_key_seed(KeySeed)?
                                {
                                    if key.as_ref() == "kind" {
                                        is_user = map
                                            .next_value_seed(OptStrSeed)?
                                            .is_some_and(|s| s == "user");
                                    } else {
                                        map.next_value::<IgnoredAny>()?;
                                    }
                                }
                                Ok(is_user)
                            }
                            ignore_other!(false, int, bool, str, seq);
                        }
                        deserializer.deserialize_any(V)
                    }
                }
                struct V {
                    capture_human: bool,
                }
                impl<'de> Visitor<'de> for V {
                    type Value = FastData;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<FastData, A::Error> {
                        let mut is_user_source = false;
                        let mut content = ContentBlocksScan::default();
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            match key.as_ref() {
                                "source" => {
                                    is_user_source =
                                        map.next_value_seed(SourceKindSeed)?;
                                }
                                "content" => {
                                    content = map.next_value_seed(
                                        ContentBlocksSeed {
                                            capture_human: self.capture_human,
                                        },
                                    )?;
                                }
                                _ => {
                                    map.next_value::<IgnoredAny>()?;
                                }
                            }
                        }
                        Ok(FastData::User {
                            is_user_source,
                            content,
                        })
                    }
                    ignore_other!(
                        FastData::User {
                            is_user_source: false,
                            content: ContentBlocksScan::default(),
                        },
                        int,
                        bool,
                        str,
                        seq
                    );
                }
                deserializer.deserialize_any(V {
                    capture_human: self.capture_human,
                })
            }
            "assistant/message" => {
                struct SourceModelSeed;
                impl<'de> DeserializeSeed<'de> for SourceModelSeed {
                    type Value = Option<String>;
                    fn deserialize<D: serde::Deserializer<'de>>(
                        self,
                        deserializer: D,
                    ) -> Result<Option<String>, D::Error> {
                        struct V;
                        impl<'de> Visitor<'de> for V {
                            type Value = Option<String>;
                            fn expecting(
                                &self,
                                f: &mut std::fmt::Formatter<'_>,
                            ) -> std::fmt::Result {
                                f.write_str("any JSON value")
                            }
                            fn visit_map<A: MapAccess<'de>>(
                                self,
                                mut map: A,
                            ) -> Result<Option<String>, A::Error>
                            {
                                let mut model = None;
                                while let Some(key) =
                                    map.next_key_seed(KeySeed)?
                                {
                                    if key.as_ref() == "model" {
                                        model = map
                                            .next_value_seed(OptStrSeed)?
                                            .filter(|s| !s.is_empty())
                                            .map(Cow::into_owned);
                                    } else {
                                        map.next_value::<IgnoredAny>()?;
                                    }
                                }
                                Ok(model)
                            }
                            ignore_other!(None, int, bool, str, seq);
                        }
                        deserializer.deserialize_any(V)
                    }
                }
                struct MsgSeed;
                impl<'de> DeserializeSeed<'de> for MsgSeed {
                    type Value = (Option<String>, ContentBlocksScan);
                    fn deserialize<D: serde::Deserializer<'de>>(
                        self,
                        deserializer: D,
                    ) -> Result<Self::Value, D::Error> {
                        struct V;
                        impl<'de> Visitor<'de> for V {
                            type Value = (Option<String>, ContentBlocksScan);
                            fn expecting(
                                &self,
                                f: &mut std::fmt::Formatter<'_>,
                            ) -> std::fmt::Result {
                                f.write_str("any JSON value")
                            }
                            fn visit_map<A: MapAccess<'de>>(
                                self,
                                mut map: A,
                            ) -> Result<Self::Value, A::Error>
                            {
                                let mut model = None;
                                let mut content = ContentBlocksScan::default();
                                while let Some(key) =
                                    map.next_key_seed(KeySeed)?
                                {
                                    match key.as_ref() {
                                        "source" => {
                                            model = map.next_value_seed(
                                                SourceModelSeed,
                                            )?;
                                        }
                                        "content" => {
                                            content = map.next_value_seed(
                                                ContentBlocksSeed {
                                                    capture_human: false,
                                                },
                                            )?;
                                        }
                                        _ => {
                                            map.next_value::<IgnoredAny>()?;
                                        }
                                    }
                                }
                                Ok((model, content))
                            }
                            ignore_other!(
                                (None, ContentBlocksScan::default()),
                                int,
                                bool,
                                str,
                                seq
                            );
                        }
                        deserializer.deserialize_any(V)
                    }
                }
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = FastData;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<FastData, A::Error> {
                        let mut turn = None;
                        let mut step = None;
                        let mut model = None;
                        let mut content = ContentBlocksScan::default();
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            match key.as_ref() {
                                "turn" => {
                                    turn = map.next_value_seed(OptF64Seed)?;
                                }
                                "step" => {
                                    step = map.next_value_seed(OptF64Seed)?;
                                }
                                "message" => {
                                    let (m, c) =
                                        map.next_value_seed(MsgSeed)?;
                                    model = m;
                                    content = c;
                                }
                                _ => {
                                    map.next_value::<IgnoredAny>()?;
                                }
                            }
                        }
                        let step = match (turn, step) {
                            (Some(t), Some(s)) => {
                                Some((t.to_bits(), s.to_bits()))
                            }
                            _ => None,
                        };
                        Ok(FastData::Assistant {
                            step,
                            model,
                            content,
                        })
                    }
                    ignore_other!(
                        FastData::Assistant {
                            step: None,
                            model: None,
                            content: ContentBlocksScan::default(),
                        },
                        int,
                        bool,
                        str,
                        seq
                    );
                }
                deserializer.deserialize_any(V)
            }
            "tool/call" => {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = FastData;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<FastData, A::Error> {
                        let mut call_id = String::new();
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            if key.as_ref() == "callId" {
                                if let Some(s) =
                                    map.next_value_seed(OptStrSeed)?
                                {
                                    call_id = s.into_owned();
                                }
                            } else {
                                map.next_value::<IgnoredAny>()?;
                            }
                        }
                        Ok(FastData::ToolCall { call_id })
                    }
                    ignore_other!(
                        FastData::ToolCall {
                            call_id: String::new(),
                        },
                        int,
                        bool,
                        str,
                        seq
                    );
                }
                deserializer.deserialize_any(V)
            }
            "tool/result" => {
                struct SourceSeed;
                impl<'de> DeserializeSeed<'de> for SourceSeed {
                    type Value = (bool, String);
                    fn deserialize<D: serde::Deserializer<'de>>(
                        self,
                        deserializer: D,
                    ) -> Result<Self::Value, D::Error> {
                        struct V;
                        impl<'de> Visitor<'de> for V {
                            type Value = (bool, String);
                            fn expecting(
                                &self,
                                f: &mut std::fmt::Formatter<'_>,
                            ) -> std::fmt::Result {
                                f.write_str("any JSON value")
                            }
                            fn visit_map<A: MapAccess<'de>>(
                                self,
                                mut map: A,
                            ) -> Result<Self::Value, A::Error>
                            {
                                let mut is_tool = false;
                                let mut call_id = String::new();
                                while let Some(key) =
                                    map.next_key_seed(KeySeed)?
                                {
                                    match key.as_ref() {
                                        "kind" => {
                                            is_tool = map
                                                .next_value_seed(OptStrSeed)?
                                                .is_some_and(|s| s == "tool");
                                        }
                                        "callId" => {
                                            if let Some(s) =
                                                map.next_value_seed(OptStrSeed)?
                                            {
                                                call_id = s.into_owned();
                                            }
                                        }
                                        _ => {
                                            map.next_value::<IgnoredAny>()?;
                                        }
                                    }
                                }
                                Ok((is_tool, call_id))
                            }
                            ignore_other!(
                                (false, String::new()),
                                int,
                                bool,
                                str,
                                seq
                            );
                        }
                        deserializer.deserialize_any(V)
                    }
                }
                struct SingleResultBlockSeed;
                impl<'de> DeserializeSeed<'de> for SingleResultBlockSeed {
                    type Value = Option<(bool, String)>;
                    fn deserialize<D: serde::Deserializer<'de>>(
                        self,
                        deserializer: D,
                    ) -> Result<Self::Value, D::Error> {
                        struct BlockSeed;
                        impl<'de> DeserializeSeed<'de> for BlockSeed {
                            type Value = (bool, String);
                            fn deserialize<D: serde::Deserializer<'de>>(
                                self,
                                deserializer: D,
                            ) -> Result<Self::Value, D::Error>
                            {
                                struct V;
                                impl<'de> Visitor<'de> for V {
                                    type Value = (bool, String);
                                    fn expecting(
                                        &self,
                                        f: &mut std::fmt::Formatter<'_>,
                                    ) -> std::fmt::Result
                                    {
                                        f.write_str("any JSON value")
                                    }
                                    fn visit_map<A: MapAccess<'de>>(
                                        self,
                                        mut map: A,
                                    ) -> Result<Self::Value, A::Error>
                                    {
                                        let mut is_result = false;
                                        let mut tool_call_id = String::new();
                                        while let Some(key) =
                                            map.next_key_seed(KeySeed)?
                                        {
                                            match key.as_ref() {
                                                "type" => {
                                                    is_result = map
                                                        .next_value_seed(
                                                            OptStrSeed,
                                                        )?
                                                        .is_some_and(|s| {
                                                            s == "tool-result"
                                                        });
                                                }
                                                "toolCallId" => {
                                                    if let Some(s) = map
                                                        .next_value_seed(
                                                            OptStrSeed,
                                                        )?
                                                    {
                                                        tool_call_id =
                                                            s.into_owned();
                                                    }
                                                }
                                                _ => {
                                                    map.next_value::<IgnoredAny>()?;
                                                }
                                            }
                                        }
                                        Ok((is_result, tool_call_id))
                                    }
                                    ignore_other!(
                                        (false, String::new()),
                                        int,
                                        bool,
                                        str,
                                        seq
                                    );
                                }
                                deserializer.deserialize_any(V)
                            }
                        }
                        struct SeqV;
                        impl<'de> Visitor<'de> for SeqV {
                            type Value = Option<(bool, String)>;
                            fn expecting(
                                &self,
                                f: &mut std::fmt::Formatter<'_>,
                            ) -> std::fmt::Result {
                                f.write_str("any JSON value")
                            }
                            fn visit_seq<A: SeqAccess<'de>>(
                                self,
                                mut seq: A,
                            ) -> Result<Self::Value, A::Error>
                            {
                                let first = seq.next_element_seed(BlockSeed)?;
                                let mut extra = false;
                                while seq
                                    .next_element::<IgnoredAny>()?
                                    .is_some()
                                {
                                    extra = true;
                                }
                                Ok((!extra).then_some(first).flatten())
                            }
                            ignore_other!(None, int, bool, str, map);
                        }
                        deserializer.deserialize_any(SeqV)
                    }
                }
                struct MsgSeed;
                impl<'de> DeserializeSeed<'de> for MsgSeed {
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
                                f: &mut std::fmt::Formatter<'_>,
                            ) -> std::fmt::Result {
                                f.write_str("any JSON value")
                            }
                            fn visit_map<A: MapAccess<'de>>(
                                self,
                                mut map: A,
                            ) -> Result<bool, A::Error>
                            {
                                let mut source = (false, String::new());
                                let mut block: Option<(bool, String)> = None;
                                while let Some(key) =
                                    map.next_key_seed(KeySeed)?
                                {
                                    match key.as_ref() {
                                        "source" => {
                                            source = map
                                                .next_value_seed(SourceSeed)?;
                                        }
                                        "content" => {
                                            block = map.next_value_seed(
                                                SingleResultBlockSeed,
                                            )?;
                                        }
                                        _ => {
                                            map.next_value::<IgnoredAny>()?;
                                        }
                                    }
                                }
                                Ok(source.0
                                    && block.is_some_and(|(ok, cid)| {
                                        ok && cid == source.1
                                    }))
                            }
                            ignore_other!(false, int, bool, str, seq);
                        }
                        deserializer.deserialize_any(V)
                    }
                }
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = FastData;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<FastData, A::Error> {
                        let mut valid_block = false;
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            if key.as_ref() == "message" {
                                valid_block = map.next_value_seed(MsgSeed)?;
                            } else {
                                map.next_value::<IgnoredAny>()?;
                            }
                        }
                        Ok(FastData::ToolResult { valid_block })
                    }
                    ignore_other!(
                        FastData::ToolResult { valid_block: false },
                        int,
                        bool,
                        str,
                        seq
                    );
                }
                deserializer.deserialize_any(V)
            }
            "assistant/chunk" => {
                struct EndBlockSeed;
                impl<'de> DeserializeSeed<'de> for EndBlockSeed {
                    type Value = (String, String, String);
                    fn deserialize<D: serde::Deserializer<'de>>(
                        self,
                        deserializer: D,
                    ) -> Result<Self::Value, D::Error> {
                        struct V;
                        impl<'de> Visitor<'de> for V {
                            type Value = (String, String, String);
                            fn expecting(
                                &self,
                                f: &mut std::fmt::Formatter<'_>,
                            ) -> std::fmt::Result {
                                f.write_str("any JSON value")
                            }
                            fn visit_map<A: MapAccess<'de>>(
                                self,
                                mut map: A,
                            ) -> Result<Self::Value, A::Error>
                            {
                                let mut kind = String::new();
                                let mut text = String::new();
                                let mut id = String::new();
                                while let Some(key) =
                                    map.next_key_seed(KeySeed)?
                                {
                                    match key.as_ref() {
                                        "type" => {
                                            if let Some(s) =
                                                map.next_value_seed(OptStrSeed)?
                                            {
                                                kind = s.into_owned();
                                            }
                                        }
                                        "text" => {
                                            if let Some(s) =
                                                map.next_value_seed(OptStrSeed)?
                                            {
                                                text = s.into_owned();
                                            }
                                        }
                                        "id" => {
                                            if let Some(s) =
                                                map.next_value_seed(OptStrSeed)?
                                            {
                                                id = s.into_owned();
                                            }
                                        }
                                        _ => {
                                            map.next_value::<IgnoredAny>()?;
                                        }
                                    }
                                }
                                Ok((kind, text, id))
                            }
                            ignore_other!(
                                (String::new(), String::new(), String::new()),
                                int,
                                bool,
                                str,
                                seq
                            );
                        }
                        deserializer.deserialize_any(V)
                    }
                }
                #[derive(Default)]
                struct ChunkOut {
                    index: Option<f64>,
                    kind: String,
                    text: String,
                    tool_id: String,
                    end_type: String,
                    end_text: String,
                    end_id: String,
                }
                struct ChunkSeed;
                impl<'de> DeserializeSeed<'de> for ChunkSeed {
                    type Value = ChunkOut;
                    fn deserialize<D: serde::Deserializer<'de>>(
                        self,
                        deserializer: D,
                    ) -> Result<ChunkOut, D::Error> {
                        struct V;
                        impl<'de> Visitor<'de> for V {
                            type Value = ChunkOut;
                            fn expecting(
                                &self,
                                f: &mut std::fmt::Formatter<'_>,
                            ) -> std::fmt::Result {
                                f.write_str("any JSON value")
                            }
                            fn visit_map<A: MapAccess<'de>>(
                                self,
                                mut map: A,
                            ) -> Result<ChunkOut, A::Error>
                            {
                                let mut out = ChunkOut::default();
                                while let Some(key) =
                                    map.next_key_seed(KeySeed)?
                                {
                                    match key.as_ref() {
                                        "index" => {
                                            out.index = map
                                                .next_value_seed(OptF64Seed)?;
                                        }
                                        "type" => {
                                            if let Some(s) =
                                                map.next_value_seed(OptStrSeed)?
                                            {
                                                out.kind = s.into_owned();
                                            }
                                        }
                                        "text" => {
                                            if let Some(s) =
                                                map.next_value_seed(OptStrSeed)?
                                            {
                                                out.text = s.into_owned();
                                            }
                                        }
                                        "id" => {
                                            if let Some(s) =
                                                map.next_value_seed(OptStrSeed)?
                                            {
                                                out.tool_id = s.into_owned();
                                            }
                                        }
                                        "block" => {
                                            let (k, t, i) = map
                                                .next_value_seed(
                                                    EndBlockSeed,
                                                )?;
                                            out.end_type = k;
                                            out.end_text = t;
                                            out.end_id = i;
                                        }
                                        _ => {
                                            map.next_value::<IgnoredAny>()?;
                                        }
                                    }
                                }
                                Ok(out)
                            }
                            ignore_other!(
                                ChunkOut::default(),
                                int,
                                bool,
                                str,
                                seq
                            );
                        }
                        deserializer.deserialize_any(V)
                    }
                }
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = FastData;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<FastData, A::Error> {
                        let mut turn = None;
                        let mut step = None;
                        let mut chunk = ChunkOut::default();
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            match key.as_ref() {
                                "turn" => {
                                    turn = map.next_value_seed(OptF64Seed)?;
                                }
                                "step" => {
                                    step = map.next_value_seed(OptF64Seed)?;
                                }
                                "chunk" => {
                                    chunk = map.next_value_seed(ChunkSeed)?;
                                }
                                _ => {
                                    map.next_value::<IgnoredAny>()?;
                                }
                            }
                        }
                        let step = match (turn, step) {
                            (Some(t), Some(s)) => {
                                Some((t.to_bits(), s.to_bits()))
                            }
                            _ => None,
                        };
                        Ok(FastData::Chunk {
                            step,
                            index: chunk.index,
                            chunk_type: chunk.kind,
                            text: chunk.text,
                            tool_id: chunk.tool_id,
                            end_block_type: chunk.end_type,
                            end_block_text: chunk.end_text,
                            end_block_id: chunk.end_id,
                        })
                    }
                    ignore_other!(FastData::Other, int, bool, str, seq);
                }
                deserializer.deserialize_any(V)
            }
            "request/context" => {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = FastData;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<FastData, A::Error> {
                        let mut model = None;
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            if key.as_ref() == "model" {
                                model = map
                                    .next_value_seed(OptStrSeed)?
                                    .filter(|s| !s.is_empty())
                                    .map(Cow::into_owned);
                            } else {
                                map.next_value::<IgnoredAny>()?;
                            }
                        }
                        Ok(FastData::RequestContext { model })
                    }
                    ignore_other!(
                        FastData::RequestContext { model: None },
                        int,
                        bool,
                        str,
                        seq
                    );
                }
                deserializer.deserialize_any(V)
            }
            "session/title" => {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = FastData;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<FastData, A::Error> {
                        let mut found = None;
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            if key.as_ref() == "title" {
                                found = map
                                    .next_value_seed(OptStrSeed)?
                                    .and_then(|s| title(&s));
                            } else {
                                map.next_value::<IgnoredAny>()?;
                            }
                        }
                        Ok(FastData::Title { title: found })
                    }
                    ignore_other!(
                        FastData::Title { title: None },
                        int,
                        bool,
                        str,
                        seq
                    );
                }
                deserializer.deserialize_any(V)
            }
            "subagent/descriptor" => {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = FastData;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<FastData, A::Error> {
                        let mut label = None;
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            if key.as_ref() == "label" {
                                label = map
                                    .next_value_seed(OptStrSeed)?
                                    .and_then(|s| title(&s));
                            } else {
                                map.next_value::<IgnoredAny>()?;
                            }
                        }
                        Ok(FastData::Descriptor { label })
                    }
                    ignore_other!(
                        FastData::Descriptor { label: None },
                        int,
                        bool,
                        str,
                        seq
                    );
                }
                deserializer.deserialize_any(V)
            }
            "session/end-seed" => {
                struct V;
                impl<'de> Visitor<'de> for V {
                    type Value = FastData;
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<FastData, A::Error> {
                        let mut inherited = false;
                        while let Some(key) = map.next_key_seed(KeySeed)? {
                            if key.as_ref() == "inherited" {
                                inherited =
                                    map.next_value_seed(BoolTrueSeed)?;
                            } else {
                                map.next_value::<IgnoredAny>()?;
                            }
                        }
                        Ok(FastData::EndSeed { inherited })
                    }
                    ignore_other!(
                        FastData::EndSeed { inherited: false },
                        int,
                        bool,
                        str,
                        seq
                    );
                }
                deserializer.deserialize_any(V)
            }
            _ => {
                let _ = IgnoredAny::deserialize(deserializer)?;
                Ok(FastData::Other)
            }
        }
    }
}

struct FastRow {
    kind: String,
    seq: Option<i64>,
    time: Option<i64>,
    seq0: Option<i64>,
    time0: Option<i64>,
    surface_op: SurfaceOpKind,
    data: Option<FastData>,
    need_fallback: bool,
}

struct FastRowSeed {
    capture_human: bool,
}

impl<'de> DeserializeSeed<'de> for FastRowSeed {
    type Value = FastRow;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<FastRow, D::Error> {
        struct V {
            capture_human: bool,
        }
        impl<'de> Visitor<'de> for V {
            type Value = FastRow;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<FastRow, A::Error> {
                let mut kind = String::new();
                let mut seq = None;
                let mut time = None;
                let mut seq0 = None;
                let mut time0 = None;
                let mut surface_op = SurfaceOpKind::Invalid;
                let mut data = None;
                let mut need_fallback = false;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "type" => {
                            if let Some(v) = map.next_value_seed(OptStrSeed)? {
                                kind = v.into_owned();
                            }
                        }
                        "seq" => seq = map.next_value_seed(SafeIntSeed)?,
                        "time" => time = map.next_value_seed(SafeIntSeed)?,
                        "seq0" => seq0 = map.next_value_seed(SafeIntSeed)?,
                        "time0" => time0 = map.next_value_seed(SafeIntSeed)?,
                        "surfaceOp" => {
                            surface_op = map.next_value_seed(SurfaceOpSeed)?;
                        }
                        "data" => {
                            if kind.is_empty() {
                                need_fallback = true;
                                map.next_value::<IgnoredAny>()?;
                            } else {
                                data = Some(map.next_value_seed(
                                    FastDataSeed {
                                        row_type: &kind,
                                        capture_human: self.capture_human,
                                    },
                                )?);
                            }
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(FastRow {
                    kind,
                    seq,
                    time,
                    seq0,
                    time0,
                    surface_op,
                    data,
                    need_fallback,
                })
            }
        }
        deserializer.deserialize_map(V {
            capture_human: self.capture_human,
        })
    }
}

struct MetaProjector {
    next_seq: i64,
    seed: i64,
    is_v2_seeded: bool,
    canonical: HashSet<String>,
    slots: Vec<MsgSlot>,
    pending: Option<MetaPending>,
    settled: HashSet<(u64, u64)>,
    model: Option<String>,
    own_title: Option<String>,
    inherited_title: Option<String>,
    label: Option<String>,
    human: Option<String>,
    updated: i64,
}

impl MetaProjector {
    fn flush(&mut self) {
        let Some(mut pending) = self.pending.take() else {
            return;
        };
        pending.blocks.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut always_visible = false;
        let mut tool_ids = Vec::new();
        for (_, block) in pending.blocks {
            match block {
                MetaBlock::Tool { id } => tool_ids.push(id),
                MetaBlock::Text { text, .. } => {
                    if clean_nonempty_str(&text) {
                        always_visible = true;
                    }
                }
            }
        }
        if always_visible {
            self.slots.push(MsgSlot::AssistantAlways);
        } else if !tool_ids.is_empty() {
            self.slots.push(MsgSlot::AssistantOnlyTools(tool_ids));
        }
    }

    fn open(&mut self, step: (u64, u64)) -> Option<&mut MetaPending> {
        if self.settled.contains(&step) {
            return None;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.step != step)
        {
            self.flush();
        }
        Some(self.pending.get_or_insert_with(|| MetaPending {
            step,
            blocks: Vec::new(),
        }))
    }

    fn push_content(&mut self, is_user: bool, content: ContentBlocksScan) {
        if content.has_always_visible {
            self.slots.push(if is_user {
                MsgSlot::UserAlways
            } else {
                MsgSlot::AssistantAlways
            });
        } else if !content.tool_ids.is_empty() {
            self.slots.push(if is_user {
                MsgSlot::UserOnlyTools(content.tool_ids)
            } else {
                MsgSlot::AssistantOnlyTools(content.tool_ids)
            });
        }
    }

    fn on_end_seed(&mut self, seq: i64) {
        if let Some(title) = self.own_title.take() {
            self.inherited_title = Some(title);
        }
        self.slots.clear();
        self.label = None;
        self.human = None;
        self.updated = 0;
        self.pending = None;
        self.seed = seq + 1;
    }

    fn apply_fast_packed(&mut self, row: FastRow) -> bool {
        let (Some(seq0), Some(time0)) =
            (row.seq0.filter(|&s| s >= 0), row.time0)
        else {
            return false;
        };
        let Some(FastData::Packed {
            valid: true,
            turn: Some(turn),
            step: Some(step_val),
            index: Some(index),
            values_len,
            texts,
            dt,
            tool_id,
        }) = row.data
        else {
            return false;
        };
        let Ok(count) = i64::try_from(values_len) else {
            return false;
        };
        if seq0 + count - 1 > SAFE_INTEGER || seq0 != self.next_seq {
            return false;
        }
        let mut time = time0;
        let mut max_own_time = (seq0 >= self.seed).then_some(time);
        for (i, &gap) in dt.iter().enumerate() {
            let Some(next_time) = time.checked_add(gap) else {
                return false;
            };
            if next_time.abs() > SAFE_INTEGER {
                return false;
            }
            time = next_time;
            let elem_seq = seq0 + i64::try_from(i + 1).unwrap_or(i64::MAX);
            if elem_seq >= self.seed {
                max_own_time =
                    Some(max_own_time.map_or(time, |m: i64| m.max(time)));
            }
        }
        self.next_seq += count;
        if let Some(t) = max_own_time {
            self.updated = self.updated.max(t);
        }
        let step_key = (turn.to_bits(), step_val.to_bits());
        let own_start =
            usize::try_from((self.seed - seq0).max(0)).unwrap_or(values_len);
        if own_start < values_len
            && let Some(pending) = self.open(step_key)
        {
            if row.kind == "tool-call-chunks" {
                apply_meta_tool(
                    &mut pending.blocks,
                    index,
                    tool_id.as_deref().unwrap_or(""),
                );
            } else {
                let reasoning = row.kind == "reasoning-chunks";
                for piece in &texts[own_start..] {
                    apply_meta_text(
                        &mut pending.blocks,
                        index,
                        reasoning,
                        piece,
                    );
                }
            }
        }
        true
    }

    fn apply_fast_chunk(&mut self, data: Option<FastData>) {
        let Some(FastData::Chunk {
            step: Some(step),
            index: Some(index),
            chunk_type,
            text,
            tool_id,
            end_block_type,
            end_block_text,
            end_block_id,
        }) = data
        else {
            return;
        };
        let Some(pending) = self.open(step) else {
            return;
        };
        match chunk_type.as_str() {
            "text-delta" => {
                apply_meta_text(&mut pending.blocks, index, false, &text);
            }
            "reasoning-delta" => {
                apply_meta_text(&mut pending.blocks, index, true, &text);
            }
            "tool-call-delta" => {
                apply_meta_tool(&mut pending.blocks, index, &tool_id);
            }
            "block-end" => match end_block_type.as_str() {
                "tool-call" => {
                    apply_meta_tool(&mut pending.blocks, index, &end_block_id);
                }
                "text" | "reasoning" => {
                    let pos = pending
                        .blocks
                        .iter()
                        .position(|(k, _)| k.to_bits() == index.to_bits());
                    let block = MetaBlock::Text {
                        reasoning: end_block_type == "reasoning",
                        text: end_block_text,
                    };
                    match pos {
                        Some(p) => pending.blocks[p].1 = block,
                        None => pending.blocks.push((index, block)),
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn apply_fast_user(
        &mut self,
        surface_op: SurfaceOpKind,
        own: bool,
        data: Option<FastData>,
    ) -> bool {
        let visible = match surface_op {
            SurfaceOpKind::Append => true,
            SurfaceOpKind::Replace => false,
            SurfaceOpKind::Invalid => return false,
        };
        if visible
            && own
            && let Some(FastData::User {
                is_user_source: true,
                content,
            }) = data
            && (content.has_always_visible || !content.tool_ids.is_empty())
        {
            if self.human.is_none()
                && let Some(text) = &content.first_text
            {
                self.human = Some(text.clone());
            }
            self.push_content(true, content);
        }
        true
    }

    fn apply_fast_assistant(
        &mut self,
        surface_op: SurfaceOpKind,
        own: bool,
        data: Option<FastData>,
    ) -> bool {
        let visible = match surface_op {
            SurfaceOpKind::Append => true,
            SurfaceOpKind::Replace => false,
            SurfaceOpKind::Invalid => return false,
        };
        if let Some(FastData::Assistant {
            step,
            model,
            content,
        }) = data
        {
            if let Some(step) = step {
                self.settled.insert(step);
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.step == step)
                {
                    self.pending = None;
                }
            }
            if visible && own {
                if model.is_some() {
                    self.model = model;
                }
                self.push_content(false, content);
            }
        }
        true
    }

    fn apply_fast_tool_result(
        &mut self,
        surface_op: SurfaceOpKind,
        own: bool,
        data: Option<&FastData>,
    ) -> bool {
        let visible = match surface_op {
            SurfaceOpKind::Append => true,
            SurfaceOpKind::Replace => false,
            SurfaceOpKind::Invalid => return false,
        };
        if visible
            && own
            && !matches!(data, Some(FastData::ToolResult { valid_block: true }))
        {
            if self.is_v2_seeded {
                self.slots.push(MsgSlot::InvalidToolResult);
            } else {
                return false;
            }
        }
        true
    }

    fn apply_fast(&mut self, row: FastRow) -> bool {
        if matches!(
            row.kind.as_str(),
            "text-chunks" | "reasoning-chunks" | "tool-call-chunks"
        ) {
            return self.apply_fast_packed(row);
        }

        if row.kind.is_empty() {
            return false;
        }
        let (Some(seq), Some(time)) = (row.seq.filter(|&s| s >= 0), row.time)
        else {
            return false;
        };
        if seq != self.next_seq {
            return false;
        }
        self.next_seq += 1;
        let own = seq >= self.seed;
        if own {
            self.updated = self.updated.max(time);
        }

        match row.kind.as_str() {
            "user/message" => {
                return self.apply_fast_user(row.surface_op, own, row.data);
            }
            "assistant/message" => {
                return self.apply_fast_assistant(
                    row.surface_op,
                    own,
                    row.data,
                );
            }
            "tool/call" => {
                let call_id = match row.data {
                    Some(FastData::ToolCall { call_id }) => call_id,
                    _ => String::new(),
                };
                if call_id.is_empty() || !self.canonical.insert(call_id) {
                    return false;
                }
                if own {
                    self.slots.push(MsgSlot::ToolCall);
                }
            }
            "tool/result" => {
                return self.apply_fast_tool_result(
                    row.surface_op,
                    own,
                    row.data.as_ref(),
                );
            }
            "assistant/chunk" if own => self.apply_fast_chunk(row.data),
            "request/context" => {
                if let Some(FastData::RequestContext { model: Some(model) }) =
                    row.data
                {
                    self.model = Some(model);
                }
            }
            "session/title" => {
                if let Some(FastData::Title { title: Some(found) }) = row.data {
                    if own {
                        self.own_title = Some(found);
                    } else {
                        self.inherited_title = Some(found);
                    }
                }
            }
            "subagent/descriptor" if own && self.label.is_none() => {
                if let Some(FastData::Descriptor { label }) = row.data {
                    self.label = label;
                }
            }
            "session/end-seed" if self.is_v2_seeded => {
                if matches!(
                    row.data,
                    Some(FastData::EndSeed { inherited: true })
                ) {
                    self.on_end_seed(seq);
                }
            }
            _ => {}
        }
        true
    }

    fn apply_value_packed(&mut self, event: &Value, seq: i64) {
        let data = &event["data"];
        let (Some(step_key), Some(index)) =
            (step(data), data["index"].as_f64())
        else {
            return;
        };
        let is_tool = event["type"] == "tool-call-chunks";
        let reasoning = event["type"] == "reasoning-chunks";
        let members = data[if is_tool { "args" } else { "texts" }]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let mut time = integer(&event["time0"]);
        for (position, member) in members.iter().enumerate() {
            if position > 0 {
                time = time.saturating_add(integer(&data["dt"][position - 1]));
            }
            let elem_seq = seq + i64::try_from(position).unwrap_or(i64::MAX);
            if elem_seq < self.seed {
                continue;
            }
            self.updated = self.updated.max(time);
            if let Some(pending) = self.open(step_key) {
                if is_tool {
                    apply_meta_tool(
                        &mut pending.blocks,
                        index,
                        text(&data["id"]),
                    );
                } else {
                    apply_meta_text(
                        &mut pending.blocks,
                        index,
                        reasoning,
                        text(member),
                    );
                }
            }
        }
    }

    fn apply_value_chunk(&mut self, data: &Value) {
        let (Some(step_key), Some(index)) =
            (step(data), data["chunk"]["index"].as_f64())
        else {
            return;
        };
        let Some(pending) = self.open(step_key) else {
            return;
        };
        let chunk = &data["chunk"];
        match text(&chunk["type"]) {
            kind @ ("text-delta" | "reasoning-delta") => {
                apply_meta_text(
                    &mut pending.blocks,
                    index,
                    kind == "reasoning-delta",
                    text(&chunk["text"]),
                );
            }
            "tool-call-delta" => {
                apply_meta_tool(&mut pending.blocks, index, text(&chunk["id"]));
            }
            "block-end" => match text(&chunk["block"]["type"]) {
                "tool-call" => {
                    apply_meta_tool(
                        &mut pending.blocks,
                        index,
                        text(&chunk["block"]["id"]),
                    );
                }
                kind @ ("text" | "reasoning") => {
                    let pos = pending
                        .blocks
                        .iter()
                        .position(|(k, _)| k.to_bits() == index.to_bits());
                    let block = MetaBlock::Text {
                        reasoning: kind == "reasoning",
                        text: text(&chunk["block"]["text"]).to_owned(),
                    };
                    match pos {
                        Some(p) => pending.blocks[p].1 = block,
                        None => pending.blocks.push((index, block)),
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn scan_value_content(
        raw: &Value,
        capture_human: bool,
    ) -> ContentBlocksScan {
        let mut scan = ContentBlocksScan::default();
        for block in raw.as_array().into_iter().flatten() {
            match text(&block["type"]) {
                "text" => {
                    let body = text(&block["text"]);
                    if capture_human && scan.first_text.is_none() {
                        let cleaned = clean(body);
                        if !cleaned.is_empty() {
                            scan.has_always_visible = true;
                            scan.first_text = Some(cleaned);
                        }
                    } else if clean_nonempty_str(body) {
                        scan.has_always_visible = true;
                    }
                }
                "reasoning" => {
                    if clean_nonempty_str(text(&block["text"])) {
                        scan.has_always_visible = true;
                    }
                }
                "tool-call" => {
                    scan.tool_ids.push(text(&block["id"]).to_owned());
                }
                "image" => scan.has_always_visible = true,
                _ => {}
            }
        }
        scan
    }

    fn apply_value(&mut self, event: &Value) -> bool {
        let Some((seq, count)) = log::span(event) else {
            return false;
        };
        if seq != self.next_seq {
            return false;
        }
        self.next_seq += count;
        if is_packed(event) {
            self.apply_value_packed(event, seq);
            return true;
        }

        let own = seq >= self.seed;
        if own {
            self.updated = self.updated.max(integer(&event["time"]));
        }
        let data = &event["data"];
        match text(&event["type"]) {
            "user/message" => {
                let Some(visible) = appends(event) else {
                    return false;
                };
                if visible && own && data["source"]["kind"] == "user" {
                    let scan = Self::scan_value_content(
                        &data["content"],
                        self.human.is_none(),
                    );
                    if scan.has_always_visible || !scan.tool_ids.is_empty() {
                        if self.human.is_none()
                            && let Some(t) = &scan.first_text
                        {
                            self.human = Some(t.clone());
                        }
                        self.push_content(true, scan);
                    }
                }
            }
            "assistant/message" => {
                let Some(visible) = appends(event) else {
                    return false;
                };
                if let Some(step_key) = step(data) {
                    self.settled.insert(step_key);
                    if self
                        .pending
                        .as_ref()
                        .is_some_and(|pending| pending.step == step_key)
                    {
                        self.pending = None;
                    }
                }
                if visible && own {
                    let message = &data["message"];
                    if let Some(model) = nonempty(&message["source"]["model"]) {
                        self.model = Some(model);
                    }
                    let scan =
                        Self::scan_value_content(&message["content"], false);
                    self.push_content(false, scan);
                }
            }
            "tool/call" => {
                let id = text(&data["callId"]);
                if id.is_empty() || !self.canonical.insert(id.to_owned()) {
                    return false;
                }
                if own {
                    self.slots.push(MsgSlot::ToolCall);
                }
            }
            "tool/result" => {
                let Some(visible) = appends(event) else {
                    return false;
                };
                if visible && own {
                    let message = &data["message"];
                    let id = text(&message["source"]["callId"]);
                    let ok = message["content"]
                        .as_array()
                        .and_then(|arr| match arr.as_slice() {
                            [block] => Some(block),
                            _ => None,
                        })
                        .is_some_and(|block| {
                            message["source"]["kind"] == "tool"
                                && block["type"] == "tool-result"
                                && text(&block["toolCallId"]) == id
                        });
                    if !ok {
                        if self.is_v2_seeded {
                            self.slots.push(MsgSlot::InvalidToolResult);
                        } else {
                            return false;
                        }
                    }
                }
            }
            "assistant/chunk" if own => self.apply_value_chunk(data),
            "request/context" => {
                if let Some(model) = nonempty(&data["model"]) {
                    self.model = Some(model);
                }
            }
            "session/title" => {
                if let Some(found) = title(text(&data["title"])) {
                    if own {
                        self.own_title = Some(found);
                    } else {
                        self.inherited_title = Some(found);
                    }
                }
            }
            "subagent/descriptor" if own && self.label.is_none() => {
                self.label = title(text(&data["label"]));
            }
            "session/end-seed"
                if self.is_v2_seeded && data["inherited"] == true =>
            {
                self.on_end_seed(seq);
            }
            _ => {}
        }
        true
    }

    fn finish(mut self, header: &Value) -> Option<Meta> {
        if integer(&header["seedLength"]) > self.next_seq {
            return None;
        }
        self.flush();
        let mut message_count = 0usize;
        let mut current_assistant = false;
        for slot in self.slots {
            match slot {
                MsgSlot::InvalidToolResult => return None,
                MsgSlot::UserAlways => {
                    message_count += 1;
                    current_assistant = false;
                }
                MsgSlot::UserOnlyTools(ids) => {
                    if ids.iter().any(|id| !self.canonical.contains(id)) {
                        message_count += 1;
                        current_assistant = false;
                    }
                }
                MsgSlot::AssistantAlways => {
                    message_count += 1;
                    current_assistant = true;
                }
                MsgSlot::AssistantOnlyTools(ids) => {
                    if ids.iter().any(|id| !self.canonical.contains(id)) {
                        message_count += 1;
                        current_assistant = true;
                    }
                }
                MsgSlot::ToolCall => {
                    if !current_assistant {
                        message_count += 1;
                        current_assistant = true;
                    }
                }
            }
        }
        if message_count == 0 {
            return None;
        }
        Some(Meta {
            title: self
                .own_title
                .or(self.label)
                .or(self.human)
                .or(self.inherited_title),
            model: self.model,
            updated: if self.updated == 0 {
                integer(&header["createdAt"])
            } else {
                self.updated
            },
            message_count,
        })
    }
}

/// Streams a DSH log without building a `Vec<Value>` DOM, returning the
/// validated header and exact discovery metadata produced by `log::read` +
/// `project`.
pub fn scan_meta(
    path: &Path,
    check_header: impl FnOnce(&Value) -> bool,
) -> crate::Result<Option<(Value, Meta)>> {
    let Some((header, projector)) = log::stream_lines(
        path,
        |header| {
            if !check_header(header) {
                return None;
            }
            let version = integer(&header["version"]);
            let seed = if version < 2 {
                integer(&header["seedLength"])
            } else {
                0
            };
            let is_v2_seeded = version >= 2 && header["isSeeded"] == true;
            Some(MetaProjector {
                next_seq: 0,
                seed,
                is_v2_seeded,
                canonical: HashSet::new(),
                slots: Vec::new(),
                pending: None,
                settled: HashSet::new(),
                model: None,
                own_title: None,
                inherited_title: None,
                label: None,
                human: None,
                updated: 0,
            })
        },
        |proj, line| {
            let trimmed = line.trim_start_matches([' ', '\t', '\r']);
            if trimmed.starts_with('{') {
                let mut de = serde_json::Deserializer::from_str(trimmed);
                let parsed = FastRowSeed {
                    capture_human: proj.human.is_none(),
                }
                .deserialize(&mut de);
                if let Ok(row) = parsed
                    && de.end().is_ok()
                    && !row.need_fallback
                {
                    return proj.apply_fast(row);
                }
            }
            serde_json::from_str::<Value>(line)
                .ok()
                .is_some_and(|event| proj.apply_value(&event))
        },
    )?
    else {
        return Ok(None);
    };
    let Some(meta) = projector.finish(&header) else {
        return Ok(None);
    };
    Ok(Some((header, meta)))
}
