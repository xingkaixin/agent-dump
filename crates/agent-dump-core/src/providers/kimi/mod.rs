pub(super) mod transcript;
pub(super) mod wire;

use crate::compat::value::{field, string, text};
use crate::providers::contract::{
    DiagnosticSink, Provider, RawExport, RecoverableDiagnostic, Window,
};
use crate::providers::files::{
    self as file_sessions, SourceFiles, SourceRoots,
};
use crate::providers::title::normalize_title;
use crate::session::timestamp::Timestamp;
use crate::session::usage::SessionUsage;
use crate::session::{
    Session, SessionData, Stats, epoch_seconds, parse_timestamp,
};
use md5::{Digest, Md5};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::{Path, PathBuf};

pub struct Kimi {
    roots: SourceRoots,
    settings: Option<Settings>,
}

#[derive(Default)]
struct Settings {
    work_dirs: HashMap<String, String>,
    model: String,
}

impl Settings {
    fn load(data: &Path) -> Self {
        let mut settings = Self::default();
        if let Some(raw) = std::fs::read(data.join("kimi.json"))
            .ok()
            .and_then(|bytes| crate::compat::json::from_slice_opt(&bytes))
            && let Some(directories) = raw["work_dirs"].as_array()
        {
            for entry in directories {
                if let Some(path) = entry["path"].as_str() {
                    settings.work_dirs.insert(
                        format!(
                            "{:032x}",
                            u128::from_be_bytes(
                                Md5::digest(path.as_bytes()).into()
                            )
                        ),
                        path.into(),
                    );
                }
            }
        }
        if let Some(model) = std::fs::read_to_string(data.join("config.toml"))
            .ok()
            .and_then(|config| configured_model(&config))
        {
            settings.model = model;
        }
        settings
    }
}

fn configured_model(config: &str) -> Option<String> {
    let config = config.parse::<toml_edit::DocumentMut>().ok()?;
    let key = config.get("default_model")?.as_str()?;
    let model = config
        .get("models")
        .and_then(|models| models.get(key))
        .and_then(|table| table.get("model"))
        .and_then(toml_edit::Item::as_str);
    Some(model.unwrap_or(key).to_owned())
}

pub(super) fn timestamp(value: &Value) -> Option<Timestamp> {
    let milliseconds = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => {
            let text = text.trim().replacen(' ', "T", 1);
            match text.parse::<f64>() {
                Ok(number) => number,
                Err(_) => return parse_timestamp(&text),
            }
        }
        _ => return None,
    };
    epoch_seconds(milliseconds / 1000.0)
}

fn modified_meta(meta: &std::fs::Metadata) -> Option<Timestamp> {
    Timestamp::try_from(meta.modified().ok()?).ok()
}

fn should_prune_session(
    path: &Path,
    metadata: &std::fs::Metadata,
    since: Timestamp,
) -> bool {
    let Some(mut latest) = modified_meta(metadata) else {
        return false;
    };
    let Some(dir) = path.parent() else {
        return latest < since;
    };
    for name in ["context.jsonl", "wire.jsonl"] {
        match dir.join(name).metadata() {
            Ok(meta) => {
                let Some(ts) = modified_meta(&meta) else {
                    return false;
                };
                latest = latest.max(ts);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    latest < since
}

pub(super) fn title(text: &str) -> Option<String> {
    crate::providers::text::clean(text)
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(normalize_title)
}

pub(super) fn user_title(text: &str) -> Option<String> {
    crate::providers::text::clean_user(text)
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(normalize_title)
}

fn first_user_title_in(path: &Path, is_wire: bool) -> Option<String> {
    let file = crate::storage::source_io::open(path).ok()?;
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            break;
        }
        let Some(record) = crate::compat::json::from_slice_opt(&line) else {
            continue;
        };
        let content = if is_wire {
            let message = &record["message"];
            if message["type"] != "TurnBegin" {
                continue;
            }
            &message["payload"]["user_input"]
        } else if record["role"] == "user" {
            &record["content"]
        } else {
            continue;
        };
        if let Some(title) = user_title(&transcript::content_text(content)) {
            return Some(title);
        }
    }
    None
}

fn has_nonempty_tool_output(content: &Value) -> bool {
    match content {
        Value::Array(items) => items.iter().any(|item| {
            if item["type"] == "text" {
                !field(item, "text").trim().is_empty()
            } else {
                item.as_str().is_some_and(|s| !s.trim().is_empty())
            }
        }),
        Value::Null => false,
        _ => !string(content).trim().is_empty(),
    }
}

/// Counts visible messages in `context.jsonl` (matching `transcript::read`)
/// and optionally extracts the first user title in a single streaming pass.
fn scan_context_meta(
    context: &Path,
    need_title: bool,
) -> Option<(usize, Option<String>)> {
    let file = crate::storage::source_io::open(context).ok()?;
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    let mut count = 0usize;
    let mut found_title = None;
    let mut pending: HashSet<String> = HashSet::new();
    let mut ignored: HashSet<String> = HashSet::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Some(record) = crate::compat::json::from_slice_opt(&line) else {
            continue;
        };
        if !record.is_object() {
            continue;
        }
        match text(&record["role"]) {
            "user" => {
                let body = transcript::content_text(&record["content"]);
                if need_title && found_title.is_none() {
                    found_title = user_title(&body);
                }
                if !body.trim().is_empty() {
                    count += 1;
                }
            }
            "assistant" => {
                let mut has_part = false;
                if let Some(content) = record["content"].as_array() {
                    for item in content {
                        let reasoning = item["type"] == "think";
                        if !reasoning && item["type"] != "text" {
                            continue;
                        }
                        let body = field(
                            item,
                            if reasoning { "think" } else { "text" },
                        );
                        if !body.trim().is_empty() {
                            has_part = true;
                            break;
                        }
                    }
                } else if let Some(body) = record["content"].as_str()
                    && !body.trim().is_empty()
                {
                    has_part = true;
                }
                if let Some(calls) = record["tool_calls"].as_array() {
                    for call in calls {
                        let function = &call["function"];
                        let name = field(function, "name");
                        let name = name.trim();
                        let call_id = field(call, "id");
                        let call_id = call_id.trim();
                        if name.is_empty() || call_id.is_empty() {
                            continue;
                        }
                        if name == "SetTodoList" {
                            ignored.insert(call_id.to_owned());
                            continue;
                        }
                        pending.insert(call_id.to_owned());
                        has_part = true;
                    }
                }
                if has_part {
                    count += 1;
                }
            }
            "tool" => {
                let call_id = field(&record, "tool_call_id");
                let call_id = call_id.trim();
                if ignored.contains(call_id) {
                    continue;
                }
                let matched = !call_id.is_empty() && pending.contains(call_id);
                if !matched && has_nonempty_tool_output(&record["content"]) {
                    count += 1;
                }
            }
            _ => {}
        }
    }
    Some((count, found_title))
}

struct ScannedSession {
    id: String,
    title: String,
    created_at: Timestamp,
    updated_at: Timestamp,
    directory: PathBuf,
    hash: String,
    context_file: Option<PathBuf>,
    wire_file: Option<PathBuf>,
    message_count: Option<usize>,
}

fn subagent_wires(session: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(session.join("subagents")) else {
        return Vec::new();
    };
    let mut wires: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path().join("wire.jsonl"))
        .filter(|path| path.is_file())
        .collect();
    wires.sort();
    wires
}

fn scan_wire_usage(
    path: &Path,
    stats: &mut Stats,
    diagnostics: &mut DiagnosticSink<'_>,
) -> crate::Result<()> {
    let mut reader = std::io::BufReader::with_capacity(
        64 * 1024,
        crate::storage::source_io::open(path)?,
    );
    let mut line = Vec::new();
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
        if !crate::compat::json::contains_bytes(trimmed, b"StatusUpdate")
            || !crate::compat::json::contains_bytes(trimmed, b"token_usage")
        {
            continue;
        }
        if let Some(record) = crate::compat::json::from_slice_opt(trimmed)
            .filter(Value::is_object)
        {
            if let Some(usage) = crate::providers::kimi::wire::usage(&record) {
                stats.add_tokens(&usage.input.into(), &usage.output.into())?;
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
    Ok(())
}

fn scan_context_total_tokens(
    path: &Path,
    diagnostics: &mut DiagnosticSink<'_>,
) -> crate::Result<Option<serde_json::Number>> {
    let mut reader = std::io::BufReader::with_capacity(
        64 * 1024,
        crate::storage::source_io::open(path)?,
    );
    let mut line = Vec::new();
    let mut total_tokens = None;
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
        if !crate::compat::json::contains_bytes(trimmed, b"_usage") {
            continue;
        }
        if let Some(record) = crate::compat::json::from_slice_opt(trimmed)
            .filter(Value::is_object)
        {
            if record["role"] == "_usage" && record["token_count"].is_number() {
                total_tokens = Some(crate::compat::value::integer_number(
                    &record["token_count"],
                ));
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
    Ok(total_tokens)
}

fn scan_wire_only_usage(
    path: &Path,
    stats: &mut Stats,
    diagnostics: &mut DiagnosticSink<'_>,
) -> crate::Result<()> {
    let mut reader = std::io::BufReader::with_capacity(
        64 * 1024,
        crate::storage::source_io::open(path)?,
    );
    let mut line = Vec::new();
    let mut has_assistant = false;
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
        let maybe_usage =
            (crate::compat::json::contains_bytes(trimmed, b"StatusUpdate")
                && crate::compat::json::contains_bytes(
                    trimmed,
                    b"token_usage",
                ))
                || crate::compat::json::contains_bytes(trimmed, b"_usage");
        let maybe_assistant = !has_assistant
            && (crate::compat::json::contains_bytes(trimmed, b"ContentPart")
                || (crate::compat::json::contains_bytes(trimmed, b"ToolCall")
                    && !crate::compat::json::contains_bytes(
                        trimmed,
                        b"ToolCallPart",
                    )));
        if !maybe_usage && !maybe_assistant {
            continue;
        }
        let Some(record) = crate::compat::json::from_slice_opt(trimmed)
            .filter(Value::is_object)
        else {
            if terminated {
                count += 1;
                if skipped.len() < 5 {
                    skipped.push(number);
                }
            }
            continue;
        };
        if record["role"] == "_usage" && record["token_count"].is_number() {
            stats.total_tokens = Some(crate::compat::value::integer_number(
                &record["token_count"],
            ));
        }
        if let Some(usage) = crate::providers::kimi::wire::usage(&record) {
            stats.add_tokens(&usage.input.into(), &usage.output.into())?;
            if has_assistant && (usage.input != 0 || usage.output != 0) {
                stats.total_cache_read_tokens =
                    stats.total_cache_read_tokens.saturating_add(
                        u64::try_from(usage.cache_read).unwrap_or(0),
                    );
                stats.total_cache_write_tokens =
                    stats.total_cache_write_tokens.saturating_add(
                        u64::try_from(usage.cache_write).unwrap_or(0),
                    );
            }
        }
        if !has_assistant {
            let message = &record["message"];
            let payload = &message["payload"];
            if payload.is_object() {
                match text(&message["type"]) {
                    "ContentPart" => {
                        let reasoning = payload["type"] == "think";
                        if reasoning || payload["type"] == "text" {
                            let body = field(
                                payload,
                                if reasoning { "think" } else { "text" },
                            );
                            if !body.trim().is_empty() {
                                has_assistant = true;
                            }
                        }
                    }
                    "ToolCall" => {
                        let function = &payload["function"];
                        let name = field(function, "name");
                        let name = name.trim();
                        let call_id = field(payload, "id");
                        let call_id = call_id.trim();
                        if function.is_object()
                            && !name.is_empty()
                            && !call_id.is_empty()
                            && name != "SetTodoList"
                        {
                            has_assistant = true;
                        }
                    }
                    _ => {}
                }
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
    Ok(())
}

impl Kimi {
    pub fn open() -> Self {
        Self {
            roots: SourceRoots::new(
                || file_sessions::environment_root("KIMI_SHARE_DIR", ".kimi"),
                "sessions",
                "data/kimi",
                "KIMI_SHARE_DIR/sessions",
            ),
            settings: None,
        }
    }

    fn files(&mut self) -> crate::Result<SourceFiles> {
        self.roots.files(Some(3), |path, base| {
            let session = path.parent().unwrap_or(path);
            path.strip_prefix(base)
                .is_ok_and(|path| path.components().count() == 3)
                && path.file_name().is_some_and(|name| {
                    name == "state.json"
                        || (name == "metadata.json"
                            && !session.join("state.json").is_file())
                })
        })
    }

    fn settings(&mut self) -> &Settings {
        self.settings.get_or_insert_with(|| {
            self.roots
                .base
                .as_deref()
                .map_or_else(Settings::default, |base| {
                    Settings::load(base.parent().unwrap_or(base))
                })
        })
    }

    fn scan(
        path: &Path,
        cutoff: Option<Timestamp>,
    ) -> crate::Result<Option<ScannedSession>> {
        let metadata = crate::compat::json::from_slice(
            &crate::storage::source_io::read(path)?,
        )?;
        if !metadata.is_object() {
            return Err("session metadata must be a JSON object".into());
        }
        let directory = path.parent().ok_or("Kimi session has no directory")?;
        let created_at = if let Some(created_at) =
            timestamp(&metadata["createdAt"])
                .or_else(|| timestamp(&metadata["created_at"]))
        {
            created_at
        } else {
            let source = directory.metadata()?;
            Timestamp::try_from(
                source.created().or_else(|_| source.modified())?,
            )?
        };
        if cutoff.is_some_and(|cutoff| created_at < cutoff) {
            return Ok(None);
        }
        let context = directory.join("context.jsonl");
        let wire = directory.join("wire.jsonl");
        let context_meta = context.metadata().ok();
        let wire_meta = wire.metadata().ok();
        if context_meta.is_none() && wire_meta.is_none() {
            return Ok(None);
        }
        let id = match text(&metadata["session_id"]).trim() {
            "" => directory
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .trim()
                .to_owned(),
            id => id.to_owned(),
        };
        if id.is_empty() {
            return Ok(None);
        }
        let updated_at = [
            metadata["wire_mtime"].as_f64().and_then(epoch_seconds),
            context_meta.as_ref().and_then(modified_meta),
            wire_meta.as_ref().and_then(modified_meta),
        ]
        .into_iter()
        .flatten()
        .fold(created_at, Timestamp::max);
        let explicit = if path.ends_with("state.json") {
            "custom_title"
        } else {
            "title"
        };
        let mut session_title = title(text(&metadata[explicit]));
        let message_count = if let Some(meta) = &context_meta
            && meta.len() <= crate::providers::jsonl::FULL_SCAN_LIMIT
        {
            let need_title = session_title.is_none();
            if let Some((count, ctx_title)) =
                scan_context_meta(&context, need_title)
            {
                if session_title.is_none() {
                    session_title = ctx_title;
                }
                Some(count)
            } else {
                None
            }
        } else {
            if session_title.is_none() && context_meta.is_some() {
                session_title = first_user_title_in(&context, false);
            }
            None
        };
        if session_title.is_none() && wire_meta.is_some() {
            session_title = first_user_title_in(&wire, true);
        }
        let hash = directory
            .parent()
            .and_then(Path::file_name)
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        Ok(Some(ScannedSession {
            id,
            title: session_title.unwrap_or_else(|| "Untitled Session".into()),
            created_at,
            updated_at,
            directory: directory.to_owned(),
            hash,
            context_file: context_meta.map(|_| context),
            wire_file: wire_meta.map(|_| wire),
            message_count,
        }))
    }

    fn finish(&mut self, scanned: ScannedSession) -> Session {
        let settings = self.settings();
        let cwd = settings.work_dirs.get(&scanned.hash).cloned();
        let model = settings.model.clone();
        Session {
            id: scanned.id,
            title: scanned.title,
            created_at: scanned.created_at,
            updated_at: scanned.updated_at,
            subtargets: Vec::new(),
            source_metadata: serde_json::json!({
                "context_file": scanned.context_file,
                "wire_file": scanned.wire_file,
            }),
            source_path: scanned.directory,
            directory: cwd.unwrap_or_default(),
            version: Value::Null,
            model,
            project: None,
            message_count: scanned.message_count,
        }
    }
}

impl Provider for Kimi {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Discovery> {
        self.settings = None;
        let cutoff =
            window.created_days().map(Timestamp::days_ago).transpose()?;
        file_sessions::discover_with_prune(
            "kimi",
            self.files()?,
            window,
            should_prune_session,
            |path| Self::scan(path, cutoff),
            |_, scanned, _| Ok(scanned.map(|s| self.finish(s))),
        )
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Lookup> {
        self.settings = None;
        self.roots.select()?;
        if file_sessions::is_safe_path_segment(id)
            && let Some(base) = self.roots.base.clone()
            && let Ok(entries) = std::fs::read_dir(&base)
        {
            let mut direct = SourceFiles::default();
            for entry in entries.flatten() {
                let session_dir = entry.path().join(id);
                let state = session_dir.join("state.json");
                if state.is_file() {
                    direct.paths.push(state);
                } else {
                    let meta = session_dir.join("metadata.json");
                    if meta.is_file() {
                        direct.paths.push(meta);
                    }
                }
            }
            if !direct.paths.is_empty() {
                let found = file_sessions::find_cached(
                    "kimi",
                    Some(&base),
                    direct,
                    id,
                    |_| true,
                    |path| Self::scan(path, None),
                    |_, scanned| Ok(scanned.map(|s| self.finish(s))),
                )?;
                if found.session.is_some() {
                    return Ok(found);
                }
            }
        }
        let files = self.files()?;
        file_sessions::find_cached(
            "kimi",
            self.roots.base.clone().as_deref(),
            files,
            id,
            |path| {
                path.parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == id)
            },
            |path| Self::scan(path, None),
            |_, scanned| Ok(scanned.map(|s| self.finish(s))),
        )
    }

    fn read(
        &self,
        session: &Session,
        _zh: bool,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        let context = session.source_path.join("context.jsonl");
        let wire = session.source_path.join("wire.jsonl");
        let mut stats = Stats {
            total_tokens: Some(0.into()),
            ..Stats::default()
        };
        let mut messages = if context.exists() {
            let ctx = crate::providers::kimi::transcript::read(
                &context,
                diagnostics,
            )?;
            if let Some(total) = ctx.total_tokens {
                stats.total_tokens = Some(total);
            }
            if wire.exists() {
                scan_wire_usage(&wire, &mut stats, diagnostics)?;
            }
            ctx.messages
        } else {
            if !wire.exists() {
                return Err(crate::providers::error::ProviderError::missing(
                    ["wire.jsonl is missing for this Kimi session"; 2],
                    &wire,
                    Vec::new(),
                    vec![
                        crate::storage::source_io::path_text(&context),
                        crate::storage::source_io::path_text(&wire),
                    ],
                    vec![
                        [
                            "Confirm `wire.jsonl` in the session directory \
                             has not been cleaned up.",
                            "确认会话目录中的 `wire.jsonl` 未被清理。",
                        ],
                        [
                            "If only `context.jsonl` exists, use the context \
                             export path.",
                            "如果只有 `context.jsonl`，请改走 context 导出路径。",
                        ],
                    ],
                )
                .into());
            }
            let wire_data = crate::providers::kimi::wire::read(
                &wire,
                (!session.model.is_empty()).then_some(session.model.as_str()),
                diagnostics,
            )?;
            stats.total_input_tokens = wire_data.total_input_tokens;
            stats.total_output_tokens = wire_data.total_output_tokens;
            if let Some(total) = wire_data.total_tokens {
                stats.total_tokens = Some(total);
            }
            wire_data.messages
        };
        crate::providers::text::clean_messages(&mut messages);
        stats.message_count = messages.len();
        for path in subagent_wires(&session.source_path) {
            scan_wire_usage(&path, &mut stats, diagnostics)?;
        }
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
        let read_one = |session: &Session,
                        diags: &mut DiagnosticSink<'_>|
         -> crate::Result<SessionUsage> {
            let context = session.source_path.join("context.jsonl");
            let wire = session.source_path.join("wire.jsonl");
            let mut stats = Stats {
                message_count: session.message_count.unwrap_or(0),
                total_tokens: Some(0.into()),
                ..Stats::default()
            };
            if context.exists() {
                if let Some(total) = scan_context_total_tokens(&context, diags)?
                {
                    stats.total_tokens = Some(total);
                }
                if wire.exists() {
                    scan_wire_usage(&wire, &mut stats, diags)?;
                }
            } else if wire.exists() {
                scan_wire_only_usage(&wire, &mut stats, diags)?;
            } else {
                return Err(crate::providers::error::ProviderError::missing(
                        ["wire.jsonl is missing for this Kimi session"; 2],
                        &wire,
                        Vec::new(),
                        vec![
                            crate::storage::source_io::path_text(&context),
                            crate::storage::source_io::path_text(&wire),
                        ],
                        vec![
                            [
                                "Confirm `wire.jsonl` in the session directory \
                                 has not been cleaned up.",
                                "确认会话目录中的 `wire.jsonl` 未被清理。",
                            ],
                            [
                                "If only `context.jsonl` exists, use the context \
                                 export path.",
                                "如果只有 `context.jsonl`，请改走 context 导出路径。",
                            ],
                        ],
                    )
                    .into());
            }
            for path in subagent_wires(&session.source_path) {
                scan_wire_usage(&path, &mut stats, diags)?;
            }
            Ok(SessionUsage::from_session_data(
                &session.payload(Vec::new(), stats),
                &session.model,
            ))
        };
        let mut results = Vec::with_capacity(sessions.len());
        let outcome = crate::parallel::ordered(
            sessions,
            |&session| {
                let mut diags = Vec::new();
                let res = read_one(session, &mut |diag| {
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
        self.roots.search_roots()
    }

    fn change_sources(&self, session: &Session) -> Vec<PathBuf> {
        ["context.jsonl", "wire.jsonl"]
            .into_iter()
            .map(|name| session.source_path.join(name))
            .filter(|path| path.exists())
            .collect()
    }

    fn source_root(&self) -> &Path {
        self.roots.owned()
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        self.roots.select()
    }

    fn raw_export(&self, session: &Session) -> crate::Result<RawExport> {
        let roots = ["context.jsonl", "wire.jsonl"]
            .map(|name| {
                crate::storage::source_io::path_text(
                    &session.source_path.join(name),
                )
            })
            .to_vec();
        let source = ["context_file", "wire_file"]
            .into_iter()
            .find_map(|key| {
                session.source_metadata[key]
                    .as_str()
                    .filter(|path| !path.is_empty())
            })
            .map(PathBuf::from);
        let Some(source) = source else {
            return Err(crate::providers::error::ProviderError::missing(
                ["no raw session file is available for this Kimi session"; 2],
                &session.source_path,
                Vec::new(),
                roots,
                vec![
                    [
                        "Confirm the session directory holds at least \
                         `context.jsonl` or `wire.jsonl`.",
                        "确认该会话目录下至少存在 `context.jsonl` 或 \
                         `wire.jsonl`。",
                    ],
                    [
                        "For a readable export, use `--format json` or \
                         `--format markdown`.",
                        "若只需要可读导出，改用 `--format json` 或 \
                         `--format markdown`。",
                    ],
                ],
            )
            .into());
        };
        if !source.exists() {
            return Err(crate::providers::error::ProviderError::missing(
                ["raw session file is missing"; 2],
                &source,
                Vec::new(),
                roots,
                vec![
                    [
                        "Confirm the original Kimi session file has not been moved or cleaned up.",
                        "确认原始 Kimi 会话文件没有被移动或清理。",
                    ],
                    [
                        "Re-run `agent-dump --list` to check whether the session is still visible.",
                        "重新运行 `agent-dump --list` 检查该会话是否仍可见。",
                    ],
                ],
            )
            .into());
        }
        Ok(RawExport::File(source))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, SystemTime};

    fn set_mtime_days_ago(path: &Path, days: u64) {
        let old = SystemTime::now() - Duration::from_secs(days * 86_400);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    #[test]
    fn updated_window_prunes_stale_sessions_and_keeps_active_context_or_wire() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions/proj");

        let write_sess = |id: &str, state_days: u64, ctx_days: u64| {
            let sdir = sessions.join(id);
            std::fs::create_dir_all(&sdir).unwrap();
            let state = sdir.join("state.json");
            std::fs::write(
                &state,
                json!({
                    "session_id": id,
                    "createdAt": 1_700_000_000_000_i64
                })
                .to_string(),
            )
            .unwrap();
            let ctx = sdir.join("context.jsonl");
            std::fs::write(
                &ctx,
                format!(
                    "{}\n{}\n",
                    json!({"role": "user", "content": format!("Hello {id}")}),
                    json!({
                        "role": "assistant",
                        "content": [{"type": "text", "text": "Hi"}],
                        "tool_calls": [
                            {"id": "t1", "function": {"name": "Shell", "arguments": "{}"}},
                            {"id": "t2", "function": {"name": "SetTodoList", "arguments": "{}"}}
                        ]
                    }),
                ),
            )
            .unwrap();
            if state_days > 0 {
                set_mtime_days_ago(&state, state_days);
            }
            if ctx_days > 0 {
                set_mtime_days_ago(&ctx, ctx_days);
            }
            ctx
        };

        let _stale = write_sess("stale", 30, 30);
        let active_ctx = write_sess("active", 30, 0);

        // Verify scan_context_meta matches transcript::read message count.
        let full =
            crate::providers::kimi::transcript::read(&active_ctx, &mut |_| {
                Ok(())
            })
            .unwrap();
        let (count, found_title) =
            scan_context_meta(&active_ctx, true).unwrap();
        assert_eq!(count, full.messages.len());
        assert_eq!(found_title.as_deref(), Some("Hello active"));

        let mut provider = Kimi {
            roots: SourceRoots::fixed(
                dir.path().to_owned(),
                "sessions",
                dir.path().join("fallback"),
                "KIMI_SHARE_DIR/sessions",
            ),
            settings: None,
        };
        let recent = provider
            .discover(Window::Updated(7), &mut |_| Ok(()))
            .unwrap();
        let ids: Vec<&str> =
            recent.sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["active"]);
    }

    #[test]
    fn wire_tool_call_parts_stream_without_quadratic_reparsing() {
        let dir = tempfile::tempdir().unwrap();
        let wire_path = dir.path().join("wire.jsonl");
        let mut lines = Vec::new();
        lines.push(
            json!({
                "timestamp": 1_768_478_400.0,
                "message": {
                    "type": "TurnBegin",
                    "payload": {"user_input": [{"text": "Write file"}]}
                }
            })
            .to_string(),
        );
        lines.push(
            json!({
                "timestamp": 1_768_478_401.0,
                "message": {
                    "type": "ToolCall",
                    "payload": {
                        "id": "call-big",
                        "function": {"name": "WriteFile", "arguments": r#"{"path":"a.txt","content":""#}
                    }
                }
            })
            .to_string(),
        );
        for i in 0..2_000usize {
            let chunk = if i % 50 == 0 {
                r#"line \"}\" with braces\n"#
            } else {
                "abcdefghij"
            };
            lines.push(
                json!({
                    "timestamp": 1_768_478_401.0,
                    "message": {
                        "type": "ToolCallPart",
                        "payload": {"arguments_part": chunk}
                    }
                })
                .to_string(),
            );
        }
        lines.push(
            json!({
                "timestamp": 1_768_478_401.0,
                "message": {
                    "type": "ToolCallPart",
                    "payload": {"arguments_part": r#""}"#}
                }
            })
            .to_string(),
        );
        // Trailing invalid fragment after completed JSON keeps parsed object.
        lines.push(
            json!({
                "timestamp": 1_768_478_401.0,
                "message": {
                    "type": "ToolCallPart",
                    "payload": {"arguments_part": " trailing"}
                }
            })
            .to_string(),
        );
        // Primitive JSON split across ToolCallPart chunks flushes on segment end.
        lines.push(
            json!({
                "timestamp": 1_768_478_402.0,
                "message": {
                    "type": "ToolCall",
                    "payload": {
                        "id": "call-prim",
                        "function": {"name": "Shell", "arguments": ""}
                    }
                }
            })
            .to_string(),
        );
        for chunk in ["tr", "ue"] {
            lines.push(
                json!({
                    "timestamp": 1_768_478_402.0,
                    "message": {
                        "type": "ToolCallPart",
                        "payload": {"arguments_part": chunk}
                    }
                })
                .to_string(),
            );
        }
        lines.push(
            json!({
                "timestamp": 1_768_478_403.0,
                "message": {
                    "type": "StatusUpdate",
                    "payload": {
                        "token_usage": {
                            "input_other": 10,
                            "output": 5,
                            "input_cache_read": 3,
                            "input_cache_creation": 2
                        }
                    }
                }
            })
            .to_string(),
        );
        std::fs::write(&wire_path, format!("{}\n", lines.join("\n"))).unwrap();

        let data =
            wire::read(&wire_path, Some("kimi-k2"), &mut |_| Ok(())).unwrap();
        assert_eq!(data.total_input_tokens, 15.into());
        assert_eq!(data.total_output_tokens, 5.into());
        assert_eq!(data.messages.len(), 2);
        let crate::session::Part::Tool(big) = &data.messages[1].parts[0] else {
            panic!("expected tool part");
        };
        assert_eq!(big.state["arguments"]["path"], "a.txt");
        assert!(
            big.state["arguments"]["content"]
                .as_str()
                .unwrap()
                .contains(r#"line "}" with braces"#)
        );
        let crate::session::Part::Tool(prim) = &data.messages[1].parts[1]
        else {
            panic!("expected second tool part");
        };
        assert_eq!(prim.state["arguments"], json!(true));
    }

    #[test]
    fn read_usages_bulk_matches_full_read_for_context_and_wire_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("sessions/proj");

        let ctx_dir = proj.join("s-ctx");
        std::fs::create_dir_all(&ctx_dir).unwrap();
        std::fs::write(
            ctx_dir.join("state.json"),
            json!({"session_id": "s-ctx", "createdAt": 1_768_478_400_000_i64})
                .to_string(),
        )
        .unwrap();
        std::fs::write(
            ctx_dir.join("context.jsonl"),
            format!(
                "{}\n{}\n{}\n",
                json!({"role": "user", "content": "Hello"}),
                json!({"role": "assistant", "content": "World"}),
                json!({"role": "_usage", "token_count": 999}),
            ),
        )
        .unwrap();
        std::fs::write(
            ctx_dir.join("wire.jsonl"),
            format!(
                "{}\n",
                json!({
                    "timestamp": 1_768_478_400.0,
                    "message": {
                        "type": "StatusUpdate",
                        "payload": {
                            "token_usage": {
                                "input_other": 100,
                                "output": 25,
                                "input_cache_read": 50,
                                "input_cache_creation": 10
                            }
                        }
                    }
                })
            ),
        )
        .unwrap();

        let wire_dir = proj.join("s-wire");
        std::fs::create_dir_all(wire_dir.join("subagents/sub1")).unwrap();
        std::fs::write(
            wire_dir.join("metadata.json"),
            json!({"session_id": "s-wire", "createdAt": 1_768_478_400_000_i64})
                .to_string(),
        )
        .unwrap();
        std::fs::write(
            wire_dir.join("wire.jsonl"),
            format!(
                "{}\n{}\n{}\n",
                json!({"timestamp": 1_768_478_400.0, "message": {"type": "TurnBegin", "payload": {"user_input": [{"text": "Start"}]}}}),
                json!({"timestamp": 1_768_478_401.0, "message": {"type": "ContentPart", "payload": {"type": "text", "text": "Reply"}}}),
                json!({"timestamp": 1_768_478_402.0, "message": {"type": "StatusUpdate", "payload": {"token_usage": {"input_other": 20, "output": 8, "input_cache_read": 5, "input_cache_creation": 2}}}}),
            ),
        )
        .unwrap();
        std::fs::write(
            wire_dir.join("subagents/sub1/wire.jsonl"),
            format!(
                "{}\n",
                json!({"timestamp": 1_768_478_403.0, "message": {"type": "StatusUpdate", "payload": {"token_usage": {"input_other": 30, "output": 6, "input_cache_read": 10}}}})
            ),
        )
        .unwrap();

        let mut provider = Kimi {
            roots: SourceRoots::fixed(
                dir.path().to_owned(),
                "sessions",
                dir.path().join("fallback"),
                "KIMI_SHARE_DIR/sessions",
            ),
            settings: None,
        };
        let sessions = provider
            .discover(Window::All, &mut |_| Ok(()))
            .unwrap()
            .sessions;
        assert_eq!(sessions.len(), 2);
        let refs: Vec<&Session> = sessions.iter().collect();
        let bulk = provider
            .read_usages_bulk(&refs, false, &mut |_| Ok(()))
            .unwrap();
        for (session, bulk_res) in sessions.iter().zip(bulk) {
            let full = provider.read(session, false, &mut |_| Ok(())).unwrap();
            let expected =
                SessionUsage::from_session_data(&full, &session.model);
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
                actual.totals.cache_write_tokens,
                expected.totals.cache_write_tokens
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
