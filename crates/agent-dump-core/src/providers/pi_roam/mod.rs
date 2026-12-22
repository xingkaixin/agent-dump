mod transcript;

use crate::compat::value::text;
use crate::output::formats::OutputFormat;
use crate::providers::contract::{
    DiagnosticSink, Discovery, Lookup, Provider, SessionFailure, Window,
    source_roots,
};
use crate::providers::error::ProviderError;
use crate::providers::files::{self as file_sessions, Located, SourceRoots};
use crate::providers::sqlite::connection::{
    change_sources, connect, has_table,
};
use crate::providers::title::{basename, normalize_title};
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData, epoch_seconds};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use transcript::{
    ConversationMeta, SubagentLinks, load_conversations, load_entries, parse,
};

const AGENTS_TABLE: &str = "pi.sessions.store:pi.sessions.agents";
const CONVERSATIONS_TABLE: &str = "pi.sessions.store:pi.sessions.conversations";
const SETTINGS_TABLE: &str = "pi.sessions.store:pi.sessions.settings";
const WORKSPACES_TABLE: &str = "pi.things.store:pi.things.workspaces";
const SESSION_WORKSPACE_KIND: &str = "pi.sessions.session";
const PROJECT_WORKSPACE_KIND: &str = "pi.coding.project";

pub struct PiRoam {
    roots: SourceRoots,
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
    forked_at: HashMap<(String, String), i64>,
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

impl PiRoam {
    pub fn open() -> Self {
        Self {
            roots: SourceRoots::located(root_directory, "data/pi-roam"),
        }
    }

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

fn json_model_name(raw: &str) -> String {
    crate::compat::json::from_str(raw)
        .ok()
        .and_then(|v| v["model"].as_str().map(str::trim).map(str::to_owned))
        .unwrap_or_default()
}

fn json_location_folder(raw: &str) -> String {
    crate::compat::json::from_str(raw)
        .ok()
        .and_then(|v| v["folder"].as_str().map(str::trim).map(str::to_owned))
        .unwrap_or_default()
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
            let session: String = row.get(1)?;
            let main_raw = row.get::<_, Option<String>>(8)?.unwrap_or_default();
            let main = main_raw.trim().parse::<i64>().unwrap_or(1).max(1);
            let agent = AgentRow {
                agent_thing: row.get(0)?,
                created_at: positive_i64(row.get(2)?),
                model: json_model_name(
                    &row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                ),
                directory: json_location_folder(
                    &row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                ),
                last_message_at: positive_i64(row.get(5)?),
                answered_at: positive_i64(row.get(6)?),
                stand_in: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
                main,
            };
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
            let workspace: String = row.get(0)?;
            let archived: i64 = row.get(6)?;
            catalog.workspaces.insert(
                workspace,
                WorkspaceRow {
                    kind: row.get(1)?,
                    name: row.get(2)?,
                    parent: row.get(3)?,
                    made_at: positive_i64(row.get(4)?),
                    touched_at: positive_i64(row.get(5)?),
                    archived: archived != 0,
                },
            );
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
            let agent_thing: String = row.get(0)?;
            let conv = ConversationRow {
                conversation: row.get(1)?,
                name: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                model: json_model_name(
                    &row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                ),
                directory: json_location_folder(
                    &row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                ),
                last_activity_at: positive_i64(row.get(5)?),
                archived: row.get::<_, i64>(6)? != 0,
                subagent: row.get::<_, i64>(7)? != 0,
                forked: row.get::<_, i64>(8)? != 0,
            };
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
            let agent_thing: String = row.get(0)?;
            let conversation: String = row.get(1)?;
            let name: String = row.get(2)?;
            let forked_at: Option<i64> = row.get(3)?;
            if let Some(at) = forked_at.filter(|v| *v > 0) {
                catalog
                    .forked_at
                    .insert((agent_thing.clone(), conversation.clone()), at);
            }
            if !name.trim().is_empty()
                && let Some(list) = catalog.conversations.get_mut(&agent_thing)
                && let Some(item) =
                    list.iter_mut().find(|c| c.conversation == conversation)
                && item.name.trim().is_empty()
            {
                item.name = name;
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

fn inspect_session(
    instance: &PiInstance,
    server_db: Option<&Path>,
    session_id: &str,
    catalog: &ServerCatalog,
    cutoff: Option<Cutoff>,
) -> crate::Result<Vec<Session>> {
    let worker_path = instance
        .dir
        .join("workers")
        .join(session_id)
        .join("store.sqlite");
    if !worker_path.is_file() {
        return Ok(Vec::new());
    }

    let agent = catalog.agents.get(session_id);
    let workspace = catalog
        .workspaces
        .get(session_id)
        .filter(|ws| ws.kind == SESSION_WORKSPACE_KIND);
    let server_convs = agent
        .and_then(|a| catalog.conversations.get(&a.agent_thing))
        .map_or(&[][..], Vec::as_slice);
    let main_conv = agent.map_or(1, |a| a.main);

    let connection = connect(&worker_path)?;
    let durable_convs = load_conversations(&connection)?;
    let child_conv_ids =
        subagent_conversation_ids(main_conv, server_convs, &durable_convs);
    let project = project_name(&catalog.workspaces, session_id);
    let mtime = file_mtime(&worker_path);
    let server_db_str = server_db.map(crate::storage::source_io::path_text);

    let mut subagent_sessions = Vec::new();
    let mut subtargets = Vec::new();
    for conv_id in child_conv_ids {
        let conv_key = conv_id.to_string();
        let conv_row = server_convs.iter().find(|c| c.conversation == conv_key);
        let links = build_subagent_links(session_id, conv_id, server_convs);
        let entries =
            load_entries(&connection, conv_id, false, &durable_convs)?;
        let parsed = parse(&entries, &links)?;
        if parsed.messages.is_empty() {
            continue;
        }
        let child_id = format!("{session_id}.{conv_id}");
        subtargets.push(child_id.clone());

        let created_at = ms_to_timestamp(parsed.first_time)
            .or_else(|| ms_to_timestamp(agent.and_then(|a| a.created_at)))
            .unwrap_or(mtime);
        let updated_at = [
            ms_to_timestamp(parsed.last_time),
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
            .or_else(|| agent.map(|a| a.directory.as_str()))
            .unwrap_or_default()
            .to_owned();
        let model = parsed
            .first_model
            .or_else(|| {
                conv_row
                    .map(|c| c.model.as_str())
                    .filter(|m| !m.is_empty())
                    .map(str::to_owned)
            })
            .or_else(|| {
                agent
                    .map(|a| a.model.as_str())
                    .filter(|m| !m.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        let title = subagent_name
            .clone()
            .or(parsed.first_prompt)
            .unwrap_or_else(|| format!("Subagent {conv_id}"));
        let durable_meta = durable_convs.get(&conv_id);
        let forked = conv_row.is_some_and(|c| c.forked)
            || durable_meta.is_some_and(|m| m.parent_conversation_id.is_some());
        let forked_at = agent
            .and_then(|a| {
                catalog
                    .forked_at
                    .get(&(a.agent_thing.clone(), conv_key.clone()))
                    .copied()
            })
            .or_else(|| durable_meta.and_then(|m| m.parent_at));
        let archived = conv_row.is_some_and(|c| c.archived)
            || workspace.is_some_and(|w| w.archived);

        let mut child_session = Session::new(
            child_id,
            title,
            worker_path.clone(),
            created_at,
            updated_at,
        );
        child_session.directory = directory;
        child_session.model = model;
        child_session.project.clone_from(&project);
        child_session.message_count = Some(parsed.messages.len());
        child_session.source_metadata = json!({
            "pi": instance.name,
            "server_db": server_db_str,
            "session_id": session_id,
            "conversation_id": conv_id,
            "session_kind": "subagent",
            "parent_session_id": session_id,
            "subagent_name": subagent_name,
            "forked": forked,
            "forked_at": forked_at,
            "archived": archived,
        });
        if passes_cutoff(&child_session, cutoff) {
            subagent_sessions.push(child_session);
        }
    }

    let main_links = build_subagent_links(session_id, main_conv, server_convs);
    let main_entries =
        load_entries(&connection, main_conv, true, &durable_convs)?;
    let main_parsed = parse(&main_entries, &main_links)?;
    if main_parsed.messages.is_empty() && subtargets.is_empty() {
        return Ok(Vec::new());
    }

    let main_conv_key = main_conv.to_string();
    let main_conv_row = server_convs
        .iter()
        .find(|c| c.conversation == main_conv_key);
    let created_at = ms_to_timestamp(workspace.and_then(|w| w.made_at))
        .or_else(|| ms_to_timestamp(agent.and_then(|a| a.created_at)))
        .or_else(|| ms_to_timestamp(main_parsed.first_time))
        .unwrap_or(mtime);
    let updated_at = [
        ms_to_timestamp(main_parsed.last_time),
        ms_to_timestamp(agent.and_then(|a| a.last_message_at)),
        ms_to_timestamp(agent.and_then(|a| a.answered_at)),
        ms_to_timestamp(workspace.and_then(|w| w.touched_at)),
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
            agent
                .map(|a| a.directory.as_str())
                .filter(|d| !d.is_empty())
        })
        .unwrap_or_default()
        .to_owned();
    let model = main_parsed
        .first_model
        .or_else(|| {
            main_conv_row
                .map(|c| c.model.as_str())
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            agent
                .map(|a| a.model.as_str())
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default();

    let stand_in = agent.map(|a| a.stand_in.trim()).filter(|s| !s.is_empty());
    let ws_title = workspace
        .map(|w| w.name.trim())
        .filter(|name| !name.is_empty())
        .filter(|name| {
            stand_in != Some(*name) || main_parsed.first_prompt.is_none()
        })
        .and_then(normalize_line);
    let title = ws_title
        .or(main_parsed.first_prompt)
        .or_else(|| basename(&directory))
        .unwrap_or_else(|| "Untitled Session".into());

    let mut main_session = Session::new(
        session_id.to_owned(),
        title,
        worker_path,
        created_at,
        updated_at,
    );
    main_session.directory = directory;
    main_session.model = model;
    main_session.project = project;
    main_session.message_count = Some(main_parsed.messages.len());
    main_session.subtargets = subtargets;
    main_session.source_metadata = json!({
        "pi": instance.name,
        "server_db": server_db_str,
        "session_id": session_id,
        "conversation_id": main_conv,
        "session_kind": "main",
        "archived": workspace.is_some_and(|w| w.archived),
        "subagents": main_links.conv_to_name,
        "subagent_names": main_links.name_to_conv,
    });

    let mut out = Vec::with_capacity(subagent_sessions.len() + 1);
    if passes_cutoff(&main_session, cutoff) {
        out.push(main_session);
    }
    out.extend(subagent_sessions);
    Ok(out)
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
            let path = entry.path();
            if path.is_dir()
                && path.join("store.sqlite").is_file()
                && let Some(name) = entry.file_name().to_str()
                && !name.is_empty()
                && !name.starts_with('.')
            {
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
        for instance in &instances {
            let (server_db, catalog, failures) =
                load_instance_catalog(instance);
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
            for session_id in session_ids {
                match inspect_session(
                    instance,
                    server_db.as_deref(),
                    &session_id,
                    &catalog,
                    cutoff,
                ) {
                    Ok(sessions) => discovery.sessions.extend(sessions),
                    Err(error) => {
                        let worker = instance
                            .dir
                            .join("workers")
                            .join(&session_id)
                            .join("store.sqlite");
                        discovery.failures.push(SessionFailure {
                            source: crate::storage::source_io::path_text(
                                &worker,
                            ),
                            error,
                        });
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
                load_instance_catalog(instance);
            lookup.failures.extend(failures);
            match inspect_session(
                instance,
                server_db.as_deref(),
                target_session_id,
                &catalog,
                None,
            ) {
                Ok(sessions) => {
                    if let Some(found) = sessions.into_iter().find(|s| {
                        s.id == id
                            || (target_conv.is_none()
                                && s.id == target_session_id)
                    }) {
                        lookup.session = Some(found);
                        return Ok(lookup);
                    }
                }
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
        let mut sources = change_sources(&session.source_path);
        if let Some(server_db) = session.source_metadata["server_db"]
            .as_str()
            .filter(|v| !v.is_empty())
        {
            sources.extend(change_sources(Path::new(server_db)));
        }
        sources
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
