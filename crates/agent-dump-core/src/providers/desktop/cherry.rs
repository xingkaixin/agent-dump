use crate::compat::value::{integer, objects, string, text, truthy};
use crate::providers::contract::{MessageUsageSample, build_session_usage};
use crate::providers::desktop::{Cutoff, Kind, has_tables, timestamp};
use crate::providers::error::ProviderError;
use crate::providers::sqlite::connection::{
    ContentHash, Hasher64, has_column, rows,
};
use crate::session::timestamp::Timestamp;
use crate::session::usage::{SessionUsage, UsageTotals};
use crate::session::{
    ImagePart, Message, Part, Session, SessionData, Stats, TextPart,
};
use rusqlite::{Connection, ToSql, types::ValueRef};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub fn search_roots() -> crate::Result<Vec<(&'static str, PathBuf)>> {
    for variable in
        ["CHERRYSTUDIO_USER_DATA_DIR", "CHERRY_STUDIO_USER_DATA_DIR"]
    {
        if let Some(root) = crate::providers::files::environment_path(variable)?
        {
            return Ok(vec![(
                "Cherry Studio userData",
                root.join("Data/cherrystudio.sqlite"),
            )]);
        }
    }
    let boot = crate::providers::files::environment_root("HOME", "")?
        .join(".cherrystudio/boot-config.json");
    let default = crate::providers::desktop::app_data("CherryStudio")?
        .join("Data/cherrystudio.sqlite");
    storage_roots(&boot, default)
}

pub fn storage_roots(
    boot: &Path,
    default: PathBuf,
) -> crate::Result<Vec<(&'static str, PathBuf)>> {
    let mut roots = Vec::new();
    if boot.is_file() {
        let config = crate::compat::json::from_slice(
            &crate::storage::source_io::read(boot)?,
        )?;
        let object = config
            .as_object()
            .ok_or_else(|| attribute_error(&config, "get"))?;
        if let Some(paths) = object.get("app.user_data_path") {
            let paths = paths
                .as_object()
                .ok_or_else(|| attribute_error(paths, "values"))?;
            for value in paths.values().filter_map(Value::as_str) {
                if Path::new(value).is_absolute() {
                    roots.push(PathBuf::from(value));
                }
            }
        }
    }
    let mut result = Vec::new();
    for path in roots
        .into_iter()
        .map(|p| p.join("Data/cherrystudio.sqlite"))
        .chain(std::iter::once(default))
    {
        if !result.iter().any(|(_, existing)| existing == &path) {
            result.push(("Cherry Studio userData", path));
        }
    }
    Ok(result)
}

fn attribute_error(value: &Value, attribute: &str) -> ProviderError {
    ProviderError::Cause {
        kind: "AttributeError",
        message: format!(
            "'{}' object has no attribute '{attribute}'",
            crate::compat::value::type_name(value)
        ),
    }
}

struct Schema {
    has_session_deleted_at: bool,
    has_topic_last_activity: bool,
    has_session_last_activity: bool,
}

impl Schema {
    fn load(connection: &Connection, path: &Path) -> crate::Result<Self> {
        if !has_tables(
            connection,
            &[
                "topic",
                "message",
                "agent_session",
                "agent_session_message",
                "agent_workspace",
            ],
        )? {
            return Err(ProviderError::capability(
                [
                    "This database does not contain the supported Cherry Studio \
                    session tables.",
                    "数据库不包含受支持的 Cherry Studio 会话表。",
                ],
                [
                    "Use the Cherry Studio 2.x Data/cherrystudio.sqlite database. \
                    Legacy IndexedDB data is not supported.",
                    "请使用 Cherry Studio 2.x 的 Data/cherrystudio.sqlite \
                    数据库，暂不支持旧版 IndexedDB 数据。",
                ],
                vec![crate::storage::source_io::path_text(path)],
            )
            .into());
        }
        Ok(Self {
            has_session_deleted_at: has_column(
                connection,
                "agent_session",
                "deleted_at",
            )?,
            has_topic_last_activity: has_column(
                connection,
                "topic",
                "last_activity_at",
            )?,
            has_session_last_activity: has_column(
                connection,
                "agent_session",
                "last_activity_at",
            )?,
        })
    }
}

fn records(
    connection: &Connection,
    path: &Path,
    id: Option<&str>,
    cutoff: Option<Cutoff>,
) -> crate::Result<Vec<Value>> {
    let schema = Schema::load(connection, path)?;
    records_with_schema(connection, &schema, id, cutoff)
}

fn records_with_schema(
    connection: &Connection,
    schema: &Schema,
    id: Option<&str>,
    cutoff: Option<Cutoff>,
) -> crate::Result<Vec<Value>> {
    let topic_activity = if schema.has_topic_last_activity {
        "last_activity_at"
    } else {
        "NULL"
    };
    let session_activity = if schema.has_session_last_activity {
        "s.last_activity_at"
    } else {
        "NULL"
    };
    if let Some(session_id) = id {
        if let Some(raw_id) = session_id.strip_prefix("topic-") {
            let mut clauses = vec!["id = ?", "deleted_at IS NULL"];
            let mut params: Vec<&dyn rusqlite::ToSql> = vec![&raw_id];
            let cutoff_value = match cutoff {
                None => None,
                Some(Cutoff::Created(value)) => {
                    clauses.push("created_at >= ?");
                    Some(value)
                }
                Some(Cutoff::Updated(value)) => {
                    clauses.push(if schema.has_topic_last_activity {
                        "COALESCE(last_activity_at, updated_at) >= ?"
                    } else {
                        "updated_at >= ?"
                    });
                    Some(value)
                }
            };
            if let Some(value) = &cutoff_value {
                params.push(value);
            }
            return rows(
                connection,
                &format!(
                    "SELECT 'topic-' || id AS session_id, 'topic' AS kind, \
                    id, name, created_at, updated_at, {topic_activity} AS \
                    last_activity_at, active_node_id, NULL AS directory \
                    FROM topic WHERE {}",
                    clauses.join(" AND ")
                ),
                &params,
            );
        }
        if let Some(raw_id) = session_id.strip_prefix("session-") {
            let mut clauses = vec!["s.id = ?"];
            if schema.has_session_deleted_at {
                clauses.push("s.deleted_at IS NULL");
            }
            let mut params: Vec<&dyn rusqlite::ToSql> = vec![&raw_id];
            let cutoff_value = match cutoff {
                None => None,
                Some(Cutoff::Created(value)) => {
                    clauses.push("s.created_at >= ?");
                    Some(value)
                }
                Some(Cutoff::Updated(value)) => {
                    clauses.push(if schema.has_session_last_activity {
                        "COALESCE(s.last_activity_at, s.updated_at) >= ?"
                    } else {
                        "s.updated_at >= ?"
                    });
                    Some(value)
                }
            };
            if let Some(value) = &cutoff_value {
                params.push(value);
            }
            return rows(
                connection,
                &format!(
                    "SELECT 'session-' || s.id AS session_id, 'session' AS \
                    kind, s.id, s.name, s.created_at, s.updated_at, \
                    {session_activity} AS last_activity_at, NULL AS \
                    active_node_id, w.path AS directory FROM agent_session s \
                    LEFT JOIN agent_workspace w ON w.id = s.workspace_id \
                    WHERE {}",
                    clauses.join(" AND ")
                ),
                &params,
            );
        }
        return Ok(Vec::new());
    }

    let mut topic_clauses = vec!["deleted_at IS NULL"];
    let mut session_clauses = Vec::new();
    if schema.has_session_deleted_at {
        session_clauses.push("s.deleted_at IS NULL");
    }
    let cutoff_value = match cutoff {
        None => None,
        Some(Cutoff::Created(value)) => {
            topic_clauses.push("created_at >= ?");
            session_clauses.push("s.created_at >= ?");
            Some(value)
        }
        Some(Cutoff::Updated(value)) => {
            topic_clauses.push(if schema.has_topic_last_activity {
                "COALESCE(last_activity_at, updated_at) >= ?"
            } else {
                "updated_at >= ?"
            });
            session_clauses.push(if schema.has_session_last_activity {
                "COALESCE(s.last_activity_at, s.updated_at) >= ?"
            } else {
                "s.updated_at >= ?"
            });
            Some(value)
        }
    };
    let mut params: Vec<&dyn rusqlite::ToSql> = Vec::new();
    if let Some(value) = &cutoff_value {
        params.push(value);
        params.push(value);
    }
    let topic_where = format!("WHERE {}", topic_clauses.join(" AND "));
    let session_where = if session_clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", session_clauses.join(" AND "))
    };
    rows(
        connection,
        &format!(
            "SELECT * FROM (SELECT 'topic-' || id AS session_id, 'topic' AS \
            kind, id, name, created_at, updated_at, {topic_activity} AS \
            last_activity_at, active_node_id, NULL AS directory FROM topic \
            {topic_where} UNION ALL SELECT 'session-' || s.id, 'session', \
            s.id, s.name, s.created_at, s.updated_at, {session_activity}, \
            NULL, w.path FROM agent_session s LEFT JOIN agent_workspace w ON \
            w.id = s.workspace_id {session_where}) ORDER BY created_at DESC, \
            session_id"
        ),
        &params,
    )
}

fn updated(row: &Value) -> &Value {
    if row["last_activity_at"].is_null() {
        &row["updated_at"]
    } else {
        &row["last_activity_at"]
    }
}

fn normalized_title(candidate: &str) -> Option<String> {
    crate::providers::text::clean(candidate)
        .lines()
        .find_map(crate::providers::title::normalize_title)
}

fn title(row: &Value, messages: &[Message]) -> String {
    let first = messages
        .iter()
        .filter(|message| message.role == "user")
        .flat_map(|message| &message.parts)
        .find_map(|part| match part {
            Part::Text(part) => Some(part.text.as_str()),
            _ => None,
        });
    [text(&row["name"]), first.unwrap_or_default()]
        .into_iter()
        .find_map(normalized_title)
        .unwrap_or_else(|| "Cherry Studio".into())
}

#[derive(Clone, Copy)]
enum JsonCellRef<'a> {
    Null,
    Text(&'a str),
    NonObject,
}

enum JsonCell {
    Null,
    Text(String),
    NonObject,
}

impl JsonCell {
    fn as_ref(&self) -> JsonCellRef<'_> {
        match self {
            Self::Null => JsonCellRef::Null,
            Self::Text(raw) => JsonCellRef::Text(raw),
            Self::NonObject => JsonCellRef::NonObject,
        }
    }
}

struct DiscoveryMessage {
    id: String,
    parent_id: Option<String>,
    role: String,
    data: JsonCell,
    model_id: String,
    message_snapshot: JsonCell,
    stats: JsonCell,
    row_hash: u64,
}

struct SessionSummary {
    count: usize,
    title: Option<String>,
    model: String,
    msg_hash: ContentHash,
}

fn read_text(cell: ValueRef<'_>) -> crate::Result<String> {
    Ok(match cell {
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)?.to_owned(),
        _ => String::new(),
    })
}

fn read_str(cell: ValueRef<'_>) -> crate::Result<&str> {
    Ok(match cell {
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)?,
        _ => "",
    })
}

fn read_parent_id(cell: ValueRef<'_>) -> crate::Result<Option<String>> {
    Ok(match cell {
        ValueRef::Null => None,
        ValueRef::Text(bytes) => Some(std::str::from_utf8(bytes)?.to_owned()),
        _ => Some(String::new()),
    })
}

fn read_json_cell(cell: ValueRef<'_>) -> crate::Result<JsonCell> {
    Ok(match cell {
        ValueRef::Null => JsonCell::Null,
        ValueRef::Text(bytes) => {
            JsonCell::Text(std::str::from_utf8(bytes)?.to_owned())
        }
        _ => JsonCell::NonObject,
    })
}

fn read_json_cell_ref(cell: ValueRef<'_>) -> crate::Result<JsonCellRef<'_>> {
    Ok(match cell {
        ValueRef::Null => JsonCellRef::Null,
        ValueRef::Text(bytes) => JsonCellRef::Text(std::str::from_utf8(bytes)?),
        _ => JsonCellRef::NonObject,
    })
}

fn hash_value_refs(values: &[ValueRef<'_>]) -> u64 {
    let mut h = Hasher64::default();
    for &value in values {
        h.write_value_ref(value);
    }
    h.finish()
}

struct AgentStreamState {
    session_id: String,
    resolved_title: Option<String>,
    count: usize,
    last_model: Option<crate::Result<String>>,
    msg_hash: ContentHash,
}

impl AgentStreamState {
    fn new(session_id: String, explicit_title: Option<String>) -> Self {
        Self {
            session_id,
            resolved_title: explicit_title,
            count: 0,
            last_model: None,
            msg_hash: ContentHash::default(),
        }
    }

    fn finish(self) -> (String, crate::Result<SessionSummary>) {
        let model = match self.last_model {
            Some(Ok(model)) => model,
            Some(Err(err)) => return (self.session_id, Err(err)),
            None => String::new(),
        };
        (
            self.session_id,
            Ok(SessionSummary {
                count: self.count,
                title: self.resolved_title,
                model,
                msg_hash: self.msg_hash,
            }),
        )
    }
}

fn is_selective_agent_cutoff(
    connection: &Connection,
    schema: &Schema,
    matched_count: usize,
) -> crate::Result<bool> {
    let count_sql = if schema.has_session_deleted_at {
        "SELECT COUNT(*) FROM agent_session WHERE deleted_at IS NULL"
    } else {
        "SELECT COUNT(*) FROM agent_session"
    };
    let total: i64 = connection.query_row(count_sql, [], |r| r.get(0))?;
    let total_usize = usize::try_from(total).unwrap_or(0);
    Ok(matched_count.saturating_mul(2) < total_usize)
}

fn agent_summary_sql(
    schema: &Schema,
    has_deleted_at: bool,
    cols: (&str, &str, &str),
    has_raw_id: bool,
    selective_cutoff: bool,
    cutoff: Option<Cutoff>,
) -> String {
    let (stats_col, status_col, updated_col) = cols;
    if has_raw_id {
        let m_deleted = if has_deleted_at {
            "AND m.deleted_at IS NULL"
        } else {
            ""
        };
        return format!(
            "SELECT m.session_id, m.id, m.role, m.data, m.model_id, \
            m.message_snapshot, {stats_col}, {status_col}, {updated_col} \
            FROM agent_session_message m WHERE m.session_id = ? {m_deleted} \
            ORDER BY m.created_at, m.id"
        );
    }
    if selective_cutoff {
        let mut s_clauses = Vec::new();
        if schema.has_session_deleted_at {
            s_clauses.push("s.deleted_at IS NULL");
        }
        match cutoff {
            Some(Cutoff::Created(_)) => s_clauses.push("s.created_at >= ?"),
            Some(Cutoff::Updated(_)) => {
                s_clauses.push(if schema.has_session_last_activity {
                    "COALESCE(s.last_activity_at, s.updated_at) >= ?"
                } else {
                    "s.updated_at >= ?"
                });
            }
            None => {}
        }
        let s_where = format!("WHERE {}", s_clauses.join(" AND "));
        let m_where = if has_deleted_at {
            "WHERE m.deleted_at IS NULL"
        } else {
            ""
        };
        // Drive from filtered agent_session IDs and sort only lightweight
        // rowids so SQLite never buffers raw JSON blobs in a temp B-tree.
        return format!(
            "WITH matched_session AS MATERIALIZED (SELECT s.id FROM \
            agent_session s {s_where}), ordered_msg AS MATERIALIZED (SELECT \
            m.rowid AS msg_rowid FROM matched_session s CROSS JOIN \
            agent_session_message m ON m.session_id = s.id {m_where} ORDER BY \
            m.session_id, m.created_at, m.id) SELECT m.session_id, m.id, \
            m.role, m.data, m.model_id, m.message_snapshot, {stats_col}, \
            {status_col}, {updated_col} FROM ordered_msg o CROSS JOIN \
            agent_session_message m ON m.rowid = o.msg_rowid"
        );
    }
    let mut clauses = Vec::new();
    if schema.has_session_deleted_at {
        clauses.push("s.deleted_at IS NULL");
    }
    if has_deleted_at {
        clauses.push("m.deleted_at IS NULL");
    }
    let where_clause = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    format!(
        "SELECT m.session_id, m.id, m.role, m.data, m.model_id, \
        m.message_snapshot, {stats_col}, {status_col}, {updated_col} \
        FROM agent_session_message m JOIN agent_session s ON s.id = \
        m.session_id {where_clause} ORDER BY m.session_id, m.created_at, \
        m.id"
    )
}

fn stream_agent_summaries(
    connection: &Connection,
    schema: &Schema,
    id: Option<&str>,
    cutoff: Option<Cutoff>,
    explicit_titles: &HashMap<&str, Option<String>>,
) -> crate::Result<HashMap<String, crate::Result<SessionSummary>>> {
    let has_deleted_at =
        has_column(connection, "agent_session_message", "deleted_at")?;
    let has_stats = has_column(connection, "agent_session_message", "stats")?;
    let has_status = has_column(connection, "agent_session_message", "status")?;
    let has_updated =
        has_column(connection, "agent_session_message", "updated_at")?;
    let cols = (
        if has_stats { "m.stats" } else { "NULL" },
        if has_status { "m.status" } else { "NULL" },
        if has_updated { "m.updated_at" } else { "NULL" },
    );

    let raw_id = id.and_then(|s| s.strip_prefix("session-"));
    let selective_cutoff = raw_id.is_none()
        && cutoff.is_some()
        && is_selective_agent_cutoff(
            connection,
            schema,
            explicit_titles.len(),
        )?;
    let cutoff_value = match cutoff {
        None => None,
        Some(Cutoff::Created(value) | Cutoff::Updated(value)) => Some(value),
    };
    let mut params: Vec<&dyn rusqlite::ToSql> = Vec::new();
    if let Some(raw_id) = &raw_id {
        params.push(raw_id);
    } else if selective_cutoff && let Some(value) = &cutoff_value {
        params.push(value);
    }
    let sql = agent_summary_sql(
        schema,
        has_deleted_at,
        cols,
        raw_id.is_some(),
        selective_cutoff,
        cutoff,
    );

    let mut statement = connection.prepare(&sql)?;
    let mut query_rows = statement.query(params.as_slice())?;
    let mut summaries = HashMap::new();
    let mut current: Option<AgentStreamState> = None;

    while let Some(row) = query_rows.next()? {
        let session_id = read_str(row.get_ref(0)?)?;
        if !selective_cutoff
            && raw_id.is_none()
            && cutoff.is_some()
            && !explicit_titles.contains_key(session_id)
        {
            continue;
        }
        if current
            .as_ref()
            .is_some_and(|state| state.session_id != session_id)
            && let Some(prev) = current.take()
        {
            let (sid, summary) = prev.finish();
            summaries.insert(sid, summary);
        }
        let state = current.get_or_insert_with(|| {
            let explicit = explicit_titles.get(session_id).cloned().flatten();
            AgentStreamState::new(session_id.to_owned(), explicit)
        });
        let id_ref = row.get_ref(1)?;
        let role_ref = row.get_ref(2)?;
        let data_ref = row.get_ref(3)?;
        let model_id_ref = row.get_ref(4)?;
        let snapshot_ref = row.get_ref(5)?;
        let stats_ref = row.get_ref(6)?;
        let status_ref = row.get_ref(7)?;
        let updated_ref = row.get_ref(8)?;

        state.msg_hash.mix(hash_value_refs(&[
            id_ref,
            role_ref,
            data_ref,
            model_id_ref,
            snapshot_ref,
            stats_ref,
            status_ref,
            updated_ref,
        ]));

        let role = read_str(role_ref)?;
        let model_id = read_str(model_id_ref)?;
        let snapshot = read_json_cell_ref(snapshot_ref)?;
        if role == "assistant" {
            match message_model_cell_ref(snapshot, model_id) {
                Ok((candidate, _)) => {
                    if truthy(&candidate) {
                        state.last_model = Some(Ok(text(&candidate).into()));
                    }
                }
                Err(err) => {
                    state.last_model = Some(Err(err));
                }
            }
        }
        let data = read_json_cell_ref(data_ref)?;
        let stats = read_json_cell_ref(stats_ref)?;
        let need_title = state.resolved_title.is_none() && role == "user";
        match classify_message_ref(
            role, data, model_id, snapshot, stats, need_title,
        ) {
            MessageDisposition::Skip => {}
            MessageDisposition::Count(user_text) => {
                state.count += 1;
                if let Some(candidate) = user_text {
                    state.resolved_title = normalized_title(&candidate);
                }
            }
        }
    }
    if let Some(last) = current {
        let (sid, summary) = last.finish();
        summaries.insert(sid, summary);
    }
    Ok(summaries)
}

fn stream_topic_summaries(
    connection: &Connection,
    schema: &Schema,
    id: Option<&str>,
    cutoff: Option<Cutoff>,
    topic_meta: &HashMap<&str, (&str, Option<String>)>,
) -> crate::Result<HashMap<String, crate::Result<SessionSummary>>> {
    let has_stats = has_column(connection, "message", "stats")?;
    let has_status = has_column(connection, "message", "status")?;
    let has_updated = has_column(connection, "message", "updated_at")?;
    let stats_col = if has_stats { "m.stats" } else { "NULL" };
    let status_col = if has_status { "m.status" } else { "NULL" };
    let updated_col = if has_updated { "m.updated_at" } else { "NULL" };
    let mut clauses = vec![
        "deleted_at IS NULL",
        "active_node_id IS NOT NULL",
        "active_node_id != ''",
    ];
    let mut params: Vec<&dyn rusqlite::ToSql> = Vec::new();
    let raw_id = id.and_then(|s| s.strip_prefix("topic-"));
    if let Some(raw_id) = &raw_id {
        clauses.push("id = ?");
        params.push(raw_id);
    }
    let cutoff_value = match cutoff {
        None => None,
        Some(Cutoff::Created(value)) => {
            clauses.push("created_at >= ?");
            Some(value)
        }
        Some(Cutoff::Updated(value)) => {
            clauses.push(if schema.has_topic_last_activity {
                "COALESCE(last_activity_at, updated_at) >= ?"
            } else {
                "updated_at >= ?"
            });
            Some(value)
        }
    };
    if let Some(value) = &cutoff_value {
        params.push(value);
    }
    let topic_where = clauses.join(" AND ");
    // Sort only lightweight (topic_id, id) pairs before joining message so
    // rows stream grouped by topic_id without buffering m.data in a temp table.
    let sql = format!(
        "WITH RECURSIVE matched_topic(id, active_node_id) AS (SELECT id, \
        active_node_id FROM topic WHERE {topic_where}), branch(topic_id, id, \
        parent_id) AS (SELECT m.topic_id, m.id, m.parent_id FROM message m \
        JOIN matched_topic t ON m.topic_id = t.id AND m.id = t.active_node_id \
        WHERE m.deleted_at IS NULL UNION SELECT m.topic_id, m.id, m.parent_id \
        FROM message m JOIN branch b ON m.topic_id = b.topic_id AND m.id = \
        b.parent_id WHERE m.deleted_at IS NULL), ordered_branch AS \
        MATERIALIZED (SELECT topic_id, id FROM branch ORDER BY topic_id) \
        SELECT b.topic_id, m.id, m.parent_id, m.role, m.data, m.model_id, \
        m.message_snapshot, {stats_col}, {status_col}, {updated_col} FROM \
        ordered_branch b CROSS JOIN message m ON m.id = b.id AND m.topic_id = \
        b.topic_id"
    );
    let mut statement = connection.prepare(&sql)?;
    let mut query_rows = statement.query(params.as_slice())?;
    let mut summaries = HashMap::new();
    let mut current_topic: Option<String> = None;
    let mut nodes: Vec<DiscoveryMessage> = Vec::new();

    let flush_topic = |topic_id: String,
                       nodes: &mut Vec<DiscoveryMessage>,
                       summaries: &mut HashMap<
        String,
        crate::Result<SessionSummary>,
    >| {
        if let Some(&(active, ref explicit_title)) =
            topic_meta.get(topic_id.as_str())
        {
            let outcome = resolve_topic_branch(&topic_id, active, nodes)
                .and_then(|branch| {
                    summarize_records(explicit_title.clone(), &branch)
                });
            summaries.insert(topic_id, outcome);
        }
        nodes.clear();
    };

    while let Some(row) = query_rows.next()? {
        let topic_id = read_str(row.get_ref(0)?)?;
        if current_topic.as_deref() != Some(topic_id) {
            if let Some(prev) = current_topic.take() {
                flush_topic(prev, &mut nodes, &mut summaries);
            }
            current_topic = Some(topic_id.to_owned());
        }
        let id_ref = row.get_ref(1)?;
        let role_ref = row.get_ref(3)?;
        let data_ref = row.get_ref(4)?;
        let model_id_ref = row.get_ref(5)?;
        let snapshot_ref = row.get_ref(6)?;
        let stats_ref = row.get_ref(7)?;
        let status_ref = row.get_ref(8)?;
        let updated_ref = row.get_ref(9)?;
        let row_hash = hash_value_refs(&[
            id_ref,
            role_ref,
            data_ref,
            model_id_ref,
            snapshot_ref,
            stats_ref,
            status_ref,
            updated_ref,
        ]);
        nodes.push(DiscoveryMessage {
            id: read_text(id_ref)?,
            parent_id: read_parent_id(row.get_ref(2)?)?,
            role: read_text(role_ref)?,
            data: read_json_cell(data_ref)?,
            model_id: read_text(model_id_ref)?,
            message_snapshot: read_json_cell(snapshot_ref)?,
            stats: read_json_cell(stats_ref)?,
            row_hash,
        });
    }
    if let Some(last) = current_topic {
        flush_topic(last, &mut nodes, &mut summaries);
    }
    Ok(summaries)
}

fn summarize_records(
    explicit_title: Option<String>,
    records: &[&DiscoveryMessage],
) -> crate::Result<SessionSummary> {
    let mut model = String::new();
    for message in records.iter().rev().filter(|m| m.role == "assistant") {
        let (candidate, _) = message_model_cell_ref(
            message.message_snapshot.as_ref(),
            &message.model_id,
        )?;
        if truthy(&candidate) {
            model = text(&candidate).into();
            break;
        }
    }
    let mut resolved_title = explicit_title;
    let mut count = 0;
    let mut msg_hash = ContentHash::default();
    for record in records {
        msg_hash.mix(record.row_hash);
        let need_title = resolved_title.is_none() && record.role == "user";
        match classify_message_ref(
            &record.role,
            record.data.as_ref(),
            &record.model_id,
            record.message_snapshot.as_ref(),
            record.stats.as_ref(),
            need_title,
        ) {
            MessageDisposition::Skip => {}
            MessageDisposition::Count(user_text) => {
                count += 1;
                if let Some(candidate) = user_text {
                    resolved_title = normalized_title(&candidate);
                }
            }
        }
    }
    Ok(SessionSummary {
        count,
        title: resolved_title,
        model,
        msg_hash,
    })
}

fn resolve_topic_branch<'a>(
    id: &str,
    active: &'a str,
    records: &'a [DiscoveryMessage],
) -> crate::Result<Vec<&'a DiscoveryMessage>> {
    let by_id: HashMap<&str, &DiscoveryMessage> =
        records.iter().map(|row| (row.id.as_str(), row)).collect();
    let mut seen = HashSet::new();
    let mut chain = Vec::new();
    let mut node = active;
    while !node.is_empty() {
        if !seen.insert(node) {
            return Err(ProviderError::invalid(format!(
                "Invalid Cherry Studio active branch: {id}"
            ))
            .into());
        }
        let row = *by_id.get(node).ok_or_else(|| {
            ProviderError::invalid(format!(
                "Invalid Cherry Studio active branch: {id}"
            ))
        })?;
        if row.role == "root" {
            if row.parent_id.is_some() {
                return Err(ProviderError::invalid(format!(
                    "Invalid Cherry Studio root: {id}"
                ))
                .into());
            }
            chain.reverse();
            return Ok(chain);
        }
        chain.push(row);
        node = row.parent_id.as_deref().unwrap_or("");
    }
    Err(
        ProviderError::invalid(format!("Missing Cherry Studio root: {id}"))
            .into(),
    )
}

fn session_fingerprint(row: &Value, msg_hash: ContentHash) -> String {
    let mut h = Hasher64::default();
    h.write_str(text(&row["session_id"]));
    h.write_str(text(&row["name"]));
    h.write_i64(integer(&row["created_at"]));
    h.write_i64(integer(&row["updated_at"]));
    h.write_i64(integer(&row["last_activity_at"]));
    h.write_str(text(&row["active_node_id"]));
    h.write_str(text(&row["directory"]));
    let (count, sum, xor) = msg_hash.tuple();
    h.write_u64(count);
    h.write_u64(sum);
    h.write_u64(xor);
    format!("cherry:{:016x}", h.finish())
}

fn build_discovered_session(
    path: &Path,
    row: &Value,
    summary: SessionSummary,
) -> Option<Session> {
    if summary.count == 0 {
        return None;
    }
    let mut session = Session::new(
        string(&row["session_id"]),
        summary.title.unwrap_or_else(|| "Cherry Studio".into()),
        path.to_owned(),
        timestamp(&row["created_at"]).unwrap_or(Timestamp::UNIX_EPOCH),
        timestamp(updated(row)).unwrap_or(Timestamp::UNIX_EPOCH),
    );
    session.directory = text(&row["directory"]).into();
    session.model = summary.model.trim().into();
    session.message_count = Some(summary.count);
    session.source_metadata =
        json!({"fingerprint": session_fingerprint(row, summary.msg_hash)});
    Some(session)
}

pub fn sessions(
    connection: &Connection,
    path: &Path,
    id: Option<&str>,
    cutoff: Option<Cutoff>,
) -> crate::Result<crate::providers::contract::Discovery> {
    let schema = Schema::load(connection, path)?;
    let matched_rows = records_with_schema(connection, &schema, id, cutoff)?;
    let mut result =
        crate::providers::contract::Discovery::available(Vec::new());
    if matched_rows.is_empty() {
        return Ok(result);
    }
    let mut agent_titles: HashMap<&str, Option<String>> = HashMap::new();
    let mut topic_meta: HashMap<&str, (&str, Option<String>)> = HashMap::new();
    for row in &matched_rows {
        let raw_id = text(&row["id"]);
        if row["kind"] == "session" {
            agent_titles.insert(raw_id, normalized_title(text(&row["name"])));
        } else if truthy(&row["active_node_id"]) {
            topic_meta.insert(
                raw_id,
                (
                    text(&row["active_node_id"]),
                    normalized_title(text(&row["name"])),
                ),
            );
        }
    }
    let mut agent_summaries = if agent_titles.is_empty() {
        HashMap::new()
    } else {
        stream_agent_summaries(connection, &schema, id, cutoff, &agent_titles)?
    };
    let mut topic_summaries = if topic_meta.is_empty() {
        HashMap::new()
    } else {
        stream_topic_summaries(connection, &schema, id, cutoff, &topic_meta)?
    };
    for row in &matched_rows {
        let raw_id = text(&row["id"]);
        let outcome = if row["kind"] == "session" {
            match agent_summaries.remove(raw_id) {
                Some(Ok(summary)) => {
                    Ok(build_discovered_session(path, row, summary))
                }
                Some(Err(error)) => Err(error),
                None => Ok(None),
            }
        } else if !truthy(&row["active_node_id"]) {
            Ok(None)
        } else {
            match topic_summaries.remove(raw_id) {
                Some(Ok(summary)) => {
                    Ok(build_discovered_session(path, row, summary))
                }
                Some(Err(error)) => Err(error),
                None => Err(ProviderError::invalid(format!(
                    "Invalid Cherry Studio active branch: {raw_id}"
                ))
                .into()),
            }
        };
        match outcome {
            Ok(Some(session)) => result.sessions.push(session),
            Ok(None) => {}
            Err(error) if id.is_none() => result.failures.push(
                crate::providers::contract::SessionFailure {
                    source: string(&row["session_id"]),
                    error,
                },
            ),
            Err(error) => return Err(error),
        }
    }
    Ok(result)
}

enum MessageDisposition {
    Skip,
    Count(Option<String>),
}

enum PartDisposition {
    Dropped,
    Survives(Option<String>),
}

fn json_cell_object_ref(cell: JsonCellRef<'_>) -> crate::Result<Value> {
    match cell {
        JsonCellRef::Null => Ok(json!({})),
        JsonCellRef::Text(raw) => {
            let parsed = crate::compat::json::from_str(raw)?;
            if parsed.is_object() {
                Ok(parsed)
            } else {
                Err("Expected a Cherry Studio JSON object".into())
            }
        }
        JsonCellRef::NonObject => {
            Err("Expected a Cherry Studio JSON object".into())
        }
    }
}

fn message_model_cell_ref(
    snapshot_cell: JsonCellRef<'_>,
    model_id: &str,
) -> crate::Result<(Value, Value)> {
    let snapshot = json_cell_object_ref(snapshot_cell)?;
    let model = object(&snapshot["model"])?;
    if truthy(&model["id"]) {
        return Ok((model["id"].clone(), model["provider"].clone()));
    }
    Ok(match model_id.split_once("::") {
        Some((provider, model)) => (model.into(), provider.into()),
        None => (
            if model_id.is_empty() {
                Value::Null
            } else {
                model_id.into()
            },
            Value::Null,
        ),
    })
}

fn has_usage(usage: &Usage) -> bool {
    usage.tokens.iter().any(|&count| count > 0)
        || usage.reasoning.is_some_and(|count| count > 0)
        || usage.cost > 0.0
}

fn text_survives(raw: &str, is_user: bool) -> bool {
    if !raw.contains('<') {
        return !raw.trim().is_empty();
    }
    if is_user {
        !crate::providers::text::clean_user(raw).is_empty()
    } else {
        !crate::providers::text::clean(raw).is_empty()
    }
}

fn validate_part(part: &Value) -> crate::Result<()> {
    let kind = part
        .get("type")
        .map_or(Some("unknown"), Value::as_str)
        .ok_or("Invalid part type")?;
    if matches!(
        kind,
        "data-code" | "data-translation" | "data-error" | "data-compact"
    ) {
        let _ = object(&part["data"])?;
    }
    Ok(())
}

fn part_disposition(
    part: &Value,
    is_user: bool,
    capture_text: bool,
) -> crate::Result<PartDisposition> {
    let kind = part
        .get("type")
        .map_or(Some("unknown"), Value::as_str)
        .ok_or("Invalid part type")?;
    Ok(match kind {
        "text" => {
            let raw = text(&part["text"]);
            if capture_text {
                let cleaned = crate::providers::text::clean_user(raw);
                if cleaned.is_empty() {
                    PartDisposition::Dropped
                } else {
                    PartDisposition::Survives(Some(cleaned))
                }
            } else if text_survives(raw, is_user) {
                PartDisposition::Survives(None)
            } else {
                PartDisposition::Dropped
            }
        }
        "reasoning" => {
            if text_survives(text(&part["text"]), false) {
                PartDisposition::Survives(None)
            } else {
                PartDisposition::Dropped
            }
        }
        kind if kind == "dynamic-tool" || kind.starts_with("tool-") => {
            PartDisposition::Survives(None)
        }
        "file" => {
            let url = text(&part["url"]);
            let mime = text(&part["mediaType"]);
            if !url.is_empty() && mime.starts_with("image/") {
                PartDisposition::Survives(None)
            } else {
                let label = Some(text(&part["filename"]))
                    .filter(|name| !name.is_empty())
                    .unwrap_or(url);
                if label.is_empty() {
                    PartDisposition::Dropped
                } else if capture_text {
                    let cleaned = crate::providers::text::clean_user(&format!(
                        "Attachment: {label}"
                    ));
                    if cleaned.is_empty() {
                        PartDisposition::Dropped
                    } else {
                        PartDisposition::Survives(Some(cleaned))
                    }
                } else {
                    PartDisposition::Survives(None)
                }
            }
        }
        "data-code" | "data-translation" | "data-error" | "data-compact" => {
            let data = object(&part["data"])?;
            let raw = text(
                &data[if kind == "data-error" {
                    "message"
                } else {
                    "content"
                }],
            );
            if capture_text {
                let cleaned = crate::providers::text::clean_user(raw);
                if cleaned.is_empty() {
                    PartDisposition::Dropped
                } else {
                    PartDisposition::Survives(Some(cleaned))
                }
            } else if text_survives(raw, is_user) {
                PartDisposition::Survives(None)
            } else {
                PartDisposition::Dropped
            }
        }
        _ => PartDisposition::Survives(None),
    })
}

fn classify_message_ref(
    role: &str,
    data_cell: JsonCellRef<'_>,
    model_id: &str,
    snapshot_cell: JsonCellRef<'_>,
    stats_cell: JsonCellRef<'_>,
    need_title: bool,
) -> MessageDisposition {
    let is_user = match role {
        "user" => true,
        "assistant" => false,
        _ => return MessageDisposition::Skip,
    };
    let Ok(stats) = json_cell_object_ref(stats_cell) else {
        return MessageDisposition::Count(None);
    };
    if !is_user {
        let Ok(parsed_usage) = usage(&stats) else {
            return MessageDisposition::Count(None);
        };
        if has_usage(&parsed_usage) {
            return MessageDisposition::Count(None);
        }
    }
    if message_model_cell_ref(snapshot_cell, model_id).is_err() {
        return MessageDisposition::Count(None);
    }
    let Ok(data) = json_cell_object_ref(data_cell) else {
        return MessageDisposition::Count(None);
    };
    let parts = match data.get("parts") {
        Some(value) => match objects(value) {
            Ok(parts) => parts,
            Err(_) => return MessageDisposition::Count(None),
        },
        None => &[],
    };
    if !need_title {
        for part in parts {
            match part_disposition(part, is_user, false) {
                Ok(PartDisposition::Dropped) => {}
                Ok(PartDisposition::Survives(_)) | Err(_) => {
                    return MessageDisposition::Count(None);
                }
            }
        }
        return MessageDisposition::Skip;
    }
    let mut survived = false;
    let mut first_text: Option<String> = None;
    for part in parts {
        if first_text.is_some() {
            if validate_part(part).is_err() {
                return MessageDisposition::Count(None);
            }
            continue;
        }
        match part_disposition(part, true, true) {
            Ok(PartDisposition::Dropped) => {}
            Ok(PartDisposition::Survives(text_opt)) => {
                survived = true;
                first_text = text_opt;
            }
            Err(_) => return MessageDisposition::Count(None),
        }
    }
    if survived {
        MessageDisposition::Count(first_text)
    } else {
        MessageDisposition::Skip
    }
}

fn message_rows(
    connection: &Connection,
    session: &Value,
) -> crate::Result<Vec<Value>> {
    let id = text(&session["id"]);
    if session["kind"] == "session" {
        let filter =
            if has_column(connection, "agent_session_message", "deleted_at")? {
                "AND deleted_at IS NULL"
            } else {
                ""
            };
        return rows(
            connection,
            &format!(
                "SELECT * FROM agent_session_message WHERE session_id = ? \
                {filter} ORDER BY created_at, id"
            ),
            &[&id],
        );
    }
    if !truthy(&session["active_node_id"]) {
        return Ok(Vec::new());
    }
    let active = text(&session["active_node_id"]);
    let records = rows(
        connection,
        "WITH RECURSIVE branch(id, parent_id) AS (SELECT id, parent_id FROM \
        message WHERE id = ? AND topic_id = ? AND deleted_at IS NULL UNION \
        SELECT m.id, m.parent_id FROM message m JOIN branch b ON m.id = \
        b.parent_id WHERE m.topic_id = ? AND m.deleted_at IS NULL) SELECT \
        m.* FROM message m JOIN branch b ON m.id = b.id",
        &[&active, &id, &id],
    )?;
    let by_id: HashMap<_, _> =
        records.iter().map(|row| (text(&row["id"]), row)).collect();
    let mut seen = HashSet::new();
    let mut chain = Vec::new();
    let mut node = active;
    while !node.is_empty() {
        if !seen.insert(node) {
            return Err(ProviderError::invalid(format!(
                "Invalid Cherry Studio active branch: {id}"
            ))
            .into());
        }
        let row = *by_id.get(node).ok_or_else(|| {
            ProviderError::invalid(format!(
                "Invalid Cherry Studio active branch: {id}"
            ))
        })?;
        if row["role"] == "root" {
            if !row["parent_id"].is_null() {
                return Err(ProviderError::invalid(format!(
                    "Invalid Cherry Studio root: {id}"
                ))
                .into());
            }
            chain.reverse();
            return Ok(chain);
        }
        chain.push(row.clone());
        node = text(&row["parent_id"]);
    }
    Err(
        ProviderError::invalid(format!("Missing Cherry Studio root: {id}"))
            .into(),
    )
}

struct CherryUsageAccum {
    total_input: i64,
    total_output: i64,
    total_cost: f64,
    samples: Vec<MessageUsageSample>,
    error: Option<String>,
}

impl CherryUsageAccum {
    const fn new() -> Self {
        Self {
            total_input: 0,
            total_output: 0,
            total_cost: 0.0,
            samples: Vec::new(),
            error: None,
        }
    }

    fn push_assistant(
        &mut self,
        msg_id: &str,
        model_id: &str,
        snapshot: JsonCellRef<'_>,
        stats_cell: JsonCellRef<'_>,
    ) {
        if self.error.is_some() {
            return;
        }
        let stats_fast_empty = match stats_cell {
            JsonCellRef::Null => true,
            JsonCellRef::Text(raw) => raw.trim() == "{}",
            JsonCellRef::NonObject => false,
        };
        let Ok((model_val, _)) = message_model_cell_ref(snapshot, model_id)
        else {
            self.error =
                Some(format!("Invalid Cherry Studio message: {msg_id}"));
            return;
        };
        if stats_fast_empty {
            return;
        }
        let Ok(stats_obj) = json_cell_object_ref(stats_cell) else {
            self.error =
                Some(format!("Invalid Cherry Studio message: {msg_id}"));
            return;
        };
        let Ok(u) = usage(&stats_obj) else {
            self.error =
                Some(format!("Invalid Cherry Studio message: {msg_id}"));
            return;
        };
        if !has_usage(&u) {
            return;
        }
        self.total_input = self.total_input.saturating_add(u.tokens[0]);
        self.total_output = self.total_output.saturating_add(u.tokens[1]);
        self.total_cost += u.cost;
        let input = u64::try_from(u.tokens[0]).unwrap_or(0);
        let output_base = u64::try_from(u.tokens[1]).unwrap_or(0);
        let reasoning =
            u.reasoning.and_then(|r| u64::try_from(r).ok()).unwrap_or(0);
        let output = output_base.saturating_add(reasoning);
        let cache_read = u64::try_from(u.tokens[2]).unwrap_or(0);
        let cache_write = u64::try_from(u.tokens[3]).unwrap_or(0);
        self.samples.push(MessageUsageSample {
            model: model_val.as_str().map(str::to_owned),
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_write_tokens: cache_write,
            total_tokens: input.saturating_add(output),
            cost_usd: Some(if u.cost > 0.0 { u.cost } else { 0.0 }),
        });
    }

    fn to_usage(
        &self,
        msg_count: usize,
        fallback_model: &str,
    ) -> crate::Result<SessionUsage> {
        if let Some(err) = &self.error {
            return Err(ProviderError::invalid(err.clone()).into());
        }
        let input_tokens = u64::try_from(self.total_input).unwrap_or(0);
        let output_tokens = u64::try_from(self.total_output).unwrap_or(0);
        let totals = UsageTotals {
            messages: msg_count,
            input_tokens,
            output_tokens,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            total_tokens: input_tokens.saturating_add(output_tokens),
            recorded_cost_usd: (self.total_cost.is_finite()
                && self.total_cost > 0.0)
                .then_some(self.total_cost),
        };
        Ok(build_session_usage(totals, &self.samples, fallback_model))
    }
}

struct TopicNodeLite {
    id: String,
    parent_id: Option<String>,
    role: String,
    model_id: String,
    snapshot: JsonCell,
    stats: JsonCell,
}

fn load_agent_usage_accums(
    connection: &Connection,
    valid_agents: &[&str],
    has_agent_stats: bool,
    has_agent_deleted: bool,
) -> crate::Result<HashMap<String, CherryUsageAccum>> {
    let mut agent_accums: HashMap<String, CherryUsageAccum> = HashMap::new();
    let agent_stats_col = if has_agent_stats { "m.stats" } else { "NULL" };
    let agent_deleted = if has_agent_deleted {
        "AND m.deleted_at IS NULL"
    } else {
        ""
    };
    for chunk in valid_agents.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let mut stmt = connection.prepare(&format!(
            "SELECT m.session_id, m.id, m.model_id, m.message_snapshot, \
            {agent_stats_col} FROM agent_session_message m WHERE \
            m.session_id IN ({ph}) AND m.role = 'assistant' {agent_deleted} \
            ORDER BY m.session_id, m.created_at, m.id"
        ))?;
        let mut qrows = stmt.query(params.as_slice())?;
        while let Some(r) = qrows.next()? {
            let sid = read_str(r.get_ref(0)?)?;
            let mid = read_str(r.get_ref(1)?)?;
            let model_id = read_str(r.get_ref(2)?)?;
            let snapshot = read_json_cell_ref(r.get_ref(3)?)?;
            let stats_cell = read_json_cell_ref(r.get_ref(4)?)?;
            let accum = if let Some(existing) = agent_accums.get_mut(sid) {
                existing
            } else {
                agent_accums
                    .entry(sid.to_owned())
                    .or_insert_with(CherryUsageAccum::new)
            };
            accum.push_assistant(mid, model_id, snapshot, stats_cell);
        }
    }
    Ok(agent_accums)
}

fn load_topic_usage_accums(
    connection: &Connection,
    existing_topics: &HashMap<String, String>,
    has_topic_stats: bool,
) -> crate::Result<HashMap<String, CherryUsageAccum>> {
    let mut topic_accums: HashMap<String, CherryUsageAccum> = HashMap::new();
    let active_topics: Vec<&str> = existing_topics
        .iter()
        .filter_map(|(id, active)| (!active.is_empty()).then_some(id.as_str()))
        .collect();
    let topic_stats_col = if has_topic_stats { "m.stats" } else { "NULL" };
    for chunk in active_topics.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let sql = format!(
            "WITH RECURSIVE matched_topic(id, active_node_id) AS (SELECT id, \
            active_node_id FROM topic WHERE id IN ({ph}) AND deleted_at IS \
            NULL AND active_node_id IS NOT NULL AND active_node_id != ''), \
            branch(topic_id, id, parent_id) AS (SELECT m.topic_id, m.id, \
            m.parent_id FROM message m JOIN matched_topic t ON m.topic_id = \
            t.id AND m.id = t.active_node_id WHERE m.deleted_at IS NULL UNION \
            SELECT m.topic_id, m.id, m.parent_id FROM message m JOIN branch b \
            ON m.topic_id = b.topic_id AND m.id = b.parent_id WHERE \
            m.deleted_at IS NULL), ordered_branch AS MATERIALIZED (SELECT \
            topic_id, id FROM branch ORDER BY topic_id) SELECT b.topic_id, \
            m.id, m.parent_id, m.role, m.model_id, m.message_snapshot, \
            {topic_stats_col} FROM ordered_branch b CROSS JOIN message m ON \
            m.id = b.id AND m.topic_id = b.topic_id"
        );
        let mut stmt = connection.prepare(&sql)?;
        let mut qrows = stmt.query(params.as_slice())?;
        let mut cur_topic: Option<String> = None;
        let mut nodes: Vec<TopicNodeLite> = Vec::new();

        while let Some(r) = qrows.next()? {
            let tid = read_str(r.get_ref(0)?)?;
            if cur_topic.as_deref() != Some(tid) {
                if let Some(prev) = cur_topic.take() {
                    let active =
                        existing_topics.get(&prev).map_or("", String::as_str);
                    topic_accums.insert(
                        prev.clone(),
                        summarize_topic_usage(&prev, active, &nodes),
                    );
                    nodes.clear();
                }
                cur_topic = Some(tid.to_owned());
            }
            nodes.push(TopicNodeLite {
                id: read_text(r.get_ref(1)?)?,
                parent_id: read_parent_id(r.get_ref(2)?)?,
                role: read_text(r.get_ref(3)?)?,
                model_id: read_text(r.get_ref(4)?)?,
                snapshot: read_json_cell(r.get_ref(5)?)?,
                stats: read_json_cell(r.get_ref(6)?)?,
            });
        }
        if let Some(last) = cur_topic {
            let active = existing_topics.get(&last).map_or("", String::as_str);
            topic_accums.insert(
                last.clone(),
                summarize_topic_usage(&last, active, &nodes),
            );
        }
    }
    Ok(topic_accums)
}

fn summarize_topic_usage(
    tid: &str,
    active: &str,
    nodes: &[TopicNodeLite],
) -> CherryUsageAccum {
    let mut accum = CherryUsageAccum::new();
    let by_id: HashMap<&str, &TopicNodeLite> =
        nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut seen = HashSet::new();
    let mut chain: Vec<&TopicNodeLite> = Vec::new();
    let mut node = active;
    let mut ok_root = false;
    while !node.is_empty() {
        if !seen.insert(node) {
            accum.error =
                Some(format!("Invalid Cherry Studio active branch: {tid}"));
            break;
        }
        let Some(&row) = by_id.get(node) else {
            accum.error =
                Some(format!("Invalid Cherry Studio active branch: {tid}"));
            break;
        };
        if row.role == "root" {
            if row.parent_id.is_some() {
                accum.error =
                    Some(format!("Invalid Cherry Studio root: {tid}"));
            } else {
                ok_root = true;
            }
            break;
        }
        chain.push(row);
        node = row.parent_id.as_deref().unwrap_or("");
    }
    if accum.error.is_none() && !ok_root {
        accum.error = Some(format!("Missing Cherry Studio root: {tid}"));
    }
    if accum.error.is_none() {
        for row in chain.into_iter().rev() {
            if row.role == "assistant" {
                accum.push_assistant(
                    &row.id,
                    &row.model_id,
                    row.snapshot.as_ref(),
                    row.stats.as_ref(),
                );
            }
        }
    }
    accum
}

pub fn read_usages_bulk(
    connection: &Connection,
    sessions: &[&Session],
) -> crate::Result<Vec<crate::Result<SessionUsage>>> {
    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    let schema = Schema::load(connection, &sessions[0].source_path)?;
    let has_agent_deleted =
        has_column(connection, "agent_session_message", "deleted_at")?;
    let has_agent_stats =
        has_column(connection, "agent_session_message", "stats")?;
    let has_topic_stats = has_column(connection, "message", "stats")?;

    let mut agent_raw_ids: Vec<&str> = Vec::new();
    let mut topic_raw_ids: Vec<&str> = Vec::new();
    for session in sessions {
        if session.message_count.is_none() {
            continue;
        }
        if let Some(raw) = session.id.strip_prefix("session-") {
            agent_raw_ids.push(raw);
        } else if let Some(raw) = session.id.strip_prefix("topic-") {
            topic_raw_ids.push(raw);
        }
    }
    agent_raw_ids.sort_unstable();
    agent_raw_ids.dedup();
    topic_raw_ids.sort_unstable();
    topic_raw_ids.dedup();

    let mut existing_agents: HashSet<String> = HashSet::new();
    let deleted_agent = if schema.has_session_deleted_at {
        "AND deleted_at IS NULL"
    } else {
        ""
    };
    for chunk in agent_raw_ids.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let mut stmt = connection.prepare(&format!(
            "SELECT id FROM agent_session WHERE id IN ({ph}) {deleted_agent}"
        ))?;
        let mut qrows = stmt.query(params.as_slice())?;
        while let Some(r) = qrows.next()? {
            existing_agents.insert(read_text(r.get_ref(0)?)?);
        }
    }

    let mut existing_topics: HashMap<String, String> = HashMap::new();
    for chunk in topic_raw_ids.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let mut stmt = connection.prepare(&format!(
            "SELECT id, active_node_id FROM topic WHERE id IN ({ph}) \
             AND deleted_at IS NULL"
        ))?;
        let mut qrows = stmt.query(params.as_slice())?;
        while let Some(r) = qrows.next()? {
            existing_topics
                .insert(read_text(r.get_ref(0)?)?, read_text(r.get_ref(1)?)?);
        }
    }

    let valid_agents: Vec<&str> =
        existing_agents.iter().map(String::as_str).collect();
    let agent_accums = load_agent_usage_accums(
        connection,
        &valid_agents,
        has_agent_stats,
        has_agent_deleted,
    )?;
    let topic_accums =
        load_topic_usage_accums(connection, &existing_topics, has_topic_stats)?;

    let empty_accum = CherryUsageAccum::new();
    let mut out = Vec::with_capacity(sessions.len());
    for session in sessions {
        let Some(msg_count) = session.message_count else {
            out.push(read(connection, session).map(|data| {
                SessionUsage::from_session_data(&data, &session.model)
            }));
            continue;
        };
        let item = if let Some(raw) = session.id.strip_prefix("session-") {
            if existing_agents.contains(raw) {
                agent_accums
                    .get(raw)
                    .unwrap_or(&empty_accum)
                    .to_usage(msg_count, &session.model)
            } else {
                Err(Kind::Cherry
                    .missing_source(
                        &session.source_path,
                        Some(&session.id),
                        Vec::new(),
                    )
                    .into())
            }
        } else if let Some(raw) = session.id.strip_prefix("topic-") {
            match existing_topics.get(raw) {
                None => Err(Kind::Cherry
                    .missing_source(
                        &session.source_path,
                        Some(&session.id),
                        Vec::new(),
                    )
                    .into()),
                Some(active) if active.is_empty() => {
                    empty_accum.to_usage(msg_count, &session.model)
                }
                Some(_) => match topic_accums.get(raw) {
                    Some(accum) => accum.to_usage(msg_count, &session.model),
                    None => Err(ProviderError::invalid(format!(
                        "Invalid Cherry Studio active branch: {raw}"
                    ))
                    .into()),
                },
            }
        } else {
            Err(Kind::Cherry
                .missing_source(
                    &session.source_path,
                    Some(&session.id),
                    Vec::new(),
                )
                .into())
        };
        out.push(item);
    }
    Ok(out)
}

pub fn read(
    connection: &Connection,
    session: &Session,
) -> crate::Result<SessionData> {
    let row =
        records(connection, &session.source_path, Some(&session.id), None)?
            .into_iter()
            .next()
            .ok_or_else(|| {
                Kind::Cherry.missing_source(
                    &session.source_path,
                    Some(&session.id),
                    Vec::new(),
                )
            })?;
    let messages = message_rows(connection, &row)?
        .iter()
        .filter_map(|record| decode(record).transpose())
        .collect::<crate::Result<Vec<_>>>()?;
    let mut stats = Stats {
        total_cost: crate::compat::json::float(
            messages
                .iter()
                .filter_map(|message| {
                    crate::compat::json::nonfinite(&message.cost)
                        .or_else(|| message.cost.as_f64())
                })
                .sum(),
        ),
        message_count: messages.len(),
        ..Default::default()
    };
    for message in &messages {
        stats
            .add_tokens(&message.tokens["input"], &message.tokens["output"])?;
    }
    let title = title(&row, &messages);
    let mut data = session.payload(messages, stats);
    data.title = title;
    data.directory = row["directory"].clone();
    data.time_created = integer(&row["created_at"]);
    data.time_updated = integer(updated(&row));
    Ok(data)
}

fn object(value: &Value) -> crate::Result<Value> {
    if value.is_null() {
        return Ok(json!({}));
    }
    let result = if let Some(text) = value.as_str() {
        crate::compat::json::from_str(text)?
    } else {
        value.clone()
    };
    if result.is_object() {
        Ok(result)
    } else {
        Err("Expected a Cherry Studio JSON object".into())
    }
}

fn message_model(row: &Value) -> crate::Result<(Value, Value)> {
    let snapshot = object(&row["message_snapshot"])?;
    let model = object(&snapshot["model"])?;
    if truthy(&model["id"]) {
        return Ok((model["id"].clone(), model["provider"].clone()));
    }
    Ok(match text(&row["model_id"]).split_once("::") {
        Some((provider, model)) => (model.into(), provider.into()),
        None => (
            if text(&row["model_id"]).is_empty() {
                Value::Null
            } else {
                row["model_id"].clone()
            },
            Value::Null,
        ),
    })
}

fn decode(row: &Value) -> crate::Result<Option<Message>> {
    if row["role"] != "user" && row["role"] != "assistant" {
        return Ok(None);
    }
    let (data, stats, model, provider) = (|| -> crate::Result<_> {
        let data = object(&row["data"])?;
        objects(data.get("parts").unwrap_or(&json!([])))?;
        let stats = object(&row["stats"])?;
        let (model, provider) = message_model(row)?;
        Ok((data, stats, model, provider))
    })()
    .map_err(|_| {
        ProviderError::invalid(format!(
            "Invalid Cherry Studio message: {}",
            string(&row["id"])
        ))
    })?;
    let usage = if row["role"] == "assistant" {
        usage(&stats)?
    } else {
        Usage::default()
    };
    let [input, output, read, write] = usage.tokens;
    let time = integer(&row["created_at"]);
    let mut message =
        Message::new(string(&row["id"]), text(&row["role"]), time, Vec::new());
    message.model = model.as_str().map(std::convert::Into::into);
    message.provider = provider.as_str().map(str::to_owned);
    message.tokens.clone_from(
        json!({
            "input": input,
            "output": output,
            "cache": {"read": read, "write": write}
        })
        .as_object()
        .unwrap(),
    );
    if let Some(reasoning) = usage.reasoning {
        message.tokens.insert("reasoning".into(), reasoning.into());
    }
    if usage.cost > 0.0 {
        message.cost = crate::compat::json::float(usage.cost);
    }
    message.extra.insert("status".into(), row["status"].clone());
    message.extra.insert(
        "costs".into(),
        stats.get("costs").cloned().unwrap_or(json!([])),
    );
    for part in objects(data.get("parts").unwrap_or(&json!([])))? {
        message.parts.extend(decode_part(part, time)?);
    }
    let used = has_usage(&usage);
    let mut cleaned = vec![message];
    crate::providers::text::clean_messages(&mut cleaned);
    Ok(cleaned
        .pop()
        .filter(|message| !message.parts.is_empty() || used))
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Token counts are integral; out-of-range values saturate"
)]
fn count(value: &Value) -> i64 {
    value.as_f64().unwrap_or(0.0) as i64
}

#[derive(Default)]
struct Usage {
    tokens: [i64; 4],
    reasoning: Option<i64>,
    cost: f64,
}

fn usage(stats: &Value) -> crate::Result<Usage> {
    let input = object(&stats["inputTokenDetails"])?;
    let output = object(&stats["outputTokenDetails"])?;
    let read = count(&input["cacheReadTokens"]).max(0);
    let write = count(&input["cacheWriteTokens"]).max(0);
    let reasoning = count(&output["reasoningTokens"]).max(0);
    let total = |key: &str, parts: [i64; 2]| {
        if stats[key].is_number() {
            count(&stats[key])
        } else {
            parts[0].saturating_add(parts[1])
        }
    };
    let costs: Vec<&Value> = stats["costs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|cost| cost.is_object())
        .collect();
    let cost = if costs.iter().all(|cost| cost["currency"] == "USD") {
        costs
            .iter()
            .map(|cost| cost["amount"].as_f64().unwrap_or(0.0).max(0.0))
            .sum()
    } else {
        0.0
    };
    Ok(Usage {
        tokens: [
            total(
                "inputTokens",
                [
                    count(&input["noCacheTokens"]).max(0),
                    read.saturating_add(write),
                ],
            ),
            total(
                "outputTokens",
                [count(&output["textTokens"]).max(0), reasoning],
            ),
            read,
            write,
        ],
        reasoning: output["reasoningTokens"].is_number().then_some(reasoning),
        cost,
    })
}

fn decode_part(part: &Value, time: i64) -> crate::Result<Option<Part>> {
    let kind = part
        .get("type")
        .map_or(Some("unknown"), Value::as_str)
        .ok_or("Invalid part type")?;
    Ok(Some(match kind {
        "text" => Part::text(text(&part["text"]).into(), time),
        "reasoning" => Part::Reasoning(TextPart {
            text: text(&part["text"]).into(),
            time_created: time,
        }),
        kind if kind == "dynamic-tool" || kind.starts_with("tool-") => {
            let name = if kind == "dynamic-tool" {
                text(&part["toolName"])
            } else {
                &kind[5..]
            };
            let name = if name.is_empty() { "unknown" } else { name };
            let status = match text(&part["state"]) {
                "input-streaming" | "approval-requested"
                | "approval-responded" => "pending",
                "input-available" => "running",
                "output-available" => "completed",
                "output-error" | "output-denied" => "error",
                _ => "unknown",
            };
            Part::tool(
                name,
                text(&part["toolCallId"]),
                json!({
                    "status": status,
                    "input": part["input"],
                    "output": part["output"],
                    "error": part["errorText"],
                    "approval": part["approval"]
                }),
                time,
            )
        }
        "file" => {
            let url = text(&part["url"]);
            let mime = text(&part["mediaType"]);
            if !url.is_empty() && mime.starts_with("image/") {
                Part::Image(ImagePart {
                    mime_type: Some(mime.into()),
                    data: url.into(),
                    time_created: time,
                })
            } else {
                let label = Some(text(&part["filename"]))
                    .filter(|name| !name.is_empty())
                    .unwrap_or(url);
                if label.is_empty() {
                    return Ok(None);
                }
                Part::text(format!("Attachment: {label}"), time)
            }
        }
        "data-code" | "data-translation" | "data-error" | "data-compact" => {
            let data = object(&part["data"])?;
            Part::text(
                text(
                    &data[if kind == "data-error" {
                        "message"
                    } else {
                        "content"
                    }],
                )
                .into(),
                time,
            )
        }
        _ => Part::event(format!("cherry_{kind}"), part.clone(), time),
    }))
}

#[cfg(test)]
pub(super) fn reference_sessions(
    connection: &Connection,
    path: &Path,
    id: Option<&str>,
    cutoff: Option<Cutoff>,
) -> crate::Result<crate::providers::contract::Discovery> {
    let mut result =
        crate::providers::contract::Discovery::available(Vec::new());
    for row in records(connection, path, id, cutoff)? {
        let outcome = (|| -> crate::Result<Option<Session>> {
            let records = message_rows(connection, &row)?;
            let mut model = String::new();
            for message in
                records.iter().rev().filter(|m| m["role"] == "assistant")
            {
                let (candidate, _) = message_model(message)?;
                if truthy(&candidate) {
                    model = text(&candidate).into();
                    break;
                }
            }
            let mut messages = Vec::new();
            let mut count = 0;
            for record in &records {
                match decode(record) {
                    Ok(Some(message)) => {
                        count += 1;
                        messages.push(message);
                    }
                    Ok(None) => {}
                    Err(_) => count += 1,
                }
            }
            if count == 0 {
                return Ok(None);
            }
            let mut session = Session::new(
                string(&row["session_id"]),
                title(&row, &messages),
                path.to_owned(),
                timestamp(&row["created_at"]).unwrap_or(Timestamp::UNIX_EPOCH),
                timestamp(updated(&row)).unwrap_or(Timestamp::UNIX_EPOCH),
            );
            session.directory = text(&row["directory"]).into();
            session.model = model.trim().into();
            session.message_count = Some(count);
            Ok(Some(session))
        })();
        match outcome {
            Ok(Some(session)) => result.sessions.push(session),
            Ok(None) => {}
            Err(error) if id.is_none() => result.failures.push(
                crate::providers::contract::SessionFailure {
                    source: string(&row["session_id"]),
                    error,
                },
            ),
            Err(error) => return Err(error),
        }
    }
    Ok(result)
}
