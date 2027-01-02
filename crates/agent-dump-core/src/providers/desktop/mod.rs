pub(super) mod cherry;
pub(super) mod deepchat;
pub(super) mod minimax;

use crate::output::formats::OutputFormat;
use crate::providers::contract::{Provider, Window};
use crate::providers::error::ProviderError;
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData};
use rusqlite::Connection;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
pub(super) enum Cutoff {
    Created(i64),
    Updated(i64),
}

#[derive(Clone, Copy)]
pub enum Kind {
    DeepChat,
    Cherry,
    MiniMax,
}

impl Kind {
    pub fn missing_source(
        self,
        path: &Path,
        id: Option<&str>,
        roots: Vec<String>,
    ) -> ProviderError {
        let summary = match self {
            Self::DeepChat => [
                "DeepChat session source is missing.",
                "DeepChat 会话数据源不存在。",
            ],
            Self::Cherry => [
                "Cherry Studio session source is missing.",
                "Cherry Studio 会话数据源不存在。",
            ],
            Self::MiniMax => [
                "MiniMax Code session source is missing.",
                "MiniMax Code 会话数据源不存在。",
            ],
        };
        ProviderError::missing(
            summary,
            path,
            id.map(|id| format!("session id: {id}"))
                .into_iter()
                .collect(),
            roots,
            Vec::new(),
        )
    }
}

pub struct Desktop {
    kind: Kind,
    database: PathBuf,
    search_roots: crate::providers::contract::SourceResolver,
    readers: crate::providers::sqlite::connection::Readers,
}

impl Desktop {
    pub fn open(kind: Kind) -> Self {
        Self {
            kind,
            database: PathBuf::from("."),
            search_roots: Box::new(move || search_roots(kind)),
            readers: crate::providers::sqlite::connection::Readers::default(),
        }
    }

    fn select_database(&mut self) -> crate::Result<bool> {
        let roots = (self.search_roots)()?;
        if let Some((_, path)) =
            roots.into_iter().find(|(_, path)| path.exists())
        {
            self.database = path;
            return Ok(true);
        }
        Ok(false)
    }

    fn sessions(
        &self,
        connection: &Connection,
        id: Option<&str>,
        cutoff: Option<Cutoff>,
    ) -> crate::Result<crate::providers::contract::Discovery> {
        match self.kind {
            Kind::DeepChat => crate::providers::desktop::deepchat::sessions(
                connection,
                &self.database,
                id,
                cutoff,
            )
            .map(crate::providers::contract::Discovery::available),
            Kind::Cherry => crate::providers::desktop::cherry::sessions(
                connection,
                &self.database,
                id,
                cutoff,
            ),
            Kind::MiniMax => crate::providers::desktop::minimax::sessions(
                connection,
                &self.database,
                id,
                cutoff,
            ),
        }
    }

    fn with_database<T>(
        &self,
        path: &Path,
        read: impl FnOnce(&Connection) -> crate::Result<T>,
    ) -> crate::Result<T> {
        if !path.is_file() {
            let roots = if matches!(self.kind, Kind::Cherry) {
                Vec::new()
            } else {
                self.search_roots()?
                    .iter()
                    .map(|(label, path)| {
                        format!(
                            "{label}: {}",
                            crate::storage::source_io::path_text(path)
                        )
                    })
                    .collect()
            };
            return Err(self.kind.missing_source(path, None, roots).into());
        }
        let result = self.readers.read(path, read);
        if matches!(self.kind, Kind::DeepChat)
            && result.as_ref().err().is_some_and(|error| {
                matches!(
                    error.downcast_ref::<rusqlite::Error>(),
                    Some(rusqlite::Error::SqliteFailure(failure, _))
                        if failure.code == rusqlite::ErrorCode::NotADatabase
                )
            })
        {
            return Err(ProviderError::capability(
                [
                    "DeepChat database is encrypted or is not a readable \
                    SQLite database.",
                    "DeepChat 数据库已加密，或不是可读取的 SQLite 数据库。",
                ],
                [
                    "Only unencrypted DeepChat databases are supported; \
                    SQLCipher decryption is unavailable.",
                    "仅支持未加密的 DeepChat 数据库，暂不支持 SQLCipher 解密。",
                ],
                vec![crate::storage::source_io::path_text(path)],
            )
            .into());
        }
        result
    }
}

impl Provider for Desktop {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Discovery> {
        if !self.select_database()? {
            return Ok(crate::providers::contract::Discovery::default());
        }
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
            Kind::DeepChat => "deepchat",
            Kind::Cherry => "cherry",
            Kind::MiniMax => "minimax",
        };
        let snap_query = match cutoff {
            None => crate::providers::sqlite::cache::SnapshotQuery {
                kind: crate::providers::sqlite::cache::WindowScopeKind::All,
                cutoff: i64::MIN,
                cutoff_is_ms: true,
            },
            Some(Cutoff::Created(ms)) => {
                crate::providers::sqlite::cache::SnapshotQuery {
                    kind: crate::providers::sqlite::cache::WindowScopeKind::Created,
                    cutoff: ms,
                    cutoff_is_ms: true,
                }
            }
            Some(Cutoff::Updated(ms)) => {
                crate::providers::sqlite::cache::SnapshotQuery {
                    kind: crate::providers::sqlite::cache::WindowScopeKind::Updated,
                    cutoff: ms,
                    cutoff_is_ms: true,
                }
            }
        };
        let db_path = self.database.clone();
        let before_sig =
            crate::providers::sqlite::cache::database_signature(&db_path);
        let key = crate::providers::sqlite::cache::db_key(&db_path);
        let mut discovery_cache = if before_sig.is_some() && key.is_some() {
            crate::providers::sqlite::cache::SqliteDiscoveryCache::open_for_sources(
                std::slice::from_ref(&db_path),
            )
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
        let discovery = self.with_database(&db_path, |connection| {
            self.sessions(connection, None, cutoff)
        })?;
        if discovery.available
            && discovery.failures.is_empty()
            && let (Some(before), Some(key), Some(store)) =
                (&before_sig, &key, discovery_cache.as_mut())
            && let Some(after) =
                crate::providers::sqlite::cache::database_signature(&db_path)
            && before.core == after.core
        {
            store.put_snapshot(
                provider_name,
                key,
                &after.full,
                snap_query,
                false,
                &discovery.sessions,
            );
        }
        Ok(discovery)
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Lookup> {
        if !self.select_database()? {
            return Ok(crate::providers::contract::Lookup::default());
        }
        Ok(crate::providers::contract::Lookup::new(
            self.with_database(&self.database, |connection| {
                self.sessions(connection, Some(id), None)
            })?
            .sessions
            .into_iter()
            .next(),
        ))
    }

    fn read(
        &self,
        session: &Session,
        _zh: bool,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        self.with_database(&session.source_path, |connection| match self.kind {
            Kind::DeepChat => {
                crate::providers::desktop::deepchat::read(connection, session)
            }
            Kind::Cherry => {
                crate::providers::desktop::cherry::read(connection, session)
            }
            Kind::MiniMax => {
                crate::providers::desktop::minimax::read(connection, session)
            }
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
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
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
            let batch: Vec<&Session> =
                indices.iter().map(|&idx| sessions[idx]).collect();
            let outcome =
                self.with_database(path, |connection| match self.kind {
                    Kind::DeepChat => {
                        crate::providers::desktop::deepchat::read_usages_bulk(
                            connection, &batch,
                        )
                    }
                    Kind::Cherry => {
                        crate::providers::desktop::cherry::read_usages_bulk(
                            connection, &batch,
                        )
                    }
                    Kind::MiniMax => {
                        crate::providers::desktop::minimax::read_usages_bulk(
                            connection, &batch,
                        )
                    }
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

    fn source_root(&self) -> &Path {
        self.database.parent().unwrap()
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        Ok(self.select_database()?.then(|| self.source_root()))
    }

    fn supports_format(&self, format: OutputFormat) -> bool {
        format != OutputFormat::Raw
    }

    fn json_payload(&self, data: &SessionData) -> Value {
        let mut payload = serde_json::to_value(data).unwrap();
        let fields = payload.as_object_mut().unwrap();
        for field in ["slug", "version", "summary_files"] {
            fields.remove(field);
        }
        if matches!(self.kind, Kind::MiniMax)
            && data.stats.total_tokens.is_none()
        {
            fields.insert(
                "stats".into(),
                serde_json::json!({"message_count": data.messages.len()}),
            );
        }
        payload
    }

    fn write_json_payload(
        &self,
        data: &SessionData,
        summary: Option<&str>,
        writer: &mut dyn std::io::Write,
    ) -> crate::Result<()> {
        use serde::Serialize;
        let mut payload = self.json_payload(data);
        if let Some(summary) = summary
            && let Some(object) = payload.as_object_mut()
        {
            object.insert("summary".into(), summary.into());
        }
        payload.serialize(&mut serde_json::Serializer::with_formatter(
            writer,
            crate::compat::json::Formatter::default(),
        ))?;
        Ok(())
    }
}

fn search_roots(
    kind: Kind,
) -> crate::Result<crate::providers::contract::SearchRoots> {
    match kind {
        Kind::DeepChat => {
            let root = match crate::providers::files::environment_path(
                "DEEPCHAT_USER_DATA_DIR",
            )? {
                Some(root) => root,
                None => app_data("DeepChat")?,
            };
            Ok(vec![(
                "DeepChat userData/app_db/agent.db",
                root.join("app_db/agent.db"),
            )])
        }
        Kind::Cherry => crate::providers::desktop::cherry::search_roots(),
        Kind::MiniMax => crate::providers::desktop::minimax::search_roots(),
    }
}

pub fn app_data(name: &str) -> crate::Result<PathBuf> {
    let root = if cfg!(target_os = "macos") {
        crate::providers::files::environment_root("HOME", "")?
            .join("Library/Application Support")
    } else if cfg!(target_os = "windows") {
        crate::providers::files::environment_root("APPDATA", "AppData/Roaming")?
    } else {
        crate::providers::files::environment_root("XDG_CONFIG_HOME", ".config")?
    };
    Ok(root.join(name))
}

pub fn timestamp(value: &Value) -> Option<Timestamp> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .and_then(|value| crate::session::epoch_seconds(value / 1000.0))
}

pub fn has_tables(
    connection: &Connection,
    tables: &[&str],
) -> crate::Result<bool> {
    for table in tables {
        if !crate::providers::sqlite::connection::has_table(connection, table)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
