use crate::query::Query;
use crate::query::index::{IndexGroup, SearchIndex};
use crate::query::scanner::ScannedProvider;
use crate::query::text::{Mode, TextQuery};
use crate::session::cache::SessionDataCache;
use crate::session::{Session, SessionData};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Write;

pub struct Match {
    pub group: usize,
    pub session: usize,
    pub snippet: String,
    pub rank: f64,
}

#[derive(Default)]
pub struct Selection {
    pub matches: Vec<Match>,
    pub failures: HashSet<(String, String)>,
}

pub fn select(
    groups: &[ScannedProvider],
    query: &Query,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<Selection> {
    select_with(groups, query, zh, warnings, SearchIndex::open)
}

fn select_with(
    groups: &[ScannedProvider],
    query: &Query,
    zh: bool,
    warnings: &mut impl Write,
    open_index: impl FnOnce() -> crate::Result<SearchIndex>,
) -> crate::Result<Selection> {
    let text =
        TextQuery::new(query.keyword.as_deref().unwrap_or(""), Mode::Terms);
    let mut index_selection = None;
    if (!text.literals.is_empty() || query.has_facets()) && !groups.is_empty() {
        let result =
            indexed_with_open(open_index, groups, query, &text, zh, warnings);
        match result {
            Ok(result) => index_selection = Some(result),
            Err(error) => {
                let kind = if error.is::<rusqlite::Error>() {
                    "DatabaseError"
                } else if let Some(error) =
                    error.downcast_ref::<crate::storage::source_io::Error>()
                {
                    error.kind
                } else {
                    "OSError"
                };
                writeln!(
                    warnings,
                    "{}",
                    crate::output::i18n::terminal(
                        "WARN_INDEX_UNUSABLE",
                        zh,
                        &[
                            ("agent", groups[0].info.display_name.into()),
                            ("error_type", kind.into()),
                            ("error", error.to_string())
                        ]
                    )
                )?;
            }
        }
    }
    let indexed = index_selection.is_some() && query.roles.is_none();
    let mut selection = match index_selection {
        Some(s) if query.roles.is_none() => s,
        Some(pre) => {
            let candidates: Vec<(usize, usize)> =
                pre.matches.iter().map(|m| (m.group, m.session)).collect();
            let mut evaluated = eval_candidates(
                groups, candidates, query, &text, zh, warnings,
            )?;
            evaluated.failures.extend(pre.failures);
            evaluated
        }
        None => fallback(groups, query, &text, zh, warnings)?,
    };
    selection.matches.sort_by(|a, b| {
        let time = || {
            compare_session_time(groups, a.group, a.session, b.group, b.session)
        };
        if query.mode == Mode::Terms {
            b.rank.total_cmp(&a.rank).then_with(time)
        } else if query.limit.is_some()
            || query.time_field == crate::query::TimeField::Updated
        {
            time()
        } else if indexed && !text.literals.is_empty() {
            a.group
                .cmp(&b.group)
                .then_with(|| b.rank.total_cmp(&a.rank))
                .then_with(time)
        } else {
            a.group
                .cmp(&b.group)
                .then_with(|| a.session.cmp(&b.session))
        }
    });
    if let Some(limit) = query.limit {
        selection.matches.truncate(limit);
    }
    Ok(selection)
}

fn compare_session_time(
    groups: &[ScannedProvider],
    ga: usize,
    sa_idx: usize,
    gb: usize,
    sb_idx: usize,
) -> std::cmp::Ordering {
    let sa = &groups[ga].sessions[sa_idx];
    let sb = &groups[gb].sessions[sb_idx];
    sb.updated_at
        .cmp(&sa.updated_at)
        .then_with(|| sb.created_at.cmp(&sa.created_at))
        .then_with(|| groups[ga].info.name.cmp(groups[gb].info.name))
        .then_with(|| sa.id.cmp(&sb.id))
}

#[derive(Debug)]
struct EarlyStop;

impl std::fmt::Display for EarlyStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("early stop")
    }
}

impl std::error::Error for EarlyStop {}

struct ScopedGroups<'a> {
    positions: HashMap<(String, String), (usize, usize)>,
    groups: Vec<(&'a ScannedProvider, Cow<'a, [Session]>)>,
}

const fn scope_indexing_by_path(query: &Query, text: &TextQuery) -> bool {
    query.path.is_some() && text.literals.is_empty()
}

fn collect_scoped_groups<'a>(
    groups: &'a [ScannedProvider],
    query: &Query,
    text: &TextQuery,
) -> ScopedGroups<'a> {
    let mut positions = HashMap::new();
    let mut scoped_groups = Vec::with_capacity(groups.len());
    let mut path_cache = HashMap::new();
    let filter_by_path = query.path.is_some();
    let scope_indexing = scope_indexing_by_path(query, text);
    for (g, group) in groups.iter().enumerate() {
        if !filter_by_path {
            if group.sessions.is_empty() {
                continue;
            }
            for (s, session) in group.sessions.iter().enumerate() {
                positions.insert(
                    (group.info.name.to_owned(), session.id.clone()),
                    (g, s),
                );
            }
            scoped_groups
                .push((group, Cow::Borrowed(group.sessions.as_slice())));
            continue;
        }
        if !scope_indexing {
            for (s, session) in group.sessions.iter().enumerate() {
                if query
                    .includes_path_cached(&session.directory, &mut path_cache)
                {
                    positions.insert(
                        (group.info.name.to_owned(), session.id.clone()),
                        (g, s),
                    );
                }
            }
            if !group.sessions.is_empty() {
                scoped_groups
                    .push((group, Cow::Borrowed(group.sessions.as_slice())));
            }
            continue;
        }
        let mut matched = Vec::new();
        for (s, session) in group.sessions.iter().enumerate() {
            if query.includes_path_cached(&session.directory, &mut path_cache) {
                positions.insert(
                    (group.info.name.to_owned(), session.id.clone()),
                    (g, s),
                );
                matched.push(session.clone());
            }
        }
        if !matched.is_empty() {
            scoped_groups.push((group, Cow::Owned(matched)));
        }
    }
    ScopedGroups {
        positions,
        groups: scoped_groups,
    }
}

fn indexed_with_open(
    open_index: impl FnOnce() -> crate::Result<SearchIndex>,
    groups: &[ScannedProvider],
    query: &Query,
    text: &TextQuery,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<Selection> {
    let scoped = collect_scoped_groups(groups, query, text);
    if scoped.positions.is_empty() {
        return Ok(Selection::default());
    }
    let mut index = open_index()?;
    indexed_scoped(&mut index, groups, scoped, query, text, zh, warnings)
}

#[cfg(test)]
fn indexed_with(
    index: &mut SearchIndex,
    groups: &[ScannedProvider],
    query: &Query,
    text: &TextQuery,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<Selection> {
    let scoped = collect_scoped_groups(groups, query, text);
    if scoped.positions.is_empty() {
        return Ok(Selection::default());
    }
    indexed_scoped(index, groups, scoped, query, text, zh, warnings)
}

fn indexed_scoped(
    index: &mut SearchIndex,
    groups: &[ScannedProvider],
    scoped: ScopedGroups<'_>,
    query: &Query,
    text: &TextQuery,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<Selection> {
    let ScopedGroups {
        positions,
        groups: scoped_groups,
    } = scoped;
    let mut selection = Selection::default();
    let index_groups: Vec<_> = scoped_groups
        .iter()
        .map(|(group, sessions)| IndexGroup {
            info: group.info,
            provider: group.provider.as_ref(),
            sessions: sessions.as_ref(),
        })
        .collect();
    let outcomes = index.update_groups(&index_groups, zh, warnings)?;
    for ((group, _), (_, failed)) in scoped_groups.iter().zip(outcomes) {
        for id in failed {
            let key = (group.info.name.to_owned(), id);
            if positions.contains_key(&key) {
                selection.failures.insert(key);
            }
        }
    }
    let keys: HashSet<(String, String)> = positions.keys().cloned().collect();
    if text.literals.is_empty() {
        let keys = if query.has_facets() {
            index.filter_facets(query, &keys)?
        } else {
            keys
        };
        for key in keys {
            if let Some(&(group, session)) = positions.get(&key) {
                let title = groups[group].sessions[session].title.clone();
                selection.matches.push(Match {
                    group,
                    session,
                    snippet: title,
                    rank: 0.0,
                });
            }
        }
        return Ok(selection);
    }
    let exact_times =
        (query.limit.is_some() && query.roles.is_none()).then(|| {
            positions
                .iter()
                .map(|((provider, id), &(g, s))| {
                    let session = &groups[g].sessions[s];
                    (
                        (provider.as_str(), id.as_str()),
                        (
                            session.updated_at.as_microsecond(),
                            session.created_at.as_microsecond(),
                        ),
                    )
                })
                .collect::<HashMap<_, _>>()
        });
    for result in index.search_with_facets_and_times(
        text,
        query,
        &keys,
        exact_times.as_ref(),
    )? {
        if let Some(&(group, session)) =
            positions.get(&(result.provider, result.id))
        {
            selection.matches.push(Match {
                group,
                session,
                snippet: result.snippet,
                rank: result.rank,
            });
        }
    }
    Ok(selection)
}

fn fallback(
    groups: &[ScannedProvider],
    query: &Query,
    text: &TextQuery,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<Selection> {
    let mut selection = Selection::default();
    let mut candidates = Vec::new();
    let mut path_cache = HashMap::new();
    let no_content_filter = text.literals.is_empty()
        && query.roles.is_none()
        && !query.has_facets();
    for (g, group) in groups.iter().enumerate() {
        for (s, session) in group.sessions.iter().enumerate() {
            if !query.includes_path_cached(&session.directory, &mut path_cache)
            {
                continue;
            }
            if no_content_filter {
                selection.matches.push(Match {
                    group: g,
                    session: s,
                    snippet: session.title.clone(),
                    rank: 0.0,
                });
            } else {
                candidates.push((g, s));
            }
        }
    }
    if candidates.is_empty() {
        return Ok(selection);
    }
    eval_candidates(groups, candidates, query, text, zh, warnings)
}

fn eval_candidates(
    groups: &[ScannedProvider],
    mut candidates: Vec<(usize, usize)>,
    query: &Query,
    text: &TextQuery,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<Selection> {
    let mut selection = Selection::default();
    if candidates.is_empty() {
        return Ok(selection);
    }
    let early_limit = query.limit.filter(|_| {
        query.mode == Mode::Phrase
            || query.roles.is_some()
            || text.literals.is_empty()
    });
    if early_limit == Some(0) {
        return Ok(selection);
    }
    if early_limit.is_some() {
        candidates.sort_by(|&(ga, sa), &(gb, sb)| {
            compare_session_time(groups, ga, sa, gb, sb)
        });
    } else {
        candidates.sort_unstable();
    }
    let cache = SessionDataCache::default();
    if let Some(limit) = early_limit {
        let mut offset = 0;
        let mut multiplier = 1usize;
        while offset < candidates.len() && selection.matches.len() < limit {
            let needed = limit - selection.matches.len();
            let batch_len = needed
                .saturating_mul(multiplier)
                .min(256.max(needed))
                .min(candidates.len() - offset);
            let stopped = eval_candidate_slice(
                groups,
                &candidates[offset..offset + batch_len],
                &cache,
                query,
                text,
                early_limit,
                zh,
                &mut selection,
                warnings,
            )?;
            offset += batch_len;
            if stopped {
                break;
            }
            multiplier = multiplier.saturating_mul(2).min(16);
        }
    } else {
        eval_candidate_slice(
            groups,
            &candidates,
            &cache,
            query,
            text,
            None,
            zh,
            &mut selection,
            warnings,
        )?;
    }
    Ok(selection)
}

#[allow(
    clippy::too_many_arguments,
    reason = "Candidate evaluator shares query context, cache, and output sinks across slices"
)]
fn eval_candidate_slice(
    groups: &[ScannedProvider],
    slice: &[(usize, usize)],
    cache: &SessionDataCache,
    query: &Query,
    text: &TextQuery,
    early_limit: Option<usize>,
    zh: bool,
    selection: &mut Selection,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    let outcome = crate::parallel::ordered(
        slice,
        |&(g, s)| {
            let group = &groups[g];
            let session = &group.sessions[s];
            let mut diagnostics = Vec::new();
            let result = cache
                .lease(
                    group.info.name,
                    group.provider.as_ref(),
                    session,
                    zh,
                    &mut |d| {
                        diagnostics.push(d);
                        Ok(())
                    },
                )
                .map(|data| {
                    evidence(group.info.name, &data, session, query, text)
                });
            (g, s, result, diagnostics)
        },
        |(g, s, result, diagnostics)| {
            for diagnostic in diagnostics {
                writeln!(
                    warnings,
                    "{}",
                    crate::output::diagnostics::record_warning(&diagnostic, zh)
                )?;
            }
            let group = &groups[g];
            let session = &group.sessions[s];
            match result {
                Ok(Some((snippet, rank))) => {
                    selection.matches.push(Match {
                        group: g,
                        session: s,
                        snippet,
                        rank,
                    });
                    if early_limit
                        .is_some_and(|limit| selection.matches.len() >= limit)
                    {
                        return Err(Box::new(EarlyStop));
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    selection
                        .failures
                        .insert((group.info.name.into(), session.id.clone()));
                    writeln!(
                        warnings,
                        "{}",
                        crate::output::i18n::terminal(
                            "WARN_SESSION_READ_SKIPPED",
                            zh,
                            &[
                                (
                                    "uri",
                                    format!(
                                        "{}://{}",
                                        group.info.scheme, session.id
                                    )
                                ),
                                ("error", error.to_string())
                            ]
                        )
                    )?;
                }
            }
            Ok(())
        },
    );
    match outcome {
        Ok(()) => Ok(false),
        Err(err) if err.is::<EarlyStop>() => Ok(true),
        Err(err) => Err(err),
    }
}

fn evidence(
    provider: &str,
    data: &SessionData,
    session: &Session,
    query: &Query,
    text: &TextQuery,
) -> Option<(String, f64)> {
    if query.has_facets() {
        let facets = crate::query::transcript::SessionFacets::extract(
            provider, session, data,
        );
        if !query.matches_facets(&facets) {
            return None;
        }
    }
    if query.roles.is_none() && text.literals.is_empty() {
        return Some((session.title.clone(), 0.0));
    }
    if let Some(roles) = &query.roles {
        data.messages
            .iter()
            .filter(|message| roles.contains(&message.role.to_lowercase()))
            .find_map(|message| {
                if text.literals.is_empty() {
                    let content =
                        crate::query::transcript::message_texts(message)
                            .join("\n");
                    let normalized = crate::query::text::normalize(&content);
                    let excerpt: String = normalized.chars().take(96).collect();
                    let snippet = if normalized.chars().count() > 96 {
                        format!("{}...", excerpt.trim_end())
                    } else {
                        excerpt
                    };
                    Some((snippet, 0.0))
                } else {
                    let content =
                        crate::query::transcript::searchable_message(message);
                    text.find(&[&content]).map(|e| (e.snippet, 0.0))
                }
            })
    } else {
        text.find(&[
            &session.title,
            &crate::query::transcript::searchable(data),
        ])
        .map(|e| (e.snippet, if e.title_matches { 1.0 } else { 0.0 }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::contract::{
        DiagnosticSink, Discovery, Lookup, Provider, ProviderInfo, SearchRoots,
        Window,
    };
    use crate::query::HasFlag;
    use crate::session::timestamp::Timestamp;
    use crate::session::{Message, Part, Stats};
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    type ReadFn =
        Box<dyn Fn(&Session) -> crate::Result<Vec<Message>> + Send + Sync>;

    struct MockProvider {
        reads: Arc<Mutex<Vec<String>>>,
        reader: ReadFn,
    }

    impl MockProvider {
        fn new(
            reads: Arc<Mutex<Vec<String>>>,
            reader: impl Fn(&Session) -> crate::Result<String>
            + Send
            + Sync
            + 'static,
        ) -> Self {
            Self::with_messages(reads, move |session| {
                let body = reader(session)?;
                Ok(vec![Message::new(
                    "m1".into(),
                    "user",
                    0,
                    vec![Part::text(body, 0)],
                )])
            })
        }

        fn with_messages(
            reads: Arc<Mutex<Vec<String>>>,
            reader: impl Fn(&Session) -> crate::Result<Vec<Message>>
            + Send
            + Sync
            + 'static,
        ) -> Self {
            Self {
                reads,
                reader: Box::new(reader),
            }
        }
    }

    impl Provider for MockProvider {
        fn discover(
            &mut self,
            _: Window,
            _: &mut DiagnosticSink<'_>,
        ) -> crate::Result<Discovery> {
            unreachable!()
        }

        fn find(
            &mut self,
            _: &str,
            _: &mut DiagnosticSink<'_>,
        ) -> crate::Result<Lookup> {
            unreachable!()
        }

        fn read(
            &self,
            session: &Session,
            _: bool,
            _: &mut DiagnosticSink<'_>,
        ) -> crate::Result<SessionData> {
            self.reads.lock().unwrap().push(session.id.clone());
            let messages = (self.reader)(session)?;
            Ok(session.payload(messages, Stats::default()))
        }

        fn source_root(&self) -> &Path {
            Path::new(".")
        }

        fn select_source(&mut self) -> crate::Result<Option<&Path>> {
            Ok(None)
        }

        fn search_roots(&self) -> crate::Result<SearchRoots> {
            Ok(Vec::new())
        }
    }

    fn provider_info(name: &str) -> &'static ProviderInfo {
        &crate::providers::registry::for_name(name).unwrap().info
    }

    fn make_session(
        root: &Path,
        id: &str,
        title: &str,
        directory: &Path,
    ) -> Session {
        let mut session = Session::new(
            id.into(),
            title.into(),
            root.join(format!("{id}.jsonl")),
            Timestamp::UNIX_EPOCH,
            Timestamp::UNIX_EPOCH,
        );
        session.directory = directory.to_string_lossy().into_owned();
        session
    }

    fn facet_message(
        body: &str,
        file_path: Option<&str>,
        is_error: bool,
        model: Option<&str>,
    ) -> Message {
        let mut parts = vec![Part::text(body.into(), 0)];
        if file_path.is_some() || is_error {
            let mut state = serde_json::Map::new();
            if is_error {
                state.insert("status".into(), serde_json::json!("error"));
            }
            if let Some(path) = file_path {
                state.insert(
                    "input".into(),
                    serde_json::json!({ "file_path": path }),
                );
            }
            parts.push(Part::tool(
                "exec_command",
                "call_1",
                serde_json::Value::Object(state),
                0,
            ));
        }
        let mut message = Message::new("m1".into(), "assistant", 0, parts);
        if let Some(model) = model {
            message.model = Some(serde_json::json!(model));
        }
        message
    }

    #[test]
    fn path_filtered_facet_query_never_reads_out_of_path_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let in_path = dir.path().join("project-a");
        let out_path = dir.path().join("project-b");
        std::fs::create_dir_all(&in_path).unwrap();
        std::fs::create_dir_all(&out_path).unwrap();

        let reads = Arc::new(Mutex::new(Vec::new()));
        let in_path_str = in_path.to_string_lossy().into_owned();
        let provider =
            MockProvider::with_messages(Arc::clone(&reads), move |session| {
                assert_eq!(
                    session.directory, in_path_str,
                    "out-of-path session {} must not be read",
                    session.id
                );
                let msg = match session.id.as_str() {
                    "in-1" => facet_message(
                        "auth failure",
                        Some("src/auth/login.rs"),
                        true,
                        Some("gpt-5-codex"),
                    ),
                    "in-2" => facet_message(
                        "docs update",
                        Some("docs/guide.md"),
                        false,
                        Some("claude-sonnet-4"),
                    ),
                    other => panic!("unexpected session {other}"),
                };
                Ok(vec![msg])
            });

        let groups = vec![ScannedProvider {
            info: provider_info("codex"),
            provider: Box::new(provider),
            sessions: vec![
                make_session(dir.path(), "out-1", "Out One", &out_path),
                make_session(dir.path(), "in-1", "In One", &in_path),
                make_session(dir.path(), "out-2", "Out Two", &out_path),
                make_session(dir.path(), "in-2", "In Two", &in_path),
            ],
        }];

        let scoped_path =
            crate::query::project_path(&in_path.to_string_lossy()).unwrap();
        let text = TextQuery::new("", Mode::Terms);

        let facet_queries = [
            Query {
                path: Some(scoped_path.clone()),
                has: BTreeSet::from([HasFlag::Error]),
                ..Query::default()
            },
            Query {
                path: Some(scoped_path.clone()),
                files: Some(BTreeSet::from(["login.rs".into()])),
                ..Query::default()
            },
            Query {
                path: Some(scoped_path),
                models: Some(BTreeSet::from(["gpt-5".into()])),
                ..Query::default()
            },
        ];

        for (case_idx, query) in facet_queries.iter().enumerate() {
            reads.lock().unwrap().clear();
            let mut index = SearchIndex::at(
                &dir.path().join(format!("index-{case_idx}.db")),
            )
            .unwrap();
            let mut warnings = Vec::new();

            let selection = indexed_with(
                &mut index,
                &groups,
                query,
                &text,
                false,
                &mut warnings,
            )
            .unwrap();

            let mut read_ids = reads.lock().unwrap().clone();
            read_ids.sort();
            assert_eq!(read_ids, vec!["in-1", "in-2"]);
            assert!(selection.failures.is_empty());
            assert_eq!(selection.matches.len(), 1);
            assert_eq!(selection.matches[0].group, 0);
            assert_eq!(selection.matches[0].session, 1);
            assert_eq!(selection.matches[0].rank.to_bits(), 0.0_f64.to_bits());
        }
    }

    #[test]
    fn unfiltered_query_reads_all_sessions_across_groups() {
        let dir = tempfile::tempdir().unwrap();
        let dir_a = dir.path().join("alpha");
        let dir_b = dir.path().join("beta");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let reads_a = Arc::new(Mutex::new(Vec::new()));
        let reads_b = Arc::new(Mutex::new(Vec::new()));
        let groups = vec![
            ScannedProvider {
                info: provider_info("codex"),
                provider: Box::new(MockProvider::new(
                    Arc::clone(&reads_a),
                    |s| Ok(format!("shared keyword in {}", s.id)),
                )),
                sessions: vec![
                    make_session(dir.path(), "a1", "Alpha 1", &dir_a),
                    make_session(dir.path(), "a2", "Alpha 2", &dir_b),
                ],
            },
            ScannedProvider {
                info: provider_info("claudecode"),
                provider: Box::new(MockProvider::new(
                    Arc::clone(&reads_b),
                    |s| Ok(format!("shared keyword in {}", s.id)),
                )),
                sessions: vec![make_session(
                    dir.path(),
                    "b1",
                    "Beta 1",
                    &dir_b,
                )],
            },
        ];

        let query = Query {
            keyword: Some("keyword".into()),
            ..Query::default()
        };
        let text = TextQuery::new("keyword", Mode::Terms);
        let mut index = SearchIndex::at(&dir.path().join("index.db")).unwrap();
        let mut warnings = Vec::new();

        let selection = indexed_with(
            &mut index,
            &groups,
            &query,
            &text,
            false,
            &mut warnings,
        )
        .unwrap();

        let mut read_a = reads_a.lock().unwrap().clone();
        read_a.sort();
        assert_eq!(read_a, vec!["a1", "a2"]);
        assert_eq!(*reads_b.lock().unwrap(), vec!["b1"]);

        let mut matched: Vec<(usize, usize)> = selection
            .matches
            .iter()
            .map(|m| (m.group, m.session))
            .collect();
        matched.sort_unstable();
        assert_eq!(matched, vec![(0, 0), (0, 1), (1, 0)]);
    }

    #[test]
    fn multi_provider_facet_query_skips_empty_match_provider_and_zips_outcomes_accurately()
     {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target-repo");
        let other = dir.path().join("other-repo");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        let reads_first = Arc::new(Mutex::new(Vec::new()));
        let reads_second = Arc::new(Mutex::new(Vec::new()));

        let groups = vec![
            ScannedProvider {
                info: provider_info("codex"),
                provider: Box::new(MockProvider::with_messages(
                    Arc::clone(&reads_first),
                    |session| {
                        panic!(
                            "provider with zero matching sessions must not be \
                             read (got {})",
                            session.id
                        )
                    },
                )),
                sessions: vec![
                    make_session(dir.path(), "codex-out-1", "Other 1", &other),
                    make_session(dir.path(), "codex-out-2", "Other 2", &other),
                ],
            },
            ScannedProvider {
                info: provider_info("claudecode"),
                provider: Box::new(MockProvider::with_messages(
                    Arc::clone(&reads_second),
                    |session| {
                        if session.id == "claude-bad" {
                            return Err("corrupt transcript".into());
                        }
                        Ok(vec![facet_message(
                            "tool error",
                            None,
                            true,
                            Some("claude-sonnet-4"),
                        )])
                    },
                )),
                sessions: vec![
                    make_session(dir.path(), "claude-out", "Out", &other),
                    make_session(dir.path(), "claude-ok", "Ok", &target),
                    make_session(dir.path(), "claude-bad", "Bad", &target),
                ],
            },
        ];

        let query = Query {
            path: Some(
                crate::query::project_path(&target.to_string_lossy()).unwrap(),
            ),
            has: BTreeSet::from([HasFlag::Error]),
            ..Query::default()
        };
        let text = TextQuery::new("", Mode::Terms);
        let mut index = SearchIndex::at(&dir.path().join("index.db")).unwrap();
        let mut warnings = Vec::new();

        let selection = indexed_with(
            &mut index,
            &groups,
            &query,
            &text,
            false,
            &mut warnings,
        )
        .unwrap();

        assert!(reads_first.lock().unwrap().is_empty());
        let mut read_second = reads_second.lock().unwrap().clone();
        read_second.sort();
        assert_eq!(read_second, vec!["claude-bad", "claude-ok"]);

        assert_eq!(selection.matches.len(), 1);
        assert_eq!(selection.matches[0].group, 1);
        assert_eq!(selection.matches[0].session, 1);
        assert_eq!(
            selection.failures,
            HashSet::from([("claudecode".into(), "claude-bad".into())])
        );
    }

    #[test]
    fn selection_failures_records_only_in_path_read_errors() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("wanted");
        let other = dir.path().join("ignored");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        let reads = Arc::new(Mutex::new(Vec::new()));
        let groups = vec![ScannedProvider {
            info: provider_info("codex"),
            provider: Box::new(MockProvider::with_messages(
                Arc::clone(&reads),
                |s| {
                    if s.id.starts_with("bad-") {
                        return Err("read error".into());
                    }
                    Ok(vec![facet_message("failed command", None, true, None)])
                },
            )),
            sessions: vec![
                make_session(dir.path(), "bad-out", "Bad Out", &other),
                make_session(dir.path(), "bad-in", "Bad In", &target),
                make_session(dir.path(), "good-in", "Good In", &target),
            ],
        }];

        let query = Query {
            path: Some(
                crate::query::project_path(&target.to_string_lossy()).unwrap(),
            ),
            has: BTreeSet::from([HasFlag::Error]),
            ..Query::default()
        };
        let text = TextQuery::new("", Mode::Terms);
        let mut index = SearchIndex::at(&dir.path().join("index.db")).unwrap();
        let mut warnings = Vec::new();

        let selection = indexed_with(
            &mut index,
            &groups,
            &query,
            &text,
            false,
            &mut warnings,
        )
        .unwrap();

        let mut read_ids = reads.lock().unwrap().clone();
        read_ids.sort();
        assert_eq!(read_ids, vec!["bad-in", "good-in"]);
        assert_eq!(
            selection.failures,
            HashSet::from([("codex".into(), "bad-in".into())])
        );
        assert_eq!(selection.matches.len(), 1);
        assert_eq!(selection.matches[0].group, 0);
        assert_eq!(selection.matches[0].session, 2);
    }

    #[test]
    fn cold_index_path_filtered_facet_query_only_reads_matching_subset() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("active-project");
        let other = dir.path().join("archive-project");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        let mut sessions = Vec::with_capacity(303);
        for i in 0..300 {
            sessions.push(make_session(
                dir.path(),
                &format!("out-{i:03}"),
                "Archived session",
                &other,
            ));
        }
        for i in 0..3 {
            sessions.push(make_session(
                dir.path(),
                &format!("in-{i}"),
                "Active session",
                &target,
            ));
        }

        let reads = Arc::new(Mutex::new(Vec::new()));
        let payload = "alpha beta gamma delta ".repeat(64);
        let groups = vec![ScannedProvider {
            info: provider_info("codex"),
            provider: Box::new(MockProvider::with_messages(
                Arc::clone(&reads),
                move |s| {
                    Ok(vec![facet_message(
                        &format!("{payload} {}", s.id),
                        Some("src/main.rs"),
                        true,
                        Some("gpt-5-codex"),
                    )])
                },
            )),
            sessions,
        }];

        let query = Query {
            path: Some(
                crate::query::project_path(&target.to_string_lossy()).unwrap(),
            ),
            has: BTreeSet::from([HasFlag::Error]),
            ..Query::default()
        };
        let text = TextQuery::new("", Mode::Terms);
        let mut index = SearchIndex::at(&dir.path().join("index.db")).unwrap();
        let mut warnings = Vec::new();

        let selection = indexed_with(
            &mut index,
            &groups,
            &query,
            &text,
            false,
            &mut warnings,
        )
        .unwrap();

        let mut read_ids = reads.lock().unwrap().clone();
        read_ids.sort();
        assert_eq!(read_ids, vec!["in-0", "in-1", "in-2"]);
        assert_eq!(selection.matches.len(), 3);
        assert!(selection.failures.is_empty());
    }

    #[test]
    fn cold_keyword_search_preserves_global_bm25_corpus_parity_with_path_filter()
     {
        let dir = tempfile::tempdir().unwrap();
        let in_path = dir.path().join("project-a");
        let out_path = dir.path().join("project-b");
        std::fs::create_dir_all(&in_path).unwrap();
        std::fs::create_dir_all(&out_path).unwrap();

        let reads = Arc::new(Mutex::new(Vec::new()));
        let groups = vec![ScannedProvider {
            info: provider_info("codex"),
            provider: Box::new(MockProvider::new(Arc::clone(&reads), |s| {
                Ok(format!("payload body for {}", s.id))
            })),
            sessions: vec![
                make_session(dir.path(), "in-1", "In One", &in_path),
                make_session(dir.path(), "out-1", "Out One", &out_path),
                make_session(dir.path(), "out-2", "Out Two", &out_path),
            ],
        }];

        let scoped_path =
            crate::query::project_path(&in_path.to_string_lossy()).unwrap();
        for (idx, mode) in [Mode::Terms, Mode::Phrase].into_iter().enumerate() {
            reads.lock().unwrap().clear();
            let scoped_query = Query {
                keyword: Some("payload".into()),
                mode,
                path: Some(scoped_path.clone()),
                ..Query::default()
            };
            let full_query = Query {
                keyword: Some("payload".into()),
                mode,
                ..Query::default()
            };
            let text = TextQuery::new("payload", Mode::Terms);
            let mut index =
                SearchIndex::at(&dir.path().join(format!("bm25-{idx}.db")))
                    .unwrap();
            let mut warnings = Vec::new();

            let scoped = indexed_with(
                &mut index,
                &groups,
                &scoped_query,
                &text,
                false,
                &mut warnings,
            )
            .unwrap();
            let mut read_ids = reads.lock().unwrap().clone();
            read_ids.sort();
            assert_eq!(read_ids, vec!["in-1", "out-1", "out-2"]);

            let full = indexed_with(
                &mut index,
                &groups,
                &full_query,
                &text,
                false,
                &mut warnings,
            )
            .unwrap();

            assert_eq!(scoped.matches.len(), 1);
            assert_eq!(scoped.matches[0].group, 0);
            assert_eq!(scoped.matches[0].session, 0);
            let in_full = full
                .matches
                .iter()
                .find(|m| m.group == 0 && m.session == 0)
                .expect("in-1 should match in full search");
            assert_eq!(
                scoped.matches[0].rank.to_bits(),
                in_full.rank.to_bits()
            );
        }
    }

    #[test]
    fn role_filter_uses_index_prefilter_and_falls_back_on_index_error() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("repo");
        std::fs::create_dir_all(&proj).unwrap();

        let mut sessions = vec![
            make_session(dir.path(), "user-hit", "Plain title", &proj),
            make_session(dir.path(), "asst-hit", "Plain title", &proj),
            make_session(dir.path(), "title-hit", "zephyrite title", &proj),
        ];
        for i in 0..17 {
            sessions.push(make_session(
                dir.path(),
                &format!("noise-{i:02}"),
                "Noise",
                &proj,
            ));
        }

        let reads = Arc::new(Mutex::new(Vec::new()));
        let groups = vec![ScannedProvider {
            info: provider_info("codex"),
            provider: Box::new(MockProvider::with_messages(
                Arc::clone(&reads),
                |s| match s.id.as_str() {
                    "user-hit" => Ok(vec![
                        Message::new(
                            "m1".into(),
                            "user",
                            1,
                            vec![Part::text("zephyrite in user msg".into(), 1)],
                        ),
                        facet_message("assistant reply", None, true, None),
                    ]),
                    "asst-hit" => Ok(vec![
                        Message::new(
                            "m1".into(),
                            "user",
                            1,
                            vec![Part::text("normal question".into(), 1)],
                        ),
                        facet_message("zephyrite in asst", None, true, None),
                    ]),
                    "title-hit" => Ok(vec![Message::new(
                        "m1".into(),
                        "user",
                        1,
                        vec![Part::text("unrelated user body".into(), 1)],
                    )]),
                    _ => Ok(vec![Message::new(
                        "m1".into(),
                        "user",
                        1,
                        vec![Part::text("background chatter".into(), 1)],
                    )]),
                },
            )),
            sessions,
        }];

        let db_path = dir.path().join("index.db");
        // Pre-warm the index once.
        {
            let mut index = SearchIndex::at(&db_path).unwrap();
            let index_groups = [IndexGroup {
                info: groups[0].info,
                provider: groups[0].provider.as_ref(),
                sessions: &groups[0].sessions,
            }];
            index
                .update_groups(&index_groups, false, &mut Vec::new())
                .unwrap();
        }
        reads.lock().unwrap().clear();

        // Warm role + keyword query should only read the 3 FTS candidates.
        let query = Query {
            keyword: Some("zephyrite".into()),
            roles: Some(BTreeSet::from(["user".into()])),
            mode: Mode::Terms,
            ..Query::default()
        };
        let mut warnings = Vec::new();
        let selection =
            select_with(&groups, &query, false, &mut warnings, || {
                SearchIndex::at(&db_path)
            })
            .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(selection.matches.len(), 1);
        assert_eq!(
            groups[0].sessions[selection.matches[0].session].id,
            "user-hit"
        );
        assert_eq!(selection.matches[0].rank.to_bits(), 0.0_f64.to_bits());
        assert!(selection.matches[0].snippet.contains("**zephyrite**"));

        let mut read_ids = reads.lock().unwrap().clone();
        read_ids.sort();
        assert_eq!(read_ids, vec!["asst-hit", "title-hit", "user-hit"]);

        // Warm role + facet query (no keyword) should only read the 2 error candidates.
        reads.lock().unwrap().clear();
        let facet_role_query = Query {
            roles: Some(BTreeSet::from(["user".into()])),
            has: BTreeSet::from([HasFlag::Error]),
            ..Query::default()
        };
        let facet_sel = select_with(
            &groups,
            &facet_role_query,
            false,
            &mut warnings,
            || SearchIndex::at(&db_path),
        )
        .unwrap();
        assert_eq!(facet_sel.matches.len(), 2);
        let mut facet_reads = reads.lock().unwrap().clone();
        facet_reads.sort();
        assert_eq!(facet_reads, vec!["asst-hit", "user-hit"]);

        // Index error falls back cleanly with warning and identical result.
        reads.lock().unwrap().clear();
        let mut err_warnings = Vec::new();
        let fallback_sel =
            select_with(&groups, &query, false, &mut err_warnings, || {
                Err("simulated index failure".into())
            })
            .unwrap();
        assert!(!err_warnings.is_empty());
        assert_eq!(fallback_sel.matches.len(), 1);
        assert_eq!(
            groups[0].sessions[fallback_sel.matches[0].session].id,
            "user-hit"
        );
        assert_eq!(reads.lock().unwrap().len(), 20);
    }

    #[test]
    fn fallback_limit_stops_early_and_preserves_exact_time_order() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("repo");
        std::fs::create_dir_all(&proj).unwrap();

        // Build 50 sessions in scrambled timestamp order; top 2 newest have no
        // user message so early stop must skip them and collect the next 5.
        let mut sessions = Vec::with_capacity(50);
        for i in 0..50_i64 {
            let ts = Timestamp::from_microsecond(((i * 37) % 50) * 1_000_000)
                .unwrap();
            let mut s = Session::new(
                format!("s-{i:02}"),
                format!("Title {i}"),
                dir.path().join(format!("s-{i:02}.jsonl")),
                Timestamp::UNIX_EPOCH,
                ts,
            );
            s.directory = proj.to_string_lossy().into_owned();
            sessions.push(s);
        }

        let reads = Arc::new(Mutex::new(Vec::new()));
        let groups = vec![ScannedProvider {
            info: provider_info("codex"),
            provider: Box::new(MockProvider::with_messages(
                Arc::clone(&reads),
                |s| {
                    let secs = s.updated_at.as_microsecond() / 1_000_000;
                    let role = if secs >= 48 { "assistant" } else { "user" };
                    Ok(vec![Message::new(
                        "m1".into(),
                        role,
                        1,
                        vec![Part::text(format!("body {secs}"), 1)],
                    )])
                },
            )),
            sessions,
        }];

        for mode in [Mode::Phrase, Mode::Terms] {
            reads.lock().unwrap().clear();
            let query = Query {
                roles: Some(BTreeSet::from(["user".into()])),
                limit: Some(5),
                mode,
                ..Query::default()
            };
            let mut warnings = Vec::new();
            let selection =
                select_with(&groups, &query, false, &mut warnings, || {
                    unreachable!("role-only query should not open index")
                })
                .unwrap();

            assert!(warnings.is_empty());
            let matched_secs: Vec<i64> = selection
                .matches
                .iter()
                .map(|m| {
                    groups[m.group].sessions[m.session]
                        .updated_at
                        .as_microsecond()
                        / 1_000_000
                })
                .collect();
            assert_eq!(matched_secs, vec![47, 46, 45, 44, 43]);
            assert!(
                reads.lock().unwrap().len() <= 15,
                "expected early stop far below 50 reads, got {}",
                reads.lock().unwrap().len()
            );
        }
    }
}
