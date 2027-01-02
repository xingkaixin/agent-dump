use crate::session::timestamp::Timestamp;
use crate::session::{Message, Part, Session, SessionData, ToolPart};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionFacets {
    pub files: Vec<String>,
    pub models: Vec<String>,
    pub has_error: bool,
    pub has_subagent: bool,
}

impl SessionFacets {
    pub fn extract(
        provider: &str,
        session: &Session,
        data: &SessionData,
    ) -> Self {
        let mut files = BTreeSet::new();
        let mut models = BTreeSet::new();
        let mut has_error = false;
        let legacy_sqlite = session
            .source_metadata
            .get("schema")
            .and_then(Value::as_str)
            == Some("legacy");
        let mut has_subagent = if legacy_sqlite {
            for target in &session.subtargets {
                record_path(target, &mut files);
            }
            false
        } else {
            session.subtargets.iter().any(|s| !s.trim().is_empty())
        };

        record_model(&session.model, &mut models);

        for message in &data.messages {
            if let Some(model) = &message.model {
                collect_models_from_value(model, &mut models);
            }
            if !has_error
                && message
                    .metadata
                    .as_ref()
                    .and_then(|meta| meta.get("error"))
                    .is_some_and(value_is_error)
            {
                has_error = true;
            }
            if !has_subagent
                && message
                    .subagent_id
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
            {
                has_subagent = true;
            }
            for part in &message.parts {
                if let Part::Tool(tool) = part {
                    if !has_error && tool_has_error(provider, tool) {
                        has_error = true;
                    }
                    if !has_subagent && tool_has_subagent(tool) {
                        has_subagent = true;
                    }
                    extract_tool_files(tool, &mut files);
                }
            }
        }

        Self {
            files: files.into_iter().collect(),
            models: models.into_iter().collect(),
            has_error,
            has_subagent,
        }
    }
}

fn tool_has_subagent(tool: &ToolPart) -> bool {
    if tool
        .subagent_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    if (matches!(tool.tool.as_str(), "task" | "subagent")
        || tool.tool.eq_ignore_ascii_case("agent"))
        && let Some(metadata) = tool.state.get("metadata")
    {
        return ["sessionId", "sessionID", "memberSessionId"]
            .into_iter()
            .any(|key| {
                metadata
                    .get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.trim().is_empty())
            });
    }
    false
}

fn record_model(raw: &str, out: &mut BTreeSet<String>) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() {
        out.insert(trimmed.to_lowercase());
    }
}

fn collect_models_from_value(value: &Value, out: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => record_model(text, out),
        Value::Object(map) => {
            let mut found = false;
            for key in ["id", "modelID", "model_id", "name"] {
                if let Some(Value::String(text)) = map.get(key) {
                    record_model(text, out);
                    found = true;
                }
            }
            if !found {
                for child in map.values() {
                    if let Value::String(text) = child {
                        record_model(text, out);
                    }
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_models_from_value(item, out);
            }
        }
        _ => {}
    }
}

fn value_is_error(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(_) => true,
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

pub fn tool_has_error(provider: &str, tool: &ToolPart) -> bool {
    if tool
        .state
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|raw| {
            let status = raw.trim();
            status.eq_ignore_ascii_case("error")
                || status.eq_ignore_ascii_case("failed")
        })
    {
        return true;
    }
    if tool.state.get("is_error").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if tool.state.get("error").is_some_and(value_is_error) {
        return true;
    }
    provider == "codex" && codex_command_nonzero_exit(tool)
}

fn codex_command_nonzero_exit(tool: &ToolPart) -> bool {
    // Codex normalizes `exec_command` to `bash`, keeps `write_stdin` for
    // background completions, and stores output as an array of text Parts.
    let bare_tool = tool
        .tool
        .strip_prefix("functions.")
        .unwrap_or(tool.tool.as_str());
    if !matches!(
        bare_tool,
        "bash" | "exec_command" | "shell" | "shell_command" | "write_stdin"
    ) {
        return false;
    }
    let Some(items) = tool.state.get("output").and_then(Value::as_array) else {
        return false;
    };
    items.iter().any(|item| {
        item.get("type").and_then(Value::as_str) == Some("text")
            && item
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(codex_header_nonzero_exit)
    })
}

fn codex_header_nonzero_exit(output: &str) -> bool {
    let mut exit_code: Option<i64> = None;
    let mut saw_codex_header = false;
    let mut saw_output_marker = false;
    for line in output.lines().take(12) {
        let trimmed = line.trim();
        if trimmed == "Output:" || trimmed == "Final output:" {
            saw_output_marker = true;
            break;
        }
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Process exited with code ")
            && let Some(code_str) = rest.split_whitespace().next()
            && let Ok(code) = code_str.parse::<i64>()
        {
            exit_code = Some(code);
            continue;
        }
        if trimmed.starts_with("Chunk ID:")
            || trimmed.starts_with("Wall time:")
            || trimmed.starts_with("Original token count:")
            || trimmed.starts_with("Total output lines:")
        {
            saw_codex_header = true;
            continue;
        }
        return false;
    }
    exit_code.is_some_and(|code| code != 0)
        && (saw_output_marker || saw_codex_header)
}

fn normalized_key(key: &str) -> String {
    key.trim()
        .chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_path_key(key: &str) -> bool {
    matches!(
        normalized_key(key).as_str(),
        "path"
            | "paths"
            | "file"
            | "files"
            | "filepath"
            | "filepaths"
            | "filename"
            | "filenames"
            | "targetfile"
            | "targetpath"
            | "sourcefile"
            | "sourcepath"
            | "oldpath"
            | "newpath"
            | "oldfile"
            | "newfile"
            | "relativepath"
            | "absolutepath"
            | "abspath"
            | "notebookpath"
    )
}

fn is_patch_key(key: &str) -> bool {
    matches!(
        normalized_key(key).as_str(),
        "patch" | "raw" | "diff" | "patchtext" | "input"
    )
}

fn record_path(raw: &str, out: &mut BTreeSet<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "/dev/null"
        || trimmed.contains(['\n', '\r', '\0'])
    {
        return;
    }
    out.insert(trimmed.replace('\\', "/").to_lowercase());
}

fn extract_patch_paths(text: &str, out: &mut BTreeSet<String>) {
    for line in text.lines() {
        if let Some(rest) = line
            .strip_prefix("*** Add File: ")
            .or_else(|| line.strip_prefix("*** Update File: "))
            .or_else(|| line.strip_prefix("*** Delete File: "))
            .or_else(|| line.strip_prefix("*** Move to: "))
        {
            record_path(rest, out);
        } else if let Some(rest) = line.strip_prefix("diff --git a/") {
            if let Some((old, new)) = rest.split_once(" b/") {
                record_path(old, out);
                record_path(new, out);
            }
        } else if let Some(rest) = line
            .strip_prefix("--- a/")
            .or_else(|| line.strip_prefix("+++ b/"))
        {
            let path = rest.split('\t').next().unwrap_or(rest);
            record_path(path, out);
        }
    }
}

fn extract_tool_files(tool: &ToolPart, out: &mut BTreeSet<String>) {
    for key in ["arguments", "input"] {
        let Some(value) = tool.state.get(key) else {
            continue;
        };
        match value {
            Value::String(text) => {
                let trimmed = text.trim();
                if (trimmed.starts_with('{') || trimmed.starts_with('['))
                    && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
                {
                    collect_paths_from_value(&parsed, false, 0, out);
                }
                extract_patch_paths(text, out);
            }
            _ => collect_paths_from_value(value, false, 0, out),
        }
    }
    for key in ["patch", "raw"] {
        if let Some(Value::String(text)) = tool.state.get(key) {
            extract_patch_paths(text, out);
        }
    }
}

fn collect_paths_from_value(
    value: &Value,
    in_path_field: bool,
    depth: usize,
    out: &mut BTreeSet<String>,
) {
    if depth > 8 {
        return;
    }
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if is_path_key(key) {
                    collect_paths_from_value(child, true, depth + 1, out);
                } else if is_patch_key(key) {
                    if let Value::String(text) = child {
                        extract_patch_paths(text, out);
                    } else {
                        collect_paths_from_value(child, false, depth + 1, out);
                    }
                } else if matches!(child, Value::Object(_) | Value::Array(_)) {
                    collect_paths_from_value(child, false, depth + 1, out);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_paths_from_value(item, in_path_field, depth + 1, out);
            }
        }
        Value::String(text) if in_path_field => {
            record_path(text, out);
        }
        _ => {}
    }
}

fn clean(value: &Value) -> String {
    if crate::compat::value::truthy(value) {
        crate::compat::value::string(value).trim().into()
    } else {
        String::new()
    }
}

pub fn message_texts(message: &Message) -> Vec<String> {
    let mut texts: Vec<_> = message
        .parts
        .iter()
        .filter_map(Part::content)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    texts.extend(legacy_texts(message));
    texts
}
pub fn visible_texts(message: &Message) -> Vec<String> {
    visible_segments(message)
        .into_iter()
        .map(|(text, _)| text.into_owned())
        .collect()
}

pub fn visible_segments(
    message: &Message,
) -> Vec<(Cow<'_, str>, Option<Timestamp>)> {
    let time = |millis: i64| {
        if message.inferred_time || millis == 0 {
            return None;
        }
        millis.checked_mul(1000).and_then(|micros| {
            crate::session::timestamp::Timestamp::from_microsecond(micros).ok()
        })
    };
    let mut segments: Vec<_> = message
        .parts
        .iter()
        .filter_map(|part| {
            if let Part::Text(part) = part {
                let text = part.text.trim();
                (!text.is_empty())
                    .then(|| (Cow::Borrowed(text), time(part.time_created)))
            } else {
                None
            }
        })
        .collect();
    segments.extend(
        legacy_texts(message)
            .into_iter()
            .map(|text| (Cow::Owned(text), time(message.time_created))),
    );
    segments
}

fn push_legacy_content(content: &Value, mut emit: impl FnMut(String)) {
    match content {
        Value::String(text) if !text.trim().is_empty() => {
            emit(text.clone());
        }
        Value::Array(items) => {
            for item in items {
                let text = item
                    .as_str()
                    .map_or_else(|| clean(&item["text"]), str::to_owned);
                if !text.trim().is_empty() {
                    emit(text);
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn legacy_texts(message: &Message) -> Vec<String> {
    let mut texts = Vec::new();
    if let Some(content) = message.extra.get("content") {
        push_legacy_content(content, |text| texts.push(text));
    }
    texts
}

#[inline]
fn needs_json_escape(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == b'"' || b == b'\\')
}

fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let escaped = match b {
            b'"' => Some("\\\""),
            b'\\' => Some("\\\\"),
            0x08 => Some("\\b"),
            0x0c => Some("\\f"),
            b'\n' => Some("\\n"),
            b'\r' => Some("\\r"),
            b'\t' => Some("\\t"),
            0x00..=0x1f => None,
            _ => continue,
        };
        if start < i {
            out.push_str(&s[start..i]);
        }
        if let Some(esc) = escaped {
            out.push_str(esc);
        } else {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let buf = [
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[usize::from(b >> 4)],
                HEX[usize::from(b & 0x0f)],
            ];
            out.push_str(std::str::from_utf8(&buf).unwrap());
        }
        start = i + 1;
    }
    if start < bytes.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

fn write_json_value(out: &mut String, value: &Value) {
    match value {
        Value::String(s) => push_json_string(out, s),
        Value::Array(values) => {
            out.push('[');
            for (i, v) in values.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_json_value(out, v);
            }
            out.push(']');
        }
        Value::Object(values) => {
            out.push('{');
            for (i, (k, v)) in values.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                push_json_string(out, k);
                out.push_str(": ");
                write_json_value(out, v);
            }
            out.push('}');
        }
        Value::Number(n) => out.push_str(crate::compat::json::number_str(n)),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Null => out.push_str("null"),
    }
}

fn write_search_value(out: &mut String, value: &Value) {
    match value {
        Value::String(s) => out.push_str(s),
        _ => write_json_value(out, value),
    }
}

pub fn search_value(value: &Value) -> String {
    let mut out = String::new();
    write_search_value(&mut out, value);
    out
}

pub(crate) struct MessageMatcher<'a> {
    text: &'a crate::query::text::TextQuery,
    has_json_syntax: bool,
    scratch: String,
}

impl<'a> MessageMatcher<'a> {
    pub(crate) fn new(text: &'a crate::query::text::TextQuery) -> Self {
        debug_assert!(
            text.literals.iter().all(|lit| !lit.contains(' ')),
            "MessageMatcher requires single-token Mode::Terms literals"
        );
        // Any literal containing JSON punctuation or control bytes (< 0x20)
        // can span structural tokens or be altered by JSON string escaping.
        let has_json_syntax = text.literals.iter().any(|lit| {
            lit.bytes().any(|b| {
                b < 0x20
                    || matches!(
                        b,
                        b'{' | b'}' | b'[' | b']' | b',' | b':' | b'"' | b'\\'
                    )
            })
        });
        Self {
            text,
            has_json_syntax,
            scratch: String::new(),
        }
    }

    pub(crate) fn matches(&mut self, message: &Message) -> bool {
        for part in &message.parts {
            if let Some(content) = part.content()
                && self.text.matches_any_literal(content)
            {
                return true;
            }
        }
        if let Some(content) = message.extra.get("content") {
            match content {
                Value::String(text) => {
                    if self.text.matches_any_literal(text) {
                        return true;
                    }
                }
                Value::Array(items) => {
                    for item in items {
                        if let Some(text) = item.as_str() {
                            if self.text.matches_any_literal(text) {
                                return true;
                            }
                        } else {
                            let text = clean(&item["text"]);
                            if self.text.matches_any_literal(&text) {
                                return true;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for part in &message.parts {
            if let Part::Tool(tool) = part {
                let output_val =
                    tool.state.get("output").filter(|v| !v.is_null());
                let error = tool
                    .state
                    .get("error")
                    .filter(|v| !v.is_null() && Some(*v) != output_val);
                for value in [
                    tool.state
                        .get("arguments")
                        .or_else(|| tool.state.get("input")),
                    output_val,
                    error,
                ]
                .into_iter()
                .flatten()
                .filter(|v| !v.is_null())
                {
                    if self.matches_search_value(value) {
                        return true;
                    }
                }
                if let Some(prompt) = tool.state.get("prompt") {
                    if let Some(s) = prompt.as_str() {
                        if self.text.matches_any_literal(s) {
                            return true;
                        }
                    } else {
                        let prompt = clean(prompt);
                        if self.text.matches_any_literal(&prompt) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn matches_search_value(&mut self, value: &Value) -> bool {
        if let Value::String(s) = value {
            return self.text.matches_any_literal(s);
        }
        if !self.has_json_syntax {
            return self.matches_json_leaves(value);
        }
        self.scratch.clear();
        if self.matches_json_streaming(value) {
            return true;
        }
        !self.scratch.is_empty() && self.text.matches_any_literal(&self.scratch)
    }

    #[inline]
    fn matches_json_string_no_syntax(&mut self, s: &str) -> bool {
        if !needs_json_escape(s) {
            return self.text.matches_any_literal(s);
        }
        self.scratch.clear();
        push_json_string(&mut self.scratch, s);
        self.text.matches_any_literal(&self.scratch)
    }

    fn matches_json_leaves(&mut self, value: &Value) -> bool {
        match value {
            Value::String(s) => self.matches_json_string_no_syntax(s),
            Value::Number(n) => self
                .text
                .matches_any_literal(crate::compat::json::number_str(n)),
            Value::Bool(b) => {
                self.text
                    .matches_any_literal(if *b { "true" } else { "false" })
            }
            Value::Null => self.text.matches_any_literal("null"),
            Value::Array(values) => {
                values.iter().any(|v| self.matches_json_leaves(v))
            }
            Value::Object(values) => values.iter().any(|(k, v)| {
                self.matches_json_string_no_syntax(k)
                    || self.matches_json_leaves(v)
            }),
        }
    }

    // Flush the single-token buffer at every structural space (", " and ": ")
    // since Mode::Terms literals never contain whitespace.
    fn matches_json_streaming(&mut self, value: &Value) -> bool {
        match value {
            Value::String(s) => {
                push_json_string(&mut self.scratch, s);
                false
            }
            Value::Number(n) => {
                self.scratch.push_str(crate::compat::json::number_str(n));
                false
            }
            Value::Bool(b) => {
                self.scratch.push_str(if *b { "true" } else { "false" });
                false
            }
            Value::Null => {
                self.scratch.push_str("null");
                false
            }
            Value::Array(values) => {
                self.scratch.push('[');
                for (i, v) in values.iter().enumerate() {
                    if i > 0 {
                        self.scratch.push(',');
                        if self.text.matches_any_literal(&self.scratch) {
                            return true;
                        }
                        self.scratch.clear();
                    }
                    if self.matches_json_streaming(v) {
                        return true;
                    }
                }
                self.scratch.push(']');
                false
            }
            Value::Object(values) => {
                self.scratch.push('{');
                for (i, (k, v)) in values.iter().enumerate() {
                    if i > 0 {
                        self.scratch.push(',');
                        if self.text.matches_any_literal(&self.scratch) {
                            return true;
                        }
                        self.scratch.clear();
                    }
                    push_json_string(&mut self.scratch, k);
                    self.scratch.push(':');
                    if self.text.matches_any_literal(&self.scratch) {
                        return true;
                    }
                    self.scratch.clear();
                    if self.matches_json_streaming(v) {
                        return true;
                    }
                }
                self.scratch.push('}');
                false
            }
        }
    }
}

fn push_searchable_piece(output: &mut String, piece: &str) {
    let trimmed = piece.trim();
    if trimmed.is_empty() {
        return;
    }
    if !output.is_empty() {
        output.push_str("\n\n");
    }
    output.push_str(trimmed);
}

fn append_tool_state_searchable(
    output: &mut String,
    state: &serde_json::Map<String, Value>,
) {
    let output_val = state.get("output").filter(|v| !v.is_null());
    let error = state
        .get("error")
        .filter(|v| !v.is_null() && Some(*v) != output_val);
    for value in [
        state.get("arguments").or_else(|| state.get("input")),
        output_val,
        error,
    ]
    .into_iter()
    .flatten()
    .filter(|v| !v.is_null())
    {
        if let Value::String(s) = value {
            push_searchable_piece(output, s);
        } else {
            if !output.is_empty() {
                output.push_str("\n\n");
            }
            write_json_value(output, value);
        }
    }
    if let Some(prompt) = state.get("prompt") {
        let prompt = clean(prompt);
        push_searchable_piece(output, &prompt);
    }
}

fn append_searchable_message(output: &mut String, message: &Message) {
    for part in &message.parts {
        if let Some(content) = part.content() {
            push_searchable_piece(output, content);
        }
    }
    if let Some(content) = message.extra.get("content") {
        push_legacy_content(content, |text| {
            push_searchable_piece(output, &text);
        });
    }
    for part in &message.parts {
        if let Part::Tool(tool) = part {
            append_tool_state_searchable(output, &tool.state);
        }
    }
}

struct CachedPart {
    kind: Option<String>,
    text: Option<String>,
    input: Option<String>,
    state: Option<serde_json::Map<String, Value>>,
}

impl<'de> serde::Deserialize<'de> for CachedPart {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = CachedPart;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a serialized message part object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut kind = None;
                let mut text = None;
                let mut input = None;
                let mut state = None;
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    match key.as_ref() {
                        "type" => kind = Some(map.next_value()?),
                        "text" => text = Some(map.next_value()?),
                        "input" => input = Some(map.next_value()?),
                        "state" => state = Some(map.next_value()?),
                        _ => {
                            let _ =
                                map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(CachedPart {
                    kind,
                    text,
                    input,
                    state,
                })
            }
        }

        deserializer.deserialize_map(Visitor)
    }
}

struct CachedContextMessage {
    role: String,
    parts: Vec<CachedPart>,
    content: Option<Value>,
}

impl<'de> serde::Deserialize<'de> for CachedContextMessage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = CachedContextMessage;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a serialized message object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut role = None;
                let mut parts = None;
                let mut content = None;
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    // Flattened `extra` serializes before struct fields, so
                    // last-wins preserves `Message.role` and `Message.parts`.
                    match key.as_ref() {
                        "role" => role = Some(map.next_value()?),
                        "parts" => parts = Some(map.next_value()?),
                        "content" => content = Some(map.next_value()?),
                        _ => {
                            let _ =
                                map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(CachedContextMessage {
                    role: role.ok_or_else(|| {
                        serde::de::Error::missing_field("role")
                    })?,
                    parts: parts.ok_or_else(|| {
                        serde::de::Error::missing_field("parts")
                    })?,
                    content,
                })
            }
        }

        deserializer.deserialize_map(Visitor)
    }
}

/// Extracts `(role, searchable_message)` directly from a cached serialized
/// `Message` JSON payload without deserializing full session metadata.
pub fn cached_context_message(raw_json: &[u8]) -> Option<(String, String)> {
    let parsed: CachedContextMessage = serde_json::from_slice(raw_json).ok()?;
    let mut output = String::new();
    for part in &parsed.parts {
        match part.kind.as_deref() {
            Some("text" | "reasoning") => {
                if let Some(text) = part.text.as_deref() {
                    push_searchable_piece(&mut output, text);
                }
            }
            Some("plan") => {
                if let Some(input) = part.input.as_deref() {
                    push_searchable_piece(&mut output, input);
                }
            }
            _ => {}
        }
    }
    if let Some(content) = &parsed.content {
        push_legacy_content(content, |text| {
            push_searchable_piece(&mut output, &text);
        });
    }
    for part in &parsed.parts {
        if part.kind.as_deref() == Some("tool")
            && let Some(state) = &part.state
        {
            append_tool_state_searchable(&mut output, state);
        }
    }
    Some((parsed.role, output))
}

pub fn searchable_message(message: &Message) -> String {
    let mut output = String::new();
    append_searchable_message(&mut output, message);
    output
}

pub fn searchable(data: &SessionData) -> String {
    let estimate: usize = data
        .messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(Part::content)
        .map(str::len)
        .sum();
    let mut output = String::with_capacity(estimate + data.messages.len() * 2);
    for message in &data.messages {
        append_searchable_message(&mut output, message);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn searchable_message_indexes_unique_tool_error() {
        let mut message = Message::new("m1".into(), "assistant", 1, Vec::new());
        message.parts = vec![
            Part::tool(
                "read",
                "c1",
                json!({
                    "status": "error",
                    "input": {"path": "missing.rs"},
                    "output": null,
                    "error": "error-only-needle"
                }),
                1,
            ),
            Part::tool(
                "edit",
                "c2",
                json!({
                    "status": "error",
                    "input": {"path": "a.rs"},
                    "output": "shared-error-needle",
                    "error": "shared-error-needle"
                }),
                2,
            ),
            Part::tool(
                "bash",
                "c3",
                json!({
                    "status": "error",
                    "input": {"command": "false"},
                    "output": "stdout-part",
                    "error": "distinct-error-part"
                }),
                3,
            ),
        ];
        let corpus = searchable_message(&message);
        assert!(corpus.contains("error-only-needle"));
        assert_eq!(corpus.matches("shared-error-needle").count(), 1);
        assert!(corpus.contains("stdout-part"));
        assert!(corpus.contains("distinct-error-part"));
    }

    #[test]
    fn session_facets_extracts_files_errors_subagents_and_models() {
        let mut session = Session::new(
            "s1".into(),
            "demo".into(),
            std::path::PathBuf::from("/tmp/s1.jsonl"),
            Timestamp::UNIX_EPOCH,
            Timestamp::UNIX_EPOCH,
        );
        session.model = "Claude-Sonnet-4".into();

        let mut msg = Message::new("m1".into(), "assistant", 1, Vec::new());
        msg.model = Some(json!("gpt-5-codex"));
        msg.subagent_id = Some("child-1".into());
        msg.parts = vec![
            Part::tool(
                "read",
                "c1",
                json!({
                    "status": "completed",
                    "input": {"file_path": "C:\\Repo\\src\\Main.rs"},
                    "error": null
                }),
                1,
            ),
            Part::tool(
                "patch",
                "c2",
                json!({
                    "status": "error",
                    "arguments": {
                        "kind": "apply_patch",
                        "raw": "*** Begin Patch\n*** Update File: src/lib.rs\n*** Move to: src/core.rs\n*** End Patch",
                        "content": [
                            {"type": "edit_file", "path": "src/core.rs", "old_path": "src/lib.rs"}
                        ]
                    },
                    "error": "conflict"
                }),
                2,
            ),
            Part::tool(
                "batch",
                "c3",
                json!({
                    "status": "completed",
                    "arguments": "{\"files\": [\"docs/a.md\", \"docs/b.md\"], \"workdir\": \"/repo/sub\"}"
                }),
                3,
            ),
        ];
        let data = session.payload(vec![msg], crate::session::Stats::default());
        let facets = SessionFacets::extract("codex", &session, &data);

        assert!(facets.has_error);
        assert!(facets.has_subagent);
        assert_eq!(
            facets.models,
            vec!["claude-sonnet-4".to_owned(), "gpt-5-codex".to_owned()]
        );
        assert_eq!(
            facets.files,
            vec![
                "c:/repo/src/main.rs".to_owned(),
                "docs/a.md".to_owned(),
                "docs/b.md".to_owned(),
                "src/core.rs".to_owned(),
                "src/lib.rs".to_owned(),
            ]
        );
    }

    #[test]
    fn session_facets_handles_legacy_subtargets_v2_metadata_and_codex_exit() {
        let mut legacy = Session::new(
            "s-legacy".into(),
            "legacy".into(),
            std::path::PathBuf::from("/tmp/opencode.db"),
            Timestamp::UNIX_EPOCH,
            Timestamp::UNIX_EPOCH,
        );
        legacy.subtargets = vec!["first.py".into(), "second.py".into()];
        legacy.source_metadata = json!({"schema": "legacy"});
        let legacy_data =
            legacy.payload(Vec::new(), crate::session::Stats::default());
        let legacy_facets =
            SessionFacets::extract("opencode", &legacy, &legacy_data);
        assert!(!legacy_facets.has_subagent);
        assert_eq!(
            legacy_facets.files,
            vec!["first.py".to_owned(), "second.py".to_owned()]
        );

        let session = Session::new(
            "s-v2".into(),
            "v2".into(),
            std::path::PathBuf::from("/tmp/s2.jsonl"),
            Timestamp::UNIX_EPOCH,
            Timestamp::UNIX_EPOCH,
        );
        let mut msg = Message::new("m1".into(), "assistant", 1, Vec::new());
        msg.metadata = Some(
            json!({"error": {"name": "APIError", "message": "rate limit"}})
                .as_object()
                .unwrap()
                .clone(),
        );
        msg.parts = vec![
            Part::tool(
                "task",
                "c1",
                json!({
                    "status": "completed",
                    "metadata": {"sessionId": "child-1"}
                }),
                1,
            ),
            Part::tool(
                "exec_command",
                "c2",
                json!({
                    "status": "completed",
                    "output": "Chunk ID: abc\nWall time: 0.1s\nProcess exited with code 1\nOutput:\nfailed"
                }),
                2,
            ),
        ];
        let data = session.payload(vec![msg], crate::session::Stats::default());
        let facets = SessionFacets::extract("opencode", &session, &data);
        assert!(facets.has_error);
        assert!(facets.has_subagent);

        let mut codex_msg =
            Message::new("m2".into(), "assistant", 2, Vec::new());
        codex_msg.parts = vec![Part::tool(
            "write_stdin",
            "c3",
            json!({
                "status": "completed",
                "output": [{
                    "type": "text",
                    "text": "Chunk ID: abc\nWall time: 0.1s\nProcess exited with code 2\nFinal output:\nboom"
                }]
            }),
            2,
        )];
        let codex_data =
            session.payload(vec![codex_msg], crate::session::Stats::default());
        assert!(
            SessionFacets::extract("codex", &session, &codex_data).has_error
        );
        assert!(
            !SessionFacets::extract("kimi-code", &session, &codex_data)
                .has_error
        );

        let mut read_msg =
            Message::new("m3".into(), "assistant", 3, Vec::new());
        read_msg.parts = vec![Part::tool(
            "read",
            "c4",
            json!({
                "status": "completed",
                "output": "Process exited with code 1\nOutput:\nnot a shell error"
            }),
            3,
        )];
        let read_data =
            session.payload(vec![read_msg], crate::session::Stats::default());
        assert!(
            !SessionFacets::extract("opencode", &session, &read_data).has_error
        );
    }

    #[test]
    fn session_facets_handles_clean_session_and_subtargets_only() {
        let mut session = Session::new(
            "s2".into(),
            "clean".into(),
            std::path::PathBuf::from("/tmp/s2.jsonl"),
            Timestamp::UNIX_EPOCH,
            Timestamp::UNIX_EPOCH,
        );
        session.subtargets = vec!["child-subtarget".into()];
        let mut msg = Message::new("m1".into(), "assistant", 1, Vec::new());
        msg.parts = vec![Part::tool(
            "read",
            "c1",
            json!({
                "status": "completed",
                "input": {"path": "README.md", "content": "not a path"},
                "error": ""
            }),
            1,
        )];
        let data = session.payload(vec![msg], crate::session::Stats::default());
        let facets = SessionFacets::extract("cursor", &session, &data);

        assert!(!facets.has_error);
        assert!(facets.has_subagent);
        assert!(facets.models.is_empty());
        assert_eq!(facets.files, vec!["readme.md".to_owned()]);
    }

    #[test]
    fn cached_context_message_matches_searchable_message_across_variants() {
        use crate::session::{ImagePart, PlanPart, StepPart, TextPart};

        let mut msg = Message::new(
            "m1".into(),
            "assistant",
            10,
            vec![
                Part::text("  hello 中文  ".into(), 10),
                Part::Reasoning(TextPart {
                    text: "  reason  ".into(),
                    time_created: 11,
                }),
                Part::Plan(PlanPart {
                    input: "  plan-step  ".into(),
                    output: json!("ignored"),
                    approval_status: "ok".into(),
                    time_created: 12,
                }),
                Part::Image(ImagePart {
                    mime_type: Some("image/png".into()),
                    data: json!("abc"),
                    time_created: 13,
                }),
                Part::StepStart(StepPart {
                    time_created: 14,
                    reason: Value::Null,
                    tokens: Value::Null,
                    cost: Value::Null,
                }),
                Part::event("custom".into(), json!({"k": 1}), 15),
                Part::tool(
                    "bash",
                    "c1",
                    json!({
                        "arguments": {"b": 1, "a": 2},
                        "output": "out-val",
                        "error": "err-val",
                        "prompt": "  sub prompt  "
                    }),
                    16,
                ),
            ],
        );
        msg.extra.insert(
            "content".into(),
            json!(["legacy-one", {"text": "legacy-two"}]),
        );
        msg.extra.insert("role".into(), json!("shadowed-role"));

        let raw = serde_json::to_vec(&msg).unwrap();
        let (role, body) = cached_context_message(&raw).unwrap();
        assert_eq!(role, msg.role);
        assert_eq!(body, searchable_message(&msg));
        assert!(cached_context_message(b"{invalid").is_none());
        assert!(cached_context_message(br#"{"role":"user"}"#).is_none());
    }
}
