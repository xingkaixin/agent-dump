pub(super) mod transcript;

use crate::compat::value::text;
use crate::providers::contract::{
    DiagnosticSink, Provider, RecoverableDiagnostic, Window,
};
use crate::providers::error::LocalizedText;
use crate::providers::files::{
    self as file_sessions, SourceFiles, SourceRoots,
};
use crate::providers::title::{basename, normalize_title};
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData, parse_timestamp};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};

/// The record fields discovery reads, borrowing strings directly from the line
/// buffer and skipping unknown or unneeded fields without building a `Value`
/// DOM.
#[derive(Default)]
struct FastLine<'a> {
    kind: Option<Cow<'a, str>>,
    is_meta: bool,
    timestamp: Option<Cow<'a, str>>,
    cwd: Option<Cow<'a, str>>,
    version: Option<Value>,
    custom_title: Option<Cow<'a, str>>,
    ai_title: Option<Cow<'a, str>>,
    message: FastMessage<'a>,
}

#[derive(Default)]
struct FastMessage<'a> {
    role: Option<Cow<'a, str>>,
    model: Option<Cow<'a, str>>,
    content: Option<Cow<'a, str>>,
    has_assistant_content: bool,
    has_positive_usage: bool,
}

struct KeySeed;

impl<'de> serde::de::DeserializeSeed<'de> for KeySeed {
    type Value = Cow<'de, str>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Cow<'de, str>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a string key")
            }

            fn visit_borrowed_str<E>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(Cow::Borrowed(v))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Cow::Owned(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(Cow::Owned(v))
            }
        }
        deserializer.deserialize_str(V)
    }
}

macro_rules! ignore_other {
    ($default:expr $(, $skip:ident)*) => {
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok($default)
        }
        $(ignore_other!(@extra $skip, $default);)*
    };
    (@extra bool, $default:expr) => {
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok($default)
        }
    };
    (@extra str, $default:expr) => {
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok($default)
        }
    };
    (@extra seq, $default:expr) => {
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok($default)
        }
    };
    (@extra map, $default:expr) => {
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            while map
                .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                .is_some()
            {}
            Ok($default)
        }
    };
}

struct OptStrSeed;

impl<'de> serde::de::DeserializeSeed<'de> for OptStrSeed {
    type Value = Option<Cow<'de, str>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<Cow<'de, str>>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_borrowed_str<E>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(Some(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Some(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(Some(Cow::Owned(v)))
            }

            ignore_other!(None, bool, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct BoolTrueSeed;

impl<'de> serde::de::DeserializeSeed<'de> for BoolTrueSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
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

            ignore_other!(false, str, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

pub(super) fn is_synthetic_model(model: &str) -> bool {
    model.trim() == "<synthetic>"
}

pub(super) fn has_positive_usage_value(value: &Value) -> bool {
    match value {
        Value::Number(number) => number.as_f64().is_some_and(|n| n > 0.0),
        Value::Object(values) => values.values().any(has_positive_usage_value),
        _ => false,
    }
}

struct PositiveUsageSeed;

impl<'de> serde::de::DeserializeSeed<'de> for PositiveUsageSeed {
    type Value = bool;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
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
                Ok(v > 0)
            }

            fn visit_u64<E>(self, v: u64) -> Result<bool, E> {
                Ok(v > 0)
            }

            fn visit_f64<E>(self, v: f64) -> Result<bool, E> {
                Ok(v > 0.0)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<bool, A::Error> {
                let mut positive = false;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    if key.as_ref() == "$serde_json::private::Number" {
                        if let Some(raw) = map.next_value_seed(OptStrSeed)? {
                            positive |= raw
                                .parse::<f64>()
                                .is_ok_and(|n| n.is_finite() && n > 0.0);
                        }
                    } else {
                        positive |= map.next_value_seed(PositiveUsageSeed)?;
                    }
                }
                Ok(positive)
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

struct ContentItemSeed;

impl<'de> serde::de::DeserializeSeed<'de> for ContentItemSeed {
    type Value = (Option<Cow<'de, str>>, bool);

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = (Option<Cow<'de, str>>, bool);

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a content item")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut kind = None;
                let mut text = None;
                let mut thinking = None;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "type" => kind = map.next_value_seed(OptStrSeed)?,
                        "text" => text = map.next_value_seed(OptStrSeed)?,
                        "thinking" => {
                            thinking = map.next_value_seed(OptStrSeed)?;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                let assistant_visible = match kind.as_deref() {
                    Some("tool_use") => true,
                    Some("text") => text.as_deref().is_some_and(|s| {
                        !crate::providers::text::clean(s).is_empty()
                    }),
                    Some("thinking") => thinking.as_deref().is_some_and(|s| {
                        !crate::providers::text::clean(s).is_empty()
                    }),
                    _ => false,
                };
                Ok((text, assistant_visible))
            }

            ignore_other!((None, false), bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct ContentSeed;

impl<'de> serde::de::DeserializeSeed<'de> for ContentSeed {
    type Value = (Option<Cow<'de, str>>, bool);

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = (Option<Cow<'de, str>>, bool);

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a string or content items")
            }

            fn visit_borrowed_str<E>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok((Some(Cow::Borrowed(v)), false))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok((Some(Cow::Owned(v.to_owned())), false))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok((Some(Cow::Owned(v)), false))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut items: A,
            ) -> Result<Self::Value, A::Error> {
                let mut first: Option<Cow<'de, str>> = None;
                let mut joined: Option<String> = None;
                let mut assistant_visible = false;
                while let Some((item, visible)) =
                    items.next_element_seed(ContentItemSeed)?
                {
                    assistant_visible |= visible;
                    let Some(text) = item else {
                        continue;
                    };
                    if let Some(buf) = &mut joined {
                        buf.push(' ');
                        buf.push_str(&text);
                    } else if let Some(prev) = first.take() {
                        let mut buf =
                            String::with_capacity(prev.len() + 1 + text.len());
                        buf.push_str(&prev);
                        buf.push(' ');
                        buf.push_str(&text);
                        joined = Some(buf);
                    } else {
                        first = Some(text);
                    }
                }
                Ok((joined.map(Cow::Owned).or(first), assistant_visible))
            }

            ignore_other!((None, false), bool, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct FastMessageSeed;

impl<'de> serde::de::DeserializeSeed<'de> for FastMessageSeed {
    type Value = FastMessage<'de>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = FastMessage<'de>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a message object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = FastMessage::default();
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "role" => out.role = map.next_value_seed(OptStrSeed)?,
                        "model" => {
                            out.model = map.next_value_seed(OptStrSeed)?;
                        }
                        "usage"
                            if out.role.as_deref() != Some("user")
                                && out
                                    .model
                                    .as_deref()
                                    .is_none_or(is_synthetic_model) =>
                        {
                            out.has_positive_usage =
                                map.next_value_seed(PositiveUsageSeed)?;
                        }
                        "content"
                            if out
                                .role
                                .as_deref()
                                .is_none_or(|role| role == "user")
                                || out
                                    .model
                                    .as_deref()
                                    .is_none_or(is_synthetic_model) =>
                        {
                            let (content, assistant_visible) =
                                map.next_value_seed(ContentSeed)?;
                            out.content = content;
                            out.has_assistant_content = assistant_visible;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }

            ignore_other!(FastMessage::default(), bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct Child {
    id: String,
    title: Option<String>,
    tool: Option<String>,
    project: PathBuf,
}

#[derive(Default)]
struct Scan {
    child: Option<Child>,
    created: Option<Timestamp>,
    updated: Option<Timestamp>,
    cwd: Option<String>,
    version: Option<Value>,
    model: String,
    custom_title: Option<String>,
    ai_title: Option<String>,
    prompt_title: Option<String>,
    visible: usize,
}

/// `<session>/subagents` for `subagents/*.jsonl` and for workflow agents in
/// `subagents/workflows/<run>/agent-*.jsonl`.
fn subagents_dir(path: &Path) -> Option<&Path> {
    let directory = path.parent()?;
    if directory.file_name()? == "subagents" {
        return Some(directory);
    }
    let workflows = directory.parent()?;
    let subagents = workflows.parent()?;
    (workflows.file_name()? == "workflows"
        && subagents.file_name()? == "subagents"
        && path.file_name()?.to_string_lossy().starts_with("agent-"))
    .then_some(subagents)
}

fn child(path: &Path) -> Option<Child> {
    let project = subagents_dir(path)?.parent()?.parent()?.to_owned();
    let stem = path.file_stem()?.to_string_lossy();
    let meta: Value =
        std::fs::read(path.with_file_name(format!("{stem}.meta.json")))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
    let field = |key: &str| {
        Some(text(&meta[key]).trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let id = field("agentId").unwrap_or_else(|| {
        stem.strip_prefix("agent-").unwrap_or(&stem).to_owned()
    });
    (!id.is_empty()).then(|| Child {
        id,
        title: field("name").or_else(|| field("description")),
        tool: field("toolUseId"),
        project,
    })
}

/// Maps the tool calls that started subagents to the subagent session ids.
fn children(path: &Path) -> HashMap<String, String> {
    let root = subagents_dir(path).map_or_else(
        || path.with_extension("").join("subagents"),
        Path::to_owned,
    );
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_file()
                && entry.path().extension().is_some_and(|ext| ext == "jsonl")
        })
        .filter_map(|entry| child(entry.path()))
        .filter_map(|child| Some((child.tool?, child.id)))
        .collect()
}

fn is_internal_kind(kind: &str) -> bool {
    const TARGETS: &[&[u8]] = &[
        b"progress",
        b"file history snapshot",
        b"queue operation",
        b"last prompt",
    ];
    let bytes = kind.trim().as_bytes();
    TARGETS.iter().any(|target| {
        bytes.len() == target.len()
            && bytes.iter().zip(target.iter()).all(|(&a, &b)| {
                let a = if matches!(a, b'_' | b'-') {
                    b' '
                } else {
                    a.to_ascii_lowercase()
                };
                a == b
            })
    })
}

fn internal(line: &FastLine<'_>) -> bool {
    line.is_meta || line.kind.as_deref().is_some_and(is_internal_kind)
}

fn parse_fast_line(
    bytes: &[u8],
    need_cwd: bool,
    need_version: bool,
) -> Option<FastLine<'_>> {
    struct V {
        need_cwd: bool,
        need_version: bool,
    }
    impl<'de> serde::de::Visitor<'de> for V {
        type Value = FastLine<'de>;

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
            let mut out = FastLine::default();
            while let Some(key) = map.next_key_seed(KeySeed)? {
                match key.as_ref() {
                    "type" => out.kind = map.next_value_seed(OptStrSeed)?,
                    "isMeta" => {
                        out.is_meta = map.next_value_seed(BoolTrueSeed)?;
                    }
                    "timestamp" => {
                        out.timestamp = map.next_value_seed(OptStrSeed)?;
                    }
                    "cwd" if self.need_cwd => {
                        out.cwd = map.next_value_seed(OptStrSeed)?;
                    }
                    "version" if self.need_version => {
                        let mut value: Value = map.next_value()?;
                        crate::compat::json::normalize(&mut value);
                        out.version = (!value.is_null()).then_some(value);
                    }
                    "customTitle" => {
                        out.custom_title = map.next_value_seed(OptStrSeed)?;
                    }
                    "aiTitle" => {
                        out.ai_title = map.next_value_seed(OptStrSeed)?;
                    }
                    "message" if !internal(&out) => {
                        out.message = map.next_value_seed(FastMessageSeed)?;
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
    let record = serde::Deserializer::deserialize_map(
        &mut de,
        V {
            need_cwd,
            need_version,
        },
    )
    .ok()?;
    de.end().ok()?;
    Some(record)
}

fn line(
    bytes: &[u8],
    need_cwd: bool,
    need_version: bool,
) -> Option<FastLine<'_>> {
    if let Some(record) = parse_fast_line(bytes, need_cwd, need_version) {
        return Some(record);
    }
    let record = crate::compat::json::from_slice(bytes)
        .ok()
        .filter(Value::is_object)?;
    let opt_str = |value: &Value| value.as_str().map(|s| Cow::Owned(s.into()));
    let message = &record["message"];
    let content = match &message["content"] {
        Value::String(value) => Some(Cow::Owned(value.clone())),
        Value::Array(items) => Some(Cow::Owned(
            items
                .iter()
                .filter_map(|item| item.get("text"))
                .map(text)
                .collect::<Vec<_>>()
                .join(" "),
        )),
        _ => None,
    };
    let has_assistant_content = message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| match text(&item["type"]) {
            "tool_use" => true,
            "text" => {
                !crate::providers::text::clean(text(&item["text"])).is_empty()
            }
            "thinking" => {
                !crate::providers::text::clean(text(&item["thinking"]))
                    .is_empty()
            }
            _ => false,
        });
    let has_positive_usage = has_positive_usage_value(&message["usage"]);
    Some(FastLine {
        kind: opt_str(&record["type"]),
        is_meta: record["isMeta"] == true,
        timestamp: opt_str(&record["timestamp"]),
        cwd: opt_str(&record["cwd"]),
        version: record
            .get("version")
            .filter(|value| !value.is_null())
            .cloned(),
        custom_title: opt_str(&record["customTitle"]),
        ai_title: opt_str(&record["aiTitle"]),
        message: FastMessage {
            role: opt_str(&message["role"]),
            model: opt_str(&message["model"]),
            content,
            has_assistant_content,
            has_positive_usage,
        },
    })
}

pub(super) fn title_line(value: &str) -> Option<String> {
    let stripped = crate::providers::text::strip_t3_title(value)?;
    crate::providers::text::clean(&stripped)
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(normalize_title)
}

pub(super) fn user_title_line(value: &str) -> Option<String> {
    crate::providers::text::clean_user(value)
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(normalize_title)
}

/// Providers that keep Claude Code's `projects/` transcript layout.
#[derive(Clone, Copy)]
pub enum Kind {
    Claude,
    Qoder,
    QoderCn,
}

impl Kind {
    fn roots(self) -> SourceRoots {
        let (variable, directory, fallback, label) = match self {
            Self::Claude => (
                "CLAUDE_CONFIG_DIR",
                ".claude",
                "data/claudecode",
                "CLAUDE_CONFIG_DIR/projects",
            ),
            Self::Qoder => (
                "QODER_CONFIG_DIR",
                ".qoder",
                "data/qoder",
                "QODER_CONFIG_DIR/projects",
            ),
            Self::QoderCn => (
                "QODERCN_CONFIG_DIR",
                ".qoder-cn",
                "data/qoder-cn",
                "QODERCN_CONFIG_DIR/projects",
            ),
        };
        SourceRoots::new(
            move || file_sessions::environment_root(variable, directory),
            "projects",
            fallback,
            label,
        )
    }

    const fn agent(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Qoder => "qoder",
            Self::QoderCn => "qoder-cn",
        }
    }

    const fn location_hint(self) -> LocalizedText {
        match self {
            Self::Claude => [
                "Confirm the Claude Code session file is still under the projects directory.",
                "确认 Claude Code 会话文件仍位于 projects 目录下。",
            ],
            Self::Qoder => [
                "Confirm the Qoder session file is still under the projects directory.",
                "确认 Qoder 会话文件仍位于 projects 目录下。",
            ],
            Self::QoderCn => [
                "Confirm the Qoder CN session file is still under the projects directory.",
                "确认 Qoder CN 会话文件仍位于 projects 目录下。",
            ],
        }
    }
}

pub struct Claude {
    kind: Kind,
    roots: SourceRoots,
    titles: HashMap<PathBuf, HashMap<String, Value>>,
}

impl Claude {
    #[allow(
        clippy::unnecessary_wraps,
        reason = "Provider factories share the fallible registry interface; \
                  source access is deferred"
    )]
    pub fn open(kind: Kind) -> crate::Result<Self> {
        Ok(Self {
            kind,
            roots: kind.roots(),
            titles: HashMap::new(),
        })
    }

    fn files(&mut self) -> crate::Result<SourceFiles> {
        let files = self.roots.files(None, |path, base| {
            path.extension().is_some_and(|ext| ext == "jsonl")
                && (path
                    .strip_prefix(base)
                    .is_ok_and(|relative| relative.components().count() == 2)
                    || subagents_dir(path)
                        .and_then(Path::parent)
                        .and_then(Path::parent)
                        .is_some())
        })?;
        if let Some(base) = &self.roots.base {
            crate::storage::source_io::at(base, std::fs::read_dir(base))?;
        }
        Ok(files)
    }

    fn titles(
        &mut self,
        directory: &Path,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<&HashMap<String, Value>> {
        if !self.titles.contains_key(directory) {
            let titles = Self::load_titles(
                &directory.join("sessions-index.json"),
                diagnostics,
            )?;
            self.titles.insert(directory.to_owned(), titles);
        }
        Ok(&self.titles[directory])
    }

    fn load_titles(
        path: &Path,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<HashMap<String, Value>> {
        let mut titles = HashMap::new();
        if !path.exists() {
            return Ok(titles);
        }
        let result = (|| -> crate::Result<Value> {
            let value: Value = crate::compat::json::from_slice(
                &crate::storage::source_io::read(path)?,
            )?;
            if !value.is_object() {
                return Err("sessions index root must be an object".into());
            }
            if value
                .get("entries")
                .is_some_and(|entries| !entries.is_array())
            {
                return Err("sessions index entries must be an array".into());
            }
            Ok(value)
        })();
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                diagnostics(RecoverableDiagnostic::TitleCacheFailed(
                    error.to_string(),
                ))?;
                return Ok(titles);
            }
        };
        let mut skipped = 0;
        for entry in value["entries"].as_array().into_iter().flatten() {
            let id = text(&entry["sessionId"]);
            let summary = &entry["summary"];
            if id.trim().is_empty()
                || !(summary.is_null() || summary.is_string())
            {
                skipped += 1;
                continue;
            }
            titles.insert(id.to_owned(), summary.clone());
        }
        if skipped > 0 {
            diagnostics(RecoverableDiagnostic::TitleCacheEntriesSkipped {
                path: path.to_owned(),
                count: skipped,
            })?;
        }
        Ok(titles)
    }

    fn scan(path: &Path) -> crate::Result<Option<Scan>> {
        let mut reader = std::io::BufReader::with_capacity(
            64 * 1024,
            crate::storage::source_io::open(path)?,
        );
        let mut line = Vec::new();
        let mut scan = Scan {
            child: child(path),
            ..Scan::default()
        };
        let mut index = 0;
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
            index += 1;
            let Some(record) =
                self::line(&line, scan.cwd.is_none(), scan.version.is_none())
            else {
                if index == 1 {
                    return Ok(None);
                }
                continue;
            };
            let timestamp =
                parse_timestamp(record.timestamp.as_deref().unwrap_or(""));
            if scan.created.is_none() {
                scan.created = timestamp;
            }
            if internal(&record) {
                continue;
            }
            match record.kind.as_deref().unwrap_or("") {
                "custom-title" => {
                    if let Some(value) =
                        title_line(record.custom_title.as_deref().unwrap_or(""))
                    {
                        scan.custom_title = Some(value);
                    }
                    continue;
                }
                "ai-title" => {
                    if let Some(value) =
                        title_line(record.ai_title.as_deref().unwrap_or(""))
                    {
                        scan.ai_title = Some(value);
                    }
                    continue;
                }
                _ => {}
            }
            let message = record.message;
            let raw_model = message.model.as_deref().unwrap_or("").trim();
            let synthetic = is_synthetic_model(raw_model);
            let role = message.role.as_deref().unwrap_or("");
            if role == "assistant"
                && synthetic
                && !message.has_assistant_content
                && !message.has_positive_usage
            {
                continue;
            }
            scan.updated = scan.updated.max(timestamp);
            if scan.cwd.is_none() {
                scan.cwd = record
                    .cwd
                    .as_deref()
                    .filter(|cwd| !cwd.is_empty())
                    .map(str::to_owned);
            }
            if scan.version.is_none()
                && let Some(version) = record.version
            {
                scan.version = Some(version);
            }
            if scan.model.is_empty() && !raw_model.is_empty() && !synthetic {
                scan.model = raw_model.into();
            }
            let prompt = (role == "user")
                .then(|| message.content.as_deref().and_then(user_title_line))
                .flatten();
            if !role.trim().is_empty() && (role != "user" || prompt.is_some()) {
                scan.visible += 1;
            }
            if scan.prompt_title.is_none() && index <= 20 {
                scan.prompt_title = prompt;
            }
        }
        Ok((index > 0).then_some(scan))
    }

    fn parse(
        &mut self,
        path: &Path,
        scan: Option<Scan>,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Option<Session>> {
        let Some(scan) = scan.filter(|scan| scan.visible > 0) else {
            return Ok(None);
        };
        let project = match &scan.child {
            Some(child) => child.project.as_path(),
            None => path.parent().ok_or("Session has no project directory")?,
        };
        let id = scan.child.as_ref().map_or_else(
            || {
                path.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            },
            |child| child.id.clone(),
        );
        let created_at = match scan.created {
            Some(created) => created,
            None => Timestamp::try_from(path.metadata()?.modified()?)?,
        };
        let explicit = match scan.child.as_ref().and_then(|c| c.title.clone()) {
            Some(title) => Some(title),
            None => self
                .titles(project, diagnostics)?
                .get(&id)
                .and_then(Value::as_str)
                .map(str::to_owned),
        };
        let directory = scan
            .cwd
            .unwrap_or_else(|| crate::storage::source_io::path_text(project));
        let title = scan
            .custom_title
            .or(scan.ai_title)
            .or_else(|| explicit.as_deref().and_then(title_line))
            .or(scan.prompt_title)
            .or_else(|| basename(&directory))
            .or_else(|| basename(&project.to_string_lossy()))
            .unwrap_or_else(|| "Untitled Session".into());
        Ok(Some(Session {
            id,
            title,
            created_at,
            updated_at: scan
                .updated
                .map_or(created_at, |updated| updated.max(created_at)),
            subtargets: Vec::new(),
            source_metadata: Value::Null,
            source_path: path.to_owned(),
            directory,
            version: scan.version.unwrap_or_else(|| "".into()),
            model: scan.model,
            project: project
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            message_count: Some(scan.visible),
        }))
    }
}

impl Provider for Claude {
    fn discover(
        &mut self,
        window: Window,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Discovery> {
        self.titles.clear();
        file_sessions::discover(
            self.kind.agent(),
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
        self.titles.clear();
        let files = self.files()?;
        file_sessions::find(
            self.roots.base.clone().as_deref(),
            files,
            id,
            |path| {
                path.file_stem().is_some_and(|name| {
                    name == id
                        || name.to_str().and_then(|n| n.strip_prefix("agent-"))
                            == Some(id)
                })
            },
            |path| self.parse(path, Self::scan(path)?, diagnostics),
        )
    }

    fn read(
        &self,
        session: &Session,
        _zh: bool,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        if !session.source_path.exists() {
            return Err(crate::providers::error::ProviderError::missing(
                ["session source file is missing"; 2],
                &session.source_path,
                Vec::new(),
                crate::providers::contract::source_roots(self)?,
                vec![
                    self.kind.location_hint(),
                    [
                        "Re-run `agent-dump --list` to confirm the session \
                         still exists.",
                        "重新运行 `agent-dump --list` 确认该会话是否仍存在。",
                    ],
                ],
            )
            .into());
        }
        crate::providers::claude::transcript::read(
            session,
            self.kind.agent(),
            children(&session.source_path),
            diagnostics,
        )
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
