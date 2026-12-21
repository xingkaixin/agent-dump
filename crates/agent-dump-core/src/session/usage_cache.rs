use crate::providers::contract::Provider;
use crate::session::Session;
use crate::session::cache::{SessionSignal, StatCache};
use crate::session::usage::SessionUsage;
use rusqlite::{Connection, OptionalExtension, Statement, params};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SCHEMA_VERSION: i64 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_millis(500);
const FINGERPRINT_VERSION: &str = "|usage_v1";

fn default_path() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(
            || crate::providers::files::environment_root("HOME", ".cache").ok(),
            |value| Some(PathBuf::from(value)),
        )?;
    Some(root.join("agent-dump/usage-cache.db"))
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
    let cols = table_columns(connection, "session_usage")?;
    let cols_ok = ["provider", "session_id", "fingerprint", "usage_json"]
        .iter()
        .all(|name| cols.iter().any(|(col, _)| col == name));
    let mut pks: Vec<(i64, &str)> = cols
        .iter()
        .filter(|(_, pk)| *pk != 0)
        .map(|(col, pk)| (*pk, col.as_str()))
        .collect();
    pks.sort_by_key(|(pk, _)| *pk);
    let pk_names: Vec<&str> = pks.into_iter().map(|(_, col)| col).collect();
    Ok(cols_ok && pk_names == ["provider", "session_id"])
}

struct RollbackGuard<'c>(&'c Connection);

impl Drop for RollbackGuard<'_> {
    fn drop(&mut self) {
        let _ = self.0.execute_batch("ROLLBACK");
    }
}

pub fn fingerprint_from_signal(signal_signature: &str) -> String {
    let mut sig = String::with_capacity(
        signal_signature.len() + FINGERPRINT_VERSION.len(),
    );
    sig.push_str(signal_signature);
    sig.push_str(FINGERPRINT_VERSION);
    sig
}

pub fn fingerprint(
    provider: &(impl Provider + ?Sized),
    session: &Session,
    stat_cache: &mut StatCache,
) -> String {
    let sig = SessionSignal::new_with_cache(provider, session, stat_cache)
        .signature();
    fingerprint_from_signal(&sig)
}

pub struct UsageCache {
    connection: Connection,
}

pub struct UsageCacheReader<'c> {
    stmt: Statement<'c>,
}

impl UsageCacheReader<'_> {
    pub fn get(
        &mut self,
        provider: &str,
        session_id: &str,
        expected_fingerprint: &str,
    ) -> Option<SessionUsage> {
        let row: Option<(String, String)> = self
            .stmt
            .query_row(params![provider, session_id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()
            .ok()?;
        let (stored_fp, usage_json) = row?;
        if stored_fp != expected_fingerprint {
            return None;
        }
        serde_json::from_str(&usage_json).ok()
    }
}

pub struct UsageCacheEntry {
    pub provider: String,
    pub session_id: String,
    pub fingerprint: String,
    pub usage: SessionUsage,
}

impl UsageCache {
    pub fn open() -> Option<Self> {
        let path = default_path()?;
        if crate::providers::registry::inside_source(&path).unwrap_or(true) {
            return None;
        }
        Self::at(&path)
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
            std::fs::create_dir_all(parent)
                .map_err(|_| rusqlite::Error::InvalidPath(parent.to_owned()))?;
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
            "PRAGMA synchronous = NORMAL; \
             PRAGMA temp_store = MEMORY; \
             PRAGMA cache_size = -8000;",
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
            transaction.execute_batch("DROP TABLE IF EXISTS session_usage;")?;
            transaction.execute_batch(concat!(
                "CREATE TABLE session_usage (\n",
                "    provider TEXT NOT NULL,\n",
                "    session_id TEXT NOT NULL,\n",
                "    fingerprint TEXT NOT NULL,\n",
                "    usage_json TEXT NOT NULL,\n",
                "    PRIMARY KEY (provider, session_id)\n",
                ");",
            ))?;
            transaction.execute_batch(&format!(
                "PRAGMA user_version = {SCHEMA_VERSION};"
            ))?;
        }
        transaction.commit()?;
        Ok(Self { connection })
    }

    pub fn with_reader<T>(
        &self,
        f: impl FnOnce(&mut UsageCacheReader<'_>) -> T,
    ) -> Option<T> {
        self.connection.execute_batch("BEGIN").ok()?;
        let _guard = RollbackGuard(&self.connection);
        let stmt = self
            .connection
            .prepare(
                "SELECT fingerprint, usage_json FROM session_usage \
                 WHERE provider = ?1 AND session_id = ?2",
            )
            .ok()?;
        let mut reader = UsageCacheReader { stmt };
        let result = f(&mut reader);
        drop(reader);
        Some(result)
    }

    pub fn put_batch(&mut self, entries: &[UsageCacheEntry]) {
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
                "INSERT OR REPLACE INTO session_usage \
                 (provider, session_id, fingerprint, usage_json) \
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for entry in entries {
                let Ok(json) = serde_json::to_string(&entry.usage) else {
                    continue;
                };
                stmt.execute(params![
                    entry.provider,
                    entry.session_id,
                    entry.fingerprint,
                    json
                ])?;
            }
            Ok(())
        })();
        if inserted.is_ok() {
            let _ = transaction.commit();
        }
    }

    pub fn clear_many(&mut self, providers: &[&str]) {
        if providers.is_empty() {
            return;
        }
        let Ok(transaction) = self.connection.transaction_with_behavior(
            rusqlite::TransactionBehavior::Immediate,
        ) else {
            return;
        };
        let deleted = (|| -> rusqlite::Result<()> {
            let mut stmt = transaction
                .prepare("DELETE FROM session_usage WHERE provider = ?1")?;
            for &provider in providers {
                stmt.execute(params![provider])?;
            }
            Ok(())
        })();
        if deleted.is_ok() {
            let _ = transaction.commit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::contract::{
        DiagnosticSink, Discovery, Lookup, Provider, Window,
    };
    use crate::session::timestamp::Timestamp;
    use crate::session::usage::UsageTotals;
    use crate::session::{SessionData, Stats};
    use std::collections::BTreeMap;

    struct StubProvider {
        root: PathBuf,
    }

    impl Provider for StubProvider {
        fn discover(
            &mut self,
            _window: Window,
            _diagnostics: &mut DiagnosticSink<'_>,
        ) -> crate::Result<Discovery> {
            Ok(Discovery::default())
        }

        fn find(
            &mut self,
            _id: &str,
            _diagnostics: &mut DiagnosticSink<'_>,
        ) -> crate::Result<Lookup> {
            Ok(Lookup::default())
        }

        fn read(
            &self,
            session: &Session,
            _zh: bool,
            _diagnostics: &mut DiagnosticSink<'_>,
        ) -> crate::Result<SessionData> {
            Ok(session.payload(Vec::new(), Stats::default()))
        }

        fn source_root(&self) -> &Path {
            &self.root
        }

        fn select_source(&mut self) -> crate::Result<Option<&Path>> {
            Ok(Some(&self.root))
        }

        fn search_roots(&self) -> crate::Result<Vec<(&'static str, PathBuf)>> {
            Ok(Vec::new())
        }
    }

    fn sample_usage(input: u64, cost: Option<f64>) -> SessionUsage {
        let totals = UsageTotals {
            input_tokens: input,
            output_tokens: 50,
            cache_read_tokens: 20,
            cache_write_tokens: 10,
            total_tokens: input + 50,
            recorded_cost_usd: cost,
        };
        let mut by_model = BTreeMap::new();
        by_model.insert("claude-sonnet-4".into(), totals.clone());
        SessionUsage { totals, by_model }
    }

    #[test]
    fn usage_cache_roundtrip_invalidation_and_provider_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s1.jsonl");
        std::fs::write(&file, "v1\n").unwrap();
        let cache_path = dir.path().join("cache/usage-cache.db");
        let provider = StubProvider {
            root: dir.path().to_path_buf(),
        };
        let ts = "2026-01-15T12:00:00Z".parse::<Timestamp>().unwrap();
        let session =
            Session::new("s1".into(), "Demo".into(), file.clone(), ts, ts);

        let mut stat_cache = StatCache::new();
        let fp1 = fingerprint(&provider, &session, &mut stat_cache);
        let usage = sample_usage(100, Some(0.025));

        let mut cache = UsageCache::at(&cache_path).unwrap();
        cache.put_batch(&[UsageCacheEntry {
            provider: "opencode".into(),
            session_id: "s1".into(),
            fingerprint: fp1.clone(),
            usage: usage.clone(),
        }]);

        // Hit on same provider + fingerprint
        let hit = cache
            .with_reader(|reader| reader.get("opencode", "s1", &fp1))
            .flatten();
        assert_eq!(hit, Some(usage));

        // Miss on different provider namespace
        let other_provider = cache
            .with_reader(|reader| reader.get("zcode", "s1", &fp1))
            .flatten();
        assert_eq!(other_provider, None);

        // Modifying source file changes fingerprint and invalidates cache
        std::fs::write(&file, "v2-modified-content\n").unwrap();
        let mut stat_cache2 = StatCache::new();
        let fp2 = fingerprint(&provider, &session, &mut stat_cache2);
        assert_ne!(fp1, fp2);
        let stale = cache
            .with_reader(|reader| reader.get("opencode", "s1", &fp2))
            .flatten();
        assert_eq!(stale, None);

        // Clearing provider removes entries
        cache.clear_many(&["opencode"]);
        let cleared = cache
            .with_reader(|reader| reader.get("opencode", "s1", &fp1))
            .flatten();
        assert_eq!(cleared, None);
    }

    #[test]
    fn corrupt_usage_cache_is_recreated_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let corrupt = dir.path().join("usage-cache.db");
        std::fs::write(&corrupt, b"not a sqlite database").unwrap();
        let cache = UsageCache::at(&corrupt);
        assert!(cache.is_some());
    }
}
