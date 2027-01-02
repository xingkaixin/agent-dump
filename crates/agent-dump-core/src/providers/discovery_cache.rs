use crate::providers::sqlite::connection::{connect, has_column};
use crate::session::Session;
use crate::storage::sqlite_cache::{self, OpenError};
use rusqlite::{Connection, OptionalExtension, Statement, params};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::BufRead;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const SCHEMA_VERSION: i64 = 2;
const BUSY_TIMEOUT: Duration = Duration::from_millis(500);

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

fn path_has_parent_dir(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

fn is_top_level_path(path: &Path) -> bool {
    path.parent().is_none_or(|parent| parent.parent().is_none())
}

fn inside_selected_sources(
    cache_path: &Path,
    source_paths: &[PathBuf],
) -> bool {
    let Ok(target) =
        crate::providers::registry::canonicalize_with_tail(cache_path)
    else {
        return true;
    };
    let Ok(abs_cache) = std::path::absolute(cache_path) else {
        return true;
    };

    let snapshot = crate::providers::registry::root_snapshot();
    if snapshot.cache_guard_failed {
        return true;
    }
    if snapshot.cache_guard_canonical.iter().any(|resolved| {
        crate::providers::registry::path_within(&target, resolved)
    }) {
        return true;
    }
    let owned_roots = &snapshot.owned_roots;

    let home = crate::providers::files::home()
        .ok()
        .and_then(|h| std::path::absolute(h).ok());
    let mut checked_parents: HashSet<&Path> =
        HashSet::with_capacity(source_paths.len().min(64));
    let mut checked_owned_ancestors: HashSet<PathBuf> = HashSet::new();
    let mut checked_orphan_ancestors: HashSet<PathBuf> = HashSet::new();
    let mut extra_roots: HashSet<PathBuf> = HashSet::new();
    let mut last_owned: Option<usize> = None;
    let mut owned_dirs_to_check: Vec<PathBuf> = Vec::new();

    for path in source_paths {
        let Some(parent) = path.parent() else {
            continue;
        };
        if !checked_parents.insert(parent) {
            continue;
        }
        let abs_parent: Cow<'_, Path> =
            if parent.is_absolute() && !path_has_parent_dir(parent) {
                Cow::Borrowed(parent)
            } else {
                let Ok(abs) = std::path::absolute(parent) else {
                    return true;
                };
                Cow::Owned(abs)
            };

        // Check if parent sits beneath a known provider root; if so, only
        // inspect symlinks strictly below that root so shared host/temp
        // symlinks above it (e.g. /tmp -> /private/tmp, symlinked $HOME)
        // never disable caching.
        let matched_idx = (!path_has_parent_dir(&abs_parent))
            .then(|| {
                if let Some(idx) = last_owned
                    && crate::providers::registry::path_within(
                        &abs_parent,
                        &owned_roots[idx].0,
                    )
                {
                    return Some(idx);
                }
                owned_roots.iter().position(|(root, _)| {
                    crate::providers::registry::path_within(&abs_parent, root)
                })
            })
            .flatten();

        if let Some(idx) = matched_idx {
            last_owned = Some(idx);
            let root_depth = owned_roots[idx].1;
            let parent_depth = abs_parent.components().count();
            let steps = parent_depth.saturating_sub(root_depth);
            for ancestor in abs_parent.ancestors().take(steps) {
                if ancestor.as_os_str().is_empty()
                    || !checked_owned_ancestors.insert(ancestor.to_owned())
                {
                    break;
                }
                owned_dirs_to_check.push(ancestor.to_owned());
            }
            continue;
        }

        extra_roots.insert(abs_parent.to_path_buf());
        for ancestor in abs_parent.ancestors() {
            if ancestor.as_os_str().is_empty()
                || is_top_level_path(ancestor)
                || home.as_deref().is_some_and(|h| {
                    crate::providers::registry::path_within(h, ancestor)
                })
                || !checked_orphan_ancestors.insert(ancestor.to_owned())
            {
                break;
            }
            if ancestor
                .symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_symlink())
                && !crate::providers::registry::path_within(
                    &abs_cache, ancestor,
                )
            {
                extra_roots.insert(ancestor.to_owned());
            }
        }
    }

    if owned_dirs_to_check.len() >= 256 {
        let _ = crate::parallel::ordered(
            &owned_dirs_to_check,
            |dir| {
                dir.symlink_metadata()
                    .is_ok_and(|meta| meta.file_type().is_symlink())
                    .then(|| dir.clone())
            },
            |maybe_link| {
                if let Some(link) = maybe_link {
                    extra_roots.insert(link);
                }
                Ok(())
            },
        );
    } else {
        for dir in owned_dirs_to_check {
            if dir
                .symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_symlink())
            {
                extra_roots.insert(dir);
            }
        }
    }

    for root in extra_roots {
        let Ok(resolved) =
            crate::providers::registry::canonicalize_with_tail(&root)
        else {
            return true;
        };
        if crate::providers::registry::path_within(&target, &resolved) {
            return true;
        }
    }
    false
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
    let cols_ok = ["provider", "path", "fingerprint", "session_json"]
        .iter()
        .all(|name| meta.iter().any(|(col, _)| col == name));
    let mut pks: Vec<(i64, &str)> = meta
        .iter()
        .filter(|(_, pk)| *pk != 0)
        .map(|(col, pk)| (*pk, col.as_str()))
        .collect();
    pks.sort_by_key(|(pk, _)| *pk);
    let pk_names: Vec<&str> = pks.into_iter().map(|(_, col)| col).collect();
    Ok(cols_ok && pk_names == ["provider", "path"])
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
    pub fn get(
        &mut self,
        provider: &str,
        key: &str,
        fingerprint: &str,
    ) -> Option<Session> {
        let row: Option<(String, String)> = self
            .stmt
            .query_row(params![provider, key], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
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
    pub fn open_for_paths(source_paths: &[PathBuf]) -> Option<Self> {
        let path = sqlite_cache::cache_path("discovery-cache.db").ok()?;
        Self::open_checked_for_paths(&path, source_paths)
    }

    fn open_checked_for_paths(
        path: &Path,
        source_paths: &[PathBuf],
    ) -> Option<Self> {
        // Never create directories or files inside any provider source tree,
        // including symlinked session directories.
        if inside_selected_sources(path, source_paths) {
            return None;
        }
        Self::at(path)
    }

    pub fn at(path: &Path) -> Option<Self> {
        match Self::open_connection(path) {
            Ok(cache) => Some(cache),
            Err(OpenError::Sqlite(error))
                if is_corrupt_sqlite_error(&error) && path.is_file() =>
            {
                remove_sqlite_files(path);
                Self::open_connection(path).ok()
            }
            Err(_) => None,
        }
    }

    fn open_connection(path: &Path) -> Result<Self, OpenError> {
        let connection = sqlite_cache::open(
            path,
            sqlite_cache::Options {
                busy_timeout: BUSY_TIMEOUT,
                cache_size: -8_000,
                empty_page_size: None,
                schema_version: SCHEMA_VERSION,
            },
            schema_valid,
            |transaction| {
                transaction.execute_batch(
                    "DROP TABLE IF EXISTS session_meta; DROP TABLE IF EXISTS \
                     cache_meta;",
                )?;
                transaction.execute_batch(concat!(
                    "CREATE TABLE session_meta (\n",
                    "    provider TEXT NOT NULL,\n",
                    "    path TEXT NOT NULL,\n",
                    "    fingerprint TEXT NOT NULL,\n",
                    "    session_json TEXT NOT NULL,\n",
                    "    PRIMARY KEY (provider, path)\n",
                    ");",
                ))?;
                transaction.execute_batch(&format!(
                    "PRAGMA user_version = {SCHEMA_VERSION};"
                ))
            },
        )?;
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
                "SELECT fingerprint, session_json FROM session_meta                  WHERE provider = ?1 AND path = ?2",
            )
            .ok()?;
        let mut reader = CacheReader { stmt };
        let result = f(&mut reader);
        drop(reader);
        Some(result)
    }

    pub fn put_batch(
        &mut self,
        provider: &str,
        entries: &[(String, String, String)],
    ) {
        if entries.is_empty() {
            return;
        }
        let Ok(transaction) = self.connection.transaction_with_behavior(
            rusqlite::TransactionBehavior::Immediate,
        ) else {
            return;
        };
        let inserted = (|| -> rusqlite::Result<()> {
            let mut stmt = transaction.prepare(
                "INSERT OR REPLACE INTO session_meta                  (provider, path, fingerprint, session_json)                  VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (path, fingerprint, session_json) in entries {
                stmt.execute(params![
                    provider,
                    path,
                    fingerprint,
                    session_json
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
enum SidecarMode {
    Stat,
    CodexIndex,
    ClaudeIndex,
    DroidRoot,
    AgSummary,
    AgHistory,
}

enum CodexIndexState {
    Missing,
    Invalid,
    Valid(HashMap<String, String>),
}

enum ClaudeIndexState {
    Missing,
    Invalid,
    Valid(HashMap<String, Option<String>>),
}

enum DroidRootState {
    Missing,
    Invalid,
    Valid(String),
}

enum AgSummaryState {
    Missing,
    Invalid,
    Valid(HashMap<String, String>),
}

enum AgHistoryState {
    Missing,
    Invalid,
    Valid(HashMap<String, String>),
}

pub struct CacheCandidate {
    pub key: String,
    pub fingerprint: String,
}

pub struct Fingerprinter {
    provider: &'static str,
    dir_stats: HashMap<PathBuf, StatState>,
    codex_index: Option<PathBuf>,
    codex_indices: HashMap<PathBuf, CodexIndexState>,
    claude_indices: HashMap<PathBuf, ClaudeIndexState>,
    droid_roots: HashMap<PathBuf, DroidRootState>,
    ag_summaries: HashMap<PathBuf, AgSummaryState>,
    ag_histories: HashMap<PathBuf, AgHistoryState>,
    antigravity_uncacheable: HashSet<(PathBuf, String)>,
    antigravity_uncacheable_dirs: HashSet<PathBuf>,
}

fn stat_from_metadata(metadata: &std::fs::Metadata) -> Option<StatState> {
    let mtime_ns =
        crate::storage::source_io::system_time_nanos(metadata.modified().ok()?);
    Some(StatState::Present {
        is_dir: metadata.is_dir(),
        mtime_ns,
        ctime_ns: crate::storage::source_io::changed_time(metadata),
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
    provider: &str,
    path: &Path,
    codex_index: Option<&Path>,
    out: &mut Vec<(&'static str, PathBuf, SidecarMode)>,
) {
    match provider {
        "antigravity-cli" => {
            for dir in antigravity_sidecar_dirs(path) {
                out.push((
                    "ag_sum",
                    dir.join("conversation_summaries.db"),
                    SidecarMode::AgSummary,
                ));
                out.push((
                    "ag_hist",
                    dir.join("history.jsonl"),
                    SidecarMode::AgHistory,
                ));
            }
        }
        "codex" => {
            for index in codex_index_paths(path, codex_index) {
                out.push(("codex_idx", index, SidecarMode::CodexIndex));
            }
        }
        "kimi" => {
            if let Some(owner) = ancestor_parent_of(path, "sessions", 4)
                .or_else(|| path.ancestors().nth(4).map(Path::to_owned))
            {
                out.push((
                    "kimi_json",
                    owner.join("kimi.json"),
                    SidecarMode::Stat,
                ));
                out.push((
                    "kimi_cfg",
                    owner.join("config.toml"),
                    SidecarMode::Stat,
                ));
                out.push((
                    "kimi_idx",
                    owner.join("session_index.jsonl"),
                    SidecarMode::Stat,
                ));
            }
        }
        "kimi-code" => {
            if let Some(owner) = ancestor_parent_of(path, "sessions", 6)
                .or_else(|| path.ancestors().nth(6).map(Path::to_owned))
            {
                out.push((
                    "kimi_idx",
                    owner.join("session_index.jsonl"),
                    SidecarMode::Stat,
                ));
            }
        }
        "claude" | "claudecode" | "qoder" | "qoder-cn" => {
            if let Some(parent) = path.parent() {
                let parent_index = parent.join("sessions-index.json");
                out.push((
                    "claude_idx",
                    parent_index.clone(),
                    SidecarMode::ClaudeIndex,
                ));
                if let Some(project) = claude_subagent_project(path) {
                    let project_index = project.join("sessions-index.json");
                    if project_index != parent_index {
                        out.push((
                            "claude_pidx",
                            project_index,
                            SidecarMode::ClaudeIndex,
                        ));
                    }
                }
            }
            if matches!(provider, "claude" | "claudecode")
                && let Some((sidecar, _)) =
                    crate::providers::claude::desktop_sidecar_path(path)
            {
                out.push(("claude_desk", sidecar, SidecarMode::Stat));
            }
        }
        "droid" => {
            if let Some(owner) = ancestor_parent_of(path, "sessions", 4)
                .or_else(|| ancestor_parent_of(path, "projects", 4))
                .or_else(|| {
                    path.parent().and_then(Path::parent).map(Path::to_owned)
                })
            {
                out.push((
                    "droid_root",
                    owner.join("settings.json"),
                    SidecarMode::DroidRoot,
                ));
            }
        }
        "gemini-cli" => {
            if let Some(project) = ancestor_parent_of(path, "chats", 4) {
                out.push((
                    "gemini_root",
                    project.join(".project_root"),
                    SidecarMode::Stat,
                ));
            }
        }
        _ => {}
    }
}

fn digest_hex(hasher: Sha256) -> String {
    let bytes = hasher.finalize();
    let mut out = String::with_capacity(32);
    for b in &bytes[..16] {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn hash_str(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

fn hash_opt_str(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        Some(text) => {
            hasher.update([1u8]);
            hash_str(hasher, text);
        }
        None => hasher.update([0u8]),
    }
}

fn str_digest(value: &str) -> String {
    let mut hasher = Sha256::new();
    hash_str(&mut hasher, value);
    digest_hex(hasher)
}

fn load_codex_index(path: &Path) -> CodexIndexState {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return CodexIndexState::Missing;
        }
        Err(_) => return CodexIndexState::Invalid,
    };
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    let mut entries = HashMap::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => return CodexIndexState::Invalid,
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Some(record) = crate::compat::json::from_slice_opt(&line)
            .filter(serde_json::Value::is_object)
        else {
            continue;
        };
        let id = crate::compat::value::text(&record["id"]);
        if !id.trim().is_empty()
            && let Some(title) = crate::providers::claude::title_line(
                crate::compat::value::text(&record["thread_name"]),
            )
        {
            entries.insert(id.to_owned(), title);
        }
    }
    CodexIndexState::Valid(entries)
}

fn load_claude_index(path: &Path) -> ClaudeIndexState {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ClaudeIndexState::Missing;
        }
        Err(_) => return ClaudeIndexState::Invalid,
    };
    let Some(value) = crate::compat::json::from_slice_opt(&bytes) else {
        return ClaudeIndexState::Invalid;
    };
    if !value.is_object()
        || value
            .get("entries")
            .is_some_and(|entries| !entries.is_array())
    {
        return ClaudeIndexState::Invalid;
    }
    let mut entries = HashMap::new();
    for entry in value["entries"].as_array().into_iter().flatten() {
        let id = crate::compat::value::text(&entry["sessionId"]);
        let summary = &entry["summary"];
        if id.trim().is_empty() || !(summary.is_null() || summary.is_string()) {
            return ClaudeIndexState::Invalid;
        }
        entries.insert(id.to_owned(), summary.as_str().map(str_digest));
    }
    ClaudeIndexState::Valid(entries)
}

fn load_droid_root(path: &Path) -> DroidRootState {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return DroidRootState::Missing;
        }
        Err(_) => return DroidRootState::Invalid,
    };
    let Some(value) = crate::compat::json::from_slice_opt(&bytes) else {
        return DroidRootState::Valid(String::new());
    };
    let mut models: Vec<(&str, &str)> = value["customModels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry["id"].as_str()?.trim();
            let model = entry["model"].as_str()?.trim();
            (!id.is_empty() && !model.is_empty()).then_some((id, model))
        })
        .collect();
    models.sort_unstable();
    let mut hasher = Sha256::new();
    for (id, model) in models {
        hash_str(&mut hasher, id);
        hash_str(&mut hasher, model);
    }
    DroidRootState::Valid(digest_hex(hasher))
}

fn load_antigravity_summaries(
    summaries_db: &Path,
    dir: &Path,
    uncacheable: &mut HashSet<(PathBuf, String)>,
    uncacheable_dirs: &mut HashSet<PathBuf>,
) -> AgSummaryState {
    match std::fs::metadata(summaries_db) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return AgSummaryState::Invalid,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return AgSummaryState::Missing;
        }
        Err(_) => {
            uncacheable_dirs.insert(dir.to_owned());
            return AgSummaryState::Invalid;
        }
    }
    let result = (|| -> crate::Result<HashMap<String, String>> {
        let connection = connect(summaries_db)?;
        let parent_col = if has_column(
            &connection,
            "conversation_summaries",
            "parent_conversation_id",
        )? {
            "parent_conversation_id"
        } else {
            "NULL"
        };
        let agent_col =
            if has_column(&connection, "conversation_summaries", "agent_name")?
            {
                "agent_name"
            } else {
                "NULL"
            };
        let sql = format!(
            "SELECT conversation_id, title, workspace_uris,              last_modified_time, {parent_col}, {agent_col}              FROM conversation_summaries"
        );
        let mut stmt = connection.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut digests = HashMap::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let title: Option<String> = row.get(1)?;
            let workspace_uris: Option<String> = row.get(2)?;
            let last_modified: Option<String> = row.get(3)?;
            let parent: Option<String> = row.get(4)?;
            let agent_name: Option<String> = row.get(5)?;
            if parent.as_deref().is_some_and(|p| !p.is_empty() && p != id) {
                let single_workspace = workspace_uris
                    .as_deref()
                    .and_then(|raw| {
                        serde_json::from_str::<Vec<String>>(raw).ok()
                    })
                    .is_some_and(|uris| {
                        uris.len() == 1
                            && url::Url::parse(&uris[0])
                                .ok()
                                .and_then(|url| url.to_file_path().ok())
                                .is_some_and(|p| !p.as_os_str().is_empty())
                    });
                if !single_workspace {
                    uncacheable.insert((dir.to_owned(), id.clone()));
                }
            }
            let mut hasher = Sha256::new();
            hash_opt_str(&mut hasher, title.as_deref());
            hash_opt_str(&mut hasher, workspace_uris.as_deref());
            hash_opt_str(&mut hasher, last_modified.as_deref());
            hash_opt_str(&mut hasher, parent.as_deref());
            hash_opt_str(&mut hasher, agent_name.as_deref());
            digests.insert(id, digest_hex(hasher));
        }
        Ok(digests)
    })();
    if let Ok(digests) = result {
        AgSummaryState::Valid(digests)
    } else {
        uncacheable_dirs.insert(dir.to_owned());
        AgSummaryState::Invalid
    }
}

fn load_antigravity_history(path: &Path) -> AgHistoryState {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return AgHistoryState::Missing;
        }
        Err(_) => return AgHistoryState::Invalid,
    };
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut line = String::new();
    let mut workspaces = HashMap::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => return AgHistoryState::Invalid,
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if let (Some(id), Some(workspace)) = (
            value["conversationId"].as_str().filter(|s| !s.is_empty()),
            value["workspace"].as_str().filter(|s| !s.is_empty()),
        ) {
            workspaces.insert(id.to_owned(), str_digest(workspace));
        }
    }
    AgHistoryState::Valid(workspaces)
}

fn is_uuid_like(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
}

fn codex_filename_ids(path: &Path) -> (String, Option<String>) {
    let primary = crate::providers::codex::rollout::id(path);
    if is_uuid_like(&primary) {
        return (primary, None);
    }
    let secondary = primary
        .rsplit_once('-')
        .map(|(_, tail)| tail.to_owned())
        .filter(|tail| !tail.is_empty());
    (primary, secondary)
}

fn claude_session_id(path: &Path, has_entries: bool) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    if claude_subagent_project(path).is_some() {
        if has_entries
            && let Ok(bytes) =
                std::fs::read(path.with_file_name(format!("{stem}.meta.json")))
            && let Some(meta) = crate::compat::json::from_slice_opt(&bytes)
            && let Some(agent_id) = meta["agentId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return agent_id.to_owned();
        }
        return stem.strip_prefix("agent-").unwrap_or(&stem).to_owned();
    }
    stem.into_owned()
}

impl Fingerprinter {
    pub fn prepare(provider: &'static str, paths: &[PathBuf]) -> Self {
        let codex_index = if provider == "codex" {
            crate::providers::files::environment_root("CODEX_HOME", ".codex")
                .ok()
                .map(|root| root.join("session_index.jsonl"))
        } else {
            None
        };
        let mut unique: HashMap<PathBuf, SidecarMode> = HashMap::new();
        let mut scratch = Vec::new();
        for path in paths {
            scratch.clear();
            dir_sidecars_for_path(
                provider,
                path,
                codex_index.as_deref(),
                &mut scratch,
            );
            for (_, sidecar, mode) in &scratch {
                unique.entry(sidecar.clone()).or_insert(*mode);
            }
        }
        let mut dir_stats = HashMap::new();
        let mut codex_indices = HashMap::new();
        let mut claude_indices = HashMap::new();
        let mut droid_roots = HashMap::new();
        let mut ag_summaries = HashMap::new();
        let mut ag_histories = HashMap::new();
        let mut antigravity_uncacheable = HashSet::new();
        let mut antigravity_uncacheable_dirs = HashSet::new();

        for (path, mode) in unique {
            match mode {
                SidecarMode::Stat => {
                    let state = if path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with("-wal"))
                    {
                        wal_stat_state(&path)
                    } else {
                        stat_state(&path)
                    };
                    dir_stats.insert(path, state);
                }
                SidecarMode::CodexIndex => {
                    let state = load_codex_index(&path);
                    codex_indices.insert(path, state);
                }
                SidecarMode::ClaudeIndex => {
                    let state = load_claude_index(&path);
                    claude_indices.insert(path, state);
                }
                SidecarMode::DroidRoot => {
                    let state = load_droid_root(&path);
                    droid_roots.insert(path, state);
                }
                SidecarMode::AgSummary => {
                    if let Some(dir) = path.parent() {
                        let state = load_antigravity_summaries(
                            &path,
                            dir,
                            &mut antigravity_uncacheable,
                            &mut antigravity_uncacheable_dirs,
                        );
                        ag_summaries.insert(path, state);
                    }
                }
                SidecarMode::AgHistory => {
                    let state = load_antigravity_history(&path);
                    ag_histories.insert(path, state);
                }
            }
        }
        Self {
            provider,
            dir_stats,
            codex_index,
            codex_indices,
            claude_indices,
            droid_roots,
            ag_summaries,
            ag_histories,
            antigravity_uncacheable,
            antigravity_uncacheable_dirs,
        }
    }

    pub fn fingerprint(
        &self,
        path: &Path,
        metadata: &std::fs::Metadata,
    ) -> Option<CacheCandidate> {
        if self.provider == "antigravity-cli" {
            let id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            for dir in antigravity_sidecar_dirs(path) {
                if self.antigravity_uncacheable_dirs.contains(&dir)
                    || (!id.is_empty()
                        && self
                            .antigravity_uncacheable
                            .contains(&(dir, id.to_owned())))
                {
                    return None;
                }
            }
        }
        let key = cache_key(path)?;
        let main_state = stat_from_metadata(metadata)?;
        let mut fp = String::with_capacity(128);
        if !append_stat(&mut fp, main_state) {
            return None;
        }

        match self.provider {
            "antigravity-cli" | "codex" => fp.push_str("|v4"),
            "grok" | "pi" | "claude" | "claudecode" | "qoder" | "qoder-cn"
            | "droid" => fp.push_str("|v3"),
            "minimax" => {}
            _ => fp.push_str("|v2"),
        }

        match self.provider {
            "antigravity-cli" => {
                let mut wal = path.as_os_str().to_owned();
                wal.push("-wal");
                fp.push_str("|wal:");
                if !append_stat(&mut fp, wal_stat_state(Path::new(&wal))) {
                    return None;
                }
            }
            "grok" => {
                fp.push_str("|upd:");
                if !append_stat(
                    &mut fp,
                    stat_state(&path.with_file_name("updates.jsonl")),
                ) {
                    return None;
                }
            }
            "kimi" => {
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
            }
            "kimi-code" => {
                if let Some(session_dir) = path.ancestors().nth(3) {
                    fp.push_str("|state:");
                    if !append_stat(
                        &mut fp,
                        stat_state(&session_dir.join("state.json")),
                    ) {
                        return None;
                    }
                }
            }
            "claude" | "claudecode" | "qoder" | "qoder-cn" => {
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
            }
            "droid" => {
                fp.push_str("|set:");
                if !append_stat(
                    &mut fp,
                    stat_state(&path.with_extension("settings.json")),
                ) {
                    return None;
                }
            }
            _ => {}
        }

        let mut dir_sidecars = Vec::new();
        dir_sidecars_for_path(
            self.provider,
            path,
            self.codex_index.as_deref(),
            &mut dir_sidecars,
        );
        let codex_ids =
            (self.provider == "codex").then(|| codex_filename_ids(path));
        let ag_id = (self.provider == "antigravity-cli").then(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
        });
        for (tag, sidecar, mode) in dir_sidecars {
            fp.push('|');
            fp.push_str(tag);
            fp.push(':');
            match mode {
                SidecarMode::Stat => {
                    let state = self
                        .dir_stats
                        .get(&sidecar)
                        .copied()
                        .unwrap_or_else(|| stat_state(&sidecar));
                    if !append_stat(&mut fp, state) {
                        return None;
                    }
                }
                SidecarMode::CodexIndex => {
                    match self.codex_indices.get(&sidecar)? {
                        CodexIndexState::Missing => fp.push('-'),
                        CodexIndexState::Invalid => return None,
                        CodexIndexState::Valid(entries) => {
                            let (primary, secondary) =
                                codex_ids.as_ref().unwrap();
                            let title = entries.get(primary).or_else(|| {
                                secondary.as_ref().and_then(|s| entries.get(s))
                            });
                            match title {
                                Some(title) => {
                                    fp.push_str(&str_digest(title));
                                }
                                None => fp.push('-'),
                            }
                        }
                    }
                }
                SidecarMode::ClaudeIndex => {
                    match self.claude_indices.get(&sidecar)? {
                        ClaudeIndexState::Missing => fp.push('-'),
                        ClaudeIndexState::Invalid => return None,
                        ClaudeIndexState::Valid(entries) => {
                            let sid =
                                claude_session_id(path, !entries.is_empty());
                            fp.push_str("e:");
                            match entries.get(&sid) {
                                Some(Some(digest)) => fp.push_str(digest),
                                Some(None) => fp.push_str("null"),
                                None => fp.push('-'),
                            }
                        }
                    }
                }
                SidecarMode::DroidRoot => {
                    match self.droid_roots.get(&sidecar)? {
                        DroidRootState::Missing => fp.push('-'),
                        DroidRootState::Invalid => return None,
                        DroidRootState::Valid(digest) => {
                            fp.push_str("m:");
                            fp.push_str(digest);
                        }
                    }
                }
                SidecarMode::AgSummary => {
                    match self.ag_summaries.get(&sidecar)? {
                        AgSummaryState::Missing => fp.push('-'),
                        AgSummaryState::Invalid => return None,
                        AgSummaryState::Valid(digests) => {
                            fp.push_str("p:");
                            let id = ag_id.unwrap_or_default();
                            match digests.get(id) {
                                Some(digest) => fp.push_str(digest),
                                None => fp.push('-'),
                            }
                        }
                    }
                }
                SidecarMode::AgHistory => {
                    match self.ag_histories.get(&sidecar)? {
                        AgHistoryState::Missing => fp.push('-'),
                        AgHistoryState::Invalid => return None,
                        AgHistoryState::Valid(workspaces) => {
                            fp.push_str("p:");
                            let id = ag_id.unwrap_or_default();
                            match workspaces.get(id) {
                                Some(digest) => fp.push_str(digest),
                                None => fp.push('-'),
                            }
                        }
                    }
                }
            }
        }

        Some(CacheCandidate {
            key,
            fingerprint: fp,
        })
    }

    pub fn is_hit_valid(&self, path: &Path, session: &Session) -> bool {
        if self.provider != "codex" {
            return true;
        }
        // If a rollout's internal payload.id differs from its filename, verify
        // its title against any entry keyed by session.id in session_index.jsonl.
        let (primary, secondary) = codex_filename_ids(path);
        if session.id == primary
            || secondary.as_deref() == Some(session.id.as_str())
        {
            return true;
        }
        for index in codex_index_paths(path, self.codex_index.as_deref()) {
            if let Some(CodexIndexState::Valid(entries)) =
                self.codex_indices.get(&index)
                && let Some(indexed_title) = entries.get(&session.id)
                && session.title != *indexed_title
            {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::contract::Window;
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
        std::fs::write(&file, "{}\n").unwrap();
        let cache_path = dir.path().join("cache/discovery-cache.db");
        let expected = sample_session(&file, "Initial Title");

        let scans = AtomicUsize::new(0);
        let mut parses = 0usize;
        let cold = files::discover_with_cache(
            "claude",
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
            "claude",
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

        let run = |provider: &'static str, path: &Path, label: &str| {
            let scans = AtomicUsize::new(0);
            let discovery = files::discover_with_cache(
                provider,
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

        // 1. Claude main file + .meta.json + sessions-index.json
        let claude_dir = dir.path().join("project");
        std::fs::create_dir_all(&claude_dir).unwrap();
        let jsonl = claude_dir.join("s1.jsonl");
        std::fs::write(&jsonl, "v1\n").unwrap();
        assert_eq!(run("claude", &jsonl, "v1").0, 1);
        assert_eq!(run("claude", &jsonl, "v1").0, 0);

        std::fs::write(&jsonl, "v2-longer\n").unwrap();
        let (count, sessions) = run("claude", &jsonl, "v2");
        assert_eq!(count, 1);
        assert_eq!(sessions[0].title, "v2");

        let meta = claude_dir.join("s1.meta.json");
        std::fs::write(&meta, r#"{"name":"agent"}"#).unwrap();
        let (count, sessions) = run("claude", &jsonl, "v3");
        assert_eq!(count, 1);
        assert_eq!(sessions[0].title, "v3");
        assert_eq!(run("claude", &jsonl, "v3").0, 0);

        let idx = claude_dir.join("sessions-index.json");
        std::fs::write(&idx, r#"{"entries":[]}"#).unwrap();
        let (count, sessions) = run("claude", &jsonl, "v4");
        assert_eq!(count, 1);
        assert_eq!(sessions[0].title, "v4");
        assert_eq!(run("claude", &jsonl, "v4").0, 0);

        // 2. Grok summary.json + updates.jsonl (+ |v3 version tag)
        let grok_dir = dir.path().join("grok/s1");
        std::fs::create_dir_all(&grok_dir).unwrap();
        let summary = grok_dir.join("summary.json");
        let updates = grok_dir.join("updates.jsonl");
        std::fs::write(&summary, "{}").unwrap();
        std::fs::write(&updates, "a\n").unwrap();
        let grok_fp =
            Fingerprinter::prepare("grok", std::slice::from_ref(&summary))
                .fingerprint(&summary, &std::fs::metadata(&summary).unwrap())
                .unwrap();
        assert!(grok_fp.fingerprint.contains("|v3|"));
        assert_eq!(run("grok", &summary, "g1").0, 1);
        assert_eq!(run("grok", &summary, "g1").0, 0);
        std::fs::write(&updates, "a\nb\n").unwrap();
        assert_eq!(run("grok", &summary, "g2").0, 1);

        // 3. Antigravity .db + -wal + conversation_summaries.db + history.jsonl
        let ag_root = dir.path().join("ag");
        let ag_conv = ag_root.join("conversations");
        std::fs::create_dir_all(&ag_conv).unwrap();
        let db = ag_conv.join("c1.db");
        std::fs::write(&db, "db").unwrap();
        assert_eq!(run("antigravity-cli", &db, "ag1").0, 1);
        assert_eq!(run("antigravity-cli", &db, "ag1").0, 0);
        std::fs::write(ag_conv.join("c1.db-wal"), "wal").unwrap();
        assert_eq!(run("antigravity-cli", &db, "ag2").0, 1);
        assert_eq!(run("antigravity-cli", &db, "ag2").0, 0);
        std::fs::write(ag_root.join("history.jsonl"), "{}\n").unwrap();
        assert_eq!(run("antigravity-cli", &db, "ag3").0, 1);
        assert_eq!(run("antigravity-cli", &db, "ag3").0, 0);

        // 4. Codex rollout + ancestor session_index.jsonl
        let codex_root = dir.path().join("codex");
        let rollout_dir = codex_root.join("sessions/2026/01/15");
        std::fs::create_dir_all(&rollout_dir).unwrap();
        let rollout = rollout_dir.join("rollout-2026-01-15-abc.jsonl");
        std::fs::write(&rollout, "{}\n").unwrap();
        assert_eq!(run("codex", &rollout, "cx1").0, 1);
        assert_eq!(run("codex", &rollout, "cx1").0, 0);
        std::fs::write(
            codex_root.join("session_index.jsonl"),
            r#"{"id":"abc","thread_name":"Title"}"#,
        )
        .unwrap();
        assert_eq!(run("codex", &rollout, "cx2").0, 1);
        assert_eq!(run("codex", &rollout, "cx2").0, 0);
    }

    #[test]
    fn kimi_code_wire_and_sidecar_modifications_invalidate_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache/discovery-cache.db");
        let kc_root = dir.path().join("kimi-code");
        let kc_sess = kc_root.join("sessions/hash/s1");
        let kc_sub_wire = kc_sess.join("agents/sub-1/wire.jsonl");
        std::fs::create_dir_all(kc_sub_wire.parent().unwrap()).unwrap();
        std::fs::write(kc_sess.join("state.json"), "{}").unwrap();
        std::fs::write(&kc_sub_wire, "{}\n").unwrap();

        let run = |label: &str| {
            let scans = AtomicUsize::new(0);
            let discovery = files::discover_with_cache(
                "kimi-code",
                SourceFiles {
                    paths: vec![kc_sub_wire.clone()],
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

        assert_eq!(run("kc1").0, 1);
        assert_eq!(run("kc1").0, 0);
        std::fs::write(kc_sess.join("state.json"), r#"{"title":"Renamed"}"#)
            .unwrap();
        assert_eq!(run("kc2").0, 1);
        assert_eq!(run("kc2").0, 0);
        std::fs::write(
            kc_root.join("session_index.jsonl"),
            r#"{"sessionDir":"/a","workDir":"/w"}"#,
        )
        .unwrap();
        assert_eq!(run("kc3").0, 1);
        assert_eq!(run("kc3").0, 0);
    }

    #[test]
    fn cache_entries_are_isolated_by_provider_namespace() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache/discovery-cache.db");
        let shared = dir.path().join("state.json");
        std::fs::write(&shared, "{}").unwrap();

        let kimi_code_session = sample_session(&shared, "From Kimi-Code");
        let first = files::discover_with_cache(
            "kimi-code",
            SourceFiles {
                paths: vec![shared.clone()],
                failures: Vec::new(),
            },
            Window::All,
            false,
            DiscoveryCache::at(&cache_path),
            |_| Ok(()),
            |_, (), _| Ok(Some(kimi_code_session.clone())),
        )
        .unwrap();
        assert_eq!(first.sessions, vec![kimi_code_session]);

        // Kimi reading the same path must not hit Kimi-Code's cached entry.
        let kimi_scans = AtomicUsize::new(0);
        let second = files::discover_with_cache(
            "kimi",
            SourceFiles {
                paths: vec![shared],
                failures: Vec::new(),
            },
            Window::All,
            false,
            DiscoveryCache::at(&cache_path),
            |_| {
                kimi_scans.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
            |_, (), _| Ok(None),
        )
        .unwrap();
        assert_eq!(kimi_scans.load(Ordering::Relaxed), 1);
        assert!(second.sessions.is_empty());
    }

    #[test]
    fn antigravity_multi_workspace_child_skips_cache_when_parent_may_change() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache/discovery-cache.db");
        let ag_root = dir.path().join("ag");
        let ag_conv = ag_root.join("conversations");
        std::fs::create_dir_all(&ag_conv).unwrap();

        let child_db = ag_conv.join("child.db");
        let web_uri_db = ag_conv.join("web_uri.db");
        let solo_db = ag_conv.join("solo.db");
        std::fs::write(&child_db, "db").unwrap();
        std::fs::write(&web_uri_db, "db").unwrap();
        std::fs::write(&solo_db, "db").unwrap();

        let ws1 = url::Url::from_file_path(dir.path().join("ws1"))
            .unwrap()
            .to_string();
        let ws2 = url::Url::from_file_path(dir.path().join("ws2"))
            .unwrap()
            .to_string();
        let child_uris = serde_json::to_string(&[&ws1, &ws2]).unwrap();
        let solo_uris = serde_json::to_string(&[&ws1]).unwrap();
        let summaries = ag_root.join("conversation_summaries.db");
        let conn = Connection::open(&summaries).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                workspace_uris TEXT,
                last_modified_time TEXT,
                parent_conversation_id TEXT
            );",
        )
        .unwrap();
        for (id, title, uris) in [
            ("child", "Child", child_uris.as_str()),
            ("web_uri", "Web", r#"["https://example.com/ws"]"#),
            ("solo", "Solo", solo_uris.as_str()),
        ] {
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, NULL, 'parent')",
                params![id, title, uris],
            )
            .unwrap();
        }
        drop(conn);

        let child_scans = AtomicUsize::new(0);
        let web_scans = AtomicUsize::new(0);
        let solo_scans = AtomicUsize::new(0);
        for _ in 0..2 {
            let discovery = files::discover_with_cache(
                "antigravity-cli",
                SourceFiles {
                    paths: vec![
                        child_db.clone(),
                        web_uri_db.clone(),
                        solo_db.clone(),
                    ],
                    failures: Vec::new(),
                },
                Window::All,
                false,
                DiscoveryCache::at(&cache_path),
                |path| {
                    if path == child_db {
                        child_scans.fetch_add(1, Ordering::Relaxed);
                    } else if path == web_uri_db {
                        web_scans.fetch_add(1, Ordering::Relaxed);
                    } else {
                        solo_scans.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(())
                },
                |p, (), _| Ok(Some(sample_session(p, "S"))),
            )
            .unwrap();
            assert_eq!(discovery.sessions.len(), 3);
        }
        assert_eq!(child_scans.load(Ordering::Relaxed), 2);
        assert_eq!(web_scans.load(Ordering::Relaxed), 2);
        assert_eq!(solo_scans.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn corrupt_unwritable_and_inside_source_cache_fall_back_silently() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s1.jsonl");
        std::fs::write(&file, "{}\n").unwrap();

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
            "claude",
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

        // Cache path inside a selected session or symlinked archive root
        // (even when files live under nested date subdirs) is refused without
        // creating directories or files.
        let real_archive = dir.path().join("external-archive");
        let nested = real_archive.join("2026/01/15");
        std::fs::create_dir_all(&nested).unwrap();
        let session_file = nested.join("rollout-2026-01-15-abc.jsonl");
        std::fs::write(&session_file, "{}\n").unwrap();

        #[cfg(unix)]
        let (linked_file, inside) = {
            let link_root = dir.path().join("codex-home");
            std::fs::create_dir_all(&link_root).unwrap();
            let linked_archive = link_root.join("archived_sessions");
            std::os::unix::fs::symlink(&real_archive, &linked_archive).unwrap();
            (
                linked_archive.join("2026/01/15/rollout-2026-01-15-abc.jsonl"),
                real_archive.join("agent-dump-test-never-create/cache.db"),
            )
        };
        #[cfg(not(unix))]
        let (linked_file, inside) = (
            session_file,
            nested.join("agent-dump-test-never-create/cache.db"),
        );
        assert!(
            DiscoveryCache::open_checked_for_paths(&inside, &[linked_file])
                .is_none()
        );
        assert!(!inside.parent().unwrap().exists());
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
                "claude",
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
        std::fs::write(&session_file, "{}\n").unwrap();
        let index = project.join("sessions-index.json");
        std::fs::write(&index, br#"{"entries": ["#).unwrap();

        let mut parses = 0usize;
        for _ in 0..2 {
            let discovery = files::discover_with_cache(
                "claude",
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
                "claude",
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

    #[cfg(unix)]
    #[test]
    fn symlinked_ancestor_allows_sibling_cache_but_blocks_source_tree() {
        let dir = tempfile::tempdir().unwrap();
        let real_root = dir.path().join("real-root");
        let sessions_dir = real_root.join("sessions/p1");
        let cache_dir = real_root.join("cache");
        std::fs::create_dir_all(&sessions_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        let session_file = sessions_dir.join("s1.jsonl");
        std::fs::write(&session_file, "{}\n").unwrap();

        let sym_root = dir.path().join("sym-root");
        std::os::unix::fs::symlink(&real_root, &sym_root).unwrap();
        let sym_session = sym_root.join("sessions/p1/s1.jsonl");
        let sym_cache = sym_root.join("cache/discovery-cache.db");

        // Shared symlinked ancestor above source and cache must allow caching.
        assert!(
            DiscoveryCache::open_checked_for_paths(
                &sym_cache,
                std::slice::from_ref(&sym_session),
            )
            .is_some()
        );

        // Cache placed inside the source directory itself must still be blocked.
        let inside_source = sym_root.join("sessions/p1/never-create/cache.db");
        assert!(
            DiscoveryCache::open_checked_for_paths(
                &inside_source,
                std::slice::from_ref(&sym_session),
            )
            .is_none()
        );
        assert!(!inside_source.parent().unwrap().exists());
    }

    #[test]
    fn claude_desktop_sidecar_modification_invalidates_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache/discovery-cache.db");
        let desk_ws = dir.path().join("desktop/org/ws");
        let desk_proj = desk_ws.join("local_abc/.claude/projects/-proj");
        std::fs::create_dir_all(&desk_proj).unwrap();
        let desk_jsonl = desk_proj.join("cli-1.jsonl");
        std::fs::write(&desk_jsonl, "d1\n").unwrap();
        let desk_sidecar = desk_ws.join("local_abc.json");
        std::fs::write(&desk_sidecar, r#"{"title":"Old"}"#).unwrap();

        let run = |label: &str| {
            let scans = AtomicUsize::new(0);
            let discovery = files::discover_with_cache(
                "claude",
                SourceFiles {
                    paths: vec![desk_jsonl.clone()],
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

        assert_eq!(run("old").0, 1);
        assert_eq!(run("old").0, 0);
        std::fs::write(&desk_sidecar, r#"{"title":"Renamed Title"}"#).unwrap();
        let (count, sessions) = run("renamed");
        assert_eq!(count, 1);
        assert_eq!(sessions[0].title, "renamed");
        assert_eq!(run("renamed").0, 0);
    }

    #[test]
    fn shared_sidecar_append_does_not_invalidate_unrelated_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache/discovery-cache.db");

        // 1. Codex session_index.jsonl append only invalidates affected session.
        let codex_root = dir.path().join("codex");
        let rollout_dir = codex_root.join("sessions/2026/01/15");
        std::fs::create_dir_all(&rollout_dir).unwrap();
        let r1 = rollout_dir.join(
            "rollout-2026-01-15T00-00-00-019c0000-0000-7000-8000-000000000001.jsonl",
        );
        let r2 = rollout_dir.join(
            "rollout-2026-01-15T00-00-01-019c0000-0000-7000-8000-000000000002.jsonl",
        );
        std::fs::write(&r1, "{}\n").unwrap();
        std::fs::write(&r2, "{}\n").unwrap();
        let codex_idx = codex_root.join("session_index.jsonl");
        std::fs::write(
            &codex_idx,
            r#"{"id":"019c0000-0000-7000-8000-000000000001","thread_name":"One"}"#,
        )
        .unwrap();

        let scan_many = |provider: &'static str, paths: &[PathBuf]| {
            let scans = AtomicUsize::new(0);
            let _ = files::discover_with_cache(
                provider,
                SourceFiles {
                    paths: paths.to_vec(),
                    failures: Vec::new(),
                },
                Window::All,
                false,
                DiscoveryCache::at(&cache_path),
                |_| {
                    scans.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                },
                |p, (), _| {
                    let mut s = sample_session(p, "One");
                    s.id = crate::providers::codex::rollout::id(p);
                    Ok(Some(s))
                },
            )
            .unwrap();
            scans.load(Ordering::Relaxed)
        };
        assert_eq!(scan_many("codex", &[r1.clone(), r2.clone()]), 2);
        assert_eq!(scan_many("codex", &[r1.clone(), r2.clone()]), 0);
        // Appending an entry for r2 leaves r1 cached (only 1 rescan).
        std::fs::write(
            &codex_idx,
            concat!(
                r#"{"id":"019c0000-0000-7000-8000-000000000001","thread_name":"One"}"#,
                "\n",
                r#"{"id":"019c0000-0000-7000-8000-000000000002","thread_name":"Two"}"#,
                "\n",
            ),
        )
        .unwrap();
        assert_eq!(scan_many("codex", &[r1, r2]), 1);

        // 2. Claude sessions-index.json append leaves existing sessions cached.
        let claude_dir = dir.path().join("claude/proj");
        std::fs::create_dir_all(&claude_dir).unwrap();
        let c1 = claude_dir.join("c1.jsonl");
        let c2 = claude_dir.join("c2.jsonl");
        std::fs::write(&c1, "{}\n").unwrap();
        std::fs::write(&c2, "{}\n").unwrap();
        let claude_idx = claude_dir.join("sessions-index.json");
        std::fs::write(
            &claude_idx,
            r#"{"entries":[{"sessionId":"c1","summary":"First"}]}"#,
        )
        .unwrap();
        assert_eq!(scan_many("claude", &[c1.clone(), c2.clone()]), 2);
        assert_eq!(scan_many("claude", &[c1.clone(), c2.clone()]), 0);
        std::fs::write(
            &claude_idx,
            r#"{"entries":[{"sessionId":"c1","summary":"First"},{"sessionId":"c2","summary":"Second"}]}"#,
        )
        .unwrap();
        assert_eq!(scan_many("claude", &[c1, c2]), 1);

        // 3. Droid root settings.json unrelated edit keeps all sessions cached.
        let droid_root = dir.path().join("factory");
        let droid_sess = droid_root.join("sessions/proj");
        std::fs::create_dir_all(&droid_sess).unwrap();
        let d1 = droid_sess.join("d1.jsonl");
        std::fs::write(&d1, "{}\n").unwrap();
        std::fs::write(
            droid_root.join("settings.json"),
            r#"{"theme":"dark","customModels":[{"id":"c","model":"m1"}]}"#,
        )
        .unwrap();
        assert_eq!(scan_many("droid", std::slice::from_ref(&d1)), 1);
        std::fs::write(
            droid_root.join("settings.json"),
            r#"{"theme":"light","customModels":[{"id":"c","model":"m1"}]}"#,
        )
        .unwrap();
        assert_eq!(scan_many("droid", std::slice::from_ref(&d1)), 0);
        std::fs::write(
            droid_root.join("settings.json"),
            r#"{"theme":"light","customModels":[{"id":"c","model":"m2"}]}"#,
        )
        .unwrap();
        assert_eq!(scan_many("droid", std::slice::from_ref(&d1)), 1);
    }
}
