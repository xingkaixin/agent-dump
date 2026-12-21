use crate::Result;
use crate::cli_args::Args;
use crate::collect::model as collect_model;
use crate::workflows::collect as collect_workflow;
use crate::workflows::config as config_command;
use crate::workflows::list as list_workflow;
use crate::workflows::maintenance;
use crate::workflows::mcp as mcp_workflow;
use crate::workflows::uri as uri_workflow;
use agent_dump_core::output::diagnostics;
use agent_dump_core::output::formats as output_formats;
use agent_dump_core::output::i18n;
use agent_dump_core::output::render;
use agent_dump_core::query;
use agent_dump_core::query::scanner::WindowScope;
use agent_dump_core::query::text as query_text;
use std::io::{self, Write};

pub fn shell_command_for(argv: &[String], windows: bool) -> String {
    if windows {
        return "& ".to_owned()
            + &argv
                .iter()
                .map(|s| format!("'{}'", s.replace('\'', "''")))
                .collect::<Vec<_>>()
                .join(" ");
    }
    argv.iter()
        .map(|s| {
            if !s.is_empty()
                && s.chars().all(|c| {
                    c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c)
                })
            {
                s.clone()
            } else {
                format!("'{}'", s.replace('\'', "'\"'\"'"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn shell_command(argv: &[String]) -> String {
    shell_command_for(argv, cfg!(windows))
}
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Mcp,
    Providers,
    Config,
    Collect,
    Stats,
    Reindex,
    Uri,
    List,
    Interactive,
    Browse,
    Help,
}

const QUERY_URI: &str = "agents:// query URI";

const fn reads_query_uri(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::Collect | Mode::List | Mode::Interactive | Mode::Browse
    )
}

fn candidates(args: &Args) -> Vec<(Mode, &'static str)> {
    let query_uri = args
        .uri
        .as_deref()
        .is_some_and(|s| s.starts_with("agents://"));
    let mut result = Vec::new();
    for (present, mode, label) in [
        (args.mcp, Mode::Mcp, "--mcp"),
        (args.providers, Mode::Providers, "--providers"),
        (args.config.is_some(), Mode::Config, "--config"),
        (args.collect, Mode::Collect, "--collect"),
        (args.stats, Mode::Stats, "--stats"),
        (args.reindex, Mode::Reindex, "--reindex"),
        (
            args.uri.as_ref().is_some_and(|s| !s.is_empty()) && !query_uri,
            Mode::Uri,
            "session URI",
        ),
        (
            args.search.as_ref().is_some_and(|s| !s.is_empty()) && !args.browse,
            Mode::List,
            "--search",
        ),
        (args.list, Mode::List, "--list"),
        (args.interactive, Mode::Interactive, "--interactive"),
        (args.browse, Mode::Browse, "--browse"),
        (
            query_uri && !args.collect && !args.browse,
            Mode::List,
            QUERY_URI,
        ),
    ] {
        if present {
            result.push((mode, label));
        }
    }
    if (!query_uri || args.collect)
        && (args.days.is_some()
            || args.time_field.is_some()
            || args.since.is_some()
            || args.until.is_some()
            || args.here
            || args.query.as_ref().is_some_and(|s| !s.is_empty()))
    {
        result.push((Mode::List, ""));
    }
    if result.is_empty() {
        result.push((Mode::Help, ""));
    }
    result
}
fn mode(args: &Args) -> Mode {
    candidates(args)[0].0
}

pub fn run(args: Args, out: &mut impl Write) -> Result<bool> {
    let zh = chinese(args.lang.as_deref());
    let mut plan_stderr = io::stderr();
    let plan_out: &mut dyn Write = if args.emit_prompt
        || args.emit_bundle
        || args.json
        || args.read
        || args.read_prompt
        || args.mcp
    {
        &mut plan_stderr
    } else {
        out
    };
    let mode = mode(&args);
    if let Some(message) = stderr_error(&args, mode, zh) {
        eprintln!("{message}");
        return Ok(false);
    }
    if let Some(message) = plan_error(&args, mode, zh) {
        writeln!(plan_out, "{message}")?;
        return Ok(false);
    }
    warn_ignored(&args, mode, zh, plan_out)?;
    if mode == Mode::Mcp {
        return mcp_workflow::run(
            zh,
            &mut io::stdin().lock(),
            out,
            &mut io::stderr(),
        );
    }
    if mode == Mode::Providers {
        return maintenance::providers(args.json, zh, out);
    }
    if let Some(action) = &args.config {
        return config_command::run(action, zh, out, &mut io::stdin().lock());
    }
    validate_days(args.days, mode, zh)?;
    let scope = match resolve_scope(&args, mode, zh) {
        Ok(scope) => scope,
        Err(error) => {
            writeln!(plan_out, "{error}")?;
            return Ok(false);
        }
    };
    let read_dates = if mode == Mode::Uri && args.read && args.cursor.is_none()
    {
        match crate::date_input::optional_range(
            args.since.as_deref(),
            args.until.as_deref(),
            zh,
        ) {
            Ok(dates) => dates,
            Err(error) => {
                writeln!(plan_out, "{error}")?;
                return Ok(false);
            }
        }
    } else {
        None
    };
    let query = match resolve_query(&args, mode, zh) {
        Ok(query) => query,
        Err(diagnostic) => {
            write!(plan_out, "{diagnostic}")?;
            return Ok(false);
        }
    };
    if mode == Mode::Uri && args.head && args.format.is_some() {
        writeln!(
            plan_out,
            "{}",
            if zh {
                "❌ --head 不能与 -format/--format 同时使用。"
            } else {
                "❌ --head cannot be used with -format/--format."
            }
        )?;
        return Ok(false);
    }
    dispatch(args, mode, scope, read_dates, query, zh, out)
}

fn chinese(lang: Option<&str>) -> bool {
    lang.map_or_else(
        || {
            ["LC_ALL", "LC_MESSAGES", "LANG"]
                .iter()
                .find_map(|key| {
                    std::env::var(key).ok().filter(|v| !v.is_empty())
                })
                .is_some_and(|v| v.starts_with("zh"))
        },
        |lang| lang == "zh",
    )
}

fn mode_label(args: &Args, mode: Mode, zh: bool) -> String {
    match mode {
        Mode::Mcp => "--mcp",
        Mode::Providers => "--providers",
        Mode::Config => "--config",
        Mode::Collect => {
            if args.emit_prompt {
                "--collect --emit-prompt"
            } else if args.emit_bundle {
                "--collect --emit-bundle"
            } else if args.dry_run {
                "--collect --dry-run"
            } else if args.verify_manifest.is_some() {
                "--collect --verify-manifest"
            } else {
                "--collect"
            }
        }
        Mode::Stats => "--stats",
        Mode::Reindex => "--reindex",
        Mode::Uri => {
            if args.read {
                "--read"
            } else if args.read_prompt {
                "--read-prompt"
            } else if args.head {
                "--head"
            } else if args.message.is_some() {
                "--message"
            } else {
                return i18n::t("MODE_SESSION_EXPORT", zh, &[]);
            }
        }
        Mode::List => {
            if args.search.as_deref().is_some_and(|s| !s.is_empty()) {
                "--search"
            } else if args.list {
                "--list"
            } else if args
                .uri
                .as_deref()
                .is_some_and(|s| s.starts_with("agents://"))
            {
                return i18n::t("MODE_QUERY_URI", zh, &[]);
            } else {
                return i18n::t("MODE_LIST", zh, &[]);
            }
        }
        Mode::Interactive => "--interactive",
        Mode::Browse => "--browse",
        Mode::Help => "",
    }
    .into()
}

fn push_unique(items: &mut Vec<&'static str>, label: &'static str) {
    if !label.is_empty() && !items.contains(&label) {
        items.push(label);
    }
}

fn mcp_conflict_error(args: &Args, zh: bool) -> Option<String> {
    if !args.mcp {
        return None;
    }
    let mut conflicts = Vec::new();
    for (candidate, label) in candidates(args) {
        if candidate != Mode::Mcp {
            push_unique(&mut conflicts, label);
        }
    }
    for (present, label) in [
        (args.json, "--json"),
        (args.read, "--read"),
        (args.read_prompt, "--read-prompt"),
        (args.head, "--head"),
        (args.summary, "--summary"),
        (args.message.is_some(), "--message"),
        (args.locate, "--locate"),
        (args.search.is_some(), "--search"),
        (args.days.is_some(), "--days"),
        (args.since.is_some(), "--since"),
        (args.until.is_some(), "--until"),
        (args.time_field.is_some(), "--time-field"),
        (args.query.is_some(), "--query"),
        (args.format.is_some(), "--format"),
        (args.output.is_some(), "--output"),
        (args.frontmatter, "--frontmatter"),
        (args.readable_names, "--readable-names"),
        (args.no_redact, "--no-redact"),
        (args.save.is_some(), "--save"),
        (args.dry_run, "--dry-run"),
        (args.emit_prompt, "--emit-prompt"),
        (args.emit_bundle, "--emit-bundle"),
        (args.verify_manifest.is_some(), "--verify-manifest"),
        (args.no_metadata_summary, "--no-metadata-summary"),
    ] {
        if present {
            push_unique(&mut conflicts, label);
        }
    }
    (!conflicts.is_empty()).then(|| {
        i18n::t(
            "MCP_OPTION_CONFLICT",
            zh,
            &[("options", conflicts.join(", "))],
        )
    })
}

fn export_format_option_error(
    args: &Args,
    formats: &[output_formats::OutputFormat],
    zh: bool,
) -> Option<String> {
    if !args.frontmatter && !args.readable_names {
        return None;
    }
    let writes_files = formats
        .iter()
        .any(|format| *format != output_formats::OutputFormat::Print);
    if !writes_files {
        let options: Vec<_> = [
            (args.frontmatter, "--frontmatter"),
            (args.readable_names, "--readable-names"),
        ]
        .into_iter()
        .filter_map(|(present, label)| present.then_some(label))
        .collect();
        return Some(i18n::t(
            "EXPORT_OPTION_REQUIRES_FILE_FORMAT",
            zh,
            &[("options", options.join(", "))],
        ));
    }
    if args.frontmatter
        && !formats.contains(&output_formats::OutputFormat::Markdown)
    {
        return Some(i18n::t("FRONTMATTER_REQUIRES_MARKDOWN", zh, &[]));
    }
    None
}

fn export_option_error(args: &Args, mode: Mode, zh: bool) -> Option<String> {
    let supports_export_options =
        matches!(mode, Mode::Interactive | Mode::Browse)
            || (mode == Mode::Uri
                && !args.head
                && !args.read
                && !args.read_prompt);
    if supports_export_options {
        return None;
    }
    let export_flags: Vec<_> = [
        (args.frontmatter, "--frontmatter"),
        (args.readable_names, "--readable-names"),
        (args.no_redact, "--no-redact"),
    ]
    .into_iter()
    .filter_map(|(present, label)| present.then_some(label))
    .collect();
    if export_flags.is_empty() {
        return None;
    }
    Some(if mode == Mode::Help {
        i18n::t(
            "EXPORT_OPTION_REQUIRES_EXPORT",
            zh,
            &[("options", export_flags.join(", "))],
        )
    } else {
        i18n::t(
            "EXPORT_OPTION_MODE_CONFLICT",
            zh,
            &[
                ("options", export_flags.join(", ")),
                ("mode", mode_label(args, mode, zh)),
            ],
        )
    })
}

fn stderr_error(args: &Args, mode: Mode, zh: bool) -> Option<String> {
    if let Some(message) = mcp_conflict_error(args, zh) {
        return Some(message);
    }
    if args.time_field.is_some()
        && !matches!(mode, Mode::List | Mode::Interactive | Mode::Browse)
    {
        return Some(i18n::t(
            "TIME_FIELD_MODE_ERROR",
            zh,
            &[("mode", mode_label(args, mode, zh))],
        ));
    }
    if args.read || args.read_prompt {
        let flag = if args.read_prompt {
            "--read-prompt"
        } else {
            "--read"
        };
        let mut conflicts = Vec::new();
        for (candidate, label) in candidates(args) {
            if candidate != Mode::Uri {
                push_unique(&mut conflicts, label);
            }
        }
        for (present, label) in [
            (args.days.is_some(), "--days"),
            (
                args.query.as_ref().is_some_and(|s| !s.is_empty()),
                "--query",
            ),
            (args.here, "--here"),
            (args.head, "--head"),
            (args.message.is_some(), "--message"),
            (args.locate, "--locate"),
            (args.summary, "--summary"),
            (args.format.is_some(), "--format"),
            (args.output.is_some(), "--output"),
            (args.frontmatter, "--frontmatter"),
            (args.readable_names, "--readable-names"),
            (args.no_redact, "--no-redact"),
            (args.emit_prompt, "--emit-prompt"),
            (args.emit_bundle, "--emit-bundle"),
            (args.dry_run, "--dry-run"),
            (args.verify_manifest.is_some(), "--verify-manifest"),
            (args.read_prompt && args.since.is_some(), "--since"),
            (args.read_prompt && args.until.is_some(), "--until"),
            (args.save.is_some(), "--save"),
            (args.read_prompt && args.json, "--json"),
        ] {
            if present {
                push_unique(&mut conflicts, label);
            }
        }
        if mode != Mode::Uri && conflicts.is_empty() {
            return Some(i18n::t(
                "READ_REQUIRES_URI",
                zh,
                &[("flag", flag.into())],
            ));
        }
        if !conflicts.is_empty() {
            let key = if mode == Mode::Uri {
                "READ_OPTION_CONFLICT"
            } else {
                "READ_URI_CONFLICT"
            };
            return Some(i18n::t(
                key,
                zh,
                &[("flag", flag.into()), ("options", conflicts.join(", "))],
            ));
        }
    }
    if args.here
        && !matches!(
            mode,
            Mode::List
                | Mode::Interactive
                | Mode::Browse
                | Mode::Stats
                | Mode::Collect
        )
    {
        return Some(i18n::t(
            "HERE_MODE_ERROR",
            zh,
            &[("mode", mode_label(args, mode, zh))],
        ));
    }
    if args.cursor.is_some() {
        let conflicts: Vec<_> = [
            (args.limit.is_some(), "--limit"),
            (args.max_chars.is_some(), "--max-chars"),
            (args.order.is_some(), "--order"),
            (args.role.is_some(), "--role"),
            (args.read_match.is_some(), "--match"),
            (args.since.is_some(), "--since"),
            (args.until.is_some(), "--until"),
            (args.details, "--details"),
        ]
        .into_iter()
        .filter_map(|(present, label)| present.then_some(label))
        .collect();
        if !conflicts.is_empty() {
            return Some(i18n::t(
                "READ_CURSOR_OPTIONS_ERROR",
                zh,
                &[("options", conflicts.join(", "))],
            ));
        }
    }
    if args.read
        && args.details
        && (args.since.is_some() || args.until.is_some())
    {
        let dates: Vec<_> = [
            (args.since.is_some(), "--since"),
            (args.until.is_some(), "--until"),
        ]
        .into_iter()
        .filter_map(|(present, label)| present.then_some(label))
        .collect();
        return Some(i18n::t(
            "READ_OPTION_CONFLICT",
            zh,
            &[("flag", "--details".into()), ("options", dates.join(", "))],
        ));
    }
    if args.json
        && !matches!(mode, Mode::List | Mode::Stats | Mode::Providers)
        && !(mode == Mode::Uri
            && (args.message.is_some() || args.read || args.head))
        && !(mode == Mode::Collect
            && (args.verify_manifest.is_some() || args.emit_bundle))
    {
        return Some(if mode == Mode::Help {
            i18n::t("JSON_MODE_ERROR", zh, &[])
        } else {
            i18n::t(
                "JSON_MODE_CONFLICT",
                zh,
                &[("mode", mode_label(args, mode, zh))],
            )
        });
    }
    if args.locate {
        if !matches!(mode, Mode::List | Mode::Help) {
            return Some(i18n::t(
                "LOCATE_MODE_CONFLICT",
                zh,
                &[("mode", mode_label(args, mode, zh))],
            ));
        }
        if args.search.as_deref().is_none_or(str::is_empty) {
            return Some(i18n::t("LOCATE_REQUIRES_SEARCH", zh, &[]));
        }
    }
    if args.message.is_some() {
        if mode != Mode::Uri {
            return Some(if mode == Mode::Help {
                i18n::t("MESSAGE_REQUIRES_URI", zh, &[])
            } else {
                i18n::t(
                    "MESSAGE_MODE_CONFLICT",
                    zh,
                    &[("mode", mode_label(args, mode, zh))],
                )
            });
        }
        let head_or_summary: Vec<_> =
            [(args.head, "--head"), (args.summary, "--summary")]
                .into_iter()
                .filter_map(|(present, label)| present.then_some(label))
                .collect();
        if !head_or_summary.is_empty() {
            return Some(i18n::t(
                "MESSAGE_OPTION_CONFLICT",
                zh,
                &[("options", head_or_summary.join(", "))],
            ));
        }
        if args.json
            && (args.format.is_some()
                || args.output.is_some()
                || args.frontmatter
                || args.readable_names)
        {
            let export_opts: Vec<_> = [
                (args.format.is_some(), "--format"),
                (args.output.is_some(), "--output"),
                (args.frontmatter, "--frontmatter"),
                (args.readable_names, "--readable-names"),
            ]
            .into_iter()
            .filter_map(|(present, label)| present.then_some(label))
            .collect();
            return Some(i18n::t(
                "MESSAGE_JSON_EXPORT_CONFLICT",
                zh,
                &[("options", export_opts.join(", "))],
            ));
        }
        if args.output.is_some() && args.format.is_none() {
            return Some(i18n::t("MESSAGE_OUTPUT_REQUIRES_FORMAT", zh, &[]));
        }
    }
    export_option_error(args, mode, zh)
}

fn plan_error(args: &Args, mode: Mode, zh: bool) -> Option<String> {
    let query_uri = args
        .uri
        .as_deref()
        .is_some_and(|s| s.starts_with("agents://"));
    if args.emit_prompt && mode != Mode::Collect {
        return Some(i18n::t("EMIT_PROMPT_REQUIRES_COLLECT", zh, &[]));
    }
    if args.emit_bundle && mode != Mode::Collect {
        return Some(i18n::t("EMIT_BUNDLE_REQUIRES_COLLECT", zh, &[]));
    }
    if args.verify_manifest.is_some() && mode != Mode::Collect {
        return Some(i18n::t("VERIFY_MANIFEST_REQUIRES_COLLECT", zh, &[]));
    }
    if args.emit_prompt && args.dry_run {
        return Some(i18n::t("COLLECT_ACTION_CONFLICT", zh, &[]));
    }
    if mode == Mode::Collect {
        let uri_label = if zh { "会话 URI" } else { "session URI" };
        let collect_conflicts: Vec<_> = [
            (args.uri.is_some() && !query_uri, uri_label),
            (args.list, "--list"),
            (args.interactive, "--interactive"),
            (args.browse, "--browse"),
        ]
        .into_iter()
        .filter_map(|(present, label)| present.then_some(label))
        .collect();
        if !collect_conflicts.is_empty() {
            return Some(i18n::t(
                "COLLECT_MODE_CONFLICT",
                zh,
                &[("options", collect_conflicts.join(", "))],
            ));
        }
        if args.verify_manifest.is_some() {
            let mut conflicts = Vec::new();
            for (present, label) in [
                (args.emit_prompt, "--emit-prompt"),
                (args.emit_bundle, "--emit-bundle"),
                (args.dry_run, "--dry-run"),
                (args.output.is_some(), "--output"),
                (args.save.is_some(), "--save"),
                (args.since.is_some(), "--since"),
                (args.until.is_some(), "--until"),
                (args.days.is_some(), "--days"),
                (args.query.is_some(), "--query"),
                (args.here, "--here"),
                (query_uri, QUERY_URI),
            ] {
                if present {
                    push_unique(&mut conflicts, label);
                }
            }
            for (candidate, label) in candidates(args) {
                if candidate != Mode::Collect {
                    push_unique(&mut conflicts, label);
                }
            }
            if !conflicts.is_empty() {
                return Some(i18n::t(
                    "COLLECT_VERIFY_MANIFEST_CONFLICT",
                    zh,
                    &[("options", conflicts.join(", "))],
                ));
            }
        }
        if args.emit_bundle && (args.emit_prompt || args.dry_run) {
            let conflicts: Vec<_> = [
                (args.emit_prompt, "--emit-prompt"),
                (args.dry_run, "--dry-run"),
            ]
            .into_iter()
            .filter_map(|(present, label)| present.then_some(label))
            .collect();
            return Some(i18n::t(
                "COLLECT_EMIT_BUNDLE_CONFLICT",
                zh,
                &[("options", conflicts.join(", "))],
            ));
        }
        if args.emit_bundle && args.output.is_none() {
            return Some(i18n::t(
                "COLLECT_EMIT_BUNDLE_REQUIRES_OUTPUT",
                zh,
                &[],
            ));
        }
        if args.output.is_some() && !args.emit_prompt && !args.emit_bundle {
            return Some(i18n::t(
                "COLLECT_OUTPUT_REQUIRES_EMIT_PROMPT",
                zh,
                &[],
            ));
        }
    }
    if mode == Mode::Uri && args.head && args.summary && args.format.is_none() {
        return Some(i18n::t("URI_HEAD_WITH_SUMMARY_ERROR", zh, &[]));
    }
    None
}

fn warn_ignored(
    args: &Args,
    mode: Mode,
    zh: bool,
    out: &mut dyn Write,
) -> Result<()> {
    if mode != Mode::Uri && mode != Mode::Providers {
        for (present, key) in [
            (args.summary, "SUMMARY_IGNORED_NON_URI_WARNING"),
            (args.head, "HEAD_IGNORED_NON_URI_WARNING"),
        ] {
            if present {
                writeln!(out, "{}", i18n::t(key, zh, &[]))?;
            }
        }
    }
    if mode != Mode::Collect {
        let unused: Vec<_> =
            [(args.dry_run, "--dry-run"), (args.save.is_some(), "--save")]
                .into_iter()
                .filter_map(|(present, label)| present.then_some(label))
                .collect();
        if !unused.is_empty() {
            writeln!(
                out,
                "{}",
                i18n::t(
                    "COLLECT_OPTIONS_IGNORED_WARNING",
                    zh,
                    &[("options", unused.join(", "))]
                )
            )?;
        }
    }
    let accepts_date_range = matches!(
        mode,
        Mode::Collect
            | Mode::List
            | Mode::Interactive
            | Mode::Browse
            | Mode::Stats
    ) || (mode == Mode::Uri && args.read);
    if !accepts_date_range {
        let unused: Vec<_> = [
            (args.since.is_some(), "--since"),
            (args.until.is_some(), "--until"),
        ]
        .into_iter()
        .filter_map(|(present, label)| present.then_some(label))
        .collect();
        if !unused.is_empty() {
            writeln!(
                out,
                "{}",
                i18n::t(
                    "DATE_RANGE_OPTIONS_IGNORED_WARNING",
                    zh,
                    &[("options", unused.join(", "))]
                )
            )?;
        }
    }
    let ignored: Vec<_> = candidates(args)
        .into_iter()
        .filter(|(candidate, _)| *candidate != mode)
        .map(|(_, label)| label)
        .filter(|label| {
            !label.is_empty() && (*label != QUERY_URI || !reads_query_uri(mode))
        })
        .collect();
    if !ignored.is_empty() {
        writeln!(
            out,
            "{}",
            i18n::terminal(
                "CLI_MODE_OPTIONS_IGNORED_WARNING",
                zh,
                &[("options", ignored.join(", "))]
            )
        )?;
    }
    Ok(())
}

fn validate_days(days: Option<i64>, mode: Mode, zh: bool) -> Result<()> {
    if matches!(
        mode,
        Mode::Collect
            | Mode::Stats
            | Mode::Reindex
            | Mode::List
            | Mode::Interactive
            | Mode::Browse
    ) && let Some(days) = days
        && !crate::date_input::is_valid_days(days)?
    {
        return Err(clap::Error::raw(
            clap::error::ErrorKind::ValueValidation,
            i18n::t("CLI_DAYS_INVALID", zh, &[("value", days.to_string())]),
        )
        .into());
    }
    Ok(())
}

fn resolve_query(
    args: &Args,
    mode: Mode,
    zh: bool,
) -> std::result::Result<Option<query::Query>, String> {
    let raw_query_uri = args
        .uri
        .as_deref()
        .filter(|uri| uri.starts_with("agents://"));
    if args.here && raw_query_uri.is_some() {
        return Err(diagnostics::Diagnostic::here_conflict(
            &i18n::t("DIAG_HERE_WITH_QUERY_URI_DETAIL", zh, &[]),
            raw_query_uri,
            zh,
        )
        .render(zh));
    }
    let query_uri = raw_query_uri.filter(|_| reads_query_uri(mode));
    if query_uri.is_some() && args.query.is_some() {
        return Err(diagnostics::Diagnostic::query_error(
            &i18n::t("DIAG_QUERY_URI_WITH_Q_DETAIL", zh, &[]),
            query_uri,
            true,
            zh,
        )
        .render(zh));
    }
    let query = if let Some(uri) = query_uri {
        query::Query::from_uri(uri, zh).map(Some)
    } else {
        args.query
            .as_deref()
            .filter(|q| {
                !matches!(mode, Mode::Uri | Mode::Reindex)
                    && (mode != Mode::Stats || !q.is_empty())
            })
            .map(|raw| query::Query::parse(raw, zh))
            .transpose()
    };
    let mut query = query.map_err(|error| {
        diagnostics::Diagnostic::query_error(
            &error.to_string(),
            query_uri,
            false,
            zh,
        )
        .render(zh)
    })?;
    if args.here {
        if query.as_ref().is_some_and(|q| q.path.is_some()) {
            return Err(diagnostics::Diagnostic::here_conflict(
                &i18n::t("DIAG_HERE_WITH_PATH_DETAIL", zh, &[]),
                None,
                zh,
            )
            .render(zh));
        }
        let current = query::project_path(".").map_err(|error| {
            diagnostics::Diagnostic::query_error(
                &error.to_string(),
                None,
                false,
                zh,
            )
            .render(zh)
        })?;
        query.get_or_insert_with(query::Query::default).path = Some(current);
    }
    if args.time_field.as_deref() == Some("created") {
        query.get_or_insert_with(query::Query::default).time_field =
            query::TimeField::Created;
    }
    if let Some(search) = args
        .search
        .as_ref()
        .filter(|s| !s.is_empty() && matches!(mode, Mode::List | Mode::Browse))
    {
        let query = query.get_or_insert_with(query::Query::default);
        query.keyword = Some(search.clone());
        query.mode = query_text::Mode::Terms;
    }
    Ok(query)
}

fn resolve_scope(args: &Args, mode: Mode, zh: bool) -> Result<WindowScope> {
    if matches!(
        mode,
        Mode::List | Mode::Interactive | Mode::Browse | Mode::Stats
    ) && let Some((since, until)) = crate::date_input::optional_range(
        args.since.as_deref(),
        args.until.as_deref(),
        zh,
    )? {
        return Ok(WindowScope::Range(since, until));
    }
    Ok(WindowScope::Days(args.days.unwrap_or(7)))
}

fn dispatch(
    args: Args,
    mode: Mode,
    scope: WindowScope,
    read_dates: Option<(jiff::civil::Date, jiff::civil::Date)>,
    query: Option<query::Query>,
    zh: bool,
    out: &mut impl Write,
) -> Result<bool> {
    match mode {
        Mode::Collect => {
            if let Some(path) = &args.verify_manifest {
                return collect_workflow::verify(path, args.json, zh, out);
            }
            collect_workflow::run(
                &collect_model::Operation {
                    days: args.days,
                    since: args.since,
                    until: args.until,
                    save: args.save,
                    output: args.output,
                    mode: args.collect_mode,
                    action: if args.emit_prompt {
                        collect_model::Action::EmitPrompt
                    } else if args.emit_bundle {
                        collect_model::Action::EmitBundle
                    } else if args.dry_run {
                        collect_model::Action::DryRun
                    } else {
                        collect_model::Action::Execute
                    },
                    json: args.json,
                    query,
                },
                zh,
                out,
                &mut io::stderr(),
            )
        }
        Mode::Stats | Mode::Reindex => maintenance::run(
            query.as_ref(),
            scope,
            mode == Mode::Reindex,
            args.json,
            zh,
            out,
            &mut io::stderr(),
        ),
        Mode::List => list(&args, scope, query.as_ref(), zh, out),
        Mode::Interactive | Mode::Browse => {
            interactive(args, mode, scope, query, zh, out)
        }
        Mode::Help => {
            crate::cli_args::command(zh).print_help()?;
            writeln!(out)?;
            Ok(true)
        }
        Mode::Uri => uri(args, read_dates, zh, out),
        Mode::Mcp | Mode::Providers | Mode::Config => {
            unreachable!("dispatched before query normalization")
        }
    }
}

fn formats(spec: &str, zh: bool) -> Result<Vec<output_formats::OutputFormat>> {
    output_formats::parse(spec).map_err(|_| {
        clap::Error::raw(
            clap::error::ErrorKind::ValueValidation,
            i18n::t("CLI_FORMAT_INVALID", zh, &[("value", spec.into())]),
        )
        .into()
    })
}

fn list(
    args: &Args,
    scope: WindowScope,
    query: Option<&query::Query>,
    zh: bool,
    out: &mut impl Write,
) -> Result<bool> {
    if let Some(spec) = &args.format {
        formats(spec, zh)?;
    }
    list_workflow::run(
        query,
        scope,
        &list_workflow::Options {
            summary: !args.no_metadata_summary,
            ignored: (args.format.is_some(), args.output.is_some()),
            json: args.json,
            locate: args.locate,
        },
        zh,
        out,
        &mut io::stderr(),
    )
}

fn interactive(
    args: Args,
    mode: Mode,
    scope: WindowScope,
    query: Option<query::Query>,
    zh: bool,
    out: &mut impl Write,
) -> Result<bool> {
    let browse = mode == Mode::Browse || crate::terminal::tui::available();
    let formats = formats(args.format.as_deref().unwrap_or("json"), zh)?;
    if formats.contains(&output_formats::OutputFormat::Print) {
        let diagnostic =
            diagnostics::Diagnostic::interactive_print(zh).render(zh);
        if browse {
            writeln!(out, "{diagnostic}")?;
        } else {
            write!(out, "{diagnostic}")?;
        }
        return Ok(false);
    }
    if let Some(message) = export_format_option_error(&args, &formats, zh) {
        eprintln!("{message}");
        return Ok(false);
    }
    let operation = crate::workflows::interactive::Operation {
        query,
        scope,
        formats,
        output: args.output,
        metadata: !args.no_metadata_summary,
        export: agent_dump_core::output::export::ExportOptions {
            frontmatter: args.frontmatter,
            readable_names: args.readable_names,
            redact: !args.no_redact,
        },
    };
    if browse {
        crate::workflows::browse::run(&operation, zh, out, &mut io::stderr())
    } else {
        crate::workflows::interactive::run(
            &operation,
            zh,
            out,
            &mut io::stderr(),
            &mut io::stdin().lock(),
        )
    }
}

fn uri(
    mut args: Args,
    read_dates: Option<(jiff::civil::Date, jiff::civil::Date)>,
    zh: bool,
    out: &mut impl Write,
) -> Result<bool> {
    let uri = args.uri.take().ok_or("Provide a session URI or --list")?;
    let formats = if args.head || args.read || args.read_prompt {
        Vec::new()
    } else {
        let spec = args.format.as_deref().unwrap_or("print");
        output_formats::parse(spec).map_err(|_| {
            let spec = render::safe_line(spec);
            clap::Error::raw(
                clap::error::ErrorKind::ValueValidation,
                if zh {
                    format!("无效的格式列表: {spec}")
                } else {
                    format!("Invalid format list: {spec}")
                },
            )
        })?
    };
    if args.message.is_some()
        && args.format.is_some()
        && formats.iter().any(|format| {
            !matches!(
                format,
                output_formats::OutputFormat::Json
                    | output_formats::OutputFormat::Markdown
            )
        })
    {
        eprintln!("{}", i18n::t("MESSAGE_EXPORT_FORMAT_ERROR", zh, &[]));
        return Ok(false);
    }
    if !args.head
        && !args.read
        && !args.read_prompt
        && let Some(message) = export_format_option_error(&args, &formats, zh)
    {
        eprintln!("{message}");
        return Ok(false);
    }
    let read = read_operation(&mut args, read_dates);
    uri_workflow::run(
        &uri_workflow::UriOperation {
            uri,
            head: args.head,
            summary: args.summary,
            message: args.message,
            before: args.before.unwrap_or(3) as usize,
            after: args.after.unwrap_or(3) as usize,
            json: args.json,
            read,
            formats,
            output: args.output,
            export: agent_dump_core::output::export::ExportOptions {
                frontmatter: args.frontmatter,
                readable_names: args.readable_names,
                redact: !args.no_redact,
            },
        },
        zh,
        out,
        &mut io::stderr(),
    )
}

fn read_operation(
    args: &mut Args,
    read_dates: Option<(jiff::civil::Date, jiff::civil::Date)>,
) -> Option<uri_workflow::ReadOperation> {
    use agent_dump_core::query::read::{Options, Order, Request};
    if args.read_prompt {
        return Some(uri_workflow::ReadOperation::Prompt);
    }
    if !args.read {
        return None;
    }
    let request = if let Some(cursor) = args.cursor.take() {
        Request::Continue(cursor)
    } else {
        let defaults = Options::default();
        Request::Start(Options {
            limit: args.limit.unwrap_or(defaults.limit),
            max_chars: args.max_chars.unwrap_or(defaults.max_chars),
            order: if args.order.as_deref() == Some("asc") {
                Order::Asc
            } else {
                Order::Desc
            },
            role: args.role.take().map(|s| s.trim().to_lowercase()),
            keyword: args.read_match.take(),
            details: args.details,
            since: read_dates.map(|(since, _)| since.to_string()),
            until: read_dates.map(|(_, until)| until.to_string()),
        })
    };
    Some(uri_workflow::ReadOperation::Page(request))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn parse_args(args: &[&str]) -> Args {
        let raw: Vec<OsString> = args.iter().map(OsString::from).collect();
        let normalized = crate::cli_args::normalize_arguments(raw);
        crate::cli_args::parse(normalized, false).unwrap()
    }

    #[test]
    fn no_redact_is_rejected_on_non_export_modes() {
        let cases: &[&[&str]] = &[
            &["agent-dump", "list", "--no-redact"],
            &["agent-dump", "search", "token", "--no-redact"],
            &["agent-dump", "head", "codex://abc", "--no-redact"],
            &["agent-dump", "read", "codex://abc", "--no-redact"],
            &["agent-dump", "mcp", "--no-redact"],
            &["agent-dump", "stats", "--no-redact"],
            &["agent-dump", "--no-redact"],
        ];
        for argv in cases {
            let args = parse_args(argv);
            let mode = mode(&args);
            let err = stderr_error(&args, mode, false);
            assert!(
                err.as_deref()
                    .is_some_and(|msg| msg.contains("--no-redact")),
                "expected conflict diagnostic for {argv:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn no_redact_is_accepted_on_export_uri_interactive_and_browse_modes() {
        let cases: &[&[&str]] = &[
            &["agent-dump", "export", "codex://abc", "--no-redact"],
            &[
                "agent-dump",
                "codex://abc",
                "--format",
                "print",
                "--no-redact",
            ],
            &["agent-dump", "--interactive", "--no-redact"],
            &["agent-dump", "browse", "--no-redact"],
        ];
        for argv in cases {
            let args = parse_args(argv);
            let mode = mode(&args);
            assert_eq!(
                stderr_error(&args, mode, false),
                None,
                "expected --no-redact to be allowed for {argv:?}"
            );
            let formats = output_formats::parse(
                args.format.as_deref().unwrap_or("print"),
            )
            .unwrap();
            assert_eq!(
                export_format_option_error(&args, &formats, false),
                None,
                "expected --no-redact to be allowed with format for {argv:?}"
            );
        }
    }
}
