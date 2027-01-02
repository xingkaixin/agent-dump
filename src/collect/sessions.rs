use crate::collect::model::{BundleMessage, Entry, Event};
use crate::collect::progress::progress;
use agent_dump_core::output::diagnostics;
use agent_dump_core::output::i18n::{t, terminal};
use agent_dump_core::parallel;
use agent_dump_core::providers::error as provider_error;
use agent_dump_core::query::scanner::Scan;
use agent_dump_core::session::timestamp::Timestamp;
use jiff::civil::Date;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExtractMode {
    Presence,
    Chunks,
    Bundle,
}

enum Extracted {
    Chunks(BTreeMap<Date, Vec<Vec<Event>>>),
    Bundle(BTreeMap<Date, Vec<BundleMessage>>),
}

pub fn within_upper_bound(
    created_at: Timestamp,
    updated_at: Timestamp,
    until: Date,
) -> bool {
    // Keep a 1-day margin beyond `until` to guard against timezone/DST shifts.
    let cutoff = until.tomorrow().unwrap_or(until);
    created_at.min(updated_at).local_date() <= cutoff
}

pub fn read_entries(
    scan: &Scan,
    positions: &[(usize, usize)],
    range: &std::ops::RangeInclusive<Date>,
    extract_mode: ExtractMode,
    zh: bool,
    warnings: &mut impl Write,
    logger: Option<&crate::collect::log::Logger>,
) -> crate::Result<(Vec<Entry>, Vec<String>)> {
    let until = *range.end();
    let mut candidates: Vec<(usize, usize)> = positions
        .iter()
        .copied()
        .filter(|&(g, s)| {
            let session = &scan.groups[g].sessions[s];
            within_upper_bound(session.created_at, session.updated_at, until)
        })
        .collect();
    // Schedule largest source files first so huge sessions overlap with small ones.
    if candidates.len() > 1 {
        let mut sizes: HashMap<&Path, u64> = HashMap::new();
        let mut keyed: Vec<(u64, usize, (usize, usize))> = candidates
            .into_iter()
            .enumerate()
            .map(|(order, pos)| {
                let path =
                    scan.groups[pos.0].sessions[pos.1].source_path.as_path();
                let size = *sizes.entry(path).or_insert_with(|| {
                    std::fs::metadata(path).map_or(0, |m| m.len())
                });
                (size, order, pos)
            })
            .collect();
        keyed
            .sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        candidates = keyed.into_iter().map(|(_, _, pos)| pos).collect();
    }

    progress(
        "COLLECT_PROGRESS_SCAN_SESSIONS",
        &[
            ("current", "0".into()),
            ("total", candidates.len().to_string()),
        ],
        zh,
        warnings,
    )?;
    let mut entries = Vec::new();
    let mut failed = Vec::new();
    let mut last_error = None;
    let mut completed = 0;
    let step = (candidates.len() / 10).max(50);
    parallel::unordered(
        &candidates,
        |&(g, s)| {
            let group = &scan.groups[g];
            let session = &group.sessions[s];
            let mut diagnostics = Vec::new();
            let result = group
                .provider
                .read(session, zh, &mut |d| {
                    diagnostics.push(d);
                    Ok(())
                })
                .map(|data| match extract_mode {
                    ExtractMode::Presence => Extracted::Chunks(
                        crate::collect::events::extract(&data, range, false),
                    ),
                    ExtractMode::Chunks => Extracted::Chunks(
                        crate::collect::events::extract(&data, range, true),
                    ),
                    ExtractMode::Bundle => Extracted::Bundle(
                        crate::collect::events::extract_bundle(&data, range),
                    ),
                });
            (group, session, result, diagnostics)
        },
        |(group, session, result, diagnostics)| {
            let had_diagnostics = !diagnostics.is_empty();
            for diagnostic in diagnostics {
                writeln!(
                    warnings,
                    "{}",
                    diagnostics::record_warning(&diagnostic, zh)
                )?;
            }
            match result {
                Ok(Extracted::Chunks(dates)) => {
                    for (date, chunks) in dates {
                        entries.push(Entry {
                            date,
                            session: session.clone(),
                            provider: group.info,
                            chunks,
                            messages: Vec::new(),
                        });
                    }
                }
                Ok(Extracted::Bundle(dates)) => {
                    if had_diagnostics {
                        failed.push(format!(
                            "{}://{}",
                            group.info.scheme, session.id
                        ));
                    }
                    for (date, messages) in dates {
                        entries.push(Entry {
                            date,
                            session: session.clone(),
                            provider: group.info,
                            chunks: Vec::new(),
                            messages,
                        });
                    }
                }
                Err(error) => {
                    let uri = format!("{}://{}", group.info.scheme, session.id);
                    failed.push(uri.clone());
                    writeln!(
                        warnings,
                        "{}",
                        terminal(
                            "WARN_SESSION_READ_SKIPPED",
                            zh,
                            &[
                                ("uri", uri.clone()),
                                (
                                    "error",
                                    provider_error::message(error.as_ref(), zh)
                                )
                            ]
                        )
                    )?;
                    if let Some(logger) = logger {
                        let error_type = provider_error::kind(error.as_ref())
                            .unwrap_or("RuntimeError");
                        let message =
                            provider_error::message(error.as_ref(), zh);
                        logger.log(
                            "session_read_failed",
                            json!({
                                "agent": group.info.name,
                                "session_uri": uri,
                                "error_type": error_type,
                                "error": message
                            }),
                        );
                    }
                    last_error = Some(error);
                }
            }
            completed += 1;
            if completed == candidates.len() || completed.is_multiple_of(step) {
                progress(
                    "COLLECT_PROGRESS_SCAN_SESSIONS",
                    &[
                        ("current", completed.to_string()),
                        ("total", candidates.len().to_string()),
                    ],
                    zh,
                    warnings,
                )?;
            }
            Ok(())
        },
    )?;
    if entries.is_empty()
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
                "WARN_SESSION_READ_FAILURES",
                zh,
                &[("count", failed.len().to_string())]
            )
        )?;
    }
    entries.sort_by(|left, right| {
        (
            left.date,
            left.session.created_at,
            left.provider.name,
            left.session.id.as_str(),
        )
            .cmp(&(
                right.date,
                right.session.created_at,
                right.provider.name,
                right.session.id.as_str(),
            ))
    });
    Ok((entries, failed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(iso: &str) -> Timestamp {
        iso.parse().unwrap()
    }

    #[test]
    fn within_upper_bound_keeps_one_day_margin_and_prunes_later_sessions() {
        let on_until = ts("2026-09-07T12:00:00Z");
        let until = on_until.local_date();
        let one_day_after = ts("2026-09-08T12:00:00Z");
        let two_days_after = ts("2026-09-10T12:00:00Z");
        let long_before = ts("2026-01-01T00:00:00Z");

        assert!(within_upper_bound(long_before, two_days_after, until));
        assert!(within_upper_bound(on_until, two_days_after, until));
        assert!(within_upper_bound(one_day_after, two_days_after, until));
        assert!(!within_upper_bound(two_days_after, two_days_after, until));
        // Inverted metadata (updated_at < created_at) still falls back safely.
        assert!(within_upper_bound(two_days_after, on_until, until));
    }
}
