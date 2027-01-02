use crate::collect::llm::Client;
use crate::collect::log::Logger;
use crate::collect::model::{Entry, Group, Mode, Summary};
use crate::collect::pool;
use crate::collect::progress::progress;
use crate::collect::summary::{
    self as collect_summary, Context, RequestState, StepOutcome,
};
use agent_dump_core::config::CollectConfig;
use agent_dump_core::output::i18n::{t, terminal};
use serde_json::json;
use std::collections::HashMap;
use std::io::Write;
use std::time::Duration;

enum Job {
    Chunk {
        entry: usize,
        index: usize,
        request: Option<RequestState>,
    },
    Merge {
        entry: usize,
        index: usize,
        payloads: Vec<Summary>,
        request: Option<RequestState>,
    },
    GroupMerge {
        bucket: usize,
        level: usize,
        group_id: usize,
        min_order: usize,
        batch: Vec<Group>,
        request: Option<RequestState>,
    },
}

enum JobResult {
    Session(usize, usize, crate::Result<Summary>),
    Group {
        bucket: usize,
        level: usize,
        min_order: usize,
        group: Group,
    },
    Retry {
        delay: Duration,
        job: Job,
    },
}

enum Session {
    Chunks(Vec<Option<Summary>>),
    Merges(Vec<Option<Summary>>),
    Finished,
    Failed,
}

impl Session {
    fn advance(
        &mut self,
        entry: usize,
        queue: &mut pool::Pending<Job>,
    ) -> Option<Summary> {
        let slots = match self {
            Self::Chunks(slots) | Self::Merges(slots) => slots,
            Self::Finished | Self::Failed => return None,
        };
        let mut payloads: Vec<_> =
            std::mem::take(slots).into_iter().flatten().collect();
        // A single normalized summary needs no merge pass.
        if payloads.len() == 1 {
            *self = Self::Finished;
            return Some(payloads.remove(0));
        }
        let batches: Vec<_> = payloads.chunks(8).map(<[_]>::to_vec).collect();
        *self = Self::Merges(vec![None; batches.len()]);
        for (index, batch) in batches.into_iter().enumerate().rev() {
            queue.push_front(Job::Merge {
                entry,
                index,
                payloads: batch,
                request: None,
            });
        }
        None
    }
}

struct Bucket {
    remaining_sessions: usize,
    ready: Vec<Vec<(usize, Group)>>,
    in_flight: Vec<usize>,
    done: Option<Group>,
    max_depth: usize,
}

impl Bucket {
    fn new() -> Self {
        Self {
            remaining_sessions: 0,
            ready: vec![Vec::new()],
            in_flight: vec![0],
            done: None,
            max_depth: 0,
        }
    }

    fn ensure_level(&mut self, level: usize) {
        if self.ready.len() <= level {
            self.ready.resize_with(level + 1, Vec::new);
            self.in_flight.resize(level + 1, 0);
        }
    }

    fn enqueue_batch(
        &mut self,
        bucket: usize,
        target_level: usize,
        mut items: Vec<(usize, Group)>,
        level_dispatched: &mut Vec<usize>,
        queue: &mut pool::Pending<Job>,
    ) {
        items.sort_by_key(|(order, _)| *order);
        let min_order = items[0].0;
        let batch: Vec<Group> = items.into_iter().map(|(_, g)| g).collect();
        self.ensure_level(target_level);
        self.in_flight[target_level] += 1;
        self.max_depth = self.max_depth.max(target_level);
        if level_dispatched.len() <= target_level {
            level_dispatched.resize(target_level + 1, 0);
        }
        level_dispatched[target_level] += 1;
        let group_id = level_dispatched[target_level];
        // Append behind chunks so straggler chunks start early while merges fill the tail.
        queue.push_back(Job::GroupMerge {
            bucket,
            level: target_level,
            group_id,
            min_order,
            batch,
            request: None,
        });
    }

    fn schedule(
        &mut self,
        bucket: usize,
        level_dispatched: &mut Vec<usize>,
        queue: &mut pool::Pending<Job>,
    ) {
        let mut level = 0;
        while level < self.ready.len() {
            while self.ready[level].len() >= 8 {
                let items: Vec<_> = self.ready[level].drain(..8).collect();
                self.enqueue_batch(
                    bucket,
                    level + 1,
                    items,
                    level_dispatched,
                    queue,
                );
            }
            let upstream_active = self.remaining_sessions > 0
                || self.in_flight[..=level].iter().any(|&n| n > 0)
                || self.ready[..level].iter().any(|r| !r.is_empty());
            if !upstream_active {
                match self.ready[level].len() {
                    0 => {}
                    1 => {
                        let higher_active = self.ready[level + 1..]
                            .iter()
                            .any(|r| !r.is_empty())
                            || self.in_flight[level + 1..]
                                .iter()
                                .any(|&n| n > 0);
                        let item = self.ready[level].pop().unwrap();
                        if higher_active {
                            self.ensure_level(level + 1);
                            self.ready[level + 1].push(item);
                        } else {
                            self.done = Some(item.1);
                            return;
                        }
                    }
                    _ => {
                        let items = std::mem::take(&mut self.ready[level]);
                        self.enqueue_batch(
                            bucket,
                            level + 1,
                            items,
                            level_dispatched,
                            queue,
                        );
                    }
                }
            }
            level += 1;
        }
    }
}

fn summarize_chunk(
    entry_idx: usize,
    entry: &Entry,
    index: usize,
    request: Option<RequestState>,
    client: &Client<'_>,
    mode: Mode,
    logger: &Logger,
) -> JobResult {
    let uri = entry.uri();
    let state = request.unwrap_or_else(|| {
        RequestState::new(crate::collect::prompts::chunk(
            entry,
            &entry.chunks[index],
            index,
            mode,
        ))
    });
    match collect_summary::step(
        client,
        state,
        mode,
        &Context {
            label: format!("{uri} chunk {}/{}", index + 1, entry.chunks.len()),
            phase: "chunk_summary",
            uri: Some(&uri),
            chunk: Some(index + 1),
            chunks: Some(entry.chunks.len()),
        },
        logger,
    ) {
        Ok(StepOutcome::Done(summary)) => {
            JobResult::Session(entry_idx, index, Ok(summary))
        }
        Ok(StepOutcome::Retry { delay, state }) => JobResult::Retry {
            delay,
            job: Job::Chunk {
                entry: entry_idx,
                index,
                request: Some(state),
            },
        },
        Err(error) => JobResult::Session(entry_idx, index, Err(error)),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "Session merge forwards job metadata, payloads, and retry state"
)]
fn merge_session(
    entry_idx: usize,
    entry: &Entry,
    index: usize,
    payloads: Vec<Summary>,
    request: Option<RequestState>,
    client: &Client<'_>,
    mode: Mode,
    logger: &Logger,
) -> JobResult {
    let uri = entry.uri();
    let state = if let Some(state) = request {
        state
    } else {
        let merged = collect_summary::merge(&payloads, mode);
        if payloads.len() <= 1 || !collect_summary::needs_compression(&merged) {
            return JobResult::Session(entry_idx, index, Ok(merged));
        }
        let prompt =
            crate::collect::prompts::merge(&uri, &payloads, "session", mode);
        if prompt.chars().count() > 64_000 {
            return JobResult::Session(
                entry_idx,
                index,
                Err(format!(
                    "{uri}: session merge input exceeds 64000 characters"
                )
                .into()),
            );
        }
        RequestState::new(prompt)
    };
    match collect_summary::step(
        client,
        state,
        mode,
        &Context {
            label: format!("{uri} session merge"),
            phase: "session_merge",
            uri: Some(&uri),
            chunk: None,
            chunks: Some(entry.chunks.len()),
        },
        logger,
    ) {
        Ok(StepOutcome::Done(summary)) => {
            JobResult::Session(entry_idx, index, Ok(summary))
        }
        Ok(StepOutcome::Retry { delay, state }) => JobResult::Retry {
            delay,
            job: Job::Merge {
                entry: entry_idx,
                index,
                payloads,
                request: Some(state),
            },
        },
        Err(error) => {
            logger.log(
                "llm_merge_fallback",
                json!({
                    "phase": "session_merge",
                    "session_uri": uri,
                    "chunk_total": entry.chunks.len(),
                    "error": error.to_string()
                }),
            );
            let merged = collect_summary::merge(&payloads, mode);
            JobResult::Session(entry_idx, index, Ok(merged))
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "Group merge forwards tree coordinates, batch, and retry state"
)]
fn merge_group(
    bucket: usize,
    level: usize,
    group_id: usize,
    min_order: usize,
    batch: Vec<Group>,
    request: Option<RequestState>,
    client: &Client<'_>,
    mode: Mode,
    logger: &Logger,
) -> JobResult {
    let source = format!("collect://group-level-{level}/group-{group_id}");
    let finish = |summary: Summary| JobResult::Group {
        bucket,
        level,
        min_order,
        group: Group {
            date: batch[0].date.clone(),
            project_directory: batch[0].project_directory.clone(),
            session_uris: batch
                .iter()
                .flat_map(|g| g.session_uris.clone())
                .collect(),
            summary,
        },
    };
    let state = if let Some(state) = request {
        state
    } else {
        let payloads: Vec<_> =
            batch.iter().map(|g| g.summary.clone()).collect();
        let merged = collect_summary::merge(&payloads, mode);
        if batch.len() <= 1 || !collect_summary::needs_compression(&merged) {
            return finish(merged);
        }
        RequestState::new(crate::collect::prompts::merge(
            &source,
            &payloads,
            &format!("group-level-{level}"),
            mode,
        ))
    };
    match collect_summary::step(
        client,
        state,
        mode,
        &Context {
            label: source.clone(),
            phase: "group_merge",
            uri: None,
            chunk: None,
            chunks: None,
        },
        logger,
    ) {
        Ok(StepOutcome::Done(summary)) => finish(summary),
        Ok(StepOutcome::Retry { delay, state }) => JobResult::Retry {
            delay,
            job: Job::GroupMerge {
                bucket,
                level,
                group_id,
                min_order,
                batch,
                request: Some(state),
            },
        },
        Err(error) => {
            logger.log(
                "llm_merge_fallback",
                json!({
                    "phase": "group_merge",
                    "context": source,
                    "level": level,
                    "group_index": group_id,
                    "error": error.to_string()
                }),
            );
            let payloads: Vec<_> =
                batch.iter().map(|g| g.summary.clone()).collect();
            finish(collect_summary::merge(&payloads, mode))
        }
    }
}

pub fn run(
    entries: &[Entry],
    client: &Client<'_>,
    config: &CollectConfig,
    mode: Mode,
    logger: &Logger,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<(Vec<Group>, usize, Vec<String>)> {
    let total_chunks: usize = entries.iter().map(|e| e.chunks.len()).sum();
    let chunk_values = |count: usize| {
        [
            ("current", count.to_string()),
            ("total", total_chunks.to_string()),
            ("concurrency", config.concurrency.to_string()),
        ]
    };
    let session_values = |count: usize| {
        [
            ("current", count.to_string()),
            ("total", entries.len().to_string()),
        ]
    };
    progress(
        "COLLECT_PROGRESS_SUMMARIZE_CHUNKS",
        &chunk_values(0),
        zh,
        warnings,
    )?;
    progress(
        "COLLECT_PROGRESS_MERGE_SESSIONS",
        &session_values(0),
        zh,
        warnings,
    )?;

    let mut buckets: Vec<Bucket> = Vec::new();
    let mut bucket_positions: HashMap<(String, String, String), usize> =
        HashMap::new();
    let mut entry_bucket = Vec::with_capacity(entries.len());
    let mut entry_meta = Vec::with_capacity(entries.len());
    for entry in entries {
        let date = entry.date.to_string();
        let project_directory = entry.session.working_directory();
        let uri = entry.uri();
        let scope = if mode == Mode::Insight || project_directory.is_empty() {
            uri.clone()
        } else {
            String::new()
        };
        let key = (date.clone(), project_directory.clone(), scope);
        let bucket_idx = *bucket_positions.entry(key).or_insert_with(|| {
            buckets.push(Bucket::new());
            buckets.len() - 1
        });
        buckets[bucket_idx].remaining_sessions += 1;
        entry_bucket.push(bucket_idx);
        entry_meta.push((date, project_directory, uri));
    }

    let mut sessions: Vec<_> = entries
        .iter()
        .map(|entry| Session::Chunks(vec![None; entry.chunks.len()]))
        .collect();
    let queue: pool::Pending<Job> = entries
        .iter()
        .enumerate()
        .flat_map(|(entry, e)| {
            (0..e.chunks.len()).map(move |index| Job::Chunk {
                entry,
                index,
                request: None,
            })
        })
        .collect();
    let mut failed = Vec::new();
    let mut last_error = None;
    let mut chunks = 0;
    let mut merged = 0;
    let mut level_dispatched: Vec<usize> = vec![0];
    let mut level_done: Vec<usize> = vec![0];

    pool::run_scheduled(
        config.concurrency,
        queue,
        |job| match job {
            Job::Chunk {
                entry,
                index,
                request,
            } => summarize_chunk(
                entry,
                &entries[entry],
                index,
                request,
                client,
                mode,
                logger,
            ),
            Job::Merge {
                entry,
                index,
                payloads,
                request,
            } => merge_session(
                entry,
                &entries[entry],
                index,
                payloads,
                request,
                client,
                mode,
                logger,
            ),
            Job::GroupMerge {
                bucket,
                level,
                group_id,
                min_order,
                batch,
                request,
            } => merge_group(
                bucket, level, group_id, min_order, batch, request, client,
                mode, logger,
            ),
        },
        |result, queue| match result {
            JobResult::Retry { delay, job } => {
                if let Job::Chunk { entry, .. } | Job::Merge { entry, .. } =
                    &job
                    && matches!(
                        sessions[*entry],
                        Session::Failed | Session::Finished
                    )
                {
                    return Ok(());
                }
                queue.schedule_after(job, delay);
                Ok(())
            }
            JobResult::Session(entry, index, result) => {
                let session = &mut sessions[entry];
                let (Session::Chunks(slots) | Session::Merges(slots)) = session
                else {
                    return Ok(());
                };
                match result {
                    Ok(summary) => {
                        slots[index] = Some(summary);
                        let filled = slots.iter().all(Option::is_some);
                        if matches!(session, Session::Chunks(_)) {
                            chunks += 1;
                            progress(
                                "COLLECT_PROGRESS_SUMMARIZE_CHUNKS",
                                &chunk_values(chunks),
                                zh,
                                warnings,
                            )?;
                        }
                        if filled
                            && let Some(summary) = session.advance(entry, queue)
                        {
                            merged += 1;
                            progress(
                                "COLLECT_PROGRESS_MERGE_SESSIONS",
                                &session_values(merged),
                                zh,
                                warnings,
                            )?;
                            let bucket_idx = entry_bucket[entry];
                            let (date, project_directory, uri) =
                                &entry_meta[entry];
                            let bucket = &mut buckets[bucket_idx];
                            bucket.remaining_sessions -= 1;
                            bucket.ready[0].push((
                                entry,
                                Group {
                                    date: date.clone(),
                                    project_directory: project_directory
                                        .clone(),
                                    session_uris: vec![uri.clone()],
                                    summary,
                                },
                            ));
                            bucket.schedule(
                                bucket_idx,
                                &mut level_dispatched,
                                queue,
                            );
                        }
                    }
                    Err(error) => {
                        *session = Session::Failed;
                        queue.retain(|job| {
                            !matches!(
                                job,
                                Job::Chunk { entry: i, .. }
                                    | Job::Merge { entry: i, .. }
                                    if *i == entry
                            )
                        });
                        let uri = entry_meta[entry].2.clone();
                        failed.push(uri.clone());
                        writeln!(
                            warnings,
                            "{}",
                            terminal(
                                "WARN_SESSION_SUMMARY_SKIPPED",
                                zh,
                                &[
                                    ("uri", uri.clone()),
                                    ("error", error.to_string())
                                ]
                            )
                        )?;
                        logger.log(
                            "session_summary_failed",
                            json!({"session_uri":uri, "error":error.to_string()}),
                        );
                        last_error = Some(error);
                        let bucket_idx = entry_bucket[entry];
                        let bucket = &mut buckets[bucket_idx];
                        bucket.remaining_sessions -= 1;
                        bucket.schedule(
                            bucket_idx,
                            &mut level_dispatched,
                            queue,
                        );
                    }
                }
                Ok(())
            }
            JobResult::Group {
                bucket: bucket_idx,
                level,
                min_order,
                group,
            } => {
                if level_done.len() <= level {
                    level_done.resize(level + 1, 0);
                }
                level_done[level] += 1;
                progress(
                    "COLLECT_PROGRESS_TREE_REDUCTION",
                    &[
                        ("level", level.to_string()),
                        ("current", level_done[level].to_string()),
                        ("total", level_dispatched[level].to_string()),
                    ],
                    zh,
                    warnings,
                )?;
                let bucket = &mut buckets[bucket_idx];
                bucket.in_flight[level] -= 1;
                bucket.ready[level].push((min_order, group));
                bucket.schedule(bucket_idx, &mut level_dispatched, queue);
                Ok(())
            }
        },
    )?;

    let included = entries.len() - failed.len();
    if included == 0
        && let Some(error) = last_error
    {
        return Err(error);
    }
    failed.sort();
    failed.dedup();
    if !failed.is_empty() {
        writeln!(
            warnings,
            "{}",
            t(
                "WARN_SESSION_SUMMARY_FAILURES",
                zh,
                &[("count", failed.len().to_string())]
            )
        )?;
    }
    progress(
        "COLLECT_PROGRESS_RENDER_FINAL",
        &[("current", "0".into()), ("total", "2".into())],
        zh,
        warnings,
    )?;

    let depth = buckets.iter().map(|b| b.max_depth).max().unwrap_or(0);
    let uri_order: HashMap<(&str, &str), usize> = entry_meta
        .iter()
        .enumerate()
        .map(|(index, (date, _, uri))| ((date.as_str(), uri.as_str()), index))
        .collect();
    let working: Vec<Group> = buckets
        .into_iter()
        .filter_map(|bucket| {
            let mut group = bucket.done?;
            if group.session_uris.len() > 1 {
                group.session_uris.sort_by_key(|uri| {
                    uri_order
                        .get(&(group.date.as_str(), uri.as_str()))
                        .copied()
                        .unwrap_or(usize::MAX)
                });
            }
            Some(group)
        })
        .collect();

    progress(
        "COLLECT_PROGRESS_RENDER_FINAL",
        &[("current", "1".into()), ("total", "2".into())],
        zh,
        warnings,
    )?;
    Ok((working, depth, failed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::model::Event;
    use agent_dump_core::config::{AiConfig, LoggingConfig};
    use agent_dump_core::providers::contract::ProviderInfo;
    use agent_dump_core::session::Session as CoreSession;
    use agent_dump_core::session::timestamp::Timestamp;
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    const TEST_PROVIDER: ProviderInfo = ProviderInfo {
        name: "codex",
        display_name: "Codex",
        scheme: "codex",
        identifier_label: "session-id",
        uri_prefixes: &[],
    };

    fn make_entry(id: &str, dir: &str, chunks: usize) -> Entry {
        let ts: Timestamp = "2026-01-15T10:00:00Z".parse().unwrap();
        let mut session = CoreSession::new(
            id.into(),
            format!("Title {id}"),
            PathBuf::from("/tmp/s.jsonl"),
            ts,
            ts,
        );
        session.directory = dir.into();
        Entry {
            date: "2026-01-15".parse().unwrap(),
            session,
            provider: &TEST_PROVIDER,
            chunks: (0..chunks)
                .map(|i| {
                    vec![Event {
                        role: "user".into(),
                        text: format!("{id}-chunk-{i}"),
                    }]
                })
                .collect(),
            messages: Vec::new(),
        }
    }

    fn read_http_body(stream: &mut std::net::TcpStream) -> String {
        let mut buf = [0u8; 4096];
        let mut data = Vec::new();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        while let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&data[..pos]);
                let content_len = headers
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if data.len() >= pos + 4 + content_len {
                    return String::from_utf8_lossy(
                        &data[pos + 4..pos + 4 + content_len],
                    )
                    .into_owned();
                }
            }
        }
        String::new()
    }

    fn write_json_ok(stream: &mut std::net::TcpStream, content: &str) {
        let payload =
            json!({"choices": [{"message": {"content": content}}]}).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let _ = stream.write_all(response.as_bytes());
    }

    #[test]
    fn single_chunk_session_advances_directly_without_merge_job() {
        let mut session = Session::Chunks(vec![Some(Summary::new())]);
        let mut queue = pool::Pending::new();
        assert!(session.advance(0, &mut queue).is_some());
        assert!(queue.is_empty());
    }

    #[test]
    fn bucket_skips_solo_and_leftover_noop_merges() {
        let mut solo = Bucket::new();
        solo.remaining_sessions = 0;
        solo.ready[0].push((
            0,
            Group {
                date: "2026-01-15".into(),
                project_directory: "/p".into(),
                session_uris: vec!["codex://s0".into()],
                summary: Summary::new(),
            },
        ));
        let mut dispatched = vec![0];
        let mut queue = pool::Pending::new();
        solo.schedule(0, &mut dispatched, &mut queue);
        assert!(queue.is_empty());
        assert!(solo.done.is_some());
        assert_eq!(solo.max_depth, 0);

        // 9 items: 8 merge at level 1, 1 leftover passes straight to level 1 without a no-op merge.
        let mut nine = Bucket::new();
        nine.remaining_sessions = 0;
        for i in 0..9 {
            nine.ready[0].push((
                i,
                Group {
                    date: "2026-01-15".into(),
                    project_directory: "/p".into(),
                    session_uris: vec![format!("codex://s{i}")],
                    summary: Summary::new(),
                },
            ));
        }
        nine.schedule(0, &mut dispatched, &mut queue);
        assert_eq!(queue.len(), 1);
        assert_eq!(nine.ready[1].len(), 1);
    }

    #[test]
    fn group_merges_pipeline_while_unrelated_straggler_runs() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let server_gate = Arc::clone(&gate);

        let server = std::thread::spawn(move || {
            let mut handles = Vec::new();
            // Expect 4 calls: fast-1 chunk, fast-2 chunk, straggler chunk, and fast bucket group merge.
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let gate = Arc::clone(&server_gate);
                handles.push(std::thread::spawn(move || {
                    let body = read_http_body(&mut stream);
                    if body.contains("straggler-chunk-0") {
                        let (lock, cvar) = &*gate;
                        let (merged, _) = cvar
                            .wait_timeout_while(
                                lock.lock().unwrap(),
                                Duration::from_secs(5),
                                |done| !*done,
                            )
                            .unwrap();
                        let done = *merged;
                        drop(merged);
                        assert!(
                            done,
                            "group merge was blocked behind unrelated straggler"
                        );
                        write_json_ok(
                            &mut stream,
                            &json!({"requests": ["straggler"], "decisions": [], "outcomes": []})
                                .to_string(),
                        );
                    } else if body.contains("group-level-1") {
                        let (lock, cvar) = &*gate;
                        *lock.lock().unwrap() = true;
                        cvar.notify_all();
                        write_json_ok(
                            &mut stream,
                            &json!({"requests": ["merged-fast"], "decisions": [], "outcomes": []})
                                .to_string(),
                        );
                    } else {
                        // Return 12 distinct facts per session so merging 2 exceeds 12 and invokes LLM.
                        let prefix = if body.contains("fast-1") {
                            "f1"
                        } else {
                            "f2"
                        };
                        let facts: Vec<String> = (0..12)
                            .map(|i| format!("{prefix}-fact-{i}"))
                            .collect();
                        write_json_ok(
                            &mut stream,
                            &json!({"requests": facts, "decisions": [], "outcomes": []})
                                .to_string(),
                        );
                    }
                }));
            }
            for handle in handles {
                handle.join().unwrap();
            }
        });

        let entries = vec![
            make_entry("fast-1", "/proj/fast", 1),
            make_entry("fast-2", "/proj/fast", 1),
            make_entry("straggler", "/proj/slow", 1),
        ];
        let ai = AiConfig {
            provider: "openai".into(),
            base_url: format!("http://{addr}/v1"),
            model: "fixture".into(),
            api_key: "secret".into(),
            reasoning: "default".into(),
            extra_body: serde_json::Value::Object(serde_json::Map::new()),
        };
        let client = Client::new(&ai, 10, 4);
        let config = CollectConfig {
            concurrency: 4,
            timeout: 10,
            denies: std::collections::BTreeMap::new(),
        };
        let logger = Logger::new(
            LoggingConfig {
                enabled: false,
                path: PathBuf::new(),
            },
            false,
        );
        let mut warnings = Vec::new();
        let (groups, depth, failed) = run(
            &entries,
            &client,
            &config,
            Mode::Pm,
            &logger,
            false,
            &mut warnings,
        )
        .unwrap();
        server.join().unwrap();

        assert!(failed.is_empty());
        assert_eq!(depth, 1);
        assert_eq!(groups.len(), 2);
        assert_eq!(
            groups[0].project_directory,
            entries[0].session.working_directory()
        );
        assert_eq!(
            groups[0].session_uris,
            vec!["codex://fast-1", "codex://fast-2"]
        );
        assert_eq!(
            groups[1].project_directory,
            entries[2].session.working_directory()
        );
        assert_eq!(groups[1].session_uris, vec!["codex://straggler"]);
    }

    #[test]
    fn backoff_429_releases_concurrency_slot_for_healthy_chunks() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let healthy_done = Arc::new(AtomicUsize::new(0));
        let slow_retries = Arc::new(AtomicUsize::new(0));
        let srv_healthy = Arc::clone(&healthy_done);
        let srv_slow = Arc::clone(&slow_retries);

        let server = std::thread::spawn(move || {
            let mut handles = Vec::new();
            // 2 slow chunks hit 429 once (2 calls + 2 retries) + 4 healthy chunks = 8 calls.
            for _ in 0..8 {
                let (mut stream, _) = listener.accept().unwrap();
                let healthy = Arc::clone(&srv_healthy);
                let slow = Arc::clone(&srv_slow);
                handles.push(std::thread::spawn(move || {
                    let body = read_http_body(&mut stream);
                    if body.contains("slow-") {
                        let attempt = slow.fetch_add(1, Ordering::SeqCst);
                        if attempt < 2 {
                            let _ = stream.write_all(
                                b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0.4\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                            );
                            return;
                        }
                        assert!(
                            healthy.load(Ordering::SeqCst) >= 4,
                            "healthy chunks were blocked by 429 backoff slots"
                        );
                    } else {
                        healthy.fetch_add(1, Ordering::SeqCst);
                    }
                    write_json_ok(
                        &mut stream,
                        &json!({"requests": ["ok"], "decisions": [], "outcomes": []})
                            .to_string(),
                    );
                }));
            }
            for handle in handles {
                handle.join().unwrap();
            }
        });

        let entries = vec![
            make_entry("slow-0", "/proj/a", 1),
            make_entry("slow-1", "/proj/b", 1),
            make_entry("fast-0", "/proj/c", 1),
            make_entry("fast-1", "/proj/d", 1),
            make_entry("fast-2", "/proj/e", 1),
            make_entry("fast-3", "/proj/f", 1),
        ];
        let ai = AiConfig {
            provider: "openai".into(),
            base_url: format!("http://{addr}/v1"),
            model: "fixture".into(),
            api_key: "secret".into(),
            reasoning: "default".into(),
            extra_body: serde_json::Value::Object(serde_json::Map::new()),
        };
        let client = Client::new(&ai, 10, 2);
        let config = CollectConfig {
            concurrency: 2,
            timeout: 10,
            denies: std::collections::BTreeMap::new(),
        };
        let logger = Logger::new(
            LoggingConfig {
                enabled: false,
                path: PathBuf::new(),
            },
            false,
        );
        let mut warnings = Vec::new();
        let (groups, _, failed) = run(
            &entries,
            &client,
            &config,
            Mode::Pm,
            &logger,
            false,
            &mut warnings,
        )
        .unwrap();
        server.join().unwrap();

        assert!(failed.is_empty());
        assert_eq!(groups.len(), 6);
        assert_eq!(healthy_done.load(Ordering::SeqCst), 4);
    }
}
