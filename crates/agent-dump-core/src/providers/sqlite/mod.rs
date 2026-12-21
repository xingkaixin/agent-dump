pub mod connection;
pub mod legacy;
pub mod v2;

use crate::compat::value::{json_object, string, text};
use crate::providers::contract::{Provider, RawExport, Window};
use crate::providers::sqlite::connection::{
    Readers, connect, has_column, has_table, rows,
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
        let v2 =
            self.kind == Kind::OpenCode && has_table(connection, "session_v2")?;
        if !v2 {
            return Ok(Layout {
                v2,
                legacy: Some(Legacy::All),
            });
        }
        if !has_table(connection, "session")? {
            return Ok(Layout { v2, legacy: None });
        }
        let state = if has_table(connection, "kv")? {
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
        let layout = self.layout(connection)?;
        let mut sessions = Vec::new();
        if layout.v2 {
            let v2_rows = query_v2_rows(connection, condition, parameters)?;
            let selected = if condition == "1" {
                selected_v2_rows(&v2_rows)
            } else {
                selected(connection, "session_v2", "1", &[], true)?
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
            let selected = selected(
                connection,
                "session",
                filter,
                &Vec::from_iter(cursor),
                layout.v2,
            )?;
            let messages = has_table(connection, "message")?;
            let facts = if messages {
                Some(legacy::facts(
                    connection,
                    &format!("SELECT s.id FROM session s WHERE {scope}"),
                    &bound,
                )?)
            } else {
                None
            };
            let model = if messages {
                "(SELECT m.data FROM message m \
                 WHERE m.session_id = s.id \
                 AND m.data LIKE '%\"modelID\"%' \
                 ORDER BY m.time_created DESC LIMIT 1)"
            } else {
                "NULL"
            };
            for row in rows(
                connection,
                &format!(
                    "SELECT s.id, s.title, s.time_created, s.time_updated, \
                     s.slug, s.directory, s.version, s.summary_files, \
                     {model} AS model_message_data FROM session s \
                     WHERE {scope} ORDER BY s.time_created DESC"
                ),
                &bound,
            )? {
                sessions.extend(listed(
                    &row,
                    source,
                    false,
                    &selected,
                    facts.as_ref(),
                ));
            }
        }
        sessions.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(sessions)
    }

    fn read_session(
        &self,
        connection: &Connection,
        session: &Session,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        let layout = self.layout(connection)?;
        if layout.v2 {
            if let Some(row) = rows(
                connection,
                "SELECT * FROM session_v2 WHERE id = ?",
                &[&session.id],
            )?
            .into_iter()
            .next()
            {
                return crate::providers::sqlite::v2::read(
                    connection, session, &row,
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
        crate::providers::sqlite::legacy::read(
            connection,
            session,
            !layout.v2,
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
    let sql = format!(
        "SELECT s.id, s.title, s.time_created, s.time_updated, \
         s.directory, s.version, s.model, s.project_id, s.parent_id \
         FROM session_v2 s WHERE {condition}"
    );
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query(parameters)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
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
        source_metadata: serde_json::json!({"schema": "v2"}),
    }
}

fn selected_from_rows(
    rows: &[Value],
    orphans: bool,
    parent: bool,
    task: bool,
) -> HashSet<String> {
    let known: HashSet<_> = rows.iter().map(|row| string(&row["id"])).collect();
    let mut children: HashMap<&str, Vec<String>> = HashMap::new();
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
            children.entry(parent).or_default().push(id);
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
    selected
}

fn selected(
    connection: &Connection,
    table: &str,
    filter: &str,
    parameters: &[&dyn ToSql],
    orphans: bool,
) -> crate::Result<HashSet<String>> {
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

fn listed(
    row: &Value,
    source: &Path,
    v2: bool,
    selected: &HashSet<String>,
    facts: Option<&HashMap<String, Facts>>,
) -> Option<Session> {
    let id = string(&row["id"]);
    if !selected.contains(&id) {
        return None;
    }
    let facts = match facts {
        Some(facts) => Some(facts.get(&id)?),
        None => None,
    };
    Some(build_session(row, source, v2, facts))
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
        let Some(path) = &self.database else {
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
        let connection = connect(path)?;
        match cutoff {
            Some(Cutoff::Created(cutoff)) => self.select(
                &connection,
                path,
                "s.time_created >= ?",
                &[&cutoff],
            ),
            Some(Cutoff::Updated(cutoff)) => self.select(
                &connection,
                path,
                "COALESCE(s.time_updated, s.time_created) >= ?",
                &[&cutoff],
            ),
            None => self.select(&connection, path, "1", &[]),
        }
        .map(crate::providers::contract::Discovery::available)
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Lookup> {
        self.ensure_database()?;
        let Some(path) = self.database.as_deref() else {
            return Ok(crate::providers::contract::Lookup::default());
        };
        Ok(crate::providers::contract::Lookup::new(
            self.select(&connect(path)?, path, "s.id = ?", &[&id])?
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
        self.readers.read(&session.source_path, |connection| {
            self.read_session(connection, session, diagnostics)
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
        json_object(&row["model_message_data"])
            .map(|value| text(&value["modelID"]).trim().to_owned())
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
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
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
}
