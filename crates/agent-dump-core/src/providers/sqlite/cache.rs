use crate::providers::sqlite::connection::hash_bytes;
use crate::session::Session;
use crate::session::timestamp::Timestamp;
use crate::storage::sqlite_cache::{
    self, OpenError, is_corrupt_sqlite_error, remove_sqlite_files,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SCHEMA_VERSION: i64 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_millis(500);
const CACHE_FILENAME: &str = "sqlite-discovery-cache.db";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqliteFileSignature {
    pub core: String,
    pub full: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowScopeKind {
    All,
    Created,
    Updated,
}

impl WindowScopeKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Created => "created",
            Self::Updated => "updated",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SnapshotQuery {
    pub kind: WindowScopeKind,
    pub cutoff: i64,
    pub cutoff_is_ms: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedWorkspaceRow {
    pub stamp: String,
    pub directory: Option<String>,
    pub composer_ids: Vec<String>,
}

fn append_file_stat(out: &mut String, metadata: &std::fs::Metadata) -> bool {
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    let mtime_ns = crate::storage::source_io::system_time_nanos(modified);
    let ctime_ns = crate::storage::source_io::changed_time(metadata);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = write!(
            out,
            "{}:{}:{}:{mtime_ns}:",
            metadata.dev(),
            metadata.ino(),
            metadata.len()
        );
    }
    #[cfg(not(unix))]
    {
        let _ = write!(out, "0:0:{}:{mtime_ns}:", metadata.len());
    }
    if let Some(ctime) = ctime_ns {
        let _ = write!(out, "{ctime}");
    }
    true
}

fn read_prefix_hash(path: &Path, max_bytes: usize) -> Option<u64> {
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; max_bytes];
    let mut total = 0;
    while total < max_bytes {
        let read = file.read(&mut buf[total..]).ok()?;
        if read == 0 {
            break;
        }
        total += read;
    }
    Some(hash_bytes(&buf[..total]))
}

fn read_wal_hashes(path: &Path, len: u64) -> Option<(u64, u64)> {
    let mut file = File::open(path).ok()?;
    let head_len = usize::try_from(len.min(32)).unwrap_or(32);
    let mut head = [0u8; 32];
    file.read_exact(&mut head[..head_len]).ok()?;
    let head_hash = hash_bytes(&head[..head_len]);
    let tail_len = usize::try_from(len.min(64)).unwrap_or(64);
    let tail_offset = len.saturating_sub(tail_len as u64);
    file.seek(SeekFrom::Start(tail_offset)).ok()?;
    let mut tail = [0u8; 64];
    file.read_exact(&mut tail[..tail_len]).ok()?;
    let tail_hash = hash_bytes(&tail[..tail_len]);
    Some((head_hash, tail_hash))
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_owned();
    os.push(suffix);
    PathBuf::from(os)
}

pub fn file_stat_token(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut out = String::with_capacity(64);
    if !append_file_stat(&mut out, &metadata) {
        return None;
    }
    Some(out)
}

/// Signature covering the main DB stat + 100-byte header counters, any
/// non-empty WAL stat + header/tail bytes, and the 48-byte SHM WAL-index
/// header so uncheckpointed WAL commits and reused WAL frames invalidate
/// immediately even within the same filesystem timestamp tick.
pub fn database_signature(path: &Path) -> Option<SqliteFileSignature> {
    let db_meta = std::fs::metadata(path).ok()?;
    if !db_meta.is_file() {
        return None;
    }
    let db_hdr = read_prefix_hash(path, 100)?;
    let mut core = String::with_capacity(160);
    core.push_str("v1|db:");
    if !append_file_stat(&mut core, &db_meta) {
        return None;
    }
    let _ = write!(core, ":{db_hdr:016x}|wal:");

    let wal_path = sidecar_path(path, "-wal");
    let has_active_wal = match std::fs::metadata(&wal_path) {
        Ok(wal_meta) if wal_meta.is_file() && wal_meta.len() > 0 => {
            if !append_file_stat(&mut core, &wal_meta) {
                return None;
            }
            let (wh, wt) = read_wal_hashes(&wal_path, wal_meta.len())?;
            let _ = write!(core, ":{wh:016x}:{wt:016x}");
            true
        }
        Ok(wal_meta) if wal_meta.is_file() => {
            // Empty 0-byte WAL has zero frames; RO opens may bump its ctime.
            core.push('-');
            false
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            core.push('-');
            false
        }
        _ => return None,
    };

    let mut full = String::with_capacity(core.len() + 24);
    full.push_str(&core);
    full.push_str("|shm:");
    if has_active_wal {
        let shm_path = sidecar_path(path, "-shm");
        if let Some(shm_hdr) = read_shm_header_hash(&shm_path) {
            let _ = write!(full, "{shm_hdr:016x}");
        } else {
            full.push('-');
        }
    } else {
        full.push('-');
    }

    Some(SqliteFileSignature { core, full })
}

fn read_shm_header_hash(path: &Path) -> Option<u64> {
    let mut file = File::open(path).ok()?;
    let mut buf = [0u8; 48];
    file.read_exact(&mut buf).ok()?;
    Some(hash_bytes(&buf))
}

pub fn workspace_signature(dir: &Path) -> Option<SqliteFileSignature> {
    let json_token = file_stat_token(&dir.join("workspace.json"))?;
    let db_path = dir.join("state.vscdb");
    let (db_core, db_full) = match std::fs::metadata(&db_path) {
        Ok(meta) if meta.is_file() => {
            let sig = database_signature(&db_path)?;
            (sig.core, sig.full)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            ("-".to_owned(), "-".to_owned())
        }
        _ => return None,
    };
    Some(SqliteFileSignature {
        core: format!("ws1|{json_token}|{db_core}"),
        full: format!("ws1|{json_token}|{db_full}"),
    })
}

pub fn db_key(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if path.is_absolute() {
        return Some(text.to_owned());
    }
    let abs = std::path::absolute(path).ok()?;
    let abs_text = abs.to_str()?;
    Some(format!("{abs_text}|{text}"))
}

fn inside_source_paths(cache_path: &Path, source_paths: &[PathBuf]) -> bool {
    if crate::providers::registry::inside_source(cache_path).unwrap_or(true) {
        return true;
    }
    let Ok(target) =
        crate::providers::registry::canonicalize_with_tail(cache_path)
    else {
        return true;
    };
    for source in source_paths {
        let root = if source.is_dir() {
            source.as_path()
        } else if let Some(parent) = source.parent() {
            parent
        } else {
            continue;
        };
        let Ok(resolved) =
            crate::providers::registry::canonicalize_with_tail(root)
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
    let snaps = table_columns(connection, "provider_snapshots")?;
    let snaps_ok = [
        "provider",
        "db_key",
        "window_kind",
        "fingerprint",
        "cutoff_value",
        "has_parent_children",
        "has_epoch_timestamp",
        "sessions_json",
    ]
    .iter()
    .all(|name| snaps.iter().any(|(col, _)| col == name));
    let ws = table_columns(connection, "cursor_workspaces")?;
    let ws_ok = [
        "storage_root",
        "workspace_name",
        "stamp",
        "directory",
        "composer_ids_json",
    ]
    .iter()
    .all(|name| ws.iter().any(|(col, _)| col == name));
    let reqs = table_columns(connection, "cursor_requests")?;
    let reqs_ok = ["db_key", "fingerprint", "request_id", "composer_id"]
        .iter()
        .all(|name| reqs.iter().any(|(col, _)| col == name));
    Ok(snaps_ok && ws_ok && reqs_ok)
}

pub struct SqliteDiscoveryCache {
    connection: Connection,
}

impl SqliteDiscoveryCache {
    pub fn open_for_sources(source_paths: &[PathBuf]) -> Option<Self> {
        let path = sqlite_cache::cache_path(CACHE_FILENAME).ok()?;
        Self::open_checked_for_sources(&path, source_paths)
    }

    pub fn open_checked_for_sources(
        path: &Path,
        source_paths: &[PathBuf],
    ) -> Option<Self> {
        if inside_source_paths(path, source_paths) {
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
                    "DROP TABLE IF EXISTS provider_snapshots; \
                     DROP TABLE IF EXISTS cursor_workspaces; \
                     DROP TABLE IF EXISTS cursor_requests;",
                )?;
                transaction.execute_batch(concat!(
                    "CREATE TABLE provider_snapshots (\n",
                    "    provider TEXT NOT NULL,\n",
                    "    db_key TEXT NOT NULL,\n",
                    "    window_kind TEXT NOT NULL,\n",
                    "    fingerprint TEXT NOT NULL,\n",
                    "    cutoff_value INTEGER NOT NULL,\n",
                    "    has_parent_children INTEGER NOT NULL,\n",
                    "    has_epoch_timestamp INTEGER NOT NULL,\n",
                    "    sessions_json TEXT NOT NULL,\n",
                    "    PRIMARY KEY (provider, db_key, window_kind)\n",
                    ");\n",
                    "CREATE TABLE cursor_workspaces (\n",
                    "    storage_root TEXT NOT NULL,\n",
                    "    workspace_name TEXT NOT NULL,\n",
                    "    stamp TEXT NOT NULL,\n",
                    "    directory TEXT,\n",
                    "    composer_ids_json TEXT NOT NULL,\n",
                    "    PRIMARY KEY (storage_root, workspace_name)\n",
                    ");\n",
                    "CREATE TABLE cursor_requests (\n",
                    "    db_key TEXT NOT NULL,\n",
                    "    fingerprint TEXT NOT NULL,\n",
                    "    request_id TEXT NOT NULL,\n",
                    "    composer_id TEXT NOT NULL,\n",
                    "    PRIMARY KEY (db_key, request_id)\n",
                    ");\n",
                ))?;
                transaction.execute_batch(&format!(
                    "PRAGMA user_version = {SCHEMA_VERSION};"
                ))
            },
        )?;
        Ok(Self { connection })
    }

    pub fn get_snapshot(
        &self,
        provider: &str,
        key: &str,
        fingerprint: &str,
        query: SnapshotQuery,
    ) -> Option<Vec<Session>> {
        let candidates: &[WindowScopeKind] = match query.kind {
            WindowScopeKind::All => &[WindowScopeKind::All],
            WindowScopeKind::Created => {
                &[WindowScopeKind::Created, WindowScopeKind::All]
            }
            WindowScopeKind::Updated => {
                &[WindowScopeKind::Updated, WindowScopeKind::All]
            }
        };
        let mut stmt = self
            .connection
            .prepare(
                "SELECT fingerprint, cutoff_value, has_parent_children, \
                 has_epoch_timestamp, sessions_json \
                 FROM provider_snapshots \
                 WHERE provider = ?1 AND db_key = ?2 AND window_kind = ?3",
            )
            .ok()?;
        for &stored_kind in candidates {
            let row: Option<(String, i64, i64, i64, String)> = stmt
                .query_row(params![provider, key, stored_kind.as_str()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .optional()
                .ok()?;
            let Some((
                stored_fp,
                stored_cutoff,
                has_parent_children,
                has_epoch_ts,
                sessions_json,
            )) = row
            else {
                continue;
            };
            if stored_fp != fingerprint {
                continue;
            }
            if query.kind != WindowScopeKind::All {
                if stored_cutoff > query.cutoff {
                    continue;
                }
                if query.cutoff <= 0
                    && has_epoch_ts != 0
                    && (stored_kind == WindowScopeKind::All
                        || stored_cutoff != query.cutoff)
                {
                    continue;
                }
            }
            let Ok(mut sessions) =
                serde_json::from_str::<Vec<Session>>(&sessions_json)
            else {
                continue;
            };
            if query.kind != WindowScopeKind::All
                && (stored_kind == WindowScopeKind::All
                    || stored_cutoff < query.cutoff)
            {
                let before = sessions.len();
                sessions.retain(|s| {
                    let ts = match query.kind {
                        WindowScopeKind::Created => s.created_at,
                        WindowScopeKind::Updated => s.updated_at,
                        WindowScopeKind::All => unreachable!(),
                    };
                    let value = if query.cutoff_is_ms {
                        ts.as_millisecond()
                    } else {
                        ts.as_microsecond()
                    };
                    value >= query.cutoff
                });
                // Dropping a child session from a cached legacy snapshot would
                // change its parent's descendant-scoped fingerprint.
                if has_parent_children != 0 && sessions.len() < before {
                    continue;
                }
            }
            return Some(sessions);
        }
        None
    }

    pub fn put_snapshot(
        &mut self,
        provider: &str,
        key: &str,
        fingerprint: &str,
        query: SnapshotQuery,
        has_parent_children: bool,
        sessions: &[Session],
    ) {
        let Ok(sessions_json) = serde_json::to_string(sessions) else {
            return;
        };
        let has_epoch_ts = sessions.iter().any(|s| {
            s.created_at == Timestamp::UNIX_EPOCH
                || s.updated_at == Timestamp::UNIX_EPOCH
        });
        let Ok(transaction) = self.connection.transaction_with_behavior(
            rusqlite::TransactionBehavior::Immediate,
        ) else {
            return;
        };
        let ok = (|| -> rusqlite::Result<()> {
            if query.kind != WindowScopeKind::All {
                let existing: Option<(String, i64)> = transaction
                    .query_row(
                        "SELECT fingerprint, cutoff_value \
                         FROM provider_snapshots \
                         WHERE provider = ?1 AND db_key = ?2 \
                         AND window_kind = ?3",
                        params![provider, key, query.kind.as_str()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((fp, cutoff)) = existing
                    && fp == fingerprint
                    && cutoff < query.cutoff
                {
                    return Ok(());
                }
            }
            transaction.execute(
                "INSERT OR REPLACE INTO provider_snapshots \
                 (provider, db_key, window_kind, fingerprint, cutoff_value, \
                  has_parent_children, has_epoch_timestamp, sessions_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    provider,
                    key,
                    query.kind.as_str(),
                    fingerprint,
                    query.cutoff,
                    i64::from(has_parent_children),
                    i64::from(has_epoch_ts),
                    sessions_json,
                ],
            )?;
            Ok(())
        })();
        if ok.is_ok() {
            let _ = transaction.commit();
        }
    }

    pub fn load_cursor_workspaces(
        &self,
        storage_root: &str,
    ) -> HashMap<String, CachedWorkspaceRow> {
        let mut out = HashMap::new();
        let Ok(mut stmt) = self.connection.prepare(
            "SELECT workspace_name, stamp, directory, composer_ids_json \
             FROM cursor_workspaces WHERE storage_root = ?1",
        ) else {
            return out;
        };
        let Ok(mut rows) = stmt.query([storage_root]) else {
            return out;
        };
        while let Ok(Some(row)) = rows.next() {
            let Ok(name) = row.get::<_, String>(0) else {
                continue;
            };
            let Ok(stamp) = row.get::<_, String>(1) else {
                continue;
            };
            let Ok(directory) = row.get::<_, Option<String>>(2) else {
                continue;
            };
            let Ok(ids_json) = row.get::<_, String>(3) else {
                continue;
            };
            let Ok(composer_ids) =
                serde_json::from_str::<Vec<String>>(&ids_json)
            else {
                continue;
            };
            out.insert(
                name,
                CachedWorkspaceRow {
                    stamp,
                    directory,
                    composer_ids,
                },
            );
        }
        out
    }

    pub fn put_cursor_workspaces(
        &mut self,
        storage_root: &str,
        entries: &[(String, CachedWorkspaceRow)],
    ) {
        if entries.is_empty() {
            return;
        }
        let Ok(transaction) = self.connection.transaction_with_behavior(
            rusqlite::TransactionBehavior::Immediate,
        ) else {
            return;
        };
        let ok = (|| -> rusqlite::Result<()> {
            let mut stmt = transaction.prepare(
                "INSERT OR REPLACE INTO cursor_workspaces \
                 (storage_root, workspace_name, stamp, directory, \
                  composer_ids_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (name, row) in entries {
                let Ok(ids_json) = serde_json::to_string(&row.composer_ids)
                else {
                    continue;
                };
                stmt.execute(params![
                    storage_root,
                    name,
                    row.stamp,
                    row.directory,
                    ids_json,
                ])?;
            }
            Ok(())
        })();
        if ok.is_ok() {
            let _ = transaction.commit();
        }
    }

    pub fn get_cursor_request_composer(
        &self,
        key: &str,
        fingerprint: &str,
        request_id: &str,
    ) -> Option<String> {
        self.connection
            .query_row(
                "SELECT composer_id FROM cursor_requests \
                 WHERE db_key = ?1 AND request_id = ?2 AND fingerprint = ?3",
                params![key, request_id, fingerprint],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn put_cursor_requests_full(
        &mut self,
        key: &str,
        fingerprint: &str,
        mappings: &[(String, String)],
    ) {
        let Ok(transaction) = self.connection.transaction_with_behavior(
            rusqlite::TransactionBehavior::Immediate,
        ) else {
            return;
        };
        let ok = (|| -> rusqlite::Result<()> {
            transaction.execute(
                "DELETE FROM cursor_requests WHERE db_key = ?1",
                [key],
            )?;
            let mut stmt = transaction.prepare(
                "INSERT OR REPLACE INTO cursor_requests \
                 (db_key, fingerprint, request_id, composer_id) \
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (request_id, composer_id) in mappings {
                stmt.execute(params![
                    key,
                    fingerprint,
                    request_id,
                    composer_id
                ])?;
            }
            Ok(())
        })();
        if ok.is_ok() {
            let _ = transaction.commit();
        }
    }

    pub fn put_cursor_request_single(
        &mut self,
        key: &str,
        fingerprint: &str,
        request_id: &str,
        composer_id: &str,
    ) {
        let Ok(transaction) = self.connection.transaction_with_behavior(
            rusqlite::TransactionBehavior::Immediate,
        ) else {
            return;
        };
        let ok = transaction.execute(
            "INSERT OR REPLACE INTO cursor_requests \
             (db_key, fingerprint, request_id, composer_id) \
             VALUES (?1, ?2, ?3, ?4)",
            params![key, fingerprint, request_id, composer_id],
        );
        if ok.is_ok() {
            let _ = transaction.commit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_session(id: &str, created_ms: i64, updated_ms: i64) -> Session {
        let created = Timestamp::from_microsecond(created_ms * 1000).unwrap();
        let updated = Timestamp::from_microsecond(updated_ms * 1000).unwrap();
        Session::new(
            id.to_owned(),
            format!("Title {id}"),
            PathBuf::from("/tmp/source.db"),
            created,
            updated,
        )
    }

    #[test]
    fn database_signature_detects_wal_writes_checkpoint_reuse_and_replacement()
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("source.sqlite");
        let writer = Connection::open(&db).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE items (id INTEGER PRIMARY KEY, body TEXT);
                 INSERT INTO items VALUES (1, 'v1');",
            )
            .unwrap();

        let sig1 = database_signature(&db).unwrap();
        let ro = crate::providers::sqlite::connection::connect(&db).unwrap();
        let _: i64 = ro
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap();
        drop(ro);
        let sig_after_ro = database_signature(&db).unwrap();
        assert_eq!(sig1.core, sig_after_ro.core);
        assert_eq!(sig1.full, sig_after_ro.full);

        writer
            .execute("UPDATE items SET body = 'v2' WHERE id = 1", [])
            .unwrap();
        let sig2 = database_signature(&db).unwrap();
        assert_ne!(sig1.full, sig2.full);

        writer
            .execute_batch("PRAGMA wal_checkpoint(PASSIVE);")
            .unwrap();
        let sig_ckpt = database_signature(&db).unwrap();
        writer
            .execute("UPDATE items SET body = 'v3' WHERE id = 1", [])
            .unwrap();
        let sig3 = database_signature(&db).unwrap();
        assert_ne!(sig_ckpt.full, sig3.full);
        assert_ne!(sig2.full, sig3.full);
        drop(writer);

        #[cfg(unix)]
        {
            let replacement = dir.path().join("replacement.sqlite");
            let w2 = Connection::open(&replacement).unwrap();
            w2.execute_batch(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, body TEXT);
                 INSERT INTO items VALUES (1, 'v3');",
            )
            .unwrap();
            drop(w2);
            std::fs::rename(&replacement, &db).unwrap();
            let _ = std::fs::remove_file(sidecar_path(&db, "-wal"));
            let _ = std::fs::remove_file(sidecar_path(&db, "-shm"));
            let sig4 = database_signature(&db).unwrap();
            assert_ne!(sig3.full, sig4.full);
        }
    }

    #[test]
    fn snapshot_window_narrowing_widening_and_parent_guard_behave_safely() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.db");
        let mut cache = SqliteDiscoveryCache::at(&cache_path).unwrap();
        let sessions = vec![
            sample_session("new", 2_000_000, 2_000_000),
            sample_session("old", 1_000_000, 1_000_000),
        ];

        let q_wide = SnapshotQuery {
            kind: WindowScopeKind::Created,
            cutoff: 500_000,
            cutoff_is_ms: true,
        };
        cache.put_snapshot("opencode", "/db", "fp1", q_wide, false, &sessions);

        let q_narrow = SnapshotQuery {
            kind: WindowScopeKind::Created,
            cutoff: 1_500_000,
            cutoff_is_ms: true,
        };
        let hit = cache
            .get_snapshot("opencode", "/db", "fp1", q_narrow)
            .unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].id, "new");

        let q_wider = SnapshotQuery {
            kind: WindowScopeKind::Created,
            cutoff: 100_000,
            cutoff_is_ms: true,
        };
        assert!(
            cache
                .get_snapshot("opencode", "/db", "fp1", q_wider)
                .is_none()
        );

        assert!(
            cache
                .get_snapshot("opencode", "/db", "fp2", q_narrow)
                .is_none()
        );

        cache.put_snapshot(
            "opencode", "/legacy", "fp1", q_wide, true, &sessions,
        );
        assert!(
            cache
                .get_snapshot("opencode", "/legacy", "fp1", q_narrow)
                .is_none()
        );
        let exact = cache
            .get_snapshot("opencode", "/legacy", "fp1", q_wide)
            .unwrap();
        assert_eq!(exact.len(), 2);
    }

    #[test]
    fn corrupt_unwritable_and_inside_source_cache_fall_back_safely() {
        let dir = tempfile::tempdir().unwrap();
        let corrupt = dir.path().join("corrupt.db");
        std::fs::write(&corrupt, b"not a valid sqlite file").unwrap();
        let mut recovered = SqliteDiscoveryCache::at(&corrupt).unwrap();
        recovered.put_cursor_request_single("/db", "fp1", "req-1", "comp-1");
        assert_eq!(
            recovered.get_cursor_request_composer("/db", "fp1", "req-1"),
            Some("comp-1".to_owned())
        );

        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        assert!(SqliteDiscoveryCache::at(&blocker.join("cache.db")).is_none());

        let source_dir = dir.path().join("sources");
        std::fs::create_dir_all(&source_dir).unwrap();
        let db = source_dir.join("opencode.db");
        std::fs::write(&db, b"").unwrap();
        let inside = source_dir.join("nested/sqlite-discovery-cache.db");
        assert!(
            SqliteDiscoveryCache::open_checked_for_sources(&inside, &[db])
                .is_none()
        );
        assert!(!inside.parent().unwrap().exists());
    }
}
