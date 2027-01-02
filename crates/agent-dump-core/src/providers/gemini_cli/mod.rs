mod chat;

use crate::providers::contract::{
    DiagnosticSink, Discovery, Lookup, Provider, Window, source_roots,
};
use crate::providers::error::ProviderError;
use crate::providers::files::{
    self as file_sessions, SourceFiles, SourceRoots,
};
use crate::session::{Session, SessionData, Stats};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub struct GeminiCli {
    roots: SourceRoots,
}

fn data_root() -> crate::Result<PathBuf> {
    match file_sessions::environment_path("GEMINI_CLI_HOME")? {
        Some(home) => Ok(home.join(".gemini")),
        None => file_sessions::environment_root("HOME", ".gemini"),
    }
}

/// Chats live in `<project>/chats/`, and subagent chats one level deeper in
/// `<project>/chats/<parent session id>/`. A legacy `.json` chat resumed as
/// `.jsonl` keeps both files, so only the `.jsonl` one counts.
fn is_source(base: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(base) else {
        return false;
    };
    let components: Vec<_> = relative.components().collect();
    matches!(components.len(), 3 | 4)
        && components[1].as_os_str() == "chats"
        && path.extension().is_some_and(|extension| {
            extension == "jsonl"
                || (extension == "json"
                    && !path.with_extension("jsonl").exists())
        })
}

#[derive(Default)]
struct ProjectRoots {
    cache: HashMap<OsString, String>,
    #[cfg(test)]
    reads: usize,
}

impl ProjectRoots {
    fn resolve(&mut self, base: &Path, path: &Path) -> crate::Result<String> {
        let Some(project) = path
            .strip_prefix(base)
            .ok()
            .and_then(|relative| relative.components().next())
        else {
            return Ok(String::new());
        };
        let key = project.as_os_str();
        if let Some(cached) = self.cache.get(key) {
            return Ok(cached.clone());
        }
        #[cfg(test)]
        {
            self.reads += 1;
        }
        let marker = base.join(project).join(".project_root");
        let resolved = match std::fs::read_to_string(&marker) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                String::new()
            }
            result => crate::storage::source_io::at(&marker, result)?
                .trim()
                .to_owned(),
        };
        self.cache.insert(key.to_os_string(), resolved.clone());
        Ok(resolved)
    }
}

fn build_session(
    base: &Path,
    path: &Path,
    meta: chat::ChatMeta,
    project_roots: &mut ProjectRoots,
) -> crate::Result<Session> {
    Ok(Session {
        directory: project_roots.resolve(base, path)?,
        model: meta.model.unwrap_or_default(),
        message_count: Some(meta.message_count),
        ..Session::new(
            meta.id,
            meta.title.unwrap_or_else(|| "Untitled Session".into()),
            path.to_owned(),
            meta.created,
            meta.updated,
        )
    })
}

impl GeminiCli {
    pub fn open() -> Self {
        Self {
            roots: SourceRoots::new(
                data_root,
                "tmp",
                "data/gemini-cli",
                "GEMINI_CLI_HOME/.gemini/tmp",
            ),
        }
    }

    fn files(&mut self) -> crate::Result<(PathBuf, SourceFiles)> {
        // Chats only sit under <tmp>/<project>/chats/, so skip checkpoints/ etc.
        let files = self.roots.files_filtered(
            Some(4),
            |entry| entry.depth() != 2 || entry.file_name() == "chats",
            |path, base| is_source(base, path),
        )?;
        Ok((self.roots.base.clone().unwrap_or_default(), files))
    }

    fn missing(&self, path: &Path) -> crate::Result<crate::Error> {
        Ok(ProviderError::missing(
            ["session source file is missing"; 2],
            path,
            Vec::new(),
            source_roots(self)?,
            vec![
                [
                    "Confirm the Gemini CLI chat file is still under the \
                     `tmp/<project>/chats` directory.",
                    "确认 Gemini CLI 会话文件仍位于 `tmp/<project>/chats` 目录下。",
                ],
                [
                    "Re-run `agent-dump --list` to check whether the session is still visible.",
                    "重新运行 `agent-dump --list` 检查该会话是否仍可见。",
                ],
            ],
        )
        .into())
    }
    fn discover_with_roots(
        &mut self,
        window: Window,
        project_roots: &mut ProjectRoots,
    ) -> crate::Result<Discovery> {
        let (base, files) = self.files()?;
        file_sessions::discover(
            "gemini-cli",
            files,
            window,
            true,
            chat::scan_meta,
            |path, meta, _| {
                let Some(meta) = meta else {
                    return Ok(None);
                };
                build_session(&base, path, meta, project_roots).map(Some)
            },
        )
    }

    fn find_with_roots(
        &mut self,
        id: &str,
        project_roots: &mut ProjectRoots,
    ) -> crate::Result<Lookup> {
        let (base, files) = self.files()?;
        // Gemini CLI names a chat after the first eight characters of its id.
        let prefix = id.get(..8).unwrap_or(id);
        file_sessions::find_cached(
            "gemini-cli",
            self.roots.base.clone().as_deref(),
            files,
            id,
            |path| {
                path.file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(|stem| stem == id || stem.ends_with(prefix))
            },
            chat::scan_meta,
            |path, meta| {
                let Some(meta) = meta else {
                    return Ok(None);
                };
                build_session(&base, path, meta, project_roots).map(Some)
            },
        )
    }
}

impl Provider for GeminiCli {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery> {
        let mut project_roots = ProjectRoots::default();
        self.discover_with_roots(window, &mut project_roots)
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup> {
        let mut project_roots = ProjectRoots::default();
        self.find_with_roots(id, &mut project_roots)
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
        let chat =
            chat::read(path)?.ok_or("Gemini CLI chat has no session id")?;
        let stats = Stats {
            message_count: chat.messages.len(),
            total_input_tokens: chat.input.into(),
            total_output_tokens: chat.output.into(),
            total_tokens: Some(chat.input.saturating_add(chat.output).into()),
            ..Stats::default()
        };
        Ok(session.payload(chat.messages, stats))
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write_chat(path: &Path, id: &str, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let content = format!(
            "{}\n{}\n{}\n",
            json!({
                "sessionId": id,
                "projectHash": "hash",
                "startTime": "2026-01-15T12:00:00.000Z",
                "lastUpdated": "2026-01-15T12:01:00.000Z"
            }),
            json!({
                "id": "u1",
                "timestamp": "2026-01-15T12:00:00.000Z",
                "type": "user",
                "content": text
            }),
            json!({
                "id": "g1",
                "timestamp": "2026-01-15T12:01:00.000Z",
                "type": "gemini",
                "model": "gemini-2.5-pro",
                "content": "reply"
            })
        );
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn discover_reads_project_root_once_per_project_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".gemini");
        let tmp = root.join("tmp");

        let project_a = tmp.join("project-a");
        std::fs::create_dir_all(project_a.join("chats")).unwrap();
        std::fs::write(
            project_a.join(".project_root"),
            format!("{}\n", Path::new("/workspace/a").display()),
        )
        .unwrap();
        for i in 0..4 {
            write_chat(
                &project_a.join("chats").join(format!("session-{i}.jsonl")),
                &format!("sess-a-{i}"),
                &format!("Prompt A {i}"),
            );
        }

        let project_b = tmp.join("project-b");
        std::fs::create_dir_all(project_b.join("chats")).unwrap();
        for i in 0..3 {
            write_chat(
                &project_b.join("chats").join(format!("session-{i}.jsonl")),
                &format!("sess-b-{i}"),
                &format!("Prompt B {i}"),
            );
        }

        let mut provider = GeminiCli {
            roots: SourceRoots::fixed(
                root,
                "tmp",
                "data/gemini-cli",
                "GEMINI_CLI_HOME/.gemini/tmp",
            ),
        };
        let mut project_roots = ProjectRoots::default();
        let discovery = provider
            .discover_with_roots(Window::All, &mut project_roots)
            .unwrap();
        assert!(discovery.failures.is_empty());
        assert_eq!(discovery.sessions.len(), 7);
        assert_eq!(project_roots.reads, 2);

        let a_count = discovery
            .sessions
            .iter()
            .filter(|s| {
                s.directory == Path::new("/workspace/a").to_string_lossy()
            })
            .count();
        let b_count = discovery
            .sessions
            .iter()
            .filter(|s| s.directory.is_empty())
            .count();
        assert_eq!(a_count, 4);
        assert_eq!(b_count, 3);

        // Also verify find() returns matching Session metadata.
        let mut diagnostics = |_| Ok(());
        let lookup = provider.find("sess-a-2", &mut diagnostics).unwrap();
        let found = lookup.session.unwrap();
        assert_eq!(found.id, "sess-a-2");
        assert_eq!(found.title, "Prompt A 2");
        assert_eq!(found.model, "gemini-2.5-pro");
        assert_eq!(found.message_count, Some(2));
        assert_eq!(
            found.directory,
            Path::new("/workspace/a").to_string_lossy()
        );
    }
}
