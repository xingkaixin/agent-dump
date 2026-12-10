use crate::collect::model::{BundleMessage, Entry, Event};
use crate::collect::progress::progress;
use agent_dump_core::output::diagnostics;
use agent_dump_core::output::i18n::{t, terminal};
use agent_dump_core::parallel;
use agent_dump_core::providers::error as provider_error;
use agent_dump_core::query::scanner::Scan;
use jiff::civil::Date;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write;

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

pub fn read_entries(
    scan: &Scan,
    positions: &[(usize, usize)],
    range: &std::ops::RangeInclusive<Date>,
    extract_mode: ExtractMode,
    zh: bool,
    warnings: &mut impl Write,
    logger: Option<&crate::collect::log::Logger>,
) -> crate::Result<(Vec<Entry>, Vec<String>)> {
    progress(
        "COLLECT_PROGRESS_SCAN_SESSIONS",
        &[
            ("current", "0".into()),
            ("total", positions.len().to_string()),
        ],
        zh,
        warnings,
    )?;
    let mut entries = Vec::new();
    let mut failed = Vec::new();
    let mut last_error = None;
    let mut completed = 0;
    let step = (positions.len() / 10).max(50);
    parallel::ordered(
        positions,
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
            if completed == positions.len() || completed.is_multiple_of(step) {
                progress(
                    "COLLECT_PROGRESS_SCAN_SESSIONS",
                    &[
                        ("current", completed.to_string()),
                        ("total", positions.len().to_string()),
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
    entries.sort_by_key(|entry| entry.date);
    Ok((entries, failed))
}
