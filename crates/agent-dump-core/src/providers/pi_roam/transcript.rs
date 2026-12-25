use crate::compat::value::{field, text};
use crate::providers::pi::transcript::{
    apply_pi_usage, parse_codemode_args, pi_content_parts, pi_stats,
};
use crate::providers::sqlite::connection::has_table;
use crate::session::timestamp::Timestamp;
use crate::session::{
    Message, Part, Stats, ToolPart, epoch_seconds, parse_timestamp,
};
use rusqlite::{Connection, Row, params, types::ValueRef};
use serde::Deserialize;
use serde::de::{self, IgnoredAny, SeqAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;

pub(super) const CONVERSATIONS_TABLE: &str = "pi.harness.durable:conversations";
pub(super) const ENTRIES_TABLE: &str = "pi.harness.durable:entries";

const INPUT_ENTRY: &str = "pi.harness.input";
const USER_ENTRY: &str = "pi.user";
const ASSISTANT_ENTRY: &str = "pi.assistant";
const TOOL_RESULT_ENTRY: &str = "pi.tool-result";
const COMPACTION_ENTRY: &str = "pi.compaction";
const RESET_ENTRY: &str = "pi.reset";
const SYSTEM_ENTRY: &str = "pi.system";
const CHAT_ENTRY: &str = "pi.sessions.chat";
const REQUEST_ENTRY: &str = "pi.things.request";
const REPLY_ENTRY: &str = "pi.things.reply";
const CODEMODE_TOOL: &str = "codemode";
const SUBAGENT_TOOL_PREFIX: &str = "pi__subagents__tools__";

// packages/durable/src/harness/compaction.ts wraps compaction summaries for the model.
const SUMMARY_PREFIX: &str = "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";
const SUMMARY_SUFFIX: &str = "\n</summary>";

#[derive(Clone, Debug)]
pub(super) struct ConversationMeta {
    pub id: i64,
    pub parent_conversation_id: Option<i64>,
    pub parent_at: Option<i64>,
    pub owner_conversation_id: i64,
}

#[derive(Clone, Debug, Default)]
pub(super) struct SubagentLinks {
    pub session_id: String,
    pub current_conversation: i64,
    pub conv_to_name: HashMap<String, String>,
    pub name_to_conv: HashMap<String, String>,
}

impl SubagentLinks {
    pub fn child_id(&self, conv_key: &str) -> Option<String> {
        let conv_id = conv_key.trim().parse::<i64>().ok()?;
        (conv_id > 0 && conv_id != self.current_conversation)
            .then(|| format!("{}.{conv_id}", self.session_id))
    }

    pub fn resolve_tool(
        &self,
        tool_name: &str,
        args: &Value,
        subject: Option<&Value>,
        details: Option<&Value>,
    ) -> Option<(String, Option<String>)> {
        let action = tool_name.strip_prefix(SUBAGENT_TOOL_PREFIX)?;
        if !matches!(action, "spawn" | "send" | "answer" | "update" | "stop") {
            return None;
        }
        let arg_name = args
            .get("name")
            .or_else(|| args.get("to"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != "main");
        let conv_key = conversation_field(subject)
            .or_else(|| conversation_field(details))
            .or_else(|| {
                arg_name
                    .and_then(|name| self.name_to_conv.get(name))
                    .map(String::as_str)
            })?;
        let child_id = self.child_id(conv_key)?;
        let nickname = arg_name
            .map(str::to_owned)
            .or_else(|| self.conv_to_name.get(conv_key).cloned())
            .filter(|name| !name.is_empty());
        Some((child_id, nickname))
    }
}

pub(super) struct ParsedTranscript {
    pub messages: Vec<Message>,
    pub stats: Stats,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct TranscriptSummary {
    pub message_count: usize,
    pub first_prompt: Option<String>,
    pub first_model: Option<String>,
    pub first_time: Option<i64>,
    pub last_time: Option<i64>,
}

pub(super) fn timestamp_ms(value: &Value) -> Option<i64> {
    if let Some(ms) = value.as_i64() {
        return (ms > 0).then_some(ms);
    }
    if let Some(ms) = value.as_f64().filter(|v| v.is_finite() && *v > 0.0) {
        return epoch_seconds(ms / 1000.0).map(Timestamp::as_millisecond);
    }
    parse_timestamp(value.as_str()?.trim()).map(Timestamp::as_millisecond)
}

macro_rules! ignore_other_json {
    ($default:expr $(, $skip:ident)*) => {
        ignore_other_json!(@emit $default; ($($skip),*); bool, i64, u64, f64, str, none, unit, seq, map);
    };
    (@emit $default:expr; $skips:tt; $($kind:ident),*) => {
        $(ignore_other_json!(@one $kind, $default, $skips);)*
    };
    (@one bool, $default:expr, $skips:tt) => {
        ignore_other_json!(@guard bool, $skips, fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> { Ok($default) });
    };
    (@one i64, $default:expr, $skips:tt) => {
        ignore_other_json!(@guard i64, $skips, fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> { Ok($default) });
    };
    (@one u64, $default:expr, $skips:tt) => {
        ignore_other_json!(@guard u64, $skips, fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> { Ok($default) });
    };
    (@one f64, $default:expr, $skips:tt) => {
        ignore_other_json!(@guard f64, $skips, fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> { Ok($default) });
    };
    (@one str, $default:expr, $skips:tt) => {
        ignore_other_json!(@guard str, $skips, fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> { Ok($default) });
    };
    (@one none, $default:expr, $skips:tt) => {
        ignore_other_json!(@guard none, $skips, fn visit_none<E>(self) -> Result<Self::Value, E> { Ok($default) });
    };
    (@one unit, $default:expr, $skips:tt) => {
        ignore_other_json!(@guard unit, $skips, fn visit_unit<E>(self) -> Result<Self::Value, E> { Ok($default) });
    };
    (@one seq, $default:expr, $skips:tt) => {
        ignore_other_json!(@guard seq, $skips, fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok($default)
        });
    };
    (@one map, $default:expr, $skips:tt) => {
        ignore_other_json!(@guard map, $skips, fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok($default)
        });
    };
    (@guard $target:ident, (), $item:item) => { $item };
    (@guard $target:ident, ($head:ident $(, $tail:ident)*), $item:item) => {
        ignore_other_json!(@eq $target, $head, ($($tail),*), $item);
    };
    (@eq bool, bool, $tail:tt, $item:item) => {};
    (@eq i64, i64, $tail:tt, $item:item) => {};
    (@eq u64, u64, $tail:tt, $item:item) => {};
    (@eq f64, f64, $tail:tt, $item:item) => {};
    (@eq str, str, $tail:tt, $item:item) => {};
    (@eq none, none, $tail:tt, $item:item) => {};
    (@eq unit, unit, $tail:tt, $item:item) => {};
    (@eq seq, seq, $tail:tt, $item:item) => {};
    (@eq map, map, $tail:tt, $item:item) => {};
    (@eq $target:ident, $other:ident, $tail:tt, $item:item) => {
        ignore_other_json!(@guard $target, $tail, $item);
    };
}

#[derive(Deserialize)]
struct ConvRecord {
    #[serde(default)]
    parent: Option<ConvParent>,
}

#[derive(Deserialize)]
struct ConvParent {
    #[serde(default, rename = "conversationId")]
    conversation_id: OptI64,
    #[serde(default)]
    at: OptI64,
}

#[derive(Default)]
struct OptI64(Option<i64>);

impl<'de> Deserialize<'de> for OptI64 {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct OptI64Visitor;
        impl<'de> Visitor<'de> for OptI64Visitor {
            type Value = OptI64;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any json value")
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(OptI64(Some(v)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(OptI64(i64::try_from(v).ok()))
            }

            ignore_other_json!(OptI64(None), i64, u64);
        }
        deserializer.deserialize_any(OptI64Visitor)
    }
}

fn parse_conv_parent(bytes: &[u8]) -> (Option<i64>, Option<i64>) {
    if let Ok(parsed) = serde_json::from_slice::<ConvRecord>(bytes) {
        return parsed.parent.map_or((None, None), |parent| {
            (parent.conversation_id.0, parent.at.0)
        });
    }
    let record: Value =
        crate::compat::json::from_slice(bytes).unwrap_or(Value::Null);
    let parent = &record["parent"];
    (parent["conversationId"].as_i64(), parent["at"].as_i64())
}

pub(super) fn load_conversations(
    connection: &Connection,
) -> crate::Result<HashMap<i64, ConversationMeta>> {
    if !has_table(connection, CONVERSATIONS_TABLE)? {
        return Ok(HashMap::new());
    }
    let sql = format!(
        "SELECT id, owner_conversation_id, record FROM \"{CONVERSATIONS_TABLE}\" ORDER BY id"
    );
    let mut stmt = connection.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut out = HashMap::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let owner_conversation_id: i64 = row.get(1)?;
        let (parent_conversation_id, parent_at) =
            if let ValueRef::Text(bytes) = row.get_ref(2)? {
                parse_conv_parent(bytes)
            } else {
                let raw: String = row.get(2)?;
                parse_conv_parent(raw.as_bytes())
            };
        out.insert(
            id,
            ConversationMeta {
                id,
                parent_conversation_id,
                parent_at,
                owner_conversation_id,
            },
        );
    }
    Ok(out)
}

fn conversation_segments(
    conversation_id: i64,
    include_ancestors: bool,
    conversations: &HashMap<i64, ConversationMeta>,
) -> Vec<(i64, Option<i64>)> {
    if !include_ancestors {
        return vec![(conversation_id, None)];
    }
    let mut chain = Vec::new();
    let mut cur = conversation_id;
    let mut upper: Option<i64> = None;
    let mut seen = HashSet::new();
    while seen.insert(cur) {
        chain.push((cur, upper));
        let Some(meta) = conversations.get(&cur) else {
            break;
        };
        let (Some(parent_id), Some(at)) =
            (meta.parent_conversation_id, meta.parent_at)
        else {
            break;
        };
        upper = Some(upper.map_or(at, |prev| prev.min(at)));
        cur = parent_id;
    }
    chain.reverse();
    chain
}

fn row_json(row: &Row<'_>, index: usize) -> crate::Result<Value> {
    if let ValueRef::Text(bytes) = row.get_ref(index)? {
        crate::compat::json::from_slice(bytes)
    } else {
        let raw: String = row.get(index)?;
        crate::compat::json::from_str(&raw)
    }
}

pub(super) fn load_entries(
    connection: &Connection,
    conversation_id: i64,
    include_ancestors: bool,
    conversations: &HashMap<i64, ConversationMeta>,
) -> crate::Result<Vec<(i64, Value)>> {
    if !has_table(connection, ENTRIES_TABLE)? {
        return Ok(Vec::new());
    }
    let segments = conversation_segments(
        conversation_id,
        include_ancestors,
        conversations,
    );
    if let [(seg_conv, seg_upper)] = segments.as_slice() {
        let mut entries = Vec::new();
        if let Some(upper) = seg_upper {
            let sql = format!(
                "SELECT id, record FROM \"{ENTRIES_TABLE}\" \
                 WHERE conversation_id = ? AND id <= ? ORDER BY id ASC"
            );
            let mut stmt = connection.prepare(&sql)?;
            let mut rows = stmt.query(params![seg_conv, upper])?;
            while let Some(row) = rows.next()? {
                entries.push((row.get(0)?, row_json(row, 1)?));
            }
        } else {
            let sql = format!(
                "SELECT id, record FROM \"{ENTRIES_TABLE}\" \
                 WHERE conversation_id = ? ORDER BY id ASC"
            );
            let mut stmt = connection.prepare(&sql)?;
            let mut rows = stmt.query(params![seg_conv])?;
            while let Some(row) = rows.next()? {
                entries.push((row.get(0)?, row_json(row, 1)?));
            }
        }
        return Ok(entries);
    }

    // entries has no index on conversation_id, so scan once across segments.
    let seg_map: HashMap<i64, (usize, Option<i64>)> = segments
        .iter()
        .enumerate()
        .map(|(idx, &(conv, upper))| (conv, (idx, upper)))
        .collect();
    let mut buckets: Vec<Vec<(i64, Value)>> =
        (0..segments.len()).map(|_| Vec::new()).collect();
    let sql = format!(
        "SELECT id, conversation_id, record FROM \"{ENTRIES_TABLE}\" \
         ORDER BY id ASC"
    );
    let mut stmt = connection.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let conv_id: i64 = row.get(1)?;
        let Some(&(idx, upper)) = seg_map.get(&conv_id) else {
            continue;
        };
        let id: i64 = row.get(0)?;
        if upper.is_some_and(|max_id| id > max_id) {
            continue;
        }
        buckets[idx].push((id, row_json(row, 2)?));
    }
    let total: usize = buckets.iter().map(Vec::len).sum();
    let mut entries = Vec::with_capacity(total);
    for bucket in buckets {
        entries.extend(bucket);
    }
    Ok(entries)
}

pub(super) fn summarize_conversations(
    connection: &Connection,
    child_conv_ids: &[i64],
    main_conv: Option<i64>,
    conversations: &HashMap<i64, ConversationMeta>,
) -> crate::Result<HashMap<i64, TranscriptSummary>> {
    if !has_table(connection, ENTRIES_TABLE)? {
        return Ok(HashMap::new());
    }
    if main_conv.is_none()
        && let [target_conv] = child_conv_ids
    {
        let sql = format!(
            "SELECT id, record FROM \"{ENTRIES_TABLE}\" \
             WHERE conversation_id = ? ORDER BY id ASC"
        );
        let mut stmt = connection.prepare(&sql)?;
        let mut rows = stmt.query(params![target_conv])?;
        let mut builder = SummaryBuilder::default();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            builder.push_row(id, row, 1)?;
        }
        let mut out = HashMap::with_capacity(1);
        out.insert(*target_conv, builder.finish());
        return Ok(out);
    }

    let main_segments = main_conv.map_or_else(Vec::new, |main_id| {
        conversation_segments(main_id, true, conversations)
    });
    let sql = format!(
        "SELECT id, conversation_id, record FROM \"{ENTRIES_TABLE}\" \
         ORDER BY id ASC"
    );
    let mut stmt = connection.prepare(&sql)?;
    let mut rows = stmt.query([])?;

    if main_segments.len() <= 1 {
        let mut builders: HashMap<i64, SummaryBuilder> = HashMap::with_capacity(
            child_conv_ids.len() + usize::from(main_conv.is_some()),
        );
        for &conv_id in child_conv_ids {
            builders.entry(conv_id).or_default();
        }
        if let Some(main_id) = main_conv {
            builders.entry(main_id).or_default();
        }
        while let Some(row) = rows.next()? {
            let conv_id: i64 = row.get(1)?;
            let Some(builder) = builders.get_mut(&conv_id) else {
                continue;
            };
            let id: i64 = row.get(0)?;
            builder.push_row(id, row, 2)?;
        }
        return Ok(builders
            .into_iter()
            .map(|(conv_id, builder)| (conv_id, builder.finish()))
            .collect());
    }

    let mut builders: HashMap<i64, SummaryBuilder> = child_conv_ids
        .iter()
        .map(|&conv_id| (conv_id, SummaryBuilder::default()))
        .collect();
    let seg_map: HashMap<i64, (usize, Option<i64>)> = main_segments
        .iter()
        .enumerate()
        .map(|(idx, &(conv, upper))| (conv, (idx, upper)))
        .collect();
    let mut seg_buffers: Vec<Vec<(i64, Value)>> =
        (0..main_segments.len()).map(|_| Vec::new()).collect();

    while let Some(row) = rows.next()? {
        let conv_id: i64 = row.get(1)?;
        let seg_match = seg_map.get(&conv_id).copied();
        let has_builder = builders.contains_key(&conv_id);
        if seg_match.is_none() && !has_builder {
            continue;
        }
        let id: i64 = row.get(0)?;
        let need_seg = seg_match
            .is_some_and(|(_, upper)| upper.is_none_or(|max_id| id <= max_id));
        if need_seg {
            let record = row_json(row, 2)?;
            if let Some(builder) = builders.get_mut(&conv_id) {
                builder.push_value(id, &record);
            }
            let (idx, _) = seg_match.unwrap();
            seg_buffers[idx].push((id, record));
        } else if let Some(builder) = builders.get_mut(&conv_id) {
            builder.push_row(id, row, 2)?;
        }
    }

    let mut out: HashMap<i64, TranscriptSummary> = builders
        .into_iter()
        .map(|(conv_id, builder)| (conv_id, builder.finish()))
        .collect();
    if let Some(main_id) = main_conv {
        let mut main_builder = SummaryBuilder::default();
        for bucket in seg_buffers {
            for (id, record) in bucket {
                main_builder.push_value(id, &record);
            }
        }
        out.insert(main_id, main_builder.finish());
    }
    Ok(out)
}

#[derive(Default)]
struct OptStr<'a>(Option<Cow<'a, str>>);

impl<'de: 'a, 'a> Deserialize<'de> for OptStr<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct OptStrVisitor;
        impl<'de> Visitor<'de> for OptStrVisitor {
            type Value = OptStr<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any json value")
            }

            fn visit_borrowed_str<E>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(OptStr(Some(Cow::Borrowed(v))))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptStr(Some(Cow::Owned(v.to_owned()))))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(OptStr(Some(Cow::Owned(v))))
            }

            ignore_other_json!(OptStr(None), str);
        }
        deserializer.deserialize_any(OptStrVisitor)
    }
}

#[derive(Default)]
struct OptTimestamp(Option<i64>);

impl<'de> Deserialize<'de> for OptTimestamp {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct TsVisitor;
        impl<'de> Visitor<'de> for TsVisitor {
            type Value = OptTimestamp;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any json timestamp")
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(OptTimestamp((v > 0).then_some(v)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                if let Ok(ms) = i64::try_from(v) {
                    return Ok(OptTimestamp((ms > 0).then_some(ms)));
                }
                #[allow(
                    clippy::cast_precision_loss,
                    reason = "Matches Value::as_f64 fallback for u64 above i64::MAX"
                )]
                let ms = v as f64;
                Ok(OptTimestamp(
                    (ms.is_finite() && ms > 0.0)
                        .then(|| {
                            epoch_seconds(ms / 1000.0)
                                .map(Timestamp::as_millisecond)
                        })
                        .flatten(),
                ))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(OptTimestamp(
                    (v.is_finite() && v > 0.0)
                        .then(|| {
                            epoch_seconds(v / 1000.0)
                                .map(Timestamp::as_millisecond)
                        })
                        .flatten(),
                ))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptTimestamp(
                    parse_timestamp(v.trim()).map(Timestamp::as_millisecond),
                ))
            }

            ignore_other_json!(OptTimestamp(None), i64, u64, f64, str);
        }
        deserializer.deserialize_any(TsVisitor)
    }
}

#[derive(Default)]
struct OptAuthorKind<'a>(Option<Cow<'a, str>>);

impl<'de: 'a, 'a> Deserialize<'de> for OptAuthorKind<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct AuthorVisitor;
        impl<'de> Visitor<'de> for AuthorVisitor {
            type Value = OptAuthorKind<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("author object or other value")
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut kind = None;
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    if key == "kind" {
                        kind = map.next_value::<OptStr<'de>>()?.0;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(OptAuthorKind(kind))
            }

            ignore_other_json!(OptAuthorKind(None), map);
        }
        deserializer.deserialize_any(AuthorVisitor)
    }
}

#[derive(Default)]
struct OptUsize(Option<usize>);

impl<'de> Deserialize<'de> for OptUsize {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct OptUsizeVisitor;
        impl<'de> Visitor<'de> for OptUsizeVisitor {
            type Value = OptUsize;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any json value")
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(OptUsize(usize::try_from(v).ok()))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(OptUsize(usize::try_from(v).ok()))
            }

            ignore_other_json!(OptUsize(None), i64, u64);
        }
        deserializer.deserialize_any(OptUsizeVisitor)
    }
}

struct MentionBlocksItem(usize);

impl<'de> Deserialize<'de> for MentionBlocksItem {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct ItemVisitor;
        impl<'de> Visitor<'de> for ItemVisitor {
            type Value = MentionBlocksItem;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("mention object or other value")
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut blocks = 0;
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    if key == "blocks" {
                        blocks = map.next_value::<OptUsize>()?.0.unwrap_or(0);
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(MentionBlocksItem(blocks))
            }

            ignore_other_json!(MentionBlocksItem(0), map);
        }
        deserializer.deserialize_any(ItemVisitor)
    }
}

#[derive(Default)]
struct OptMentionBlocks(usize);

impl<'de> Deserialize<'de> for OptMentionBlocks {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct BlocksVisitor;
        impl<'de> Visitor<'de> for BlocksVisitor {
            type Value = OptMentionBlocks;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("mentions array or other value")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut total = 0usize;
                while let Some(MentionBlocksItem(blocks)) =
                    seq.next_element()?
                {
                    total = total.saturating_add(blocks);
                }
                Ok(OptMentionBlocks(total))
            }

            ignore_other_json!(OptMentionBlocks(0), seq);
        }
        deserializer.deserialize_any(BlocksVisitor)
    }
}

#[derive(Default)]
struct OptSummaryData<'a>(Option<SummaryData<'a>>);

#[derive(Default)]
struct SummaryData<'a> {
    chat_is_object: bool,
    author_kind: Option<Cow<'a, str>>,
    mention_blocks: usize,
    sent_at: Option<i64>,
    said: Option<Cow<'a, str>>,
}

impl<'de: 'a, 'a> Deserialize<'de> for OptSummaryData<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct DataVisitor;
        impl<'de> Visitor<'de> for DataVisitor {
            type Value = OptSummaryData<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("data object or other value")
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut data = SummaryData::default();
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    match key.as_ref() {
                        "chat" => {
                            let raw: Option<&'de RawValue> =
                                map.next_value()?;
                            data.chat_is_object = raw.is_some_and(|v| {
                                v.get().trim_start().starts_with('{')
                            });
                        }
                        "author" => {
                            data.author_kind =
                                map.next_value::<OptAuthorKind<'de>>()?.0;
                        }
                        "mentions" => {
                            data.mention_blocks =
                                map.next_value::<OptMentionBlocks>()?.0;
                        }
                        "sentAt" => {
                            data.sent_at = map.next_value::<OptTimestamp>()?.0;
                        }
                        "said" => {
                            data.said = map.next_value::<OptStr<'de>>()?.0;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(OptSummaryData(Some(data)))
            }

            ignore_other_json!(OptSummaryData(None), map);
        }
        deserializer.deserialize_any(DataVisitor)
    }
}

#[derive(Default)]
struct OptModelMsg<'a>(Option<SummaryModelMsg<'a>>);

#[derive(Default)]
struct SummaryModelMsg<'a> {
    timestamp: Option<i64>,
    model: Option<Cow<'a, str>>,
    stop_reason: Option<Cow<'a, str>>,
    error_message: Option<Cow<'a, str>>,
    tool_call_id: Option<Cow<'a, str>>,
    usage: Option<&'a RawValue>,
    content: Option<&'a RawValue>,
}

impl<'de: 'a, 'a> Deserialize<'de> for OptModelMsg<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct MsgVisitor;
        impl<'de> Visitor<'de> for MsgVisitor {
            type Value = OptModelMsg<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("model message object or other value")
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut msg = SummaryModelMsg::default();
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    match key.as_ref() {
                        "timestamp" => {
                            msg.timestamp = map.next_value::<OptTimestamp>()?.0;
                        }
                        "model" => {
                            msg.model = map.next_value::<OptStr<'de>>()?.0;
                        }
                        "stopReason" => {
                            msg.stop_reason =
                                map.next_value::<OptStr<'de>>()?.0;
                        }
                        "errorMessage" => {
                            msg.error_message =
                                map.next_value::<OptStr<'de>>()?.0;
                        }
                        "toolCallId" => {
                            msg.tool_call_id =
                                map.next_value::<OptStr<'de>>()?.0;
                        }
                        "usage" => {
                            msg.usage =
                                map.next_value::<Option<&'de RawValue>>()?;
                        }
                        "content" => {
                            msg.content =
                                map.next_value::<Option<&'de RawValue>>()?;
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(OptModelMsg(Some(msg)))
            }

            ignore_other_json!(OptModelMsg(None), map);
        }
        deserializer.deserialize_any(MsgVisitor)
    }
}

#[derive(Default)]
struct FirstModelMessage<'a>(Option<SummaryModelMsg<'a>>);

impl<'de: 'a, 'a> Deserialize<'de> for FirstModelMessage<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct FirstVisitor;
        impl<'de> Visitor<'de> for FirstVisitor {
            type Value = FirstModelMessage<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("model array or other value")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let first = seq
                    .next_element::<OptModelMsg<'de>>()?
                    .and_then(|msg| msg.0);
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(FirstModelMessage(first))
            }

            ignore_other_json!(FirstModelMessage(None), seq);
        }
        deserializer.deserialize_any(FirstVisitor)
    }
}

#[derive(Deserialize)]
struct SummaryRecord<'a> {
    #[serde(borrow, default)]
    kind: OptStr<'a>,
    #[serde(borrow, default)]
    data: OptSummaryData<'a>,
    #[serde(borrow, default)]
    model: FirstModelMessage<'a>,
}

enum RawContent<'a> {
    Str(Cow<'a, str>),
    Array(Vec<RawContentItem<'a>>),
    Other,
}

enum RawContentItem<'a> {
    Str(Cow<'a, str>),
    Obj {
        kind: Option<Cow<'a, str>>,
        text: Option<Cow<'a, str>>,
        thinking: Option<Cow<'a, str>>,
        name: Option<Cow<'a, str>>,
        id: Option<Cow<'a, str>>,
    },
    Other,
}

impl<'de: 'a, 'a> Deserialize<'de> for RawContentItem<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct ItemVisitor;
        impl<'de> Visitor<'de> for ItemVisitor {
            type Value = RawContentItem<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("content item")
            }

            fn visit_borrowed_str<E>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(RawContentItem::Str(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(RawContentItem::Str(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(RawContentItem::Str(Cow::Owned(v)))
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut kind = None;
                let mut text = None;
                let mut thinking = None;
                let mut name = None;
                let mut id = None;
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    match key.as_ref() {
                        "type" => kind = map.next_value::<OptStr<'de>>()?.0,
                        "text" => text = map.next_value::<OptStr<'de>>()?.0,
                        "thinking" => {
                            thinking = map.next_value::<OptStr<'de>>()?.0;
                        }
                        "name" => name = map.next_value::<OptStr<'de>>()?.0,
                        "id" => id = map.next_value::<OptStr<'de>>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(RawContentItem::Obj {
                    kind,
                    text,
                    thinking,
                    name,
                    id,
                })
            }

            ignore_other_json!(RawContentItem::Other, str, map);
        }
        deserializer.deserialize_any(ItemVisitor)
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for RawContent<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct ContentVisitor;
        impl<'de> Visitor<'de> for ContentVisitor {
            type Value = RawContent<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("content string or array")
            }

            fn visit_borrowed_str<E>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(RawContent::Str(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(RawContent::Str(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(RawContent::Str(Cow::Owned(v)))
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) =
                    seq.next_element::<RawContentItem<'de>>()?
                {
                    items.push(item);
                }
                Ok(RawContent::Array(items))
            }

            ignore_other_json!(RawContent::Other, str, seq);
        }
        deserializer.deserialize_any(ContentVisitor)
    }
}

struct ContentSummary {
    has_parts: bool,
    survives_clean: bool,
    first_prompt: Option<String>,
}

fn summarize_raw_content(
    raw: Option<&RawValue>,
    slice_range: Option<(usize, usize)>,
    strip_t3: bool,
    need_prompt: bool,
    mut open_calls: Option<&mut HashSet<String>>,
) -> ContentSummary {
    let Some(raw) = raw else {
        return ContentSummary {
            has_parts: false,
            survives_clean: false,
            first_prompt: None,
        };
    };
    let Ok(parsed) = serde_json::from_str::<RawContent<'_>>(raw.get()) else {
        return ContentSummary {
            has_parts: false,
            survives_clean: false,
            first_prompt: None,
        };
    };
    match parsed {
        RawContent::Str(text) => {
            if text.trim().is_empty() {
                return ContentSummary {
                    has_parts: false,
                    survives_clean: false,
                    first_prompt: None,
                };
            }
            let first_prompt =
                need_prompt.then(|| super::normalize_line(&text)).flatten();
            let survives = if strip_t3 {
                !crate::providers::text::clean_user(&text).is_empty()
            } else {
                !crate::providers::text::clean(&text).is_empty()
            };
            ContentSummary {
                has_parts: true,
                survives_clean: survives,
                first_prompt,
            }
        }
        RawContent::Array(items) => {
            let slice = if let Some((start, expansions)) = slice_range {
                let end = items.len().saturating_sub(expansions);
                if start >= end {
                    &[][..]
                } else {
                    &items[start..end]
                }
            } else {
                &items[..]
            };
            let mut has_parts = false;
            let mut survives_clean = false;
            let mut first_prompt: Option<String> = None;
            for item in slice {
                match item {
                    RawContentItem::Str(text) => {
                        if text.trim().is_empty() {
                            continue;
                        }
                        has_parts = true;
                        if need_prompt && first_prompt.is_none() {
                            first_prompt = super::normalize_line(text);
                        }
                        if !survives_clean {
                            survives_clean = if strip_t3 {
                                !crate::providers::text::clean_user(text)
                                    .is_empty()
                            } else {
                                !crate::providers::text::clean(text).is_empty()
                            };
                        }
                    }
                    RawContentItem::Obj {
                        kind,
                        text,
                        thinking,
                        name,
                        id,
                    } => match kind.as_deref() {
                        Some("text") => {
                            let value = text.as_deref().unwrap_or("").trim();
                            if value.is_empty() {
                                continue;
                            }
                            has_parts = true;
                            if need_prompt && first_prompt.is_none() {
                                first_prompt = super::normalize_line(value);
                            }
                            if !survives_clean {
                                survives_clean = if strip_t3 {
                                    !crate::providers::text::clean_user(value)
                                        .is_empty()
                                } else {
                                    !crate::providers::text::clean(value)
                                        .is_empty()
                                };
                            }
                        }
                        Some("thinking") => {
                            let value =
                                thinking.as_deref().unwrap_or("").trim();
                            if value.is_empty() {
                                continue;
                            }
                            has_parts = true;
                            if !survives_clean {
                                survives_clean =
                                    !crate::providers::text::clean(value)
                                        .is_empty();
                            }
                        }
                        Some("toolCall") => {
                            let tool_name =
                                name.as_deref().unwrap_or("").trim();
                            let call_id = id.as_deref().unwrap_or("").trim();
                            if !tool_name.is_empty() && !call_id.is_empty() {
                                has_parts = true;
                                survives_clean = true;
                                if let Some(calls) = open_calls.as_deref_mut() {
                                    calls.insert(call_id.to_owned());
                                }
                            }
                        }
                        Some("image") => {
                            has_parts = true;
                            survives_clean = true;
                        }
                        _ => {}
                    },
                    RawContentItem::Other => {}
                }
            }
            ContentSummary {
                has_parts,
                survives_clean,
                first_prompt,
            }
        }
        RawContent::Other => ContentSummary {
            has_parts: false,
            survives_clean: false,
            first_prompt: None,
        },
    }
}

fn raw_model_plain_text(raw: Option<&RawValue>) -> Option<String> {
    let parsed = serde_json::from_str::<RawContent<'_>>(raw?.get()).ok()?;
    let text = match parsed {
        RawContent::Str(text) => text.into_owned(),
        RawContent::Array(items) => items
            .into_iter()
            .filter_map(|item| match item {
                RawContentItem::Obj {
                    kind: Some(kind),
                    text: Some(text),
                    ..
                } if kind == "text" => Some(text.into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        RawContent::Other => return None,
    };
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn has_positive_pi_usage(usage: &Value) -> bool {
    let mut probe = Message::new(
        String::new(),
        "assistant",
        0,
        vec![Part::text(String::new(), 0)],
    );
    apply_pi_usage(&mut probe, usage);
    let mut messages = vec![probe];
    crate::providers::text::clean_messages(&mut messages);
    !messages.is_empty()
}

fn any_part_survives_clean(parts: &[Part], strip_t3: bool) -> bool {
    parts.iter().any(|part| match part {
        Part::Text(text) => {
            if strip_t3 {
                !crate::providers::text::clean_user(&text.text).is_empty()
            } else {
                !crate::providers::text::clean(&text.text).is_empty()
            }
        }
        Part::Reasoning(text) => {
            !crate::providers::text::clean(&text.text).is_empty()
        }
        Part::Plan(plan) => {
            !crate::providers::text::clean(&plan.input).is_empty()
        }
        Part::Tool(_)
        | Part::Image(_)
        | Part::StepStart(_)
        | Part::StepFinish(_)
        | Part::Unknown(_) => true,
    })
}

fn parts_title(parts: &[Part]) -> Option<String> {
    parts.iter().find_map(|part| match part {
        Part::Text(part) => super::normalize_line(&part.text),
        _ => None,
    })
}

#[derive(Default)]
struct SummaryBuilder {
    message_count: usize,
    open_calls: HashSet<String>,
    first_prompt: Option<String>,
    first_model: Option<String>,
    first_time: Option<i64>,
    last_time: Option<i64>,
}

impl SummaryBuilder {
    fn finish(self) -> TranscriptSummary {
        TranscriptSummary {
            message_count: self.message_count,
            first_prompt: self.first_prompt,
            first_model: self.first_model,
            first_time: self.first_time,
            last_time: self.last_time,
        }
    }

    fn record_time(&mut self, time: i64) {
        if time > 0 {
            self.first_time =
                Some(self.first_time.map_or(time, |prev| prev.min(time)));
            self.last_time =
                Some(self.last_time.map_or(time, |prev| prev.max(time)));
        }
    }

    fn push_row(
        &mut self,
        entry_id: i64,
        row: &Row<'_>,
        col_index: usize,
    ) -> crate::Result<()> {
        if let ValueRef::Text(bytes) = row.get_ref(col_index)? {
            self.push_bytes(entry_id, bytes)
        } else {
            let raw: String = row.get(col_index)?;
            self.push_bytes(entry_id, raw.as_bytes())
        }
    }

    fn push_bytes(&mut self, entry_id: i64, bytes: &[u8]) -> crate::Result<()> {
        let Ok(parsed) = serde_json::from_slice::<SummaryRecord<'_>>(bytes)
        else {
            let record = crate::compat::json::from_slice(bytes)?;
            self.push_value(entry_id, &record);
            return Ok(());
        };
        let kind = parsed.kind.0.as_deref().unwrap_or("");
        if !matches!(
            kind,
            SYSTEM_ENTRY
                | REQUEST_ENTRY
                | INPUT_ENTRY
                | USER_ENTRY
                | CHAT_ENTRY
                | COMPACTION_ENTRY
                | RESET_ENTRY
                | ASSISTANT_ENTRY
                | TOOL_RESULT_ENTRY
        ) {
            let record = crate::compat::json::from_slice(bytes)?;
            self.push_value(entry_id, &record);
            return Ok(());
        }

        let time = if kind == CHAT_ENTRY
            && let Some(ms) = parsed.data.0.as_ref().and_then(|d| d.sent_at)
        {
            ms
        } else {
            parsed
                .model
                .0
                .as_ref()
                .and_then(|m| m.timestamp)
                .unwrap_or(0)
        };
        self.record_time(time);

        match kind {
            SYSTEM_ENTRY | REQUEST_ENTRY => {}
            INPUT_ENTRY => {
                let Some(source) = parsed.model.0.as_ref() else {
                    return Ok(());
                };
                let (chat_is_object, mention_blocks, author_kind) =
                    parsed.data.0.as_ref().map_or((false, 0, ""), |data| {
                        (
                            data.chat_is_object,
                            data.mention_blocks,
                            data.author_kind.as_deref().unwrap_or(""),
                        )
                    });
                let start = usize::from(chat_is_object) + 1;
                let need_prompt = self.first_prompt.is_none()
                    && matches!(author_kind, "person" | "conversation" | "");
                let summary = summarize_raw_content(
                    source.content,
                    Some((start, mention_blocks)),
                    true,
                    need_prompt,
                    None,
                );
                if summary.has_parts {
                    if need_prompt {
                        self.first_prompt = summary.first_prompt;
                    }
                    if summary.survives_clean {
                        self.message_count += 1;
                    }
                }
            }
            USER_ENTRY => {
                let Some(source) = parsed.model.0.as_ref() else {
                    return Ok(());
                };
                let need_prompt = self.first_prompt.is_none();
                let summary = summarize_raw_content(
                    source.content,
                    None,
                    true,
                    need_prompt,
                    None,
                );
                if summary.has_parts {
                    if need_prompt {
                        self.first_prompt = summary.first_prompt;
                    }
                    if summary.survives_clean {
                        self.message_count += 1;
                    }
                }
            }
            CHAT_ENTRY => {
                let said = parsed
                    .data
                    .0
                    .as_ref()
                    .and_then(|d| d.said.as_deref())
                    .unwrap_or("");
                if said.trim().is_empty() {
                    return Ok(());
                }
                if self.first_prompt.is_none() {
                    self.first_prompt = super::normalize_line(said);
                }
                if !crate::providers::text::clean_user(said).is_empty() {
                    self.message_count += 1;
                }
            }
            COMPACTION_ENTRY => {
                let Some(source) = parsed.model.0.as_ref() else {
                    return Ok(());
                };
                if let Some(raw) = raw_model_plain_text(source.content) {
                    let unwrapped = raw
                        .strip_prefix(SUMMARY_PREFIX)
                        .and_then(|rest| rest.strip_suffix(SUMMARY_SUFFIX))
                        .unwrap_or(&raw)
                        .trim();
                    if !unwrapped.is_empty()
                        && !crate::providers::text::clean(unwrapped).is_empty()
                    {
                        self.message_count += 1;
                    }
                }
            }
            RESET_ENTRY => {
                let Some(source) = parsed.model.0.as_ref() else {
                    return Ok(());
                };
                if let Some(note) = raw_model_plain_text(source.content)
                    && !crate::providers::text::clean(&note).is_empty()
                {
                    self.message_count += 1;
                }
            }
            ASSISTANT_ENTRY => {
                let Some(source) = parsed.model.0.as_ref() else {
                    return Ok(());
                };
                let mut summary = summarize_raw_content(
                    source.content,
                    None,
                    false,
                    false,
                    Some(&mut self.open_calls),
                );
                if source.stop_reason.as_deref() == Some("error")
                    && let Some(err) = source
                        .error_message
                        .as_deref()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                {
                    summary.has_parts = true;
                    if !summary.survives_clean
                        && !crate::providers::text::clean(err).is_empty()
                    {
                        summary.survives_clean = true;
                    }
                }
                let usage_obj = source
                    .usage
                    .filter(|raw| raw.get().trim_start().starts_with('{'));
                if !summary.has_parts && usage_obj.is_none() {
                    return Ok(());
                }
                let keep = !summary.has_parts
                    || summary.survives_clean
                    || usage_obj.is_some_and(|raw| {
                        crate::compat::json::from_str(raw.get())
                            .is_ok_and(|value| has_positive_pi_usage(&value))
                    });
                if keep {
                    self.message_count += 1;
                    if self.first_model.is_none()
                        && let Some(model) = source
                            .model
                            .as_deref()
                            .map(str::trim)
                            .filter(|m| !m.is_empty())
                    {
                        self.first_model = Some(model.to_owned());
                    }
                }
            }
            TOOL_RESULT_ENTRY => {
                let Some(source) = parsed.model.0.as_ref() else {
                    return Ok(());
                };
                let raw = source.tool_call_id.as_deref().map_or("", str::trim);
                let matched = if raw.is_empty() {
                    self.open_calls.remove(&entry_id.to_string())
                } else {
                    self.open_calls.remove(raw)
                };
                if !matched {
                    self.message_count += 1;
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn push_value(&mut self, entry_id: i64, record: &Value) {
        let kind = text(&record["kind"]);
        let time = entry_timestamp(record, kind);
        self.record_time(time);

        match kind {
            SYSTEM_ENTRY | REQUEST_ENTRY => {}
            INPUT_ENTRY => {
                let Some(source) = first_model_message(record) else {
                    return;
                };
                let data = &record["data"];
                let content = said_parts(&source["content"], data);
                let parts = pi_content_parts(&content, time);
                if parts.is_empty() {
                    return;
                }
                if self.first_prompt.is_none()
                    && matches!(
                        text(&data["author"]["kind"]),
                        "person" | "conversation" | ""
                    )
                {
                    self.first_prompt = parts_title(&parts);
                }
                if any_part_survives_clean(&parts, true) {
                    self.message_count += 1;
                }
            }
            USER_ENTRY => {
                let Some(source) = first_model_message(record) else {
                    return;
                };
                let parts = pi_content_parts(&source["content"], time);
                if parts.is_empty() {
                    return;
                }
                if self.first_prompt.is_none() {
                    self.first_prompt = parts_title(&parts);
                }
                if any_part_survives_clean(&parts, true) {
                    self.message_count += 1;
                }
            }
            CHAT_ENTRY => {
                let said = field(&record["data"], "said");
                if said.trim().is_empty() {
                    return;
                }
                if self.first_prompt.is_none() {
                    self.first_prompt = super::normalize_line(&said);
                }
                if !crate::providers::text::clean_user(&said).is_empty() {
                    self.message_count += 1;
                }
            }
            COMPACTION_ENTRY => {
                if let Some(summary) = compaction_text(record)
                    && !crate::providers::text::clean(&summary).is_empty()
                {
                    self.message_count += 1;
                }
            }
            RESET_ENTRY => {
                if let Some(note) = model_plain_text(record)
                    && !crate::providers::text::clean(&note).is_empty()
                {
                    self.message_count += 1;
                }
            }
            ASSISTANT_ENTRY => {
                let Some(source) = first_model_message(record) else {
                    return;
                };
                let mut parts = pi_content_parts(&source["content"], time);
                if source["stopReason"] == "error"
                    && let Some(err) = source
                        .get("errorMessage")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                {
                    parts.push(Part::text(err.to_owned(), time));
                }
                let has_usage_obj = source["usage"].is_object();
                if parts.is_empty() && !has_usage_obj {
                    return;
                }
                for part in &parts {
                    if let Part::Tool(tool) = part {
                        self.open_calls.insert(tool.call_id.clone());
                    }
                }
                let keep = parts.is_empty()
                    || any_part_survives_clean(&parts, false)
                    || (has_usage_obj
                        && has_positive_pi_usage(&source["usage"]));
                if keep {
                    self.message_count += 1;
                    if self.first_model.is_none()
                        && let Some(model) = source["model"]
                            .as_str()
                            .map(str::trim)
                            .filter(|m| !m.is_empty())
                    {
                        self.first_model = Some(model.to_owned());
                    }
                }
            }
            TOOL_RESULT_ENTRY => {
                let Some(source) = first_model_message(record) else {
                    return;
                };
                let raw = text(&source["toolCallId"]).trim();
                let matched = if raw.is_empty() {
                    self.open_calls.remove(&entry_id.to_string())
                } else {
                    self.open_calls.remove(raw)
                };
                if !matched {
                    self.message_count += 1;
                }
            }
            _ => {
                if let Some(msg) =
                    decode_other_entry(entry_id, kind, record, time)
                {
                    let strip_t3 = msg.role == "user";
                    if self.first_prompt.is_none() && strip_t3 {
                        self.first_prompt = message_title(&msg);
                    }
                    if any_part_survives_clean(&msg.parts, strip_t3) {
                        self.message_count += 1;
                    }
                }
            }
        }
    }
}

pub(super) fn parse(
    entries: &[(i64, Value)],
    links: &SubagentLinks,
) -> crate::Result<ParsedTranscript> {
    let mut messages: Vec<Message> = Vec::new();
    let mut calls: HashMap<String, (usize, usize)> = HashMap::new();

    for (entry_id, record) in entries {
        let kind = text(&record["kind"]);
        let time = entry_timestamp(record, kind);

        match kind {
            SYSTEM_ENTRY | REQUEST_ENTRY => {}
            INPUT_ENTRY => {
                if let Some(msg) =
                    decode_harness_input(*entry_id, record, time, links)
                {
                    messages.push(msg);
                }
            }
            USER_ENTRY => {
                let Some(source) = first_model_message(record) else {
                    continue;
                };
                let parts = pi_content_parts(&source["content"], time);
                if parts.is_empty() {
                    continue;
                }
                let mut msg =
                    Message::new(entry_id.to_string(), "user", time, parts);
                stamp_entry(&mut msg, *entry_id, kind);
                messages.push(msg);
            }
            CHAT_ENTRY => {
                let said = field(&record["data"], "said");
                if said.trim().is_empty() {
                    continue;
                }
                let mut msg = Message::new(
                    entry_id.to_string(),
                    "user",
                    time,
                    vec![Part::text(said, time)],
                );
                stamp_entry(&mut msg, *entry_id, kind);
                messages.push(msg);
            }
            COMPACTION_ENTRY => {
                if let Some(summary) = compaction_text(record) {
                    let mut msg = Message::new(
                        entry_id.to_string(),
                        "compaction",
                        time,
                        vec![Part::text(summary, time)],
                    );
                    stamp_entry(&mut msg, *entry_id, kind);
                    messages.push(msg);
                }
            }
            RESET_ENTRY => {
                if let Some(note) = model_plain_text(record) {
                    let mut msg = Message::new(
                        entry_id.to_string(),
                        "branch_summary",
                        time,
                        vec![Part::text(note, time)],
                    );
                    stamp_entry(&mut msg, *entry_id, kind);
                    messages.push(msg);
                }
            }
            ASSISTANT_ENTRY => {
                if let Some(msg) =
                    decode_assistant(*entry_id, record, time, links)
                {
                    let msg_idx = messages.len();
                    for (part_idx, part) in msg.parts.iter().enumerate() {
                        if let Part::Tool(tool) = part {
                            calls.insert(
                                tool.call_id.clone(),
                                (msg_idx, part_idx),
                            );
                        }
                    }
                    messages.push(msg);
                }
            }
            TOOL_RESULT_ENTRY => {
                apply_tool_result(
                    *entry_id,
                    record,
                    time,
                    links,
                    &mut messages,
                    &mut calls,
                )?;
            }
            _ => {
                if let Some(msg) =
                    decode_other_entry(*entry_id, kind, record, time)
                {
                    messages.push(msg);
                }
            }
        }
    }

    for message in &mut messages {
        if message.role == "assistant" {
            let children: HashSet<&str> = message
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::Tool(tool) => tool.subagent_id.as_deref(),
                    _ => None,
                })
                .collect();
            if children.len() == 1 {
                message.subagent_id =
                    children.into_iter().next().map(str::to_owned);
            }
        }
    }

    crate::providers::text::clean_messages(&mut messages);
    let stats = pi_stats(&messages)?;

    Ok(ParsedTranscript { messages, stats })
}

fn first_model_message(record: &Value) -> Option<&Value> {
    record["model"]
        .as_array()?
        .first()
        .filter(|v| v.is_object())
}

fn entry_timestamp(record: &Value, kind: &str) -> i64 {
    if kind == CHAT_ENTRY
        && let Some(ms) = timestamp_ms(&record["data"]["sentAt"])
    {
        return ms;
    }
    first_model_message(record)
        .and_then(|msg| timestamp_ms(&msg["timestamp"]))
        .unwrap_or(0)
}

fn stamp_entry(message: &mut Message, entry_id: i64, kind: &str) {
    message.entry_id = Some(entry_id.to_string());
    message.entry_type = Some(Value::String(kind.to_owned()));
}

fn said_parts(content: &Value, data: &Value) -> Value {
    let Some(items) = content.as_array() else {
        return content.clone();
    };
    let start = usize::from(data.get("chat").is_some_and(Value::is_object)) + 1;
    let expansions: usize = data["mentions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|mention| mention["blocks"].as_u64())
        .filter_map(|blocks| usize::try_from(blocks).ok())
        .sum();
    let end = items.len().saturating_sub(expansions);
    if start >= end {
        return Value::Array(Vec::new());
    }
    Value::Array(items[start..end].to_vec())
}

fn decode_harness_input(
    entry_id: i64,
    record: &Value,
    time: i64,
    links: &SubagentLinks,
) -> Option<Message> {
    let source = first_model_message(record)?;
    let data = &record["data"];
    let content = said_parts(&source["content"], data);
    let parts = pi_content_parts(&content, time);
    if parts.is_empty() {
        return None;
    }
    let mut msg = Message::new(entry_id.to_string(), "user", time, parts);
    stamp_entry(&mut msg, entry_id, INPUT_ENTRY);

    let author = &data["author"];
    if author.is_object() {
        let author_kind = text(&author["kind"]);
        if author_kind == "subagent" {
            let conv_key = text(&author["conversation"]).trim();
            msg.subagent_id = links.child_id(conv_key);
            let name = text(&author["name"]).trim();
            if !name.is_empty() {
                msg.nickname = Some(name.to_owned());
            }
        }
        if author_kind != "person" && !author_kind.is_empty() {
            let mut meta = Map::new();
            meta.insert("author".into(), author.clone());
            msg.metadata = Some(meta);
        }
    }
    Some(msg)
}

fn decode_assistant(
    entry_id: i64,
    record: &Value,
    time: i64,
    links: &SubagentLinks,
) -> Option<Message> {
    let source = first_model_message(record)?;
    let mut parts = pi_content_parts(&source["content"], time);
    for part in &mut parts {
        if let Part::Tool(tool) = part
            && let Some(args) = tool.state.get("arguments")
            && let Some((child_id, nickname)) =
                links.resolve_tool(&tool.tool, args, None, None)
        {
            tool.subagent_id = Some(child_id);
            if tool.nickname.is_none() {
                tool.nickname = nickname;
            }
        }
    }

    let stop_error = source["stopReason"] == "error";
    let error_message = stop_error
        .then(|| {
            source
                .get("errorMessage")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .flatten();
    if let Some(error_text) = error_message {
        parts.push(Part::text(error_text.to_owned(), time));
    }

    let has_usage = source["usage"].is_object();
    if parts.is_empty() && !has_usage {
        return None;
    }
    let tool_only = !parts.is_empty()
        && parts.iter().all(|part| matches!(part, Part::Tool(_)));
    let mut msg = Message::new(entry_id.to_string(), "assistant", time, parts);
    stamp_entry(&mut msg, entry_id, ASSISTANT_ENTRY);
    msg.agent = Some("pi-roam".into());
    msg.mode = tool_only.then(|| "tool".into());
    msg.model = source["model"].is_string().then(|| source["model"].clone());
    msg.provider = source["provider"].as_str().map(str::to_owned);
    if stop_error {
        let mut metadata = Map::new();
        metadata.insert("stopReason".into(), Value::String("error".into()));
        metadata.insert(
            "error".into(),
            error_message.map_or(Value::Bool(true), |text| {
                Value::String(text.to_owned())
            }),
        );
        msg.metadata = Some(metadata);
    }
    if has_usage {
        apply_pi_usage(&mut msg, &source["usage"]);
    }
    Some(msg)
}

fn apply_tool_result(
    entry_id: i64,
    record: &Value,
    time: i64,
    links: &SubagentLinks,
    messages: &mut Vec<Message>,
    calls: &mut HashMap<String, (usize, usize)>,
) -> crate::Result<()> {
    let Some(source) = first_model_message(record) else {
        return Ok(());
    };
    let tool_name = {
        let raw = text(&source["toolName"]).trim();
        if raw.is_empty() { "tool" } else { raw }
    };
    let call_id = {
        let raw = text(&source["toolCallId"]).trim();
        if raw.is_empty() {
            entry_id.to_string()
        } else {
            raw.to_owned()
        }
    };

    let diagnostics = record["data"]["diagnostics"].as_array();
    let has_diagnostics = diagnostics.is_some_and(|items| !items.is_empty());
    // Durable appends rendered diagnostics as the last content item of pi.tool-result.
    let raw_content = &source["content"];
    let sliced_content;
    let effective_content = if has_diagnostics
        && let Some(items) = raw_content.as_array()
        && !items.is_empty()
    {
        sliced_content = Value::Array(items[..items.len() - 1].to_vec());
        &sliced_content
    } else {
        raw_content
    };
    let output_parts = pi_content_parts(effective_content, time);
    let output_empty = output_parts.is_empty();
    let output = serde_json::to_value(output_parts)?;

    let last_diag_code = diagnostics
        .and_then(|items| items.last())
        .and_then(|item| item["code"].as_str());
    let (status_str, is_error) = match last_diag_code {
        Some("interrupted") => ("error", true),
        Some("aborted" | "abandoned") => ("unknown", false),
        _ if source["isError"] == true => ("error", true),
        _ => ("completed", false),
    };

    let error_value = if is_error {
        let diag_error = diagnostics.and_then(|items| {
            let joined = items
                .iter()
                .filter(|item| item["severity"] == "error")
                .filter_map(|item| item["message"].as_str())
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            (!joined.is_empty()).then_some(Value::String(joined))
        });
        source
            .get("error")
            .or_else(|| source.get("errorMessage"))
            .or_else(|| {
                output_empty
                    .then(|| source["details"].get("error"))
                    .flatten()
            })
            .filter(|value| {
                !value.is_null()
                    && value.as_str().is_none_or(|text| !text.trim().is_empty())
            })
            .cloned()
            .or(diag_error)
    } else {
        None
    };

    if let Some((msg_idx, part_idx)) = calls.remove(&call_id)
        && let Some(Part::Tool(call)) =
            messages[msg_idx].parts.get_mut(part_idx)
    {
        let parent_tool = call.tool.clone();
        call.state.insert("output".into(), output);
        call.state
            .insert("status".into(), Value::String(status_str.into()));
        if let Some(error) = error_value {
            call.state.insert("error".into(), error);
        }
        if let Some(details) =
            source.get("details").filter(|value| !value.is_null())
        {
            call.state.insert("metadata".into(), details.clone());
        }
        if let Some(args) = call.state.get("arguments")
            && let Some((child_id, nickname)) = links.resolve_tool(
                &call.tool,
                args,
                None,
                source.get("details"),
            )
        {
            call.subagent_id = Some(child_id);
            if call.nickname.is_none() {
                call.nickname = nickname;
            }
        }
        let expanded =
            expand_codemode_calls(source, &parent_tool, &call_id, time, links);
        if !expanded.is_empty() {
            let added = expanded.len();
            let insert_at = part_idx + 1;
            messages[msg_idx]
                .parts
                .splice(insert_at..insert_at, expanded);
            for (other_msg, other_part) in calls.values_mut() {
                if *other_msg == msg_idx && *other_part > part_idx {
                    *other_part += added;
                }
            }
        }
        return Ok(());
    }

    let mut part =
        make_tool(tool_name.to_owned(), call_id, json!({}), output, time);
    part.state
        .insert("status".into(), Value::String(status_str.into()));
    if let Some(error) = error_value {
        part.state.insert("error".into(), error);
    }
    if let Some(details) =
        source.get("details").filter(|value| !value.is_null())
    {
        part.state.insert("metadata".into(), details.clone());
    }
    if let Some((child_id, nickname)) =
        links.resolve_tool(tool_name, &Value::Null, None, source.get("details"))
    {
        part.subagent_id = Some(child_id);
        part.nickname = nickname;
    }
    let mut msg = Message::new(
        entry_id.to_string(),
        "tool",
        time,
        vec![Part::Tool(part)],
    );
    stamp_entry(&mut msg, entry_id, TOOL_RESULT_ENTRY);
    msg.mode = Some("tool".into());
    messages.push(msg);
    Ok(())
}

fn expand_codemode_calls(
    source: &Value,
    parent_tool: &str,
    parent_call_id: &str,
    time: i64,
    links: &SubagentLinks,
) -> Vec<Part> {
    let is_codemode = parent_tool.eq_ignore_ascii_case(CODEMODE_TOOL)
        || source["toolName"].as_str().is_some_and(|name| {
            name.trim().eq_ignore_ascii_case(CODEMODE_TOOL)
        });
    if !is_codemode {
        return Vec::new();
    }
    let Some(detail_calls) = source["details"]["calls"].as_array() else {
        return Vec::new();
    };
    let mut parts = Vec::with_capacity(detail_calls.len());
    for (idx, detail) in detail_calls.iter().enumerate() {
        let name = text(&detail["name"]).trim();
        if name.is_empty() {
            continue;
        }
        let call_id = match detail.get("id") {
            Some(Value::String(id)) if !id.trim().is_empty() => {
                id.trim().to_owned()
            }
            Some(Value::Number(id)) => {
                if parent_call_id.is_empty() {
                    format!("c{id}")
                } else {
                    format!("{parent_call_id}/c{id}")
                }
            }
            _ => {
                if parent_call_id.is_empty() {
                    format!("codemode/{}", idx + 1)
                } else {
                    format!("{parent_call_id}/{}", idx + 1)
                }
            }
        };
        let arguments = match detail.get("args") {
            Some(Value::String(raw)) => parse_codemode_args(raw),
            Some(other) if !other.is_null() => other.clone(),
            _ => json!({}),
        };
        let error = detail
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| Value::String(text.to_owned()));
        let state_status = match detail.get("status").and_then(Value::as_str) {
            Some("ok" | "completed") => "completed",
            Some("error" | "failed") => "error",
            Some("cancelled" | "running" | "unfinished" | "unknown") => {
                "unknown"
            }
            _ if error.is_some() => "error",
            _ => "completed",
        };
        let mut metadata = Map::new();
        for key in ["durationMs", "subject"] {
            if let Some(value) = detail.get(key).filter(|v| !v.is_null()) {
                metadata.insert(key.into(), value.clone());
            }
        }
        let mut part = make_tool(
            name.to_owned(),
            call_id,
            arguments.clone(),
            Value::Null,
            time,
        );
        part.state.insert("status".into(), state_status.into());
        if let Some(error) = error {
            part.state.insert("error".into(), error);
        }
        if !metadata.is_empty() {
            part.state
                .insert("metadata".into(), Value::Object(metadata));
        }
        if let Some((child_id, nickname)) =
            links.resolve_tool(name, &arguments, detail.get("subject"), None)
        {
            part.subagent_id = Some(child_id);
            part.nickname = nickname;
        }
        parts.push(Part::Tool(part));
    }
    parts
}

fn decode_other_entry(
    entry_id: i64,
    kind: &str,
    record: &Value,
    time: i64,
) -> Option<Message> {
    let data = &record["data"];
    if data["harness"] == "drawn" {
        let source = first_model_message(record)?;
        let content = match source["content"].as_array() {
            Some(items) if items.len() > 1 => Value::Array(items[1..].to_vec()),
            _ => source["content"].clone(),
        };
        let parts = pi_content_parts(&content, time);
        if parts.is_empty() {
            return None;
        }
        let role = if text(&data["author"]["kind"]) == "person" {
            "user"
        } else {
            "custom"
        };
        let mut msg = Message::new(entry_id.to_string(), role, time, parts);
        stamp_entry(&mut msg, entry_id, kind);
        return Some(msg);
    }
    if kind == REPLY_ENTRY
        && let Some(answer) = data["answer"]["text"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
    {
        let mut msg = Message::new(
            entry_id.to_string(),
            "custom",
            time,
            vec![Part::text(answer.to_owned(), time)],
        );
        stamp_entry(&mut msg, entry_id, kind);
        return Some(msg);
    }
    let source = first_model_message(record)?;
    let parts = pi_content_parts(&source["content"], time);
    if parts.is_empty() {
        return None;
    }
    let mut msg = Message::new(entry_id.to_string(), "custom", time, parts);
    stamp_entry(&mut msg, entry_id, kind);
    Some(msg)
}

fn compaction_text(record: &Value) -> Option<String> {
    let raw = model_plain_text(record)?;
    let unwrapped = raw
        .strip_prefix(SUMMARY_PREFIX)
        .and_then(|rest| rest.strip_suffix(SUMMARY_SUFFIX))
        .unwrap_or(&raw)
        .trim();
    (!unwrapped.is_empty()).then(|| unwrapped.to_owned())
}

fn model_plain_text(record: &Value) -> Option<String> {
    let source = first_model_message(record)?;
    let text = match &source["content"] {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter(|item| item["type"] == "text")
            .filter_map(|item| item["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => return None,
    };
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn conversation_field(value: Option<&Value>) -> Option<&str> {
    value?
        .get("conversation")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn message_title(message: &Message) -> Option<String> {
    message.parts.iter().find_map(|part| match part {
        Part::Text(part) => super::normalize_line(&part.text),
        _ => None,
    })
}

fn make_tool(
    name: String,
    call_id: String,
    arguments: Value,
    output: Value,
    time: i64,
) -> Box<ToolPart> {
    let arguments = if arguments.is_null() {
        json!({})
    } else {
        arguments
    };
    Box::new(ToolPart {
        subagent_type: None,
        tool: name.clone(),
        call_id,
        title: name,
        state: Map::from_iter([
            ("arguments".into(), arguments),
            ("output".into(), output),
        ]),
        time_created: time,
        nickname: None,
        subagent_id: None,
    })
}
