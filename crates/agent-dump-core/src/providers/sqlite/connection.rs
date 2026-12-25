use rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub fn change_sources(path: &Path) -> Vec<std::path::PathBuf> {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    vec![path.to_owned(), wal.into()]
}

#[inline]
pub fn hash_bytes(bytes: &[u8]) -> u64 {
    const P1: u64 = 0x0000_0100_0000_01b3;
    let len = bytes.len() as u64;
    let mut h0: u64 = 0xcbf2_9ce4_8422_2325 ^ len;
    if bytes.len() >= 32 {
        let mut h1: u64 = 0x9e37_79b9_7f4a_7c15 ^ len;
        let mut h2: u64 = 0xbf58_476d_1ce4_e5b9 ^ len;
        let mut h3: u64 = 0x94d0_49bb_1331_11eb ^ len;
        let blocks = bytes.chunks_exact(32);
        let tail = blocks.remainder();
        for block in blocks {
            let w0 = u64::from_le_bytes(block[0..8].try_into().unwrap());
            let w1 = u64::from_le_bytes(block[8..16].try_into().unwrap());
            let w2 = u64::from_le_bytes(block[16..24].try_into().unwrap());
            let w3 = u64::from_le_bytes(block[24..32].try_into().unwrap());
            h0 = (h0 ^ w0).wrapping_mul(P1);
            h1 = (h1 ^ w1).wrapping_mul(P1);
            h2 = (h2 ^ w2).wrapping_mul(P1);
            h3 = (h3 ^ w3).wrapping_mul(P1);
            h0 ^= h0 >> 33;
            h1 ^= h1 >> 33;
            h2 ^= h2 >> 33;
            h3 ^= h3 >> 33;
        }
        h0 = (h0 ^ h1.rotate_left(13)).wrapping_mul(P1)
            ^ (h2.rotate_left(29) ^ h3.rotate_left(47));
        let chunks = tail.chunks_exact(8);
        let rem = chunks.remainder();
        for chunk in chunks {
            let word = u64::from_le_bytes(chunk.try_into().unwrap());
            h0 = (h0 ^ word).wrapping_mul(P1);
            h0 ^= h0 >> 33;
        }
        for &b in rem {
            h0 = (h0 ^ u64::from(b)).wrapping_mul(P1);
        }
    } else {
        let chunks = bytes.chunks_exact(8);
        let rem = chunks.remainder();
        for chunk in chunks {
            let word = u64::from_le_bytes(chunk.try_into().unwrap());
            h0 = (h0 ^ word).wrapping_mul(P1);
            h0 ^= h0 >> 33;
        }
        for &b in rem {
            h0 = (h0 ^ u64::from(b)).wrapping_mul(P1);
        }
    }
    h0 ^= h0 >> 30;
    h0 = h0.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h0 ^= h0 >> 27;
    h0 = h0.wrapping_mul(0x94d0_49bb_1331_11eb);
    h0 ^ (h0 >> 31)
}

#[derive(Clone, Copy, Default)]
pub struct ContentHash {
    count: u64,
    sum: u64,
    xor: u64,
}

impl ContentHash {
    #[inline]
    pub const fn mix(&mut self, value: u64) {
        self.count = self.count.wrapping_add(1);
        self.sum = self.sum.wrapping_add(value);
        self.xor ^= value.rotate_left(17);
    }

    #[inline]
    pub const fn merge(&mut self, count: u64, sum: u64, xor: u64) {
        self.count = self.count.wrapping_add(count);
        self.sum = self.sum.wrapping_add(sum);
        self.xor ^= xor;
    }

    #[inline]
    pub const fn tuple(self) -> (u64, u64, u64) {
        (self.count, self.sum, self.xor)
    }
}

#[derive(Clone, Copy)]
pub struct Hasher64(u64);

impl Default for Hasher64 {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher64 {
    #[inline]
    pub const fn write_u64(&mut self, value: u64) {
        self.0 = (self.0 ^ value).wrapping_mul(0x0000_0100_0000_01b3);
        self.0 ^= self.0 >> 33;
    }

    #[inline]
    pub const fn write_i64(&mut self, value: i64) {
        self.write_u64(value.cast_unsigned());
    }

    #[inline]
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_u64(hash_bytes(bytes));
    }

    #[inline]
    pub fn write_str(&mut self, value: &str) {
        self.write_bytes(value.as_bytes());
    }

    #[inline]
    pub fn write_value_ref(&mut self, value: ValueRef<'_>) {
        match value {
            ValueRef::Null => self.write_u64(0),
            ValueRef::Integer(n) => {
                self.write_u64(1);
                self.write_i64(n);
            }
            ValueRef::Real(n) => {
                self.write_u64(2);
                self.write_u64(n.to_bits());
            }
            ValueRef::Text(b) => {
                self.write_u64(3);
                self.write_bytes(b);
            }
            ValueRef::Blob(b) => {
                self.write_u64(4);
                self.write_bytes(b);
            }
        }
    }

    #[inline]
    pub const fn finish(self) -> u64 {
        let mut h = self.0;
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^ (h >> 31)
    }
}

pub fn connect(path: &Path) -> crate::Result<Connection> {
    let path = path.canonicalize()?;
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    connection.execute_batch(
        "PRAGMA query_only = ON; PRAGMA cache_size = -16000; PRAGMA temp_store = MEMORY; BEGIN",
    )?;
    Ok(connection)
}

type Identity = Option<(u64, u64)>;

#[cfg(unix)]
fn identity(path: &Path) -> Identity {
    use std::os::unix::fs::MetadataExt;
    path.metadata()
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

#[allow(
    clippy::unnecessary_wraps,
    reason = "Unix identities can be unavailable for removed databases"
)]
#[cfg(not(unix))]
const fn identity(_: &Path) -> Identity {
    Some((0, 0))
}

#[derive(Default)]
pub struct Readers(Mutex<Vec<(PathBuf, Identity, Connection)>>);

impl Readers {
    pub fn read<T>(
        &self,
        path: &Path,
        read: impl FnOnce(&Connection) -> crate::Result<T>,
    ) -> crate::Result<T> {
        let current = identity(path);
        let idle = {
            let mut idle = self.0.lock().unwrap();
            idle.retain(|(source, opened, _)| {
                source != path || (current.is_some() && *opened == current)
            });
            idle.iter()
                .position(|(source, _, _)| source == path)
                .map(|index| idle.swap_remove(index).2)
        };
        let connection = if let Some(connection) = idle {
            connection.execute_batch("BEGIN")?;
            connection
        } else {
            connect(path)?
        };
        let result = read(&connection);
        if connection.execute_batch("ROLLBACK").is_ok() {
            self.0
                .lock()
                .unwrap()
                .push((path.to_owned(), current, connection));
        }
        result
    }
}

pub fn has_table(connection: &Connection, name: &str) -> crate::Result<bool> {
    let mut stmt = connection.prepare(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)",
    )?;
    Ok(stmt.query_row([name], |row| row.get(0))?)
}

pub fn has_column(
    connection: &Connection,
    table: &str,
    name: &str,
) -> crate::Result<bool> {
    let mut stmt = connection.prepare(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name = ?)",
    )?;
    Ok(stmt.query_row([table, name], |row| row.get(0))?)
}

pub fn table_columns(
    connection: &Connection,
    table: &str,
) -> crate::Result<std::collections::HashSet<String>> {
    let mut stmt =
        connection.prepare("SELECT name FROM pragma_table_info(?)")?;
    let mut rows = stmt.query([table])?;
    let mut cols = std::collections::HashSet::new();
    while let Some(row) = rows.next()? {
        if let ValueRef::Text(b) = row.get_ref(0)? {
            cols.insert(std::str::from_utf8(b)?.to_owned());
        }
    }
    Ok(cols)
}

pub fn rows(
    connection: &Connection,
    sql: &str,
    parameters: &[&dyn rusqlite::ToSql],
) -> crate::Result<Vec<Value>> {
    let mut result = Vec::new();
    each_row(connection, sql, parameters, |row| {
        result.push(row);
        Ok(())
    })?;
    Ok(result)
}

pub fn each_row(
    connection: &Connection,
    sql: &str,
    parameters: &[&dyn rusqlite::ToSql],
    mut visit: impl FnMut(Value) -> crate::Result<()>,
) -> crate::Result<()> {
    let mut statement = connection.prepare(sql)?;
    let names: Vec<String> = statement.column_names().map(Into::into).collect();
    let mut rows = statement.query(parameters)?;
    while let Some(row) = rows.next()? {
        let mut record = Map::new();
        for (index, name) in names.iter().enumerate() {
            let value = match row.get_ref(index)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(value) => value.into(),
                ValueRef::Real(value) => {
                    crate::compat::json::float(value).into()
                }
                ValueRef::Text(value) => std::str::from_utf8(value)?.into(),
                ValueRef::Blob(bytes) => {
                    bytes.iter().copied().map(Value::from).collect()
                }
            };
            record.insert(name.clone(), value);
        }
        visit(record.into())?;
    }
    Ok(())
}

pub fn json_cell(value: &Value) -> crate::Result<Value> {
    match value {
        Value::String(text) => crate::compat::json::from_str(text),
        // A raw SQLite cell cannot contain an array; rows uses it only for BLOB bytes.
        Value::Array(bytes) => crate::compat::json::from_bytes(
            &bytes
                .iter()
                .map(|byte| {
                    u8::try_from(byte.as_u64().unwrap())
                        .expect("SQLite blob cells contain bytes")
                })
                .collect::<Vec<_>>(),
        ),
        _ => Err(crate::providers::error::ProviderError::Cause {
            kind: "TypeError",
            message: format!(
                "the JSON object must be str, bytes or bytearray, not {}",
                crate::compat::value::type_name(value)
            ),
        }
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reused_readers_see_new_commits_and_replaced_databases() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source.sqlite");
        let create = |path: &Path, body: &str| {
            let writer = Connection::open(path).unwrap();
            writer
                .execute_batch("CREATE TABLE messages (body TEXT)")
                .unwrap();
            writer
                .execute("INSERT INTO messages VALUES (?)", [body])
                .unwrap();
            writer
        };
        let writer = create(&path, "before");
        let readers = Readers::default();
        let read = || {
            readers
                .read(&path, |connection| {
                    rows(connection, "SELECT body FROM messages", &[])
                })
                .unwrap()[0]["body"]
                .clone()
        };
        assert_eq!(read(), "before");
        writer
            .execute("UPDATE messages SET body = 'after'", [])
            .unwrap();
        assert_eq!(read(), "after");
        drop(writer);
        // Windows cannot replace a database file that a reader keeps open.
        if cfg!(unix) {
            let replacement = directory.path().join("replacement.sqlite");
            drop(create(&replacement, "replaced"));
            std::fs::rename(&replacement, &path).unwrap();
            assert_eq!(read(), "replaced");
        }
    }
}
