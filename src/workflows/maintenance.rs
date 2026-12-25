use crate::cli_args::StatsGroupBy;
use agent_dump_core::output::diagnostics::{self, Diagnostic};
use agent_dump_core::output::formats::OutputFormat;
use agent_dump_core::output::i18n::{t, terminal};
use agent_dump_core::output::render;
use agent_dump_core::parallel;
use agent_dump_core::providers::contract::RecoverableDiagnostic;
use agent_dump_core::providers::registry;
use agent_dump_core::query::index::SearchIndex;
use agent_dump_core::query::scanner::{Scan, WindowScope};
use agent_dump_core::query::{Query, TimeField, filter, scanner};
use agent_dump_core::session::cache::StatCache;
use agent_dump_core::session::usage::{
    SessionUsage, UNKNOWN_MODEL, UsageTotals,
};
use agent_dump_core::session::usage_cache::{
    UsageCache, UsageCacheEntry, fingerprint,
};
use agent_dump_core::storage::source_io::path_text;
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use unicode_width::UnicodeWidthStr;

pub fn providers(
    json: bool,
    zh: bool,
    out: &mut impl Write,
) -> crate::Result<bool> {
    if !json {
        writeln!(out, "{}\n", t("PROVIDERS_HEADER", zh, &[]))?;
        writeln!(
            out,
            "{}\n--- | --- | --- | --- | ---",
            t("PROVIDERS_TABLE_HEADER", zh, &[])
        )?;
    }
    let mut roots = Vec::new();
    let mut records = Vec::new();
    for registration in registry::all() {
        let provider = (registration.open)();
        let search_roots = provider.search_roots()?;
        let states: Vec<_> = search_roots
            .into_iter()
            .map(|(label, path)| {
                let exists = path.exists();
                (label, path, exists)
            })
            .collect();
        let formats = [
            OutputFormat::Json,
            OutputFormat::Markdown,
            OutputFormat::Html,
            OutputFormat::Print,
            OutputFormat::Raw,
        ];
        let supported = formats
            .iter()
            .filter(|f| provider.supports_format(**f))
            .map(|f| f.name())
            .collect::<Vec<_>>();
        if json {
            let search_roots: Vec<_> = states
                .iter()
                .map(|(label, path, exists)| {
                    serde_json::json!({
                        "label": label,
                        "path": path_text(path),
                        "exists": exists
                    })
                })
                .collect();
            records.push(serde_json::json!({
                "provider": registration.info.name,
                "display_name": registration.info.display_name,
                "scheme": registration.info.scheme,
                "identifier_label": registration.info.identifier_label,
                "uri_prefixes": registration.info.uri_prefixes,
                "formats": supported,
                "search_roots": search_roots
            }));
            continue;
        }
        let unsupported = formats
            .iter()
            .filter(|f| !provider.supports_format(**f))
            .map(|f| f.name())
            .collect::<Vec<_>>()
            .join(", ");
        let counts = t(
            "PROVIDERS_ROOT_COUNT",
            zh,
            &[
                (
                    "existing",
                    states
                        .iter()
                        .filter(|(_, _, exists)| *exists)
                        .count()
                        .to_string(),
                ),
                ("total", states.len().to_string()),
            ],
        );
        writeln!(
            out,
            "{} | {}:// | {} | {} | {}",
            registration.info.display_name,
            registration.info.scheme,
            supported.join(", "),
            counts,
            if unsupported.is_empty() {
                t("PROVIDERS_NONE", zh, &[])
            } else {
                unsupported
            }
        )?;
        roots.push((&registration.info, states));
    }
    if json {
        serde_json::to_writer(
            &mut *out,
            &serde_json::json!({
                "schema_version": 1,
                "kind": "providers",
                "status": "ok",
                "data": records
            }),
        )?;
        writeln!(out)?;
        return Ok(true);
    }
    writeln!(out, "\n{}", t("PROVIDERS_SEARCH_ROOTS", zh, &[]))?;
    for (info, roots) in roots {
        writeln!(out, "{}:", info.display_name)?;
        if roots.is_empty() {
            writeln!(out, "{}", t("PROVIDERS_ROOT_NONE", zh, &[]))?;
        }
        for (label, path, exists) in roots {
            writeln!(
                out,
                "  - [{}] {}: {}",
                t(
                    if exists {
                        "PROVIDERS_ROOT_EXISTS"
                    } else {
                        "PROVIDERS_ROOT_MISSING"
                    },
                    zh,
                    &[]
                ),
                label,
                render::safe_line(&path_text(&path))
            )?;
        }
    }
    Ok(true)
}

#[allow(
    clippy::too_many_arguments,
    reason = "Workflow entry point receives normalized CLI options and output writers"
)]
pub fn run(
    query: Option<&Query>,
    scope: WindowScope,
    reindex: bool,
    group_by: StatsGroupBy,
    json: bool,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    let scan = scanner::discover(
        query,
        scope,
        if reindex {
            TimeField::Updated
        } else {
            TimeField::Created
        },
        zh,
        warnings,
    )?;
    if scan.groups.is_empty() && !json {
        let names = query
            .as_ref()
            .and_then(|q| q.providers.as_ref())
            .map(|names| names.iter().cloned().collect::<Vec<_>>().join(","));
        write!(
            out,
            "{}",
            Diagnostic::empty_list(
                names.as_deref(),
                registry::search_roots()?,
                zh
            )
            .render(zh)
        )?;
        return Ok(names.is_some() && scan.failed_providers.is_empty());
    }
    if reindex {
        let mut index = SearchIndex::open()?;
        let mut usage_cache = UsageCache::open();
        writeln!(out, "{}\n", t("REINDEX_START", zh, &[]))?;
        let active: Vec<_> = scan
            .groups
            .iter()
            .filter(|group| !group.sessions.is_empty())
            .collect();
        let names: Vec<_> =
            active.iter().map(|group| group.info.name).collect();
        index.clear_many(&names)?;
        if let Some(cache) = usage_cache.as_mut() {
            cache.clear_many(&names);
        }
        let index_groups: Vec<_> = active
            .iter()
            .map(|group| agent_dump_core::query::index::IndexGroup {
                info: group.info,
                provider: group.provider.as_ref(),
                sessions: &group.sessions,
            })
            .collect();
        let outcomes = index.update_groups_with_usage(
            &index_groups,
            usage_cache.as_mut(),
            zh,
            warnings,
        )?;
        let mut total = 0;
        for (group, (count, _)) in active.iter().zip(outcomes) {
            total += count;
            writeln!(
                out,
                "{}",
                t(
                    "REINDEX_AGENT_DONE",
                    zh,
                    &[
                        ("agent", group.info.display_name.into()),
                        ("count", count.to_string())
                    ]
                )
            )?;
        }
        writeln!(
            out,
            "\n{}",
            t("REINDEX_DONE", zh, &[("count", total.to_string())])
        )?;
        return Ok(true);
    }
    let selection = query
        .as_ref()
        .map(|q| filter::select(&scan.groups, q, zh, warnings))
        .transpose()?;
    let selected = selection.as_ref().map(|s| {
        s.matches
            .iter()
            .map(|m| (m.group, m.session))
            .collect::<HashSet<_>>()
    });
    let selected_ref = selected.as_ref();
    let matched: Vec<(usize, usize)> = scan
        .groups
        .iter()
        .enumerate()
        .flat_map(|(g, group)| {
            (0..group.sessions.len()).filter_map(move |s| {
                if selected_ref
                    .is_some_and(|selected| !selected.contains(&(g, s)))
                {
                    None
                } else {
                    Some((g, s))
                }
            })
        })
        .collect();

    let mut usage_cache = UsageCache::open();
    let loaded = load_matched_usages(
        &scan,
        &matched,
        usage_cache.as_mut(),
        zh,
        warnings,
    )?;

    let today = jiff::ZonedDateTime::now().date();
    let summary =
        aggregate_stats(&scan, &matched, &loaded.usages, group_by, today)?;

    if json {
        let data = serde_json::json!({
            "total": summary.total,
            "by_provider": summary.by_provider,
            "by_time": {
                "today": summary.ages[0],
                "yesterday": summary.ages[1],
                "previous_2_to_7_days": summary.ages[2],
                "previous_8_to_30_days": summary.ages[3],
                "older": summary.ages[4]
            },
            "group_by": group_by.as_str(),
            "groups": summary.groups
        });
        return super::machine::write_with_failures(
            "stats",
            &scan,
            selection.as_ref(),
            &loaded.failures,
            query,
            &data,
            out,
        );
    }
    if summary.total.sessions == 0 {
        let message = match scope {
            WindowScope::Days(days) => {
                t("STATS_NO_SESSIONS", zh, &[("days", days.to_string())])
            }
            WindowScope::Range(since, until) => t(
                "STATS_NO_SESSIONS_RANGE",
                zh,
                &[("since", since.to_string()), ("until", until.to_string())],
            ),
        };
        writeln!(out, "{message}")?;
        return Ok(true);
    }
    render_stats_text(&summary, scope, group_by, zh, out)?;
    Ok(true)
}

struct LoadedUsages {
    usages: Vec<Option<SessionUsage>>,
    failures: Vec<(String, String)>,
}

fn load_matched_usages(
    scan: &Scan,
    matched: &[(usize, usize)],
    usage_cache: Option<&mut UsageCache>,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<LoadedUsages> {
    let mut usages: Vec<Option<SessionUsage>> = vec![None; matched.len()];
    if matched.is_empty() {
        return Ok(LoadedUsages {
            usages,
            failures: Vec::new(),
        });
    }
    let mut stat_cache = StatCache::new();
    let fingerprints: Vec<String> = matched
        .iter()
        .map(|&(g, s)| {
            let group = &scan.groups[g];
            fingerprint(
                group.provider.as_ref(),
                &group.sessions[s],
                &mut stat_cache,
            )
        })
        .collect();

    if let Some(cache) = usage_cache.as_deref() {
        let _ = cache.with_reader(|reader| {
            for (idx, &(g, s)) in matched.iter().enumerate() {
                let group = &scan.groups[g];
                let session = &group.sessions[s];
                usages[idx] = reader.get(
                    group.info.name,
                    &session.id,
                    &fingerprints[idx],
                );
            }
        });
    }

    let misses: Vec<usize> = usages
        .iter()
        .enumerate()
        .filter_map(|(idx, entry)| entry.is_none().then_some(idx))
        .collect();
    if misses.is_empty() {
        return Ok(LoadedUsages {
            usages,
            failures: Vec::new(),
        });
    }

    let mut new_entries: Vec<UsageCacheEntry> = Vec::new();
    let mut failures: Vec<(String, String)> = Vec::new();

    let mut group_buckets: Vec<(usize, Vec<usize>)> = Vec::new();
    for &idx in &misses {
        let g = matched[idx].0;
        if let Some(bucket) = group_buckets.iter_mut().find(|(bg, _)| *bg == g)
        {
            bucket.1.push(idx);
        } else {
            group_buckets.push((g, vec![idx]));
        }
    }

    let mut fallback_misses: Vec<usize> = Vec::new();
    parallel::ordered(
        &group_buckets,
        |(g, indices)| {
            let group = &scan.groups[*g];
            let sessions: Vec<_> = indices
                .iter()
                .map(|&idx| &group.sessions[matched[idx].1])
                .collect();
            let mut diags: Vec<RecoverableDiagnostic> = Vec::new();
            let bulk = group
                .provider
                .read_usages_bulk(&sessions, zh, &mut |diag| {
                    diags.push(diag);
                    Ok(())
                })
                .map(|results| {
                    results
                        .into_iter()
                        .map(|r| r.map_err(|e| e.to_string()))
                        .collect::<Vec<_>>()
                });
            (indices, bulk, diags)
        },
        |(indices, bulk, diags)| {
            for diag in &diags {
                writeln!(
                    warnings,
                    "{}",
                    diagnostics::record_warning(diag, zh)
                )?;
            }
            let Some(results) = bulk else {
                fallback_misses.extend(indices.iter().copied());
                return Ok(());
            };
            for (&idx, result) in indices.iter().zip(results) {
                let (g, s) = matched[idx];
                let group = &scan.groups[g];
                let session = &group.sessions[s];
                match result {
                    Ok(usage) => {
                        new_entries.push(UsageCacheEntry {
                            provider: group.info.name.to_owned(),
                            session_id: session.id.clone(),
                            fingerprint: fingerprints[idx].clone(),
                            usage: usage.clone(),
                        });
                        usages[idx] = Some(usage);
                    }
                    Err(error) => {
                        failures.push((
                            group.info.name.to_owned(),
                            session.id.clone(),
                        ));
                        writeln!(
                            warnings,
                            "{}",
                            terminal(
                                "WARN_SESSION_PARSE_FAILED",
                                zh,
                                &[
                                    ("path", path_text(&session.source_path)),
                                    ("error", error),
                                ],
                            )
                        )?;
                    }
                }
            }
            Ok(())
        },
    )?;

    if !fallback_misses.is_empty() {
        parallel::ordered(
            &fallback_misses,
            |&idx| {
                let (g, s) = matched[idx];
                let group = &scan.groups[g];
                let session = &group.sessions[s];
                let mut diags: Vec<RecoverableDiagnostic> = Vec::new();
                let result = group
                    .provider
                    .read(session, zh, &mut |diag| {
                        diags.push(diag);
                        Ok(())
                    })
                    .map(|data| {
                        SessionUsage::from_session_data(&data, &session.model)
                    })
                    .map_err(|error| error.to_string());
                (idx, result, diags)
            },
            |(idx, result, diags)| {
                for diag in &diags {
                    writeln!(
                        warnings,
                        "{}",
                        diagnostics::record_warning(diag, zh)
                    )?;
                }
                let (g, s) = matched[idx];
                let group = &scan.groups[g];
                let session = &group.sessions[s];
                match result {
                    Ok(usage) => {
                        new_entries.push(UsageCacheEntry {
                            provider: group.info.name.to_owned(),
                            session_id: session.id.clone(),
                            fingerprint: fingerprints[idx].clone(),
                            usage: usage.clone(),
                        });
                        usages[idx] = Some(usage);
                    }
                    Err(error) => {
                        failures.push((
                            group.info.name.to_owned(),
                            session.id.clone(),
                        ));
                        writeln!(
                            warnings,
                            "{}",
                            terminal(
                                "WARN_SESSION_PARSE_FAILED",
                                zh,
                                &[
                                    ("path", path_text(&session.source_path)),
                                    ("error", error),
                                ],
                            )
                        )?;
                    }
                }
                Ok(())
            },
        )?;
    }

    if let Some(cache) = usage_cache {
        cache.put_batch(&new_entries);
    }

    Ok(LoadedUsages { usages, failures })
}

#[derive(Clone, Debug, Default, serde::Serialize)]
struct UsageStats {
    sessions: usize,
    #[serde(rename = "known_messages")]
    messages: usize,
    #[serde(rename = "unknown_message_count_sessions")]
    unknown: usize,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    total_tokens: u64,
    recorded_cost_usd: Option<f64>,
    priced_sessions: usize,
    unpriced_sessions: usize,
}

impl UsageStats {
    fn add(
        &mut self,
        message_count: Option<usize>,
        usage: Option<&UsageTotals>,
    ) {
        self.sessions += 1;
        if let Some(count) = message_count {
            self.messages += count;
        } else {
            self.unknown += 1;
        }
        if let Some(usage) = usage {
            self.input_tokens =
                self.input_tokens.saturating_add(usage.input_tokens);
            self.output_tokens =
                self.output_tokens.saturating_add(usage.output_tokens);
            self.cache_read_tokens = self
                .cache_read_tokens
                .saturating_add(usage.cache_read_tokens);
            self.cache_write_tokens = self
                .cache_write_tokens
                .saturating_add(usage.cache_write_tokens);
            self.total_tokens =
                self.total_tokens.saturating_add(usage.total_tokens);
            if let Some(cost) = usage.recorded_cost_usd {
                *self.recorded_cost_usd.get_or_insert(0.0) += cost;
                self.priced_sessions += 1;
            } else {
                self.unpriced_sessions += 1;
            }
        } else {
            self.unpriced_sessions += 1;
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
struct GroupRow {
    key: String,
    label: String,
    #[serde(flatten)]
    stats: UsageStats,
}

struct StatsSummary {
    total: UsageStats,
    by_provider: BTreeMap<String, UsageStats>,
    ages: [usize; 5],
    groups: Vec<GroupRow>,
}

fn format_day_bucket(date: jiff::civil::Date) -> String {
    format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day())
}

fn format_iso_week_bucket(date: jiff::civil::Date) -> String {
    let iso = date.iso_week_date();
    format!("{:04}-W{:02}", iso.year(), iso.week())
}

fn format_month_bucket(date: jiff::civil::Date) -> String {
    format!("{:04}-{:02}", date.year(), date.month())
}

fn aggregate_stats(
    scan: &Scan,
    matched: &[(usize, usize)],
    usages: &[Option<SessionUsage>],
    group_by: StatsGroupBy,
    today: jiff::civil::Date,
) -> crate::Result<StatsSummary> {
    let mut total = UsageStats::default();
    let mut by_provider: BTreeMap<String, UsageStats> = BTreeMap::new();
    let mut ages = [0_usize; 5];
    let mut grouped: BTreeMap<String, (String, UsageStats)> = BTreeMap::new();
    let mut session_rows: Vec<(i64, String, GroupRow)> = Vec::new();

    for (idx, &(g, s)) in matched.iter().enumerate() {
        let group = &scan.groups[g];
        let session = &group.sessions[s];
        let session_usage = usages[idx].as_ref();
        let totals = session_usage.map(|u| &u.totals);

        total.add(session.message_count, totals);
        by_provider
            .entry(group.info.name.to_owned())
            .or_default()
            .add(session.message_count, totals);

        let date = session.created_at.local_date();
        let days = today.since((jiff::Unit::Day, date))?.get_days();
        ages[if days <= 0 {
            0
        } else if days == 1 {
            1
        } else if days <= 7 {
            2
        } else if days <= 30 {
            3
        } else {
            4
        }] += 1;

        match group_by {
            StatsGroupBy::Provider => {
                let entry = grouped
                    .entry(group.info.name.to_owned())
                    .or_insert_with(|| {
                        (
                            group.info.display_name.to_owned(),
                            UsageStats::default(),
                        )
                    });
                entry.1.add(session.message_count, totals);
            }
            StatsGroupBy::Model => {
                if let Some(usage) = session_usage
                    && !usage.by_model.is_empty()
                {
                    let multi = usage.by_model.len() > 1;
                    for (model, slice) in &usage.by_model {
                        let entry =
                            grouped.entry(model.clone()).or_insert_with(|| {
                                (model.clone(), UsageStats::default())
                            });
                        let msg_count = if multi {
                            Some(slice.messages)
                        } else {
                            session.message_count
                        };
                        entry.1.add(msg_count, Some(slice));
                    }
                } else {
                    let model = session.model.trim();
                    let key = if model.is_empty() {
                        UNKNOWN_MODEL.to_owned()
                    } else {
                        model.to_owned()
                    };
                    let entry = grouped
                        .entry(key.clone())
                        .or_insert_with(|| (key, UsageStats::default()));
                    entry.1.add(session.message_count, totals);
                }
            }
            StatsGroupBy::Day => {
                let key = format_day_bucket(date);
                let entry = grouped
                    .entry(key.clone())
                    .or_insert_with(|| (key, UsageStats::default()));
                entry.1.add(session.message_count, totals);
            }
            StatsGroupBy::Week => {
                let key = format_iso_week_bucket(date);
                let entry = grouped
                    .entry(key.clone())
                    .or_insert_with(|| (key, UsageStats::default()));
                entry.1.add(session.message_count, totals);
            }
            StatsGroupBy::Month => {
                let key = format_month_bucket(date);
                let entry = grouped
                    .entry(key.clone())
                    .or_insert_with(|| (key, UsageStats::default()));
                entry.1.add(session.message_count, totals);
            }
            StatsGroupBy::Session => {
                let uri = format!("{}://{}", group.info.scheme, session.id);
                let mut stats = UsageStats::default();
                stats.add(session.message_count, totals);
                let label = if session.title.trim().is_empty() {
                    uri.clone()
                } else {
                    format!(
                        "{uri} ({})",
                        render::safe_line(session.title.trim())
                    )
                };
                session_rows.push((
                    session.created_at.as_microsecond(),
                    uri.clone(),
                    GroupRow {
                        key: uri,
                        label,
                        stats,
                    },
                ));
            }
        }
    }

    let groups = if group_by == StatsGroupBy::Session {
        session_rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        session_rows.into_iter().map(|(_, _, row)| row).collect()
    } else {
        grouped
            .into_iter()
            .map(|(key, (label, stats))| GroupRow { key, label, stats })
            .collect()
    };

    Ok(StatsSummary {
        total,
        by_provider,
        ages,
        groups,
    })
}

fn format_u64(value: u64) -> String {
    let digits = value.to_string();
    let len = digits.len();
    if len <= 3 {
        return digits;
    }
    let mut out = String::with_capacity(len + (len - 1) / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_cost_value(cost: f64) -> String {
    format!("{cost:.4}")
}

fn format_cost_cell(stats: &UsageStats) -> String {
    match stats.recorded_cost_usd {
        Some(cost) if stats.priced_sessions > 0 => {
            format!("${}", format_cost_value(cost))
        }
        _ => "-".to_owned(),
    }
}

fn pad_left(text: &str, width: usize) -> String {
    let w = UnicodeWidthStr::width(text);
    let pad = width.saturating_sub(w);
    format!("{text}{}", " ".repeat(pad))
}

fn pad_right(text: &str, width: usize) -> String {
    let w = UnicodeWidthStr::width(text);
    let pad = width.saturating_sub(w);
    format!("{}{text}", " ".repeat(pad))
}

fn render_stats_text(
    summary: &StatsSummary,
    scope: WindowScope,
    group_by: StatsGroupBy,
    zh: bool,
    out: &mut impl Write,
) -> crate::Result<()> {
    let header = match scope {
        WindowScope::Days(days) => {
            t("STATS_HEADER", zh, &[("days", days.to_string())])
        }
        WindowScope::Range(since, until) => t(
            "STATS_HEADER_RANGE",
            zh,
            &[("since", since.to_string()), ("until", until.to_string())],
        ),
    };
    writeln!(out, "{header}\n")?;
    writeln!(
        out,
        "{}",
        t(
            "STATS_TOTAL_SESSIONS",
            zh,
            &[("count", summary.total.sessions.to_string())]
        )
    )?;
    writeln!(
        out,
        "{}",
        t(
            if summary.total.unknown == 0 {
                "STATS_TOTAL_MESSAGES"
            } else {
                "STATS_KNOWN_MESSAGES"
            },
            zh,
            &[
                ("count", summary.total.messages.to_string()),
                ("unknown_sessions", summary.total.unknown.to_string())
            ]
        )
    )?;
    writeln!(
        out,
        "{}",
        t(
            "STATS_TOTAL_TOKENS",
            zh,
            &[
                ("total", format_u64(summary.total.total_tokens)),
                ("input", format_u64(summary.total.input_tokens)),
                ("output", format_u64(summary.total.output_tokens)),
                ("cache_read", format_u64(summary.total.cache_read_tokens)),
                ("cache_write", format_u64(summary.total.cache_write_tokens)),
            ]
        )
    )?;
    let cost_line = match (
        summary.total.recorded_cost_usd,
        summary.total.priced_sessions,
        summary.total.unpriced_sessions,
    ) {
        (Some(cost), priced, 0) if priced > 0 => t(
            "STATS_RECORDED_COST",
            zh,
            &[
                ("cost", format_cost_value(cost)),
                ("priced", priced.to_string()),
            ],
        ),
        (Some(cost), priced, unpriced) if priced > 0 => t(
            "STATS_RECORDED_COST_PARTIAL",
            zh,
            &[
                ("cost", format_cost_value(cost)),
                ("priced", priced.to_string()),
                ("unpriced", unpriced.to_string()),
            ],
        ),
        (_, _, unpriced) => t(
            "STATS_RECORDED_COST_UNPRICED",
            zh,
            &[("unpriced", unpriced.to_string())],
        ),
    };
    writeln!(out, "{cost_line}\n")?;

    let section_title = t(
        match group_by {
            StatsGroupBy::Provider => "STATS_BY_AGENT",
            StatsGroupBy::Model => "STATS_BY_MODEL",
            StatsGroupBy::Day => "STATS_BY_DAY",
            StatsGroupBy::Week => "STATS_BY_WEEK",
            StatsGroupBy::Month => "STATS_BY_MONTH",
            StatsGroupBy::Session => "STATS_BY_SESSION",
        },
        zh,
        &[],
    );
    writeln!(out, "{section_title}")?;

    let first_col = t(
        match group_by {
            StatsGroupBy::Provider => "STATS_COL_PROVIDER",
            StatsGroupBy::Model => "STATS_COL_MODEL",
            StatsGroupBy::Day => "STATS_COL_DAY",
            StatsGroupBy::Week => "STATS_COL_WEEK",
            StatsGroupBy::Month => "STATS_COL_MONTH",
            StatsGroupBy::Session => "STATS_COL_SESSION",
        },
        zh,
        &[],
    );
    let headers = [
        first_col,
        t("STATS_COL_SESSIONS", zh, &[]),
        t("STATS_COL_MESSAGES", zh, &[]),
        t("STATS_COL_INPUT", zh, &[]),
        t("STATS_COL_OUTPUT", zh, &[]),
        t("STATS_COL_CACHE_READ", zh, &[]),
        t("STATS_COL_CACHE_WRITE", zh, &[]),
        t("STATS_COL_TOTAL_TOKENS", zh, &[]),
        t("STATS_COL_COST", zh, &[]),
        t("STATS_COL_UNPRICED", zh, &[]),
    ];

    let rows: Vec<[String; 10]> = summary
        .groups
        .iter()
        .map(|row| {
            let messages = if row.stats.unknown == 0 {
                format_u64(row.stats.messages as u64)
            } else {
                format!("{}*", format_u64(row.stats.messages as u64))
            };
            [
                render::safe_line(&row.label),
                format_u64(row.stats.sessions as u64),
                messages,
                format_u64(row.stats.input_tokens),
                format_u64(row.stats.output_tokens),
                format_u64(row.stats.cache_read_tokens),
                format_u64(row.stats.cache_write_tokens),
                format_u64(row.stats.total_tokens),
                format_cost_cell(&row.stats),
                format_u64(row.stats.unpriced_sessions as u64),
            ]
        })
        .collect();

    let mut widths = [0_usize; 10];
    for (col, title) in headers.iter().enumerate() {
        widths[col] = UnicodeWidthStr::width(title.as_str());
    }
    for row in &rows {
        for (col, cell) in row.iter().enumerate() {
            widths[col] =
                widths[col].max(UnicodeWidthStr::width(cell.as_str()));
        }
    }

    let format_row = |cells: &[String; 10]| -> String {
        let mut parts = Vec::with_capacity(10);
        for (col, cell) in cells.iter().enumerate() {
            if col == 0 {
                parts.push(pad_left(cell, widths[col]));
            } else {
                parts.push(pad_right(cell, widths[col]));
            }
        }
        format!("  {}", parts.join("  "))
    };

    writeln!(out, "{}", format_row(&headers))?;
    let sep: [String; 10] = std::array::from_fn(|col| "-".repeat(widths[col]));
    writeln!(out, "{}", format_row(&sep))?;
    for row in &rows {
        writeln!(out, "{}", format_row(row))?;
    }

    writeln!(out, "\n{}", t("STATS_BY_TIME", zh, &[]))?;
    for (key, count) in [
        "TIME_TODAY",
        "TIME_YESTERDAY",
        "TIME_THIS_WEEK",
        "TIME_THIS_MONTH",
        "TIME_OLDER",
    ]
    .into_iter()
    .zip(summary.ages)
    {
        if count > 0 {
            writeln!(
                out,
                "{}",
                t(
                    "STATS_TIME_ROW",
                    zh,
                    &[("label", t(key, zh, &[])), ("count", count.to_string())]
                )
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn iso_week_and_month_bucketing_handles_year_boundaries() {
        // 2025-12-31 is Wednesday of ISO week 2026-W01
        assert_eq!(format_day_bucket(date(2025, 12, 31)), "2025-12-31");
        assert_eq!(format_iso_week_bucket(date(2025, 12, 31)), "2026-W01");
        assert_eq!(format_month_bucket(date(2025, 12, 31)), "2025-12");

        // 2026-01-01 is Thursday of ISO week 2026-W01
        assert_eq!(format_iso_week_bucket(date(2026, 1, 1)), "2026-W01");
        assert_eq!(format_month_bucket(date(2026, 1, 1)), "2026-01");

        // 2026-01-05 is Monday of ISO week 2026-W02
        assert_eq!(format_iso_week_bucket(date(2026, 1, 5)), "2026-W02");
    }

    #[test]
    fn format_u64_adds_thousand_separators() {
        assert_eq!(format_u64(0), "0");
        assert_eq!(format_u64(999), "999");
        assert_eq!(format_u64(1_000), "1,000");
        assert_eq!(format_u64(12_345_678), "12,345,678");
    }

    #[test]
    fn usage_stats_serializes_backward_compatible_and_additive_keys() {
        let mut stats = UsageStats::default();
        stats.add(
            Some(4),
            Some(&UsageTotals {
                messages: 4,
                input_tokens: 100,
                output_tokens: 50,
                cache_read_tokens: 20,
                cache_write_tokens: 10,
                total_tokens: 150,
                recorded_cost_usd: Some(0.0125),
            }),
        );
        stats.add(
            None,
            Some(&UsageTotals {
                messages: 0,
                input_tokens: 40,
                output_tokens: 10,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                total_tokens: 50,
                recorded_cost_usd: None,
            }),
        );
        let value = serde_json::to_value(&stats).unwrap();
        assert_eq!(value["sessions"], 2);
        assert_eq!(value["known_messages"], 4);
        assert_eq!(value["unknown_message_count_sessions"], 1);
        assert_eq!(value["input_tokens"], 140);
        assert_eq!(value["output_tokens"], 60);
        assert_eq!(value["cache_read_tokens"], 20);
        assert_eq!(value["cache_write_tokens"], 10);
        assert_eq!(value["total_tokens"], 200);
        assert_eq!(value["recorded_cost_usd"], 0.0125);
        assert_eq!(value["priced_sessions"], 1);
        assert_eq!(value["unpriced_sessions"], 1);
    }
}
