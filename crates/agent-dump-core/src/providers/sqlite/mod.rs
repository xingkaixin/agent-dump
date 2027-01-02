pub mod cache;
pub mod connection;
pub mod legacy;
pub mod v2;

use crate::compat::value::{json_object, string, text};
use crate::providers::contract::{Provider, RawExport, Window};
use crate::providers::sqlite::connection::{
    ConnectionMeta, ContentHash, Hasher64, Readers, has_column, has_table,
    rows, table_columns,
};
use crate::session::timestamp::Timestamp;
use crate::session::{Message, Part, Session, SessionData, epoch_seconds};
use rusqlite::{Connection, ToSql};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    OpenCode,
    ZCode,
}

#[derive(Default)]
pub struct Facts {
    pub count: usize,
    pub title: Option<String>,
    pub model: Option<String>,
    pub msg_hash: ContentHash,
    pub part_hash: ContentHash,
}

#[derive(Clone, Copy)]
enum Cutoff {
    Created(i64),
    Updated(i64),
}

struct Layout {
    v2: bool,
    legacy: Option<Legacy>,
}

enum Legacy {
    All,
    Unmigrated(Option<String>),
}

impl Legacy {
    fn filter(&self) -> (&'static str, Option<&dyn ToSql>) {
        match self {
            Self::All => ("1", None),
            Self::Unmigrated(None) => (
                "NOT EXISTS (SELECT 1 FROM session_v2 v WHERE v.id = s.id)",
                None,
            ),
            Self::Unmigrated(Some(cursor)) => (
                "NOT EXISTS (SELECT 1 FROM session_v2 v WHERE v.id = s.id) AND s.id < ?",
                Some(cursor),
            ),
        }
    }
}

pub struct SqliteProvider {
    kind: Kind,
    database: Option<PathBuf>,
    root: PathBuf,
    search_roots: crate::providers::contract::SourceResolver,
    readers: Readers,
}

impl SqliteProvider {
    pub fn open(kind: Kind) -> Self {
        Self {
            kind,
            database: None,
            root: PathBuf::from("."),
            search_roots: Box::new(move || database_paths(kind)),
            readers: Readers::default(),
        }
    }

    fn ensure_database(&mut self) -> crate::Result<()> {
        if self.database.is_none() {
            self.database = (self.search_roots)()?
                .iter()
                .map(|(_, path)| path)
                .find(|path| path.exists())
                .cloned();
            if let Some(path) = &self.database {
                self.root =
                    path.parent().unwrap_or_else(|| Path::new(".")).to_owned();
            }
        }
        Ok(())
    }

    fn layout(&self, connection: &Connection) -> crate::Result<Layout> {
        self.layout_with_meta(connection, None)
    }

    fn layout_with_meta(
        &self,
        connection: &Connection,
        mut meta: Option<&mut ConnectionMeta>,
    ) -> crate::Result<Layout> {
        let mut table_exists = |name: &str| -> crate::Result<bool> {
            match meta.as_deref_mut() {
                Some(cache) => cache.has_table(connection, name),
                None => has_table(connection, name),
            }
        };
        let v2 = self.kind == Kind::OpenCode && table_exists("session_v2")?;
        if !v2 {
            return Ok(Layout {
                v2,
                legacy: Some(Legacy::All),
            });
        }
        if !table_exists("session")? {
            return Ok(Layout { v2, legacy: None });
        }
        let state = if table_exists("kv")? {
            rows(
                connection,
                "SELECT value FROM kv WHERE key = 'migration.v1-v2'",
                &[],
            )?
            .first()
            .and_then(|row| row["value"].as_str())
            .map(crate::compat::json::from_str)
            .transpose()?
            .unwrap_or_default()
        } else {
            Value::Null
        };
        // OpenCode copies V1 sessions in descending ID order and records the
        // last copied ID; V1 IDs at or above it were copied or deleted in V2.
        Ok(Layout {
            v2,
            legacy: (state["phase"] != "completed").then(|| {
                Legacy::Unmigrated(state["cursor"].as_str().map(str::to_owned))
            }),
        })
    }

    fn select(
        &self,
        connection: &Connection,
        source: &Path,
        condition: &str,
        parameters: &[&dyn ToSql],
    ) -> crate::Result<Vec<Session>> {
        Ok(self
            .select_with_flags(connection, source, condition, parameters)?
            .0)
    }

    fn select_with_flags(
        &self,
        connection: &Connection,
        source: &Path,
        condition: &str,
        parameters: &[&dyn ToSql],
    ) -> crate::Result<(Vec<Session>, bool)> {
        let layout = self.layout(connection)?;
        let mut sessions = Vec::new();
        let mut has_parent_children = false;
        if layout.v2 {
            let v2_rows = query_v2_rows(connection, condition, parameters)?;
            let selected = if condition == "1" {
                selected_v2_rows(&v2_rows)
            } else {
                selected(connection, "session_v2", "1", &[], true)?.0
            };
            let needs_title: HashSet<String> = v2_rows
                .iter()
                .filter(|row| {
                    row.title.as_deref().and_then(session_title).is_none()
                })
                .map(|row| row.id.clone())
                .collect();
            let facts = if has_table(connection, "session_message")? {
                Some(v2::facts(
                    connection,
                    &format!("SELECT s.id FROM session_v2 s WHERE {condition}"),
                    parameters,
                    Some(&needs_title),
                )?)
            } else {
                None
            };
            for row in v2_rows {
                if !selected.contains(&row.id) {
                    continue;
                }
                let row_facts = match &facts {
                    Some(facts) => match facts.get(&row.id) {
                        Some(f) => Some(f),
                        None => continue,
                    },
                    None => None,
                };
                sessions.push(build_v2_session(row, source, row_facts));
            }
        }
        if let Some(legacy) = &layout.legacy {
            let (filter, cursor) = legacy.filter();
            let scope = format!("({condition}) AND {filter}");
            let mut bound = parameters.to_vec();
            bound.extend(cursor);
            let (selected, children_map) = selected(
                connection,
                "session",
                filter,
                &Vec::from_iter(cursor),
                layout.v2,
            )?;
            let legacy_rows = rows(
                connection,
                &format!(
                    "SELECT s.id, s.title, s.time_created, s.time_updated, \
                     s.slug, s.directory, s.version, s.summary_files \
                     FROM session s WHERE {scope} ORDER BY s.time_created DESC"
                ),
                &bound,
            )?;
            let needs_title: HashSet<String> = legacy_rows
                .iter()
                .filter(|row| {
                    row["title"].as_str().and_then(session_title).is_none()
                })
                .map(|row| string(&row["id"]))
                .collect();
            let messages = has_table(connection, "message")?;
            let facts = if messages {
                Some(legacy::facts(
                    connection,
                    &format!("SELECT s.id FROM session s WHERE {scope}"),
                    &bound,
                    Some(&needs_title),
                )?)
            } else {
                None
            };
            let include_descendants = !layout.v2;
            if include_descendants && !children_map.is_empty() {
                has_parent_children = true;
            }
            for row in legacy_rows {
                sessions.extend(listed(
                    &row,
                    source,
                    false,
                    &selected,
                    facts.as_ref(),
                    include_descendants.then_some(&children_map),
                ));
            }
        }
        sessions.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok((sessions, has_parent_children))
    }

    fn read_session(
        &self,
        connection: &Connection,
        meta: &mut ConnectionMeta,
        session: &Session,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        let layout = self.layout_with_meta(connection, Some(meta))?;
        if layout.v2 {
            if let Some(row) = rows(
                connection,
                "SELECT * FROM session_v2 WHERE id = ?",
                &[&session.id],
            )?
            .into_iter()
            .next()
            {
                let lookup =
                    v2::SessionPartLookup::detect_cached(connection, meta)?;
                return crate::providers::sqlite::v2::read_with_lookup(
                    connection, session, &row, lookup,
                );
            }
        } else if session.source_metadata["schema"] == "v2" {
            return Err(format!(
                "OpenCode V2 session source is missing: {}",
                session.id
            )
            .into());
        }
        let legacy = layout
            .legacy
            .as_ref()
            .filter(|_| session.source_metadata["schema"] != "v2");
        let present = if let Some(legacy) = legacy {
            let (filter, cursor) = legacy.filter();
            let mut bound: Vec<&dyn ToSql> = vec![&session.id];
            bound.extend(cursor);
            !rows(
                connection,
                &format!("SELECT 1 FROM session s WHERE s.id = ? AND {filter}"),
                &bound,
            )?
            .is_empty()
        } else {
            false
        };
        if !present {
            let name = match self.kind {
                Kind::OpenCode => "OpenCode",
                Kind::ZCode => "ZCode",
            };
            return Err(
                format!("{name} session is missing: {}", session.id).into()
            );
        }
        let include_descendants = !layout.v2
            && meta.legacy_session_has_children(connection, &session.id)?;
        crate::providers::sqlite::legacy::read(
            connection,
            session,
            include_descendants,
            diagnostics,
        )
    }
}

struct V2Row {
    id: String,
    title: Option<String>,
    time_created: Option<f64>,
    time_updated: Option<f64>,
    directory: Option<String>,
    version: Value,
    model: Option<String>,
    project_id: Option<String>,
    parent_id: Option<String>,
    row_hash: u64,
}

fn value_ref_to_string(value: rusqlite::types::ValueRef<'_>) -> String {
    match value {
        rusqlite::types::ValueRef::Null => String::new(),
        rusqlite::types::ValueRef::Integer(n) => n.to_string(),
        rusqlite::types::ValueRef::Real(n) => n.to_string(),
        rusqlite::types::ValueRef::Text(b)
        | rusqlite::types::ValueRef::Blob(b) => {
            String::from_utf8_lossy(b).into_owned()
        }
    }
}

fn value_ref_to_opt_str(
    value: rusqlite::types::ValueRef<'_>,
) -> Option<String> {
    match value {
        rusqlite::types::ValueRef::Text(b) => {
            Some(String::from_utf8_lossy(b).into_owned())
        }
        _ => None,
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "Matches serde_json::Value::as_f64 for millisecond SQLite timestamps"
)]
const fn value_ref_to_opt_f64(
    value: rusqlite::types::ValueRef<'_>,
) -> Option<f64> {
    match value {
        rusqlite::types::ValueRef::Integer(n) => Some(n as f64),
        rusqlite::types::ValueRef::Real(n) => Some(n),
        _ => None,
    }
}

fn value_ref_to_json(value: rusqlite::types::ValueRef<'_>) -> Value {
    match value {
        rusqlite::types::ValueRef::Null => Value::Null,
        rusqlite::types::ValueRef::Integer(n) => Value::from(n),
        rusqlite::types::ValueRef::Real(n) => Value::from(n),
        rusqlite::types::ValueRef::Text(b)
        | rusqlite::types::ValueRef::Blob(b) => {
            Value::String(String::from_utf8_lossy(b).into_owned())
        }
    }
}

fn query_v2_rows(
    connection: &Connection,
    condition: &str,
    parameters: &[&dyn ToSql],
) -> crate::Result<Vec<V2Row>> {
    let cols = table_columns(connection, "session_v2")?;
    let has_usage_cols = cols.contains("cost") && cols.contains("tokens_input");
    let has_extra_tokens = cols.contains("tokens_reasoning")
        && cols.contains("tokens_cache_read")
        && cols.contains("tokens_cache_write");
    let extra_cols = match (has_usage_cols, has_extra_tokens) {
        (true, true) => {
            "s.slug, s.summary_files, s.cost, s.tokens_input, \
             s.tokens_output, s.tokens_reasoning, s.tokens_cache_read, \
             s.tokens_cache_write"
        }
        (true, false) => {
            "s.slug, s.summary_files, s.cost, s.tokens_input, \
             s.tokens_output, NULL, NULL, NULL"
        }
        (false, _) => {
            "s.slug, s.summary_files, NULL, NULL, NULL, NULL, NULL, NULL"
        }
    };
    let sql = format!(
        "SELECT s.id, s.title, s.time_created, s.time_updated, \
         s.directory, s.version, s.model, s.project_id, s.parent_id, \
         {extra_cols} FROM session_v2 s WHERE {condition}"
    );
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query(parameters)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut h = Hasher64::default();
        for col in 0..17 {
            h.write_value_ref(row.get_ref(col)?);
        }
        out.push(V2Row {
            id: value_ref_to_string(row.get_ref(0)?),
            title: value_ref_to_opt_str(row.get_ref(1)?),
            time_created: value_ref_to_opt_f64(row.get_ref(2)?),
            time_updated: value_ref_to_opt_f64(row.get_ref(3)?),
            directory: value_ref_to_opt_str(row.get_ref(4)?),
            version: value_ref_to_json(row.get_ref(5)?),
            model: value_ref_to_opt_str(row.get_ref(6)?),
            project_id: value_ref_to_opt_str(row.get_ref(7)?),
            parent_id: value_ref_to_opt_str(row.get_ref(8)?),
            row_hash: h.finish(),
        });
    }
    Ok(out)
}

fn selected_v2_rows(rows: &[V2Row]) -> HashSet<String> {
    let known: HashSet<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut selected = HashSet::with_capacity(rows.len());
    for row in rows {
        let child = row.parent_id.as_deref().filter(|parent| {
            !parent.is_empty() && *parent != row.id && known.contains(*parent)
        });
        if let Some(parent) = child {
            children.entry(parent).or_default().push(row.id.as_str());
        } else {
            selected.insert(row.id.clone());
        }
    }
    let mut pending: Vec<_> = selected.iter().cloned().collect();
    while let Some(id) = pending.pop() {
        for &child in children.get(id.as_str()).into_iter().flatten() {
            if selected.insert(child.to_owned()) {
                pending.push(child.to_owned());
            }
        }
    }
    selected
}

fn build_v2_session(row: V2Row, path: &Path, facts: Option<&Facts>) -> Session {
    let ts = |value: Option<f64>| {
        value
            .and_then(|v| epoch_seconds(v / 1000.0))
            .unwrap_or(Timestamp::UNIX_EPOCH)
    };
    let created_at = ts(row.time_created);
    let updated_at = row.time_updated.map_or(created_at, |v| ts(Some(v)));
    let model = row
        .model
        .as_deref()
        .and_then(|raw| crate::compat::json::from_str(raw).ok())
        .and_then(|val| val["id"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let display = row
        .title
        .as_deref()
        .and_then(session_title)
        .or_else(|| facts.and_then(|f| f.title.clone()))
        .unwrap_or_else(|| "Untitled Session".into());
    let project = row
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut fp = Hasher64::default();
    fp.write_u64(row.row_hash);
    if let Some(f) = facts {
        fp.write_u64(1);
        let (mc, ms, mx) = f.msg_hash.tuple();
        fp.write_u64(mc);
        fp.write_u64(ms);
        fp.write_u64(mx);
        let (pc, ps, px) = f.part_hash.tuple();
        fp.write_u64(pc);
        fp.write_u64(ps);
        fp.write_u64(px);
    } else {
        fp.write_u64(0);
    }
    let fingerprint = format!("v2:{:016x}", fp.finish());
    Session {
        id: row.id,
        title: display,
        created_at,
        updated_at,
        source_path: path.to_owned(),
        directory: row.directory.unwrap_or_default(),
        version: row.version,
        model,
        project,
        message_count: facts.map(|f| f.count),
        subtargets: Vec::new(),
        source_metadata: serde_json::json!({
            "schema": "v2",
            "fingerprint": fingerprint,
        }),
    }
}

type SelectionTree = (HashSet<String>, HashMap<String, Vec<String>>);

fn selected_from_rows(
    rows: &[Value],
    orphans: bool,
    parent: bool,
    task: bool,
) -> SelectionTree {
    let known: HashSet<_> = rows.iter().map(|row| string(&row["id"])).collect();
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut selected = HashSet::with_capacity(rows.len());
    for row in rows {
        let id = string(&row["id"]);
        let child = row["parent_id"].as_str().filter(|parent| {
            !orphans
                || (!parent.is_empty()
                    && *parent != id
                    && known.contains(*parent))
        });
        if let Some(parent) = child {
            children.entry(parent.to_owned()).or_default().push(id);
        } else if orphans
            || parent
            || !task
            || row["task_type"] != "subagent_child"
        {
            selected.insert(id);
        }
    }
    let mut pending: Vec<_> = selected.iter().cloned().collect();
    while let Some(id) = pending.pop() {
        for child in children.get(id.as_str()).into_iter().flatten() {
            if selected.insert(child.clone()) {
                pending.push(child.clone());
            }
        }
    }
    (selected, children)
}

fn selected(
    connection: &Connection,
    table: &str,
    filter: &str,
    parameters: &[&dyn ToSql],
    orphans: bool,
) -> crate::Result<SelectionTree> {
    let parent = has_column(connection, table, "parent_id")?;
    let task = !parent && has_column(connection, table, "task_type")?;
    let rows = rows(
        connection,
        &format!(
            "SELECT s.id, {} AS parent_id, {} AS task_type FROM {table} s WHERE {filter}",
            if parent { "s.parent_id" } else { "NULL" },
            if task { "s.task_type" } else { "NULL" },
        ),
        parameters,
    )?;
    Ok(selected_from_rows(&rows, orphans, parent, task))
}

fn legacy_fingerprint(
    row: &Value,
    facts: Option<&Facts>,
    all_facts: Option<&HashMap<String, Facts>>,
    children_map: Option<&HashMap<String, Vec<String>>>,
) -> String {
    let mut h = Hasher64::default();
    for key in [
        "id",
        "title",
        "time_created",
        "time_updated",
        "slug",
        "directory",
        "version",
        "summary_files",
    ] {
        match &row[key] {
            Value::Null => h.write_u64(0),
            Value::String(s) => h.write_str(s),
            other => {
                if let Some(n) = other.as_i64() {
                    h.write_i64(n);
                } else if let Some(f) = other.as_f64() {
                    h.write_u64(f.to_bits());
                } else {
                    h.write_str(&other.to_string());
                }
            }
        }
    }
    if let Some(f) = facts {
        h.write_u64(1);
        let (mc, ms, mx) = f.msg_hash.tuple();
        h.write_u64(mc);
        h.write_u64(ms);
        h.write_u64(mx);
        let (pc, ps, px) = f.part_hash.tuple();
        h.write_u64(pc);
        h.write_u64(ps);
        h.write_u64(px);
    } else {
        h.write_u64(0);
    }
    if let (Some(children), Some(all_facts)) = (children_map, all_facts) {
        let id = text(&row["id"]);
        if let Some(direct) = children.get(id) {
            let mut seen = HashSet::from([id]);
            let mut pending: Vec<&str> =
                direct.iter().map(String::as_str).collect();
            let mut desc_hash = ContentHash::default();
            while let Some(child) = pending.pop() {
                if seen.insert(child) {
                    if let Some(next) = children.get(child) {
                        pending.extend(next.iter().map(String::as_str));
                    }
                    if let Some(cf) = all_facts.get(child) {
                        let (mc, ms, mx) = cf.msg_hash.tuple();
                        let mut ch = Hasher64::default();
                        ch.write_str(child);
                        ch.write_u64(mc);
                        ch.write_u64(ms);
                        ch.write_u64(mx);
                        desc_hash.mix(ch.finish());
                    }
                }
            }
            let (dc, ds, dx) = desc_hash.tuple();
            h.write_u64(dc);
            h.write_u64(ds);
            h.write_u64(dx);
        }
    }
    format!("legacy:{:016x}", h.finish())
}

fn listed(
    row: &Value,
    source: &Path,
    v2: bool,
    selected: &HashSet<String>,
    facts: Option<&HashMap<String, Facts>>,
    children_map: Option<&HashMap<String, Vec<String>>>,
) -> Option<Session> {
    let id = string(&row["id"]);
    if !selected.contains(&id) {
        return None;
    }
    let row_facts = match facts {
        Some(facts) => Some(facts.get(&id)?),
        None => None,
    };
    let mut session = build_session(row, source, v2, row_facts);
    if !v2 {
        let fp = legacy_fingerprint(row, row_facts, facts, children_map);
        if let Some(obj) = session.source_metadata.as_object_mut() {
            obj.insert("fingerprint".into(), Value::String(fp));
        }
    }
    Some(session)
}

pub fn title(text: &str) -> Option<String> {
    let text = crate::providers::text::clean(text);
    crate::providers::title::normalize_title(
        text.lines().find(|line| !line.trim().is_empty())?,
    )
}

pub fn session_title(text: &str) -> Option<String> {
    let stripped = crate::providers::text::strip_t3_title(text)?;
    title(&stripped)
}

pub fn user_prompt_title(text: &str) -> Option<String> {
    let text = crate::providers::text::clean_user(text);
    crate::providers::title::normalize_title(
        text.lines().find(|line| !line.trim().is_empty())?,
    )
}

pub fn user_title(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .filter(|message| message.role == "user")
        .flat_map(|message| &message.parts)
        .find_map(|part| match part {
            Part::Text(part) => title(&part.text),
            _ => None,
        })
}

pub fn display_title(row: &Value, fallback: Option<String>) -> String {
    row["title"]
        .as_str()
        .and_then(session_title)
        .or(fallback)
        .unwrap_or_else(|| "Untitled Session".into())
}

impl Provider for SqliteProvider {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Discovery> {
        self.ensure_database()?;
        let Some(path) = self.database.clone() else {
            return Ok(crate::providers::contract::Discovery::default());
        };
        let cutoff = match window {
            Window::All => None,
            Window::Created(days) => Some(Cutoff::Created(
                Timestamp::days_ago(days)?.as_millisecond(),
            )),
            Window::Updated(days) => Some(Cutoff::Updated(
                Timestamp::days_ago(days)?.as_millisecond(),
            )),
        };
        let provider_name = match self.kind {
            Kind::OpenCode => "opencode",
            Kind::ZCode => "zcode",
        };
        let snap_query = match cutoff {
            None => cache::SnapshotQuery {
                kind: cache::WindowScopeKind::All,
                cutoff: i64::MIN,
                cutoff_is_ms: true,
            },
            Some(Cutoff::Created(ms)) => cache::SnapshotQuery {
                kind: cache::WindowScopeKind::Created,
                cutoff: ms,
                cutoff_is_ms: true,
            },
            Some(Cutoff::Updated(ms)) => cache::SnapshotQuery {
                kind: cache::WindowScopeKind::Updated,
                cutoff: ms,
                cutoff_is_ms: true,
            },
        };
        let before_sig = cache::database_signature(&path);
        let key = cache::db_key(&path);
        let mut discovery_cache = if before_sig.is_some() && key.is_some() {
            cache::SqliteDiscoveryCache::open_for_sources(std::slice::from_ref(
                &path,
            ))
        } else {
            None
        };
        if let (Some(sig), Some(key), Some(store)) =
            (&before_sig, &key, &discovery_cache)
            && let Some(sessions) =
                store.get_snapshot(provider_name, key, &sig.full, snap_query)
        {
            return Ok(crate::providers::contract::Discovery::available(
                sessions,
            ));
        }
        let (sessions, has_parent_children) =
            self.readers.read(&path, |connection| match cutoff {
                Some(Cutoff::Created(cutoff)) => self.select_with_flags(
                    connection,
                    &path,
                    "s.time_created >= ?",
                    &[&cutoff],
                ),
                Some(Cutoff::Updated(cutoff)) => self.select_with_flags(
                    connection,
                    &path,
                    "COALESCE(s.time_updated, s.time_created) >= ?",
                    &[&cutoff],
                ),
                None => self.select_with_flags(connection, &path, "1", &[]),
            })?;
        if let (Some(before), Some(key), Some(store)) =
            (&before_sig, &key, discovery_cache.as_mut())
            && let Some(after) = cache::database_signature(&path)
            && before.core == after.core
        {
            store.put_snapshot(
                provider_name,
                key,
                &after.full,
                snap_query,
                has_parent_children,
                &sessions,
            );
        }
        Ok(crate::providers::contract::Discovery::available(sessions))
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Lookup> {
        self.ensure_database()?;
        let Some(path) = self.database.clone() else {
            return Ok(crate::providers::contract::Lookup::default());
        };
        Ok(crate::providers::contract::Lookup::new(
            self.readers
                .read(&path, |connection| {
                    self.select(connection, &path, "s.id = ?", &[&id])
                })?
                .into_iter()
                .next(),
        ))
    }

    fn read(
        &self,
        session: &Session,
        _zh: bool,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        if !session.source_path.exists() {
            let (summary, steps) = match self.kind {
                Kind::OpenCode => (
                    "OpenCode database is missing",
                    vec![
                        [
                            "Confirm OpenCode has produced a session database on this machine.",
                            "确认 OpenCode 已在本机生成会话数据库。",
                        ],
                        [
                            "In a test or development environment, check \
                             whether `data/opencode/opencode.db` exists.",
                            "若在测试或开发环境，\
                             检查 `data/opencode/opencode.db` 是否存在。",
                        ],
                    ],
                ),
                Kind::ZCode => (
                    "ZCode database is missing",
                    vec![
                        [
                            "Confirm ZCode has produced a session database \
                             on this macOS or Windows machine.",
                            "确认 ZCode 已在 macOS 或 Windows 本机生成会话数据库。",
                        ],
                        [
                            "On macOS check `~/.zcode/cli/db/db.sqlite`; \
                             on Windows check \
                             `%USERPROFILE%\\.zcode\\cli\\db\\db.sqlite`.",
                            "macOS 检查 `~/.zcode/cli/db/db.sqlite`；\
                             Windows 检查 \
                             `%USERPROFILE%\\.zcode\\cli\\db\\db.sqlite`。",
                        ],
                        [
                            "Linux has no default ZCode session path.",
                            "Linux 暂无 ZCode 默认会话路径。",
                        ],
                    ],
                ),
            };
            return Err(crate::providers::error::ProviderError::missing(
                [summary; 2],
                &session.source_path,
                Vec::new(),
                crate::providers::contract::source_roots(self)?,
                steps,
            )
            .into());
        }
        self.readers
            .read_with_meta(&session.source_path, |connection, meta| {
                self.read_session(connection, meta, session, diagnostics)
            })
    }

    fn search_roots(
        &self,
    ) -> crate::Result<crate::providers::contract::SearchRoots> {
        (self.search_roots)()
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
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> Option<Vec<crate::Result<crate::session::usage::SessionUsage>>> {
        if sessions.is_empty() {
            return Some(Vec::new());
        }
        let mut results: Vec<
            Option<crate::Result<crate::session::usage::SessionUsage>>,
        > = (0..sessions.len()).map(|_| None).collect();
        let mut by_path: Vec<(&Path, Vec<usize>)> = Vec::new();
        for (idx, session) in sessions.iter().enumerate() {
            let path = session.source_path.as_path();
            if let Some(bucket) = by_path.iter_mut().find(|(p, _)| *p == path) {
                bucket.1.push(idx);
            } else {
                by_path.push((path, vec![idx]));
            }
        }
        for (path, indices) in by_path {
            if !path.exists() {
                let name = match self.kind {
                    Kind::OpenCode => "OpenCode",
                    Kind::ZCode => "ZCode",
                };
                for idx in indices {
                    results[idx] = Some(Err(format!(
                        "{name} database is missing: {}",
                        path.display()
                    )
                    .into()));
                }
                continue;
            }
            let outcome = self.readers.read(path, |connection| {
                let layout = self.layout(connection)?;
                let mut v2_indices = Vec::new();
                let mut legacy_indices = Vec::new();
                let mut missing_v2 = Vec::new();
                if layout.v2 {
                    let mut v2_present: HashSet<String> = HashSet::new();
                    let ids: Vec<&str> = indices
                        .iter()
                        .map(|&i| sessions[i].id.as_str())
                        .collect();
                    for chunk in ids.chunks(500) {
                        let ph = vec!["?"; chunk.len()].join(", ");
                        let params: Vec<&dyn ToSql> =
                            chunk.iter().map(|id| id as &dyn ToSql).collect();
                        let mut stmt = connection.prepare(&format!(
                            "SELECT id FROM session_v2 WHERE id IN ({ph})"
                        ))?;
                        let mut qrows = stmt.query(params.as_slice())?;
                        while let Some(r) = qrows.next()? {
                            v2_present
                                .insert(value_ref_to_string(r.get_ref(0)?));
                        }
                    }
                    for &idx in &indices {
                        if v2_present.contains(&sessions[idx].id) {
                            v2_indices.push(idx);
                        } else if sessions[idx].source_metadata["schema"]
                            == "v2"
                        {
                            missing_v2.push(idx);
                        } else {
                            legacy_indices.push(idx);
                        }
                    }
                } else {
                    for &idx in &indices {
                        if sessions[idx].source_metadata["schema"] == "v2" {
                            missing_v2.push(idx);
                        } else {
                            legacy_indices.push(idx);
                        }
                    }
                }

                let mut batch_out: Vec<(
                    usize,
                    crate::Result<crate::session::usage::SessionUsage>,
                )> = Vec::with_capacity(indices.len());
                for idx in missing_v2 {
                    batch_out.push((
                        idx,
                        Err(format!(
                            "OpenCode V2 session source is missing: {}",
                            sessions[idx].id
                        )
                        .into()),
                    ));
                }
                if !v2_indices.is_empty() {
                    let v2_batch: Vec<&Session> =
                        v2_indices.iter().map(|&i| sessions[i]).collect();
                    let v2_res = v2::read_usages_bulk(connection, &v2_batch)?;
                    for (idx, res) in v2_indices.into_iter().zip(v2_res) {
                        batch_out.push((idx, res));
                    }
                }
                if !legacy_indices.is_empty() {
                    let mut present_legacy: HashSet<String> = HashSet::new();
                    if let Some(legacy) = &layout.legacy {
                        let (filter, cursor) = legacy.filter();
                        let ids: Vec<&str> = legacy_indices
                            .iter()
                            .map(|&i| sessions[i].id.as_str())
                            .collect();
                        for chunk in ids.chunks(500) {
                            let ph = vec!["?"; chunk.len()].join(", ");
                            let mut params: Vec<&dyn ToSql> = chunk
                                .iter()
                                .map(|id| id as &dyn ToSql)
                                .collect();
                            params.extend(cursor);
                            let mut stmt = connection.prepare(&format!(
                                "SELECT s.id FROM session s \
                                 WHERE s.id IN ({ph}) AND {filter}"
                            ))?;
                            let mut qrows = stmt.query(params.as_slice())?;
                            while let Some(r) = qrows.next()? {
                                present_legacy
                                    .insert(value_ref_to_string(r.get_ref(0)?));
                            }
                        }
                    }
                    let mut valid_legacy_indices = Vec::new();
                    let name = match self.kind {
                        Kind::OpenCode => "OpenCode",
                        Kind::ZCode => "ZCode",
                    };
                    for idx in legacy_indices {
                        if present_legacy.contains(&sessions[idx].id) {
                            valid_legacy_indices.push(idx);
                        } else {
                            batch_out.push((
                                idx,
                                Err(format!(
                                    "{name} session is missing: {}",
                                    sessions[idx].id
                                )
                                .into()),
                            ));
                        }
                    }
                    if !valid_legacy_indices.is_empty() {
                        let leg_batch: Vec<&Session> = valid_legacy_indices
                            .iter()
                            .map(|&i| sessions[i])
                            .collect();
                        let leg_res = legacy::read_usages_bulk(
                            connection,
                            &leg_batch,
                            !layout.v2,
                            diagnostics,
                        )?;
                        for (idx, res) in
                            valid_legacy_indices.into_iter().zip(leg_res)
                        {
                            batch_out.push((idx, res));
                        }
                    }
                }
                Ok(batch_out)
            });
            match outcome {
                Ok(pairs) => {
                    for (idx, res) in pairs {
                        results[idx] = Some(res);
                    }
                }
                Err(error) => {
                    let message = error.to_string();
                    for idx in indices {
                        results[idx] = Some(Err(message.clone().into()));
                    }
                }
            }
        }
        Some(results.into_iter().map(Option::unwrap).collect())
    }

    fn source_root(&self) -> &Path {
        &self.root
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        self.ensure_database()?;
        Ok(self.database.is_some().then_some(self.root.as_path()))
    }

    fn raw_export(&self, _session: &Session) -> crate::Result<RawExport> {
        Ok(RawExport::Session)
    }
}

pub fn build_session(
    row: &Value,
    path: &Path,
    v2: bool,
    facts: Option<&Facts>,
) -> Session {
    let timestamp = |value: &Value| {
        value
            .as_f64()
            .and_then(|value| epoch_seconds(value / 1000.0))
            .unwrap_or(Timestamp::UNIX_EPOCH)
    };
    let created_at = timestamp(&row["time_created"]);
    let model = if v2 {
        json_object(&row["model"])
            .and_then(|value| value["id"].as_str().map(str::to_owned))
            .unwrap_or_default()
    } else {
        facts
            .and_then(|f| f.model.clone())
            .or_else(|| {
                json_object(&row["model_message_data"])
                    .map(|value| text(&value["modelID"]).trim().to_owned())
            })
            .unwrap_or_default()
    };
    Session {
        id: string(&row["id"]),
        title: display_title(row, facts.and_then(|facts| facts.title.clone())),
        created_at,
        updated_at: if row["time_updated"].is_null() {
            created_at
        } else {
            timestamp(&row["time_updated"])
        },
        source_path: path.to_owned(),
        directory: text(&row["directory"]).into(),
        version: row["version"].clone(),
        model,
        project: v2
            .then(|| text(&row["project_id"]).trim().to_owned())
            .filter(|text| !text.is_empty()),
        message_count: facts.map(|facts| facts.count),
        subtargets: if v2 {
            Vec::new()
        } else {
            summary_targets(&row["summary_files"])
        },
        source_metadata: serde_json::json!({
            "schema": if v2 { "v2" } else { "legacy" },
            "row": row,
        }),
    }
}

fn summary_targets(raw: &Value) -> Vec<String> {
    let parsed;
    let value = if let Some(text) = raw.as_str() {
        if text.trim().is_empty() {
            return Vec::new();
        }
        parsed = crate::compat::json::from_str(text).unwrap_or(Value::Null);
        if parsed.is_array() {
            &parsed
        } else {
            return vec![text.trim().into()];
        }
    } else {
        raw
    };
    match value {
        Value::Null => Vec::new(),
        Value::Array(items) => items
            .iter()
            .map(string)
            .filter(|text| !text.trim().is_empty())
            .collect(),
        value => vec![string(value)],
    }
}

fn database_paths(kind: Kind) -> crate::Result<Vec<(&'static str, PathBuf)>> {
    if kind == Kind::ZCode {
        return if cfg!(any(target_os = "macos", target_os = "windows")) {
            Ok(vec![(
                if cfg!(target_os = "macos") {
                    "macOS ~/.zcode db.sqlite"
                } else {
                    "Windows %USERPROFILE%\\.zcode db.sqlite"
                },
                crate::providers::files::environment_root("HOME", "")?
                    .join(".zcode/cli/db/db.sqlite"),
            )])
        } else {
            Ok(Vec::new())
        };
    }
    let root = crate::providers::files::environment_root(
        "XDG_DATA_HOME",
        ".local/share",
    )?
    .join("opencode");
    if let Some(explicit) =
        crate::providers::files::environment_value("OPENCODE_DB")
    {
        return Ok(if explicit == ":memory:" {
            Vec::new()
        } else {
            vec![("OPENCODE_DB", root.join(explicit))]
        });
    }
    let mut paths = vec![("XDG/default opencode.db", root.join("opencode.db"))];
    if cfg!(target_os = "windows")
        && crate::providers::files::environment_value("XDG_DATA_HOME").is_none()
    {
        for name in ["LOCALAPPDATA", "APPDATA"] {
            if let Some(base) = crate::providers::files::environment_path(name)?
            {
                paths.push((
                    "LOCALAPPDATA/APPDATA compatibility",
                    base.join("opencode/opencode.db"),
                ));
                break;
            }
        }
    }
    paths.push((
        "local development fallback",
        "data/opencode/opencode.db".into(),
    ));
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    const LEGACY: &str = "CREATE TABLE session (id TEXT, title TEXT, \
        time_created INTEGER, time_updated INTEGER, slug TEXT, \
        directory TEXT, version TEXT, summary_files TEXT, parent_id TEXT); \
        CREATE TABLE message (id TEXT, session_id TEXT, \
        time_created INTEGER, data TEXT); \
        CREATE TABLE part (id TEXT, message_id TEXT, \
        time_created INTEGER, data TEXT);";

    fn database(sql: &str, kind: Kind) -> (tempfile::TempDir, SqliteProvider) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA synchronous = OFF;").unwrap();
        conn.execute_batch(sql).unwrap();
        let provider = SqliteProvider {
            kind,
            database: Some(path.clone()),
            root: directory.path().into(),
            search_roots: Box::new(move || {
                Ok(vec![("Synthetic", path.clone())])
            }),
            readers: Readers::default(),
        };
        (directory, provider)
    }

    fn message(
        id: &str,
        session: &str,
        time: i64,
        data: &str,
        parts: &[&str],
    ) -> String {
        let mut sql = format!(
            "INSERT INTO message VALUES ('{id}', '{session}', {time}, '{data}');"
        );
        for (index, part) in parts.iter().enumerate() {
            write!(
                sql,
                "INSERT INTO part VALUES \
                 ('{id}-{index}', '{id}', {time}, '{part}');"
            )
            .unwrap();
        }
        sql
    }

    fn listed(provider: &mut SqliteProvider) -> Vec<Session> {
        provider
            .discover(Window::All, &mut |_| Ok(()))
            .unwrap()
            .sessions
    }

    fn discovered_ids(
        provider: &mut SqliteProvider,
        window: Window,
    ) -> HashSet<String> {
        provider
            .discover(window, &mut |_| Ok(()))
            .unwrap()
            .sessions
            .into_iter()
            .map(|session| session.id)
            .collect()
    }

    #[test]
    fn zcode_skips_subagent_children_without_parent_column() {
        let sql = [
            "CREATE TABLE session (id TEXT, title TEXT, time_created INTEGER, \
             time_updated INTEGER, slug TEXT, directory TEXT, version TEXT, \
             summary_files TEXT, task_type TEXT); \
             CREATE TABLE message (id TEXT, session_id TEXT, \
             time_created INTEGER, data TEXT); \
             CREATE TABLE part (id TEXT, message_id TEXT, \
             time_created INTEGER, data TEXT);",
            "INSERT INTO session VALUES \
             ('main', 'Main', 2, 2, NULL, '/p', NULL, NULL, 'main'), \
             ('sub', 'Sub', 1, 1, NULL, '/p', NULL, NULL, 'subagent_child');",
            &message(
                "m1",
                "main",
                1,
                r#"{"role":"user"}"#,
                &[r#"{"type":"text","text":"a"}"#],
            ),
            &message(
                "s1",
                "sub",
                1,
                r#"{"role":"user"}"#,
                &[r#"{"type":"text","text":"b"}"#],
            ),
        ]
        .concat();
        let (_directory, mut provider) = database(&sql, Kind::ZCode);
        let ids: Vec<_> = listed(&mut provider)
            .into_iter()
            .map(|session| session.id)
            .collect();
        assert_eq!(ids, ["main"]);
        assert!(
            provider
                .find("sub", &mut |_| Ok(()))
                .unwrap()
                .session
                .is_none()
        );
    }

    #[test]
    fn migration_cursor_keeps_only_uncopied_legacy_sessions() {
        let mut sql = [
            LEGACY,
            "CREATE TABLE session_v2 (id TEXT, title TEXT, \
             time_created INTEGER, time_updated INTEGER, slug TEXT, \
             directory TEXT, version TEXT, summary_files TEXT, model TEXT, \
             project_id TEXT, parent_id TEXT); \
             CREATE TABLE session_message (id TEXT, session_id TEXT, \
             type TEXT, seq INTEGER, time_created INTEGER, data TEXT); \
             CREATE TABLE kv (key TEXT, value TEXT);",
            "INSERT INTO session_v2 VALUES ('ses_c', 'C', 3, 3, NULL, '/p', \
             NULL, NULL, NULL, NULL, NULL); \
             INSERT INTO session_message VALUES \
             ('v1', 'ses_c', 'user', 1, 3, '{\"text\":\"hi\"}');",
            "INSERT INTO kv VALUES ('migration.v1-v2', \
             '{\"phase\":\"copying\",\"cursor\":\"ses_b\"}');",
        ]
        .concat();
        for id in ["ses_a", "ses_b", "ses_c"] {
            write!(
                sql,
                "INSERT INTO session VALUES \
                 ('{id}', '{id}', 1, 1, NULL, '/p', NULL, NULL, NULL);"
            )
            .unwrap();
            sql.push_str(&message(
                id,
                id,
                1,
                r#"{"role":"user"}"#,
                &[r#"{"type":"text","text":"hi"}"#],
            ));
        }
        let (directory, mut provider) = database(&sql, Kind::OpenCode);
        let ids = |provider: &mut SqliteProvider| -> Vec<String> {
            listed(provider)
                .into_iter()
                .map(|session| session.id)
                .collect()
        };
        assert_eq!(ids(&mut provider), ["ses_c", "ses_a"]);
        assert!(
            provider
                .find("ses_b", &mut |_| Ok(()))
                .unwrap()
                .session
                .is_none()
        );
        let legacy = provider
            .find("ses_a", &mut |_| Ok(()))
            .unwrap()
            .session
            .unwrap();
        assert!(provider.read(&legacy, false, &mut |_| Ok(())).is_ok());
        Connection::open(directory.path().join("source.sqlite"))
            .unwrap()
            .execute("UPDATE kv SET value = '{\"phase\":\"completed\"}'", [])
            .unwrap();
        assert_eq!(ids(&mut provider), ["ses_c"]);
        let error = provider
            .read(&legacy, false, &mut |_| Ok(()))
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "OpenCode session is missing: ses_a");
    }

    #[test]
    fn opencode_v2_updated_window_filters_and_preserves_child_reachability() {
        let recent = Timestamp::days_ago(1).unwrap().as_millisecond();
        let stale = Timestamp::days_ago(30).unwrap().as_millisecond();
        let mut sql = String::from(
            "CREATE TABLE session_v2 (id TEXT, title TEXT, \
             time_created INTEGER, time_updated INTEGER, slug TEXT, \
             directory TEXT, version TEXT, summary_files TEXT, model TEXT, \
             project_id TEXT, parent_id TEXT); \
             CREATE TABLE session_message (id TEXT, session_id TEXT, \
             type TEXT, seq INTEGER, time_created INTEGER, data TEXT);",
        );
        let rows = [
            ("old_updated", stale, Some(recent), None),
            ("stale_both", stale, Some(stale), None),
            ("null_updated_recent", recent, None, None),
            ("null_updated_stale", stale, None, None),
            ("stale_parent", stale, Some(stale), None),
            ("recent_child", stale, Some(recent), Some("stale_parent")),
        ];
        for (id, created, updated, parent) in rows {
            let updated_sql = updated
                .map_or_else(|| "NULL".to_owned(), |value| value.to_string());
            let parent_sql = parent.map_or_else(
                || "NULL".to_owned(),
                |value| format!("'{value}'"),
            );
            write!(
                sql,
                "INSERT INTO session_v2 VALUES \
                 ('{id}', '{id}', {created}, {updated_sql}, NULL, '/p', \
                 NULL, NULL, NULL, NULL, {parent_sql}); \
                 INSERT INTO session_message VALUES \
                 ('m-{id}', '{id}', 'user', 1, {created}, '{{\"text\":\"hi\"}}');"
            )
            .unwrap();
        }
        let (_directory, mut provider) = database(&sql, Kind::OpenCode);
        assert_eq!(
            discovered_ids(&mut provider, Window::Updated(7)),
            HashSet::from([
                "old_updated".to_owned(),
                "null_updated_recent".to_owned(),
                "recent_child".to_owned(),
            ])
        );
        assert_eq!(
            discovered_ids(&mut provider, Window::Created(7)),
            HashSet::from(["null_updated_recent".to_owned()])
        );
        assert_eq!(discovered_ids(&mut provider, Window::All).len(), 6);
    }

    #[test]
    fn legacy_and_zcode_updated_window_filters_and_preserves_child_reachability()
     {
        let recent = Timestamp::days_ago(1).unwrap().as_millisecond();
        let stale = Timestamp::days_ago(30).unwrap().as_millisecond();
        let mut sql = String::from(LEGACY);
        let rows = [
            ("old_updated", stale, Some(recent), None),
            ("stale_both", stale, Some(stale), None),
            ("null_updated_recent", recent, None, None),
            ("null_updated_stale", stale, None, None),
            ("stale_parent", stale, Some(stale), None),
            ("recent_child", stale, Some(recent), Some("stale_parent")),
            ("orphan_child", stale, Some(recent), Some("missing_parent")),
        ];
        for (id, created, updated, parent) in rows {
            let updated_sql = updated
                .map_or_else(|| "NULL".to_owned(), |value| value.to_string());
            let parent_sql = parent.map_or_else(
                || "NULL".to_owned(),
                |value| format!("'{value}'"),
            );
            write!(
                sql,
                "INSERT INTO session VALUES \
                 ('{id}', '{id}', {created}, {updated_sql}, NULL, '/p', \
                 NULL, NULL, {parent_sql});"
            )
            .unwrap();
            sql.push_str(&message(
                id,
                id,
                created,
                r#"{"role":"user"}"#,
                &[r#"{"type":"text","text":"hi"}"#],
            ));
        }
        for kind in [Kind::OpenCode, Kind::ZCode] {
            let (_directory, mut provider) = database(&sql, kind);
            assert_eq!(
                discovered_ids(&mut provider, Window::Updated(7)),
                HashSet::from([
                    "old_updated".to_owned(),
                    "null_updated_recent".to_owned(),
                    "recent_child".to_owned(),
                ])
            );
            assert_eq!(
                discovered_ids(&mut provider, Window::Created(7)),
                HashSet::from(["null_updated_recent".to_owned()])
            );
            assert_eq!(discovered_ids(&mut provider, Window::All).len(), 6);
        }
    }

    #[test]
    fn migration_cursor_applies_updated_window_parameter_order() {
        let recent = Timestamp::days_ago(1).unwrap().as_millisecond();
        let stale = Timestamp::days_ago(30).unwrap().as_millisecond();
        let mut sql = [
            LEGACY,
            "CREATE TABLE session_v2 (id TEXT, title TEXT, \
             time_created INTEGER, time_updated INTEGER, slug TEXT, \
             directory TEXT, version TEXT, summary_files TEXT, model TEXT, \
             project_id TEXT, parent_id TEXT); \
             CREATE TABLE session_message (id TEXT, session_id TEXT, \
             type TEXT, seq INTEGER, time_created INTEGER, data TEXT); \
             CREATE TABLE kv (key TEXT, value TEXT);",
            "INSERT INTO kv VALUES ('migration.v1-v2', \
             '{\"phase\":\"copying\",\"cursor\":\"ses_c\"}');",
        ]
        .concat();
        for (id, created, updated) in [
            ("ses_v2_recent", stale, recent),
            ("ses_v2_stale", stale, stale),
        ] {
            write!(
                sql,
                "INSERT INTO session_v2 VALUES \
                 ('{id}', '{id}', {created}, {updated}, NULL, '/p', \
                 NULL, NULL, NULL, NULL, NULL); \
                 INSERT INTO session_message VALUES \
                 ('m-{id}', '{id}', 'user', 1, {created}, '{{\"text\":\"hi\"}}');"
            )
            .unwrap();
        }
        for (id, created, updated) in [
            ("ses_a_recent", stale, recent),
            ("ses_b_stale", stale, stale),
            ("ses_d_copied", recent, recent),
        ] {
            write!(
                sql,
                "INSERT INTO session VALUES \
                 ('{id}', '{id}', {created}, {updated}, NULL, '/p', \
                 NULL, NULL, NULL);"
            )
            .unwrap();
            sql.push_str(&message(
                id,
                id,
                created,
                r#"{"role":"user"}"#,
                &[r#"{"type":"text","text":"hi"}"#],
            ));
        }
        let (_directory, mut provider) = database(&sql, Kind::OpenCode);
        assert_eq!(
            discovered_ids(&mut provider, Window::Updated(7)),
            HashSet::from([
                "ses_v2_recent".to_owned(),
                "ses_a_recent".to_owned(),
            ])
        );
    }

    #[test]
    fn opencode_v2_bulk_usage_matches_full_read_and_fingerprint_isolates_edits()
    {
        use crate::query::index::SearchIndex;
        use crate::session::cache::StatCache;
        use crate::session::usage::SessionUsage;
        use crate::session::usage_cache::{
            UsageCache, UsageCacheEntry, fingerprint,
        };

        let sql = "CREATE TABLE session_v2 (
                id TEXT PRIMARY KEY, project_id TEXT, slug TEXT,
                directory TEXT, title TEXT, version TEXT, summary_files INTEGER,
                cost REAL, tokens_input INTEGER, tokens_output INTEGER,
                tokens_reasoning INTEGER, tokens_cache_read INTEGER,
                tokens_cache_write INTEGER, model TEXT, parent_id TEXT,
                time_created INTEGER, time_updated INTEGER
            );
            CREATE TABLE session_message (
                id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                time_created INTEGER, data TEXT
            );
            CREATE TABLE session_part (
                message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT,
                call_id TEXT, time_created INTEGER, time_updated INTEGER,
                data TEXT
            );
            INSERT INTO session_v2 VALUES
              ('s1', 'p', 's1', '/p', 'S1', '2.0', 0, 0.35, 100, 40, 10, 20, 5, '{\"id\":\"gpt-5\"}', NULL, 1000, 1000),
              ('s2', 'p', 's2', '/p', 'S2', '2.0', 0, 0.10, 50, 10, 0, 0, 0, '{\"id\":\"claude-sonnet-4\"}', NULL, 2000, 2000);
            INSERT INTO session_message VALUES
              ('m1', 's1', 'user', 1, 1000, '{\"text\":\"hello\"}'),
              ('m2', 's1', 'assistant', 2, 1001, '{\"model\":{\"id\":\"gpt-5\"},\"content\":[],\"cost\":0.20,\"tokens\":{\"input\":60,\"output\":20,\"reasoning\":10,\"cache\":{\"read\":15,\"write\":5}}}'),
              ('m3', 's1', 'assistant', 3, 1002, '{\"model\":{\"id\":\"o4-mini\"},\"content\":[{\"type\":\"text\",\"text\":\"part2\"}],\"cost\":0.15,\"tokens\":{\"input\":40,\"output\":20,\"cache\":{\"read\":5,\"write\":0}}}'),
              ('m4', 's2', 'user', 1, 2000, '{\"text\":\"untouched\"}'),
              ('m5', 's2', 'assistant', 2, 2001, '{\"model\":{\"id\":\"claude-sonnet-4\"},\"content\":[{\"type\":\"text\",\"text\":\"ok\"}],\"cost\":0.10,\"tokens\":{\"input\":50,\"output\":10,\"cache\":{\"read\":8,\"write\":0}}}');
            INSERT INTO session_part VALUES
              ('m2', 's1', 0, 'tool', 'c1', 1001, 1001, '{\"type\":\"tool\",\"id\":\"c1\",\"name\":\"bash\",\"state\":{\"status\":\"completed\",\"content\":[{\"type\":\"text\",\"text\":\"huge-output\"}]}}');";
        let (dir, mut provider) = database(sql, Kind::OpenCode);
        let sessions = listed(&mut provider);
        assert_eq!(sessions.len(), 2);

        let refs: Vec<&Session> = sessions.iter().collect();
        let bulk = provider
            .read_usages_bulk(&refs, false, &mut |_| Ok(()))
            .unwrap();
        for (s, res) in sessions.iter().zip(bulk) {
            let full = provider.read(s, false, &mut |_| Ok(())).unwrap();
            let expected = SessionUsage::from_session_data(&full, &s.model);
            assert_eq!(res.unwrap(), expected, "v2 {}", s.id);
        }

        // Populate UsageCache & SearchIndex, then edit ONLY s1's cost & message body.
        let info = crate::providers::contract::ProviderInfo {
            name: "opencode",
            display_name: "OpenCode",
            scheme: "opencode",
            identifier_label: "Session ID",
            uri_prefixes: &["opencode://"],
        };
        let mut index = SearchIndex::at(&dir.path().join("search.db")).unwrap();
        let mut usage_cache =
            UsageCache::at(&dir.path().join("usage.db")).unwrap();
        let mut warnings = Vec::new();
        assert_eq!(
            index
                .update(&info, &provider, &sessions, false, &mut warnings)
                .unwrap()
                .0,
            2
        );
        let mut stat_cache = StatCache::new();
        let mut before_fp = HashMap::new();
        let mut entries = Vec::new();
        for s in &sessions {
            let fp = fingerprint(&provider, s, &mut stat_cache);
            let full = provider.read(s, false, &mut |_| Ok(())).unwrap();
            entries.push(UsageCacheEntry {
                provider: "opencode".into(),
                session_id: s.id.clone(),
                fingerprint: fp.clone(),
                usage: SessionUsage::from_session_data(&full, &s.model),
            });
            before_fp.insert(s.id.clone(), fp);
        }
        usage_cache.put_batch(&entries);

        // 1. Metadata/cost edit on s1 invalidates ONLY s1.
        let conn = Connection::open(dir.path().join("source.sqlite")).unwrap();
        conn.execute("UPDATE session_v2 SET cost = 0.99 WHERE id = 's1'", [])
            .unwrap();
        let after_cost = listed(&mut provider);
        let mut stat_cache2 = StatCache::new();
        for s in &after_cost {
            let fp = fingerprint(&provider, s, &mut stat_cache2);
            let hit = usage_cache
                .with_reader(|r| r.get("opencode", &s.id, &fp))
                .flatten();
            if s.id == "s1" {
                assert_ne!(before_fp[&s.id], fp);
                assert!(hit.is_none());
            } else {
                assert_eq!(before_fp[&s.id], fp);
                assert!(hit.is_some());
            }
        }
        assert_eq!(
            index
                .update(&info, &provider, &after_cost, false, &mut warnings)
                .unwrap()
                .0,
            1
        );

        // 2. Message body edit on s1 invalidates ONLY s1.
        conn.execute(
            "UPDATE session_message SET data = '{\"text\":\"hello edited\"}' WHERE id = 'm1'",
            [],
        )
        .unwrap();
        let after_body = listed(&mut provider);
        assert_eq!(
            index
                .update(&info, &provider, &after_body, false, &mut warnings)
                .unwrap()
                .0,
            1
        );
    }

    #[test]
    fn legacy_and_zcode_bulk_usage_matches_full_read_with_descendants_and_models()
     {
        use crate::session::usage::SessionUsage;

        let sql = [
            LEGACY,
            "INSERT INTO session VALUES
              ('parent', 'Parent', 2000, 2000, 'p', '/p', '1.0', NULL, NULL),
              ('child', 'Child', 1500, 1500, 'c', '/p', '1.0', NULL, 'parent'),
              ('solo', 'Solo', 1000, 1000, 's', '/p', '1.0', NULL, NULL);",
            &message(
                "p1",
                "parent",
                2000,
                r#"{"role":"user"}"#,
                &[r#"{"type":"text","text":"Go"}"#],
            ),
            &message(
                "p2",
                "parent",
                2001,
                r#"{"role":"assistant","modelID":"claude-sonnet-4","cost":0.05,"tokens":{"input":100,"output":25,"reasoning":5,"cache":{"read":20,"write":10}}}"#,
                &[r#"{"type":"text","text":"Step 1"}"#],
            ),
            &message(
                "p3",
                "parent",
                2002,
                r#"{"role":"assistant","modelID":"gpt-5","cost":0.03,"tokens":{"input":50,"output":15,"cache":{"read":5,"write":0}}}"#,
                &[r#"{"type":"tool","tool":"bash","callID":"c1","state":{"status":"completed","output":"big"}}"#],
            ),
            &message(
                "c1",
                "child",
                1500,
                r#"{"role":"assistant","modelID":"o4-mini","cost":0.02,"tokens":{"input":40,"output":10,"cache":{"read":10,"write":0}}}"#,
                &[r#"{"type":"text","text":"Sub result"}"#],
            ),
            &message(
                "s1",
                "solo",
                1000,
                r#"{"role":"assistant","modelID":"claude-haiku-4","cost":0.0,"tokens":{"input":30,"output":10}}"#,
                &[r#"{"type":"text","text":"Solo reply"}"#],
            ),
        ]
        .concat();
        for kind in [Kind::OpenCode, Kind::ZCode] {
            let (_dir, mut provider) = database(&sql, kind);
            let sessions = listed(&mut provider);
            assert_eq!(sessions.len(), 3);
            let parent = sessions.iter().find(|s| s.id == "parent").unwrap();
            // Latest modelID extracted in legacy::facts without correlated subquery.
            assert_eq!(parent.model, "gpt-5");

            let refs: Vec<&Session> = sessions.iter().collect();
            let bulk = provider
                .read_usages_bulk(&refs, false, &mut |_| Ok(()))
                .unwrap();
            for (s, res) in sessions.iter().zip(bulk) {
                let full = provider.read(s, false, &mut |_| Ok(())).unwrap();
                let expected = SessionUsage::from_session_data(&full, &s.model);
                assert_eq!(res.unwrap(), expected, "legacy {}", s.id);
            }
        }
    }
}
