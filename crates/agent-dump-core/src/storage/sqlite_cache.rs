use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub busy_timeout: Duration,
    pub cache_size: i64,
    pub empty_page_size: Option<u32>,
    pub schema_version: i64,
}

#[derive(Debug)]
pub enum OpenError {
    CreateParentDir {
        path: PathBuf,
        source: std::io::Error,
    },
    Sqlite(rusqlite::Error),
}

impl From<rusqlite::Error> for OpenError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

pub const fn is_corrupt_sqlite_error(error: &rusqlite::Error) -> bool {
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

pub fn remove_sqlite_files(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(sidecar));
    }
}

pub fn cache_path(filename: &str) -> crate::Result<PathBuf> {
    let root = match std::env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
    {
        Some(value) => PathBuf::from(value),
        None => crate::providers::files::environment_root("HOME", ".cache")?,
    };
    Ok(root.join("agent-dump").join(filename))
}

pub fn open(
    path: &Path,
    options: Options,
    mut schema_valid: impl FnMut(&Connection) -> rusqlite::Result<bool>,
    rebuild_schema: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<()>,
) -> Result<Connection, OpenError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| {
            OpenError::CreateParentDir {
                path: parent.to_owned(),
                source,
            }
        })?;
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
    connection.busy_timeout(options.busy_timeout)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            path,
            std::fs::Permissions::from_mode(0o600),
        );
    }
    connection.execute_batch(&format!(
        "PRAGMA synchronous = NORMAL; PRAGMA temp_store = MEMORY; PRAGMA \
         cache_size = {};",
        options.cache_size,
    ))?;
    let version: i64 =
        connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let journal_mode: String =
        connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    if version == options.schema_version
        && journal_mode.eq_ignore_ascii_case("wal")
        && schema_valid(&connection)?
    {
        return Ok(connection);
    }
    if let Some(page_size) = options.empty_page_size {
        let page_count: i64 =
            connection.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        if page_count == 0 {
            connection
                .execute_batch(&format!("PRAGMA page_size = {page_size};"))?;
        }
    }
    if !journal_mode.eq_ignore_ascii_case("wal") {
        let _: String =
            connection
                .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    }
    let transaction =
        connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 =
        transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != options.schema_version || !schema_valid(&transaction)? {
        rebuild_schema(&transaction)?;
    }
    transaction.commit()?;
    Ok(connection)
}
