use crate::terminal::reader::{Action, Entry, Reader};
use agent_dump_core::output::{
    diagnostics::{self, Diagnostic},
    export,
    formats::OutputFormat,
    i18n::{t, terminal},
    render,
};
use agent_dump_core::providers::contract::{RawExport, render_search_roots};
use agent_dump_core::query::{
    HasFlag, Query, TimeField, context, filter, project_path,
    scanner::{self, Scan, ScannedProvider, WindowScope},
    text::Mode,
};
use agent_dump_core::session::{
    Session, SessionData, cache::SessionDataCache, timestamp::Timestamp,
};
use agent_dump_core::storage::source_io::path_text;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

struct Results {
    positions: Vec<(usize, usize)>,
    rows: Vec<Arc<Entry>>,
    notices: String,
    partial: bool,
}

struct EntryCache {
    grouped: bool,
    time_field: TimeField,
    zh: bool,
    today: jiff::civil::Date,
    yesterday: jiff::civil::Date,
    entries: Vec<Vec<Option<Arc<Entry>>>>,
}

impl EntryCache {
    fn new(
        scan: &Scan,
        grouped: bool,
        time_field: TimeField,
        zh: bool,
        today: jiff::civil::Date,
        yesterday: jiff::civil::Date,
    ) -> Self {
        Self {
            grouped,
            time_field,
            zh,
            today,
            yesterday,
            entries: scan
                .groups
                .iter()
                .map(|group| vec![None; group.sessions.len()])
                .collect(),
        }
    }

    fn reset_if_needed(
        &mut self,
        scan: &Scan,
        grouped: bool,
        time_field: TimeField,
        zh: bool,
        today: jiff::civil::Date,
        yesterday: jiff::civil::Date,
    ) {
        if self.grouped != grouped
            || self.time_field != time_field
            || self.zh != zh
            || self.today != today
            || self.yesterday != yesterday
            || self.entries.len() != scan.groups.len()
        {
            *self = Self::new(scan, grouped, time_field, zh, today, yesterday);
        }
    }
}

struct FormatContext {
    days: Days,
    tz: jiff::tz::TimeZone,
    today_label: String,
    yesterday_label: String,
    msgs_prefix: String,
    msgs_suffix: String,
    group_providers: Vec<String>,
    group_schemes: Vec<String>,
}

impl FormatContext {
    fn new(scan: &Scan, days: Days, zh: bool) -> Self {
        let template = t("READER_MESSAGES", zh, &[("count", "\0".into())]);
        let (msgs_prefix, msgs_suffix) = template
            .split_once('\0')
            .map_or((template.as_str(), ""), |pair| pair);
        let group_providers = scan
            .groups
            .iter()
            .map(|group| render::safe_line(group.info.display_name))
            .collect();
        let group_schemes = scan
            .groups
            .iter()
            .map(|group| format!("{}://", group.info.scheme))
            .collect();
        Self {
            days,
            tz: jiff::tz::TimeZone::system(),
            today_label: t("READER_TODAY", zh, &[]),
            yesterday_label: t("READER_YESTERDAY", zh, &[]),
            msgs_prefix: msgs_prefix.to_owned(),
            msgs_suffix: msgs_suffix.to_owned(),
            group_providers,
            group_schemes,
        }
    }
}

fn format_local_hm(ts: Timestamp, tz: &jiff::tz::TimeZone) -> String {
    if let Ok(instant) = jiff::Timestamp::from_microsecond(ts.as_microsecond())
    {
        let local = instant.to_zoned_datetime(tz.clone());
        let mut out = String::with_capacity(5);
        let _ = write!(out, "{:02}:{:02}", local.hour(), local.minute());
        return out;
    }
    ts.format_local("%H:%M")
}

fn format_local_md(ts: Timestamp, tz: &jiff::tz::TimeZone) -> String {
    if let Ok(instant) = jiff::Timestamp::from_microsecond(ts.as_microsecond())
    {
        let local = instant.to_zoned_datetime(tz.clone());
        let mut out = String::with_capacity(5);
        let _ = write!(out, "{:02}-{:02}", local.month(), local.day());
        return out;
    }
    ts.format_local("%m-%d")
}

fn format_local_ymd(ts: Timestamp, tz: &jiff::tz::TimeZone) -> String {
    if let Ok(instant) = jiff::Timestamp::from_microsecond(ts.as_microsecond())
    {
        let local = instant.to_zoned_datetime(tz.clone());
        let mut out = String::with_capacity(10);
        if cfg!(all(target_os = "linux", target_env = "gnu")) {
            let _ = write!(
                out,
                "{}-{:02}-{:02}",
                local.year(),
                local.month(),
                local.day()
            );
        } else {
            let _ = write!(
                out,
                "{:04}-{:02}-{:02}",
                local.year(),
                local.month(),
                local.day()
            );
        }
        return out;
    }
    ts.format_local("%Y-%m-%d")
}

fn format_local_mdhm(ts: Timestamp, tz: &jiff::tz::TimeZone) -> String {
    if let Ok(instant) = jiff::Timestamp::from_microsecond(ts.as_microsecond())
    {
        let local = instant.to_zoned_datetime(tz.clone());
        let mut out = String::with_capacity(11);
        let _ = write!(
            out,
            "{:02}-{:02} {:02}:{:02}",
            local.month(),
            local.day(),
            local.hour(),
            local.minute()
        );
        return out;
    }
    ts.format_local("%m-%d %H:%M")
}

fn local_date_with_tz(
    ts: Timestamp,
    tz: &jiff::tz::TimeZone,
) -> jiff::civil::Date {
    if let Ok(instant) = jiff::Timestamp::from_microsecond(ts.as_microsecond())
    {
        return instant.to_zoned_datetime(tz.clone()).date();
    }
    ts.local_date()
}

fn entry_fast(
    group_index: usize,
    session: &Session,
    snippet: &str,
    ctx: &FormatContext,
) -> Entry {
    let shown = ctx.days.time_field.timestamp(session);
    let date = local_date_with_tz(shown, &ctx.tz);
    let day = if !ctx.days.grouped {
        String::new()
    } else if date == ctx.days.today {
        ctx.today_label.clone()
    } else if date == ctx.days.yesterday {
        ctx.yesterday_label.clone()
    } else if date.year() == ctx.days.today.year() {
        format_local_md(shown, &ctx.tz)
    } else {
        format_local_ymd(shown, &ctx.tz)
    };
    let mut count = String::with_capacity(
        ctx.msgs_prefix.len() + ctx.msgs_suffix.len() + 6,
    );
    count.push_str(&ctx.msgs_prefix);
    match session.message_count {
        Some(n) => {
            let _ = write!(count, "{n}");
        }
        None => count.push('?'),
    }
    count.push_str(&ctx.msgs_suffix);
    let location = session.display_location();
    let place = std::path::Path::new(&location)
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let scheme = &ctx.group_schemes[group_index];
    let mut uri = String::with_capacity(scheme.len() + session.id.len());
    uri.push_str(scheme);
    uri.push_str(&session.id);
    let span = format!(
        "{} → {}",
        format_local_mdhm(session.created_at, &ctx.tz),
        format_local_mdhm(session.updated_at, &ctx.tz)
    );
    let meta = [
        uri.as_str(),
        location.as_str(),
        session.model.as_str(),
        count.as_str(),
        span.as_str(),
    ]
    .into_iter()
    .filter(|part| !part.trim().is_empty())
    .collect::<Vec<_>>()
    .join(" · ");
    Entry {
        title: render::safe_line(if session.title.trim().is_empty() {
            &session.id
        } else {
            &session.title
        }),
        provider: ctx.group_providers[group_index].clone(),
        model: compact_model(&session.model),
        time: if ctx.days.grouped {
            format_local_hm(shown, &ctx.tz)
        } else {
            format_local_mdhm(shown, &ctx.tz)
        },
        day,
        count,
        place: render::safe_line(&place),
        snippet: if snippet.trim() == session.title.trim() {
            String::new()
        } else {
            render::safe_line(snippet)
        },
        meta: render::safe_line(&meta),
        uri,
    }
}

#[cfg(test)]
fn results(scan: &Scan, query: &Query, zh: bool) -> crate::Result<Results> {
    results_with_cache(scan, query, None, zh)
}

fn results_with_cache(
    scan: &Scan,
    query: &Query,
    mut entry_cache: Option<&mut EntryCache>,
    zh: bool,
) -> crate::Result<Results> {
    let grouped = query.mode != Mode::Terms || query.keyword.is_none();
    let today = Timestamp::now().local_date();
    let yesterday = Timestamp::days_ago(1)?.local_date();
    if let Some(cache) = entry_cache.as_deref_mut() {
        cache.reset_if_needed(
            scan,
            grouped,
            query.time_field,
            zh,
            today,
            yesterday,
        );
    }
    let metadata_only =
        query.keyword.is_none() && query.roles.is_none() && !query.has_facets();
    let days = Days {
        today,
        yesterday,
        grouped,
        time_field: query.time_field,
    };
    let partial_failed_providers = scan.failed_providers.iter().any(|name| {
        query
            .providers
            .as_ref()
            .is_none_or(|names| names.contains(name))
    });

    if metadata_only {
        let mut positions: Vec<(usize, usize)> = Vec::new();
        let mut path_cache = HashMap::new();
        for (g, group) in scan.groups.iter().enumerate() {
            if let Some(names) = query.providers.as_ref()
                && !names.contains(group.info.name)
            {
                continue;
            }
            for (s, session) in group.sessions.iter().enumerate() {
                if query
                    .includes_path_cached(&session.directory, &mut path_cache)
                {
                    positions.push((g, s));
                }
            }
        }
        positions.sort_by(|&(ga, sa_idx), &(gb, sb_idx)| {
            let sa = &scan.groups[ga].sessions[sa_idx];
            let sb = &scan.groups[gb].sessions[sb_idx];
            query
                .time_field
                .timestamp(sb)
                .cmp(&query.time_field.timestamp(sa))
                .then_with(|| sb.updated_at.cmp(&sa.updated_at))
                .then_with(|| sb.created_at.cmp(&sa.created_at))
                .then_with(|| {
                    scan.groups[ga].info.name.cmp(scan.groups[gb].info.name)
                })
                .then_with(|| sa.id.cmp(&sb.id))
        });
        if let Some(limit) = query.limit {
            positions.truncate(limit);
        }
        let mut ctx: Option<FormatContext> = None;
        let mut rows = Vec::with_capacity(positions.len());
        for &(g, s) in &positions {
            if let Some(cache) = entry_cache.as_deref_mut() {
                if let Some(cached) = &cache.entries[g][s] {
                    rows.push(Arc::clone(cached));
                    continue;
                }
                let fmt = ctx
                    .get_or_insert_with(|| FormatContext::new(scan, days, zh));
                let session = &scan.groups[g].sessions[s];
                let built =
                    Arc::new(entry_fast(g, session, &session.title, fmt));
                cache.entries[g][s] = Some(Arc::clone(&built));
                rows.push(built);
            } else {
                let fmt = ctx
                    .get_or_insert_with(|| FormatContext::new(scan, days, zh));
                let session = &scan.groups[g].sessions[s];
                rows.push(Arc::new(entry_fast(
                    g,
                    session,
                    &session.title,
                    fmt,
                )));
            }
        }
        return Ok(Results {
            positions,
            rows,
            notices: String::new(),
            partial: partial_failed_providers,
        });
    }

    let mut notices = Vec::new();
    let unbounded = Query {
        limit: None,
        ..query.clone()
    };
    let (slice, group_offset, retain_providers) = match query.providers.as_ref()
    {
        Some(names)
            if !scan
                .groups
                .iter()
                .all(|group| names.contains(group.info.name)) =>
        {
            let mut matched = scan
                .groups
                .iter()
                .enumerate()
                .filter(|(_, group)| names.contains(group.info.name));
            match (matched.next(), matched.next()) {
                (Some((index, _)), None) => {
                    (&scan.groups[index..=index], index, false)
                }
                (None, _) => (&[][..], 0, false),
                _ => (scan.groups.as_slice(), 0, true),
            }
        }
        _ => (scan.groups.as_slice(), 0, false),
    };
    let mut selection = filter::select(slice, &unbounded, zh, &mut notices)?;
    for matched in &mut selection.matches {
        matched.group += group_offset;
    }
    if retain_providers && let Some(names) = query.providers.as_ref() {
        selection.matches.retain(|matched| {
            names.contains(scan.groups[matched.group].info.name)
        });
    }
    let timestamp = |m: &filter::Match| {
        query
            .time_field
            .timestamp(&scan.groups[m.group].sessions[m.session])
    };
    selection.matches.sort_by(|a, b| {
        let by_time = || timestamp(b).cmp(&timestamp(a));
        if grouped {
            by_time()
        } else {
            b.rank.total_cmp(&a.rank).then_with(by_time)
        }
    });
    if let Some(limit) = query.limit {
        selection.matches.truncate(limit);
    }
    let mut ctx: Option<FormatContext> = None;
    let mut rows = Vec::with_capacity(selection.matches.len());
    for matched in &selection.matches {
        let g = matched.group;
        let s = matched.session;
        let session = &scan.groups[g].sessions[s];
        let no_snippet = matched.snippet.trim() == session.title.trim();
        if no_snippet && let Some(cache) = entry_cache.as_deref_mut() {
            if let Some(cached) = &cache.entries[g][s] {
                rows.push(Arc::clone(cached));
                continue;
            }
            let fmt =
                ctx.get_or_insert_with(|| FormatContext::new(scan, days, zh));
            let built = Arc::new(entry_fast(g, session, &session.title, fmt));
            cache.entries[g][s] = Some(Arc::clone(&built));
            rows.push(built);
            continue;
        }
        let fmt = ctx.get_or_insert_with(|| FormatContext::new(scan, days, zh));
        rows.push(Arc::new(entry_fast(g, session, &matched.snippet, fmt)));
    }
    let notice_text = render::safe_line(&String::from_utf8_lossy(&notices));
    Ok(Results {
        positions: selection
            .matches
            .iter()
            .map(|matched| (matched.group, matched.session))
            .collect(),
        rows,
        notices: notice_text,
        partial: partial_failed_providers || !selection.failures.is_empty(),
    })
}

#[derive(Clone, Copy)]
struct Days {
    today: jiff::civil::Date,
    yesterday: jiff::civil::Date,
    grouped: bool,
    time_field: TimeField,
}

fn compact_model(raw: &str) -> String {
    let clean = render::safe_line(raw);
    if clean.is_empty() {
        return clean;
    }
    let name = clean
        .rsplit_once('/')
        .map_or(clean.as_str(), |(_, tail)| tail);
    let trimmed = name
        .rsplit_once('-')
        .and_then(|(prefix, suffix)| {
            let is_date = suffix.len() == 8
                && suffix.starts_with("20")
                && suffix.bytes().all(|b| b.is_ascii_digit());
            (is_date && !prefix.is_empty()).then_some(prefix)
        })
        .unwrap_or(name);
    trimmed.to_owned()
}

#[cfg(test)]
fn entry(
    provider: &str,
    scheme: &str,
    session: &Session,
    snippet: &str,
    days: &Days,
    zh: bool,
) -> Entry {
    let shown = days.time_field.timestamp(session);
    let date = shown.local_date();
    let day = if !days.grouped {
        String::new()
    } else if date == days.today {
        t("READER_TODAY", zh, &[])
    } else if date == days.yesterday {
        t("READER_YESTERDAY", zh, &[])
    } else if date.year() == days.today.year() {
        shown.format_local("%m-%d")
    } else {
        shown.format_local("%Y-%m-%d")
    };
    let count = t(
        "READER_MESSAGES",
        zh,
        &[(
            "count",
            session
                .message_count
                .map_or_else(|| "?".into(), |count| count.to_string()),
        )],
    );
    let location = session.display_location();
    let place = std::path::Path::new(&location)
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let uri = format!("{scheme}{}", session.id);
    let meta = [
        uri.as_str(),
        location.as_str(),
        session.model.as_str(),
        count.as_str(),
        &format!(
            "{} → {}",
            session.created_at.format_local("%m-%d %H:%M"),
            session.updated_at.format_local("%m-%d %H:%M")
        ),
    ]
    .into_iter()
    .filter(|part| !part.trim().is_empty())
    .collect::<Vec<_>>()
    .join(" · ");
    Entry {
        title: render::safe_line(if session.title.trim().is_empty() {
            &session.id
        } else {
            &session.title
        }),
        provider: render::safe_line(provider),
        model: compact_model(&session.model),
        time: shown.format_local(if days.grouped {
            "%H:%M"
        } else {
            "%m-%d %H:%M"
        }),
        day,
        count,
        place: render::safe_line(&place),
        snippet: if snippet.trim() == session.title.trim() {
            String::new()
        } else {
            render::safe_line(snippet)
        },
        meta: render::safe_line(&meta),
        uri,
    }
}

fn provider_label(query: &Query, zh: bool) -> String {
    let all = t("READER_ALL", zh, &[]);
    query.providers.as_ref().map_or(all, |names| {
        names.iter().cloned().collect::<Vec<_>>().join(",")
    })
}

fn scope(query: &Query, window: WindowScope, zh: bool) -> String {
    let all = t("READER_ALL", zh, &[]);
    let mut values = vec![
        ("providers", provider_label(query, zh)),
        (
            "path",
            query.path.as_ref().map_or_else(
                || all.clone(),
                |path| render::safe_line(&path.display().to_string()),
            ),
        ),
        (
            "roles",
            query.roles.as_ref().map_or_else(
                || all.clone(),
                |roles| roles.iter().cloned().collect::<Vec<_>>().join(","),
            ),
        ),
        ("limit", query.limit.map_or(all, |limit| limit.to_string())),
        (
            "time",
            t(
                if query.time_field == TimeField::Updated {
                    "READER_UPDATED"
                } else {
                    "READER_CREATED"
                },
                zh,
                &[],
            ),
        ),
    ];
    let key = match window {
        WindowScope::Days(days) => {
            values.push(("days", days.to_string()));
            "READER_SCOPE"
        }
        WindowScope::Range(since, until) => {
            values.push(("since", since.to_string()));
            values.push(("until", until.to_string()));
            "READER_SCOPE_RANGE"
        }
    };
    let mut out = t(key, zh, &values);
    if let Some(files) = &query.files {
        out.push_str(" · file=");
        out.push_str(&render::safe_line(
            &files.iter().cloned().collect::<Vec<_>>().join(","),
        ));
    }
    if let Some(models) = &query.models {
        out.push_str(" · model=");
        out.push_str(&render::safe_line(
            &models.iter().cloned().collect::<Vec<_>>().join(","),
        ));
    }
    if !query.has.is_empty() {
        out.push_str(" · has=");
        out.push_str(
            &query
                .has
                .iter()
                .map(|flag| flag.as_str())
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
enum ProviderCycle {
    Unchanged,
    All,
    Only(String),
}

fn next_provider(scan: &Scan, current: Option<&str>) -> ProviderCycle {
    let names: Vec<&str> = scan
        .groups
        .iter()
        .filter(|group| !group.sessions.is_empty())
        .map(|group| group.info.name)
        .collect();
    match current {
        None if names.len() > 1 => ProviderCycle::Only(names[0].to_owned()),
        None => ProviderCycle::Unchanged,
        Some(active) => match names.iter().position(|&name| name == active) {
            Some(index) if index + 1 < names.len() => {
                ProviderCycle::Only(names[index + 1].to_owned())
            }
            _ => ProviderCycle::All,
        },
    }
}

fn day_windows(initial: i64) -> Vec<i64> {
    let mut windows = vec![7, 30, 90, 365];
    if !windows.contains(&initial) {
        windows.push(initial);
        windows.sort_unstable();
    }
    windows
}

fn next_days(windows: &[i64], current: i64) -> i64 {
    let index = windows
        .iter()
        .position(|&days| days == current)
        .map_or(0, |index| (index + 1) % windows.len());
    windows[index]
}

fn can_toggle_here(query: &Query, cwd: Option<&Path>) -> bool {
    query.path.is_none()
        || cwd.is_some_and(|dir| query.path.as_deref() == Some(dir))
}

fn toggle_here(
    query: &Query,
    cwd: Option<&Path>,
    toggleable: bool,
) -> Option<Query> {
    if !toggleable {
        return None;
    }
    let dir = cwd?;
    let mut next = query.clone();
    next.path = if next.path.is_some() {
        None
    } else {
        Some(dir.to_path_buf())
    };
    Some(next)
}

fn toggle_error_filter(query: &Query) -> Query {
    let mut next = query.clone();
    if !next.has.remove(&HasFlag::Error) {
        next.has.insert(HasFlag::Error);
    }
    next
}

fn format_status(base: String, scan_warnings: &[u8], notices: &str) -> String {
    let mut parts = vec![base];
    let warning = render::safe_line(&String::from_utf8_lossy(scan_warnings));
    if !warning.is_empty() {
        parts.push(warning);
    }
    if !notices.is_empty() {
        parts.push(notices.to_owned());
    }
    parts.retain(|part| !part.is_empty());
    parts.join(" · ")
}

fn rescan_in_scope(
    query: &Query,
    base_providers: Option<&BTreeSet<String>>,
    window: WindowScope,
    zh: bool,
) -> crate::Result<(Scan, Vec<u8>, EntryCache, Results)> {
    let mut discover_query = query.clone();
    discover_query.providers = base_providers.cloned();
    let mut scan_warnings = Vec::new();
    let scan = scanner::discover(
        Some(&discover_query),
        window,
        query.time_field,
        zh,
        &mut scan_warnings,
    )?;
    let grouped = query.mode != Mode::Terms || query.keyword.is_none();
    let mut entry_cache = EntryCache::new(
        &scan,
        grouped,
        query.time_field,
        zh,
        Timestamp::now().local_date(),
        Timestamp::days_ago(1)?.local_date(),
    );
    let selected =
        results_with_cache(&scan, query, Some(&mut entry_cache), zh)?;
    Ok((scan, scan_warnings, entry_cache, selected))
}

fn replace_scan(
    scan: &mut Scan,
    cache: &mut SessionDataCache,
    entry_cache: &mut EntryCache,
    incomplete_sessions: &mut HashSet<(usize, usize)>,
    new_scan: Scan,
    new_entry_cache: EntryCache,
) {
    *scan = new_scan;
    *cache = SessionDataCache::default();
    *entry_cache = new_entry_cache;
    incomplete_sessions.clear();
}

fn reload_reader(
    reader: &mut Reader,
    positions: &mut Vec<(usize, usize)>,
    selected: Results,
    query: &Query,
    scope_label: String,
    scan_warnings: &[u8],
    base_status: String,
) {
    let current_uri = reader.selected_uri().map(str::to_owned);
    *positions = selected.positions;
    reader.set_results_preserving(selected.rows, query, current_uri.as_deref());
    reader.set_scope(scope_label);
    reader.partial = selected.partial;
    reader.status =
        format_status(base_status, scan_warnings, &selected.notices);
}

fn set_error_status(reader: &mut Reader, error: &dyn std::fmt::Display) {
    reader.status = render::safe_line(&error.to_string());
}

fn export_marked(
    scan: &Scan,
    picks: &[(usize, usize)],
    operation: &super::interactive::Operation,
    zh: bool,
) -> crate::Result<String> {
    let groups: std::collections::BTreeSet<_> =
        picks.iter().map(|&(g, _)| g).collect();
    for g in groups {
        let group = &scan.groups[g];
        if let Some(diagnostic) = diagnostics::Diagnostic::unsupported_formats(
            group.info,
            group.provider.as_ref(),
            &operation.formats,
            zh,
        ) {
            return Ok(render::safe_line(&diagnostic.render(zh)));
        }
    }
    let configured = match super::interactive::configured_output(operation, zh)?
    {
        Ok(configured) => configured,
        Err(error) => return Ok(render::safe_line(&error)),
    };
    let mut result = Vec::new();
    let mut notices = Vec::new();
    Ok(
        match super::interactive::export(
            &scan.groups,
            picks,
            operation,
            &configured,
            zh,
            &mut result,
            &mut notices,
        ) {
            Ok(_) => render::safe_line(
                String::from_utf8_lossy(&result)
                    .lines()
                    .rfind(|line| !line.trim().is_empty())
                    .unwrap_or_default(),
            ),
            Err(error) => render::safe_line(&error.to_string()),
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn export_current(
    group: &ScannedProvider,
    session: &Session,
    data: &SessionData,
    incomplete: bool,
    locator: Option<&str>,
    context_radius: usize,
    operation: &super::interactive::Operation,
    zh: bool,
) -> String {
    let mut result = Vec::new();
    let mut notices = Vec::new();
    let outcome: crate::Result<()> = (|| {
        if let Some(diagnostic) = Diagnostic::unsupported_formats(
            group.info,
            group.provider.as_ref(),
            &operation.formats,
            zh,
        ) {
            write!(result, "{}", diagnostic.render(zh))?;
            return Ok(());
        }
        let configured =
            match super::interactive::configured_output(operation, zh)? {
                Ok(configured) => configured,
                Err(error) => {
                    writeln!(result, "{error}")?;
                    return Ok(());
                }
            };
        let canonical_uri = format!("{}://{}", group.info.scheme, session.id);
        let output =
            export::output_base(operation.output.as_deref(), &configured)
                .join(group.info.name);
        let mut first_html = None;
        if let Some(locator) = locator {
            let range = context::window(
                data,
                locator,
                context_radius,
                context_radius,
                zh,
            )?;
            let excerpt = export::Excerpt {
                uri: &canonical_uri,
                provider: group.info.name,
                session,
                locator,
                data,
                range,
                incomplete,
                options: operation.export,
            };
            for &format in &operation.formats {
                let path = excerpt.write(format, &output)?;
                writeln!(
                    result,
                    "{}",
                    terminal(
                        "MESSAGE_CONTEXT_EXPORTED",
                        zh,
                        &[
                            ("format", format.name().into()),
                            ("path", path_text(&path))
                        ]
                    )
                )?;
                if format == OutputFormat::Html && first_html.is_none() {
                    first_html = Some(path);
                }
            }
        } else {
            let needs_raw = operation.formats.contains(&OutputFormat::Raw);
            let raw = if needs_raw {
                group.provider.raw_export(session)
            } else {
                Ok(RawExport::Session)
            };
            let target = export::SessionExport {
                provider: group.provider.as_ref(),
                provider_name: group.info.name,
                canonical_uri: &canonical_uri,
                session,
                uri: &canonical_uri,
                data: Some(data),
                raw: &raw,
                options: operation.export,
            };
            let read_failed = |error: &(dyn std::error::Error + 'static)| {
                Diagnostic::read_failed(
                    error,
                    render_search_roots(group.info, group.provider.as_ref()),
                    zh,
                )
                .render(zh)
            };
            if operation.formats.contains(&OutputFormat::Print) {
                render::write_transcript(&mut result, &canonical_uri, data)?;
                result.write_all(b"\n")?;
            }
            for &format in operation
                .formats
                .iter()
                .filter(|format| **format != OutputFormat::Print)
            {
                if format == OutputFormat::Raw
                    && let Err(error) = &raw
                {
                    write!(result, "{}", read_failed(error.as_ref()))?;
                    continue;
                }
                match target.write(format, &output, None) {
                    Ok(path) => {
                        let display_path = render::safe_line(&path_text(&path));
                        let fmt = format.name();
                        writeln!(
                            result,
                            "{}",
                            if zh {
                                format!("✅ 已导出 [{fmt}] 到: {display_path}")
                            } else {
                                format!(
                                    "✅ Exported session [{fmt}] to: {display_path}"
                                )
                            }
                        )?;
                        if format == OutputFormat::Html && first_html.is_none()
                        {
                            first_html = Some(path);
                        }
                    }
                    Err(error) => {
                        write!(result, "{}", read_failed(error.as_ref()))?;
                    }
                }
            }
        }
        if operation.open
            && let Some(html_path) = first_html
            && let Err(error) = crate::terminal::browser::open_file(&html_path)
        {
            writeln!(
                notices,
                "{}",
                terminal(
                    "OPEN_BROWSER_FAILED",
                    zh,
                    &[("path", path_text(&html_path)), ("error", error)]
                )
            )?;
        }
        Ok(())
    })();
    match outcome {
        Ok(()) => render::safe_line(&format!(
            "{} {}",
            String::from_utf8_lossy(&result),
            String::from_utf8_lossy(&notices)
        )),
        Err(error) => render::safe_line(&error.to_string()),
    }
}

pub fn run(
    operation: &super::interactive::Operation,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    if !crate::terminal::tui::available() {
        writeln!(warnings, "{}", t("READER_REQUIRES_TTY", zh, &[]))?;
        return Ok(false);
    }
    let mut query = operation.query.clone().unwrap_or_default();
    let cwd = project_path(".").ok();
    let here_toggleable = can_toggle_here(&query, cwd.as_deref());
    let base_providers = query.providers.clone();
    let mut active_provider: Option<String> = None;
    let mut window = operation.scope;
    let windows = match window {
        WindowScope::Days(days) => day_windows(days),
        WindowScope::Range(_, _) => Vec::new(),
    };
    let mut scan = scanner::discover(
        Some(&query),
        window,
        query.time_field,
        zh,
        warnings,
    )?;
    if scan.groups.is_empty() {
        writeln!(out, "{}", t("READER_EMPTY", zh, &[]))?;
        return Ok(false);
    }
    let grouped = query.mode != Mode::Terms || query.keyword.is_none();
    let mut entry_cache = EntryCache::new(
        &scan,
        grouped,
        query.time_field,
        zh,
        Timestamp::now().local_date(),
        Timestamp::days_ago(1)?.local_date(),
    );
    let selected =
        results_with_cache(&scan, &query, Some(&mut entry_cache), zh)?;
    let mut positions = selected.positions;
    out.flush()?;
    let mut reader = Reader::new(
        selected.rows,
        &query,
        window,
        scope(&query, window, zh),
        zh,
    )?;
    reader.status = selected.notices;
    reader.partial = selected.partial;
    let mut cache = SessionDataCache::default();
    let mut incomplete_sessions: HashSet<(usize, usize)> = HashSet::new();
    loop {
        let mut notices = Vec::new();
        let current_pos = positions.get(reader.selected()).copied();
        let loaded = current_pos.map(|(g, s)| {
            let group = &scan.groups[g];
            cache.get(
                group.info.name,
                group.provider.as_ref(),
                &group.sessions[s],
                zh,
                &mut |d| {
                    incomplete_sessions.insert((g, s));
                    writeln!(
                        notices,
                        "{}",
                        diagnostics::record_warning(&d, zh)
                    )?;
                    Ok(())
                },
            )
        });
        if !notices.is_empty() {
            reader.status =
                format_status(std::mem::take(&mut reader.status), &notices, "");
        }
        let data = loaded
            .as_ref()
            .and_then(|data| data.as_ref().ok())
            .map(std::convert::AsRef::as_ref);
        let error =
            loaded
                .as_ref()
                .and_then(|data| data.as_ref().err())
                .map(|error| {
                    diagnostics::Diagnostic::unexpected(error.as_ref(), zh)
                        .render(zh)
                });
        match reader.next(data, error.as_deref())? {
            Action::Select => {}
            Action::Quit => return Ok(true),
            Action::Search(keyword) => {
                let mut next = query.clone();
                next.keyword = (!keyword.trim().is_empty()).then_some(keyword);
                next.mode = Mode::Terms;
                match results_with_cache(
                    &scan,
                    &next,
                    Some(&mut entry_cache),
                    zh,
                ) {
                    Ok(selected) => {
                        positions = selected.positions;
                        query = next;
                        reader.set_results(selected.rows, &query);
                        reader.status = selected.notices;
                        reader.partial = selected.partial;
                    }
                    Err(error) => {
                        reader.status = render::safe_line(&error.to_string());
                    }
                }
            }
            Action::Refresh => {
                match rescan_in_scope(
                    &query,
                    base_providers.as_ref(),
                    window,
                    zh,
                ) {
                    Ok((new_scan, scan_warnings, new_entries, selected)) => {
                        let status = t(
                            "READER_REFRESHED",
                            zh,
                            &[("count", selected.rows.len().to_string())],
                        );
                        replace_scan(
                            &mut scan,
                            &mut cache,
                            &mut entry_cache,
                            &mut incomplete_sessions,
                            new_scan,
                            new_entries,
                        );
                        reload_reader(
                            &mut reader,
                            &mut positions,
                            selected,
                            &query,
                            scope(&query, window, zh),
                            &scan_warnings,
                            status,
                        );
                    }
                    Err(error) => set_error_status(&mut reader, &error),
                }
            }
            Action::CycleProvider => {
                let next_active =
                    match next_provider(&scan, active_provider.as_deref()) {
                        ProviderCycle::Unchanged => {
                            reader.status =
                                t("READER_SINGLE_PROVIDER", zh, &[]);
                            continue;
                        }
                        ProviderCycle::All => None,
                        ProviderCycle::Only(name) => Some(name),
                    };
                let mut next = query.clone();
                next.providers = next_active.as_ref().map_or_else(
                    || base_providers.clone(),
                    |name| Some(BTreeSet::from([name.clone()])),
                );
                match results_with_cache(
                    &scan,
                    &next,
                    Some(&mut entry_cache),
                    zh,
                ) {
                    Ok(selected) => {
                        let count = selected.rows.len();
                        active_provider = next_active;
                        query = next;
                        let status = t(
                            "READER_PROVIDER_FILTER",
                            zh,
                            &[
                                ("provider", provider_label(&query, zh)),
                                ("count", count.to_string()),
                            ],
                        );
                        reload_reader(
                            &mut reader,
                            &mut positions,
                            selected,
                            &query,
                            scope(&query, window, zh),
                            &[],
                            status,
                        );
                    }
                    Err(error) => set_error_status(&mut reader, &error),
                }
            }
            Action::CycleDays => {
                let WindowScope::Days(days) = window else {
                    reader.status = t("READER_DATE_RANGE_FIXED", zh, &[]);
                    continue;
                };
                let next_days = next_days(&windows, days);
                let next_window = WindowScope::Days(next_days);
                match rescan_in_scope(
                    &query,
                    base_providers.as_ref(),
                    next_window,
                    zh,
                ) {
                    Ok((new_scan, scan_warnings, new_entries, selected)) => {
                        let status = t(
                            "READER_DAYS_WINDOW",
                            zh,
                            &[
                                ("days", next_days.to_string()),
                                ("count", selected.rows.len().to_string()),
                            ],
                        );
                        window = next_window;
                        replace_scan(
                            &mut scan,
                            &mut cache,
                            &mut entry_cache,
                            &mut incomplete_sessions,
                            new_scan,
                            new_entries,
                        );
                        reader.set_window(window);
                        reload_reader(
                            &mut reader,
                            &mut positions,
                            selected,
                            &query,
                            scope(&query, window, zh),
                            &scan_warnings,
                            status,
                        );
                    }
                    Err(error) => set_error_status(&mut reader, &error),
                }
            }
            Action::ToggleHere => {
                let Some(next) =
                    toggle_here(&query, cwd.as_deref(), here_toggleable)
                else {
                    reader.status = t("READER_PATH_FIXED", zh, &[]);
                    continue;
                };
                match results_with_cache(
                    &scan,
                    &next,
                    Some(&mut entry_cache),
                    zh,
                ) {
                    Ok(selected) => {
                        let count = selected.rows.len();
                        query = next;
                        let status = query.path.as_ref().map_or_else(
                            || {
                                t(
                                    "READER_HERE_OFF",
                                    zh,
                                    &[("count", count.to_string())],
                                )
                            },
                            |path| {
                                let label = path
                                    .file_name()
                                    .map(|part| {
                                        part.to_string_lossy().into_owned()
                                    })
                                    .filter(|part| !part.trim().is_empty())
                                    .unwrap_or_else(|| {
                                        path.display().to_string()
                                    });
                                t(
                                    "READER_HERE_ON",
                                    zh,
                                    &[
                                        ("path", render::safe_line(&label)),
                                        ("count", count.to_string()),
                                    ],
                                )
                            },
                        );
                        reload_reader(
                            &mut reader,
                            &mut positions,
                            selected,
                            &query,
                            scope(&query, window, zh),
                            &[],
                            status,
                        );
                    }
                    Err(error) => set_error_status(&mut reader, &error),
                }
            }
            Action::ToggleError => {
                let next = toggle_error_filter(&query);
                match results_with_cache(
                    &scan,
                    &next,
                    Some(&mut entry_cache),
                    zh,
                ) {
                    Ok(selected) => {
                        let count = selected.rows.len();
                        query = next;
                        let status = t(
                            if query.requires_error() {
                                "READER_ERROR_FILTER_ON"
                            } else {
                                "READER_ERROR_FILTER_OFF"
                            },
                            zh,
                            &[("count", count.to_string())],
                        );
                        reload_reader(
                            &mut reader,
                            &mut positions,
                            selected,
                            &query,
                            scope(&query, window, zh),
                            &[],
                            status,
                        );
                    }
                    Err(error) => set_error_status(&mut reader, &error),
                }
            }
            Action::ExportMarked(rows) => {
                let picks: Vec<_> = rows
                    .iter()
                    .filter_map(|&row| positions.get(row).copied())
                    .collect();
                reader.status = export_marked(&scan, &picks, operation, zh)?;
            }
            Action::Export { locator, context } => {
                let Some((g, s)) = current_pos else {
                    continue;
                };
                if locator.is_some()
                    && operation.formats.iter().any(|format| {
                        !matches!(
                            format,
                            OutputFormat::Json
                                | OutputFormat::Markdown
                                | OutputFormat::Html
                        )
                    })
                {
                    reader.status = t("MESSAGE_EXPORT_FORMAT_ERROR", zh, &[]);
                    continue;
                }
                let Some(session_data) = data else {
                    continue;
                };
                let group = &scan.groups[g];
                let session = &group.sessions[s];
                reader.status = export_current(
                    group,
                    session,
                    session_data,
                    incomplete_sessions.contains(&(g, s)),
                    locator.as_deref(),
                    context,
                    operation,
                    zh,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_dump_core::providers::contract::{
        DiagnosticSink, Discovery, Lookup, Provider, ProviderInfo, Window,
    };
    use agent_dump_core::query::scanner::ScannedProvider;
    use agent_dump_core::session::SessionData;
    use std::path::{Path, PathBuf};

    static TEST_PROVIDER: ProviderInfo = ProviderInfo {
        name: "codex",
        display_name: "Codex",
        scheme: "codex",
        identifier_label: "session_id",
        uri_prefixes: &["codex://"],
    };

    static SECOND_PROVIDER: ProviderInfo = ProviderInfo {
        name: "opencode",
        display_name: "OpenCode",
        scheme: "opencode",
        identifier_label: "session_id",
        uri_prefixes: &["opencode://"],
    };

    struct StubProvider;

    impl Provider for StubProvider {
        fn discover(
            &mut self,
            _window: Window,
            _diagnostics: &mut DiagnosticSink<'_>,
        ) -> crate::Result<Discovery> {
            Ok(Discovery::default())
        }

        fn find(
            &mut self,
            _id: &str,
            _diagnostics: &mut DiagnosticSink<'_>,
        ) -> crate::Result<Lookup> {
            Ok(Lookup::default())
        }

        fn read(
            &self,
            _session: &Session,
            _zh: bool,
            _diagnostics: &mut DiagnosticSink<'_>,
        ) -> crate::Result<SessionData> {
            Err("unused".into())
        }

        fn source_root(&self) -> &Path {
            Path::new("")
        }

        fn select_source(&mut self) -> crate::Result<Option<&Path>> {
            Ok(None)
        }

        fn search_roots(&self) -> crate::Result<Vec<(&'static str, PathBuf)>> {
            Ok(Vec::new())
        }
    }

    fn test_session(
        id: &str,
        created_at: Timestamp,
        updated_at: Timestamp,
    ) -> Session {
        Session::new(
            id.into(),
            id.into(),
            PathBuf::new(),
            created_at,
            updated_at,
        )
    }

    #[test]
    fn results_sort_group_and_format_using_query_time_field() {
        let now = Timestamp::now();
        let yesterday = Timestamp::days_ago(1).unwrap();
        let three_days_ago = Timestamp::days_ago(3).unwrap();
        let newer_created = test_session("newer-created", yesterday, yesterday);
        let newer_updated = test_session("newer-updated", three_days_ago, now);
        let scan = Scan {
            groups: vec![ScannedProvider {
                info: &TEST_PROVIDER,
                provider: Box::new(StubProvider),
                sessions: vec![newer_updated, newer_created],
            }],
            failed_providers: Vec::new(),
        };

        let updated = results(&scan, &Query::default(), false).unwrap();
        assert_eq!(
            updated
                .rows
                .iter()
                .map(|row| row.title.as_str())
                .collect::<Vec<_>>(),
            ["newer-updated", "newer-created"]
        );
        assert_eq!(updated.rows[0].day, "Today");
        assert_eq!(updated.rows[0].time, now.format_local("%H:%M"));

        let created_query = Query {
            time_field: TimeField::Created,
            ..Query::default()
        };
        let created = results(&scan, &created_query, false).unwrap();
        assert_eq!(
            created
                .rows
                .iter()
                .map(|row| row.title.as_str())
                .collect::<Vec<_>>(),
            ["newer-created", "newer-updated"]
        );
        assert_eq!(created.rows[0].day, "Yesterday");
        assert_eq!(created.rows[0].time, yesterday.format_local("%H:%M"));
        assert_eq!(created.rows[1].time, three_days_ago.format_local("%H:%M"));
        assert_ne!(created.rows[1].day, "Today");
        let limited = results(
            &scan,
            &Query {
                limit: Some(1),
                ..created_query
            },
            false,
        )
        .unwrap();
        assert_eq!(limited.positions, [(0, 1)]);
        let expected_span = format!(
            "{} → {}",
            three_days_ago.format_local("%m-%d %H:%M"),
            now.format_local("%m-%d %H:%M")
        );
        assert!(
            created.rows[1].meta.contains(&expected_span),
            "{}",
            created.rows[1].meta
        );
    }

    #[test]
    fn entry_projects_time_field_in_grouped_and_ungrouped_views() {
        let created: Timestamp = "2026-03-08T04:15:00+00:00".parse().unwrap();
        let updated: Timestamp = "2026-03-10T09:45:00+00:00".parse().unwrap();
        let session = test_session("s1", created, updated);
        let today = updated.local_date();
        let yesterday = today.yesterday().unwrap();

        let grouped_created = entry(
            "Codex",
            "codex://",
            &session,
            "",
            &Days {
                today,
                yesterday,
                grouped: true,
                time_field: TimeField::Created,
            },
            false,
        );
        assert_eq!(grouped_created.day, created.format_local("%m-%d"));
        assert_eq!(grouped_created.time, created.format_local("%H:%M"));
        assert!(grouped_created.meta.contains(&format!(
            "{} → {}",
            created.format_local("%m-%d %H:%M"),
            updated.format_local("%m-%d %H:%M")
        )));

        let ungrouped_created = entry(
            "Codex",
            "codex://",
            &session,
            "",
            &Days {
                today,
                yesterday,
                grouped: false,
                time_field: TimeField::Created,
            },
            false,
        );
        assert!(ungrouped_created.day.is_empty());
        assert_eq!(ungrouped_created.time, created.format_local("%m-%d %H:%M"));
    }

    #[test]
    fn provider_cycling_and_filtering_respect_available_groups() {
        let now = Timestamp::now();
        let scan = Scan {
            groups: vec![
                ScannedProvider {
                    info: &SECOND_PROVIDER,
                    provider: Box::new(StubProvider),
                    sessions: vec![test_session("oc-1", now, now)],
                },
                ScannedProvider {
                    info: &TEST_PROVIDER,
                    provider: Box::new(StubProvider),
                    sessions: vec![test_session("cx-1", now, now)],
                },
            ],
            failed_providers: vec!["opencode".into()],
        };

        assert_eq!(
            next_provider(&scan, None),
            ProviderCycle::Only("opencode".into())
        );
        assert_eq!(
            next_provider(&scan, Some("opencode")),
            ProviderCycle::Only("codex".into())
        );
        assert_eq!(next_provider(&scan, Some("codex")), ProviderCycle::All);
        assert_eq!(next_provider(&scan, Some("missing")), ProviderCycle::All);

        let codex_only = Query {
            providers: Some(BTreeSet::from(["codex".into()])),
            ..Query::default()
        };
        let narrowed = results(&scan, &codex_only, false).unwrap();
        assert_eq!(narrowed.positions, vec![(1, 0)]);
        assert_eq!(narrowed.rows.len(), 1);
        assert_eq!(narrowed.rows[0].uri, "codex://cx-1");
        assert!(!narrowed.partial);

        let all = results(&scan, &Query::default(), false).unwrap();
        assert_eq!(all.rows.len(), 2);
        assert!(all.partial);

        let single = Scan {
            groups: vec![ScannedProvider {
                info: &TEST_PROVIDER,
                provider: Box::new(StubProvider),
                sessions: vec![test_session("cx-1", now, now)],
            }],
            failed_providers: vec!["opencode".into()],
        };
        assert!(!results(&single, &codex_only, false).unwrap().partial);
        assert_eq!(next_provider(&single, None), ProviderCycle::Unchanged);
    }

    #[test]
    fn day_windows_include_custom_initial_value_and_cycle() {
        let standard = day_windows(7);
        assert_eq!(standard, vec![7, 30, 90, 365]);
        assert_eq!(next_days(&standard, 7), 30);
        assert_eq!(next_days(&standard, 30), 90);
        assert_eq!(next_days(&standard, 90), 365);
        assert_eq!(next_days(&standard, 365), 7);

        let custom = day_windows(14);
        assert_eq!(custom, vec![7, 14, 30, 90, 365]);
        assert_eq!(next_days(&custom, 14), 30);
        assert_eq!(next_days(&custom, 7), 14);
    }

    #[test]
    fn compact_model_strips_provider_prefix_and_date_suffix() {
        assert_eq!(
            compact_model("anthropic/claude-sonnet-4-20250514"),
            "claude-sonnet-4"
        );
        assert_eq!(compact_model("openai/gpt-5-codex"), "gpt-5-codex");
        assert_eq!(compact_model("claude-opus-4-6"), "claude-opus-4-6");
        assert_eq!(compact_model("   "), "");
    }

    #[test]
    fn here_toggle_switches_cwd_filter_and_respects_fixed_custom_path() {
        let now = Timestamp::now();
        let cwd = project_path(".").unwrap();
        let other = cwd.join("other-repo");

        let mut in_cwd = test_session("in-cwd", now, now);
        in_cwd.directory = cwd.display().to_string();
        let mut elsewhere = test_session("elsewhere", now, now);
        elsewhere.directory = "/tmp/unrelated-project".into();
        let scan = Scan {
            groups: vec![ScannedProvider {
                info: &TEST_PROVIDER,
                provider: Box::new(StubProvider),
                sessions: vec![in_cwd, elsewhere],
            }],
            failed_providers: Vec::new(),
        };

        // Started without explicit path: toggleable on and off.
        let initial = Query::default();
        assert!(can_toggle_here(&initial, Some(&cwd)));
        let narrowed = toggle_here(&initial, Some(&cwd), true).unwrap();
        assert_eq!(narrowed.path.as_deref(), Some(cwd.as_path()));
        let filtered = results(&scan, &narrowed, false).unwrap();
        assert_eq!(
            filtered
                .rows
                .iter()
                .map(|row| row.uri.as_str())
                .collect::<Vec<_>>(),
            ["codex://in-cwd"]
        );

        let widened = toggle_here(&narrowed, Some(&cwd), true).unwrap();
        assert!(widened.path.is_none());
        assert_eq!(results(&scan, &widened, false).unwrap().rows.len(), 2);

        // Started with --here / path:. (matches cwd): also toggleable.
        let started_here = Query {
            path: Some(cwd.clone()),
            ..Query::default()
        };
        assert!(can_toggle_here(&started_here, Some(&cwd)));
        assert!(
            toggle_here(&started_here, Some(&cwd), true)
                .unwrap()
                .path
                .is_none()
        );

        // Started with a custom explicit path: fixed and not toggleable.
        let custom_path = Query {
            path: Some(other),
            ..Query::default()
        };
        assert!(!can_toggle_here(&custom_path, Some(&cwd)));
        assert!(toggle_here(&custom_path, Some(&cwd), false).is_none());
    }

    #[test]
    fn error_filter_toggle_preserves_other_has_flags() {
        let mut base = Query {
            roles: Some(BTreeSet::from(["assistant".into()])),
            ..Query::default()
        };
        base.has.insert(HasFlag::Subagent);
        let toggled_on = toggle_error_filter(&base);
        assert!(toggled_on.requires_error());
        assert!(toggled_on.requires_subagent());

        let toggled_off = toggle_error_filter(&toggled_on);
        assert!(!toggled_off.requires_error());
        assert!(toggled_off.requires_subagent());
    }

    #[test]
    fn export_current_uses_loaded_data_without_provider_reread() {
        let dir = std::env::temp_dir()
            .join(format!("agent-dump-browse-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let now = Timestamp::now();
        let session = test_session("cached-export-1", now, now);
        let data = session.payload(
            vec![
                agent_dump_core::session::Message::new(
                    "m1".into(),
                    "user",
                    0,
                    vec![agent_dump_core::session::Part::text(
                        "cached hello".into(),
                        0,
                    )],
                ),
                agent_dump_core::session::Message::new(
                    "m2".into(),
                    "assistant",
                    0,
                    vec![agent_dump_core::session::Part::text(
                        "cached reply".into(),
                        0,
                    )],
                ),
            ],
            agent_dump_core::session::Stats::default(),
        );
        let group = ScannedProvider {
            info: &TEST_PROVIDER,
            provider: Box::new(StubProvider),
            sessions: vec![session.clone()],
        };
        let operation = super::super::interactive::Operation {
            query: None,
            scope: WindowScope::Days(7),
            formats: vec![OutputFormat::Html, OutputFormat::Markdown],
            output: Some(dir.clone()),
            metadata: false,
            export: export::ExportOptions::default(),
            open: false,
        };

        let status = export_current(
            &group, &session, &data, false, None, 0, &operation, false,
        );
        assert!(status.contains("Exported session [html]"), "{status}");
        assert!(status.contains("Exported session [markdown]"), "{status}");
        let html =
            std::fs::read_to_string(dir.join("codex/cached-export-1.html"))
                .unwrap();
        assert!(html.contains("cached reply"));
        let md = std::fs::read_to_string(dir.join("codex/cached-export-1.md"))
            .unwrap();
        assert!(md.contains("cached reply"));

        let rev = context::revision(&data).unwrap();
        let locator = format!("{rev}:2");
        let excerpt_status = export_current(
            &group,
            &session,
            &data,
            true,
            Some(&locator),
            0,
            &operation,
            false,
        );
        assert!(
            excerpt_status.contains("cached-export-1.messages-2-2.html"),
            "{excerpt_status}"
        );
        let excerpt_html = std::fs::read_to_string(
            dir.join("codex/cached-export-1.messages-2-2.html"),
        )
        .unwrap();
        assert!(excerpt_html.contains("Excerpt 2-2 of 2 (partial)"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn entry_cache_reuses_entries_across_filter_toggles() {
        let now = Timestamp::now();
        let mut s1 = test_session("s1", now, now);
        s1.directory = "/work/a".into();
        let mut s2 = test_session("s2", now, now);
        s2.directory = "/work/b".into();
        let scan = Scan {
            groups: vec![
                ScannedProvider {
                    info: &TEST_PROVIDER,
                    provider: Box::new(StubProvider),
                    sessions: vec![s1],
                },
                ScannedProvider {
                    info: &SECOND_PROVIDER,
                    provider: Box::new(StubProvider),
                    sessions: vec![s2],
                },
            ],
            failed_providers: Vec::new(),
        };
        let today = now.local_date();
        let yesterday = Timestamp::days_ago(1).unwrap().local_date();
        let mut cache = EntryCache::new(
            &scan,
            true,
            TimeField::Updated,
            false,
            today,
            yesterday,
        );
        let all = results_with_cache(
            &scan,
            &Query::default(),
            Some(&mut cache),
            false,
        )
        .unwrap();
        let filtered = results_with_cache(
            &scan,
            &Query {
                providers: Some(BTreeSet::from(["codex".into()])),
                ..Query::default()
            },
            Some(&mut cache),
            false,
        )
        .unwrap();
        assert_eq!(filtered.rows.len(), 1);
        let original =
            all.rows.iter().find(|row| row.uri == "codex://s1").unwrap();
        assert!(Arc::ptr_eq(original, &filtered.rows[0]));
    }
}
