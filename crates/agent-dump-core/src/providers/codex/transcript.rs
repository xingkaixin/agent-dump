use crate::compat::value::{field, parsed_string, string, text, truthy};
use crate::providers::codex::enrichment::{
    agent_nickname, context_from_content, extract_agent_message_text,
    output_parts, record_subagent_output, subagent_notification,
};
use crate::providers::codex::tool_events::{ToolEvents, output_is_replaceable};
use crate::providers::codex::usage::Usage;
use crate::providers::codex::{children, exec, rollout};
use crate::providers::contract::RecoverableDiagnostic;
use crate::providers::serde_stream::KeySeed;
use crate::session::assembly::AssistantFold;
use crate::session::{
    Message, Part, PlanPart, Session, SessionData, Stats, TextPart, ToolPart,
    parse_timestamp,
};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Default)]
struct Decoder {
    messages: Vec<Message>,
    peer_indices: HashSet<usize>,
    pending_calls: HashMap<String, (usize, usize)>,
    pending_exec_subcalls: HashMap<String, Vec<(usize, usize)>>,
    tool_events: ToolEvents,
    nicknames: HashMap<String, String>,
    current_assistant: Option<usize>,
    assistant_fold: AssistantFold,
    latest_assistant_text: Option<usize>,
    pending_plan: Option<(usize, usize)>,
    model: Option<String>,
    usage: Option<Usage>,
}

fn split_plan(body: &str) -> Option<(&str, &str, &str)> {
    let (before, rest) = body.split_once("<proposed_plan>")?;
    let (plan, after) = rest.split_once("</proposed_plan>")?;
    let plan = plan.trim();
    (!plan.is_empty()).then_some((before.trim(), plan, after.trim()))
}

fn content_parts(
    payload: &mut Value,
    timestamp: i64,
) -> crate::Result<Vec<Part>> {
    let assistant = payload["role"] == "assistant";
    let expected = if assistant {
        "output_text"
    } else {
        "input_text"
    };
    let Some(items) = payload.get_mut("content").and_then(Value::as_array_mut)
    else {
        return Ok(Vec::new());
    };
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        if matches!(item["type"], Value::Array(_) | Value::Object(_)) {
            return Err(format!(
                "unhashable type: '{}'",
                crate::compat::value::type_name(&item["type"])
            )
            .into());
        }
        if !assistant
            && item["type"] == "input_image"
            && let Some(url) = item["image_url"]
                .as_str()
                .filter(|url| !url.trim().is_empty())
        {
            parts.push(exec::image_part(url, timestamp));
            continue;
        }
        if item["type"] != expected {
            continue;
        }
        let body = match item.get_mut("text") {
            Some(Value::String(s)) => std::mem::take(s),
            _ => field(item, "text"),
        };
        if assistant && let Some((before, plan, after)) = split_plan(&body) {
            if !before.is_empty() {
                parts.push(Part::text(before.into(), timestamp));
            }
            parts.push(Part::Plan(PlanPart {
                input: plan.into(),
                output: Value::Null,
                approval_status: "fail".into(),
                time_created: timestamp,
            }));
            if !after.is_empty() {
                parts.push(Part::text(after.into(), timestamp));
            }
            continue;
        }
        parts.push(Part::text(body, timestamp));
    }
    Ok(parts)
}

fn reasoning_part(payload: &Value, timestamp: i64) -> Option<Part> {
    let text = payload["summary"]
        .as_array()?
        .iter()
        .filter(|item| item["type"] == "summary_text")
        .filter_map(|item| item["text"].as_str())
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then_some(Part::Reasoning(TextPart {
        text,
        time_created: timestamp,
    }))
}

fn tool_name(name: &str, namespace: &str) -> String {
    match name {
        "exec_command" => return "bash".into(),
        "apply_patch" | "patch" => return "patch".into(),
        "spawn_agent" | "subagent" => return "subagent".into(),
        _ => {}
    }
    if namespace.is_empty() {
        return name.into();
    }
    let trimmed = namespace
        .strip_prefix("mcp__")
        .unwrap_or(namespace)
        .trim_end_matches("__");
    let suffix = trimmed.rsplit("__").next().unwrap_or(trimmed);
    let normalized = match name.trim_start_matches(['_', '.']) {
        "" => name,
        normalized => normalized,
    };
    if suffix.is_empty() {
        normalized.into()
    } else {
        format!("{suffix}.{normalized}")
    }
}

fn wait_cell_id(input: &Value) -> Option<String> {
    match &input["cell_id"] {
        Value::String(id) if !id.trim().is_empty() => {
            Some(id.trim().to_owned())
        }
        Value::Number(id) => Some(id.to_string()),
        _ => None,
    }
}

fn tool_search_text(payload: &Value) -> String {
    payload["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|tool| {
            let name = text(&tool["name"]);
            let nested = tool["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|tool| tool["name"].as_str())
                .collect::<Vec<_>>()
                .join(", ");
            if nested.is_empty() {
                name.to_owned()
            } else {
                format!("{name}: {nested}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl Decoder {
    fn record(&mut self, record: &mut Value, zh: bool) -> crate::Result<()> {
        let kind = text(&record["type"]).to_owned();
        let id = field(record, "timestamp");
        if let Some(model) = super::meta_model(record) {
            self.model = Some(model);
        }
        let Some(payload) = record.get_mut("payload") else {
            let _ = self.usage.get_or_insert_with(|| Usage::new(&Value::Null));
            return Ok(());
        };
        let usage = self.usage.get_or_insert_with(|| Usage::new(payload));
        match kind.as_str() {
            "session_meta" | "turn_context" => {
                if kind == "turn_context" {
                    usage.turn(payload);
                }
                return Ok(());
            }
            "event_msg" if payload["type"] == "token_count" => {
                usage.consume(payload);
                return Ok(());
            }
            "event_msg" if payload["type"] == "thread_settings_applied" => {
                return Ok(());
            }
            "event_msg" if payload["type"] == "item_completed" => {
                let timestamp = parse_timestamp(id.trim()).map_or(
                    0,
                    crate::session::timestamp::Timestamp::as_millisecond,
                );
                if let Some(part) = self.tool_events.complete(
                    &payload["item"],
                    &mut self.messages,
                    &mut self.pending_calls,
                    timestamp,
                ) {
                    self.push_completed_tool(part, timestamp);
                }
                return Ok(());
            }
            "token_usage_record" => {
                usage.record(payload);
                return Ok(());
            }
            "compacted" => {
                usage.compacted(payload);
                return Ok(());
            }
            "response_item" if payload.is_object() => {}
            _ => return Ok(()),
        }
        if matches!(payload["type"], Value::Array(_) | Value::Object(_)) {
            return Err(format!(
                "unhashable type: '{}'",
                crate::compat::value::type_name(&payload["type"])
            )
            .into());
        }
        let timestamp = parse_timestamp(id.trim())
            .map_or(0, crate::session::timestamp::Timestamp::as_millisecond);
        match text(&payload["type"]) {
            "message" => self.message(payload, id, timestamp)?,
            "agent_message" => self.agent_message(payload, id, timestamp),
            "reasoning" => {
                if let Some(part) = reasoning_part(payload, timestamp) {
                    self.assistant(id, timestamp, vec![part], true);
                }
            }
            "function_call" => self.tool_call(payload, timestamp, false, zh),
            "custom_tool_call" => self.tool_call(payload, timestamp, true, zh),
            "web_search_call" => {
                let action = payload["action"].take();
                let _ = self.push_tool(
                    "web_search".into(),
                    text(&payload["call_id"]).trim(),
                    action,
                    "completed",
                    timestamp,
                );
            }
            "tool_search_call" => {
                let arguments = payload["arguments"].take();
                let _ = self.push_tool(
                    "tool_search".into(),
                    text(&payload["call_id"]).trim(),
                    arguments,
                    "running",
                    timestamp,
                );
            }
            "image_generation_call" => {
                let prompt = payload["revised_prompt"].take();
                let _ = self.push_tool(
                    "image_generation".into(),
                    text(&payload["call_id"]).trim(),
                    json!({"revised_prompt": prompt}),
                    "completed",
                    timestamp,
                );
            }
            "tool_search_output" => {
                self.tool_search_output(payload, timestamp)?;
            }
            "function_call_output" => {
                self.tool_output(payload, timestamp, false)?;
            }
            "custom_tool_call_output" => {
                self.tool_output(payload, timestamp, true)?;
            }
            _ => (),
        }
        Ok(())
    }

    fn message(
        &mut self,
        payload: &mut Value,
        id: String,
        timestamp: i64,
    ) -> crate::Result<()> {
        let role = payload.get("role").map_or_else(|| "unknown".into(), string);
        if matches!(role.as_str(), "developer" | "system") {
            return Ok(());
        }
        if role == "user" && context_from_content(&payload["content"]) {
            return Ok(());
        }
        let parts = content_parts(payload, timestamp)?;
        if parts.is_empty() {
            return Ok(());
        }
        if role == "assistant" {
            self.finish_plan("fail", None);
            let planned =
                parts.iter().any(|part| matches!(part, Part::Plan(_)));
            self.assistant(id, timestamp, parts, false);
            self.latest_assistant_text = self.current_assistant;
            if let Some(index) = self.current_assistant
                && self.assistant_fold.has_plan(&self.messages, index)
            {
                self.pending_plan = self.messages[index]
                    .parts
                    .iter()
                    .rposition(|part| matches!(part, Part::Plan(_)))
                    .filter(|_| planned)
                    .map(|plan| (index, plan));
                self.latest_assistant_text = None;
            }
            return Ok(());
        }
        if self.pending_plan.is_some() && role == "user" {
            let user_text = parts
                .iter()
                .filter_map(|part| match part {
                    Part::Text(text) if !text.text.trim().is_empty() => {
                        Some(text.text.trim())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            let is_notification = user_text
                .starts_with("<subagent_notification>")
                && user_text.ends_with("</subagent_notification>");
            if !user_text.is_empty() && !is_notification {
                if user_text
                    .trim_start()
                    .starts_with("PLEASE IMPLEMENT THIS PLAN")
                    || user_text == "Implement the plan."
                {
                    self.finish_plan("success", None);
                } else {
                    self.finish_plan("fail", Some(user_text));
                }
                let images: Vec<Part> = parts
                    .into_iter()
                    .filter(|part| matches!(part, Part::Image(_)))
                    .collect();
                if !images.is_empty() {
                    self.tool_events.clear_turn();
                    self.messages
                        .push(Message::new(id, &role, timestamp, images));
                }
                self.current_assistant = None;
                self.latest_assistant_text = None;
                return Ok(());
            }
        }
        let notification = (role == "user")
            .then(|| {
                subagent_notification(
                    &id,
                    timestamp,
                    &parts,
                    &mut self.nicknames,
                )
            })
            .flatten();
        if role == "user" && notification.is_none() {
            self.tool_events.clear_turn();
        }
        self.messages.push(
            notification
                .unwrap_or_else(|| Message::new(id, &role, timestamp, parts)),
        );
        self.current_assistant = None;
        self.latest_assistant_text = None;
        Ok(())
    }

    fn agent_message(&mut self, payload: &Value, id: String, timestamp: i64) {
        let Some(body) = extract_agent_message_text(payload) else {
            return;
        };
        let author = text(&payload["author"]).trim();
        let mut message = Message::new(
            id,
            "assistant",
            timestamp,
            vec![Part::text(body, timestamp)],
        );
        message.agent = Some("codex".into());
        message.nickname = agent_nickname(author);
        message.subagent_id = self.tool_events.subagent_id(author);
        self.peer_indices.insert(self.messages.len());
        self.messages.push(message);
        self.current_assistant = None;
        self.latest_assistant_text = None;
    }

    fn model(&self) -> Option<Value> {
        self.model.clone().map(Value::String)
    }

    fn assistant(
        &mut self,
        id: String,
        timestamp: i64,
        mut parts: Vec<Part>,
        reasoning: bool,
    ) {
        if let Some(index) = self.assistant_fold.fold(
            &mut self.messages,
            self.current_assistant,
            &mut parts,
            reasoning,
        ) {
            if self.messages[index].model.is_none() {
                self.messages[index].model = self.model();
            }
            return;
        }
        if !reasoning
            && self.messages.last().is_some_and(|message| {
                message.role == "assistant"
                    && message.time_created == timestamp
                    && message.parts == parts
            })
        {
            self.current_assistant = Some(self.messages.len() - 1);
            return;
        }
        let mut message = Message::new(id, "assistant", timestamp, parts);
        message.agent = Some("codex".into());
        message.model = self.model();
        self.messages.push(message);
        self.current_assistant = Some(self.messages.len() - 1);
    }

    fn finish_plan(&mut self, status: &str, output: Option<String>) {
        if let Some((message, part)) = self.pending_plan.take()
            && let Part::Plan(plan) = &mut self.messages[message].parts[part]
        {
            plan.approval_status = status.into();
            plan.output = output.into();
        }
    }

    fn tool_call(
        &mut self,
        payload: &Value,
        timestamp: i64,
        custom: bool,
        zh: bool,
    ) {
        let name = text(&payload["name"]).trim();
        if name.is_empty() {
            return;
        }
        let call_id = text(&payload["call_id"]).trim().to_owned();
        let is_exec = custom && name == "exec";
        let calls = if is_exec {
            exec::decode(&payload["input"])
        } else {
            Vec::new()
        };
        if calls.is_empty() {
            let arguments = if custom {
                if name == "apply_patch" {
                    let input = &payload["input"];
                    crate::providers::codex::patch::parse(
                        &if truthy(input) {
                            string(input)
                        } else {
                            String::new()
                        },
                        zh,
                    )
                } else {
                    payload["input"].clone()
                }
            } else {
                let arguments = payload
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                parsed_string(&arguments).unwrap_or(arguments)
            };
            let raw_namespace = text(&payload["namespace"]).trim();
            let (raw_name, raw_namespace) =
                if raw_namespace.is_empty() && name.starts_with("mcp__") {
                    exec::split_tool_name(name)
                } else {
                    (name, raw_namespace)
                };
            if !custom
                && raw_name == "wait"
                && raw_namespace.is_empty()
                && let Some(cell_id) = wait_cell_id(&arguments)
            {
                self.tool_events.register_wait(&call_id, cell_id);
            }
            let pos = self.push_tool(
                tool_name(raw_name, raw_namespace),
                &call_id,
                arguments,
                "running",
                timestamp,
            );
            self.tool_events.register(
                raw_namespace,
                raw_name,
                pos,
                &self.messages,
            );
            if is_exec {
                self.tool_events.start_exec(
                    call_id,
                    pos.0,
                    Some(pos.1),
                    Vec::new(),
                );
            }
            return;
        }
        let target = exec::output_target(&calls);
        let mut positions = Vec::with_capacity(calls.len());
        let mut subcall_positions = Vec::new();
        for (index, call) in calls.into_iter().enumerate() {
            let (raw_name, raw_namespace) = exec::split_tool_name(&call.name);
            let arguments = if raw_name == "apply_patch" {
                crate::providers::codex::patch::parse(
                    exec::patch_text(&call.args),
                    zh,
                )
            } else {
                call.args.clone()
            };
            let is_subcall = Some(index) != target;
            let id = if is_subcall {
                format!("{call_id}#{index}")
            } else {
                call_id.clone()
            };
            let pos = self.push_tool(
                tool_name(raw_name, raw_namespace),
                &id,
                arguments,
                "running",
                timestamp,
            );
            self.tool_events.register(
                raw_namespace,
                raw_name,
                pos,
                &self.messages,
            );
            if is_subcall && !call_id.is_empty() {
                subcall_positions.push(pos);
            }
            positions.push(pos);
        }
        if !subcall_positions.is_empty() {
            self.pending_exec_subcalls
                .entry(call_id.clone())
                .or_default()
                .extend(subcall_positions);
        }
        if let Some(&first_pos) = positions.first() {
            self.tool_events
                .start_exec(call_id, first_pos.0, None, positions);
        }
    }

    fn push_tool(
        &mut self,
        tool: String,
        call_id: &str,
        arguments: Value,
        status: &str,
        timestamp: i64,
    ) -> (usize, usize) {
        let part = Part::Tool(Box::new(ToolPart {
            subagent_type: None,
            title: tool.clone(),
            tool,
            call_id: call_id.to_owned(),
            state: serde_json::Map::from_iter([
                ("status".into(), status.into()),
                ("arguments".into(), arguments),
            ]),
            time_created: timestamp,
            nickname: None,
            subagent_id: None,
        }));
        self.push_completed_tool(part, timestamp)
    }

    fn push_completed_tool(
        &mut self,
        part: Part,
        timestamp: i64,
    ) -> (usize, usize) {
        let call_id = match &part {
            Part::Tool(tool) => tool.call_id.clone(),
            _ => String::new(),
        };
        let location = if let Some(index) = self.latest_assistant_text {
            self.messages[index].parts.push(part);
            (index, self.messages[index].parts.len() - 1)
        } else {
            let mut message = Message::new(
                timestamp.to_string(),
                "assistant",
                timestamp,
                vec![part],
            );
            message.agent = Some("codex".into());
            message.mode = Some("tool".into());
            message.model = self.model();
            self.messages.push(message);
            self.current_assistant = Some(self.messages.len() - 1);
            (self.messages.len() - 1, 0)
        };
        if !call_id.is_empty() {
            self.pending_calls.insert(call_id, location);
        }
        location
    }

    fn running_tool(&mut self, call_id: &str) -> Option<&mut ToolPart> {
        let &(message, part) = self.pending_calls.get(call_id)?;
        match &mut self.messages[message].parts[part] {
            Part::Tool(tool) if tool.state["status"] == "running" => Some(tool),
            _ => None,
        }
    }

    fn settle_exec_calls(&mut self, call_id: &str, status: &str) {
        if call_id.is_empty() {
            return;
        }
        let Some(positions) = self.pending_exec_subcalls.remove(call_id) else {
            return;
        };
        let settled = if status == "completed" {
            "completed"
        } else {
            "unknown"
        };
        for (msg_idx, part_idx) in positions {
            if let Some(Part::Tool(tool)) = self
                .messages
                .get_mut(msg_idx)
                .and_then(|m| m.parts.get_mut(part_idx))
                && tool.state.get("status").and_then(Value::as_str)
                    == Some("running")
            {
                tool.state.insert("status".into(), settled.into());
                self.tool_events.evict_position((msg_idx, part_idx));
            }
        }
    }

    fn tool_search_output(
        &mut self,
        payload: &Value,
        timestamp: i64,
    ) -> crate::Result<()> {
        let output = serde_json::to_value([Part::text(
            tool_search_text(payload),
            timestamp,
        )])?;
        if let Some(tool) = self.running_tool(text(&payload["call_id"]).trim())
        {
            tool.state.insert("status".into(), "completed".into());
            tool.state.insert("output".into(), output);
        }
        Ok(())
    }

    fn tool_output(
        &mut self,
        payload: &Value,
        timestamp: i64,
        custom: bool,
    ) -> crate::Result<()> {
        let call_id = text(&payload["call_id"]).trim();
        let raw = &payload["output"];
        if !custom
            && let Some(cell_id) = self.tool_events.take_wait_cell(call_id)
        {
            let (parts, script_status, _) = output_parts(raw, timestamp, false);
            let output = serde_json::to_value(&parts)?;
            let wait_status = if script_status == "error" {
                "error"
            } else {
                "completed"
            };
            if let Some(tool) = self.running_tool(call_id) {
                if !parts.is_empty() {
                    tool.state.insert("output".into(), output.clone());
                }
                tool.state.insert("status".into(), wait_status.into());
                if wait_status == "error" {
                    let error = if parts.is_empty() {
                        Value::String("Tool call failed".into())
                    } else {
                        output.clone()
                    };
                    tool.state.insert("error".into(), error);
                }
            }
            if script_status == "running" {
                self.tool_events.note_wait_yield(
                    &cell_id,
                    &output,
                    &mut self.messages,
                );
            } else {
                self.tool_events.settle_cell(
                    &cell_id,
                    script_status,
                    &output,
                    &mut self.messages,
                );
            }
            return Ok(());
        }
        let (parts, status, cell_id) = output_parts(raw, timestamp, custom);
        let output = serde_json::to_value(&parts)?;
        let exec_finish = if custom {
            self.tool_events.finish_exec(
                call_id,
                &output,
                status,
                cell_id,
                &mut self.messages,
            )
        } else {
            None
        };
        let mut recorded_error = false;
        if let Some(&(msg_idx, part_idx)) = self.pending_calls.get(call_id)
            && let Some(Part::Tool(tool)) = self
                .messages
                .get_mut(msg_idx)
                .and_then(|m| m.parts.get_mut(part_idx))
        {
            if tool.state.get("status").and_then(Value::as_str)
                == Some("running")
            {
                let defer_yield_output =
                    custom && status == "running" && tool.tool != "exec";
                if !parts.is_empty() && !defer_yield_output {
                    tool.state.insert("output".into(), output.clone());
                }
                tool.state.insert("status".into(), status.into());
                if status != "running" {
                    self.tool_events.evict_position((msg_idx, part_idx));
                }
                if status == "error" {
                    let error = if parts.is_empty() {
                        Value::String("Tool call failed".into())
                    } else {
                        output.clone()
                    };
                    tool.state.insert("error".into(), error);
                    recorded_error = true;
                }
                if !custom {
                    record_subagent_output(
                        tool,
                        raw,
                        &output,
                        &mut self.nicknames,
                    );
                }
            } else if !custom
                && !parts.is_empty()
                && tool.tool == "view_image"
                && output_is_replaceable(tool.state.get("output"))
            {
                tool.state.insert("output".into(), output.clone());
                if status == "error" {
                    tool.state.insert("status".into(), "error".into());
                    tool.state.insert("error".into(), output.clone());
                    recorded_error = true;
                }
            }
        }
        if custom
            && status == "error"
            && !recorded_error
            && let Some(finish) = exec_finish
            && finish.had_structured_events
        {
            let mut state = serde_json::Map::new();
            state.insert("status".into(), "error".into());
            let error = if parts.is_empty() {
                Value::String("Tool call failed".into())
            } else {
                state.insert("output".into(), output.clone());
                output
            };
            state.insert("error".into(), error);
            let error_part = Part::Tool(Box::new(ToolPart {
                subagent_type: None,
                tool: "exec".into(),
                call_id: format!("{call_id}#script_error"),
                title: "exec".into(),
                state,
                time_created: timestamp,
                nickname: None,
                subagent_id: None,
            }));
            if let Some(message) = self.messages.get_mut(finish.message) {
                message.parts.push(error_part);
            } else {
                self.push_completed_tool(error_part, timestamp);
            }
        }
        if custom && status != "running" {
            self.settle_exec_calls(call_id, status);
        }
        Ok(())
    }
}

#[derive(Default)]
struct SkippedRefs {
    uuids: HashSet<String>,
    max_timestamp: Option<(i64, String)>,
}

const MAX_SKIP_DEPTH: u8 = 128;

/// Validates nesting depth and scans only decoded JSON string values for UUID
/// references (matching `children::References::mentions`), without allocating
/// a `serde_json::Value` DOM.
struct CheckedValueSeed<'a> {
    depth: u8,
    uuids: &'a mut HashSet<String>,
}

impl<'de> serde::de::DeserializeSeed<'de> for CheckedValueSeed<'_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<(), D::Error> {
        struct V<'a> {
            depth: u8,
            uuids: &'a mut HashSet<String>,
        }
        impl<'de> serde::de::Visitor<'de> for V<'_> {
            type Value = ();

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_bool<E>(self, _: bool) -> Result<(), E> {
                Ok(())
            }
            fn visit_i64<E>(self, _: i64) -> Result<(), E> {
                Ok(())
            }
            fn visit_u64<E>(self, _: u64) -> Result<(), E> {
                Ok(())
            }
            fn visit_f64<E>(self, _: f64) -> Result<(), E> {
                Ok(())
            }
            fn visit_unit<E>(self) -> Result<(), E> {
                Ok(())
            }
            fn visit_none<E>(self) -> Result<(), E> {
                Ok(())
            }
            fn visit_str<E>(self, v: &str) -> Result<(), E> {
                children::scan_uuids(v, self.uuids);
                Ok(())
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<(), A::Error> {
                let Some(next_depth) = self.depth.checked_sub(1) else {
                    return Err(serde::de::Error::custom("recursion limit"));
                };
                while seq
                    .next_element_seed(CheckedValueSeed {
                        depth: next_depth,
                        uuids: self.uuids,
                    })?
                    .is_some()
                {}
                Ok(())
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<(), A::Error> {
                let Some(next_depth) = self.depth.checked_sub(1) else {
                    return Err(serde::de::Error::custom("recursion limit"));
                };
                while map.next_key_seed(KeySeed)?.is_some() {
                    map.next_value_seed(CheckedValueSeed {
                        depth: next_depth,
                        uuids: self.uuids,
                    })?;
                }
                Ok(())
            }
        }
        deserializer.deserialize_any(V {
            depth: self.depth,
            uuids: self.uuids,
        })
    }
}

struct OptStrSeed<'a> {
    depth: u8,
    uuids: &'a mut HashSet<String>,
}

impl<'de> serde::de::DeserializeSeed<'de> for OptStrSeed<'_> {
    type Value = Option<Cow<'de, str>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V<'a> {
            depth: u8,
            uuids: &'a mut HashSet<String>,
        }
        impl<'de> serde::de::Visitor<'de> for V<'_> {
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
                children::scan_uuids(v, self.uuids);
                Ok(Some(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                children::scan_uuids(v, self.uuids);
                Ok(Some(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                children::scan_uuids(&v, self.uuids);
                Ok(Some(Cow::Owned(v)))
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let Some(next_depth) = self.depth.checked_sub(1) else {
                    return Err(serde::de::Error::custom("recursion limit"));
                };
                while seq
                    .next_element_seed(CheckedValueSeed {
                        depth: next_depth,
                        uuids: self.uuids,
                    })?
                    .is_some()
                {}
                Ok(None)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let Some(next_depth) = self.depth.checked_sub(1) else {
                    return Err(serde::de::Error::custom("recursion limit"));
                };
                while map.next_key_seed(KeySeed)?.is_some() {
                    map.next_value_seed(CheckedValueSeed {
                        depth: next_depth,
                        uuids: self.uuids,
                    })?;
                }
                Ok(None)
            }
        }
        deserializer.deserialize_any(V {
            depth: self.depth,
            uuids: self.uuids,
        })
    }
}

#[derive(Default)]
struct PayloadPrecheck<'de> {
    is_consumed_event: bool,
    timestamp: Option<Cow<'de, str>>,
}

struct PayloadPrecheckSeed<'a> {
    abort_on_consumed_event: bool,
    depth: u8,
    uuids: &'a mut HashSet<String>,
}

impl<'de> serde::de::DeserializeSeed<'de> for PayloadPrecheckSeed<'_> {
    type Value = PayloadPrecheck<'de>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V<'a> {
            abort_on_consumed_event: bool,
            depth: u8,
            uuids: &'a mut HashSet<String>,
        }
        impl<'de> serde::de::Visitor<'de> for V<'_> {
            type Value = PayloadPrecheck<'de>;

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
                let Some(next_depth) = self.depth.checked_sub(1) else {
                    return Err(serde::de::Error::custom("recursion limit"));
                };
                let mut seen_type = false;
                let mut out = PayloadPrecheck::default();
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "type" => {
                            if seen_type {
                                return Err(serde::de::Error::custom(
                                    "duplicate",
                                ));
                            }
                            seen_type = true;
                            if let Some(kind) =
                                map.next_value_seed(OptStrSeed {
                                    depth: next_depth,
                                    uuids: self.uuids,
                                })?
                                && matches!(
                                    kind.as_ref(),
                                    "token_count"
                                        | "thread_settings_applied"
                                        | "item_completed"
                                )
                            {
                                if self.abort_on_consumed_event {
                                    return Err(serde::de::Error::custom(
                                        "consumed",
                                    ));
                                }
                                out.is_consumed_event = true;
                            }
                        }
                        "timestamp" => {
                            out.timestamp =
                                map.next_value_seed(OptStrSeed {
                                    depth: next_depth,
                                    uuids: self.uuids,
                                })?;
                        }
                        _ => {
                            map.next_value_seed(CheckedValueSeed {
                                depth: next_depth,
                                uuids: self.uuids,
                            })?;
                        }
                    }
                }
                Ok(out)
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(PayloadPrecheck::default())
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(PayloadPrecheck::default())
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(PayloadPrecheck::default())
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(PayloadPrecheck::default())
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(PayloadPrecheck::default())
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(PayloadPrecheck::default())
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                children::scan_uuids(v, self.uuids);
                Ok(PayloadPrecheck::default())
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let Some(next_depth) = self.depth.checked_sub(1) else {
                    return Err(serde::de::Error::custom("recursion limit"));
                };
                while seq
                    .next_element_seed(CheckedValueSeed {
                        depth: next_depth,
                        uuids: self.uuids,
                    })?
                    .is_some()
                {}
                Ok(PayloadPrecheck::default())
            }
        }
        deserializer.deserialize_any(V {
            abort_on_consumed_event: self.abort_on_consumed_event,
            depth: self.depth,
            uuids: self.uuids,
        })
    }
}

/// Validates a line as a standard JSON object without building a `Value` DOM.
/// Returns `true` only when `Decoder::record` is guaranteed to ignore it,
/// recording any referenced UUIDs (from string values only) and latest
/// timestamp for `children::References`.
fn skip_ignored_record(line: &[u8], refs: &mut SkippedRefs) -> bool {
    struct Top<'a> {
        uuids: &'a mut HashSet<String>,
    }
    struct ResultObj<'de> {
        top_ts: Option<Cow<'de, str>>,
        payload_ts: Option<Cow<'de, str>>,
    }
    impl<'de> serde::de::Visitor<'de> for Top<'_> {
        type Value = ResultObj<'de>;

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
            let next_depth = MAX_SKIP_DEPTH - 1;
            let mut seen_type = false;
            let mut seen_payload = false;
            let mut is_event_msg = false;
            let mut payload_consumed_event = false;
            let mut top_ts = None;
            let mut payload_ts = None;
            while let Some(key) = map.next_key_seed(KeySeed)? {
                match key.as_ref() {
                    "type" => {
                        if seen_type {
                            return Err(serde::de::Error::custom("duplicate"));
                        }
                        seen_type = true;
                        if let Some(kind) = map.next_value_seed(OptStrSeed {
                            depth: next_depth,
                            uuids: self.uuids,
                        })? {
                            match kind.as_ref() {
                                "session_meta" | "turn_context"
                                | "token_usage_record" | "compacted"
                                | "response_item" => {
                                    return Err(serde::de::Error::custom(
                                        "consumed",
                                    ));
                                }
                                "event_msg" => {
                                    if payload_consumed_event {
                                        return Err(serde::de::Error::custom(
                                            "consumed",
                                        ));
                                    }
                                    is_event_msg = true;
                                }
                                _ => {}
                            }
                        }
                    }
                    "timestamp" => {
                        top_ts = map.next_value_seed(OptStrSeed {
                            depth: next_depth,
                            uuids: self.uuids,
                        })?;
                    }
                    "payload" => {
                        if seen_payload {
                            return Err(serde::de::Error::custom("duplicate"));
                        }
                        seen_payload = true;
                        let payload =
                            map.next_value_seed(PayloadPrecheckSeed {
                                abort_on_consumed_event: is_event_msg,
                                depth: next_depth,
                                uuids: self.uuids,
                            })?;
                        payload_consumed_event = payload.is_consumed_event;
                        payload_ts = payload.timestamp;
                    }
                    _ => {
                        map.next_value_seed(CheckedValueSeed {
                            depth: next_depth,
                            uuids: self.uuids,
                        })?;
                    }
                }
            }
            if is_event_msg && payload_consumed_event {
                return Err(serde::de::Error::custom("consumed"));
            }
            Ok(ResultObj { top_ts, payload_ts })
        }
    }

    let Some(start) = line
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
    else {
        return false;
    };
    let trimmed = &line[start..];
    if !trimmed.starts_with(b"{") {
        return false;
    }
    // Fall back to rollout::object when \u escapes are present so lone
    // UTF-16 surrogates and Unicode-escaped UUIDs follow the exact DOM path.
    if trimmed.windows(2).any(|pair| pair == b"\\u") {
        return false;
    }
    let mut local_uuids = HashSet::new();
    let mut deserializer = serde_json::Deserializer::from_slice(trimmed);
    let Ok(result) = serde::Deserializer::deserialize_map(
        &mut deserializer,
        Top {
            uuids: &mut local_uuids,
        },
    ) else {
        return false;
    };
    if deserializer.end().is_err() {
        return false;
    }
    if std::str::from_utf8(trimmed).is_err() {
        return false;
    }
    refs.uuids.extend(local_uuids);
    let ts = [result.top_ts, result.payload_ts]
        .into_iter()
        .flatten()
        .find_map(|value| {
            parse_timestamp(value.trim())
                .map(|time| (time.as_millisecond(), value))
        });
    if let Some((ms, value)) = ts
        && refs
            .max_timestamp
            .as_ref()
            .is_none_or(|(prev, _)| ms > *prev)
    {
        refs.max_timestamp = Some((ms, value.into_owned()));
    }
    true
}

pub fn read(
    session: &Session,
    zh: bool,
    rollouts: &[PathBuf],
    rollout_index: &OnceLock<children::RolloutIndex>,
    diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
) -> crate::Result<SessionData> {
    let mut decoder = Decoder::default();
    let mut references = children::References::default();
    let mut skipped_refs = SkippedRefs::default();
    rollout::scan_lines(
        &session.source_path,
        diagnostics,
        |line, diagnostics| {
            // Once Usage is initialized by the first record, valid JSON objects
            // that Decoder::record discards need no Value DOM.
            if decoder.usage.is_some()
                && skip_ignored_record(line, &mut skipped_refs)
            {
                return Ok(true);
            }
            let Some(mut record) = rollout::object(line) else {
                return Ok(false);
            };
            references.visit(&record);
            if let Err(error) = decoder.record(&mut record, zh) {
                diagnostics(RecoverableDiagnostic::MessageConvertFailed(
                    error.to_string(),
                ))?;
            }
            Ok(true)
        },
    )?;
    if !skipped_refs.uuids.is_empty() || skipped_refs.max_timestamp.is_some() {
        let mut summary = serde_json::Map::new();
        if let Some((_, ts)) = skipped_refs.max_timestamp {
            summary.insert("timestamp".into(), Value::String(ts));
        }
        if !skipped_refs.uuids.is_empty() {
            summary.insert(
                "uuids".into(),
                Value::Array(
                    skipped_refs.uuids.into_iter().map(Value::String).collect(),
                ),
            );
        }
        references.visit(&Value::Object(summary));
    }
    decoder.finish_plan("fail", None);
    let retained =
        crate::providers::text::clean_messages_retained(&mut decoder.messages);
    let mut peer_flags: Vec<bool> = retained
        .into_iter()
        .enumerate()
        .filter(|&(_, kept)| kept)
        .map(|(index, _)| decoder.peer_indices.contains(&index))
        .collect();
    let mut totals = decoder
        .usage
        .as_ref()
        .map(Usage::totals)
        .unwrap_or_default();
    children::merge(
        &children::resolve(&session.id, references, rollouts, rollout_index),
        &mut decoder.messages,
        &mut peer_flags,
        &mut totals,
        diagnostics,
    )?;
    let mut stats = Stats::default();
    stats.add_tokens(&totals.input.into(), &totals.output.into())?;
    if totals.cache_read > 0 {
        stats.total_cache_read_tokens =
            u64::try_from(totals.cache_read).unwrap_or(0);
        stats
            .extra
            .insert("total_cache_read_tokens".into(), totals.cache_read.into());
    }
    stats.message_count = decoder.messages.len();
    let mut data = session.payload(decoder.messages, stats);
    data.directory = session.source_metadata["cwd"].clone();
    Ok(data)
}

fn apply_usage_record(usage: &mut Option<Usage>, record: &Value) {
    let payload = record.get("payload").unwrap_or(&Value::Null);
    let usage = usage.get_or_insert_with(|| Usage::new(payload));
    match text(&record["type"]) {
        "turn_context" => usage.turn(payload),
        "event_msg" if payload["type"] == "token_count" => {
            usage.consume(payload);
        }
        "token_usage_record" => usage.record(payload),
        "compacted" => usage.compacted(payload),
        _ => {}
    }
}

pub fn read_usage(
    session: &Session,
    rollouts: &[PathBuf],
    rollout_index: &OnceLock<children::RolloutIndex>,
    diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
) -> crate::Result<crate::session::usage::SessionUsage> {
    let mut usage: Option<Usage> = None;
    let mut references = children::References::default();
    let check_children = rollouts.len() > 1;
    let index = check_children.then(|| {
        rollout_index.get_or_init(|| children::RolloutIndex::new(rollouts))
    });

    rollout::scan_lines(&session.source_path, diagnostics, |line, _| {
        let start = line
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(line.len());
        let end = line
            .iter()
            .rposition(|b| !b.is_ascii_whitespace())
            .map_or(start, |idx| idx + 1);
        let trimmed = &line[start..end];
        if trimmed.first() != Some(&b'{') || trimmed.last() != Some(&b'}') {
            return Ok(false);
        }
        if let Some(index) = index {
            children::scan_uuids_matching(trimmed, index, references.ids_mut());
        }
        let need_first = usage.is_none();
        let need_usage =
            crate::compat::json::contains_bytes(trimmed, b"turn_context")
                || crate::compat::json::contains_bytes(trimmed, b"token_count")
                || crate::compat::json::contains_bytes(
                    trimmed,
                    b"token_usage_record",
                )
                || crate::compat::json::contains_bytes(trimmed, b"compacted");
        let need_spawn = check_children
            && (crate::compat::json::contains_bytes(trimmed, b"spawn_agent")
                || references.has_pending());
        if !need_first && !need_usage && !need_spawn {
            return Ok(true);
        }
        let Some(record) = rollout::object(trimmed) else {
            return Ok(false);
        };
        if need_first || need_usage {
            apply_usage_record(&mut usage, &record);
        }
        if need_spawn || need_first {
            references.visit_spawns(&record);
        }
        Ok(true)
    })?;

    let mut totals = usage.as_ref().map(Usage::totals).unwrap_or_default();
    if check_children {
        for path in
            children::resolve(&session.id, references, rollouts, rollout_index)
        {
            match children::usage_only(&path) {
                Ok(child_totals) => totals += child_totals,
                Err(error) => {
                    diagnostics(RecoverableDiagnostic::MessageConvertFailed(
                        error.to_string(),
                    ))?;
                }
            }
        }
    }
    let mut stats = Stats {
        message_count: session.message_count.unwrap_or(0),
        ..Stats::default()
    };
    stats.add_tokens(&totals.input.into(), &totals.output.into())?;
    if totals.cache_read > 0 {
        stats.total_cache_read_tokens =
            u64::try_from(totals.cache_read).unwrap_or(0);
    }
    Ok(crate::session::usage::SessionUsage::from_session_data(
        &session.payload(Vec::new(), stats),
        &session.model,
    ))
}
