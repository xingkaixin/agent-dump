mod transcript;

use crate::providers::contract::{Provider, RawExport, Window, source_roots};
use crate::providers::error::ProviderError;
use crate::providers::files::{
    self as file_sessions, SourceFiles, SourceRoots,
};
use crate::providers::kimi::title;
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData, parse_timestamp};
use serde_json::Value;
use std::collections::HashMap;
#[cfg(test)]
use std::collections::HashSet;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const SUMMARY: &str = "summary.json";
const UPDATES: &str = "updates.jsonl";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SpawnScope {
    Project,
    Tree,
}

type SpawnParentMap = HashMap<String, Vec<(String, PathBuf)>>;
type SpawnCache =
    Mutex<HashMap<(SpawnScope, PathBuf), Arc<OnceLock<Arc<SpawnParentMap>>>>>;

pub struct Grok {
    roots: SourceRoots,
    spawn_parents: SpawnCache,
    #[cfg(test)]
    spawn_scans: AtomicUsize,
}

fn string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn timestamp(value: &Value) -> Option<Timestamp> {
    value.as_str().and_then(parse_timestamp)
}

fn model(session: &Session) -> Option<String> {
    string(&session.source_metadata["model"])
}

fn valid_summary_id(summary_path: &Path) -> Option<String> {
    if !std::fs::metadata(summary_path)
        .ok()
        .is_some_and(|meta| meta.is_file())
    {
        return None;
    }
    let bytes = crate::storage::source_io::read(summary_path).ok()?;
    let summary = crate::compat::json::from_slice_opt(&bytes)?;
    let info = &summary["info"];
    let id = string(&info["id"])?;
    string(&info["cwd"])?;
    Some(id)
}

use crate::compat::json::contains_bytes;

fn scan_updates_all_spawns(updates_path: &Path) -> Vec<(String, String)> {
    use std::io::BufRead;

    let Ok(updates_meta) = std::fs::metadata(updates_path) else {
        return Vec::new();
    };
    if !updates_meta.is_file() {
        return Vec::new();
    }
    let summary_path = updates_path.with_file_name(SUMMARY);
    if !std::fs::metadata(&summary_path)
        .ok()
        .is_some_and(|meta| meta.is_file())
    {
        return Vec::new();
    }
    let Ok(file) = crate::storage::source_io::open(updates_path) else {
        return Vec::new();
    };
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    let mut spawn_lines: Vec<Vec<u8>> = Vec::new();
    let mut has_rewind = false;
    loop {
        line.clear();
        let Ok(read) = reader.read_until(b'\n', &mut line) else {
            return Vec::new();
        };
        if read == 0 {
            break;
        }
        if !has_rewind && contains_bytes(&line, b"rewind_marker") {
            has_rewind = true;
        }
        if contains_bytes(&line, b"subagent_spawned") {
            spawn_lines.push(line.clone());
        }
    }
    if spawn_lines.is_empty() {
        return Vec::new();
    }
    let Some(summary_id) = valid_summary_id(&summary_path) else {
        return Vec::new();
    };
    let extract = |value: &Value| -> Option<(String, String)> {
        let event = transcript::unpack(value, 0)?;
        if !event.xai || event.update["sessionUpdate"] != "subagent_spawned" {
            return None;
        }
        let child_id = string(&event.update["child_session_id"])
            .or_else(|| string(&event.update["subagent_id"]))?;
        let parent_id = string(&event.update["parent_session_id"])
            .filter(|parent| parent != &child_id)
            .or_else(|| (summary_id != child_id).then(|| summary_id.clone()))?;
        Some((child_id, parent_id))
    };
    let mut pairs = Vec::new();
    if has_rewind {
        let mut records = Vec::new();
        if crate::providers::jsonl::scan(
            updates_path,
            &mut |_| Ok(()),
            |r, _| {
                records.push(r);
                Ok(())
            },
        )
        .is_err()
        {
            return Vec::new();
        }
        for index in transcript::canonical(&records, 0) {
            if let Some(pair) = extract(&records[index]) {
                pairs.push(pair);
            }
        }
        return pairs;
    }
    for raw in &spawn_lines {
        if let Some(value) = crate::compat::json::from_slice_opt(raw)
            && value.is_object()
            && let Some(pair) = extract(&value)
        {
            pairs.push(pair);
        }
    }
    pairs
}

fn build_spawn_parent_map(scope: SpawnScope, dir: &Path) -> SpawnParentMap {
    let mut candidates = Vec::new();
    match scope {
        SpawnScope::Project => {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let updates = entry.path().join(UPDATES);
                    candidates.push(updates);
                }
            }
        }
        SpawnScope::Tree => {
            if dir.is_dir() {
                for entry in walkdir::WalkDir::new(dir).into_iter().flatten() {
                    if entry.file_type().is_file()
                        && entry.file_name() == UPDATES
                    {
                        candidates.push(entry.into_path());
                    }
                }
            }
        }
    }
    candidates.sort();
    let mut map: SpawnParentMap = HashMap::new();
    let mut record = |path: &Path, pairs: Vec<(String, String)>| {
        for (child_id, parent_id) in pairs {
            map.entry(child_id)
                .or_default()
                .push((parent_id, path.to_path_buf()));
        }
    };
    if candidates.len() <= 2 {
        for path in &candidates {
            record(path, scan_updates_all_spawns(path));
        }
    } else {
        let _ = crate::parallel::ordered(
            &candidates,
            |path| (path, scan_updates_all_spawns(path)),
            |(path, pairs)| {
                record(path, pairs);
                Ok(())
            },
        );
    }
    map
}

#[cfg(test)]
fn scan_updates_for_parent(
    updates_path: &Path,
    child_id: &str,
    cutoff: Option<Timestamp>,
    stop: &AtomicBool,
) -> Option<String> {
    use std::io::BufRead;

    if stop.load(Ordering::Relaxed) {
        return None;
    }
    let updates_meta = std::fs::metadata(updates_path).ok()?;
    if !updates_meta.is_file() {
        return None;
    }
    if let Some(cutoff) = cutoff
        && updates_meta
            .modified()
            .ok()
            .and_then(|time| Timestamp::try_from(time).ok())
            .is_some_and(|modified| modified < cutoff)
    {
        return None;
    }
    let summary_path = updates_path.with_file_name(SUMMARY);
    if !std::fs::metadata(&summary_path)
        .ok()
        .is_some_and(|meta| meta.is_file())
    {
        return None;
    }
    let file = crate::storage::source_io::open(updates_path).ok()?;
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    let mut spawn_lines: Vec<Vec<u8>> = Vec::new();
    let mut has_rewind = false;
    let child_bytes = child_id.as_bytes();
    let mut lines_read = 0usize;
    loop {
        if lines_read.trailing_zeros() >= 8 && stop.load(Ordering::Relaxed) {
            return None;
        }
        lines_read += 1;
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            break;
        }
        if !has_rewind && contains_bytes(&line, b"rewind_marker") {
            has_rewind = true;
        }
        if contains_bytes(&line, b"subagent_spawned")
            && (contains_bytes(&line, child_bytes)
                || contains_bytes(&line, b"\\u"))
        {
            spawn_lines.push(line.clone());
        }
    }
    if spawn_lines.is_empty() || stop.load(Ordering::Relaxed) {
        return None;
    }
    let summary_id = valid_summary_id(&summary_path)?;
    let match_spawn = |value: &Value| -> Option<String> {
        let event = transcript::unpack(value, 0)?;
        if !event.xai || event.update["sessionUpdate"] != "subagent_spawned" {
            return None;
        }
        let spawned = string(&event.update["child_session_id"])
            .or_else(|| string(&event.update["subagent_id"]))?;
        if spawned != child_id {
            return None;
        }
        string(&event.update["parent_session_id"])
            .filter(|parent| parent != child_id)
            .or_else(|| (summary_id != child_id).then(|| summary_id.clone()))
    };
    if has_rewind {
        let mut records = Vec::new();
        crate::providers::jsonl::scan(updates_path, &mut |_| Ok(()), |r, _| {
            records.push(r);
            Ok(())
        })
        .ok()?;
        for index in transcript::canonical(&records, 0) {
            if let Some(parent) = match_spawn(&records[index]) {
                return Some(parent);
            }
        }
        return None;
    }
    for raw in &spawn_lines {
        if let Some(value) = crate::compat::json::from_slice_opt(raw)
            && value.is_object()
            && let Some(parent) = match_spawn(&value)
        {
            return Some(parent);
        }
    }
    None
}

#[cfg(test)]
fn scan_candidates_parallel(
    candidates: &[PathBuf],
    child_id: &str,
    cutoff: Option<Timestamp>,
) -> Option<String> {
    if candidates.is_empty() {
        return None;
    }
    let stop = AtomicBool::new(false);
    if candidates.len() <= 2 {
        return candidates.iter().find_map(|path| {
            scan_updates_for_parent(path, child_id, cutoff, &stop)
        });
    }
    let workers = std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get)
        .min(candidates.len());
    let next = AtomicUsize::new(0);
    let found: Mutex<Option<String>> = Mutex::new(None);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let (next, stop, found) = (&next, &stop, &found);
            scope.spawn(move || {
                loop {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = candidates.get(idx) else {
                        break;
                    };
                    if let Some(parent) =
                        scan_updates_for_parent(path, child_id, cutoff, stop)
                    {
                        {
                            let mut guard = found.lock().unwrap();
                            if guard.is_none() {
                                *guard = Some(parent);
                            }
                        }
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            });
        }
    });
    found.into_inner().unwrap()
}

#[cfg(test)]
fn find_spawn_parent(
    session_dir: &Path,
    base: Option<&Path>,
    child_id: &str,
    child_created_at: Timestamp,
) -> Option<String> {
    let summary_mtime = session_dir
        .join(SUMMARY)
        .metadata()
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| Timestamp::try_from(time).ok());
    let anchor =
        summary_mtime.map_or(child_created_at, |m| m.min(child_created_at));
    let cutoff = anchor.checked_sub(jiff::SignedDuration::from_secs(60)).ok();

    let mut checked = HashSet::new();
    checked.insert(session_dir.join(UPDATES));
    if let Some(project_dir) = session_dir.parent()
        && let Ok(entries) = std::fs::read_dir(project_dir)
    {
        let mut candidates = Vec::new();
        for entry in entries.flatten() {
            let updates = entry.path().join(UPDATES);
            if checked.insert(updates.clone()) {
                candidates.push(updates);
            }
        }
        if let Some(parent) =
            scan_candidates_parallel(&candidates, child_id, cutoff)
        {
            return Some(parent);
        }
    }
    let fallback_base;
    let search_base = if let Some(base) = base {
        Some(base)
    } else {
        fallback_base = session_dir
            .ancestors()
            .take(5)
            .find(|dir| dir.file_name().is_some_and(|name| name == "sessions"))
            .map(Path::to_path_buf);
        fallback_base.as_deref()
    };
    if let Some(base) = search_base.filter(|dir| dir.is_dir()) {
        let mut candidates = Vec::new();
        for entry in walkdir::WalkDir::new(base).into_iter().flatten() {
            if !entry.file_type().is_file() || entry.file_name() != UPDATES {
                continue;
            }
            let updates = entry.into_path();
            if checked.insert(updates.clone()) {
                candidates.push(updates);
            }
        }
        if let Some(parent) =
            scan_candidates_parallel(&candidates, child_id, cutoff)
        {
            return Some(parent);
        }
    }
    None
}

impl Grok {
    pub fn open() -> Self {
        Self {
            roots: SourceRoots::new(
                || file_sessions::environment_root("GROK_HOME", ".grok"),
                "sessions",
                "data/grok",
                "GROK_HOME/sessions",
            ),
            spawn_parents: Mutex::new(HashMap::new()),
            #[cfg(test)]
            spawn_scans: AtomicUsize::new(0),
        }
    }

    fn spawn_map(&self, scope: SpawnScope, dir: &Path) -> Arc<SpawnParentMap> {
        let key = (scope, dir.to_path_buf());
        let slot = {
            let mut guard = self.spawn_parents.lock().unwrap();
            Arc::clone(
                guard
                    .entry(key)
                    .or_insert_with(|| Arc::new(OnceLock::new())),
            )
        };
        Arc::clone(slot.get_or_init(|| {
            #[cfg(test)]
            self.spawn_scans.fetch_add(1, Ordering::Relaxed);
            Arc::new(build_spawn_parent_map(scope, dir))
        }))
    }

    fn lookup_cached_spawn_parent(
        &self,
        scope: SpawnScope,
        dir: &Path,
        child_id: &str,
        self_updates: &Path,
    ) -> Option<String> {
        let map = self.spawn_map(scope, dir);
        map.get(child_id)?
            .iter()
            .find(|(parent, src)| parent != child_id && src != self_updates)
            .map(|(parent, _)| parent.clone())
    }

    fn files(&mut self) -> crate::Result<SourceFiles> {
        self.roots.files(None, |path, _| {
            path.file_name().is_some_and(|name| name == SUMMARY)
        })
    }

    fn session(path: &Path) -> crate::Result<Option<Session>> {
        let Some(summary) = crate::compat::json::from_slice_opt(
            &crate::storage::source_io::read(path)?,
        ) else {
            return Ok(None);
        };
        let info = &summary["info"];
        let (Some(id), Some(directory)) =
            (string(&info["id"]), string(&info["cwd"]))
        else {
            return Ok(None);
        };
        let created_at = match timestamp(&summary["created_at"]) {
            Some(created_at) => created_at,
            None => Timestamp::try_from(path.metadata()?.modified()?)?,
        };
        let updated_at = timestamp(&summary["last_active_at"])
            .or_else(|| timestamp(&summary["updated_at"]))
            .unwrap_or(created_at);
        let initial = string(&summary["current_model_id"]);
        let session_kind = string(&summary["session_kind"]);
        let parent_session_id =
            string(&summary["parent_session_id"]).filter(|p| p != &id);
        let updates = path.with_file_name(UPDATES);
        if !updates.exists() {
            return Ok(None);
        }
        let summary_title = string(&summary["generated_title"])
            .and_then(|text| crate::providers::text::strip_t3_title(&text))
            .and_then(|text| title(&text))
            .or_else(|| {
                string(&summary["session_summary"])
                    .and_then(|text| {
                        crate::providers::text::strip_t3_title(&text)
                    })
                    .and_then(|text| title(&text))
            });
        let meta = if let Some(meta) = transcript::scan(
            &updates,
            &id,
            initial.clone(),
            summary_title.is_none(),
        )? {
            meta
        } else {
            let transcript = transcript::read(
                &updates,
                &id,
                created_at.as_millisecond(),
                initial.clone(),
                &mut |_| Ok(()),
            )?;
            transcript::Metadata {
                message_count: transcript.messages.len(),
                prompt: transcript.prompt,
                model: transcript.model,
                subtargets: transcript.subtargets,
            }
        };
        if meta.message_count == 0 {
            return Ok(None);
        }
        let title = summary_title
            .or(meta.prompt)
            .or_else(|| crate::providers::title::basename(&directory))
            .unwrap_or_else(|| "Untitled Session".into());
        let source = path.parent().ok_or("Grok session has no directory")?;
        Ok(Some(Session {
            directory,
            model: meta.model.unwrap_or_default(),
            message_count: Some(meta.message_count),
            subtargets: meta.subtargets,
            source_metadata: serde_json::json!({
                "model": initial,
                "session_kind": session_kind,
                "parent_session_id": parent_session_id,
            }),
            ..Session::new(id, title, source.to_owned(), created_at, updated_at)
        }))
    }

    fn parent_session_id(&self, session: &Session) -> Option<String> {
        if let Some(parent) =
            string(&session.source_metadata["parent_session_id"])
                .filter(|parent| parent != &session.id)
        {
            return Some(parent);
        }
        if string(&session.source_metadata["session_kind"]).as_deref()
            == Some("subagent")
        {
            let self_updates = session.source_path.join(UPDATES);
            if let Some(project_dir) = session.source_path.parent()
                && let Some(parent) = self.lookup_cached_spawn_parent(
                    SpawnScope::Project,
                    project_dir,
                    &session.id,
                    &self_updates,
                )
            {
                return Some(parent);
            }
            let fallback_base;
            let search_base = if let Some(base) = self.roots.base.as_deref() {
                Some(base)
            } else {
                fallback_base = session
                    .source_path
                    .ancestors()
                    .take(5)
                    .find(|dir| {
                        dir.file_name().is_some_and(|name| name == "sessions")
                    })
                    .map(Path::to_path_buf);
                fallback_base.as_deref()
            };
            if let Some(base) = search_base.filter(|dir| dir.is_dir()) {
                return self.lookup_cached_spawn_parent(
                    SpawnScope::Tree,
                    base,
                    &session.id,
                    &self_updates,
                );
            }
        }
        None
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
                    "Confirm `updates.jsonl` in the Grok session directory \
                     has not been moved or cleaned up.",
                    "确认 Grok 会话目录中的 `updates.jsonl` 没有被移动或清理。",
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

impl Provider for Grok {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Discovery> {
        self.spawn_parents.lock().unwrap().clear();
        let mut discovery = file_sessions::discover(
            "grok",
            self.files()?,
            window,
            true,
            Self::session,
            |_, session, _| Ok(session),
        )?;
        let mut parents: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for session in &discovery.sessions {
            for child in &session.subtargets {
                if child != &session.id {
                    parents
                        .entry(child.clone())
                        .or_insert_with(|| session.id.clone());
                }
            }
        }
        if !parents.is_empty() {
            for session in &mut discovery.sessions {
                if string(&session.source_metadata["parent_session_id"])
                    .is_none()
                    && let Some(parent) = parents.get(&session.id)
                    && let Some(meta) = session.source_metadata.as_object_mut()
                {
                    meta.insert(
                        "parent_session_id".into(),
                        Value::String(parent.clone()),
                    );
                }
            }
        }
        Ok(discovery)
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<crate::providers::contract::Lookup> {
        self.spawn_parents.lock().unwrap().clear();
        let files = self.files()?;
        file_sessions::find_cached(
            "grok",
            self.roots.base.clone().as_deref(),
            files,
            id,
            |path| {
                path.parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == id)
            },
            Self::session,
            |_, session| Ok(session),
        )
    }

    fn read(
        &self,
        session: &Session,
        _zh: bool,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        let path = session.source_path.join(UPDATES);
        if !path.is_file() {
            return Err(self.missing("session source file is missing", &path)?);
        }
        let transcript = transcript::read(
            &path,
            &session.id,
            session.created_at.as_millisecond(),
            model(session),
            diagnostics,
        )?;
        let mut data = session.payload(transcript.messages, transcript.stats);
        if let Some(parent_id) = self.parent_session_id(session) {
            data.extra
                .insert("parent_session_id".into(), Value::String(parent_id));
        }
        Ok(data)
    }

    fn read_usages_bulk(
        &self,
        sessions: &[&Session],
        _zh: bool,
        diagnostics: &mut crate::providers::contract::DiagnosticSink<'_>,
    ) -> Option<Vec<crate::Result<crate::session::usage::SessionUsage>>> {
        if sessions.is_empty() {
            return Some(Vec::new());
        }
        let mut results = Vec::with_capacity(sessions.len());
        let outcome = crate::parallel::ordered(
            sessions,
            |&session| {
                let mut diags = Vec::new();
                let path = session.source_path.join(UPDATES);
                let res = if path.is_file() {
                    transcript::read_usage(
                        &path,
                        session,
                        model(session),
                        &mut |diag| {
                            diags.push(diag);
                            Ok(())
                        },
                    )
                } else {
                    self.missing("session source file is missing", &path)
                        .and_then(Err)
                };
                (res, diags)
            },
            |(res, diags)| {
                for diag in diags {
                    diagnostics(diag)?;
                }
                results.push(res);
                Ok(())
            },
        );
        match outcome {
            Ok(()) => Some(results),
            Err(error) => {
                let msg = error.to_string();
                Some(sessions.iter().map(|_| Err(msg.clone().into())).collect())
            }
        }
    }

    fn search_roots(&self) -> crate::Result<Vec<(&'static str, PathBuf)>> {
        self.roots.search_roots()
    }

    fn change_sources(&self, session: &Session) -> Vec<PathBuf> {
        vec![
            session.source_path.join(SUMMARY),
            session.source_path.join(UPDATES),
        ]
    }

    fn source_root(&self) -> &Path {
        self.roots.owned()
    }

    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        self.roots.select()
    }

    fn raw_export(&self, session: &Session) -> crate::Result<RawExport> {
        let path = session.source_path.join(UPDATES);
        if !path.is_file() {
            return Err(self.missing("raw session source is missing", &path)?);
        }
        Ok(RawExport::File(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::contract::Window;
    use crate::session::Part;
    use serde_json::json;

    fn update_record(
        time: i64,
        prompt: &str,
        kind: &str,
        mut fields: Value,
    ) -> Value {
        fields["sessionUpdate"] = kind.into();
        let method = if matches!(
            kind,
            "rewind_marker" | "turn_completed" | "subagent_spawned"
        ) {
            "_x.ai/session/update"
        } else {
            "session/update"
        };
        json!({
            "method": method,
            "params": {
                "update": fields,
                "_meta": {
                    "agentTimestampMs": time,
                    "promptId": prompt,
                    "eventId": format!("event-{time}")
                }
            }
        })
    }

    fn write_grok_session(
        project: &Path,
        id: &str,
        extra_summary: &Value,
        records: &[Value],
    ) -> PathBuf {
        let dir = project.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let mut summary = json!({
            "info": {"id": id, "cwd": "/tmp/project"},
            "created_at": "2026-01-15T12:00:00Z"
        });
        if let Some(obj) = extra_summary.as_object() {
            for (k, v) in obj {
                summary[k] = v.clone();
            }
        }
        std::fs::write(dir.join(SUMMARY), summary.to_string()).unwrap();
        let lines = records
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.join(UPDATES), lines).unwrap();
        dir
    }

    fn provider_at(root: &Path) -> Grok {
        Grok {
            roots: file_sessions::SourceRoots::fixed(
                root.to_path_buf(),
                "sessions",
                root.join("fallback"),
                "GROK_HOME/sessions",
            ),
            spawn_parents: Mutex::new(HashMap::new()),
            spawn_scans: AtomicUsize::new(0),
        }
    }

    #[test]
    fn normalizes_backend_search_tools_and_updates_titles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UPDATES);
        let records = [
            update_record(
                1,
                "p",
                "tool_call",
                json!({
                    "toolCallId": "x1",
                    "title": "X search:",
                    "kind": "search",
                    "status": "in_progress",
                    "rawInput": {"variant": "XSearch", "backend": true},
                    "_meta": {"backend": true}
                }),
            ),
            update_record(
                2,
                "p",
                "tool_call_update",
                json!({
                    "toolCallId": "x1",
                    "title": "X search:",
                    "status": "completed",
                    "rawOutput": {"name": "x_keyword_search"}
                }),
            ),
            update_record(
                3,
                "p",
                "tool_call",
                json!({
                    "toolCallId": "w1",
                    "title": "Web search:",
                    "kind": "search",
                    "status": "in_progress",
                    "rawInput": {"variant": "WebSearch", "backend": true},
                    "_meta": {"backend": true}
                }),
            ),
            update_record(
                4,
                "p",
                "tool_call_update",
                json!({
                    "toolCallId": "w1",
                    "title": "Web search: rust async",
                    "status": "completed",
                    "rawOutput": {"action": {"type": "search", "query": "rust async"}}
                }),
            ),
            update_record(
                5,
                "p",
                "tool_call",
                json!({
                    "toolCallId": "g1",
                    "title": "Search:",
                    "status": "in_progress"
                }),
            ),
            update_record(
                6,
                "p",
                "tool_call_update",
                json!({
                    "toolCallId": "g1",
                    "title": "Web search: late variant",
                    "status": "completed",
                    "rawInput": {"variant": "WebSearch", "backend": true}
                }),
            ),
            update_record(
                7,
                "p",
                "tool_call",
                json!({
                    "toolCallId": "c1",
                    "title": "Code search:",
                    "status": "in_progress",
                    "rawInput": {"backend": true}
                }),
            ),
            update_record(
                8,
                "p",
                "tool_call",
                json!({
                    "toolCallId": "r1",
                    "title": "read_file",
                    "rawInput": {"target_file": "/repo/README.md"},
                    "_meta": {"x.ai/tool": {"name": "read_file", "kind": "read"}}
                }),
            ),
            update_record(
                9,
                "p",
                "tool_call_update",
                json!({
                    "toolCallId": "r1",
                    "title": "Read `/repo/README.md`",
                    "status": "completed"
                }),
            ),
        ];
        std::fs::write(
            &path,
            records
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();

        let transcript =
            transcript::read(&path, "s", 0, None, &mut |_| Ok(())).unwrap();
        assert_eq!(transcript.messages.len(), 1);
        let tools: Vec<(&str, &str)> = transcript.messages[0]
            .parts
            .iter()
            .map(|part| match part {
                Part::Tool(tool) => (tool.tool.as_str(), tool.title.as_str()),
                _ => panic!("expected tool part"),
            })
            .collect();
        assert_eq!(
            tools,
            vec![
                ("x_search", "x search"),
                ("web_search", "Web search: rust async"),
                ("web_search", "Web search: late variant"),
                ("Code search:", "Code search"),
                ("read_file", "read"),
            ]
        );
    }

    #[test]
    fn links_parallel_subagents_and_ignores_orphan_or_rewound_parents() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("sessions/project-a");
        let parent_records = [
            update_record(
                1,
                "p1",
                "user_message_chunk",
                json!({"content": {"type": "text", "text": "Research"}, "_meta": {"promptIndex": 0}}),
            ),
            update_record(
                2,
                "p1",
                "tool_call",
                json!({
                    "toolCallId": "call-a",
                    "title": "spawn_subagent",
                    "rawInput": {"description": "Task A"},
                    "_meta": {"x.ai/tool": {"name": "spawn_subagent", "kind": "task"}}
                }),
            ),
            update_record(
                3,
                "p1",
                "tool_call",
                json!({
                    "toolCallId": "call-b",
                    "title": "spawn_subagent",
                    "rawInput": {"description": "Task B"},
                    "_meta": {"x.ai/tool": {"name": "spawn_subagent", "kind": "task"}}
                }),
            ),
            // Spawns arrive out of tool_call order.
            update_record(
                4,
                "p1",
                "subagent_spawned",
                json!({
                    "parent_session_id": "parent",
                    "child_session_id": "child-b",
                    "subagent_type": "general-purpose",
                    "description": "Task B"
                }),
            ),
            update_record(
                5,
                "p1",
                "subagent_spawned",
                json!({
                    "parent_session_id": "parent",
                    "child_session_id": "child-a",
                    "subagent_type": "explore",
                    "description": "Task A"
                }),
            ),
            update_record(
                6,
                "p2",
                "user_message_chunk",
                json!({"content": {"type": "text", "text": "Discard"}, "_meta": {"promptIndex": 1}}),
            ),
            update_record(
                7,
                "p2",
                "subagent_spawned",
                json!({
                    "parent_session_id": "parent",
                    "child_session_id": "child-rewound"
                }),
            ),
            update_record(
                8,
                "p2",
                "rewind_marker",
                json!({"target_prompt_index": 1}),
            ),
            update_record(
                9,
                "p3",
                "user_message_chunk",
                json!({"content": {"type": "text", "text": "Solo"}, "_meta": {"promptIndex": 1}}),
            ),
            update_record(
                10,
                "p3",
                "tool_call",
                json!({
                    "toolCallId": "call-solo",
                    "title": "spawn_subagent",
                    "rawInput": {"description": "Solo task"},
                    "_meta": {"x.ai/tool": {"name": "spawn_subagent", "kind": "task"}}
                }),
            ),
            update_record(
                11,
                "p3",
                "subagent_spawned",
                json!({
                    "parent_session_id": "parent",
                    "child_session_id": "child-solo",
                    "subagent_type": "general-purpose",
                    "description": "Solo task"
                }),
            ),
        ];
        write_grok_session(&project, "parent", &json!({}), &parent_records);
        for cid in [
            "child-a",
            "child-b",
            "child-solo",
            "child-rewound",
            "child-orphan",
        ] {
            write_grok_session(
                &project,
                cid,
                &json!({"session_kind": "subagent"}),
                &[update_record(
                    20,
                    "c",
                    "user_message_chunk",
                    json!({"content": {"type": "text", "text": cid}}),
                )],
            );
        }
        // Orphan updates.jsonl without summary.json must be ignored everywhere.
        let orphan_dir = project.join("orphan-parent");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(
            orphan_dir.join(UPDATES),
            update_record(
                30,
                "op",
                "subagent_spawned",
                json!({
                    "parent_session_id": "orphan-parent",
                    "child_session_id": "child-orphan"
                }),
            )
            .to_string(),
        )
        .unwrap();

        let mut provider = provider_at(root.path());
        let discovery =
            provider.discover(Window::All, &mut |_| Ok(())).unwrap();
        let by_id: std::collections::HashMap<&str, &Session> = discovery
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();
        assert!(!by_id.contains_key("orphan-parent"));
        assert_eq!(
            by_id["parent"].subtargets,
            vec![
                "child-b".to_owned(),
                "child-a".to_owned(),
                "child-solo".to_owned(),
            ]
        );

        let parent_data = provider
            .read(by_id["parent"], false, &mut |_| Ok(()))
            .unwrap();
        assert!(!parent_data.extra.contains_key("parent_session_id"));
        // Parallel turn: message.subagent_id is None, each ToolPart gets its exact child.
        assert_eq!(parent_data.messages[1].subagent_id, None);
        let parallel_tools: Vec<(&str, Option<&str>, Option<&str>)> =
            parent_data.messages[1]
                .parts
                .iter()
                .map(|p| match p {
                    Part::Tool(t) => (
                        t.call_id.as_str(),
                        t.subagent_id.as_deref(),
                        t.subagent_type.as_deref(),
                    ),
                    _ => panic!("expected tool"),
                })
                .collect();
        assert_eq!(
            parallel_tools,
            vec![
                ("call-a", Some("child-a"), Some("explore")),
                ("call-b", Some("child-b"), Some("general-purpose")),
            ]
        );
        // Single-spawn turn: both message.subagent_id and ToolPart.subagent_id are populated.
        assert_eq!(
            parent_data.messages[3].subagent_id.as_deref(),
            Some("child-solo")
        );
        let Part::Tool(solo_tool) = &parent_data.messages[3].parts[0] else {
            panic!("expected tool");
        };
        assert_eq!(solo_tool.subagent_id.as_deref(), Some("child-solo"));

        // Reverse-linked children record parent_session_id; rewound and orphan-parent children do not.
        for cid in ["child-a", "child-b", "child-solo"] {
            let child_data =
                provider.read(by_id[cid], false, &mut |_| Ok(())).unwrap();
            assert_eq!(
                child_data.extra.get("parent_session_id"),
                Some(&json!("parent")),
                "child {cid} should link to parent"
            );
        }
        for cid in ["child-rewound", "child-orphan"] {
            let child_data =
                provider.read(by_id[cid], false, &mut |_| Ok(())).unwrap();
            assert!(
                !child_data.extra.contains_key("parent_session_id"),
                "child {cid} must not link"
            );
        }
    }

    #[test]
    fn find_spawn_parent_parallel_scans_prunes_stale_and_handles_escapes() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("sessions/project-p");
        for i in 0..16usize {
            let dir = write_grok_session(
                &project,
                &format!("noise-{i}"),
                &json!({}),
                &[update_record(
                    1,
                    "p",
                    "user_message_chunk",
                    json!({"content": {"type": "text", "text": "hello"}}),
                )],
            );
            let old = std::time::SystemTime::now()
                - std::time::Duration::from_secs(86_400 * 30);
            std::fs::OpenOptions::new()
                .write(true)
                .open(dir.join(UPDATES))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        // Parent encodes child_session_id with a JSON \u escape.
        let parent_dir = project.join("parent-esc");
        std::fs::create_dir_all(&parent_dir).unwrap();
        std::fs::write(
            parent_dir.join(SUMMARY),
            json!({
                "info": {"id": "parent-esc", "cwd": "/tmp/project"},
                "created_at": "2026-01-15T12:00:00Z"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            parent_dir.join(UPDATES),
            r#"{"method":"_x.ai/session/update","params":{"update":{"sessionUpdate":"subagent_spawned","parent_session_id":"parent-esc","child_session_id":"child-\u0078"}}}"#,
        )
        .unwrap();
        let child_dir = write_grok_session(
            &project,
            "child-x",
            &json!({"session_kind": "subagent"}),
            &[update_record(
                2,
                "c",
                "user_message_chunk",
                json!({"content": {"type": "text", "text": "sub"}}),
            )],
        );
        let created = "2026-01-15T12:00:00Z".parse::<Timestamp>().unwrap();
        let found = find_spawn_parent(
            &child_dir,
            Some(&root.path().join("sessions")),
            "child-x",
            created,
        );
        assert_eq!(found.as_deref(), Some("parent-esc"));
    }

    #[test]
    fn orphan_subagents_reuse_cached_spawn_parent_map() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("sessions/project-o");
        write_grok_session(
            &project,
            "regular-1",
            &json!({}),
            &[update_record(
                1,
                "p",
                "user_message_chunk",
                json!({"content": {"type": "text", "text": "hello"}}),
            )],
        );
        for i in 0..8usize {
            write_grok_session(
                &project,
                &format!("orphan-{i}"),
                &json!({"session_kind": "subagent"}),
                &[update_record(
                    2,
                    "c",
                    "user_message_chunk",
                    json!({"content": {"type": "text", "text": "sub"}}),
                )],
            );
        }
        let mut provider = provider_at(root.path());
        let sessions = provider
            .discover(Window::All, &mut |_| Ok(()))
            .unwrap()
            .sessions;
        for session in sessions.iter().filter(|s| s.id.starts_with("orphan-")) {
            let data = provider.read(session, false, &mut |_| Ok(())).unwrap();
            assert!(!data.extra.contains_key("parent_session_id"));
        }
        // Scanned once for project dir and once for sessions root across all 8 orphans.
        assert_eq!(provider.spawn_scans.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn read_usages_bulk_matches_full_read_and_skips_spawn_scan() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("sessions/project-u");
        write_grok_session(
            &project,
            "single",
            &json!({"current_model_id": "grok-3", "session_kind": "subagent"}),
            &[
                update_record(
                    1,
                    "p1",
                    "user_message_chunk",
                    json!({"content": {"type": "text", "text": "Hi"}}),
                ),
                update_record(
                    2,
                    "p1",
                    "agent_message_chunk",
                    json!({"content": {"type": "text", "text": "Hello"}}),
                ),
                update_record(
                    3,
                    "p1",
                    "turn_completed",
                    json!({
                        "usage": {
                            "inputTokens": 300,
                            "outputTokens": 70,
                            "reasoningTokens": 20,
                            "cachedReadTokens": 100,
                            "cacheCreationTokens": 10,
                            "totalTokens": 370,
                            "costUsdTicks": 250_000_000_i64
                        }
                    }),
                ),
            ],
        );
        write_grok_session(
            &project,
            "multi",
            &json!({"current_model_id": "grok-3"}),
            &[
                update_record(
                    1,
                    "p1",
                    "user_message_chunk",
                    json!({"content": {"type": "text", "text": "One"}}),
                ),
                update_record(
                    2,
                    "p1",
                    "agent_message_chunk",
                    json!({"content": {"type": "text", "text": "A1"}}),
                ),
                update_record(
                    3,
                    "p1",
                    "turn_completed",
                    json!({"usage": {"inputTokens": 100, "outputTokens": 20, "totalTokens": 120}}),
                ),
                update_record(
                    4,
                    "p2",
                    "model_auto_switched",
                    json!({"new_model_id": "grok-4"}),
                ),
                update_record(
                    5,
                    "p2",
                    "user_message_chunk",
                    json!({"content": {"type": "text", "text": "Two"}}),
                ),
                update_record(
                    6,
                    "p2",
                    "agent_message_chunk",
                    json!({"content": {"type": "text", "text": "A2"}}),
                ),
                update_record(
                    7,
                    "p2",
                    "turn_completed",
                    json!({"usage": {"inputTokens": 200, "outputTokens": 40, "totalTokens": 240}}),
                ),
            ],
        );
        let mut provider = provider_at(root.path());
        let sessions = provider
            .discover(Window::All, &mut |_| Ok(()))
            .unwrap()
            .sessions;
        let refs: Vec<&Session> = sessions.iter().collect();
        let bulk = provider
            .read_usages_bulk(&refs, false, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(provider.spawn_scans.load(Ordering::Relaxed), 0);
        for (session, bulk_res) in sessions.iter().zip(bulk) {
            let full = provider.read(session, false, &mut |_| Ok(())).unwrap();
            let expected =
                crate::session::usage::SessionUsage::from_session_data(
                    &full,
                    &session.model,
                );
            assert_eq!(bulk_res.unwrap(), expected, "grok {}", session.id);
        }
    }
}
