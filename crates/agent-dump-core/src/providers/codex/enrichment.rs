use crate::compat::value::{field, parsed_string};
use crate::session::{Message, Part, SessionData, ToolPart};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;

static CONTEXT_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    let tags = [
        "instructions",
        "skills_instructions",
        "apps_instructions",
        "plugins_instructions",
        "recommended_plugins",
        "environment_context",
        "permissions instructions",
        "collaboration_mode",
        "multi_agent_mode",
    ];
    let blocks = tags
        .iter()
        .map(|tag| format!("<{tag}>.*?</{tag}>"))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&format!(
        concat!(
            r"(?is)\A(?:# AGENTS\.md instructions for [^\r\n]+\r?\n",
            r"(?:[ \t]*\r?\n)*)?",
            r"(?:{blocks})(?:[ \t]*\r?\n)*",
        ),
        blocks = blocks,
    ))
    .unwrap()
});

static CONTEXT_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)agents\.md instructions for|<instructions>|",
        r"<environment_context>|<permissions instructions>|<collaboration_mode>",
    ))
    .unwrap()
});

pub fn inner_tag<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let start = format!("<{tag}>");
    let end = format!("</{tag}>");
    let rest = text.split_once(&start)?.1;
    Some(rest.split_once(&end)?.0.trim())
}

pub fn injected_context(content: &Value) -> bool {
    let Some(items) = content.as_array().filter(|items| !items.is_empty())
    else {
        return false;
    };
    if items
        .iter()
        .any(|item| item["type"] != "input_text" || !item["text"].is_string())
    {
        return false;
    }
    let first = items[0]["text"]
        .as_str()
        .unwrap()
        .trim_start_matches(['\r', '\n']);
    if !first.starts_with(['<', '#']) {
        return false;
    }
    let joined;
    let text = if items.len() == 1 {
        items[0]["text"].as_str().unwrap()
    } else {
        joined = items
            .iter()
            .map(|item| item["text"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n\n");
        joined.as_str()
    };
    let mut rest = text.trim_start_matches(['\r', '\n']).trim_end();
    if rest.is_empty() {
        return false;
    }
    while !rest.is_empty() {
        let Some(matched) = CONTEXT_BLOCK.find(rest) else {
            return false;
        };
        rest = &rest[matched.end()..];
    }
    true
}

/// User text joined the way Codex titles and context checks read it.
pub fn user_text(content: &Value) -> String {
    match content {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item["text"].as_str().or_else(|| item.as_str()))
            .collect::<Vec<_>>()
            .join(" "),
        Value::String(text) => text.clone(),
        _ => String::new(),
    }
}

/// Codex injects these into user turns; any occurrence marks context.
pub fn context(content: &Value, text: &str) -> bool {
    injected_context(content) || CONTEXT_MARKER.is_match(text)
}

pub fn context_from_content(content: &Value) -> bool {
    if injected_context(content) {
        return true;
    }
    match content {
        Value::Array(items) => {
            let mut count = 0;
            for item in items {
                if let Some(s) = item["text"].as_str().or_else(|| item.as_str())
                {
                    count += 1;
                    if CONTEXT_MARKER.is_match(s) {
                        return true;
                    }
                }
            }
            if count <= 1 {
                return false;
            }
            CONTEXT_MARKER.is_match(&user_text(content))
        }
        Value::String(text) => CONTEXT_MARKER.is_match(text),
        _ => false,
    }
}

pub fn subagent_notification(
    id: &str,
    timestamp: i64,
    parts: &[Part],
    nicknames: &mut HashMap<String, String>,
) -> Option<Message> {
    let [Part::Text(part)] = parts else {
        return None;
    };
    let body = part
        .text
        .trim()
        .strip_prefix("<subagent_notification>")?
        .strip_suffix("</subagent_notification>")?;
    let payload: Value = crate::compat::json::from_str(body.trim()).ok()?;
    if !payload.is_object() {
        return None;
    }
    let agent_id = match field(&payload, "agent_id").trim() {
        "" => field(&payload, "agent_path").trim().to_owned(),
        agent_id => agent_id.to_owned(),
    };
    let nickname = field(&payload, "nickname").trim().to_owned();
    let completed = if payload["status"].is_object() {
        field(&payload["status"], "completed").trim().to_owned()
    } else {
        String::new()
    };
    if agent_id.is_empty() || completed.is_empty() {
        return None;
    }
    let nickname = if nickname.is_empty() {
        nicknames.get(&agent_id).cloned().unwrap_or_default()
    } else {
        nickname
    };
    if !nickname.is_empty() {
        nicknames.insert(agent_id.clone(), nickname.clone());
    }
    let mut message = Message::new(
        id.to_owned(),
        "assistant",
        timestamp,
        vec![Part::text(completed, timestamp)],
    );
    message.agent = Some("codex".into());
    message.subagent_id = Some(agent_id);
    message.nickname = (!nickname.is_empty()).then_some(nickname);
    Some(message)
}

pub fn extract_agent_message_text(payload: &Value) -> Option<String> {
    let raw = match &payload["content"] {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                if let Some(text) = item.as_str() {
                    return Some(text);
                }
                if matches!(
                    item["type"].as_str(),
                    Some("input_text" | "output_text" | "text")
                ) {
                    return item["text"].as_str();
                }
                None
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::String(text) => text.clone(),
        _ => return None,
    };
    let trimmed = raw.trim_start();
    let body = if trimmed.starts_with("Message Type:") {
        if let Some((_, after)) = trimmed.split_once("\nPayload:") {
            after
        } else if let Some((_, after)) = trimmed.split_once("\r\nPayload:") {
            after
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    let cleaned = crate::providers::text::clean(body);
    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

pub fn agent_nickname(author: &str) -> Option<String> {
    author
        .split('/')
        .rev()
        .map(str::trim)
        .find(|segment| !segment.is_empty())
        .map(str::to_owned)
}

pub fn record_subagent_output(
    tool: &mut ToolPart,
    raw: &Value,
    output: &Value,
    nicknames: &mut HashMap<String, String>,
) {
    if tool.tool != "subagent" {
        return;
    }
    let arguments = tool.state.get("arguments").unwrap_or(&Value::Null);
    let prompt = match arguments {
        Value::Object(_) => {
            let message = field(arguments, "message").trim().to_owned();
            if message.is_empty() {
                crate::compat::value::pretty_json(arguments)
            } else {
                message
            }
        }
        Value::String(value) => value.clone(),
        _ => crate::compat::value::pretty_json(arguments),
    };
    tool.state.insert("prompt".into(), prompt.into());
    let Some(parsed) = parsed_string(raw).filter(Value::is_object) else {
        return;
    };
    let agent_id = field(&parsed, "agent_id").trim().to_owned();
    let nickname = field(&parsed, "nickname").trim().to_owned();
    if !agent_id.is_empty() && !nickname.is_empty() {
        nicknames.insert(agent_id.clone(), nickname.clone());
    }
    if !agent_id.is_empty() {
        tool.subagent_id = Some(agent_id);
    }
    if !nickname.is_empty() {
        tool.nickname = Some(nickname);
    }
    tool.state.insert("output".into(), output.clone());
}

pub fn json_payload(data: &SessionData) -> std::borrow::Cow<'_, SessionData> {
    let needs_transform = data.messages.iter().any(|message| {
        if message.parts.is_empty() {
            return true;
        }
        if message.role == "user"
            && let [Part::Text(part)] = &message.parts[..]
        {
            let body = part.text.trim();
            if body.starts_with("<skill>")
                && body.ends_with("</skill>")
                && inner_tag(body, "name").is_some_and(|name| !name.is_empty())
            {
                return true;
            }
        }
        let has_wait_agent = message.parts.iter().any(|part| {
            matches!(
                part,
                Part::Tool(tool)
                    if tool.tool.rsplit('.').next() == Some("wait_agent")
            )
        });
        if has_wait_agent {
            return true;
        }
        let all_tools = message
            .parts
            .iter()
            .all(|part| matches!(part, Part::Tool(_)));
        (all_tools && message.mode.as_deref() != Some("tool"))
            || (!all_tools && message.mode.as_deref() == Some("tool"))
    });
    if !needs_transform {
        return std::borrow::Cow::Borrowed(data);
    }
    let mut payload = data.clone();
    let mut skill_index = 0;
    for message in &mut payload.messages {
        if message.role != "user" {
            continue;
        }
        let [Part::Text(part)] = &message.parts[..] else {
            continue;
        };
        let body = part.text.trim();
        if !body.starts_with("<skill>") || !body.ends_with("</skill>") {
            continue;
        }
        let Some(name) =
            inner_tag(body, "name").filter(|name| !name.is_empty())
        else {
            continue;
        };
        let part = Part::Tool(Box::new(ToolPart {
            subagent_type: None,
            tool: "skill".into(),
            call_id: format!("skill:{skill_index}"),
            title: "skill".into(),
            state: json!({"status": "completed", "input": {"name": name}, "output": null})
                .as_object()
                .unwrap()
                .clone(),
            time_created: part.time_created,
            nickname: None,
            subagent_id: None,
        }));
        let mut converted = Message::new(
            message.id.clone(),
            "assistant",
            message.time_created,
            vec![part],
        );
        converted.agent = Some("codex".into());
        converted.mode = Some("tool".into());
        *message = converted;
        skill_index += 1;
    }
    for message in &mut payload.messages {
        message.parts.retain(|part| {
            !matches!(
                part,
                Part::Tool(tool)
                    if tool.tool.rsplit('.').next() == Some("wait_agent")
            )
        });
        if message
            .parts
            .iter()
            .all(|part| matches!(part, Part::Tool(_)))
        {
            message.mode = Some("tool".into());
        } else if message.mode.as_deref() == Some("tool") {
            message.mode = None;
        }
    }
    payload.messages.retain(|message| !message.parts.is_empty());
    std::borrow::Cow::Owned(payload)
}

pub fn output_parts(
    raw: &Value,
    timestamp: i64,
    custom: bool,
) -> (Vec<Part>, &'static str, Option<String>) {
    let parsed = parsed_string(raw).filter(Value::is_object);
    let object_error = raw
        .is_object()
        .then_some(raw)
        .or(parsed.as_ref())
        .is_some_and(json_object_is_error);
    let value = match parsed.as_ref() {
        Some(value) if custom && value.get("output").is_some() => {
            &value["output"]
        }
        Some(value) if custom => value,
        _ => raw,
    };
    let cell_id = crate::providers::codex::exec::running_cell_id(value);
    let (parts, mut status) =
        crate::providers::codex::exec::output(value, timestamp);
    if status == "completed"
        && (object_error || output_text_is_error(value, &parts))
    {
        status = "error";
    }
    (parts, status, cell_id)
}

fn json_object_is_error(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    if obj
        .get("metadata")
        .and_then(|meta| meta.get("exit_code"))
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 0)
    {
        return true;
    }
    if obj
        .get("exit_code")
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 0)
    {
        return true;
    }
    if obj.get("isError") == Some(&Value::Bool(true))
        || obj.get("is_error") == Some(&Value::Bool(true))
        || obj.get("success") == Some(&Value::Bool(false))
    {
        return true;
    }
    obj.get("error").is_some_and(|value| {
        !value.is_null()
            && value != &Value::Bool(false)
            && value.as_str() != Some("")
    })
}

fn raw_output_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().or_else(|| item["text"].as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn parse_header_exit_code(line: &str) -> Option<i64> {
    let rest = line
        .strip_prefix("Process exited with code ")
        .or_else(|| line.strip_prefix("Exit code:"))?;
    rest.split_whitespace().next()?.parse::<i64>().ok()
}

fn output_text_is_error(raw: &Value, parts: &[Part]) -> bool {
    static WALL_TIME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\AWall time:[^\n]*\nOutput:\n?").unwrap()
    });
    let raw_text = raw_output_text(raw);
    let raw_trimmed = raw_text.trim_start();
    if raw_trimmed.starts_with("Script failed\n")
        || raw_trimmed == "Script failed"
    {
        return true;
    }

    // Check exec/shell headers before `Output:` / `Final output:` first so a
    // zero exit code prevents false positives from stdout lines starting with
    // `error:`.
    let mut header_exit: Option<i64> = None;
    let mut saw_header = false;
    let mut saw_output_marker = false;
    for line in raw_trimmed.lines().take(12) {
        let trimmed = line.trim();
        if trimmed == "Output:"
            || trimmed.starts_with("Output:")
            || trimmed == "Final output:"
        {
            saw_output_marker = true;
            break;
        }
        if trimmed.is_empty() {
            continue;
        }
        if let Some(code) = parse_header_exit_code(trimmed) {
            header_exit = Some(code);
            saw_header = true;
            continue;
        }
        if trimmed.starts_with("Chunk ID:")
            || trimmed.starts_with("Command:")
            || trimmed.starts_with("Wall time:")
            || trimmed.starts_with("Wall time ")
            || trimmed.starts_with("Original token count:")
            || trimmed.starts_with("Total output lines:")
            || trimmed.starts_with("Script completed")
        {
            saw_header = true;
            continue;
        }
        break;
    }
    if let Some(code) = header_exit
        && (saw_output_marker || saw_header)
    {
        return code != 0;
    }
    let first_line = raw_trimmed.lines().next().unwrap_or("");
    let is_exec_header = first_line.starts_with("Chunk ID:")
        || (first_line.starts_with("Command:")
            && raw_trimmed
                .lines()
                .nth(1)
                .is_some_and(|line| line.starts_with("Chunk ID:")));
    if is_exec_header {
        return false;
    }

    let cleaned = parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let stripped = WALL_TIME.replace(cleaned.trim_start(), "");
    let body = stripped.trim();
    if body.is_empty() {
        return false;
    }
    if body.starts_with('{')
        && let Ok(parsed @ Value::Object(_)) =
            serde_json::from_str::<Value>(body)
        && json_object_is_error(&parsed)
    {
        return true;
    }
    let lower = body.to_lowercase();
    lower.starts_with("error:")
        || lower.starts_with("apply_patch verification failed")
        || lower.starts_with("tool execution failed")
}
