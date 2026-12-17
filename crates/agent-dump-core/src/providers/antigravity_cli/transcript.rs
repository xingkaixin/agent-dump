use super::WorkspaceHits;
use super::proto::{self, Message as _};
use crate::providers::sqlite::connection::has_column;
use crate::session::{Message, Part, TextPart};
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct Transcript {
    pub messages: Vec<Message>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub unsupported: usize,
    pub input: u64,
    pub output: u64,
    pub total: Option<u64>,
    pub hits: WorkspaceHits,
}

#[derive(Clone, Copy, Default)]
struct Tokens {
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_create: u64,
}

impl Tokens {
    fn new(usage: &proto::Usage) -> Option<Self> {
        let tokens = Self {
            input: usage
                .input
                .saturating_add(usage.cache_read)
                .saturating_add(usage.cache_create),
            output: usage
                .visible_output
                .max(usage.total_output.saturating_sub(usage.reasoning)),
            reasoning: usage.reasoning,
            cache_read: usage.cache_read,
            cache_create: usage.cache_create,
        };
        (tokens.input > 0 || tokens.output > 0 || tokens.reasoning > 0)
            .then_some(tokens)
    }

    const fn add(&mut self, other: Self) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_create =
            self.cache_create.saturating_add(other.cache_create);
    }
}

struct Usage {
    index: i64,
    time: Option<i64>,
    model: Option<String>,
    tokens: Tokens,
}

fn unsupported(error: &rusqlite::Error) -> crate::Error {
    format!("unsupported Antigravity CLI database: {error}").into()
}

fn models(connection: &Connection) -> crate::Result<HashMap<u64, String>> {
    let mut statement = connection
        .prepare("SELECT data FROM gen_metadata WHERE data IS NOT NULL")
        .map_err(|error| unsupported(&error))?;
    let mut rows = statement.query([])?;
    let mut models = HashMap::new();
    while let Some(row) = rows.next()? {
        let chat = proto::Generation::decode(&row.get::<_, Vec<u8>>(0)?)
            .map_err(|error| {
                format!("invalid Antigravity CLI generation metadata: {error}")
            })?
            .chat
            .unwrap_or_default();
        if let (Some(id), Some(model)) =
            (chat.model_id, chat.model.filter(|model| !model.is_empty()))
        {
            models.insert(id, model);
        }
    }
    Ok(models)
}

fn native_time(time: Option<proto::Time>) -> Option<i64> {
    let time = time.filter(|time| time.seconds > 0)?;
    time.seconds
        .checked_mul(1000)?
        .checked_add(time.nanos / 1_000_000)
}

struct ToolEvidence {
    kind: i64,
    status: i64,
    time: i64,
    input: Option<Value>,
    output: Option<String>,
    error: Option<String>,
}

fn tool(name: &str, call_id: &str, evidence: ToolEvidence) -> Part {
    let mut state = Map::from_iter([
        (
            "status".into(),
            Value::String(
                if evidence.error.is_some() {
                    "error"
                } else {
                    "unknown"
                }
                .into(),
            ),
        ),
        ("input".into(), evidence.input.unwrap_or(Value::Null)),
        (
            "output".into(),
            evidence.output.map_or(Value::Null, Value::String),
        ),
        (
            "metadata".into(),
            json!({
                "antigravity_step_type": evidence.kind,
                "antigravity_status": evidence.status,
            }),
        ),
    ]);
    if let Some(error) = evidence.error {
        state.insert("error".into(), Value::String(error));
    }
    Part::tool(name, call_id, Value::Object(state), evidence.time)
}

fn tool_output(step: &proto::Step, kind: i64) -> Option<String> {
    match kind {
        132 => step.tool.as_ref()?.result.as_ref()?.text.clone(),
        8 => step.view_file.as_ref()?.content.clone(),
        21 => step.run_command.as_ref()?.output.as_ref()?.text.clone(),
        38 => step.mcp.as_ref()?.result.clone(),
        _ => None,
    }
    .filter(|text| !text.is_empty())
}

fn tool_error(error: proto::ErrorDetails) -> Option<String> {
    let mut parts = Vec::new();
    for text in [error.message, error.details].into_iter().flatten() {
        if !text.trim().is_empty() && !parts.contains(&text) {
            parts.push(text);
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn swarm_child_id(
    tool: &str,
    input: Option<&Value>,
    output: Option<&str>,
) -> Option<String> {
    if tool != "swarm" || input?.get("action")?.as_str()? != "add" {
        return None;
    }
    let output = output?;
    let body = if output.starts_with("Created At: ") {
        let (_, rest) = output.split_once('\n')?;
        rest.strip_prefix("Completed At: ")?.split_once('\n')?.1
    } else {
        output
    };
    let result: Value = serde_json::from_str(body).ok()?;
    if result.get("status")?.as_str()? != "added" {
        return None;
    }
    result
        .get("conversation_id")?
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned)
}

fn user_prompt_text(user: proto::UserPrompt) -> Option<String> {
    user.text.filter(|text| !text.is_empty()).or_else(|| {
        let joined: String = user
            .items
            .into_iter()
            .filter_map(|item| item.text)
            .collect();
        (!joined.is_empty()).then_some(joined)
    })
}

fn has_tool_call(call: Option<&proto::ToolCall>) -> bool {
    call.is_some_and(|call| {
        call.name.as_deref().is_some_and(|name| !name.is_empty())
            || call
                .secondary_name
                .as_deref()
                .is_some_and(|name| !name.is_empty())
    })
}

fn planner_parts(
    response: Option<proto::PlannerResponse>,
    time: i64,
) -> Vec<Part> {
    let Some(response) = response else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    if let Some(text) =
        response.reasoning.filter(|text| !text.trim().is_empty())
    {
        parts.push(Part::Reasoning(TextPart {
            text,
            time_created: time,
        }));
    }
    if let Some(text) = response.text.filter(|text| !text.trim().is_empty()) {
        parts.push(Part::text(text, time));
    }
    parts
}

fn error_notice_text(notice: proto::ErrorNotice) -> Option<String> {
    let error = notice.error?;
    error
        .message
        .filter(|text| !text.trim().is_empty())
        .or_else(|| error.summary.filter(|text| !text.trim().is_empty()))
}

fn notification_text(notification: proto::Notification) -> Option<String> {
    notification
        .detail
        .and_then(|detail| detail.content)
        .filter(|text| !text.trim().is_empty())
        .or_else(|| notification.text.filter(|text| !text.trim().is_empty()))
}

impl Transcript {
    fn push(
        &mut self,
        mut message: Message,
        inferred: bool,
        pending: &mut Vec<Usage>,
    ) {
        message.inferred_time = inferred;
        if message.role == "assistant" {
            message.agent = Some("antigravity-cli".into());
            self.attach(&mut message, pending);
        }
        self.messages.push(message);
    }

    fn attach(&mut self, message: &mut Message, pending: &mut Vec<Usage>) {
        if pending.is_empty() {
            return;
        }
        let mut tokens = Tokens::default();
        for usage in pending.drain(..) {
            tokens.add(usage.tokens);
            if let Some(model) = usage.model {
                message.model = Some(model.clone().into());
                self.model = Some(model);
            }
        }
        self.input = self.input.saturating_add(tokens.input);
        // Session output includes reasoning so totals reconcile as input + output.
        let output = tokens.output.saturating_add(tokens.reasoning);
        self.output = self.output.saturating_add(output);
        self.total = Some(
            self.total
                .unwrap_or_default()
                .saturating_add(tokens.input.saturating_add(output)),
        );
        message.tokens.clone_from(
            json!({
                "input": tokens.input,
                "output": tokens.output,
                "reasoning": tokens.reasoning,
                "cache": {"read": tokens.cache_read, "write": tokens.cache_create},
            })
            .as_object()
            .unwrap(),
        );
    }
}

pub fn read(
    connection: &Connection,
    id: &str,
    fallback: i64,
    candidates: &[String],
) -> crate::Result<Transcript> {
    let models = models(connection)?;
    let sql = if has_column(connection, "steps", "error_details")? {
        "SELECT idx, step_type, status, step_payload, error_details \
         FROM steps ORDER BY idx"
    } else {
        "SELECT idx, step_type, status, step_payload, NULL \
         FROM steps ORDER BY idx"
    };
    let mut statement = connection
        .prepare(sql)
        .map_err(|error| unsupported(&error))?;
    let mut rows = statement.query([])?;
    let mut transcript = Transcript {
        hits: WorkspaceHits::new(candidates.len()),
        ..Transcript::default()
    };
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    while let Some(row) = rows.next()? {
        let index: i64 = row.get(0)?;
        let kind: i64 = row.get(1)?;
        let status: i64 = row.get(2)?;
        let Some(payload) = row.get::<_, Option<Vec<u8>>>(3)? else {
            transcript.unsupported += 1;
            continue;
        };
        let step = proto::Step::decode(&payload).map_err(|error| {
            format!("invalid Antigravity CLI step {index}: {error}")
        })?;
        let output = tool_output(&step, kind);
        let error = row
            .get::<_, Option<Vec<u8>>>(4)?
            .map(|data| proto::ErrorDetails::decode(&data))
            .transpose()
            .map_err(|error| {
                format!(
                    "invalid Antigravity CLI error at step {index}: {error}"
                )
            })?
            .and_then(tool_error)
            .or_else(|| step.error.and_then(tool_error));
        let metadata = step.metadata.unwrap_or_default();
        let created = native_time(metadata.created);
        let time = created.unwrap_or(fallback);
        let step_model = metadata.model.and_then(|model| {
            model
                .api_name
                .filter(|name| !name.is_empty())
                .or_else(|| model.name.filter(|name| !name.is_empty()))
        });
        // Retries can switch models; the step model describes only the primary request.
        for (usage, fallback_model) in metadata
            .usage
            .into_iter()
            .map(|usage| (usage, step_model.clone()))
            .chain(
                metadata
                    .retries
                    .into_iter()
                    .filter_map(|retry| retry.usage)
                    .map(|usage| (usage, None)),
            )
        {
            let Some(tokens) = Tokens::new(&usage) else {
                continue;
            };
            let ids = [
                ("response", usage.response_id),
                ("provider", usage.provider_message_id),
                ("message", usage.message_id),
            ]
            .into_iter()
            .filter_map(|(kind, id)| {
                Some(format!("{kind}:{}", id.filter(|id| !id.is_empty())?))
            });
            // Every id is recorded so a later copy sharing any of them is skipped.
            if !ids.fold(true, |fresh, id| seen.insert(id) && fresh) {
                continue;
            }
            pending.push(Usage {
                index,
                time: created,
                model: match usage.model_id {
                    Some(id) => models.get(&id).cloned(),
                    None => fallback_model,
                },
                tokens,
            });
        }
        let emitted = match kind {
            14 => step.user.and_then(|user| {
                if !candidates.is_empty() {
                    super::record_user_context(
                        &user,
                        candidates,
                        &mut transcript.hits.direct,
                    );
                }
                user_prompt_text(user)
                    .map(|text| ("user", vec![Part::text(text, time)], None))
            }),
            15 => {
                let parts = planner_parts(step.assistant, time);
                if parts.is_empty() {
                    continue;
                }
                Some(("assistant", parts, None))
            }
            17 if !has_tool_call(metadata.call.as_ref()) => {
                let Some(text) = step.notice.and_then(error_notice_text) else {
                    continue;
                };
                Some(("assistant", vec![Part::text(text, time)], None))
            }
            23 => {
                if let Some(title) = step
                    .title
                    .and_then(|title| title.text)
                    .filter(|title| !title.is_empty())
                {
                    transcript.title = Some(title);
                }
                continue;
            }
            101 => {
                let Some(text) = step.notification.and_then(notification_text)
                else {
                    continue;
                };
                Some(("system", vec![Part::text(text, time)], None))
            }
            _ => None,
        };
        let emitted = emitted.or_else(|| {
            let call = metadata.call?;
            let name =
                call.name.filter(|name| !name.is_empty()).or_else(|| {
                    call.secondary_name.filter(|name| !name.is_empty())
                })?;
            let input = call.input.map(|input| {
                serde_json::from_str(&input).unwrap_or(Value::String(input))
            });
            if !candidates.is_empty()
                && let Some(input) = &input
            {
                super::record_tool_input(
                    input,
                    candidates,
                    &mut transcript.hits,
                );
            }
            let subagent_id = error
                .is_none()
                .then(|| {
                    swarm_child_id(&name, input.as_ref(), output.as_deref())
                })
                .flatten();
            let part = tool(
                &name,
                call.id.as_deref().unwrap_or_default(),
                ToolEvidence {
                    kind,
                    status,
                    time,
                    input,
                    output,
                    error,
                },
            );
            Some(("assistant", vec![part], subagent_id))
        });
        let Some((role, parts, subagent_id)) = emitted else {
            transcript.unsupported += 1;
            continue;
        };
        let mut message =
            Message::new(format!("{id}:{index}"), role, time, parts);
        message.subagent_id = subagent_id;
        transcript.push(message, created.is_none(), &mut pending);
    }
    if let Some(first) = pending.first() {
        let message = Message::new(
            format!("{id}:{}:usage", first.index),
            "assistant",
            first.time.unwrap_or(fallback),
            Vec::new(),
        );
        let inferred = first.time.is_none();
        transcript.push(message, inferred, &mut pending);
    }
    Ok(transcript)
}

#[derive(Default)]
pub struct Metadata {
    pub message_count: usize,
    pub title: Option<String>,
    pub prompt: Option<String>,
    pub notification_prompt: Option<String>,
    pub model: Option<String>,
    pub min_time: i64,
    pub max_time: i64,
    pub hits: WorkspaceHits,
}

struct PendingUsage {
    time: Option<i64>,
    model: Option<String>,
}

fn collect_pending_usage(
    metadata: &mut proto::Metadata,
    created: Option<i64>,
    models: &HashMap<u64, String>,
    seen: &mut HashSet<String>,
    pending: &mut Vec<PendingUsage>,
) {
    let step_model = metadata.model.take().and_then(|model| {
        model
            .api_name
            .filter(|name| !name.is_empty())
            .or_else(|| model.name.filter(|name| !name.is_empty()))
    });
    for (usage, fallback_model) in metadata
        .usage
        .take()
        .into_iter()
        .map(|usage| (usage, step_model.clone()))
        .chain(
            std::mem::take(&mut metadata.retries)
                .into_iter()
                .filter_map(|retry| retry.usage)
                .map(|usage| (usage, None)),
        )
    {
        if Tokens::new(&usage).is_none() {
            continue;
        }
        let ids = [
            ("response", usage.response_id),
            ("provider", usage.provider_message_id),
            ("message", usage.message_id),
        ]
        .into_iter()
        .filter_map(|(kind, id)| {
            Some(format!("{kind}:{}", id.filter(|id| !id.is_empty())?))
        });
        if !ids.fold(true, |fresh, id| seen.insert(id) && fresh) {
            continue;
        }
        pending.push(PendingUsage {
            time: created,
            model: match usage.model_id {
                Some(id) => models.get(&id).cloned(),
                None => fallback_model,
            },
        });
    }
}

fn drain_pending_model(
    pending: &mut Vec<PendingUsage>,
    model: &mut Option<String>,
) -> bool {
    let had_usage = !pending.is_empty();
    for usage in pending.drain(..) {
        if let Some(m) = usage.model {
            *model = Some(m);
        }
    }
    had_usage
}

impl Metadata {
    fn record_message(&mut self, time: i64) {
        self.message_count += 1;
        self.min_time = self.min_time.min(time);
        self.max_time = self.max_time.max(time);
    }
}

/// Lightweight discovery scan: skips building `Message` / `Part` values,
/// decoding tool outputs, and running text cleaning on tool payloads.
pub fn scan(
    connection: &Connection,
    fallback: i64,
    candidates: &[String],
) -> crate::Result<Option<Metadata>> {
    let models = models(connection)?;
    let sql = if has_column(connection, "steps", "error_details")? {
        "SELECT idx, step_type, status, step_payload, error_details \
         FROM steps ORDER BY idx"
    } else {
        "SELECT idx, step_type, status, step_payload, NULL \
         FROM steps ORDER BY idx"
    };
    let mut statement = connection
        .prepare(sql)
        .map_err(|error| unsupported(&error))?;
    let mut rows = statement.query([])?;
    let mut meta = Metadata {
        min_time: fallback,
        max_time: fallback,
        hits: WorkspaceHits::new(candidates.len()),
        ..Metadata::default()
    };
    let mut has_raw_messages = false;
    let mut unsupported = 0usize;
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    while let Some(row) = rows.next()? {
        let index: i64 = row.get(0)?;
        let kind: i64 = row.get(1)?;
        let _status: i64 = row.get(2)?;
        let Some(payload) = row.get::<_, Option<Vec<u8>>>(3)? else {
            unsupported += 1;
            continue;
        };
        let step = proto::Step::decode(&payload).map_err(|error| {
            format!("invalid Antigravity CLI step {index}: {error}")
        })?;
        if let Some(data) = row.get::<_, Option<Vec<u8>>>(4)? {
            proto::ErrorDetails::decode(&data).map_err(|error| {
                format!(
                    "invalid Antigravity CLI error at step {index}: {error}"
                )
            })?;
        }
        let mut metadata = step.metadata.unwrap_or_default();
        let created = native_time(metadata.created.take());
        let time = created.unwrap_or(fallback);
        collect_pending_usage(
            &mut metadata,
            created,
            &models,
            &mut seen,
            &mut pending,
        );
        match kind {
            23 => {
                if let Some(title) = step
                    .title
                    .and_then(|title| title.text)
                    .filter(|title| !title.is_empty())
                {
                    meta.title = Some(title);
                }
                continue;
            }
            14 => {
                if let Some(user) = step.user {
                    if !candidates.is_empty() {
                        super::record_user_context(
                            &user,
                            candidates,
                            &mut meta.hits.direct,
                        );
                    }
                    if let Some(text) = user_prompt_text(user) {
                        has_raw_messages = true;
                        let cleaned = crate::providers::text::clean(&text);
                        if !cleaned.is_empty() {
                            meta.record_message(time);
                            if meta.prompt.is_none() {
                                meta.prompt = Some(cleaned);
                            }
                        }
                        continue;
                    }
                }
            }
            15 => {
                let parts = planner_parts(step.assistant, time);
                if !parts.is_empty() {
                    has_raw_messages = true;
                    let had_usage =
                        drain_pending_model(&mut pending, &mut meta.model);
                    let has_visible = parts.iter().any(|part| {
                        part.content().is_some_and(|text| {
                            !crate::providers::text::clean(text).is_empty()
                        })
                    });
                    if had_usage || has_visible {
                        meta.record_message(time);
                    }
                }
                continue;
            }
            17 if !has_tool_call(metadata.call.as_ref()) => {
                if let Some(text) = step.notice.and_then(error_notice_text) {
                    has_raw_messages = true;
                    let had_usage =
                        drain_pending_model(&mut pending, &mut meta.model);
                    if had_usage
                        || !crate::providers::text::clean(&text).is_empty()
                    {
                        meta.record_message(time);
                    }
                }
                continue;
            }
            101 => {
                if let Some(text) =
                    step.notification.and_then(notification_text)
                {
                    has_raw_messages = true;
                    let cleaned = crate::providers::text::clean(&text);
                    if !cleaned.is_empty() {
                        meta.record_message(time);
                        if meta.notification_prompt.is_none() {
                            meta.notification_prompt = Some(cleaned);
                        }
                    }
                }
                continue;
            }
            _ => {}
        }
        if let Some(call) = metadata.call
            && call
                .name
                .filter(|name| !name.is_empty())
                .or_else(|| call.secondary_name.filter(|name| !name.is_empty()))
                .is_some()
        {
            has_raw_messages = true;
            if !candidates.is_empty()
                && let Some(raw_input) = call.input
            {
                let input = serde_json::from_str(&raw_input)
                    .unwrap_or(Value::String(raw_input));
                super::record_tool_input(&input, candidates, &mut meta.hits);
            }
            drain_pending_model(&mut pending, &mut meta.model);
            meta.record_message(time);
        } else {
            unsupported += 1;
        }
    }
    if let Some(first) = pending.first() {
        has_raw_messages = true;
        let time = first.time.unwrap_or(fallback);
        drain_pending_model(&mut pending, &mut meta.model);
        meta.record_message(time);
    }
    if !has_raw_messages && unsupported == 0 {
        return Ok(None);
    }
    Ok(Some(meta))
}

pub fn workspace_hits(
    connection: &Connection,
    candidates: &[String],
) -> crate::Result<WorkspaceHits> {
    let mut statement = connection
        .prepare("SELECT idx, step_type, step_payload FROM steps ORDER BY idx")
        .map_err(|error| unsupported(&error))?;
    let mut rows = statement.query([])?;
    let mut hits = WorkspaceHits::new(candidates.len());
    while let Some(row) = rows.next()? {
        let index: i64 = row.get(0)?;
        let kind: i64 = row.get(1)?;
        let Some(payload) = row.get::<_, Option<Vec<u8>>>(2)? else {
            continue;
        };
        let step = proto::Step::decode(&payload).map_err(|error| {
            format!("invalid Antigravity CLI step {index}: {error}")
        })?;
        if matches!(kind, 15 | 23 | 101) {
            continue;
        }
        let has_text = if kind == 14
            && let Some(user) = step.user
        {
            super::record_user_context(&user, candidates, &mut hits.direct);
            user_prompt_text(user).is_some()
        } else {
            false
        };
        if !has_text
            && let Some(call) = step.metadata.and_then(|metadata| metadata.call)
            && call
                .name
                .filter(|name| !name.is_empty())
                .or_else(|| call.secondary_name.filter(|name| !name.is_empty()))
                .is_some()
            && let Some(raw_input) = call.input
        {
            let input = serde_json::from_str(&raw_input)
                .unwrap_or(Value::String(raw_input));
            super::record_tool_input(&input, candidates, &mut hits);
        }
    }
    Ok(hits)
}
