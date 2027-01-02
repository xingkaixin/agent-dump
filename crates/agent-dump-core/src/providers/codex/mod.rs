mod children;
pub(super) mod enrichment;
mod exec;
pub(super) mod patch;
pub(super) mod rollout;
mod tool_events;
pub(super) mod transcript;
mod usage;

use crate::compat::value::text;
use crate::providers::contract::{
    DiagnosticSink, Provider, RecoverableDiagnostic, SessionFailure, Window,
};
use crate::providers::files::{
    self as file_sessions, SourceFiles, SourceRoots,
};
use crate::providers::jsonl;
use crate::providers::serde_stream::OptStrSeed;
use crate::providers::title::normalize_title;
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData, parse_timestamp};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const TITLE_RECORDS: usize = 20;
const TAIL_WINDOW: u64 = 64 * 1024;
const TAIL_LIMIT: u64 = 8 * 1024 * 1024;

static RECORD: jsonl::Shape = jsonl::Shape::Fields(&[
    ("type", jsonl::Shape::Leaf),
    ("timestamp", jsonl::Shape::Leaf),
    (
        "payload",
        jsonl::Shape::Fields(&[
            ("type", jsonl::Shape::Leaf),
            ("role", jsonl::Shape::Leaf),
            ("model", jsonl::Shape::Leaf),
            ("timestamp", jsonl::Shape::Leaf),
            (
                "thread_settings",
                jsonl::Shape::Fields(&[("model", jsonl::Shape::Leaf)]),
            ),
        ]),
    ),
]);

pub struct Codex {
    roots: SourceRoots,
    titles: Option<HashMap<String, String>>,
    paths: OnceLock<Vec<PathBuf>>,
    rollout_index: OnceLock<children::RolloutIndex>,
}

struct Scan {
    header: Option<Value>,
    title: Option<String>,
    activity: Activity,
    complete: bool,
}

#[derive(Default)]
struct Activity {
    updated: Option<Timestamp>,
    model: Option<String>,
    count: usize,
}

#[derive(Default)]
struct FastPayload<'a> {
    kind: Option<std::borrow::Cow<'a, str>>,
    unhashable_kind: Option<&'static str>,
    role: Option<std::borrow::Cow<'a, str>>,
    model: Option<std::borrow::Cow<'a, str>>,
    thread_settings_model: Option<std::borrow::Cow<'a, str>>,
    turn_id: Option<std::borrow::Cow<'a, str>>,
    timestamp: Option<std::borrow::Cow<'a, str>>,
}

#[derive(Default)]
struct FastRecord<'a> {
    kind: Option<std::borrow::Cow<'a, str>>,
    timestamp: Option<std::borrow::Cow<'a, str>>,
    ordinal: Option<usize>,
    payload: FastPayload<'a>,
}

struct PayloadTypeVisitor;

enum PayloadType<'a> {
    Str(std::borrow::Cow<'a, str>),
    Unhashable(&'static str),
    Other,
}

impl<'de> serde::de::Visitor<'de> for PayloadTypeVisitor {
    type Value = PayloadType<'de>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
        Ok(PayloadType::Str(std::borrow::Cow::Borrowed(v)))
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(PayloadType::Str(std::borrow::Cow::Owned(v.to_owned())))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        Ok(PayloadType::Str(std::borrow::Cow::Owned(v)))
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(PayloadType::Other)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(PayloadType::Other)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(PayloadType::Other)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(PayloadType::Other)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(PayloadType::Other)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(PayloadType::Other)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> Result<Self::Value, A::Error> {
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        Ok(PayloadType::Unhashable("list"))
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        let mut is_number = false;
        let mut entries = 0usize;
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            entries += 1;
            is_number = entries == 1 && key == "$serde_json::private::Number";
            map.next_value::<serde::de::IgnoredAny>()?;
        }
        if is_number {
            Ok(PayloadType::Other)
        } else {
            Ok(PayloadType::Unhashable("dict"))
        }
    }
}

struct PayloadTypeSeed;
impl<'de> serde::de::DeserializeSeed<'de> for PayloadTypeSeed {
    type Value = PayloadType<'de>;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(PayloadTypeVisitor)
    }
}

struct ThreadSettingsModelSeed;
impl<'de> serde::de::DeserializeSeed<'de> for ThreadSettingsModelSeed {
    type Value = Option<std::borrow::Cow<'de, str>>;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<std::borrow::Cow<'de, str>>;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut model = None;
                while let Some(key) =
                    map.next_key::<std::borrow::Cow<'de, str>>()?
                {
                    if key.as_ref() == "model" {
                        model = map.next_value_seed(OptStrSeed)?;
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(model)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct OptUsizeSeed;
impl<'de> serde::de::DeserializeSeed<'de> for OptUsizeSeed {
    type Value = Option<usize>;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<usize>;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(usize::try_from(v).ok())
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(usize::try_from(v).ok())
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(None)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>(
                    )?
                    .is_some()
                {}
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct FastPayloadSeed;
impl<'de> serde::de::DeserializeSeed<'de> for FastPayloadSeed {
    type Value = FastPayload<'de>;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = FastPayload<'de>;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = FastPayload::default();
                while let Some(key) =
                    map.next_key::<std::borrow::Cow<'de, str>>()?
                {
                    match key.as_ref() {
                        "type" => match map.next_value_seed(PayloadTypeSeed)? {
                            PayloadType::Str(s) => {
                                out.kind = Some(s);
                                out.unhashable_kind = None;
                            }
                            PayloadType::Unhashable(name) => {
                                out.kind = None;
                                out.unhashable_kind = Some(name);
                            }
                            PayloadType::Other => {
                                out.kind = None;
                                out.unhashable_kind = None;
                            }
                        },
                        "role" => out.role = map.next_value_seed(OptStrSeed)?,
                        "model" => {
                            out.model = map.next_value_seed(OptStrSeed)?;
                        }
                        "thread_settings" => {
                            out.thread_settings_model =
                                map.next_value_seed(ThreadSettingsModelSeed)?;
                        }
                        "turn_id" => {
                            out.turn_id = map.next_value_seed(OptStrSeed)?;
                        }
                        "timestamp" => {
                            out.timestamp = map.next_value_seed(OptStrSeed)?;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(FastPayload::default())
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(FastPayload::default())
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(FastPayload::default())
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(FastPayload::default())
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(FastPayload::default())
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(FastPayload::default())
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(FastPayload::default())
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(FastPayload::default())
            }
        }
        deserializer.deserialize_any(V)
    }
}

fn parse_fast_record(line: &[u8]) -> Option<FastRecord<'_>> {
    struct V;
    impl<'de> serde::de::Visitor<'de> for V {
        type Value = FastRecord<'de>;
        fn expecting(
            &self,
            f: &mut std::fmt::Formatter<'_>,
        ) -> std::fmt::Result {
            f.write_str("a JSON object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = FastRecord::default();
            while let Some(key) =
                map.next_key::<std::borrow::Cow<'de, str>>()?
            {
                match key.as_ref() {
                    "type" => out.kind = map.next_value_seed(OptStrSeed)?,
                    "timestamp" => {
                        out.timestamp = map.next_value_seed(OptStrSeed)?;
                    }
                    "ordinal" => {
                        out.ordinal = map.next_value_seed(OptUsizeSeed)?;
                    }
                    "payload" => {
                        out.payload = map.next_value_seed(FastPayloadSeed)?;
                    }
                    _ => {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
            }
            Ok(out)
        }
    }
    let text = std::str::from_utf8(line).ok()?;
    let text = text.trim_start_matches([' ', '\t', '\n', '\r']);
    if !text.starts_with('{') {
        return None;
    }
    let mut de = serde_json::Deserializer::from_str(text);
    let record = serde::Deserializer::deserialize_map(&mut de, V).ok()?;
    de.end().ok()?;
    Some(record)
}

impl FastRecord<'_> {
    fn active(&self) -> bool {
        match self.kind.as_deref().unwrap_or("") {
            "response_item" => match self.payload.kind.as_deref().unwrap_or("")
            {
                "message" => matches!(
                    self.payload.role.as_deref().unwrap_or(""),
                    "user" | "assistant"
                ),
                "agent_message"
                | "reasoning"
                | "function_call"
                | "function_call_output"
                | "custom_tool_call"
                | "custom_tool_call_output" => true,
                _ => false,
            },
            "event_msg" => matches!(
                self.payload.kind.as_deref().unwrap_or(""),
                "task_started"
                    | "task_complete"
                    | "turn_aborted"
                    | "token_count"
                    | "item_completed"
                    | "user_message"
                    | "agent_message"
                    | "agent_reasoning"
            ),
            "token_usage_record" => true,
            _ => false,
        }
    }

    fn time(&self) -> Option<Timestamp> {
        let a = self
            .timestamp
            .as_deref()
            .and_then(|s| parse_timestamp(s.trim()));
        let b = self
            .payload
            .timestamp
            .as_deref()
            .and_then(|s| parse_timestamp(s.trim()));
        a.max(b)
    }

    fn meta_model(&self) -> Option<String> {
        let raw = match self.kind.as_deref().unwrap_or("") {
            "session_meta" | "turn_context" => self.payload.model.as_deref(),
            "event_msg"
                if self.payload.kind.as_deref()
                    == Some("thread_settings_applied") =>
            {
                self.payload.thread_settings_model.as_deref()
            }
            _ => None,
        }?;
        let model = raw.trim();
        (!model.is_empty()).then(|| model.to_owned())
    }
}

impl Activity {
    fn visit_fast(&mut self, record: &FastRecord<'_>) -> crate::Result<()> {
        if let Some(kind) = record.payload.unhashable_kind {
            return Err(format!("unhashable type: '{kind}'").into());
        }
        if record.active()
            && let Some(time) = record.time()
        {
            self.updated = self.updated.max(Some(time));
        }
        if let Some(model) = record.meta_model() {
            self.model = Some(model);
        }
        if record.kind.as_deref() == Some("response_item")
            && matches!(
                record.payload.kind.as_deref().unwrap_or(""),
                "message"
                    | "agent_message"
                    | "function_call"
                    | "function_call_output"
            )
        {
            self.count += 1;
        }
        Ok(())
    }

    fn visit(&mut self, record: &Value) -> crate::Result<()> {
        let payload = &record["payload"];
        if payload["type"].is_array() || payload["type"].is_object() {
            return Err(format!(
                "unhashable type: '{}'",
                crate::compat::value::type_name(&payload["type"])
            )
            .into());
        }
        if active(record)
            && let Some(time) = record_time(record)
        {
            self.updated = self.updated.max(Some(time));
        }
        if let Some(model) = meta_model(record) {
            self.model = Some(model);
        }
        if record["type"] == "response_item"
            && matches!(
                text(&payload["type"]),
                "message"
                    | "agent_message"
                    | "function_call"
                    | "function_call_output"
            )
        {
            self.count += 1;
        }
        Ok(())
    }
}

fn active(record: &Value) -> bool {
    let payload = &record["payload"];
    match text(&record["type"]) {
        "response_item" => match text(&payload["type"]) {
            "message" => matches!(text(&payload["role"]), "user" | "assistant"),
            "agent_message"
            | "reasoning"
            | "function_call"
            | "function_call_output"
            | "custom_tool_call"
            | "custom_tool_call_output" => true,
            _ => false,
        },
        "event_msg" => matches!(
            text(&payload["type"]),
            "task_started"
                | "task_complete"
                | "turn_aborted"
                | "token_count"
                | "item_completed"
                | "user_message"
                | "agent_message"
                | "agent_reasoning"
        ),
        "token_usage_record" => true,
        _ => false,
    }
}

fn record_time(record: &Value) -> Option<Timestamp> {
    let time = |value: &Value| parse_timestamp(text(value).trim());
    time(&record["timestamp"]).max(time(&record["payload"]["timestamp"]))
}

pub(super) fn meta_model(record: &Value) -> Option<String> {
    let raw = match text(&record["type"]) {
        "session_meta" | "turn_context" => text(&record["payload"]["model"]),
        "event_msg"
            if record["payload"]["type"] == "thread_settings_applied" =>
        {
            text(&record["payload"]["thread_settings"]["model"])
        }
        _ => return None,
    };
    let model = raw.trim();
    (!model.is_empty()).then(|| model.to_owned())
}

/// Index titles and message titles keep only their first visible line.
fn title_line(value: &str) -> Option<String> {
    crate::providers::text::clean(value)
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(normalize_title)
}

fn user_message_title(payload: &Value) -> Option<String> {
    let body = enrichment::user_text(&payload["content"]);
    if enrichment::context(&payload["content"], &body)
        || body.trim_start().starts_with("<subagent_notification>")
    {
        return None;
    }
    title_line(&body)
}

#[derive(Default)]
struct TitleTracker {
    forked: bool,
    replaying: Option<u128>,
    subagent_history_start: Option<usize>,
    has_own_turn: bool,
    agent_nickname: Option<String>,
    title: Option<String>,
    replayed_title: Option<String>,
}

impl TitleTracker {
    fn from_header(header: Option<&Value>) -> Self {
        let Some(payload) = header.map(|record| &record["payload"]) else {
            return Self::default();
        };
        let forked = payload["forked_from_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty());
        let replaying = usage::uuid_v7(&payload["id"]).filter(|_| forked);
        let subagent_history_start = payload["subagent_history_start_ordinal"]
            .as_u64()
            .and_then(|ordinal| usize::try_from(ordinal).ok());
        let agent_nickname =
            payload["agent_nickname"].as_str().and_then(title_line);
        Self {
            forked,
            replaying,
            subagent_history_start,
            has_own_turn: false,
            agent_nickname,
            title: None,
            replayed_title: None,
        }
    }

    const fn is_replaying(&self, ordinal: usize) -> bool {
        self.replaying.is_some()
            || matches!(self.subagent_history_start, Some(start) if ordinal < start)
    }

    const fn done(&self, parsed_count: usize) -> bool {
        self.title.is_some() || (!self.forked && parsed_count >= TITLE_RECORDS)
    }

    fn turn_str(&mut self, turn_id: Option<&str>) {
        if let Some(session) = self.replaying
            && turn_id
                .and_then(usage::uuid_v7_str)
                .is_none_or(|turn| turn >= session)
        {
            self.replaying = None;
        }
    }

    fn note_fast(&mut self, line_index: usize, fast: &FastRecord<'_>) {
        let ordinal = fast.ordinal.unwrap_or(line_index);
        if fast.kind.as_deref() == Some("turn_context") {
            self.turn_str(fast.payload.turn_id.as_deref());
            if self.forked && !self.is_replaying(ordinal) {
                self.has_own_turn = true;
            }
        } else if self.forked
            && fast.kind.as_deref() == Some("response_item")
            && !self.is_replaying(ordinal)
        {
            self.has_own_turn = true;
        }
    }

    fn wants_fast_candidate(
        &self,
        line_index: usize,
        parsed_count: usize,
        fast: &FastRecord<'_>,
    ) -> bool {
        if self.done(parsed_count)
            || fast.kind.as_deref() != Some("response_item")
        {
            return false;
        }
        let ordinal = fast.ordinal.unwrap_or(line_index);
        let replaying = self.is_replaying(ordinal);
        match fast.payload.kind.as_deref() {
            Some("message") if fast.payload.role.as_deref() == Some("user") => {
                if replaying {
                    parsed_count < TITLE_RECORDS
                        && self.replayed_title.is_none()
                } else {
                    self.forked || parsed_count < TITLE_RECORDS
                }
            }
            Some("agent_message") => {
                self.forked && !replaying && self.title.is_none()
            }
            _ => false,
        }
    }

    fn visit(
        &mut self,
        line_index: usize,
        parsed_count: usize,
        record: &Value,
    ) {
        let ordinal = record["ordinal"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(line_index);
        if record["type"] == "turn_context" {
            self.turn_str(record["payload"]["turn_id"].as_str());
            if self.forked && !self.is_replaying(ordinal) {
                self.has_own_turn = true;
            }
            return;
        }
        if record["type"] != "response_item" || self.done(parsed_count) {
            return;
        }
        let payload = &record["payload"];
        let replaying = self.is_replaying(ordinal);
        if self.forked && !replaying {
            self.has_own_turn = true;
        }
        if payload["type"] == "message" && payload["role"] == "user" {
            if replaying {
                if parsed_count < TITLE_RECORDS && self.replayed_title.is_none()
                {
                    self.replayed_title = user_message_title(payload);
                }
            } else if (self.forked || parsed_count < TITLE_RECORDS)
                && self.title.is_none()
            {
                self.title = user_message_title(payload);
            }
        } else if self.forked
            && !replaying
            && self.title.is_none()
            && payload["type"] == "agent_message"
            && let Some(body) = enrichment::extract_agent_message_text(payload)
        {
            self.title = title_line(&body);
        }
    }

    fn finish(self) -> Option<String> {
        if self.title.is_some() {
            return self.title;
        }
        if self.forked && self.has_own_turn {
            return self.agent_nickname;
        }
        self.replayed_title
    }
}

fn scan_fork_title(
    path: &Path,
    file: &mut std::fs::File,
    header: Option<&Value>,
) -> crate::Result<Option<String>> {
    crate::storage::source_io::at(path, file.seek(SeekFrom::Start(0)))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    let mut titles = TitleTracker::from_header(header);
    let mut line_index = 0usize;
    let mut parsed_count = 0usize;
    loop {
        line.clear();
        if crate::storage::source_io::at(
            path,
            reader.read_until(b'\n', &mut line),
        )? == 0
        {
            break;
        }
        if !line.iter().any(|b| !b.is_ascii_whitespace()) {
            continue;
        }
        let current_line = line_index;
        line_index += 1;
        if let Some(fast) = parse_fast_record(&line) {
            titles.note_fast(current_line, &fast);
            if titles.wants_fast_candidate(current_line, parsed_count, &fast)
                && let Some(record) = rollout::object(&line)
            {
                titles.visit(current_line, parsed_count, &record);
            }
            parsed_count += 1;
        } else if let Some(record) = rollout::object(&line) {
            titles.visit(current_line, parsed_count, &record);
            parsed_count += 1;
        }
        if titles.title.is_some() {
            break;
        }
    }
    Ok(titles.finish())
}

fn visit_recent_line(
    line: &[u8],
    recent: &mut Activity,
    last: &mut Option<Timestamp>,
) -> bool {
    if !line.iter().any(|b| !b.is_ascii_whitespace()) {
        return false;
    }
    if let Some(record) = parse_fast_record(line) {
        *last = (*last).or_else(|| record.time());
        if recent.model.is_none() {
            recent.model = record.meta_model();
        }
        if record.active()
            && let Some(time) = record.time()
        {
            recent.updated = Some(time);
            return true;
        }
        return false;
    }
    let Some(record) = rollout::object(line) else {
        return false;
    };
    *last = (*last).or_else(|| record_time(&record));
    if recent.model.is_none() {
        recent.model = meta_model(&record);
    }
    if active(&record)
        && let Some(time) = record_time(&record)
    {
        recent.updated = Some(time);
        return true;
    }
    false
}

/// Reopening a rollout appends settings records; the last activity
/// before them is usually within the final window.
fn recent(
    path: &Path,
    file: &mut std::fs::File,
    size: u64,
) -> crate::Result<(Activity, Option<Timestamp>)> {
    let floor = size.saturating_sub(TAIL_LIMIT);
    let mut recent = Activity::default();
    let mut last = None;
    let mut buf = vec![0u8; usize::try_from(TAIL_WINDOW)?];
    let mut scratch = Vec::new();
    let mut pos = size;
    let mut line_end = size;
    let mut last_chunk_len = 0usize;
    while pos > floor && recent.updated.is_none() {
        let start = pos.saturating_sub(TAIL_WINDOW).max(floor);
        let len = usize::try_from(pos - start)?;
        crate::storage::source_io::at(path, file.seek(SeekFrom::Start(start)))?;
        crate::storage::source_io::at(path, file.read_exact(&mut buf[..len]))?;
        last_chunk_len = len;
        let chunk_end = pos;
        let mut scan_end = len;
        while let Some(nl) = buf[..scan_end].iter().rposition(|&b| b == b'\n') {
            let line_start = start + nl as u64 + 1;
            if line_start < line_end {
                let done = if line_end <= chunk_end {
                    let end_in_buf = usize::try_from(line_end - start)?;
                    visit_recent_line(
                        &buf[(nl + 1)..end_in_buf],
                        &mut recent,
                        &mut last,
                    )
                } else {
                    let line_len = usize::try_from(line_end - line_start)?;
                    scratch.resize(line_len, 0);
                    crate::storage::source_io::at(
                        path,
                        file.seek(SeekFrom::Start(line_start)),
                    )?;
                    crate::storage::source_io::at(
                        path,
                        file.read_exact(&mut scratch),
                    )?;
                    visit_recent_line(&scratch, &mut recent, &mut last)
                };
                if done {
                    return Ok((recent, last));
                }
            }
            line_end = start + nl as u64;
            scan_end = nl;
        }
        pos = start;
    }
    if floor == 0 && recent.updated.is_none() && line_end > 0 {
        if line_end <= last_chunk_len as u64 {
            visit_recent_line(
                &buf[..usize::try_from(line_end)?],
                &mut recent,
                &mut last,
            );
        } else {
            scratch.resize(usize::try_from(line_end)?, 0);
            crate::storage::source_io::at(path, file.seek(SeekFrom::Start(0)))?;
            crate::storage::source_io::at(path, file.read_exact(&mut scratch))?;
            visit_recent_line(&scratch, &mut recent, &mut last);
        }
    }
    Ok((recent, last))
}

impl Codex {
    pub fn open() -> Self {
        Self::new(SourceRoots::new(
            || file_sessions::environment_root("CODEX_HOME", ".codex"),
            "sessions",
            "data/codex",
            "CODEX_HOME/sessions",
        ))
    }

    const fn new(roots: SourceRoots) -> Self {
        Self {
            roots,
            titles: None,
            paths: OnceLock::new(),
            rollout_index: OnceLock::new(),
        }
    }

    fn all_paths(&self) -> &[PathBuf] {
        self.paths.get_or_init(|| {
            let mut paths = Vec::new();
            if let Some(base) = self.roots.base.as_deref()
                && let Ok(files) =
                    file_sessions::files(base, None, |path, _| {
                        rollout::is_rollout(path)
                    })
            {
                paths.extend(files.paths);
            }
            if let Some(archive) = self.archive().filter(|path| path.exists()) {
                for entry in
                    walkdir::WalkDir::new(&archive).into_iter().flatten()
                {
                    if !entry.file_type().is_dir()
                        && rollout::is_rollout(entry.path())
                    {
                        paths.push(entry.into_path());
                    }
                }
            }
            rollout::prefer_plain(&mut paths);
            paths
        })
    }

    fn title(
        &mut self,
        id: &str,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Option<String>> {
        if self.titles.is_none() {
            let mut titles = HashMap::new();
            let index =
                self.roots.configured_root()?.join("session_index.jsonl");
            if index.exists()
                && let Err(error) =
                    jsonl::scan(&index, &mut |_| Ok(()), |record, _| {
                        let id = text(&record["id"]);
                        if !id.trim().is_empty()
                            && let Some(title) =
                                title_line(text(&record["thread_name"]))
                        {
                            titles.insert(id.to_owned(), title);
                        }
                        Ok(())
                    })
            {
                diagnostics(RecoverableDiagnostic::TitleCacheFailed(
                    error.to_string(),
                ))?;
            }
            self.titles = Some(titles);
        }
        Ok(self
            .titles
            .as_ref()
            .and_then(|titles| titles.get(id))
            .cloned())
    }

    /// Archived rollouts belong to the configured Codex home only.
    fn archive(&self) -> Option<PathBuf> {
        let owned = self.roots.owned();
        (self.roots.base.as_deref() == Some(&owned.join("sessions")))
            .then(|| owned.join("archived_sessions"))
    }

    fn scope(&self) -> Option<PathBuf> {
        if self.archive().is_some() {
            Some(self.roots.owned().to_owned())
        } else {
            self.roots.base.clone()
        }
    }

    fn files(&mut self) -> crate::Result<SourceFiles> {
        let mut files = self
            .roots
            .files(None, |path, _| rollout::is_rollout(path))?;
        if let Some(archive) = self.archive().filter(|path| path.exists()) {
            for entry in walkdir::WalkDir::new(&archive) {
                match entry {
                    Ok(entry) => {
                        if !entry.file_type().is_dir()
                            && rollout::is_rollout(entry.path())
                        {
                            files.paths.push(entry.into_path());
                        }
                    }
                    Err(error) => files.failures.push(SessionFailure {
                        source: crate::storage::source_io::path_text(
                            error.path().unwrap_or(&archive),
                        ),
                        error: error.into(),
                    }),
                }
            }
        }
        rollout::prefer_plain(&mut files.paths);
        self.paths = OnceLock::new();
        let _ = self.paths.set(files.paths.clone());
        self.rollout_index = OnceLock::new();
        Ok(files)
    }

    fn probe_direct_id(&self, id: &str) -> Vec<PathBuf> {
        let Some(v7) = usage::uuid_v7_str(id) else {
            return Vec::new();
        };
        let Ok(ms) = i64::try_from(v7 >> 80) else {
            return Vec::new();
        };
        let Ok(ts) = jiff::Timestamp::from_millisecond(ms) else {
            return Vec::new();
        };
        let date = ts.to_zoned_datetime(jiff::tz::TimeZone::UTC).date();
        let suffix = format!("-{id}");
        let matches_rollout = |path: &Path| {
            rollout::is_rollout(path)
                && path.file_name().and_then(|n| n.to_str()).is_some_and(
                    |name| {
                        let name = name.strip_suffix(".zst").unwrap_or(name);
                        let name = name.strip_suffix(".jsonl").unwrap_or(name);
                        name.ends_with(&suffix)
                    },
                )
        };
        let mut found = Vec::new();
        if let Some(base) = self.roots.base.as_deref() {
            for day in [Some(date), date.yesterday().ok(), date.tomorrow().ok()]
                .into_iter()
                .flatten()
            {
                let dir = base
                    .join(format!("{:04}", day.year()))
                    .join(format!("{:02}", day.month()))
                    .join(format!("{:02}", day.day()));
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if matches_rollout(&path)
                        && !entry.file_type().is_ok_and(|ft| ft.is_dir())
                    {
                        found.push(path);
                    }
                }
            }
        }
        if found.is_empty()
            && let Some(archive) = self.archive().filter(|p| p.is_dir())
            && let Ok(entries) = std::fs::read_dir(&archive)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if matches_rollout(&path)
                    && !entry.file_type().is_ok_and(|ft| ft.is_dir())
                {
                    found.push(path);
                }
            }
        }
        rollout::prefer_plain(&mut found);
        found
    }

    fn scan(path: &Path) -> crate::Result<Scan> {
        if rollout::compressed(path) {
            let mut header = None;
            let mut activity = Activity::default();
            let mut titles = TitleTracker::default();
            let mut first = true;
            let mut line_index = 0usize;
            let mut parsed_count = 0usize;
            rollout::lines(path, |_, line, _| {
                let current_line = line_index;
                line_index += 1;
                if !first && titles.done(parsed_count) {
                    if let Some(fast) = parse_fast_record(line) {
                        activity.visit_fast(&fast)?;
                        parsed_count += 1;
                        return Ok(true);
                    }
                    if let Some(record) = jsonl::pruned(line, &RECORD) {
                        activity.visit(&record)?;
                        parsed_count += 1;
                    }
                    return Ok(true);
                }
                if !first
                    && titles.forked
                    && let Some(fast) = parse_fast_record(line)
                {
                    activity.visit_fast(&fast)?;
                    titles.note_fast(current_line, &fast);
                    if titles.wants_fast_candidate(
                        current_line,
                        parsed_count,
                        &fast,
                    ) && let Some(record) = rollout::object(line)
                    {
                        titles.visit(current_line, parsed_count, &record);
                    }
                    parsed_count += 1;
                    return Ok(true);
                }
                let record = rollout::object(line);
                if std::mem::take(&mut first) {
                    header.clone_from(&record);
                    titles = TitleTracker::from_header(header.as_ref());
                }
                if let Some(record) = record {
                    activity.visit(&record)?;
                    titles.visit(current_line, parsed_count, &record);
                    parsed_count += 1;
                }
                Ok(true)
            })?;
            return Ok(Scan {
                header,
                title: titles.finish(),
                activity,
                complete: true,
            });
        }
        let mut file = crate::storage::source_io::open(path)?;
        let size = file.metadata()?.len();
        if size <= jsonl::FULL_SCAN_LIMIT {
            let mut bytes =
                Vec::with_capacity(usize::try_from(size).unwrap_or(0));
            crate::storage::source_io::at(path, file.read_to_end(&mut bytes))?;
            let mut header = None;
            let mut activity = Activity::default();
            let mut titles = TitleTracker::default();
            let mut first = true;
            let mut parsed_count = 0usize;
            for (line_index, line) in bytes
                .split(|byte| *byte == b'\n')
                .filter(|line| line.iter().any(|b| !b.is_ascii_whitespace()))
                .enumerate()
            {
                if !first && titles.done(parsed_count) {
                    if let Some(fast) = parse_fast_record(line) {
                        activity.visit_fast(&fast)?;
                        parsed_count += 1;
                        continue;
                    }
                    if let Some(record) = jsonl::pruned(line, &RECORD) {
                        activity.visit(&record)?;
                        parsed_count += 1;
                    }
                    continue;
                }
                if !first
                    && titles.forked
                    && let Some(fast) = parse_fast_record(line)
                {
                    activity.visit_fast(&fast)?;
                    titles.note_fast(line_index, &fast);
                    if titles.wants_fast_candidate(
                        line_index,
                        parsed_count,
                        &fast,
                    ) && let Some(record) = rollout::object(line)
                    {
                        titles.visit(line_index, parsed_count, &record);
                    }
                    parsed_count += 1;
                    continue;
                }
                let record = rollout::object(line);
                if std::mem::take(&mut first) {
                    header.clone_from(&record);
                    titles = TitleTracker::from_header(header.as_ref());
                }
                if let Some(record) = record {
                    activity.visit(&record)?;
                    titles.visit(line_index, parsed_count, &record);
                    parsed_count += 1;
                }
            }
            return Ok(Scan {
                header,
                title: titles.finish(),
                activity,
                complete: true,
            });
        }
        let metadata =
            jsonl::metadata_large(path, &mut file, size, TITLE_RECORDS, false)?;
        let mut activity = Activity::default();
        let mut titles = TitleTracker::from_header(metadata.header.as_ref());
        for (index, record) in metadata.records.iter().enumerate() {
            activity.visit(record)?;
            titles.visit(index, index, record);
        }
        if !metadata.complete {
            let (recent, last) = recent(path, &mut file, size)?;
            activity.updated = activity.updated.max(recent.updated.or(last));
            activity.model = recent.model.or(activity.model);
        }
        let title = if titles.forked && titles.title.is_none() {
            scan_fork_title(path, &mut file, metadata.header.as_ref())?
        } else {
            titles.finish()
        };
        Ok(Scan {
            header: metadata.header,
            title,
            activity,
            complete: metadata.complete,
        })
    }

    fn parse(
        &mut self,
        path: &Path,
        scan: Scan,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Option<Session>> {
        let Some(header) = scan.header else {
            return Ok(None);
        };
        let payload = &header["payload"];
        if !payload.is_null() && !payload.is_object() {
            return Err(format!(
                "'{}' object has no attribute 'get'",
                crate::compat::value::type_name(payload)
            )
            .into());
        }
        let mut id = text(&payload["id"]).to_owned();
        if id.is_empty() {
            id = rollout::id(path);
        }
        let created_at = parse_timestamp(text(&payload["timestamp"]))
            .unwrap_or(Timestamp::try_from(path.metadata()?.modified()?)?);
        let title = self
            .title(&id, diagnostics)?
            .or(scan.title)
            .or_else(|| {
                crate::providers::title::value_basename(&payload["cwd"])
            })
            .unwrap_or_else(|| "Untitled Session".into());
        Ok(Some(Session {
            id,
            title,
            created_at,
            updated_at: scan.activity.updated.unwrap_or(created_at),
            subtargets: Vec::new(),
            source_metadata: serde_json::json!({
                "cwd": payload.get("cwd").cloned().unwrap_or_else(|| "".into())
            }),
            source_path: path.to_owned(),
            directory: text(&payload["cwd"]).to_owned(),
            version: payload
                .get("cli_version")
                .cloned()
                .unwrap_or_else(|| "".into()),
            model: scan.activity.model.unwrap_or_default(),
            project: None,
            message_count: scan.complete.then_some(scan.activity.count),
        }))
    }
}

impl Provider for Codex {
    fn discover(
        &mut self,
        window: Window,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Discovery> {
        self.titles = None;
        file_sessions::discover(
            "codex",
            self.files()?,
            window,
            true,
            Self::scan,
            |path, scan, _| self.parse(path, scan, diagnostics),
        )
    }

    fn find(
        &mut self,
        id: &str,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Lookup> {
        self.titles = None;
        self.paths = OnceLock::new();
        self.rollout_index = OnceLock::new();
        self.roots.select()?;
        let direct = self.probe_direct_id(id);
        if !direct.is_empty() {
            let found = file_sessions::find_cached(
                "codex",
                self.scope().as_deref(),
                SourceFiles {
                    paths: direct,
                    failures: Vec::new(),
                },
                id,
                |_| true,
                Self::scan,
                |path, scan| self.parse(path, scan, diagnostics),
            )?;
            if found.session.is_some() {
                return Ok(found);
            }
        }
        let suffix = format!("-{id}");
        let files = self.files()?;
        file_sessions::find_cached(
            "codex",
            self.scope().as_deref(),
            files,
            id,
            |path| {
                path.file_name().and_then(|name| name.to_str()).is_some_and(
                    |name| {
                        let name = name.strip_suffix(".zst").unwrap_or(name);
                        let name = name.strip_suffix(".jsonl").unwrap_or(name);
                        name.ends_with(&suffix)
                    },
                )
            },
            Self::scan,
            |path, scan| self.parse(path, scan, diagnostics),
        )
    }

    fn read(
        &self,
        session: &Session,
        zh: bool,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        if !session.source_path.exists() {
            return Err(crate::providers::error::ProviderError::missing(
                ["session source file is missing"; 2],
                &session.source_path,
                Vec::new(),
                crate::providers::contract::source_roots(self)?,
                vec![
                    [
                        "Confirm the Codex session file is still under \
                         `CODEX_HOME/sessions` or the local development \
                         data directory.",
                        "确认 Codex 会话文件仍在 `CODEX_HOME/sessions` \
                         或本地开发数据目录。",
                    ],
                    [
                        "Re-run `agent-dump --list` to confirm the session \
                         id still exists.",
                        "重新运行 `agent-dump --list` 确认会话 ID 是否仍存在。",
                    ],
                ],
            )
            .into());
        }
        transcript::read(
            session,
            zh,
            self.all_paths(),
            &self.rollout_index,
            diagnostics,
        )
    }

    fn read_usages_bulk(
        &self,
        sessions: &[&Session],
        _zh: bool,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> Option<Vec<crate::Result<crate::session::usage::SessionUsage>>> {
        if sessions.is_empty() {
            return Some(Vec::new());
        }
        let all_paths = self.all_paths();
        let mut results = Vec::with_capacity(sessions.len());
        let outcome = crate::parallel::ordered(
            sessions,
            |&session| {
                let mut diags = Vec::new();
                let res = if session.source_path.exists() {
                    transcript::read_usage(
                        session,
                        all_paths,
                        &self.rollout_index,
                        &mut |diag| {
                            diags.push(diag);
                            Ok(())
                        },
                    )
                } else {
                    crate::providers::contract::source_roots(self).and_then(
                        |roots| {
                            Err(crate::providers::error::ProviderError::missing(
                                ["session source file is missing"; 2],
                                &session.source_path,
                                Vec::new(),
                                roots,
                                vec![
                                    [
                                        "Confirm the Codex session file is still under \
                                         `CODEX_HOME/sessions` or the local development \
                                         data directory.",
                                        "确认 Codex 会话文件仍在 `CODEX_HOME/sessions` \
                                         或本地开发数据目录。",
                                    ],
                                    [
                                        "Re-run `agent-dump --list` to confirm the session \
                                         id still exists.",
                                        "重新运行 `agent-dump --list` 确认会话 ID 是否仍存在。",
                                    ],
                                ],
                            )
                            .into())
                        },
                    )
                };
                (res, diags)
            },
            |(res, diags)| {
                for diag in diags {
                    diagnostics(diag)?;
                }
                results.push(res);
                Ok(())
            },
        );
        match outcome {
            Ok(()) => Some(results),
            Err(error) => {
                let msg = error.to_string();
                Some(sessions.iter().map(|_| Err(msg.clone().into())).collect())
            }
        }
    }

    fn json_payload(&self, data: &SessionData) -> serde_json::Value {
        serde_json::to_value(enrichment::json_payload(data).as_ref()).unwrap()
    }

    fn write_json_payload(
        &self,
        data: &SessionData,
        summary: Option<&str>,
        writer: &mut dyn std::io::Write,
    ) -> crate::Result<()> {
        use serde::Serialize;
        #[derive(Serialize)]
        struct WithSummary<'a> {
            #[serde(flatten)]
            payload: &'a SessionData,
            summary: &'a str,
        }
        let payload = enrichment::json_payload(data);
        let mut serializer = serde_json::Serializer::with_formatter(
            writer,
            crate::compat::json::Formatter::default(),
        );
        if let Some(summary) = summary {
            WithSummary {
                payload: payload.as_ref(),
                summary,
            }
            .serialize(&mut serializer)?;
        } else {
            payload.as_ref().serialize(&mut serializer)?;
        }
        Ok(())
    }

    fn search_roots(&self) -> crate::Result<Vec<(&'static str, PathBuf)>> {
        self.roots.search_roots()
    }

    fn source_root(&self) -> &Path {
        self.roots.owned()
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        self.roots.select()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, records: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        text.push('\n');
        std::fs::write(path, text).unwrap();
    }

    fn fixed(root: &Path) -> Codex {
        Codex::new(SourceRoots::fixed(
            root.into(),
            "sessions",
            root.join("fallback"),
            "CODEX_HOME/sessions",
        ))
    }

    fn meta(id: &str, extra: Value) -> Value {
        let mut payload = serde_json::json!({
            "id": id, "timestamp": "2026-01-15T00:00:00Z", "cwd": "/work/project"
        });
        if let Value::Object(extra) = extra {
            payload.as_object_mut().unwrap().extend(extra);
        }
        let mut record = serde_json::json!({"type": "session_meta"});
        record["payload"] = payload;
        record
    }

    fn item(time: &str, payload: Value) -> Value {
        event("response_item", time, payload)
    }

    fn event(kind: &str, time: &str, payload: Value) -> Value {
        let mut record = serde_json::json!({"type": kind, "timestamp": time});
        record["payload"] = payload;
        record
    }

    fn said(time: &str, role: &str, text: &str) -> Value {
        let kind = if role == "assistant" {
            "output_text"
        } else {
            "input_text"
        };
        item(
            time,
            serde_json::json!({
                "type": "message",
                "role": role,
                "content": [{"type": kind, "text": text}]
            }),
        )
    }

    fn read(provider: &mut Codex, id: &str) -> SessionData {
        let session =
            provider.find(id, &mut |_| Ok(())).unwrap().session.unwrap();
        provider.read(&session, false, &mut |_| Ok(())).unwrap()
    }

    #[test]
    fn referenced_subagents_add_usage_and_missing_replies_to_the_parent() {
        let directory = tempfile::tempdir().unwrap();
        let sessions = directory.path().join("sessions");
        let parent = "019e0000-0000-7000-8000-000000000001";
        let forked = "019f0000-0000-7000-8000-000000000002";
        let reported = "019f0000-0000-7000-8000-000000000003";
        // UUIDv7 time of 2026-01-15T00:00:02.200Z, inside the spawn call.
        let spawned = "019bbef3-b898-7000-8000-000000000004";
        let usage = |last: u64, total: u64| {
            event(
                "event_msg",
                "2026-01-15T00:00:01Z",
                serde_json::json!({"type": "token_count", "info": {
                    "total_token_usage": {"input_tokens": total, "total_tokens": total},
                    "last_token_usage": {"input_tokens": last, "total_tokens": last}
                }}),
            )
        };
        let parent_turn = event(
            "turn_context",
            "2026-01-15T00:00:01Z",
            serde_json::json!({"turn_id": "019e0000-0001-7000-8000-000000000001"}),
        );
        write(
            &sessions
                .join(format!("rollout-2026-01-15T00-00-00-{parent}.jsonl")),
            &[
                meta(parent, Value::Null),
                said("2026-01-15T00:00:01Z", "user", "first"),
                parent_turn.clone(),
                usage(100, 100),
                event(
                    "event_msg",
                    "2026-01-15T00:00:01.500Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "SubAgentActivity", "agent_thread_id": forked
                    }}),
                ),
                item(
                    "2026-01-15T00:00:02.100Z",
                    serde_json::json!({
                        "type": "function_call", "name": "spawn_agent",
                        "arguments": "{}", "call_id": "spawn"
                    }),
                ),
                item(
                    "2026-01-15T00:00:02.300Z",
                    serde_json::json!({
                        "type": "function_call_output", "call_id": "spawn",
                        "output": "{\"task_name\":\"/root/spawned\"}"
                    }),
                ),
                said("2026-01-15T00:00:03Z", "user", "last"),
                said(
                    "2026-01-15T00:00:04Z",
                    "user",
                    &format!(
                        "<subagent_notification>{}</subagent_notification>",
                        serde_json::json!({
                            "agent_id": reported,
                            "status": {"completed": "reported result"}
                        })
                    ),
                ),
            ],
        );
        let child = |id: &str, extra: Value, records: Vec<Value>| {
            let mut lines = vec![meta(
                id,
                serde_json::json!({"thread_source": "subagent", "parent_thread_id": parent}),
            )];
            lines[0]["payload"]
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().cloned().unwrap_or_default());
            lines.extend(records);
            write(
                &sessions
                    .join(format!("rollout-2026-01-15T00-00-00-{id}.jsonl")),
                &lines,
            );
        };
        let reply = |time: &str, text: &str, phase: &str| {
            let mut record = said(time, "assistant", text);
            record["payload"]["phase"] = phase.into();
            record
        };
        child(
            forked,
            serde_json::json!({"forked_from_id": parent, "agent_nickname": "Pascal"}),
            vec![
                meta(parent, Value::Null),
                parent_turn,
                usage(100, 100),
                event(
                    "turn_context",
                    "2026-01-15T00:00:02Z",
                    serde_json::json!({"turn_id": "019f0000-0001-7000-8000-000000000002"}),
                ),
                usage(7, 107),
                reply("2026-01-15T00:00:02Z", "child result", "final_answer"),
                reply("2026-01-15T00:00:02.500Z", "after final", "commentary"),
            ],
        );
        child(
            reported,
            Value::Null,
            vec![reply(
                "2026-01-15T00:00:04Z",
                "reported result",
                "final_answer",
            )],
        );
        child(
            spawned,
            Value::Null,
            vec![reply(
                "2026-01-15T00:00:02.800Z",
                "spawned result",
                "final_answer",
            )],
        );
        child(
            "019f0000-0000-7000-8000-000000000005",
            Value::Null,
            vec![reply(
                "2026-01-15T00:00:05Z",
                "unreferenced result",
                "final_answer",
            )],
        );
        let mut provider = fixed(directory.path());
        let data = read(&mut provider, parent);
        let texts: Vec<_> = data
            .messages
            .iter()
            .filter_map(|message| {
                Some((
                    message.parts[0].content()?,
                    message.subagent_id.as_deref(),
                    message.nickname.as_deref(),
                ))
            })
            .collect();
        assert_eq!(
            texts,
            [
                ("first", None, None),
                ("child result", Some(forked), Some("Pascal")),
                ("spawned result", Some(spawned), None),
                ("last", None, None),
                ("reported result", Some(reported), None),
            ]
        );
        assert_eq!(data.stats.total_input_tokens, 107.into());
        let child = read(&mut provider, forked);
        assert_eq!(child.stats.total_input_tokens, 7.into());
    }

    #[test]
    fn item_completed_reconciles_exec_store_mcp_image_and_extensions() {
        let directory = tempfile::tempdir().unwrap();
        let sessions = directory.path().join("sessions");
        let id = "019e0000-0000-7000-8000-000000000010";
        write(
            &sessions.join(format!("rollout-2026-01-15T00-00-00-{id}.jsonl")),
            &[
                meta(id, Value::Null),
                event(
                    "event_msg",
                    "2026-01-15T00:00:00.500Z",
                    serde_json::json!({
                        "type": "thread_settings_applied",
                        "thread_settings": {"model": "gpt-6.3-astra"}
                    }),
                ),
                said("2026-01-15T00:00:01Z", "user", "Run checks"),
                // store() helper string must not be decoded as an executed call;
                // item_completed events replace placeholder and append tools.
                item(
                    "2026-01-15T00:00:02Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "exec-1",
                        "input": "store('h', `await tools.exec_command({cmd:'fake'})`); await load('h')();"
                    }),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:02.100Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "CommandExecution",
                        "id": "exec-cmd-1",
                        "command": ["/bin/zsh", "-lc", "cargo check"],
                        "cwd": "file:///work/project",
                        "status": "completed",
                        "exit_code": 0,
                        "aggregated_output": "Finished dev"
                    }}),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:02.200Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "FileChange",
                        "id": "exec-patch-1",
                        "status": "completed",
                        "stdout": "Updated",
                        "stderr": "",
                        "changes": {
                            "/work/project/src/lib.rs": {
                                "type": "update",
                                "unified_diff": "@@ -1 +1 @@\n-old\n+new\n",
                                "move_path": null
                            },
                            "/work/project/src/new.rs": {
                                "type": "add",
                                "content": "pub fn hi() {}\n"
                            }
                        }
                    }}),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:02.300Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "McpToolCall",
                        "id": "exec-mcp-1",
                        "server": "t3-code",
                        "tool": "preview_open",
                        "arguments": {"url": "https://example.com"},
                        "status": "completed",
                        "result": {"content": [{"type": "text", "text": "opened"}], "isError": false}
                    }}),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:02.400Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "ImageView",
                        "id": "exec-img-1",
                        "path": "file:///tmp/my%20shot.png"
                    }}),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:02.500Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "Extension",
                        "kind": "image_gen.generation",
                        "id": "exec-gen-1",
                        "status": "completed",
                        "revisedPrompt": "clean icon",
                        "result": "iVBORw0KGgo=",
                        "savedPath": "/tmp/gen.png",
                        "failure": null
                    }}),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:02.550Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "Extension",
                        "kind": "web.search",
                        "id": "exec-web-1",
                        "status": "completed",
                        "query": "rust docs",
                        "action": {"type": "openPage", "url": "https://doc.rust-lang.org"},
                        "results": [{"snippet": "Rust"}]
                    }}),
                ),
                item(
                    "2026-01-15T00:00:02.600Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "exec-1",
                        "output": "Script completed\nWall time 1.2 seconds\nOutput:\ndone"
                    }),
                ),
                // Decoded MCP call with template interpolation reconciles without duplicate.
                item(
                    "2026-01-15T00:00:03Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "exec-2",
                        "input": "let h = `<p>${x}</p>`; await tools.mcp__t3_code__html_preview({html: h});"
                    }),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:03.100Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "McpToolCall",
                        "id": "exec-mcp-2",
                        "server": "t3-code",
                        "tool": "html_preview",
                        "arguments": {"html": "<p>42</p>"},
                        "status": "completed",
                        "result": {"ok": true}
                    }}),
                ),
                item(
                    "2026-01-15T00:00:03.200Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "exec-2",
                        "output": "Script completed\nWall time 0.1 seconds\nOutput:\nok"
                    }),
                ),
                // Pure JS exec keeps fallback "exec" tool with output.
                item(
                    "2026-01-15T00:00:04Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "exec-3",
                        "input": "text(1 + 2);"
                    }),
                ),
                item(
                    "2026-01-15T00:00:04.100Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "exec-3",
                        "output": "Script completed\nWall time 0.0 seconds\nOutput:\n3"
                    }),
                ),
            ],
        );

        let mut provider = fixed(directory.path());
        let session =
            provider.find(id, &mut |_| Ok(())).unwrap().session.unwrap();
        assert_eq!(session.model, "gpt-6.3-astra");

        let data = provider.read(&session, false, &mut |_| Ok(())).unwrap();
        assert!(data.messages.iter().filter(|m| m.role == "assistant").all(
            |m| {
                m.agent.as_deref() == Some("codex")
                    && m.model.as_ref().and_then(Value::as_str)
                        == Some("gpt-6.3-astra")
            }
        ));
        let tools: Vec<&crate::session::ToolPart> = data
            .messages
            .iter()
            .flat_map(|m| &m.parts)
            .filter_map(|p| match p {
                crate::session::Part::Tool(tool) => Some(tool.as_ref()),
                _ => None,
            })
            .collect();
        let names: Vec<&str> = tools.iter().map(|t| t.tool.as_str()).collect();
        assert_eq!(
            names,
            [
                "bash",
                "patch",
                "t3-code.preview_open",
                "view_image",
                "image_generation",
                "web_search",
                "t3_code.html_preview",
                "exec",
            ]
        );
        assert!(tools.iter().all(|t| t.state["status"] == "completed"));
        assert_eq!(tools[0].state["arguments"]["cmd"], "cargo check");
        assert_eq!(tools[0].state["arguments"]["workdir"], "/work/project");
        assert_eq!(tools[1].state["arguments"]["kind"], "apply_patch");
        assert_eq!(tools[3].state["arguments"]["path"], "/tmp/my shot.png");
        assert_eq!(tools[4].state["arguments"]["revised_prompt"], "clean icon");
        assert_eq!(tools[4].state["output"][0]["type"], "image");
        assert_eq!(tools[4].state["output"][0]["mime_type"], "image/png");
        assert_eq!(tools[5].state["arguments"]["type"], "open_page");
        assert_eq!(tools[6].state["arguments"]["html"], "<p>42</p>");
        assert_eq!(tools[7].state["output"][0]["text"], "3");
    }

    #[test]
    fn async_cell_wait_background_pty_and_view_image_reconcile() {
        let directory = tempfile::tempdir().unwrap();
        let sessions = directory.path().join("sessions");
        let id = "019e0000-0000-7000-8000-000000000011";
        write(
            &sessions.join(format!("rollout-2026-01-15T00-00-00-{id}.jsonl")),
            &[
                meta(id, Value::Null),
                said("2026-01-15T00:00:01Z", "user", "Inspect and run"),
                // Async exec launching a background PTY, then settled by wait.
                item(
                    "2026-01-15T00:00:02Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "exec-bg",
                        "input": "await tools.exec_command({cmd: 'cargo test'});"
                    }),
                ),
                item(
                    "2026-01-15T00:00:02.100Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "exec-bg",
                        "output": "Script running with cell ID cell-1\nWall time 1.0 seconds\nOutput:\nProcess running with session ID 9001"
                    }),
                ),
                item(
                    "2026-01-15T00:00:03Z",
                    serde_json::json!({
                        "type": "function_call",
                        "name": "wait",
                        "call_id": "wait-1",
                        "arguments": "{\"cell_id\":\"cell-1\"}"
                    }),
                ),
                item(
                    "2026-01-15T00:00:03.100Z",
                    serde_json::json!({
                        "type": "function_call_output",
                        "call_id": "wait-1",
                        "output": "Script completed\nWall time 2.0 seconds\nOutput:\n{\"session_id\":9001}"
                    }),
                ),
                // An unrelated later exec must not steal the finishing background PTY 9001.
                item(
                    "2026-01-15T00:00:04Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "exec-other",
                        "input": "await tools.exec_command({cmd: 'echo other'});"
                    }),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:04.100Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "CommandExecution",
                        "id": "late-pty-9001",
                        "process_id": "9001",
                        "command": ["/bin/zsh", "-lc", "cargo test"],
                        "status": "failed",
                        "exit_code": 1,
                        "aggregated_output": "test failed"
                    }}),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:04.200Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "CommandExecution",
                        "id": "other-cmd",
                        "process_id": "9002",
                        "command": ["/bin/zsh", "-lc", "echo other"],
                        "status": "completed",
                        "exit_code": 0,
                        "aggregated_output": "other"
                    }}),
                ),
                item(
                    "2026-01-15T00:00:04.300Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "exec-other",
                        "output": "Script completed\nWall time 0.1 seconds\nOutput:\nother"
                    }),
                ),
                // Async opaque exec -> ImageView -> wait delivers input_image.
                item(
                    "2026-01-15T00:00:05Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "exec-view",
                        "input": "await load('show')();"
                    }),
                ),
                item(
                    "2026-01-15T00:00:05.100Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "exec-view",
                        "output": "Script running with cell ID cell-2\nWall time 1.0 seconds\nOutput:\n"
                    }),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:05.200Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "ImageView",
                        "id": "img-async",
                        "path": "file:///tmp/screen.png"
                    }}),
                ),
                item(
                    "2026-01-15T00:00:05.300Z",
                    serde_json::json!({
                        "type": "function_call",
                        "name": "wait",
                        "call_id": "wait-2",
                        "arguments": "{\"cell_id\":\"cell-2\"}"
                    }),
                ),
                item(
                    "2026-01-15T00:00:05.400Z",
                    serde_json::json!({
                        "type": "function_call_output",
                        "call_id": "wait-2",
                        "output": [
                            {"type": "input_text", "text": "Script completed\nWall time 0.2 seconds\nOutput:\n"},
                            {"type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgo="}
                        ]
                    }),
                ),
                // Opaque exec completing a command and then ImageView must still populate image output.
                item(
                    "2026-01-15T00:00:06Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "exec-cmd-and-img",
                        "input": "await load('capture')();"
                    }),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:06.100Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "CommandExecution",
                        "id": "cmd-before-img",
                        "command": ["/bin/zsh", "-lc", "screencapture /tmp/dual.png"],
                        "status": "completed",
                        "exit_code": 0,
                        "aggregated_output": "captured"
                    }}),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:06.200Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "ImageView",
                        "id": "img-after-cmd",
                        "path": "/tmp/dual.png"
                    }}),
                ),
                item(
                    "2026-01-15T00:00:06.300Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "exec-cmd-and-img",
                        "output": [
                            {"type": "input_text", "text": "Script completed\nWall time 0.3 seconds\nOutput:\n"},
                            {"type": "input_image", "image_url": "data:image/png;base64,DUALIMG="}
                        ]
                    }),
                ),
                // Structured web_search succeeds, then outer V8 script throws TypeError.
                item(
                    "2026-01-15T00:00:07Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "exec-web-throw",
                        "input": "const r = await tools.web__run({search_query: [{q: 'rust'}]}); r.bad();"
                    }),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:07.100Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "Extension",
                        "kind": "web.search",
                        "id": "ext-web-ok",
                        "query": "rust",
                        "action": {"type": "search", "query": "rust"}
                    }}),
                ),
                item(
                    "2026-01-15T00:00:07.200Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "exec-web-throw",
                        "output": "Script failed\nWall time 0.2 seconds\nOutput:\nTypeError: r.bad is not a function"
                    }),
                ),
                // Opaque exec returning ImageView image on initial `Script running` yield.
                item(
                    "2026-01-15T00:00:08Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "exec-yield-img",
                        "input": "await load('yield_capture')();"
                    }),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:08.100Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "CommandExecution",
                        "id": "cmd-yield-img",
                        "command": ["/bin/zsh", "-lc", "screencapture /tmp/yield.png"],
                        "status": "completed",
                        "exit_code": 0,
                        "aggregated_output": "ok"
                    }}),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:08.200Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "ImageView",
                        "id": "img-yield",
                        "path": "/tmp/yield.png"
                    }}),
                ),
                item(
                    "2026-01-15T00:00:08.300Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "exec-yield-img",
                        "output": [
                            {"type": "input_text", "text": "Script running with cell ID cell-3\nWall time 1.0 seconds\nOutput:\n"},
                            {"type": "input_image", "image_url": "data:image/png;base64,YIELDIMG="}
                        ]
                    }),
                ),
                item(
                    "2026-01-15T00:00:08.400Z",
                    serde_json::json!({
                        "type": "function_call",
                        "name": "wait",
                        "call_id": "wait-3",
                        "arguments": "{\"cell_id\":\"cell-3\"}"
                    }),
                ),
                item(
                    "2026-01-15T00:00:08.500Z",
                    serde_json::json!({
                        "type": "function_call_output",
                        "call_id": "wait-3",
                        "output": "Script completed\nWall time 0.1 seconds\nOutput:\ndone"
                    }),
                ),
                // Opaque exec with completed ImageView followed by outer Script failed must keep view_image completed and emit #script_error.
                item(
                    "2026-01-15T00:00:09Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "exec-view-throw",
                        "input": "await load('view_then_throw')();"
                    }),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:09.100Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "ImageView",
                        "id": "img-before-throw",
                        "path": "/tmp/before-throw.png"
                    }}),
                ),
                item(
                    "2026-01-15T00:00:09.200Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "exec-view-throw",
                        "output": "Script failed\nWall time 0.2 seconds\nOutput:\nReferenceError: bad is not defined"
                    }),
                ),
                // Decoded async exec with two view_image calls returning images across initial yield and wait.
                item(
                    "2026-01-15T00:00:10Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": "exec-two-views",
                        "input": "await tools.view_image({path: '/tmp/step1.png'}); await tools.view_image({path: '/tmp/step2.png'});"
                    }),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:10.100Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "ImageView",
                        "id": "img-step-1",
                        "path": "/tmp/step1.png"
                    }}),
                ),
                item(
                    "2026-01-15T00:00:10.200Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "exec-two-views",
                        "output": [
                            {"type": "input_text", "text": "Script running with cell ID cell-4\nWall time 1.0 seconds\nOutput:\n"},
                            {"type": "input_image", "image_url": "data:image/png;base64,STEP1IMG="}
                        ]
                    }),
                ),
                event(
                    "event_msg",
                    "2026-01-15T00:00:10.300Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "ImageView",
                        "id": "img-step-2",
                        "path": "/tmp/step2.png"
                    }}),
                ),
                item(
                    "2026-01-15T00:00:10.400Z",
                    serde_json::json!({
                        "type": "function_call",
                        "name": "wait",
                        "call_id": "wait-4",
                        "arguments": "{\"cell_id\":\"cell-4\"}"
                    }),
                ),
                item(
                    "2026-01-15T00:00:10.500Z",
                    serde_json::json!({
                        "type": "function_call_output",
                        "call_id": "wait-4",
                        "output": [
                            {"type": "input_text", "text": "Script completed\nWall time 0.2 seconds\nOutput:\n"},
                            {"type": "input_image", "image_url": "data:image/png;base64,STEP2IMG="}
                        ]
                    }),
                ),
            ],
        );

        let mut provider = fixed(directory.path());
        let data = read(&mut provider, id);
        let tools: Vec<&crate::session::ToolPart> = data
            .messages
            .iter()
            .flat_map(|m| &m.parts)
            .filter_map(|p| match p {
                crate::session::Part::Tool(tool) => Some(tool.as_ref()),
                _ => None,
            })
            .collect();
        let bg = tools
            .iter()
            .find(|t| {
                t.tool == "bash" && t.state["arguments"]["cmd"] == "cargo test"
            })
            .unwrap();
        assert_eq!(bg.state["status"], "error");
        assert_eq!(bg.state["metadata"]["exit_code"], 1);
        assert_eq!(bg.state["output"][0]["text"], "test failed");

        let other = tools
            .iter()
            .find(|t| {
                t.tool == "bash" && t.state["arguments"]["cmd"] == "echo other"
            })
            .unwrap();
        assert_eq!(other.state["status"], "completed");
        assert_eq!(other.state["output"][0]["text"], "other");

        for (path, expected_data) in [
            ("/tmp/screen.png", "iVBORw0KGgo="),
            ("/tmp/dual.png", "DUALIMG="),
            ("/tmp/yield.png", "YIELDIMG="),
            ("/tmp/step1.png", "STEP1IMG="),
            ("/tmp/step2.png", "STEP2IMG="),
        ] {
            let view = tools
                .iter()
                .find(|t| {
                    t.tool == "view_image"
                        && t.state["arguments"]["path"] == path
                })
                .unwrap();
            assert_eq!(view.state["status"], "completed");
            assert_eq!(view.state["output"][0]["type"], "image");
            assert_eq!(view.state["output"][0]["mime_type"], "image/png");
            assert_eq!(view.state["output"][0]["data"], expected_data);
        }

        let web = tools.iter().find(|t| t.tool == "web_search").unwrap();
        assert_eq!(web.state["status"], "completed");
        let before_throw_view = tools
            .iter()
            .find(|t| {
                t.tool == "view_image"
                    && t.state["arguments"]["path"] == "/tmp/before-throw.png"
            })
            .unwrap();
        assert_eq!(before_throw_view.state["status"], "completed");

        for (call_id, expected_err) in [
            (
                "exec-web-throw#script_error",
                "TypeError: r.bad is not a function",
            ),
            (
                "exec-view-throw#script_error",
                "ReferenceError: bad is not defined",
            ),
        ] {
            let err = tools.iter().find(|t| t.call_id == call_id).unwrap();
            assert_eq!(err.tool, "exec");
            assert_eq!(err.state["status"], "error");
            assert!(err.state["error"].to_string().contains(expected_err));
        }
    }

    #[test]
    fn mcp_namespace_error_detection_agent_message_and_user_image() {
        let directory = tempfile::tempdir().unwrap();
        let sessions = directory.path().join("sessions");
        let id = "019e0000-0000-7000-8000-000000000012";
        let child_id = "019f0000-0000-7000-8000-000000000099";
        write(
            &sessions.join(format!("rollout-2026-01-15T00-00-00-{id}.jsonl")),
            &[
                meta(id, Value::Null),
                item(
                    "2026-01-15T00:00:01Z",
                    serde_json::json!({
                        "type": "message",
                        "role": "user",
                        "content": [
                            {"type": "input_text", "text": "Check this screenshot"},
                            {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
                        ]
                    }),
                ),
                // Direct MCP function_call with trailing `__` namespace.
                item(
                    "2026-01-15T00:00:02Z",
                    serde_json::json!({
                        "type": "function_call",
                        "name": "search_prs",
                        "namespace": "mcp__github__",
                        "call_id": "mcp-1",
                        "arguments": "{}"
                    }),
                ),
                item(
                    "2026-01-15T00:00:02.100Z",
                    serde_json::json!({
                        "type": "function_call_output",
                        "call_id": "mcp-1",
                        "output": "{\"isError\": true, \"error\": \"rate limited\"}"
                    }),
                ),
                // Non-zero exit code in function_call_output.
                item(
                    "2026-01-15T00:00:03Z",
                    serde_json::json!({
                        "type": "function_call",
                        "name": "exec_command",
                        "call_id": "sh-fail",
                        "arguments": "{\"cmd\": \"false\"}"
                    }),
                ),
                item(
                    "2026-01-15T00:00:03.100Z",
                    serde_json::json!({
                        "type": "function_call_output",
                        "call_id": "sh-fail",
                        "output": "Chunk ID: c1\nWall time: 0.1s\nProcess exited with code 2\nOutput:\nfailed"
                    }),
                ),
                // Zero exit code with "Error:" in stdout must stay completed.
                item(
                    "2026-01-15T00:00:03.500Z",
                    serde_json::json!({
                        "type": "function_call",
                        "name": "exec_command",
                        "call_id": "sh-ok",
                        "arguments": "{\"cmd\": \"echo Error: ok\"}"
                    }),
                ),
                item(
                    "2026-01-15T00:00:03.600Z",
                    serde_json::json!({
                        "type": "function_call_output",
                        "call_id": "sh-ok",
                        "output": "Chunk ID: c2\nWall time: 0.1s\nProcess exited with code 0\nOutput:\nError: ok"
                    }),
                ),
                // custom_tool_call_output with metadata.exit_code != 0.
                item(
                    "2026-01-15T00:00:04Z",
                    serde_json::json!({
                        "type": "custom_tool_call",
                        "name": "apply_patch",
                        "call_id": "patch-fail",
                        "input": "*** Begin Patch\n*** End Patch"
                    }),
                ),
                item(
                    "2026-01-15T00:00:04.100Z",
                    serde_json::json!({
                        "type": "custom_tool_call_output",
                        "call_id": "patch-fail",
                        "output": "{\"output\":\"context mismatch\",\"metadata\":{\"exit_code\":1}}"
                    }),
                ),
                // SubAgentActivity maps path -> thread_id; plain-text agent_message gets it,
                // encrypted-only agent_message is skipped, and distinct child final reply still merges.
                event(
                    "event_msg",
                    "2026-01-15T00:00:05Z",
                    serde_json::json!({"type": "item_completed", "item": {
                        "type": "SubAgentActivity",
                        "id": "sub-1",
                        "kind": "started",
                        "agent_thread_id": child_id,
                        "agent_path": "/root/worker"
                    }}),
                ),
                item(
                    "2026-01-15T00:00:05.500Z",
                    serde_json::json!({
                        "type": "agent_message",
                        "author": "/root/worker",
                        "content": [{"type": "input_text", "text": "Message Type: MESSAGE\nPayload:\nProgress update"}]
                    }),
                ),
                item(
                    "2026-01-15T00:00:05.600Z",
                    serde_json::json!({
                        "type": "agent_message",
                        "author": "/root/worker",
                        "content": [
                            {"type": "input_text", "text": "Message Type: MESSAGE\nPayload:\n"},
                            {"type": "encrypted_content", "encrypted_content": "opaque"}
                        ]
                    }),
                ),
                // Plan feedback with both text and an image preserves the image.
                said(
                    "2026-01-15T00:00:07Z",
                    "assistant",
                    "<proposed_plan>Step 1</proposed_plan>",
                ),
                item(
                    "2026-01-15T00:00:08Z",
                    serde_json::json!({
                        "type": "message",
                        "role": "user",
                        "content": [
                            {"type": "input_text", "text": "Adjust step 1"},
                            {"type": "input_image", "image_url": "data:image/png;base64,BBBB"}
                        ]
                    }),
                ),
            ],
        );
        write(
            &sessions
                .join(format!("rollout-2026-01-15T00-00-00-{child_id}.jsonl")),
            &[
                meta(
                    child_id,
                    serde_json::json!({"thread_source": "subagent", "parent_thread_id": id, "agent_nickname": "worker"}),
                ),
                item(
                    "2026-01-15T00:00:06Z",
                    serde_json::json!({
                        "type": "message",
                        "role": "assistant",
                        "phase": "final_answer",
                        "content": [{"type": "output_text", "text": "Child final answer"}]
                    }),
                ),
            ],
        );

        let mut provider = fixed(directory.path());
        let data = read(&mut provider, id);
        // User image preserved alongside text.
        assert_eq!(data.messages[0].role, "user");
        assert!(matches!(
            &data.messages[0].parts[1],
            crate::session::Part::Image(img)
                if img.mime_type.as_deref() == Some("image/png") && img.data == "AAAA"
        ));

        let tools: HashMap<&str, &crate::session::ToolPart> = data
            .messages
            .iter()
            .flat_map(|m| &m.parts)
            .filter_map(|p| match p {
                crate::session::Part::Tool(tool) => {
                    Some((tool.call_id.as_str(), tool.as_ref()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(tools["mcp-1"].tool, "github.search_prs");
        assert_eq!(tools["mcp-1"].state["status"], "error");
        assert_eq!(tools["sh-fail"].state["status"], "error");
        assert_eq!(tools["sh-ok"].state["status"], "completed");
        assert_eq!(tools["patch-fail"].state["status"], "error");

        let subagent_texts: Vec<(&str, Option<&str>, Option<&str>)> = data
            .messages
            .iter()
            .filter(|m| m.subagent_id.is_some())
            .filter_map(|m| {
                Some((
                    m.parts[0].content()?,
                    m.subagent_id.as_deref(),
                    m.nickname.as_deref(),
                ))
            })
            .collect();
        assert_eq!(
            subagent_texts,
            [
                ("Progress update", Some(child_id), Some("worker")),
                ("Child final answer", Some(child_id), Some("worker")),
            ]
        );
        let plan_feedback_image = data.messages.iter().any(|m| {
            m.role == "user"
                && m.parts.iter().any(|p| {
                    matches!(p, crate::session::Part::Image(img) if img.data == "BBBB")
                })
        });
        assert!(plan_feedback_image);
    }

    #[test]
    fn forked_session_skips_replayed_parent_title_when_it_has_own_prompt() {
        let directory = tempfile::tempdir().unwrap();
        let sessions = directory.path().join("sessions");
        let parent = "019e0000-0000-7000-8000-000000000020";
        let fork_with_prompt = "019f0000-0000-7000-8000-000000000021";
        let fork_replay_only = "019f0000-0000-7000-8000-000000000022";
        let fork_large = "019f0000-0000-7000-8000-000000000023";
        let fork_encrypted_nick = "019f0000-0000-7000-8000-000000000024";
        let fork_encrypted_dir = "019f0000-0000-7000-8000-000000000025";

        let parent_turn = event(
            "turn_context",
            "2026-01-15T00:00:01Z",
            serde_json::json!({"turn_id": "019e0000-0001-7000-8000-000000000001"}),
        );
        let child_turn = event(
            "turn_context",
            "2026-01-15T00:00:05Z",
            serde_json::json!({"turn_id": "019f0000-0001-7000-8000-000000000001"}),
        );

        let mut records = vec![
            meta(
                fork_with_prompt,
                serde_json::json!({
                    "forked_from_id": parent,
                    "subagent_history_start_ordinal": 25
                }),
            ),
            parent_turn.clone(),
            said("2026-01-15T00:00:02Z", "user", "Parent prompt"),
        ];
        for i in 0..24 {
            records.push(said(
                "2026-01-15T00:00:03Z",
                "assistant",
                &format!("Replayed line {i}"),
            ));
        }
        records.push(child_turn.clone());
        records.push(said("2026-01-15T00:00:06Z", "user", "Fork own prompt"));
        write(
            &sessions.join(format!(
                "rollout-2026-01-15T00-00-00-{fork_with_prompt}.jsonl"
            )),
            &records,
        );

        write(
            &sessions.join(format!(
                "rollout-2026-01-15T00-00-00-{fork_replay_only}.jsonl"
            )),
            &[
                meta(
                    fork_replay_only,
                    serde_json::json!({"forked_from_id": parent}),
                ),
                parent_turn.clone(),
                said("2026-01-15T00:00:02Z", "user", "Fallback parent prompt"),
            ],
        );

        // Large (> 256 KiB) forked rollout with own plain-text agent_message prompt.
        let mut large = vec![
            meta(fork_large, serde_json::json!({"forked_from_id": parent})),
            parent_turn.clone(),
            said(
                "2026-01-15T00:00:02Z",
                "user",
                "Parent prompt in large file",
            ),
        ];
        let padding = "x".repeat(8192);
        for _ in 0..40 {
            large.push(said("2026-01-15T00:00:03Z", "assistant", &padding));
        }
        large.push(child_turn.clone());
        large.push(item(
            "2026-01-15T00:00:06Z",
            serde_json::json!({
                "type": "agent_message",
                "author": "/root",
                "content": [{"type": "input_text", "text": "Message Type: NEW_TASK\nPayload:\nLarge fork own task"}]
            }),
        ));
        write(
            &sessions.join(format!(
                "rollout-2026-01-15T00-00-00-{fork_large}.jsonl"
            )),
            &large,
        );

        // Started forked subagent with encrypted-only task prefers agent_nickname over parent title.
        write(
            &sessions.join(format!(
                "rollout-2026-01-15T00-00-00-{fork_encrypted_nick}.jsonl"
            )),
            &[
                meta(
                    fork_encrypted_nick,
                    serde_json::json!({
                        "forked_from_id": parent,
                        "subagent_history_start_ordinal": 3,
                        "agent_nickname": "Scout"
                    }),
                ),
                parent_turn.clone(),
                said("2026-01-15T00:00:02Z", "user", "Parent secret title"),
                child_turn.clone(),
                item(
                    "2026-01-15T00:00:06Z",
                    serde_json::json!({
                        "type": "agent_message",
                        "author": "/root",
                        "encrypted_content": "opaque-ciphertext"
                    }),
                ),
            ],
        );

        // Started forked subagent without nickname falls back to cwd basename, not parent title.
        write(
            &sessions.join(format!(
                "rollout-2026-01-15T00-00-00-{fork_encrypted_dir}.jsonl"
            )),
            &[
                meta(
                    fork_encrypted_dir,
                    serde_json::json!({
                        "forked_from_id": parent,
                        "subagent_history_start_ordinal": 3,
                        "cwd": "/work/custom-repo"
                    }),
                ),
                parent_turn,
                said("2026-01-15T00:00:02Z", "user", "Parent secret title"),
                child_turn,
                item(
                    "2026-01-15T00:00:06Z",
                    serde_json::json!({
                        "type": "agent_message",
                        "author": "/root",
                        "encrypted_content": "opaque-ciphertext"
                    }),
                ),
            ],
        );

        let mut provider = fixed(directory.path());
        let s1 = provider
            .find(fork_with_prompt, &mut |_| Ok(()))
            .unwrap()
            .session
            .unwrap();
        assert_eq!(s1.title, "Fork own prompt");

        let s2 = provider
            .find(fork_replay_only, &mut |_| Ok(()))
            .unwrap()
            .session
            .unwrap();
        assert_eq!(s2.title, "Fallback parent prompt");

        let s3 = provider
            .find(fork_large, &mut |_| Ok(()))
            .unwrap()
            .session
            .unwrap();
        assert_eq!(s3.title, "Large fork own task");

        let s4 = provider
            .find(fork_encrypted_nick, &mut |_| Ok(()))
            .unwrap()
            .session
            .unwrap();
        assert_eq!(s4.title, "Scout");

        let s5 = provider
            .find(fork_encrypted_dir, &mut |_| Ok(()))
            .unwrap()
            .session
            .unwrap();
        assert_eq!(s5.title, "custom-repo");
    }

    #[test]
    fn tool_events_large_n_and_settle_exec_calls_reconcile_in_fifo_order() {
        let directory = tempfile::tempdir().unwrap();
        let sessions = directory.path().join("sessions");
        let id = "019e0000-0000-7000-8000-000000000099";
        let mut records = vec![
            meta(id, Value::Null),
            said("2026-01-15T00:00:01Z", "user", "run many tools"),
        ];
        let n = 1500usize;
        for i in 0..n {
            records.push(item(
                "2026-01-15T00:00:02Z",
                serde_json::json!({
                    "type": "function_call",
                    "name": "exec_command",
                    "call_id": format!("call-{i}"),
                    "arguments": serde_json::json!({"cmd": format!("echo {i}")}).to_string()
                }),
            ));
            records.push(item(
                "2026-01-15T00:00:02Z",
                serde_json::json!({
                    "type": "function_call_output",
                    "call_id": format!("call-{i}"),
                    "output": format!("out-{i}")
                }),
            ));
        }
        // Unsettled exec_command calls reconciled by exact cmd match in reverse order.
        for i in 0..50usize {
            records.push(item(
                "2026-01-15T00:00:03Z",
                serde_json::json!({
                    "type": "function_call",
                    "name": "exec_command",
                    "call_id": format!("late-{i}"),
                    "arguments": serde_json::json!({"cmd": format!("late-cmd-{i}")}).to_string()
                }),
            ));
        }
        for i in (0..50usize).rev() {
            records.push(event(
                "event_msg",
                "2026-01-15T00:00:04Z",
                serde_json::json!({
                    "type": "item_completed",
                    "item": {
                        "id": format!("item-late-{i}"),
                        "type": "CommandExecution",
                        "command": format!("late-cmd-{i}"),
                        "aggregated_output": format!("reconciled-{i}"),
                        "exit_code": 0,
                        "status": "completed"
                    }
                }),
            ));
        }
        // Multi-subcall custom exec settled by custom_tool_call_output.
        records.push(item(
            "2026-01-15T00:00:05Z",
            serde_json::json!({
                "type": "custom_tool_call",
                "name": "exec",
                "call_id": "exec-multi",
                "input": "await tools.exec_command({ cmd: 'a' }); await tools.exec_command({ cmd: 'b' });"
            }),
        ));
        records.push(item(
            "2026-01-15T00:00:06Z",
            serde_json::json!({
                "type": "custom_tool_call_output",
                "call_id": "exec-multi",
                "output": "done"
            }),
        ));

        write(
            &sessions.join(format!("rollout-2026-01-15T00-00-00-{id}.jsonl")),
            &records,
        );
        let mut provider = fixed(directory.path());
        let data = read(&mut provider, id);
        let tools: Vec<&crate::session::ToolPart> = data
            .messages
            .iter()
            .flat_map(|m| &m.parts)
            .filter_map(|p| match p {
                crate::session::Part::Tool(t) => Some(t.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(tools.len(), n + 50 + 2);
        assert!(
            tools
                .iter()
                .all(|t| t.state["status"].as_str() == Some("completed"))
        );
        assert_eq!(
            tools[n].state["output"][0]["text"].as_str(),
            Some("reconciled-0")
        );
        assert_eq!(
            tools[n + 49].state["output"][0]["text"].as_str(),
            Some("reconciled-49")
        );
    }

    #[test]
    fn children_resolve_index_reuses_lookup_for_ids_and_spawn_windows() {
        let directory = tempfile::tempdir().unwrap();
        let sessions = directory.path().join("sessions");
        let parent = "019e0000-0000-7000-8000-000000000001";
        let child_by_id = "019f0000-0000-7000-8000-000000000010";
        let child_by_spawn = "019bbef3-b898-7000-8000-000000000020";
        write(
            &sessions
                .join(format!("rollout-2026-01-15T00-00-00-{parent}.jsonl")),
            &[
                meta(parent, Value::Null),
                said(
                    "2026-01-15T00:00:01Z",
                    "user",
                    &format!("see {child_by_id}"),
                ),
                item(
                    "2026-01-15T00:00:02.100Z",
                    serde_json::json!({
                        "type": "function_call", "name": "spawn_agent",
                        "arguments": "{}", "call_id": "s1"
                    }),
                ),
                item(
                    "2026-01-15T00:00:02.300Z",
                    serde_json::json!({
                        "type": "function_call_output", "call_id": "s1",
                        "output": "{}"
                    }),
                ),
            ],
        );
        for (cid, reply) in
            [(child_by_id, "id reply"), (child_by_spawn, "spawn reply")]
        {
            write(
                &sessions
                    .join(format!("rollout-2026-01-15T00-00-00-{cid}.jsonl")),
                &[
                    meta(
                        cid,
                        serde_json::json!({"thread_source": "subagent", "parent_thread_id": parent}),
                    ),
                    said("2026-01-15T00:00:03Z", "assistant", reply),
                ],
            );
        }
        // Populate many unrelated rollouts to exercise indexed lookup.
        for i in 0..200u32 {
            let other = format!("01900000-0000-7000-8000-{i:012x}");
            write(
                &sessions
                    .join(format!("rollout-2026-01-15T00-00-00-{other}.jsonl")),
                &[
                    meta(&other, Value::Null),
                    said("2026-01-15T00:00:01Z", "user", "noise"),
                ],
            );
        }
        let mut provider = fixed(directory.path());
        let discovery =
            provider.discover(Window::All, &mut |_| Ok(())).unwrap();
        let parent_session = discovery
            .sessions
            .iter()
            .find(|s| s.id == parent)
            .unwrap()
            .clone();
        let data = provider
            .read(&parent_session, false, &mut |_| Ok(()))
            .unwrap();
        assert!(provider.rollout_index.get().is_some());
        let texts: Vec<_> = data
            .messages
            .iter()
            .filter_map(|m| m.parts[0].content())
            .collect();
        assert!(texts.contains(&"id reply"));
        assert!(texts.contains(&"spawn reply"));
    }

    #[test]
    fn read_usages_bulk_matches_full_read_with_subagents_and_fork() {
        let directory = tempfile::tempdir().unwrap();
        let sessions = directory.path().join("sessions");
        let parent = "019e0000-0000-7000-8000-000000000001";
        let child = "019f0000-0000-7000-8000-000000000010";
        let token_event = |input: i64, cached: i64, output: i64| {
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2026-01-15T00:00:02Z",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": input,
                            "cached_input_tokens": cached,
                            "output_tokens": output,
                            "total_tokens": input + output
                        }
                    }
                }
            })
        };
        write(
            &sessions
                .join(format!("rollout-2026-01-15T00-00-00-{parent}.jsonl")),
            &[
                meta(parent, serde_json::json!({"model": "gpt-5-codex"})),
                said(
                    "2026-01-15T00:00:01Z",
                    "user",
                    &format!("delegate {child}"),
                ),
                token_event(500, 120, 80),
                said("2026-01-15T00:00:03Z", "assistant", "Done"),
            ],
        );
        write(
            &sessions
                .join(format!("rollout-2026-01-15T00-00-00-{child}.jsonl")),
            &[
                meta(
                    child,
                    serde_json::json!({
                        "thread_source": "subagent",
                        "parent_thread_id": parent,
                        "model": "gpt-5-codex"
                    }),
                ),
                token_event(200, 40, 30),
                said("2026-01-15T00:00:03Z", "assistant", "Sub done"),
            ],
        );
        let mut provider = fixed(directory.path());
        let found = provider.discover(Window::All, &mut |_| Ok(())).unwrap();
        let refs: Vec<&Session> = found.sessions.iter().collect();
        let bulk = provider
            .read_usages_bulk(&refs, false, &mut |_| Ok(()))
            .unwrap();
        for (session, bulk_res) in found.sessions.iter().zip(bulk) {
            let full = provider.read(session, false, &mut |_| Ok(())).unwrap();
            let expected =
                crate::session::usage::SessionUsage::from_session_data(
                    &full,
                    &session.model,
                );
            let actual = bulk_res.unwrap();
            assert_eq!(
                actual.totals.input_tokens,
                expected.totals.input_tokens
            );
            assert_eq!(
                actual.totals.output_tokens,
                expected.totals.output_tokens
            );
            assert_eq!(
                actual.totals.cache_read_tokens,
                expected.totals.cache_read_tokens
            );
            assert_eq!(
                actual.totals.total_tokens,
                expected.totals.total_tokens
            );
            assert_eq!(
                actual.by_model.keys().collect::<Vec<_>>(),
                expected.by_model.keys().collect::<Vec<_>>()
            );
        }
    }
}
