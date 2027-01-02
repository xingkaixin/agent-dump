mod log;
mod transcript;

use crate::compat::value::{integer, text};
use crate::providers::contract::{
    DiagnosticSink, Discovery, Lookup, Provider, Window, source_roots,
};
use crate::providers::error::ProviderError;
use crate::providers::files::{
    self as file_sessions, SourceFiles, SourceRoots,
};
use crate::session::timestamp::Timestamp;
use crate::session::{Session, SessionData, Stats, epoch_seconds};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub struct Dsh {
    roots: SourceRoots,
}

#[allow(
    clippy::cast_precision_loss,
    reason = "DSH stores times as safe integers, which f64 holds exactly"
)]
fn timestamp(milliseconds: i64) -> crate::Result<Timestamp> {
    epoch_seconds(milliseconds as f64 / 1000.0)
        .ok_or_else(|| "DSH session time is out of range".into())
}

/// A session migrated to a newer format keeps its older files beside the new
/// one, so each session directory contributes its newest generation, preferring
/// uncompressed `.jsonl` over `.jsonl.zstd` within the same generation.
fn newest(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut newest: BTreeMap<PathBuf, ((u64, bool, SystemTime), PathBuf)> =
        BTreeMap::new();
    for path in paths {
        let Some((version, compressed)) = path
            .file_name()
            .and_then(|name| log::generation(&name.to_string_lossy()))
        else {
            continue;
        };
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let order = (version, !compressed, modified);
        let directory = path.parent().unwrap_or(&path).to_owned();
        if newest
            .get(&directory)
            .is_none_or(|(latest, _)| order > *latest)
        {
            newest.insert(directory, (order, path));
        }
    }
    newest.into_values().map(|(_, path)| path).collect()
}

/// DSH files a session under directories named after its working directory
/// and id; a log found anywhere else is not that session.
fn filed(sessions: &Path, path: &Path, header: &serde_json::Value) -> bool {
    let project = if header.get("cwd").is_some() {
        log::project(text(&header["cwd"]))
    } else {
        Some("_no-cwd".into())
    };
    let (Some(project), Some(id), Some(name)) =
        (project, log::encode(text(&header["id"])), path.file_name())
    else {
        return false;
    };
    let expected = sessions.join(project).join(id).join(name);
    path == expected
        || matches!(
            (path.canonicalize(), expected.canonicalize()),
            (Ok(path), Ok(expected)) if path == expected
        )
}

impl Dsh {
    pub fn open() -> Self {
        Self {
            roots: SourceRoots::new(
                || file_sessions::environment_root("DSH_HOME", ".dsh"),
                "sessions",
                "data/dsh",
                "DSH_HOME/sessions",
            ),
        }
    }

    fn files(&mut self) -> crate::Result<SourceFiles> {
        let mut files = self.roots.files(Some(3), |path, base| {
            path.file_name().is_some_and(|name| {
                log::generation(&name.to_string_lossy()).is_some()
            }) && path
                .strip_prefix(base)
                .is_ok_and(|path| path.components().count() == 3)
        })?;
        files.paths = newest(files.paths);
        Ok(files)
    }

    fn scan(sessions: &Path, path: &Path) -> crate::Result<Option<Session>> {
        let Some((header, meta)) = transcript::scan_meta(path, |header| {
            filed(sessions, path, header)
        })?
        else {
            return Ok(None);
        };
        let directory = text(&header["cwd"]).to_owned();
        let title = meta
            .title
            .as_deref()
            .and_then(transcript::title)
            .or_else(|| crate::providers::title::basename(&directory))
            .unwrap_or_else(|| "Untitled Session".into());
        Ok(Some(Session {
            directory,
            model: meta.model.unwrap_or_default(),
            message_count: Some(meta.message_count),
            ..Session::new(
                text(&header["id"]).to_owned(),
                title,
                path.to_owned(),
                timestamp(integer(&header["createdAt"]))?,
                timestamp(meta.updated)?,
            )
        }))
    }

    fn missing(&self, path: &Path) -> crate::Result<crate::Error> {
        Ok(ProviderError::missing(
            ["session source file is missing"; 2],
            path,
            Vec::new(),
            source_roots(self)?,
            vec![
                [
                    "Confirm the DSH session log has not been moved or cleaned up.",
                    "确认 DSH 会话日志没有被移动或清理。",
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

impl Provider for Dsh {
    fn discover(
        &mut self,
        window: Window,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery> {
        let files = self.files()?;
        let sessions = self.roots.base.clone().unwrap_or_default();
        let mut discovery = file_sessions::discover(
            "dsh",
            files,
            window,
            true,
            |path| Self::scan(&sessions, path),
            |_, session, _| Ok(session),
        )?;
        let mut seen = HashSet::with_capacity(discovery.sessions.len());
        discovery
            .sessions
            .retain(|session| seen.insert(session.id.clone()));
        Ok(discovery)
    }

    fn find(
        &mut self,
        id: &str,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup> {
        self.roots.select()?;
        let Some(sessions) = self.roots.base.clone() else {
            return Ok(Lookup::default());
        };
        let Some(encoded) = log::encode(id) else {
            return Ok(Lookup::default());
        };
        // `filed()` requires logs to sit under <sessions>/<project>/<encode(id)>.
        let projects = match std::fs::read_dir(&sessions) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Lookup::default());
            }
            Err(error) => return Err(error.into()),
        };
        let mut files = SourceFiles::default();
        for project in projects {
            let Ok(project) = project else {
                continue;
            };
            let session_dir = project.path().join(&encoded);
            let Ok(entries) = std::fs::read_dir(&session_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.file_name().is_some_and(|name| {
                    log::generation(&name.to_string_lossy()).is_some()
                }) {
                    files.paths.push(path);
                }
            }
        }
        files.paths = newest(files.paths);
        let sessions_ref = sessions.as_path();
        file_sessions::find_cached(
            "dsh",
            Some(sessions_ref),
            files,
            id,
            |path| {
                path.parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == encoded.as_str())
            },
            |path| Self::scan(sessions_ref, path),
            |_, session| Ok(session),
        )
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
        let log = log::read(path)?.ok_or("invalid DSH session log")?;
        // <root>/sessions/<project>/<session>/<log>
        let attachments = path
            .ancestors()
            .nth(4)
            .map(|root| root.join("attachments/v1"));
        let transcript = transcript::project(&log, attachments.as_deref())
            .ok_or("invalid DSH session log")?;
        let mut messages = transcript.messages;
        crate::providers::text::clean_messages(&mut messages);
        let (input, output) = (transcript.input, transcript.output);
        let stats = Stats {
            message_count: messages.len(),
            total_input_tokens: input.into(),
            total_output_tokens: output.into(),
            total_tokens: Some(input.saturating_add(output).into()),
            ..Stats::default()
        };
        Ok(session.payload(messages, stats))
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
    use crate::providers::discovery_cache::DiscoveryCache;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn touch_with_mtime(path: &Path, modified: SystemTime) {
        std::fs::write(path, b"").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    #[test]
    fn newest_prefers_plaintext_over_newer_zstd_in_same_generation() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("session.v2.jsonl");
        let zstd = dir.path().join("session.v2.jsonl.zstd");
        let now = SystemTime::now();
        touch_with_mtime(&plain, now - Duration::from_secs(100));
        touch_with_mtime(&zstd, now);

        assert_eq!(
            newest(vec![zstd.clone(), plain.clone()]),
            vec![plain.clone()]
        );
        assert_eq!(newest(vec![plain.clone(), zstd]), vec![plain]);
    }

    #[test]
    fn newest_prefers_higher_generation_zstd_over_lower_generation_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let lower_plain = dir.path().join("session.v1.jsonl");
        let higher_zstd = dir.path().join("session.v2.jsonl.zstd");
        let now = SystemTime::now();
        touch_with_mtime(&lower_plain, now);
        touch_with_mtime(&higher_zstd, now - Duration::from_secs(100));

        assert_eq!(
            newest(vec![lower_plain.clone(), higher_zstd.clone()]),
            vec![higher_zstd.clone()]
        );
        assert_eq!(
            newest(vec![higher_zstd.clone(), lower_plain]),
            vec![higher_zstd]
        );
    }

    #[test]
    fn valid_header_accepts_string_parent_session_id_and_rejects_non_string() {
        let header_with = |parent_id: serde_json::Value| {
            json!({
                "type": "session",
                "version": 2,
                "id": "s-child",
                "cwd": "/work/dsh",
                "createdAt": 1_768_478_400_000_i64,
                "delegationDepth": 1,
                "parentSessionId": parent_id
            })
        };

        assert!(log::valid_header(&header_with(json!("s-parent"))));
        assert!(!log::valid_header(&header_with(json!(123))));
        assert!(!log::valid_header(&header_with(json!(null))));
        assert!(!log::valid_header(&header_with(json!({}))));
    }

    fn zstd_raw_frame(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x28, 0xB5, 0x2F, 0xFD, 0xA0];
        let len = u32::try_from(data.len()).unwrap();
        out.extend_from_slice(&len.to_le_bytes());
        let block = 1_u32 | (len << 3);
        out.extend_from_slice(&block.to_le_bytes()[..3]);
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn scan_meta_matches_full_project_for_plain_zstd_packed_and_seeded_logs() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        let base_records = vec![
            json!({
                "type": "session",
                "version": 2,
                "id": "s-zstd",
                "cwd": "/work/dsh",
                "createdAt": 1_768_478_400_000_i64,
                "delegationDepth": 0,
                "isSeeded": true
            }),
            json!({
                "type": "session/title",
                "seq": 0,
                "time": 1_768_478_401_000_i64,
                "data": {"title": "Inherited title"}
            }),
            json!({
                "type": "session/end-seed",
                "seq": 1,
                "time": 1_768_478_402_000_i64,
                "data": {"inherited": true}
            }),
            json!({
                "type": "request/context",
                "seq": 2,
                "time": 1_768_478_403_000_i64,
                "data": {"provider": "deepseek", "model": "deepseek-chat"}
            }),
            json!({
                "type": "user/message",
                "seq": 3,
                "time": 1_768_478_404_000_i64,
                "surfaceOp": "append",
                "data": {
                    "id": "u1",
                    "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "Hello DSH"}]
                }
            }),
            json!({
                "type": "assistant/message",
                "seq": 4,
                "time": 1_768_478_405_000_i64,
                "surfaceOp": "append",
                "data": {
                    "turn": 1,
                    "step": 1,
                    "message": {
                        "id": "a1",
                        "source": {"provider": "deepseek", "model": "deepseek-r1"},
                        "content": [{"type": "tool-call", "id": "call-1", "name": "read", "arguments": {}}]
                    }
                }
            }),
            json!({
                "type": "tool/call",
                "seq": 5,
                "time": 1_768_478_406_000_i64,
                "data": {"callId": "call-1", "name": "read", "arguments": {}}
            }),
            json!({
                "type": "tool/result",
                "seq": 6,
                "time": 1_768_478_407_000_i64,
                "surfaceOp": "append",
                "data": {
                    "message": {
                        "source": {"kind": "tool", "callId": "call-1"},
                        "content": [{"type": "tool-result", "toolCallId": "call-1", "content": [{"type": "text", "text": "ok"}]}]
                    }
                }
            }),
            json!({
                "type": "text-chunks",
                "seq0": 7,
                "time0": 1_768_478_408_000_i64,
                "data": {"turn": 2, "step": 1, "index": 0, "texts": ["Part ", "two"], "dt": [500]}
            }),
        ];
        let project = log::project("/work/dsh").unwrap();
        let encoded = log::encode("s-zstd").unwrap();
        let sdir = sessions.join(&project).join(&encoded);
        std::fs::create_dir_all(&sdir).unwrap();
        let zstd_path = sdir.join("session.v2.jsonl.zstd");
        let mut bytes = Vec::new();
        for rec in &base_records {
            let mut line = rec.to_string().into_bytes();
            line.push(b'\n');
            bytes.extend_from_slice(&zstd_raw_frame(&line));
        }
        // Append a torn zstd header to verify identical torn-frame recovery.
        bytes.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD]);
        std::fs::write(&zstd_path, bytes).unwrap();

        let full_log = log::read(&zstd_path).unwrap().unwrap();
        let full = transcript::project(&full_log, None).unwrap();
        let (header, meta) = transcript::scan_meta(&zstd_path, |h| {
            filed(&sessions, &zstd_path, h)
        })
        .unwrap()
        .unwrap();
        assert_eq!(header, full_log.header);
        assert_eq!(meta.message_count, full.messages.len());
        assert_eq!(meta.title, full.title);
        assert_eq!(meta.model, full.model);
        assert_eq!(meta.updated, full.updated);
    }

    #[test]
    fn discover_uses_cache_and_deduplicates_duplicate_session_ids() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        let cache_path = dir.path().join("cache/discovery-cache.db");

        let write_one = |cwd: &str| {
            let project = log::project(cwd).unwrap();
            let encoded = log::encode("dup-id").unwrap();
            let path =
                sessions.join(project).join(encoded).join("session.jsonl");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let content = format!(
                "{}\n{}\n",
                json!({
                    "type": "session",
                    "version": 0,
                    "id": "dup-id",
                    "cwd": cwd,
                    "createdAt": 1_768_478_400_000_i64,
                    "delegationDepth": 0
                }),
                json!({
                    "type": "user/message",
                    "seq": 0,
                    "time": 1_768_478_401_000_i64,
                    "surfaceOp": "append",
                    "data": {
                        "id": "u0",
                        "source": {"kind": "user"},
                        "content": [{"type": "text", "text": "Hi"}]
                    }
                }),
            );
            std::fs::write(&path, content).unwrap();
            path
        };

        let p1 = write_one("/work/a");
        let p2 = write_one("/work/b");
        let scans = AtomicUsize::new(0);
        for expected_scans in [2usize, 2usize] {
            let mut discovery = file_sessions::discover_with_cache(
                "dsh",
                SourceFiles {
                    paths: vec![p1.clone(), p2.clone()],
                    failures: Vec::new(),
                },
                Window::All,
                true,
                DiscoveryCache::at(&cache_path),
                |path| {
                    scans.fetch_add(1, Ordering::Relaxed);
                    Dsh::scan(&sessions, path)
                },
                |_, session, _| Ok(session),
            )
            .unwrap();
            let mut seen = HashSet::with_capacity(discovery.sessions.len());
            discovery
                .sessions
                .retain(|session| seen.insert(session.id.clone()));
            assert_eq!(discovery.sessions.len(), 1);
            assert_eq!(scans.load(Ordering::Relaxed), expected_scans);
        }
    }
}
