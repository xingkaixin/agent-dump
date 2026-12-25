mod transcript;

use crate::compat::value::text;
use crate::output::formats::OutputFormat;
use crate::providers::contract::{
    DiagnosticSink, Discovery, Lookup, Provider, SessionFailure, Window,
    source_roots,
};
use crate::providers::discovery_cache::DiscoveryCache;
use crate::providers::error::ProviderError;
use crate::providers::files::{self as file_sessions, Located, SourceRoots};
use crate::providers::sqlite::connection::{
    change_sources, connect, has_table,
};
use crate::providers::title::{basename, normalize_title};
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData, epoch_seconds};
use rusqlite::{Connection, Row};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use transcript::{
    ConversationMeta, SubagentLinks, TranscriptSummary, load_conversations,
    load_entries, parse, summarize_conversations,
};

const PROVIDER_NAME: &str = "pi-roam";
const CACHE_FINGERPRINT_VERSION: &str = "pi_roam_v1";
const PARALLEL_PROBE_THRESHOLD: usize = 64;
const AGENTS_TABLE: &str = "pi.sessions.store:pi.sessions.agents";
const CONVERSATIONS_TABLE: &str = "pi.sessions.store:pi.sessions.conversations";
const SETTINGS_TABLE: &str = "pi.sessions.store:pi.sessions.settings";
const WORKSPACES_TABLE: &str = "pi.things.store:pi.things.workspaces";
const SESSION_WORKSPACE_KIND: &str = "pi.sessions.session";
const PROJECT_WORKSPACE_KIND: &str = "pi.coding.project";

#[cfg(test)]
enum TestCache {
    Disabled,
    At(PathBuf),
}

pub struct PiRoam {
    roots: SourceRoots,
    #[cfg(test)]
    cache_override: Option<TestCache>,
    #[cfg(test)]
    worker_opens: AtomicUsize,
}

#[derive(Clone, Default)]
struct WorkspaceRow {
    kind: String,
    name: String,
    parent: String,
    made_at: Option<i64>,
    touched_at: Option<i64>,
    archived: bool,
}

#[derive(Clone, Default)]
struct ConversationRow {
    conversation: String,
    name: String,
    model: String,
    directory: String,
    last_activity_at: Option<i64>,
    archived: bool,
    subagent: bool,
    forked: bool,
}

#[derive(Clone, Default)]
struct AgentRow {
    agent_thing: String,
    created_at: Option<i64>,
    last_message_at: Option<i64>,
    answered_at: Option<i64>,
    model: String,
    directory: String,
    stand_in: String,
    main: i64,
}

#[derive(Default)]
struct ServerCatalog {
    agents: HashMap<String, AgentRow>,
    workspaces: HashMap<String, WorkspaceRow>,
    conversations: HashMap<String, Vec<ConversationRow>>,
    forked_at: HashMap<String, BTreeMap<String, i64>>,
}

struct PiInstance {
    name: String,
    dir: PathBuf,
}

#[derive(Clone, Copy)]
enum Cutoff {
    Created(Timestamp),
    Updated(Timestamp),
}

impl Cutoff {
    const fn since(self) -> Timestamp {
        match self {
            Self::Created(ts) | Self::Updated(ts) => ts,
        }
    }
}

impl PiRoam {
    pub fn open() -> Self {
        Self {
            roots: SourceRoots::located(root_directory, "data/pi-roam"),
            #[cfg(test)]
            cache_override: None,
            #[cfg(test)]
            worker_opens: AtomicUsize::new(0),
        }
    }

    #[allow(
        clippy::unused_self,
        reason = "Test builds read cache_override on self"
    )]
    fn open_discovery_cache(
        &self,
        instances: &[PiInstance],
    ) -> Option<DiscoveryCache> {
        #[cfg(test)]
        if let Some(override_mode) = &self.cache_override {
            return match override_mode {
                TestCache::Disabled => None,
                TestCache::At(path) => DiscoveryCache::at(path),
            };
        }
        let source_paths = cache_guard_paths(instances);
        DiscoveryCache::open_for_paths(&source_paths)
    }

    #[cfg(test)]
    fn record_worker_open(&self) {
        self.worker_opens.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self, reason = "Test builds count worker DB opens")]
    const fn record_worker_open(&self) {}

    fn instances(&mut self) -> crate::Result<Vec<PiInstance>> {
        self.roots.select()?;
        let Some(base) = self.roots.base.as_deref() else {
            return Ok(Vec::new());
        };
        discover_instances(base)
    }

    fn missing(&self, path: &Path) -> crate::Result<crate::Error> {
        Ok(ProviderError::missing(
            ["Pi Roam session database is missing"; 2],
            path,
            Vec::new(),
            source_roots(self)?,
            vec![
                [
                    "Confirm the Pi Roam worker database is still under the Pi Roam data directory.",
                    "确认 Pi Roam worker 数据库仍在 Pi Roam 数据目录下。",
                ],
                [
                    "Re-run `agent-dump --list` to check whether the session is still visible.",
                    "重新运行 `agent-dump --list` 检查该会话是否仍可见。",
                ],
            ],
        )
        .into())
    }
}

fn root_directory() -> crate::Result<Located> {
    if let Some(dir) = file_sessions::environment_path("PI_ROAM_DATA_DIR")? {
        return Ok(Located {
            owner: dir.clone(),
            sessions: dir,
            label: "PI_ROAM_DATA_DIR",
        });
    }
    let (label, sessions) = default_pis_root()?;
    let owner = sessions.parent().unwrap_or(&sessions).to_path_buf();
    Ok(Located {
        owner,
        sessions,
        label,
    })
}

fn default_pis_root() -> crate::Result<(&'static str, PathBuf)> {
    #[cfg(target_os = "macos")]
    {
        Ok((
            "macOS ~/Library/Application Support/Pi/pis",
            file_sessions::home()?.join("Library/Application Support/Pi/pis"),
        ))
    }
    #[cfg(windows)]
    {
        let base = match file_sessions::environment_path("LOCALAPPDATA")? {
            Some(path) if path.is_absolute() => path,
            _ => file_sessions::home()?.join("AppData/Local"),
        };
        Ok(("%LOCALAPPDATA%\\Pi\\pis", base.join("Pi/pis")))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let base = match file_sessions::environment_path("XDG_DATA_HOME")? {
            Some(path) if path.is_absolute() => path,
            _ => file_sessions::home()?.join(".local/share"),
        };
        Ok(("XDG_DATA_HOME/pi/pis", base.join("pi/pis")))
    }
}

fn is_pi_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=32).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || *b == b'-'
                || *b == b'_'
        })
}

fn is_safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && !id.contains(['/', '\\', '\0'])
        && id != ".."
}

fn has_instance_layout(dir: &Path) -> bool {
    dir.join("server/store.sqlite").exists() || dir.join("workers").is_dir()
}

fn discover_instances(base: &Path) -> crate::Result<Vec<PiInstance>> {
    if !base.is_dir() {
        return Ok(Vec::new());
    }
    if has_instance_layout(base) {
        let name = base
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("default")
            .to_owned();
        return Ok(vec![PiInstance {
            name,
            dir: base.to_path_buf(),
        }]);
    }
    let mut instances = Vec::new();
    for entry in crate::storage::source_io::at(base, std::fs::read_dir(base))? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if is_pi_name(&name) && has_instance_layout(&path) {
            instances.push(PiInstance { name, dir: path });
        }
    }
    instances.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(instances)
}

fn parse_session_target(id: &str) -> (&str, Option<i64>) {
    if let Some((session_id, suffix)) = id.split_once('.')
        && !session_id.is_empty()
        && let Ok(conv_id) = suffix.parse::<i64>()
        && conv_id > 0
        && suffix == conv_id.to_string()
    {
        return (session_id, Some(conv_id));
    }
    (id, None)
}

pub(super) fn normalize_line(raw: &str) -> Option<String> {
    crate::providers::text::clean(raw)
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(normalize_title)
}

#[derive(Deserialize)]
struct ModelField<'a> {
    #[serde(borrow, default)]
    model: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct FolderField<'a> {
    #[serde(borrow, default)]
    folder: Option<Cow<'a, str>>,
}

fn json_model_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" || !trimmed.starts_with('{') {
        return String::new();
    }
    if let Ok(parsed) = serde_json::from_str::<ModelField<'_>>(trimmed) {
        return parsed
            .model
            .map(|value| value.trim().to_owned())
            .unwrap_or_default();
    }
    crate::compat::json::from_str(trimmed)
        .ok()
        .and_then(|v| v["model"].as_str().map(str::trim).map(str::to_owned))
        .unwrap_or_default()
}

fn json_location_folder(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" || !trimmed.starts_with('{') {
        return String::new();
    }
    if let Ok(parsed) = serde_json::from_str::<FolderField<'_>>(trimmed) {
        return parsed
            .folder
            .map(|value| value.trim().to_owned())
            .unwrap_or_default();
    }
    crate::compat::json::from_str(trimmed)
        .ok()
        .and_then(|v| v["folder"].as_str().map(str::trim).map(str::to_owned))
        .unwrap_or_default()
}

fn cache_guard_paths(instances: &[PiInstance]) -> Vec<PathBuf> {
    let mut source_paths = Vec::with_capacity(instances.len() * 2);
    for instance in instances {
        // Canonicalize the instance dir so OS-level parent symlinks (e.g. macOS
        // /tmp -> /private/tmp) are not treated as symlinked session roots,
        // while keeping instance.dir and workers/ guarded.
        let dir = std::fs::canonicalize(&instance.dir)
            .unwrap_or_else(|_| instance.dir.clone());
        source_paths.push(dir.join("workers"));
        source_paths.push(dir.join("workers/store.sqlite"));
    }
    source_paths
}

fn row_opt_str<'a>(
    row: &'a Row<'_>,
    index: usize,
) -> rusqlite::Result<&'a str> {
    match row.get_ref(index)? {
        rusqlite::types::ValueRef::Null => Ok(""),
        rusqlite::types::ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    index,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            }),
        other => Err(rusqlite::Error::InvalidColumnType(
            index,
            index.to_string(),
            other.data_type(),
        )),
    }
}

fn decode_agent_row(row: &Row<'_>) -> rusqlite::Result<(String, AgentRow)> {
    let session: String = row.get(1)?;
    let main = row_opt_str(row, 8)?
        .trim()
        .parse::<i64>()
        .unwrap_or(1)
        .max(1);
    let agent = AgentRow {
        agent_thing: row.get(0)?,
        created_at: positive_i64(row.get(2)?),
        model: json_model_name(row_opt_str(row, 3)?),
        directory: json_location_folder(row_opt_str(row, 4)?),
        last_message_at: positive_i64(row.get(5)?),
        answered_at: positive_i64(row.get(6)?),
        stand_in: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
        main,
    };
    Ok((session, agent))
}

fn decode_workspace_row(
    row: &Row<'_>,
) -> rusqlite::Result<(String, WorkspaceRow)> {
    let workspace: String = row.get(0)?;
    let archived: i64 = row.get(6)?;
    Ok((
        workspace,
        WorkspaceRow {
            kind: row.get(1)?,
            name: row.get(2)?,
            parent: row.get(3)?,
            made_at: positive_i64(row.get(4)?),
            touched_at: positive_i64(row.get(5)?),
            archived: archived != 0,
        },
    ))
}

fn decode_conversation_row(
    row: &Row<'_>,
) -> rusqlite::Result<(String, ConversationRow)> {
    let agent_thing: String = row.get(0)?;
    let conv = ConversationRow {
        conversation: row.get(1)?,
        name: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
        model: json_model_name(row_opt_str(row, 3)?),
        directory: json_location_folder(row_opt_str(row, 4)?),
        last_activity_at: positive_i64(row.get(5)?),
        archived: row.get::<_, i64>(6)? != 0,
        subagent: row.get::<_, i64>(7)? != 0,
        forked: row.get::<_, i64>(8)? != 0,
    };
    Ok((agent_thing, conv))
}

fn apply_settings_row(
    catalog: &mut ServerCatalog,
    row: &Row<'_>,
) -> rusqlite::Result<()> {
    let agent_thing: String = row.get(0)?;
    let conversation: String = row.get(1)?;
    let name: String = row.get(2)?;
    let forked_at: Option<i64> = row.get(3)?;
    if let Some(at) = forked_at.filter(|v| *v > 0) {
        catalog
            .forked_at
            .entry(agent_thing.clone())
            .or_default()
            .insert(conversation.clone(), at);
    }
    if !name.trim().is_empty()
        && let Some(list) = catalog.conversations.get_mut(&agent_thing)
        && let Some(item) =
            list.iter_mut().find(|c| c.conversation == conversation)
        && item.name.trim().is_empty()
    {
        item.name = name;
    }
    Ok(())
}

fn load_server_catalog(path: &Path) -> crate::Result<ServerCatalog> {
    let connection = connect(path)?;
    let mut catalog = ServerCatalog::default();

    if has_table(&connection, AGENTS_TABLE)? {
        let sql = format!(
            "SELECT agentThing, session, createdAt, model, location, \
             lastMessageAt, answeredAt, standIn, main FROM \"{AGENTS_TABLE}\""
        );
        let mut stmt = connection.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let (session, agent) = decode_agent_row(row)?;
            catalog.agents.insert(session, agent);
        }
    }

    if has_table(&connection, WORKSPACES_TABLE)? {
        let sql = format!(
            "SELECT workspace, kind, name, parent, madeAt, touchedAt, archived \
             FROM \"{WORKSPACES_TABLE}\""
        );
        let mut stmt = connection.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let (workspace, ws_row) = decode_workspace_row(row)?;
            catalog.workspaces.insert(workspace, ws_row);
        }
    }

    if has_table(&connection, CONVERSATIONS_TABLE)? {
        let sql = format!(
            "SELECT agentThing, conversation, name, model, location, \
             lastActivityAt, archived, subagent, forked \
             FROM \"{CONVERSATIONS_TABLE}\""
        );
        let mut stmt = connection.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let (agent_thing, conv) = decode_conversation_row(row)?;
            catalog
                .conversations
                .entry(agent_thing)
                .or_default()
                .push(conv);
        }
    }

    if has_table(&connection, SETTINGS_TABLE)? {
        let sql = format!(
            "SELECT agentThing, conversation, name, forkedAt \
             FROM \"{SETTINGS_TABLE}\""
        );
        let mut stmt = connection.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            apply_settings_row(&mut catalog, row)?;
        }
    }

    Ok(catalog)
}

fn load_server_catalog_for_session(
    path: &Path,
    session_id: &str,
) -> crate::Result<ServerCatalog> {
    let connection = connect(path)?;
    load_server_catalog_for_session_conn(&connection, session_id)
}

fn load_server_catalog_for_session_conn(
    connection: &Connection,
    session_id: &str,
) -> crate::Result<ServerCatalog> {
    let mut catalog = ServerCatalog::default();

    if has_table(connection, AGENTS_TABLE)? {
        let sql = format!(
            "SELECT agentThing, session, createdAt, model, location, \
             lastMessageAt, answeredAt, standIn, main FROM \"{AGENTS_TABLE}\" \
             WHERE session = ?1"
        );
        let mut stmt = connection.prepare(&sql)?;
        let mut rows = stmt.query([session_id])?;
        while let Some(row) = rows.next()? {
            let (session, agent) = decode_agent_row(row)?;
            catalog.agents.insert(session, agent);
        }
    }

    if has_table(connection, WORKSPACES_TABLE)? {
        let sql = format!(
            "SELECT workspace, kind, name, parent, madeAt, touchedAt, archived \
             FROM \"{WORKSPACES_TABLE}\" WHERE workspace = ?1"
        );
        let mut stmt = connection.prepare(&sql)?;
        let mut current = session_id.to_owned();
        for _ in 0..=16 {
            if current.is_empty() || catalog.workspaces.contains_key(&current) {
                break;
            }
            let mut rows = stmt.query([current.as_str()])?;
            let Some(row) = rows.next()? else {
                break;
            };
            let (workspace, ws_row) = decode_workspace_row(row)?;
            let next = ws_row.parent.clone();
            catalog.workspaces.insert(workspace, ws_row);
            current = next;
        }
    }

    if let Some(agent_thing) = catalog
        .agents
        .get(session_id)
        .map(|a| a.agent_thing.clone())
    {
        if has_table(connection, CONVERSATIONS_TABLE)? {
            let sql = format!(
                "SELECT agentThing, conversation, name, model, location, \
                 lastActivityAt, archived, subagent, forked \
                 FROM \"{CONVERSATIONS_TABLE}\" WHERE agentThing = ?1"
            );
            let mut stmt = connection.prepare(&sql)?;
            let mut rows = stmt.query([agent_thing.as_str()])?;
            while let Some(row) = rows.next()? {
                let (agent_key, conv) = decode_conversation_row(row)?;
                catalog
                    .conversations
                    .entry(agent_key)
                    .or_default()
                    .push(conv);
            }
        }

        if has_table(connection, SETTINGS_TABLE)? {
            let sql = format!(
                "SELECT agentThing, conversation, name, forkedAt \
                 FROM \"{SETTINGS_TABLE}\" WHERE agentThing = ?1"
            );
            let mut stmt = connection.prepare(&sql)?;
            let mut rows = stmt.query([agent_thing.as_str()])?;
            while let Some(row) = rows.next()? {
                apply_settings_row(&mut catalog, row)?;
            }
        }
    }

    Ok(catalog)
}

fn positive_i64(value: Option<i64>) -> Option<i64> {
    value.filter(|v| *v > 0)
}

fn project_name(
    workspaces: &HashMap<String, WorkspaceRow>,
    session_id: &str,
) -> Option<String> {
    let mut current = workspaces.get(session_id)?.parent.as_str();
    let mut hops = 0;
    while !current.is_empty() && hops < 16 {
        let ws = workspaces.get(current)?;
        if ws.kind == PROJECT_WORKSPACE_KIND {
            return normalize_line(&ws.name);
        }
        current = ws.parent.as_str();
        hops += 1;
    }
    None
}

fn build_subagent_links(
    session_id: &str,
    current_conversation: i64,
    convs: &[ConversationRow],
) -> SubagentLinks {
    let mut conv_to_name = HashMap::new();
    let mut name_to_conv = HashMap::new();
    let mut active_names = HashMap::new();
    for conv in convs {
        if !conv.subagent {
            continue;
        }
        let name = conv.name.trim();
        if name.is_empty() {
            continue;
        }
        conv_to_name.insert(conv.conversation.clone(), name.to_owned());
        if conv.archived {
            name_to_conv
                .entry(name.to_owned())
                .or_insert_with(|| conv.conversation.clone());
        } else {
            active_names.insert(name.to_owned(), conv.conversation.clone());
        }
    }
    name_to_conv.extend(active_names);
    SubagentLinks {
        session_id: session_id.to_owned(),
        current_conversation,
        conv_to_name,
        name_to_conv,
    }
}

fn links_from_metadata(
    session: &Session,
    current_conversation: i64,
) -> SubagentLinks {
    let session_id = text(&session.source_metadata["session_id"]);
    let session_id = if session_id.is_empty() {
        parse_session_target(&session.id).0
    } else {
        session_id
    };
    let mut conv_to_name = HashMap::new();
    let mut name_to_conv = HashMap::new();
    if let Some(map) = session.source_metadata["subagents"].as_object() {
        for (conv_key, value) in map {
            if let Some(name) =
                value.as_str().map(str::trim).filter(|s| !s.is_empty())
            {
                conv_to_name.insert(conv_key.clone(), name.to_owned());
                name_to_conv.insert(name.to_owned(), conv_key.clone());
            }
        }
    }
    if let Some(name_map) =
        session.source_metadata["subagent_names"].as_object()
    {
        for (name, value) in name_map {
            if let Some(conv_key) =
                value.as_str().map(str::trim).filter(|s| !s.is_empty())
            {
                name_to_conv.insert(name.clone(), conv_key.to_owned());
            }
        }
    }
    SubagentLinks {
        session_id: session_id.to_owned(),
        current_conversation,
        conv_to_name,
        name_to_conv,
    }
}

fn subagent_conversation_ids(
    main_conv: i64,
    server_convs: &[ConversationRow],
    durable_convs: &HashMap<i64, ConversationMeta>,
) -> Vec<i64> {
    let mut ids = BTreeSet::new();
    for conv in server_convs {
        if conv.subagent
            && let Ok(id) = conv.conversation.trim().parse::<i64>()
            && id > 0
            && id != main_conv
        {
            ids.insert(id);
        }
    }
    for meta in durable_convs.values() {
        if meta.id > 0
            && meta.id != main_conv
            && (meta.owner_conversation_id != 0
                || meta.parent_conversation_id.is_some())
        {
            ids.insert(meta.id);
        }
    }
    ids.into_iter().collect()
}

fn ms_to_timestamp(ms: Option<i64>) -> Option<Timestamp> {
    #[allow(
        clippy::cast_precision_loss,
        reason = "Epoch milliseconds fit within exact f64 range past year 200000"
    )]
    ms.and_then(|v| epoch_seconds(v as f64 / 1000.0))
}

#[derive(Clone, Copy)]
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

fn stat_from_metadata(
    metadata: &std::fs::Metadata,
) -> Option<(StatState, Timestamp)> {
    let modified = metadata.modified().ok()?;
    let timestamp = Timestamp::try_from(modified).ok()?;
    let state = StatState::Present {
        is_dir: metadata.is_dir(),
        mtime_ns: crate::storage::source_io::system_time_nanos(modified),
        ctime_ns: crate::storage::source_io::changed_time(metadata),
        size: metadata.len(),
    };
    Some((state, timestamp))
}

// Empty 0-byte WAL files hold zero frames, and read-only SQLite opens can bump
// their ctime without changing data.
fn wal_stat(path: &Path) -> (StatState, Option<Timestamp>, bool) {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            (StatState::Unreadable, None, false)
        }
        Ok(metadata) if metadata.len() == 0 => (StatState::Missing, None, true),
        Ok(metadata) => stat_from_metadata(&metadata)
            .map_or((StatState::Unreadable, None, false), |(state, ts)| {
                (state, Some(ts), true)
            }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            (StatState::Missing, None, true)
        }
        Err(_) => (StatState::Unreadable, None, false),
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

fn worker_cache_key(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if path.is_absolute() {
        return Some(text.to_owned());
    }
    let abs = std::path::absolute(path).ok()?;
    let abs_text = abs.to_str()?;
    Some(format!("{abs_text}|{text}"))
}

fn child_cache_key(worker_key: &str, child_id: &str) -> String {
    format!("{worker_key}#{child_id}")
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

fn hash_opt_i64(hasher: &mut Sha256, value: Option<i64>) {
    match value {
        Some(num) => {
            hasher.update([1u8]);
            hasher.update(num.to_le_bytes());
        }
        None => hasher.update([0u8]),
    }
}

fn catalog_digest(
    instance_name: &str,
    server_db_str: Option<&str>,
    session_id: &str,
    catalog: &ServerCatalog,
) -> String {
    let mut hasher = Sha256::new();
    hash_str(&mut hasher, instance_name);
    hash_opt_str(&mut hasher, server_db_str);
    hash_str(&mut hasher, session_id);

    let project = project_name(&catalog.workspaces, session_id);
    hash_opt_str(&mut hasher, project.as_deref());

    let workspace = catalog
        .workspaces
        .get(session_id)
        .filter(|ws| ws.kind == SESSION_WORKSPACE_KIND);
    if let Some(ws) = workspace {
        hasher.update([1u8]);
        hash_str(&mut hasher, &ws.name);
        hash_opt_i64(&mut hasher, ws.made_at);
        hash_opt_i64(&mut hasher, ws.touched_at);
        hasher.update([u8::from(ws.archived)]);
    } else {
        hasher.update([0u8]);
    }

    if let Some(agent) = catalog.agents.get(session_id) {
        hasher.update([1u8]);
        hash_str(&mut hasher, &agent.agent_thing);
        hash_opt_i64(&mut hasher, agent.created_at);
        hash_opt_i64(&mut hasher, agent.last_message_at);
        hash_opt_i64(&mut hasher, agent.answered_at);
        hash_str(&mut hasher, &agent.model);
        hash_str(&mut hasher, &agent.directory);
        hash_str(&mut hasher, &agent.stand_in);
        hasher.update(agent.main.to_le_bytes());

        let convs = catalog
            .conversations
            .get(&agent.agent_thing)
            .map_or(&[][..], Vec::as_slice);
        hasher.update((convs.len() as u64).to_le_bytes());
        for conv in convs {
            hash_str(&mut hasher, &conv.conversation);
            hash_str(&mut hasher, &conv.name);
            hash_str(&mut hasher, &conv.model);
            hash_str(&mut hasher, &conv.directory);
            hash_opt_i64(&mut hasher, conv.last_activity_at);
            hasher.update([
                u8::from(conv.archived),
                u8::from(conv.subagent),
                u8::from(conv.forked),
            ]);
        }

        if let Some(forked) = catalog.forked_at.get(&agent.agent_thing) {
            hasher.update((forked.len() as u64).to_le_bytes());
            for (conv_key, at) in forked {
                hash_str(&mut hasher, conv_key);
                hasher.update(at.to_le_bytes());
            }
        } else {
            hasher.update(0u64.to_le_bytes());
        }
    } else {
        hasher.update([0u8]);
    }

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn worker_fingerprint(
    worker_state: StatState,
    wal_state: StatState,
    instance_name: &str,
    server_db_str: Option<&str>,
    session_id: &str,
    catalog: &ServerCatalog,
) -> Option<String> {
    let mut fp = String::with_capacity(140);
    if !append_stat(&mut fp, worker_state) {
        return None;
    }
    fp.push_str("|wal:");
    if !append_stat(&mut fp, wal_state) {
        return None;
    }
    fp.push('|');
    fp.push_str(CACHE_FINGERPRINT_VERSION);
    fp.push_str("|cat:");
    fp.push_str(&catalog_digest(
        instance_name,
        server_db_str,
        session_id,
        catalog,
    ));
    Some(fp)
}

fn worker_latest_server_timestamp(
    session_id: &str,
    catalog: &ServerCatalog,
) -> Option<Timestamp> {
    let agent = catalog.agents.get(session_id);
    let workspace = catalog
        .workspaces
        .get(session_id)
        .filter(|ws| ws.kind == SESSION_WORKSPACE_KIND);
    let server_convs = agent
        .and_then(|a| catalog.conversations.get(&a.agent_thing))
        .map_or(&[][..], Vec::as_slice);
    [
        workspace.and_then(|w| w.made_at),
        workspace.and_then(|w| w.touched_at),
        agent.and_then(|a| a.created_at),
        agent.and_then(|a| a.last_message_at),
        agent.and_then(|a| a.answered_at),
    ]
    .into_iter()
    .chain(server_convs.iter().map(|c| c.last_activity_at))
    .filter_map(ms_to_timestamp)
    .max()
}

fn can_prune_worker(
    cutoff: Option<Cutoff>,
    file_latest: Option<Timestamp>,
    session_id: &str,
    catalog: &ServerCatalog,
) -> bool {
    let Some(since) = cutoff.map(Cutoff::since) else {
        return false;
    };
    let Some(file_latest) = file_latest else {
        return false;
    };
    if file_latest >= since {
        return false;
    }
    worker_latest_server_timestamp(session_id, catalog)
        .is_none_or(|server_ts| server_ts < since)
}

enum WorkerProbe {
    Skip,
    Candidate {
        worker_path: PathBuf,
        mtime: Timestamp,
        key: String,
        fingerprint: String,
    },
    Uncached {
        worker_path: PathBuf,
        mtime: Timestamp,
    },
}

fn probe_worker(
    instance: &PiInstance,
    server_db_str: Option<&str>,
    session_id: &str,
    catalog: &ServerCatalog,
    cutoff: Option<Cutoff>,
    cacheable: bool,
) -> WorkerProbe {
    let worker_path = instance
        .dir
        .join("workers")
        .join(session_id)
        .join("store.sqlite");
    let Ok(worker_meta) = std::fs::metadata(&worker_path) else {
        return WorkerProbe::Skip;
    };
    if !worker_meta.is_file() {
        return WorkerProbe::Skip;
    }

    let worker_stat = stat_from_metadata(&worker_meta);
    let mut wal_os = worker_path.as_os_str().to_owned();
    wal_os.push("-wal");
    let (wal_state, wal_mtime, wal_ok) = wal_stat(Path::new(&wal_os));

    let file_latest = if wal_ok {
        worker_stat.map(|(_, worker_ts)| {
            wal_mtime.map_or(worker_ts, |wal_ts| worker_ts.max(wal_ts))
        })
    } else {
        None
    };

    if can_prune_worker(cutoff, file_latest, session_id, catalog) {
        return WorkerProbe::Skip;
    }

    let mtime =
        worker_stat.map_or(Timestamp::UNIX_EPOCH, |(_, worker_ts)| worker_ts);
    if cacheable
        && let Some((worker_state, _)) = worker_stat
        && let Some(key) = worker_cache_key(&worker_path)
        && let Some(fingerprint) = worker_fingerprint(
            worker_state,
            wal_state,
            &instance.name,
            server_db_str,
            session_id,
            catalog,
        )
    {
        return WorkerProbe::Candidate {
            worker_path,
            mtime,
            key,
            fingerprint,
        };
    }

    WorkerProbe::Uncached { worker_path, mtime }
}

fn file_mtime(path: &Path) -> Timestamp {
    path.metadata()
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| Timestamp::try_from(time).ok())
        .unwrap_or(Timestamp::UNIX_EPOCH)
}

fn passes_cutoff(session: &Session, cutoff: Option<Cutoff>) -> bool {
    match cutoff {
        None => true,
        Some(Cutoff::Created(since)) => session.created_at >= since,
        Some(Cutoff::Updated(since)) => session.updated_at >= since,
    }
}

struct SessionBuildContext<'a> {
    instance: &'a PiInstance,
    server_db_str: Option<&'a str>,
    session_id: &'a str,
    worker_path: &'a Path,
    mtime: Timestamp,
    project: Option<String>,
    agent: Option<&'a AgentRow>,
    workspace: Option<&'a WorkspaceRow>,
    server_convs: &'a [ConversationRow],
    catalog: &'a ServerCatalog,
}

fn build_subagent_session(
    ctx: &SessionBuildContext<'_>,
    conv_id: i64,
    summary: TranscriptSummary,
    durable_meta: Option<&ConversationMeta>,
) -> Session {
    let conv_key = conv_id.to_string();
    let conv_row = ctx.server_convs.iter().find(|c| c.conversation == conv_key);
    let child_id = format!("{}.{conv_id}", ctx.session_id);

    let created_at = ms_to_timestamp(summary.first_time)
        .or_else(|| ms_to_timestamp(ctx.agent.and_then(|a| a.created_at)))
        .unwrap_or(ctx.mtime);
    let updated_at = [
        ms_to_timestamp(summary.last_time),
        ms_to_timestamp(conv_row.and_then(|c| c.last_activity_at)),
        Some(created_at),
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(created_at);

    let subagent_name = conv_row
        .map(|c| c.name.trim())
        .filter(|name| !name.is_empty())
        .and_then(normalize_line);
    let directory = conv_row
        .map(|c| c.directory.as_str())
        .filter(|d| !d.is_empty())
        .or_else(|| ctx.agent.map(|a| a.directory.as_str()))
        .unwrap_or_default()
        .to_owned();
    let model = summary
        .first_model
        .or_else(|| {
            conv_row
                .map(|c| c.model.as_str())
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            ctx.agent
                .map(|a| a.model.as_str())
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let title = subagent_name
        .clone()
        .or(summary.first_prompt)
        .unwrap_or_else(|| format!("Subagent {conv_id}"));
    let forked = conv_row.is_some_and(|c| c.forked)
        || durable_meta.is_some_and(|m| m.parent_conversation_id.is_some());
    let forked_at = ctx
        .agent
        .and_then(|a| {
            ctx.catalog
                .forked_at
                .get(&a.agent_thing)
                .and_then(|map| map.get(&conv_key))
                .copied()
        })
        .or_else(|| durable_meta.and_then(|m| m.parent_at));
    let archived = conv_row.is_some_and(|c| c.archived)
        || ctx.workspace.is_some_and(|w| w.archived);

    let mut child_session = Session::new(
        child_id,
        title,
        ctx.worker_path.to_path_buf(),
        created_at,
        updated_at,
    );
    child_session.directory = directory;
    child_session.model = model;
    child_session.project.clone_from(&ctx.project);
    child_session.message_count = Some(summary.message_count);
    child_session.source_metadata = json!({
        "pi": ctx.instance.name,
        "server_db": ctx.server_db_str,
        "session_id": ctx.session_id,
        "conversation_id": conv_id,
        "session_kind": "subagent",
        "parent_session_id": ctx.session_id,
        "subagent_name": subagent_name,
        "forked": forked,
        "forked_at": forked_at,
        "archived": archived,
    });
    child_session
}

fn build_main_session(
    ctx: &SessionBuildContext<'_>,
    main_conv: i64,
    main_summary: TranscriptSummary,
    subtargets: Vec<String>,
) -> Session {
    let main_links =
        build_subagent_links(ctx.session_id, main_conv, ctx.server_convs);
    let main_conv_key = main_conv.to_string();
    let main_conv_row = ctx
        .server_convs
        .iter()
        .find(|c| c.conversation == main_conv_key);
    let created_at = ms_to_timestamp(ctx.workspace.and_then(|w| w.made_at))
        .or_else(|| ms_to_timestamp(ctx.agent.and_then(|a| a.created_at)))
        .or_else(|| ms_to_timestamp(main_summary.first_time))
        .unwrap_or(ctx.mtime);
    let updated_at = [
        ms_to_timestamp(main_summary.last_time),
        ms_to_timestamp(ctx.agent.and_then(|a| a.last_message_at)),
        ms_to_timestamp(ctx.agent.and_then(|a| a.answered_at)),
        ms_to_timestamp(ctx.workspace.and_then(|w| w.touched_at)),
        Some(created_at),
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(created_at);

    let directory = main_conv_row
        .map(|c| c.directory.as_str())
        .filter(|d| !d.is_empty())
        .or_else(|| {
            ctx.agent
                .map(|a| a.directory.as_str())
                .filter(|d| !d.is_empty())
        })
        .unwrap_or_default()
        .to_owned();
    let model = main_summary
        .first_model
        .or_else(|| {
            main_conv_row
                .map(|c| c.model.as_str())
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            ctx.agent
                .map(|a| a.model.as_str())
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default();

    let stand_in = ctx
        .agent
        .map(|a| a.stand_in.trim())
        .filter(|s| !s.is_empty());
    let ws_title = ctx
        .workspace
        .map(|w| w.name.trim())
        .filter(|name| !name.is_empty())
        .filter(|name| {
            stand_in != Some(*name) || main_summary.first_prompt.is_none()
        })
        .and_then(normalize_line);
    let title = ws_title
        .or(main_summary.first_prompt)
        .or_else(|| basename(&directory))
        .unwrap_or_else(|| "Untitled Session".into());

    let mut main_session = Session::new(
        ctx.session_id.to_owned(),
        title,
        ctx.worker_path.to_path_buf(),
        created_at,
        updated_at,
    );
    main_session.directory = directory;
    main_session.model = model;
    main_session.project.clone_from(&ctx.project);
    main_session.message_count = Some(main_summary.message_count);
    main_session.subtargets = subtargets;
    main_session.source_metadata = json!({
        "pi": ctx.instance.name,
        "server_db": ctx.server_db_str,
        "session_id": ctx.session_id,
        "conversation_id": main_conv,
        "session_kind": "main",
        "archived": ctx.workspace.is_some_and(|w| w.archived),
        "subagents": main_links.conv_to_name,
        "subagent_names": main_links.name_to_conv,
    });
    main_session
}

fn inspect_worker(
    instance: &PiInstance,
    server_db_str: Option<&str>,
    session_id: &str,
    worker_path: &Path,
    mtime: Timestamp,
    catalog: &ServerCatalog,
) -> crate::Result<Vec<Session>> {
    let agent = catalog.agents.get(session_id);
    let workspace = catalog
        .workspaces
        .get(session_id)
        .filter(|ws| ws.kind == SESSION_WORKSPACE_KIND);
    let server_convs = agent
        .and_then(|a| catalog.conversations.get(&a.agent_thing))
        .map_or(&[][..], Vec::as_slice);
    let main_conv = agent.map_or(1, |a| a.main);

    let connection = connect(worker_path)?;
    let durable_convs = load_conversations(&connection)?;
    let child_conv_ids =
        subagent_conversation_ids(main_conv, server_convs, &durable_convs);
    let mut summaries = summarize_conversations(
        &connection,
        &child_conv_ids,
        Some(main_conv),
        &durable_convs,
    )?;

    let ctx = SessionBuildContext {
        instance,
        server_db_str,
        session_id,
        worker_path,
        mtime,
        project: project_name(&catalog.workspaces, session_id),
        agent,
        workspace,
        server_convs,
        catalog,
    };

    let mut subagent_sessions = Vec::new();
    let mut subtargets = Vec::new();
    for conv_id in child_conv_ids {
        let summary = summaries.remove(&conv_id).unwrap_or_default();
        if summary.message_count == 0 {
            continue;
        }
        let child_session = build_subagent_session(
            &ctx,
            conv_id,
            summary,
            durable_convs.get(&conv_id),
        );
        subtargets.push(child_session.id.clone());
        subagent_sessions.push(child_session);
    }

    let main_summary = summaries.remove(&main_conv).unwrap_or_default();
    if main_summary.message_count == 0 && subtargets.is_empty() {
        return Ok(Vec::new());
    }
    let main_session =
        build_main_session(&ctx, main_conv, main_summary, subtargets);

    let mut out = Vec::with_capacity(subagent_sessions.len() + 1);
    out.push(main_session);
    out.extend(subagent_sessions);
    Ok(out)
}

fn inspect_subagent(
    instance: &PiInstance,
    server_db_str: Option<&str>,
    session_id: &str,
    conv_id: i64,
    worker_path: &Path,
    mtime: Timestamp,
    catalog: &ServerCatalog,
) -> crate::Result<Option<Session>> {
    let agent = catalog.agents.get(session_id);
    let workspace = catalog
        .workspaces
        .get(session_id)
        .filter(|ws| ws.kind == SESSION_WORKSPACE_KIND);
    let server_convs = agent
        .and_then(|a| catalog.conversations.get(&a.agent_thing))
        .map_or(&[][..], Vec::as_slice);
    let main_conv = agent.map_or(1, |a| a.main);

    let connection = connect(worker_path)?;
    let durable_convs = load_conversations(&connection)?;
    let child_conv_ids =
        subagent_conversation_ids(main_conv, server_convs, &durable_convs);
    if !child_conv_ids.contains(&conv_id) {
        return Ok(None);
    }
    let mut summaries =
        summarize_conversations(&connection, &[conv_id], None, &durable_convs)?;
    let summary = summaries.remove(&conv_id).unwrap_or_default();
    if summary.message_count == 0 {
        return Ok(None);
    }

    let ctx = SessionBuildContext {
        instance,
        server_db_str,
        session_id,
        worker_path,
        mtime,
        project: project_name(&catalog.workspaces, session_id),
        agent,
        workspace,
        server_convs,
        catalog,
    };
    Ok(Some(build_subagent_session(
        &ctx,
        conv_id,
        summary,
        durable_convs.get(&conv_id),
    )))
}

fn worker_session_ids(
    instance: &PiInstance,
    catalog: &ServerCatalog,
) -> crate::Result<Vec<String>> {
    let mut ids: BTreeSet<String> = catalog.agents.keys().cloned().collect();
    let workers_dir = instance.dir.join("workers");
    if workers_dir.is_dir() {
        for entry in crate::storage::source_io::at(
            &workers_dir,
            std::fs::read_dir(&workers_dir),
        )? {
            let entry = entry?;
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if name.is_empty() || name.starts_with('.') || ids.contains(name) {
                continue;
            }
            let is_dir = match entry.file_type() {
                Ok(ft) if ft.is_dir() => true,
                Ok(ft) if ft.is_symlink() => entry.path().is_dir(),
                Ok(_) => false,
                Err(_) => entry.path().is_dir(),
            };
            if is_dir {
                ids.insert(name.to_owned());
            }
        }
    }
    Ok(ids.into_iter().collect())
}

fn load_instance_catalog(
    instance: &PiInstance,
) -> (Option<PathBuf>, ServerCatalog, Vec<SessionFailure>) {
    let server_db = instance.dir.join("server/store.sqlite");
    if !server_db.exists() {
        return (None, ServerCatalog::default(), Vec::new());
    }
    match load_server_catalog(&server_db) {
        Ok(catalog) => (Some(server_db), catalog, Vec::new()),
        Err(error) => (
            Some(server_db.clone()),
            ServerCatalog::default(),
            vec![SessionFailure {
                source: crate::storage::source_io::path_text(&server_db),
                error,
            }],
        ),
    }
}

fn load_instance_catalog_for_session(
    instance: &PiInstance,
    session_id: &str,
) -> (Option<PathBuf>, ServerCatalog, Vec<SessionFailure>) {
    let server_db = instance.dir.join("server/store.sqlite");
    if !server_db.exists() {
        return (None, ServerCatalog::default(), Vec::new());
    }
    match load_server_catalog_for_session(&server_db, session_id) {
        Ok(catalog) => (Some(server_db), catalog, Vec::new()),
        Err(error) => (
            Some(server_db.clone()),
            ServerCatalog::default(),
            vec![SessionFailure {
                source: crate::storage::source_io::path_text(&server_db),
                error,
            }],
        ),
    }
}

struct WorkerMiss {
    index: usize,
    worker_path: PathBuf,
    mtime: Timestamp,
    cache: Option<(String, String)>,
}

fn read_cached_worker(
    reader: &mut crate::providers::discovery_cache::CacheReader<'_>,
    worker_key: &str,
    fingerprint: &str,
) -> Option<Vec<Session>> {
    let main_session = reader.get(PROVIDER_NAME, worker_key, fingerprint)?;
    if main_session.subtargets.is_empty() {
        return Some(vec![main_session]);
    }
    let mut sessions = Vec::with_capacity(main_session.subtargets.len() + 1);
    for child_id in &main_session.subtargets {
        let child_key = child_cache_key(worker_key, child_id);
        let child = reader.get(PROVIDER_NAME, &child_key, fingerprint)?;
        sessions.push(child);
    }
    sessions.insert(0, main_session);
    Some(sessions)
}

fn encode_worker_cache_entries(
    worker_key: &str,
    fingerprint: &str,
    sessions: &[Session],
    out: &mut Vec<(String, String, String)>,
) {
    let Some((main_session, children)) = sessions.split_first() else {
        return;
    };
    let mut encoded = Vec::with_capacity(sessions.len());
    let Ok(main_json) = serde_json::to_string(main_session) else {
        return;
    };
    encoded.push((worker_key.to_owned(), fingerprint.to_owned(), main_json));
    for child in children {
        let Ok(child_json) = serde_json::to_string(child) else {
            return;
        };
        encoded.push((
            child_cache_key(worker_key, &child.id),
            fingerprint.to_owned(),
            child_json,
        ));
    }
    out.extend(encoded);
}

impl Provider for PiRoam {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery> {
        let instances = self.instances()?;
        if instances.is_empty() {
            return Ok(Discovery::default());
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
        let mut discovery = Discovery {
            available: true,
            ..Discovery::default()
        };
        let mut cache_slot: Option<Option<DiscoveryCache>> = None;

        for instance in &instances {
            let (server_db, catalog, failures) =
                load_instance_catalog(instance);
            let server_catalog_ok = failures.is_empty();
            discovery.failures.extend(failures);
            let session_ids = match worker_session_ids(instance, &catalog) {
                Ok(ids) => ids,
                Err(error) => {
                    discovery.failures.push(SessionFailure {
                        source: crate::storage::source_io::path_text(
                            &instance.dir.join("workers"),
                        ),
                        error,
                    });
                    continue;
                }
            };
            if session_ids.is_empty() {
                continue;
            }
            let server_db_str = server_db
                .as_deref()
                .map(crate::storage::source_io::path_text);

            let mut probes = Vec::with_capacity(session_ids.len());
            if session_ids.len() >= PARALLEL_PROBE_THRESHOLD {
                crate::parallel::ordered(
                    &session_ids,
                    |session_id| {
                        probe_worker(
                            instance,
                            server_db_str.as_deref(),
                            session_id,
                            &catalog,
                            cutoff,
                            server_catalog_ok,
                        )
                    },
                    |probed| {
                        probes.push(probed);
                        Ok(())
                    },
                )?;
            } else {
                for session_id in &session_ids {
                    probes.push(probe_worker(
                        instance,
                        server_db_str.as_deref(),
                        session_id,
                        &catalog,
                        cutoff,
                        server_catalog_ok,
                    ));
                }
            }

            let has_candidates = probes
                .iter()
                .any(|probe| matches!(probe, WorkerProbe::Candidate { .. }));
            let active_cache = if has_candidates {
                cache_slot
                    .get_or_insert_with(|| {
                        self.open_discovery_cache(&instances)
                    })
                    .as_mut()
            } else {
                None
            };

            let mut slots: Vec<Option<Vec<Session>>> =
                vec![None; session_ids.len()];
            let mut misses: Vec<WorkerMiss> = Vec::new();

            if let Some(cache) = active_cache.as_deref() {
                let mut reader_misses = Vec::new();
                let read_ok = cache
                    .with_reader(|reader| {
                        for (index, probed) in probes.iter().enumerate() {
                            match probed {
                                WorkerProbe::Skip => {}
                                WorkerProbe::Candidate {
                                    worker_path,
                                    mtime,
                                    key,
                                    fingerprint,
                                } => {
                                    if let Some(sessions) = read_cached_worker(
                                        reader,
                                        key,
                                        fingerprint,
                                    ) {
                                        slots[index] = Some(sessions);
                                    } else {
                                        reader_misses.push(WorkerMiss {
                                            index,
                                            worker_path: worker_path.clone(),
                                            mtime: *mtime,
                                            cache: Some((
                                                key.clone(),
                                                fingerprint.clone(),
                                            )),
                                        });
                                    }
                                }
                                WorkerProbe::Uncached {
                                    worker_path,
                                    mtime,
                                } => {
                                    reader_misses.push(WorkerMiss {
                                        index,
                                        worker_path: worker_path.clone(),
                                        mtime: *mtime,
                                        cache: None,
                                    });
                                }
                            }
                        }
                    })
                    .is_some();
                if read_ok {
                    misses = reader_misses;
                } else {
                    for (index, probed) in probes.into_iter().enumerate() {
                        match probed {
                            WorkerProbe::Skip => {}
                            WorkerProbe::Candidate {
                                worker_path,
                                mtime,
                                ..
                            }
                            | WorkerProbe::Uncached { worker_path, mtime } => {
                                misses.push(WorkerMiss {
                                    index,
                                    worker_path,
                                    mtime,
                                    cache: None,
                                });
                            }
                        }
                    }
                }
            } else {
                for (index, probed) in probes.into_iter().enumerate() {
                    match probed {
                        WorkerProbe::Skip => {}
                        WorkerProbe::Candidate {
                            worker_path, mtime, ..
                        }
                        | WorkerProbe::Uncached { worker_path, mtime } => {
                            misses.push(WorkerMiss {
                                index,
                                worker_path,
                                mtime,
                                cache: None,
                            });
                        }
                    }
                }
            }

            if !misses.is_empty() {
                let mut pending_writes: Vec<(String, String, String)> =
                    Vec::new();
                let mut handle_result =
                    |miss: &WorkerMiss, result: crate::Result<Vec<Session>>| {
                        match result {
                            Ok(sessions) => {
                                if !sessions.is_empty()
                                    && let Some((key, fingerprint)) =
                                        miss.cache.as_ref()
                                {
                                    encode_worker_cache_entries(
                                        key,
                                        fingerprint,
                                        &sessions,
                                        &mut pending_writes,
                                    );
                                }
                                slots[miss.index] = Some(sessions);
                            }
                            Err(error) => {
                                discovery.failures.push(SessionFailure {
                                    source:
                                        crate::storage::source_io::path_text(
                                            &miss.worker_path,
                                        ),
                                    error,
                                });
                            }
                        }
                    };

                if misses.len() == 1 {
                    let miss = &misses[0];
                    self.record_worker_open();
                    let result = inspect_worker(
                        instance,
                        server_db_str.as_deref(),
                        &session_ids[miss.index],
                        &miss.worker_path,
                        miss.mtime,
                        &catalog,
                    );
                    handle_result(miss, result);
                } else {
                    let this = &*self;
                    crate::parallel::ordered(
                        &misses,
                        |miss| {
                            this.record_worker_open();
                            let result = inspect_worker(
                                instance,
                                server_db_str.as_deref(),
                                &session_ids[miss.index],
                                &miss.worker_path,
                                miss.mtime,
                                &catalog,
                            );
                            (miss, result)
                        },
                        |(miss, result)| {
                            handle_result(miss, result);
                            Ok(())
                        },
                    )?;
                }

                if !pending_writes.is_empty()
                    && let Some(cache) = active_cache
                {
                    cache.put_batch(PROVIDER_NAME, &pending_writes);
                }
            }

            for sessions in slots.into_iter().flatten() {
                for session in sessions {
                    if passes_cutoff(&session, cutoff) {
                        discovery.sessions.push(session);
                    }
                }
            }
        }

        discovery
            .sessions
            .sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(discovery)
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup> {
        let instances = self.instances()?;
        if instances.is_empty() {
            return Ok(Lookup::default());
        }
        let (target_session_id, target_conv) = parse_session_target(id);
        if !is_safe_session_id(target_session_id) {
            return Ok(Lookup::default());
        }
        let mut lookup = Lookup::default();
        for instance in &instances {
            let worker = instance
                .dir
                .join("workers")
                .join(target_session_id)
                .join("store.sqlite");
            if !worker.is_file() {
                continue;
            }
            let (server_db, catalog, failures) =
                load_instance_catalog_for_session(instance, target_session_id);
            lookup.failures.extend(failures);
            let server_db_str = server_db
                .as_deref()
                .map(crate::storage::source_io::path_text);
            let mtime = file_mtime(&worker);
            self.record_worker_open();
            let found = if let Some(conv_id) = target_conv {
                inspect_subagent(
                    instance,
                    server_db_str.as_deref(),
                    target_session_id,
                    conv_id,
                    &worker,
                    mtime,
                    &catalog,
                )
            } else {
                inspect_worker(
                    instance,
                    server_db_str.as_deref(),
                    target_session_id,
                    &worker,
                    mtime,
                    &catalog,
                )
                .map(|sessions| {
                    sessions
                        .into_iter()
                        .find(|s| s.id == id || s.id == target_session_id)
                })
            };
            match found {
                Ok(Some(session)) => {
                    lookup.session = Some(session);
                    return Ok(lookup);
                }
                Ok(None) => {}
                Err(error) => lookup.failures.push(SessionFailure {
                    source: crate::storage::source_io::path_text(&worker),
                    error,
                }),
            }
        }
        Ok(lookup)
    }

    fn read(
        &self,
        session: &Session,
        _zh: bool,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        let path = &session.source_path;
        if !path.is_file() {
            return Err(self.missing(path)?);
        }
        let is_subagent =
            text(&session.source_metadata["session_kind"]) == "subagent";
        let conv_id = session.source_metadata["conversation_id"]
            .as_i64()
            .or_else(|| parse_session_target(&session.id).1)
            .unwrap_or(1);
        let links = links_from_metadata(session, conv_id);
        let connection = connect(path)?;
        let durable_convs = load_conversations(&connection)?;
        let entries =
            load_entries(&connection, conv_id, !is_subagent, &durable_convs)?;
        let parsed = parse(&entries, &links)?;
        let mut data = session.payload(parsed.messages, parsed.stats);
        if is_subagent
            && let Some(parent) = session.source_metadata["parent_session_id"]
                .as_str()
                .filter(|v| !v.is_empty())
        {
            data.extra.insert(
                "parent_session_id".into(),
                Value::String(parent.to_owned()),
            );
        }
        Ok(data)
    }

    fn search_roots(&self) -> crate::Result<Vec<(&'static str, PathBuf)>> {
        self.roots.search_roots()
    }

    fn change_sources(&self, session: &Session) -> Vec<PathBuf> {
        change_sources(&session.source_path)
    }

    fn source_root(&self) -> &Path {
        self.roots.owned()
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        self.roots.select()
    }

    fn supports_format(&self, format: OutputFormat) -> bool {
        format != OutputFormat::Raw
    }
}

#[cfg(test)]
mod tests;
