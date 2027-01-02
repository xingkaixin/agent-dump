pub(super) mod transcript;
mod workspace;

use crate::compat::value::{text, truthy};
use crate::output::formats::OutputFormat;
use crate::providers::contract::{Provider, Window};
use crate::providers::serde_stream::{KeySeed, OptStrSeed, ignore_other};
use crate::providers::sqlite::cache::{
    SnapshotQuery, SqliteDiscoveryCache, WindowScopeKind, database_signature,
    db_key,
};
use crate::providers::sqlite::connection::{
    ContentHash, Hasher64, Readers, hash_bytes,
};
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData, epoch_seconds, parse_timestamp};
use rusqlite::{Connection, Statement, ToSql, types::ValueRef};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const BUBBLE_VALUES_SQL: &str = "SELECT rowid, value FROM cursorDiskKV \
     WHERE key >= ? AND key < ?";

type RequestMappings = Vec<(String, String)>;
type RawComposer = (ComposerMeta, Vec<u8>);

#[derive(Clone, Copy)]
enum Cutoff {
    Created(Timestamp),
    Updated(Timestamp),
}

pub struct Cursor {
    database: PathBuf,
    resolve_database: Box<dyn Fn() -> crate::Result<PathBuf> + Send + Sync>,
    readers: Readers,
}

impl Cursor {
    pub fn open() -> Self {
        Self {
            database: PathBuf::from("."),
            resolve_database: Box::new(database_path),
            readers: Readers::default(),
        }
    }

    fn directories(
        &self,
        target_ids: &HashSet<&str>,
    ) -> HashMap<String, String> {
        self.database
            .parent()
            .and_then(Path::parent)
            .map(|user| workspace::directories(user, target_ids))
            .unwrap_or_default()
    }

    fn cache_sources(&self) -> Vec<PathBuf> {
        let mut sources = vec![self.database.clone()];
        if let Some(user) = self.database.parent().and_then(Path::parent) {
            sources.push(user.join("workspaceStorage"));
        }
        sources
    }

    fn sessions(
        &self,
        connection: &Connection,
        cutoff: Option<Cutoff>,
        ws_scan: Option<&workspace::WorkspaceScan>,
        discovery_cache: Option<&mut SqliteDiscoveryCache>,
    ) -> crate::Result<(Vec<Session>, Option<RequestMappings>)> {
        let mut bubble_stmt = connection.prepare(BUBBLE_VALUES_SQL)?;
        let mut subagent_stmt = connection
            .prepare("SELECT value FROM cursorDiskKV WHERE key = ?")?;
        let mut stmt = connection.prepare(
            "SELECT rowid, key, value FROM cursorDiskKV \
             WHERE key >= 'composerData:' AND key < 'composerData;'",
        )?;
        let mut rows = stmt.query([])?;
        let mut ordered: Vec<(i64, Session, u64)> = Vec::new();
        let mut request_map: HashMap<String, (i64, String)> = HashMap::new();
        let mut skipped_by_cutoff = false;
        while let Some(row) = rows.next()? {
            let rowid: i64 = row.get(0)?;
            let composer_key = match row.get_ref(1)? {
                ValueRef::Text(b) => std::str::from_utf8(b).unwrap_or(""),
                _ => "",
            };
            let (ValueRef::Text(bytes) | ValueRef::Blob(bytes)) =
                row.get_ref(2)?
            else {
                continue;
            };
            let Some(meta) = composer_meta_from_slice(bytes) else {
                continue;
            };
            let aliased_key = meta.resolved_id().is_some_and(|id| {
                composer_key
                    .strip_prefix("composerData:")
                    .is_none_or(|suffix| suffix != id)
            });
            if aliased_key && !skipped_by_cutoff {
                skipped_by_cutoff = true;
                request_map.clear();
            }
            let (maybe_session, was_skipped) = self.session_from_meta(
                &mut bubble_stmt,
                &mut subagent_stmt,
                &meta,
                bytes,
                cutoff,
                (!skipped_by_cutoff).then_some(&mut request_map),
            )?;
            if was_skipped && !skipped_by_cutoff {
                skipped_by_cutoff = true;
                request_map.clear();
            }
            if let Some((session, base_hash)) = maybe_session {
                ordered.push((rowid, session, base_hash));
            }
        }
        ordered.sort_by_key(|(rowid, _, _)| std::cmp::Reverse(*rowid));
        let mut sessions: Vec<Session> = Vec::with_capacity(ordered.len());
        let mut hashes: Vec<u64> = Vec::with_capacity(ordered.len());
        for (_, session, base_hash) in ordered {
            sessions.push(session);
            hashes.push(base_hash);
        }
        if !sessions.is_empty() {
            let target_ids: HashSet<&str> =
                sessions.iter().map(|session| session.id.as_str()).collect();
            let directories = if let Some(scan) = ws_scan {
                workspace::directories_from_scan(
                    scan,
                    &target_ids,
                    discovery_cache,
                )
            } else {
                self.directories(&target_ids)
            };
            for (session, base_hash) in sessions.iter_mut().zip(hashes) {
                if let Some(directory) = directories.get(&session.id) {
                    session.directory.clone_from(directory);
                }
                let mut h = Hasher64::default();
                h.write_u64(base_hash);
                h.write_str(&session.directory);
                let fp = format!("cursor:{:016x}", h.finish());
                if let Some(obj) = session.source_metadata.as_object_mut() {
                    obj.insert("fingerprint".into(), Value::String(fp));
                }
            }
        }
        let requests = (!skipped_by_cutoff).then(|| {
            request_map
                .into_iter()
                .map(|(req, (_, comp))| (req, comp))
                .collect()
        });
        Ok((sessions, requests))
    }

    fn session_from_meta(
        &self,
        bubble_stmt: &mut Statement<'_>,
        subagent_stmt: &mut Statement<'_>,
        meta: &ComposerMeta,
        composer_bytes: &[u8],
        cutoff: Option<Cutoff>,
        request_map: Option<&mut HashMap<String, (i64, String)>>,
    ) -> crate::Result<(Option<(Session, u64)>, bool)> {
        let Some(id) = meta.resolved_id() else {
            return Ok((None, false));
        };
        let updated = meta.resolved_updated();
        let created =
            meta.created_at.or(updated).unwrap_or(Timestamp::UNIX_EPOCH);
        let updated_at = updated.unwrap_or(created);
        if cutoff.is_some_and(|cutoff| match cutoff {
            Cutoff::Created(cutoff) => created < cutoff,
            Cutoff::Updated(cutoff) => updated_at < cutoff,
        }) {
            return Ok((None, true));
        }
        let composer_model = meta.resolved_model();
        let explicit_title = meta.explicit_title();
        let (summary, bubble_hash) = summarize_bubbles(
            bubble_stmt,
            id,
            composer_model,
            explicit_title.is_none(),
            request_map,
        )?;
        if summary.message_count == 0 && !meta.has_subagent_object {
            return Ok((None, false));
        }
        let title = explicit_title
            .or(summary.fallback_title)
            .or_else(|| meta.text.as_deref().and_then(title_line))
            .unwrap_or_else(|| "Untitled Session".into());
        let mut h = Hasher64::default();
        h.write_u64(hash_bytes(composer_bytes));
        let (b_count, b_sum, b_xor) = bubble_hash.tuple();
        h.write_u64(b_count);
        h.write_u64(b_sum);
        h.write_u64(b_xor);
        for sub_id in &meta.subtargets {
            let key = format!("bubble:{sub_id}");
            let mut rows = subagent_stmt.query([&key])?;
            if let Some(row) = rows.next()? {
                h.write_value_ref(row.get_ref(0)?);
            }
        }
        let mut session = Session::new(
            id.into(),
            title,
            self.database.clone(),
            created,
            updated_at,
        );
        session.model = composer_model
            .map(str::to_owned)
            .or(summary.first_model)
            .unwrap_or_default();
        session.message_count = Some(summary.message_count);
        session.subtargets.clone_from(&meta.subtargets);
        session.source_metadata =
            json!({"composer_id": id, "usage_data": meta.usage_data});
        Ok((Some((session, h.finish())), false))
    }
}

impl Provider for Cursor {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Discovery> {
        self.database = (self.resolve_database)()?;
        if !self.database.exists() {
            return Ok(crate::providers::contract::Discovery::default());
        }
        let cutoff = match window {
            Window::All => None,
            Window::Created(days) => {
                Some(Cutoff::Created(Timestamp::days_ago(days)?))
            }
            Window::Updated(days) => {
                Some(Cutoff::Updated(Timestamp::days_ago(days)?))
            }
        };
        let snap_query = match cutoff {
            None => SnapshotQuery {
                kind: WindowScopeKind::All,
                cutoff: i64::MIN,
                cutoff_is_ms: false,
            },
            Some(Cutoff::Created(ts)) => SnapshotQuery {
                kind: WindowScopeKind::Created,
                cutoff: ts.as_microsecond(),
                cutoff_is_ms: false,
            },
            Some(Cutoff::Updated(ts)) => SnapshotQuery {
                kind: WindowScopeKind::Updated,
                cutoff: ts.as_microsecond(),
                cutoff_is_ms: false,
            },
        };
        let ws_scan = self
            .database
            .parent()
            .and_then(Path::parent)
            .map(workspace::scan);
        let ws_fp = ws_scan
            .as_ref()
            .map_or("none", |scan| scan.fingerprint.as_str());
        let before_sig = database_signature(&self.database);
        let key = db_key(&self.database);
        let mut discovery_cache = if before_sig.is_some() && key.is_some() {
            SqliteDiscoveryCache::open_for_sources(&self.cache_sources())
        } else {
            None
        };
        if let (Some(sig), Some(key), Some(store)) =
            (&before_sig, &key, &discovery_cache)
        {
            let combined = format!("{}|ws:{ws_fp}", sig.full);
            if let Some(sessions) =
                store.get_snapshot("cursor", key, &combined, snap_query)
            {
                return Ok(crate::providers::contract::Discovery::available(
                    sessions,
                ));
            }
        }
        let (sessions, request_mappings) =
            self.readers.read(&self.database, |connection| {
                self.sessions(
                    connection,
                    cutoff,
                    ws_scan.as_ref(),
                    discovery_cache.as_mut(),
                )
            })?;
        if let (Some(before), Some(key), Some(store)) =
            (&before_sig, &key, discovery_cache.as_mut())
            && let Some(after) = database_signature(&self.database)
            && before.core == after.core
        {
            let combined = format!("{}|ws:{ws_fp}", after.full);
            store.put_snapshot(
                "cursor", key, &combined, snap_query, false, &sessions,
            );
            if let Some(mappings) = request_mappings {
                store.put_cursor_requests_full(key, &after.full, &mappings);
            }
        }
        Ok(crate::providers::contract::Discovery::available(sessions))
    }
    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Lookup> {
        self.database = (self.resolve_database)()?;
        if !self.database.exists() {
            return Ok(crate::providers::contract::Lookup::default());
        }
        let before_sig = database_signature(&self.database);
        let key = db_key(&self.database);
        let mut discovery_cache = if before_sig.is_some() && key.is_some() {
            SqliteDiscoveryCache::open_for_sources(&self.cache_sources())
        } else {
            None
        };
        let cached_request_composer =
            match (&before_sig, &key, &discovery_cache) {
                (Some(sig), Some(key), Some(store)) => {
                    store.get_cursor_request_composer(key, &sig.full, id)
                }
                _ => None,
            };
        let (session_pair, newly_resolved_request) =
            self.readers.read(&self.database, |connection| {
                let mut found = composer_raw(connection, id)?.filter(
                    |(meta, _)| meta.resolved_id() == Some(id),
                );
                let mut newly_resolved: Option<String> = None;
                if found.is_none()
                    && let Some(comp_id) = cached_request_composer.as_deref()
                {
                    found = composer_raw(connection, comp_id)?;
                }
                if found.is_none()
                    && let Some((comp_id, pair)) =
                        request_composer_raw(connection, id)?
                {
                    newly_resolved = Some(comp_id);
                    found = Some(pair);
                }
                if found.is_none() {
                    let mut stmt = connection.prepare(
                        "SELECT value FROM cursorDiskKV \
                         WHERE key >= 'composerData:' AND key < 'composerData;'",
                    )?;
                    let mut rows = stmt.query([])?;
                    while let Some(row) = rows.next()? {
                        let (ValueRef::Text(bytes) | ValueRef::Blob(bytes)) =
                            row.get_ref(0)?
                        else {
                            continue;
                        };
                        if let Some(meta) = composer_meta_from_slice(bytes)
                            && meta.resolved_id() == Some(id)
                        {
                            found = Some((meta, bytes.to_vec()));
                            break;
                        }
                    }
                }
                let Some((meta, raw_bytes)) = found else {
                    return Ok((None, newly_resolved));
                };
                let mut bubble_stmt = connection.prepare(BUBBLE_VALUES_SQL)?;
                let mut subagent_stmt = connection.prepare(
                    "SELECT value FROM cursorDiskKV WHERE key = ?",
                )?;
                let (pair, _) = self.session_from_meta(
                    &mut bubble_stmt,
                    &mut subagent_stmt,
                    &meta,
                    &raw_bytes,
                    None,
                    None,
                )?;
                Ok((pair, newly_resolved))
            })?;
        if let (Some(comp_id), Some(before), Some(key), Some(store)) = (
            newly_resolved_request.as_deref(),
            &before_sig,
            &key,
            discovery_cache.as_mut(),
        ) && let Some(after) = database_signature(&self.database)
            && before.core == after.core
        {
            store.put_cursor_request_single(key, &after.full, id, comp_id);
        }
        let session = session_pair.map(|(mut session, base_hash)| {
            let target_ids = HashSet::from([session.id.as_str()]);
            if let Some(directory) =
                self.directories(&target_ids).remove(&session.id)
            {
                session.directory = directory;
            }
            let mut h = Hasher64::default();
            h.write_u64(base_hash);
            h.write_str(&session.directory);
            let fp = format!("cursor:{:016x}", h.finish());
            if let Some(obj) = session.source_metadata.as_object_mut() {
                obj.insert("fingerprint".into(), Value::String(fp));
            }
            session
        });
        Ok(crate::providers::contract::Lookup::new(session))
    }
    fn read(
        &self,
        session: &Session,
        _zh: bool,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        let path = (self.resolve_database)()?;
        if !path.exists() {
            return Err(crate::providers::error::ProviderError::missing(
                ["Cursor global database is missing"; 2],
                &path,
                Vec::new(),
                crate::providers::contract::source_roots(self)?,
                vec![
                    [
                        "Confirm `globalStorage/state.vscdb` still exists \
                         under the Cursor user directory.",
                        "确认 Cursor 用户目录下的 globalStorage/state.vscdb 仍存在。",
                    ],
                    [
                        "Re-run `agent-dump --list --agent cursor` to check \
                         whether sessions are still visible.",
                        "重新运行 `agent-dump --list --agent cursor` \
                         检查会话是否仍可见。",
                    ],
                ],
            ).into());
        }
        self.readers.read(&path, |connection| {
            crate::providers::cursor::transcript::read(connection, session)
        })
    }
    fn search_roots(
        &self,
    ) -> crate::Result<crate::providers::contract::SearchRoots> {
        Ok(vec![(
            "Cursor global state.vscdb",
            (self.resolve_database)()?,
        )])
    }

    fn change_sources(&self, session: &Session) -> Vec<PathBuf> {
        crate::providers::sqlite::connection::change_sources(
            &session.source_path,
        )
    }

    fn session_fingerprint(&self, session: &Session) -> Option<String> {
        session
            .source_metadata
            .get("fingerprint")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    fn read_usages_bulk(
        &self,
        sessions: &[&Session],
        _zh: bool,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> Option<Vec<crate::Result<crate::session::usage::SessionUsage>>> {
        if sessions.is_empty() {
            return Some(Vec::new());
        }
        let path = match (self.resolve_database)() {
            Ok(path) if path.exists() => path,
            Ok(path) => {
                let roots = crate::providers::contract::source_roots(self)
                    .unwrap_or_default();
                let err = crate::providers::error::ProviderError::missing(
                    ["Cursor global database is missing"; 2],
                    &path,
                    Vec::new(),
                    roots,
                    Vec::new(),
                )
                .to_string();
                return Some(
                    sessions.iter().map(|_| Err(err.clone().into())).collect(),
                );
            }
            Err(error) => {
                let err = error.to_string();
                return Some(
                    sessions.iter().map(|_| Err(err.clone().into())).collect(),
                );
            }
        };
        match self.readers.read(&path, |connection| {
            crate::providers::cursor::transcript::read_usages_bulk(
                connection, sessions,
            )
        }) {
            Ok(results) => Some(results),
            Err(error) => {
                let err = error.to_string();
                Some(sessions.iter().map(|_| Err(err.clone().into())).collect())
            }
        }
    }

    fn source_root(&self) -> &Path {
        self.database.parent().unwrap()
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        self.database = (self.resolve_database)()?;
        Ok(self.database.exists().then(|| self.source_root()))
    }
    fn supports_format(&self, format: OutputFormat) -> bool {
        matches!(
            format,
            OutputFormat::Json | OutputFormat::Html | OutputFormat::Print
        )
    }
}

fn database_path() -> crate::Result<PathBuf> {
    let user =
        match crate::providers::files::environment_path("CURSOR_DATA_PATH")? {
            Some(user) => user,
            None => crate::providers::desktop::app_data("Cursor")?.join("User"),
        };
    Ok(user.join("globalStorage/state.vscdb"))
}

pub fn records(
    connection: &Connection,
    sql: &str,
    parameters: &[&dyn ToSql],
) -> crate::Result<Vec<(String, Option<Value>)>> {
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query(parameters)?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let value = match row.get_ref(1)? {
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                crate::compat::json::from_slice(bytes)
                    .ok()
                    .filter(Value::is_object)
            }
            _ => None,
        };
        result.push((row.get(0)?, value));
    }
    Ok(result)
}

pub fn composer(
    connection: &Connection,
    id: &str,
) -> crate::Result<Option<Value>> {
    Ok(records(
        connection,
        "SELECT key, value FROM cursorDiskKV WHERE key = ?",
        &[&format!("composerData:{id}")],
    )?
    .into_iter()
    .next()
    .and_then(|(_, value)| value))
}

fn summarize_bubbles(
    statement: &mut Statement<'_>,
    id: &str,
    composer_model: Option<&str>,
    needs_title: bool,
    mut request_map: Option<&mut HashMap<String, (i64, String)>>,
) -> crate::Result<(transcript::Summary, ContentHash)> {
    let start = format!("bubbleId:{id}:");
    let end = format!("bubbleId:{id};");
    let mut rows = statement.query([&start, &end])?;
    let mut items = Vec::new();
    let mut content_hash = ContentHash::default();
    let mut prev_rowid = i64::MIN;
    let mut sorted = true;
    while let Some(row) = rows.next()? {
        let rowid: i64 = row.get(0)?;
        if rowid < prev_rowid {
            sorted = false;
        }
        prev_rowid = rowid;
        let (ValueRef::Text(bytes) | ValueRef::Blob(bytes)) = row.get_ref(1)?
        else {
            continue;
        };
        let mut rh = Hasher64::default();
        rh.write_i64(rowid);
        rh.write_bytes(bytes);
        content_hash.mix(rh.finish());
        if let Some(meta) =
            transcript::bubble_meta_from_slice(rowid, bytes, needs_title)
        {
            if let (Some(map), Some(req_id)) =
                (request_map.as_deref_mut(), meta.request_id.as_deref())
            {
                let replace = map
                    .get(req_id)
                    .is_none_or(|(best_rowid, _)| rowid > *best_rowid);
                if replace {
                    map.insert(req_id.to_owned(), (rowid, id.to_owned()));
                }
            }
            items.push(meta);
        }
    }
    if !sorted {
        items.sort_by_key(|item| item.rowid);
    }
    let mut summary =
        transcript::SummaryBuilder::new(composer_model, needs_title);
    for item in &items {
        summary.push_meta(item);
    }
    Ok((summary.finish(), content_hash))
}

pub fn bubbles(
    connection: &Connection,
    id: &str,
) -> crate::Result<Vec<(String, Value)>> {
    Ok(records(
        connection,
        "SELECT key, value FROM cursorDiskKV WHERE key >= ? AND key < ? ORDER BY rowid",
        &[&format!("bubbleId:{id}:"), &format!("bubbleId:{id};")],
    )?
    .into_iter()
    .filter_map(|(key, value)| {
        Some((key.rsplit(':').next().unwrap().to_owned(), value?))
    })
    .collect())
}

fn composer_raw(
    connection: &Connection,
    id: &str,
) -> crate::Result<Option<(ComposerMeta, Vec<u8>)>> {
    let mut stmt =
        connection.prepare("SELECT value FROM cursorDiskKV WHERE key = ?")?;
    let key = format!("composerData:{id}");
    let mut rows = stmt.query([&key])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let (ValueRef::Text(bytes) | ValueRef::Blob(bytes)) = row.get_ref(0)?
    else {
        return Ok(None);
    };
    Ok(composer_meta_from_slice(bytes).map(|meta| (meta, bytes.to_vec())))
}

fn bubble_matches_request_id(bytes: &[u8], request: &str) -> bool {
    struct RequestIdVisitor<'a> {
        request: &'a str,
    }
    impl<'de> serde::de::Visitor<'de> for RequestIdVisitor<'_> {
        type Value = bool;

        fn expecting(
            &self,
            formatter: &mut std::fmt::Formatter<'_>,
        ) -> std::fmt::Result {
            formatter.write_str("a bubble JSON object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<bool, A::Error> {
            let mut matched = false;
            while let Some(key) = map.next_key_seed(KeySeed)? {
                if key.as_ref() == "requestId" {
                    if let Some(s) = map.next_value_seed(OptStrSeed)? {
                        matched = s.as_ref() == self.request;
                    }
                } else {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            Ok(matched)
        }
    }
    if let Ok(text_str) = std::str::from_utf8(bytes) {
        let trimmed = text_str.trim_start_matches([' ', '\t', '\n', '\r']);
        if !trimmed.starts_with('{') {
            return false;
        }
        let mut de = serde_json::Deserializer::from_str(trimmed);
        if let Ok(matched) = serde::Deserializer::deserialize_map(
            &mut de,
            RequestIdVisitor { request },
        ) && de.end().is_ok()
        {
            return matched;
        }
    }
    crate::compat::json::from_slice(bytes)
        .ok()
        .filter(Value::is_object)
        .is_some_and(|bubble| bubble["requestId"] == request)
}

fn request_composer_raw(
    connection: &Connection,
    request: &str,
) -> crate::Result<Option<(String, RawComposer)>> {
    let mut stmt = connection.prepare(
        "SELECT rowid, key, value FROM cursorDiskKV \
         WHERE key >= 'bubbleId:' AND key < 'bubbleId;' \
         AND instr(value, ?) > 0",
    )?;
    let mut rows = stmt.query([request])?;
    let mut best: Option<(i64, String)> = None;
    while let Some(row) = rows.next()? {
        let rowid: i64 = row.get(0)?;
        if best
            .as_ref()
            .is_some_and(|(best_rowid, _)| rowid <= *best_rowid)
        {
            continue;
        }
        let (ValueRef::Text(bytes) | ValueRef::Blob(bytes)) = row.get_ref(2)?
        else {
            continue;
        };
        if bubble_matches_request_id(bytes, request) {
            let key: String = row.get(1)?;
            let composer_id = key.split(':').nth(1).unwrap_or("").to_owned();
            best = Some((rowid, composer_id));
        }
    }
    match best {
        Some((_, composer_id)) => Ok(composer_raw(connection, &composer_id)?
            .map(|pair| (composer_id, pair))),
        None => Ok(None),
    }
}

#[derive(Clone, Copy, Default)]
enum TimeField {
    #[default]
    Falsy,
    TruthyInvalid,
    Valid(Timestamp),
}

struct ComposerMeta {
    id: Option<String>,
    composer_id: Option<String>,
    created_at: Option<Timestamp>,
    updated_at: TimeField,
    last_updated_at: TimeField,
    last_send_time: TimeField,
    model_config_name: Option<String>,
    model: Option<String>,
    name: Option<String>,
    title: Option<String>,
    text: Option<String>,
    has_subagent_object: bool,
    subtargets: Vec<String>,
    usage_data: Value,
}

impl ComposerMeta {
    fn resolved_id(&self) -> Option<&str> {
        self.id
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.composer_id.as_deref().filter(|s| !s.is_empty()))
    }

    const fn resolved_updated(&self) -> Option<Timestamp> {
        match self.updated_at {
            TimeField::Valid(ts) => return Some(ts),
            TimeField::TruthyInvalid => return None,
            TimeField::Falsy => {}
        }
        match self.last_updated_at {
            TimeField::Valid(ts) => return Some(ts),
            TimeField::TruthyInvalid => return None,
            TimeField::Falsy => {}
        }
        match self.last_send_time {
            TimeField::Valid(ts) => Some(ts),
            TimeField::TruthyInvalid | TimeField::Falsy => None,
        }
    }

    fn resolved_model(&self) -> Option<&str> {
        self.model_config_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.model.as_deref().filter(|s| !s.is_empty()))
    }

    fn explicit_title(&self) -> Option<String> {
        self.name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.title.as_deref().filter(|s| !s.is_empty()))
            .and_then(title_line)
    }
}

fn composer_meta_from_slice(bytes: &[u8]) -> Option<ComposerMeta> {
    if let Ok(text_str) = std::str::from_utf8(bytes) {
        let trimmed = text_str.trim_start_matches([' ', '\t', '\n', '\r']);
        if !trimmed.starts_with('{') {
            return None;
        }
        let mut de = serde_json::Deserializer::from_str(trimmed);
        if let Ok(meta) =
            serde::Deserializer::deserialize_map(&mut de, ComposerMetaVisitor)
            && de.end().is_ok()
        {
            return Some(meta);
        }
    }
    let composer = crate::compat::json::from_slice(bytes)
        .ok()
        .filter(Value::is_object)?;
    Some(composer_meta_from_value(&composer))
}

fn composer_meta_from_value(composer: &Value) -> ComposerMeta {
    let time_field = |value: &Value| {
        if truthy(value) {
            cursor_time(value)
                .map_or(TimeField::TruthyInvalid, TimeField::Valid)
        } else {
            TimeField::Falsy
        }
    };
    let subagents = composer["subagentInfos"].as_array();
    let has_subagent_object =
        subagents.is_some_and(|infos| infos.iter().any(Value::is_object));
    let subtargets = subagents
        .into_iter()
        .flatten()
        .map(|info| text(&info["id"]))
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    ComposerMeta {
        id: composer["id"].as_str().map(str::to_owned),
        composer_id: composer["composerId"].as_str().map(str::to_owned),
        created_at: cursor_time(&composer["createdAt"]),
        updated_at: time_field(&composer["updatedAt"]),
        last_updated_at: time_field(&composer["lastUpdatedAt"]),
        last_send_time: time_field(&composer["lastSendTime"]),
        model_config_name: composer["modelConfig"]["modelName"]
            .as_str()
            .map(str::to_owned),
        model: composer["model"].as_str().map(str::to_owned),
        name: composer["name"].as_str().map(str::to_owned),
        title: composer["title"].as_str().map(str::to_owned),
        text: composer["text"].as_str().map(str::to_owned),
        has_subagent_object,
        subtargets,
        usage_data: composer["usageData"].clone(),
    }
}

fn cursor_time_f64(number: f64) -> Option<Timestamp> {
    epoch_seconds(if number > 1e12 {
        number / 1000.0
    } else {
        number
    })
}

fn cursor_time_str(raw: &str) -> Option<Timestamp> {
    if raw.contains('T')
        && let Some(time) = parse_timestamp(raw)
    {
        return Some(time);
    }
    let number: f64 = raw.trim().parse().ok()?;
    cursor_time_f64(number)
}

struct TimeFieldSeed;
impl<'de> serde::de::DeserializeSeed<'de> for TimeFieldSeed {
    type Value = TimeField;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<TimeField, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = TimeField;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_unit<E>(self) -> Result<TimeField, E> {
                Ok(TimeField::Falsy)
            }

            fn visit_none<E>(self) -> Result<TimeField, E> {
                Ok(TimeField::Falsy)
            }

            fn visit_bool<E>(self, v: bool) -> Result<TimeField, E> {
                Ok(if v {
                    TimeField::TruthyInvalid
                } else {
                    TimeField::Falsy
                })
            }

            #[allow(
                clippy::cast_precision_loss,
                reason = "Matches serde_json::Value::as_f64 for Cursor timestamps"
            )]
            fn visit_i64<E>(self, v: i64) -> Result<TimeField, E> {
                if v == 0 {
                    Ok(TimeField::Falsy)
                } else {
                    Ok(cursor_time_f64(v as f64)
                        .map_or(TimeField::TruthyInvalid, TimeField::Valid))
                }
            }

            #[allow(
                clippy::cast_precision_loss,
                reason = "Matches serde_json::Value::as_f64 for Cursor timestamps"
            )]
            fn visit_u64<E>(self, v: u64) -> Result<TimeField, E> {
                if v == 0 {
                    Ok(TimeField::Falsy)
                } else {
                    Ok(cursor_time_f64(v as f64)
                        .map_or(TimeField::TruthyInvalid, TimeField::Valid))
                }
            }

            fn visit_f64<E>(self, v: f64) -> Result<TimeField, E> {
                if v == 0.0 {
                    Ok(TimeField::Falsy)
                } else {
                    Ok(cursor_time_f64(v)
                        .map_or(TimeField::TruthyInvalid, TimeField::Valid))
                }
            }

            fn visit_str<E>(self, s: &str) -> Result<TimeField, E> {
                if s.is_empty() {
                    Ok(TimeField::Falsy)
                } else {
                    Ok(cursor_time_str(s)
                        .map_or(TimeField::TruthyInvalid, TimeField::Valid))
                }
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<TimeField, A::Error> {
                let mut any = false;
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                    any = true;
                }
                Ok(if any {
                    TimeField::TruthyInvalid
                } else {
                    TimeField::Falsy
                })
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<TimeField, A::Error> {
                let mut number_raw: Option<String> = None;
                let mut entries = 0usize;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    entries += 1;
                    if entries == 1 && key == "$serde_json::private::Number" {
                        number_raw =
                            Some(map.next_value_seed(KeySeed)?.into_owned());
                    } else {
                        number_raw = None;
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                if entries == 0 {
                    return Ok(TimeField::Falsy);
                }
                if entries == 1
                    && let Some(raw) = number_raw
                {
                    return Ok(match raw.parse::<f64>().ok() {
                        Some(0.0) => TimeField::Falsy,
                        Some(v) => cursor_time_f64(v)
                            .map_or(TimeField::TruthyInvalid, TimeField::Valid),
                        None => TimeField::TruthyInvalid,
                    });
                }
                Ok(TimeField::TruthyInvalid)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct CreatedTimeSeed;
impl<'de> serde::de::DeserializeSeed<'de> for CreatedTimeSeed {
    type Value = Option<Timestamp>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Option<Timestamp>, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<Timestamp>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            #[allow(
                clippy::cast_precision_loss,
                reason = "Matches serde_json::Value::as_f64 for Cursor timestamps"
            )]
            fn visit_i64<E>(self, v: i64) -> Result<Option<Timestamp>, E> {
                Ok(cursor_time_f64(v as f64))
            }

            #[allow(
                clippy::cast_precision_loss,
                reason = "Matches serde_json::Value::as_f64 for Cursor timestamps"
            )]
            fn visit_u64<E>(self, v: u64) -> Result<Option<Timestamp>, E> {
                Ok(cursor_time_f64(v as f64))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Option<Timestamp>, E> {
                Ok(cursor_time_f64(v))
            }

            fn visit_str<E>(self, s: &str) -> Result<Option<Timestamp>, E> {
                Ok(cursor_time_str(s))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Option<Timestamp>, A::Error> {
                let mut number_raw: Option<String> = None;
                let mut entries = 0usize;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    entries += 1;
                    if entries == 1 && key == "$serde_json::private::Number" {
                        number_raw =
                            Some(map.next_value_seed(KeySeed)?.into_owned());
                    } else {
                        number_raw = None;
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                if entries == 1
                    && let Some(raw) = number_raw
                {
                    return Ok(raw
                        .parse::<f64>()
                        .ok()
                        .and_then(cursor_time_f64));
                }
                Ok(None)
            }

            fn visit_bool<E>(self, _: bool) -> Result<Option<Timestamp>, E> {
                Ok(None)
            }

            fn visit_unit<E>(self) -> Result<Option<Timestamp>, E> {
                Ok(None)
            }

            fn visit_none<E>(self) -> Result<Option<Timestamp>, E> {
                Ok(None)
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Option<Timestamp>, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(None)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct ModelConfigSeed;
impl<'de> serde::de::DeserializeSeed<'de> for ModelConfigSeed {
    type Value = Option<String>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Option<String>, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<String>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Option<String>, A::Error> {
                let mut name = None;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    if key.as_ref() == "modelName" {
                        name = map
                            .next_value_seed(OptStrSeed)?
                            .map(std::borrow::Cow::into_owned);
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(name)
            }

            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct SubagentInfoSeed;
impl<'de> serde::de::DeserializeSeed<'de> for SubagentInfoSeed {
    type Value = Option<Option<String>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<Option<String>>;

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
                let mut id = None;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    if key.as_ref() == "id" {
                        id = map
                            .next_value_seed(OptStrSeed)?
                            .filter(|s| !s.is_empty())
                            .map(std::borrow::Cow::into_owned);
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(Some(id))
            }

            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct SubagentInfosSeed;
impl<'de> serde::de::DeserializeSeed<'de> for SubagentInfosSeed {
    type Value = (bool, Vec<String>);

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = (bool, Vec<String>);

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut has_object = false;
                let mut ids = Vec::new();
                while let Some(entry) =
                    seq.next_element_seed(SubagentInfoSeed)?
                {
                    if let Some(opt_id) = entry {
                        has_object = true;
                        if let Some(id) = opt_id {
                            ids.push(id);
                        }
                    }
                }
                Ok((has_object, ids))
            }

            ignore_other!((false, Vec::new()), int, bool, str, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct ComposerMetaVisitor;
impl<'de> serde::de::Visitor<'de> for ComposerMetaVisitor {
    type Value = ComposerMeta;

    fn expecting(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str("a composerData JSON object")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<ComposerMeta, A::Error> {
        let mut meta = ComposerMeta {
            id: None,
            composer_id: None,
            created_at: None,
            updated_at: TimeField::Falsy,
            last_updated_at: TimeField::Falsy,
            last_send_time: TimeField::Falsy,
            model_config_name: None,
            model: None,
            name: None,
            title: None,
            text: None,
            has_subagent_object: false,
            subtargets: Vec::new(),
            usage_data: Value::Null,
        };
        while let Some(key) = map.next_key_seed(KeySeed)? {
            match key.as_ref() {
                "id" => {
                    meta.id = map
                        .next_value_seed(OptStrSeed)?
                        .map(std::borrow::Cow::into_owned);
                }
                "composerId" => {
                    meta.composer_id = map
                        .next_value_seed(OptStrSeed)?
                        .map(std::borrow::Cow::into_owned);
                }
                "createdAt" => {
                    meta.created_at = map.next_value_seed(CreatedTimeSeed)?;
                }
                "updatedAt" => {
                    meta.updated_at = map.next_value_seed(TimeFieldSeed)?;
                }
                "lastUpdatedAt" => {
                    meta.last_updated_at =
                        map.next_value_seed(TimeFieldSeed)?;
                }
                "lastSendTime" => {
                    meta.last_send_time = map.next_value_seed(TimeFieldSeed)?;
                }
                "modelConfig" => {
                    meta.model_config_name =
                        map.next_value_seed(ModelConfigSeed)?;
                }
                "model" => {
                    meta.model = map
                        .next_value_seed(OptStrSeed)?
                        .map(std::borrow::Cow::into_owned);
                }
                "name" => {
                    meta.name = map
                        .next_value_seed(OptStrSeed)?
                        .map(std::borrow::Cow::into_owned);
                }
                "title" => {
                    meta.title = map
                        .next_value_seed(OptStrSeed)?
                        .map(std::borrow::Cow::into_owned);
                }
                "text" => {
                    meta.text = map
                        .next_value_seed(OptStrSeed)?
                        .map(std::borrow::Cow::into_owned);
                }
                "subagentInfos" => {
                    let (has_obj, ids) =
                        map.next_value_seed(SubagentInfosSeed)?;
                    meta.has_subagent_object = has_obj;
                    meta.subtargets = ids;
                }
                "usageData" => {
                    meta.usage_data = map.next_value()?;
                }
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(meta)
    }
}

pub fn model(composer: &Value) -> Option<&str> {
    [&composer["modelConfig"]["modelName"], &composer["model"]]
        .into_iter()
        .map(text)
        .find(|model| !model.is_empty())
}

pub(super) fn title_line(value: &str) -> Option<String> {
    crate::providers::text::clean(value)
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(crate::providers::title::normalize_title)
}

fn cursor_time(value: &Value) -> Option<Timestamp> {
    if let Some(text) = value.as_str().filter(|v| v.contains('T'))
        && let Some(time) = parse_timestamp(text)
    {
        return Some(time);
    }
    if !value.is_number() && !value.is_string() {
        return None;
    }
    if value
        .as_str()
        .is_some_and(|s| s.trim().parse::<f64>().is_err())
    {
        return None;
    }
    let number = value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())?;
    // Cursor mixes seconds and milliseconds; preserve the Python reader's cutoff.
    epoch_seconds(if number > 1e12 {
        number / 1000.0
    } else {
        number
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::contract::DiagnosticSink;

    fn test_cursor(db_path: PathBuf) -> Cursor {
        Cursor {
            database: db_path.clone(),
            resolve_database: Box::new(move || Ok(db_path.clone())),
            readers: Readers::default(),
        }
    }

    fn init_global_db(user: &Path) -> (PathBuf, Connection) {
        let db_path = user.join("globalStorage/state.vscdb");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT)",
            [],
        )
        .unwrap();
        (db_path, conn)
    }

    fn put_kv(conn: &Connection, key: &str, value: &Value) {
        conn.execute(
            "INSERT OR REPLACE INTO cursorDiskKV VALUES (?, ?)",
            (key, serde_json::to_string(value).unwrap()),
        )
        .unwrap();
    }

    fn init_workspace(
        user: &Path,
        folder_name: &str,
        uri: &str,
        composer_ids: &[&str],
    ) -> PathBuf {
        let dir = user.join("workspaceStorage").join(folder_name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("workspace.json"),
            serde_json::to_string(&json!({ "folder": uri })).unwrap(),
        )
        .unwrap();
        let db_path = dir.join("state.vscdb");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT)",
            [],
        )
        .unwrap();
        let composers: Vec<Value> = composer_ids
            .iter()
            .map(|id| json!({ "composerId": id }))
            .collect();
        conn.execute(
            "INSERT OR REPLACE INTO ItemTable VALUES (?, ?)",
            (
                "composer.composerData",
                serde_json::to_string(&json!({ "allComposers": composers }))
                    .unwrap(),
            ),
        )
        .unwrap();
        dir
    }

    fn noop_diagnostics() -> Box<DiagnosticSink<'static>> {
        Box::new(|_| Ok(()))
    }

    #[test]
    fn discover_filters_by_updated_and_created_windows() {
        let temp = tempfile::tempdir().unwrap();
        let (db_path, conn) = init_global_db(temp.path());
        let recent = Timestamp::days_ago(1).unwrap().as_millisecond();
        let stale = Timestamp::days_ago(30).unwrap().as_millisecond();

        put_kv(
            &conn,
            "composerData:old-created-recent-updated",
            &json!({
                "composerId": "old-created-recent-updated",
                "name": "Old Created Recent Updated",
                "createdAt": stale,
                "updatedAt": recent,
            }),
        );
        put_kv(
            &conn,
            "bubbleId:old-created-recent-updated:1",
            &json!({ "type": 1, "text": "hello" }),
        );

        put_kv(
            &conn,
            "composerData:recent-created-no-updated",
            &json!({
                "composerId": "recent-created-no-updated",
                "name": "Recent Created Only",
                "createdAt": recent,
            }),
        );
        put_kv(
            &conn,
            "bubbleId:recent-created-no-updated:1",
            &json!({ "type": 1, "text": "hi" }),
        );

        put_kv(
            &conn,
            "composerData:stale-both",
            &json!({
                "composerId": "stale-both",
                "name": "Stale Both",
                "createdAt": stale,
                "updatedAt": stale,
            }),
        );
        put_kv(
            &conn,
            "bubbleId:stale-both:1",
            &json!({ "type": 1, "text": "old" }),
        );
        drop(conn);

        let mut provider = test_cursor(db_path);
        let mut sink = noop_diagnostics();

        let updated =
            provider.discover(Window::Updated(7), &mut *sink).unwrap();
        let updated_ids: Vec<&str> =
            updated.sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            updated_ids,
            vec!["recent-created-no-updated", "old-created-recent-updated"]
        );

        let created =
            provider.discover(Window::Created(7), &mut *sink).unwrap();
        let created_ids: Vec<&str> =
            created.sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(created_ids, vec!["recent-created-no-updated"]);

        let all = provider.discover(Window::All, &mut *sink).unwrap();
        assert_eq!(all.sessions.len(), 3);
    }

    #[test]
    fn summary_matches_full_transcript_title_model_and_create_plan_emptiness() {
        let temp = tempfile::tempdir().unwrap();
        let (db_path, conn) = init_global_db(temp.path());
        let recent = Timestamp::days_ago(1).unwrap().as_millisecond();

        // Session with fallback title, inherited model from an empty bubble,
        // internal event, and tool-only user bubble before text user bubble.
        put_kv(
            &conn,
            "composerData:parity",
            &json!({
                "composerId": "parity",
                "createdAt": recent,
                "updatedAt": recent,
            }),
        );
        put_kv(
            &conn,
            "bubbleId:parity:01",
            &json!({
                "type": 1,
                "eventType": "progress",
                "text": "Should be ignored",
                "modelInfo": { "modelName": "ignored-model" },
            }),
        );
        put_kv(
            &conn,
            "bubbleId:parity:02",
            &json!({
                "type": 2,
                "text": "",
                "modelInfo": { "modelName": "claude-3-7-sonnet" },
            }),
        );
        put_kv(
            &conn,
            "bubbleId:parity:03",
            &json!({
                "type": 1,
                "text": "   ",
                "toolFormerData": {
                    "name": "read_file_v2",
                    "params": "{\"path\":\"src/lib.rs\"}",
                },
            }),
        );
        put_kv(
            &conn,
            "bubbleId:parity:04",
            &json!({
                "type": 2,
                "text": "Assistant reply should not be title",
            }),
        );
        put_kv(
            &conn,
            "bubbleId:parity:05",
            &json!({
                "type": 1,
                "text": "<system-reminder>strip me</system-reminder>\nFallback User Title\nSecond line",
            }),
        );

        // create_plan with non-empty raw plan that cleans to empty -> dropped.
        put_kv(
            &conn,
            "composerData:empty-plan",
            &json!({
                "composerId": "empty-plan",
                "createdAt": recent,
            }),
        );
        put_kv(
            &conn,
            "bubbleId:empty-plan:01",
            &json!({
                "type": 2,
                "text": "",
                "toolFormerData": {
                    "name": "create_plan",
                    "params": "{\"plan\":\"<system-reminder>only tag</system-reminder>\"}",
                },
            }),
        );

        // create_plan with whitespace-only raw plan -> falls back to Part::Tool -> kept.
        put_kv(
            &conn,
            "composerData:blank-plan-tool",
            &json!({
                "composerId": "blank-plan-tool",
                "createdAt": recent,
            }),
        );
        put_kv(
            &conn,
            "bubbleId:blank-plan-tool:01",
            &json!({
                "type": 2,
                "text": "",
                "toolFormerData": {
                    "name": "create_plan",
                    "params": "{\"plan\":\"   \"}",
                },
            }),
        );

        // Compare against full transcript::messages.
        let full_parity = transcript::messages(
            &bubbles(&conn, "parity").unwrap(),
            None,
            recent,
        );
        let full_empty_plan = transcript::messages(
            &bubbles(&conn, "empty-plan").unwrap(),
            None,
            recent,
        );
        let full_blank_plan = transcript::messages(
            &bubbles(&conn, "blank-plan-tool").unwrap(),
            None,
            recent,
        );
        drop(conn);

        assert_eq!(full_parity.len(), 3);
        assert!(full_empty_plan.is_empty());
        assert_eq!(full_blank_plan.len(), 1);

        let mut provider = test_cursor(db_path);
        let mut sink = noop_diagnostics();
        let discovered =
            provider.discover(Window::Updated(7), &mut *sink).unwrap();
        let by_id: HashMap<&str, &Session> = discovered
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();

        assert!(!by_id.contains_key("empty-plan"));
        assert_eq!(by_id["blank-plan-tool"].message_count, Some(1));
        assert_eq!(by_id["blank-plan-tool"].title, "Untitled Session");

        let parity = by_id["parity"];
        assert_eq!(parity.message_count, Some(full_parity.len()));
        assert_eq!(parity.title, "Fallback User Title");
        assert_eq!(parity.model, "claude-3-7-sonnet");
    }

    #[test]
    fn empty_session_with_subagent_infos_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        let (db_path, conn) = init_global_db(temp.path());
        let recent = Timestamp::days_ago(1).unwrap().as_millisecond();

        put_kv(
            &conn,
            "composerData:subagent-only",
            &json!({
                "composerId": "subagent-only",
                "name": "Subagent Host",
                "createdAt": recent,
                "subagentInfos": [{ "id": "sub-1", "nickname": "worker" }],
            }),
        );
        // Empty bubble with modelInfo should NOT leak model when 0 valid messages.
        put_kv(
            &conn,
            "bubbleId:subagent-only:01",
            &json!({
                "type": 2,
                "text": "",
                "modelInfo": { "modelName": "phantom-model" },
            }),
        );

        put_kv(
            &conn,
            "composerData:non-object-subagent",
            &json!({
                "composerId": "non-object-subagent",
                "name": "Drop Me",
                "createdAt": recent,
                "subagentInfos": ["not-an-object"],
            }),
        );
        drop(conn);

        let mut provider = test_cursor(db_path);
        let mut sink = noop_diagnostics();
        let discovered =
            provider.discover(Window::Updated(7), &mut *sink).unwrap();

        assert_eq!(discovered.sessions.len(), 1);
        let session = &discovered.sessions[0];
        assert_eq!(session.id, "subagent-only");
        assert_eq!(session.message_count, Some(0));
        assert_eq!(session.model, "");
        assert_eq!(session.subtargets, vec!["sub-1"]);
    }

    #[test]
    fn workspace_precedence_and_cache_invalidation() {
        let temp = tempfile::tempdir().unwrap();
        let (db_path, conn) = init_global_db(temp.path());
        let recent = Timestamp::days_ago(1).unwrap().as_millisecond();

        for id in ["shared", "only-a"] {
            put_kv(
                &conn,
                &format!("composerData:{id}"),
                &json!({
                    "composerId": id,
                    "name": id,
                    "createdAt": recent,
                    "updatedAt": recent,
                }),
            );
            put_kv(
                &conn,
                &format!("bubbleId:{id}:01"),
                &json!({ "type": 1, "text": "hello" }),
            );
        }
        drop(conn);

        init_workspace(
            temp.path(),
            "a-older",
            "file:///project/older",
            &["shared", "only-a"],
        );
        let newer_dir = init_workspace(
            temp.path(),
            "b-newer",
            "file:///project/newer",
            &["shared"],
        );

        let mut provider = test_cursor(db_path);
        let mut sink = noop_diagnostics();
        let first = provider.discover(Window::Updated(7), &mut *sink).unwrap();
        let dirs: HashMap<&str, &str> = first
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s.directory.as_str()))
            .collect();
        assert_eq!(Path::new(dirs["shared"]), Path::new("/project/newer"));
        assert_eq!(Path::new(dirs["only-a"]), Path::new("/project/older"));

        // Update workspace.json in b-newer and ensure the cache invalidates.
        std::fs::write(
            newer_dir.join("workspace.json"),
            serde_json::to_string(&json!({
                "folder": "file:///project/updated-newer"
            }))
            .unwrap(),
        )
        .unwrap();

        let second = provider.discover(Window::Updated(7), &mut *sink).unwrap();
        let dirs: HashMap<&str, &str> = second
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s.directory.as_str()))
            .collect();
        assert_eq!(
            Path::new(dirs["shared"]),
            Path::new("/project/updated-newer")
        );
        assert_eq!(Path::new(dirs["only-a"]), Path::new("/project/older"));
    }

    #[test]
    fn bulk_usage_matches_full_read_and_fingerprint_isolates_single_session_edits()
     {
        use crate::query::index::SearchIndex;
        use crate::session::cache::StatCache;
        use crate::session::usage::SessionUsage;
        use crate::session::usage_cache::{
            UsageCache, UsageCacheEntry, fingerprint,
        };

        let temp = tempfile::tempdir().unwrap();
        let (db_path, conn) = init_global_db(temp.path());
        let recent = Timestamp::days_ago(1).unwrap().as_millisecond();

        // Session A: multi-model bubbles with huge toolFormerData.result.
        put_kv(
            &conn,
            "composerData:sess-a",
            &json!({
                "composerId": "sess-a",
                "name": "Session A",
                "createdAt": recent,
                "updatedAt": recent,
                "conversation": vec!["huge-ignored-payload"; 128],
            }),
        );
        put_kv(
            &conn,
            "bubbleId:sess-a:01",
            &json!({
                "type": 1,
                "requestId": "req-shared",
                "text": "alpha question",
                "modelInfo": { "modelName": "claude-sonnet-4" },
                "tokenCount": { "inputTokens": 120, "outputTokens": 30 },
            }),
        );
        put_kv(
            &conn,
            "bubbleId:sess-a:02",
            &json!({
                "type": 2,
                "text": "alpha reply",
                "modelInfo": { "modelName": "gpt-5" },
                "tokenCount": { "inputTokens": 80, "outputTokens": 45 },
                "toolFormerData": {
                    "name": "read_file_v2",
                    "status": "completed",
                    "params": "{\"path\":\"a.rs\"}",
                    "result": "x".repeat(16 * 1024),
                },
            }),
        );

        // Session B: composer fallback token counts + newest requestId tie-break.
        put_kv(
            &conn,
            "composerData:sess-b",
            &json!({
                "composerId": "sess-b",
                "name": "Session B",
                "createdAt": recent,
                "updatedAt": recent,
                "inputTokenCount": 500,
                "outputTokenCount": 90,
                "model": "gpt-4.1",
            }),
        );
        put_kv(
            &conn,
            "bubbleId:sess-b:01",
            &json!({
                "type": 1,
                "requestId": "req-shared",
                "text": "beta untouched prompt",
            }),
        );

        let mut provider = test_cursor(db_path);
        let mut sink = noop_diagnostics();

        // Newest rowid wins on request_composer lookup.
        let found = provider.find("req-shared", &mut *sink).unwrap().session;
        assert_eq!(found.as_ref().map(|s| s.id.as_str()), Some("sess-b"));

        // Bulk usage matches full read bit-for-bit.
        let sessions =
            provider.discover(Window::All, &mut *sink).unwrap().sessions;
        assert_eq!(sessions.len(), 2);
        let refs: Vec<&Session> = sessions.iter().collect();
        let bulk = provider.read_usages_bulk(&refs, false, &mut *sink).unwrap();
        for (session, bulk_res) in sessions.iter().zip(bulk) {
            let full = provider.read(session, false, &mut *sink).unwrap();
            let expected =
                SessionUsage::from_session_data(&full, &session.model);
            assert_eq!(bulk_res.unwrap(), expected);
        }

        // Populate UsageCache and SearchIndex, then edit ONLY sess-a.
        let mut usage_cache =
            UsageCache::at(&temp.path().join("usage-cache.db")).unwrap();
        let mut search_index =
            SearchIndex::at(&temp.path().join("search-index.db")).unwrap();
        let info = crate::providers::contract::ProviderInfo {
            name: "cursor",
            display_name: "Cursor",
            scheme: "cursor",
            identifier_label: "Composer ID",
            uri_prefixes: &["cursor://"],
        };
        let mut warnings = Vec::new();
        let (indexed_initial, _) = search_index
            .update(&info, &provider, &sessions, false, &mut warnings)
            .unwrap();
        assert_eq!(indexed_initial, 2);

        let mut stat_cache = StatCache::new();
        let mut entries = Vec::new();
        let mut fps_before = HashMap::new();
        for s in &sessions {
            let fp = fingerprint(&provider, s, &mut stat_cache);
            let full = provider.read(s, false, &mut *sink).unwrap();
            entries.push(UsageCacheEntry {
                provider: "cursor".into(),
                session_id: s.id.clone(),
                fingerprint: fp.clone(),
                usage: SessionUsage::from_session_data(&full, &s.model),
            });
            fps_before.insert(s.id.clone(), fp);
        }
        usage_cache.put_batch(&entries);

        // Edit 1 bubble in sess-a without touching sess-b.
        put_kv(
            &conn,
            "bubbleId:sess-a:01",
            &json!({
                "type": 1,
                "requestId": "req-shared",
                "text": "alpha question UPDATED",
                "modelInfo": { "modelName": "claude-sonnet-4" },
                "tokenCount": { "inputTokens": 220, "outputTokens": 30 },
            }),
        );

        let after_sessions =
            provider.discover(Window::All, &mut *sink).unwrap().sessions;
        let mut stat_cache_after = StatCache::new();
        for s in &after_sessions {
            let fp_after = fingerprint(&provider, s, &mut stat_cache_after);
            let hit = usage_cache
                .with_reader(|r| r.get("cursor", &s.id, &fp_after))
                .flatten();
            if s.id == "sess-a" {
                assert_ne!(fps_before[&s.id], fp_after);
                assert!(hit.is_none());
            } else {
                assert_eq!(fps_before[&s.id], fp_after);
                assert!(hit.is_some());
            }
        }
        let (reindexed, _) = search_index
            .update(&info, &provider, &after_sessions, false, &mut warnings)
            .unwrap();
        assert_eq!(reindexed, 1);
    }
}
