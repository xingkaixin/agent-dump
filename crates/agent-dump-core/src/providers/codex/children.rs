use crate::compat::value::text;
use crate::providers::codex::rollout;
use crate::providers::codex::usage::{Totals, Usage};
use crate::providers::contract::{DiagnosticSink, RecoverableDiagnostic};
use crate::session::{Message, Part, parse_timestamp};
use serde_json::Value;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Absorbs clock steps between a spawn record and the child's id.
const SPAWN_MARGIN: i64 = 1000;

/// Threads a parent rollout points at.
#[derive(Default)]
pub struct References {
    ids: HashSet<String>,
    /// Multi-agent v2 `spawn_agent` returns a task name and
    /// `spawn_agents_on_csv` a job id, so their children are matched by
    /// the creation time inside the thread id.
    spawns: Vec<(i64, i64)>,
    pending: HashMap<String, i64>,
    last: i64,
}

impl References {
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub const fn ids_mut(&mut self) -> &mut HashSet<String> {
        &mut self.ids
    }

    pub fn visit_spawns(&mut self, record: &Value) {
        let Some(time) = time(record) else {
            return;
        };
        self.last = self.last.max(time);
        let payload = &record["payload"];
        if record["type"] != "response_item" {
            return;
        }
        let call = text(&payload["call_id"]);
        match text(&payload["type"]) {
            "function_call"
                if matches!(
                    text(&payload["name"]),
                    "spawn_agent" | "spawn_agents_on_csv"
                ) =>
            {
                self.pending.insert(call.to_owned(), time);
            }
            "function_call_output" => {
                if let Some(start) = self.pending.remove(call) {
                    self.spawns.push((start, time));
                }
            }
            _ => {}
        }
    }

    pub fn visit(&mut self, record: &Value) {
        mentions(record, &mut self.ids);
        let Some(time) = time(record) else {
            return;
        };
        self.last = self.last.max(time);
        let payload = &record["payload"];
        if record["type"] != "response_item" {
            return;
        }
        let call = text(&payload["call_id"]);
        match text(&payload["type"]) {
            "function_call"
                if matches!(
                    text(&payload["name"]),
                    "spawn_agent" | "spawn_agents_on_csv"
                ) =>
            {
                self.pending.insert(call.to_owned(), time);
            }
            "function_call_output" => {
                if let Some(start) = self.pending.remove(call) {
                    self.spawns.push((start, time));
                }
            }
            _ => {}
        }
    }
}

const fn is_lower_hex(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'a'..=b'f')
}

pub(super) fn scan_uuids_matching(
    bytes: &[u8],
    index: &RolloutIndex,
    ids: &mut HashSet<String>,
) {
    let len = bytes.len();
    if len < 36 || index.by_id.is_empty() {
        return;
    }
    let mut pos = 8;
    let limit = len - 27;
    while pos < limit {
        let Some(offset) = bytes[pos..limit].iter().position(|&b| b == b'-')
        else {
            break;
        };
        let dash = pos + offset;
        if bytes[dash + 5] == b'-'
            && bytes[dash + 10] == b'-'
            && bytes[dash + 15] == b'-'
        {
            let start = dash - 8;
            let end = start + 36;
            if bytes[start..dash].iter().all(|&b| is_lower_hex(b))
                && bytes[dash + 1..dash + 5].iter().all(|&b| is_lower_hex(b))
                && bytes[dash + 6..dash + 10].iter().all(|&b| is_lower_hex(b))
                && bytes[dash + 11..dash + 15].iter().all(|&b| is_lower_hex(b))
                && bytes[dash + 16..end].iter().all(|&b| is_lower_hex(b))
                && let Ok(candidate) = std::str::from_utf8(&bytes[start..end])
            {
                if index.by_id.contains_key(candidate)
                    && !ids.contains(candidate)
                {
                    ids.insert(candidate.to_owned());
                }
                pos = end + 8;
                continue;
            }
        }
        pos = dash + 1;
    }
}

pub(super) fn scan_uuids(text: &str, ids: &mut HashSet<String>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    if len < 36 {
        return;
    }
    let mut pos = 8;
    let limit = len - 27;
    while pos < limit {
        let Some(offset) = bytes[pos..limit].iter().position(|&b| b == b'-')
        else {
            break;
        };
        let dash = pos + offset;
        if bytes[dash + 5] == b'-'
            && bytes[dash + 10] == b'-'
            && bytes[dash + 15] == b'-'
        {
            let start = dash - 8;
            let end = start + 36;
            if bytes[start..dash].iter().all(|&b| is_lower_hex(b))
                && bytes[dash + 1..dash + 5].iter().all(|&b| is_lower_hex(b))
                && bytes[dash + 6..dash + 10].iter().all(|&b| is_lower_hex(b))
                && bytes[dash + 11..dash + 15].iter().all(|&b| is_lower_hex(b))
                && bytes[dash + 16..end].iter().all(|&b| is_lower_hex(b))
            {
                let candidate = &text[start..end];
                if !ids.contains(candidate) {
                    ids.insert(candidate.to_owned());
                }
                pos = end + 8;
                continue;
            }
        }
        pos = dash + 1;
    }
}

fn mentions(value: &Value, ids: &mut HashSet<String>) {
    match value {
        Value::String(text) => scan_uuids(text, ids),
        Value::Array(items) => {
            for item in items {
                mentions(item, ids);
            }
        }
        Value::Object(fields) => {
            for item in fields.values() {
                mentions(item, ids);
            }
        }
        _ => {}
    }
}

enum IdSlot {
    One(usize),
    Many(Vec<usize>),
}

pub struct RolloutIndex {
    by_id: HashMap<String, IdSlot>,
    by_created: Vec<(i64, usize)>,
}

impl RolloutIndex {
    pub fn new(paths: &[PathBuf]) -> Self {
        let mut by_id: HashMap<String, IdSlot> =
            HashMap::with_capacity(paths.len());
        let mut by_created = Vec::with_capacity(paths.len());
        for (idx, path) in paths.iter().enumerate() {
            let id = rollout::id(path);
            if let Some(time) = created(&id) {
                by_created.push((time, idx));
            }
            match by_id.entry(id) {
                Entry::Vacant(slot) => {
                    slot.insert(IdSlot::One(idx));
                }
                Entry::Occupied(mut slot) => match slot.get_mut() {
                    IdSlot::One(first) => {
                        let first = *first;
                        *slot.get_mut() = IdSlot::Many(vec![first, idx]);
                    }
                    IdSlot::Many(list) => list.push(idx),
                },
            }
        }
        by_created.sort_unstable();
        Self { by_id, by_created }
    }
}

/// Subagent rollouts of `parent` among the threads its rollout references.
pub fn resolve(
    parent: &str,
    references: References,
    paths: &[PathBuf],
    index: &OnceLock<RolloutIndex>,
) -> Vec<PathBuf> {
    let References {
        ids,
        mut spawns,
        pending,
        last,
    } = references;
    spawns.extend(pending.into_values().map(|start| (start, last)));
    if spawns.is_empty() && ids.iter().all(|id| id == parent) {
        return Vec::new();
    }
    let index = index.get_or_init(|| RolloutIndex::new(paths));
    let mut candidates = Vec::new();
    for id in &ids {
        if id == parent {
            continue;
        }
        if let Some(slot) = index.by_id.get(id) {
            match slot {
                IdSlot::One(idx) => candidates.push(*idx),
                IdSlot::Many(list) => candidates.extend_from_slice(list),
            }
        }
    }
    if !spawns.is_empty() && !index.by_created.is_empty() {
        let mut windows: Vec<(i64, i64)> = spawns
            .into_iter()
            .filter_map(|(start, end)| {
                let lo = start.saturating_sub(SPAWN_MARGIN);
                let hi = end.saturating_add(SPAWN_MARGIN);
                (lo <= hi).then_some((lo, hi))
            })
            .collect();
        windows.sort_unstable();
        let mut merged: Vec<(i64, i64)> = Vec::with_capacity(windows.len());
        for (lo, hi) in windows {
            if let Some(last_win) = merged.last_mut()
                && lo <= last_win.1.saturating_add(1)
            {
                last_win.1 = last_win.1.max(hi);
            } else {
                merged.push((lo, hi));
            }
        }
        for (lo, hi) in merged {
            let start = index.by_created.partition_point(|&(ts, _)| ts < lo);
            for &(ts, idx) in &index.by_created[start..] {
                if ts > hi {
                    break;
                }
                candidates.push(idx);
            }
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    candidates.sort_unstable();
    candidates.dedup();
    candidates
        .into_iter()
        .filter_map(|idx| {
            let path = &paths[idx];
            (rollout::id(path) != parent
                && matches!(
                    parent_thread(path),
                    Ok(Some(found)) if found == parent
                ))
            .then(|| path.clone())
        })
        .collect()
}

/// Codex thread ids are UUID v7, which lead with their creation time.
fn created(id: &str) -> Option<i64> {
    let bytes = id.as_bytes();
    if bytes.get(14) != Some(&b'7') {
        return None;
    }
    let prefix = bytes.get(..13)?;
    let mut value = 0_i64;
    let mut digits = 0_usize;
    for &b in prefix {
        if b == b'-' {
            continue;
        }
        let digit = match b {
            b'0'..=b'9' => i64::from(b - b'0'),
            b'a'..=b'f' => i64::from(b - b'a' + 10),
            b'A'..=b'F' => i64::from(b - b'A' + 10),
            _ => return None,
        };
        value = value.checked_mul(16)?.checked_add(digit)?;
        digits += 1;
    }
    (digits > 0).then_some(value)
}

fn parent_thread(path: &Path) -> crate::Result<Option<String>> {
    let mut header = None;
    rollout::lines(path, |_, line, _| {
        header = rollout::object(line);
        Ok(false)
    })?;
    let header = header.unwrap_or_default();
    let payload = &header["payload"];
    let parent = text(&payload["parent_thread_id"]);
    Ok(
        (payload["thread_source"] == "subagent" && !parent.is_empty())
            .then(|| parent.to_owned()),
    )
}

struct Child {
    totals: Totals,
    message: Option<Message>,
}

fn time(record: &Value) -> Option<i64> {
    [&record["timestamp"], &record["payload"]["timestamp"]]
        .into_iter()
        .find_map(|value| parse_timestamp(text(value).trim()))
        .map(crate::session::timestamp::Timestamp::as_millisecond)
}

pub fn usage_only(path: &Path) -> crate::Result<Totals> {
    let mut usage = Usage::default();
    let mut meta_seen = false;
    rollout::lines(path, |_, line, _| {
        let want = (!meta_seen
            && crate::compat::json::contains_bytes(line, b"session_meta"))
            || crate::compat::json::contains_bytes(line, b"turn_context")
            || crate::compat::json::contains_bytes(line, b"token_count")
            || crate::compat::json::contains_bytes(line, b"token_usage_record")
            || crate::compat::json::contains_bytes(line, b"compacted");
        if !want {
            return Ok(true);
        }
        let Some(record) = rollout::object(line) else {
            return Ok(true);
        };
        let payload = &record["payload"];
        match text(&record["type"]) {
            "session_meta" if !meta_seen => {
                meta_seen = true;
                usage = Usage::new(payload);
            }
            "turn_context" => usage.turn(payload),
            "event_msg" if payload["type"] == "token_count" => {
                usage.consume(payload);
            }
            "token_usage_record" => usage.record(payload),
            "compacted" => usage.compacted(payload),
            _ => {}
        }
        Ok(true)
    })?;
    Ok(usage.totals())
}

fn summary(path: &Path) -> crate::Result<Child> {
    let mut id = rollout::id(path);
    let mut nickname = None;
    let mut usage = Usage::default();
    let mut meta_seen = false;
    let mut latest = None;
    let mut final_answer = None;
    let fallback = crate::session::timestamp::Timestamp::try_from(
        path.metadata()?.modified()?,
    )?
    .as_millisecond();
    rollout::scan(path, &mut |_| Ok(()), |record, _| {
        let payload = &record["payload"];
        match text(&record["type"]) {
            // A forked rollout replays its parent's session_meta later.
            "session_meta" if !meta_seen => {
                meta_seen = true;
                if let Some(meta_id) =
                    payload["id"].as_str().filter(|id| !id.is_empty())
                {
                    meta_id.clone_into(&mut id);
                }
                nickname =
                    payload["agent_nickname"].as_str().map(str::to_owned);
                usage = Usage::new(payload);
            }
            "turn_context" => usage.turn(payload),
            "event_msg" if payload["type"] == "token_count" => {
                usage.consume(payload);
            }
            "token_usage_record" => usage.record(payload),
            "compacted" => usage.compacted(payload),
            "response_item"
                if payload["type"] == "message"
                    && payload["role"] == "assistant" =>
            {
                let body = payload["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|item| item["type"] == "output_text")
                    .filter_map(|item| item["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let body = crate::providers::text::clean(&body);
                if body.is_empty() {
                    return Ok(());
                }
                let time = time(&record).unwrap_or(fallback);
                let mut message = Message::new(
                    text(&payload["id"]).to_owned(),
                    "assistant",
                    time,
                    vec![Part::text(body, time)],
                );
                message.agent = Some("codex".into());
                if record["phase"] == "final_answer"
                    || payload["phase"] == "final_answer"
                {
                    final_answer = Some(message.clone());
                }
                latest = Some(message);
            }
            _ => {}
        }
        Ok(())
    })?;
    let message = final_answer.or(latest).map(|mut message| {
        if message.id.is_empty() {
            message.id = format!("codex-subagent-{id}");
        }
        message.subagent_id = Some(id);
        message.nickname = nickname;
        message
    });
    Ok(Child {
        totals: usage.totals(),
        message,
    })
}

fn reported(
    messages: &[Message],
    peer_flags: &[bool],
    message: &Message,
) -> bool {
    let reply = message.parts.iter().find_map(|part| match part {
        Part::Text(part) => Some(&part.text),
        _ => None,
    });
    messages.iter().enumerate().any(|(index, visible)| {
        let is_peer = peer_flags.get(index).copied().unwrap_or(false);
        let same_text = reply.is_some()
            && visible.parts.iter().any(|part| {
                matches!(part, Part::Text(part) if Some(&part.text) == reply)
            });
        let same_id = message.subagent_id.is_some()
            && message.subagent_id == visible.subagent_id;
        let different_id = message.subagent_id.is_some()
            && visible.subagent_id.is_some()
            && message.subagent_id != visible.subagent_id;
        let same_nickname =
            message.nickname.is_some() && message.nickname == visible.nickname;
        if is_peer {
            same_text && (same_id || (!different_id && same_nickname))
        } else {
            same_id || (!different_id && same_nickname && same_text)
        }
    })
}

/// Adds subagent usage and, when the parent never received a completion
/// notification, the subagent's final reply.
pub fn merge(
    paths: &[PathBuf],
    messages: &mut Vec<Message>,
    peer_flags: &mut Vec<bool>,
    totals: &mut Totals,
    diagnostics: &mut DiagnosticSink<'_>,
) -> crate::Result<()> {
    let mut children = Vec::new();
    for path in paths {
        match summary(path) {
            Ok(child) => children.push(child),
            Err(error) => diagnostics(
                RecoverableDiagnostic::MessageConvertFailed(error.to_string()),
            )?,
        }
    }
    children.sort_by_key(|child| {
        child
            .message
            .as_ref()
            .map_or(0, |message| message.time_created)
    });
    for child in children {
        *totals += child.totals;
        let Some(message) = child.message else {
            continue;
        };
        if reported(messages, peer_flags, &message) {
            continue;
        }
        let index = messages
            .iter()
            .rposition(|visible| visible.time_created <= message.time_created)
            .map_or(0, |index| index + 1);
        messages.insert(index, message);
        peer_flags.insert(index, false);
    }
    Ok(())
}
