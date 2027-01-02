use crate::providers::claude::title_line;
use crate::providers::claude::transcript::Decoder;
use crate::providers::contract::{
    DiagnosticSink, Discovery, Lookup, Provider, RecoverableDiagnostic,
    SessionFailure, Window, source_roots,
};
use crate::providers::error::ProviderError;
use crate::providers::files as file_sessions;
use crate::providers::title::basename;
use crate::session::timestamp::Timestamp;
use crate::session::usage::{
    SessionUsage, UNKNOWN_MODEL, UsageTotals, value_to_u64,
};
use crate::session::{Message, Part, Session, SessionData, Stats};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

const CALL_ID_KEYS: &[&str] =
    &["tool_call_id", "toolCallId", "toolCallID", "call_id", "id"];
const RESULT_CALL_ID_KEYS: &[&str] = &[
    "tool_use_id",
    "tool_call_id",
    "toolCallId",
    "toolCallID",
    "call_id",
];

pub struct Droid {
    root: Box<dyn Fn() -> crate::Result<PathBuf> + Send + Sync>,
    fallback: PathBuf,
    selected_owner: PathBuf,
    selected_stores: Option<Vec<PathBuf>>,
    models: Option<HashMap<String, String>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TokenCounts {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

impl TokenCounts {
    const fn has_positive(self) -> bool {
        self.input > 0
            || self.output > 0
            || self.cache_read > 0
            || self.cache_write > 0
    }

    const fn add_assign(&mut self, other: Self) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ModelBucket {
    counts: TokenCounts,
    turns: usize,
}

impl ModelBucket {
    const fn add_turn(&mut self, counts: TokenCounts) {
        self.counts.add_assign(counts);
        self.turns = self.turns.saturating_add(1);
    }

    const fn to_usage_totals(self) -> UsageTotals {
        UsageTotals {
            messages: self.turns,
            input_tokens: self.counts.input,
            output_tokens: self.counts.output,
            cache_read_tokens: self.counts.cache_read,
            cache_write_tokens: self.counts.cache_write,
            total_tokens: self.counts.input.saturating_add(self.counts.output),
            recorded_cost_usd: None,
        }
    }
}

#[derive(Default)]
struct TurnFigures {
    totals: TokenCounts,
    by_model: BTreeMap<String, ModelBucket>,
    unattributed: ModelBucket,
    first_model: Option<String>,
}

struct Transcript {
    start: Option<Value>,
    messages: Vec<Message>,
    figures: TurnFigures,
}

struct Scan {
    start: Value,
    created: i64,
    updated: i64,
    message_count: usize,
    prompt: Option<String>,
    model: Option<String>,
}

fn json_file(path: &Path) -> Value {
    crate::storage::source_io::read(path)
        .ok()
        .and_then(|bytes| crate::compat::json::from_slice_opt(&bytes))
        .unwrap_or_default()
}

fn settings(path: &Path) -> Value {
    json_file(&path.with_extension("settings.json"))
}

fn custom_models(root: &Path) -> HashMap<String, String> {
    json_file(&root.join("settings.json"))["customModels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry["id"].as_str()?.trim();
            let model = entry["model"].as_str()?.trim();
            (!id.is_empty() && !model.is_empty())
                .then(|| (id.to_owned(), model.to_owned()))
        })
        .collect()
}

fn map_model(models: &HashMap<String, String>, id: &str) -> String {
    let trimmed = id.trim();
    models.get(trimmed).cloned().unwrap_or_else(|| {
        trimmed
            .strip_prefix("custom:")
            .unwrap_or(trimmed)
            .trim()
            .to_owned()
    })
}

fn ancestor_parent_of(
    path: &Path,
    dir_name: &str,
    max_depth: usize,
) -> Option<PathBuf> {
    let mut current = path.parent();
    for _ in 0..max_depth {
        let dir = current?;
        if dir.file_name().is_some_and(|name| name == dir_name) {
            return dir.parent().map(Path::to_owned);
        }
        current = dir.parent();
    }
    None
}

fn first_nonempty_str<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|key| value.get(*key)?.as_str().map(str::trim))
        .find(|s| !s.is_empty())
}

fn first_payload(value: &Value, keys: &[&str]) -> Value {
    let mut fallback = None;
    for key in keys {
        let Some(entry) = value.get(*key) else {
            continue;
        };
        if entry.is_null() {
            continue;
        }
        if entry.as_str().is_some_and(|s| s.trim().is_empty()) {
            fallback.get_or_insert_with(|| entry.clone());
            continue;
        }
        return entry.clone();
    }
    fallback.unwrap_or(Value::Null)
}

fn is_session_header(record: &Value) -> bool {
    match record["type"].as_str() {
        Some("session_start") => true,
        Some("system") => {
            first_nonempty_str(record, &["session_id", "sessionId"]).is_some()
        }
        _ => false,
    }
}

fn is_tool_error(value: &Value) -> bool {
    if value.get("is_error").and_then(Value::as_bool) == Some(true)
        || value.get("isError").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    ["exitCode", "exit_code"].into_iter().any(|key| {
        value.get(key).is_some_and(|code| {
            code.as_i64().is_some_and(|n| n != 0)
                || code.as_u64().is_some_and(|n| n != 0)
        })
    })
}

fn tool_input(value: &Value) -> Value {
    let raw = value
        .get("input")
        .filter(|v| !v.is_null())
        .or_else(|| value.get("arguments").filter(|v| !v.is_null()));
    match raw {
        Some(Value::String(text)) => crate::compat::json::from_str_opt(text)
            .filter(|parsed| {
                matches!(parsed, Value::Object(_) | Value::Array(_))
            })
            .unwrap_or_else(|| Value::String(text.clone())),
        Some(entry) => entry.clone(),
        None => json!({}),
    }
}

fn normalize_tool_call(value: &Value) -> Option<Value> {
    let call_id = first_nonempty_str(value, CALL_ID_KEYS).unwrap_or("");
    let name = first_nonempty_str(value, &["name", "tool"]).unwrap_or("");
    if call_id.is_empty() && name.is_empty() {
        return None;
    }
    Some(json!({
        "type": "tool_use",
        "id": call_id,
        "name": name,
        "input": tool_input(value),
    }))
}

fn normalize_tool_result(
    value: &Value,
    fallback_source: Option<&Value>,
    allow_bare_id: bool,
) -> Value {
    let mut call_id = first_nonempty_str(value, RESULT_CALL_ID_KEYS);
    if call_id.is_none()
        && let Some(parent) = fallback_source
    {
        call_id = first_nonempty_str(parent, RESULT_CALL_ID_KEYS);
    }
    if call_id.is_none() && allow_bare_id {
        call_id = first_nonempty_str(value, &["id"]);
    }
    let error =
        is_tool_error(value) || fallback_source.is_some_and(is_tool_error);
    let mut content = first_payload(value, &["output", "content"]);
    if content.is_null()
        && let Some(parent) = fallback_source
    {
        content = first_payload(parent, &["output", "content"]);
    }
    json!({
        "type": "tool_result",
        "tool_use_id": call_id.unwrap_or(""),
        "is_error": error,
        "content": content,
    })
}

fn normalize_role(raw: Option<&str>) -> &'static str {
    let Some(role) = raw.map(str::trim).filter(|r| !r.is_empty()) else {
        return "user";
    };
    if role.eq_ignore_ascii_case("assistant") {
        "assistant"
    } else if role.eq_ignore_ascii_case("toolresult")
        || role.eq_ignore_ascii_case("tool_result")
        || role.eq_ignore_ascii_case("tool")
    {
        "tool_result"
    } else {
        "user"
    }
}

fn record_uuid(record: &Value, fallback: &str) -> Value {
    match first_nonempty_str(record, &["id"]) {
        Some(id) => Value::String(id.to_owned()),
        None if !fallback.is_empty() => Value::String(fallback.to_owned()),
        None => Value::Null,
    }
}

fn parse_token_counts(obj: &Value) -> TokenCounts {
    if !obj.is_object() {
        return TokenCounts::default();
    }
    let raw_input = value_to_u64(&obj["inputTokens"]);
    let cache_read = value_to_u64(&obj["cacheReadTokens"]);
    let cache_write = value_to_u64(&obj["cacheCreationTokens"]);
    // Droid already includes thinkingTokens inside outputTokens.
    let output = value_to_u64(&obj["outputTokens"]);
    TokenCounts {
        input: raw_input
            .saturating_add(cache_read)
            .saturating_add(cache_write),
        output,
        cache_read,
        cache_write,
    }
}

fn record_turn_figures(record: &Value, figures: &mut TurnFigures) {
    // Ignore figures.childTokenUsage to avoid double-counting subagent sessions.
    let token_usage = &record["figures"]["tokenUsage"];
    if !token_usage.is_object() {
        return;
    }
    let mut saw_positive_by_model = false;
    if let Some(by_model) = token_usage["byModel"].as_object() {
        for (raw_model, entry) in by_model {
            let counts = parse_token_counts(entry);
            if !counts.has_positive() {
                continue;
            }
            saw_positive_by_model = true;
            figures.totals.add_assign(counts);
            let key = raw_model.trim();
            if key.is_empty() {
                figures.unattributed.add_turn(counts);
            } else {
                if figures.first_model.is_none() {
                    figures.first_model = Some(key.to_owned());
                }
                figures
                    .by_model
                    .entry(key.to_owned())
                    .or_default()
                    .add_turn(counts);
            }
        }
    }
    if !saw_positive_by_model {
        let counts = parse_token_counts(token_usage);
        if counts.has_positive() {
            figures.totals.add_assign(counts);
            figures.unattributed.add_turn(counts);
        }
    }
}

fn normalize_content(role: &str, content: Value) -> Value {
    match content {
        Value::String(text) => json!([{"type": "text", "text": text}]),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .filter_map(|item| match item["type"].as_str() {
                    Some("tool_use" | "tool_call" | "toolCall")
                        if role == "assistant" =>
                    {
                        normalize_tool_call(&item)
                    }
                    Some("tool_result" | "toolResult")
                        if role != "assistant" =>
                    {
                        Some(normalize_tool_result(&item, None, true))
                    }
                    _ => Some(item),
                })
                .collect(),
        ),
        other => other,
    }
}

/// Droid stores whole Anthropic messages, so each record is decoded as one
/// Claude Code record that starts a new message.
fn transcript(
    path: &Path,
    diagnostics: &mut DiagnosticSink<'_>,
) -> crate::Result<Transcript> {
    let mut start = None;
    let mut figures = TurnFigures::default();
    let mut decoder = Decoder::new("droid", std::sync::Arc::default());
    crate::providers::jsonl::scan_numbered(
        path,
        diagnostics,
        |number, mut record, diagnostics| {
            if number == 1 && is_session_header(&record) {
                start = Some(record);
                return Ok(());
            }
            match record["type"].as_str() {
                Some("agent_turn_figures") => {
                    record_turn_figures(&record, &mut figures);
                    return Ok(());
                }
                Some("tool_call" | "toolCall") => {
                    if let Some(block) = normalize_tool_call(&record) {
                        let fallback = block["id"].as_str().unwrap_or("");
                        return decoder.convert(
                            &json!({
                                "type": "assistant",
                                "uuid": record_uuid(&record, fallback),
                                "timestamp": record["timestamp"],
                                "message": {"content": [block]},
                            }),
                            diagnostics,
                        );
                    }
                    return Ok(());
                }
                Some("tool_result" | "toolResult") => {
                    let block = normalize_tool_result(&record, None, true);
                    let error = block["is_error"] == true;
                    let fallback = block["tool_use_id"].as_str().unwrap_or("");
                    return decoder.convert(
                        &json!({
                            "type": "user",
                            "uuid": record_uuid(&record, fallback),
                            "timestamp": record["timestamp"],
                            "toolUseResult": {"success": !error},
                            "message": {"content": [block]},
                        }),
                        diagnostics,
                    );
                }
                Some("message") => {}
                _ => return Ok(()),
            }

            let message = &record["message"];
            if !message.is_object() || message["visibility"] == "llm_only" {
                return Ok(());
            }
            let role = normalize_role(message["role"].as_str());
            if role == "tool_result" {
                let has_blocks =
                    message["content"].as_array().is_some_and(|items| {
                        items.iter().any(|item| {
                            matches!(
                                item["type"].as_str(),
                                Some("tool_result" | "toolResult")
                            )
                        })
                    });
                let (content, success) = if has_blocks {
                    let raw = record
                        .pointer_mut("/message/content")
                        .map(Value::take)
                        .unwrap_or_default();
                    (normalize_content("tool_result", raw), true)
                } else {
                    let block =
                        normalize_tool_result(message, Some(&record), false);
                    let error = block["is_error"] == true;
                    (json!([block]), !error)
                };
                decoder.reset();
                return decoder.convert(
                    &json!({
                        "type": "user",
                        "uuid": record["id"],
                        "timestamp": record["timestamp"],
                        "toolUseResult": {"success": success},
                        "message": {"content": content},
                    }),
                    diagnostics,
                );
            }
            let raw_content = record
                .pointer_mut("/message/content")
                .map(Value::take)
                .unwrap_or_default();
            let content = normalize_content(role, raw_content);
            let has_tool_result = role == "user"
                && content.as_array().is_some_and(|items| {
                    items.iter().any(|item| item["type"] == "tool_result")
                });
            let mut synthetic = json!({
                "type": role,
                "uuid": record["id"],
                "timestamp": record["timestamp"],
                "message": {"content": content},
            });
            if has_tool_result {
                synthetic["toolUseResult"] = json!({"success": true});
            }
            decoder.reset();
            decoder.convert(&synthetic, diagnostics)
        },
    )?;
    Ok(Transcript {
        start,
        messages: decoder.finish(),
        figures,
    })
}

fn timestamp(milliseconds: i64) -> crate::Result<Timestamp> {
    Timestamp::from_microsecond(milliseconds.saturating_mul(1000))
}

impl Droid {
    pub fn open() -> Self {
        Self::new(
            || {
                let home =
                    file_sessions::environment_path("FACTORY_HOME_OVERRIDE")?;
                Ok(home.map_or_else(file_sessions::home, Ok)?.join(".factory"))
            },
            "data/droid",
        )
    }

    fn new(
        root: impl Fn() -> crate::Result<PathBuf> + Send + Sync + 'static,
        fallback: impl Into<PathBuf>,
    ) -> Self {
        let fallback = fallback.into();
        Self {
            root: Box::new(root),
            selected_owner: fallback.clone(),
            fallback,
            selected_stores: None,
            models: None,
        }
    }

    #[cfg(test)]
    fn fixed(root: PathBuf, fallback: PathBuf) -> Self {
        Self::new(move || Ok(root.clone()), fallback)
    }

    fn select_stores(&mut self) -> crate::Result<Vec<PathBuf>> {
        if let Some(stores) = &self.selected_stores {
            return Ok(stores.clone());
        }
        let owner = (self.root)()?;
        let primary: Vec<PathBuf> =
            [owner.join("sessions"), owner.join("projects")]
                .into_iter()
                .filter(|path| path.exists())
                .collect();
        let stores = if !primary.is_empty() {
            self.selected_owner = owner;
            primary
        } else if self.fallback.exists() {
            self.selected_owner = self.fallback.clone();
            vec![self.fallback.clone()]
        } else {
            self.selected_owner = self.fallback.clone();
            Vec::new()
        };
        self.selected_stores = Some(stores.clone());
        Ok(stores)
    }

    fn owner_for(&self, path: &Path) -> PathBuf {
        if self.selected_stores.is_some() {
            return self.selected_owner.clone();
        }
        if let Some(owner) = ancestor_parent_of(path, "sessions", 4)
            .or_else(|| ancestor_parent_of(path, "projects", 4))
        {
            return owner;
        }
        if path.starts_with(&self.fallback) {
            return self.fallback.clone();
        }
        (self.root)().unwrap_or_else(|_| self.fallback.clone())
    }

    fn scan(path: &Path) -> crate::Result<Option<Scan>> {
        let Transcript {
            start,
            messages,
            figures,
        } = transcript(path, &mut |_| Ok(()))?;
        let (Some(start), Some(first), Some(last)) =
            (start, messages.first(), messages.last())
        else {
            return Ok(None);
        };
        let prompt = messages
            .iter()
            .filter(|message| message.role == "user")
            .flat_map(|message| &message.parts)
            .find_map(|part| match part {
                Part::Text(part) => title_line(&part.text),
                _ => None,
            });
        let model = settings(path)["model"]
            .as_str()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_owned)
            .or(figures.first_model);
        Ok(Some(Scan {
            start,
            created: first.time_created,
            updated: last.time_created,
            message_count: messages.len(),
            prompt,
            model,
        }))
    }

    fn model(&mut self, id: &str) -> String {
        let owner = self.selected_owner.clone();
        let models = self.models.get_or_insert_with(|| custom_models(&owner));
        map_model(models, id)
    }

    fn parse(
        &mut self,
        path: &Path,
        scan: Option<Scan>,
    ) -> crate::Result<Option<Session>> {
        let Some(scan) = scan else {
            return Ok(None);
        };
        let field = |keys: &[&str]| {
            keys.iter()
                .filter_map(|key| scan.start[*key].as_str().map(str::trim))
                .find(|value| !value.is_empty())
        };
        let directory =
            field(&["lastCwd", "cwd", "workingDirectory", "working_directory"])
                .unwrap_or_default();
        let title = field(&["sessionTitle", "title"])
            .filter(|title| *title != "New Session")
            .and_then(title_line)
            .or(scan.prompt)
            .or_else(|| basename(directory))
            .unwrap_or_else(|| "Untitled Session".into());
        let created_at = timestamp(scan.created)?;
        let id = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        Ok(Some(Session {
            directory: directory.to_owned(),
            model: scan
                .model
                .map(|model| self.model(&model))
                .unwrap_or_default(),
            message_count: Some(scan.message_count),
            ..Session::new(
                id,
                title,
                path.to_owned(),
                created_at,
                timestamp(scan.updated)?.max(created_at),
            )
        }))
    }

    fn build_stats_from_parts(
        session: &Session,
        message_count: usize,
        settings_counts: TokenCounts,
        figures: &TurnFigures,
        models: Option<&HashMap<String, String>>,
        owner_models: impl FnOnce() -> HashMap<String, String>,
    ) -> Stats {
        if settings_counts.has_positive() {
            return Stats {
                message_count,
                total_input_tokens: settings_counts.input.into(),
                total_output_tokens: settings_counts.output.into(),
                total_cache_read_tokens: settings_counts.cache_read,
                total_cache_write_tokens: settings_counts.cache_write,
                ..Stats::default()
            };
        }
        if !figures.totals.has_positive() {
            return Stats {
                message_count,
                ..Stats::default()
            };
        }
        let mut by_model_usage: BTreeMap<String, UsageTotals> = BTreeMap::new();
        if !figures.by_model.is_empty() {
            let loaded_models;
            let models = if let Some(models) = models {
                models
            } else {
                loaded_models = owner_models();
                &loaded_models
            };
            for (raw_model, bucket) in &figures.by_model {
                let mapped = map_model(models, raw_model);
                let key = if mapped.is_empty() {
                    UNKNOWN_MODEL.to_owned()
                } else {
                    mapped
                };
                by_model_usage
                    .entry(key)
                    .or_default()
                    .add_assign(&bucket.to_usage_totals());
            }
            if figures.unattributed.counts.has_positive() {
                let fallback = session.model.trim();
                let key = if fallback.is_empty() {
                    UNKNOWN_MODEL.to_owned()
                } else {
                    fallback.to_owned()
                };
                by_model_usage
                    .entry(key)
                    .or_default()
                    .add_assign(&figures.unattributed.to_usage_totals());
            }
            if by_model_usage.len() == 1
                && let Some((_, only)) = by_model_usage.iter_mut().next()
            {
                only.messages = message_count;
            }
        }
        Stats {
            message_count,
            total_input_tokens: figures.totals.input.into(),
            total_output_tokens: figures.totals.output.into(),
            total_cache_read_tokens: figures.totals.cache_read,
            total_cache_write_tokens: figures.totals.cache_write,
            by_model_usage,
            ..Stats::default()
        }
    }

    fn build_stats(
        &self,
        session: &Session,
        message_count: usize,
        figures: &TurnFigures,
    ) -> Stats {
        let settings = settings(&session.source_path);
        let settings_counts = parse_token_counts(&settings["tokenUsage"]);
        Self::build_stats_from_parts(
            session,
            message_count,
            settings_counts,
            figures,
            self.models.as_ref(),
            || custom_models(&self.owner_for(&session.source_path)),
        )
    }

    fn missing(&self, path: &Path) -> crate::Result<crate::Error> {
        Ok(ProviderError::missing(
            ["session source file is missing"; 2],
            path,
            Vec::new(),
            source_roots(self)?,
            vec![
                [
                    "Confirm the Droid session file is still under the \
                     sessions or projects directory.",
                    "确认 Droid 会话文件仍位于 sessions 或 projects 目录下。",
                ],
                [
                    "Re-run `agent-dump --list` to confirm the session \
                     still exists.",
                    "重新运行 `agent-dump --list` 确认该会话是否仍存在。",
                ],
            ],
        )
        .into())
    }

    fn scan_turn_figures(
        path: &Path,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<TurnFigures> {
        use std::io::BufRead;

        let mut reader = std::io::BufReader::with_capacity(
            64 * 1024,
            crate::storage::source_io::open(path)?,
        );
        let mut line = Vec::new();
        let mut figures = TurnFigures::default();
        let mut number = 0usize;
        let mut skipped = Vec::new();
        let mut count = 0usize;
        loop {
            line.clear();
            if crate::storage::source_io::at(
                path,
                reader.read_until(b'\n', &mut line),
            )? == 0
            {
                break;
            }
            number += 1;
            let start = line
                .iter()
                .position(|b| !b.is_ascii_whitespace())
                .unwrap_or(line.len());
            if start == line.len() {
                continue;
            }
            let end = line
                .iter()
                .rposition(|b| !b.is_ascii_whitespace())
                .map_or(start, |idx| idx + 1);
            let trimmed = &line[start..end];
            let terminated = matches!(line.last(), Some(b'\n' | b'\r'));
            if trimmed.first() != Some(&b'{') || trimmed.last() != Some(&b'}') {
                if terminated {
                    count += 1;
                    if skipped.len() < 5 {
                        skipped.push(number);
                    }
                }
                continue;
            }
            if !crate::compat::json::contains_bytes(
                trimmed,
                b"agent_turn_figures",
            ) {
                continue;
            }
            if let Some(record) = crate::compat::json::from_slice_opt(trimmed)
                .filter(Value::is_object)
            {
                if record["type"].as_str() == Some("agent_turn_figures") {
                    record_turn_figures(&record, &mut figures);
                }
            } else if terminated {
                count += 1;
                if skipped.len() < 5 {
                    skipped.push(number);
                }
            }
        }
        if count > 0 {
            diagnostics(RecoverableDiagnostic::JsonlRecordsSkipped {
                path: path.to_owned(),
                count,
                lines: skipped,
            })?;
        }
        Ok(figures)
    }

    fn read_usage_one(
        &self,
        session: &Session,
        cached_models: &HashMap<PathBuf, HashMap<String, String>>,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<SessionUsage> {
        if !session.source_path.exists() {
            return Err(self.missing(&session.source_path)?);
        }
        let message_count = session.message_count.unwrap_or(0);
        let settings = settings(&session.source_path);
        let settings_counts = parse_token_counts(&settings["tokenUsage"]);
        let figures = if settings_counts.has_positive() {
            TurnFigures::default()
        } else {
            Self::scan_turn_figures(&session.source_path, diagnostics)?
        };
        let owner = self.owner_for(&session.source_path);
        let models = self.models.as_ref().or_else(|| cached_models.get(&owner));
        let stats = Self::build_stats_from_parts(
            session,
            message_count,
            settings_counts,
            &figures,
            models,
            || custom_models(&owner),
        );
        Ok(SessionUsage::from_session_data(
            &session.payload(Vec::new(), stats),
            &session.model,
        ))
    }
}

impl Provider for Droid {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery> {
        let _root_scope = crate::providers::registry::root_snapshot_scope();
        self.models = None;
        let stores = self.select_stores()?;
        let mut discovery = Discovery::default();
        let mut seen = HashSet::new();
        for store in stores {
            let result = (|| {
                let mut files =
                    file_sessions::files(&store, Some(2), |path, _| {
                        path.extension().is_some_and(|ext| ext == "jsonl")
                    })?;
                files.paths.sort();
                file_sessions::discover(
                    "droid",
                    files,
                    window,
                    true,
                    Self::scan,
                    |path, scan, _| self.parse(path, scan),
                )
            })();
            match result {
                Ok(found) => {
                    discovery.available |= found.available;
                    for session in found.sessions {
                        if seen.insert(session.id.clone()) {
                            discovery.sessions.push(session);
                        }
                    }
                    discovery.failures.extend(found.failures);
                }
                Err(error) => discovery.failures.push(SessionFailure {
                    source: crate::storage::source_io::path_text(&store),
                    error,
                }),
            }
        }
        discovery
            .sessions
            .sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(discovery)
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup> {
        let _root_scope = crate::providers::registry::root_snapshot_scope();
        self.models = None;
        if !file_sessions::is_safe_path_segment(id) {
            return Ok(Lookup::default());
        }
        let stores = self.select_stores()?;
        let mut lookup = Lookup::default();
        let filename = format!("{id}.jsonl");
        for store in stores {
            let result = (|| {
                // Droid session IDs always equal the .jsonl file stem at depth <= 2.
                let mut files = file_sessions::SourceFiles::default();
                let top = store.join(&filename);
                if top.is_file() {
                    files.paths.push(top);
                }
                match std::fs::read_dir(&store) {
                    Ok(entries) => {
                        for entry in entries {
                            match entry {
                                Ok(entry) => {
                                    let nested = entry.path().join(&filename);
                                    if nested.is_file() {
                                        files.paths.push(nested);
                                    }
                                }
                                Err(error) => files.failures.push(
                                    SessionFailure {
                                        source:
                                            crate::storage::source_io::path_text(
                                                &store,
                                            ),
                                        error: error.into(),
                                    },
                                ),
                            }
                        }
                    }
                    Err(error)
                        if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
                files.paths.sort();
                if files.paths.is_empty() && files.failures.is_empty() {
                    return Ok(Lookup::default());
                }
                file_sessions::find_cached(
                    "droid",
                    Some(&store),
                    files,
                    id,
                    |_| true,
                    Self::scan,
                    |path, scan| self.parse(path, scan),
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
                    source: crate::storage::source_io::path_text(&store),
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
            return Err(self.missing(&session.source_path)?);
        }
        let Transcript {
            messages, figures, ..
        } = transcript(&session.source_path, diagnostics)?;
        let stats = self.build_stats(session, messages.len(), &figures);
        Ok(session.payload(messages, stats))
    }

    fn read_usages_bulk(
        &self,
        sessions: &[&Session],
        _zh: bool,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> Option<Vec<crate::Result<SessionUsage>>> {
        if sessions.is_empty() {
            return Some(Vec::new());
        }
        let mut cached_models: HashMap<PathBuf, HashMap<String, String>> =
            HashMap::new();
        if self.models.is_none() {
            for session in sessions {
                let owner = self.owner_for(&session.source_path);
                cached_models
                    .entry(owner.clone())
                    .or_insert_with(|| custom_models(&owner));
            }
        }
        let mut results = Vec::with_capacity(sessions.len());
        let outcome = crate::parallel::ordered(
            sessions,
            |&session| {
                let mut diags = Vec::new();
                let res =
                    self.read_usage_one(session, &cached_models, &mut |diag| {
                        diags.push(diag);
                        Ok(())
                    });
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
        let owner = (self.root)()?;
        Ok(vec![
            (
                "FACTORY_HOME_OVERRIDE/.factory/sessions",
                owner.join("sessions"),
            ),
            (
                "FACTORY_HOME_OVERRIDE/.factory/projects",
                owner.join("projects"),
            ),
            ("local development fallback", self.fallback.clone()),
        ])
    }

    fn protected_roots(&mut self) -> crate::Result<Vec<PathBuf>> {
        let stores = self.select_stores()?;
        if stores.is_empty() {
            return Ok(Vec::new());
        }
        let mut roots = vec![self.selected_owner.clone()];
        for store in stores {
            if !roots.contains(&store) {
                roots.push(store);
            }
        }
        Ok(roots)
    }

    fn change_sources(&self, session: &Session) -> Vec<PathBuf> {
        vec![
            session.source_path.clone(),
            session.source_path.with_extension("settings.json"),
            self.owner_for(&session.source_path).join("settings.json"),
        ]
    }

    fn source_root(&self) -> &Path {
        &self.selected_owner
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        let has_stores = !self.select_stores()?.is_empty();
        Ok(has_stores.then_some(self.selected_owner.as_path()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::usage::SessionUsage;

    fn write_jsonl(path: &Path, records: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut content = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        content.push('\n');
        std::fs::write(path, content).unwrap();
    }

    fn start_record(id: &str, cwd: &str) -> Value {
        json!({"type": "session_start", "id": id, "cwd": cwd})
    }

    fn msg(role: &str, content: &str, stamp: &str, id: &str) -> Value {
        json!({
            "type": "message",
            "id": id,
            "timestamp": stamp,
            "message": {"role": role, "content": content},
        })
    }

    #[test]
    fn projects_discovery_alone_alongside_sessions_and_roots() {
        let temp = tempfile::tempdir().unwrap();
        let factory = temp.path().join(".factory");
        let fallback = temp.path().join("fallback");

        let project_only = factory.join("projects/-work-proj/only-proj.jsonl");
        write_jsonl(
            &project_only,
            &[
                start_record("only-proj", "/work/proj"),
                msg("user", "From projects", "2026-01-15T12:00:00Z", "u1"),
            ],
        );
        write_jsonl(
            &fallback.join("fallback-only.jsonl"),
            &[
                start_record("fallback-only", "/work/fb"),
                msg("user", "Fallback", "2026-01-15T12:00:00Z", "u1"),
            ],
        );

        let mut provider = Droid::fixed(factory.clone(), fallback.clone());
        let roots = provider.search_roots().unwrap();
        assert_eq!(
            roots,
            vec![
                (
                    "FACTORY_HOME_OVERRIDE/.factory/sessions",
                    factory.join("sessions")
                ),
                (
                    "FACTORY_HOME_OVERRIDE/.factory/projects",
                    factory.join("projects")
                ),
                ("local development fallback", fallback.clone()),
            ]
        );
        assert_eq!(
            provider.protected_roots().unwrap(),
            vec![factory.clone(), factory.join("projects")]
        );

        let found = provider.discover(Window::All, &mut |_| Ok(())).unwrap();
        assert!(found.available);
        assert_eq!(found.sessions.len(), 1);
        assert_eq!(found.sessions[0].id, "only-proj");
        assert_eq!(found.sessions[0].source_path, project_only);

        let lookup = provider.find("only-proj", &mut |_| Ok(())).unwrap();
        assert_eq!(lookup.session.unwrap().source_path, project_only);

        let shared_session = factory.join("sessions/-work/shared.jsonl");
        let shared_project = factory.join("projects/-work/shared.jsonl");
        write_jsonl(
            &shared_session,
            &[
                start_record("shared", "/from/sessions"),
                msg("user", "Winner", "2026-01-15T12:01:00Z", "u1"),
            ],
        );
        write_jsonl(
            &shared_project,
            &[
                start_record("shared", "/from/projects"),
                msg("user", "Shadowed", "2026-01-15T12:05:00Z", "u1"),
            ],
        );

        let mut both = Droid::fixed(factory.clone(), fallback.clone());
        assert_eq!(
            both.protected_roots().unwrap(),
            vec![
                factory.clone(),
                factory.join("sessions"),
                factory.join("projects"),
            ]
        );
        let found = both.discover(Window::All, &mut |_| Ok(())).unwrap();
        let by_id: HashMap<_, _> = found
            .sessions
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();
        assert_eq!(by_id.len(), 2);
        assert_eq!(by_id["shared"].source_path, shared_session);
        assert_eq!(by_id["shared"].directory, "/from/sessions");
        assert_eq!(by_id["only-proj"].source_path, project_only);

        assert_eq!(
            both.find("shared", &mut |_| Ok(()))
                .unwrap()
                .session
                .unwrap()
                .source_path,
            shared_session
        );
        assert_eq!(
            both.find("only-proj", &mut |_| Ok(()))
                .unwrap()
                .session
                .unwrap()
                .source_path,
            project_only
        );

        let empty_factory = temp.path().join(".empty-factory");
        let mut fb_provider = Droid::fixed(empty_factory, fallback.clone());
        assert_eq!(fb_provider.protected_roots().unwrap(), vec![fallback]);
        let fb_found =
            fb_provider.discover(Window::All, &mut |_| Ok(())).unwrap();
        assert_eq!(fb_found.sessions.len(), 1);
        assert_eq!(fb_found.sessions[0].id, "fallback-only");
    }

    #[test]
    fn header_directory_role_and_standalone_tool_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let factory = temp.path().join(".factory");
        let sessions = factory.join("sessions");

        let valid_sys = sessions.join("sys-valid.jsonl");
        write_jsonl(
            &valid_sys,
            &[
                json!({
                    "type": "system",
                    "session_id": "sys-valid",
                    "workingDirectory": "/work/camel"
                }),
                msg("USER", "Run checks", "2026-01-15T12:00:00Z", "u1"),
                msg("ASSISTANT", "Executing", "2026-01-15T12:00:01Z", "a1"),
                json!({
                    "type": "tool_call",
                    "id": "rec-tc1",
                    "tool_call_id": "c1",
                    "timestamp": "2026-01-15T12:00:02Z",
                    "name": "Execute",
                    "arguments": "{\"command\":\"cargo test\"}"
                }),
                json!({
                    "type": "toolCall",
                    "toolCallID": "c2",
                    "timestamp": "2026-01-15T12:00:03Z",
                    "tool": "Read",
                    "input": {"file_path": "lib.rs"}
                }),
                json!({
                    "type": "toolCall",
                    "call_id": "c3",
                    "timestamp": "2026-01-15T12:00:04Z",
                    "tool": "Lint",
                    "arguments": {"target": "all"}
                }),
                json!({
                    "type": "tool_result",
                    "tool_call_id": "c1",
                    "timestamp": "2026-01-15T12:00:05Z",
                    "exitCode": 1,
                    "output": "test failed"
                }),
                json!({
                    "type": "toolResult",
                    "toolCallId": "c2",
                    "timestamp": "2026-01-15T12:00:06Z",
                    "exit_code": 0,
                    "output": "Error: harmless prose in file"
                }),
                json!({
                    "type": "message",
                    "id": "m-tr3",
                    "timestamp": "2026-01-15T12:00:07Z",
                    "message": {
                        "role": "toolResult",
                        "call_id": "c3",
                        "isError": true,
                        "content": "lint error"
                    }
                }),
            ],
        );

        let snake_dir = sessions.join("sys-snake.jsonl");
        write_jsonl(
            &snake_dir,
            &[
                json!({
                    "type": "system",
                    "sessionId": "sys-snake",
                    "working_directory": "/work/snake"
                }),
                msg("user", "Hello", "2026-01-15T12:00:00Z", "u1"),
            ],
        );

        write_jsonl(
            &sessions.join("headerless.jsonl"),
            &[msg("user", "No header", "2026-01-15T12:00:00Z", "u1")],
        );
        write_jsonl(
            &sessions.join("sys-no-id.jsonl"),
            &[
                json!({"type": "system", "subtype": "init", "session_id": "  "}),
                msg("user", "No id", "2026-01-15T12:00:00Z", "u1"),
            ],
        );

        let mut provider = Droid::fixed(factory, temp.path().join("fallback"));
        let found = provider.discover(Window::All, &mut |_| Ok(())).unwrap();
        let by_id: HashMap<_, _> = found
            .sessions
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();
        assert_eq!(by_id.len(), 2);
        assert_eq!(by_id["sys-valid"].directory, "/work/camel");
        assert_eq!(by_id["sys-snake"].directory, "/work/snake");
        assert!(!by_id.contains_key("headerless"));
        assert!(!by_id.contains_key("sys-no-id"));

        let data = provider
            .read(&by_id["sys-valid"], false, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(data.messages.len(), 2);
        assert_eq!(data.messages[0].role, "user");
        let assistant = &data.messages[1];
        assert_eq!(assistant.role, "assistant");
        let tools: Vec<_> = assistant
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::Tool(tool) => Some(tool.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(tools.len(), 3);

        assert_eq!(tools[0].tool, "Execute");
        assert_eq!(tools[0].call_id, "c1");
        assert_eq!(tools[0].state["input"], json!({"command": "cargo test"}));
        assert_eq!(tools[0].state["status"], "error");
        assert_eq!(tools[0].state["output"][0]["text"], "test failed");

        assert_eq!(tools[1].tool, "Read");
        assert_eq!(tools[1].call_id, "c2");
        assert_eq!(tools[1].state["status"], "completed");
        assert_eq!(
            tools[1].state["output"][0]["text"],
            "Error: harmless prose in file"
        );

        assert_eq!(tools[2].tool, "Lint");
        assert_eq!(tools[2].call_id, "c3");
        assert_eq!(tools[2].state["status"], "error");
        assert_eq!(tools[2].state["output"][0]["text"], "lint error");
    }

    #[test]
    fn agent_turn_figures_maps_models_and_ignores_child_usage() {
        let temp = tempfile::tempdir().unwrap();
        let factory = temp.path().join(".factory");
        std::fs::create_dir_all(&factory).unwrap();
        std::fs::write(
            factory.join("settings.json"),
            json!({
                "customModels": [
                    {"id": "custom:Sonnet-0", "model": "claude-sonnet-4-5"}
                ]
            })
            .to_string(),
        )
        .unwrap();

        let multi_path = factory.join("projects/-work/multi.jsonl");
        write_jsonl(
            &multi_path,
            &[
                start_record("multi", "/work"),
                msg("user", "Plan", "2026-01-15T12:00:00Z", "u1"),
                msg("assistant", "Done", "2026-01-15T12:00:05Z", "a1"),
                json!({
                    "type": "agent_turn_figures",
                    "figures": {
                        "tokenUsage": {
                            "inputTokens": 999,
                            "outputTokens": 999,
                            "byModel": {
                                "custom:Sonnet-0": {
                                    "inputTokens": 100,
                                    "outputTokens": 50,
                                    "thinkingTokens": 20,
                                    "cacheReadTokens": 200,
                                    "cacheCreationTokens": 10
                                }
                            }
                        },
                        "childTokenUsage": {
                            "inputTokens": 5000,
                            "outputTokens": 1000,
                            "byModel": {
                                "claude-haiku-4-5": {
                                    "inputTokens": 5000,
                                    "outputTokens": 1000
                                }
                            }
                        }
                    }
                }),
                json!({
                    "type": "agent_turn_figures",
                    "figures": {
                        "tokenUsage": {
                            "byModel": {
                                "custom:Haiku-0": {
                                    "inputTokens": 30,
                                    "outputTokens": 15,
                                    "cacheReadTokens": 40,
                                    "cacheCreationTokens": 0
                                }
                            }
                        }
                    }
                }),
            ],
        );

        let mut provider = Droid::fixed(factory, temp.path().join("fallback"));
        let session = provider
            .find("multi", &mut |_| Ok(()))
            .unwrap()
            .session
            .unwrap();
        assert_eq!(session.model, "claude-sonnet-4-5");

        let data = provider.read(&session, false, &mut |_| Ok(())).unwrap();
        assert_eq!(data.stats.input_tokens(), 380);
        assert_eq!(data.stats.output_tokens(), 65);
        assert_eq!(data.stats.cache_read_tokens(), 240);
        assert_eq!(data.stats.cache_write_tokens(), 10);
        assert_eq!(
            serde_json::to_value(&data.stats).unwrap(),
            json!({
                "total_cost": 0,
                "total_input_tokens": 380,
                "total_output_tokens": 65,
                "message_count": 2
            })
        );

        let usage = SessionUsage::from_session_data(&data, &session.model);
        assert_eq!(usage.by_model.len(), 2);
        let sonnet = &usage.by_model["claude-sonnet-4-5"];
        assert_eq!(sonnet.input_tokens, 310);
        assert_eq!(sonnet.output_tokens, 50);
        assert_eq!(sonnet.cache_read_tokens, 200);
        assert_eq!(sonnet.cache_write_tokens, 10);
        assert_eq!(sonnet.total_tokens, 360);
        let haiku = &usage.by_model["Haiku-0"];
        assert_eq!(haiku.input_tokens, 70);
        assert_eq!(haiku.output_tokens, 15);
        assert_eq!(haiku.cache_read_tokens, 40);
        assert_eq!(haiku.total_tokens, 85);
    }

    #[test]
    fn agent_turn_figures_top_level_fallback_and_settings_precedence() {
        let temp = tempfile::tempdir().unwrap();
        let factory = temp.path().join(".factory");
        let projects = factory.join("projects/-work");

        let top_path = projects.join("top-only.jsonl");
        write_jsonl(
            &top_path,
            &[
                start_record("top-only", "/work"),
                msg("user", "Hi", "2026-01-15T12:01:00Z", "u1"),
                json!({
                    "type": "agent_turn_figures",
                    "figures": {
                        "tokenUsage": {
                            "inputTokens": 120,
                            "outputTokens": 40,
                            "thinkingTokens": 10,
                            "cacheReadTokens": 80,
                            "cacheCreationTokens": 5,
                            "byModel": {
                                "zero-model": {"inputTokens": 0, "outputTokens": 0}
                            }
                        },
                        "childTokenUsage": {
                            "inputTokens": 777,
                            "outputTokens": 888
                        }
                    }
                }),
            ],
        );

        let settings_path = projects.join("with-settings.jsonl");
        write_jsonl(
            &settings_path,
            &[
                start_record("with-settings", "/work"),
                msg("user", "Hi", "2026-01-15T12:02:00Z", "u1"),
                json!({
                    "type": "agent_turn_figures",
                    "figures": {
                        "tokenUsage": {
                            "byModel": {
                                "custom:Sonnet-0": {
                                    "inputTokens": 500,
                                    "outputTokens": 100
                                }
                            }
                        }
                    }
                }),
            ],
        );
        std::fs::write(
            settings_path.with_extension("settings.json"),
            json!({
                "model": "custom:Sonnet-0",
                "tokenUsage": {
                    "inputTokens": 10,
                    "outputTokens": 5,
                    "cacheReadTokens": 20,
                    "cacheCreationTokens": 3
                }
            })
            .to_string(),
        )
        .unwrap();

        let mut provider = Droid::fixed(factory, temp.path().join("fallback"));
        let found = provider.discover(Window::All, &mut |_| Ok(())).unwrap();
        let by_id: HashMap<_, _> = found
            .sessions
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();

        assert_eq!(by_id["top-only"].model, "");
        let top_data = provider
            .read(&by_id["top-only"], false, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(top_data.stats.input_tokens(), 205);
        assert_eq!(top_data.stats.output_tokens(), 40);
        assert_eq!(top_data.stats.cache_read_tokens(), 80);
        assert_eq!(top_data.stats.cache_write_tokens(), 5);

        let settings_data = provider
            .read(&by_id["with-settings"], false, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(settings_data.stats.input_tokens(), 33);
        assert_eq!(settings_data.stats.output_tokens(), 5);
        assert_eq!(settings_data.stats.cache_read_tokens(), 20);
        assert_eq!(settings_data.stats.cache_write_tokens(), 3);

        let all_sessions: Vec<Session> = by_id.into_values().collect();
        let refs: Vec<&Session> = all_sessions.iter().collect();
        let bulk = provider
            .read_usages_bulk(&refs, false, &mut |_| Ok(()))
            .unwrap();
        for (session, bulk_res) in all_sessions.iter().zip(bulk) {
            let full = provider.read(session, false, &mut |_| Ok(())).unwrap();
            let expected =
                SessionUsage::from_session_data(&full, &session.model);
            assert_eq!(bulk_res.unwrap(), expected, "droid {}", session.id);
        }
    }
}
