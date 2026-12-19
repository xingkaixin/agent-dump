pub(super) mod transcript;
mod workspace;

use crate::compat::value::{text, truthy};
use crate::output::formats::OutputFormat;
use crate::providers::contract::{Provider, Window};
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData, epoch_seconds, parse_timestamp};
use rusqlite::{Connection, Statement, ToSql, types::ValueRef};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const BUBBLE_VALUES_SQL: &str = "SELECT value FROM cursorDiskKV \
     WHERE key >= ? AND key < ? ORDER BY rowid";

#[derive(Clone, Copy)]
enum Cutoff {
    Created(Timestamp),
    Updated(Timestamp),
}

pub struct Cursor {
    database: PathBuf,
    resolve_database: Box<dyn Fn() -> crate::Result<PathBuf> + Send + Sync>,
}

impl Cursor {
    #[allow(
        clippy::unnecessary_wraps,
        reason = "Provider factories share the fallible registry interface; \
                  source access is deferred"
    )]
    pub fn open() -> crate::Result<Self> {
        Ok(Self {
            database: PathBuf::from("."),
            resolve_database: Box::new(database_path),
        })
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

    fn sessions(
        &self,
        connection: &Connection,
        cutoff: Option<Cutoff>,
    ) -> crate::Result<Vec<Session>> {
        let mut bubble_stmt = connection.prepare(BUBBLE_VALUES_SQL)?;
        let mut sessions = Vec::new();
        for (_, data) in records(
            connection,
            "SELECT key, value FROM cursorDiskKV \
             WHERE key >= 'composerData:' AND key < 'composerData;' \
             ORDER BY rowid DESC",
            &[],
        )? {
            if let Some(data) = data
                && let Some(session) =
                    self.session(&mut bubble_stmt, &data, cutoff)?
            {
                sessions.push(session);
            }
        }
        if !sessions.is_empty() {
            let target_ids: HashSet<&str> =
                sessions.iter().map(|session| session.id.as_str()).collect();
            let directories = self.directories(&target_ids);
            for session in &mut sessions {
                if let Some(directory) = directories.get(&session.id) {
                    session.directory.clone_from(directory);
                }
            }
        }
        Ok(sessions)
    }

    fn session(
        &self,
        bubble_stmt: &mut Statement<'_>,
        composer: &Value,
        cutoff: Option<Cutoff>,
    ) -> crate::Result<Option<Session>> {
        let Some(id) = composer_id(composer) else {
            return Ok(None);
        };
        let updated = ["updatedAt", "lastUpdatedAt", "lastSendTime"]
            .iter()
            .map(|name| &composer[name])
            .find(|value| truthy(value))
            .and_then(cursor_time);
        let created = cursor_time(&composer["createdAt"])
            .or(updated)
            .unwrap_or(Timestamp::UNIX_EPOCH);
        let updated_at = updated.unwrap_or(created);
        if cutoff.is_some_and(|cutoff| match cutoff {
            Cutoff::Created(cutoff) => created < cutoff,
            Cutoff::Updated(cutoff) => updated_at < cutoff,
        }) {
            return Ok(None);
        }
        let composer_model = model(composer);
        let explicit_title = explicit_title(composer);
        let summary = summarize_bubbles(
            bubble_stmt,
            id,
            composer_model,
            explicit_title.is_none(),
        )?;
        let subagents = composer["subagentInfos"].as_array();
        if summary.message_count == 0
            && !subagents
                .is_some_and(|infos| infos.iter().any(Value::is_object))
        {
            return Ok(None);
        }
        let title = explicit_title
            .or(summary.fallback_title)
            .or_else(|| title_line(text(&composer["text"])))
            .unwrap_or_else(|| "Untitled Session".into());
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
        session.subtargets = subagents
            .into_iter()
            .flatten()
            .map(|info| text(&info["id"]))
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        session.source_metadata =
            json!({"composer_id":id,"usage_data":composer["usageData"]});
        Ok(Some(session))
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
        self.sessions(
            &crate::providers::sqlite::connection::connect(&self.database)?,
            cutoff,
        )
        .map(crate::providers::contract::Discovery::available)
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
        let connection =
            crate::providers::sqlite::connection::connect(&self.database)?;
        let mut composer = composer(&connection, id)?
            .filter(|composer| composer_id(composer) == Some(id));
        if composer.is_none() {
            composer = request_composer(&connection, id)?;
        }
        if composer.is_none() {
            composer = records(
                &connection,
                "SELECT key, value FROM cursorDiskKV \
                 WHERE key >= 'composerData:' AND key < 'composerData;'",
                &[],
            )?
            .into_iter()
            .filter_map(|(_, value)| value)
            .find(|composer| composer_id(composer) == Some(id));
        }
        let mut session = match composer {
            Some(composer) => {
                let mut bubble_stmt = connection.prepare(BUBBLE_VALUES_SQL)?;
                self.session(&mut bubble_stmt, &composer, None)?
            }
            None => None,
        };
        if let Some(session) = &mut session {
            let target_ids = HashSet::from([session.id.as_str()]);
            if let Some(directory) =
                self.directories(&target_ids).remove(&session.id)
            {
                session.directory = directory;
            }
        }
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
        crate::providers::cursor::transcript::read(
            &crate::providers::sqlite::connection::connect(&path)?,
            session,
        )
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

    fn source_root(&self) -> &Path {
        self.database.parent().unwrap()
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        self.database = (self.resolve_database)()?;
        Ok(self.database.exists().then(|| self.source_root()))
    }
    fn supports_format(&self, format: OutputFormat) -> bool {
        matches!(format, OutputFormat::Json | OutputFormat::Print)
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
) -> crate::Result<transcript::Summary> {
    let start = format!("bubbleId:{id}:");
    let end = format!("bubbleId:{id};");
    let mut rows = statement.query([&start, &end])?;
    let mut summary =
        transcript::SummaryBuilder::new(composer_model, needs_title);
    while let Some(row) = rows.next()? {
        let value = match row.get_ref(0)? {
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                crate::compat::json::from_slice(bytes)
                    .ok()
                    .filter(Value::is_object)
            }
            _ => None,
        };
        if let Some(bubble) = value {
            summary.push(&bubble);
        }
    }
    Ok(summary.finish())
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

fn request_composer(
    connection: &Connection,
    request: &str,
) -> crate::Result<Option<Value>> {
    for (key, data) in records(
        connection,
        "SELECT key, value FROM cursorDiskKV \
         WHERE key >= 'bubbleId:' AND key < 'bubbleId;' \
         AND instr(value, ?) > 0 ORDER BY rowid DESC",
        &[&request],
    )? {
        if data.is_some_and(|bubble| bubble["requestId"] == request) {
            return composer(connection, key.split(':').nth(1).unwrap_or(""));
        }
    }
    Ok(None)
}

fn composer_id(composer: &Value) -> Option<&str> {
    [&composer["id"], &composer["composerId"]]
        .into_iter()
        .map(text)
        .find(|id| !id.is_empty())
}

pub fn model(composer: &Value) -> Option<&str> {
    [&composer["modelConfig"]["modelName"], &composer["model"]]
        .into_iter()
        .map(text)
        .find(|model| !model.is_empty())
}

fn explicit_title(composer: &Value) -> Option<String> {
    [&composer["name"], &composer["title"]]
        .into_iter()
        .map(text)
        .find(|title| !title.is_empty())
        .and_then(title_line)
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
}
