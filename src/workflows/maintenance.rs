use agent_dump_core::output::diagnostics::Diagnostic;
use agent_dump_core::output::formats::OutputFormat;
use agent_dump_core::output::i18n::t;
use agent_dump_core::output::render;
use agent_dump_core::providers::registry;
use agent_dump_core::query::index::SearchIndex;
use agent_dump_core::query::scanner::WindowScope;
use agent_dump_core::query::{Query, TimeField, filter, scanner};
use agent_dump_core::storage::source_io::path_text;
use std::collections::BTreeMap;
use std::io::Write;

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

pub fn run(
    query: Option<&Query>,
    scope: WindowScope,
    reindex: bool,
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
        writeln!(out, "{}\n", t("REINDEX_START", zh, &[]))?;
        let active: Vec<_> = scan
            .groups
            .iter()
            .filter(|group| !group.sessions.is_empty())
            .collect();
        let names: Vec<_> =
            active.iter().map(|group| group.info.name).collect();
        index.clear_many(&names)?;
        let index_groups: Vec<_> = active
            .iter()
            .map(|group| agent_dump_core::query::index::IndexGroup {
                info: group.info,
                provider: group.provider.as_ref(),
                sessions: &group.sessions,
            })
            .collect();
        let outcomes = index.update_groups(&index_groups, zh, warnings)?;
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
    let mut stats: BTreeMap<&str, MessageStats> = BTreeMap::new();
    let selected = selection.as_ref().map(|s| {
        s.matches
            .iter()
            .map(|m| (m.group, m.session))
            .collect::<std::collections::HashSet<_>>()
    });
    let mut total = MessageStats::default();
    let mut ages = [0_usize; 5];
    let today = jiff::ZonedDateTime::now().date();
    for (g, group) in scan.groups.iter().enumerate() {
        for (s, session) in group.sessions.iter().enumerate() {
            if selected
                .as_ref()
                .is_some_and(|selected| !selected.contains(&(g, s)))
            {
                continue;
            }
            stats
                .entry(if json {
                    group.info.name
                } else {
                    group.info.display_name
                })
                .or_default()
                .add(session.message_count);
            total.add(session.message_count);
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
        }
    }
    if json {
        let data = serde_json::json!({
            "total": total,
            "by_provider": stats,
            "by_time": {
                "today": ages[0], "yesterday": ages[1],
                "previous_2_to_7_days": ages[2],
                "previous_8_to_30_days": ages[3], "older": ages[4]
            }
        });
        return super::machine::write(
            "stats",
            &scan,
            selection.as_ref(),
            query,
            &data,
            out,
        );
    }
    if total.sessions == 0 {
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
            &[("count", total.sessions.to_string())]
        )
    )?;
    writeln!(
        out,
        "{}\n",
        t(
            if total.unknown == 0 {
                "STATS_TOTAL_MESSAGES"
            } else {
                "STATS_KNOWN_MESSAGES"
            },
            zh,
            &[
                ("count", total.messages.to_string()),
                ("unknown_sessions", total.unknown.to_string())
            ]
        )
    )?;
    writeln!(out, "{}", t("STATS_BY_AGENT", zh, &[]))?;
    for (name, stats) in stats {
        writeln!(
            out,
            "{}",
            t(
                if stats.unknown == 0 {
                    "STATS_AGENT_ROW"
                } else {
                    "STATS_AGENT_ROW_WITH_UNKNOWN"
                },
                zh,
                &[
                    ("name", name.into()),
                    ("sessions", stats.sessions.to_string()),
                    ("messages", stats.messages.to_string()),
                    ("unknown_sessions", stats.unknown.to_string())
                ]
            )
        )?;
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
    .zip(ages)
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
    Ok(true)
}

#[derive(Default, serde::Serialize)]
struct MessageStats {
    sessions: usize,
    #[serde(rename = "known_messages")]
    messages: usize,
    #[serde(rename = "unknown_message_count_sessions")]
    unknown: usize,
}

impl MessageStats {
    const fn add(&mut self, count: Option<usize>) {
        self.sessions += 1;
        if let Some(count) = count {
            self.messages += count;
        } else {
            self.unknown += 1;
        }
    }
}
