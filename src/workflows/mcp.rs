use crate::date_input;
use crate::workflows::machine;
use crate::workflows::uri as uri_workflow;
use agent_dump_core::output::diagnostics::{self, Diagnostic};
use agent_dump_core::output::formats::OutputFormat;
use agent_dump_core::output::{i18n, render};
use agent_dump_core::providers::contract::{
    DiagnosticSink, Discovery, Lookup, Provider, ProviderInfo, RawExport,
    RecoverableDiagnostic, SearchRoots, Window,
};
use agent_dump_core::providers::registry::{self, Registration};
use agent_dump_core::query::filter::{self, Match, Selection};
use agent_dump_core::query::index::{IndexGroup, SearchIndex};
use agent_dump_core::query::read::{Options as ReadOptions, Order, Request};
use agent_dump_core::query::scanner::{ScannedProvider, WindowScope};
use agent_dump_core::query::{
    self, Query, TimeField, context, text as query_text, transcript,
};
use agent_dump_core::session::cache as session_cache;
use agent_dump_core::session::timestamp::Timestamp;
use agent_dump_core::session::usage::SessionUsage;
use agent_dump_core::session::{Session, SessionData};
use agent_dump_core::storage::source_io::path_text;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, BufRead, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-06-18"];

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;

const INDEX_SKIP_TTL: Duration = Duration::from_secs(3600);
const MAX_DISCOVERIES_PER_PROVIDER: usize = 4;
const MAX_INDEXED_SNAPSHOTS_PER_PROVIDER: usize = 16;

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

enum ToolPayload {
    Value(Value),
    RawJson(String),
}

struct ToolResult {
    payload: ToolPayload,
    is_error: bool,
}

impl ToolResult {
    #[cfg(test)]
    fn into_value(self) -> Value {
        let payload = match self.payload {
            ToolPayload::Value(value) => value,
            ToolPayload::RawJson(raw) => {
                serde_json::from_str(&raw).unwrap_or(Value::Null)
            }
        };
        let text =
            serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
        json!({
            "content": [{ "type": "text", "text": text }],
            "structuredContent": payload,
            "isError": self.is_error,
        })
    }
}

enum RpcResponse {
    Value(Value),
    ToolCall { id: Value, result: ToolResult },
}

struct SharedProvider(Arc<dyn Provider>);

impl Provider for SharedProvider {
    fn discover(
        &mut self,
        _: Window,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery> {
        Err("shared provider is read-only".into())
    }

    fn find(
        &mut self,
        _: &str,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup> {
        Err("shared provider is read-only".into())
    }

    fn read(
        &self,
        session: &Session,
        zh: bool,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        self.0.read(session, zh, diagnostics)
    }

    fn source_root(&self) -> &Path {
        self.0.source_root()
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        Err("shared provider is read-only".into())
    }

    fn search_roots(&self) -> crate::Result<SearchRoots> {
        self.0.search_roots()
    }

    fn change_sources(&self, session: &Session) -> Vec<PathBuf> {
        self.0.change_sources(session)
    }

    fn session_fingerprint(&self, session: &Session) -> Option<String> {
        self.0.session_fingerprint(session)
    }

    fn read_usages_bulk(
        &self,
        sessions: &[&Session],
        zh: bool,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> Option<Vec<crate::Result<SessionUsage>>> {
        self.0.read_usages_bulk(sessions, zh, diagnostics)
    }

    fn json_payload(&self, data: &SessionData) -> Value {
        self.0.json_payload(data)
    }

    fn write_json_payload(
        &self,
        data: &SessionData,
        summary: Option<&str>,
        writer: &mut dyn Write,
    ) -> crate::Result<()> {
        self.0.write_json_payload(data, summary, writer)
    }

    fn supports_format(&self, format: OutputFormat) -> bool {
        self.0.supports_format(format)
    }

    fn raw_export(&self, session: &Session) -> crate::Result<RawExport> {
        self.0.raw_export(session)
    }
}

#[derive(Debug)]
struct CacheMissError;

impl std::fmt::Display for CacheMissError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cache miss")
    }
}

impl std::error::Error for CacheMissError {}

// Lets MCP probe `uri::SessionCache` without touching disk on a miss.
struct ProbeMissProvider;

impl Provider for ProbeMissProvider {
    fn discover(
        &mut self,
        _: Window,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery> {
        Err(Box::new(CacheMissError))
    }

    fn find(
        &mut self,
        _: &str,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup> {
        Err(Box::new(CacheMissError))
    }

    fn read(
        &self,
        _: &Session,
        _: bool,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        Err(Box::new(CacheMissError))
    }

    fn source_root(&self) -> &Path {
        Path::new(".")
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        Ok(None)
    }

    fn search_roots(&self) -> crate::Result<SearchRoots> {
        Ok(Vec::new())
    }

    fn change_sources(&self, _: &Session) -> Vec<PathBuf> {
        Vec::new()
    }
}

struct PreloadedProvider {
    sources: Vec<PathBuf>,
    data: Mutex<Option<SessionData>>,
    diagnostics: Mutex<Vec<RecoverableDiagnostic>>,
}

impl Provider for PreloadedProvider {
    fn discover(
        &mut self,
        _: Window,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery> {
        Err("preloaded provider is read-only".into())
    }

    fn find(
        &mut self,
        _: &str,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup> {
        Err("preloaded provider is read-only".into())
    }

    fn read(
        &self,
        _: &Session,
        _: bool,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        let captured = std::mem::take(&mut *self.diagnostics.lock().unwrap());
        for diagnostic in captured {
            diagnostics(diagnostic)?;
        }
        self.data
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| "preloaded session already consumed".into())
    }

    fn source_root(&self) -> &Path {
        Path::new(".")
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        Ok(None)
    }

    fn search_roots(&self) -> crate::Result<SearchRoots> {
        Ok(Vec::new())
    }

    fn change_sources(&self, _: &Session) -> Vec<PathBuf> {
        self.sources.clone()
    }
}

fn window_subsumes(
    cached_window: Window,
    cached_cutoff: Option<Timestamp>,
    req_window: Window,
    req_cutoff: Option<Timestamp>,
) -> bool {
    match (cached_window, req_window) {
        (Window::All, _) => true,
        (Window::Created(_), Window::Created(_))
        | (Window::Updated(_), Window::Updated(_)) => {
            match (cached_cutoff, req_cutoff) {
                (Some(cached), Some(requested)) => cached <= requested,
                _ => false,
            }
        }
        _ => false,
    }
}

struct CachedProviderDiscovery {
    window: Window,
    cutoff: Option<Timestamp>,
    provider: Arc<dyn Provider>,
    snapshot: Arc<uri_workflow::ProviderTreeSnapshot>,
    available: bool,
    sessions: Arc<Vec<Session>>,
    id_index: Option<HashMap<String, usize>>,
    has_failures: bool,
    warnings: Vec<u8>,
    zh: bool,
    last_used: u64,
}

struct IndexedSnapshot {
    window: Window,
    cutoff: Option<Timestamp>,
    path_scope: Option<String>,
    fingerprint: String,
    session_count: usize,
    indexed_at: Instant,
}

struct IndexSnapshotCheck<'a> {
    name: &'static str,
    window: Window,
    req_cutoff: Option<Timestamp>,
    path_scope: Option<&'a str>,
    fingerprint: &'a str,
    session_count: usize,
    now: Instant,
}

struct CachedDiscoveryHit {
    provider: Arc<dyn Provider>,
    available: bool,
    sessions: Arc<Vec<Session>>,
    has_failures: bool,
    warnings: Vec<u8>,
    fingerprint: String,
}

struct McpGroup {
    info: &'static ProviderInfo,
    open: fn() -> Box<dyn Provider>,
    provider: Option<Arc<dyn Provider>>,
    sessions: Arc<Vec<Session>>,
    // When Some, only these indices in `sessions` pass date/window retention.
    kept: Option<Vec<usize>>,
}

impl McpGroup {
    fn session_count(&self) -> usize {
        self.kept.as_ref().map_or(self.sessions.len(), Vec::len)
    }

    fn session(&self, index: usize) -> &Session {
        match &self.kept {
            Some(kept) => &self.sessions[kept[index]],
            None => &self.sessions[index],
        }
    }

    fn materialize_sessions(&self) -> Cow<'_, [Session]> {
        match &self.kept {
            Some(kept) => Cow::Owned(
                kept.iter().map(|&i| self.sessions[i].clone()).collect(),
            ),
            None => Cow::Borrowed(self.sessions.as_slice()),
        }
    }

    fn provider_arc(&mut self) -> Arc<dyn Provider> {
        Arc::clone(
            self.provider
                .get_or_insert_with(|| Arc::from((self.open)())),
        )
    }

    fn take_scanned(&mut self) -> ScannedProvider {
        let sessions = self.materialize_sessions().into_owned();
        let provider: Box<dyn Provider> =
            Box::new(SharedProvider(self.provider_arc()));
        ScannedProvider {
            info: self.info,
            provider,
            sessions,
        }
    }
}

struct McpScan {
    groups: Vec<McpGroup>,
    failed_providers: Vec<String>,
}

#[derive(Default)]
struct McpState {
    cache: uri_workflow::SessionCache,
    search_index: Option<SearchIndex>,
    search_index_stats: Vec<(PathBuf, session_cache::StatEntry)>,
    indexed_snapshots: HashMap<&'static str, Vec<IndexedSnapshot>>,
    discoveries: HashMap<&'static str, Vec<CachedProviderDiscovery>>,
    discovery_clock: u64,
}

impl McpState {
    const fn next_clock(&mut self) -> u64 {
        self.discovery_clock = self.discovery_clock.wrapping_add(1);
        self.discovery_clock
    }

    fn snapshot_index_stats() -> Vec<(PathBuf, session_cache::StatEntry)> {
        let Some(path) = uri_workflow::cache_path("search-index.db") else {
            return Vec::new();
        };
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        let wal_path = PathBuf::from(wal);
        vec![
            (path.clone(), session_cache::stat_path(&path)),
            (wal_path.clone(), session_cache::stat_path(&wal_path)),
        ]
    }

    fn index_stats_unchanged(&self) -> bool {
        !self.search_index_stats.is_empty()
            && self
                .search_index_stats
                .iter()
                .all(|(path, stat)| session_cache::stat_path(path) == *stat)
    }

    fn record_index_stats(&mut self) {
        self.search_index_stats = Self::snapshot_index_stats();
    }

    fn reset_search_index(&mut self) {
        self.search_index = None;
        self.search_index_stats.clear();
        self.indexed_snapshots.clear();
    }

    fn invalidate_provider(&mut self, name: &'static str) {
        self.discoveries.remove(name);
        self.indexed_snapshots.remove(name);
    }

    fn lookup_cached_discovery(
        &mut self,
        name: &'static str,
        window: Window,
        req_cutoff: Option<Timestamp>,
        zh: bool,
    ) -> Option<CachedDiscoveryHit> {
        let candidate_idx = {
            let entries = self.discoveries.get(name)?;
            let exact = entries.iter().position(|entry| {
                let lang_ok = entry.warnings.is_empty() || entry.zh == zh;
                entry.window == window
                    && lang_ok
                    && window_subsumes(
                        entry.window,
                        entry.cutoff,
                        window,
                        req_cutoff,
                    )
            });
            exact.or_else(|| {
                entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| {
                        !entry.has_failures
                            && entry.warnings.is_empty()
                            && (!entry.available
                                || window_subsumes(
                                    entry.window,
                                    entry.cutoff,
                                    window,
                                    req_cutoff,
                                ))
                    })
                    .max_by_key(|(_, entry)| entry.last_used)
                    .map(|(idx, _)| idx)
            })
        };
        let idx = candidate_idx?;
        let unchanged = self.discoveries[name][idx].snapshot.is_unchanged();
        if !unchanged {
            self.invalidate_provider(name);
            return None;
        }
        let tick = self.next_clock();
        let entry = &mut self.discoveries.get_mut(name).unwrap()[idx];
        entry.last_used = tick;
        Some(CachedDiscoveryHit {
            provider: Arc::clone(&entry.provider),
            available: entry.available,
            sessions: Arc::clone(&entry.sessions),
            has_failures: entry.has_failures,
            warnings: entry.warnings.clone(),
            fingerprint: entry.snapshot.fingerprint.clone(),
        })
    }

    fn store_discovery(
        &mut self,
        name: &'static str,
        mut entry: CachedProviderDiscovery,
    ) {
        entry.last_used = self.next_clock();
        let clean = !entry.has_failures && entry.warnings.is_empty();
        let fp = entry.snapshot.fingerprint.clone();
        let entries = self.discoveries.entry(name).or_default();
        if let Some(shared) = entries
            .iter()
            .find(|existing| existing.snapshot.fingerprint == fp)
            .map(|existing| Arc::clone(&existing.snapshot))
        {
            entry.snapshot = shared;
        } else {
            entries.clear();
        }
        entries.retain(|existing| {
            if existing.window == entry.window {
                return false;
            }
            if clean
                && (!entry.available
                    || window_subsumes(
                        entry.window,
                        entry.cutoff,
                        existing.window,
                        existing.cutoff,
                    ))
            {
                return false;
            }
            true
        });
        entries.push(entry);
        while entries.len() > MAX_DISCOVERIES_PER_PROVIDER {
            if let Some((oldest, _)) = entries
                .iter()
                .enumerate()
                .take(entries.len() - 1)
                .min_by_key(|(_, e)| e.last_used)
            {
                entries.remove(oldest);
            } else {
                break;
            }
        }
    }

    fn lookup_discovered_session(
        &mut self,
        info: &'static ProviderInfo,
        id: &str,
    ) -> Option<(Session, Arc<dyn Provider>)> {
        let entries = self.discoveries.get_mut(info.name)?;
        let mut order: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.available && !e.has_failures && e.warnings.is_empty()
            })
            .map(|(idx, _)| idx)
            .collect();
        order.sort_by(|&a, &b| entries[b].last_used.cmp(&entries[a].last_used));
        for idx in order {
            let entry = &mut entries[idx];
            let pos = {
                let index = entry.id_index.get_or_insert_with(|| {
                    entry
                        .sessions
                        .iter()
                        .enumerate()
                        .map(|(i, s)| (s.id.clone(), i))
                        .collect()
                });
                index.get(id).copied()
            };
            let Some(pos) = pos else {
                continue;
            };
            let session = &entry.sessions[pos];
            let paths = validation_paths_for_session(
                info.scheme,
                entry.provider.as_ref(),
                &entry.snapshot,
                session,
            );
            if entry.snapshot.paths_unchanged(&paths) {
                return Some((session.clone(), Arc::clone(&entry.provider)));
            }
            return None;
        }
        None
    }

    fn is_indexed_snapshot_valid(
        &self,
        query: &IndexSnapshotCheck<'_>,
    ) -> bool {
        let Some(entries) = self.indexed_snapshots.get(query.name) else {
            return false;
        };
        entries.iter().any(|entry| {
            entry.fingerprint == query.fingerprint
                && query.now.duration_since(entry.indexed_at) < INDEX_SKIP_TTL
                && (entry.path_scope.is_none()
                    || entry.path_scope.as_deref() == query.path_scope)
                && ((entry.window == query.window
                    && entry.session_count == query.session_count)
                    || window_subsumes(
                        entry.window,
                        entry.cutoff,
                        query.window,
                        query.req_cutoff,
                    ))
        })
    }

    fn record_indexed_snapshot(
        &mut self,
        name: &'static str,
        snapshot: IndexedSnapshot,
    ) {
        let entries = self.indexed_snapshots.entry(name).or_default();
        entries.retain(|existing| {
            if existing.fingerprint != snapshot.fingerprint {
                return false;
            }
            let same_or_narrower_scope = snapshot.path_scope.is_none()
                || existing.path_scope == snapshot.path_scope;
            if same_or_narrower_scope
                && (existing.window == snapshot.window
                    || window_subsumes(
                        snapshot.window,
                        snapshot.cutoff,
                        existing.window,
                        existing.cutoff,
                    ))
            {
                return false;
            }
            true
        });
        entries.push(snapshot);
        if entries.len() > MAX_INDEXED_SNAPSHOTS_PER_PROVIDER {
            let excess = entries.len() - MAX_INDEXED_SNAPSHOTS_PER_PROVIDER;
            entries.drain(..excess);
        }
    }
}

fn validation_paths_for_session(
    scheme: &str,
    provider: &dyn Provider,
    snapshot: &uri_workflow::ProviderTreeSnapshot,
    session: &Session,
) -> Vec<PathBuf> {
    let mut paths = provider.change_sources(session);
    if session.source_path.is_dir() && !paths.contains(&session.source_path) {
        paths.push(session.source_path.clone());
    }
    for watched in snapshot.watched_file_roots() {
        if !paths.contains(watched) {
            paths.push(watched.clone());
        }
    }
    if matches!(scheme, "claude" | "qoder" | "qoder-cn") {
        if let Some(parent) = session.source_path.parent() {
            let direct_index = parent.join("sessions-index.json");
            if !paths.contains(&direct_index) {
                paths.push(direct_index);
            }
            if let Some(grand) = parent.parent().and_then(Path::parent) {
                let parent_index = grand.join("sessions-index.json");
                if !paths.contains(&parent_index) {
                    paths.push(parent_index);
                }
            }
        }
        let meta = session.source_path.with_extension("meta.json");
        if !paths.contains(&meta) {
            paths.push(meta);
        }
    }
    paths
}

pub fn run(
    zh: bool,
    input: &mut impl BufRead,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    let mut state = McpState::default();
    let mut buffered_out = BufWriter::with_capacity(64 * 1024, out);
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
        if let Some(response) = handle_line(trimmed, &mut state, zh, warnings)
            && let Err(error) = write_response(&mut buffered_out, &response)
        {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return Ok(true);
            }
            return Err(error.into());
        }
    }
}

fn write_response(
    out: &mut impl Write,
    response: &RpcResponse,
) -> io::Result<()> {
    match response {
        RpcResponse::Value(value) => {
            serde_json::to_writer(&mut *out, value)?;
            out.write_all(b"\n")?;
        }
        RpcResponse::ToolCall { id, result } => {
            out.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":")?;
            serde_json::to_writer(&mut *out, id)?;
            out.write_all(
                b",\"result\":{\"content\":[{\"type\":\"text\",\"text\":",
            )?;
            match &result.payload {
                ToolPayload::RawJson(raw) => {
                    serde_json::to_writer(&mut *out, raw.as_str())?;
                    out.write_all(b"}],\"structuredContent\":")?;
                    out.write_all(raw.as_bytes())?;
                }
                ToolPayload::Value(payload) => {
                    let text = serde_json::to_string(payload)
                        .unwrap_or_else(|_| "{}".into());
                    serde_json::to_writer(&mut *out, text.as_str())?;
                    out.write_all(b"}],\"structuredContent\":")?;
                    serde_json::to_writer(&mut *out, payload)?;
                }
            }
            out.write_all(if result.is_error {
                b",\"isError\":true}}\n"
            } else {
                b",\"isError\":false}}\n"
            })?;
        }
    }
    out.flush()
}

fn handle_line(
    line: &str,
    state: &mut McpState,
    zh: bool,
    warnings: &mut impl Write,
) -> Option<RpcResponse> {
    let message: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(error) => {
            return Some(RpcResponse::Value(error_response(
                &Value::Null,
                JSONRPC_PARSE_ERROR,
                &format!("Parse error: {error}"),
            )));
        }
    };
    let Some(object) = message.as_object() else {
        return Some(RpcResponse::Value(error_response(
            &Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: expected a JSON object",
        )));
    };
    let id = match object.get("id") {
        None => None,
        Some(value) if is_valid_id(value) => Some(value),
        Some(_) => {
            return Some(RpcResponse::Value(error_response(
                &Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: id must be a string, number, or null",
            )));
        }
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(RpcResponse::Value(error_response(
            id.unwrap_or(&Value::Null),
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: jsonrpc must be \"2.0\"",
        )));
    }
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Some(RpcResponse::Value(error_response(
            id.unwrap_or(&Value::Null),
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: method must be a string",
        )));
    };
    if method == "notifications/initialized" {
        return None;
    }
    let id = id?;
    let params = object.get("params");
    if method == "tools/call" {
        return match handle_tool_call_inner(params, state, zh, warnings) {
            Ok(result) => Some(RpcResponse::ToolCall {
                id: id.clone(),
                result,
            }),
            Err(error) => Some(RpcResponse::Value(error_response(
                id,
                error.code,
                &error.message,
            ))),
        };
    }
    match dispatch_method(method, params) {
        Ok(result) => Some(RpcResponse::Value(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }))),
        Err(error) => Some(RpcResponse::Value(error_response(
            id,
            error.code,
            &error.message,
        ))),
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

#[cfg(test)]
fn handle_tool_call(
    params: Option<&Value>,
    state: &mut McpState,
    zh: bool,
    warnings: &mut impl Write,
) -> std::result::Result<Value, RpcError> {
    handle_tool_call_inner(params, state, zh, warnings)
        .map(ToolResult::into_value)
}

fn handle_tool_call_inner(
    params: Option<&Value>,
    state: &mut McpState,
    zh: bool,
    warnings: &mut impl Write,
) -> std::result::Result<ToolResult, RpcError> {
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
        "list_sessions" => {
            Ok(call_list_sessions(arguments, state, zh, warnings))
        }
        "search_sessions" => {
            Ok(call_search_sessions(arguments, state, zh, warnings))
        }
        "head_session" => Ok(call_head_session(arguments, state, zh, warnings)),
        "read_session_page" => {
            Ok(call_read_session_page(arguments, state, zh, warnings))
        }
        "get_message_context" => {
            Ok(call_get_message_context(arguments, state, zh, warnings))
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

fn tool_raw_json(
    mut output: Vec<u8>,
    kind: &str,
    is_error: bool,
) -> ToolResult {
    while output.last().is_some_and(u8::is_ascii_whitespace) {
        output.pop();
    }
    match String::from_utf8(output) {
        Ok(text) if text.starts_with('{') && text.ends_with('}') => {
            ToolResult {
                payload: ToolPayload::RawJson(text),
                is_error,
            }
        }
        Ok(_) => {
            tool_error(kind, "internal_error", "invalid JSON tool payload")
        }
        Err(error) => tool_error(kind, "internal_error", error.to_string()),
    }
}

fn tool_error(
    kind: &str,
    code: &str,
    message: impl Into<String>,
) -> ToolResult {
    ToolResult {
        payload: ToolPayload::Value(json!({
            "schema_version": 1,
            "kind": kind,
            "status": "error",
            "error": code,
            "message": message.into(),
        })),
        is_error: true,
    }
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
    state: &mut McpState,
    zh: bool,
    warnings: &mut impl Write,
) -> ToolResult {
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
    run_list_tool("list", &query, scope, false, state, zh, warnings)
}

fn call_search_sessions(
    arguments: Value,
    state: &mut McpState,
    zh: bool,
    warnings: &mut impl Write,
) -> ToolResult {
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
        state,
        zh,
        warnings,
    )
}

struct FreshProviderScan {
    info: &'static ProviderInfo,
    diagnostics:
        Vec<agent_dump_core::providers::contract::RecoverableDiagnostic>,
    result: crate::Result<(
        Box<dyn Provider>,
        agent_dump_core::providers::contract::Discovery,
        Option<uri_workflow::ProviderTreeSnapshot>,
    )>,
}

fn scan_fresh_provider(
    registration: &'static Registration,
    window: Window,
) -> FreshProviderScan {
    let mut diagnostics = Vec::new();
    let mut provider = (registration.open)();
    let result = provider
        .discover(window, &mut |diagnostic| {
            diagnostics.push(diagnostic);
            Ok(())
        })
        .map(|discovery| {
            let snapshot = uri_workflow::snapshot_provider_tree(
                registration.info.scheme,
                provider.as_mut(),
            );
            (provider, discovery, snapshot)
        });
    FreshProviderScan {
        info: &registration.info,
        diagnostics,
        result,
    }
}

struct DiscoveryOutcome {
    scan: McpScan,
    window: Window,
    cutoff: Option<Timestamp>,
    fingerprints: HashMap<&'static str, String>,
}

fn discover_with_state(
    state: &mut McpState,
    query: &Query,
    scope: WindowScope,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<DiscoveryOutcome> {
    let time_field = query.time_field;
    let (window, req_cutoff, created_since, updated_since, date_range) =
        match scope {
            WindowScope::Days(days) => {
                let cutoff = Timestamp::days_ago(days)?;
                match time_field {
                    TimeField::Created => (
                        Window::Created(days),
                        Some(cutoff),
                        Some(cutoff),
                        None,
                        None,
                    ),
                    TimeField::Updated => (
                        Window::Updated(days),
                        Some(cutoff),
                        None,
                        Some(cutoff),
                        None,
                    ),
                }
            }
            WindowScope::Range(since, until) => {
                let days = WindowScope::discovery_days(since);
                let cutoff = Timestamp::days_ago(days).ok();
                let window = match time_field {
                    TimeField::Created => Window::Created(days),
                    TimeField::Updated => Window::Updated(days),
                };
                (window, cutoff, None, None, Some(since..=until))
            }
        };
    let selected: Vec<&'static Registration> = registry::all()
        .iter()
        .filter(|registration| {
            query
                .providers
                .as_ref()
                .is_none_or(|names| names.contains(registration.info.name))
        })
        .collect();

    let mut cached_hits: Vec<Option<CachedDiscoveryHit>> =
        Vec::with_capacity(selected.len());
    let mut misses: Vec<(usize, &'static Registration)> = Vec::new();
    for (idx, &registration) in selected.iter().enumerate() {
        let hit = state.lookup_cached_discovery(
            registration.info.name,
            window,
            req_cutoff,
            zh,
        );
        if hit.is_some() {
            cached_hits.push(hit);
        } else {
            cached_hits.push(None);
            misses.push((idx, registration));
        }
    }

    let mut fresh_results: Vec<Option<FreshProviderScan>> =
        (0..selected.len()).map(|_| None).collect();
    match misses.as_slice() {
        [] => {}
        [(idx, registration)] => {
            fresh_results[*idx] =
                Some(scan_fresh_provider(registration, window));
        }
        many => {
            agent_dump_core::parallel::ordered(
                many,
                |&(idx, registration)| {
                    (idx, scan_fresh_provider(registration, window))
                },
                |(idx, result)| {
                    fresh_results[idx] = Some(result);
                    Ok(())
                },
            )?;
        }
    }

    let mut scan = McpScan {
        groups: Vec::new(),
        failed_providers: Vec::new(),
    };
    let mut fingerprints: HashMap<&'static str, String> = HashMap::new();

    for (idx, &registration) in selected.iter().enumerate() {
        if let Some(CachedDiscoveryHit {
            provider,
            available,
            sessions,
            has_failures,
            warnings: cached_warn,
            fingerprint: fp,
        }) = cached_hits[idx].take()
        {
            if !cached_warn.is_empty() {
                warnings.write_all(&cached_warn)?;
            }
            if has_failures {
                scan.failed_providers.push(registration.info.name.into());
            }
            fingerprints.insert(registration.info.name, fp);
            if available {
                let kept = filter_session_indices(
                    &sessions,
                    created_since,
                    updated_since,
                    date_range.as_ref(),
                    time_field,
                );
                scan.groups.push(McpGroup {
                    info: &registration.info,
                    open: registration.open,
                    provider: Some(provider),
                    sessions,
                    kept,
                });
            }
            continue;
        }
        let Some(fresh) = fresh_results[idx].take() else {
            continue;
        };
        let mut provider_warnings = Vec::new();
        for diagnostic in &fresh.diagnostics {
            writeln!(
                provider_warnings,
                "{}",
                diagnostics::record_warning(diagnostic, zh)
            )?;
        }
        match fresh.result {
            Ok((provider, discovery, snapshot)) => {
                let has_failures = !discovery.failures.is_empty();
                if has_failures {
                    scan.failed_providers.push(fresh.info.name.into());
                }
                for failure in &discovery.failures {
                    writeln!(
                        provider_warnings,
                        "{}",
                        diagnostics::session_warning(fresh.info, failure, zh)
                    )?;
                }
                if !provider_warnings.is_empty() {
                    warnings.write_all(&provider_warnings)?;
                }
                let provider: Arc<dyn Provider> = Arc::from(provider);
                let sessions = Arc::new(discovery.sessions);
                if let Some(snapshot) = snapshot {
                    let snapshot = Arc::new(snapshot);
                    fingerprints
                        .insert(fresh.info.name, snapshot.fingerprint.clone());
                    state.store_discovery(
                        fresh.info.name,
                        CachedProviderDiscovery {
                            window,
                            cutoff: req_cutoff,
                            provider: Arc::clone(&provider),
                            snapshot,
                            available: discovery.available,
                            sessions: Arc::clone(&sessions),
                            id_index: None,
                            has_failures,
                            warnings: provider_warnings,
                            zh,
                            last_used: 0,
                        },
                    );
                }
                if discovery.available {
                    let kept = filter_session_indices(
                        &sessions,
                        None,
                        updated_since,
                        date_range.as_ref(),
                        time_field,
                    );
                    scan.groups.push(McpGroup {
                        info: fresh.info,
                        open: registration.open,
                        provider: Some(provider),
                        sessions,
                        kept,
                    });
                }
            }
            Err(error) => {
                state.invalidate_provider(fresh.info.name);
                scan.failed_providers.push(fresh.info.name.into());
                let error_text = render::safe_line(
                    &agent_dump_core::providers::error::operation_message(
                        error.as_ref(),
                        zh,
                    ),
                );
                let name = fresh.info.display_name;
                writeln!(
                    provider_warnings,
                    "{}",
                    if zh {
                        format!("警告: {name} provider 操作失败: {error_text}")
                    } else {
                        format!(
                            "⚠️  {name} provider operation failed: {error_text}"
                        )
                    }
                )?;
                warnings.write_all(&provider_warnings)?;
            }
        }
    }

    Ok(DiscoveryOutcome {
        scan,
        window,
        cutoff: req_cutoff,
        fingerprints,
    })
}

fn filter_session_indices(
    sessions: &[Session],
    created_since: Option<Timestamp>,
    updated_since: Option<Timestamp>,
    date_range: Option<&std::ops::RangeInclusive<jiff::civil::Date>>,
    time_field: TimeField,
) -> Option<Vec<usize>> {
    if created_since.is_none()
        && updated_since.is_none()
        && date_range.is_none()
    {
        return None;
    }
    let keep = |s: &Session| {
        created_since.is_none_or(|c| s.created_at >= c)
            && updated_since.is_none_or(|c| s.updated_at >= c)
            && date_range.is_none_or(|range| {
                range.contains(&time_field.timestamp(s).local_date())
            })
    };
    if sessions.iter().all(keep) {
        return None;
    }
    Some(
        sessions
            .iter()
            .enumerate()
            .filter_map(|(i, s)| keep(s).then_some(i))
            .collect(),
    )
}

struct ScopedGroups<'a> {
    positions: HashMap<(String, String), (usize, usize)>,
    groups: Vec<(usize, Cow<'a, [Session]>)>,
}

const fn scope_indexing_by_path(
    query: &Query,
    text: &query_text::TextQuery,
) -> bool {
    query.path.is_some() && text.literals.is_empty()
}

fn collect_scoped_groups<'a>(
    groups: &'a [McpGroup],
    query: &Query,
    text: &query_text::TextQuery,
) -> ScopedGroups<'a> {
    let mut positions = HashMap::new();
    let mut scoped_groups = Vec::with_capacity(groups.len());
    let mut path_cache = HashMap::new();
    let filter_by_path = query.path.is_some();
    let scope_indexing = scope_indexing_by_path(query, text);
    for (g, group) in groups.iter().enumerate() {
        let count = group.session_count();
        if !filter_by_path {
            if count == 0 {
                continue;
            }
            for s in 0..count {
                let session = group.session(s);
                positions.insert(
                    (group.info.name.to_owned(), session.id.clone()),
                    (g, s),
                );
            }
            scoped_groups.push((g, group.materialize_sessions()));
            continue;
        }
        if !scope_indexing {
            for s in 0..count {
                let session = group.session(s);
                if query
                    .includes_path_cached(&session.directory, &mut path_cache)
                {
                    positions.insert(
                        (group.info.name.to_owned(), session.id.clone()),
                        (g, s),
                    );
                }
            }
            if count > 0 {
                scoped_groups.push((g, group.materialize_sessions()));
            }
            continue;
        }
        let mut matched = Vec::new();
        for s in 0..count {
            let session = group.session(s);
            if query.includes_path_cached(&session.directory, &mut path_cache) {
                positions.insert(
                    (group.info.name.to_owned(), session.id.clone()),
                    (g, s),
                );
                matched.push(session.clone());
            }
        }
        if !matched.is_empty() {
            scoped_groups.push((g, Cow::Owned(matched)));
        }
    }
    ScopedGroups {
        positions,
        groups: scoped_groups,
    }
}

fn sort_and_limit_selection(
    groups: &[McpGroup],
    selection: &mut Selection,
    query: &Query,
    text: &query_text::TextQuery,
    indexed: bool,
) {
    let cmp = |a: &Match, b: &Match| {
        let sa = groups[a.group].session(a.session);
        let sb = groups[b.group].session(b.session);
        let time = || {
            sb.updated_at
                .cmp(&sa.updated_at)
                .then_with(|| sb.created_at.cmp(&sa.created_at))
                .then_with(|| {
                    groups[a.group].info.name.cmp(groups[b.group].info.name)
                })
                .then_with(|| sa.id.cmp(&sb.id))
                .then_with(|| a.group.cmp(&b.group))
                .then_with(|| a.session.cmp(&b.session))
        };
        if query.mode == query_text::Mode::Terms {
            b.rank.total_cmp(&a.rank).then_with(time)
        } else if query.limit.is_some()
            || query.time_field == TimeField::Updated
        {
            time()
        } else if indexed && !text.literals.is_empty() {
            a.group
                .cmp(&b.group)
                .then_with(|| b.rank.total_cmp(&a.rank))
                .then_with(time)
        } else {
            a.group
                .cmp(&b.group)
                .then_with(|| a.session.cmp(&b.session))
        }
    };
    if let Some(limit) = query.limit {
        if limit == 0 {
            selection.matches.clear();
            return;
        }
        if limit < selection.matches.len() / 2 {
            selection.matches.select_nth_unstable_by(limit, cmp);
            selection.matches.truncate(limit);
            selection.matches.sort_unstable_by(cmp);
            return;
        }
    }
    selection.matches.sort_by(cmp);
    if let Some(limit) = query.limit {
        selection.matches.truncate(limit);
    }
}

fn select_plain_list(groups: &[McpGroup], query: &Query) -> Selection {
    let mut selection = Selection::default();
    let mut path_cache = HashMap::new();
    for (g, group) in groups.iter().enumerate() {
        let count = group.session_count();
        for s in 0..count {
            let session = group.session(s);
            if query.includes_path_cached(&session.directory, &mut path_cache) {
                selection.matches.push(Match {
                    group: g,
                    session: s,
                    snippet: String::new(),
                    rank: 0.0,
                });
            }
        }
    }
    let empty_text = query_text::TextQuery::new("", query_text::Mode::Terms);
    sort_and_limit_selection(groups, &mut selection, query, &empty_text, false);
    selection
}

fn compare_mcp_session_time(
    groups: &[McpGroup],
    ga: usize,
    sa_idx: usize,
    gb: usize,
    sb_idx: usize,
) -> std::cmp::Ordering {
    let sa = groups[ga].session(sa_idx);
    let sb = groups[gb].session(sb_idx);
    sb.updated_at
        .cmp(&sa.updated_at)
        .then_with(|| sb.created_at.cmp(&sa.created_at))
        .then_with(|| groups[ga].info.name.cmp(groups[gb].info.name))
        .then_with(|| sa.id.cmp(&sb.id))
}

type CachedProbeHit = (Arc<SessionData>, String, Vec<u8>);

fn probe_session_cache(
    cache: &mut uri_workflow::SessionCache,
    scheme: &str,
    session: &Session,
    zh: bool,
) -> Option<CachedProbeHit> {
    let mut captured = Vec::new();
    cache
        .get_or_load_for_locate_with(
            scheme,
            || Box::new(ProbeMissProvider),
            session,
            zh,
            &mut captured,
        )
        .ok()
        .map(|(data, revision)| (data, revision, captured))
}

struct ParallelLoad {
    slot: usize,
    result: crate::Result<SessionData>,
    sources: Vec<PathBuf>,
    before_stats: Vec<(PathBuf, session_cache::StatEntry)>,
    diagnostics: Vec<RecoverableDiagnostic>,
}

#[allow(
    clippy::too_many_arguments,
    reason = "Cache insertion forwards preloaded session, stats, and diagnostics"
)]
fn insert_preloaded_into_cache(
    cache: &mut uri_workflow::SessionCache,
    scheme: &str,
    provider: &Arc<dyn Provider>,
    session: &Session,
    data: SessionData,
    sources: Vec<PathBuf>,
    before_stats: &[(PathBuf, session_cache::StatEntry)],
    diagnostics: Vec<RecoverableDiagnostic>,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<(Arc<SessionData>, String)> {
    let unchanged = before_stats
        .iter()
        .all(|(path, stat)| session_cache::stat_path(path) == *stat);
    if !unchanged {
        return cache.get_or_load_for_locate_with(
            scheme,
            || Box::new(SharedProvider(Arc::clone(provider))),
            session,
            zh,
            warnings,
        );
    }
    let preloaded = PreloadedProvider {
        sources,
        data: Mutex::new(Some(data)),
        diagnostics: Mutex::new(diagnostics),
    };
    cache.get_or_load_for_locate_with(
        scheme,
        || Box::new(preloaded),
        session,
        zh,
        warnings,
    )
}

fn eval_evidence(
    provider: &str,
    data: &SessionData,
    session: &Session,
    query: &Query,
    text: &query_text::TextQuery,
    facets_checked: bool,
) -> Option<(String, f64)> {
    if query.has_facets() && !facets_checked {
        let facets =
            transcript::SessionFacets::extract(provider, session, data);
        if !query.matches_facets(&facets) {
            return None;
        }
    }
    if query.roles.is_none() && text.literals.is_empty() {
        return Some((session.title.clone(), 0.0));
    }
    if let Some(roles) = &query.roles {
        data.messages
            .iter()
            .filter(|message| roles.contains(&message.role.to_lowercase()))
            .find_map(|message| {
                if text.literals.is_empty() {
                    let content = transcript::message_texts(message).join("\n");
                    let normalized = query_text::normalize(&content);
                    let excerpt: String = normalized.chars().take(96).collect();
                    let snippet = if normalized.chars().count() > 96 {
                        format!("{}...", excerpt.trim_end())
                    } else {
                        excerpt
                    };
                    Some((snippet, 0.0))
                } else {
                    let content = transcript::searchable_message(message);
                    text.find(&[&content]).map(|e| (e.snippet, 0.0))
                }
            })
    } else {
        text.find(&[&session.title, &transcript::searchable(data)])
            .map(|e| (e.snippet, if e.title_matches { 1.0 } else { 0.0 }))
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "Candidate evaluator shares cache, providers, query, and warning sink"
)]
fn eval_candidates_with_cache(
    state: &mut McpState,
    groups: &mut [McpGroup],
    mut candidates: Vec<(usize, usize)>,
    query: &Query,
    text: &query_text::TextQuery,
    facets_checked: bool,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<Selection> {
    let mut selection = Selection::default();
    if candidates.is_empty() {
        return Ok(selection);
    }
    let early_limit = query.limit.filter(|_| {
        query.mode == query_text::Mode::Phrase
            || query.roles.is_some()
            || text.literals.is_empty()
    });
    if early_limit == Some(0) {
        return Ok(selection);
    }
    if early_limit.is_some() {
        candidates.sort_by(|&(ga, sa), &(gb, sb)| {
            compare_mcp_session_time(groups, ga, sa, gb, sb)
        });
    } else {
        candidates.sort_unstable();
    }
    if let Some(limit) = early_limit {
        let mut offset = 0;
        let mut multiplier = 1usize;
        while offset < candidates.len() && selection.matches.len() < limit {
            let needed = limit - selection.matches.len();
            let batch_len = needed
                .saturating_mul(multiplier)
                .min(256.max(needed))
                .min(candidates.len() - offset);
            let stopped = eval_candidate_slice_with_cache(
                state,
                groups,
                &candidates[offset..offset + batch_len],
                query,
                text,
                facets_checked,
                early_limit,
                zh,
                &mut selection,
                warnings,
            )?;
            offset += batch_len;
            if stopped {
                break;
            }
            multiplier = multiplier.saturating_mul(2).min(16);
        }
    } else {
        eval_candidate_slice_with_cache(
            state,
            groups,
            &candidates,
            query,
            text,
            facets_checked,
            None,
            zh,
            &mut selection,
            warnings,
        )?;
    }
    Ok(selection)
}

#[allow(
    clippy::too_many_arguments,
    reason = "Slice evaluator coordinates cache probe, parallel misses, and ordered output"
)]
fn eval_candidate_slice_with_cache(
    state: &mut McpState,
    groups: &mut [McpGroup],
    slice: &[(usize, usize)],
    query: &Query,
    text: &query_text::TextQuery,
    facets_checked: bool,
    early_limit: Option<usize>,
    zh: bool,
    selection: &mut Selection,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    let mut hits: Vec<Option<(Arc<SessionData>, Vec<u8>)>> =
        Vec::with_capacity(slice.len());
    let mut misses: Vec<usize> = Vec::new();
    for (slot, &(g, s)) in slice.iter().enumerate() {
        let group = &groups[g];
        let session = group.session(s);
        if let Some((data, _, hit_warnings)) = probe_session_cache(
            &mut state.cache,
            group.info.scheme,
            session,
            zh,
        ) {
            hits.push(Some((data, hit_warnings)));
        } else {
            hits.push(None);
            misses.push(slot);
        }
    }

    let mut loaded: Vec<Option<ParallelLoad>> =
        (0..slice.len()).map(|_| None).collect();
    let mut group_providers: Vec<Option<Arc<dyn Provider>>> =
        vec![None; groups.len()];
    if !misses.is_empty() {
        for &slot in &misses {
            let g = slice[slot].0;
            if group_providers[g].is_none() {
                group_providers[g] = Some(groups[g].provider_arc());
            }
        }
        let providers_ref = &group_providers;
        let groups_ref: &[McpGroup] = groups;
        agent_dump_core::parallel::ordered(
            &misses,
            |&slot| {
                let (g, s) = slice[slot];
                let provider = providers_ref[g].as_ref().unwrap();
                let session = groups_ref[g].session(s);
                let sources = provider.change_sources(session);
                let before_stats: Vec<_> = sources
                    .iter()
                    .map(|p| (p.clone(), session_cache::stat_path(p)))
                    .collect();
                let mut diagnostics = Vec::new();
                let result = provider.read(session, zh, &mut |d| {
                    diagnostics.push(d);
                    Ok(())
                });
                ParallelLoad {
                    slot,
                    result,
                    sources,
                    before_stats,
                    diagnostics,
                }
            },
            |item| {
                let slot = item.slot;
                loaded[slot] = Some(item);
                Ok(())
            },
        )?;
    }

    for (slot, &(g, s)) in slice.iter().enumerate() {
        let group = &groups[g];
        let session = group.session(s);
        let data = if let Some((data, hit_warnings)) = hits[slot].take() {
            if !hit_warnings.is_empty() {
                warnings.write_all(&hit_warnings)?;
            }
            Some(data)
        } else if let Some(item) = loaded[slot].take() {
            match item.result {
                Ok(data) => {
                    let provider = group_providers[g].as_ref().unwrap();
                    match insert_preloaded_into_cache(
                        &mut state.cache,
                        group.info.scheme,
                        provider,
                        session,
                        data,
                        item.sources,
                        &item.before_stats,
                        item.diagnostics,
                        zh,
                        warnings,
                    ) {
                        Ok((cached_data, _)) => Some(cached_data),
                        Err(error) => {
                            selection.failures.insert((
                                group.info.name.into(),
                                session.id.clone(),
                            ));
                            writeln!(
                                warnings,
                                "{}",
                                i18n::terminal(
                                    "WARN_SESSION_READ_SKIPPED",
                                    zh,
                                    &[
                                        (
                                            "uri",
                                            format!(
                                                "{}://{}",
                                                group.info.scheme, session.id
                                            ),
                                        ),
                                        ("error", error.to_string()),
                                    ],
                                )
                            )?;
                            None
                        }
                    }
                }
                Err(error) => {
                    for diagnostic in &item.diagnostics {
                        writeln!(
                            warnings,
                            "{}",
                            diagnostics::record_warning(diagnostic, zh)
                        )?;
                    }
                    selection
                        .failures
                        .insert((group.info.name.into(), session.id.clone()));
                    writeln!(
                        warnings,
                        "{}",
                        i18n::terminal(
                            "WARN_SESSION_READ_SKIPPED",
                            zh,
                            &[
                                (
                                    "uri",
                                    format!(
                                        "{}://{}",
                                        group.info.scheme, session.id
                                    ),
                                ),
                                ("error", error.to_string()),
                            ],
                        )
                    )?;
                    None
                }
            }
        } else {
            None
        };
        if let Some(data) = data
            && let Some((snippet, rank)) = eval_evidence(
                group.info.name,
                &data,
                session,
                query,
                text,
                facets_checked,
            )
        {
            selection.matches.push(Match {
                group: g,
                session: s,
                snippet,
                rank,
            });
            if early_limit.is_some_and(|limit| selection.matches.len() >= limit)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[allow(
    clippy::too_many_arguments,
    reason = "Selection coordinates state, groups, window metadata, query, and warnings"
)]
fn select_with_state(
    state: &mut McpState,
    groups: &mut [McpGroup],
    window: Window,
    req_cutoff: Option<Timestamp>,
    fingerprints: &HashMap<&'static str, String>,
    query: &Query,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<Selection> {
    let text = query_text::TextQuery::new(
        query.keyword.as_deref().unwrap_or(""),
        query_text::Mode::Terms,
    );
    if text.literals.is_empty() && query.roles.is_none() && !query.has_facets()
    {
        return Ok(select_plain_list(groups, query));
    }
    if groups.is_empty() {
        return Ok(Selection::default());
    }
    let wants_index = !text.literals.is_empty() || query.has_facets();
    if !wants_index {
        let mut candidates = Vec::new();
        let mut path_cache = HashMap::new();
        for (g, group) in groups.iter().enumerate() {
            for s in 0..group.session_count() {
                let session = group.session(s);
                if query
                    .includes_path_cached(&session.directory, &mut path_cache)
                {
                    candidates.push((g, s));
                }
            }
        }
        let mut selection = eval_candidates_with_cache(
            state, groups, candidates, query, &text, false, zh, warnings,
        )?;
        sort_and_limit_selection(groups, &mut selection, query, &text, false);
        return Ok(selection);
    }

    let scoped = collect_scoped_groups(groups, query, &text);
    if scoped.positions.is_empty() {
        return Ok(Selection::default());
    }

    if state.search_index.is_none() {
        if let Ok(index) = SearchIndex::open() {
            state.search_index = Some(index);
            state.record_index_stats();
        } else {
            drop(scoped);
            let scanned: Vec<ScannedProvider> =
                groups.iter_mut().map(McpGroup::take_scanned).collect();
            return filter::select(&scanned, query, zh, warnings);
        }
    }

    let index_unchanged = state.index_stats_unchanged();
    if !index_unchanged {
        state.indexed_snapshots.clear();
    }

    let path_scope = scope_indexing_by_path(query, &text)
        .then(|| query.path.as_ref().map(|p| path_text(p)))
        .flatten();
    let now = Instant::now();

    let mut dirty_indices = Vec::new();
    for (idx, &(g, ref sessions)) in scoped.groups.iter().enumerate() {
        let info = groups[g].info;
        let can_skip = index_unchanged
            && fingerprints.get(info.name).is_some_and(|fp| {
                state.is_indexed_snapshot_valid(&IndexSnapshotCheck {
                    name: info.name,
                    window,
                    req_cutoff,
                    path_scope: path_scope.as_deref(),
                    fingerprint: fp,
                    session_count: sessions.len(),
                    now,
                })
            });
        if !can_skip {
            dirty_indices.push(idx);
        }
    }

    let mut dirty_providers: Vec<Arc<dyn Provider>> =
        Vec::with_capacity(dirty_indices.len());
    for &idx in &dirty_indices {
        let g = scoped.groups[idx].0;
        let provider = groups[g]
            .provider
            .as_ref()
            .map_or_else(|| Arc::from((groups[g].open)()), Arc::clone);
        dirty_providers.push(provider);
    }

    let indexed_result = (|| -> crate::Result<Selection> {
        let mut selection = Selection::default();
        if !dirty_indices.is_empty() {
            let index_groups: Vec<_> = dirty_indices
                .iter()
                .zip(dirty_providers.iter())
                .map(|(&idx, provider)| {
                    let (g, ref sessions) = scoped.groups[idx];
                    IndexGroup {
                        info: groups[g].info,
                        provider: provider.as_ref(),
                        sessions: sessions.as_ref(),
                    }
                })
                .collect();
            let index = state.search_index.as_mut().unwrap();
            let outcomes = index.update_groups(&index_groups, zh, warnings)?;
            for (&idx, (_, failed)) in dirty_indices.iter().zip(outcomes) {
                let (g, ref sessions) = scoped.groups[idx];
                let info = groups[g].info;
                if failed.is_empty()
                    && let Some(fp) = fingerprints.get(info.name)
                {
                    state.record_indexed_snapshot(
                        info.name,
                        IndexedSnapshot {
                            window,
                            cutoff: req_cutoff,
                            path_scope: path_scope.clone(),
                            fingerprint: fp.clone(),
                            session_count: sessions.len(),
                            indexed_at: now,
                        },
                    );
                }
                for id in failed {
                    let key = (info.name.to_owned(), id);
                    if scoped.positions.contains_key(&key) {
                        selection.failures.insert(key);
                    }
                }
            }
            state.record_index_stats();
        }

        let index = state.search_index.as_ref().unwrap();
        let keys: HashSet<(String, String)> =
            scoped.positions.keys().cloned().collect();
        if text.literals.is_empty() {
            let keys = if query.has_facets() {
                index.filter_facets(query, &keys)?
            } else {
                keys
            };
            for key in keys {
                if let Some(&(group, session)) = scoped.positions.get(&key) {
                    let title = groups[group].session(session).title.clone();
                    selection.matches.push(Match {
                        group,
                        session,
                        snippet: title,
                        rank: 0.0,
                    });
                }
            }
            return Ok(selection);
        }
        for result in index.search_with_facets(&text, query, &keys)? {
            if let Some(&(group, session)) =
                scoped.positions.get(&(result.provider, result.id))
            {
                selection.matches.push(Match {
                    group,
                    session,
                    snippet: result.snippet,
                    rank: result.rank,
                });
            }
        }
        Ok(selection)
    })();

    drop(scoped);
    if let Ok(mut selection) = indexed_result {
        if query.roles.is_some() {
            let candidates: Vec<(usize, usize)> = selection
                .matches
                .iter()
                .map(|m| (m.group, m.session))
                .collect();
            let mut evaluated = eval_candidates_with_cache(
                state, groups, candidates, query, &text, true, zh, warnings,
            )?;
            evaluated.failures.extend(selection.failures);
            sort_and_limit_selection(
                groups,
                &mut evaluated,
                query,
                &text,
                false,
            );
            return Ok(evaluated);
        }
        sort_and_limit_selection(groups, &mut selection, query, &text, true);
        Ok(selection)
    } else {
        state.reset_search_index();
        let scanned: Vec<ScannedProvider> =
            groups.iter_mut().map(McpGroup::take_scanned).collect();
        filter::select(&scanned, query, zh, warnings)
    }
}

fn write_mcp_list_json(
    scan: &McpScan,
    selection: &Selection,
    query: &Query,
    locations: Option<&BTreeMap<(usize, usize), Vec<context::Location>>>,
    out: &mut impl Write,
) -> crate::Result<bool> {
    let search = query.mode == query_text::Mode::Terms;
    let records: Vec<_> = selection
        .matches
        .iter()
        .map(|matched| {
            let group = &scan.groups[matched.group];
            let mut value = machine::session_record(
                group.info,
                group.session(matched.session),
            );
            if search {
                value["rank"] = json!(matched.rank);
                value["snippet"] = json!(matched.snippet);
                if let Some(locations) = locations {
                    value["locations"] =
                        json!(locations.get(&(matched.group, matched.session)));
                }
            }
            value
        })
        .collect();
    let mut failed_sessions: Vec<_> = selection
        .failures
        .iter()
        .map(|(provider, id)| json!({"provider": provider, "id": id}))
        .collect();
    failed_sessions.sort_by_key(Value::to_string);
    failed_sessions.dedup();
    let success = !scan.groups.is_empty()
        || (scan.failed_providers.is_empty() && query.providers.is_some());
    serde_json::to_writer(
        &mut *out,
        &json!({
            "schema_version": 1,
            "kind": if search { "search" } else { "list" },
            "status": if !success {
                "error"
            } else if !scan.failed_providers.is_empty()
                || !failed_sessions.is_empty()
            {
                "partial"
            } else {
                "ok"
            },
            "failed_providers": scan.failed_providers,
            "failed_sessions": failed_sessions,
            "error": if success { None } else { Some("no_available_provider") },
            "data": records
        }),
    )?;
    writeln!(out)?;
    Ok(success)
}

fn locate_matches(
    state: &mut McpState,
    groups: &mut [McpGroup],
    selection: &mut Selection,
    query: &Query,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<BTreeMap<(usize, usize), Vec<context::Location>>> {
    let mut locations = BTreeMap::new();
    if selection.matches.is_empty() {
        return Ok(locations);
    }
    let mut hits: Vec<Option<CachedProbeHit>> =
        Vec::with_capacity(selection.matches.len());
    let mut misses: Vec<usize> = Vec::new();
    for (idx, matched) in selection.matches.iter().enumerate() {
        let group = &groups[matched.group];
        let session = group.session(matched.session);
        if let Some(hit) = probe_session_cache(
            &mut state.cache,
            group.info.scheme,
            session,
            zh,
        ) {
            hits.push(Some(hit));
        } else {
            hits.push(None);
            misses.push(idx);
        }
    }

    let mut loaded: Vec<Option<ParallelLoad>> =
        (0..selection.matches.len()).map(|_| None).collect();
    let mut group_providers: Vec<Option<Arc<dyn Provider>>> =
        vec![None; groups.len()];
    if !misses.is_empty() {
        for &idx in &misses {
            let g = selection.matches[idx].group;
            if group_providers[g].is_none() {
                group_providers[g] = Some(groups[g].provider_arc());
            }
        }
        let providers_ref = &group_providers;
        let groups_ref: &[McpGroup] = groups;
        let matches_ref = &selection.matches;
        agent_dump_core::parallel::ordered(
            &misses,
            |&idx| {
                let matched = &matches_ref[idx];
                let provider = providers_ref[matched.group].as_ref().unwrap();
                let session =
                    groups_ref[matched.group].session(matched.session);
                let sources = provider.change_sources(session);
                let before_stats: Vec<_> = sources
                    .iter()
                    .map(|p| (p.clone(), session_cache::stat_path(p)))
                    .collect();
                let mut diagnostics = Vec::new();
                let result = provider.read(session, zh, &mut |d| {
                    diagnostics.push(d);
                    Ok(())
                });
                ParallelLoad {
                    slot: idx,
                    result,
                    sources,
                    before_stats,
                    diagnostics,
                }
            },
            |item| {
                let slot = item.slot;
                loaded[slot] = Some(item);
                Ok(())
            },
        )?;
    }

    let mut ready: Vec<((usize, usize), Arc<SessionData>, String)> =
        Vec::with_capacity(selection.matches.len());
    let mut failures = Vec::new();
    for (idx, matched) in selection.matches.iter().enumerate() {
        let group = &groups[matched.group];
        let session = group.session(matched.session);
        if let Some((data, revision, hit_warnings)) = hits[idx].take() {
            if !hit_warnings.is_empty() {
                warnings.write_all(&hit_warnings)?;
            }
            ready.push(((matched.group, matched.session), data, revision));
        } else if let Some(item) = loaded[idx].take() {
            match item.result {
                Ok(data) => {
                    let provider =
                        group_providers[matched.group].as_ref().unwrap();
                    match insert_preloaded_into_cache(
                        &mut state.cache,
                        group.info.scheme,
                        provider,
                        session,
                        data,
                        item.sources,
                        &item.before_stats,
                        item.diagnostics,
                        zh,
                        warnings,
                    ) {
                        Ok((cached_data, revision)) => {
                            ready.push((
                                (matched.group, matched.session),
                                cached_data,
                                revision,
                            ));
                        }
                        Err(error) => {
                            failures.push((
                                group.info.name.into(),
                                session.id.clone(),
                            ));
                            writeln!(
                                warnings,
                                "{}",
                                Diagnostic::unexpected(error.as_ref(), zh)
                                    .render(zh)
                            )?;
                        }
                    }
                }
                Err(error) => {
                    for diagnostic in &item.diagnostics {
                        writeln!(
                            warnings,
                            "{}",
                            diagnostics::record_warning(diagnostic, zh)
                        )?;
                    }
                    failures.push((group.info.name.into(), session.id.clone()));
                    writeln!(
                        warnings,
                        "{}",
                        Diagnostic::unexpected(error.as_ref(), zh).render(zh)
                    )?;
                }
            }
        }
    }
    selection.failures.extend(failures);

    if ready.len() > 4 {
        agent_dump_core::parallel::ordered(
            &ready,
            |(key, data, revision)| {
                (*key, context::locate_with_revision(data, revision, query))
            },
            |(key, found)| {
                locations.insert(key, found);
                Ok(())
            },
        )?;
    } else {
        for (key, data, revision) in &ready {
            locations.insert(
                *key,
                context::locate_with_revision(data, revision, query),
            );
        }
    }
    Ok(locations)
}

fn run_list_tool(
    kind: &str,
    query: &Query,
    scope: WindowScope,
    locate: bool,
    state: &mut McpState,
    zh: bool,
    warnings: &mut impl Write,
) -> ToolResult {
    let result = (|| -> crate::Result<(bool, Vec<u8>)> {
        let DiscoveryOutcome {
            mut scan,
            window,
            cutoff,
            fingerprints,
        } = discover_with_state(state, query, scope, zh, warnings)?;
        let mut selection = select_with_state(
            state,
            &mut scan.groups,
            window,
            cutoff,
            &fingerprints,
            query,
            zh,
            warnings,
        )?;
        let locations = if locate {
            locate_matches(
                state,
                &mut scan.groups,
                &mut selection,
                query,
                zh,
                warnings,
            )?
        } else {
            BTreeMap::new()
        };
        let mut output = Vec::new();
        let success = write_mcp_list_json(
            &scan,
            &selection,
            query,
            locate.then_some(&locations),
            &mut output,
        )?;
        Ok((success, output))
    })();
    match result {
        Ok((success, output)) => tool_raw_json(output, kind, !success),
        Err(error) => tool_error(kind, "internal_error", error.to_string()),
    }
}

fn prewarm_discovered_uri(uri: &str, state: &mut McpState, zh: bool) {
    let Some((registration, id)) = registry::for_uri(uri) else {
        return;
    };
    let Some((session, provider)) =
        state.lookup_discovered_session(&registration.info, id)
    else {
        return;
    };
    // Pre-warming `state.cache` skips `provider.find(id)` inside `run_uri_tool`;
    // captured warnings replay when `run_uri_tool` reads the cached entry.
    let mut sink = io::sink();
    let _ = state.cache.get_or_load_for_locate_with(
        registration.info.scheme,
        || Box::new(SharedProvider(provider)),
        &session,
        zh,
        &mut sink,
    );
}

fn call_head_session(
    arguments: Value,
    state: &mut McpState,
    zh: bool,
    warnings: &mut impl Write,
) -> ToolResult {
    let args: HeadArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(error) => {
            return tool_error("head", "invalid_arguments", error.to_string());
        }
    };
    if let Some((registration, id)) = registry::for_uri(&args.uri)
        && let Some((session, _provider)) =
            state.lookup_discovered_session(&registration.info, id)
    {
        let mut record = machine::session_record(&registration.info, &session);
        record["project"] = json!(session.project);
        record["version"] = session.version.clone();
        record["subtargets"] = json!(session.subtargets);
        let mut output = Vec::new();
        if serde_json::to_writer(
            &mut output,
            &json!({
                "schema_version": 1,
                "kind": "head",
                "status": "ok",
                "data": record
            }),
        )
        .is_ok()
        {
            return tool_raw_json(output, "head", false);
        }
    }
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
    run_uri_tool("head", &operation, &mut state.cache, zh, warnings)
}

fn call_read_session_page(
    arguments: Value,
    state: &mut McpState,
    zh: bool,
    warnings: &mut impl Write,
) -> ToolResult {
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
    prewarm_discovered_uri(&args.uri, state, zh);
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
    run_uri_tool("read", &operation, &mut state.cache, zh, warnings)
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
    state: &mut McpState,
    zh: bool,
    warnings: &mut impl Write,
) -> ToolResult {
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
    prewarm_discovered_uri(&args.uri, state, zh);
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
    run_uri_tool("context", &operation, &mut state.cache, zh, warnings)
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
    cache: &mut uri_workflow::SessionCache,
    zh: bool,
    warnings: &mut impl Write,
) -> ToolResult {
    let mut diagnostics = Vec::new();
    let result = uri_workflow::run_classified_with_cache_vec(
        operation,
        cache,
        zh,
        &mut diagnostics,
    );
    match result {
        Ok((uri_workflow::RunOutcome::Succeeded, output)) => {
            let _ = warnings.write_all(&diagnostics);
            tool_raw_json(output, kind, false)
        }
        Ok((outcome, _)) => {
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
        let mut state = McpState::default();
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
            &mut state,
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
            &mut state,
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
            &mut state,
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
            &mut state,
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
            &mut state,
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
            &mut state,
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
            &mut state,
            false,
            &mut warnings,
        )
        .unwrap();
        assert_eq!(invalid_days["isError"], json!(true));
    }

    #[test]
    fn raw_json_streaming_envelope_preserves_content_and_structured_content() {
        let payload = r#"{"schema_version":1,"kind":"context","status":"ok","data":{"text":"line1\n\"quoted\" 中文"}}"#;
        let response = RpcResponse::ToolCall {
            id: json!(42),
            result: ToolResult {
                payload: ToolPayload::RawJson(payload.into()),
                is_error: false,
            },
        };
        let mut out = Vec::new();
        write_response(&mut out, &response).unwrap();
        let line = String::from_utf8(out).unwrap();
        assert!(line.ends_with('\n'));
        let parsed: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["id"], json!(42));
        assert_eq!(parsed["result"]["isError"], json!(false));
        let text = parsed["result"]["content"][0]["text"].as_str().unwrap();
        let from_text: Value = serde_json::from_str(text).unwrap();
        assert_eq!(from_text, parsed["result"]["structuredContent"]);
        assert_eq!(from_text["data"]["text"], "line1\n\"quoted\" 中文");
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("agent-dump-mcp-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct DirProvider {
        root: PathBuf,
        is_file_root: bool,
    }

    impl Provider for DirProvider {
        fn discover(
            &mut self,
            _: Window,
            _: &mut DiagnosticSink<'_>,
        ) -> crate::Result<Discovery> {
            Ok(Discovery::default())
        }

        fn find(
            &mut self,
            _: &str,
            _: &mut DiagnosticSink<'_>,
        ) -> crate::Result<Lookup> {
            Ok(Lookup::default())
        }

        fn read(
            &self,
            _: &Session,
            _: bool,
            _: &mut DiagnosticSink<'_>,
        ) -> crate::Result<SessionData> {
            unreachable!()
        }

        fn source_root(&self) -> &Path {
            &self.root
        }

        fn select_source(&mut self) -> crate::Result<Option<&Path>> {
            Ok(Some(&self.root))
        }

        fn search_roots(&self) -> crate::Result<SearchRoots> {
            Ok(vec![("root", self.root.clone())])
        }

        fn protected_roots(&mut self) -> crate::Result<Vec<PathBuf>> {
            let _ = self.is_file_root;
            Ok(vec![self.root.clone()])
        }
    }

    #[test]
    fn tree_snapshot_scales_past_8192_and_detects_all_fs_mutations() {
        let tmp = TestDir::new();
        let sessions_dir = tmp.path().join("sessions");
        for bucket in 0..42 {
            let dir = sessions_dir.join(format!("2026/01/{bucket:02}"));
            std::fs::create_dir_all(&dir).unwrap();
            for i in 0..200 {
                std::fs::write(
                    dir.join(format!("rollout-{bucket:02}-{i:03}.jsonl")),
                    "{}",
                )
                .unwrap();
            }
        }
        // Deep path (> depth 6) must also snapshot cleanly.
        let deep = sessions_dir.join("a/b/c/d/e/f/g/h");
        std::fs::create_dir_all(&deep).unwrap();
        let deep_file = deep.join("nested.jsonl");
        std::fs::write(&deep_file, "v1").unwrap();

        let mut provider = DirProvider {
            root: sessions_dir,
            is_file_root: false,
        };
        let snap = uri_workflow::snapshot_provider_tree("codex", &mut provider)
            .expect("8400+ files and depth >6 must snapshot");
        assert!(snap.is_unchanged());
        assert!(snap.paths_unchanged(std::slice::from_ref(&deep_file)));

        // 1. Modify existing deep file
        std::fs::write(&deep_file, "v2-edited").unwrap();
        assert!(!snap.is_unchanged());
        assert!(!snap.paths_unchanged(std::slice::from_ref(&deep_file)));

        let snap2 =
            uri_workflow::snapshot_provider_tree("codex", &mut provider)
                .unwrap();
        assert!(snap2.is_unchanged());

        // 2. Create new file in deep nested dir
        let added = deep.join("added.jsonl");
        std::fs::write(&added, "new").unwrap();
        assert!(!snap2.is_unchanged());

        let snap3 =
            uri_workflow::snapshot_provider_tree("codex", &mut provider)
                .unwrap();
        assert!(snap3.is_unchanged());

        // 3. Delete file
        std::fs::remove_file(&added).unwrap();
        assert!(!snap3.is_unchanged());

        // 4. SQLite DB + WAL mutation detection
        let db = tmp.path().join("opencode.db");
        std::fs::write(&db, "db-v1").unwrap();
        let mut db_provider = DirProvider {
            root: db.clone(),
            is_file_root: true,
        };
        let db_snap =
            uri_workflow::snapshot_provider_tree("opencode", &mut db_provider)
                .unwrap();
        assert!(db_snap.is_unchanged());
        let wal = tmp.path().join("opencode.db-wal");
        std::fs::write(&wal, "wal-bytes").unwrap();
        assert!(!db_snap.is_unchanged());
        assert!(!db_snap.paths_unchanged(&[db, wal]));

        // 5. Claude skips tool-results/ noise
        let claude_root = tmp.path().join("claude_owner");
        let proj = claude_root.join("projects/p1/s1");
        let tool_res = proj.join("tool-results");
        std::fs::create_dir_all(&tool_res).unwrap();
        let main_jsonl = claude_root.join("projects/p1/s1.jsonl");
        std::fs::write(&main_jsonl, "{}").unwrap();
        let mut claude_provider = DirProvider {
            root: claude_root,
            is_file_root: false,
        };
        let claude_snap = uri_workflow::snapshot_provider_tree(
            "claude",
            &mut claude_provider,
        )
        .unwrap();
        std::fs::write(tool_res.join("noisy.txt"), "ignored").unwrap();
        assert!(claude_snap.is_unchanged());
        std::fs::write(&main_jsonl, "{\"updated\":true}").unwrap();
        assert!(!claude_snap.is_unchanged());
    }

    #[test]
    fn discovery_cache_subsumes_narrower_windows_and_bounds_entries() {
        let tmp = TestDir::new();
        let file = tmp.path().join("s1.jsonl");
        std::fs::write(&file, "{}").unwrap();
        let mut provider = DirProvider {
            root: tmp.path().to_path_buf(),
            is_file_root: false,
        };
        let snap = Arc::new(
            uri_workflow::snapshot_provider_tree("codex", &mut provider)
                .unwrap(),
        );
        let provider_arc: Arc<dyn Provider> = Arc::new(provider);
        let mut state = McpState::default();
        let now = Timestamp::now();
        let session =
            Session::new("s1".into(), "title".into(), file.clone(), now, now);
        let sessions = Arc::new(vec![session]);

        // Store 7-day window, then widen to 30-day and 365-day: wider subsumes narrower.
        for days in [7_i64, 30, 365] {
            let cutoff = Timestamp::days_ago(days).unwrap();
            state.store_discovery(
                "codex",
                CachedProviderDiscovery {
                    window: Window::Updated(days),
                    cutoff: Some(cutoff),
                    provider: Arc::clone(&provider_arc),
                    snapshot: Arc::clone(&snap),
                    available: true,
                    sessions: Arc::clone(&sessions),
                    id_index: None,
                    has_failures: false,
                    warnings: Vec::new(),
                    zh: false,
                    last_used: 0,
                },
            );
        }
        assert_eq!(state.discoveries["codex"].len(), 1);

        // Narrower 14-day lookup reuses the cached 365-day discovery.
        let hit = state.lookup_cached_discovery(
            "codex",
            Window::Updated(14),
            Some(Timestamp::days_ago(14).unwrap()),
            false,
        );
        assert!(hit.is_some());

        // URI fast lookup hits before mutation and invalidates immediately after.
        let codex_info = &registry::for_name("codex").unwrap().info;
        assert!(state.lookup_discovered_session(codex_info, "s1").is_some());
        std::fs::write(&file, "{\"changed\":1}").unwrap();
        assert!(state.lookup_discovered_session(codex_info, "s1").is_none());
    }
}
