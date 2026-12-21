use crate::date_input;
use crate::workflows::list as list_workflow;
use crate::workflows::uri as uri_workflow;
use agent_dump_core::output::formats::OutputFormat;
use agent_dump_core::output::i18n;
use agent_dump_core::query::read::{Options as ReadOptions, Order, Request};
use agent_dump_core::query::scanner::WindowScope;
use agent_dump_core::query::{self, Query, TimeField, text as query_text};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::io::{self, BufRead, Write};

const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-06-18"];

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;

#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(JSONRPC_INVALID_PARAMS, message)
    }
}

pub fn run(
    zh: bool,
    input: &mut impl BufRead,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    let mut cache = uri_workflow::SessionCache::default();
    let mut line = String::new();
    loop {
        line.clear();
        let read = input.read_line(&mut line)?;
        if read == 0 {
            return Ok(true);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(response) = handle_line(trimmed, &mut cache, zh, warnings)
            && let Err(error) = write_response(out, &response)
        {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return Ok(true);
            }
            return Err(error.into());
        }
    }
}

fn write_response(out: &mut impl Write, response: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *out, response)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn handle_line(
    line: &str,
    cache: &mut uri_workflow::SessionCache,
    zh: bool,
    warnings: &mut impl Write,
) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(error) => {
            return Some(error_response(
                &Value::Null,
                JSONRPC_PARSE_ERROR,
                &format!("Parse error: {error}"),
            ));
        }
    };
    let Some(object) = message.as_object() else {
        return Some(error_response(
            &Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: expected a JSON object",
        ));
    };
    let id = match object.get("id") {
        None => None,
        Some(value) if is_valid_id(value) => Some(value),
        Some(_) => {
            return Some(error_response(
                &Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: id must be a string, number, or null",
            ));
        }
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(error_response(
            id.unwrap_or(&Value::Null),
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: jsonrpc must be \"2.0\"",
        ));
    }
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Some(error_response(
            id.unwrap_or(&Value::Null),
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: method must be a string",
        ));
    };
    if method == "notifications/initialized" {
        return None;
    }
    let id = id?;
    let params = object.get("params");
    match dispatch_method(method, params, cache, zh, warnings) {
        Ok(result) => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        })),
        Err(error) => Some(error_response(id, error.code, &error.message)),
    }
}

const fn is_valid_id(value: &Value) -> bool {
    matches!(value, Value::Null | Value::Number(_) | Value::String(_))
}

fn error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

fn dispatch_method(
    method: &str,
    params: Option<&Value>,
    cache: &mut uri_workflow::SessionCache,
    zh: bool,
    warnings: &mut impl Write,
) -> std::result::Result<Value, RpcError> {
    match method {
        "initialize" => handle_initialize(params),
        "ping" => {
            optional_object_params(params)?;
            Ok(json!({}))
        }
        "tools/list" => {
            optional_object_params(params)?;
            Ok(json!({ "tools": tool_definitions() }))
        }
        "tools/call" => handle_tool_call(params, cache, zh, warnings),
        _ => Err(RpcError::new(
            JSONRPC_METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
        )),
    }
}

fn optional_object_params(
    params: Option<&Value>,
) -> std::result::Result<Option<&Map<String, Value>>, RpcError> {
    match params {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => Err(RpcError::invalid_params("params must be an object")),
    }
}

fn handle_initialize(
    params: Option<&Value>,
) -> std::result::Result<Value, RpcError> {
    let params = optional_object_params(params)?;
    let protocol_version =
        match params.and_then(|map| map.get("protocolVersion")) {
            None | Some(Value::Null) => DEFAULT_PROTOCOL_VERSION,
            Some(Value::String(requested)) => {
                if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested.as_str()) {
                    requested.as_str()
                } else {
                    DEFAULT_PROTOCOL_VERSION
                }
            }
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "protocolVersion must be a string",
                ));
            }
        };
    Ok(json!({
        "protocolVersion": protocol_version,
        "capabilities": {
            "tools": {}
        },
        "serverInfo": {
            "name": "agent-dump",
            "version": env!("CARGO_PKG_VERSION")
        }
    }))
}

fn handle_tool_call(
    params: Option<&Value>,
    cache: &mut uri_workflow::SessionCache,
    zh: bool,
    warnings: &mut impl Write,
) -> std::result::Result<Value, RpcError> {
    let Some(map) = params.and_then(Value::as_object) else {
        return Err(RpcError::invalid_params("params must be an object"));
    };
    let Some(name) = map.get("name").and_then(Value::as_str) else {
        return Err(RpcError::invalid_params("name must be a string"));
    };
    let arguments = match map.get("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(Value::Object(obj)) => Value::Object(obj.clone()),
        Some(_) => {
            return Err(RpcError::invalid_params(
                "arguments must be an object",
            ));
        }
    };
    match name {
        "list_sessions" => Ok(call_list_sessions(arguments, zh, warnings)),
        "search_sessions" => Ok(call_search_sessions(arguments, zh, warnings)),
        "head_session" => Ok(call_head_session(arguments, zh, warnings)),
        "read_session_page" => {
            Ok(call_read_session_page(arguments, cache, zh, warnings))
        }
        "get_message_context" => {
            Ok(call_get_message_context(arguments, cache, zh, warnings))
        }
        _ => Err(RpcError::invalid_params(format!("Unknown tool: {name}"))),
    }
}

fn tool_definitions() -> Vec<Value> {
    let read_only = json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    });
    let indexed_read = json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    });
    vec![
        json!({
            "name": "list_sessions",
            "description": "List local AI coding sessions across supported providers (keyword queries may update agent-dump's own local search index). Never modifies Provider source data.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "days": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Lookback days (default: 7 when since/until are omitted)."
                    },
                    "since": {
                        "type": "string",
                        "description": "Start date (YYYY-MM-DD or YYYYMMDD); overrides days."
                    },
                    "until": {
                        "type": "string",
                        "description": "End date (YYYY-MM-DD or YYYYMMDD); when since is omitted, defaults start to the 1st of that month."
                    },
                    "time_field": {
                        "type": "string",
                        "enum": ["updated", "created"],
                        "description": "Time basis for days and since/until (default: updated)."
                    },
                    "query": {
                        "type": "string",
                        "description": "Structured or keyword filter expression (same syntax as CLI --query)."
                    },
                    "provider": {
                        "type": "string",
                        "description": "Filter by provider name or comma-separated provider names (e.g. codex, claude)."
                    },
                    "path": {
                        "type": "string",
                        "description": "Filter sessions by working directory path."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Maximum number of sessions to return."
                    }
                }
            },
            "annotations": indexed_read
        }),
        json!({
            "name": "search_sessions",
            "description": "Full-text search across local AI coding sessions (may update agent-dump's own local search index). Never modifies Provider source data.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["terms"],
                "properties": {
                    "terms": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Whitespace-separated search terms; all terms must match (case-insensitive)."
                    },
                    "days": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Lookback days (default: 7 when since/until are omitted)."
                    },
                    "since": {
                        "type": "string",
                        "description": "Start date (YYYY-MM-DD or YYYYMMDD); overrides days."
                    },
                    "until": {
                        "type": "string",
                        "description": "End date (YYYY-MM-DD or YYYYMMDD); when since is omitted, defaults start to the 1st of that month."
                    },
                    "time_field": {
                        "type": "string",
                        "enum": ["updated", "created"],
                        "description": "Time basis for days and since/until (default: updated)."
                    },
                    "query": {
                        "type": "string",
                        "description": "Additional structured filter expression (e.g. role:user)."
                    },
                    "provider": {
                        "type": "string",
                        "description": "Filter by provider name or comma-separated provider names."
                    },
                    "path": {
                        "type": "string",
                        "description": "Filter sessions by working directory path."
                    },
                    "locate": {
                        "type": "boolean",
                        "description": "Include per-message locators and snippets for each matched session (default: false)."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Maximum number of sessions to return."
                    }
                }
            },
            "annotations": indexed_read
        }),
        json!({
            "name": "head_session",
            "description": "Read lightweight metadata for a single session URI without reading the full transcript. Never modifies Provider source data.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["uri"],
                "properties": {
                    "uri": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Session URI (e.g. codex://<id>, claude://<id>)."
                    }
                }
            },
            "annotations": read_only
        }),
        json!({
            "name": "read_session_page",
            "description": "Read a bounded page of messages from a session URI with cursor pagination. Never modifies Provider source data.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["uri"],
                "properties": {
                    "uri": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Session URI (e.g. codex://<id>)."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "description": "Maximum messages per page (1..100; default: 20). Cannot be combined with cursor."
                    },
                    "max_chars": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100_000,
                        "description": "Message-text character budget per page (1..100000; default: 12000). Cannot be combined with cursor."
                    },
                    "order": {
                        "type": "string",
                        "enum": ["asc", "desc"],
                        "description": "Message order: asc (oldest first) or desc (newest first, default). Cannot be combined with cursor."
                    },
                    "role": {
                        "type": "string",
                        "description": "Filter by one normalized role (e.g. user, assistant). Cannot be combined with cursor."
                    },
                    "match": {
                        "type": "string",
                        "description": "Case-insensitive literal phrase filter. Cannot be combined with cursor."
                    },
                    "since": {
                        "type": "string",
                        "description": "Start local date (YYYY-MM-DD or YYYYMMDD) for visible text spans. Cannot be combined with details or cursor."
                    },
                    "until": {
                        "type": "string",
                        "description": "End local date (YYYY-MM-DD or YYYYMMDD) for visible text spans. Cannot be combined with details or cursor."
                    },
                    "details": {
                        "type": "boolean",
                        "description": "Include reasoning, plans, and tool details (default: false). Cannot be combined with since/until or cursor."
                    },
                    "cursor": {
                        "type": "string",
                        "description": "Opaque cursor from a previous read_session_page response (data.next_cursor). Must not be combined with selection or budget options."
                    }
                }
            },
            "annotations": read_only
        }),
        json!({
            "name": "get_message_context",
            "description": "Read surrounding message context for a message locator returned by search_sessions(locate=true) or read_session_page. Never modifies Provider source data.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["uri", "locator"],
                "properties": {
                    "uri": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Session URI (e.g. codex://<id>)."
                    },
                    "locator": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Message locator (<revision>:<position>) from search_sessions or read_session_page."
                    },
                    "before": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Number of messages before the target message (default: 3)."
                    },
                    "after": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Number of messages after the target message (default: 3)."
                    }
                }
            },
            "annotations": read_only
        }),
    ]
}

fn tool_result(payload: &Value, is_error: bool) -> Value {
    let text = serde_json::to_string(payload).unwrap_or_else(|_| "{}".into());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": payload,
        "isError": is_error,
    })
}

fn tool_error(kind: &str, code: &str, message: impl Into<String>) -> Value {
    tool_result(
        &json!({
            "schema_version": 1,
            "kind": kind,
            "status": "error",
            "error": code,
            "message": message.into(),
        }),
        true,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    days: Option<i64>,
    since: Option<String>,
    until: Option<String>,
    time_field: Option<String>,
    query: Option<String>,
    provider: Option<String>,
    path: Option<String>,
    limit: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    terms: String,
    days: Option<i64>,
    since: Option<String>,
    until: Option<String>,
    time_field: Option<String>,
    query: Option<String>,
    provider: Option<String>,
    path: Option<String>,
    locate: Option<bool>,
    limit: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeadArgs {
    uri: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    uri: String,
    limit: Option<i64>,
    max_chars: Option<i64>,
    order: Option<String>,
    role: Option<String>,
    #[serde(rename = "match")]
    read_match: Option<String>,
    since: Option<String>,
    until: Option<String>,
    details: Option<bool>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextArgs {
    uri: String,
    locator: String,
    before: Option<i64>,
    after: Option<i64>,
}

fn resolve_scope(
    days: Option<i64>,
    since: Option<&str>,
    until: Option<&str>,
    zh: bool,
) -> std::result::Result<WindowScope, String> {
    if let Some(days) = days {
        let valid =
            date_input::is_valid_days(days).map_err(|e| e.to_string())?;
        if !valid {
            return Err(i18n::t(
                "CLI_DAYS_INVALID",
                zh,
                &[("value", days.to_string())],
            ));
        }
    }
    if let Some((start, end)) = date_input::optional_range(since, until, zh)
        .map_err(|e| e.to_string())?
    {
        return Ok(WindowScope::Range(start, end));
    }
    Ok(WindowScope::Days(days.unwrap_or(7)))
}

struct QueryInputs<'a> {
    raw_query: Option<&'a str>,
    provider: Option<&'a str>,
    path: Option<&'a str>,
    limit: Option<i64>,
    time_field: Option<&'a str>,
    terms: Option<&'a str>,
}

fn build_query(
    inputs: &QueryInputs<'_>,
    zh: bool,
) -> std::result::Result<Query, String> {
    let mut query = match inputs.raw_query {
        Some(raw) => Query::parse(raw, zh).map_err(|e| e.to_string())?,
        None => Query::default(),
    };
    if let Some(raw) = inputs.provider {
        if query.providers.is_some() {
            return Err(i18n::t(
                "QUERY_ERROR_DUPLICATE_FIELD",
                zh,
                &[("field", "provider".into())],
            ));
        }
        query.providers =
            Some(query::parse_providers(raw, zh).map_err(|e| e.to_string())?);
    }
    if let Some(raw) = inputs.path {
        if query.path.is_some() {
            return Err(i18n::t("QUERY_ERROR_DUPLICATE_PATH", zh, &[]));
        }
        if raw.trim().is_empty() {
            return Err(i18n::t("QUERY_ERROR_EMPTY_PATH", zh, &[]));
        }
        query.path = Some(query::project_path(raw).map_err(|e| e.to_string())?);
    }
    if let Some(limit) = inputs.limit {
        if query.limit.is_some() {
            return Err(i18n::t("QUERY_ERROR_DUPLICATE_LIMIT", zh, &[]));
        }
        if limit <= 0 {
            return Err(i18n::t("QUERY_ERROR_LIMIT_NOT_POSITIVE", zh, &[]));
        }
        query.limit =
            Some(usize::try_from(limit).map_err(|_| {
                i18n::t("QUERY_ERROR_LIMIT_TOO_LARGE", zh, &[])
            })?);
    }
    if let Some(field) = inputs.time_field {
        query.time_field = match field {
            "updated" => TimeField::Updated,
            "created" => TimeField::Created,
            other => {
                return Err(format!(
                    "invalid time_field: {other}; expected \"updated\" or \"created\""
                ));
            }
        };
    }
    if let Some(terms) = inputs.terms {
        if query.keyword.is_some() {
            return Err(
                "query must not include keywords when terms is provided; put search keywords in terms"
                    .into(),
            );
        }
        if query_text::normalize(terms).is_empty() {
            return Err(i18n::t("QUERY_ERROR_EMPTY_KEYWORD", zh, &[]));
        }
        query.keyword = Some(terms.to_owned());
        query.mode = query_text::Mode::Terms;
    }
    Ok(query)
}

fn call_list_sessions(
    arguments: Value,
    zh: bool,
    warnings: &mut impl Write,
) -> Value {
    let args: ListArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(error) => {
            return tool_error("list", "invalid_arguments", error.to_string());
        }
    };
    let scope = match resolve_scope(
        args.days,
        args.since.as_deref(),
        args.until.as_deref(),
        zh,
    ) {
        Ok(scope) => scope,
        Err(error) => return tool_error("list", "invalid_arguments", error),
    };
    let query = match build_query(
        &QueryInputs {
            raw_query: args.query.as_deref(),
            provider: args.provider.as_deref(),
            path: args.path.as_deref(),
            limit: args.limit,
            time_field: args.time_field.as_deref(),
            terms: None,
        },
        zh,
    ) {
        Ok(query) => query,
        Err(error) => return tool_error("list", "invalid_arguments", error),
    };
    run_list_tool("list", &query, scope, false, zh, warnings)
}

fn call_search_sessions(
    arguments: Value,
    zh: bool,
    warnings: &mut impl Write,
) -> Value {
    let args: SearchArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(error) => {
            return tool_error(
                "search",
                "invalid_arguments",
                error.to_string(),
            );
        }
    };
    let scope = match resolve_scope(
        args.days,
        args.since.as_deref(),
        args.until.as_deref(),
        zh,
    ) {
        Ok(scope) => scope,
        Err(error) => return tool_error("search", "invalid_arguments", error),
    };
    let query = match build_query(
        &QueryInputs {
            raw_query: args.query.as_deref(),
            provider: args.provider.as_deref(),
            path: args.path.as_deref(),
            limit: args.limit,
            time_field: args.time_field.as_deref(),
            terms: Some(&args.terms),
        },
        zh,
    ) {
        Ok(query) => query,
        Err(error) => return tool_error("search", "invalid_arguments", error),
    };
    run_list_tool(
        "search",
        &query,
        scope,
        args.locate.unwrap_or(false),
        zh,
        warnings,
    )
}

fn run_list_tool(
    kind: &str,
    query: &Query,
    scope: WindowScope,
    locate: bool,
    zh: bool,
    warnings: &mut impl Write,
) -> Value {
    let mut output = Vec::new();
    match list_workflow::run(
        Some(query),
        scope,
        &list_workflow::Options {
            summary: false,
            ignored: (false, false),
            json: true,
            locate,
        },
        zh,
        &mut output,
        warnings,
    ) {
        Ok(success) => match serde_json::from_slice::<Value>(&output) {
            Ok(payload) => tool_result(&payload, !success),
            Err(error) => tool_error(kind, "internal_error", error.to_string()),
        },
        Err(error) => tool_error(kind, "internal_error", error.to_string()),
    }
}

fn call_head_session(
    arguments: Value,
    zh: bool,
    warnings: &mut impl Write,
) -> Value {
    let args: HeadArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(error) => {
            return tool_error("head", "invalid_arguments", error.to_string());
        }
    };
    let operation = uri_workflow::UriOperation {
        uri: args.uri,
        head: true,
        summary: false,
        message: None,
        before: 3,
        after: 3,
        json: true,
        read: None,
        formats: Vec::new(),
        output: None,
        export: agent_dump_core::output::export::ExportOptions::default(),
        open: false,
    };
    run_uri_tool("head", &operation, None, zh, warnings)
}

fn call_read_session_page(
    arguments: Value,
    cache: &mut uri_workflow::SessionCache,
    zh: bool,
    warnings: &mut impl Write,
) -> Value {
    let args: ReadArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(error) => {
            return tool_error("read", "invalid_arguments", error.to_string());
        }
    };
    let request = match build_read_request(&args, zh) {
        Ok(request) => request,
        Err(error) => return tool_error("read", "invalid_arguments", error),
    };
    let operation = uri_workflow::UriOperation {
        uri: args.uri,
        head: false,
        summary: false,
        message: None,
        before: 3,
        after: 3,
        json: true,
        read: Some(uri_workflow::ReadOperation::Page(request)),
        formats: Vec::new(),
        output: None,
        export: agent_dump_core::output::export::ExportOptions::default(),
        open: false,
    };
    run_uri_tool("read", &operation, Some(cache), zh, warnings)
}

fn build_read_request(
    args: &ReadArgs,
    zh: bool,
) -> std::result::Result<Request, String> {
    if let Some(cursor) = &args.cursor {
        let conflicts: Vec<_> = [
            (args.limit.is_some(), "limit"),
            (args.max_chars.is_some(), "max_chars"),
            (args.order.is_some(), "order"),
            (args.role.is_some(), "role"),
            (args.read_match.is_some(), "match"),
            (args.since.is_some(), "since"),
            (args.until.is_some(), "until"),
            (args.details.is_some(), "details"),
        ]
        .into_iter()
        .filter_map(|(present, label)| present.then_some(label))
        .collect();
        if !conflicts.is_empty() {
            return Err(i18n::t(
                "READ_CURSOR_OPTIONS_ERROR",
                zh,
                &[("options", conflicts.join(", "))],
            ));
        }
        return Ok(Request::Continue(cursor.clone()));
    }
    let defaults = ReadOptions::default();
    let limit = match args.limit {
        None => defaults.limit,
        Some(value) if (1..=100).contains(&value) => {
            u32::try_from(value).expect("validated within 1..=100")
        }
        Some(_) => return Err(i18n::t("READ_OPTIONS_INVALID", zh, &[])),
    };
    let max_chars = match args.max_chars {
        None => defaults.max_chars,
        Some(value) if (1..=100_000).contains(&value) => {
            u32::try_from(value).expect("validated within 1..=100000")
        }
        Some(_) => return Err(i18n::t("READ_OPTIONS_INVALID", zh, &[])),
    };
    let order = match args.order.as_deref() {
        None | Some("desc") => Order::Desc,
        Some("asc") => Order::Asc,
        Some(other) => {
            return Err(format!(
                "invalid order: {other}; expected \"asc\" or \"desc\""
            ));
        }
    };
    let details = args.details.unwrap_or(false);
    if details && (args.since.is_some() || args.until.is_some()) {
        let dates: Vec<_> = [
            (args.since.is_some(), "since"),
            (args.until.is_some(), "until"),
        ]
        .into_iter()
        .filter_map(|(present, label)| present.then_some(label))
        .collect();
        return Err(i18n::t(
            "READ_OPTION_CONFLICT",
            zh,
            &[("flag", "details".into()), ("options", dates.join(", "))],
        ));
    }
    let dates = date_input::optional_range(
        args.since.as_deref(),
        args.until.as_deref(),
        zh,
    )
    .map_err(|e| e.to_string())?;
    Ok(Request::Start(ReadOptions {
        limit,
        max_chars,
        order,
        role: args.role.as_deref().map(|s| s.trim().to_lowercase()),
        keyword: args.read_match.clone(),
        details,
        since: dates.map(|(since, _)| since.to_string()),
        until: dates.map(|(_, until)| until.to_string()),
    }))
}

fn call_get_message_context(
    arguments: Value,
    cache: &mut uri_workflow::SessionCache,
    zh: bool,
    warnings: &mut impl Write,
) -> Value {
    let args: ContextArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(error) => {
            return tool_error(
                "context",
                "invalid_arguments",
                error.to_string(),
            );
        }
    };
    let before = match parse_context_count("before", args.before) {
        Ok(value) => value,
        Err(error) => return tool_error("context", "invalid_arguments", error),
    };
    let after = match parse_context_count("after", args.after) {
        Ok(value) => value,
        Err(error) => return tool_error("context", "invalid_arguments", error),
    };
    let operation = uri_workflow::UriOperation {
        uri: args.uri,
        head: false,
        summary: false,
        message: Some(args.locator),
        before,
        after,
        json: true,
        read: None,
        formats: vec![OutputFormat::Print],
        output: None,
        export: agent_dump_core::output::export::ExportOptions::default(),
        open: false,
    };
    run_uri_tool("context", &operation, Some(cache), zh, warnings)
}

fn parse_context_count(
    field: &str,
    value: Option<i64>,
) -> std::result::Result<usize, String> {
    let Some(value) = value else {
        return Ok(3);
    };
    let max = i64::from(u32::MAX);
    if !(0..=max).contains(&value) {
        return Err(format!("{field} must be an integer between 0 and {max}"));
    }
    Ok(usize::try_from(value).expect("validated non-negative u32 range"))
}

fn run_uri_tool(
    kind: &str,
    operation: &uri_workflow::UriOperation,
    cache: Option<&mut uri_workflow::SessionCache>,
    zh: bool,
    warnings: &mut impl Write,
) -> Value {
    let mut output = Vec::new();
    let mut diagnostics = Vec::new();
    let result = match cache {
        Some(cache) => uri_workflow::run_classified_with_cache(
            operation,
            cache,
            zh,
            &mut output,
            &mut diagnostics,
        ),
        None => uri_workflow::run_classified(
            operation,
            zh,
            &mut output,
            &mut diagnostics,
        ),
    };
    match result {
        Ok(uri_workflow::RunOutcome::Succeeded) => {
            let _ = warnings.write_all(&diagnostics);
            match serde_json::from_slice::<Value>(&output) {
                Ok(payload) => tool_result(&payload, false),
                Err(error) => {
                    tool_error(kind, "internal_error", error.to_string())
                }
            }
        }
        Ok(outcome) => {
            let _ = warnings.write_all(&diagnostics);
            let code = match outcome {
                uri_workflow::RunOutcome::InvalidUri => "invalid_uri",
                uri_workflow::RunOutcome::SessionNotFound => {
                    "session_not_found"
                }
                uri_workflow::RunOutcome::LookupFailed => {
                    "provider_lookup_failed"
                }
                uri_workflow::RunOutcome::Failed => "tool_error",
                uri_workflow::RunOutcome::Succeeded => unreachable!(),
            };
            let message =
                String::from_utf8_lossy(&diagnostics).trim().to_owned();
            tool_error(kind, code, message)
        }
        Err(error) => {
            let _ = warnings.write_all(&diagnostics);
            let message = error.to_string();
            let code = classify_uri_error(kind, &message, zh);
            tool_error(kind, code, message)
        }
    }
}

fn classify_uri_error(kind: &str, message: &str, zh: bool) -> &'static str {
    if kind == "read" {
        if message == i18n::t("READ_CURSOR_STALE", zh, &[]) {
            return "stale_cursor";
        }
        if message == i18n::t("READ_CURSOR_INVALID", zh, &[]) {
            return "invalid_cursor";
        }
        if message == i18n::t("READ_OPTIONS_INVALID", zh, &[]) {
            return "invalid_arguments";
        }
    }
    if kind == "context" {
        if message == i18n::t("MESSAGE_LOCATOR_STALE", zh, &[]) {
            return "stale_locator";
        }
        if message == i18n::t("MESSAGE_LOCATOR_INVALID", zh, &[]) {
            return "invalid_locator";
        }
    }
    "tool_error"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn run_session(lines: &[&str]) -> (Vec<Value>, String) {
        let joined = lines.join("\n") + "\n";
        let mut input = Cursor::new(joined.into_bytes());
        let mut out = Vec::new();
        let mut warnings = Vec::new();
        let ok = run(false, &mut input, &mut out, &mut warnings).unwrap();
        assert!(ok);
        let text = String::from_utf8(out).unwrap();
        let responses = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        (responses, String::from_utf8(warnings).unwrap())
    }

    #[test]
    fn handles_initialize_notifications_ping_tools_list_and_errors() {
        let (responses, warnings) = run_session(&[
            "",
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":"p1","method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"unknown/method"}"#,
            r#"{"jsonrpc":"2.0","method":"unknown/notification"}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"no_such_tool","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":"bad"}"#,
            "not valid json",
            r#"{"jsonrpc":"1.0","id":6,"method":"ping"}"#,
        ]);
        assert!(warnings.is_empty());
        assert_eq!(responses.len(), 8);

        assert_eq!(responses[0]["id"], json!(1));
        assert_eq!(responses[0]["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(
            responses[0]["result"]["capabilities"],
            json!({"tools": {}})
        );
        assert_eq!(
            responses[0]["result"]["serverInfo"],
            json!({"name": "agent-dump", "version": env!("CARGO_PKG_VERSION")})
        );

        assert_eq!(responses[1]["id"], json!("p1"));
        assert_eq!(responses[1]["result"], json!({}));

        assert_eq!(responses[2]["id"], json!(2));
        let tools = responses[2]["result"]["tools"].as_array().unwrap();
        let names: Vec<_> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "list_sessions",
                "search_sessions",
                "head_session",
                "read_session_page",
                "get_message_context",
            ]
        );
        for tool in tools {
            let expected_ro = !matches!(
                tool["name"].as_str(),
                Some("list_sessions" | "search_sessions")
            );
            assert_eq!(tool["annotations"]["readOnlyHint"], json!(expected_ro));
            assert_eq!(tool["annotations"]["destructiveHint"], json!(false));
        }

        assert_eq!(responses[3]["id"], json!(3));
        assert_eq!(
            responses[3]["error"]["code"],
            json!(JSONRPC_METHOD_NOT_FOUND)
        );

        assert_eq!(responses[4]["id"], json!(4));
        assert_eq!(
            responses[4]["error"]["code"],
            json!(JSONRPC_INVALID_PARAMS)
        );

        assert_eq!(responses[5]["id"], json!(5));
        assert_eq!(
            responses[5]["error"]["code"],
            json!(JSONRPC_INVALID_PARAMS)
        );

        assert_eq!(responses[6]["id"], Value::Null);
        assert_eq!(responses[6]["error"]["code"], json!(JSONRPC_PARSE_ERROR));

        assert_eq!(responses[7]["id"], json!(6));
        assert_eq!(
            responses[7]["error"]["code"],
            json!(JSONRPC_INVALID_REQUEST)
        );
    }

    #[test]
    fn negotiates_supported_and_fallback_protocol_versions() {
        let supported = handle_initialize(Some(&json!({
            "protocolVersion": "2025-06-18"
        })))
        .unwrap();
        assert_eq!(supported["protocolVersion"], "2025-06-18");

        let unsupported_batch_ver = handle_initialize(Some(&json!({
            "protocolVersion": "2025-03-26"
        })))
        .unwrap();
        assert_eq!(
            unsupported_batch_ver["protocolVersion"],
            DEFAULT_PROTOCOL_VERSION
        );

        let fallback = handle_initialize(Some(&json!({
            "protocolVersion": "1999-01-01"
        })))
        .unwrap();
        assert_eq!(fallback["protocolVersion"], DEFAULT_PROTOCOL_VERSION);

        let omitted = handle_initialize(None).unwrap();
        assert_eq!(omitted["protocolVersion"], DEFAULT_PROTOCOL_VERSION);
    }

    #[test]
    fn enforces_read_cursor_exclusivity_and_argument_validation() {
        let mut cache = uri_workflow::SessionCache::default();
        let mut warnings = Vec::new();
        let res = handle_tool_call(
            Some(&json!({
                "name": "read_session_page",
                "arguments": {
                    "uri": "codex://abc",
                    "cursor": "r1.00",
                    "limit": 10,
                    "details": false
                }
            })),
            &mut cache,
            false,
            &mut warnings,
        )
        .unwrap();
        assert_eq!(res["isError"], json!(true));
        assert_eq!(res["structuredContent"]["error"], "invalid_arguments");
        assert!(
            res["structuredContent"]["message"]
                .as_str()
                .unwrap()
                .contains("limit, details")
        );

        let float_limit = handle_tool_call(
            Some(&json!({
                "name": "read_session_page",
                "arguments": {
                    "uri": "codex://abc",
                    "limit": 1.5
                }
            })),
            &mut cache,
            false,
            &mut warnings,
        )
        .unwrap();
        assert_eq!(float_limit["isError"], json!(true));
        assert_eq!(
            float_limit["structuredContent"]["error"],
            "invalid_arguments"
        );

        let details_with_date = handle_tool_call(
            Some(&json!({
                "name": "read_session_page",
                "arguments": {
                    "uri": "codex://abc",
                    "details": true,
                    "since": "2026-01-15"
                }
            })),
            &mut cache,
            false,
            &mut warnings,
        )
        .unwrap();
        assert_eq!(details_with_date["isError"], json!(true));

        let unknown_field = handle_tool_call(
            Some(&json!({
                "name": "head_session",
                "arguments": {
                    "uri": "codex://abc",
                    "extra": true
                }
            })),
            &mut cache,
            false,
            &mut warnings,
        )
        .unwrap();
        assert_eq!(unknown_field["isError"], json!(true));

        let negative_before = handle_tool_call(
            Some(&json!({
                "name": "get_message_context",
                "arguments": {
                    "uri": "codex://abc",
                    "locator": "rev:1",
                    "before": -1
                }
            })),
            &mut cache,
            false,
            &mut warnings,
        )
        .unwrap();
        assert_eq!(negative_before["isError"], json!(true));

        let empty_terms = handle_tool_call(
            Some(&json!({
                "name": "search_sessions",
                "arguments": { "terms": "   " }
            })),
            &mut cache,
            false,
            &mut warnings,
        )
        .unwrap();
        assert_eq!(empty_terms["isError"], json!(true));

        let invalid_days = handle_tool_call(
            Some(&json!({
                "name": "list_sessions",
                "arguments": { "days": 0 }
            })),
            &mut cache,
            false,
            &mut warnings,
        )
        .unwrap();
        assert_eq!(invalid_days["isError"], json!(true));
    }
}
