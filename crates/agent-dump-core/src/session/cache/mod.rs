use crate::providers::contract::{DiagnosticSink, Provider};
use crate::session::{Session, SessionData};
use std::collections::VecDeque;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq)]
struct PathSignal {
    path: PathBuf,
    modified: Option<SystemTime>,
    changed: Option<i128>,
    size: Option<u64>,
}

pub type StatEntry = (Option<SystemTime>, Option<i128>, Option<u64>);
pub type StatCache = std::collections::HashMap<PathBuf, StatEntry>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSignal {
    updated: i64,
    title: String,
    sources: Vec<PathSignal>,
    fingerprint: Option<(PathBuf, String)>,
}

impl SessionSignal {
    pub fn signature(&self) -> String {
        use std::fmt::Write;
        fn write_json_ascii_str(out: &mut String, s: &str) {
            out.push('"');
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\x08' => out.push_str("\\b"),
                    '\x0c' => out.push_str("\\f"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 0x20 => {
                        let _ = write!(out, "\\u{:04x}", c as u32);
                    }
                    c if c.is_ascii() => out.push(c),
                    c => {
                        for unit in c.encode_utf16(&mut [0; 2]) {
                            let _ = write!(out, "\\u{unit:04x}");
                        }
                    }
                }
            }
            out.push('"');
        }

        let mut encoded = String::with_capacity(128 + self.title.len());
        encoded.push('[');
        let iso = crate::session::timestamp::Timestamp::from_microsecond(
            self.updated,
        )
        .unwrap()
        .iso_utc();
        write_json_ascii_str(&mut encoded, &iso);
        encoded.push_str(",[");
        if let Some((path, token)) = &self.fingerprint {
            encoded.push_str("\"fp\",");
            write_json_ascii_str(
                &mut encoded,
                &crate::storage::source_io::path_text(path),
            );
            encoded.push(',');
            write_json_ascii_str(&mut encoded, token);
        } else {
            for (i, source) in self.sources.iter().enumerate() {
                if i > 0 {
                    encoded.push(',');
                }
                encoded.push('[');
                write_json_ascii_str(
                    &mut encoded,
                    &crate::storage::source_io::path_text(&source.path),
                );
                encoded.push(',');
                match source.modified {
                    Some(time) => {
                        let nanos =
                            crate::storage::source_io::system_time_nanos(time);
                        let _ = write!(encoded, "{nanos}");
                    }
                    None => encoded.push_str("null"),
                }
                encoded.push(',');
                match source.changed {
                    Some(changed) => {
                        let _ = write!(encoded, "{changed}");
                    }
                    None => encoded.push_str("null"),
                }
                encoded.push(',');
                match source.size {
                    Some(size) => {
                        let _ = write!(encoded, "{size}");
                    }
                    None => encoded.push_str("null"),
                }
                encoded.push(']');
            }
        }
        encoded.push_str("],");
        write_json_ascii_str(&mut encoded, &self.title);
        encoded.push(']');
        encoded
    }

    pub fn new(provider: &(impl Provider + ?Sized), session: &Session) -> Self {
        let mut cache = std::collections::HashMap::new();
        Self::new_with_cache(provider, session, &mut cache)
    }

    pub fn new_with_cache(
        provider: &(impl Provider + ?Sized),
        session: &Session,
        stat_cache: &mut StatCache,
    ) -> Self {
        if let Some(token) = provider.session_fingerprint(session) {
            // Keep source_path size cached once per DB for callers like
            // SearchIndex byte-budget estimation.
            stat_cache
                .entry(session.source_path.clone())
                .or_insert_with(|| stat_path(&session.source_path));
            return Self {
                updated: session.updated_at.as_microsecond(),
                title: session.title.clone(),
                sources: Vec::new(),
                fingerprint: Some((session.source_path.clone(), token)),
            };
        }
        let mut sources = Vec::new();
        for path in provider.change_sources(session) {
            if sources
                .iter()
                .any(|signal: &PathSignal| signal.path == path)
            {
                continue;
            }
            let (modified, changed, size) =
                if let Some(&cached) = stat_cache.get(&path) {
                    cached
                } else {
                    let entry = stat_path(&path);
                    stat_cache.insert(path.clone(), entry);
                    entry
                };
            sources.push(PathSignal {
                path,
                modified,
                changed,
                size,
            });
        }
        Self {
            updated: session.updated_at.as_microsecond(),
            title: session.title.clone(),
            sources,
            fingerprint: None,
        }
    }
}

pub fn stat_path(path: &Path) -> StatEntry {
    let metadata = path.metadata().ok();
    (
        metadata
            .as_ref()
            .and_then(|metadata| metadata.modified().ok()),
        metadata
            .as_ref()
            .and_then(crate::storage::source_io::changed_time),
        metadata.map(|metadata| metadata.len()),
    )
}

#[derive(Clone, Debug)]
pub struct SharedReadError(Arc<dyn std::error::Error + Send + Sync>);

impl fmt::Display for SharedReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::error::Error for SharedReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

type Outcome = std::result::Result<Arc<SessionData>, SharedReadError>;

// Bounded primarily by `RETAINED_BYTES` so workloads with dozens to hundreds
// of small/medium sessions (e.g. `locate=true` bursts) avoid LRU thrashing.
pub const DEFAULT_ENTRY_LIMIT: usize = 1024;
pub const RETAINED_BYTES: usize = 128 << 20;

struct Load {
    identity: (String, String),
    signal: SessionSignal,
    outcome: OnceLock<Outcome>,
    bytes: OnceLock<usize>,
}

struct Entry {
    load: Arc<Load>,
    leases: usize,
    retain: bool,
}

impl Entry {
    fn idle(&self) -> bool {
        self.load.outcome.get().is_some() && self.leases == 0
    }

    fn bytes(&self) -> usize {
        self.load.bytes.get().copied().unwrap_or(0)
    }
}

fn value_estimated_len(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Null => 4,
        serde_json::Value::Bool(flag) => {
            if *flag {
                4
            } else {
                5
            }
        }
        serde_json::Value::Number(number) => number.as_str().len(),
        serde_json::Value::String(text) => text.len().saturating_add(2),
        serde_json::Value::Array(items) => {
            items.iter().fold(2_usize, |acc, item| {
                acc.saturating_add(value_estimated_len(item))
                    .saturating_add(1)
            })
        }
        serde_json::Value::Object(map) => map_estimated_len(map),
    }
}

fn map_estimated_len(
    map: &serde_json::Map<String, serde_json::Value>,
) -> usize {
    map.iter().fold(2_usize, |acc, (key, value)| {
        acc.saturating_add(key.len())
            .saturating_add(value_estimated_len(value))
            .saturating_add(4)
    })
}

fn opt_str_len(value: Option<&String>) -> usize {
    value.map_or(4, |text| text.len().saturating_add(2))
}

fn part_estimated_len(part: &crate::session::Part) -> usize {
    use crate::session::Part;
    match part {
        Part::Text(part) | Part::Reasoning(part) => {
            48_usize.saturating_add(part.text.len())
        }
        Part::Plan(part) => 64_usize
            .saturating_add(part.input.len())
            .saturating_add(part.approval_status.len())
            .saturating_add(value_estimated_len(&part.output)),
        Part::Tool(part) => 96_usize
            .saturating_add(part.tool.len())
            .saturating_add(part.call_id.len())
            .saturating_add(part.title.len())
            .saturating_add(opt_str_len(part.subagent_type.as_ref()))
            .saturating_add(opt_str_len(part.nickname.as_ref()))
            .saturating_add(opt_str_len(part.subagent_id.as_ref()))
            .saturating_add(map_estimated_len(&part.state)),
        Part::Image(part) => 48_usize
            .saturating_add(opt_str_len(part.mime_type.as_ref()))
            .saturating_add(value_estimated_len(&part.data)),
        Part::StepStart(part) | Part::StepFinish(part) => 48_usize
            .saturating_add(value_estimated_len(&part.reason))
            .saturating_add(value_estimated_len(&part.tokens))
            .saturating_add(value_estimated_len(&part.cost)),
        Part::Unknown(part) => 40_usize
            .saturating_add(part.kind.len())
            .saturating_add(part.data.as_ref().map_or(0, value_estimated_len)),
    }
}

fn message_estimated_len(message: &crate::session::Message) -> usize {
    let mut total = 128_usize
        .saturating_add(message.id.len())
        .saturating_add(message.role.len())
        .saturating_add(opt_str_len(message.agent.as_ref()))
        .saturating_add(opt_str_len(message.mode.as_ref()))
        .saturating_add(opt_str_len(message.provider.as_ref()))
        .saturating_add(opt_str_len(message.nickname.as_ref()))
        .saturating_add(opt_str_len(message.subagent_id.as_ref()))
        .saturating_add(opt_str_len(message.tool_call_id.as_ref()))
        .saturating_add(opt_str_len(message.entry_id.as_ref()))
        .saturating_add(message.model.as_ref().map_or(4, value_estimated_len))
        .saturating_add(value_estimated_len(&message.time_completed))
        .saturating_add(
            message.entry_type.as_ref().map_or(0, value_estimated_len),
        )
        .saturating_add(
            message.parent_id.as_ref().map_or(0, value_estimated_len),
        )
        .saturating_add(map_estimated_len(&message.tokens))
        .saturating_add(map_estimated_len(&message.extra))
        .saturating_add(message.metadata.as_ref().map_or(0, map_estimated_len));
    for part in &message.parts {
        total = total.saturating_add(part_estimated_len(part));
    }
    total
}

pub fn serialized_len(data: &SessionData) -> usize {
    let mut total = 160_usize
        .saturating_add(data.id.len())
        .saturating_add(data.title.len())
        .saturating_add(value_estimated_len(&data.slug))
        .saturating_add(value_estimated_len(&data.directory))
        .saturating_add(value_estimated_len(&data.version))
        .saturating_add(value_estimated_len(&data.summary_files))
        .saturating_add(data.metadata.as_ref().map_or(0, value_estimated_len))
        .saturating_add(map_estimated_len(&data.extra))
        .saturating_add(map_estimated_len(&data.stats.extra));
    for message in &data.messages {
        total = total.saturating_add(message_estimated_len(message));
    }
    total
}

pub struct SessionDataCache {
    entries: Mutex<VecDeque<Entry>>,
    ready: Condvar,
    completed_limit: usize,
    byte_limit: usize,
}

impl Default for SessionDataCache {
    fn default() -> Self {
        Self::new(DEFAULT_ENTRY_LIMIT, RETAINED_BYTES)
    }
}

impl SessionDataCache {
    pub const fn new(completed_limit: usize, byte_limit: usize) -> Self {
        Self {
            entries: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            completed_limit,
            byte_limit,
        }
    }

    pub fn get(
        &self,
        name: &str,
        provider: &(impl Provider + ?Sized),
        session: &Session,
        zh: bool,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Arc<SessionData>> {
        let lease = self.lease(name, provider, session, zh, diagnostics)?;
        lease.load.bytes.get_or_init(|| serialized_len(&lease.data));
        if let Some(entry) = self
            .entries
            .lock()
            .unwrap()
            .iter_mut()
            .find(|entry| Arc::ptr_eq(&entry.load, &lease.load))
        {
            entry.retain = true;
        }
        Ok(lease.data.clone())
    }

    pub fn lease(
        &self,
        name: &str,
        provider: &(impl Provider + ?Sized),
        session: &Session,
        zh: bool,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<SessionLease<'_>> {
        let identity = (name.to_owned(), session.id.clone());
        let (load, should_load) = loop {
            let signal = SessionSignal::new(provider, session);
            let mut entries = self.entries.lock().unwrap();
            let position = entries
                .iter()
                .position(|entry| entry.load.identity == identity);
            if let Some(position) = position {
                let load = entries[position].load.clone();
                if load.signal != signal && load.outcome.get().is_none() {
                    drop(
                        self.ready
                            .wait_while(entries, |_| {
                                load.outcome.get().is_none()
                            })
                            .unwrap(),
                    );
                    continue;
                }
                let mut entry = entries.remove(position).unwrap();
                if load.signal == signal {
                    entry.leases += 1;
                    entries.push_back(entry);
                    drop(entries);
                    break (load, false);
                }
            }
            let load = Arc::new(Load {
                identity,
                signal,
                outcome: OnceLock::new(),
                bytes: OnceLock::new(),
            });
            entries.push_back(Entry {
                load: load.clone(),
                leases: 1,
                retain: false,
            });
            drop(entries);
            break (load, true);
        };
        if should_load {
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    provider.read(session, zh, diagnostics)
                }));
            let (outcome, panic) = match result {
                Ok(result) => (
                    result
                        .map(Arc::new)
                        .map_err(|error| SharedReadError(error.into())),
                    None,
                ),
                Err(panic) => (
                    Err(SharedReadError(
                        crate::Error::from("session reader panicked").into(),
                    )),
                    Some(panic),
                ),
            };
            let mut entries = self.entries.lock().unwrap();
            let failed = outcome.is_err();
            assert!(load.outcome.set(outcome).is_ok());
            if let Some(position) = entries
                .iter()
                .position(|entry| Arc::ptr_eq(&entry.load, &load))
            {
                let entry = entries.remove(position).unwrap();
                if !failed {
                    entries.push_back(entry);
                }
            }
            self.evict(&mut entries);
            self.ready.notify_all();
            drop(entries);
            if let Some(panic) = panic {
                std::panic::resume_unwind(panic);
            }
        } else {
            let entries = self.entries.lock().unwrap();
            drop(
                self.ready
                    .wait_while(entries, |_| load.outcome.get().is_none())
                    .unwrap(),
            );
        }
        match load.outcome.get().unwrap() {
            Ok(data) => Ok(SessionLease {
                cache: self,
                data: data.clone(),
                load,
            }),
            Err(error) => Err(Box::new(error.clone())),
        }
    }

    fn evict(&self, entries: &mut VecDeque<Entry>) {
        entries
            .retain(|entry| !entry.idle() || entry.bytes() <= self.byte_limit);
        let mut completed = entries.iter().filter(|entry| entry.idle()).count();
        let mut bytes: usize = entries
            .iter()
            .filter(|entry| entry.idle())
            .map(Entry::bytes)
            .sum();
        while completed > self.completed_limit || bytes > self.byte_limit {
            let position = entries.iter().position(Entry::idle).unwrap();
            let entry = entries.remove(position).unwrap();
            completed -= 1;
            bytes -= entry.bytes();
        }
    }
}

pub struct SessionLease<'a> {
    cache: &'a SessionDataCache,
    load: Arc<Load>,
    data: Arc<SessionData>,
}

impl Deref for SessionLease<'_> {
    type Target = SessionData;

    fn deref(&self) -> &SessionData {
        &self.data
    }
}

impl DerefMut for SessionLease<'_> {
    fn deref_mut(&mut self) -> &mut SessionData {
        Arc::make_mut(&mut self.data)
    }
}

impl Drop for SessionLease<'_> {
    fn drop(&mut self) {
        let mut entries = self.cache.entries.lock().unwrap();
        if let Some(position) = entries
            .iter()
            .position(|entry| Arc::ptr_eq(&entry.load, &self.load))
        {
            let entry = &mut entries[position];
            entry.leases -= 1;
            if entry.leases == 0 && !entry.retain {
                entries.remove(position);
            }
            self.cache.evict(&mut entries);
        }
        drop(entries);
    }
}

#[cfg(test)]
mod tests;
