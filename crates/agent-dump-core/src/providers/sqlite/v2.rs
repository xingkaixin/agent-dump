use crate::compat::value::{
    add_integer, float, integer, integer_number, json_object, string, text,
};
use crate::providers::contract::{MessageUsageSample, build_session_usage};
use crate::providers::serde_stream::{KeySeed, OptStrSeed, ignore_other};
use crate::providers::sqlite::Facts;
use crate::providers::sqlite::connection::{
    ConnectionMeta, ContentHash, Hasher64, has_column, has_leading_index,
    has_table, table_columns,
};
use crate::session::usage::{SessionUsage, UsageTotals};
use crate::session::{
    ImagePart, Message, Part, Session, SessionData, Stats, TextPart, ToolPart,
};
use rusqlite::{Connection, ToSql, types::ValueRef};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPartLookup {
    Missing,
    BySessionId,
    ByMessageId,
    Scan,
}

impl SessionPartLookup {
    pub fn detect(connection: &Connection) -> crate::Result<Self> {
        if !has_table(connection, "session_part")? {
            return Ok(Self::Missing);
        }
        if has_leading_index(connection, "session_part", "session_id")? {
            return Ok(Self::BySessionId);
        }
        if has_leading_index(connection, "session_part", "message_id")? {
            return Ok(Self::ByMessageId);
        }
        Ok(Self::Scan)
    }

    pub fn detect_cached(
        connection: &Connection,
        meta: &mut ConnectionMeta,
    ) -> crate::Result<Self> {
        if !meta.has_table(connection, "session_part")? {
            return Ok(Self::Missing);
        }
        if meta.has_leading_index(connection, "session_part", "session_id")? {
            return Ok(Self::BySessionId);
        }
        if meta.has_leading_index(connection, "session_part", "message_id")? {
            return Ok(Self::ByMessageId);
        }
        Ok(Self::Scan)
    }
}

struct SessionPartRow {
    kind: Option<String>,
    call_id: Option<String>,
    time_created: Option<i64>,
    data: Value,
}

fn collect_session_part_row(
    r: &rusqlite::Row<'_>,
    parts: &mut HashMap<String, Vec<SessionPartRow>>,
) -> crate::Result<()> {
    let message_id = match r.get_ref(0)? {
        ValueRef::Text(b) => std::str::from_utf8(b)?.to_owned(),
        other => string(&value_from_ref(other)?),
    };
    let kind = match r.get_ref(1)? {
        ValueRef::Text(b) => {
            let s = std::str::from_utf8(b)?;
            (!s.is_empty()).then(|| s.to_owned())
        }
        _ => None,
    };
    let call_id = match r.get_ref(2)? {
        ValueRef::Text(b) => {
            let s = std::str::from_utf8(b)?;
            (!s.is_empty()).then(|| s.to_owned())
        }
        _ => None,
    };
    let time_created = match r.get_ref(3)? {
        ValueRef::Null => None,
        ValueRef::Integer(v) => Some(v),
        other => Some(integer(&value_from_ref(other)?)),
    };
    let data = json_from_ref(r.get_ref(4)?).map_err(|error| {
        crate::providers::error::ProviderError::invalid(format!(
            "Invalid OpenCode V2 part {message_id}: {error}"
        ))
    })?;
    parts.entry(message_id).or_default().push(SessionPartRow {
        kind,
        call_id,
        time_created,
        data,
    });
    Ok(())
}

fn load_session_parts_by_session(
    connection: &Connection,
    session_id: &str,
) -> crate::Result<HashMap<String, Vec<SessionPartRow>>> {
    let mut stmt = connection.prepare(
        "SELECT message_id, type, call_id, time_created, data \
         FROM session_part \
         WHERE session_id = ? \
         ORDER BY message_id ASC, ordinal ASC, rowid ASC",
    )?;
    let mut rows = stmt.query([session_id])?;
    let mut parts: HashMap<String, Vec<SessionPartRow>> = HashMap::new();
    while let Some(r) = rows.next()? {
        collect_session_part_row(r, &mut parts)?;
    }
    Ok(parts)
}

fn load_session_parts_by_messages(
    connection: &Connection,
    session_id: &str,
    message_ids: &[String],
) -> crate::Result<HashMap<String, Vec<SessionPartRow>>> {
    let mut parts: HashMap<String, Vec<SessionPartRow>> = HashMap::new();
    if message_ids.is_empty() {
        return Ok(parts);
    }
    let mut unique: Vec<&str> =
        message_ids.iter().map(String::as_str).collect();
    unique.sort_unstable();
    unique.dedup();
    // Heterogeneous OpenCode V2 DBs can index session_part only by
    // (message_id, ordinal); chunked IN probes avoid an O(S*P) full scan.
    for chunk in unique.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let mut params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        params.push(&session_id);
        let mut stmt = connection.prepare(&format!(
            "SELECT message_id, type, call_id, time_created, data \
             FROM session_part \
             WHERE message_id IN ({ph}) AND session_id = ? \
             ORDER BY message_id ASC, ordinal ASC, rowid ASC"
        ))?;
        let mut rows = stmt.query(params.as_slice())?;
        while let Some(r) = rows.next()? {
            collect_session_part_row(r, &mut parts)?;
        }
    }
    Ok(parts)
}

struct JsonNumU64Seed;
impl<'de> serde::de::DeserializeSeed<'de> for JsonNumU64Seed {
    type Value = u64;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<u64, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = u64;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_u64<E>(self, v: u64) -> Result<u64, E> {
                Ok(v)
            }
            fn visit_i64<E>(self, v: i64) -> Result<u64, E> {
                Ok(u64::try_from(v).unwrap_or(0))
            }
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "Matches usage::number_to_u64 rounding for positive finite floats"
            )]
            fn visit_f64<E>(self, v: f64) -> Result<u64, E> {
                Ok(if v.is_finite() && v > 0.0 {
                    v.round() as u64
                } else {
                    0
                })
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<u64, A::Error> {
                let mut raw: Option<String> = None;
                let mut entries = 0usize;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    entries += 1;
                    if entries == 1 && key == "$serde_json::private::Number" {
                        raw = Some(map.next_value_seed(KeySeed)?.into_owned());
                    } else {
                        raw = None;
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                if entries == 1
                    && let Some(raw) = raw
                {
                    if let Ok(u) = raw.parse::<u64>() {
                        return Ok(u);
                    }
                    if let Ok(i) = raw.parse::<i64>() {
                        return Ok(u64::try_from(i).unwrap_or(0));
                    }
                    #[allow(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "Matches usage::number_to_u64 rounding for positive finite floats"
                    )]
                    if let Ok(f) = raw.parse::<f64>()
                        && f.is_finite()
                        && f > 0.0
                    {
                        return Ok(f.round() as u64);
                    }
                }
                Ok(0)
            }
            fn visit_bool<E>(self, _: bool) -> Result<u64, E> {
                Ok(0)
            }
            fn visit_str<E>(self, _: &str) -> Result<u64, E> {
                Ok(0)
            }
            fn visit_unit<E>(self) -> Result<u64, E> {
                Ok(0)
            }
            fn visit_none<E>(self) -> Result<u64, E> {
                Ok(0)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<u64, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(0)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct JsonFloatSeed;
impl<'de> serde::de::DeserializeSeed<'de> for JsonFloatSeed {
    type Value = f64;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<f64, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = f64;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            #[allow(
                clippy::cast_precision_loss,
                reason = "Matches compat::value::float conversion"
            )]
            fn visit_i64<E>(self, v: i64) -> Result<f64, E> {
                Ok(v as f64)
            }
            #[allow(
                clippy::cast_precision_loss,
                reason = "Matches compat::value::float conversion"
            )]
            fn visit_u64<E>(self, v: u64) -> Result<f64, E> {
                Ok(v as f64)
            }
            fn visit_f64<E>(self, v: f64) -> Result<f64, E> {
                Ok(if v.is_finite() { v } else { 0.0 })
            }
            fn visit_str<E>(self, s: &str) -> Result<f64, E> {
                Ok(s.trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .unwrap_or(0.0))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<f64, A::Error> {
                let mut raw: Option<String> = None;
                let mut entries = 0usize;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    entries += 1;
                    if entries == 1 && key == "$serde_json::private::Number" {
                        raw = Some(map.next_value_seed(KeySeed)?.into_owned());
                    } else {
                        raw = None;
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                if entries == 1
                    && let Some(raw) = raw
                {
                    return Ok(raw
                        .parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .unwrap_or(0.0));
                }
                Ok(0.0)
            }
            fn visit_bool<E>(self, _: bool) -> Result<f64, E> {
                Ok(0.0)
            }
            fn visit_unit<E>(self) -> Result<f64, E> {
                Ok(0.0)
            }
            fn visit_none<E>(self) -> Result<f64, E> {
                Ok(0.0)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<f64, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(0.0)
            }
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct ExtractedTokens {
    input: u64,
    output: u64,
    reasoning: u64,
    total: u64,
    cache_read: u64,
    cache_write: u64,
    has_input_tokens_key: bool,
}

struct UsageTokensSeed;
impl<'de> serde::de::DeserializeSeed<'de> for UsageTokensSeed {
    type Value = ExtractedTokens;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<ExtractedTokens, D::Error> {
        struct CachePairSeed;
        impl<'de> serde::de::DeserializeSeed<'de> for CachePairSeed {
            type Value = (u64, u64);
            fn deserialize<D: serde::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<(u64, u64), D::Error> {
                struct V;
                impl<'de> serde::de::Visitor<'de> for V {
                    type Value = (u64, u64);
                    fn expecting(
                        &self,
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: serde::de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<(u64, u64), A::Error> {
                        let mut read = 0_u64;
                        let mut write = 0_u64;
                        while let Some(k) = map.next_key_seed(KeySeed)? {
                            match k.as_ref() {
                                "read" => {
                                    read =
                                        map.next_value_seed(JsonNumU64Seed)?;
                                }
                                "write" => {
                                    write =
                                        map.next_value_seed(JsonNumU64Seed)?;
                                }
                                _ => {
                                    map.next_value::<serde::de::IgnoredAny>()?;
                                }
                            }
                        }
                        Ok((read, write))
                    }
                    ignore_other!((0, 0), int, bool, str, seq);
                }
                deserializer.deserialize_any(V)
            }
        }

        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = ExtractedTokens;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<ExtractedTokens, A::Error> {
                let mut out = ExtractedTokens::default();
                let mut cache_obj: Option<(u64, u64)> = None;
                let mut flat_cr_1: Option<u64> = None;
                let mut flat_cr_2: Option<u64> = None;
                let mut flat_cr_3: Option<u64> = None;
                let mut flat_cr_4: Option<u64> = None;
                let mut flat_cw_1: Option<u64> = None;
                let mut flat_cw_2: Option<u64> = None;
                let mut flat_cw_3: Option<u64> = None;
                let mut flat_cw_4: Option<u64> = None;
                let mut output_tokens_key: Option<u64> = None;
                let mut output_key: Option<u64> = None;
                let mut input_tokens_key: Option<u64> = None;
                let mut input_key: Option<u64> = None;

                while let Some(k) = map.next_key_seed(KeySeed)? {
                    match k.as_ref() {
                        "input_tokens" => {
                            out.has_input_tokens_key = true;
                            input_tokens_key =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        "input" => {
                            input_key =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        "output_tokens" => {
                            output_tokens_key =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        "output" => {
                            output_key =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        "reasoning" => {
                            out.reasoning =
                                map.next_value_seed(JsonNumU64Seed)?;
                        }
                        "total" => {
                            out.total = map.next_value_seed(JsonNumU64Seed)?;
                        }
                        "cache" => {
                            cache_obj =
                                Some(map.next_value_seed(CachePairSeed)?);
                        }
                        "cache_read_input_tokens" => {
                            flat_cr_1 =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        "cached_input_tokens" => {
                            flat_cr_2 =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        "cache_read_tokens" => {
                            flat_cr_3 =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        "cacheRead" => {
                            flat_cr_4 =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        "cache_creation_input_tokens" => {
                            flat_cw_1 =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        "cache_write_input_tokens" => {
                            flat_cw_2 =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        "cache_write_tokens" => {
                            flat_cw_3 =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        "cacheWrite" => {
                            flat_cw_4 =
                                Some(map.next_value_seed(JsonNumU64Seed)?);
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                out.cache_read = cache_obj
                    .map(|(r, _)| r)
                    .or(flat_cr_1)
                    .or(flat_cr_2)
                    .or(flat_cr_3)
                    .or(flat_cr_4)
                    .unwrap_or(0);
                out.cache_write = cache_obj
                    .map(|(_, w)| w)
                    .or(flat_cw_1)
                    .or(flat_cw_2)
                    .or(flat_cw_3)
                    .or(flat_cw_4)
                    .unwrap_or(0);
                out.input = if let Some(raw) = input_tokens_key {
                    raw.saturating_add(out.cache_read)
                        .saturating_add(out.cache_write)
                } else {
                    input_key.unwrap_or(0)
                };
                out.output = output_tokens_key.or(output_key).unwrap_or(0);
                Ok(out)
            }
            ignore_other!(ExtractedTokens::default(), int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct V2ModelIdSeed;
impl<'de> serde::de::DeserializeSeed<'de> for V2ModelIdSeed {
    type Value = Option<String>;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Option<String>, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<String>;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Option<String>, A::Error> {
                let mut id = None;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    if key.as_ref() == "id" {
                        id = map
                            .next_value_seed(OptStrSeed)?
                            .map(std::borrow::Cow::into_owned);
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(id)
            }
            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Clone, Copy)]
enum ContentShape {
    Missing,
    Null,
    Array,
    Other,
}

struct ContentShapeSeed;
impl<'de> serde::de::DeserializeSeed<'de> for ContentShapeSeed {
    type Value = ContentShape;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<ContentShape, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = ContentShape;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E>(self) -> Result<ContentShape, E> {
                Ok(ContentShape::Null)
            }
            fn visit_none<E>(self) -> Result<ContentShape, E> {
                Ok(ContentShape::Null)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<ContentShape, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(ContentShape::Array)
            }
            fn visit_bool<E>(self, _: bool) -> Result<ContentShape, E> {
                Ok(ContentShape::Other)
            }
            fn visit_i64<E>(self, _: i64) -> Result<ContentShape, E> {
                Ok(ContentShape::Other)
            }
            fn visit_u64<E>(self, _: u64) -> Result<ContentShape, E> {
                Ok(ContentShape::Other)
            }
            fn visit_f64<E>(self, _: f64) -> Result<ContentShape, E> {
                Ok(ContentShape::Other)
            }
            fn visit_str<E>(self, _: &str) -> Result<ContentShape, E> {
                Ok(ContentShape::Other)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<ContentShape, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>(
                    )?
                    .is_some()
                {}
                Ok(ContentShape::Other)
            }
        }
        deserializer.deserialize_any(V)
    }
}

enum V2MessageUsageOutcome {
    Sample(Option<MessageUsageSample>),
    InvalidContent,
    Fallback,
}

fn extract_v2_message_usage(
    kind: &str,
    bytes: &[u8],
    has_session_part_table: bool,
) -> Result<V2MessageUsageOutcome, String> {
    struct Visitor<'a> {
        kind: &'a str,
    }
    struct Parsed {
        model: Option<String>,
        tokens: ExtractedTokens,
        cost: f64,
        content_shape: ContentShape,
        need_fallback: bool,
    }
    impl<'de> serde::de::Visitor<'de> for Visitor<'_> {
        type Value = Parsed;
        fn expecting(
            &self,
            f: &mut std::fmt::Formatter<'_>,
        ) -> std::fmt::Result {
            f.write_str("an OpenCode V2 message JSON object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Parsed, A::Error> {
            let mut out = Parsed {
                model: None,
                tokens: ExtractedTokens::default(),
                cost: 0.0,
                content_shape: ContentShape::Missing,
                need_fallback: false,
            };
            while let Some(key) = map.next_key_seed(KeySeed)? {
                match key.as_ref() {
                    "model" => {
                        out.model = map.next_value_seed(V2ModelIdSeed)?;
                    }
                    "tokens" => {
                        out.tokens = map.next_value_seed(UsageTokensSeed)?;
                    }
                    "cost" => {
                        out.cost = map.next_value_seed(JsonFloatSeed)?;
                    }
                    "content" if self.kind == "assistant" => {
                        out.content_shape =
                            map.next_value_seed(ContentShapeSeed)?;
                    }
                    "metadata" if self.kind == "system" => {
                        map.next_value::<serde::de::IgnoredAny>()?;
                        out.need_fallback = true;
                    }
                    _ => {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
            }
            Ok(out)
        }
    }

    let text_str = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let trimmed = text_str.trim_start_matches([' ', '\t', '\n', '\r']);
    if !trimmed.starts_with('{') {
        return Err("message data must be an object".into());
    }
    let mut de = serde_json::Deserializer::from_str(trimmed);
    let parsed =
        match serde::Deserializer::deserialize_map(&mut de, Visitor { kind }) {
            Ok(p) if de.end().is_ok() => p,
            _ => {
                let val = crate::compat::json::from_slice(bytes)
                    .map_err(|e| e.to_string())?;
                if !val.is_object() {
                    return Err("message data must be an object".into());
                }
                return Ok(V2MessageUsageOutcome::Fallback);
            }
        };
    if parsed.need_fallback {
        return Ok(V2MessageUsageOutcome::Fallback);
    }
    if kind == "idle" {
        return Ok(V2MessageUsageOutcome::Sample(None));
    }
    if kind == "assistant" {
        let invalid = match parsed.content_shape {
            ContentShape::Other => true,
            ContentShape::Missing | ContentShape::Null => {
                !has_session_part_table
            }
            ContentShape::Array => false,
        };
        if invalid {
            return Ok(V2MessageUsageOutcome::InvalidContent);
        }
    }
    let output = parsed.tokens.output.saturating_add(parsed.tokens.reasoning);
    let total = if parsed.tokens.total > 0 {
        parsed.tokens.total
    } else {
        parsed.tokens.input.saturating_add(output)
    };
    let has_usage = parsed.tokens.input > 0
        || output > 0
        || parsed.tokens.cache_read > 0
        || parsed.tokens.cache_write > 0
        || parsed.cost > 0.0;
    if !has_usage && parsed.tokens.total > 0 {
        return Ok(V2MessageUsageOutcome::Fallback);
    }
    if !has_usage {
        return Ok(V2MessageUsageOutcome::Sample(None));
    }
    Ok(V2MessageUsageOutcome::Sample(Some(MessageUsageSample {
        model: parsed.model,
        input_tokens: parsed.tokens.input,
        output_tokens: output,
        cache_read_tokens: parsed.tokens.cache_read,
        cache_write_tokens: parsed.tokens.cache_write,
        total_tokens: total,
        cost_usd: (parsed.cost.is_finite() && parsed.cost >= 0.0)
            .then_some(parsed.cost),
    })))
}

struct V2SessionUsageHeader {
    totals: UsageTotals,
}

enum V2SessionBulkState {
    Samples(Vec<MessageUsageSample>),
    Fallback,
    Error(String),
}

fn load_v2_usage_headers(
    connection: &Connection,
    unique_ids: &[&str],
) -> crate::Result<HashMap<String, V2SessionUsageHeader>> {
    let cols_set = table_columns(connection, "session_v2")?;
    let has_cost = cols_set.contains("cost");
    let has_tok_in = cols_set.contains("tokens_input");
    let has_tok_out = cols_set.contains("tokens_output");
    let has_tok_reas = cols_set.contains("tokens_reasoning");
    let has_tok_cr = cols_set.contains("tokens_cache_read");
    let has_tok_cw = cols_set.contains("tokens_cache_write");

    let mut headers: HashMap<String, V2SessionUsageHeader> = HashMap::new();
    let cols = format!(
        "id, {}, {}, {}, {}, {}, {}",
        if has_cost { "cost" } else { "NULL" },
        if has_tok_in { "tokens_input" } else { "NULL" },
        if has_tok_out { "tokens_output" } else { "NULL" },
        if has_tok_reas {
            "tokens_reasoning"
        } else {
            "NULL"
        },
        if has_tok_cr {
            "tokens_cache_read"
        } else {
            "NULL"
        },
        if has_tok_cw {
            "tokens_cache_write"
        } else {
            "NULL"
        },
    );
    for chunk in unique_ids.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let mut stmt = connection.prepare(&format!(
            "SELECT {cols} FROM session_v2 WHERE id IN ({ph})"
        ))?;
        let mut qrows = stmt.query(params.as_slice())?;
        while let Some(r) = qrows.next()? {
            let sid = match r.get_ref(0)? {
                ValueRef::Text(b) => std::str::from_utf8(b)?.to_owned(),
                other => string(&value_from_ref(other)?),
            };
            let cost_val = value_from_ref(r.get_ref(1)?)?;
            let in_val = value_from_ref(r.get_ref(2)?)?;
            let out_val = value_from_ref(r.get_ref(3)?)?;
            let reas_val = value_from_ref(r.get_ref(4)?)?;
            let cr_val = value_from_ref(r.get_ref(5)?)?;
            let cw_val = value_from_ref(r.get_ref(6)?)?;

            let mut input_num = integer_number(&in_val);
            add_integer(&mut input_num, &cr_val);
            add_integer(&mut input_num, &cw_val);
            let mut output_num = integer_number(&out_val);
            add_integer(&mut output_num, &reas_val);
            let mut total_num = input_num.clone();
            add_integer(&mut total_num, &output_num.clone().into());

            let input_tokens = input_num.as_u64().unwrap_or(0);
            let output_tokens = output_num.as_u64().unwrap_or(0);
            let explicit_total = total_num.as_u64().unwrap_or(0);
            let total_tokens = if explicit_total > 0 {
                explicit_total
            } else {
                input_tokens.saturating_add(output_tokens)
            };
            let cache_read_tokens =
                u64::try_from(integer(&cr_val)).unwrap_or(0);
            let cache_write_tokens =
                u64::try_from(integer(&cw_val)).unwrap_or(0);
            let recorded_cost_usd =
                cost_val.as_f64().filter(|c| c.is_finite() && *c >= 0.0);

            headers.insert(
                sid,
                V2SessionUsageHeader {
                    totals: UsageTotals {
                        messages: 0,
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                        cache_write_tokens,
                        total_tokens,
                        recorded_cost_usd,
                    },
                },
            );
        }
    }
    Ok(headers)
}

fn load_v2_usage_states(
    connection: &Connection,
    existing_ids: &[&str],
    has_session_part: bool,
) -> crate::Result<HashMap<String, V2SessionBulkState>> {
    let mut states: HashMap<String, V2SessionBulkState> = HashMap::new();
    for chunk in existing_ids.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let mut stmt = connection.prepare(&format!(
            "SELECT id, session_id, type, data FROM session_message \
             WHERE session_id IN ({ph}) ORDER BY session_id, seq ASC"
        ))?;
        let mut qrows = stmt.query(params.as_slice())?;
        while let Some(r) = qrows.next()? {
            let sid = match r.get_ref(1)? {
                ValueRef::Text(b) => {
                    std::borrow::Cow::Borrowed(std::str::from_utf8(b)?)
                }
                other => {
                    std::borrow::Cow::Owned(string(&value_from_ref(other)?))
                }
            };
            if matches!(
                states.get(sid.as_ref()),
                Some(
                    V2SessionBulkState::Fallback | V2SessionBulkState::Error(_)
                )
            ) {
                continue;
            }
            let kind = match r.get_ref(2)? {
                ValueRef::Text(b) => std::str::from_utf8(b).unwrap_or(""),
                _ => "",
            };
            let outcome = match r.get_ref(3)? {
                ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                    extract_v2_message_usage(kind, bytes, has_session_part)
                }
                other => {
                    let val = value_from_ref(other)?;
                    Err(format!(
                        "the JSON object must be str, bytes or bytearray, not {}",
                        crate::compat::value::type_name(&val)
                    ))
                }
            };
            match outcome {
                Ok(V2MessageUsageOutcome::Sample(Some(sample))) => {
                    match states.get_mut(sid.as_ref()) {
                        Some(V2SessionBulkState::Samples(list)) => {
                            list.push(sample);
                        }
                        None => {
                            states.insert(
                                sid.into_owned(),
                                V2SessionBulkState::Samples(vec![sample]),
                            );
                        }
                        _ => {}
                    }
                }
                Ok(V2MessageUsageOutcome::Sample(None)) => {}
                Ok(V2MessageUsageOutcome::InvalidContent) => {
                    let mid = string(&value_from_ref(r.get_ref(0)?)?);
                    states.insert(
                        sid.into_owned(),
                        V2SessionBulkState::Error(format!(
                            "Invalid OpenCode V2 message {mid}: content must be an array"
                        )),
                    );
                }
                Ok(V2MessageUsageOutcome::Fallback) => {
                    states
                        .insert(sid.into_owned(), V2SessionBulkState::Fallback);
                }
                Err(err) => {
                    let mid = string(&value_from_ref(r.get_ref(0)?)?);
                    states.insert(
                        sid.into_owned(),
                        V2SessionBulkState::Error(format!(
                            "Invalid OpenCode V2 message {mid}: {err}"
                        )),
                    );
                }
            }
        }
    }
    Ok(states)
}

pub fn read_usages_bulk(
    connection: &Connection,
    sessions: &[&Session],
) -> crate::Result<Vec<crate::Result<SessionUsage>>> {
    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    if !crate::providers::sqlite::connection::has_table(
        connection,
        "session_message",
    )? {
        return Ok(sessions
            .iter()
            .map(|_| Err("no such table: session_message".into()))
            .collect());
    }
    let has_session_part = crate::providers::sqlite::connection::has_table(
        connection,
        "session_part",
    )?;
    let mut unique_ids: Vec<&str> =
        sessions.iter().map(|s| s.id.as_str()).collect();
    unique_ids.sort_unstable();
    unique_ids.dedup();

    let mut by_id: HashMap<String, crate::Result<SessionUsage>> =
        HashMap::with_capacity(unique_ids.len());
    let mut session_meta: HashMap<&str, &Session> =
        HashMap::with_capacity(unique_ids.len());
    for session in sessions {
        session_meta.entry(session.id.as_str()).or_insert(session);
    }

    for chunk in unique_ids.chunks(500) {
        let headers = load_v2_usage_headers(connection, chunk)?;
        let existing_ids: Vec<&str> =
            headers.keys().map(String::as_str).collect();
        let mut states =
            load_v2_usage_states(connection, &existing_ids, has_session_part)?;
        for &sid in chunk {
            let Some(&session) = session_meta.get(sid) else {
                continue;
            };
            let Some(header) = headers.get(sid) else {
                by_id.insert(
                    sid.to_owned(),
                    Err(format!(
                        "OpenCode V2 session source is missing: {sid}"
                    )
                    .into()),
                );
                continue;
            };
            let state = states.remove(sid);
            let need_fallback = session.message_count.is_none()
                || matches!(state, Some(V2SessionBulkState::Fallback));
            if need_fallback {
                let row = crate::providers::sqlite::connection::rows(
                    connection,
                    "SELECT * FROM session_v2 WHERE id = ?",
                    &[&sid],
                )?
                .into_iter()
                .next();
                let res = match row {
                    Some(row) => read(connection, session, &row).map(|data| {
                        SessionUsage::from_session_data(&data, &session.model)
                    }),
                    None => Err(format!(
                        "OpenCode V2 session source is missing: {sid}"
                    )
                    .into()),
                };
                by_id.insert(sid.to_owned(), res);
                continue;
            }
            if let Some(V2SessionBulkState::Error(err)) = state {
                by_id.insert(
                    sid.to_owned(),
                    Err(crate::providers::error::ProviderError::invalid(err)
                        .into()),
                );
                continue;
            }
            let mut totals = header.totals.clone();
            totals.messages = session.message_count.unwrap_or(0);
            let samples = match state {
                Some(V2SessionBulkState::Samples(list)) => list,
                _ => Vec::new(),
            };
            by_id.insert(
                sid.to_owned(),
                Ok(build_session_usage(totals, &samples, &session.model)),
            );
        }
    }

    let mut out = Vec::with_capacity(sessions.len());
    for session in sessions {
        let res = match by_id.get(&session.id) {
            Some(Ok(usage)) => Ok(usage.clone()),
            Some(Err(err)) => Err(err.to_string().into()),
            None => Err(format!(
                "OpenCode V2 session source is missing: {}",
                session.id
            )
            .into()),
        };
        out.push(res);
    }
    Ok(out)
}

pub fn read(
    connection: &Connection,
    session: &Session,
    row: &Value,
) -> crate::Result<SessionData> {
    let lookup = SessionPartLookup::detect(connection)?;
    read_with_lookup(connection, session, row, lookup)
}

enum RawCellData {
    Text(Vec<u8>),
    Blob(Vec<u8>),
    Other(Value),
}

impl RawCellData {
    fn from_ref(value: ValueRef<'_>) -> crate::Result<Self> {
        Ok(match value {
            ValueRef::Text(bytes) => Self::Text(bytes.to_vec()),
            ValueRef::Blob(bytes) => Self::Blob(bytes.to_vec()),
            other => Self::Other(value_from_ref(other)?),
        })
    }

    fn into_json(self) -> crate::Result<Value> {
        match self {
            Self::Text(bytes) => crate::compat::json::from_slice(&bytes),
            Self::Blob(bytes) => crate::compat::json::from_bytes(&bytes),
            Self::Other(val) => {
                Err(crate::providers::error::ProviderError::Cause {
                    kind: "TypeError",
                    message: format!(
                        "the JSON object must be str, bytes or bytearray, not {}",
                        crate::compat::value::type_name(&val)
                    ),
                }
                .into())
            }
        }
    }
}

struct RawV2MessageRow {
    id_str: String,
    kind_val: Value,
    seq_val: Value,
    time_val: Value,
    data: RawCellData,
}

pub fn read_with_lookup(
    connection: &Connection,
    session: &Session,
    row: &Value,
    lookup: SessionPartLookup,
) -> crate::Result<SessionData> {
    let mut messages = Vec::new();
    match lookup {
        SessionPartLookup::ByMessageId => {
            let mut stmt = connection.prepare(
                "SELECT id, type, seq, time_created, data \
                 FROM session_message \
                 WHERE session_id = ? ORDER BY seq ASC",
            )?;
            let mut rows = stmt.query([&session.id])?;
            let mut raw_rows = Vec::new();
            let mut message_ids = Vec::new();
            while let Some(r) = rows.next()? {
                let id_val = value_from_ref(r.get_ref(0)?)?;
                let id_str = string(&id_val);
                let kind_val = value_from_ref(r.get_ref(1)?)?;
                let seq_val = value_from_ref(r.get_ref(2)?)?;
                let time_val = value_from_ref(r.get_ref(3)?)?;
                let data = RawCellData::from_ref(r.get_ref(4)?)?;
                message_ids.push(id_str.clone());
                raw_rows.push(RawV2MessageRow {
                    id_str,
                    kind_val,
                    seq_val,
                    time_val,
                    data,
                });
            }
            drop(rows);
            drop(stmt);
            let mut parts_by_message = load_session_parts_by_messages(
                connection,
                &session.id,
                &message_ids,
            )?;
            for raw in raw_rows {
                let id_err = raw.id_str.clone();
                let data = raw.data.into_json().map_err(|error| {
                    crate::providers::error::ProviderError::invalid(format!(
                        "Invalid OpenCode V2 message {id_err}: {error}"
                    ))
                })?;
                let session_parts = parts_by_message.remove(&raw.id_str);
                if let Some(msg) = message_from_parts(
                    raw.id_str,
                    raw.kind_val,
                    raw.seq_val,
                    &raw.time_val,
                    data,
                    session_parts.as_deref().unwrap_or(&[]),
                )
                .map_err(|error| {
                    crate::providers::error::ProviderError::invalid(format!(
                        "Invalid OpenCode V2 message {id_err}: {error}"
                    ))
                })? {
                    messages.push(msg);
                }
            }
        }
        SessionPartLookup::Missing
        | SessionPartLookup::BySessionId
        | SessionPartLookup::Scan => {
            let mut parts_by_message = if lookup == SessionPartLookup::Missing {
                HashMap::new()
            } else {
                load_session_parts_by_session(connection, &session.id)?
            };
            let mut stmt = connection.prepare(
                "SELECT id, type, seq, time_created, data \
                 FROM session_message \
                 WHERE session_id = ? ORDER BY seq ASC",
            )?;
            let mut rows = stmt.query([&session.id])?;
            while let Some(r) = rows.next()? {
                if let Some(msg) = decode_sqlite_row(r, &mut parts_by_message)?
                {
                    messages.push(msg);
                }
            }
        }
    }
    let current = crate::providers::sqlite::build_session(
        row,
        &session.source_path,
        true,
        Some(&Facts {
            count: messages.len(),
            title: crate::providers::sqlite::user_title(&messages),
            ..Facts::default()
        }),
    );
    let mut input = integer_number(&row["tokens_input"]);
    add_integer(&mut input, &row["tokens_cache_read"]);
    add_integer(&mut input, &row["tokens_cache_write"]);
    let mut output = integer_number(&row["tokens_output"]);
    add_integer(&mut output, &row["tokens_reasoning"]);
    let mut total = input.clone();
    add_integer(&mut total, &output.clone().into());
    let stats = Stats {
        total_cost: serde_json::Number::from_f64(float(&row["cost"])).unwrap(),
        total_input_tokens: input,
        total_output_tokens: output,
        message_count: messages.len(),
        total_tokens: Some(total),
        total_cache_read_tokens: u64::try_from(integer(
            &row["tokens_cache_read"],
        ))
        .unwrap_or(0),
        total_cache_write_tokens: u64::try_from(integer(
            &row["tokens_cache_write"],
        ))
        .unwrap_or(0),
        has_recorded_cost: row["cost"]
            .as_f64()
            .is_some_and(|cost| cost.is_finite() && cost >= 0.0),
        ..Stats::default()
    };
    let mut payload = current.payload(messages, stats);
    payload.slug = row["slug"].clone();
    payload.directory = row["directory"].clone();
    payload.time_created = integer(&row["time_created"]);
    payload.time_updated = integer(&row["time_updated"]);
    payload.summary_files = row["summary_files"].clone();
    let mut metadata = row.as_object().unwrap().clone();
    for name in ["model", "metadata", "revert", "fork_boundary"] {
        if let Some(value) = metadata.get_mut(name) {
            *value = json_object(value).unwrap_or(Value::Null);
        }
    }
    payload.metadata = Some(metadata.into());
    Ok(payload)
}

fn value_from_ref(value: ValueRef<'_>) -> crate::Result<Value> {
    Ok(match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(v) => v.into(),
        ValueRef::Real(v) => crate::compat::json::float(v).into(),
        ValueRef::Text(v) => std::str::from_utf8(v)?.into(),
        ValueRef::Blob(bytes) => {
            bytes.iter().copied().map(Value::from).collect()
        }
    })
}

fn json_from_ref(value: ValueRef<'_>) -> crate::Result<Value> {
    match value {
        ValueRef::Text(bytes) => crate::compat::json::from_slice(bytes),
        ValueRef::Blob(bytes) => crate::compat::json::from_bytes(bytes),
        other => {
            let val = value_from_ref(other)?;
            Err(crate::providers::error::ProviderError::Cause {
                kind: "TypeError",
                message: format!(
                    "the JSON object must be str, bytes or bytearray, not {}",
                    crate::compat::value::type_name(&val)
                ),
            }
            .into())
        }
    }
}

fn decode_sqlite_row(
    r: &rusqlite::Row<'_>,
    parts_by_message: &mut HashMap<String, Vec<SessionPartRow>>,
) -> crate::Result<Option<Message>> {
    let id_val = value_from_ref(r.get_ref(0)?)?;
    let id_str = string(&id_val);
    let kind_val = value_from_ref(r.get_ref(1)?)?;
    let seq_val = value_from_ref(r.get_ref(2)?)?;
    let time_val = value_from_ref(r.get_ref(3)?)?;
    let data = json_from_ref(r.get_ref(4)?).map_err(|error| {
        crate::providers::error::ProviderError::invalid(format!(
            "Invalid OpenCode V2 message {id_str}: {error}"
        ))
    })?;
    let session_parts = parts_by_message.remove(&id_str);
    message_from_parts(
        id_str,
        kind_val,
        seq_val,
        &time_val,
        data,
        session_parts.as_deref().unwrap_or(&[]),
    )
    .map_err(|error| {
        crate::providers::error::ProviderError::invalid(format!(
            "Invalid OpenCode V2 message {}: {error}",
            string(&id_val)
        ))
        .into()
    })
}

enum FastFact {
    Count { title: Option<String> },
    Skip,
    Fallback,
}

fn is_non_empty_clean(s: &str) -> bool {
    if !s.contains('<') {
        return s.bytes().any(|b| !b.is_ascii_whitespace())
            && !s.trim().is_empty();
    }
    !crate::providers::text::clean(s).is_empty()
}

fn is_non_empty_clean_user(s: &str) -> bool {
    if !s.contains('<') {
        return s.bytes().any(|b| !b.is_ascii_whitespace())
            && !s.trim().is_empty();
    }
    !crate::providers::text::clean_user(s).is_empty()
}

fn is_t3_instruction_notice(obj: &Map<String, Value>) -> bool {
    let Some(metadata) = obj.get("metadata") else {
        return false;
    };
    metadata["notice"].as_str() == Some("instructions")
        && metadata["instructionSources"]
            .as_array()
            .is_some_and(|sources| {
                !sources.is_empty()
                    && sources
                        .iter()
                        .all(|source| source.as_str() == Some("api/t3-code"))
            })
}

struct PositiveNumberVisitor;
impl<'de> serde::de::Visitor<'de> for PositiveNumberVisitor {
    type Value = bool;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_i64<E>(self, v: i64) -> Result<bool, E> {
        Ok(v > 0)
    }
    fn visit_u64<E>(self, v: u64) -> Result<bool, E> {
        Ok(v > 0)
    }
    fn visit_f64<E>(self, v: f64) -> Result<bool, E> {
        Ok(v > 0.0)
    }
    fn visit_bool<E>(self, _: bool) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_str<E>(self, _: &str) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_unit<E>(self) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_none<E>(self) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> Result<bool, A::Error> {
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        Ok(false)
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<bool, A::Error> {
        let mut positive = false;
        let mut entries = 0usize;
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            entries += 1;
            if entries == 1 && key == "$serde_json::private::Number" {
                let raw = map.next_value::<std::borrow::Cow<'de, str>>()?;
                positive =
                    raw.parse::<f64>().is_ok_and(|n| n.is_finite() && n > 0.0);
            } else {
                positive = false;
                map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        Ok(entries == 1 && positive)
    }
}

struct PositiveSeed;
impl<'de> serde::de::DeserializeSeed<'de> for PositiveSeed {
    type Value = bool;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<bool, D::Error> {
        deserializer.deserialize_any(PositiveNumberVisitor)
    }
}

struct TokensSeed;
impl<'de> serde::de::DeserializeSeed<'de> for TokensSeed {
    type Value = bool;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<bool, D::Error> {
        struct CacheSeed;
        impl<'de> serde::de::DeserializeSeed<'de> for CacheSeed {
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
                        f: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        f.write_str("any JSON value")
                    }
                    fn visit_map<A: serde::de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<bool, A::Error> {
                        let mut pos = false;
                        while let Some(k) =
                            map.next_key::<std::borrow::Cow<'de, str>>()?
                        {
                            if matches!(k.as_ref(), "read" | "write") {
                                pos |= map.next_value_seed(PositiveSeed)?;
                            } else {
                                map.next_value::<serde::de::IgnoredAny>()?;
                            }
                        }
                        Ok(pos)
                    }
                    fn visit_bool<E>(self, _: bool) -> Result<bool, E> {
                        Ok(false)
                    }
                    fn visit_i64<E>(self, _: i64) -> Result<bool, E> {
                        Ok(false)
                    }
                    fn visit_u64<E>(self, _: u64) -> Result<bool, E> {
                        Ok(false)
                    }
                    fn visit_f64<E>(self, _: f64) -> Result<bool, E> {
                        Ok(false)
                    }
                    fn visit_str<E>(self, _: &str) -> Result<bool, E> {
                        Ok(false)
                    }
                    fn visit_unit<E>(self) -> Result<bool, E> {
                        Ok(false)
                    }
                    fn visit_none<E>(self) -> Result<bool, E> {
                        Ok(false)
                    }
                    fn visit_seq<A: serde::de::SeqAccess<'de>>(
                        self,
                        mut seq: A,
                    ) -> Result<bool, A::Error> {
                        while seq
                            .next_element::<serde::de::IgnoredAny>()?
                            .is_some()
                        {}
                        Ok(false)
                    }
                }
                deserializer.deserialize_any(V)
            }
        }
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = bool;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<bool, A::Error> {
                let mut pos = false;
                while let Some(k) =
                    map.next_key::<std::borrow::Cow<'de, str>>()?
                {
                    match k.as_ref() {
                        "input" | "output" | "reasoning" => {
                            pos |= map.next_value_seed(PositiveSeed)?;
                        }
                        "cache" => {
                            pos |= map.next_value_seed(CacheSeed)?;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(pos)
            }
            fn visit_bool<E>(self, _: bool) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_i64<E>(self, _: i64) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_u64<E>(self, _: u64) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_f64<E>(self, _: f64) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_str<E>(self, _: &str) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_unit<E>(self) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_none<E>(self) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<bool, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(false)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct NonNullSeed;
impl<'de> serde::de::DeserializeSeed<'de> for NonNullSeed {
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
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E>(self) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_none<E>(self) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_bool<E>(self, _: bool) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_i64<E>(self, _: i64) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_u64<E>(self, _: u64) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_f64<E>(self, _: f64) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_str<E>(self, _: &str) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<bool, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(true)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<bool, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>(
                    )?
                    .is_some()
                {}
                Ok(true)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct NonEmptyArraySeed;
impl<'de> serde::de::DeserializeSeed<'de> for NonEmptyArraySeed {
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
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<bool, A::Error> {
                let mut any = false;
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                    any = true;
                }
                Ok(any)
            }
            fn visit_bool<E>(self, _: bool) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_i64<E>(self, _: i64) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_u64<E>(self, _: u64) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_f64<E>(self, _: f64) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_str<E>(self, _: &str) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_unit<E>(self) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_none<E>(self) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<bool, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>(
                    )?
                    .is_some()
                {}
                Ok(false)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct AssistantContentItemSeed<'a> {
    default_kind: Option<&'a str>,
}
impl<'de> serde::de::DeserializeSeed<'de> for AssistantContentItemSeed<'_> {
    type Value = bool;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<bool, D::Error> {
        struct V<'a> {
            default_kind: Option<&'a str>,
        }
        impl<'de> serde::de::Visitor<'de> for V<'_> {
            type Value = bool;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<bool, A::Error> {
                let mut kind: Option<std::borrow::Cow<'de, str>> = None;
                let mut text_non_empty = false;
                let mut name_non_empty = false;
                while let Some(k) =
                    map.next_key::<std::borrow::Cow<'de, str>>()?
                {
                    match k.as_ref() {
                        "type" => {
                            kind = map.next_value_seed(OptStrSeed)?;
                        }
                        "text" => {
                            if let Some(s) = map.next_value_seed(OptStrSeed)? {
                                text_non_empty = is_non_empty_clean(&s);
                            }
                        }
                        "name" => {
                            if let Some(s) = map.next_value_seed(OptStrSeed)? {
                                name_non_empty = !s.is_empty();
                            }
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(match kind.as_deref().or(self.default_kind) {
                    Some("text" | "reasoning") => text_non_empty,
                    Some("tool") if name_non_empty => true,
                    _ => true,
                })
            }
            fn visit_bool<E>(self, _: bool) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_i64<E>(self, _: i64) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_u64<E>(self, _: u64) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_f64<E>(self, _: f64) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_str<E>(self, _: &str) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_unit<E>(self) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_none<E>(self) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<bool, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(true)
            }
        }
        deserializer.deserialize_any(V {
            default_kind: self.default_kind,
        })
    }
}

enum ContentState {
    Missing,
    Null,
    Invalid,
    Array { visible: bool },
}

struct AssistantContentSeed;
impl<'de> serde::de::DeserializeSeed<'de> for AssistantContentSeed {
    type Value = ContentState;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<ContentState, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = ContentState;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<ContentState, A::Error> {
                let mut visible = false;
                while let Some(item) =
                    seq.next_element_seed(AssistantContentItemSeed {
                        default_kind: None,
                    })?
                {
                    visible |= item;
                }
                Ok(ContentState::Array { visible })
            }
            fn visit_bool<E>(self, _: bool) -> Result<ContentState, E> {
                Ok(ContentState::Invalid)
            }
            fn visit_i64<E>(self, _: i64) -> Result<ContentState, E> {
                Ok(ContentState::Invalid)
            }
            fn visit_u64<E>(self, _: u64) -> Result<ContentState, E> {
                Ok(ContentState::Invalid)
            }
            fn visit_f64<E>(self, _: f64) -> Result<ContentState, E> {
                Ok(ContentState::Invalid)
            }
            fn visit_str<E>(self, _: &str) -> Result<ContentState, E> {
                Ok(ContentState::Invalid)
            }
            fn visit_unit<E>(self) -> Result<ContentState, E> {
                Ok(ContentState::Null)
            }
            fn visit_none<E>(self) -> Result<ContentState, E> {
                Ok(ContentState::Null)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<ContentState, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>(
                    )?
                    .is_some()
                {}
                Ok(ContentState::Invalid)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct RowFactVisitor<'k> {
    kind: &'k str,
    want_title: bool,
    has_session_parts: bool,
}

impl<'de> serde::de::Visitor<'de> for RowFactVisitor<'_> {
    type Value = FastFact;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON object")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<FastFact, A::Error> {
        let mut used = false;
        let mut has_error = false;
        let mut has_visible_part = false;
        let mut content_seen = ContentState::Missing;
        let mut user_title: Option<String> = None;
        let mut need_fallback = false;
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            match (self.kind, key.as_ref()) {
                (_, "cost") => used |= map.next_value_seed(PositiveSeed)?,
                (_, "tokens") => used |= map.next_value_seed(TokensSeed)?,
                (_, "error") => has_error = map.next_value_seed(NonNullSeed)?,
                ("user", "text") => {
                    if let Some(s) = map.next_value_seed(OptStrSeed)? {
                        if self.want_title {
                            user_title =
                                crate::providers::sqlite::user_prompt_title(&s);
                            has_visible_part |= user_title.is_some()
                                || is_non_empty_clean_user(&s);
                        } else {
                            has_visible_part |= is_non_empty_clean_user(&s);
                        }
                    }
                }
                ("user", "files" | "agents" | "skills") => {
                    if map.next_value_seed(NonEmptyArraySeed)? {
                        need_fallback = true;
                    }
                }
                ("system", "metadata") => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                    need_fallback = true;
                }
                ("assistant", "content") => {
                    content_seen = map.next_value_seed(AssistantContentSeed)?;
                }
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        if need_fallback {
            return Ok(FastFact::Fallback);
        }
        match self.kind {
            "user" => {
                if used || has_visible_part || has_error {
                    Ok(FastFact::Count { title: user_title })
                } else {
                    Ok(FastFact::Skip)
                }
            }
            "assistant" => {
                if self.has_session_parts {
                    match content_seen {
                        ContentState::Invalid => {
                            Ok(FastFact::Count { title: None })
                        }
                        ContentState::Missing
                        | ContentState::Null
                        | ContentState::Array { .. } => {
                            if used || has_error {
                                Ok(FastFact::Count { title: None })
                            } else {
                                Ok(FastFact::Skip)
                            }
                        }
                    }
                } else {
                    match content_seen {
                        // Missing/non-array content is a corrupt message that still counts.
                        ContentState::Missing
                        | ContentState::Null
                        | ContentState::Invalid => {
                            Ok(FastFact::Count { title: None })
                        }
                        ContentState::Array { visible } => {
                            if used || visible || has_error {
                                Ok(FastFact::Count { title: None })
                            } else {
                                Ok(FastFact::Skip)
                            }
                        }
                    }
                }
            }
            _ => Ok(FastFact::Count { title: None }),
        }
    }
}

fn fast_session_part_visible(default_kind: Option<&str>, bytes: &[u8]) -> bool {
    let Ok(text_str) = std::str::from_utf8(bytes) else {
        return true;
    };
    let mut de = serde_json::Deserializer::from_str(text_str);
    match serde::de::DeserializeSeed::deserialize(
        AssistantContentItemSeed { default_kind },
        &mut de,
    ) {
        Ok(visible) if de.end().is_ok() => visible,
        _ => true,
    }
}

fn load_part_visibility(
    connection: &Connection,
    sessions: &str,
    parameters: &[&dyn ToSql],
) -> crate::Result<(HashMap<String, bool>, HashMap<String, ContentHash>)> {
    if !crate::providers::sqlite::connection::has_table(
        connection,
        "session_part",
    )? {
        return Ok((HashMap::new(), HashMap::new()));
    }
    let has_updated = has_column(connection, "session_part", "time_updated")?;
    let updated_col = if has_updated { "time_updated" } else { "NULL" };
    // Non-text/non-reasoning parts (such as tool calls) are always visible,
    // so skip transferring their large JSON data blobs across SQLite/FFI and
    // track only their header octet_length and timestamp for fingerprinting.
    let use_message_idx = !parameters.is_empty()
        && SessionPartLookup::detect(connection)?
            == SessionPartLookup::ByMessageId;
    let prefixed_updated_col = if has_updated {
        "p.time_updated"
    } else {
        "NULL"
    };
    let sql = if use_message_idx {
        format!(
            "WITH target_sessions(id) AS MATERIALIZED ({sessions}), \
             target_msgs(id) AS MATERIALIZED (\
                SELECT id FROM session_message \
                WHERE session_id IN (SELECT id FROM target_sessions)\
             ) \
             SELECT p.session_id, p.message_id, p.type, {prefixed_updated_col}, \
             octet_length(p.data), \
             CASE WHEN p.type IN ('text', 'reasoning') OR p.type IS NULL OR p.type = '' \
             THEN p.data ELSE NULL END \
             FROM target_msgs m CROSS JOIN session_part p ON p.message_id = m.id \
             WHERE p.session_id IN (SELECT id FROM target_sessions)"
        )
    } else {
        format!(
            "SELECT session_id, message_id, type, {updated_col}, \
             octet_length(data), \
             CASE WHEN type IN ('text', 'reasoning') OR type IS NULL OR type = '' \
             THEN data ELSE NULL END \
             FROM session_part WHERE session_id IN ({sessions})"
        )
    };
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query(parameters)?;
    let mut visibility: HashMap<String, bool> = HashMap::new();
    let mut part_hashes: HashMap<String, ContentHash> = HashMap::new();
    let mut last_sid = String::new();
    let mut last_hash = ContentHash::default();
    let mut has_last = false;
    while let Some(r) = rows.next()? {
        let session_ref = r.get_ref(0)?;
        let message_ref = r.get_ref(1)?;
        let kind_ref = r.get_ref(2)?;
        let updated_ref = r.get_ref(3)?;
        let len_ref = r.get_ref(4)?;
        let data_ref = r.get_ref(5)?;

        let session_id = match session_ref {
            ValueRef::Text(b) => {
                std::borrow::Cow::Borrowed(std::str::from_utf8(b)?)
            }
            other => std::borrow::Cow::Owned(string(&value_from_ref(other)?)),
        };
        let mut ph = Hasher64::default();
        ph.write_value_ref(message_ref);
        ph.write_value_ref(kind_ref);
        ph.write_value_ref(updated_ref);
        ph.write_value_ref(len_ref);
        ph.write_value_ref(data_ref);
        let row_h = ph.finish();
        if has_last && last_sid == session_id.as_ref() {
            last_hash.mix(row_h);
        } else {
            if has_last {
                part_hashes
                    .entry(std::mem::take(&mut last_sid))
                    .and_modify(|h| {
                        let (c, s, x) = last_hash.tuple();
                        h.merge(c, s, x);
                    })
                    .or_insert(last_hash);
            }
            last_sid = session_id.into_owned();
            last_hash = ContentHash::default();
            last_hash.mix(row_h);
            has_last = true;
        }

        let message_id = match message_ref {
            ValueRef::Text(b) => {
                std::borrow::Cow::Borrowed(std::str::from_utf8(b)?)
            }
            other => std::borrow::Cow::Owned(string(&value_from_ref(other)?)),
        };
        if visibility.get(message_id.as_ref()).copied() == Some(true) {
            continue;
        }
        let default_kind = match kind_ref {
            ValueRef::Text(b) => {
                std::str::from_utf8(b).ok().filter(|s| !s.is_empty())
            }
            _ => None,
        };
        let visible = match default_kind {
            Some(kind) if !matches!(kind, "text" | "reasoning") => true,
            _ => match data_ref {
                ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                    fast_session_part_visible(default_kind, bytes)
                }
                _ => true,
            },
        };
        match visibility.get_mut(message_id.as_ref()) {
            Some(entry) => *entry |= visible,
            None => {
                visibility.insert(message_id.into_owned(), visible);
            }
        }
    }
    if has_last {
        part_hashes
            .entry(last_sid)
            .and_modify(|h| {
                let (c, s, x) = last_hash.tuple();
                h.merge(c, s, x);
            })
            .or_insert(last_hash);
    }
    Ok((visibility, part_hashes))
}

fn fast_v2_fact(
    kind: &str,
    bytes: &[u8],
    want_title: bool,
    has_session_parts: bool,
) -> FastFact {
    if kind == "idle" {
        return FastFact::Skip;
    }
    let Ok(text_str) = std::str::from_utf8(bytes) else {
        return FastFact::Fallback;
    };
    let trimmed = text_str.trim_start_matches([' ', '\t', '\n', '\r']);
    if !trimmed.starts_with('{') {
        return FastFact::Fallback;
    }
    let mut de = serde_json::Deserializer::from_str(trimmed);
    match serde::Deserializer::deserialize_map(
        &mut de,
        RowFactVisitor {
            kind,
            want_title,
            has_session_parts,
        },
    ) {
        Ok(fact) if de.end().is_ok() => fact,
        _ => FastFact::Fallback,
    }
}

pub fn facts(
    connection: &Connection,
    sessions: &str,
    parameters: &[&dyn ToSql],
    needs_title: Option<&HashSet<String>>,
) -> crate::Result<HashMap<String, Facts>> {
    let (part_visibility, mut part_hashes) =
        load_part_visibility(connection, sessions, parameters)?;
    let mut facts: HashMap<String, (Facts, i64)> = HashMap::new();
    let mut msg_hashes: HashMap<String, ContentHash> = HashMap::new();
    let mut last_sid = String::new();
    let mut last_hash = ContentHash::default();
    let mut has_last = false;
    let sql = format!(
        "SELECT id, session_id, type, seq, time_created, data \
         FROM session_message WHERE session_id IN ({sessions})"
    );
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query(parameters)?;
    while let Some(r) = rows.next()? {
        let id_ref = r.get_ref(0)?;
        let session_ref = r.get_ref(1)?;
        let kind_ref = r.get_ref(2)?;
        let seq_ref = r.get_ref(3)?;
        let time_ref = r.get_ref(4)?;
        let data_ref = r.get_ref(5)?;

        let session_id_cow = match session_ref {
            ValueRef::Text(b) => {
                std::borrow::Cow::Borrowed(std::str::from_utf8(b)?)
            }
            other => std::borrow::Cow::Owned(string(&value_from_ref(other)?)),
        };
        let mut mh = Hasher64::default();
        mh.write_value_ref(id_ref);
        mh.write_value_ref(kind_ref);
        mh.write_value_ref(seq_ref);
        mh.write_value_ref(time_ref);
        mh.write_value_ref(data_ref);
        let row_h = mh.finish();
        if has_last && last_sid == session_id_cow.as_ref() {
            last_hash.mix(row_h);
        } else {
            if has_last {
                msg_hashes
                    .entry(std::mem::take(&mut last_sid))
                    .and_modify(|h| {
                        let (c, s, x) = last_hash.tuple();
                        h.merge(c, s, x);
                    })
                    .or_insert(last_hash);
            }
            last_sid = session_id_cow.into_owned();
            last_hash = ContentHash::default();
            last_hash.mix(row_h);
            has_last = true;
        }

        let kind = match kind_ref {
            ValueRef::Text(b) => std::str::from_utf8(b).unwrap_or(""),
            _ => "",
        };
        if kind == "idle" {
            continue;
        }
        let session_id = match session_ref {
            ValueRef::Text(b) => std::str::from_utf8(b)?,
            other => {
                let s = string(&value_from_ref(other)?);
                let seq = match seq_ref {
                    ValueRef::Integer(v) => v,
                    other => integer(&value_from_ref(other)?),
                };
                let (entry, first) = facts.entry(s).or_default();
                entry.count += 1;
                let _ = (seq, first);
                continue;
            }
        };
        let seq = match seq_ref {
            ValueRef::Integer(v) => v,
            other => integer(&value_from_ref(other)?),
        };
        let assistant_parts =
            if kind == "assistant" && !part_visibility.is_empty() {
                let id = match id_ref {
                    ValueRef::Text(b) => {
                        std::borrow::Cow::Borrowed(std::str::from_utf8(b)?)
                    }
                    other => {
                        std::borrow::Cow::Owned(string(&value_from_ref(other)?))
                    }
                };
                part_visibility.get(id.as_ref()).copied()
            } else {
                None
            };
        let want_title = kind == "user"
            && needs_title.is_none_or(|set| set.contains(session_id))
            && facts
                .get(session_id)
                .is_none_or(|(f, first)| f.title.is_none() || seq < *first);
        let fast = if assistant_parts == Some(true) {
            FastFact::Count { title: None }
        } else {
            match data_ref {
                ValueRef::Text(bytes) | ValueRef::Blob(bytes) => fast_v2_fact(
                    kind,
                    bytes,
                    want_title,
                    assistant_parts.is_some(),
                ),
                _ => FastFact::Fallback,
            }
        };
        match fast {
            FastFact::Skip => {}
            FastFact::Count { title } => {
                let (entry, first) =
                    if let Some(pair) = facts.get_mut(session_id) {
                        pair
                    } else {
                        facts.entry(session_id.to_owned()).or_default()
                    };
                entry.count += 1;
                if let Some(title) = title
                    && (entry.title.is_none() || seq < *first)
                {
                    entry.title = Some(title);
                    *first = seq;
                }
            }
            FastFact::Fallback => {
                let id_val = value_from_ref(id_ref)?;
                let kind_val = value_from_ref(kind_ref)?;
                let seq_val = value_from_ref(seq_ref)?;
                let time_val = value_from_ref(time_ref)?;
                let data = json_from_ref(data_ref);
                let msg = match data.and_then(|data| {
                    message_from_parts(
                        string(&id_val),
                        kind_val,
                        seq_val,
                        &time_val,
                        data,
                        &[],
                    )
                }) {
                    Ok(None) => continue,
                    Ok(Some(msg)) => Some(msg),
                    Err(_) => None,
                };
                let (entry, first) =
                    if let Some(pair) = facts.get_mut(session_id) {
                        pair
                    } else {
                        facts.entry(session_id.to_owned()).or_default()
                    };
                entry.count += 1;
                if (entry.title.is_none() || seq < *first)
                    && let Some(title) = msg.and_then(|msg| {
                        crate::providers::sqlite::user_title(
                            std::slice::from_ref(&msg),
                        )
                    })
                {
                    entry.title = Some(title);
                    *first = seq;
                }
            }
        }
    }
    if has_last {
        msg_hashes
            .entry(last_sid)
            .and_modify(|h| {
                let (c, s, x) = last_hash.tuple();
                h.merge(c, s, x);
            })
            .or_insert(last_hash);
    }
    Ok(facts
        .into_iter()
        .map(|(session, (mut f, _))| {
            f.msg_hash = msg_hashes.remove(&session).unwrap_or_default();
            f.part_hash = part_hashes.remove(&session).unwrap_or_default();
            (session, f)
        })
        .collect())
}

#[cfg(test)]
fn message(row: &Value) -> crate::Result<Option<Message>> {
    let data = crate::providers::sqlite::connection::json_cell(&row["data"])?;
    message_from_parts(
        string(&row["id"]),
        row["type"].clone(),
        row["seq"].clone(),
        &row["time_created"],
        data,
        &[],
    )
}

fn message_from_parts(
    id: String,
    kind_val: Value,
    seq_val: Value,
    time_val: &Value,
    mut data: Value,
    session_parts: &[SessionPartRow],
) -> crate::Result<Option<Message>> {
    let Some(mut obj) = data.as_object_mut().map(std::mem::take) else {
        return Err("message data must be an object".into());
    };
    let kind = text(&kind_val);
    if kind == "idle" || (kind == "system" && is_t3_instruction_notice(&obj)) {
        return Ok(None);
    }
    let role = match kind {
        "user" => "user",
        "assistant" => "assistant",
        "system" | "skill" => "system",
        "shell" => "tool",
        "compaction" => "compaction",
        "synthetic" | "agent-switched" | "model-switched"
        | "location-switched" => "custom",
        _ => "unknown",
    };
    let timestamp = integer(time_val);
    let mut message = Message::new(id, role, timestamp, Vec::new());
    message.agent = obj.get("agent").and_then(Value::as_str).map(str::to_owned);
    if let Some(model) = obj.get("model") {
        message.model = model["id"].as_str().map(std::convert::Into::into);
        message.provider = model["providerID"].as_str().map(str::to_owned);
    }
    if let Some(time) = obj.get("time")
        && !time["completed"].is_null()
    {
        message.time_completed = integer(&time["completed"]).into();
    }
    message.tokens = obj
        .get("tokens")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    message.cost =
        serde_json::Number::from_f64(obj.get("cost").map_or(0.0, float))
            .unwrap();
    let used = usage_map(&obj);
    let line = |text: String| Part::text(text, timestamp);
    let parts = &mut message.parts;
    match kind {
        "user" => {
            let t = match obj.remove("text").unwrap_or(Value::Null) {
                Value::String(s) => s,
                _ => String::new(),
            };
            parts.push(line(t));
            if let Some(Value::Array(files)) = obj.remove("files") {
                for file in &files {
                    let image = file["mime"]
                        .as_str()
                        .is_some_and(|mime| mime.starts_with("image/"))
                        && file["data"]
                            .as_str()
                            .is_some_and(|data| !data.is_empty());
                    parts.push(if image {
                        Part::Image(ImagePart {
                            mime_type: file["mime"].as_str().map(str::to_owned),
                            data: file["data"].clone(),
                            time_created: timestamp,
                        })
                    } else {
                        line(attachment(file))
                    });
                }
            }
            for mention in ["agents", "skills"].iter().flat_map(|name| {
                obj.get(*name)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
            }) {
                if let Some(name) =
                    mention["name"].as_str().filter(|name| !name.is_empty())
                {
                    parts.push(line(format!("@{name}")));
                }
            }
        }
        "assistant" => {
            let data_content = obj.remove("content");
            if session_parts.is_empty() {
                let content = data_content
                    .as_ref()
                    .and_then(Value::as_array)
                    .ok_or("content must be an array")?;
                parts.extend(
                    content.iter().map(|item| content_part(item, timestamp)),
                );
            } else {
                if let Some(ref value) = data_content
                    && !value.is_null()
                    && !value.is_array()
                {
                    return Err("content must be an array".into());
                }
                parts.extend(
                    session_parts
                        .iter()
                        .map(|part| session_part_to_part(part, timestamp)),
                );
            }
            let children: HashSet<_> = parts
                .iter()
                .filter_map(|part| match part {
                    Part::Tool(tool)
                        if matches!(
                            tool.tool.as_str(),
                            "task" | "subagent"
                        ) =>
                    {
                        tool.state.get("metadata")
                    }
                    _ => None,
                })
                .flat_map(|metadata| {
                    ["sessionId", "sessionID"].into_iter().filter_map(
                        move |key| {
                            metadata[key]
                                .as_str()
                                .filter(|id| !id.trim().is_empty())
                        },
                    )
                })
                .collect();
            let child = (children.len() == 1)
                .then(|| children.into_iter().next().map(str::to_owned))
                .flatten();
            message.subagent_id = child;
        }
        "shell" => parts.push(shell_map(&obj, timestamp)),
        "compaction" => {
            let status =
                obj.get("status").map_or_else(|| "undefined".into(), plain);
            let mut sections = vec![format!("[Compaction: {status}]")];
            for name in ["summary", "recent"] {
                if let Some(text) = obj
                    .get(name)
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    sections.push(text.into());
                }
            }
            parts.push(line(sections.join("\n\n")));
        }
        "synthetic" | "system" | "skill" => {
            let label = obj
                .get("description")
                .and_then(Value::as_str)
                .or_else(|| obj.get("name").and_then(Value::as_str))
                .unwrap_or_default();
            parts.push(line(format!("[{kind}] {label}")));
            let t = match obj.remove("text").unwrap_or(Value::Null) {
                Value::String(s) => s,
                _ => String::new(),
            };
            parts.push(line(t));
        }
        _ => {
            let rendered =
                serde_json::to_string_pretty(&obj).unwrap_or_default();
            parts.push(line(format!("[{kind}] {rendered}")));
        }
    }
    obj.remove("text");
    obj.remove("content");
    obj.remove("files");
    if let Some(error) = obj.get("error").filter(|v| !v.is_null()) {
        message
            .parts
            .push(line(format!("[Error] {}", describe(error))));
    }
    obj.insert("seq".into(), seq_val);
    message.entry_type = Some(kind_val);
    message.metadata = Some(obj);
    let mut messages = vec![message];
    crate::providers::text::clean_messages(&mut messages);
    Ok(messages
        .pop()
        .filter(|message| used || !message.parts.is_empty()))
}

fn content_part(content: &Value, timestamp: i64) -> Part {
    part_from_value(content, None, None, timestamp)
}

fn session_part_to_part(part: &SessionPartRow, timestamp: i64) -> Part {
    let part_time = part
        .data
        .get("time")
        .and_then(|time| time.get("created"))
        .filter(|value| !value.is_null())
        .map(integer)
        .or(part.time_created)
        .unwrap_or(timestamp);
    part_from_value(
        &part.data,
        part.kind.as_deref(),
        part.call_id.as_deref(),
        part_time,
    )
}

fn part_from_value(
    content: &Value,
    default_kind: Option<&str>,
    default_call_id: Option<&str>,
    timestamp: i64,
) -> Part {
    let kind = content.as_object().and_then(|obj| {
        obj.get("type").and_then(Value::as_str).or(default_kind)
    });
    match kind {
        Some("text") => Part::text(text(&content["text"]).into(), timestamp),
        Some("reasoning") => Part::Reasoning(TextPart {
            text: text(&content["text"]).into(),
            time_created: timestamp,
        }),
        Some("tool") if !text(&content["name"]).is_empty() => {
            tool(content, default_call_id, timestamp)
        }
        _ => Part::text(
            format!("[Unknown content] {}", describe(content)),
            timestamp,
        ),
    }
}

fn tool(
    content: &Value,
    default_call_id: Option<&str>,
    timestamp: i64,
) -> Part {
    let mut state = object(&content["state"]);
    let invalid_error = (content["name"] == "invalid")
        .then(|| {
            state
                .get("input")
                .and_then(|input| input["error"].as_str())
                .filter(|error| !error.trim().is_empty())
                .map(str::to_owned)
        })
        .flatten();
    let status = match state.get("status").and_then(Value::as_str) {
        _ if invalid_error.is_some() => "error",
        Some("completed") => "completed",
        Some("error") => "error",
        _ => "running",
    };
    state.insert("status".into(), status.into());
    let mut output = match state.remove("content") {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    if let Some(error) = state
        .get("error")
        .and_then(|error| error["message"].as_str())
    {
        output.push(json!({"type": "text", "text": error}));
    }
    if let Some(error) = invalid_error {
        state.insert("error".into(), error.into());
    }
    if !output.is_empty() {
        state.insert("output".into(), output.into());
    }
    let time = object(&content["time"]);
    let created = time.get("created").map_or(timestamp, integer);
    state.insert("time".into(), time.into());
    for field in ["executed", "providerState", "providerResultState"] {
        if let Some(value) = content.get(field) {
            state.insert(field.into(), value.clone());
        }
    }
    let call_id = match text(&content["id"]) {
        "" => default_call_id.unwrap_or_default(),
        id => id,
    };
    let name = text(&content["name"]);
    Part::Tool(Box::new(ToolPart {
        subagent_type: None,
        tool: name.into(),
        call_id: call_id.into(),
        title: name.into(),
        state,
        time_created: created,
        nickname: None,
        subagent_id: None,
    }))
}

fn shell_map(data: &Map<String, Value>, timestamp: i64) -> Part {
    let field = |name: &str| data.get(name).unwrap_or(&Value::Null);
    let status = match field("status").as_str() {
        Some("running") => "running",
        Some("exited")
            if field("exit").is_null() || float(field("exit")) == 0.0 =>
        {
            "completed"
        }
        _ => "error",
    };
    let output = field("output");
    let mut state = Map::from_iter([
        ("status".into(), status.into()),
        (
            "input".into(),
            data.get("command").map_or_else(
                || json!({}),
                |command| json!({"command": command}),
            ),
        ),
        ("output".into(), output["output"].clone()),
        ("exit".into(), field("exit").clone()),
        ("truncated".into(), output["truncated"].clone()),
        ("time".into(), object(field("time")).into()),
    ]);
    if status == "error" {
        let exit = if field("exit").is_null() {
            "unknown".into()
        } else {
            plain(field("exit"))
        };
        state.insert(
            "error".into(),
            format!("Shell {} (exit: {exit})", plain(field("status"))).into(),
        );
    }
    let command = text(field("command"));
    Part::Tool(Box::new(ToolPart {
        subagent_type: None,
        tool: "shell".into(),
        call_id: text(field("shellID")).into(),
        title: command.into(),
        state,
        time_created: timestamp,
        nickname: None,
        subagent_id: None,
    }))
}

fn attachment(file: &Value) -> String {
    let uri = if file["uri"].is_null() {
        &file["source"]["uri"]
    } else {
        &file["uri"]
    };
    let fields: Vec<_> = [&file["name"], &file["mime"], uri]
        .into_iter()
        .filter(|value| !matches!(value, Value::Null | Value::Bool(false)))
        .filter(|value| *value != "")
        .map(plain)
        .collect();
    format!("[Attachment] {}", fields.join(" · "))
}

fn usage_map(data: &Map<String, Value>) -> bool {
    let tokens = data.get("tokens").unwrap_or(&Value::Null);
    let positive = |value: &Value| value.as_f64().is_some_and(|n| n > 0.0);
    data.get("cost").is_some_and(positive)
        || [
            &tokens["input"],
            &tokens["output"],
            &tokens["reasoning"],
            &tokens["cache"]["read"],
            &tokens["cache"]["write"],
        ]
        .into_iter()
        .any(positive)
}

fn describe(value: &Value) -> String {
    value.as_str().map_or_else(
        || serde_json::to_string_pretty(value).unwrap_or_default(),
        str::to_owned,
    )
}

fn plain(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        value => value.to_string(),
    }
}

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant_message(content: &[Value]) -> Message {
        let row = json!({
            "id": "assistant",
            "type": "assistant",
            "time_created": 1000,
            "data": json!({ "content": content }).to_string(),
        });
        message(&row).unwrap().unwrap()
    }

    #[test]
    fn links_only_unambiguous_task_and_subagent_children() {
        let call = |name: &str, metadata: Value| {
            json!({
                "type": "tool",
                "name": name,
                "state": { "status": "completed", "metadata": metadata },
            })
        };
        for (content, expected) in [
            (
                vec![call("task", json!({ "sessionId": "child" }))],
                Some("child"),
            ),
            (
                vec![call("task", json!({ "sessionID": "child" }))],
                Some("child"),
            ),
            (
                vec![call("subagent", json!({ "sessionId": "child" }))],
                Some("child"),
            ),
            (
                vec![call("subagent", json!({ "sessionID": "child" }))],
                Some("child"),
            ),
            (
                vec![
                    call("task", json!({ "sessionId": "child" })),
                    call("subagent", json!({ "sessionID": "child" })),
                ],
                Some("child"),
            ),
            (
                vec![
                    call("task", json!({ "sessionId": "child" })),
                    call("task", json!({ "sessionId": "other" })),
                ],
                None,
            ),
            (
                vec![call(
                    "task",
                    json!({ "sessionId": "child", "sessionID": "other" }),
                )],
                None,
            ),
            (vec![call("task", json!({ "sessionId": "   " }))], None),
            (vec![call("read", json!({ "sessionId": "child" }))], None),
        ] {
            let parsed = assistant_message(&content);
            assert_eq!(parsed.subagent_id.as_deref(), expected);
        }
    }

    #[test]
    fn invalid_input_error_marks_tool_failed_without_guessing_others() {
        let err = "Invalid input for tool edit: JSON parsing failed";
        let parsed = assistant_message(&[
            json!({
                "type": "tool",
                "id": "c1",
                "name": "invalid",
                "state": {
                    "status": "completed",
                    "input": { "tool": "edit", "error": err },
                    "content": [{ "type": "text", "text": "[Old tool result content cleared]" }],
                },
            }),
            json!({
                "type": "tool",
                "id": "c2",
                "name": "edit",
                "state": {
                    "status": "completed",
                    "input": { "error": err },
                    "content": [{ "type": "text", "text": "error mentioned in output" }],
                },
            }),
            json!({
                "type": "tool",
                "id": "c3",
                "name": "invalid",
                "state": {
                    "status": "completed",
                    "input": { "tool": "edit", "error": "  " },
                    "content": [],
                },
            }),
        ]);
        let Part::Tool(invalid) = &parsed.parts[0] else {
            panic!("expected tool");
        };
        assert_eq!(invalid.state["status"], "error");
        assert_eq!(invalid.state["error"], err);
        assert_eq!(
            invalid.state["output"],
            json!([{ "type": "text", "text": "[Old tool result content cleared]" }])
        );
        for part in &parsed.parts[1..] {
            let Part::Tool(tool) = part else {
                panic!("expected tool");
            };
            assert_eq!(tool.state["status"], "completed");
            assert!(!tool.state.contains_key("error"));
        }
    }

    #[test]
    fn decimal_cost_counts_in_v2_facts() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT);
             CREATE TABLE session_message (id TEXT, session_id TEXT, \
                 type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
             INSERT INTO session_v2 VALUES ('s1');
             INSERT INTO session_message VALUES \
                 ('m1', 's1', 'assistant', 1, 1000, '{\"content\":[],\"cost\":0.25}');",
        )
        .unwrap();
        let result =
            facts(&conn, "SELECT id FROM session_v2", &[], None).unwrap();
        assert_eq!(result.get("s1").map(|f| f.count), Some(1));
    }

    fn v2_session_row(id: &str) -> Value {
        json!({
            "id": id,
            "project_id": "proj",
            "slug": "slug",
            "directory": "/workspace",
            "title": "Title",
            "version": "2.5.1",
            "summary_files": 0,
            "cost": 0.0,
            "tokens_input": 0,
            "tokens_output": 0,
            "tokens_reasoning": 0,
            "tokens_cache_read": 0,
            "tokens_cache_write": 0,
            "time_created": 1000,
            "time_updated": 2000,
            "model": Value::Null,
        })
    }

    #[test]
    fn reads_ordered_session_parts_and_mixed_inline_messages() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT);
             CREATE TABLE session_message (id TEXT, session_id TEXT, \
                 type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
             CREATE TABLE session_part (message_id TEXT NOT NULL, \
                 session_id TEXT NOT NULL, ordinal INTEGER NOT NULL, \
                 type TEXT NOT NULL, call_id TEXT, \
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, \
                 data TEXT NOT NULL, PRIMARY KEY (message_id, ordinal));",
        )
        .unwrap();
        conn.execute("INSERT INTO session_v2 VALUES ('s1')", [])
            .unwrap();
        let insert_msg = |id: &str, kind: &str, seq: i64, data: Value| {
            conn.execute(
                "INSERT INTO session_message VALUES (?1, 's1', ?2, ?3, 1000, ?4)",
                rusqlite::params![id, kind, seq, data.to_string()],
            )
            .unwrap();
        };
        let insert_part = |msg: &str,
                           ordinal: i64,
                           kind: &str,
                           call_id: Option<&str>,
                           created: i64,
                           data: Value| {
            conn.execute(
                "INSERT INTO session_part VALUES (?1, 's1', ?2, ?3, ?4, ?5, ?5, ?6)",
                rusqlite::params![msg, ordinal, kind, call_id, created, data.to_string()],
            )
            .unwrap();
        };

        insert_msg("m1", "assistant", 1, json!({"content": [], "cost": 0}));
        insert_part(
            "m1",
            3,
            "text",
            None,
            1300,
            json!({"type": "text", "text": "Done"}),
        );
        insert_part(
            "m1",
            0,
            "reasoning",
            None,
            1050,
            json!({"type": "reasoning", "text": "Thinking"}),
        );
        insert_part(
            "m1",
            2,
            "tool",
            Some("call-invalid"),
            1200,
            json!({
                "type": "tool",
                "name": "invalid",
                "state": {
                    "status": "completed",
                    "input": {"tool": "edit", "error": "bad json"},
                    "content": []
                }
            }),
        );
        insert_part(
            "m1",
            1,
            "tool",
            Some("call-sub"),
            1100,
            json!({
                "type": "tool",
                "id": "call-sub",
                "name": "subagent",
                "time": {"created": 1150},
                "state": {
                    "status": "completed",
                    "input": {"prompt": "check"},
                    "metadata": {"sessionID": "child-1"}
                }
            }),
        );

        insert_msg(
            "m2",
            "assistant",
            2,
            json!({"content": [{"type": "text", "text": "Inline reply"}]}),
        );

        insert_msg(
            "m3",
            "assistant",
            3,
            json!({"content": [{"type": "text", "text": "Duplicate inline"}]}),
        );
        insert_part(
            "m3",
            0,
            "text",
            None,
            1400,
            json!({"type": "text", "text": "Authoritative part"}),
        );

        insert_msg(
            "m4",
            "model-switched",
            4,
            json!({"model": {"id": "m-new"}, "previous": {"id": "m-old"}}),
        );

        let row = v2_session_row("s1");
        let session = crate::providers::sqlite::build_session(
            &row,
            std::path::Path::new("opencode.db"),
            true,
            None,
        );
        let data = read(&conn, &session, &row).unwrap();
        assert_eq!(data.messages.len(), 4);

        let m1 = &data.messages[0];
        assert_eq!(m1.id, "m1");
        assert_eq!(m1.subagent_id.as_deref(), Some("child-1"));
        assert_eq!(m1.parts.len(), 4);
        assert!(matches!(
            &m1.parts[0],
            Part::Reasoning(part) if part.text == "Thinking" && part.time_created == 1050
        ));
        assert!(matches!(
            &m1.parts[1],
            Part::Tool(part) if part.tool == "subagent" && part.call_id == "call-sub" && part.time_created == 1150
        ));
        let Part::Tool(invalid_tool) = &m1.parts[2] else {
            panic!("expected invalid tool part");
        };
        assert_eq!(invalid_tool.call_id, "call-invalid");
        assert_eq!(invalid_tool.time_created, 1200);
        assert_eq!(invalid_tool.state["status"], "error");
        assert_eq!(invalid_tool.state["error"], "bad json");
        assert!(matches!(
            &m1.parts[3],
            Part::Text(part) if part.text == "Done" && part.time_created == 1300
        ));

        assert!(matches!(
            &data.messages[1].parts[..],
            [Part::Text(part)] if part.text == "Inline reply"
        ));
        assert!(matches!(
            &data.messages[2].parts[..],
            [Part::Text(part)] if part.text == "Authoritative part"
        ));
        assert_eq!(data.messages[3].role, "custom");
    }

    #[test]
    fn v2_facts_counts_session_part_visibility_accurately() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT);
             CREATE TABLE session_message (id TEXT, session_id TEXT, \
                 type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
             CREATE TABLE session_part (message_id TEXT NOT NULL, \
                 session_id TEXT NOT NULL, ordinal INTEGER NOT NULL, \
                 type TEXT NOT NULL, call_id TEXT, \
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, \
                 data TEXT NOT NULL, PRIMARY KEY (message_id, ordinal));
             INSERT INTO session_v2 VALUES ('s_visible'), ('s_hidden'), ('s_mixed');
             INSERT INTO session_message VALUES
                 ('m_vis', 's_visible', 'assistant', 1, 1000, '{\"content\":[],\"cost\":0}'),
                 ('m_hid', 's_hidden', 'assistant', 1, 1000, '{\"content\":[],\"cost\":0}'),
                 ('m_mix_1', 's_mixed', 'assistant', 1, 1000, '{\"content\":[{\"type\":\"text\",\"text\":\"inline\"}]}'),
                 ('m_mix_2', 's_mixed', 'assistant', 2, 1000, '{\"content\":[],\"cost\":0}'),
                 ('m_mix_3', 's_mixed', 'assistant', 3, 1000, '{\"content\":[{\"type\":\"text\",\"text\":\"ignored inline\"}],\"cost\":0}');
             INSERT INTO session_part VALUES
                 ('m_vis', 's_visible', 0, 'reasoning', NULL, 1001, 1001, '{\"type\":\"reasoning\",\"text\":\"\"}'),
                 ('m_vis', 's_visible', 1, 'text', NULL, 1002, 1002, '{\"type\":\"text\",\"text\":\"hello\"}'),
                 ('m_hid', 's_hidden', 0, 'reasoning', NULL, 1001, 1001, '{\"type\":\"reasoning\",\"text\":\"\"}'),
                 ('m_mix_2', 's_mixed', 0, 'tool', 'call-1', 1002, 1002, '{\"type\":\"tool\",\"id\":\"call-1\",\"name\":\"read\",\"state\":{\"status\":\"completed\"}}'),
                 ('m_mix_3', 's_mixed', 0, 'reasoning', NULL, 1003, 1003, '{\"type\":\"reasoning\",\"text\":\"\"}');",
        )
        .unwrap();
        let result =
            facts(&conn, "SELECT id FROM session_v2", &[], None).unwrap();
        assert_eq!(result.get("s_visible").map(|f| f.count), Some(1));
        assert!(!result.contains_key("s_hidden"));
        assert_eq!(result.get("s_mixed").map(|f| f.count), Some(2));
    }

    #[test]
    fn skips_t3_instruction_notices_and_strips_user_t3_wrappers() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT);
             CREATE TABLE session_message (id TEXT, session_id TEXT, \
                 type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
             INSERT INTO session_v2 VALUES ('s1');",
        )
        .unwrap();
        let reply =
            "Keep <t3_code_instructions>a</t3_code_instructions> in reply";
        let rows = [
            (
                "m1",
                "system",
                1_i64,
                json!({
                    "metadata": {
                        "notice": "instructions",
                        "instructionSources": ["api/t3-code"]
                    },
                    "text": "<runtime_info>T3</runtime_info>"
                }),
            ),
            (
                "m2",
                "user",
                2,
                json!({
                    "text": "<t3_code_instructions>mode</t3_code_instructions>\n\n\
                             <user_request>\nCheck OpenCode V2\n</user_request>\
                             <runtime_info>meta</runtime_info>"
                }),
            ),
            (
                "m3",
                "assistant",
                3,
                json!({"content": [{"type": "text", "text": reply}]}),
            ),
            (
                "m4",
                "user",
                4,
                json!({"text": "<t3_code_instructions>only</t3_code_instructions>"}),
            ),
            (
                "m5",
                "system",
                5,
                json!({
                    "metadata": {
                        "notice": "instructions",
                        "instructionSources": ["workspace/AGENTS.md"]
                    },
                    "description": "project rules",
                    "text": "Follow rules"
                }),
            ),
        ];
        for (id, kind, seq, data) in rows {
            conn.execute(
                "INSERT INTO session_message VALUES (?1, 's1', ?2, ?3, 1000, ?4)",
                rusqlite::params![id, kind, seq, data.to_string()],
            )
            .unwrap();
        }
        let fact_map =
            facts(&conn, "SELECT id FROM session_v2", &[], None).unwrap();
        let f = &fact_map["s1"];
        assert_eq!(f.count, 3);
        assert_eq!(f.title.as_deref(), Some("Check OpenCode V2"));

        let mut row = v2_session_row("s1");
        row["title"] =
            json!("<t3_code_instructions> ## T3 Code interaction mode");
        let session = crate::providers::sqlite::build_session(
            &row,
            std::path::Path::new("opencode.db"),
            true,
            Some(f),
        );
        assert_eq!(session.title, "Check OpenCode V2");

        let data = read(&conn, &session, &row).unwrap();
        assert_eq!(data.messages.len(), 3);
        assert_eq!(data.messages[0].id, "m2");
        assert_eq!(
            data.messages[0].parts[0].content(),
            Some("Check OpenCode V2")
        );
        assert_eq!(data.messages[1].id, "m3");
        assert_eq!(data.messages[1].parts[0].content(), Some(reply));
        assert_eq!(data.messages[2].id, "m5");
    }

    #[test]
    fn v2_read_remains_compatible_without_session_part_table() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT);
             CREATE TABLE session_message (id TEXT, session_id TEXT, \
                 type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
             INSERT INTO session_v2 VALUES ('s1');
             INSERT INTO session_message VALUES
                 ('m1', 's1', 'assistant', 1, 1000, '{\"content\":[{\"type\":\"text\",\"text\":\"legacy v2\"}]}');",
        )
        .unwrap();
        let row = v2_session_row("s1");
        let session = crate::providers::sqlite::build_session(
            &row,
            std::path::Path::new("opencode.db"),
            true,
            None,
        );
        let data = read(&conn, &session, &row).unwrap();
        assert_eq!(data.messages.len(), 1);
        assert!(matches!(
            &data.messages[0].parts[..],
            [Part::Text(part)] if part.text == "legacy v2"
        ));
    }

    #[test]
    fn v2_session_part_lookup_avoids_full_scan_without_session_id_index() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"CREATE TABLE session_v2 (id TEXT PRIMARY KEY);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT,
                 type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
             CREATE INDEX idx_sm_sid ON session_message(session_id);
             CREATE TABLE session_part (message_id TEXT NOT NULL,
                 session_id TEXT NOT NULL, ordinal INTEGER NOT NULL,
                 type TEXT NOT NULL, call_id TEXT,
                 time_created INTEGER NOT NULL,
                 data TEXT NOT NULL, PRIMARY KEY (message_id, ordinal));
             INSERT INTO session_v2 VALUES ('s1'), ('s2');
             INSERT INTO session_message VALUES
                 ('m1', 's1', 'assistant', 1, 1000, '{"content":[],"cost":0}'),
                 ('m2', 's2', 'assistant', 1, 1000, '{"content":[],"cost":0}');
             INSERT INTO session_part VALUES
                 ('m1', 's1', 0, 'text', NULL, 1001, '{"type":"text","text":"part-a"}'),
                 ('m1', 's1', 1, 'text', NULL, 1002, '{"type":"text","text":"part-b"}'),
                 ('m2', 's2', 0, 'text', NULL, 1001, '{"type":"text","text":"other"}');"#
        )
        .unwrap();
        assert_eq!(
            SessionPartLookup::detect(&conn).unwrap(),
            SessionPartLookup::ByMessageId
        );
        let row = v2_session_row("s1");
        let session = crate::providers::sqlite::build_session(
            &row,
            std::path::Path::new("opencode.db"),
            true,
            None,
        );
        let by_msg = read(&conn, &session, &row).unwrap();
        let scoped_facts = facts(
            &conn,
            "SELECT id FROM session_v2 WHERE id = ?",
            &[&"s1"],
            None,
        )
        .unwrap();
        assert_eq!(scoped_facts["s1"].count, 1);

        conn.execute("CREATE INDEX idx_sp_sid ON session_part(session_id)", [])
            .unwrap();
        assert_eq!(
            SessionPartLookup::detect(&conn).unwrap(),
            SessionPartLookup::BySessionId
        );
        let by_sid = read(&conn, &session, &row).unwrap();
        assert_eq!(
            serde_json::to_value(&by_msg).unwrap(),
            serde_json::to_value(&by_sid).unwrap()
        );
    }
}
