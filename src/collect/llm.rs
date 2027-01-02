use crate::collect::model::Mode;
use agent_dump_core::compat::json as compat_json;
use agent_dump_core::config::AiConfig;
use agent_dump_core::output::i18n::t;
use agent_dump_core::output::render;
use serde_json::{Value, json};
use std::fmt;
use std::io::Read;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::Duration;

pub const TRANSPORT_ATTEMPT_LIMIT: usize = 5;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);
const BACKOFF_BASE_MS: [u64; 4] = [150, 350, 800, 1800];
const REJECTED_ENABLE_THINKING: u8 = 1 << 0;
const REJECTED_TEMPERATURE: u8 = 1 << 1;
const REJECTED_MAX_TOKENS: u8 = 1 << 2;

fn rejected_bit(param: &str) -> u8 {
    match param {
        "enable_thinking" => REJECTED_ENABLE_THINKING,
        "temperature" => REJECTED_TEMPERATURE,
        "max_tokens" => REJECTED_MAX_TOKENS,
        _ => 0,
    }
}

#[derive(Debug)]
pub struct RequestError {
    message: String,
    pub retryable: bool,
    pub retry_after: Option<Duration>,
    rejected: Option<&'static str>,
}
impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for RequestError {}

const fn error(message: String, retryable: bool) -> RequestError {
    RequestError {
        message,
        retryable,
        retry_after: None,
        rejected: None,
    }
}

const fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

fn parse_retry_after(value: &str) -> Option<Duration> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(seconds) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(
            seconds.min(MAX_RETRY_AFTER.as_secs()),
        ));
    }
    if let Ok(seconds) = trimmed.parse::<f64>()
        && seconds.is_finite()
        && seconds >= 0.0
    {
        return Some(Duration::from_secs_f64(
            seconds.min(MAX_RETRY_AFTER.as_secs_f64()),
        ));
    }
    let target = jiff::fmt::rfc2822::DateTimeParser::new()
        .parse_timestamp(trimmed)
        .ok()?;
    let delta = target.duration_since(jiff::Timestamp::now());
    if delta.is_negative() {
        Some(Duration::ZERO)
    } else {
        Duration::try_from(delta)
            .ok()
            .map(|duration| duration.min(MAX_RETRY_AFTER))
    }
}

fn next_jitter_ms(max_ms: u64) -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    if max_ms == 0 {
        return 0;
    }
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let time_mix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_nanos() & u128::from(u64::MAX))
                .unwrap_or(0)
        });
    let mut x = seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ time_mix;
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    x % (max_ms + 1)
}

fn compute_retry_delay(
    retry_index: usize,
    retry_after: Option<Duration>,
    timeout: Duration,
    jitter_fn: impl FnOnce(u64) -> u64,
) -> Duration {
    let cap = MAX_RETRY_AFTER.min(timeout.max(Duration::from_secs(1)));
    if let Some(delay) = retry_after {
        if delay.is_zero() {
            return Duration::ZERO;
        }
        // Spread concurrent workers waking after a shared Retry-After window.
        let delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        let max_jitter = (delay_ms / 4).clamp(50, 500);
        return delay
            .saturating_add(Duration::from_millis(jitter_fn(max_jitter)))
            .min(cap);
    }
    let base_ms = BACKOFF_BASE_MS[retry_index.min(BACKOFF_BASE_MS.len() - 1)];
    let jitter_ms = jitter_fn(base_ms / 4);
    Duration::from_millis(base_ms.saturating_add(jitter_ms)).min(cap)
}

pub fn schema(mode: Mode) -> Value {
    let fields = mode.fields();
    let properties: serde_json::Map<_, _> = fields
        .iter()
        .map(|field| {
            (
                (*field).into(),
                json!({"type":"array", "items":{"type":"string"}, "maxItems":12}),
            )
        })
        .collect();
    json!({
        "name": "collect_summary",
        "schema": {
            "type": "object",
            "properties": properties,
            "required": fields,
            "additionalProperties": false
        },
        "strict": true
    })
}

pub struct Client<'a> {
    pub config: &'a AiConfig,
    timeout: Duration,
    agent: ureq::Agent,
    // Remembers OpenAI params already rejected with HTTP 4xx across workers.
    rejected_params: AtomicU8,
}

impl<'a> Client<'a> {
    pub fn new(config: &'a AiConfig, timeout: u64, concurrency: usize) -> Self {
        let global = Duration::from_secs(timeout.max(1));
        let idle = concurrency.max(1);
        Self {
            config,
            timeout: global,
            rejected_params: AtomicU8::new(0),
            agent: ureq::Agent::new_with_config(
                ureq::Agent::config_builder()
                    .timeout_global(Some(global))
                    .timeout_connect(Some(global.min(Duration::from_secs(15))))
                    .timeout_send_request(Some(
                        global.min(Duration::from_secs(15)),
                    ))
                    .timeout_send_body(Some(
                        global.min(Duration::from_secs(30)),
                    ))
                    .timeout_recv_response(Some(global))
                    .timeout_recv_body(Some(
                        global.min(Duration::from_secs(30)),
                    ))
                    .max_redirects(0)
                    .http_status_as_error(false)
                    .max_idle_connections(idle)
                    .max_idle_connections_per_host(idle)
                    .build(),
            ),
        }
    }

    pub fn retry_delay(
        &self,
        retry_index: usize,
        retry_after: Option<Duration>,
    ) -> Duration {
        compute_retry_delay(
            retry_index,
            retry_after,
            self.timeout,
            next_jitter_ms,
        )
    }

    pub fn request(
        &self,
        prompt: &str,
        structured: Option<Mode>,
    ) -> Result<String, RequestError> {
        content(self.config, &respond(self, prompt, structured)?)
    }
}

fn respond(
    client: &Client<'_>,
    prompt: &str,
    structured: Option<Mode>,
) -> Result<Value, RequestError> {
    let config = client.config;
    let system = include_str!("../../resources/prompts/system.txt");
    let openai = config.provider == "openai";
    let mut payload = if openai {
        json!({
            "model": config.model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": prompt}
            ],
            "temperature": 0.2
        })
    } else {
        json!({
            "model": config.model,
            "max_tokens": 4096,
            "system": system,
            "messages": [{"role": "user", "content": prompt}]
        })
    };
    if config.reasoning == "off" {
        if openai {
            payload["enable_thinking"] = false.into();
        } else {
            payload["thinking"] = json!({"type":"disabled"});
        }
    }
    if let Some(mode) = structured
        && openai
    {
        payload["max_tokens"] = 4096.into();
        payload["response_format"] =
            json!({"type":"json_schema", "json_schema":schema(mode)});
    }
    merge(&mut payload, &config.extra_body);
    loop {
        if openai {
            apply_rejected_mask(
                &mut payload,
                &config.extra_body,
                client.rejected_params.load(Ordering::Relaxed),
            );
        }
        let result = post(client, &payload);
        let retry = match &result {
            Err(error) if openai => error.rejected.is_some_and(|param| {
                if config.extra_body.get(param).is_some() {
                    return false;
                }
                let dropped = drop_rejected(&mut payload, param);
                if dropped {
                    let bit = rejected_bit(param);
                    if bit != 0 {
                        client.rejected_params.fetch_or(bit, Ordering::Relaxed);
                    }
                }
                dropped
            }),
            _ => false,
        };
        if !retry {
            return result;
        }
    }
}

fn merge(target: &mut Value, source: &Value) {
    if let (Value::Object(target), Value::Object(source)) = (target, source) {
        for (key, value) in source {
            match target.get_mut(key) {
                Some(slot) if slot.is_object() && value.is_object() => {
                    merge(slot, value);
                }
                _ => {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
    }
}

fn apply_rejected_mask(payload: &mut Value, extra_body: &Value, mask: u8) {
    if mask == 0 {
        return;
    }
    for (bit, param) in [
        (REJECTED_ENABLE_THINKING, "enable_thinking"),
        (REJECTED_TEMPERATURE, "temperature"),
        (REJECTED_MAX_TOKENS, "max_tokens"),
    ] {
        if (mask & bit) != 0 && extra_body.get(param).is_none() {
            drop_rejected(payload, param);
        }
    }
}

fn drop_rejected(payload: &mut Value, param: &str) -> bool {
    let payload = payload.as_object_mut().unwrap();
    let Some(value) = payload.shift_remove(param) else {
        return false;
    };
    if param == "max_tokens" {
        payload.insert("max_completion_tokens".into(), value);
    }
    true
}

fn content(
    config: &AiConfig,
    response: &Value,
) -> Result<String, RequestError> {
    let provider = if config.provider == "openai" {
        "OpenAI"
    } else {
        "Anthropic"
    };
    let content = if config.provider == "openai" {
        response
            .get("choices")
            .and_then(|v| v.get(0))
            .and_then(|v| v.get("message"))
            .and_then(|v| v.get("content"))
    } else {
        response
            .get("content")
            .and_then(Value::as_array)
            .and_then(|blocks| blocks.iter().find_map(|v| v.get("text")))
    };
    let content = content.ok_or_else(|| {
        error(format!("{provider} API response missing content"), false)
    })?;
    let content = content
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            error(format!("{provider} API returned empty content"), false)
        })?;
    Ok(content.into())
}

fn post(client: &Client<'_>, payload: &Value) -> Result<Value, RequestError> {
    let config = client.config;
    let provider = if config.provider == "openai" {
        "OpenAI"
    } else {
        "Anthropic"
    };
    let endpoint = if config.provider == "openai" {
        "chat/completions"
    } else {
        "messages"
    };
    let mut url = url::Url::parse(&format!(
        "{}/{endpoint}",
        config.base_url.trim_end_matches('/')
    ))
    .map_err(|e| error(format!("{provider} API request failed: {e}"), false))?;
    let origin = url.origin();
    let mut get = false;
    let mut credentials = true;
    for redirects in 0..=10 {
        let mut builder = if get {
            client.agent.get(url.as_str()).force_send_body()
        } else {
            client.agent.post(url.as_str())
        };
        if !get {
            builder = builder.header("Content-Type", "application/json");
        }
        if credentials {
            if config.provider == "openai" {
                builder = builder.header(
                    "Authorization",
                    format!("Bearer {}", config.api_key),
                );
            } else {
                builder = builder
                    .header("x-api-key", &config.api_key)
                    .header("anthropic-version", "2023-06-01");
            }
        } else if config.provider == "anthropic" {
            builder = builder.header("anthropic-version", "2023-06-01");
        }
        let mut response = if get {
            builder.send_empty()
        } else {
            builder.send_json(payload)
        }
        .map_err(|e| {
            error(
                format!(
                    "{provider} API request failed: {}",
                    if matches!(e, ureq::Error::Timeout(_)) {
                        "timed out".into()
                    } else {
                        render::safe_line(&e.to_string())
                    }
                ),
                true,
            )
        })?;
        let status = response.status().as_u16();
        if (matches!(status, 301..=303) || (get && matches!(status, 307 | 308)))
            && let Some(location) = response
                .headers()
                .get("location")
                .and_then(|s| s.to_str().ok())
        {
            if redirects == 10 {
                return Err(error(
                    format!("{provider} API HTTP {status}"),
                    false,
                ));
            }
            let next = url.join(location).map_err(|e| {
                error(format!("{provider} API request failed: {e}"), false)
            })?;
            if !matches!(next.scheme(), "http" | "https") {
                return Err(error(
                    format!("{provider} API HTTP {status}"),
                    false,
                ));
            }
            credentials &= next.origin() == origin;
            url = next;
            get = true;
            continue;
        }
        let successful = status < 400 && !matches!(status, 300..=399);
        let retryable_status = is_retryable_status(status);
        let retry_after = retryable_status
            .then(|| {
                response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_retry_after)
            })
            .flatten();
        let limit = if successful { 256 * 1024 } else { 4 * 1024 };
        let too_large = || {
            error(
                if successful {
                    format!("{provider} API response exceeded {limit} bytes")
                } else {
                    format!(
                        "{provider} API HTTP {status}: response body exceeded {limit} bytes"
                    )
                },
                false,
            )
        };
        if response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .is_some_and(|n| n > limit)
        {
            return Err(too_large());
        }
        let mut bytes = Vec::new();
        if let Err(e) = response
            .body_mut()
            .as_reader()
            .take(limit + 1)
            .read_to_end(&mut bytes)
        {
            return Err(if successful {
                error(
                    format!(
                        "{provider} API request failed: {}",
                        render::safe_line(&e.to_string())
                    ),
                    true,
                )
            } else {
                let mut failure = error(
                    format!(
                        "{provider} API HTTP {status}: response body unavailable"
                    ),
                    retryable_status,
                );
                failure.retry_after = retry_after;
                failure
            });
        }
        if bytes.len() as u64 > limit {
            return Err(too_large());
        }
        if !successful {
            let mut failure = error(
                format!("{provider} API HTTP {status}"),
                retryable_status,
            );
            failure.retry_after = retry_after;
            if (400..500).contains(&status)
                && let Ok(data) = serde_json::from_slice::<Value>(&bytes)
            {
                let param = data["error"]["param"].as_str().unwrap_or("");
                let message = data["error"]["message"]
                    .as_str()
                    .unwrap_or("")
                    .to_lowercase();
                failure.rejected =
                    ["enable_thinking", "temperature", "max_tokens"]
                        .into_iter()
                        .find(|name| {
                            param == *name
                                || (message.contains(name)
                                    && [
                                        "unrecognized request argument",
                                        "unknown parameter",
                                        "unsupported parameter",
                                        "unexpected keyword argument",
                                        "extra inputs are not permitted",
                                    ]
                                    .iter()
                                    .any(|s| message.contains(s)))
                        });
            }
            return Err(failure);
        }
        return compat_json::from_slice(&bytes)
            .map_err(|e| error(e.to_string(), false));
    }
    unreachable!()
}

pub fn summary(
    client: &Client<'_>,
    prompt: &str,
    zh: bool,
) -> crate::Result<String> {
    let config = client.config;
    let mut attempt = 0;
    let response = loop {
        match respond(client, prompt, None) {
            Ok(response) => break response,
            Err(error)
                if error.retryable && attempt + 1 < TRANSPORT_ATTEMPT_LIMIT =>
            {
                let delay = client.retry_delay(attempt, error.retry_after);
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
                attempt += 1;
            }
            Err(error) => return Err(error.into()),
        }
    };
    let (provider, reason) = if config.provider == "openai" {
        (
            "OpenAI",
            (response["choices"][0]["finish_reason"] == "length")
                .then_some("finish_reason=length"),
        )
    } else {
        (
            "Anthropic",
            (response["stop_reason"] == "max_tokens")
                .then_some("stop_reason=max_tokens"),
        )
    };
    if let Some(reason) = reason {
        return Err(t(
            "LLM_RESPONSE_TRUNCATED",
            zh,
            &[("provider", provider.into()), ("reason", reason.into())],
        )
        .into());
    }
    Ok(content(config, &response)?)
}

#[cfg(test)]
pub(super) fn drain_http_request(stream: &mut std::net::TcpStream) {
    let mut buf = [0u8; 4096];
    let mut data = Vec::new();
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    while let Ok(n) = stream.read(&mut buf) {
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&data[..pos]);
            let content_len = headers
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if data.len() >= pos + 4 + content_len {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    fn test_config(base_url: String) -> AiConfig {
        AiConfig {
            provider: "openai".into(),
            base_url,
            model: "fixture-model".into(),
            api_key: "fixture-secret".into(),
            reasoning: "default".into(),
            extra_body: Value::Object(serde_json::Map::new()),
        }
    }

    #[test]
    fn parse_retry_after_handles_seconds_floats_dates_and_caps() {
        assert_eq!(parse_retry_after("0"), Some(Duration::ZERO));
        assert_eq!(parse_retry_after("2"), Some(Duration::from_secs(2)));
        assert_eq!(parse_retry_after("9999"), Some(MAX_RETRY_AFTER));
        assert_eq!(parse_retry_after("0.25"), Some(Duration::from_millis(250)));
        assert_eq!(parse_retry_after("1e30"), Some(MAX_RETRY_AFTER));
        assert_eq!(parse_retry_after("-1"), None);
        assert_eq!(parse_retry_after("invalid"), None);
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn retry_delay_respects_retry_after_and_exponential_backoff_bounds() {
        let timeout = Duration::from_secs(90);
        assert_eq!(
            compute_retry_delay(
                0,
                Some(Duration::from_millis(250)),
                timeout,
                |_| 20
            ),
            Duration::from_millis(270)
        );
        assert_eq!(
            compute_retry_delay(0, Some(Duration::ZERO), timeout, |_| 50),
            Duration::ZERO
        );
        assert_eq!(
            compute_retry_delay(
                0,
                Some(Duration::from_secs(60)),
                Duration::from_secs(5),
                |_| 0
            ),
            Duration::from_secs(5)
        );
        let d0 = compute_retry_delay(0, None, timeout, |_| 0);
        let d1 = compute_retry_delay(1, None, timeout, |_| 0);
        let d2 = compute_retry_delay(2, None, timeout, |_| 0);
        let d3 = compute_retry_delay(3, None, timeout, |_| 0);
        assert!(d0 < d1 && d1 < d2 && d2 < d3);
        assert_eq!(d0, Duration::from_millis(150));
        assert_eq!(d3, Duration::from_millis(1800));
    }

    #[test]
    fn summary_recovers_from_429_retry_after_503_and_dropped_tcp() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let server_calls = Arc::clone(&calls);

        let server = std::thread::spawn(move || {
            for attempt in 1..=4 {
                let (mut stream, _) = listener.accept().unwrap();
                drain_http_request(&mut stream);
                server_calls.fetch_add(1, Ordering::SeqCst);
                match attempt {
                    1 => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0.1\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                        );
                    }
                    2 => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                        );
                    }
                    3 => {
                        // Drop TCP mid-body after claiming a 100-byte response.
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{\"choices\":",
                        );
                    }
                    _ => {
                        let body = r##"{"choices":[{"message":{"content":"# Recovered"}}]}"##;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                }
            }
        });

        let config = test_config(format!("http://{addr}/v1"));
        let client = Client::new(&config, 5, 1);
        let started = std::time::Instant::now();
        let result = summary(&client, "hello", false).unwrap();
        let elapsed = started.elapsed();
        server.join().unwrap();

        assert_eq!(result, "# Recovered");
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert!(elapsed >= Duration::from_millis(200));
    }

    #[test]
    fn summary_recovers_from_stalled_socket_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let (mut stalled, _) = listener.accept().unwrap();
            drain_http_request(&mut stalled);
            let _ = stalled.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 200\r\nConnection: close\r\n\r\n{\"partial\":",
            );
            let (mut ok, _) = listener.accept().unwrap();
            drain_http_request(&mut ok);
            let body = r##"{"choices":[{"message":{"content":"# Unstuck"}}]}"##;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = ok.write_all(resp.as_bytes());
            drop(stalled);
        });

        let config = test_config(format!("http://{addr}/v1"));
        let client = Client::new(&config, 1, 1);
        let result = summary(&client, "hello", false).unwrap();
        server.join().unwrap();

        assert_eq!(result, "# Unstuck");
    }

    #[test]
    fn client_caches_rejected_openai_params_across_requests() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let bad_requests = Arc::new(AtomicUsize::new(0));
        let total_requests = Arc::new(AtomicUsize::new(0));
        let srv_bad = Arc::clone(&bad_requests);
        let srv_total = Arc::clone(&total_requests);

        let server = std::thread::spawn(move || {
            // 3 initial 400 rejections + 3 successful calls (one per client.request)
            for _ in 0..6 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let mut data = Vec::new();
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    data.extend_from_slice(&buf[..n]);
                    if let Some(pos) =
                        data.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let headers = String::from_utf8_lossy(&data[..pos]);
                        let content_len = headers
                            .lines()
                            .find_map(|line| {
                                let (k, v) = line.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if data.len() >= pos + 4 + content_len {
                            break;
                        }
                    }
                }
                srv_total.fetch_add(1, Ordering::SeqCst);
                let pos =
                    data.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                let body: Value =
                    serde_json::from_slice(&data[pos + 4..]).unwrap();
                let rejected = ["enable_thinking", "temperature", "max_tokens"]
                    .into_iter()
                    .find(|p| body.get(*p).is_some());
                if let Some(param) = rejected {
                    srv_bad.fetch_add(1, Ordering::SeqCst);
                    let err = json!({
                        "error": {
                            "param": param,
                            "message": format!("Unsupported parameter: {param}")
                        }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err}",
                        err.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else {
                    assert!(body.get("max_completion_tokens").is_some());
                    let ok = json!({
                        "choices": [{"message": {"content": r#"{"requests":["ok"]}"#}}]
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok}",
                        ok.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        });

        let mut config = test_config(format!("http://{addr}/v1"));
        config.reasoning = "off".into();
        let client = Client::new(&config, 5, 2);
        for _ in 0..3 {
            let out = client.request("hi", Some(Mode::Pm)).unwrap();
            assert!(out.contains("ok"));
        }
        server.join().unwrap();

        assert_eq!(bad_requests.load(Ordering::SeqCst), 3);
        assert_eq!(total_requests.load(Ordering::SeqCst), 6);
    }
}
