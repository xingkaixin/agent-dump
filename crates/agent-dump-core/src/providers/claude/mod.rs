pub(super) mod transcript;

use crate::compat::value::text;
use crate::providers::contract::{
    DiagnosticSink, Discovery, Lookup, Provider, RecoverableDiagnostic,
    SessionFailure, Window,
};
use crate::providers::error::LocalizedText;
use crate::providers::files::{
    self as file_sessions, SourceFiles, SourceRoots,
};
use crate::providers::serde_stream::{KeySeed, OptStrSeed, ignore_other};
use crate::providers::title::{basename, normalize_title};
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData, parse_timestamp};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::BufRead;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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
    has_user_content: Option<bool>,
    has_assistant_content: bool,
    has_positive_usage: bool,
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

            ignore_other!(false, int, str, seq, map);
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
        Value::Array(items) => items.iter().any(has_positive_usage_value),
        _ => false,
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

            ignore_other!((None, false), int, bool, str, seq);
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

            ignore_other!((None, false), int, bool, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct UserTextItemSeed;

impl<'de> serde::de::DeserializeSeed<'de> for UserTextItemSeed {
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
                formatter.write_str("a content item")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut text = None;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    if key.as_ref() == "text" {
                        text = map.next_value_seed(OptStrSeed)?;
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(text)
            }

            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct UserContentPresenceSeed;

impl<'de> serde::de::DeserializeSeed<'de> for UserContentPresenceSeed {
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
                formatter.write_str("user content")
            }

            fn visit_str<E>(self, v: &str) -> Result<bool, E> {
                Ok(has_user_title_line(v))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut items: A,
            ) -> Result<bool, A::Error> {
                let mut joined: Option<String> = None;
                while let Some(item) =
                    items.next_element_seed(UserTextItemSeed)?
                {
                    let Some(text) = item else {
                        continue;
                    };
                    if let Some(buf) = &mut joined {
                        buf.push(' ');
                        buf.push_str(&text);
                    } else if text.contains('<') {
                        joined = Some(text.into_owned());
                    } else if !text.trim().is_empty() {
                        // Stripped tags never remove visible text preceding '<'.
                        while items
                            .next_element::<serde::de::IgnoredAny>()?
                            .is_some()
                        {}
                        return Ok(true);
                    }
                }
                Ok(joined.as_deref().is_some_and(has_user_title_line))
            }

            ignore_other!(false, int, bool, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct FastMessageSeed {
    need_prompt: bool,
}

impl<'de> serde::de::DeserializeSeed<'de> for FastMessageSeed {
    type Value = FastMessage<'de>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V {
            need_prompt: bool,
        }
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
                            let usage: Value = map.next_value()?;
                            out.has_positive_usage =
                                has_positive_usage_value(&usage);
                        }
                        "content"
                            if !self.need_prompt
                                && out.role.as_deref() == Some("user") =>
                        {
                            out.has_user_content = Some(
                                map.next_value_seed(UserContentPresenceSeed)?,
                            );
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

            ignore_other!(FastMessage::default(), int, bool, str, seq);
        }
        deserializer.deserialize_any(V {
            need_prompt: self.need_prompt,
        })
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

fn children_root(path: &Path) -> PathBuf {
    subagents_dir(path).map_or_else(
        || path.with_extension("").join("subagents"),
        Path::to_owned,
    )
}

fn children_in_dir(root: &Path) -> HashMap<String, String> {
    if !root.is_dir() {
        return HashMap::new();
    }
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_file()
                && entry.path().extension().is_some_and(|ext| ext == "jsonl")
                && entry
                    .path()
                    .file_name()
                    .is_none_or(|name| name != "journal.jsonl")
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
    need_prompt: bool,
) -> Option<FastLine<'_>> {
    struct V {
        need_cwd: bool,
        need_version: bool,
        need_prompt: bool,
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
                        out.message = map.next_value_seed(FastMessageSeed {
                            need_prompt: self.need_prompt,
                        })?;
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
            need_prompt,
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
    need_prompt: bool,
) -> Option<FastLine<'_>> {
    if let Some(record) =
        parse_fast_line(bytes, need_cwd, need_version, need_prompt)
    {
        return Some(record);
    }
    let record =
        crate::compat::json::from_slice_opt(bytes).filter(Value::is_object)?;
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
            has_user_content: None,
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

fn has_user_title_line(value: &str) -> bool {
    if !value.contains('<') {
        return !value.trim().is_empty();
    }
    !crate::providers::text::clean_user(value).trim().is_empty()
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

const CLAUDE_FALLBACK: &str = "data/claudecode";
const MAX_DESKTOP_LOCAL_DEPTH: usize = 4;

#[derive(Clone)]
struct ClaudeEnv {
    config_dirs: Option<OsString>,
    config_dir: Option<OsString>,
    home: Option<PathBuf>,
    xdg_config_home: Option<OsString>,
    macos: bool,
    windows: bool,
    fallback: PathBuf,
}

impl ClaudeEnv {
    fn from_process() -> Self {
        Self {
            config_dirs: std::env::var_os("CLAUDE_CONFIG_DIRS"),
            config_dir: std::env::var_os("CLAUDE_CONFIG_DIR"),
            home: file_sessions::home().ok(),
            xdg_config_home: std::env::var_os("XDG_CONFIG_HOME"),
            macos: cfg!(target_os = "macos"),
            windows: cfg!(windows),
            fallback: PathBuf::from(CLAUDE_FALLBACK),
        }
    }
}

struct ClaudeStore {
    owner: PathBuf,
    projects: PathBuf,
}

struct ResolvedClaudeRoots {
    search_roots: Vec<(&'static str, PathBuf)>,
    stores: Vec<ClaudeStore>,
    protected_extras: Vec<PathBuf>,
    failures: Vec<SessionFailure>,
}

fn expand_home_with(text: &str, home: Option<&Path>) -> crate::Result<PathBuf> {
    if text == "~" {
        return home
            .map(Path::to_path_buf)
            .ok_or_else(|| "Could not determine home directory".into());
    }
    if let Some(rest) =
        text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\"))
    {
        return Ok(home
            .ok_or("Could not determine home directory")?
            .join(rest));
    }
    Ok(PathBuf::from(text))
}

fn parse_env_path(
    raw: &OsStr,
    home: Option<&Path>,
) -> crate::Result<Option<PathBuf>> {
    match raw.to_str() {
        Some(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            expand_home_with(trimmed, home).map(Some)
        }
        None => Ok((!raw.is_empty()).then(|| PathBuf::from(raw))),
    }
}

fn parse_env_path_list(
    raw: &OsStr,
    home: Option<&Path>,
) -> crate::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in std::env::split_paths(raw) {
        if let Some(path) = parse_env_path(entry.as_os_str(), home)? {
            paths.push(path);
        }
    }
    Ok(paths)
}

fn ends_with_projects(path: &Path) -> bool {
    path.components().next_back().is_some_and(|component| {
        matches!(component, Component::Normal(name) if name == "projects")
    })
}

fn normalize_claude_projects_root(path: PathBuf) -> ClaudeStore {
    if ends_with_projects(&path) {
        ClaudeStore {
            owner: path.clone(),
            projects: path,
        }
    } else {
        ClaudeStore {
            projects: path.join("projects"),
            owner: path,
        }
    }
}

fn canonical_root_key(path: &Path) -> PathBuf {
    crate::providers::registry::canonicalize_with_tail(path)
        .unwrap_or_else(|_| path.to_path_buf())
}

fn push_dedup_search(
    search_roots: &mut Vec<(&'static str, PathBuf)>,
    seen: &mut HashSet<PathBuf>,
    label: &'static str,
    path: PathBuf,
) {
    if seen.insert(canonical_root_key(&path)) {
        search_roots.push((label, path));
    }
}

fn push_dedup_store(
    stores: &mut Vec<ClaudeStore>,
    seen: &mut HashSet<PathBuf>,
    store: ClaudeStore,
) {
    if store.projects.exists()
        && seen.insert(canonical_root_key(&store.projects))
    {
        stores.push(store);
    }
}

fn discover_sibling_claude_roots(
    home: &Path,
    failures: &mut Vec<SessionFailure>,
) -> Vec<ClaudeStore> {
    let entries = match std::fs::read_dir(home) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Vec::new();
        }
        Err(error) => {
            failures.push(SessionFailure {
                source: crate::storage::source_io::path_text(home),
                error: error.into(),
            });
            return Vec::new();
        }
    };
    let mut siblings = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let name = entry.file_name();
                let is_sibling = name.to_str().is_some_and(|name| {
                    name.starts_with(".claude") && name != ".claude"
                });
                if !is_sibling {
                    continue;
                }
                let owner = entry.path();
                let projects = owner.join("projects");
                if projects.is_dir() {
                    siblings.push(ClaudeStore { owner, projects });
                }
            }
            Err(error) => failures.push(SessionFailure {
                source: crate::storage::source_io::path_text(home),
                error: error.into(),
            }),
        }
    }
    siblings.sort_by(|a, b| a.projects.cmp(&b.projects));
    siblings
}

fn discover_desktop_local_projects(
    base: &Path,
    failures: &mut Vec<SessionFailure>,
) -> Vec<PathBuf> {
    fn walk(
        dir: &Path,
        depth: usize,
        found: &mut Vec<PathBuf>,
        failures: &mut Vec<SessionFailure>,
    ) {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return;
            }
            Err(error) => {
                failures.push(SessionFailure {
                    source: crate::storage::source_io::path_text(dir),
                    error: error.into(),
                });
                return;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    failures.push(SessionFailure {
                        source: crate::storage::source_io::path_text(dir),
                        error: error.into(),
                    });
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let path = entry.path();
            if name_str.starts_with("local_") && name_str.len() > "local_".len()
            {
                let projects = path.join(".claude/projects");
                if projects.is_dir() {
                    found.push(projects);
                }
                continue;
            }
            if depth >= MAX_DESKTOP_LOCAL_DEPTH || name_str.starts_with('.') {
                continue;
            }
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                walk(&path, depth + 1, found, failures);
            }
        }
    }

    if !base.exists() {
        return Vec::new();
    }
    let mut found = Vec::new();
    walk(base, 1, &mut found, failures);
    found.sort();
    found
}

fn resolve_claude_roots(
    env: &ClaudeEnv,
    scan_desktop_children: bool,
) -> crate::Result<ResolvedClaudeRoots> {
    let mut search_roots = Vec::new();
    let mut seen_search = HashSet::new();
    let mut stores = Vec::new();
    let mut seen_stores = HashSet::new();
    let mut protected_extras = Vec::new();
    let mut failures = Vec::new();

    let explicit_dirs = match env.config_dirs.as_deref() {
        Some(raw) => parse_env_path_list(raw, env.home.as_deref())?,
        None => Vec::new(),
    };
    if !explicit_dirs.is_empty() {
        for raw_dir in explicit_dirs {
            let store = normalize_claude_projects_root(raw_dir);
            push_dedup_search(
                &mut search_roots,
                &mut seen_search,
                "CLAUDE_CONFIG_DIRS",
                store.projects.clone(),
            );
            push_dedup_store(&mut stores, &mut seen_stores, store);
        }
    } else if let Some(raw_dir) = env
        .config_dir
        .as_deref()
        .map(|raw| parse_env_path(raw, env.home.as_deref()))
        .transpose()?
        .flatten()
    {
        let label = if ends_with_projects(&raw_dir) {
            "CLAUDE_CONFIG_DIR"
        } else {
            "CLAUDE_CONFIG_DIR/projects"
        };
        let store = normalize_claude_projects_root(raw_dir);
        push_dedup_search(
            &mut search_roots,
            &mut seen_search,
            label,
            store.projects.clone(),
        );
        push_dedup_store(&mut stores, &mut seen_stores, store);
    } else {
        let home = env
            .home
            .as_deref()
            .ok_or("Could not determine home directory")?;

        let primary_owner = home.join(".claude");
        let primary_projects = primary_owner.join("projects");
        push_dedup_search(
            &mut search_roots,
            &mut seen_search,
            "~/.claude/projects",
            primary_projects.clone(),
        );
        push_dedup_store(
            &mut stores,
            &mut seen_stores,
            ClaudeStore {
                owner: primary_owner,
                projects: primary_projects,
            },
        );

        for sibling in discover_sibling_claude_roots(home, &mut failures) {
            push_dedup_search(
                &mut search_roots,
                &mut seen_search,
                "~/.claude*/projects",
                sibling.projects.clone(),
            );
            push_dedup_store(&mut stores, &mut seen_stores, sibling);
        }

        let xdg_base = env
            .xdg_config_home
            .as_deref()
            .and_then(|raw| parse_env_path(raw, Some(home)).ok().flatten())
            .filter(|path| path.is_absolute());
        let xdg = if let Some(xdg) = xdg_base {
            Some(("XDG_CONFIG_HOME/claude/projects", xdg.join("claude")))
        } else if !env.windows {
            Some(("~/.config/claude/projects", home.join(".config/claude")))
        } else {
            None
        };
        if let Some((label, owner)) = xdg {
            let projects = owner.join("projects");
            push_dedup_search(
                &mut search_roots,
                &mut seen_search,
                label,
                projects.clone(),
            );
            push_dedup_store(
                &mut stores,
                &mut seen_stores,
                ClaudeStore { owner, projects },
            );
        }

        if env.macos {
            let desktop_base = home.join(
                "Library/Application Support/Claude/local-agent-mode-sessions",
            );
            push_dedup_search(
                &mut search_roots,
                &mut seen_search,
                "Claude Desktop",
                desktop_base.clone(),
            );
            if desktop_base.exists() {
                protected_extras.push(desktop_base.clone());
                if scan_desktop_children {
                    for projects in discover_desktop_local_projects(
                        &desktop_base,
                        &mut failures,
                    ) {
                        push_dedup_store(
                            &mut stores,
                            &mut seen_stores,
                            ClaudeStore {
                                owner: desktop_base.clone(),
                                projects,
                            },
                        );
                    }
                }
            }
        }
    }

    push_dedup_search(
        &mut search_roots,
        &mut seen_search,
        "local development fallback",
        env.fallback.clone(),
    );
    if scan_desktop_children && stores.is_empty() && env.fallback.exists() {
        stores.push(ClaudeStore {
            owner: env.fallback.clone(),
            projects: env.fallback.clone(),
        });
    }

    Ok(ResolvedClaudeRoots {
        search_roots,
        stores,
        protected_extras,
        failures,
    })
}

pub fn desktop_sidecar_path(path: &Path) -> Option<(PathBuf, String)> {
    if subagents_dir(path).is_some() {
        return None;
    }
    let mut current = path.parent();
    for _ in 0..6 {
        let dir = current?;
        if dir.file_name().is_some_and(|name| name == "projects") {
            let dot_claude = dir.parent()?;
            if dot_claude.file_name().is_some_and(|name| name == ".claude") {
                let local_dir = dot_claude.parent()?;
                let local_name = local_dir.file_name()?.to_str()?;
                if local_name.starts_with("local_")
                    && local_name.len() > "local_".len()
                {
                    let sidecar =
                        local_dir.parent()?.join(format!("{local_name}.json"));
                    return Some((sidecar, local_name.to_owned()));
                }
            }
            return None;
        }
        current = dir.parent();
    }
    None
}

fn read_desktop_sidecar_title(path: &Path) -> Option<String> {
    let (sidecar_path, local_id) = desktop_sidecar_path(path)?;
    let stem = path.file_stem()?.to_str()?;
    let bytes = std::fs::read(&sidecar_path).ok()?;
    let value: Value = crate::compat::json::from_slice_opt(&bytes)?;
    if value["sessionId"].as_str() != Some(local_id.as_str())
        || value["cliSessionId"].as_str() != Some(stem)
    {
        return None;
    }
    value["title"].as_str().and_then(title_line)
}

fn is_session_jsonl(path: &Path, base: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "jsonl")
        && path.file_name().is_none_or(|name| name != "journal.jsonl")
        && (path
            .strip_prefix(base)
            .is_ok_and(|relative| relative.components().count() == 2)
            || subagents_dir(path)
                .and_then(Path::parent)
                .and_then(Path::parent)
                .is_some())
}

fn enter_claude_dir(entry: &walkdir::DirEntry) -> bool {
    entry.file_name() != "tool-results"
}

fn claude_files(base: &Path) -> crate::Result<SourceFiles> {
    let mut files = file_sessions::files_filtered(
        base,
        None,
        enter_claude_dir,
        is_session_jsonl,
    )?;
    crate::storage::source_io::at(base, std::fs::read_dir(base))?;
    files.paths.sort();
    Ok(files)
}

fn probe_direct_project_files(
    projects_root: &Path,
    id: &str,
) -> crate::Result<SourceFiles> {
    if !file_sessions::is_safe_path_segment(id) || id == "journal" {
        return Ok(SourceFiles::default());
    }
    let filename = format!("{id}.jsonl");
    let entries = match std::fs::read_dir(projects_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SourceFiles::default());
        }
        Err(error) => {
            return Err(crate::storage::source_io::at::<()>(
                projects_root,
                Err(error),
            )
            .unwrap_err());
        }
    };
    let mut files = SourceFiles::default();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let candidate = entry.path().join(&filename);
                if candidate.is_file() {
                    files.paths.push(candidate);
                }
            }
            Err(error) => files.failures.push(SessionFailure {
                source: crate::storage::source_io::path_text(projects_root),
                error: error.into(),
            }),
        }
    }
    files.paths.sort();
    Ok(files)
}

enum Roots {
    Single(SourceRoots),
    Claude {
        env: Box<dyn Fn() -> ClaudeEnv + Send + Sync>,
        selected_owner: Option<PathBuf>,
        default_owner: PathBuf,
    },
}

type ChildrenCache =
    Mutex<HashMap<PathBuf, Arc<OnceLock<Arc<HashMap<String, String>>>>>>;

pub struct Claude {
    kind: Kind,
    roots: Roots,
    titles: HashMap<PathBuf, HashMap<String, Value>>,
    children_cache: ChildrenCache,
    #[cfg(test)]
    children_scans: std::sync::atomic::AtomicUsize,
}

impl Claude {
    pub fn open(kind: Kind) -> Self {
        match kind {
            Kind::Claude => Self::open_claude(ClaudeEnv::from_process),
            Kind::Qoder | Kind::QoderCn => Self {
                kind,
                roots: Roots::Single(kind.roots()),
                titles: HashMap::new(),
                children_cache: Mutex::new(HashMap::new()),
                #[cfg(test)]
                children_scans: std::sync::atomic::AtomicUsize::new(0),
            },
        }
    }

    fn open_claude(
        env: impl Fn() -> ClaudeEnv + Send + Sync + 'static,
    ) -> Self {
        let initial_env = env();
        let default_owner = resolve_claude_roots(&initial_env, false)
            .ok()
            .and_then(|resolved| {
                resolved
                    .stores
                    .first()
                    .map(|store| store.owner.clone())
                    .or_else(|| resolved.protected_extras.first().cloned())
                    .or_else(|| {
                        initial_env
                            .fallback
                            .exists()
                            .then(|| initial_env.fallback.clone())
                    })
                    .or_else(|| {
                        resolved
                            .search_roots
                            .first()
                            .map(|(_, path)| path.clone())
                    })
            })
            .unwrap_or(initial_env.fallback);
        Self {
            kind: Kind::Claude,
            roots: Roots::Claude {
                env: Box::new(env),
                selected_owner: None,
                default_owner,
            },
            titles: HashMap::new(),
            children_cache: Mutex::new(HashMap::new()),
            #[cfg(test)]
            children_scans: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn children_for(&self, path: &Path) -> Arc<HashMap<String, String>> {
        let root = children_root(path);
        let slot = {
            let mut guard = self.children_cache.lock().unwrap();
            Arc::clone(
                guard
                    .entry(root.clone())
                    .or_insert_with(|| Arc::new(OnceLock::new())),
            )
        };
        Arc::clone(slot.get_or_init(|| {
            #[cfg(test)]
            self.children_scans
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Arc::new(children_in_dir(&root))
        }))
    }

    fn single_files(&mut self) -> crate::Result<SourceFiles> {
        let Roots::Single(roots) = &mut self.roots else {
            return Ok(SourceFiles::default());
        };
        let files =
            roots.files_filtered(None, enter_claude_dir, is_session_jsonl)?;
        if let Some(base) = &roots.base {
            crate::storage::source_io::at(base, std::fs::read_dir(base))?;
        }
        Ok(files)
    }

    fn claude_stores(
        &mut self,
    ) -> crate::Result<(Vec<ClaudeStore>, Vec<SessionFailure>)> {
        let Roots::Claude {
            env,
            selected_owner,
            ..
        } = &mut self.roots
        else {
            return Ok((Vec::new(), Vec::new()));
        };
        let resolved = resolve_claude_roots(&env(), true)?;
        *selected_owner =
            resolved.stores.first().map(|store| store.owner.clone());
        Ok((resolved.stores, resolved.failures))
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
            let need_prompt = scan.prompt_title.is_none() && index <= 20;
            let Some(record) = self::line(
                &line,
                scan.cwd.is_none(),
                scan.version.is_none(),
                need_prompt,
            ) else {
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
            let user_visible = if role != "user" {
                false
            } else if let Some(present) = message.has_user_content {
                present
            } else if need_prompt {
                let prompt =
                    message.content.as_deref().and_then(user_title_line);
                let present = prompt.is_some();
                scan.prompt_title = prompt;
                present
            } else {
                message.content.as_deref().is_some_and(has_user_title_line)
            };
            if !role.trim().is_empty() && (role != "user" || user_visible) {
                scan.visible += 1;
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
        let child_title = scan
            .child
            .as_ref()
            .and_then(|child| child.title.as_deref())
            .and_then(title_line);
        let desktop_title =
            if matches!(self.kind, Kind::Claude) && scan.child.is_none() {
                read_desktop_sidecar_title(path)
            } else {
                None
            };
        let index_title =
            if scan.child.as_ref().and_then(|c| c.title.as_ref()).is_none() {
                self.titles(project, diagnostics)?
                    .get(&id)
                    .and_then(Value::as_str)
                    .and_then(title_line)
            } else {
                None
            };
        let directory = scan
            .cwd
            .unwrap_or_else(|| crate::storage::source_io::path_text(project));
        let title = scan
            .custom_title
            .or(scan.ai_title)
            .or(child_title)
            .or(desktop_title)
            .or(index_title)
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
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery> {
        self.titles.clear();
        self.children_cache.lock().unwrap().clear();
        if matches!(self.roots, Roots::Single(_)) {
            let files = self.single_files()?;
            return file_sessions::discover(
                self.kind.agent(),
                files,
                window,
                true,
                Self::scan,
                |path, scan, _| self.parse(path, scan, diagnostics),
            );
        }
        let (stores, failures) = self.claude_stores()?;
        let mut combined = SourceFiles {
            paths: Vec::new(),
            failures,
        };
        for store in &stores {
            match claude_files(&store.projects) {
                Ok(files) => {
                    combined.paths.extend(files.paths);
                    combined.failures.extend(files.failures);
                }
                Err(error) => combined.failures.push(SessionFailure {
                    source: crate::storage::source_io::path_text(
                        &store.projects,
                    ),
                    error,
                }),
            }
        }
        let order: HashMap<PathBuf, usize> = combined
            .paths
            .iter()
            .enumerate()
            .map(|(index, path)| (path.clone(), index))
            .collect();
        let mut discovery = file_sessions::discover(
            self.kind.agent(),
            combined,
            window,
            true,
            Self::scan,
            |path, scan, _| self.parse(path, scan, diagnostics),
        )?;
        if discovery.sessions.len() > 1 {
            discovery.sessions.sort_by_key(|session| {
                order
                    .get(&session.source_path)
                    .copied()
                    .unwrap_or(usize::MAX)
            });
            let mut seen = HashSet::with_capacity(discovery.sessions.len());
            discovery
                .sessions
                .retain(|session| seen.insert(session.id.clone()));
            discovery
                .sessions
                .sort_by(|a, b| b.created_at.cmp(&a.created_at));
        }
        Ok(discovery)
    }

    fn find(
        &mut self,
        id: &str,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup> {
        self.titles.clear();
        self.children_cache.lock().unwrap().clear();
        let preferred = |path: &Path| {
            path.file_stem().is_some_and(|name| {
                name == id
                    || name.to_str().and_then(|n| n.strip_prefix("agent-"))
                        == Some(id)
            })
        };
        let _root_scope = crate::providers::registry::root_snapshot_scope();
        if let Roots::Single(roots) = &mut self.roots {
            roots.select()?;
            let Some(base) = roots.base.clone() else {
                return Ok(Lookup::default());
            };
            let direct = probe_direct_project_files(&base, id)?;
            if !direct.paths.is_empty() {
                let found = file_sessions::find_cached(
                    self.kind.agent(),
                    Some(&base),
                    direct,
                    id,
                    preferred,
                    Self::scan,
                    |path, scan| self.parse(path, scan, diagnostics),
                )?;
                if found.session.is_some() {
                    return Ok(found);
                }
            }
            let mut files = self.single_files()?;
            files.paths.retain(|path| {
                preferred(path) || subagents_dir(path).is_some()
            });
            return file_sessions::find_cached(
                self.kind.agent(),
                Some(&base),
                files,
                id,
                preferred,
                Self::scan,
                |path, scan| self.parse(path, scan, diagnostics),
            );
        }
        let (stores, failures) = self.claude_stores()?;
        let mut lookup = Lookup {
            session: None,
            failures,
        };
        for store in stores {
            let result = (|| {
                let direct = probe_direct_project_files(&store.projects, id)?;
                if !direct.paths.is_empty() {
                    let found = file_sessions::find_cached(
                        self.kind.agent(),
                        Some(&store.projects),
                        direct,
                        id,
                        preferred,
                        Self::scan,
                        |path, scan| self.parse(path, scan, diagnostics),
                    )?;
                    if found.session.is_some() {
                        return Ok(found);
                    }
                }
                let mut files = claude_files(&store.projects)?;
                // Only subagents can override their session ID via `.meta.json`;
                // regular transcripts always use their file stem as ID.
                files.paths.retain(|path| {
                    preferred(path) || subagents_dir(path).is_some()
                });
                file_sessions::find_cached(
                    self.kind.agent(),
                    Some(&store.projects),
                    files,
                    id,
                    preferred,
                    Self::scan,
                    |path, scan| self.parse(path, scan, diagnostics),
                )
            })();
            match result {
                Ok(found) => {
                    lookup.failures.extend(found.failures);
                    if found.session.is_some() {
                        lookup.session = found.session;
                        break;
                    }
                }
                Err(error) => lookup.failures.push(SessionFailure {
                    source: crate::storage::source_io::path_text(
                        &store.projects,
                    ),
                    error,
                }),
            }
        }
        Ok(lookup)
    }

    fn read(
        &self,
        session: &Session,
        _zh: bool,
        diagnostics: &mut DiagnosticSink<'_>,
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
            self.children_for(&session.source_path),
            diagnostics,
        )
    }

    fn read_usages_bulk(
        &self,
        sessions: &[&Session],
        _zh: bool,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> Option<Vec<crate::Result<crate::session::usage::SessionUsage>>> {
        if sessions.is_empty() {
            return Some(Vec::new());
        }
        let mut results = Vec::with_capacity(sessions.len());
        let outcome = crate::parallel::ordered(
            sessions,
            |&session| {
                let mut diags = Vec::new();
                let res = if session.source_path.exists() {
                    crate::providers::claude::transcript::read_usage(
                        session,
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
                                    self.kind.location_hint(),
                                    [
                                        "Re-run `agent-dump --list` to confirm the session \
                                         still exists.",
                                        "重新运行 `agent-dump --list` 确认该会话是否仍存在。",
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

    fn search_roots(&self) -> crate::Result<Vec<(&'static str, PathBuf)>> {
        match &self.roots {
            Roots::Single(roots) => roots.search_roots(),
            Roots::Claude { env, .. } => {
                Ok(resolve_claude_roots(&env(), false)?.search_roots)
            }
        }
    }

    fn protected_roots(&mut self) -> crate::Result<Vec<PathBuf>> {
        match &mut self.roots {
            Roots::Single(roots) => {
                Ok(roots.select()?.into_iter().map(Path::to_owned).collect())
            }
            Roots::Claude {
                env,
                selected_owner,
                ..
            } => {
                // Desktop's container is already in protected_extras; walking
                // local_* children only yields the same container owner.
                let current_env = env();
                let resolved = resolve_claude_roots(&current_env, false)?;
                *selected_owner = resolved
                    .stores
                    .first()
                    .map(|store| store.owner.clone())
                    .or_else(|| resolved.protected_extras.first().cloned());
                let mut protected = Vec::new();
                let mut seen = HashSet::new();
                let no_stores = resolved.stores.is_empty();
                for store in resolved.stores {
                    if seen.insert(canonical_root_key(&store.owner)) {
                        protected.push(store.owner);
                    }
                }
                for extra in resolved.protected_extras {
                    if seen.insert(canonical_root_key(&extra)) {
                        protected.push(extra);
                    }
                }
                if no_stores
                    && current_env.fallback.exists()
                    && seen.insert(canonical_root_key(&current_env.fallback))
                {
                    protected.push(current_env.fallback);
                }
                Ok(protected)
            }
        }
    }

    fn change_sources(&self, session: &Session) -> Vec<PathBuf> {
        let mut sources = vec![session.source_path.clone()];
        if matches!(self.kind, Kind::Claude)
            && let Some((sidecar, _)) =
                desktop_sidecar_path(&session.source_path)
        {
            sources.push(sidecar);
        }
        sources
    }

    fn source_root(&self) -> &Path {
        match &self.roots {
            Roots::Single(roots) => roots.owned(),
            Roots::Claude {
                selected_owner,
                default_owner,
                ..
            } => selected_owner.as_deref().unwrap_or(default_owner.as_path()),
        }
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        match &mut self.roots {
            Roots::Single(roots) => roots.select(),
            Roots::Claude {
                env,
                selected_owner,
                ..
            } => {
                let resolved = resolve_claude_roots(&env(), true)?;
                *selected_owner =
                    resolved.stores.first().map(|store| store.owner.clone());
                Ok(selected_owner.as_deref())
            }
        }
    }
}

#[cfg(test)]
mod tests;
