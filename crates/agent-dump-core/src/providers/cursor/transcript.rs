use crate::compat::value::{integer, integer_number, parse_json, text, truthy};
use crate::providers::contract::{MessageUsageSample, build_session_usage};
use crate::providers::cursor::{bubbles, composer, model, records};
use crate::providers::text::clean;
use crate::session::usage::{SessionUsage, UsageTotals};
use crate::session::{
    Message, Part, PlanPart, Session, SessionData, Stats, parse_timestamp,
};
use rusqlite::{Connection, Statement, types::ValueRef};
use serde_json::{Value, json};

pub fn read(
    connection: &Connection,
    session: &Session,
) -> crate::Result<SessionData> {
    let id = text(&session.source_metadata["composer_id"]);
    let composer = composer(connection, id)?.unwrap_or_default();
    let fallback = session.created_at.as_millisecond();
    let mut messages =
        messages(&bubbles(connection, id)?, model(&composer), fallback);
    let mut stats = Stats::default();
    for message in &messages {
        stats
            .add_tokens(&message.tokens["input"], &message.tokens["output"])?;
    }
    for (total, key) in [
        (&mut stats.total_input_tokens, "inputTokenCount"),
        (&mut stats.total_output_tokens, "outputTokenCount"),
    ] {
        if total.as_i64() == Some(0) {
            *total = integer_number(&composer[key]);
        }
    }
    messages.extend(subagents(connection, &composer, fallback)?);
    crate::providers::text::clean_messages(&mut messages);
    stats.message_count = messages.len();
    for (source, target) in [
        ("contextTokensUsed", "context_tokens_used"),
        ("contextTokenLimit", "context_token_limit"),
        ("contextUsagePercent", "context_usage_percent"),
    ] {
        stats.extra.insert(
            target.into(),
            session.source_metadata["usage_data"][source].clone(),
        );
    }
    let mut data = session.payload(messages, stats);
    if session.directory.is_empty() {
        data.directory = Value::Null;
    }
    data.metadata = Some(json!({ "composer_id": id }));
    Ok(data)
}

pub fn read_usages_bulk(
    connection: &Connection,
    sessions: &[&Session],
) -> crate::Result<Vec<crate::Result<SessionUsage>>> {
    let mut composer_stmt =
        connection.prepare("SELECT value FROM cursorDiskKV WHERE key = ?")?;
    let mut bubble_stmt = connection.prepare(
        "SELECT rowid, value FROM cursorDiskKV WHERE key >= ? AND key < ?",
    )?;
    let mut out = Vec::with_capacity(sessions.len());
    for session in sessions {
        if !session.subtargets.is_empty() {
            out.push(read(connection, session).map(|data| {
                SessionUsage::from_session_data(&data, &session.model)
            }));
            continue;
        }
        out.push(read_usage_single(
            &mut composer_stmt,
            &mut bubble_stmt,
            session,
        ));
    }
    Ok(out)
}

struct ComposerUsageMeta {
    model_config_name: Option<String>,
    model: Option<String>,
    input_token_count: u64,
    output_token_count: u64,
}

impl ComposerUsageMeta {
    fn resolved_model(&self) -> Option<&str> {
        self.model_config_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.model.as_deref().filter(|s| !s.is_empty()))
    }
}

struct U64TokenSeed;
impl<'de> serde::de::DeserializeSeed<'de> for U64TokenSeed {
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
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_i64<E>(self, v: i64) -> Result<u64, E> {
                Ok(u64::try_from(v).unwrap_or(0))
            }

            fn visit_u64<E>(self, v: u64) -> Result<u64, E> {
                Ok(v)
            }

            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "Matches integer_number truncation for non-negative finite token counts"
            )]
            fn visit_f64<E>(self, v: f64) -> Result<u64, E> {
                Ok(if v.is_finite() && v >= 0.0 {
                    v.trunc() as u64
                } else {
                    0
                })
            }

            fn visit_str<E>(self, s: &str) -> Result<u64, E> {
                let n = integer_number(&Value::String(s.to_owned()));
                Ok(n.as_u64().unwrap_or(0))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<u64, A::Error> {
                let mut raw_num: Option<String> = None;
                let mut entries = 0usize;
                while let Some(key) =
                    map.next_key_seed(crate::providers::serde_stream::KeySeed)?
                {
                    entries += 1;
                    if entries == 1 && key == "$serde_json::private::Number" {
                        raw_num = Some(
                            map.next_value_seed(
                                crate::providers::serde_stream::KeySeed,
                            )?
                            .into_owned(),
                        );
                    } else {
                        raw_num = None;
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                if entries == 1
                    && let Some(raw) = raw_num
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
                        reason = "Matches integer_number truncation for non-negative finite floats"
                    )]
                    if let Ok(f) = raw.parse::<f64>()
                        && f.is_finite()
                        && f >= 0.0
                    {
                        return Ok(f.trunc() as u64);
                    }
                }
                Ok(0)
            }

            fn visit_bool<E>(self, _: bool) -> Result<u64, E> {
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

struct TokenCountPairSeed;
impl<'de> serde::de::DeserializeSeed<'de> for TokenCountPairSeed {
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
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<(u64, u64), A::Error> {
                let mut input = 0_u64;
                let mut output = 0_u64;
                while let Some(key) =
                    map.next_key_seed(crate::providers::serde_stream::KeySeed)?
                {
                    match key.as_ref() {
                        "inputTokens" => {
                            input = map.next_value_seed(U64TokenSeed)?;
                        }
                        "outputTokens" => {
                            output = map.next_value_seed(U64TokenSeed)?;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok((input, output))
            }

            crate::providers::serde_stream::ignore_other!(
                (0, 0),
                int,
                bool,
                str,
                seq
            );
        }
        deserializer.deserialize_any(V)
    }
}

fn composer_usage_meta_from_slice(bytes: &[u8]) -> Option<ComposerUsageMeta> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = ComposerUsageMeta;

        fn expecting(
            &self,
            formatter: &mut std::fmt::Formatter<'_>,
        ) -> std::fmt::Result {
            formatter.write_str("a composerData JSON object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<ComposerUsageMeta, A::Error> {
            let mut out = ComposerUsageMeta {
                model_config_name: None,
                model: None,
                input_token_count: 0,
                output_token_count: 0,
            };
            while let Some(key) =
                map.next_key_seed(crate::providers::serde_stream::KeySeed)?
            {
                match key.as_ref() {
                    "modelConfig" => {
                        out.model_config_name =
                            map.next_value_seed(ModelNameSeed)?;
                    }
                    "model" => {
                        out.model = map
                            .next_value_seed(
                                crate::providers::serde_stream::OptStrSeed,
                            )?
                            .map(std::borrow::Cow::into_owned);
                    }
                    "inputTokenCount" => {
                        out.input_token_count =
                            map.next_value_seed(U64TokenSeed)?;
                    }
                    "outputTokenCount" => {
                        out.output_token_count =
                            map.next_value_seed(U64TokenSeed)?;
                    }
                    _ => {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
            }
            Ok(out)
        }
    }

    if let Ok(text_str) = std::str::from_utf8(bytes) {
        let trimmed = text_str.trim_start_matches([' ', '\t', '\n', '\r']);
        if !trimmed.starts_with('{') {
            return None;
        }
        let mut de = serde_json::Deserializer::from_str(trimmed);
        if let Ok(meta) = serde::Deserializer::deserialize_map(&mut de, Visitor)
            && de.end().is_ok()
        {
            return Some(meta);
        }
    }
    let val = crate::compat::json::from_slice(bytes)
        .ok()
        .filter(Value::is_object)?;
    Some(ComposerUsageMeta {
        model_config_name: val["modelConfig"]["modelName"]
            .as_str()
            .map(str::to_owned),
        model: val["model"].as_str().map(str::to_owned),
        input_token_count: integer_number(&val["inputTokenCount"])
            .as_u64()
            .unwrap_or(0),
        output_token_count: integer_number(&val["outputTokenCount"])
            .as_u64()
            .unwrap_or(0),
    })
}

struct BubbleUsageItem {
    rowid: i64,
    is_internal: bool,
    model: Option<String>,
    has_visible: bool,
    input_tokens: u64,
    output_tokens: u64,
}

fn bubble_usage_item_from_slice(
    rowid: i64,
    bytes: &[u8],
) -> Option<BubbleUsageItem> {
    struct Visitor {
        rowid: i64,
    }
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = BubbleUsageItem;

        fn expecting(
            &self,
            formatter: &mut std::fmt::Formatter<'_>,
        ) -> std::fmt::Result {
            formatter.write_str("a bubble JSON object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<BubbleUsageItem, A::Error> {
            let mut is_internal = false;
            let mut model = None;
            let mut has_text = false;
            let mut has_tool = false;
            let mut input_tokens = 0_u64;
            let mut output_tokens = 0_u64;
            while let Some(key) =
                map.next_key_seed(crate::providers::serde_stream::KeySeed)?
            {
                match key.as_ref() {
                    "eventType" | "kind" | "subtype" | "name" => {
                        if let Some(s) = map.next_value_seed(
                            crate::providers::serde_stream::OptStrSeed,
                        )? && internal_str(&s)
                        {
                            is_internal = true;
                        }
                    }
                    "modelInfo" => {
                        model = map.next_value_seed(ModelNameSeed)?;
                    }
                    "text" => {
                        if let Some(s) = map.next_value_seed(
                            crate::providers::serde_stream::OptStrSeed,
                        )? {
                            has_text = !clean(&s).is_empty();
                        }
                    }
                    "toolFormerData" => {
                        has_tool =
                            map.next_value_seed(ToolFormerHasToolSeed)?;
                    }
                    "tokenCount" => {
                        (input_tokens, output_tokens) =
                            map.next_value_seed(TokenCountPairSeed)?;
                    }
                    _ => {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
            }
            Ok(BubbleUsageItem {
                rowid: self.rowid,
                is_internal,
                model,
                has_visible: has_text || has_tool,
                input_tokens,
                output_tokens,
            })
        }
    }

    if let Ok(text_str) = std::str::from_utf8(bytes) {
        let trimmed = text_str.trim_start_matches([' ', '\t', '\n', '\r']);
        if !trimmed.starts_with('{') {
            return None;
        }
        let mut de = serde_json::Deserializer::from_str(trimmed);
        if let Ok(item) =
            serde::Deserializer::deserialize_map(&mut de, Visitor { rowid })
            && de.end().is_ok()
        {
            return Some(item);
        }
    }
    let val = crate::compat::json::from_slice(bytes)
        .ok()
        .filter(Value::is_object)?;
    let is_internal = ["eventType", "kind", "subtype", "name"]
        .iter()
        .any(|field| internal(&val[field]));
    let bubble_model = text(&val["modelInfo"]["modelName"]);
    let has_text = !clean(text(&val["text"])).is_empty();
    Some(BubbleUsageItem {
        rowid,
        is_internal,
        model: (!bubble_model.is_empty()).then(|| bubble_model.to_owned()),
        has_visible: has_text || has_tool(&val["toolFormerData"]),
        input_tokens: integer_number(&val["tokenCount"]["inputTokens"])
            .as_u64()
            .unwrap_or(0),
        output_tokens: integer_number(&val["tokenCount"]["outputTokens"])
            .as_u64()
            .unwrap_or(0),
    })
}

fn read_usage_single(
    composer_stmt: &mut Statement<'_>,
    bubble_stmt: &mut Statement<'_>,
    session: &Session,
) -> crate::Result<SessionUsage> {
    let id = text(&session.source_metadata["composer_id"]);
    let composer_key = format!("composerData:{id}");
    let composer_meta = {
        let mut rows = composer_stmt.query([&composer_key])?;
        match rows.next()? {
            Some(row) => match row.get_ref(0)? {
                ValueRef::Text(b) | ValueRef::Blob(b) => {
                    composer_usage_meta_from_slice(b)
                }
                _ => None,
            },
            None => None,
        }
    };
    let start = format!("bubbleId:{id}:");
    let end = format!("bubbleId:{id};");
    let mut rows = bubble_stmt.query([&start, &end])?;
    let mut items = Vec::new();
    let mut prev_rowid = i64::MIN;
    let mut sorted = true;
    while let Some(row) = rows.next()? {
        let rowid: i64 = row.get(0)?;
        if rowid < prev_rowid {
            sorted = false;
        }
        prev_rowid = rowid;
        let (ValueRef::Text(bytes) | ValueRef::Blob(bytes)) = row.get_ref(1)?
        else {
            continue;
        };
        if let Some(item) = bubble_usage_item_from_slice(rowid, bytes) {
            items.push(item);
        }
    }
    if !sorted {
        items.sort_by_key(|item| item.rowid);
    }

    let mut active = composer_meta
        .as_ref()
        .and_then(ComposerUsageMeta::resolved_model)
        .map(str::to_owned);
    let mut total_input = 0_u64;
    let mut total_output = 0_u64;
    let mut message_count = 0_usize;
    let mut samples = Vec::new();
    for item in items {
        if item.is_internal {
            continue;
        }
        if let Some(m) = item.model {
            active = Some(m);
        }
        if !item.has_visible {
            continue;
        }
        message_count += 1;
        total_input = total_input.saturating_add(item.input_tokens);
        total_output = total_output.saturating_add(item.output_tokens);
        let msg_total = item.input_tokens.saturating_add(item.output_tokens);
        if msg_total > 0 {
            samples.push(MessageUsageSample {
                model: active.clone(),
                input_tokens: item.input_tokens,
                output_tokens: item.output_tokens,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                total_tokens: msg_total,
                cost_usd: Some(0.0),
            });
        }
    }
    if let Some(meta) = composer_meta {
        if total_input == 0 {
            total_input = meta.input_token_count;
        }
        if total_output == 0 {
            total_output = meta.output_token_count;
        }
    }
    let totals = UsageTotals {
        messages: message_count,
        input_tokens: total_input,
        output_tokens: total_output,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        total_tokens: total_input.saturating_add(total_output),
        recorded_cost_usd: None,
    };
    Ok(build_session_usage(totals, &samples, &session.model))
}

pub struct Summary {
    pub message_count: usize,
    pub fallback_title: Option<String>,
    pub first_model: Option<String>,
}

pub struct BubbleMeta {
    pub rowid: i64,
    pub is_internal: bool,
    pub model: Option<String>,
    pub has_visible: bool,
    pub title_candidate: Option<String>,
    pub request_id: Option<String>,
}

pub struct SummaryBuilder {
    active_model: Option<String>,
    message_count: usize,
    fallback_title: Option<String>,
    needs_title: bool,
    first_model: Option<String>,
}

impl SummaryBuilder {
    pub fn new(model: Option<&str>, needs_title: bool) -> Self {
        Self {
            active_model: model.map(str::to_owned),
            message_count: 0,
            fallback_title: None,
            needs_title,
            first_model: None,
        }
    }

    pub fn push_meta(&mut self, bubble: &BubbleMeta) {
        if bubble.is_internal {
            return;
        }
        if let Some(bubble_model) = &bubble.model {
            self.active_model = Some(bubble_model.clone());
        }
        if !bubble.has_visible {
            return;
        }
        self.message_count += 1;
        if self.first_model.is_none()
            && let Some(active) = &self.active_model
        {
            self.first_model = Some(active.clone());
        }
        if self.needs_title
            && self.fallback_title.is_none()
            && let Some(title) = &bubble.title_candidate
        {
            self.fallback_title = Some(title.clone());
        }
    }

    pub fn finish(self) -> Summary {
        Summary {
            message_count: self.message_count,
            fallback_title: self.fallback_title,
            first_model: self.first_model,
        }
    }
}

pub fn bubble_meta_from_slice(
    rowid: i64,
    bytes: &[u8],
    needs_title: bool,
) -> Option<BubbleMeta> {
    if let Ok(text_str) = std::str::from_utf8(bytes) {
        let trimmed = text_str.trim_start_matches([' ', '\t', '\n', '\r']);
        if !trimmed.starts_with('{') {
            return None;
        }
        let mut de = serde_json::Deserializer::from_str(trimmed);
        if let Ok(meta) = serde::Deserializer::deserialize_map(
            &mut de,
            BubbleMetaVisitor { rowid, needs_title },
        ) && de.end().is_ok()
        {
            return Some(meta);
        }
    }
    let bubble = crate::compat::json::from_slice(bytes)
        .ok()
        .filter(Value::is_object)?;
    Some(bubble_meta_from_value(rowid, &bubble, needs_title))
}

fn bubble_meta_from_value(
    rowid: i64,
    bubble: &Value,
    needs_title: bool,
) -> BubbleMeta {
    let is_internal = ["eventType", "kind", "subtype", "name"]
        .iter()
        .any(|field| internal(&bubble[field]));
    let bubble_model = text(&bubble["modelInfo"]["modelName"]);
    let model = (!bubble_model.is_empty()).then(|| bubble_model.to_owned());
    let body = clean(text(&bubble["text"]));
    let has_text = !body.is_empty();
    let is_assistant = bubble["type"].as_f64() == Some(2.0);
    let title_candidate = (needs_title && has_text && !is_assistant)
        .then(|| super::title_line(&body))
        .flatten();
    let request_id = bubble["requestId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    BubbleMeta {
        rowid,
        is_internal,
        model,
        has_visible: has_text || has_tool(&bubble["toolFormerData"]),
        title_candidate,
        request_id,
    }
}

struct ModelNameSeed;
impl<'de> serde::de::DeserializeSeed<'de> for ModelNameSeed {
    type Value = Option<String>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<String>;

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
                let mut model_name = None;
                while let Some(key) =
                    map.next_key_seed(crate::providers::serde_stream::KeySeed)?
                {
                    if key.as_ref() == "modelName" {
                        if let Some(s) = map.next_value_seed(
                            crate::providers::serde_stream::OptStrSeed,
                        )? && !s.is_empty()
                        {
                            model_name = Some(s.into_owned());
                        }
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(model_name)
            }

            crate::providers::serde_stream::ignore_other!(
                None, int, bool, str, seq
            );
        }
        deserializer.deserialize_any(V)
    }
}

struct IsAssistantTypeSeed;
impl<'de> serde::de::DeserializeSeed<'de> for IsAssistantTypeSeed {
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

            fn visit_i64<E>(self, v: i64) -> Result<bool, E> {
                Ok(v == 2)
            }

            fn visit_u64<E>(self, v: u64) -> Result<bool, E> {
                Ok(v == 2)
            }

            #[allow(
                clippy::float_cmp,
                reason = "Matches JSON numeric check `bubble[\"type\"].as_f64() == Some(2.0)`"
            )]
            fn visit_f64<E>(self, v: f64) -> Result<bool, E> {
                Ok(v == 2.0)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<bool, A::Error> {
                let mut is_two = false;
                let mut entries = 0usize;
                while let Some(key) =
                    map.next_key_seed(crate::providers::serde_stream::KeySeed)?
                {
                    entries += 1;
                    if entries == 1 && key == "$serde_json::private::Number" {
                        let raw = map.next_value_seed(
                            crate::providers::serde_stream::KeySeed,
                        )?;
                        is_two = raw.parse::<f64>().ok() == Some(2.0);
                    } else {
                        is_two = false;
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(entries == 1 && is_two)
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
        }
        deserializer.deserialize_any(V)
    }
}

struct CreatePlanParamsSeed;
impl<'de> serde::de::DeserializeSeed<'de> for CreatePlanParamsSeed {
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

            fn visit_str<E>(self, raw: &str) -> Result<bool, E> {
                if raw.is_empty() || !raw.contains("\"plan\"") {
                    return Ok(true);
                }
                let Ok(parsed) = crate::compat::json::from_str(raw) else {
                    return Ok(true);
                };
                let plan = js_string(&parsed["plan"]);
                if !plan.trim().is_empty() {
                    return Ok(!clean(plan.trim()).is_empty());
                }
                Ok(true)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<bool, A::Error> {
                let mut visible = true;
                while let Some(key) =
                    map.next_key_seed(crate::providers::serde_stream::KeySeed)?
                {
                    if key.as_ref() == "plan" {
                        let plan_value: Value = map.next_value()?;
                        let plan = js_string(&plan_value);
                        if !plan.trim().is_empty() {
                            visible = !clean(plan.trim()).is_empty();
                        }
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(visible)
            }

            crate::providers::serde_stream::ignore_other!(true, int, bool, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct ToolFormerHasToolSeed;
impl<'de> serde::de::DeserializeSeed<'de> for ToolFormerHasToolSeed {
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

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<bool, A::Error> {
                let mut name: Option<String> = None;
                let mut create_plan_visible = true;
                while let Some(key) =
                    map.next_key_seed(crate::providers::serde_stream::KeySeed)?
                {
                    match key.as_ref() {
                        "name" => {
                            name = map
                                .next_value_seed(
                                    crate::providers::serde_stream::OptStrSeed,
                                )?
                                .filter(|s| !s.is_empty())
                                .map(std::borrow::Cow::into_owned);
                        }
                        "params" => {
                            if name
                                .as_deref()
                                .is_some_and(|n| n != "create_plan")
                            {
                                map.next_value::<serde::de::IgnoredAny>()?;
                            } else {
                                create_plan_visible =
                                    map.next_value_seed(CreatePlanParamsSeed)?;
                            }
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(match name.as_deref() {
                    None => false,
                    Some("create_plan") => create_plan_visible,
                    Some(_) => true,
                })
            }

            crate::providers::serde_stream::ignore_other!(
                false, int, bool, str, seq
            );
        }
        deserializer.deserialize_any(V)
    }
}

struct BubbleMetaVisitor {
    rowid: i64,
    needs_title: bool,
}

impl<'de> serde::de::Visitor<'de> for BubbleMetaVisitor {
    type Value = BubbleMeta;

    fn expecting(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str("a bubble JSON object")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        let mut is_internal = false;
        let mut model = None;
        let mut has_text = false;
        let mut title_candidate = None;
        let mut has_tool = false;
        let mut is_assistant = false;
        let mut request_id = None;

        while let Some(key) =
            map.next_key_seed(crate::providers::serde_stream::KeySeed)?
        {
            match key.as_ref() {
                "requestId" => {
                    request_id = map
                        .next_value_seed(
                            crate::providers::serde_stream::OptStrSeed,
                        )?
                        .filter(|s| !s.is_empty())
                        .map(std::borrow::Cow::into_owned);
                }
                "eventType" | "kind" | "subtype" | "name" => {
                    if let Some(s) = map.next_value_seed(
                        crate::providers::serde_stream::OptStrSeed,
                    )? && internal_str(&s)
                    {
                        is_internal = true;
                    }
                }
                "modelInfo" => {
                    model = map.next_value_seed(ModelNameSeed)?;
                }
                "text" => {
                    if let Some(s) = map.next_value_seed(
                        crate::providers::serde_stream::OptStrSeed,
                    )? {
                        let body = clean(&s);
                        has_text = !body.is_empty();
                        title_candidate = (self.needs_title && has_text)
                            .then(|| super::title_line(&body))
                            .flatten();
                    }
                }
                "type" => {
                    is_assistant = map.next_value_seed(IsAssistantTypeSeed)?;
                }
                "toolFormerData" => {
                    has_tool = map.next_value_seed(ToolFormerHasToolSeed)?;
                }
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }

        if is_assistant {
            title_candidate = None;
        }

        Ok(BubbleMeta {
            rowid: self.rowid,
            is_internal,
            model,
            has_visible: has_text || has_tool,
            title_candidate,
            request_id,
        })
    }
}

fn internal_str(raw: &str) -> bool {
    if raw.is_empty() {
        return false;
    }
    let mut normalized = String::new();
    let mut separator = false;
    for character in raw.trim().to_lowercase().chars() {
        if matches!(character, '_' | '-') {
            if !separator {
                normalized.push(' ');
            }
            separator = true;
        } else {
            normalized.push(character);
            separator = false;
        }
    }
    matches!(
        normalized.as_str(),
        "progress"
            | "file history snapshot"
            | "queue operation"
            | "last prompt"
    )
}

fn has_tool(data: &Value) -> bool {
    let name = text(&data["name"]);
    if name.is_empty() {
        return false;
    }
    if name != "create_plan" {
        return true;
    }
    let params = &data["params"];
    let parsed;
    let plan_value = match params.as_str() {
        _ if !truthy(params) => &Value::Null,
        Some(raw) => match crate::compat::json::from_str(raw) {
            Ok(value) => {
                parsed = value;
                &parsed["plan"]
            }
            Err(_) => &Value::Null,
        },
        None => &params["plan"],
    };
    let plan = js_string(plan_value);
    if !plan.trim().is_empty() {
        return !clean(plan.trim()).is_empty();
    }
    true
}

pub fn messages(
    bubbles: &[(String, Value)],
    model: Option<&str>,
    fallback: i64,
) -> Vec<Message> {
    let mut active = model.map(str::to_owned);
    let mut result = Vec::new();
    for (id, bubble) in bubbles {
        if ["eventType", "kind", "subtype", "name"]
            .iter()
            .any(|field| internal(&bubble[field]))
        {
            continue;
        }
        let model = text(&bubble["modelInfo"]["modelName"]);
        if !model.is_empty() {
            active = Some(model.to_owned());
        }
        let (time, inferred) =
            bubble_time(bubble).map_or((fallback, true), |time| (time, false));
        let mut parts = Vec::new();
        let body = clean(text(&bubble["text"]));
        if !body.is_empty() {
            parts.push(Part::text(body, time));
        }
        parts.extend(tool(&bubble["toolFormerData"], time));
        if parts.is_empty() {
            continue;
        }
        let role = if bubble["type"].as_f64() == Some(2.0) {
            "assistant"
        } else {
            "user"
        };
        let tool = parts.iter().any(|part| matches!(part, Part::Tool(_)));
        let mut message = Message::new(id.clone(), role, time, parts);
        message.inferred_time = inferred;
        message.agent = Some("cursor".into());
        message.model = active.clone().map(Value::String);
        if role == "assistant" && tool {
            message.mode = Some("tool".into());
        }
        message.tokens = serde_json::Map::from_iter([
            (
                "input".into(),
                integer_number(&bubble["tokenCount"]["inputTokens"]).into(),
            ),
            (
                "output".into(),
                integer_number(&bubble["tokenCount"]["outputTokens"]).into(),
            ),
        ]);
        result.push(message);
    }
    result
}

fn internal(value: &Value) -> bool {
    internal_str(text(value))
}

fn tool_name(name: &str) -> &str {
    match name {
        "read_file_v2" => "read",
        "edit_file_v2" => "edit",
        "run_terminal_command_v2" => "bash",
        "ripgrep_raw_search" => "grep",
        "glob_file_search" => "glob",
        _ => name,
    }
}

fn tool(data: &Value, time: i64) -> Option<Part> {
    let name = text(&data["name"]);
    if name.is_empty() {
        return None;
    }
    let status = match text(&data["status"]) {
        "completed" => "completed",
        "error" | "failed" => "error",
        _ => "running",
    };
    let params = &data["params"];
    let input = match params.as_str() {
        _ if !truthy(params) => Value::Null,
        Some(raw) => crate::compat::json::from_str(raw)
            .unwrap_or_else(|_| json!({ "_raw": raw })),
        None => params.clone(),
    };
    let output = parse_json(&data["result"]);
    let error = if status == "error" {
        ["error", "message", "stderr"]
            .iter()
            .map(|key| &output[key])
            .find(|value| !value.is_null())
            .unwrap_or(&output)
            .clone()
    } else {
        Value::Null
    };
    if name == "create_plan" {
        let plan = js_string(&input["plan"]);
        if !plan.trim().is_empty() {
            let plan = clean(plan.trim());
            return (!plan.is_empty()).then(|| {
                Part::Plan(PlanPart {
                    input: plan,
                    output: Value::Null,
                    approval_status: if status == "completed" {
                        "success"
                    } else {
                        "fail"
                    }
                    .into(),
                    time_created: time,
                })
            });
        }
    }
    let name = if name == "create_plan" {
        "plan"
    } else {
        tool_name(name)
    };
    Some(Part::tool(
        name,
        text(&data["toolCallId"]),
        json!({"status":status,"input":input,"output":output,"error":error}),
        time,
    ))
}

fn subagents(
    connection: &Connection,
    composer: &Value,
    fallback: i64,
) -> crate::Result<Vec<Message>> {
    let mut result = Vec::new();
    for info in composer["subagentInfos"].as_array().into_iter().flatten() {
        let id = text(&info["id"]);
        if id.is_empty() {
            continue;
        }
        let Some(bubble) = records(
            connection,
            "SELECT key, value FROM cursorDiskKV WHERE key = ?",
            &[&format!("bubble:{id}")],
        )?
        .into_iter()
        .find_map(|(_, value)| value) else {
            continue;
        };
        let nickname = [&info["nickname"], &info["title"]]
            .into_iter()
            .find_map(Value::as_str);
        for chat in bubble["chatMessages"].as_array().into_iter().flatten() {
            let role = match text(&chat["role"]).trim().to_lowercase().as_str()
            {
                "user" => "user",
                "assistant" => "assistant",
                _ => continue,
            };
            let (time, inferred) = ["createdAt", "timestamp"]
                .iter()
                .map(|key| &chat[key])
                .find(|value| value.as_f64().is_some_and(|time| time > 0.0))
                .map_or((fallback, true), |time| (integer(time), false));
            let mut parts = Vec::new();
            let body = clean(text(&chat["text"]));
            if !body.is_empty() {
                parts.push(Part::text(body, time));
            }
            if role == "assistant" {
                parts.extend(
                    chat["actions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|action| {
                            !internal(&action["type"])
                                && !internal(&action["tool"])
                        })
                        .filter_map(|action| action_part(action, time)),
                );
            }
            if parts.is_empty() {
                continue;
            }
            let mut message = Message::new(
                format!("subagent:{id}:{}", result.len()),
                role,
                time,
                parts,
            );
            message.inferred_time = inferred;
            message.agent = Some("cursor".into());
            message.subagent_id = Some(id.into());
            message.nickname = nickname.map(str::to_owned);
            result.push(message);
        }
    }
    Ok(result)
}

fn action_part(action: &Value, time: i64) -> Option<Part> {
    let tool = text(&action["tool"]);
    let terminal = tool == "run_terminal_command_v2";
    if !terminal && (tool.is_empty() || action["type"] != "tool") {
        return None;
    }
    let state = &action["state"];
    let input = state
        .get("input")
        .or_else(|| state.get("arguments"))
        .or_else(|| action.get("input"))
        .cloned()
        .unwrap_or_default();
    let output = state
        .get("output")
        .or_else(|| state.get("result"))
        .cloned()
        .or_else(|| {
            action.get("output").map(|value| {
                let parts = output_parts(value, 0);
                if parts.is_empty() {
                    value.clone()
                } else {
                    Value::Array(parts)
                }
            })
        });
    let error = state.get("error").cloned().unwrap_or_default();
    let status = match text(&state["status"]) {
        "running" => "running",
        "completed" | "success" => "completed",
        "error" => "error",
        _ if !error.is_null() => "error",
        _ if output.is_some() => "completed",
        _ => "running",
    };
    let mut metadata = state
        .get("metadata")
        .filter(|value| !value.is_null())
        .or_else(|| state.get("meta"))
        .cloned()
        .unwrap_or_default();
    let extras: serde_json::Map<_, _> = state
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| {
            ![
                "status",
                "input",
                "arguments",
                "output",
                "result",
                "error",
                "metadata",
                "meta",
            ]
            .contains(&key.as_str())
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if !extras.is_empty() {
        let mut merged = metadata.as_object().cloned().unwrap_or_default();
        merged.extend(extras);
        metadata = Value::Object(merged);
    }
    let mut state = json!({
        "status": status,
        "input": input,
        "output": output,
        "error": error,
        "metadata": metadata,
    });
    let (call_id, title) = if terminal {
        let command = js_string(&action["input"]["command"]);
        let description =
            clean(&js_string(&action["input"]["commandDescription"]));
        state["output"] = Value::Array(match action["output"].as_str() {
            Some(text) => {
                vec![json!({"type":"text","text":text,"time_created":time})]
            }
            None => output_parts(&action["output"], time),
        });
        let title = if description.is_empty() {
            let short: Vec<_> = command.encode_utf16().take(60).collect();
            format!("bash: {}", String::from_utf16_lossy(&short))
        } else {
            description
        };
        state["input"] = json!({ "command": command });
        (String::new(), title)
    } else {
        (
            format!(
                "{}:{}",
                text(&action["type"]),
                js_string(&action["input"]["id"])
            ),
            tool_name(tool).to_owned(),
        )
    };
    let mut part = Part::tool(tool_name(tool), &call_id, state, time);
    if let Part::Tool(tool) = &mut part {
        tool.title = title;
    }
    Some(part)
}

fn output_parts(value: &Value, time: i64) -> Vec<Value> {
    let (items, array) = match value {
        Value::Array(items) => (items.as_slice(), true),
        _ => (std::slice::from_ref(value), false),
    };
    items
        .iter()
        .filter_map(|item| {
            let body = match item {
                Value::Null => return None,
                Value::String(text) => text.clone(),
                Value::Object(_) if array => ["text", "content"]
                    .iter()
                    .map(|key| &item[key])
                    .find(|value| !value.is_null())
                    .map(js_string)
                    .unwrap_or_default(),
                _ if array => return None,
                _ => js_string(item),
            };
            let body = clean(&body);
            (!body.is_empty())
                .then(|| json!({"type":"text","text":body,"time_created":time}))
        })
        .collect()
}

// Mirrors JavaScript `String(value)`, which CodeSesh inherited for tool text.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Object(_) => "[object Object]".into(),
        Value::Array(items) => {
            items.iter().map(js_string).collect::<Vec<_>>().join(",")
        }
        _ => value.to_string(),
    }
}

fn bubble_time(bubble: &Value) -> Option<i64> {
    if let Some(time) = bubble["createdAt"].as_str().and_then(parse_timestamp) {
        return Some(time.as_millisecond());
    }
    ["clientRpcSendTime", "clientSettleTime", "clientEndTime"]
        .iter()
        .map(|name| &bubble["timingInfo"][name])
        .find(|value| crate::providers::desktop::timestamp(value).is_some())
        .map(integer)
}
