pub(super) mod wire;

use crate::providers::contract::{Provider, RawExport, Window, source_roots};
use crate::providers::error::ProviderError;
use crate::providers::files::{
    self as file_sessions, SourceFiles, SourceRoots,
};
use crate::providers::kimi::{timestamp, title};
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData, Stats};
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const STATE: &str = "state.json";
const WIRE: &str = "wire.jsonl";
const AGENTS_DIR: &str = "agents";
const MAIN_AGENT: &str = "main";

struct WireParts<'a> {
    session_dir: &'a Path,
    session_id: &'a OsStr,
    agent_id: &'a OsStr,
}

fn wire_parts(path: &Path) -> Option<WireParts<'_>> {
    if path.file_name()? != WIRE {
        return None;
    }
    let agent_dir = path.parent()?;
    let agent_id = agent_dir.file_name()?;
    let agents_dir = agent_dir.parent()?;
    if agents_dir.file_name()? != AGENTS_DIR {
        return None;
    }
    let session_dir = agents_dir.parent()?;
    let session_id = session_dir.file_name()?;
    Some(WireParts {
        session_dir,
        session_id,
        agent_id,
    })
}

fn wire_session_id(parts: &WireParts<'_>) -> String {
    let session_id = parts.session_id.to_string_lossy();
    let agent_id = parts.agent_id.to_string_lossy();
    if agent_id == MAIN_AGENT {
        session_id.into_owned()
    } else {
        format!("{session_id}.{agent_id}")
    }
}

fn matches_id(parts: &WireParts<'_>, id: &str) -> bool {
    let session_id = parts.session_id.to_string_lossy();
    let agent_id = parts.agent_id.to_string_lossy();
    if agent_id == MAIN_AGENT {
        session_id == id
    } else {
        id.strip_prefix(session_id.as_ref())
            .and_then(|rest| rest.strip_prefix('.'))
            .is_some_and(|rest| rest == agent_id)
    }
}

fn entry_matches_agent(entry: &Value, agent_id: &str) -> bool {
    let explicit_id = ["id", "agentId", "agent_id", "key"]
        .into_iter()
        .find_map(|key| entry.get(key).and_then(Value::as_str));
    match explicit_id {
        Some(id) => id == agent_id,
        None => entry.get("name").and_then(Value::as_str) == Some(agent_id),
    }
}

fn subagent_title(state: &Value, agent_id: &str) -> Option<String> {
    let entry = match state.get("agents")? {
        Value::Object(map) => map.get(agent_id)?,
        Value::Array(items) => items
            .iter()
            .find(|item| entry_matches_agent(item, agent_id))?,
        _ => return None,
    };
    if let Some(raw) = entry.as_str() {
        return title(raw);
    }
    ["title", "name", "description", "label"]
        .into_iter()
        .find_map(|key| entry.get(key).and_then(Value::as_str).and_then(title))
}

pub struct KimiCode {
    roots: SourceRoots,
    work_dirs: Option<HashMap<PathBuf, String>>,
}

struct Scan {
    state: Value,
    message_count: usize,
    prompt: Option<String>,
    model: Option<String>,
}

fn modified(path: &Path) -> crate::Result<Timestamp> {
    Timestamp::try_from(path.metadata()?.modified()?)
}

fn work_dirs(sessions: &Path) -> HashMap<PathBuf, String> {
    let mut work_dirs = HashMap::new();
    let index = sessions
        .parent()
        .unwrap_or(sessions)
        .join("session_index.jsonl");
    if index.is_file() {
        // The index only fills a missing working directory, so an unreadable
        // index leaves sessions listed without one.
        crate::providers::jsonl::scan(&index, &mut |_| Ok(()), |record, _| {
            if let (Some(session), Some(cwd)) =
                (record["sessionDir"].as_str(), record["workDir"].as_str())
                && let Ok(session) = std::path::absolute(session)
            {
                work_dirs.insert(session, cwd.to_owned());
            }
            Ok(())
        })
        .ok();
    }
    work_dirs
}

impl KimiCode {
    pub fn open() -> Self {
        Self {
            roots: SourceRoots::new(
                || {
                    file_sessions::environment_root(
                        "KIMI_CODE_HOME",
                        ".kimi-code",
                    )
                },
                "sessions",
                "data/kimi-code",
                "KIMI_CODE_HOME/sessions",
            ),
            work_dirs: None,
        }
    }

    fn files(&mut self) -> crate::Result<SourceFiles> {
        self.roots.files(Some(5), |path, base| {
            path.strip_prefix(base)
                .is_ok_and(|rel| rel.components().count() == 5)
                && wire_parts(path).is_some_and(|parts| {
                    parts.session_dir.join(STATE).is_file()
                })
        })
    }

    fn scan(wire_path: &Path) -> crate::Result<Scan> {
        let parts = wire_parts(wire_path)
            .ok_or("Kimi-Code wire path is not under agents/<id>/wire.jsonl")?;
        let state_path = parts.session_dir.join(STATE);
        let state = crate::compat::json::from_slice(
            &crate::storage::source_io::read(&state_path)?,
        )?;
        if !state.is_object() {
            return Err("session state must be a JSON object".into());
        }
        let meta = wire::scan_meta(wire_path)?;
        Ok(Scan {
            state,
            message_count: meta.message_count,
            prompt: meta.prompt,
            model: meta.model,
        })
    }

    fn work_dir(&mut self, session: &Path) -> String {
        let sessions = self.roots.base.clone();
        let work_dirs = self.work_dirs.get_or_insert_with(|| {
            sessions.as_deref().map(work_dirs).unwrap_or_default()
        });
        std::path::absolute(session)
            .ok()
            .and_then(|session| work_dirs.get(&session).cloned())
            .unwrap_or_default()
    }

    fn parse(
        &mut self,
        wire_path: &Path,
        scan: Scan,
    ) -> crate::Result<Option<Session>> {
        if scan.message_count == 0 {
            return Ok(None);
        }
        let parts = wire_parts(wire_path)
            .ok_or("Kimi-Code wire path is not under agents/<id>/wire.jsonl")?;
        let state_path = parts.session_dir.join(STATE);
        let state = &scan.state;
        let agent_id = parts.agent_id.to_string_lossy();
        let is_main = agent_id == MAIN_AGENT;
        let created_at = match timestamp(&state["createdAt"])
            .or_else(|| timestamp(&state["created_at"]))
        {
            Some(created_at) => created_at,
            None => modified(&state_path)?,
        };
        let updated_at = timestamp(&state["updatedAt"])
            .or_else(|| timestamp(&state["updated_at"]))
            .unwrap_or(created_at)
            .max(modified(wire_path)?);
        let session_title = if is_main {
            state["title"]
                .as_str()
                .and_then(title)
                .or_else(|| state["customTitle"].as_str().and_then(title))
        } else {
            subagent_title(state, agent_id.as_ref())
        }
        .or(scan.prompt)
        .unwrap_or_else(|| "Untitled Session".into());
        let directory = match state["workDir"]
            .as_str()
            .or_else(|| state["custom"]["cwd"].as_str())
        {
            Some(directory) => directory.to_owned(),
            None => self.work_dir(parts.session_dir),
        };
        let id = wire_session_id(&parts);
        Ok(Some(Session {
            directory,
            model: scan.model.unwrap_or_default(),
            message_count: Some(scan.message_count),
            ..Session::new(
                id,
                session_title,
                wire_path.to_owned(),
                created_at,
                updated_at,
            )
        }))
    }

    fn missing(
        &self,
        summary: &'static str,
        path: &Path,
    ) -> crate::Result<crate::Error> {
        Ok(ProviderError::missing(
            [summary; 2],
            path,
            Vec::new(),
            source_roots(self)?,
            vec![
                [
                    "Confirm `agents/*/wire.jsonl` in the Kimi-Code \
                     session directory has not been moved or cleaned up.",
                    "确认 Kimi-Code 会话目录中的 \
                     `agents/*/wire.jsonl` 没有被移动或清理。",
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

impl Provider for KimiCode {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Discovery> {
        self.work_dirs = None;
        file_sessions::discover_with_prune(
            "kimi-code",
            self.files()?,
            window,
            |path, metadata, since| match window {
                Window::All => false,
                Window::Created(_) | Window::Updated(_) => {
                    let Some(wire_mtime) = metadata
                        .modified()
                        .ok()
                        .and_then(|t| Timestamp::try_from(t).ok())
                    else {
                        return false;
                    };
                    let Some(state_mtime) = wire_parts(path)
                        .and_then(|parts| {
                            parts.session_dir.join(STATE).metadata().ok()
                        })
                        .and_then(|meta| meta.modified().ok())
                        .and_then(|t| Timestamp::try_from(t).ok())
                    else {
                        return false;
                    };
                    state_mtime.max(wire_mtime) < since
                }
            },
            Self::scan,
            |path, scan, _| self.parse(path, scan),
        )
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Lookup> {
        self.work_dirs = None;
        self.roots.select()?;
        let Some(base) = self.roots.base.clone() else {
            return Ok(crate::providers::contract::Lookup::default());
        };
        let mut candidates: Vec<(&str, &str)> = Vec::new();
        if file_sessions::is_safe_path_segment(id) {
            candidates.push((id, MAIN_AGENT));
        }
        for (dot_idx, _) in id.match_indices('.') {
            let sid = &id[..dot_idx];
            let aid = &id[dot_idx + 1..];
            if aid != MAIN_AGENT
                && file_sessions::is_safe_path_segment(sid)
                && file_sessions::is_safe_path_segment(aid)
            {
                candidates.push((sid, aid));
            }
        }
        // Session IDs are strictly determined by <bucket>/<sid>/agents/<aid>/wire.jsonl.
        if candidates.is_empty() {
            return Ok(crate::providers::contract::Lookup::default());
        }
        let entries = match std::fs::read_dir(&base) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(crate::providers::contract::Lookup::default());
            }
            Err(error) => return Err(error.into()),
        };
        let mut files = SourceFiles::default();
        for entry in entries {
            match entry {
                Ok(entry) => {
                    let bucket = entry.path();
                    for &(sid, aid) in &candidates {
                        let session_dir = bucket.join(sid);
                        let wire_path =
                            session_dir.join(AGENTS_DIR).join(aid).join(WIRE);
                        if wire_path.is_file()
                            && session_dir.join(STATE).is_file()
                        {
                            files.paths.push(wire_path);
                        }
                    }
                }
                Err(error) => files.failures.push(
                    crate::providers::contract::SessionFailure {
                        source: crate::storage::source_io::path_text(&base),
                        error: error.into(),
                    },
                ),
            }
        }
        file_sessions::find_cached(
            "kimi-code",
            Some(&base),
            files,
            id,
            |path| wire_parts(path).is_some_and(|parts| matches_id(&parts, id)),
            Self::scan,
            |path, scan| self.parse(path, scan),
        )
    }

    fn read(
        &self,
        session: &Session,
        _zh: bool,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        let path = &session.source_path;
        if !path.is_file() {
            return Err(self.missing("session source file is missing", path)?);
        }
        let transcript = wire::read(path, diagnostics)?;
        let mut messages = transcript.messages;
        crate::providers::text::clean_messages(&mut messages);
        let stats = Stats {
            message_count: messages.len(),
            total_input_tokens: transcript.input.into(),
            total_output_tokens: transcript.output.into(),
            total_tokens: Some(
                transcript.input.saturating_add(transcript.output).into(),
            ),
            ..Stats::default()
        };
        Ok(session.payload(messages, stats))
    }

    fn search_roots(&self) -> crate::Result<Vec<(&'static str, PathBuf)>> {
        self.roots.search_roots()
    }

    fn change_sources(&self, session: &Session) -> Vec<PathBuf> {
        let mut sources = Vec::with_capacity(2);
        if let Some(parts) = wire_parts(&session.source_path) {
            sources.push(parts.session_dir.join(STATE));
        }
        sources.push(session.source_path.clone());
        sources
    }

    fn source_root(&self) -> &Path {
        self.roots.owned()
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        self.roots.select()
    }

    fn raw_export(&self, session: &Session) -> crate::Result<RawExport> {
        let path = &session.source_path;
        if !path.is_file() {
            return Err(self.missing("raw session source is missing", path)?);
        }
        Ok(RawExport::File(path.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, SystemTime};

    fn set_mtime_days_ago(path: &Path, days: u64) {
        let old = SystemTime::now() - Duration::from_secs(days * 86_400);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    fn write_wire(
        session_dir: &Path,
        agent: &str,
        records: &[Value],
        days_ago: u64,
    ) -> PathBuf {
        let wire_path = session_dir.join(AGENTS_DIR).join(agent).join(WIRE);
        std::fs::create_dir_all(wire_path.parent().unwrap()).unwrap();
        let body = records
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&wire_path, format!("{body}\n")).unwrap();
        if days_ago > 0 {
            set_mtime_days_ago(&wire_path, days_ago);
        }
        wire_path
    }

    fn fixed_provider(root: &Path) -> KimiCode {
        KimiCode {
            roots: SourceRoots::fixed(
                root.to_owned(),
                "sessions",
                root.join("fallback"),
                "KIMI_CODE_HOME/sessions",
            ),
            work_dirs: None,
        }
    }

    #[test]
    fn updated_window_prunes_when_both_state_and_wire_are_stale() {
        let dir = tempfile::tempdir().unwrap();
        let write_sess = |id: &str,
                          state_days: u64,
                          main_days: u64,
                          sub_days: Option<u64>| {
            let sdir = dir.path().join("sessions/bucket").join(id);
            std::fs::create_dir_all(&sdir).unwrap();
            let state = sdir.join(STATE);
            std::fs::write(
                &state,
                json!({"createdAt": 1_700_000_000_000_i64, "workDir": "/w"})
                    .to_string(),
            )
            .unwrap();
            write_wire(
                &sdir,
                MAIN_AGENT,
                &[
                    json!({"type": "llm.request", "model": "kimi-k2"}),
                    json!({
                        "type": "context.append_message",
                        "time": 1_700_000_000_000_i64,
                        "message": {"role": "user", "content": format!("Task {id}")}
                    }),
                ],
                main_days,
            );
            if let Some(days) = sub_days {
                write_wire(
                    &sdir,
                    "sub-1",
                    &[json!({
                        "type": "context.append_message",
                        "time": 1_700_000_000_000_i64,
                        "message": {"role": "user", "content": format!("Sub {id}")}
                    })],
                    days,
                );
            }
            if state_days > 0 {
                set_mtime_days_ago(&state, state_days);
            }
        };

        write_sess("stale", 30, 30, Some(30));
        write_sess("wire-fresh", 30, 0, Some(30));
        write_sess("sub-fresh", 30, 30, Some(0));

        let mut provider = fixed_provider(dir.path());
        let recent = provider
            .discover(Window::Updated(7), &mut |_| Ok(()))
            .unwrap();
        let mut ids: Vec<&str> =
            recent.sessions.iter().map(|s| s.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec!["sub-fresh.sub-1", "wire-fresh"]);
    }

    #[test]
    fn discovers_reads_and_finds_main_and_subagent_wires() {
        let dir = tempfile::tempdir().unwrap();
        let sess_dir = dir.path().join("sessions/bucket/sess-1");
        std::fs::create_dir_all(&sess_dir).unwrap();
        let state_path = sess_dir.join(STATE);
        std::fs::write(
            &state_path,
            json!({
                "createdAt": 1_700_000_000_000_i64,
                "title": "Main Session",
                "agents": {
                    "sub-meta": {"description": "Inspect cache"},
                    "sub-empty-meta": {"title": "   "}
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("session_index.jsonl"),
            format!(
                "{}\n",
                json!({
                    "sessionDir": sess_dir.to_string_lossy(),
                    "workDir": "/indexed/work"
                })
            ),
        )
        .unwrap();

        let main_wire = write_wire(
            &sess_dir,
            MAIN_AGENT,
            &[
                json!({"type": "llm.request", "model": "kimi-k2"}),
                json!({
                    "type": "context.append_message",
                    "time": 1_700_000_000_000_i64,
                    "message": {"role": "user", "content": "Main task"}
                }),
            ],
            0,
        );
        let sub_meta_wire = write_wire(
            &sess_dir,
            "sub-meta",
            &[
                json!({"type": "llm.request", "model": "kimi-k2.5"}),
                json!({
                    "type": "context.append_message",
                    "time": 1_700_000_000_100_i64,
                    "message": {
                        "role": "user",
                        "origin": {"kind": "injection"},
                        "content": "Date reminder"
                    }
                }),
                json!({
                    "type": "context.append_message",
                    "time": 1_700_000_000_200_i64,
                    "message": {"role": "user", "content": "Subagent prompt"}
                }),
            ],
            0,
        );
        write_wire(
            &sess_dir,
            "sub-empty-meta",
            &[
                json!({
                    "type": "context.append_message",
                    "time": 1_700_000_000_300_i64,
                    "message": {
                        "role": "user",
                        "origin": {"kind": "injection"},
                        "content": "Injected only"
                    }
                }),
                json!({
                    "type": "context.append_message",
                    "time": 1_700_000_000_400_i64,
                    "message": {"role": "user", "content": "Fallback title"}
                }),
            ],
            0,
        );
        write_wire(
            &sess_dir,
            "sub-empty",
            &[json!({"type": "llm.request", "model": "kimi-k2"})],
            0,
        );
        let orphan_dir = dir.path().join("sessions/bucket/orphan");
        write_wire(
            &orphan_dir,
            "sub-orphan",
            &[json!({
                "type": "context.append_message",
                "time": 1_700_000_000_000_i64,
                "message": {"role": "user", "content": "No state"}
            })],
            0,
        );

        let arr_dir = dir.path().join("sessions/bucket/sess-2");
        std::fs::create_dir_all(&arr_dir).unwrap();
        std::fs::write(
            arr_dir.join(STATE),
            json!({
                "createdAt": 1_700_000_001_000_i64,
                "workDir": "/work/two",
                "agents": [
                    {"id": "worker-a", "label": "Array Worker"},
                    "ignored-non-object"
                ]
            })
            .to_string(),
        )
        .unwrap();
        write_wire(
            &arr_dir,
            "worker-a",
            &[json!({
                "type": "context.append_message",
                "time": 1_700_000_001_000_i64,
                "message": {"role": "user", "content": "Run checks"}
            })],
            0,
        );
        write_wire(
            &arr_dir,
            "worker-inj",
            &[json!({
                "type": "context.append_message",
                "time": 1_700_000_001_100_i64,
                "message": {
                    "role": "user",
                    "origin": {"kind": "injection"},
                    "content": "Date only"
                }
            })],
            0,
        );

        let mut provider = fixed_provider(dir.path());
        let discovered =
            provider.discover(Window::All, &mut |_| Ok(())).unwrap();
        let by_id: HashMap<&str, &Session> = discovered
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();

        assert_eq!(by_id.len(), 5);
        assert_eq!(by_id["sess-1"].title, "Main Session");
        assert_eq!(by_id["sess-1"].directory, "/indexed/work");
        assert_eq!(by_id["sess-1"].source_path, main_wire);
        assert_eq!(by_id["sess-1"].message_count, Some(1));

        let sub = by_id["sess-1.sub-meta"];
        assert_eq!(sub.title, "Inspect cache");
        assert_eq!(sub.directory, "/indexed/work");
        assert_eq!(sub.model, "kimi-k2.5");
        assert_eq!(sub.message_count, Some(2));
        assert_eq!(sub.source_path, sub_meta_wire);
        assert_eq!(
            provider.change_sources(sub),
            vec![state_path, sub_meta_wire.clone()]
        );
        match provider.raw_export(sub).unwrap() {
            RawExport::File(path) => assert_eq!(path, sub_meta_wire),
            RawExport::Session => panic!("expected RawExport::File"),
        }

        assert_eq!(by_id["sess-1.sub-empty-meta"].title, "Fallback title");
        assert_eq!(by_id["sess-2.worker-a"].title, "Array Worker");
        assert_eq!(by_id["sess-2.worker-inj"].title, "Untitled Session");

        let found_main = provider
            .find("sess-1", &mut |_| Ok(()))
            .unwrap()
            .session
            .unwrap();
        assert_eq!(found_main.id, "sess-1");
        assert_eq!(found_main.source_path, main_wire);

        let found_sub = provider
            .find("sess-1.sub-meta", &mut |_| Ok(()))
            .unwrap()
            .session
            .unwrap();
        assert_eq!(found_sub.id, "sess-1.sub-meta");
        assert_eq!(found_sub.source_path, sub_meta_wire);

        let data = provider.read(&found_sub, false, &mut |_| Ok(())).unwrap();
        assert_eq!(data.messages.len(), 2);
        assert_eq!(data.messages[0].role, "system");
        assert_eq!(data.messages[1].role, "user");
    }
}
