mod transcript;

use crate::output::formats::OutputFormat;
use crate::providers::contract::{
    DiagnosticSink, Discovery, Lookup, Provider, SearchRoots, SessionFailure,
    Window, source_roots,
};
use crate::providers::error::ProviderError;
use crate::providers::files as file_sessions;
use crate::providers::sqlite::cache::{
    SnapshotQuery, SqliteDiscoveryCache, WindowScopeKind, database_signature,
    db_key,
};
use crate::providers::sqlite::connection::{
    Readers, change_sources, has_table,
};
use crate::session::timestamp::Timestamp;
use crate::session::usage::SessionUsage;
use crate::session::{Session, SessionData, epoch_seconds};
use rusqlite::{Connection, ToSql};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use transcript::{
    RELEVANT_EVENT_KINDS_SQL, SessionRow, decode_row_events,
    load_provider_names, primary_branches, project_session,
};

const PROVIDER_NAME: &str = "dim";

#[derive(Clone, Copy)]
enum Cutoff {
    Created(i64),
    Updated(i64),
}

struct CandidateRoot {
    label: &'static str,
    owner: PathBuf,
    database: PathBuf,
}

pub struct Dim {
    selected_owner: PathBuf,
    readers: Readers,
}

impl Dim {
    pub fn open() -> Self {
        let selected_owner = candidate_roots()
            .ok()
            .and_then(|roots| {
                roots
                    .iter()
                    .find(|root| root.database.exists())
                    .or_else(|| roots.first())
                    .map(|root| root.owner.clone())
            })
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            selected_owner,
            readers: Readers::default(),
        }
    }

    fn missing(&self, path: &Path) -> crate::Result<crate::Error> {
        Ok(ProviderError::missing(
            ["Dim session database is missing.", "Dim 会话数据库不存在。"],
            path,
            Vec::new(),
            source_roots(self)?,
            vec![
                [
                    "Confirm the Dim SQLite database is still on this machine.",
                    "确认 Dim SQLite 数据库仍在本地。",
                ],
                [
                    "Re-run `agent-dump --list` to check whether the session is still visible.",
                    "重新运行 `agent-dump --list` 检查该会话是否仍可见。",
                ],
            ],
        )
        .into())
    }

    fn with_database<T>(
        &self,
        path: &Path,
        read: impl FnOnce(&Connection) -> crate::Result<T>,
    ) -> crate::Result<T> {
        if !path.is_file() {
            return Err(self.missing(path)?);
        }
        self.readers.read(path, read)
    }
}

fn candidate_roots() -> crate::Result<Vec<CandidateRoot>> {
    if let Some(root) = file_sessions::environment_path("DIMCODE_HOME")? {
        if root.file_name() == Some(OsStr::new("dimcode.sqlite")) {
            let owner = root
                .parent()
                .map_or_else(|| root.clone(), Path::to_path_buf);
            return Ok(vec![CandidateRoot {
                label: "DIMCODE_HOME",
                owner,
                database: root,
            }]);
        }
        return Ok(vec![CandidateRoot {
            label: "DIMCODE_HOME/rust/dimcode.sqlite",
            owner: root.clone(),
            database: root.join("rust/dimcode.sqlite"),
        }]);
    }
    let home = file_sessions::home()?;
    Ok(vec![
        CandidateRoot {
            label: "Dim ~/.dimcode/rust/dimcode.sqlite",
            owner: home.join(".dimcode"),
            database: home.join(".dimcode/rust/dimcode.sqlite"),
        },
        CandidateRoot {
            label: "Dim ~/.dimcode-alpha/rust/dimcode.sqlite",
            owner: home.join(".dimcode-alpha"),
            database: home.join(".dimcode-alpha/rust/dimcode.sqlite"),
        },
        CandidateRoot {
            label: "Dim ~/.dimcode-nightly/rust/dimcode.sqlite",
            owner: home.join(".dimcode-nightly"),
            database: home.join(".dimcode-nightly/rust/dimcode.sqlite"),
        },
    ])
}

#[allow(
    clippy::cast_precision_loss,
    reason = "Epoch milliseconds fit within exact f64 range past year 200000"
)]
fn ms_to_timestamp(ms: i64) -> crate::Result<Timestamp> {
    epoch_seconds(ms as f64 / 1000.0)
        .ok_or_else(|| "Dim session timestamp is out of range".into())
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn load_session_rows(
    connection: &Connection,
    target_id: Option<&str>,
    cutoff: Option<Cutoff>,
) -> crate::Result<Vec<SessionRow>> {
    let has_meta = has_table(connection, "session_metadata")?;
    let has_catalog = has_table(connection, "session_catalog")?;
    let mut where_clause = String::new();
    let mut params_owned: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(id) = target_id {
        where_clause.push_str(" WHERE s.session_id = ?1");
        params_owned.push(rusqlite::types::Value::Text(id.to_owned()));
    } else if let Some(cutoff_mode) = cutoff {
        match cutoff_mode {
            Cutoff::Created(ms) => {
                where_clause.push_str(" WHERE s.created_at_ms >= ?1");
                params_owned.push(rusqlite::types::Value::Integer(ms));
            }
            Cutoff::Updated(ms) if has_catalog => {
                where_clause.push_str(
                    " WHERE COALESCE(c.updated_at_ms, s.created_at_ms) >= ?1",
                );
                params_owned.push(rusqlite::types::Value::Integer(ms));
            }
            Cutoff::Updated(_) => {}
        }
    }
    let sql = format!(
        "SELECT s.session_id, s.config, s.created_at_ms, s.leader_session_id, \
                {meta_cols}, {catalog_cols} \
         FROM agent_sessions s \
         {meta_join} \
         {catalog_join} \
         {where_clause} \
         ORDER BY s.session_id",
        meta_cols = if has_meta {
            "m.title, m.title_source"
        } else {
            "NULL AS title, NULL AS title_source"
        },
        catalog_cols = if has_catalog {
            "c.updated_at_ms, c.cwd"
        } else {
            "NULL AS updated_at_ms, NULL AS cwd"
        },
        meta_join = if has_meta {
            "LEFT JOIN session_metadata m ON m.session_id = s.session_id"
        } else {
            ""
        },
        catalog_join = if has_catalog {
            "LEFT JOIN session_catalog c ON c.session_id = s.session_id"
        } else {
            ""
        },
    );
    let params_ref: Vec<&dyn ToSql> =
        params_owned.iter().map(|v| v as &dyn ToSql).collect();
    let mut stmt = connection.prepare(&sql)?;
    let mut rows = stmt.query(params_ref.as_slice())?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(SessionRow {
            session_id: row.get(0)?,
            config: row.get(1)?,
            created_at_ms: row.get(2)?,
            leader_session_id: row.get(3)?,
            title: row.get(4)?,
            title_source: row.get(5)?,
            updated_at_ms: row.get(6)?,
            cwd: row.get(7)?,
        });
    }
    Ok(out)
}

fn load_children_by_leader(
    connection: &Connection,
    selected: Option<&HashSet<String>>,
) -> crate::Result<HashMap<String, Vec<String>>> {
    let mut stmt = connection.prepare(
        "SELECT leader_session_id, session_id FROM agent_sessions \
         WHERE leader_session_id IS NOT NULL AND leader_session_id <> '' \
           AND leader_session_id <> session_id \
         ORDER BY leader_session_id, session_id",
    )?;
    let mut rows = stmt.query([])?;
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    while let Some(row) = rows.next()? {
        let leader: String = row.get(0)?;
        if selected.is_some_and(|ids| !ids.contains(&leader)) {
            continue;
        }
        let child: String = row.get(1)?;
        children.entry(leader).or_default().push(child);
    }
    Ok(children)
}

fn load_fingerprints(
    connection: &Connection,
    db_path: &Path,
    selected: &HashSet<String>,
) -> crate::Result<HashMap<String, String>> {
    let has_meta = has_table(connection, "session_metadata")?;
    let has_catalog = has_table(connection, "session_catalog")?;
    let db_path_str = crate::storage::source_io::path_text(db_path);
    let ids: Vec<&str> = selected.iter().map(String::as_str).collect();
    let mut out = HashMap::with_capacity(ids.len());

    for chunk in ids.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let sql = format!(
            "SELECT s.session_id, s.config, s.created_at_ms, \
                    COALESCE(s.leader_session_id, ''), \
                    {meta_cols}, {catalog_cols}, \
                    COALESCE(e.event_count, 0), COALESCE(e.max_seq, 0), \
                    COALESCE(e.max_last_seq, 0), COALESCE(e.max_batch_end, 0), \
                    COALESCE(e.body_bytes, 0) \
             FROM agent_sessions s \
             {meta_join} \
             {catalog_join} \
             LEFT JOIN ( \
                 SELECT session_id, COUNT(*) AS event_count, \
                        MAX(sequence) AS max_seq, \
                        MAX(last_sequence) AS max_last_seq, \
                        MAX(batch_end) AS max_batch_end, \
                        SUM(LENGTH(body)) AS body_bytes \
                 FROM timeline_events \
                 WHERE session_id IN ({placeholders}) \
                   AND kind IN ({RELEVANT_EVENT_KINDS_SQL}) \
                 GROUP BY session_id \
             ) e ON e.session_id = s.session_id \
             WHERE s.session_id IN ({placeholders})",
            meta_cols = if has_meta {
                "COALESCE(m.revision, 0), COALESCE(m.title, ''), COALESCE(m.title_source, '')"
            } else {
                "0, '', ''"
            },
            catalog_cols = if has_catalog {
                "COALESCE(c.updated_at_ms, s.created_at_ms), COALESCE(c.cwd, '')"
            } else {
                "s.created_at_ms, ''"
            },
            meta_join = if has_meta {
                "LEFT JOIN session_metadata m ON m.session_id = s.session_id"
            } else {
                ""
            },
            catalog_join = if has_catalog {
                "LEFT JOIN session_catalog c ON c.session_id = s.session_id"
            } else {
                ""
            },
        );
        let mut all_params = Vec::with_capacity(params.len() * 2);
        all_params.extend_from_slice(&params);
        all_params.extend_from_slice(&params);

        let mut stmt = connection.prepare(&sql)?;
        let mut rows = stmt.query(all_params.as_slice())?;
        while let Some(row) = rows.next()? {
            let session_id: String = row.get(0)?;
            let config: String = row.get(1)?;
            let created_at_ms: i64 = row.get(2)?;
            let leader: String = row.get(3)?;
            let meta_rev: i64 = row.get(4)?;
            let meta_title: String = row.get(5)?;
            let meta_src: String = row.get(6)?;
            let updated_at_ms: i64 = row.get(7)?;
            let cwd: String = row.get(8)?;
            let event_count: i64 = row.get(9)?;
            let max_seq: i64 = row.get(10)?;
            let max_last_seq: i64 = row.get(11)?;
            let max_batch_end: i64 = row.get(12)?;
            let body_bytes: i64 = row.get(13)?;

            let mut hasher = Sha256::new();
            for field in [
                db_path_str.as_str(),
                &session_id,
                &config,
                &leader,
                &meta_title,
                &meta_src,
                &cwd,
            ] {
                hasher.update((field.len() as u64).to_le_bytes());
                hasher.update(field.as_bytes());
            }
            for number in [
                created_at_ms,
                meta_rev,
                updated_at_ms,
                event_count,
                max_seq,
                max_last_seq,
                max_batch_end,
                body_bytes,
            ] {
                hasher.update(number.to_le_bytes());
            }
            out.insert(session_id, hex_digest(&hasher.finalize()));
        }
    }
    Ok(out)
}

fn load_events_for_sessions(
    connection: &Connection,
    branches: &HashMap<String, String>,
    selected: &HashSet<String>,
) -> crate::Result<HashMap<String, Vec<Value>>> {
    let mut events_by_session: HashMap<String, Vec<Value>> =
        HashMap::with_capacity(selected.len());
    let ids: Vec<&str> = selected.iter().map(String::as_str).collect();
    for chunk in ids.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let sql = format!(
            "SELECT session_id, branch_id, body FROM timeline_events \
             WHERE session_id IN ({placeholders}) \
               AND kind IN ({RELEVANT_EVENT_KINDS_SQL}) \
             ORDER BY session_id, sequence"
        );
        let mut stmt = connection.prepare(&sql)?;
        let mut rows = stmt.query(params.as_slice())?;
        while let Some(row) = rows.next()? {
            let session_id: String = row.get(0)?;
            let branch_id: String = row.get(1)?;
            let expected =
                branches.get(&session_id).map_or("main", String::as_str);
            if branch_id != expected {
                continue;
            }
            let body: String = row.get(2)?;
            events_by_session
                .entry(session_id)
                .or_default()
                .extend(decode_row_events(&body));
        }
    }
    Ok(events_by_session)
}

fn scan_db(
    connection: &Connection,
    db_path: &Path,
    target_id: Option<&str>,
    cutoff: Option<Cutoff>,
) -> crate::Result<Vec<Session>> {
    if !has_table(connection, "agent_sessions")?
        || !has_table(connection, "timeline_events")?
    {
        return Ok(Vec::new());
    }
    let session_rows = load_session_rows(connection, target_id, cutoff)?;
    if session_rows.is_empty() {
        return Ok(Vec::new());
    }
    let selected: HashSet<String> = session_rows
        .iter()
        .map(|row| row.session_id.clone())
        .collect();
    let providers = load_provider_names(connection)?;
    let branches = primary_branches(connection, Some(&selected))?;
    let mut events_by_session =
        load_events_for_sessions(connection, &branches, &selected)?;
    let fingerprints = load_fingerprints(connection, db_path, &selected)?;
    let children_by_leader =
        load_children_by_leader(connection, Some(&selected))?;

    let mut sessions = Vec::with_capacity(session_rows.len());
    for row in &session_rows {
        let events = events_by_session
            .remove(&row.session_id)
            .unwrap_or_default();
        let Some(projected) = project_session(row, &events, &providers) else {
            continue;
        };
        if let Some(Cutoff::Updated(ms)) = cutoff
            && projected.updated_at_ms < ms
        {
            continue;
        }
        let created_at = ms_to_timestamp(projected.created_at_ms)?;
        let updated_at = ms_to_timestamp(projected.updated_at_ms)?;

        let mut subtarget_set: BTreeSet<String> =
            projected.subtargets.into_iter().collect();
        if let Some(children) = children_by_leader.get(&row.session_id) {
            subtarget_set.extend(children.iter().cloned());
        }

        let mut meta = serde_json::Map::new();
        if let Some(fp) = fingerprints.get(&row.session_id) {
            meta.insert("fingerprint".into(), json!(fp));
        }
        if let Some(parent) = &projected.parent_session_id {
            meta.insert("parent_session_id".into(), json!(parent));
        }
        let branch_id =
            branches.get(&row.session_id).map_or("main", String::as_str);
        meta.insert("branch_id".into(), json!(branch_id));

        sessions.push(Session {
            directory: projected.directory,
            model: projected.model,
            message_count: Some(projected.messages.len()),
            subtargets: subtarget_set.into_iter().collect(),
            source_metadata: Value::Object(meta),
            ..Session::new(
                row.session_id.clone(),
                projected.title,
                db_path.to_owned(),
                created_at,
                updated_at,
            )
        });
    }
    Ok(sessions)
}

fn read_session_from_db(
    connection: &Connection,
    session: &Session,
) -> crate::Result<SessionData> {
    if !has_table(connection, "agent_sessions")?
        || !has_table(connection, "timeline_events")?
    {
        return Err("Dim database is missing required session tables".into());
    }
    let session_rows = load_session_rows(connection, Some(&session.id), None)?;
    let Some(row) = session_rows.into_iter().next() else {
        return Err(format!(
            "Dim session not found in database: {}",
            session.id
        )
        .into());
    };
    let selected = HashSet::from([row.session_id.clone()]);
    let providers = load_provider_names(connection)?;
    let branches = primary_branches(connection, Some(&selected))?;
    let mut events_by_session =
        load_events_for_sessions(connection, &branches, &selected)?;
    let events = events_by_session
        .remove(&row.session_id)
        .unwrap_or_default();
    let Some(projected) = project_session(&row, &events, &providers) else {
        return Ok(
            session.payload(Vec::new(), crate::session::Stats::default())
        );
    };
    let mut data = session.payload(projected.messages, projected.stats);
    if let Some(parent) = projected.parent_session_id {
        data.extra
            .insert("parent_session_id".into(), Value::String(parent));
    }
    Ok(data)
}

fn should_replace_session(existing: &Session, candidate: &Session) -> bool {
    candidate.updated_at > existing.updated_at
        || (candidate.updated_at == existing.updated_at
            && candidate.source_path < existing.source_path)
}

impl Provider for Dim {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery> {
        let roots = candidate_roots()?;
        let existing: Vec<CandidateRoot> = roots
            .into_iter()
            .filter(|root| root.database.exists())
            .collect();
        if existing.is_empty() {
            return Ok(Discovery::default());
        }
        self.selected_owner.clone_from(&existing[0].owner);

        let cutoff = match window {
            Window::All => None,
            Window::Created(days) => Some(Cutoff::Created(
                Timestamp::days_ago(days)?.as_millisecond(),
            )),
            Window::Updated(days) => Some(Cutoff::Updated(
                Timestamp::days_ago(days)?.as_millisecond(),
            )),
        };
        let snap_query = match cutoff {
            None => SnapshotQuery {
                kind: WindowScopeKind::All,
                cutoff: i64::MIN,
                cutoff_is_ms: true,
            },
            Some(Cutoff::Created(ms)) => SnapshotQuery {
                kind: WindowScopeKind::Created,
                cutoff: ms,
                cutoff_is_ms: true,
            },
            Some(Cutoff::Updated(ms)) => SnapshotQuery {
                kind: WindowScopeKind::Updated,
                cutoff: ms,
                cutoff_is_ms: true,
            },
        };

        let db_paths: Vec<PathBuf> =
            existing.iter().map(|root| root.database.clone()).collect();
        let mut discovery_cache =
            SqliteDiscoveryCache::open_for_sources(&db_paths);

        let mut by_id: HashMap<String, Session> = HashMap::new();
        let mut failures: Vec<SessionFailure> = Vec::new();
        let mut any_succeeded = false;

        for root in &existing {
            let db_path = &root.database;
            let before_sig = database_signature(db_path);
            let key = db_key(db_path);
            if let (Some(sig), Some(key), Some(store)) =
                (&before_sig, &key, &discovery_cache)
                && let Some(cached) = store.get_snapshot(
                    PROVIDER_NAME,
                    key,
                    &sig.full,
                    snap_query,
                )
            {
                any_succeeded = true;
                for session in cached {
                    let replace = by_id.get(&session.id).is_none_or(|prev| {
                        should_replace_session(prev, &session)
                    });
                    if replace {
                        by_id.insert(session.id.clone(), session);
                    }
                }
                continue;
            }

            match self.with_database(db_path, |connection| {
                scan_db(connection, db_path, None, cutoff)
            }) {
                Ok(sessions) => {
                    any_succeeded = true;
                    if let (Some(before), Some(key), Some(store)) =
                        (&before_sig, &key, discovery_cache.as_mut())
                        && let Some(after) = database_signature(db_path)
                        && before.core == after.core
                    {
                        store.put_snapshot(
                            PROVIDER_NAME,
                            key,
                            &after.full,
                            snap_query,
                            false,
                            &sessions,
                        );
                    }
                    for session in sessions {
                        let replace =
                            by_id.get(&session.id).is_none_or(|prev| {
                                should_replace_session(prev, &session)
                            });
                        if replace {
                            by_id.insert(session.id.clone(), session);
                        }
                    }
                }
                Err(error) => {
                    failures.push(SessionFailure {
                        source: crate::storage::source_io::path_text(db_path),
                        error,
                    });
                }
            }
        }

        if !any_succeeded && !failures.is_empty() {
            return Err(failures.remove(0).error);
        }

        let mut sessions: Vec<Session> = by_id.into_values().collect();
        sessions.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(Discovery {
            available: any_succeeded,
            sessions,
            failures,
        })
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup> {
        let existing: Vec<CandidateRoot> = candidate_roots()?
            .into_iter()
            .filter(|root| root.database.exists())
            .collect();
        if existing.is_empty() {
            return Ok(Lookup::default());
        }
        self.selected_owner.clone_from(&existing[0].owner);

        let mut best: Option<Session> = None;
        let mut failures: Vec<SessionFailure> = Vec::new();
        for root in &existing {
            let db_path = &root.database;
            match self.with_database(db_path, |connection| {
                scan_db(connection, db_path, Some(id), None)
            }) {
                Ok(mut sessions) => {
                    if let Some(candidate) = sessions.pop()
                        && best.as_ref().is_none_or(|prev| {
                            should_replace_session(prev, &candidate)
                        })
                    {
                        best = Some(candidate);
                    }
                }
                Err(error) => {
                    failures.push(SessionFailure {
                        source: crate::storage::source_io::path_text(db_path),
                        error,
                    });
                }
            }
        }
        Ok(Lookup {
            session: best,
            failures,
        })
    }

    fn read(
        &self,
        session: &Session,
        _zh: bool,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        self.with_database(&session.source_path, |connection| {
            read_session_from_db(connection, session)
        })
    }

    fn read_usages_bulk(
        &self,
        sessions: &[&Session],
        _zh: bool,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> Option<Vec<crate::Result<SessionUsage>>> {
        if sessions.is_empty() {
            return Some(Vec::new());
        }
        let mut results: Vec<Option<crate::Result<SessionUsage>>> =
            (0..sessions.len()).map(|_| None).collect();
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
            let batch: Vec<&Session> =
                indices.iter().map(|&idx| sessions[idx]).collect();
            let outcome = self.with_database(path, |connection| {
                transcript::read_usages_bulk(connection, &batch)
            });
            match outcome {
                Ok(batch_results) => {
                    for (idx, res) in indices.into_iter().zip(batch_results) {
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

    fn search_roots(&self) -> crate::Result<SearchRoots> {
        Ok(candidate_roots()?
            .into_iter()
            .map(|root| (root.label, root.database))
            .collect())
    }

    fn protected_roots(&mut self) -> crate::Result<Vec<PathBuf>> {
        let mut roots = Vec::new();
        for candidate in candidate_roots()? {
            if candidate.database.exists() || candidate.owner.exists() {
                roots.push(candidate.owner);
            }
        }
        if let Some(first) = roots.first() {
            self.selected_owner.clone_from(first);
        }
        Ok(roots)
    }

    fn change_sources(&self, session: &Session) -> Vec<PathBuf> {
        change_sources(&session.source_path)
    }

    fn session_fingerprint(&self, session: &Session) -> Option<String> {
        session
            .source_metadata
            .get("fingerprint")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    fn source_root(&self) -> &Path {
        &self.selected_owner
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        let roots = candidate_roots()?;
        if let Some(found) = roots.into_iter().find(|r| r.database.is_file()) {
            self.selected_owner = found.owner;
            return Ok(Some(&self.selected_owner));
        }
        Ok(None)
    }

    fn supports_format(&self, format: OutputFormat) -> bool {
        format != OutputFormat::Raw
    }
}

#[cfg(test)]
mod tests;
