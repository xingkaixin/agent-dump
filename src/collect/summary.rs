use crate::collect::llm::Client;
use crate::collect::log::Logger;
use crate::collect::model::{Mode, Summary};
use agent_dump_core::compat::json as compat_json;
use agent_dump_core::query::text as query_text;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::Duration;

pub fn normalize(payload: &Value, mode: Mode) -> crate::Result<Summary> {
    let fields = mode.fields();
    let object = payload
        .as_object()
        .filter(|object| {
            !object.is_empty() && object.keys().all(|key| fields.contains(&key.as_str()))
        })
        .ok_or("summary must contain only recognized fields and cannot be an empty object")?;
    for (key, value) in object {
        if !value
            .as_array()
            .is_some_and(|array| array.iter().all(Value::is_string))
        {
            return Err(format!(
                "summary field {key} must be an array of strings"
            )
            .into());
        }
    }
    let mut result = Summary::new();
    for field in fields {
        let items = object
            .get(field)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        result.insert(
            field.into(),
            dedupe(items.iter().filter_map(Value::as_str), Some(12)).into(),
        );
    }
    Ok(result)
}

fn dedupe<'a>(
    items: impl Iterator<Item = &'a str>,
    limit: Option<usize>,
) -> Vec<Value> {
    let mut seen = HashSet::new();
    let mut values = Vec::new();
    for text in items {
        let text = query_text::normalize(text);
        if text.is_empty()
            || !seen.insert(caseless::default_case_fold_str(&text))
        {
            continue;
        }
        values.push(text.into());
        if limit.is_some_and(|limit| values.len() >= limit) {
            break;
        }
    }
    values
}

pub fn merge(payloads: &[Summary], mode: Mode) -> Summary {
    mode.fields()
        .into_iter()
        .map(|field| {
            let values = payloads
                .iter()
                .filter_map(|p| p[field].as_array())
                .flatten()
                .filter_map(Value::as_str);
            (field.into(), Value::Array(dedupe(values, None)))
        })
        .collect()
}

pub fn needs_compression(payload: &Summary) -> bool {
    payload
        .values()
        .filter_map(Value::as_array)
        .any(|v| v.len() > 12)
        || payload
            .values()
            .filter_map(Value::as_array)
            .map(Vec::len)
            .sum::<usize>()
            > 48
}

fn extract(response: &str) -> crate::Result<Value> {
    use std::sync::LazyLock;
    static FENCE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)```json\s*(\{[\s\S]*?\})\s*```").unwrap()
    });
    let mut candidates = Vec::new();
    if let Some(found) = FENCE.captures(response) {
        candidates.push(found.get(1).unwrap().as_str());
    }
    candidates.push(response.trim());
    if let (Some(start), Some(end)) = (response.find('{'), response.rfind('}'))
        && end > start
    {
        candidates.push(&response[start..=end]);
    }
    let mut errors = Vec::new();
    let mut seen = HashSet::new();
    for text in candidates {
        if text.is_empty() {
            continue;
        }
        let parsed = serde_json::Deserializer::from_str(text.trim())
            .into_iter::<Value>()
            .next();
        match parsed {
            Some(Ok(value)) if value.is_object() => return Ok(value),
            Some(Ok(_)) => {}
            _ => {
                if let Err(error) =
                    compat_json::from_slice(text.trim().as_bytes())
                {
                    let message = error.to_string();
                    if let Some((reason, location)) =
                        message.rsplit_once(": line ")
                    {
                        let detail = format!(
                            "{reason} at line {} of {}",
                            location
                                .replace(" (char ", " char ")
                                .trim_end_matches(')'),
                            text.chars().count()
                        );
                        if seen.insert(detail.clone()) && errors.len() < 3 {
                            errors.push(detail);
                        }
                    }
                }
            }
        }
    }
    Err(if errors.is_empty() {
        "response is not valid JSON object".to_owned()
    } else {
        format!("response is not valid JSON object: {}", errors.join("; "))
    }
    .into())
}

pub struct Context<'a> {
    pub label: String,
    pub phase: &'static str,
    pub uri: Option<&'a str>,
    pub chunk: Option<usize>,
    pub chunks: Option<usize>,
}

pub struct RequestState {
    original_prompt: String,
    current_prompt: String,
    parse_attempt: usize,
    transport_attempt: usize,
}

impl RequestState {
    pub fn new(prompt: impl Into<String>) -> Self {
        let prompt = prompt.into();
        Self {
            current_prompt: prompt.clone(),
            original_prompt: prompt,
            parse_attempt: 0,
            transport_attempt: 0,
        }
    }
}

pub enum StepOutcome {
    Done(Summary),
    Retry {
        delay: Duration,
        state: RequestState,
    },
}

pub fn step(
    client: &Client<'_>,
    mut state: RequestState,
    mode: Mode,
    context: &Context<'_>,
    logger: &Logger,
) -> crate::Result<StepOutcome> {
    let config = client.config;
    if state.current_prompt.chars().count() > 64_000 {
        return Err(format!(
            "{}: summary input exceeds 64000 characters",
            context.label
        )
        .into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let mut fields = json!({
        "request_id": id,
        "provider": config.provider,
        "model": config.model,
        "phase": context.phase,
        "context": context.label,
        "session_uri": context.uri,
        "chunk_index": context.chunk,
        "chunk_total": context.chunks,
        "parse_attempt": state.parse_attempt + 1,
        "parse_attempt_limit": 2,
        "transport_attempt": state.transport_attempt + 1,
        "transport_attempt_limit": crate::collect::llm::TRANSPORT_ATTEMPT_LIMIT
    });
    fields["prompt_chars"] = state.current_prompt.chars().count().into();
    logger.log("llm_request", fields.clone());
    fields.as_object_mut().unwrap().remove("prompt_chars");
    let response = match client.request(&state.current_prompt, Some(mode)) {
        Ok(response) => response,
        Err(error) => {
            let retry = error.retryable
                && state.transport_attempt + 1
                    < crate::collect::llm::TRANSPORT_ATTEMPT_LIMIT;
            let delay = retry.then(|| {
                client.retry_delay(state.transport_attempt, error.retry_after)
            });
            fields["error"] = error.to_string().into();
            fields["retryable"] = error.retryable.into();
            fields["will_retry"] = retry.into();
            fields["retry_kind"] = if retry {
                "transport".into()
            } else {
                Value::Null
            };
            logger.log("llm_request_error", fields);
            if let Some(delay) = delay {
                state.transport_attempt += 1;
                return Ok(StepOutcome::Retry { delay, state });
            }
            return Err(format!(
                "{}: structured summary request failed: {error}",
                context.label
            )
            .into());
        }
    };
    fields["response_chars"] = response.chars().count().into();
    logger.log("llm_response", fields.clone());
    match extract(&response).and_then(|v| normalize(&v, mode)) {
        Ok(summary) => Ok(StepOutcome::Done(summary)),
        Err(error) => {
            let retry = state.parse_attempt < 1;
            fields["error"] = error.to_string().into();
            fields["will_retry"] = retry.into();
            fields["retry_kind"] = if retry {
                "parse_correction".into()
            } else {
                Value::Null
            };
            fields["response_preview"] =
                crate::collect::prompts::preview(&response, 400).into();
            let normalized = response.trim();
            fields["response_tail_preview"] =
                if normalized.chars().count() > 400 {
                    format!(
                        "...{}",
                        normalized
                            .chars()
                            .skip(normalized.chars().count() - 397)
                            .collect::<String>()
                            .trim_start()
                    )
                } else {
                    normalized.into()
                }
                .into();
            logger.log("llm_parse_error", fields);
            if !retry {
                return Err(format!(
                    "{}: invalid structured summary response: {error}",
                    context.label
                )
                .into());
            }
            state.parse_attempt += 1;
            state.transport_attempt = 0;
            state.current_prompt = crate::collect::prompts::retry(
                &state.original_prompt,
                &response,
                mode,
                &format!("{}://request/{id}", context.phase),
            );
            Ok(StepOutcome::Retry {
                delay: Duration::ZERO,
                state,
            })
        }
    }
}

#[cfg(test)]
pub fn request(
    client: &Client<'_>,
    prompt: &str,
    mode: Mode,
    context: &Context<'_>,
    logger: &Logger,
) -> crate::Result<Summary> {
    let mut state = RequestState::new(prompt);
    loop {
        match step(client, state, mode, context, logger)? {
            StepOutcome::Done(summary) => return Ok(summary),
            StepOutcome::Retry { delay, state: next } => {
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
                state = next;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_dump_core::config::{AiConfig, LoggingConfig};
    use std::io::Write as _;
    use std::net::TcpListener;

    #[test]
    fn request_recovers_from_429_retry_after_and_dropped_body_with_log() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            for attempt in 1..=3 {
                let (mut stream, _) = listener.accept().unwrap();
                crate::collect::llm::drain_http_request(&mut stream);
                match attempt {
                    1 => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0.05\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                        );
                    }
                    2 => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{\"choices\":",
                        );
                    }
                    _ => {
                        let content = r#"{"requests":["ok"],"decisions":[],"outcomes":[]}"#;
                        let body = json!({
                            "choices": [{"message": {"content": content}}]
                        })
                        .to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                }
            }
        });

        let base = std::env::temp_dir()
            .join(format!("agent-dump-summary-test-{}", uuid::Uuid::new_v4()));
        let log_path = base.join("collect.jsonl");
        let ai = AiConfig {
            provider: "openai".into(),
            base_url: format!("http://{addr}/v1"),
            model: "fixture".into(),
            api_key: "secret".into(),
            reasoning: "default".into(),
            extra_body: Value::Object(serde_json::Map::new()),
        };
        let client = Client::new(&ai, 5, 1);
        let logger = Logger::new(
            LoggingConfig {
                enabled: true,
                path: log_path.clone(),
            },
            false,
        );
        let result = request(
            &client,
            "prompt",
            Mode::Pm,
            &Context {
                label: "codex://s1 chunk 1/1".into(),
                phase: "chunk_summary",
                uri: Some("codex://s1"),
                chunk: Some(1),
                chunks: Some(1),
            },
            &logger,
        )
        .unwrap();
        drop(logger);
        server.join().unwrap();

        assert_eq!(result["requests"], json!(["ok"]));
        let lines: Vec<Value> = std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let errors: Vec<&Value> = lines
            .iter()
            .filter(|v| v["event"] == "llm_request_error")
            .collect();
        assert_eq!(errors.len(), 2);
        assert!(errors.iter().all(|e| e["will_retry"] == true));
        assert!(errors.iter().all(|e| {
            e["transport_attempt_limit"]
                == json!(crate::collect::llm::TRANSPORT_ATTEMPT_LIMIT)
        }));
        let _ = std::fs::remove_dir_all(&base);
    }
}
