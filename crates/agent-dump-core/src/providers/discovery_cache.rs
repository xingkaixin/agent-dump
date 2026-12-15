use crate::session::Session;
use rusqlite::{Connection, OptionalExtension, Statement, params};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const SCHEMA_VERSION: i64 = 1;
const DAY_SECONDS: f64 = 86_400.0;
const EXPIRY_SECONDS: f64 = 30.0 * DAY_SECONDS;
const BUSY_TIMEOUT: Duration = Duration::from_millis(500);

fn now() -> f64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0.0, |duration| duration.as_secs_f64())
}

fn default_path() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(
            || crate::providers::files::environment_root("HOME", ".cache").ok(),
            |value| Some(PathBuf::from(value)),
        )?;
    Some(root.join("agent-dump/discovery-cache.db"))
}

const fn is_corrupt_sqlite_error(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::NotADatabase
                    | rusqlite::ErrorCode::DatabaseCorrupt,
                ..
            },
            _,
        )
    )
}

fn remove_sqlite_files(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(sidecar));
    }
}

fn table_columns(
    connection: &Connection,
    table: &str,
) -> rusqlite::Result<Vec<(String, i64)>> {
    let mut stmt =
        connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |row| Ok((row.get(1)?, row.get(5)?)))?;
    rows.collect()
}

fn schema_valid(connection: &Connection) -> rusqlite::Result<bool> {
    let meta = table_columns(connection, "session_meta")?;
    let meta_ok = ["path", "fingerprint", "session_json", "last_seen_at"]
        .iter()
        .all(|name| meta.iter().any(|(col, _)| col == name))
        && meta
            .iter()
            .filter(|(_, pk)| *pk != 0)
            .map(|(col, _)| col.as_str())
            .collect::<Vec<_>>()
            == ["path"];
    if !meta_ok {
        return Ok(false);
    }
    let cache_meta = table_columns(connection, "cache_meta")?;
    let cache_meta_ok = ["key", "value"]
        .iter()
        .all(|name| cache_meta.iter().any(|(col, _)| col == name));
    Ok(cache_meta_ok)
}

fn last_cleanup_at(connection: &Connection) -> rusqlite::Result<Option<f64>> {
    connection
        .query_row(
            "SELECT value FROM cache_meta WHERE key = 'last_cleanup_at'",
            [],
            |row| row.get(0),
        )
        .optional()
}

fn run_expiry_cleanup(
    connection: &Connection,
    current: f64,
) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM session_meta WHERE last_seen_at < ?1",
        [current - EXPIRY_SECONDS],
    )?;
    connection.execute(
        "INSERT OR REPLACE INTO cache_meta (key, value) VALUES          ('last_cleanup_at', ?1)",
        [current],
    )?;
    Ok(())
}

struct RollbackGuard<'c>(&'c Connection);

impl Drop for RollbackGuard<'_> {
    fn drop(&mut self) {
        let _ = self.0.execute_batch("ROLLBACK");
    }
}

pub struct DiscoveryCache {
    connection: Connection,
}

pub struct CacheReader<'c> {
    stmt: Statement<'c>,
}

impl CacheReader<'_> {
    pub fn get(&mut self, key: &str, fingerprint: &str) -> Option<Session> {
        let row: Option<(String, String)> = self
            .stmt
            .query_row([key], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()
            .ok()?;
        let (stored_fp, session_json) = row?;
        if stored_fp != fingerprint {
            return None;
        }
        serde_json::from_str(&session_json).ok()
    }
}

impl DiscoveryCache {
    pub fn open() -> Option<Self> {
        let path = default_path()?;
        Self::open_checked(&path)
    }

    fn open_checked(path: &Path) -> Option<Self> {
        // Never create directories or files inside any provider source tree.
        if crate::providers::registry::inside_source(path).unwrap_or(true) {
            return None;
        }
        Self::at(path)
    }

    pub fn at(path: &Path) -> Option<Self> {
        match Self::open_connection(path) {
            Ok(cache) => Some(cache),
            Err(error) if is_corrupt_sqlite_error(&error) && path.is_file() => {
                remove_sqlite_files(path);
                Self::open_connection(path).ok()
            }
            Err(_) => None,
        }
    }

    fn open_connection(path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = path.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                return Err(rusqlite::Error::InvalidPath(parent.to_owned()));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    parent,
                    std::fs::Permissions::from_mode(0o700),
                );
            }
        }
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                path,
                std::fs::Permissions::from_mode(0o600),
            );
        }
        connection.execute_batch(
            "PRAGMA synchronous = NORMAL;              PRAGMA temp_store = MEMORY;              PRAGMA cache_size = -8000;",
        )?;
        let version: i64 =
            connection
                .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let journal_mode: String =
            connection
                .query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        if version == SCHEMA_VERSION
            && journal_mode.eq_ignore_ascii_case("wal")
            && schema_valid(&connection)?
        {
            let current = now();
            if last_cleanup_at(&connection)?
                .is_none_or(|ts| current - ts >= DAY_SECONDS)
                && let Ok(transaction) = connection.transaction_with_behavior(
                    rusqlite::TransactionBehavior::Immediate,
                )
            {
                if last_cleanup_at(&transaction)
                    .ok()
                    .flatten()
                    .is_none_or(|ts| current - ts >= DAY_SECONDS)
                {
                    let _ = run_expiry_cleanup(&transaction, current);
                }
                let _ = transaction.commit();
            }
            return Ok(Self { connection });
        }
        if !journal_mode.eq_ignore_ascii_case("wal") {
            let _: String = connection.query_row(
                "PRAGMA journal_mode = WAL",
                [],
                |row| row.get(0),
            )?;
        }
        let transaction = connection.transaction_with_behavior(
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let version: i64 =
            transaction
                .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version != SCHEMA_VERSION || !schema_valid(&transaction)? {
            transaction.execute_batch(
                "DROP TABLE IF EXISTS session_meta;                  DROP TABLE IF EXISTS cache_meta;",
            )?;
            transaction.execute_batch(concat!(
                "CREATE TABLE session_meta (
",
                "    path TEXT PRIMARY KEY,
",
                "    fingerprint TEXT NOT NULL,
",
                "    session_json TEXT NOT NULL,
",
                "    last_seen_at REAL NOT NULL
",
                ");
",
                "CREATE INDEX session_meta_last_seen_idx                  ON session_meta(last_seen_at);
",
                "CREATE TABLE cache_meta (
",
                "    key TEXT PRIMARY KEY,
",
                "    value REAL NOT NULL
",
                ");",
            ))?;
            transaction.execute(
                "INSERT OR REPLACE INTO cache_meta (key, value) VALUES                  ('last_cleanup_at', ?1)",
                [now()],
            )?;
            transaction.execute_batch(&format!(
                "PRAGMA user_version = {SCHEMA_VERSION};"
            ))?;
        }
        transaction.commit()?;
        Ok(Self { connection })
    }

    pub fn with_reader<T>(
        &self,
        f: impl FnOnce(&mut CacheReader<'_>) -> T,
    ) -> Option<T> {
        self.connection.execute_batch("BEGIN").ok()?;
        let _guard = RollbackGuard(&self.connection);
        let stmt = self
            .connection
            .prepare(
                "SELECT fingerprint, session_json FROM session_meta                  WHERE path = ?1",
            )
            .ok()?;
        let mut reader = CacheReader { stmt };
        let result = f(&mut reader);
        drop(reader);
        Some(result)
    }

    pub fn put_batch(&mut self, entries: &[(String, String, String)]) {
        if entries.is_empty() {
            return;
        }
        let Ok(transaction) = self.connection.transaction_with_behavior(
            rusqlite::TransactionBehavior::Immediate,
        ) else {
            return;
        };
        let current = now();
        let inserted = (|| -> rusqlite::Result<()> {
            let mut stmt = transaction.prepare(
                "INSERT OR REPLACE INTO session_meta                  (path, fingerprint, session_json, last_seen_at)                  VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (path, fingerprint, session_json) in entries {
                stmt.execute(params![
                    path,
                    fingerprint,
                    session_json,
                    current
                ])?;
            }
            Ok(())
        })();
        if inserted.is_ok() {
            let _ = transaction.commit();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatState {
    Missing,
    Present {
        is_dir: bool,
        mtime_ns: i128,
        ctime_ns: Option<i128>,
        size: u64,
    },
    Unreadable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TitleCacheKind {
    Claude,
    Codex,
}

pub struct CacheCandidate {
    pub key: String,
    pub fingerprint: String,
    title_caches: Vec<(TitleCacheKind, PathBuf)>,
}

pub struct Fingerprinter {
    dir_stats: HashMap<PathBuf, StatState>,
    codex_index: Option<PathBuf>,
    title_cache_valid: HashMap<PathBuf, bool>,
}

fn system_time_nanos(time: SystemTime) -> i128 {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(duration) => i128::try_from(duration.as_nanos())
            .expect("Duration nanoseconds fit in i128"),
        Err(error) => {
            -(i128::try_from(error.duration().as_nanos())
                .expect("Duration nanoseconds fit in i128"))
        }
    }
}

#[allow(
    clippy::unnecessary_wraps,
    reason = "The portable counterpart can lack creation timestamps"
)]
#[cfg(unix)]
fn changed_time(metadata: &std::fs::Metadata) -> Option<i128> {
    use std::os::unix::fs::MetadataExt;
    Some(
        i128::from(metadata.ctime()) * 1_000_000_000
            + i128::from(metadata.ctime_nsec()),
    )
}

#[cfg(not(unix))]
fn changed_time(metadata: &std::fs::Metadata) -> Option<i128> {
    metadata.created().ok().map(system_time_nanos)
}

fn stat_from_metadata(metadata: &std::fs::Metadata) -> Option<StatState> {
    let mtime_ns = system_time_nanos(metadata.modified().ok()?);
    Some(StatState::Present {
        is_dir: metadata.is_dir(),
        mtime_ns,
        ctime_ns: changed_time(metadata),
        size: metadata.len(),
    })
}

fn stat_state(path: &Path) -> StatState {
    match std::fs::metadata(path) {
        Ok(metadata) => {
            stat_from_metadata(&metadata).unwrap_or(StatState::Unreadable)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            StatState::Missing
        }
        Err(_) => StatState::Unreadable,
    }
}

// An empty 0-byte SQLite WAL file holds zero frames, and read-only SQLite
// connections can bump its ctime on open/close without changing any data.
fn wal_stat_state(path: &Path) -> StatState {
    match stat_state(path) {
        StatState::Present {
            is_dir: false,
            size: 0,
            ..
        } => StatState::Missing,
        other => other,
    }
}

fn append_stat(out: &mut String, state: StatState) -> bool {
    match state {
        StatState::Missing => {
            out.push('-');
            true
        }
        StatState::Present {
            is_dir,
            mtime_ns,
            ctime_ns,
            size,
        } => {
            let kind = if is_dir { 'd' } else { 'f' };
            let _ = write!(out, "{kind}:{mtime_ns}:");
            if let Some(ctime) = ctime_ns {
                let _ = write!(out, "{ctime}");
            }
            let _ = write!(out, ":{size}");
            true
        }
        StatState::Unreadable => false,
    }
}

fn cache_key(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if path.is_absolute() {
        return Some(text.to_owned());
    }
    let abs = std::path::absolute(path).ok()?;
    let abs_text = abs.to_str()?;
    Some(format!("{abs_text}|{text}"))
}

fn is_codex_rollout(file_name: &str) -> bool {
    file_name.starts_with("rollout-")
        && file_name
            .strip_suffix(".zst")
            .unwrap_or(file_name)
            .strip_suffix(".jsonl")
            .is_some()
}

fn ancestor_parent_of(
    path: &Path,
    dir_name: &str,
    max_depth: usize,
) -> Option<PathBuf> {
    let mut current = path.parent();
    for _ in 0..max_depth {
        let dir = current?;
        if dir.file_name().is_some_and(|name| name == dir_name) {
            return dir.parent().map(Path::to_owned);
        }
        current = dir.parent();
    }
    None
}

fn claude_subagent_project(path: &Path) -> Option<PathBuf> {
    let dir = path.parent()?;
    let subagents = if dir.file_name()? == "subagents" {
        dir
    } else {
        let workflows = dir.parent()?;
        let subagents = workflows.parent()?;
        if workflows.file_name()? == "workflows"
            && subagents.file_name()? == "subagents"
            && path.file_name()?.to_string_lossy().starts_with("agent-")
        {
            subagents
        } else {
            return None;
        }
    };
    subagents.parent()?.parent().map(Path::to_owned)
}

fn push_unique_path(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.contains(&path) {
        list.push(path);
    }
}

fn antigravity_sidecar_dirs(path: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(parent) = path.parent() {
        push_unique_path(&mut dirs, parent.to_owned());
        if let Some(grandparent) = parent.parent() {
            push_unique_path(&mut dirs, grandparent.to_owned());
        }
    }
    if let Some(owner) = ancestor_parent_of(path, "conversations", 6) {
        push_unique_path(&mut dirs, owner);
    }
    dirs
}

fn codex_index_paths(
    path: &Path,
    configured_index: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(owner) = ancestor_parent_of(path, "sessions", 6)
        .or_else(|| ancestor_parent_of(path, "archived_sessions", 6))
    {
        push_unique_path(&mut paths, owner.join("session_index.jsonl"));
    } else if let Some(parent) = path.parent() {
        push_unique_path(&mut paths, parent.join("session_index.jsonl"));
    }
    if let Some(index) = configured_index {
        push_unique_path(&mut paths, index.to_owned());
    }
    paths
}

fn dir_sidecars_for_path(
    path: &Path,
    codex_index: Option<&Path>,
    out: &mut Vec<(&'static str, PathBuf, Option<TitleCacheKind>)>,
) {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();

    if ext == "db" {
        for dir in antigravity_sidecar_dirs(path) {
            out.push(("ag_sum", dir.join("conversation_summaries.db"), None));
            out.push((
                "ag_sum_wal",
                dir.join("conversation_summaries.db-wal"),
                None,
            ));
            out.push(("ag_hist", dir.join("history.jsonl"), None));
        }
        return;
    }

    if is_codex_rollout(file_name) {
        for index in codex_index_paths(path, codex_index) {
            out.push(("codex_idx", index, Some(TitleCacheKind::Codex)));
        }
        return;
    }

    if matches!(file_name, "state.json" | "metadata.json") {
        if let Some(owner) = ancestor_parent_of(path, "sessions", 4)
            .or_else(|| path.ancestors().nth(4).map(Path::to_owned))
        {
            out.push(("kimi_json", owner.join("kimi.json"), None));
            out.push(("kimi_cfg", owner.join("config.toml"), None));
            out.push(("kimi_idx", owner.join("session_index.jsonl"), None));
        }
        return;
    }

    if ext == "jsonl" {
        if let Some(parent) = path.parent() {
            let parent_index = parent.join("sessions-index.json");
            out.push((
                "claude_idx",
                parent_index.clone(),
                Some(TitleCacheKind::Claude),
            ));
            if let Some(project) = claude_subagent_project(path) {
                let project_index = project.join("sessions-index.json");
                if project_index != parent_index {
                    out.push((
                        "claude_pidx",
                        project_index,
                        Some(TitleCacheKind::Claude),
                    ));
                }
            }
        }
        if let Some(owner) = ancestor_parent_of(path, "sessions", 4)
            .or_else(|| {
                path.parent().and_then(Path::parent).map(Path::to_owned)
            })
            .filter(|dir| {
                dir.file_name()
                    .is_some_and(|name| name == ".factory" || name == "droid")
            })
        {
            out.push(("droid_root", owner.join("settings.json"), None));
        }
        if let Some(project) = ancestor_parent_of(path, "chats", 4) {
            out.push(("gemini_root", project.join(".project_root"), None));
        }
        return;
    }

    if ext == "json"
        && file_name != "summary.json"
        && let Some(project) = ancestor_parent_of(path, "chats", 4)
    {
        out.push(("gemini_root", project.join(".project_root"), None));
    }
}

fn validate_claude_index(path: &Path) -> bool {
    let Ok(bytes) = crate::storage::source_io::read(path) else {
        return false;
    };
    let Ok(value) = crate::compat::json::from_slice(&bytes) else {
        return false;
    };
    if !value.is_object()
        || value
            .get("entries")
            .is_some_and(|entries| !entries.is_array())
    {
        return false;
    }
    for entry in value["entries"].as_array().into_iter().flatten() {
        let id = crate::compat::value::text(&entry["sessionId"]);
        let summary = &entry["summary"];
        if id.trim().is_empty() || !(summary.is_null() || summary.is_string()) {
            return false;
        }
    }
    true
}

fn validate_codex_index(path: &Path) -> bool {
    crate::storage::source_io::read(path).is_ok()
}

fn validate_title_cache(kind: TitleCacheKind, path: &Path) -> bool {
    match kind {
        TitleCacheKind::Claude => validate_claude_index(path),
        TitleCacheKind::Codex => validate_codex_index(path),
    }
}

impl Fingerprinter {
    pub fn prepare(paths: &[PathBuf]) -> Self {
        let has_codex = paths.iter().any(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_codex_rollout)
        });
        let codex_index = if has_codex {
            crate::providers::files::environment_root("CODEX_HOME", ".codex")
                .ok()
                .map(|root| root.join("session_index.jsonl"))
        } else {
            None
        };
        let mut unique = HashSet::new();
        let mut scratch = Vec::new();
        for path in paths {
            scratch.clear();
            dir_sidecars_for_path(path, codex_index.as_deref(), &mut scratch);
            for (_, sidecar, _) in &scratch {
                if !unique.contains(sidecar) {
                    unique.insert(sidecar.clone());
                }
            }
        }
        let dir_stats = unique
            .into_iter()
            .map(|path| {
                let state = if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with("-wal"))
                {
                    wal_stat_state(&path)
                } else {
                    stat_state(&path)
                };
                (path, state)
            })
            .collect();
        Self {
            dir_stats,
            codex_index,
            title_cache_valid: HashMap::new(),
        }
    }

    pub fn fingerprint(
        &self,
        path: &Path,
        metadata: &std::fs::Metadata,
    ) -> Option<CacheCandidate> {
        let key = cache_key(path)?;
        let main_state = stat_from_metadata(metadata)?;
        let mut fp = String::with_capacity(128);
        if !append_stat(&mut fp, main_state) {
            return None;
        }
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();

        if ext == "db" {
            let mut wal = path.as_os_str().to_owned();
            wal.push("-wal");
            fp.push_str("|wal:");
            if !append_stat(&mut fp, wal_stat_state(Path::new(&wal))) {
                return None;
            }
        } else if file_name == "summary.json" {
            fp.push_str("|upd:");
            if !append_stat(
                &mut fp,
                stat_state(&path.with_file_name("updates.jsonl")),
            ) {
                return None;
            }
        } else if matches!(file_name, "state.json" | "metadata.json") {
            fp.push_str("|ctx:");
            if !append_stat(
                &mut fp,
                stat_state(&path.with_file_name("context.jsonl")),
            ) {
                return None;
            }
            fp.push_str("|wire:");
            if !append_stat(
                &mut fp,
                stat_state(&path.with_file_name("wire.jsonl")),
            ) {
                return None;
            }
            if let Some(parent) = path.parent() {
                fp.push_str("|kcw:");
                if !append_stat(
                    &mut fp,
                    stat_state(&parent.join("agents/main/wire.jsonl")),
                ) {
                    return None;
                }
            }
        } else if ext == "jsonl" && !is_codex_rollout(file_name) {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                fp.push_str("|meta:");
                if !append_stat(
                    &mut fp,
                    stat_state(
                        &path.with_file_name(format!("{stem}.meta.json")),
                    ),
                ) {
                    return None;
                }
            }
            fp.push_str("|set:");
            if !append_stat(
                &mut fp,
                stat_state(&path.with_extension("settings.json")),
            ) {
                return None;
            }
        }

        let mut dir_sidecars = Vec::new();
        dir_sidecars_for_path(
            path,
            self.codex_index.as_deref(),
            &mut dir_sidecars,
        );
        let mut title_caches = Vec::new();
        for (tag, sidecar, title_kind) in dir_sidecars {
            let state =
                self.dir_stats.get(&sidecar).copied().unwrap_or_else(|| {
                    if tag == "ag_sum_wal" {
                        wal_stat_state(&sidecar)
                    } else {
                        stat_state(&sidecar)
                    }
                });
            fp.push('|');
            fp.push_str(tag);
            fp.push(':');
            if !append_stat(&mut fp, state) {
                return None;
            }
            if let Some(kind) = title_kind
                && matches!(state, StatState::Present { .. })
            {
                title_caches.push((kind, sidecar));
            }
        }

        Some(CacheCandidate {
            key,
            fingerprint: fp,
            title_caches,
        })
    }

    pub fn is_cacheable(&mut self, candidate: &CacheCandidate) -> bool {
        for (kind, path) in &candidate.title_caches {
            let valid = *self
                .title_cache_valid
                .entry(path.clone())
                .or_insert_with(|| validate_title_cache(*kind, path));
            if !valid {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::contract::{Provider, Window};
    use crate::providers::files::{self, SourceFiles};
    use crate::session::timestamp::Timestamp;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sample_session(path: &Path, title: &str) -> Session {
        let created =
            "2026-01-15T12:34:56.789012Z".parse::<Timestamp>().unwrap();
        let updated =
            "2026-01-15T13:00:00.000123Z".parse::<Timestamp>().unwrap();
        Session {
            id: "sess-1".into(),
            title: title.into(),
            created_at: created,
            updated_at: updated,
            source_path: path.to_owned(),
            directory: "/work/demo".into(),
            version: serde_json::json!("1.2.3"),
            model: "claude-sonnet-4".into(),
            project: Some("demo".into()),
            message_count: Some(42),
            subtargets: vec!["child-a".into(), "child-b".into()],
            source_metadata: serde_json::json!({
                "cwd": "/work/demo",
                "fallback_time": 1_768_478_400_000_i64,
                "nested": {"b": 2, "a": 1}
            }),
        }
    }

    #[test]
    fn timestamp_and_session_roundtrip_losslessly() {
        for raw in [
            "0001-01-01T00:00:00.000001Z",
            "1969-12-31T23:59:59.999999Z",
            "1970-01-01T00:00:00.000000Z",
            "2026-01-15T12:34:56.789012Z",
            "2500-06-15T08:09:10.654321Z",
        ] {
            let ts = raw.parse::<Timestamp>().unwrap();
            let encoded = serde_json::to_string(&ts).unwrap();
            let decoded: Timestamp = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, ts);
            assert_eq!(decoded.as_microsecond(), ts.as_microsecond());
        }

        let session = sample_session(Path::new("/tmp/a.jsonl"), "Hello");
        let encoded = serde_json::to_string(&session).unwrap();
        let decoded: Session = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, session);
    }

    #[test]
    fn cache_hit_skips_scan_and_parse_and_returns_identical_session() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s1.jsonl");
        std::fs::write(
            &file, "{}
",
        )
        .unwrap();
        let cache_path = dir.path().join("cache/discovery-cache.db");
        let expected = sample_session(&file, "Initial Title");

        let scans = AtomicUsize::new(0);
        let mut parses = 0usize;
        let cold = files::discover_with_cache(
            SourceFiles {
                paths: vec![file.clone()],
                failures: Vec::new(),
            },
            Window::All,
            true,
            DiscoveryCache::at(&cache_path),
            |_| {
                scans.fetch_add(1, Ordering::Relaxed);
                Ok("scanned")
            },
            |_, _, _| {
                parses += 1;
                Ok(Some(expected.clone()))
            },
        )
        .unwrap();
        assert_eq!(scans.load(Ordering::Relaxed), 1);
        assert_eq!(parses, 1);
        assert_eq!(cold.sessions, vec![expected.clone()]);

        let warm = files::discover_with_cache(
            SourceFiles {
                paths: vec![file],
                failures: Vec::new(),
            },
            Window::All,
            true,
            DiscoveryCache::at(&cache_path),
            |_| {
                scans.fetch_add(1, Ordering::Relaxed);
                Ok("scanned")
            },
            |_, _, _| {
                parses += 1;
                Ok(Some(expected.clone()))
            },
        )
        .unwrap();
        assert_eq!(scans.load(Ordering::Relaxed), 1);
        assert_eq!(parses, 1);
        assert_eq!(warm.sessions, vec![expected]);
    }

    #[test]
    fn file_and_sidecar_modifications_invalidate_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache/discovery-cache.db");

        // 1. Main file modification + .meta.json + sessions-index.json
        let claude_dir = dir.path().join("project");
        std::fs::create_dir_all(&claude_dir).unwrap();
        let jsonl = claude_dir.join("s1.jsonl");
        std::fs::write(
            &jsonl, "v1
",
        )
        .unwrap();

        let run = |path: &Path, label: &str| {
            let scans = AtomicUsize::new(0);
            let discovery = files::discover_with_cache(
                SourceFiles {
                    paths: vec![path.to_owned()],
                    failures: Vec::new(),
                },
                Window::All,
                false,
                DiscoveryCache::at(&cache_path),
                |_| {
                    scans.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                },
                |p, (), _| Ok(Some(sample_session(p, label))),
            )
            .unwrap();
            (scans.load(Ordering::Relaxed), discovery.sessions)
        };

        assert_eq!(run(&jsonl, "v1").0, 1);
        assert_eq!(run(&jsonl, "v1").0, 0);

        // Modify main file size
        std::fs::write(
            &jsonl,
            "v2-longer
",
        )
        .unwrap();
        let (count, sessions) = run(&jsonl, "v2");
        assert_eq!(count, 1);
        assert_eq!(sessions[0].title, "v2");

        // Create sibling .meta.json
        let meta = claude_dir.join("s1.meta.json");
        std::fs::write(&meta, r#"{"name":"agent"}"#).unwrap();
        let (count, sessions) = run(&jsonl, "v3");
        assert_eq!(count, 1);
        assert_eq!(sessions[0].title, "v3");
        assert_eq!(run(&jsonl, "v3").0, 0);

        // Create valid sessions-index.json
        let idx = claude_dir.join("sessions-index.json");
        std::fs::write(&idx, r#"{"entries":[]}"#).unwrap();
        let (count, sessions) = run(&jsonl, "v4");
        assert_eq!(count, 1);
        assert_eq!(sessions[0].title, "v4");
        assert_eq!(run(&jsonl, "v4").0, 0);

        // 2. Grok summary.json + updates.jsonl
        let grok_dir = dir.path().join("grok/s1");
        std::fs::create_dir_all(&grok_dir).unwrap();
        let summary = grok_dir.join("summary.json");
        let updates = grok_dir.join("updates.jsonl");
        std::fs::write(&summary, "{}").unwrap();
        std::fs::write(
            &updates, "a
",
        )
        .unwrap();
        assert_eq!(run(&summary, "g1").0, 1);
        assert_eq!(run(&summary, "g1").0, 0);
        std::fs::write(
            &updates, "a
b
",
        )
        .unwrap();
        assert_eq!(run(&summary, "g2").0, 1);

        // 3. Antigravity .db + -wal + conversation_summaries.db + history.jsonl
        let ag_root = dir.path().join("ag");
        let ag_conv = ag_root.join("conversations");
        std::fs::create_dir_all(&ag_conv).unwrap();
        let db = ag_conv.join("c1.db");
        std::fs::write(&db, "db").unwrap();
        assert_eq!(run(&db, "ag1").0, 1);
        assert_eq!(run(&db, "ag1").0, 0);
        std::fs::write(ag_conv.join("c1.db-wal"), "wal").unwrap();
        assert_eq!(run(&db, "ag2").0, 1);
        assert_eq!(run(&db, "ag2").0, 0);
        std::fs::write(
            ag_root.join("history.jsonl"),
            "{}
",
        )
        .unwrap();
        assert_eq!(run(&db, "ag3").0, 1);
        assert_eq!(run(&db, "ag3").0, 0);
        std::fs::write(ag_root.join("conversation_summaries.db"), "sum")
            .unwrap();
        assert_eq!(run(&db, "ag4").0, 1);

        // 4. Codex rollout + ancestor session_index.jsonl
        let codex_root = dir.path().join("codex");
        let rollout_dir = codex_root.join("sessions/2026/01/15");
        std::fs::create_dir_all(&rollout_dir).unwrap();
        let rollout = rollout_dir.join("rollout-2026-01-15-abc.jsonl");
        std::fs::write(
            &rollout, "{}
",
        )
        .unwrap();
        assert_eq!(run(&rollout, "cx1").0, 1);
        assert_eq!(run(&rollout, "cx1").0, 0);
        std::fs::write(
            codex_root.join("session_index.jsonl"),
            r#"{"id":"abc","thread_name":"Title"}"#,
        )
        .unwrap();
        assert_eq!(run(&rollout, "cx2").0, 1);
        assert_eq!(run(&rollout, "cx2").0, 0);
    }

    #[test]
    fn corrupt_unwritable_and_inside_source_cache_fall_back_silently() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s1.jsonl");
        std::fs::write(
            &file, "{}
",
        )
        .unwrap();

        // Corrupt DB is cleanly recreated and becomes usable.
        let corrupt = dir.path().join("corrupt.db");
        std::fs::write(&corrupt, b"not a sqlite database").unwrap();
        let cache = DiscoveryCache::at(&corrupt);
        assert!(cache.is_some());

        // Unwritable path (parent is an existing regular file) returns None
        // and discovery succeeds uncached.
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, b"x").unwrap();
        let unwritable = blocker.join("discovery-cache.db");
        assert!(DiscoveryCache::at(&unwritable).is_none());
        let expected = sample_session(&file, "Fallback");
        let discovery = files::discover_with_cache(
            SourceFiles {
                paths: vec![file],
                failures: Vec::new(),
            },
            Window::All,
            true,
            DiscoveryCache::at(&unwritable),
            |_| Ok(()),
            |_, (), _| Ok(Some(expected.clone())),
        )
        .unwrap();
        assert_eq!(discovery.sessions, vec![expected]);

        // Any path inside an existing provider source root is refused without
        // creating directories or files.
        let mut codex = crate::providers::codex::Codex::open().unwrap();
        if let Ok(Some(root)) = codex.select_source() {
            let inside = root.join("agent-dump-test-never-create/cache.db");
            assert!(DiscoveryCache::open_checked(&inside).is_none());
            assert!(!inside.parent().unwrap().exists());
        }
    }

    #[test]
    fn failed_and_empty_results_are_never_cached() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache/discovery-cache.db");
        let bad = dir.path().join("bad.jsonl");
        let empty = dir.path().join("empty.jsonl");
        std::fs::write(&bad, "bad").unwrap();
        std::fs::write(&empty, "").unwrap();

        let scans = AtomicUsize::new(0);
        for _ in 0..2 {
            let discovery = files::discover_with_cache(
                SourceFiles {
                    paths: vec![bad.clone(), empty.clone()],
                    failures: Vec::new(),
                },
                Window::All,
                false,
                DiscoveryCache::at(&cache_path),
                |path| {
                    scans.fetch_add(1, Ordering::Relaxed);
                    if path == bad {
                        Err("broken file".into())
                    } else {
                        Ok(())
                    }
                },
                |_, (), _| Ok(None),
            )
            .unwrap();
            assert!(discovery.sessions.is_empty());
            assert_eq!(discovery.failures.len(), 1);
        }
        assert_eq!(scans.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn corrupt_title_cache_skips_caching_so_parse_runs_again() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache/discovery-cache.db");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let session_file = project.join("s1.jsonl");
        std::fs::write(
            &session_file,
            "{}
",
        )
        .unwrap();
        let index = project.join("sessions-index.json");
        std::fs::write(&index, br#"{"entries": ["#).unwrap();

        let mut parses = 0usize;
        for _ in 0..2 {
            let discovery = files::discover_with_cache(
                SourceFiles {
                    paths: vec![session_file.clone()],
                    failures: Vec::new(),
                },
                Window::All,
                false,
                DiscoveryCache::at(&cache_path),
                |_| Ok(()),
                |p, (), _| {
                    parses += 1;
                    Ok(Some(sample_session(p, "Keep")))
                },
            )
            .unwrap();
            assert_eq!(discovery.sessions.len(), 1);
        }
        assert_eq!(parses, 2);

        // Once fixed, the next run populates the cache and the following hits.
        std::fs::write(&index, r#"{"entries":[]}"#).unwrap();
        for _ in 0..2 {
            let discovery = files::discover_with_cache(
                SourceFiles {
                    paths: vec![session_file.clone()],
                    failures: Vec::new(),
                },
                Window::All,
                false,
                DiscoveryCache::at(&cache_path),
                |_| Ok(()),
                |p, (), _| {
                    parses += 1;
                    Ok(Some(sample_session(p, "Keep")))
                },
            )
            .unwrap();
            assert_eq!(discovery.sessions.len(), 1);
        }
        assert_eq!(parses, 3);
    }
}
