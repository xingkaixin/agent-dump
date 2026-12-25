use crate::collect::bundle;
use crate::collect::log::Logger;
use crate::collect::model::{Action, Entry, Group, Mode, Operation};
use crate::collect::sessions::ExtractMode;
use agent_dump_core::config::{
    AiConfig, CollectConfig, Config, collect_ai_error, validate_ai,
};
use agent_dump_core::output::i18n::{t, terminal};
use agent_dump_core::query::scanner::Scan;
use jiff::civil::Date;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::io::Write;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use crate::collect::progress::progress;
use agent_dump_core::output::render;
use agent_dump_core::providers::registry;
use agent_dump_core::query::{TimeField, filter, project_path, scanner};
use agent_dump_core::storage::private_files;
use agent_dump_core::storage::source_io::path_text;

type Positions = Vec<(usize, usize)>;

fn report(
    message: &str,
    emit: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<()> {
    if emit {
        writeln!(warnings, "{message}")?;
    } else {
        writeln!(out, "{message}")?;
    }
    Ok(())
}

pub fn save_path(
    save: Option<&str>,
    since: Date,
    until: Date,
) -> crate::Result<PathBuf> {
    let filename = format!(
        "agent-dump-collect-{}-{}.md",
        since.strftime("%Y%m%d"),
        until.strftime("%Y%m%d")
    );
    let Some(save) = save else {
        return Ok(std::env::current_dir()?.join(filename));
    };
    let path = PathBuf::from(save);
    if path.exists() {
        return Ok(if path.is_dir() {
            path.join(filename)
        } else {
            path
        });
    }
    Ok(
        if path
            .extension()
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case("md"))
        {
            path
        } else {
            path.join(filename)
        },
    )
}

fn guard_output(path: &Path) -> crate::Result<()> {
    if registry::inside_source(path)? {
        return Err(
            "Collect output must be outside the Provider source directory"
                .into(),
        );
    }
    Ok(())
}

fn prepare_prompt_output(
    output: &Path,
    since: Date,
    until: Date,
) -> crate::Result<PathBuf> {
    if output.as_os_str().is_empty() {
        return Err("Collect prompt output path must not be empty".into());
    }
    if output.is_symlink() {
        return Err("Collect prompt output must not be a symlink".into());
    }
    let raw = output.to_string_lossy();
    let trailing_sep =
        raw.ends_with('/') || raw.ends_with(std::path::MAIN_SEPARATOR);
    let target = if output.is_dir() || trailing_sep {
        output.join(format!(
            "agent-dump-collect-prompt-{}-{}.txt",
            since.strftime("%Y%m%d"),
            until.strftime("%Y%m%d")
        ))
    } else {
        output.to_path_buf()
    };
    let abs = std::path::absolute(target)?;
    guard_prompt_output(output, &abs)?;
    Ok(abs)
}

fn guard_prompt_output(output: &Path, abs: &Path) -> crate::Result<()> {
    if output.is_symlink() || abs.is_symlink() {
        return Err("Collect prompt output must not be a symlink".into());
    }
    guard_output(abs)
}

fn fail_prompt_write(
    error: &crate::Error,
    emit: bool,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    report(
        &terminal("COLLECT_WRITE_FAILED", zh, &[("error", error.to_string())]),
        emit,
        out,
        warnings,
    )?;
    Ok(false)
}

pub fn verify(
    path: &Path,
    json: bool,
    zh: bool,
    out: &mut impl Write,
) -> crate::Result<bool> {
    let report = crate::collect::verify::verify(path);
    if json {
        serde_json::to_writer(
            &mut *out,
            &json!({
                "schema_version": 1,
                "kind": "collect_manifest",
                "status": if report.valid { "ok" } else { "error" },
                "data": report
            }),
        )?;
        writeln!(out)?;
        return Ok(report.valid);
    }
    if report.valid {
        writeln!(
            out,
            "{}",
            terminal(
                "COLLECT_MANIFEST_VALID",
                zh,
                &[
                    ("path", report.path),
                    ("count", report.session_count.to_string()),
                ]
            )
        )?;
    } else {
        writeln!(
            out,
            "{}",
            terminal(
                "COLLECT_MANIFEST_INVALID",
                zh,
                &[
                    ("path", report.path),
                    ("count", report.errors.len().to_string()),
                ]
            )
        )?;
        for error in &report.errors {
            writeln!(out, "- {}", render::safe_line(error))?;
        }
    }
    Ok(report.valid)
}

pub fn run(
    operation: &Operation,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    let emit_prompt = matches!(operation.action, Action::EmitPrompt);
    let emit_bundle = matches!(operation.action, Action::EmitBundle);
    let emit = emit_prompt || emit_bundle;
    let (since, until) = match crate::date_input::collect_range(
        operation.since.as_deref(),
        operation.until.as_deref(),
        operation.days,
        zh,
    ) {
        Ok(dates) => dates,
        Err(error) => {
            report(&error.to_string(), emit, out, warnings)?;
            return Ok(false);
        }
    };
    let Some((config, ai)) = load_config(operation, zh, out, warnings)? else {
        return Ok(false);
    };
    let collect = config.collect();
    let prompt_target = match operation.output.as_deref() {
        Some(output) if emit_prompt => {
            match prepare_prompt_output(output, since, until) {
                Ok(abs) => Some((output, abs)),
                Err(error) => {
                    return fail_prompt_write(&error, emit, zh, out, warnings);
                }
            }
        }
        _ => None,
    };
    let bundle_target = match operation.output.as_deref() {
        Some(output) if emit_bundle => match bundle::prepare_output_dir(output)
        {
            Ok(abs) => Some((output, abs)),
            Err(error) => {
                return fail_prompt_write(&error, emit, zh, out, warnings);
            }
        },
        _ => None,
    };
    progress(
        "COLLECT_PROGRESS_START",
        &[("since", since.to_string()), ("until", until.to_string())],
        zh,
        warnings,
    )?;
    let Some(scan) =
        discover(operation, since, until, &collect, zh, out, warnings)?
    else {
        return Ok(false);
    };
    let (mut positions, mut omissions) =
        select(operation, &scan, zh, warnings)?;
    let query_failures = omissions.len();
    let output_path = save_path(operation.save.as_deref(), since, until)?;
    let logger = if ai.is_some() {
        let logging = config.logging()?;
        if logging.enabled {
            guard_output(&logging.path)?;
        }
        Some(Logger::new(logging, zh))
    } else {
        None
    };
    let extract_mode = match operation.action {
        Action::EmitPrompt => ExtractMode::Presence,
        Action::EmitBundle => ExtractMode::Bundle,
        Action::DryRun | Action::Execute => ExtractMode::Chunks,
    };
    let (mut entries, read_failed) =
        match crate::collect::sessions::read_entries(
            &scan,
            &positions,
            &(since..=until),
            extract_mode,
            zh,
            warnings,
            logger.as_ref(),
        ) {
            Ok(result) => result,
            Err(error) => {
                if let Some(logger) = &logger {
                    logger.log(
                        "collect_run_fail",
                        json!({"phase":"read", "error":error.to_string()}),
                    );
                }
                report(
                    &terminal(
                        "COLLECT_READ_FAILED",
                        zh,
                        &[("error", error.to_string())],
                    ),
                    emit,
                    out,
                    warnings,
                )?;
                return Ok(false);
            }
        };
    if entries.is_empty() {
        report(
            &t(
                "COLLECT_NO_SESSIONS",
                zh,
                &[("since", since.to_string()), ("until", until.to_string())],
            ),
            emit,
            out,
            warnings,
        )?;
        let ok = read_failed.is_empty()
            && query_failures == 0
            && scan.failed_providers.is_empty();
        if emit_bundle && operation.json && ok {
            let report_path =
                path_text(&project_path(&path_text(&output_path))?);
            serde_json::to_writer(
                &mut *out,
                &json!({
                    "schema_version": 1,
                    "kind": "collect_bundle",
                    "status": "ok",
                    "data": {
                        "bundle_dir": serde_json::Value::Null,
                        "manifest_path": serde_json::Value::Null,
                        "instructions_path": serde_json::Value::Null,
                        "report_path": report_path,
                        "mode": operation.mode.name(),
                        "since": since.to_string(),
                        "until": until.to_string(),
                        "session_count": 0,
                        "unit_count": 0,
                        "discovery_failed_count": 0,
                        "query_read_failed_count": 0,
                        "date_read_failed_count": 0
                    }
                }),
            )?;
            writeln!(out)?;
        }
        return Ok(ok);
    }
    retain_eligible(operation, &scan, &mut positions, &mut entries);
    if emit_prompt {
        let prompt = crate::collect::handoff::handoff(
            operation,
            &scan,
            &positions,
            since,
            until,
            &output_path,
            &crate::collect::handoff::Gaps {
                query_failures,
                read_failed: &read_failed,
            },
        )?;
        if let Some((raw_output, abs)) = prompt_target {
            if let Err(error) =
                guard_prompt_output(raw_output, &abs).and_then(|()| {
                    private_files::write_text(&abs, &format!("{prompt}\n"))
                })
            {
                return fail_prompt_write(&error, emit, zh, out, warnings);
            }
            writeln!(
                out,
                "{}",
                terminal(
                    "COLLECT_PROMPT_SAVED",
                    zh,
                    &[
                        ("path", path_text(&abs)),
                        ("count", positions.len().to_string()),
                    ],
                )
            )?;
        } else {
            writeln!(out, "{prompt}")?;
        }
        return Ok(true);
    }
    if emit_bundle {
        let (raw_dir, abs_dir) = bundle_target
            .expect("bundle target is required and validated before collect");
        let summary = match bundle::write_bundle(
            operation,
            &scan,
            &entries,
            since,
            until,
            &bundle::Target {
                raw_dir,
                abs_dir: &abs_dir,
                report_path: &output_path,
            },
            &crate::collect::handoff::Gaps {
                query_failures,
                read_failed: &read_failed,
            },
        ) {
            Ok(summary) => summary,
            Err(error) => {
                return fail_prompt_write(&error, emit, zh, out, warnings);
            }
        };
        if operation.json {
            serde_json::to_writer(
                &mut *out,
                &json!({
                    "schema_version": 1,
                    "kind": "collect_bundle",
                    "status": summary.status,
                    "data": {
                        "bundle_dir": path_text(&summary.bundle_dir),
                        "manifest_path": path_text(&summary.manifest_path),
                        "instructions_path": path_text(&summary.instructions_path),
                        "report_path": summary.report_path,
                        "mode": operation.mode.name(),
                        "since": since.to_string(),
                        "until": until.to_string(),
                        "session_count": summary.session_count,
                        "unit_count": summary.unit_count,
                        "discovery_failed_count": summary.discovery_failed_count,
                        "query_read_failed_count": summary.query_read_failed_count,
                        "date_read_failed_count": summary.date_read_failed_count
                    }
                }),
            )?;
            writeln!(out)?;
        } else {
            writeln!(
                out,
                "{}",
                terminal(
                    "COLLECT_BUNDLE_SAVED",
                    zh,
                    &[
                        ("path", path_text(&summary.bundle_dir)),
                        ("sessions", summary.session_count.to_string()),
                        ("units", summary.unit_count.to_string()),
                    ],
                )
            )?;
        }
        return Ok(true);
    }
    let session_count = entries
        .iter()
        .map(crate::collect::model::Entry::uri)
        .collect::<HashSet<_>>()
        .len();
    if let Some(logger) = &logger {
        logger.log(
            "collect_run_start",
            json!({
                "since": since.to_string(),
                "until": until.to_string(),
                "summary_concurrency": collect.concurrency,
                "agent_count": scan.groups.len(),
                "session_count": session_count,
                "session_day_count": entries.len()
            }),
        );
    }
    let (chunk_count, breakdown) =
        plan(&entries, session_count, collect.concurrency, zh, warnings)?;
    if matches!(operation.action, Action::DryRun) {
        for line in dry_run(
            &(since..=until),
            &breakdown,
            session_count,
            chunk_count,
            collect.concurrency,
            &output_path,
            zh,
        ) {
            writeln!(out, "{line}")?;
        }
        return Ok(true);
    }
    let logger = logger.as_ref().unwrap();
    let client = crate::collect::llm::Client::new(
        ai.as_ref().unwrap(),
        collect.timeout,
        collect.concurrency,
    );
    let (groups, depth, summary_failures) = match crate::collect::reduction::run(
        &entries,
        &client,
        &collect,
        operation.mode,
        logger,
        zh,
        warnings,
    ) {
        Ok(result) => result,
        Err(error) => {
            return fail(
                logger,
                "summarize",
                "COLLECT_API_FAILED",
                &error,
                zh,
                out,
            );
        }
    };
    let markdown = match final_summary(
        &(since..=until),
        &groups,
        depth,
        operation.mode,
        &client,
        &collect,
        zh,
    ) {
        Ok(markdown) => markdown,
        Err(error) => {
            return fail(
                logger,
                "render",
                "COLLECT_API_FAILED",
                &error,
                zh,
                out,
            );
        }
    };
    progress(
        "COLLECT_PROGRESS_RENDER_FINAL",
        &[("current", "2".into()), ("total", "2".into())],
        zh,
        warnings,
    )?;
    let failed = read_failed.len() + query_failures;
    let summary_failed = summary_failures.len();
    let included = groups
        .iter()
        .flat_map(|group| &group.session_uris)
        .collect::<HashSet<_>>()
        .len();
    omissions.extend(read_failed);
    omissions.extend(summary_failures);
    let markdown = annotate(
        markdown,
        failed,
        summary_failed,
        included,
        scan.failed_providers.len(),
        omissions,
        zh,
    )?;
    save(
        &markdown,
        &output_path,
        logger,
        json!({
            "output_path": path_text(&output_path),
            "session_count": included,
            "read_failed_count": failed,
            "discovery_failed_count": scan.failed_providers.len(),
            "summary_failed_count": summary_failed
        }),
        zh,
        out,
        warnings,
    )
}

fn load_config(
    operation: &Operation,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<Option<(Config, Option<AiConfig>)>> {
    let emit =
        matches!(operation.action, Action::EmitPrompt | Action::EmitBundle);
    let config = match Config::load().and_then(|config| {
        config.validate_collect()?;
        Ok(config)
    }) {
        Ok(config) => config,
        Err(error) => {
            report(
                &terminal(
                    "COLLECT_CONFIG_UNSAFE",
                    zh,
                    &[("field", error.to_string())],
                ),
                emit,
                out,
                warnings,
            )?;
            return Ok(None);
        }
    };
    if !matches!(operation.action, Action::Execute) {
        return Ok(Some((config, None)));
    }
    let ai = config.ai();
    let errors = validate_ai(ai.as_ref(), config.exists);
    if !errors.is_empty() {
        writeln!(out, "{}", collect_ai_error(&errors, zh))?;
        return Ok(None);
    }
    Ok(Some((config, ai)))
}

fn discover(
    operation: &Operation,
    since: Date,
    until: Date,
    collect: &CollectConfig,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<Option<Scan>> {
    let days = scanner::WindowScope::discovery_days(since).max(2);
    let mut scan = scanner::discover(
        operation.query.as_ref(),
        scanner::WindowScope::Days(days),
        TimeField::Updated,
        zh,
        warnings,
    )?;
    if scan.groups.is_empty()
        && operation
            .query
            .as_ref()
            .is_none_or(|q| q.providers.is_none())
    {
        let emit =
            matches!(operation.action, Action::EmitPrompt | Action::EmitBundle);
        report(&t("NO_AGENTS_FOUND", zh, &[]), emit, out, warnings)?;
        return Ok(None);
    }
    for group in &mut scan.groups {
        group.sessions.retain(|session| {
            crate::collect::sessions::within_upper_bound(
                session.created_at,
                session.updated_at,
                until,
            )
        });
        let denied: Vec<_> = collect
            .denies
            .get(group.info.name)
            .into_iter()
            .flatten()
            .map(|path| project_path(path))
            .collect::<crate::Result<_>>()?;
        if denied.is_empty() {
            continue;
        }
        group.sessions.retain(|session| {
            let path = (!session.directory.trim().is_empty())
                .then(|| project_path(&session.directory))
                .transpose()
                .ok()
                .flatten();
            !path.is_some_and(|path| {
                denied.iter().any(|root| path.starts_with(root))
            })
        });
    }
    Ok(Some(scan))
}

fn select(
    operation: &Operation,
    scan: &Scan,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<(Positions, Vec<String>)> {
    let selected = operation
        .query
        .as_ref()
        .map(|q| {
            let mut unbounded = q.clone();
            // Keep limit ordering, but truncate after text-date eligibility.
            unbounded.limit = q.limit.map(|_| usize::MAX);
            filter::select(&scan.groups, &unbounded, zh, warnings)
        })
        .transpose()?;
    let omissions = selected
        .as_ref()
        .into_iter()
        .flat_map(|selection| &selection.failures)
        .map(|(provider, id)| {
            let group = scan
                .groups
                .iter()
                .find(|group| group.info.name == provider)
                .unwrap();
            format!("{}://{id}", group.info.scheme)
        })
        .collect();
    let positions = selected.map_or_else(
        || {
            scan.groups
                .iter()
                .enumerate()
                .flat_map(|(g, group)| {
                    (0..group.sessions.len()).map(move |s| (g, s))
                })
                .collect()
        },
        |s| s.matches.iter().map(|m| (m.group, m.session)).collect(),
    );
    Ok((positions, omissions))
}

fn retain_eligible(
    operation: &Operation,
    scan: &Scan,
    positions: &mut Vec<(usize, usize)>,
    entries: &mut Vec<Entry>,
) {
    let eligible: HashSet<_> = entries.iter().map(Entry::uri).collect();
    let uri_at = |&(g, s): &(usize, usize)| {
        let group = &scan.groups[g];
        format!("{}://{}", group.info.scheme, group.sessions[s].id)
    };
    positions.retain(|position| eligible.contains(&uri_at(position)));
    if let Some(limit) = operation.query.as_ref().and_then(|query| query.limit)
    {
        positions.truncate(limit);
        let selected: HashSet<_> = positions.iter().map(uri_at).collect();
        entries.retain(|entry| selected.contains(&entry.uri()));
    }
}

fn plan(
    entries: &[Entry],
    session_count: usize,
    concurrency: usize,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<(usize, serde_json::Map<String, serde_json::Value>)> {
    let mut count = 0;
    progress(
        "COLLECT_PROGRESS_PLAN_CHUNKS",
        &[
            ("current", "0".into()),
            ("total", entries.len().to_string()),
        ],
        zh,
        warnings,
    )?;
    let mut breakdown: serde_json::Map<String, serde_json::Value> =
        serde_json::Map::default();
    let mut counted = HashSet::new();
    for (i, entry) in entries.iter().enumerate() {
        count += entry.chunks.len();
        let total = breakdown
            .entry(entry.provider.display_name)
            .or_insert(0.into());
        if counted.insert(entry.uri()) {
            *total = (total.as_u64().unwrap() + 1).into();
        }
        let values = [
            ("current", (i + 1).to_string()),
            ("session_count", counted.len().to_string()),
            ("total", entries.len().to_string()),
            ("chunk_count", count.to_string()),
        ];
        progress(
            if i + 1 == entries.len() {
                "COLLECT_PROGRESS_PLAN_CHUNKS_DONE"
            } else {
                "COLLECT_PROGRESS_PLAN_CHUNKS"
            },
            &values,
            zh,
            warnings,
        )?;
    }
    let values = [
        ("session_count", session_count.to_string()),
        ("chunk_count", count.to_string()),
        ("concurrency", concurrency.to_string()),
    ];
    let breakdown_text = breakdown
        .iter()
        .map(|(name, count)| format!("{name} {count}"))
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(
        warnings,
        "{}",
        render::safe_line(&format!(
            "{}\n{}",
            t("COLLECT_PROGRESS_OVERVIEW", zh, &values),
            t(
                "COLLECT_PROGRESS_AGENT_BREAKDOWN",
                zh,
                &[("breakdown", breakdown_text)]
            )
        ))
    )?;
    Ok((count, breakdown))
}

fn final_summary(
    period: &RangeInclusive<Date>,
    groups: &[Group],
    depth: usize,
    mode: Mode,
    client: &crate::collect::llm::Client<'_>,
    config: &CollectConfig,
    zh: bool,
) -> crate::Result<String> {
    let prompts = crate::collect::prompts::final_prompts(
        *period.start(),
        *period.end(),
        groups,
        depth,
        mode,
        zh,
    )?;
    let mut parts = vec![String::new(); prompts.len()];
    crate::collect::pool::run(
        config.concurrency,
        (0..prompts.len()).collect(),
        |index| {
            let part =
                crate::collect::llm::summary(client, &prompts[index], zh);
            (index, part)
        },
        |(index, part), _| {
            parts[index] = part?;
            Ok(())
        },
    )?;
    Ok(parts.join("\n\n"))
}

fn annotate(
    mut markdown: String,
    failed: usize,
    summary_failed: usize,
    included: usize,
    discovery_failed: usize,
    mut omissions: Vec<String>,
    zh: bool,
) -> crate::Result<String> {
    if failed + summary_failed > 0 {
        markdown = format!(
            "> {}\n\n{markdown}",
            t(
                "COLLECT_INCOMPLETE_REPORT",
                zh,
                &[
                    ("read_failed", failed.to_string()),
                    ("summary_failed", summary_failed.to_string()),
                    ("included", included.to_string())
                ]
            )
        );
    }
    if discovery_failed > 0 {
        markdown = format!(
            "> {}\n\n{markdown}",
            t(
                "COLLECT_DISCOVERY_INCOMPLETE_REPORT",
                zh,
                &[("count", discovery_failed.to_string())]
            )
        );
    }
    if !omissions.is_empty() {
        omissions.sort();
        omissions.dedup();
        writeln!(markdown, "\n\n> {}", t("COLLECT_OMITTED_SESSIONS", zh, &[]))?;
        for uri in omissions {
            writeln!(markdown, "> - {}", render::safe_line(&uri))?;
        }
    }
    Ok(markdown)
}

fn dry_run(
    period: &RangeInclusive<Date>,
    breakdown: &serde_json::Map<String, serde_json::Value>,
    session_count: usize,
    chunk_count: usize,
    concurrency: usize,
    output_path: &Path,
    zh: bool,
) -> Vec<String> {
    let sorted: BTreeMap<_, _> = breakdown.iter().collect();
    let breakdown = sorted
        .iter()
        .map(|(name, count)| format!("{name} {count}"))
        .collect::<Vec<_>>()
        .join(", ");
    [
        ("COLLECT_DRY_RUN_HEADER", vec![]),
        (
            "COLLECT_DRY_RUN_DATE_RANGE",
            vec![
                ("since", period.start().to_string()),
                ("until", period.end().to_string()),
            ],
        ),
        (
            "COLLECT_DRY_RUN_PROVIDER_BREAKDOWN",
            vec![("breakdown", breakdown)],
        ),
        (
            "COLLECT_DRY_RUN_SESSION_COUNT",
            vec![("count", session_count.to_string())],
        ),
        (
            "COLLECT_DRY_RUN_CHUNK_COUNT",
            vec![("count", chunk_count.to_string())],
        ),
        (
            "COLLECT_DRY_RUN_CONCURRENCY",
            vec![("concurrency", concurrency.to_string())],
        ),
        (
            "COLLECT_DRY_RUN_SAVE_PATH",
            vec![("path", path_text(output_path))],
        ),
    ]
    .into_iter()
    .map(|(key, values)| terminal(key, zh, &values))
    .collect()
}

fn save(
    markdown: &str,
    output_path: &Path,
    logger: &Logger,
    finish: serde_json::Value,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    progress(
        "COLLECT_PROGRESS_WRITE_OUTPUT",
        &[("current", "0".into()), ("total", "1".into())],
        zh,
        warnings,
    )?;
    let write = guard_output(output_path)
        .and_then(|()| private_files::write_text(output_path, markdown));
    if let Err(error) = write {
        return fail(logger, "write", "COLLECT_WRITE_FAILED", &error, zh, out);
    }
    progress(
        "COLLECT_PROGRESS_WRITE_OUTPUT",
        &[("current", "1".into()), ("total", "1".into())],
        zh,
        warnings,
    )?;
    logger.log("collect_run_finish", finish);
    writeln!(out, "{}", render::safe_body(markdown))?;
    writeln!(
        out,
        "{}",
        terminal(
            "COLLECT_OUTPUT_SAVED",
            zh,
            &[("path", path_text(output_path))]
        )
    )?;
    Ok(true)
}

fn fail(
    logger: &Logger,
    phase: &str,
    key: &str,
    error: &crate::Error,
    zh: bool,
    out: &mut impl Write,
) -> crate::Result<bool> {
    logger.log(
        "collect_run_fail",
        json!({"phase":phase, "error":error.to_string()}),
    );
    writeln!(
        out,
        "{}",
        terminal(key, zh, &[("error", error.to_string())])
    )?;
    Ok(false)
}
