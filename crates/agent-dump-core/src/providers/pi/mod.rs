pub(super) mod transcript;

use crate::compat::value::{field, text, truthy};
use crate::providers::contract::{Provider, Window};
use crate::providers::error::LocalizedText;
use crate::providers::files::{
    self as file_sessions, Located, SourceFiles, SourceRoots,
};
use crate::providers::title::{basename, normalize_title};
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData, epoch_seconds, parse_timestamp};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Providers that keep Pi's session tree format.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Pi,
    Omp,
}

impl Kind {
    pub(super) const fn is_pi(self) -> bool {
        matches!(self, Self::Pi)
    }

    fn roots(self) -> SourceRoots {
        match self {
            Self::Pi => SourceRoots::located(session_directory, "data/pi"),
            Self::Omp => SourceRoots::located(omp_directory, "data/omp"),
        }
    }

    const fn agent(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Omp => "omp",
        }
    }

    const fn display_name(self) -> &'static str {
        match self {
            Self::Pi => "Pi",
            Self::Omp => "oh-my-pi",
        }
    }

    const fn location_hint(self) -> LocalizedText {
        match self {
            Self::Pi => [
                "Confirm the Pi session file is still under the Pi session \
                 directory or the local development data directory.",
                "确认 Pi 会话文件仍在 Pi 会话目录或本地开发数据目录。",
            ],
            Self::Omp => [
                "Confirm the oh-my-pi session file is still under the \
                 oh-my-pi session directory or the local development data \
                 directory.",
                "确认 oh-my-pi 会话文件仍在 oh-my-pi 会话目录\
                 或本地开发数据目录。",
            ],
        }
    }
}

pub struct Pi {
    kind: Kind,
    roots: SourceRoots,
}

struct Summary {
    header: Value,
    updated_at: Option<Timestamp>,
    model: String,
    title: Option<String>,
    message_count: Option<usize>,
}

fn session_directory() -> crate::Result<Located> {
    let independent = |sessions: PathBuf, label| Located {
        owner: sessions.clone(),
        sessions,
        label,
    };
    if let Some(sessions) =
        file_sessions::environment_path("PI_CODING_AGENT_SESSION_DIR")?
    {
        return Ok(independent(sessions, "PI_CODING_AGENT_SESSION_DIR"));
    }
    let (owner, agent, label) = if let Some(agent) =
        file_sessions::environment_path("PI_CODING_AGENT_DIR")?
    {
        (agent.clone(), agent, "PI_CODING_AGENT_DIR/sessions")
    } else {
        let home = file_sessions::environment_root("PI_HOME", ".pi")?;
        (home.clone(), home.join("agent"), "PI_HOME/agent/sessions")
    };
    if let Some(sessions) = settings_session_directory(&agent)? {
        return Ok(independent(sessions, "Pi settings.json sessionDir"));
    }
    Ok(Located {
        owner,
        sessions: agent.join("sessions"),
        label,
    })
}

fn omp_directory() -> crate::Result<Located> {
    if !cfg!(windows)
        && let Some(data) = file_sessions::environment_path("XDG_DATA_HOME")?
    {
        let owner = data.join("omp");
        if owner.exists() {
            return Ok(Located {
                sessions: owner.join("sessions"),
                owner,
                label: "XDG_DATA_HOME/omp/sessions",
            });
        }
    }
    let owner = file_sessions::environment_root("HOME", ".omp")?;
    Ok(Located {
        sessions: owner.join("agent/sessions"),
        owner,
        label: "~/.omp/agent/sessions",
    })
}

fn settings_session_directory(agent: &Path) -> crate::Result<Option<PathBuf>> {
    let Ok(bytes) =
        crate::storage::source_io::read(&agent.join("settings.json"))
    else {
        return Ok(None);
    };
    let Ok(settings) = crate::compat::json::from_slice(&bytes) else {
        return Ok(None);
    };
    let Some(directory) = settings["sessionDir"]
        .as_str()
        .map(str::trim)
        .filter(|directory| !directory.is_empty())
    else {
        return Ok(None);
    };
    // Pi resolves a relative sessionDir from its own working directory.
    let directory = file_sessions::expand_home(directory)?;
    Ok(directory.is_absolute().then_some(directory))
}

impl Pi {
    pub fn open(kind: Kind) -> Self {
        Self {
            kind,
            roots: kind.roots(),
        }
    }

    fn files(&mut self) -> crate::Result<SourceFiles> {
        self.roots.files(None, |path, _| {
            path.extension().is_some_and(|ext| ext == "jsonl")
        })
    }

    fn scan(path: &Path, kind: Kind) -> crate::Result<Option<Summary>> {
        let scan = crate::providers::jsonl::metadata(path, 20, None, true)?;
        let Some(first) = scan.header.as_ref() else {
            return Ok(None);
        };
        if kind.is_pi() {
            if !first.is_object() || text(&first["type"]) != "session" {
                return Ok(None);
            }
        } else if !first.is_object()
            || !matches!(text(&first["type"]), "session" | "title")
        {
            return Ok(None);
        }
        let mut updated_at = None;
        let mut model = String::new();
        for record in scan.records.iter().chain(scan.tail.iter()) {
            updated_at = updated_at.max(datetime(&record["timestamp"]));
            if model.is_empty() && record["type"] == "message" {
                text(&record["message"]["model"])
                    .trim()
                    .clone_into(&mut model);
            }
        }
        let (header, title, message_count) = if scan.complete {
            let transcript =
                transcript::Transcript::new(scan.records, kind, |_| Ok(()))?;
            let Some(header) = transcript.header else {
                return Ok(None);
            };
            if transcript.messages.is_empty() {
                return Ok(None);
            }
            if kind.is_pi() {
                transcript
                    .messages
                    .iter()
                    .find_map(|message| {
                        message
                            .model
                            .as_ref()
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                    })
                    .unwrap_or_default()
                    .clone_into(&mut model);
            }
            (header, transcript.title, Some(transcript.messages.len()))
        } else {
            let Some(header) =
                transcript::leading_session_header(&scan.records, kind)
                    .cloned()
            else {
                return Ok(None);
            };
            let (title, branch_model) = if kind.is_pi() {
                large_pi_branch_summary(path, &header)?
            } else {
                let mut titles = Titles::default();
                for record in scan.records.iter().chain(scan.tail.iter()) {
                    titles.add(record);
                }
                (titles.resolve(&header), model)
            };
            model = branch_model;
            (header, title, None)
        };
        Ok(Some(Summary {
            header,
            updated_at,
            model,
            title,
            message_count,
        }))
    }

    fn parse(
        path: &Path,
        summary: Option<Summary>,
    ) -> crate::Result<Option<Session>> {
        let Some(Summary {
            header,
            updated_at,
            model,
            title,
            message_count,
        }) = summary
        else {
            return Ok(None);
        };
        let id = if truthy(&header["id"]) {
            field(&header, "id").trim().to_owned()
        } else {
            path.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .trim()
                .to_owned()
        };
        if id.is_empty() {
            return Ok(None);
        }
        let created_at = datetime(&header["timestamp"])
            .unwrap_or(Timestamp::try_from(path.metadata()?.modified()?)?);
        let updated_at = updated_at
            .map_or(created_at, |updated_at| updated_at.max(created_at));
        let title = title
            .or_else(|| crate::providers::title::value_basename(&header["cwd"]))
            .or_else(|| {
                path.parent()
                    .and_then(|path| basename(&path.to_string_lossy()))
            })
            .unwrap_or_else(|| "Untitled Session".into());
        Ok(Some(Session {
            id,
            title,
            created_at,
            updated_at,
            subtargets: Vec::new(),
            source_metadata: serde_json::json!({
                "cwd": header.get("cwd").cloned().unwrap_or_else(|| "".into()),
            }),
            source_path: path.to_owned(),
            directory: text(&header["cwd"]).into(),
            version: header["version"].clone(),
            model,
            project: None,
            message_count,
        }))
    }
}

impl Provider for Pi {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Discovery> {
        let kind = self.kind;
        file_sessions::discover(
            kind.agent(),
            self.files()?,
            window,
            true,
            |path| Self::scan(path, kind),
            |path, summary, _| Self::parse(path, summary),
        )
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Lookup> {
        let kind = self.kind;
        let suffix = format!("{id}.jsonl");
        let files = self.files()?;
        file_sessions::find_cached(
            kind.agent(),
            self.roots.base.clone().as_deref(),
            files,
            id,
            |path| {
                path.file_name().is_some_and(|name| {
                    name.to_string_lossy().ends_with(&suffix)
                })
            },
            |path| Self::scan(path, kind),
            Self::parse,
        )
    }

    fn read(
        &self,
        session: &Session,
        _zh: bool,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        if !session.source_path.exists() {
            return Err(crate::providers::error::ProviderError::missing(
                ["session source file is missing"; 2],
                &session.source_path,
                Vec::new(),
                crate::providers::contract::source_roots(self)?,
                vec![
                    self.kind.location_hint(),
                    [
                        "Re-run `agent-dump --list` to confirm the session id \
                         still exists.",
                        "重新运行 `agent-dump --list` 确认会话 ID 是否仍存在。",
                    ],
                ],
            )
            .into());
        }
        crate::providers::pi::transcript::read(session, self.kind, diagnostics)
    }

    fn search_roots(&self) -> crate::Result<Vec<(&'static str, PathBuf)>> {
        self.roots.search_roots()
    }

    fn source_root(&self) -> &Path {
        self.roots.owned()
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        self.roots.select()
    }
}

pub fn datetime(value: &Value) -> Option<Timestamp> {
    if let Some(number) = value.as_f64() {
        return epoch_seconds(number / 1000.0);
    }
    parse_timestamp(value.as_str()?.trim())
}

#[derive(Default)]
pub struct Titles {
    named: Option<String>,
    slot: Option<String>,
    prompt: Option<String>,
}

impl Titles {
    pub fn add(&mut self, record: &Value) {
        self.add_with_replacement(record, None);
    }

    pub fn add_with_replacement(
        &mut self,
        record: &Value,
        replacement: Option<&Value>,
    ) {
        if replacement.is_some_and(Value::is_null) {
            return;
        }
        match text(&record["type"]) {
            "session_info" => {
                if let Some(name) = title(text(&record["name"])) {
                    self.named = Some(name);
                }
            }
            "title" => self.slot = title(text(&record["title"])),
            "message"
                if self.prompt.is_none()
                    && record["message"]["role"] == "user" =>
            {
                let content = transcript::effective_content(
                    &record["message"]["content"],
                    replacement,
                );
                self.prompt = title(&prompt_text(content));
            }
            _ => {}
        }
    }

    pub fn resolve(self, header: &Value) -> Option<String> {
        self.named
            .or(self.slot)
            .or_else(|| title(text(&header["title"])))
            .or(self.prompt)
    }
}

fn deserialize_present<'de, D>(
    deserializer: D,
) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    <Value as serde::Deserialize>::deserialize(deserializer).map(Some)
}

#[derive(serde::Deserialize)]
struct LargeBranchHeaderOnly {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(rename = "parentId", default)]
    parent_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(rename = "targetId", default)]
    target_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present")]
    replacement: Option<Value>,
}

#[derive(serde::Deserialize)]
struct LargeBranchUserMessage {
    #[serde(default)]
    role: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    content: Value,
    #[serde(default)]
    usage: Value,
}

#[derive(serde::Deserialize)]
struct LargeBranchModelMessage {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Value,
}

#[derive(serde::Deserialize)]
struct LargeBranchWithUserMessage {
    #[serde(flatten)]
    base: LargeBranchHeaderOnly,
    #[serde(default)]
    message: Option<LargeBranchUserMessage>,
}

#[derive(serde::Deserialize)]
struct LargeBranchWithModel {
    #[serde(flatten)]
    base: LargeBranchHeaderOnly,
    #[serde(default)]
    message: Option<LargeBranchModelMessage>,
}

struct LargeBranchEntry {
    kind: String,
    id: Option<String>,
    parent_id: Option<String>,
    name: Option<String>,
    target_id: Option<String>,
    replacement: Option<Value>,
    is_user: bool,
    user_prompt: Option<String>,
    model: Option<String>,
    has_usage: bool,
}

fn large_pi_branch_summary(
    path: &Path,
    header: &Value,
) -> crate::Result<(Option<String>, String)> {
    use std::collections::{HashMap, HashSet};
    use std::io::BufRead;

    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file);
    let mut buf = Vec::new();
    let mut titles = Titles::default();
    let mut entries = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let Ok(line) = std::str::from_utf8(&buf) else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (base, is_user, user_prompt, model, has_usage) =
            if trimmed.contains("user") || trimmed.contains("\\u") {
                let Ok(parsed) =
                    serde_json::from_str::<LargeBranchWithUserMessage>(trimmed)
                else {
                    continue;
                };
                match parsed.message {
                    Some(msg) => {
                        let model = msg
                            .model
                            .map(|m| m.trim().to_owned())
                            .filter(|m| !m.is_empty());
                        let has_usage = model.is_some()
                            && transcript::usage_is_positive(&msg.usage);
                        if msg.role == "user" {
                            let prompt = title(&prompt_text(&msg.content));
                            (parsed.base, true, prompt, model, has_usage)
                        } else {
                            (parsed.base, false, None, model, has_usage)
                        }
                    }
                    None => (parsed.base, false, None, None, false),
                }
            } else if trimmed.contains("model") {
                let Ok(parsed) =
                    serde_json::from_str::<LargeBranchWithModel>(trimmed)
                else {
                    continue;
                };
                let (model, has_usage) = match parsed.message {
                    Some(msg) => {
                        let model = msg
                            .model
                            .map(|m| m.trim().to_owned())
                            .filter(|m| !m.is_empty());
                        let has_usage = model.is_some()
                            && transcript::usage_is_positive(&msg.usage);
                        (model, has_usage)
                    }
                    None => (None, false),
                };
                (parsed.base, false, None, model, has_usage)
            } else {
                let Ok(parsed) =
                    serde_json::from_str::<LargeBranchHeaderOnly>(trimmed)
                else {
                    continue;
                };
                (parsed, false, None, None, false)
            };
        match base.kind.as_str() {
            "session" => {}
            "title" => {
                titles.slot = title(base.title.as_deref().unwrap_or_default());
            }
            _ => entries.push(LargeBranchEntry {
                kind: base.kind,
                id: base.id.filter(|id| !id.is_empty()),
                parent_id: base.parent_id.filter(|id| !id.is_empty()),
                name: base.name,
                target_id: base.target_id,
                replacement: base.replacement,
                is_user,
                user_prompt,
                model,
                has_usage,
            }),
        }
    }
    let active: Vec<usize> = match entries.iter().rposition(|e| e.id.is_some())
    {
        Some(leaf) => {
            let index: HashMap<&str, usize> = entries
                .iter()
                .enumerate()
                .filter_map(|(pos, entry)| Some((entry.id.as_deref()?, pos)))
                .collect();
            let mut branch = vec![leaf];
            let mut seen = HashSet::from([leaf]);
            while let Some(&parent) = branch
                .last()
                .and_then(|&pos| entries[pos].parent_id.as_deref())
                .and_then(|parent| index.get(parent))
            {
                if !seen.insert(parent) {
                    break;
                }
                branch.push(parent);
            }
            branch.reverse();
            branch
        }
        None => (0..entries.len()).collect(),
    };
    let mut edits: HashMap<&str, &Value> = HashMap::new();
    for &pos in &active {
        let entry = &entries[pos];
        if entry.kind == "context_edit"
            && let Some(target) = entry
                .target_id
                .as_deref()
                .map(str::trim)
                .filter(|target| !target.is_empty())
            && let Some(replacement) = entry.replacement.as_ref()
        {
            edits.insert(target, replacement);
        }
    }
    let mut model = String::new();
    for &pos in &active {
        let entry = &entries[pos];
        let replacement =
            entry.id.as_deref().and_then(|id| edits.get(id).copied());
        if replacement.is_some_and(Value::is_null) {
            continue;
        }
        match entry.kind.as_str() {
            "session_info" => {
                if let Some(name) = entry.name.as_deref().and_then(title) {
                    titles.named = Some(name);
                }
            }
            "message" => {
                let model_survives = replacement.is_none_or(|rep| {
                    transcript::replacement_survives(rep, entry.has_usage)
                });
                if model.is_empty()
                    && model_survives
                    && let Some(entry_model) = &entry.model
                {
                    entry_model.clone_into(&mut model);
                }
                if entry.is_user && titles.prompt.is_none() {
                    titles.prompt = match replacement {
                        Some(rep) => {
                            let content = transcript::effective_content(
                                &Value::Null,
                                Some(rep),
                            );
                            title(&prompt_text(content))
                        }
                        None => entry.user_prompt.clone(),
                    };
                }
            }
            _ => {}
        }
    }
    Ok((titles.resolve(header), model))
}

fn title(value: &str) -> Option<String> {
    crate::providers::text::clean(value)
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(normalize_title)
}

fn prompt_text(content: &Value) -> String {
    match content {
        Value::String(prompt) => prompt.clone(),
        Value::Array(items) => items
            .iter()
            .filter(|item| item["type"] == "text")
            .map(|item| text(&item["text"]))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::transcript::SessionFacets;
    use crate::session::Part;
    use serde_json::json;

    fn write_session(records: &[Value]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let body = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, body).unwrap();
        (dir, path)
    }

    fn expect_tool(part: &Part) -> &crate::session::ToolPart {
        let Part::Tool(tool) = part else {
            panic!("expected tool part");
        };
        tool
    }

    fn scan_and_read(records: &[Value], kind: Kind) -> (Session, SessionData) {
        let (_dir, path) = write_session(records);
        let summary = Pi::scan(&path, kind).unwrap();
        let session = Pi::parse(&path, summary).unwrap().unwrap();
        let mut noop = |_| Ok(());
        let data = transcript::read(&session, kind, &mut noop).unwrap();
        (session, data)
    }

    #[test]
    fn context_edit_deletes_replaces_and_drops_orphaned_tool_results() {
        let records = [
            json!({"type":"session","id":"ce","cwd":"/tmp/project","timestamp":1000}),
            json!({"type":"message","id":"u1","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Original prompt"}}),
            // Abandoned branch edit must not affect the active branch.
            json!({"type":"context_edit","id":"abandoned","parentId":"u1","timestamp":1002,"targetId":"u1","replacement":null}),
            json!({
                "type":"message","id":"partial","parentId":"u1","timestamp":1003,
                "message":{
                    "role":"assistant","model":"gemini-4-neon","stopReason":"error",
                    "usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"totalTokens":0,"cost":{"total":0}},
                    "content":[{"type":"toolCall","id":"hanging","name":"edit","arguments":{"path":"a.rs"}}]
                }
            }),
            json!({
                "type":"message","id":"orphan-res","parentId":"partial","timestamp":1003.5,
                "message":{"role":"toolResult","toolCallId":"hanging","toolName":"edit","content":[{"type":"text","text":"stale"}],"isError":false}
            }),
            json!({"type":"context_edit","id":"prune","parentId":"orphan-res","timestamp":1004,"targetId":"partial","replacement":null}),
            json!({
                "type":"message","id":"pruned-billed","parentId":"prune","timestamp":1004.5,
                "message":{
                    "role":"assistant","model":"gemini-3.8-flash","stopReason":"error",
                    "usage":{
                        "input":-100,"output":200,"cacheRead":1400,"cacheWrite":0,
                        "reasoning":200,"totalTokens":1500,"cost":{"total":0.012}
                    },
                    "content":[{"type":"thinking","thinking":"abandoned thought"}]
                }
            }),
            json!({"type":"context_edit","id":"prune-billed","parentId":"pruned-billed","timestamp":1004.6,"targetId":"pruned-billed","replacement":null}),
            json!({
                "type":"message","id":"a1","parentId":"prune-billed","timestamp":1005,
                "message":{
                    "role":"assistant","model":"gpt-5.4",
                    "content":[{"type":"toolCall","id":"c1","name":"read","arguments":{"path":"a.rs"}}]
                }
            }),
            json!({
                "type":"message","id":"r1","parentId":"a1","timestamp":1006,
                "message":{"role":"toolResult","toolCallId":"c1","toolName":"read","content":[{"type":"text","text":"secret output"}],"isError":false}
            }),
            json!({
                "type":"message","id":"a2","parentId":"r1","timestamp":1007,
                "message":{"role":"assistant","model":"gpt-5.4","content":[{"type":"text","text":"draft"}]}
            }),
            json!({"type":"custom_message","id":"cm1","parentId":"a2","timestamp":1008,"display":true,"content":"raw notice"}),
            json!({"type":"context_edit","id":"e-u1","parentId":"cm1","timestamp":1009,"targetId":"u1","replacement":"Edited prompt"}),
            json!({"type":"context_edit","id":"e-r1","parentId":"e-u1","timestamp":1010,"targetId":"r1","replacement":"[redacted]"}),
            json!({"type":"context_edit","id":"e-a2-1","parentId":"e-r1","timestamp":1011,"targetId":"a2","replacement":"first rewrite"}),
            json!({"type":"context_edit","id":"e-a2-2","parentId":"e-a2-1","timestamp":1012,"targetId":"a2","replacement":"final rewrite"}),
            json!({"type":"context_edit","id":"e-cm1","parentId":"e-a2-2","timestamp":1013,"targetId":"cm1","replacement":{"content":"edited notice"}}),
        ];

        let (session, data) = scan_and_read(&records, Kind::Pi);
        assert_eq!(session.title, "Edited prompt");
        assert_eq!(data.title, "Edited prompt");
        assert_eq!(session.message_count, Some(4));
        assert_eq!(data.stats.message_count, 4);
        assert_eq!(session.model, "gpt-5.4");
        assert_eq!(data.stats.total_input_tokens, 1300.into());
        assert_eq!(data.stats.total_output_tokens, 200.into());
        assert_eq!(data.stats.total_tokens, Some(1500.into()));
        assert_eq!(data.stats.total_cost.as_f64(), Some(0.012));

        let ids: Vec<&str> =
            data.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["u1", "a1", "a2", "cm1"]);
        assert!(matches!(
            &data.messages[0].parts[0],
            Part::Text(part) if part.text == "Edited prompt"
        ));
        let Part::Tool(read_tool) = &data.messages[1].parts[0] else {
            panic!("expected read tool part");
        };
        assert_eq!(read_tool.state["status"], "completed");
        assert_eq!(read_tool.state["output"][0]["text"], "[redacted]");
        assert!(matches!(
            &data.messages[2].parts[0],
            Part::Text(part) if part.text == "final rewrite"
        ));
        assert!(matches!(
            &data.messages[3].parts[0],
            Part::Text(part) if part.text == "edited notice"
        ));
    }

    #[test]
    fn splits_usage_reasoning_without_double_counting() {
        let records = [
            json!({"type":"session","id":"reasoning","cwd":"/tmp/project","timestamp":1000}),
            json!({"type":"message","id":"u","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Explain"}}),
            json!({
                "type":"message","id":"a","parentId":"u","timestamp":1002,
                "message":{
                    "role":"assistant","provider":"openai","model":"gpt-5.4",
                    "usage":{
                        "input":17546,"output":226,"cacheRead":0,"cacheWrite":0,
                        "reasoning":78,"totalTokens":17772,
                        "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0.02}
                    },
                    "content":[{"type":"text","text":"Done"}]
                }
            }),
        ];

        let (_session, data) = scan_and_read(&records, Kind::Pi);
        let tokens = &data.messages[1].tokens;
        assert_eq!(tokens["input"], 17546);
        assert_eq!(tokens["output"], 148);
        assert_eq!(tokens["reasoning"], 78);
        assert_eq!(tokens["total"], 17772);
        assert_eq!(data.stats.total_input_tokens, 17546.into());
        assert_eq!(data.stats.total_output_tokens, 226.into());
        assert_eq!(data.stats.total_tokens, Some(17772.into()));
        assert_eq!(data.stats.total_cost.as_f64(), Some(0.02));

        // OMP stays isolated from Pi's reasoning split.
        let (_omp_session, omp_data) = scan_and_read(&records, Kind::Omp);
        assert_eq!(omp_data.messages[1].tokens["output"], 226);
        assert!(!omp_data.messages[1].tokens.contains_key("reasoning"));
        assert_eq!(omp_data.stats.total_output_tokens, 226.into());
    }

    fn codemode_records() -> Vec<Value> {
        vec![
            json!({"type":"session","id":"cm","cwd":"/tmp/project","timestamp":1000}),
            json!({"type":"message","id":"u","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Update docs"}}),
            json!({
                "type":"message","id":"a","parentId":"u","timestamp":1002,
                "message":{
                    "role":"assistant","model":"gpt-5.4",
                    "content":[
                        {"type":"toolCall","id":"cm1","name":"codemode","arguments":{"code":"await tools.read({ path: 'AGENTS.md' })"}},
                        {"type":"toolCall","id":"other1","name":"bash","arguments":{"command":"echo hi"}},
                        {"type":"toolCall","id":"sib1","name":"read","arguments":{"path":"Cargo.toml"}}
                    ]
                }
            }),
            json!({
                "type":"message","id":"r-cm","parentId":"a","timestamp":1003,
                "message":{
                    "role":"toolResult","toolCallId":"cm1","toolName":"codemode","isError":false,
                    "content":[{"type":"text","text":"Script completed"}],
                    "details":{
                        "calls":[
                            {"id":"cm1/1","name":"read","args":"{\"path\":\"AGENTS.md\"}","status":"ok","durationMs":4.2},
                            {"id":"cm1/2","name":"write","args":"{\"path\":\"docs/report.md\",\"content\":\"very long truncated...","status":"ok","durationMs":2.1},
                            {"id":"cm1/3","name":"edit","args":"{\"path\":\"src/lib.rs\"}","status":"error","durationMs":1.0,"error":"oldText not found"},
                            {"id":"cm1/models.classify/1","name":"models.classify","args":"typesafe/jev-latest","status":"ok","durationMs":20.0,"cost":0.0001}
                        ]
                    },
                    "nestedCalls":{
                        "complete":true,
                        "calls":[
                            {"id":"cm1/1","name":"read","status":"ok","arguments":{"path":"AGENTS.md"},"durationMs":4},
                            {"id":"cm1/2","name":"write","status":"ok","argumentsBytes":32000,"durationMs":2},
                            {"id":"cm1/3","name":"edit","status":"error","arguments":{"path":"src/lib.rs","edits":[{"oldText":"a","newText":"b"}]},"durationMs":1,"error":"oldText not found"}
                        ]
                    }
                }
            }),
            json!({
                "type":"message","id":"r-other","parentId":"r-cm","timestamp":1003.5,
                "message":{
                    "role":"toolResult","toolCallId":"other1","toolName":"bash","isError":false,
                    "content":[{"type":"text","text":"hi"}],
                    "details":{"calls":[{"id":"ignored/1","name":"read","args":"{\"path\":\"ignored.rs\"}","status":"ok"}]}
                }
            }),
            json!({
                "type":"message","id":"r-sib","parentId":"r-other","timestamp":1004,
                "message":{
                    "role":"toolResult","toolCallId":"sib1","toolName":"read","isError":false,
                    "content":[{"type":"text","text":"[workspace]"}]
                }
            }),
        ]
    }

    #[test]
    fn expands_codemode_nested_calls_for_pi() {
        let records = codemode_records();
        let (session, data) = scan_and_read(&records, Kind::Pi);
        let parts = &data.messages[1].parts;
        let tools: Vec<&str> = parts
            .iter()
            .map(|part| expect_tool(part).tool.as_str())
            .collect();
        assert_eq!(
            tools,
            vec![
                "codemode",
                "read",
                "write",
                "edit",
                "models.classify",
                "bash",
                "read",
            ]
        );
        assert_eq!(expect_tool(&parts[0]).state["status"], "completed");
        assert_eq!(
            expect_tool(&parts[1]).state["arguments"],
            json!({"path": "AGENTS.md"})
        );
        assert_eq!(expect_tool(&parts[1]).state["metadata"]["durationMs"], 4);
        assert_eq!(
            expect_tool(&parts[2]).state["arguments"],
            json!({"path": "docs/report.md"})
        );
        assert_eq!(
            expect_tool(&parts[2]).state["metadata"]["argumentsBytes"],
            32000
        );
        assert_eq!(expect_tool(&parts[3]).state["status"], "error");
        assert_eq!(expect_tool(&parts[3]).state["error"], "oldText not found");
        assert_eq!(
            expect_tool(&parts[4]).state["arguments"],
            "typesafe/jev-latest"
        );
        assert_eq!(
            expect_tool(&parts[4]).state["metadata"]["cost"],
            json!(0.0001)
        );
        // Sibling call after spliced codemode children must still merge its result.
        assert_eq!(expect_tool(&parts[6]).state["status"], "completed");
        assert_eq!(
            expect_tool(&parts[6]).state["output"][0]["text"],
            "[workspace]"
        );

        let facets = SessionFacets::extract("pi", &session, &data);
        assert!(facets.has_error);
        assert_eq!(
            facets.files,
            vec![
                "agents.md".to_owned(),
                "cargo.toml".to_owned(),
                "docs/report.md".to_owned(),
                "src/lib.rs".to_owned(),
            ]
        );
    }

    #[test]
    fn codemode_expansion_does_not_affect_omp() {
        let records = codemode_records();
        let (_omp_session, omp_data) = scan_and_read(&records, Kind::Omp);
        let tools: Vec<&str> = omp_data.messages[1]
            .parts
            .iter()
            .map(|part| expect_tool(part).tool.as_str())
            .collect();
        assert_eq!(tools, vec!["codemode", "bash", "read"]);
    }

    #[test]
    fn preserves_unpruned_stop_reason_error_and_facets() {
        let records = [
            json!({"type":"session","id":"err","cwd":"/tmp/project","timestamp":1000}),
            json!({"type":"message","id":"u","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Run task"}}),
            json!({
                "type":"message","id":"pruned-err","parentId":"u","timestamp":1002,
                "message":{
                    "role":"assistant","model":"gemini-4-neon","stopReason":"error",
                    "errorMessage":"transient error",
                    "usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"totalTokens":0,"cost":{"total":0}},
                    "content":[]
                }
            }),
            json!({"type":"context_edit","id":"ce","parentId":"pruned-err","timestamp":1003,"targetId":"pruned-err","replacement":null}),
            json!({
                "type":"message","id":"terminal-err","parentId":"ce","timestamp":1004,
                "message":{
                    "role":"assistant","model":"gemini-4-neon","stopReason":"error",
                    "errorMessage":"429 Rate limit exceeded",
                    "usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"totalTokens":0,"cost":{"total":0}},
                    "content":[]
                }
            }),
            json!({
                "type":"message","id":"partial-err","parentId":"terminal-err","timestamp":1005,
                "message":{
                    "role":"assistant","model":"gpt-5.4","stopReason":"error",
                    "errorMessage":"Provider stopped with: MALFORMED_FUNCTION_CALL",
                    "usage":{"input":100,"output":50,"cacheRead":0,"cacheWrite":0,"reasoning":20,"totalTokens":150,"cost":{"total":0}},
                    "content":[
                        {"type":"thinking","thinking":"Checking command"},
                        {"type":"text","text":"Partial reply before failure"}
                    ]
                }
            }),
        ];

        let (session, data) = scan_and_read(&records, Kind::Pi);
        let ids: Vec<&str> =
            data.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["u", "terminal-err", "partial-err"]);
        assert_eq!(session.message_count, Some(3));
        assert!(matches!(
            &data.messages[1].parts[0],
            Part::Text(part) if part.text == "429 Rate limit exceeded"
        ));
        assert_eq!(
            data.messages[1].metadata.as_ref().unwrap()["error"],
            "429 Rate limit exceeded"
        );
        assert_eq!(data.messages[2].parts.len(), 3);
        assert!(matches!(
            &data.messages[2].parts[0],
            Part::Reasoning(part) if part.text == "Checking command"
        ));
        assert!(matches!(
            &data.messages[2].parts[1],
            Part::Text(part) if part.text == "Partial reply before failure"
        ));
        assert!(matches!(
            &data.messages[2].parts[2],
            Part::Text(part) if part.text == "Provider stopped with: MALFORMED_FUNCTION_CALL"
        ));
        assert_eq!(data.messages[2].tokens["output"], 30);
        assert_eq!(data.messages[2].tokens["reasoning"], 20);
        assert_eq!(data.stats.total_input_tokens, 100.into());
        assert_eq!(data.stats.total_output_tokens, 50.into());
        assert_eq!(data.stats.total_tokens, Some(150.into()));

        let facets = SessionFacets::extract("pi", &session, &data);
        assert!(facets.has_error);

        // When only a pruned error exists, SessionFacets.has_error must stay false.
        let pruned_only = [
            records[0].clone(),
            records[1].clone(),
            records[2].clone(),
            records[3].clone(),
        ];
        let (clean_session, clean_data) = scan_and_read(&pruned_only, Kind::Pi);
        assert_eq!(clean_data.messages.len(), 1);
        assert!(
            !SessionFacets::extract("pi", &clean_session, &clean_data)
                .has_error
        );
    }

    #[test]
    fn large_pi_file_applies_mid_file_active_branch_context_edits_for_title() {
        let filler = "x".repeat(300 * 1024);
        let records = [
            json!({"type":"session","id":"large-pi","cwd":"/tmp/project","timestamp":1000}),
            json!({
                "type":"message","id":"u1","parentId":null,"timestamp":1001,
                "message":{"role":"user","content":"Deleted secret prompt"}
            }),
            json!({
                "type":"message","id":"a1","parentId":"u1","timestamp":1002,
                "message":{"role":"assistant","model":"deleted-model","content":[{"type":"text","text":filler}]}
            }),
            json!({
                "type":"message","id":"u2","parentId":"a1","timestamp":1003,
                "message":{"role":"user","content":"Surviving active prompt"}
            }),
            json!({
                "type":"context_edit","id":"abandoned-edit","parentId":"u2","timestamp":1004,
                "targetId":"u2","replacement":{"content":"Abandoned branch title"}
            }),
            json!({
                "type":"context_edit","id":"active-delete","parentId":"u2","timestamp":1005,
                "targetId":"u1","replacement":null
            }),
            json!({
                "type":"context_edit","id":"delete-model","parentId":"active-delete","timestamp":1006,
                "targetId":"a1","replacement":null
            }),
            json!({
                "type":"message","id":"a2","parentId":"delete-model","timestamp":1007,
                "message":{"role":"assistant","content":[{"type":"text","text":"Final answer"}]}
            }),
        ];
        let (_dir, path) = write_session(&records);
        assert!(std::fs::metadata(&path).unwrap().len() > 256 * 1024);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        std::io::Write::write_all(&mut file, b"\n\xff\xfe").unwrap();

        let summary = Pi::scan(&path, Kind::Pi).unwrap().unwrap();
        assert_eq!(summary.message_count, None);
        let session = Pi::parse(&path, Some(summary)).unwrap().unwrap();
        assert_eq!(session.title, "Surviving active prompt");
        assert_eq!(session.model, "");
    }

    #[test]
    fn pi_clears_model_when_only_model_message_is_pruned_and_keeps_omp_isolated()
     {
        let records = [
            json!({"type":"session","id":"prune-model","cwd":"/tmp/project","timestamp":1000}),
            json!({
                "type":"message","id":"u1","parentId":null,"timestamp":1001,
                "message":{"role":"user","content":"Hello"}
            }),
            json!({
                "type":"message","id":"a1","parentId":"u1","timestamp":1002,
                "message":{"role":"assistant","model":"pruned-model","content":[{"type":"text","text":"Oops"}]}
            }),
            json!({
                "type":"context_edit","id":"e1","parentId":"a1","timestamp":1003,
                "targetId":"a1","replacement":null
            }),
        ];
        let (pi_session, _) = scan_and_read(&records, Kind::Pi);
        assert_eq!(pi_session.model, "");

        let omp_branch_records = [
            json!({"type":"session","id":"omp-branch","cwd":"/tmp/project","timestamp":1000}),
            json!({
                "type":"message","id":"u1","parentId":null,"timestamp":1001,
                "message":{"role":"user","content":"Hello"}
            }),
            json!({
                "type":"message","id":"a-abandoned","parentId":"u1","timestamp":1002,
                "message":{"role":"assistant","model":"first-model","content":[{"type":"text","text":"Old"}]}
            }),
            json!({
                "type":"message","id":"a-active","parentId":"u1","timestamp":1003,
                "message":{"role":"assistant","model":"second-model","content":[{"type":"text","text":"New"}]}
            }),
        ];
        let (omp_session, _) = scan_and_read(&omp_branch_records, Kind::Omp);
        assert_eq!(omp_session.model, "first-model");
    }

    #[test]
    fn total_from_provider_false_excludes_estimated_costs() {
        use crate::session::usage::SessionUsage;

        let estimated_only = [
            json!({"type":"session","id":"est","cwd":"/tmp/project","timestamp":1000}),
            json!({"type":"message","id":"u1","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Hello"}}),
            json!({
                "type":"message","id":"pruned","parentId":"u1","timestamp":1002,
                "message":{
                    "role":"assistant","model":"gpt-5.4",
                    "usage":{"input":100,"output":20,"totalTokens":120,"cost":{"total":0.04,"totalFromProvider":false}},
                    "content":[{"type":"text","text":"Pruned"}]
                }
            }),
            json!({"type":"context_edit","id":"ce","parentId":"pruned","timestamp":1003,"targetId":"pruned","replacement":null}),
            json!({
                "type":"message","id":"a1","parentId":"ce","timestamp":1004,
                "message":{
                    "role":"assistant","model":"gpt-5.4",
                    "usage":{"input":200,"output":50,"totalTokens":250,"cost":{"total":0.08,"totalFromProvider":false}},
                    "content":[{"type":"text","text":"Done"}]
                }
            }),
        ];
        for kind in [Kind::Pi, Kind::Omp] {
            let (session, data) = scan_and_read(&estimated_only, kind);
            let assistant = data
                .messages
                .iter()
                .find(|m| m.role == "assistant")
                .unwrap();
            assert!(!assistant.cost.is_f64());
            assert_eq!(assistant.cost, 0.into());
            assert!(!data.stats.has_recorded_cost);
            assert!(!data.stats.total_cost.is_f64());
            assert_eq!(data.stats.total_cost, 0.into());
            let usage = SessionUsage::from_session_data(&data, &session.model);
            assert_eq!(usage.totals.recorded_cost_usd, None);
            assert_eq!(usage.by_model["gpt-5.4"].recorded_cost_usd, None);
        }

        let mixed = [
            json!({"type":"session","id":"mix","cwd":"/tmp/project","timestamp":1000}),
            json!({"type":"message","id":"u1","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Compare"}}),
            json!({
                "type":"message","id":"a1","parentId":"u1","timestamp":1002,
                "message":{
                    "role":"assistant","model":"model-billed",
                    "usage":{"input":100,"output":40,"totalTokens":140,"cost":{"total":0.025,"totalFromProvider":true}},
                    "content":[{"type":"text","text":"Billed"}]
                }
            }),
            json!({
                "type":"message","id":"a2","parentId":"a1","timestamp":1003,
                "message":{
                    "role":"assistant","model":"model-free",
                    "usage":{"input":80,"output":20,"totalTokens":100,"cost":{"total":0,"totalFromProvider":true}},
                    "content":[{"type":"text","text":"Free"}]
                }
            }),
            json!({
                "type":"message","id":"a3","parentId":"a2","timestamp":1004,
                "message":{
                    "role":"assistant","model":"model-estimated",
                    "usage":{"input":300,"output":60,"totalTokens":360,"cost":{"total":0.15,"totalFromProvider":false}},
                    "content":[{"type":"text","text":"Estimated"}]
                }
            }),
            json!({
                "type":"message","id":"a4","parentId":"a3","timestamp":1005,
                "message":{
                    "role":"assistant","model":"model-bad-total",
                    "usage":{"input":50,"output":10,"totalTokens":60,"cost":{"totalFromProvider":true}},
                    "content":[{"type":"text","text":"Missing total"}]
                }
            }),
            json!({
                "type":"message","id":"a5","parentId":"a4","timestamp":1006,
                "message":{
                    "role":"assistant","model":"model-bad-total",
                    "usage":{"input":50,"output":10,"totalTokens":60,"cost":{"total":-0.2,"totalFromProvider":true}},
                    "content":[{"type":"text","text":"Negative total"}]
                }
            }),
            json!({
                "type":"message","id":"a6","parentId":"a5","timestamp":1007,
                "message":{
                    "role":"assistant","model":"model-bad-total",
                    "usage":{"input":50,"output":10,"totalTokens":60,"cost":{"total":"NaN","totalFromProvider":true}},
                    "content":[{"type":"text","text":"NaN total"}]
                }
            }),
        ];
        let (session, data) = scan_and_read(&mixed, Kind::Pi);
        assert!(data.stats.has_recorded_cost);
        assert_eq!(data.stats.total_cost.as_f64(), Some(0.025));
        assert!(data.messages[1].cost.is_f64());
        assert!(data.messages[2].cost.is_f64());
        assert!(!data.messages[3].cost.is_f64());
        assert!(!data.messages[4].cost.is_f64());
        assert!(!data.messages[5].cost.is_f64());
        assert!(!data.messages[6].cost.is_f64());

        let usage = SessionUsage::from_session_data(&data, &session.model);
        assert_eq!(usage.totals.recorded_cost_usd, Some(0.025));
        assert_eq!(
            usage.by_model["model-billed"].recorded_cost_usd,
            Some(0.025)
        );
        assert_eq!(usage.by_model["model-free"].recorded_cost_usd, Some(0.0));
        assert_eq!(usage.by_model["model-estimated"].recorded_cost_usd, None);
        assert_eq!(usage.by_model["model-bad-total"].recorded_cost_usd, None);
    }

    #[test]
    fn total_from_provider_true_and_legacy_preserve_recorded_costs() {
        use crate::session::usage::SessionUsage;

        let pruned_zero = [
            json!({"type":"session","id":"pzero","cwd":"/tmp/project","timestamp":1000}),
            json!({"type":"message","id":"u1","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Hi"}}),
            json!({
                "type":"message","id":"a1","parentId":"u1","timestamp":1002,
                "message":{
                    "role":"assistant","model":"free-model",
                    "usage":{"input":10,"output":5,"totalTokens":15,"cost":{"total":"0","totalFromProvider":true}},
                    "content":[{"type":"text","text":"Pruned free"}]
                }
            }),
            json!({"type":"context_edit","id":"ce","parentId":"a1","timestamp":1003,"targetId":"a1","replacement":null}),
        ];
        let (pz_session, pz_data) = scan_and_read(&pruned_zero, Kind::Pi);
        assert!(pz_data.stats.has_recorded_cost);
        assert_eq!(pz_data.stats.total_cost.as_f64(), Some(0.0));
        assert_eq!(
            SessionUsage::from_session_data(&pz_data, &pz_session.model)
                .totals
                .recorded_cost_usd,
            Some(0.0)
        );

        let legacy = [
            json!({"type":"session","id":"legacy","cwd":"/tmp/project","timestamp":1000}),
            json!({"type":"message","id":"u1","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Hi"}}),
            json!({
                "type":"message","id":"a1","parentId":"u1","timestamp":1002,
                "message":{
                    "role":"assistant","model":"legacy-model",
                    "usage":{"input":10,"output":5,"totalTokens":15,"cost":{"total":0.03}},
                    "content":[{"type":"text","text":"Legacy"}]
                }
            }),
        ];
        for kind in [Kind::Pi, Kind::Omp] {
            let (l_session, l_data) = scan_and_read(&legacy, kind);
            assert!(l_data.stats.has_recorded_cost);
            assert_eq!(
                SessionUsage::from_session_data(&l_data, &l_session.model)
                    .totals
                    .recorded_cost_usd,
                Some(0.03)
            );
        }
    }

    #[test]
    fn requires_leading_session_header_for_pi_and_allows_leading_title_for_omp()
    {
        let embedded_session = [
            json!({"type":"message","id":"u1","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Subagent log"}}),
            json!({"type":"session","id":"embedded","cwd":"/tmp/project","timestamp":1002}),
            json!({"type":"message","id":"a1","parentId":"u1","timestamp":1003,"message":{"role":"assistant","content":[{"type":"text","text":"Reply"}]}}),
        ];
        let (_dir, embedded_path) = write_session(&embedded_session);
        assert!(Pi::scan(&embedded_path, Kind::Pi).unwrap().is_none());
        assert!(Pi::scan(&embedded_path, Kind::Omp).unwrap().is_none());
        let tx = transcript::Transcript::new(
            embedded_session.to_vec(),
            Kind::Pi,
            |_| Ok(()),
        )
        .unwrap();
        assert!(tx.header.is_none());
        assert!(tx.messages.is_empty());

        let non_object_dir = tempfile::tempdir().unwrap();
        let non_object_path = non_object_dir.path().join("non-object.jsonl");
        std::fs::write(
            &non_object_path,
            format!(
                "[1,2]\n{}\n{}\n",
                json!({"type":"session","id":"late","cwd":"/tmp/project","timestamp":1000}),
                json!({"type":"message","id":"u1","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Hi"}})
            ),
        )
        .unwrap();
        assert!(Pi::scan(&non_object_path, Kind::Pi).unwrap().is_none());

        let blank_path = non_object_dir.path().join("leading-blank.jsonl");
        std::fs::write(
            &blank_path,
            format!(
                "\n   \n{}\n{}\n",
                json!({"type":"session","id":"blank-ok","cwd":"/tmp/project","timestamp":1000}),
                json!({"type":"message","id":"u1","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Hi"}})
            ),
        )
        .unwrap();
        assert!(Pi::scan(&blank_path, Kind::Pi).unwrap().is_some());

        let filler = "x".repeat(300 * 1024);
        let large_non_session = [
            json!({"type":"agent_event","id":"e1","timestamp":1000,"payload":"start"}),
            json!({"type":"session","id":"embedded-large","cwd":"/tmp/project","timestamp":1001}),
            json!({"type":"message","id":"u1","parentId":null,"timestamp":1002,"message":{"role":"user","content":filler}}),
        ];
        let (_large_dir, large_path) = write_session(&large_non_session);
        assert!(std::fs::metadata(&large_path).unwrap().len() > 256 * 1024);
        assert!(Pi::scan(&large_path, Kind::Pi).unwrap().is_none());

        let omp_leading_title = [
            json!({"type":"title","title":"Initial OMP title"}),
            json!({"type":"title","title":"Updated OMP title"}),
            json!({"type":"session","id":"omp-titled","cwd":"/tmp/omp","timestamp":1000}),
            json!({"type":"message","id":"u1","parentId":null,"timestamp":1001,"message":{"role":"user","content":"Prompt"}}),
        ];
        let (_omp_dir, omp_path) = write_session(&omp_leading_title);
        assert!(Pi::scan(&omp_path, Kind::Pi).unwrap().is_none());
        let (omp_session, omp_data) =
            scan_and_read(&omp_leading_title, Kind::Omp);
        assert_eq!(omp_session.id, "omp-titled");
        assert_eq!(omp_session.title, "Updated OMP title");
        assert_eq!(omp_data.title, "Updated OMP title");
        assert_eq!(omp_data.messages.len(), 1);

        let large_omp_leading_title = [
            json!({"type":"title","title":"Large OMP title"}),
            json!({"type":"session","id":"omp-large","cwd":"/tmp/omp","timestamp":1000}),
            json!({"type":"message","id":"u1","parentId":null,"timestamp":1001,"message":{"role":"user","content":filler}}),
        ];
        let (_large_omp_dir, large_omp_path) =
            write_session(&large_omp_leading_title);
        assert!(std::fs::metadata(&large_omp_path).unwrap().len() > 256 * 1024);
        assert!(Pi::scan(&large_omp_path, Kind::Pi).unwrap().is_none());
        let large_omp_summary =
            Pi::scan(&large_omp_path, Kind::Omp).unwrap().unwrap();
        let large_omp_session =
            Pi::parse(&large_omp_path, Some(large_omp_summary))
                .unwrap()
                .unwrap();
        assert_eq!(large_omp_session.id, "omp-large");
        assert_eq!(large_omp_session.title, "Large OMP title");
    }
}
