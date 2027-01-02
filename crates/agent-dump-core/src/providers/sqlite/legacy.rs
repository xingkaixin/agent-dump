use crate::compat::value::{float, integer, json_object, string, text};
use crate::providers::contract::{
    DiagnosticSink, MessageUsageSample, RecoverableDiagnostic,
    build_session_usage,
};
use crate::providers::serde_stream::{KeySeed, OptStrSeed};
use crate::providers::sqlite::Facts;
use crate::providers::sqlite::connection::{
    ContentHash, Hasher64, has_column, rows,
};
use crate::providers::text::clean;
use crate::session::usage::{SessionUsage, UsageTotals};
use crate::session::{
    ImagePart, Message, Part, PlanPart, Session, SessionData, Stats, StepPart,
    TextPart, ToolPart, UnknownPart,
};
use rusqlite::{Connection, ToSql, types::ValueRef};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

struct LegacyMsgUsage {
    id: String,
    model: Option<String>,
    cost: f64,
    tokens: Map<String, Value>,
    is_user: bool,
}

fn load_legacy_usage_messages(
    connection: &Connection,
    unique_ids: &[&str],
    fallback_sessions: &mut HashSet<String>,
) -> crate::Result<HashMap<String, Vec<LegacyMsgUsage>>> {
    let mut msgs_by_session: HashMap<String, Vec<LegacyMsgUsage>> =
        HashMap::new();
    for chunk in unique_ids.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let mut stmt = connection.prepare(&format!(
            "SELECT id, session_id, \
             CASE WHEN typeof(data) = 'text' THEN data END AS data \
             FROM message WHERE session_id IN ({ph}) \
             ORDER BY session_id, time_created ASC"
        ))?;
        let mut qrows = stmt.query(params.as_slice())?;
        while let Some(r) = qrows.next()? {
            let sid = match r.get_ref(1)? {
                ValueRef::Text(b) => {
                    std::borrow::Cow::Borrowed(std::str::from_utf8(b)?)
                }
                other => std::borrow::Cow::Owned(value_ref_to_string(other)),
            };
            if fallback_sessions.contains(sid.as_ref()) {
                continue;
            }
            let ValueRef::Text(bytes) = r.get_ref(2)? else {
                fallback_sessions.insert(sid.into_owned());
                continue;
            };
            let Some(data) = crate::compat::json::from_slice(bytes)
                .ok()
                .filter(Value::is_object)
            else {
                fallback_sessions.insert(sid.into_owned());
                continue;
            };
            if internal(&data["type"]) {
                continue;
            }
            let tokens = object(&data["tokens"]);
            let cost = float(&data["cost"]);
            let cache = tokens.get("cache").unwrap_or(&Value::Null);
            let positive = |v: &Value| v.as_f64().is_some_and(|n| n > 0.0);
            let has_usage = cost > 0.0
                || tokens.get("input").is_some_and(positive)
                || tokens.get("input_tokens").is_some_and(positive)
                || tokens.get("output").is_some_and(positive)
                || tokens.get("output_tokens").is_some_and(positive)
                || tokens.get("reasoning").is_some_and(positive)
                || tokens.get("total").is_some_and(positive)
                || positive(&cache["read"])
                || positive(&cache["write"]);
            if !has_usage {
                continue;
            }
            let id = value_ref_to_string(r.get_ref(0)?);
            let model = data["modelID"].as_str().map(str::to_owned);
            let is_user = data["role"] == "user";
            msgs_by_session.entry(sid.into_owned()).or_default().push(
                LegacyMsgUsage {
                    id,
                    model,
                    cost,
                    tokens,
                    is_user,
                },
            );
        }
    }
    Ok(msgs_by_session)
}

fn load_visible_usage_messages(
    connection: &Connection,
    msgs_by_session: &HashMap<String, Vec<LegacyMsgUsage>>,
    fallback_sessions: &mut HashSet<String>,
) -> crate::Result<HashSet<String>> {
    let mut msg_lookup: HashMap<&str, (&str, bool)> = HashMap::new();
    for (sid, list) in msgs_by_session {
        if fallback_sessions.contains(sid) {
            continue;
        }
        for m in list {
            msg_lookup.insert(m.id.as_str(), (sid.as_str(), m.is_user));
        }
    }
    let mut visible_msgs: HashSet<String> = HashSet::new();
    let check_ids: Vec<&str> = msg_lookup.keys().copied().collect();
    for chunk in check_ids.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let mut stmt = connection.prepare(&format!(
            "SELECT message_id, time_created, \
             CASE WHEN typeof(data) = 'text' THEN data END AS data \
             FROM part WHERE message_id IN ({ph})"
        ))?;
        let mut qrows = stmt.query(params.as_slice())?;
        while let Some(r) = qrows.next()? {
            let mid = match r.get_ref(0)? {
                ValueRef::Text(b) => {
                    std::borrow::Cow::Borrowed(std::str::from_utf8(b)?)
                }
                other => std::borrow::Cow::Owned(value_ref_to_string(other)),
            };
            let Some(&(sid, is_user)) = msg_lookup.get(mid.as_ref()) else {
                continue;
            };
            if fallback_sessions.contains(sid) {
                continue;
            }
            let ValueRef::Text(bytes) = r.get_ref(2)? else {
                fallback_sessions.insert(sid.to_owned());
                continue;
            };
            if visible_msgs.contains(mid.as_ref()) {
                if !std::str::from_utf8(bytes).is_ok_and(|s| {
                    s.trim_start_matches([' ', '\t', '\n', '\r'])
                        .starts_with('{')
                }) {
                    fallback_sessions.insert(sid.to_owned());
                }
                continue;
            }
            match fast_legacy_part_fact(bytes, is_user, false) {
                FastPartFact::Visible { .. } => {
                    visible_msgs.insert(mid.into_owned());
                }
                FastPartFact::Hidden => {}
                FastPartFact::Fallback => {
                    let Some(data) = crate::compat::json::from_slice(bytes)
                        .ok()
                        .filter(Value::is_object)
                    else {
                        fallback_sessions.insert(sid.to_owned());
                        continue;
                    };
                    let time = value_ref_to_i64(r.get_ref(1)?);
                    if part(&data, time).is_some_and(|p| visible(&p, is_user)) {
                        visible_msgs.insert(mid.into_owned());
                    }
                }
            }
        }
    }
    Ok(visible_msgs)
}

type DescendantUsageMap =
    (HashMap<String, Vec<String>>, HashMap<String, Stats>);

fn load_bulk_descendant_usage(
    connection: &Connection,
    unique_ids: &[&str],
    fallback_sessions: &HashSet<String>,
) -> crate::Result<DescendantUsageMap> {
    let mut desc_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut desc_stats: HashMap<String, Stats> = HashMap::new();
    if !has_column(connection, "session", "parent_id")? {
        return Ok((desc_map, desc_stats));
    }
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut stmt = connection.prepare(
        "SELECT id, parent_id FROM session WHERE parent_id IS NOT NULL",
    )?;
    let mut qrows = stmt.query([])?;
    while let Some(r) = qrows.next()? {
        if let ValueRef::Text(pb) = r.get_ref(1)? {
            let parent = std::str::from_utf8(pb)?.to_owned();
            let child = value_ref_to_string(r.get_ref(0)?);
            children.entry(parent).or_default().push(child);
        }
    }
    drop(qrows);
    drop(stmt);

    let mut all_descendants: HashSet<String> = HashSet::new();
    for &sid in unique_ids {
        if fallback_sessions.contains(sid) || !children.contains_key(sid) {
            continue;
        }
        let mut seen = HashSet::from([sid.to_owned()]);
        let mut pending = children.get(sid).cloned().unwrap_or_default();
        let mut list = Vec::new();
        while let Some(child) = pending.pop() {
            if seen.insert(child.clone()) {
                pending.extend(
                    children.get(&child).into_iter().flatten().cloned(),
                );
                all_descendants.insert(child.clone());
                list.push(child);
            }
        }
        if !list.is_empty() {
            desc_map.insert(sid.to_owned(), list);
        }
    }
    if all_descendants.is_empty() {
        return Ok((desc_map, desc_stats));
    }
    let desc_ids: Vec<&str> =
        all_descendants.iter().map(String::as_str).collect();
    for chunk in desc_ids.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let mut stmt = connection.prepare(&format!(
            "SELECT session_id, \
             CASE WHEN typeof(data) = 'text' THEN data END AS data \
             FROM message WHERE session_id IN ({ph})"
        ))?;
        let mut qrows = stmt.query(params.as_slice())?;
        while let Some(r) = qrows.next()? {
            let sid = match r.get_ref(0)? {
                ValueRef::Text(b) => std::str::from_utf8(b)?.to_owned(),
                other => value_ref_to_string(other),
            };
            let ValueRef::Text(bytes) = r.get_ref(1)? else {
                continue;
            };
            if let Some(data) = crate::compat::json::from_slice(bytes)
                .ok()
                .filter(Value::is_object)
                && !internal(&data["type"])
            {
                let st = desc_stats.entry(sid).or_insert_with(|| Stats {
                    total_cost: serde_json::Number::from_f64(0.0).unwrap(),
                    ..Stats::default()
                });
                add_usage(st, float(&data["cost"]), &object(&data["tokens"]));
            }
        }
    }
    Ok((desc_map, desc_stats))
}

fn legacy_msg_to_sample(m: &LegacyMsgUsage) -> MessageUsageSample {
    let cache = m.tokens.get("cache").and_then(Value::as_object);
    let cache_read = cache
        .and_then(|c| c.get("read"))
        .or_else(|| m.tokens.get("cache_read_input_tokens"))
        .or_else(|| m.tokens.get("cached_input_tokens"))
        .or_else(|| m.tokens.get("cache_read_tokens"))
        .or_else(|| m.tokens.get("cacheRead"))
        .map_or(0, crate::session::usage::value_to_u64);
    let cache_write = cache
        .and_then(|c| c.get("write"))
        .or_else(|| m.tokens.get("cache_creation_input_tokens"))
        .or_else(|| m.tokens.get("cache_write_input_tokens"))
        .or_else(|| m.tokens.get("cache_write_tokens"))
        .or_else(|| m.tokens.get("cacheWrite"))
        .map_or(0, crate::session::usage::value_to_u64);
    let input = if let Some(raw_in) = m.tokens.get("input_tokens") {
        crate::session::usage::value_to_u64(raw_in)
            .saturating_add(cache_read)
            .saturating_add(cache_write)
    } else {
        m.tokens
            .get("input")
            .map_or(0, crate::session::usage::value_to_u64)
    };
    let output_base = m
        .tokens
        .get("output_tokens")
        .or_else(|| m.tokens.get("output"))
        .map_or(0, crate::session::usage::value_to_u64);
    let reasoning = m
        .tokens
        .get("reasoning")
        .map_or(0, crate::session::usage::value_to_u64);
    let output = output_base.saturating_add(reasoning);
    let explicit_total = m
        .tokens
        .get("total")
        .map_or(0, crate::session::usage::value_to_u64);
    let total = if explicit_total > 0 {
        explicit_total
    } else {
        input.saturating_add(output)
    };
    MessageUsageSample {
        model: m.model.clone(),
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        total_tokens: total,
        cost_usd: (m.cost.is_finite() && m.cost >= 0.0).then_some(m.cost),
    }
}

pub fn read_usages_bulk(
    connection: &Connection,
    sessions: &[&Session],
    descendants: bool,
    diagnostics: &mut DiagnosticSink<'_>,
) -> crate::Result<Vec<crate::Result<SessionUsage>>> {
    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    let mut unique_ids: Vec<&str> = sessions
        .iter()
        .filter(|s| s.message_count.is_some())
        .map(|s| s.id.as_str())
        .collect();
    unique_ids.sort_unstable();
    unique_ids.dedup();
    let mut session_meta: HashMap<&str, &Session> =
        HashMap::with_capacity(sessions.len());
    for session in sessions {
        session_meta.entry(session.id.as_str()).or_insert(session);
    }

    let mut by_id: HashMap<String, crate::Result<SessionUsage>> =
        HashMap::with_capacity(sessions.len());

    for chunk in unique_ids.chunks(500) {
        let mut fallback_sessions: HashSet<String> = HashSet::new();
        let msgs_by_session = load_legacy_usage_messages(
            connection,
            chunk,
            &mut fallback_sessions,
        )?;
        let visible_msgs = load_visible_usage_messages(
            connection,
            &msgs_by_session,
            &mut fallback_sessions,
        )?;
        let (desc_map, desc_stats) = if descendants {
            load_bulk_descendant_usage(connection, chunk, &fallback_sessions)?
        } else {
            (HashMap::new(), HashMap::new())
        };

        for &sid in chunk {
            let Some(&session) = session_meta.get(sid) else {
                continue;
            };
            if fallback_sessions.contains(sid) {
                by_id.insert(
                    sid.to_owned(),
                    read(connection, session, descendants, diagnostics).map(
                        |data| {
                            SessionUsage::from_session_data(
                                &data,
                                &session.model,
                            )
                        },
                    ),
                );
                continue;
            }
            let mut stats = Stats {
                total_cost: serde_json::Number::from_f64(0.0).unwrap(),
                ..Stats::default()
            };
            let mut samples = Vec::new();
            if let Some(msgs) = msgs_by_session.get(sid) {
                for m in msgs {
                    if !visible_msgs.contains(&m.id) {
                        continue;
                    }
                    add_usage(&mut stats, m.cost, &m.tokens);
                    samples.push(legacy_msg_to_sample(m));
                }
            }
            if let Some(desc_list) = desc_map.get(sid) {
                for desc_id in desc_list {
                    if let Some(ds) = desc_stats.get(desc_id) {
                        let cur_cost = stats.total_cost.as_f64().unwrap_or(0.0);
                        let add_cost = ds.total_cost.as_f64().unwrap_or(0.0);
                        stats.total_cost =
                            crate::compat::json::float(cur_cost + add_cost);
                        if ds.has_recorded_cost {
                            stats.has_recorded_cost = true;
                        }
                        crate::compat::value::add_integer(
                            &mut stats.total_input_tokens,
                            &ds.total_input_tokens.clone().into(),
                        );
                        crate::compat::value::add_integer(
                            &mut stats.total_output_tokens,
                            &ds.total_output_tokens.clone().into(),
                        );
                        stats.total_cache_read_tokens = stats
                            .total_cache_read_tokens
                            .saturating_add(ds.total_cache_read_tokens);
                        stats.total_cache_write_tokens = stats
                            .total_cache_write_tokens
                            .saturating_add(ds.total_cache_write_tokens);
                    }
                }
            }
            stats.message_count = session.message_count.unwrap_or(0);
            let totals = UsageTotals {
                messages: stats.message_count,
                input_tokens: stats.input_tokens(),
                output_tokens: stats.output_tokens(),
                cache_read_tokens: stats.cache_read_tokens(),
                cache_write_tokens: stats.cache_write_tokens(),
                total_tokens: stats.resolved_total_tokens(),
                recorded_cost_usd: stats.recorded_cost_usd(),
            };
            by_id.insert(
                sid.to_owned(),
                Ok(build_session_usage(totals, &samples, &session.model)),
            );
        }
    }

    let mut out = Vec::with_capacity(sessions.len());
    for session in sessions {
        if let Some(res) = by_id.get(&session.id) {
            out.push(match res {
                Ok(u) => Ok(u.clone()),
                Err(e) => Err(e.to_string().into()),
            });
        } else {
            out.push(read(connection, session, descendants, diagnostics).map(
                |data| SessionUsage::from_session_data(&data, &session.model),
            ));
        }
    }
    Ok(out)
}

pub fn read(
    connection: &Connection,
    session: &Session,
    descendants: bool,
    diagnostics: &mut DiagnosticSink<'_>,
) -> crate::Result<SessionData> {
    // Non-text payloads must reach record validation instead of aborting SQLite row decoding.
    let records = rows(
        connection,
        "SELECT id, time_created, CASE WHEN typeof(data) = 'text' THEN data END AS data
         FROM message WHERE session_id = ? ORDER BY time_created ASC",
        &[&session.id],
    )?;
    let mut parts_by_id: HashMap<String, Vec<Value>> = HashMap::new();
    for chunk in records.chunks(500) {
        let ids: Vec<_> = chunk.iter().map(|row| string(&row["id"])).collect();
        let parameters: Vec<&dyn ToSql> =
            ids.iter().map(|id| id as &dyn ToSql).collect();
        let placeholders = vec!["?"; ids.len()].join(", ");
        for part in rows(
            connection,
            &format!(
                "SELECT id, message_id, time_created, \
                 CASE WHEN typeof(data) = 'text' THEN data END AS data \
                 FROM part WHERE message_id IN ({placeholders}) \
                 ORDER BY message_id ASC, time_created ASC"
            ),
            &parameters,
        )? {
            parts_by_id
                .entry(string(&part["message_id"]))
                .or_default()
                .push(part);
        }
    }
    let mut messages = Vec::new();
    for row in records {
        let id = string(&row["id"]);
        let Some(data) = json_object(&row["data"]) else {
            diagnostics(RecoverableDiagnostic::MessageDataParseFailed(id))?;
            continue;
        };
        if internal(&data["type"]) {
            continue;
        }
        let mut message = Message::new(
            id.clone(),
            text(&data["role"]),
            integer(&row["time_created"]),
            Vec::new(),
        );
        message.agent = data["agent"].as_str().map(str::to_owned);
        message.mode = data["mode"].as_str().map(str::to_owned);
        message.model = data["modelID"].as_str().map(std::convert::Into::into);
        message.provider = data["providerID"].as_str().map(str::to_owned);
        message.time_completed = data["time"]["completed"].clone();
        message.tokens = object(&data["tokens"]);
        message.cost =
            serde_json::Number::from_f64(float(&data["cost"])).unwrap();
        for row in parts_by_id.remove(&id).unwrap_or_default() {
            let Some(data) = json_object(&row["data"]) else {
                diagnostics(RecoverableDiagnostic::PartDataParseFailed(
                    string(&row["id"]),
                ))?;
                continue;
            };
            message
                .parts
                .extend(part(&data, integer(&row["time_created"])));
        }
        messages.push(message);
    }
    crate::providers::text::clean_messages(&mut messages);
    messages.retain(|message| message.parts.iter().any(visible_cleaned));
    let mut stats = Stats {
        total_cost: serde_json::Number::from_f64(0.0).unwrap(),
        ..Stats::default()
    };
    for message in &messages {
        add_usage(
            &mut stats,
            message.cost.as_f64().unwrap_or_default(),
            &message.tokens,
        );
    }
    if descendants {
        descendant_usage(connection, &session.id, &mut stats)?;
    }
    stats.message_count = messages.len();
    let row = &session.source_metadata["row"];
    let title = crate::providers::sqlite::display_title(
        row,
        crate::providers::sqlite::user_title(&messages),
    );
    let mut payload = session.payload(messages, stats);
    payload.title = title;
    payload.slug = row["slug"].clone();
    payload.directory = row["directory"].clone();
    payload.summary_files = row["summary_files"].clone();
    Ok(payload)
}

fn value_ref_to_string(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null => "None".into(),
        ValueRef::Integer(n) => n.to_string(),
        ValueRef::Real(n) => {
            crate::compat::value::string(&crate::compat::json::float(n).into())
        }
        ValueRef::Text(b) => String::from_utf8_lossy(b).into_owned(),
        ValueRef::Blob(b) => crate::compat::value::string(&Value::Array(
            b.iter().copied().map(Value::from).collect(),
        )),
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Matches compat::value::integer for SQLite timestamp cells"
)]
fn value_ref_to_i64(value: ValueRef<'_>) -> i64 {
    match value {
        ValueRef::Integer(n) => n,
        ValueRef::Real(n) => n as i64,
        ValueRef::Text(b) => std::str::from_utf8(b)
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0),
        _ => 0,
    }
}

fn is_internal_kind(kind: &str) -> bool {
    if kind.is_empty() {
        return false;
    }
    matches!(
        kind.trim().to_lowercase().replace(['_', '-'], " ").as_str(),
        "progress"
            | "file history snapshot"
            | "queue operation"
            | "last prompt"
    )
}

struct LegacyMessageFact {
    is_internal: bool,
    is_user: bool,
    model_id: Option<String>,
}

struct LegacyMessageFactVisitor;
impl<'de> serde::de::Visitor<'de> for LegacyMessageFactVisitor {
    type Value = LegacyMessageFact;

    fn expecting(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str("a legacy message JSON object")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<LegacyMessageFact, A::Error> {
        let mut is_internal = false;
        let mut is_user = false;
        let mut has_model_key = false;
        let mut model_value: Option<String> = None;

        while let Some(key) = map.next_key_seed(KeySeed)? {
            match key.as_ref() {
                "type" => {
                    if let Some(s) = map.next_value_seed(OptStrSeed)? {
                        is_internal = is_internal_kind(&s);
                    }
                }
                "role" => {
                    if let Some(s) = map.next_value_seed(OptStrSeed)? {
                        is_user = s.as_ref() == "user";
                    }
                }
                "modelID" => {
                    has_model_key = true;
                    model_value = map
                        .next_value_seed(OptStrSeed)?
                        .map(|s| s.trim().to_owned());
                }
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(LegacyMessageFact {
            is_internal,
            is_user,
            model_id: has_model_key.then(|| model_value.unwrap_or_default()),
        })
    }
}

fn parse_legacy_message_fact(bytes: &[u8]) -> Option<LegacyMessageFact> {
    if let Ok(text_str) = std::str::from_utf8(bytes) {
        let trimmed = text_str.trim_start_matches([' ', '\t', '\n', '\r']);
        if !trimmed.starts_with('{') {
            return None;
        }
        let mut de = serde_json::Deserializer::from_str(trimmed);
        if let Ok(fact) = serde::Deserializer::deserialize_map(
            &mut de,
            LegacyMessageFactVisitor,
        ) && de.end().is_ok()
        {
            return Some(fact);
        }
    }
    let data = crate::compat::json::from_slice(bytes)
        .ok()
        .filter(Value::is_object)?;
    let obj = data.as_object()?;
    let model_id = obj.get("modelID").map(|v| text(v).trim().to_owned());
    Some(LegacyMessageFact {
        is_internal: internal(&data["type"]),
        is_user: data["role"] == "user",
        model_id,
    })
}

enum FastPartFact {
    Hidden,
    Visible { title: Option<String> },
    Fallback,
}

fn is_non_empty_clean(raw: &str, user: bool) -> bool {
    if !raw.contains('<') {
        return !raw.trim().is_empty();
    }
    if user {
        !crate::providers::text::clean_user(raw).is_empty()
    } else {
        !clean(raw).is_empty()
    }
}

struct LegacyPartFactVisitor {
    user: bool,
    want_title: bool,
}

impl<'de> serde::de::Visitor<'de> for LegacyPartFactVisitor {
    type Value = FastPartFact;

    fn expecting(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str("a legacy part JSON object")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<FastPartFact, A::Error> {
        let mut kind: Option<String> = None;
        let mut text_val: Option<String> = None;
        let mut has_data = false;
        let mut has_mime = false;
        let mut has_url = false;
        let mut tool_name: Option<String> = None;
        let mut tool_title: Option<String> = None;

        while let Some(key) = map.next_key_seed(KeySeed)? {
            match key.as_ref() {
                "type" => {
                    kind = map
                        .next_value_seed(OptStrSeed)?
                        .map(std::borrow::Cow::into_owned);
                }
                "text" => {
                    if kind.as_deref() == Some("plan") {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    } else {
                        text_val = map
                            .next_value_seed(OptStrSeed)?
                            .map(std::borrow::Cow::into_owned);
                    }
                }
                "data" => {
                    if let Some(s) = map.next_value_seed(OptStrSeed)? {
                        has_data = !s.is_empty();
                    }
                }
                "mime_type" => {
                    if let Some(s) = map.next_value_seed(OptStrSeed)? {
                        has_mime = !s.is_empty();
                    }
                }
                "url" => {
                    if let Some(s) = map.next_value_seed(OptStrSeed)? {
                        has_url = !s.is_empty();
                    }
                }
                "tool" => {
                    tool_name = map
                        .next_value_seed(OptStrSeed)?
                        .map(std::borrow::Cow::into_owned);
                }
                "title" => {
                    tool_title = map
                        .next_value_seed(OptStrSeed)?
                        .map(std::borrow::Cow::into_owned);
                }
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }

        match kind.as_deref().unwrap_or("unknown") {
            "text" => {
                let raw = text_val.as_deref().unwrap_or("");
                if !is_non_empty_clean(raw, self.user) {
                    return Ok(FastPartFact::Hidden);
                }
                let title = if self.want_title {
                    crate::providers::sqlite::user_prompt_title(raw)
                } else {
                    None
                };
                Ok(FastPartFact::Visible { title })
            }
            "reasoning" => {
                let raw = text_val.as_deref().unwrap_or("");
                if is_non_empty_clean(raw, false) {
                    Ok(FastPartFact::Visible { title: None })
                } else {
                    Ok(FastPartFact::Hidden)
                }
            }
            "image" => {
                if has_url || (has_data && has_mime) {
                    Ok(FastPartFact::Visible { title: None })
                } else {
                    Ok(FastPartFact::Hidden)
                }
            }
            "tool" => {
                let mut name = tool_name.as_deref().unwrap_or("").trim();
                if name.is_empty() {
                    let t = tool_title.as_deref().unwrap_or("");
                    name = match t.get(..5) {
                        Some(prefix)
                            if prefix.eq_ignore_ascii_case("tool:") =>
                        {
                            &t[5..]
                        }
                        _ => t,
                    }
                    .trim();
                }
                if name.is_empty() {
                    Ok(FastPartFact::Hidden)
                } else {
                    Ok(FastPartFact::Visible { title: None })
                }
            }
            "plan" => Ok(FastPartFact::Fallback),
            _ => Ok(FastPartFact::Hidden),
        }
    }
}

fn fast_legacy_part_fact(
    bytes: &[u8],
    user: bool,
    want_title: bool,
) -> FastPartFact {
    let Ok(text_str) = std::str::from_utf8(bytes) else {
        return FastPartFact::Fallback;
    };
    let trimmed = text_str.trim_start_matches([' ', '\t', '\n', '\r']);
    if !trimmed.starts_with('{') {
        return FastPartFact::Hidden;
    }
    let mut de = serde_json::Deserializer::from_str(trimmed);
    match serde::Deserializer::deserialize_map(
        &mut de,
        LegacyPartFactVisitor { user, want_title },
    ) {
        Ok(fact) if de.end().is_ok() => fact,
        _ => FastPartFact::Fallback,
    }
}

pub fn facts(
    connection: &Connection,
    sessions: &str,
    parameters: &[&dyn ToSql],
    needs_title: Option<&HashSet<String>>,
) -> crate::Result<HashMap<String, Facts>> {
    struct Entry {
        session: String,
        time: i64,
        user: bool,
        want_title: bool,
        visible: bool,
        title: Option<(i64, String)>,
    }
    let mut entries = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut session_models: HashMap<String, (i64, String)> = HashMap::new();
    let mut msg_hashes: HashMap<String, ContentHash> = HashMap::new();
    let mut part_hashes: HashMap<String, ContentHash> = HashMap::new();

    let msg_sql = format!(
        "SELECT id, session_id, time_created, \
         CASE WHEN typeof(data) = 'text' THEN data END AS data \
         FROM message WHERE session_id IN ({sessions})"
    );
    let mut msg_stmt = connection.prepare(&msg_sql)?;
    let mut msg_rows = msg_stmt.query(parameters)?;
    while let Some(row) = msg_rows.next()? {
        let id_ref = row.get_ref(0)?;
        let session_ref = row.get_ref(1)?;
        let time_ref = row.get_ref(2)?;
        let data_ref = row.get_ref(3)?;

        let session_id = match session_ref {
            ValueRef::Text(b) => {
                std::borrow::Cow::Borrowed(std::str::from_utf8(b)?)
            }
            other => std::borrow::Cow::Owned(value_ref_to_string(other)),
        };
        let mut rh = Hasher64::default();
        rh.write_value_ref(id_ref);
        rh.write_value_ref(time_ref);
        rh.write_value_ref(data_ref);
        if let Some(mh) = msg_hashes.get_mut(session_id.as_ref()) {
            mh.mix(rh.finish());
        } else {
            let mut mh = ContentHash::default();
            mh.mix(rh.finish());
            msg_hashes.insert(session_id.as_ref().to_owned(), mh);
        }

        let ValueRef::Text(bytes) = data_ref else {
            continue;
        };
        let Some(parsed) = parse_legacy_message_fact(bytes) else {
            continue;
        };
        let time = value_ref_to_i64(time_ref);
        if let Some(model_id) = parsed.model_id {
            match session_models.get_mut(session_id.as_ref()) {
                Some((best_time, best_model)) => {
                    if time > *best_time {
                        *best_time = time;
                        *best_model = model_id;
                    }
                }
                None => {
                    session_models.insert(
                        session_id.as_ref().to_owned(),
                        (time, model_id),
                    );
                }
            }
        }
        if !parsed.is_internal {
            let id = value_ref_to_string(id_ref);
            let want_title = parsed.is_user
                && needs_title
                    .is_none_or(|set| set.contains(session_id.as_ref()));
            by_id.insert(id, entries.len());
            entries.push(Entry {
                session: session_id.into_owned(),
                time,
                user: parsed.is_user,
                want_title,
                visible: false,
                title: None,
            });
        }
    }
    drop(msg_rows);
    drop(msg_stmt);

    let part_sql = format!(
        "SELECT message_id, time_created, \
         CASE WHEN typeof(data) = 'text' THEN data END AS data \
         FROM part WHERE message_id IN \
         (SELECT id FROM message WHERE session_id IN ({sessions}))"
    );
    let mut part_stmt = connection.prepare(&part_sql)?;
    let mut part_rows = part_stmt.query(parameters)?;
    while let Some(row) = part_rows.next()? {
        let msg_id_ref = row.get_ref(0)?;
        let msg_id = match msg_id_ref {
            ValueRef::Text(b) => {
                std::borrow::Cow::Borrowed(std::str::from_utf8(b)?)
            }
            other => std::borrow::Cow::Owned(value_ref_to_string(other)),
        };
        let Some(&index) = by_id.get(msg_id.as_ref()) else {
            continue;
        };
        let entry = &mut entries[index];
        let time_ref = row.get_ref(1)?;
        let data_ref = row.get_ref(2)?;

        let mut ph = Hasher64::default();
        ph.write_value_ref(msg_id_ref);
        ph.write_value_ref(time_ref);
        ph.write_value_ref(data_ref);
        if let Some(sh) = part_hashes.get_mut(&entry.session) {
            sh.mix(ph.finish());
        } else {
            let mut sh = ContentHash::default();
            sh.mix(ph.finish());
            part_hashes.insert(entry.session.clone(), sh);
        }

        let time = value_ref_to_i64(time_ref);
        let need_title_now = entry.want_title
            && entry.title.as_ref().is_none_or(|(first, _)| time < *first);
        if entry.visible && !need_title_now {
            continue;
        }
        let ValueRef::Text(bytes) = data_ref else {
            continue;
        };
        match fast_legacy_part_fact(bytes, entry.user, need_title_now) {
            FastPartFact::Hidden => {}
            FastPartFact::Visible { title } => {
                entry.visible = true;
                if let Some(title) = title {
                    entry.title = Some((time, title));
                }
            }
            FastPartFact::Fallback => {
                let Some(part) = crate::compat::json::from_slice(bytes)
                    .ok()
                    .filter(Value::is_object)
                    .and_then(|data| part(&data, time))
                    .filter(|part| visible(part, entry.user))
                else {
                    continue;
                };
                entry.visible = true;
                if need_title_now
                    && let Part::Text(text) = &part
                    && let Some(title) =
                        crate::providers::sqlite::user_prompt_title(&text.text)
                {
                    entry.title = Some((time, title));
                }
            }
        }
    }

    let mut facts: HashMap<String, (Facts, i64)> = HashMap::new();
    for entry in entries.into_iter().filter(|entry| entry.visible) {
        let (facts, first) = facts.entry(entry.session).or_default();
        facts.count += 1;
        if let Some((_, title)) = entry.title
            && (facts.title.is_none() || entry.time < *first)
        {
            facts.title = Some(title);
            *first = entry.time;
        }
    }
    Ok(facts
        .into_iter()
        .map(|(session, (mut f, _))| {
            f.model = session_models.remove(&session).map(|(_, m)| m);
            f.msg_hash = msg_hashes.remove(&session).unwrap_or_default();
            f.part_hash = part_hashes.remove(&session).unwrap_or_default();
            (session, f)
        })
        .collect())
}

fn internal(kind: &Value) -> bool {
    kind.as_str().is_some_and(|kind| {
        matches!(
            kind.trim().to_lowercase().replace(['_', '-'], " ").as_str(),
            "progress"
                | "file history snapshot"
                | "queue operation"
                | "last prompt"
        )
    })
}

const fn visible_cleaned(part: &Part) -> bool {
    match part {
        Part::Text(part) | Part::Reasoning(part) => !part.text.is_empty(),
        Part::Plan(part) => !part.input.is_empty(),
        Part::Image(_) | Part::Tool(_) => true,
        Part::StepStart(_) | Part::StepFinish(_) | Part::Unknown(_) => false,
    }
}

fn visible(part: &Part, user: bool) -> bool {
    match part {
        Part::Text(part) if user => {
            !crate::providers::text::clean_user(&part.text).is_empty()
        }
        Part::Text(part) | Part::Reasoning(part) => {
            !clean(&part.text).is_empty()
        }
        Part::Plan(part) => !clean(&part.input).is_empty(),
        Part::Image(_) | Part::Tool(_) => true,
        Part::StepStart(_) | Part::StepFinish(_) | Part::Unknown(_) => false,
    }
}

fn add_usage(stats: &mut Stats, cost: f64, tokens: &Map<String, Value>) {
    stats.total_cost = crate::compat::json::float(
        crate::compat::json::nonfinite(&stats.total_cost)
            .or_else(|| stats.total_cost.as_f64())
            .unwrap()
            + cost,
    );
    if cost.is_finite() && cost > 0.0 {
        stats.has_recorded_cost = true;
    }
    let token = |name: &str| tokens.get(name).unwrap_or(&Value::Null);
    let cache = token("cache");
    for value in [token("input"), &cache["read"], &cache["write"]] {
        crate::compat::value::add_integer(&mut stats.total_input_tokens, value);
    }
    stats.total_cache_read_tokens = stats
        .total_cache_read_tokens
        .saturating_add(cache["read"].as_u64().unwrap_or(0));
    stats.total_cache_write_tokens = stats
        .total_cache_write_tokens
        .saturating_add(cache["write"].as_u64().unwrap_or(0));
    for value in [token("output"), token("reasoning")] {
        crate::compat::value::add_integer(
            &mut stats.total_output_tokens,
            value,
        );
    }
}

const DESCENDANT_USAGE_SQL: &str = "WITH RECURSIVE desc_tree(id) AS (         SELECT id FROM session WHERE parent_id = ?1 AND id <> ?1         UNION         SELECT s.id FROM desc_tree d CROSS JOIN session s ON s.parent_id = d.id         WHERE s.id <> ?1      )      SELECT CASE WHEN typeof(m.data) = 'text' THEN m.data END AS data      FROM desc_tree d CROSS JOIN message m ON m.session_id = d.id";

fn descendant_usage(
    connection: &Connection,
    id: &str,
    stats: &mut Stats,
) -> crate::Result<()> {
    if !has_column(connection, "session", "parent_id")? {
        return Ok(());
    }
    // CROSS JOIN pins desc_tree on the outer loop so SQLite probes message via
    // message_session_idx instead of full-scanning message for every session.
    let mut stmt = connection.prepare(DESCENDANT_USAGE_SQL)?;
    let mut rows = stmt.query([id])?;
    while let Some(row) = rows.next()? {
        let ValueRef::Text(bytes) = row.get_ref(0)? else {
            continue;
        };
        if let Some(data) = crate::compat::json::from_slice(bytes)
            .ok()
            .filter(Value::is_object)
            && !internal(&data["type"])
        {
            add_usage(stats, float(&data["cost"]), &object(&data["tokens"]));
        }
    }
    Ok(())
}

fn part(data: &Value, time: i64) -> Option<Part> {
    let kind = data["type"].as_str().unwrap_or("unknown");
    Some(match kind {
        "text" => Part::text(text(&data["text"]).into(), time),
        "reasoning" => Part::Reasoning(TextPart {
            text: text(&data["text"]).into(),
            time_created: time,
        }),
        "plan" => {
            let failed = data["approval_status"] == "fail";
            let source = if data["text"].is_null() {
                &data[if failed { "output" } else { "input" }]
            } else {
                &data["text"]
            };
            Part::Plan(PlanPart {
                input: plan_text(source),
                output: data["output"].clone(),
                approval_status: if failed { "fail" } else { "success" }.into(),
                time_created: time,
            })
        }
        "image" => {
            let field = |name: &str| {
                data[name].as_str().filter(|value| !value.is_empty())
            };
            let mime_type = field("mime_type");
            let ((Some(content), Some(_), _) | (_, _, Some(content))) =
                (field("data"), mime_type, field("url"))
            else {
                return None;
            };
            Part::Image(ImagePart {
                mime_type: mime_type.map(str::to_owned),
                data: content.into(),
                time_created: time,
            })
        }
        "tool" => tool(data, time)?,
        "step-start" | "step-finish" => {
            let step = StepPart {
                time_created: time,
                reason: data["reason"].clone(),
                tokens: data["tokens"].clone(),
                cost: data["cost"].clone(),
            };
            if kind == "step-start" {
                Part::StepStart(step)
            } else {
                Part::StepFinish(step)
            }
        }
        _ => Part::Unknown(UnknownPart {
            data: None,
            kind: kind.into(),
            time_created: time,
        }),
    })
}

fn plan_text(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.into();
    }
    ["text", "plan", "content"]
        .iter()
        .find_map(|name| value.get(name))
        .map(plan_text)
        .unwrap_or_default()
}

fn tool(data: &Value, time: i64) -> Option<Part> {
    let title = text(&data["title"]);
    let mut name = text(&data["tool"]).trim();
    if name.is_empty() {
        name = match title.get(..5) {
            Some(prefix) if prefix.eq_ignore_ascii_case("tool:") => &title[5..],
            _ => title,
        }
        .trim();
    }
    if name.is_empty() {
        return None;
    }
    let mut state = data["state"].as_object().cloned().unwrap_or_default();
    let first = |state: &Map<String, Value>, names: [&str; 2]| {
        names
            .iter()
            .find_map(|name| state.get(*name))
            .or_else(|| data.get(names[0]))
            .cloned()
    };
    let input = first(&state, ["input", "arguments"]);
    let output = first(&state, ["output", "result"]);
    let failed = state.get("error").is_some_and(|error| !error.is_null());
    let status = match state.get("status").and_then(Value::as_str) {
        Some("running") => "running",
        Some("error") => "error",
        Some("completed" | "success") => "completed",
        _ if failed => "error",
        _ if output.is_some() => "completed",
        _ => "running",
    };
    state.remove("arguments");
    state.remove("result");
    state.insert("status".into(), status.into());
    for (key, value) in [("input", input), ("output", output)] {
        if let Some(value) = value {
            state.insert(key.into(), value);
        }
    }
    Some(Part::Tool(Box::new(ToolPart {
        subagent_type: None,
        tool: name.into(),
        call_id: text(&data["callID"]).into(),
        title: title.into(),
        state,
        time_created: time,
        nickname: None,
        subagent_id: None,
    })))
}

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descendant_usage_query_plan_probes_message_index_instead_of_scanning() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT);
             CREATE INDEX message_session_idx ON message(session_id);
             INSERT INTO session VALUES ('root', NULL), ('child', 'root'), ('leaf', NULL);
             INSERT INTO message VALUES ('m1', 'child', '{"cost":0.25,"tokens":{"input":10,"output":5}}');"#
        )
        .unwrap();
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {DESCENDANT_USAGE_SQL}"))
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map(["root"], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(
            plan.iter().any(|line| {
                line.contains("SEARCH m USING INDEX message_session_idx")
            }),
            "expected index search on message_session_idx, got: {plan:?}"
        );
        assert!(
            !plan.iter().any(|line| line.contains("SCAN m")),
            "unexpected full scan of message: {plan:?}"
        );

        let mut stats = Stats {
            total_cost: serde_json::Number::from_f64(0.0).unwrap(),
            ..Stats::default()
        };
        descendant_usage(&conn, "root", &mut stats).unwrap();
        assert_eq!(stats.input_tokens(), 10);
        assert_eq!(stats.output_tokens(), 5);
    }
}
